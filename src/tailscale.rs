//! Kirim file ke perangkat lain di tailnet lewat Taildrop.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use crate::util::{hide_console, output_of};

const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const CANCEL_POLL: Duration = Duration::from_millis(200);
/// Hanya ujung stderr yang disimpan: pengiriman lama terus mencetak kemajuan.
const STDERR_KEEP: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub name: String,
    pub dns_name: String,
    pub os: String,
    pub online: bool,
}

/// Program `tailscale`: dari PATH, lalu lokasi pemasangan yang umum (aplikasi
/// yang dibuka dari Finder hanya mendapat PATH minimal).
pub fn tailscale_bin() -> Option<PathBuf> {
    let exe = format!("tailscale{}", std::env::consts::EXE_SUFFIX);
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(&exe))
        .chain(
            [
                "/usr/local/bin/tailscale",
                "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
                r"C:\Program Files\Tailscale\tailscale.exe",
                "/usr/bin/tailscale",
            ]
            .map(PathBuf::from),
        )
        // Path relatif akan mengambil program dari folder kerja saat ini.
        .find(|p| p.is_absolute() && p.is_file())
}

/// Perangkat lain dari keluaran `tailscale status --json`; yang online dulu,
/// lalu urut nama.
pub fn parse_status(json: &str) -> anyhow::Result<Vec<Peer>> {
    let status: serde_json::Value =
        serde_json::from_str(json).context("status Tailscale tidak bisa dibaca")?;
    // Perangkat ini sendiri ada di `Self`, bukan di `Peer`. `Peer` bernilai
    // null bila tidak ada perangkat lain.
    let mut peers: Vec<Peer> = status["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|map| map.values())
        .map(|peer| {
            let text = |key: &str| peer[key].as_str().unwrap_or_default().to_owned();
            Peer {
                name: text("HostName"),
                dns_name: text("DNSName").trim_end_matches('.').to_owned(),
                os: text("OS"),
                online: peer["Online"].as_bool().unwrap_or(false),
            }
        })
        .collect();
    peers.sort_by_cached_key(|p| (!p.online, p.name.to_lowercase(), p.dns_name.clone()));
    Ok(peers)
}

pub fn peers() -> anyhow::Result<Vec<Peer>> {
    let bin = tailscale_bin().context("Tailscale tidak ditemukan")?;
    let bin = bin.to_str().context("lokasi Tailscale tidak terbaca")?;
    let json = output_of(bin, &["status", "--json"], STATUS_TIMEOUT)
        .context("Tailscale tidak menjawab; pastikan Tailscale sedang berjalan")?;
    parse_status(&json)
}

/// Kirim satu file ke `peer` dan tunggu sampai selesai atau `cancel` diset.
pub fn send_file(path: &Path, peer: &Peer, cancel: &AtomicBool) -> anyhow::Result<()> {
    check_file(path)?;
    let bin = tailscale_bin().context("Tailscale tidak ditemukan")?;
    send_with(&bin, path, peer, cancel)
}

fn check_file(path: &Path) -> anyhow::Result<()> {
    let meta =
        std::fs::metadata(path).with_context(|| format!("{} tidak bisa dibaca", path.display()))?;
    if !meta.is_file() {
        bail!("hanya file yang bisa dikirim");
    }
    Ok(())
}

fn send_with(bin: &Path, path: &Path, peer: &Peer, cancel: &AtomicBool) -> anyhow::Result<()> {
    check_file(path)?;
    // HostName tidak unik di tailnet, jadi tidak pernah dipakai sebagai cadangan:
    // file bisa sampai ke perangkat lain.
    let host = &peer.dns_name;
    if host.is_empty() {
        bail!("perangkat tujuan tidak punya nama DNS di tailnet");
    }
    if cancel.load(Ordering::Relaxed) {
        bail!("dibatalkan");
    }

    let mut command = Command::new(bin);
    command
        .args(["file", "cp", "--"])
        // Absolut, karena file bernama "-" berarti stdin bagi tailscale.
        .arg(std::path::absolute(path)?)
        .arg(OsString::from(format!("{host}:")))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    // Grup sendiri, supaya pembatalan juga mengenai anak dari skrip pembungkus.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .spawn()
        .with_context(|| format!("{} tidak bisa dijalankan", bin.display()))?;

    // Dibaca selagi berjalan agar pipe yang penuh tidak menahan tailscale.
    let tail = Arc::new(Mutex::new(Vec::new()));
    let reader = child.stderr.take().map(|stderr| {
        let tail = Arc::clone(&tail);
        std::thread::spawn(move || keep_tail(stderr, &tail))
    });

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if cancel.load(Ordering::Relaxed) => {
                kill_and_wait(&mut child);
                bail!("dibatalkan");
            }
            Ok(None) => std::thread::sleep(CANCEL_POLL),
            Err(error) => {
                kill_and_wait(&mut child);
                return Err(error).context("pengiriman tidak bisa dipantau");
            }
        }
    };
    if status.success() {
        return Ok(());
    }

    // Tidak di-join: proses lain bisa saja masih memegang ujung pipe-nya.
    let deadline = Instant::now() + Duration::from_secs(1);
    while reader.as_ref().is_some_and(|r| !r.is_finished()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let message = error_text(&tail.lock().unwrap_or_else(|e| e.into_inner()));
    if message.is_empty() {
        bail!("tailscale gagal mengirim file ({status})");
    }
    bail!("tailscale gagal mengirim file: {message}");
}

