//! Hapus path ke Trash atau permanen, selalu lewat pengaman `safety`.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use anyhow::{Context, bail};

use crate::safety::is_protected_path;

/// Alasan di `RemoveReport::failed` bila penghapusan butuh hak admin;
/// path seperti ini bisa diteruskan ke [`remove_paths_elevated`].
pub const PERMISSION_DENIED: &str = "izin ditolak";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveMode {
    Trash,
    Permanent,
}

#[derive(Debug, Default)]
pub struct RemoveReport {
    pub removed: Vec<PathBuf>,
    pub refused: Vec<(PathBuf, String)>,
    pub failed: Vec<(PathBuf, String)>,
    pub freed_bytes: u64,
}

/// Hapus setiap path; yang dilindungi ditolak dan sisanya tetap diproses.
pub fn remove_paths(paths: &[PathBuf], mode: RemoveMode) -> RemoveReport {
    remove_with(paths, |p| match mode {
        RemoveMode::Trash => trash::delete(p).map_err(|e| trash_reason(&e)),
        RemoveMode::Permanent => remove_permanently(p).map_err(|e| io_reason(&e)),
    })
}

fn remove_with(paths: &[PathBuf], remove: impl Fn(&Path) -> Result<(), String>) -> RemoveReport {
    let mut report = RemoveReport::default();
    for path in paths {
        let target = match checked_target(path) {
            Ok(target) => target,
            Err(reason) => {
                report.refused.push((path.clone(), reason.to_string()));
                continue;
            }
        };
        if let Err(e) = target.symlink_metadata() {
            report.failed.push((path.clone(), io_reason(&e)));
            continue;
        }
        let before = path_size(&target);
        match remove(&target) {
            Ok(()) => {
                report.freed_bytes += before;
                report.removed.push(path.clone());
            }
            Err(reason) => {
                // Folder bisa terhapus sebagian sebelum gagal.
                report.freed_bytes += before.saturating_sub(path_size(&target));
                report.failed.push((path.clone(), reason));
            }
        }
    }
    report
}

/// Path yang boleh dihapus, tanpa pemisah di akhir ("link/" akan membuat
/// penghapusan mengikuti symlink), atau alasan penolakannya.
fn checked_target(p: &Path) -> Result<PathBuf, &'static str> {
    if let Some(reason) = is_protected_path(p) {
        return Err(reason);
    }
    let target: PathBuf = p.components().collect();
    match is_protected_path(&target) {
        Some(reason) => Err(reason),
        None => Ok(target),
    }
}

/// [`PERMISSION_DENIED`] hanya bila OS memang menolak karena hak akses file.
/// Kegagalan lain, termasuk Finder yang tidak boleh dikendalikan (-1743) atau
/// dibatalkan user (-128), tidak akan tertolong oleh hak admin.
fn trash_reason(e: &trash::Error) -> String {
    if is_access_denied(e) {
        PERMISSION_DENIED.to_string()
    } else {
        e.to_string()
    }
}

#[cfg(target_os = "macos")]
fn is_access_denied(e: &trash::Error) -> bool {
    // Kode keluar osascript selalu 1; kode aslinya ada di akhir pesan.
    const CODES: [&str; 4] = ["(-5000)", "(-54)", "(-61)", "(-10004)"];
    let (trash::Error::Os { description, .. } | trash::Error::Unknown { description }) = e else {
        return false;
    };
    CODES
        .iter()
        .any(|code| description.trim_end().ends_with(code))
}

#[cfg(windows)]
fn is_access_denied(e: &trash::Error) -> bool {
    const E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;
    const ERROR_ACCESS_DENIED: i32 = 5;
    matches!(
        e,
        trash::Error::Os {
            code: E_ACCESSDENIED | ERROR_ACCESS_DENIED,
            ..
        }
    )
}

#[cfg(not(any(target_os = "macos", windows)))]
fn is_access_denied(e: &trash::Error) -> bool {
    matches!(e, trash::Error::FileSystem { source, .. }
        if source.kind() == ErrorKind::PermissionDenied)
}

fn io_reason(e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::PermissionDenied => PERMISSION_DENIED.to_string(),
        ErrorKind::NotFound => "tidak ditemukan".to_string(),
        _ => e.to_string(),
    }
}

