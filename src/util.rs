use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Batas tunggu alat bawaan sistem yang normalnya selesai seketika.
pub(crate) const TOOL_TIMEOUT: Duration = Duration::from_secs(3);

/// Ukuran berbasis 1024 dengan satu desimal: `"512 B"`, `"1.5 GB"`.
pub fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let units = ["KB", "MB", "GB", "TB", "PB", "EB"];
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023.95 ke atas akan dibulatkan menjadi "1024.0", jadi naikkan satuan.
    while size >= 1023.95 && unit < units.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}", units[unit])
}

/// Keluaran perintah tanpa shell, atau `None` bila tidak ada, gagal, atau
/// melewati `timeout` (perintahnya lalu dimatikan).
pub(crate) fn output_of(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let (success, output) = output_with_status(program, args, timeout)?;
    success.then_some(output)
}

/// Di Windows, cegah jendela konsol muncul saat aplikasi GUI menjalankan
/// perintah.
pub(crate) fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

/// Seperti `output_of`, tetapi keluaran perintah yang gagal ikut dikembalikan
/// bersama tanda berhasil atau tidaknya.
pub(crate) fn output_with_status(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Option<(bool, String)> {
    let deadline = Instant::now() + timeout;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    hide_console(&mut command);
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if stdout.read_to_end(&mut bytes).is_ok() {
            let _ = sender.send(bytes);
        }
    });
    let output = receiver.recv_timeout(timeout).ok();
    // Perintah bisa menutup stdout tanpa keluar.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if output.is_some() && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let output = String::from_utf8_lossy(&output?).into_owned();
    Some((status.success(), output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_base_1024_with_one_decimal() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 KB");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GB");
    }

    #[test]
    fn rounding_never_shows_1024_of_a_unit() {
        assert_eq!(human_size(1024 * 1024 - 1), "1.0 MB");
        assert_eq!(human_size(u64::MAX), "16.0 EB");
    }

    #[cfg(unix)]
    #[test]
    fn output_of_returns_stdout_only_on_success() {
        let limit = Duration::from_secs(10);
        assert_eq!(output_of("echo", &["hai"], limit).as_deref(), Some("hai\n"));
        assert_eq!(output_of("sh", &["-c", "echo x; exit 3"], limit), None);
        assert_eq!(output_of("/tidak/ada", &[], limit), None);
    }

    #[cfg(unix)]
    #[test]
    fn output_of_gives_up_on_hung_command() {
        for script in ["exec sleep 30", "exec >&-; exec sleep 30"] {
            let start = Instant::now();
            let out = output_of("sh", &["-c", script], Duration::from_millis(200));
            assert_eq!(out, None);
            assert!(start.elapsed() < Duration::from_secs(5));
        }
    }

    /// Lebih besar dari buffer pipe, jadi harus dibaca selagi berjalan.
    #[cfg(unix)]
    #[test]
    fn output_of_reads_large_output() {
        let args = ["-c", "1000000", "/dev/zero"];
        let out = output_of("head", &args, Duration::from_secs(10));
        assert_eq!(out.map(|o| o.len()), Some(1_000_000));
    }
}