/// Matikan `child` beserta grupnya, lalu tunggu agar tidak menjadi zombie.
/// `tailscale` di macOS adalah skrip `sh`; mematikan `sh` saja membiarkan
/// pengiriman berlanjut.
fn kill_and_wait(child: &mut Child) {
    #[cfg(unix)]
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: hanya panggilan sistem. `child` belum di-wait, jadi nomor
        // grupnya (sama dengan PID-nya) belum bisa dipakai proses lain.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn keep_tail(mut source: impl Read, tail: &Mutex<Vec<u8>>) {
    let mut chunk = [0; 4096];
    loop {
        let count = match source.read(&mut chunk) {
            Ok(0) => return,
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        };
        let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
        tail.extend_from_slice(&chunk[..count]);
        let excess = tail.len().saturating_sub(STDERR_KEEP);
        tail.drain(..excess);
    }
}

/// Isi stderr tanpa baris kosong dan tanpa baris kemajuan, yang ditimpa
/// memakai `\r`.
fn error_text(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter_map(|line| line.trim_end().rsplit('\r').next())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = r#"{
        "Version": "1.0.0",
        "BackendState": "Running",
        "Self": {
            "HostName": "laptop-saya", "DNSName": "laptop-saya.contoh.ts.net.",
            "OS": "macOS", "TailscaleIPs": ["100.64.0.1"], "Online": true
        },
        "Peer": {
            "nodekey:aa": {
                "HostName": "ANDROID", "DNSName": "android.contoh.ts.net.",
                "OS": "android", "TailscaleIPs": ["100.64.0.2"], "Online": false
            },
            "nodekey:bb": {
                "HostName": "server", "DNSName": "server.contoh.ts.net.",
                "OS": "linux", "TailscaleIPs": ["100.64.0.3"], "Online": true
            },
            "nodekey:cc": {
                "HostName": "Kantor", "DNSName": "kantor.contoh.ts.net.",
                "OS": "windows", "TailscaleIPs": ["100.64.0.4"], "Online": true
            }
        }
    }"#;

    fn peer(name: &str, dns_name: &str) -> Peer {
        Peer {
            name: name.into(),
            dns_name: dns_name.into(),
            os: "linux".into(),
            online: true,
        }
    }

    /// Pengganti `tailscale` di `dir`.
    #[cfg(unix)]
    fn fake_bin(dir: &Path, unix: &str, _windows: &str) -> PathBuf {
        let bin = dir.join("tailscale-palsu");
        // Ditulis oleh proses lain: fd tulis milik kita bisa terbawa fork tes
        // lain dan membuat exec gagal dengan ETXTBSY.
        let ok = Command::new("/bin/sh")
            .args([
                "-c",
                r#"printf '#!/bin/sh\n%s\n' "$1" > "$0" && chmod +x "$0""#,
            ])
            .arg(&bin)
            .arg(unix)
            .status()
            .unwrap();
        assert!(ok.success());
        bin
    }

    #[cfg(windows)]
    fn fake_bin(dir: &Path, _unix: &str, windows: &str) -> PathBuf {
        let bin = dir.join("tailscale-palsu.cmd");
        std::fs::write(&bin, format!("@echo off\r\n{windows}\r\n")).unwrap();
        bin
    }

    fn sample_file(dir: &Path) -> PathBuf {
        let file = dir.join("contoh besar.bin");
        std::fs::write(&file, "isi").unwrap();
        file
    }

    #[test]
    fn parse_status_fixture() {
        let peers = parse_status(STATUS).unwrap();
        let names: Vec<_> = peers.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Kantor", "server", "ANDROID"]);
        assert_eq!(
            peers[0],
            Peer {
                name: "Kantor".into(),
                dns_name: "kantor.contoh.ts.net".into(),
                os: "windows".into(),
                online: true,
            }
        );
        assert!(!peers[2].online);
    }

    #[test]
    fn parse_status_without_peers_or_with_bad_json() {
        assert_eq!(parse_status(r#"{"Peer": null}"#).unwrap(), []);
        assert!(parse_status("bukan json").is_err());
    }

    #[test]
    fn send_rejects_directory() {
        let dir = tempfile::tempdir().unwrap();
        // Program yang tidak ada: penolakan harus terjadi sebelum dijalankan.
        let bin = dir.path().join("tidak-ada");
        let cancel = AtomicBool::new(false);
        let error = send_with(&bin, dir.path(), &peer("a", "a.ts.net"), &cancel).unwrap_err();
        assert_eq!(error.to_string(), "hanya file yang bisa dikirim");
    }

    #[test]
    fn send_passes_argv_and_reports_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let file = sample_file(dir.path());
        let bin = fake_bin(
            dir.path(),
            r#"printf '[%s]' "$@" >&2; exit 1"#,
            "echo [%~1][%~2][%~3][%~4][%~5] 1>&2\r\nexit /b 1",
        );
        let peer = peer("kantor", "kantor.contoh.ts.net");
        let error = send_with(&bin, &file, &peer, &AtomicBool::new(false)).unwrap_err();
        let argv = format!("[file][cp][--][{}][kantor.contoh.ts.net:]", file.display());
        let text = error.to_string();
        assert!(text.ends_with(&argv), "{text}");
    }

    /// Dua perangkat bisa punya HostName yang sama.
    #[test]
    fn send_refuses_peer_without_dns_name() {
        let dir = tempfile::tempdir().unwrap();
        let file = sample_file(dir.path());
        let bin = dir.path().join("tidak-ada");
        let error =
            send_with(&bin, &file, &peer("kantor", ""), &AtomicBool::new(false)).unwrap_err();
        assert!(error.to_string().contains("nama DNS"), "{error}");
    }

    #[test]
    fn send_succeeds_when_tailscale_does() {
        let dir = tempfile::tempdir().unwrap();
        let file = sample_file(dir.path());
        let bin = fake_bin(dir.path(), "exit 0", "exit /b 0");
        send_with(&bin, &file, &peer("a", "a.ts.net"), &AtomicBool::new(false)).unwrap();
    }

    /// Lebih besar dari buffer pipe; ujungnya tetap terbaca.
    #[cfg(unix)]
    #[test]
    fn send_survives_large_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let file = sample_file(dir.path());
        let script = "head -c 1000000 /dev/zero >&2; echo >&2; echo gagal >&2; exit 1";
        let bin = fake_bin(dir.path(), script, "");
        let error =
            send_with(&bin, &file, &peer("a", "a.ts.net"), &AtomicBool::new(false)).unwrap_err();
        assert!(error.to_string().ends_with("\ngagal"));
    }

    #[test]
    fn error_text_drops_progress() {
        let stderr = b"\ra.bin 10%\ra.bin 20%\r\n\r\nakses ditolak\r\n";
        assert_eq!(error_text(stderr), "a.bin 20%\nakses ditolak");
        assert_eq!(error_text(b"\r 10%\r 20%\rputus\n"), "putus");
    }

    #[test]
    fn send_cancel_kills_child() {
        let dir = tempfile::tempdir().unwrap();
        let file = sample_file(dir.path());
        // Seperti pembungkus di macOS: pekerjaannya ada di proses anak.
        let bin = fake_bin(
            dir.path(),
            r#"sleep 30 & echo "$$ $!" > "$0.tmp"; mv "$0.tmp" "$0.pid"; wait"#,
            "echo siap> \"%~f0.pid\"\r\nping -n 30 127.0.0.1 >nul",
        );
        let mut pid_file = bin.clone().into_os_string();
        pid_file.push(".pid");
        let pid_file = PathBuf::from(pid_file);

        let cancel = AtomicBool::new(false);
        let (result, elapsed) = std::thread::scope(|scope| {
            let canceller = scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(10);
                while !pid_file.exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                cancel.store(true, Ordering::Relaxed);
                Instant::now()
            });
            let result = send_with(&bin, &file, &peer("a", "a.ts.net"), &cancel);
            (result, canceller.join().unwrap().elapsed())
        });
        assert_eq!(result.unwrap_err().to_string(), "dibatalkan");
        assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");

        #[cfg(unix)]
        {
            let pids = std::fs::read_to_string(&pid_file).unwrap();
            let pids: Vec<i32> = pids
                .split_whitespace()
                .map(|p| p.parse().unwrap())
                .collect();
            let alive = |pid: i32| unsafe { libc::kill(pid, 0) } == 0;
            // Yang di-wait oleh kita langsung hilang; zombie masih "hidup".
            assert!(!alive(pids[0]));
            // Cucunya di-wait oleh init, sesaat kemudian.
            let deadline = Instant::now() + Duration::from_secs(5);
            while alive(pids[1]) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(!alive(pids[1]));
        }
    }

    #[test]
    fn already_cancelled_never_starts() {
        let dir = tempfile::tempdir().unwrap();
        let file = sample_file(dir.path());
        let bin = dir.path().join("tidak-ada");
        let error =
            send_with(&bin, &file, &peer("a", "a.ts.net"), &AtomicBool::new(true)).unwrap_err();
        assert_eq!(error.to_string(), "dibatalkan");
    }
}