fn remove_permanently(p: &Path) -> std::io::Result<()> {
    let kind = p.symlink_metadata()?.file_type();
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if kind.is_symlink_dir() {
            return fs::remove_dir(p);
        }
    }
    if kind.is_dir() {
        fs::remove_dir_all(p)
    } else {
        fs::remove_file(p)
    }
}

/// Total ukuran file di `p`. Symlink tidak diikuti dan dihitung nol.
pub fn path_size(p: &Path) -> u64 {
    size_and_newest_change(p).0
}

/// [`path_size`] beserta waktu ubah terbaru di antara `p` dan semua isinya.
pub(crate) fn size_and_newest_change(p: &Path) -> (u64, Option<SystemTime>) {
    let mut size = 0;
    let mut newest = None;
    let entries = walkdir::WalkDir::new(p)
        .follow_links(false)
        .follow_root_links(false);
    for entry in entries.into_iter().flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_file() {
            size += meta.len();
        }
        newest = newest.max(meta.modified().ok());
    }
    (size, newest)
}

/// Hapus permanen dengan hak admin; memunculkan dialog elevasi OS dan menunggu
/// sampai selesai, jadi panggil dari thread latar.
///
/// Path yang dilindungi dilewati dan sisanya tetap dihapus. Error memuat semua
/// kegagalan sekaligus path yang ditolak, jadi sebagian path mungkin sudah hilang.
pub fn remove_paths_elevated(paths: &[PathBuf]) -> anyhow::Result<()> {
    elevate_with(paths, run_elevated)
}

fn elevate_with(
    paths: &[PathBuf],
    elevate: impl FnOnce(&[PathBuf]) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let (allowed, refused) = split_protected(paths);
    let mut errors = Vec::new();
    if !allowed.is_empty()
        && let Err(e) = elevate(&allowed)
    {
        errors.push(format!("{e:#}"));
    }
    if !refused.is_empty() {
        errors.push(format!("ditolak karena dilindungi: {}", refused.join("; ")));
    }
    combine(errors)
}

fn combine(errors: Vec<String>) -> anyhow::Result<()> {
    if errors.is_empty() {
        Ok(())
    } else {
        bail!(errors.join("\n"))
    }
}

fn split_protected(paths: &[PathBuf]) -> (Vec<PathBuf>, Vec<String>) {
    let mut allowed = Vec::new();
    let mut refused = Vec::new();
    for path in paths {
        match checked_target(path) {
            Ok(target) => allowed.push(target),
            Err(reason) => refused.push(format!("{} ({reason})", path.display())),
        }
    }
    (allowed, refused)
}

// Path dikirim sebagai argumen, bukan lewat file temp: isi file bisa diganti
// proses lain setelah path dicek dan sebelum dibaca dengan hak admin.

#[cfg(target_os = "macos")]
fn run_elevated(paths: &[PathBuf]) -> anyhow::Result<()> {
    let mut command = Command::new("/usr/bin/osascript");
    command
        .args(["-e", "on run argv"])
        .args([
            "-e",
            "do shell script (item 1 of argv) with administrator privileges",
        ])
        .args(["-e", "end run"])
        .arg(shell_command(paths)?);
    run(command)
}

#[cfg(target_os = "macos")]
fn shell_command(paths: &[PathBuf]) -> anyhow::Result<String> {
    let mut command = String::from("/bin/rm -rf --");
    for path in paths {
        let text = utf8(path)?;
        command.push_str(&format!(" '{}'", text.replace('\'', r"'\''")));
    }
    Ok(command)
}

#[cfg(not(any(target_os = "macos", windows)))]
fn run_elevated(paths: &[PathBuf]) -> anyhow::Result<()> {
    let mut command = Command::new("/usr/bin/pkexec");
    command.args(["/bin/rm", "-rf", "--"]).args(paths);
    run(command)
}

#[cfg(windows)]
fn run_elevated(paths: &[PathBuf]) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let powershell = powershell_path(std::env::var("SystemRoot").ok());
    let launch = format!(
        "$ErrorActionPreference='Stop'; \
        $s=[Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($env:RILSCLEANER_SCRIPT)); \
        $p=Start-Process {} -Verb RunAs -Wait -PassThru -WindowStyle Hidden \
        -ArgumentList '-NoProfile','-NonInteractive','-EncodedCommand',$s; exit $p.ExitCode",
        ps_quote(&powershell)
    );

    let quoted = paths
        .iter()
        .map(|p| utf8(p).map(ps_quote))
        .collect::<anyhow::Result<Vec<_>>>()?;
    run_batches(&ps_scripts(&quoted), |script| {
        let mut command = Command::new(&powershell);
        command
            .args(["-NoProfile", "-NonInteractive", "-Command", &launch])
            .env("RILSCLEANER_SCRIPT", script)
            .creation_flags(CREATE_NO_WINDOW);
        run(command)
    })
}

