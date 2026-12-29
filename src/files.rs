//! Pemindai file besar atau lama, dan proses yang sedang membuka sebuah file.

use std::collections::HashMap;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use walkdir::WalkDir;

use crate::identify::{FileKind, is_hidden, kind_of};
use crate::safety::{in_trash, is_trash_dir};

/// Ukuran minimum bawaan untuk file besar.
pub const DEFAULT_MIN_BYTES: u64 = 500 * 1024 * 1024;
/// Umur minimum bawaan untuk file lama.
pub const OLD_DEFAULT_DAYS: u32 = 180;
/// Ukuran minimum bawaan untuk file lama.
pub const OLD_DEFAULT_MIN_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BigFile {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Yang terbaru dari waktu diubah dan waktu dibaca.
    pub last_used: Option<SystemTime>,
    /// File atau foldernya tersembunyi, dihitung dari folder yang dipindai.
    pub hidden: bool,
    pub kind: FileKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanFilter {
    pub min_bytes: u64,
    /// Hanya file yang tidak dipakai selama sekian hari.
    pub older_than_days: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanResult {
    /// Terurut dari yang terbesar.
    pub files: Vec<BigFile>,
    /// Jumlah entri yang tidak bisa dibaca.
    pub skipped: usize,
}

/// Cari file di bawah `root`, termasuk yang tersembunyi, tanpa mengikuti
/// symlink atau masuk ke disk lain. `progress` menerima jumlah entri yang sudah
/// diperiksa. Bila dibatalkan, hasilnya adalah yang ditemukan sampai saat itu.
pub fn scan_large(
    root: &Path,
    filter: &ScanFilter,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> ScanResult {
    let now = SystemTime::now();
    let mut files = Vec::new();
    let (_, skipped) = walk_files(root, cancel, progress, |path, meta| {
        let size = crate::remove::disk_size(&path, meta.len());
        if size < filter.min_bytes {
            return;
        }
        let modified = meta.modified().ok();
        let last_used = modified.max(meta.accessed().ok());
        if let Some(days) = filter.older_than_days
            && !is_older_than(last_used, now, days)
        {
            return;
        }
        files.push(BigFile {
            hidden: is_hidden(&path, root),
            kind: kind_of(&path),
            path,
            size,
            modified,
            last_used,
        });
    });
    files.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    ScanResult { files, skipped }
}

/// Memanggil `on_file` untuk tiap file biasa di bawah `root` tanpa mengikuti
/// symlink, pindah ke disk lain, atau masuk ke folder Trash. Hasilnya jumlah entri yang diperiksa dan
/// jumlah yang tidak bisa dibaca.
pub(crate) fn walk_files(
    root: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
    mut on_file: impl FnMut(PathBuf, &Metadata),
) -> (u64, usize) {
    let (mut count, mut skipped) = (0u64, 0);
    if in_trash(root) {
        return (count, skipped);
    }
    let walk = WalkDir::new(root)
        .follow_links(false)
        .same_file_system(true)
        .into_iter()
        .filter_entry(|entry| !(entry.file_type().is_dir() && is_trash_dir(entry.path())));
    for entry in walk {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        count += 1;
        if count.is_multiple_of(1000) {
            progress(count);
        }
        let Ok(entry) = entry else {
            skipped += 1;
            continue;
        };
        if !entry.file_type().is_file() {
            continue;
        }
        match entry.path().symlink_metadata() {
            Ok(meta) if meta.is_file() => on_file(entry.into_path(), &meta),
            Ok(_) => {}
            Err(_) => skipped += 1,
        }
    }
    (count, skipped)
}

/// Waktu yang tidak diketahui atau di masa depan tidak dianggap lama.
fn is_older_than(last_used: Option<SystemTime>, now: SystemTime, days: u32) -> bool {
    let limit = Duration::from_secs(u64::from(days) * 24 * 60 * 60);
    last_used
        .and_then(|time| now.duration_since(time).ok())
        .is_some_and(|age| age >= limit)
}

/// Proses (PID, nama) yang sedang membuka tiap file. Hanya file yang berhasil
/// diperiksa yang ada di hasilnya; daftar kosong berarti tidak ada pembuka yang
/// terlihat, bukan jaminan file tidak dipakai.
pub fn openers(paths: &[PathBuf]) -> HashMap<PathBuf, Vec<(u32, String)>> {
    let mut found = find_openers(paths);
    for processes in found.values_mut() {
        processes.sort();
        processes.dedup_by_key(|(pid, _)| *pid);
    }
    found
}

/// File dicocokkan lewat nomor perangkat dan inode karena lsof mengubah
/// penulisan nama yang berisi huruf non-ASCII.
#[cfg(target_os = "macos")]
fn find_openers(paths: &[PathBuf]) -> HashMap<PathBuf, Vec<(u32, String)>> {
    lsof_openers("/usr/sbin/lsof", Duration::from_secs(10), paths)
}

/// Status keluar lsof tidak membedakan "tidak ada yang membuka" dari gagal,
/// jadi tiap panggilan ikut menanyakan file yang pasti sedang dibuka proses ini.
/// Tanpa jawaban itu, seluruh kelompoknya dianggap tidak diperiksa.
#[cfg(target_os = "macos")]
fn lsof_openers(
    lsof: &str,
    timeout: Duration,
    paths: &[PathBuf],
) -> HashMap<PathBuf, Vec<(u32, String)>> {
    use std::os::unix::fs::MetadataExt;

    let mut found: HashMap<PathBuf, Vec<(u32, String)>> = HashMap::new();
    let Ok(witness) = std::env::current_exe() else {
        return found;
    };
    let (Some(witness_name), Ok(witness_file)) = (witness.to_str(), std::fs::File::open(&witness))
    else {
        return found;
    };
    let Ok(witness_id) = witness_file.metadata().map(|m| (m.dev(), m.ino())) else {
        return found;
    };
    let mut by_id: HashMap<(u64, u64), Vec<&PathBuf>> = HashMap::new();
    let mut names = Vec::new();
    for path in paths {
        if let (Some(name), Ok(meta)) = (path.to_str(), path.metadata()) {
            by_id
                .entry((meta.dev(), meta.ino()))
                .or_default()
                .push(path);
            names.push((name, path));
        }
    }
    for batch in names.chunks(200) {
        let mut args = vec!["-nPw", "+c0", "-FpcDi", "-f", "--"];
        args.push(witness_name);
        args.extend(batch.iter().map(|(name, _)| *name));
        // lsof keluar dengan status gagal bila salah satu file tidak dibuka
        // siapa pun, padahal keluaran untuk file lain tetap benar.
        let output = crate::util::output_with_status(lsof, &args, timeout);
        let Some((_, output)) = output else {
            continue;
        };
        let open = parse_lsof(&output);
        let me = std::process::id();
        if !open
            .iter()
            .any(|(id, pid, _)| *id == witness_id && *pid == me)
        {
            continue;
        }
        for (_, path) in batch {
            found.entry(path.to_path_buf()).or_default();
        }
        for (id, pid, name) in open {
            for path in by_id.get(&id).into_iter().flatten() {
                let processes = found.entry(path.to_path_buf()).or_default();
                processes.push((pid, name.clone()));
            }
        }
    }
    found
}

/// Keluaran `lsof -FpcDi`: `p<pid>`, `c<nama>`, lalu per file `f<fd>`,
/// `D0x<perangkat>`, dan `i<inode>`.
#[cfg(target_os = "macos")]
fn parse_lsof(output: &str) -> Vec<((u64, u64), u32, String)> {
    let (mut pid, mut name, mut device) = (None, "", None);
    let mut open = Vec::new();
    for line in output.lines() {
        let Some((field, value)) = line.split_at_checked(1) else {
            continue;
        };
        match field {
            "p" => (pid, name, device) = (value.parse().ok(), "", None),
            "c" => name = value,
            "f" => device = None,
            "D" => device = u64::from_str_radix(value.trim_start_matches("0x"), 16).ok(),
            "i" => {
                if let (Some(pid), Some(device), Ok(inode)) = (pid, device, value.parse()) {
                    open.push(((device, inode), pid, name.to_owned()));
                }
            }
            _ => {}
        }
    }
    open
}

#[cfg(not(any(target_os = "macos", windows)))]
fn find_openers(paths: &[PathBuf]) -> HashMap<PathBuf, Vec<(u32, String)>> {
    // Tautan di /proc/<pid>/fd selalu berisi path asli tanpa symlink.
    let mut by_real_path: HashMap<PathBuf, Vec<&PathBuf>> = HashMap::new();
    for path in paths {
        if let Ok(real) = path.canonicalize() {
            by_real_path.entry(real).or_default().push(path);
        }
    }
    let mut found: HashMap<PathBuf, Vec<(u32, String)>> = HashMap::new();
    if by_real_path.is_empty() {
        return found;
    }
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return found;
    };
    // Satu saja proses yang isinya tidak terbaca bisa jadi pembukanya.
    let mut complete = true;
    for process in processes.flatten() {
        let Some(pid) = process.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let fds = match std::fs::read_dir(process.path().join("fd")) {
            Ok(fds) => fds,
            Err(e) => {
                complete &= process_ended(&e);
                continue;
            }
        };
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            for path in by_real_path.get(&target).into_iter().flatten() {
                let name = std::fs::read_to_string(process.path().join("comm"));
                let name = name.unwrap_or_default().trim_end().to_owned();
                let processes = found.entry(path.to_path_buf()).or_default();
                processes.push((pid, name));
            }
        }
    }
    if complete {
        for path in by_real_path.values().flatten() {
            found.entry(path.to_path_buf()).or_default();
        }
    }
    found
}

/// Proses yang berakhir selagi dibaca tidak membuka apa pun lagi.
#[cfg(not(any(target_os = "macos", windows)))]
fn process_ended(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH)
}

