//! Aturan lindung: path dan proses yang tidak boleh dihapus atau dihentikan.

use std::path::{Component, Path, PathBuf};

const SYSTEM: &str = "folder sistem";

/// Folder ini beserta seluruh isinya dilindungi.
const PROTECTED_TREES: &[&str] = &[
    "/System",
    "/usr",
    "/bin",
    "/sbin",
    "/etc",
    "/private/etc", // tujuan asli /etc di macOS
    "/boot",
    "/proc",
    "/sys",
    "/dev",
    "/Library/Apple",
    "C:/Windows",
    "C:/Program Files/WindowsApps",
];

/// Hanya foldernya sendiri yang dilindungi; isinya tetap boleh dihapus.
const PROTECTED_EXACT: &[&str] = &[
    "/Applications",
    "/Library",
    "/opt",
    "/var",
    "/lib",
    "/lib64",
    "/private",
    "/private/var",
    "C:/ProgramData",
    "C:/Program Files",
    "C:/Program Files (x86)",
    "C:/Users",
];

/// Isinya boleh dihapus, foldernya sendiri tidak.
const USR_LOCAL: &str = "/usr/local";

const HOME_CHILDREN: &[&str] = &[
    "Library",
    "Documents",
    "Desktop",
    "Downloads",
    "Pictures",
    "Music",
    "Movies",
    "Videos",
    "AppData",
    ".config",
    ".local",
    ".cache",
];

const PROTECTED_PROCESSES: &[&str] = &[
    "kernel_task",
    "launchd",
    "WindowServer",
    "loginwindow",
    "systemd",
    "init",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "smss.exe",
    "explorer.exe",
    "dwm.exe",
    "Xorg",
    "gnome-shell",
    "kwin_x11",
    "kwin_wayland",
    "svchost.exe",
    "plasmashell",
    "sway",
    "Xwayland",
    "gdm",
    "sddm",
    "dbus-daemon",
    "systemd-logind",
];

/// `Some(alasan)` bila `p` tidak boleh dihapus.
///
/// Path diperiksa dalam bentuk tertulis dan bentuk asli (canonical). Symlink
/// di komponen terakhir tidak diikuti, karena yang dihapus hanya link-nya,
/// kecuali path diakhiri pemisah atau "/." sehingga targetnya ikut diperiksa.
/// Path relatif, atau berisi `..` yang tidak bisa diuraikan, ditolak.
pub fn is_protected_path(p: &Path) -> Option<&'static str> {
    if !p.is_absolute() {
        return Some("path tidak absolut");
    }
    let Some(home) = dirs::home_dir() else {
        return Some("folder home tidak diketahui");
    };
    let real = resolve(p);
    if real.is_none() && p.components().any(|c| c == Component::ParentDir) {
        return Some("path berisi \"..\" yang tidak bisa diuraikan");
    }
    let real_home = home.canonicalize().unwrap_or_else(|_| home.clone());
    // "link/" dan "link/." membuat penghapusan mengikuti symlink ke targetnya.
    let followed = if follows_final_link(p) {
        p.canonicalize().ok()
    } else {
        None
    };
    let paths = [Some(p.to_path_buf()), real, followed];
    paths.iter().flatten().find_map(|path| {
        [&home, &real_home]
            .iter()
            .find_map(|h| check(&normalize(path), &normalize(h)))
    })
}

/// Apakah penulisan `p` ("link/" atau "link/.") membuat symlink di komponen
/// terakhir diikuti.
pub(crate) fn follows_final_link(p: &Path) -> bool {
    let raw = p.as_os_str().as_encoded_bytes();
    let separator = |b: &u8| *b == b'/' || (cfg!(windows) && *b == b'\\');
    let raw = raw.strip_suffix(b".").unwrap_or(raw);
    raw.last().is_some_and(separator)
}

/// Bentuk asli `p` tanpa mengikuti symlink di komponen terakhir.
pub(crate) fn resolve(p: &Path) -> Option<PathBuf> {
    // `components()` membuang "/" di akhir yang akan membuat symlink diikuti.
    let p: PathBuf = p.components().collect();
    if p.symlink_metadata().ok()?.is_symlink() {
        Some(p.parent()?.canonicalize().ok()?.join(p.file_name()?))
    } else {
        p.canonicalize().ok()
    }
}

/// Samakan bentuk path: pemisah "/", tanpa awalan verbatim Windows, tanpa "/"
/// berlebih, dan huruf kecil di OS yang tidak membedakan besar-kecil huruf.
pub(crate) fn normalize(p: &Path) -> String {
    let mut s = p.to_string_lossy().into_owned();
    if cfg!(windows) {
        s = s.replace('\\', "/");
        if let Some(rest) = s.strip_prefix("//?/UNC/") {
            s = format!("//{rest}");
        } else if let Some(rest) = s.strip_prefix("//?/") {
            s = rest.to_string();
        }
    }
    let unc = if cfg!(windows) && s.starts_with("//") {
        "/"
    } else {
        ""
    };
    let parts: Vec<&str> = s
        .split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .collect();
    let root = if s.starts_with('/') { "/" } else { "" };
    fold(&format!("{unc}{root}{}", parts.join("/")))
}