/// Jalankan semua batch walau ada yang gagal, lalu gabungkan kegagalannya.
#[cfg(any(windows, test))]
fn run_batches(
    scripts: &[String],
    mut run: impl FnMut(&str) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    combine(
        scripts
            .iter()
            .filter_map(|script| run(script).err())
            .map(|e| format!("{e:#}"))
            .collect(),
    )
}

#[cfg(any(windows, test))]
pub(crate) fn powershell_path(system_root: Option<String>) -> String {
    let root = system_root
        .filter(|root| !root.is_empty())
        .unwrap_or_else(|| r"C:\Windows".to_string());
    format!(
        r"{}\System32\WindowsPowerShell\v1.0\powershell.exe",
        root.trim_end_matches('\\')
    )
}

/// Skrip penghapus; dipecah karena baris perintah Windows maksimal 32.767
/// karakter. Folder ditelusuri sendiri agar symlink/junction tidak diikuti.
#[cfg(any(windows, test))]
fn ps_scripts(quoted: &[String]) -> Vec<String> {
    const MAX_LIST: usize = 10_000;
    const REMOVE: &str = "$ErrorActionPreference='Stop'; \
        function Hapus($p) { \
        $a=[IO.File]::GetAttributes($p); \
        $dir=$a -band [IO.FileAttributes]::Directory; \
        if ($dir -and -not ($a -band [IO.FileAttributes]::ReparsePoint)) { \
        foreach ($c in [IO.Directory]::GetFileSystemEntries($p)) { Hapus $c } }; \
        [IO.File]::SetAttributes($p, [IO.FileAttributes]::Normal); \
        if ($dir) { [IO.Directory]::Delete($p) } else { [IO.File]::Delete($p) } }; \
        $gagal=0; ";

    let mut lists: Vec<String> = Vec::new();
    for path in quoted {
        match lists.last_mut() {
            Some(list) if list.len() + path.len() < MAX_LIST => {
                list.push(',');
                list.push_str(path);
            }
            _ => lists.push(path.clone()),
        }
    }
    lists
        .iter()
        .map(|list| {
            format!(
                "{REMOVE}foreach ($p in @({list})) {{ try {{ Hapus $p }} catch {{ $gagal=1 }} }}; exit $gagal"
            )
        })
        .collect()
}

