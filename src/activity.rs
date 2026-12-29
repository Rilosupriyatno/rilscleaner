//! Catatan aktivitas: satu baris per penghentian proses atau penghapusan.

use crate::procs::KillOutcome;
use crate::remove::RemoveReport;
use crate::util::timestamp;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

const MAX_BYTES: u64 = 1024 * 1024;
static WRITING: Mutex<()> = Mutex::new(());

/// `None` bila folder home tidak diketahui.
pub fn log_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let dir = dirs::home_dir()?.join("Library/Logs/RilsCleaner");
    #[cfg(windows)]
    let dir = dirs::data_local_dir()?.join("RilsCleaner");
    #[cfg(not(any(target_os = "macos", windows)))]
    let dir = dirs::state_dir()?.join("rilscleaner");
    Some(dir.join("activity.log"))
}

/// Kegagalan mencatat tidak boleh menggagalkan aksinya, jadi diabaikan.
/// Saat tes, log asli milik user tidak disentuh.
fn record(lines: &[String]) {
    if cfg!(test) || lines.is_empty() {
        return;
    }
    let _one_writer = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(path) = log_path() {
        let _ = append(&path, &(lines.join("\n") + "\n"), MAX_BYTES);
    }
}

/// Tambahkan `text`; bila hasilnya melewati `max`, log lama disimpan sebagai
/// `activity.log.1` (menggantikan yang sebelumnya) dan log baru dimulai.
fn append(path: &Path, text: &str, max: u64) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let size = fs::metadata(path).map_or(0, |m| m.len());
    if size > 0 && size + text.len() as u64 > max {
        fs::rename(path, path.with_extension("log.1"))?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(text.as_bytes())
}

/// Kolom dipisah tab: waktu, aksi, sasaran, hasil, alasan.
fn line(time: &str, action: &str, target: &str, result: &str, reason: &str) -> String {
    [time, action, target, result, reason]
        .map(one_line)
        .join("\t")
        .trim_end()
        .to_string()
}

/// Nama file boleh berisi baris baru; tanpa ini ia bisa memalsukan baris log.
fn one_line(text: &str) -> String {
    text.trim()
        .chars()
        .flat_map(|c| {
            let escaped = c.is_control().then(|| c.escape_default());
            let plain = escaped.is_none().then_some(c);
            escaped.into_iter().flatten().chain(plain)
        })
        .collect()
}

fn removal_lines(time: &str, action: &str, report: &RemoveReport) -> Vec<String> {
    let entry = |path: &Path, result, why: &str| {
        line(time, action, &path.display().to_string(), result, why)
    };
    let removed = report.removed.iter().map(|p| entry(p, "ok", ""));
    let refused = report.refused.iter().map(|(p, why)| (p, "refused", why));
    let failed = report.failed.iter().map(|(p, why)| (p, "failed", why));
    removed
        .chain(
            refused
                .chain(failed)
                .map(|(p, how, why)| entry(p, how, why)),
        )
        .collect()
}

fn kill_line(time: &str, pid: u32, name: &str, outcome: &KillOutcome) -> String {
    let (result, reason) = match outcome {
        KillOutcome::Stopped => ("ok", ""),
        KillOutcome::Killed => ("ok", "dipaksa"),
        KillOutcome::AlreadyGone => ("gone", ""),
        KillOutcome::Refused(why) => ("refused", why.as_str()),
        KillOutcome::Failed(why) => ("failed", why.as_str()),
    };
    line(time, "kill", &format!("{pid} {name}"), result, reason)
}

/// `action`: `trash`, `permanent`, atau `elevated`.
pub(crate) fn record_removal(action: &str, report: &RemoveReport) {
    record(&removal_lines(
        &timestamp(SystemTime::now()),
        action,
        report,
    ));
}

pub(crate) fn record_kill(pid: u32, name: &str, outcome: &KillOutcome) {
    record(&[kill_line(&timestamp(SystemTime::now()), pid, name, outcome)]);
}

pub(crate) fn record_uninstaller(app: &str, result: &anyhow::Result<bool>) {
    let (result, reason) = match result {
        Ok(false) => ("ok", String::new()),
        Ok(true) => ("ok", "perlu mulai ulang".into()),
        Err(e) => ("failed", format!("{e:#}")),
    };
    let time = timestamp(SystemTime::now());
    record(&[line(&time, "uninstaller", app, result, &reason)]);
}

/// Buka log di aplikasi bawaan; dibuat dulu bila belum ada.
pub(crate) fn open_log() -> io::Result<()> {
    let path = log_path().ok_or_else(|| io::Error::other("folder home tidak diketahui"))?;
    {
        // Tanpa kunci ini, dua rotasi bersamaan membuang log yang lama.
        let _one_writer = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        append(&path, "", MAX_BYTES)?;
    }
    crate::util::open_file(&path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_has_five_columns_and_never_breaks() {
        assert_eq!(
            line("T", "trash", "/a b/ç", "failed", "izin ditolak"),
            "T\ttrash\t/a b/ç\tfailed\tizin ditolak"
        );
        assert_eq!(line("T", "trash", "/a", "ok", ""), "T\ttrash\t/a\tok");
        let forged = line("T", "trash", "/a\nT\tkill", "failed", "x\r\ny");
        assert_eq!(forged, "T\ttrash\t/a\\nT\\tkill\tfailed\tx\\r\\ny");
    }

    #[test]
    fn every_result_is_logged() {
        let report = RemoveReport {
            removed: vec!["/a".into()],
            refused: vec![("/b".into(), "folder sistem".into())],
            failed: vec![("/c".into(), "izin ditolak".into())],
            freed_bytes: 0,
        };
        assert_eq!(
            removal_lines("T", "permanent", &report),
            [
                "T\tpermanent\t/a\tok",
                "T\tpermanent\t/b\trefused\tfolder sistem",
                "T\tpermanent\t/c\tfailed\tizin ditolak",
            ]
        );
        assert_eq!(
            kill_line("T", 7, "node", &KillOutcome::Killed),
            "T\tkill\t7 node\tok\tdipaksa"
        );
    }

    #[test]
    fn log_rotates_and_keeps_one_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("baru/activity.log");
        for text in ["satu\n", "dua\n", "tiga\n", "empat\n"] {
            append(&path, text, 10).unwrap();
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "empat\n");
        let old = dir.path().join("baru/activity.log.1");
        assert_eq!(fs::read_to_string(old).unwrap(), "tiga\n");
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 2);
    }
}
