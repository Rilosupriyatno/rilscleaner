use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Batas tunggu alat bawaan sistem yang normalnya selesai seketika.
pub(crate) const TOOL_TIMEOUT: Duration = Duration::from_secs(3);

/// Nama tempat sampah di OS ini.
pub(crate) const TRASH: &str = if cfg!(windows) {
    "Recycle Bin"
} else {
    "Trash"
};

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

/// Tanggal seperti `"29 Des 2026"`, menurut zona waktu komputer ini (di
/// Windows: UTC).
pub fn human_date(time: SystemTime) -> String {
    let secs = unix_secs(time);
    date_text(secs + utc_offset(secs))
}

fn unix_secs(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        Err(before) => -(before.duration().as_secs() as i64),
    }
}

#[cfg(unix)]
fn utc_offset(secs: i64) -> i64 {
    // SAFETY: `tm` hanya berisi angka dan pointer yang boleh nol, dan kedua
    // pointer yang dikirim berlaku selama panggilan.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&secs, &mut tm).is_null() {
            return 0;
        }
        tm.tm_gmtoff
    }
}

#[cfg(not(unix))]
fn utc_offset(_secs: i64) -> i64 {
    0
}

fn date_text(secs: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "Mei", "Jun", "Jul", "Agu", "Sep", "Okt", "Nov", "Des",
    ];
    let (year, month, day) = civil_date(secs);
    format!("{day} {} {year}", MONTHS[(month - 1) as usize])
}

/// Tahun, bulan (1-12), dan tanggal Gregorian dari detik Unix (algoritma
/// `civil_from_days` Hinnant).
fn civil_date(secs: i64) -> (i64, i64, i64) {
    // Hari sejak 1 Maret 0000, supaya hari kabisat jatuh di akhir tahun.
    let days = secs.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month + 2) / 5 + 1;
    let year = year_of_era + era * 400 + i64::from(month >= 10);
    (year, (month + 2) % 12 + 1, day)
}

/// Waktu setempat gaya ISO 8601: `"2026-12-29T18:21:55+07:00"`.
pub(crate) fn timestamp(time: SystemTime) -> String {
    let secs = unix_secs(time);
    timestamp_text(secs, utc_offset(secs))
}

fn timestamp_text(secs: i64, offset: i64) -> String {
    let local = secs + offset;
    let (year, month, day) = civil_date(local);
    let time = local.rem_euclid(86_400);
    let (hour, minute, second) = (time / 3600, time / 60 % 60, time % 60);
    let sign = if offset < 0 { '-' } else { '+' };
    let zone = offset.abs() / 60;
    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{sign}{:02}:{:02}",
        zone / 60,
        zone % 60
    )
}

/// Buka file teks dengan aplikasi bawaannya.
pub(crate) fn open_file(path: &Path) {
    let program = if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else if cfg!(windows) {
        "explorer.exe"
    } else {
        "xdg-open"
    };
    let mut command = Command::new(program);
    command.arg(path);
    // Ditunggu di thread lain agar tidak menjadi zombie.
    std::thread::spawn(move || command.status());
}

/// Tampilkan `path` di pengelola file sistem.
pub(crate) fn reveal(path: &Path) {
    #[cfg(target_os = "macos")]
    let command = {
        let mut command = Command::new("/usr/bin/open");
        command.arg("-R").arg(path);
        Some(command)
    };
    #[cfg(windows)]
    let command = {
        use std::os::windows::process::CommandExt;
        // Explorer membaca argumennya sendiri; kutip biasa di sekeliling
        // seluruh argumen tidak dikenalinya.
        let mut command = Command::new("explorer.exe");
        command.raw_arg(format!("/select,\"{}\"", path.display()));
        Some(command)
    };
    #[cfg(not(any(target_os = "macos", windows)))]
    let command = path.parent().map(|dir| {
        let mut command = Command::new("xdg-open");
        command.arg(dir);
        command
    });
    if let Some(mut command) = command {
        // Ditunggu di thread lain agar tidak menjadi zombie.
        std::thread::spawn(move || command.status());
    }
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
    fn timestamps_carry_their_offset() {
        assert_eq!(timestamp_text(0, 0), "1970-01-01T00:00:00+00:00");
        assert_eq!(timestamp_text(0, 7 * 3600), "1970-01-01T07:00:00+07:00");
        assert_eq!(timestamp_text(0, -12_600), "1969-12-31T20:30:00-03:30");
    }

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
    fn dates_follow_the_calendar() {
        const DAY: i64 = 86_400;
        for (secs, text) in [
            (0, "1 Jan 1970"),
            (-1, "31 Des 1969"),
            (951_782_400, "29 Feb 2000"),
            (951_782_400 + DAY, "1 Mar 2000"),
            (1_798_502_400, "29 Des 2026"),
            (1_798_502_400 + 3 * DAY, "1 Jan 2027"),
        ] {
            assert_eq!(date_text(secs), text);
        }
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