#[cfg(any(windows, test))]
fn ps_quote(s: &str) -> String {
    let mut quoted = String::from("'");
    for c in s.chars() {
        // PowerShell memperlakukan kutip melengkung seperti kutip tunggal.
        if matches!(c, '\'' | '\u{2018}'..='\u{201B}') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

#[cfg(any(target_os = "macos", windows))]
fn utf8(p: &Path) -> anyhow::Result<&str> {
    p.to_str()
        .with_context(|| format!("nama path bukan Unicode: {}", p.display()))
}

fn run(mut command: Command) -> anyhow::Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .output()
        .with_context(|| format!("tidak bisa menjalankan {program}"))?;
    if !output.status.success() {
        bail!(
            "penghapusan dengan hak admin gagal atau dibatalkan ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;

    /// Terlindung tetapi tidak ada, jadi tes tetap aman walau pengaman rusak.
    fn protected() -> PathBuf {
        let path = PathBuf::from(if cfg!(windows) {
            r"C:\Windows\rilscleaner-tidak-ada"
        } else {
            "/usr/rilscleaner-tidak-ada"
        });
        assert!(path.symlink_metadata().is_err());
        path
    }

    #[test]
    fn permanent_removes_file_and_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a.bin");
        let dir = tmp.path().join("dir");
        fs::write(&file, [0; 100]).unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("b"), [0; 20]).unwrap();
        fs::write(dir.join("sub/.hidden"), [0; 3]).unwrap();

        let report = remove_paths(&[file.clone(), dir.clone()], RemoveMode::Permanent);

        assert!(!file.exists() && !dir.exists());
        assert_eq!(report.removed, [file, dir]);
        assert_eq!(report.freed_bytes, 123);
        assert!(report.refused.is_empty() && report.failed.is_empty());
    }

    #[test]
    fn refuses_protected_but_continues() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a");
        fs::write(&file, "x").unwrap();

        let report = remove_paths(&[protected(), file.clone()], RemoveMode::Permanent);

        assert_eq!(report.refused.len(), 1);
        assert_eq!(report.refused[0].0, protected());
        assert!(!report.refused[0].1.is_empty());
        assert_eq!(report.removed, std::slice::from_ref(&file));
        assert!(!file.exists());
    }

    #[test]
    fn protected_paths_never_reach_the_remover() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a");
        fs::write(&file, "xyz").unwrap();
        let home = dirs::home_dir().unwrap();
        let calls = RefCell::new(Vec::new());

        let report = remove_with(
            &[home.clone(), protected(), "relatif".into(), file.clone()],
            |p| {
                calls.borrow_mut().push(p.to_path_buf());
                Ok(())
            },
        );

        assert_eq!(calls.into_inner(), [file]);
        assert_eq!(report.refused.len(), 3);
        assert_eq!(report.refused[0].0, home);
        assert_eq!(report.freed_bytes, 3);
    }

    #[test]
    fn remover_error_is_failed_and_frees_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a");
        fs::write(&file, "xyz").unwrap();

        let report = remove_with(std::slice::from_ref(&file), |_| Err("gagal".into()));

        assert_eq!(report.failed, [(file, "gagal".to_string())]);
        assert!(report.removed.is_empty());
        assert_eq!(report.freed_bytes, 0);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_removes_link_not_target() {
        let tmp = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let target = other.path().join("target");
        fs::write(&target, "isi").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let report = remove_paths(std::slice::from_ref(&link), RemoveMode::Permanent);

        assert_eq!(report.removed, std::slice::from_ref(&link));
        assert!(link.symlink_metadata().is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "isi");
    }

    #[cfg(unix)]
    #[test]
    fn dir_symlinks_never_delete_target_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let target = other.path().join("target");
        fs::write(&target, "isi").unwrap();
        for suffix in ["", "/", "/."] {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(other.path(), &link).unwrap();
            let mut raw = link.clone().into_os_string();
            raw.push(suffix);

            let report = remove_paths(&[raw.into()], RemoveMode::Permanent);

            assert_eq!(report.removed.len(), 1, "{suffix:?}: {report:?}");
            assert!(link.symlink_metadata().is_err(), "{suffix:?}");
            assert!(target.exists(), "{suffix:?}");
        }
        // Symlink di dalam folder yang dihapus.
        let dir = tmp.path().join("dir");
        fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(other.path(), dir.join("link")).unwrap();
        let report = remove_paths(std::slice::from_ref(&dir), RemoveMode::Permanent);
        assert_eq!(report.freed_bytes, 0);
        assert!(!dir.exists() && target.exists());
    }

    #[test]
    fn missing_path_is_failed_not_panic() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("tidak-ada");
        for mode in [RemoveMode::Permanent, RemoveMode::Trash] {
            let report = remove_paths(std::slice::from_ref(&missing), mode);
            assert_eq!(report.failed.len(), 1);
            assert_eq!(report.failed[0].0, missing);
            assert!(report.removed.is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn path_size_does_not_follow_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join("besar"), [0; 5000]).unwrap();
        fs::write(tmp.path().join("kecil"), [0; 7]).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(other.path(), &link).unwrap();

        assert_eq!(path_size(tmp.path()), 7);
        assert_eq!(path_size(&link), 0);
        assert_eq!(path_size(&tmp.path().join("tidak-ada")), 0);
    }

    #[test]
    fn elevated_refuses_protected_without_prompting() {
        let err = elevate_with(&[protected(), "relatif".into()], |paths| {
            panic!("elevasi diminta untuk {paths:?}")
        })
        .unwrap_err();
        let text = err.to_string();
        assert!(text.contains(&protected().display().to_string()), "{text}");
        assert!(text.contains("relatif"), "{text}");
        assert!(elevate_with(&[], |_| panic!("elevasi diminta")).is_ok());
    }

    #[test]
    fn elevated_failure_still_reports_refused_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a");
        let paths = [protected(), file.clone()];

        let err = elevate_with(&paths, |allowed| {
            assert_eq!(allowed, std::slice::from_ref(&file));
            anyhow::bail!("dibatalkan")
        })
        .unwrap_err();

        let text = err.to_string();
        assert!(text.contains("dibatalkan"), "{text}");
        assert!(text.contains(&protected().display().to_string()), "{text}");
    }

    #[test]
    fn failed_batch_does_not_skip_the_rest() {
        let scripts = ["a", "b", "c"].map(String::from);
        let mut ran = Vec::new();

        let err = run_batches(&scripts, |script| {
            ran.push(script.to_string());
            if script == "b" {
                Ok(())
            } else {
                anyhow::bail!("gagal-{script}")
            }
        })
        .unwrap_err();

        assert_eq!(ran, scripts);
        let text = err.to_string();
        assert!(
            text.contains("gagal-a") && text.contains("gagal-c"),
            "{text}"
        );
        assert!(run_batches(&scripts, |_| Ok(())).is_ok());
    }

    #[test]
    fn powershell_is_launched_by_absolute_path() {
        let tail = r"\System32\WindowsPowerShell\v1.0\powershell.exe";
        assert_eq!(
            powershell_path(Some(r"D:\Win".into())),
            format!(r"D:\Win{tail}")
        );
        assert_eq!(
            powershell_path(Some(r"D:\Win\".into())),
            format!(r"D:\Win{tail}")
        );
        for missing in [None, Some(String::new())] {
            assert_eq!(powershell_path(missing), format!(r"C:\Windows{tail}"));
        }
    }

    #[test]
    fn elevated_keeps_only_unprotected_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("a");
        let (allowed, refused) = split_protected(&[protected(), file.clone()]);
        assert_eq!(allowed, [file]);
        assert_eq!(refused.len(), 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn shell_command_removes_exactly_the_given_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let odd = tmp.path().join("a'b \"$(touch x)\" `c` \\ ; *\nz");
        let keep = tmp.path().join("keep");
        fs::write(&odd, "x").unwrap();
        fs::write(&keep, "x").unwrap();

        let command = shell_command(std::slice::from_ref(&odd)).unwrap();
        let status = std::process::Command::new("/bin/sh")
            .args(["-c", &command])
            .current_dir(tmp.path())
            .status()
            .unwrap();

        assert!(status.success());
        assert!(!odd.exists() && keep.exists());
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[test]
    fn powershell_quotes_cannot_be_escaped() {
        assert_eq!(ps_quote("C:/a'b"), "'C:/a''b'");
        // PowerShell juga menganggap kutip melengkung sebagai kutip tunggal.
        assert_eq!(ps_quote("a\u{2019}; $x"), "'a\u{2019}\u{2019}; $x'");
    }

    #[test]
    fn powershell_scripts_are_split_but_keep_every_path() {
        let quoted: Vec<String> = (0..100)
            .map(|i| ps_quote(&format!("C:/{i}/{}", "x".repeat(250))))
            .collect();
        let scripts = ps_scripts(&quoted);
        assert!(scripts.len() > 1);
        // Base64 dari UTF-16: 8/3 karakter per unit.
        assert!(scripts.iter().all(|s| s.len() * 8 / 3 < 32_000));
        for path in &quoted {
            assert_eq!(scripts.iter().filter(|s| s.contains(path)).count(), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn permission_denied_is_reported_for_elevation() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: geteuid tidak punya prasyarat dan tidak pernah gagal.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("dilewati: root mengabaikan izin folder, jadi tidak ada \"izin ditolak\"");
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let locked = tmp.path().join("locked");
        let file = locked.join("a");
        fs::create_dir(&locked).unwrap();
        fs::write(&file, "x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();

        let report = remove_paths(std::slice::from_ref(&file), RemoveMode::Permanent);

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(report.failed, [(file, PERMISSION_DENIED.to_string())]);
        assert_eq!(report.freed_bytes, 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_file_permission_errors_from_finder_count_as_denied() {
        let reason = |text: &str| {
            trash_reason(&trash::Error::Os {
                code: 1,
                description: format!("stderr: execution error: Finder got an error: {text}\n"),
            })
        };
        assert_eq!(reason("Izin tidak cukup. (-5000)"), PERMISSION_DENIED);
        for other in [
            "Not authorized to send Apple events to Finder. (-1743)",
            "User canceled. (-128)",
            "AppleEvent timed out. (-1712)",
            "Can't get POSIX file \"/x (-5000)/a\". (-1728)",
        ] {
            assert_ne!(reason(other), PERMISSION_DENIED, "{other}");
        }
    }
}
