//! Perlindungan data aplikasi di macOS (TCC). Folder seperti
//! `~/Library/Containers` hanya bisa dihapus aplikasi yang diberi Full Disk
//! Access; hak admin tidak membantu.

use std::fs;
use std::io;
use std::path::Path;

/// Alasan di `RemoveReport::failed` bila macOS menolak karena perlindungan data
/// aplikasi. Berbeda dari `PERMISSION_DENIED`: mencoba lagi sebagai admin sia-sia.
pub const MACOS_PROTECTED: &str = "dilindungi macOS — beri RilsCleaner Full Disk Access";

const EPERM: i32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullDiskAccess {
    Granted,
    Denied,
    /// Tidak bisa dipastikan, atau bukan macOS.
    Unknown,
}

/// Murah dan tidak memunculkan dialog izin: yang dicoba dibuka hanya file yang
/// dijaga Full Disk Access, bukan container (membukanya memicu pertanyaan izin).
pub fn full_disk_access() -> FullDiskAccess {
    if !cfg!(target_os = "macos") {
        return FullDiskAccess::Unknown;
    }
    let tcc = "Library/Application Support/com.apple.TCC/TCC.db";
    let home = dirs::home_dir();
    let files = home
        .iter()
        .map(|h| h.join(tcc))
        .chain([Path::new("/").join(tcc)])
        .map(|p| fs::File::open(p).map(drop));
    let folders = home
        .iter()
        .map(|h| h.join("Library/Safari"))
        .map(|p| fs::read_dir(p).map(drop));
    access_from(files.chain(folders))
}

/// Percobaan pertama yang memberi kepastian menentukan. File yang tidak ada atau
/// ditolak izin file biasa (EACCES) tidak berarti apa-apa.
fn access_from(probes: impl IntoIterator<Item = io::Result<()>>) -> FullDiskAccess {
    for probe in probes {
        match probe {
            Ok(()) => return FullDiskAccess::Granted,
            Err(e) if e.raw_os_error() == Some(EPERM) => return FullDiskAccess::Denied,
            Err(_) => {}
        }
    }
    FullDiskAccess::Unknown
}

/// `path` berada di folder data aplikasi yang penghapusannya butuh Full Disk
/// Access.
pub fn is_app_data(path: &Path) -> bool {
    in_library(path, &["Containers", "Group Containers"])
}

/// Di sini "Operation not permitted" berarti perlindungan macOS, bukan
/// kepemilikan file.
pub fn is_privacy_protected(path: &Path) -> bool {
    const FOLDERS: &[&str] = &[
        "Application Scripts",
        "Calendars",
        "Cookies",
        "Daemon Containers",
        "HomeKit",
        "Mail",
        "Messages",
        "Safari",
        "Suggestions",
    ];
    is_app_data(path) || in_library(path, FOLDERS)
}

fn in_library(path: &Path, folders: &[&str]) -> bool {
    let names: Vec<_> = path.components().map(|c| c.as_os_str()).collect();
    cfg!(target_os = "macos")
        && names
            .windows(2)
            .any(|pair| pair[0] == "Library" && folders.iter().any(|f| pair[1] == *f))
}

/// Apakah kesalahan ini penolakan perlindungan macOS atas `path`.
pub(crate) fn is_blocked(path: &Path, e: &io::Error) -> bool {
    e.raw_os_error() == Some(EPERM) && is_privacy_protected(path)
}

/// Peringatan sebelum menghapus `paths`; `None` bila tidak ada data aplikasi di
/// dalamnya atau aksesnya tidak diketahui kurang.
pub fn delete_warning<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
    access: FullDiskAccess,
) -> Option<String> {
    let count = paths.into_iter().filter(|p| is_app_data(p)).count();
    (count > 0 && access == FullDiskAccess::Denied).then(|| {
        format!(
            "{count} item adalah data aplikasi yang dilindungi macOS. Tanpa Full Disk Access, \
             penghapusannya akan ditolak, juga dengan kata sandi admin. Aktifkan RilsCleaner di \
             Pengaturan Sistem → Privasi & Keamanan → Full Disk Access, lalu buka ulang \
             RilsCleaner."
        )
    })
}

/// Buka halaman Full Disk Access di Pengaturan Sistem.
pub(crate) fn open_settings() {
    #[cfg(target_os = "macos")]
    {
        let mut command = std::process::Command::new("/usr/bin/open");
        command.arg("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles");
        // Ditunggu di thread lain agar tidak menjadi zombie.
        std::thread::spawn(move || command.status());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_result_needs_a_certain_answer() {
        let error = |code| Err(io::Error::from_raw_os_error(code));
        let missing = || Err(io::Error::from(io::ErrorKind::NotFound));
        assert_eq!(access_from([missing(), Ok(())]), FullDiskAccess::Granted);
        assert_eq!(
            access_from([missing(), error(EPERM), Ok(())]),
            FullDiskAccess::Denied
        );
        // 13 = EACCES
        assert_eq!(access_from([missing(), error(13)]), FullDiskAccess::Unknown);
        assert_eq!(access_from([]), FullDiskAccess::Unknown);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_app_data_without_access_is_warned_about() {
        let data = Path::new("/Users/x/Library/Group Containers/T.com.foo.Bar");
        let cache = Path::new("/Users/x/Library/Caches/com.foo.Bar");
        let scripts = Path::new("/Users/x/Library/Application Scripts/com.foo.Bar");
        let fake = Path::new("/Users/x/Containers/com.foo.Bar");
        assert!(is_app_data(data) && is_privacy_protected(data));
        assert!(!is_app_data(scripts) && is_privacy_protected(scripts));
        assert!(!is_privacy_protected(cache) && !is_privacy_protected(fake));
        let warning = delete_warning([data, cache], FullDiskAccess::Denied).unwrap();
        assert!(warning.starts_with("1 item"), "{warning}");
        assert!(delete_warning([cache, scripts], FullDiskAccess::Denied).is_none());
        for access in [FullDiskAccess::Granted, FullDiskAccess::Unknown] {
            assert!(delete_warning([data], access).is_none());
        }
    }
}