fn fold(s: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

/// `dir` sendiri adalah folder Trash, di home atau di disk mana pun.
pub(crate) fn is_trash_dir(dir: &Path) -> bool {
    let named = |path: Option<&Path>, name: &str| {
        path.and_then(Path::file_name)
            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name))
    };
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let name = name.to_ascii_lowercase();
    match name.strip_prefix(".trash-") {
        // `.Trash-<uid>` di disk lain (Linux).
        Some(uid) => !uid.is_empty() && uid.bytes().all(|b| b.is_ascii_digit()),
        None if name == "trash" => {
            let share = dir.parent();
            named(share, "share") && named(share.and_then(Path::parent), ".local")
                || cfg!(target_os = "linux")
                    && dirs::data_dir().is_some_and(|data| data.join("Trash") == dir)
        }
        None => matches!(&*name, ".trash" | ".trashes" | "$recycle.bin"),
    }
}

/// `path` adalah folder Trash atau berada di dalamnya, juga lewat symlink.
pub(crate) fn in_trash(path: &Path) -> bool {
    let real = path.canonicalize().ok();
    path.ancestors()
        .chain(real.iter().flat_map(|real| real.ancestors()))
        .any(is_trash_dir)
}

/// `path` berada di dalam `dir` (tidak termasuk `dir` itu sendiri).
pub(crate) fn inside(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir.trim_end_matches('/'))
        .is_some_and(|rest| rest.len() > 1 && rest.starts_with('/'))
}

/// Aturan murni atas path dan home yang sudah dinormalkan.
fn check(path: &str, home: &str) -> Option<&'static str> {
    let drive_root = path.len() == 2 && path.ends_with(':');
    let share_root = path
        .strip_prefix("//")
        .is_some_and(|rest| rest.split('/').count() <= 2);
    if path == "/" || path.is_empty() || drive_root || share_root {
        return Some("root drive");
    }
    if path == home {
        return Some("folder home");
    }
    // Menghapus induknya berarti ikut menghapus isi yang dilindungi.
    if inside(home, path) {
        return Some("berisi folder home");
    }
    if HOME_CHILDREN
        .iter()
        .any(|c| path == format!("{}/{}", home.trim_end_matches('/'), fold(c)))
    {
        return Some("folder standar di home");
    }
    let usr_local = fold(USR_LOCAL);
    if path == usr_local {
        return Some(SYSTEM);
    }
    if inside(path, &usr_local) {
        return None;
    }
    if PROTECTED_EXACT.iter().any(|d| path == fold(d)) {
        return Some(SYSTEM);
    }
    PROTECTED_TREES.iter().map(|t| fold(t)).find_map(|tree| {
        if path == tree || inside(path, &tree) {
            Some(SYSTEM)
        } else if inside(&tree, path) {
            Some("berisi folder sistem")
        } else {
            None
        }
    })
}