/// Restart Manager hanya memberi daftar per sesi, bukan per file, jadi tiap
/// file memakai sesinya sendiri.
#[cfg(windows)]
fn find_openers(paths: &[PathBuf]) -> HashMap<PathBuf, Vec<(u32, String)>> {
    paths
        .iter()
        .filter_map(|path| Some((path.clone(), restart_manager_users(path)?)))
        .collect()
}

#[cfg(windows)]
fn restart_manager_users(path: &Path) -> Option<Vec<(u32, String)>> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::RestartManager::{
        CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
        RmStartSession,
    };

    struct Session(u32);
    impl Drop for Session {
        fn drop(&mut self) {
            unsafe { RmEndSession(self.0) };
        }
    }

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    let mut handle = 0;
    if unsafe { RmStartSession(&mut handle, 0, key.as_mut_ptr()) } != ERROR_SUCCESS {
        return None;
    }
    let session = Session(handle);
    let files = [wide.as_ptr()];
    let registered =
        unsafe { RmRegisterResources(session.0, 1, files.as_ptr(), 0, null(), 0, null()) };
    if registered != ERROR_SUCCESS {
        return None;
    }

    let mut processes: Vec<RM_PROCESS_INFO> = Vec::new();
    // Jumlah proses bisa bertambah di antara dua panggilan.
    for _ in 0..5 {
        let (mut needed, mut reasons) = (0, 0);
        let mut count = processes.len() as u32;
        let buffer = if processes.is_empty() {
            null_mut()
        } else {
            processes.as_mut_ptr()
        };
        let status = unsafe { RmGetList(session.0, &mut needed, &mut count, buffer, &mut reasons) };
        match status {
            ERROR_SUCCESS => {
                processes.truncate(count as usize);
                let users = processes.iter().map(|process| {
                    let name = &process.strAppName;
                    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
                    let name = String::from_utf16_lossy(&name[..end]);
                    (process.Process.dwProcessId, name)
                });
                return Some(users.collect());
            }
            ERROR_MORE_DATA => {
                processes.resize_with(needed as usize, RM_PROCESS_INFO::default);
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs::{self, File, FileTimes};

    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    /// File berisi `size` byte nyata; file sparse sengaja tidak dihitung.
    fn filled(path: &Path, size: u64) -> File {
        use std::io::Write;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = File::create(path).unwrap();
        file.write_all(&vec![7; size as usize]).unwrap();
        file
    }

    fn set_age(file: &File, modified_days: u32, accessed_days: u32) {
        let now = SystemTime::now();
        let times = FileTimes::new()
            .set_modified(now - DAY * modified_days)
            .set_accessed(now - DAY * accessed_days);
        file.set_times(times).unwrap();
    }

    fn scan(root: &Path, older_than_days: Option<u32>) -> ScanResult {
        let filter = ScanFilter {
            min_bytes: MB,
            older_than_days,
        };
        scan_large(root, &filter, &AtomicBool::new(false), &|_| {})
    }

    fn paths(result: &ScanResult) -> Vec<&Path> {
        result.files.iter().map(|f| f.path.as_path()).collect()
    }

    #[cfg(unix)]
    #[test]
    fn sparse_file_is_not_large() {
        let dir = tempfile::tempdir().unwrap();
        File::create(dir.path().join("vm.img"))
            .unwrap()
            .set_len(1 << 30)
            .unwrap();
        let found = scan(dir.path(), None);
        assert!(found.files.is_empty(), "{:?}", found.files);
    }

    #[test]
    fn finds_and_sorts_large() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("a.bin"), dir.path().join("sub/b.bin"));
        filled(&one, MB);
        filled(&two, 2 * MB);
        filled(&dir.path().join("kecil.bin"), 10 * KB);

        let result = scan(dir.path(), None);
        assert_eq!(paths(&result), [two, one]);
        assert_eq!(result.files[0].size, 2 * MB);
        assert_eq!(result.files[1].size, MB);
        assert_eq!(result.skipped, 0);
    }

    #[test]
    fn finds_hidden_files() {
        let dir = tempfile::tempdir().unwrap();
        let (in_dir, dotfile) = (dir.path().join(".cache/a"), dir.path().join(".b"));
        filled(&in_dir, 2 * MB);
        filled(&dotfile, MB);
        assert_eq!(paths(&scan(dir.path(), None)), [in_dir, dotfile]);
    }

    #[test]
    fn marks_hidden_and_kind() {
        let dir = tempfile::tempdir().unwrap();
        filled(&dir.path().join(".cache/a.mp4"), 2 * MB);
        filled(&dir.path().join("target/b"), MB);
        let files = scan(dir.path(), None).files;
        let marks: Vec<_> = files.iter().map(|f| (f.hidden, f.kind)).collect();
        assert_eq!(
            marks,
            [(true, FileKind::Video), (false, FileKind::BuildArtifact)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_symlinks() {
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("besar.bin");
        filled(&target, 2 * MB);
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("dir")).unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("file")).unwrap();
        std::os::unix::fs::symlink(dir.path(), dir.path().join("putaran")).unwrap();
        assert_eq!(scan(dir.path(), None), ScanResult::default());
    }

    #[cfg(unix)]
    #[test]
    fn skips_unreadable_dirs() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return; // root bisa membaca semua folder
        }
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("a-terkunci");
        filled(&locked.join("x.bin"), 2 * MB);
        let readable = dir.path().join("b.bin");
        filled(&readable, 2 * MB);

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let result = scan(dir.path(), None);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();

        assert!(result.skipped >= 1);
        assert_eq!(paths(&result), [readable]);
    }

    #[test]
    fn missing_root_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let result = scan(&dir.path().join("tidak-ada"), None);
        assert_eq!((result.files.len(), result.skipped), (0, 1));
    }

    #[test]
    fn older_than_filters_recent() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("lama.bin");
        set_age(&filled(&old, 2 * MB), 200, 200);
        filled(&dir.path().join("baru.bin"), 2 * MB);

        assert_eq!(paths(&scan(dir.path(), Some(180))), [old]);
        assert_eq!(scan(dir.path(), None).files.len(), 2);
    }

    /// Salah satu saja yang baru sudah berarti file masih dipakai.
    #[test]
    fn last_used_is_latest_of_modified_and_accessed() {
        let dir = tempfile::tempdir().unwrap();
        set_age(&filled(&dir.path().join("dibaca"), 2 * MB), 200, 10);
        set_age(&filled(&dir.path().join("diubah"), 2 * MB), 10, 200);

        assert!(scan(dir.path(), Some(180)).files.is_empty());
        for file in scan(dir.path(), None).files {
            let age = file.last_used.unwrap().elapsed().unwrap();
            assert!(age >= DAY * 10 && age < DAY * 11, "{file:?}");
        }
    }

    #[test]
    fn cancel_stops_early() {
        let dir = tempfile::tempdir().unwrap();
        filled(&dir.path().join("a.bin"), 2 * MB);
        let filter = ScanFilter {
            min_bytes: MB,
            older_than_days: None,
        };
        let result = scan_large(dir.path(), &filter, &AtomicBool::new(true), &|_| {});
        assert!(result.files.is_empty());
    }

    #[test]
    fn reports_progress_every_1000_entries() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..1000 {
            File::create(dir.path().join(i.to_string())).unwrap();
        }
        let filter = ScanFilter {
            min_bytes: MB,
            older_than_days: None,
        };
        let seen = RefCell::new(Vec::new());
        scan_large(dir.path(), &filter, &AtomicBool::new(false), &|n| {
            seen.borrow_mut().push(n)
        });
        assert_eq!(*seen.borrow(), [1000]);
    }

    /// File yang tertutup atau tidak ada di daftar yang sama tidak boleh
    /// menyembunyikan pembuka file lain.
    #[cfg(unix)]
    #[test]
    fn openers_sees_own_open_file() {
        let dir = tempfile::tempdir().unwrap();
        let (open, closed) = (dir.path().join("é buka.bin"), dir.path().join("tutup.bin"));
        let _first = filled(&open, KB);
        let _second = File::open(&open).unwrap();
        drop(filled(&closed, KB));

        let found = openers(&[closed.clone(), open.clone(), dir.path().join("tidak-ada")]);
        // Yang tidak ada tidak pernah dianggap sudah diperiksa.
        assert!(found.keys().all(|path| [&open, &closed].contains(&path)));
        assert!(found.get(&closed).is_none_or(Vec::is_empty));
        let pids: Vec<u32> = found[&open].iter().map(|(pid, _)| *pid).collect();
        assert_eq!(pids, [std::process::id()]);
        assert!(!found[&open][0].1.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn failed_or_hung_lsof_checks_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, "x").unwrap();
        let hung = dir.path().join("lsof");
        std::fs::write(&hung, "#!/bin/sh\nsleep 5\n").unwrap();
        std::fs::set_permissions(&hung, std::fs::Permissions::from_mode(0o700)).unwrap();
        let check = |lsof: &str, limit| {
            lsof_openers(
                lsof,
                Duration::from_millis(limit),
                std::slice::from_ref(&file),
            )
        };
        for lsof in [
            "/tidak/ada",
            "/usr/bin/false",
            "/usr/bin/true",
            hung.to_str().unwrap(),
        ] {
            assert!(check(lsof, 300).is_empty(), "{lsof}");
        }
        // Berhasil, tanpa pembuka.
        assert_eq!(check("/usr/sbin/lsof", 10_000)[&file], []);
    }

    #[test]
    fn openers_of_nothing_is_empty() {
        assert!(openers(&[]).is_empty());
    }
}