/// `Some(alasan)` bila proses tidak boleh dihentikan.
pub fn is_protected_process(pid: u32, name: &str) -> Option<&'static str> {
    if matches!(pid, 0 | 1 | 4) {
        Some("proses inti sistem")
    } else if pid == std::process::id() {
        Some("RilsCleaner sendiri")
    } else if PROTECTED_PROCESSES
        .iter()
        .any(|p| p.eq_ignore_ascii_case(name))
    {
        Some("proses inti sistem")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn recognizes_trash_folders_on_any_volume() {
        for path in [
            "/Users/a/.Trash/x/a.bin",
            "/home/a/.local/share/Trash/files/a.bin",
            "/Volumes/Data/.Trashes/501/a.bin",
            "/media/usb/.Trash-1000/files/a.bin",
            "D:/$Recycle.Bin/S-1-5/a.bin",
            "D:/$RECYCLE.BIN/a.bin",
        ] {
            assert!(in_trash(Path::new(path)), "{path}");
        }
        for path in [
            "/Users/a/Documents/a.bin",
            "/Users/a/Trash/a.bin",
            "/Users/a/.Trash-lama/a.bin",
            "/Users/a/.trashed/a.bin",
        ] {
            assert!(!in_trash(Path::new(path)), "{path}");
        }
    }

    fn home() -> std::path::PathBuf {
        dirs::home_dir().unwrap()
    }

    #[test]
    fn protects_home_root_and_standard_home_children() {
        assert!(is_protected_path(&home()).is_some());
        assert!(is_protected_path(Path::new("/")).is_some());
        assert!(is_protected_path(&home().join("Library")).is_some());
        assert!(is_protected_path(&home().join("Library/Caches/foo")).is_none());
        assert!(is_protected_path(&home().join("Downloads/.hidden.bin")).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn protects_system_folders_but_not_usr_local_contents() {
        assert!(is_protected_path(Path::new("/usr/bin")).is_some());
        assert!(is_protected_path(Path::new("/etc/hosts")).is_some());
        assert!(is_protected_path(Path::new("/usr/local/lib/foo")).is_none());
        assert!(is_protected_path(Path::new("/usr/local")).is_some());
        assert!(is_protected_path(Path::new("/usrdata/x")).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn protects_windows_folder() {
        assert!(is_protected_path(Path::new(r"C:\Windows\System32")).is_some());
    }

    #[test]
    fn protects_folders_that_contain_protected_ones() {
        for dir in home().ancestors().skip(1) {
            assert!(is_protected_path(dir).is_some(), "{dir:?}");
        }
    }

    #[test]
    fn rejects_relative_and_dotdot_paths_that_cannot_be_resolved() {
        assert!(is_protected_path(Path::new("")).is_some());
        assert!(is_protected_path(Path::new("tidak/ada")).is_some());
        assert!(is_protected_path(&home().join("tidak-ada-xyz/../..")).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_is_judged_as_the_link_but_paths_through_it_as_the_target() {
        let link = std::env::temp_dir().join(format!("rilscleaner-link-{}", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink("/usr", &link).unwrap();
        let itself = is_protected_path(&link);
        let through = is_protected_path(&link.join("bin"));
        std::fs::remove_file(&link).unwrap();
        assert!(itself.is_none());
        assert!(through.is_some());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ignores_case_on_macos() {
        assert!(is_protected_path(Path::new("/SYSTEM/Library")).is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn respects_case_on_linux() {
        assert!(is_protected_path(Path::new("/usr/share")).is_some());
        assert!(is_protected_path(Path::new("/USR/share")).is_none());
    }

    #[test]
    fn windows_rules_apply_to_normalized_paths() {
        // `fold` seperti di `normalize`: huruf kecil hanya di macOS/Windows.
        let home = fold("C:/Users/a");
        for p in [
            "C:",
            "C:/Windows/System32",
            "C:/Program Files",
            "C:/Program Files/WindowsApps/x",
            "C:/Users",
            "C:/Users/a/AppData",
            "//server/share",
        ] {
            assert!(check(&fold(p), &home).is_some(), "{p}");
        }
        assert!(check(&fold("C:/Users/a/AppData/Local/Temp/x"), &home).is_none());
        assert!(check(&fold("C:/Program Files/Foo"), &home).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_with_trailing_separator_is_judged_by_its_target() {
        let link = std::env::temp_dir().join(format!("rilscleaner-slash-{}", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(home(), &link).unwrap();
        let results: Vec<_> = ["/", "//", "/.", "/./"]
            .iter()
            .map(|suffix| {
                let mut raw = link.clone().into_os_string();
                raw.push(suffix);
                (*suffix, is_protected_path(Path::new(&raw)))
            })
            .collect();
        std::fs::remove_file(&link).unwrap();
        for (suffix, result) in results {
            assert!(result.is_some(), "{suffix}");
        }
    }

    #[test]
    fn protects_shared_folders_exactly_but_not_their_children() {
        let home = fold("/home/a");
        for (dir, child) in [
            ("/Applications", "/Applications/Foo.app"),
            ("/Library", "/Library/Foo"),
            ("/opt", "/opt/foo"),
            ("/var", "/var/folders/x"),
            ("/lib", "/lib/foo"),
            ("/lib64", "/lib64/foo"),
            ("/private", "/private/tmp/x"),
            ("/private/var", "/private/var/folders/x"),
            ("C:/ProgramData", "C:/ProgramData/Foo"),
            ("C:/Program Files", "C:/Program Files/Foo"),
            ("C:/Program Files (x86)", "C:/Program Files (x86)/Foo"),
            ("C:/Users", "C:/Users/Public"),
        ] {
            assert!(check(&fold(dir), &home).is_some(), "{dir}");
            assert!(check(&fold(child), &home).is_none(), "{child}");
        }
    }

    #[test]
    fn protects_core_processes_and_itself() {
        assert!(is_protected_process(0, "x").is_some());
        assert!(is_protected_process(1, "launchd").is_some());
        assert!(is_protected_process(4, "System").is_some());
        assert!(is_protected_process(std::process::id(), "rilscleaner").is_some());
        assert!(is_protected_process(4242, "WindowServer").is_some());
        assert!(is_protected_process(4242, "Explorer.EXE").is_some());
        for name in [
            "svchost.exe",
            "plasmashell",
            "sway",
            "Xwayland",
            "gdm",
            "sddm",
            "dbus-daemon",
            "systemd-logind",
        ] {
            assert!(is_protected_process(4242, name).is_some(), "{name}");
        }
        assert!(is_protected_process(4242, "node").is_none());
    }
}
