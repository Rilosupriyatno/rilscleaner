//! Pencari file dengan isi yang sama persis.

use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata};
use std::hash::Hash;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::SystemTime;

use crate::files::walk_files;
use crate::safety::{follows_final_link, in_trash, normalize, resolve};

/// Bagian awal file yang dibandingkan lebih dulu, sekaligus besar sekali baca.
const PREFIX_BYTES: usize = 64 * 1024;

/// File berbeda yang isinya sama persis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DupeGroup {
    /// Ukuran satu salinan.
    pub size: u64,
    /// BLAKE3 dari isi file, dalam heksadesimal.
    pub hash: String,
    /// Terurut dari yang paling lama tidak diubah.
    pub files: Vec<PathBuf>,
}

impl DupeGroup {
    /// Ruang yang kembali bila hanya satu salinan disisakan.
    fn wasted(&self) -> u64 {
        self.size * (self.files.len() as u64 - 1)
    }
}

struct Candidate {
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
}

/// Mencari file berisi sama yang ukurannya minimal `min_bytes`, terurut dari
/// yang paling banyak membuang ruang. File kosong, symlink, hardlink ke file
/// yang sama, file yang hanya ada di cloud, dan yang tidak bisa dibaca
/// diabaikan.
///
/// `progress` menerima jumlah langkah yang terus naik: entri yang diperiksa,
/// lalu file yang dibaca. Bila dibatalkan, hanya grup yang isinya sudah selesai
/// dibandingkan yang dikembalikan.
pub fn find_duplicates(
    root: &Path,
    min_bytes: u64,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Vec<DupeGroup> {
    let mut files = Vec::new();
    let (mut steps, _) = walk_files(root, cancel, progress, |path, meta| {
        if meta.len() >= min_bytes.max(1) && !is_cloud_only(meta) {
            files.push(Candidate {
                path,
                size: meta.len(),
                modified: meta.modified().ok(),
            });
        }
    });
    let mut step = || {
        steps += 1;
        progress(steps);
    };

    // Yang dibaca hanya file yang masih mungkin punya kembaran.
    let same_size = groups_by_key(files.into_iter().map(|file| (file.size, file)));
    let same_size = same_size
        .into_iter()
        .map(|(_, files)| one_per_file_id(files));
    let candidates = same_size
        .filter(|files| files.len() > 1)
        .flatten()
        .collect();
    let prefixes = hash_all(candidates, PREFIX_BYTES as u64, cancel, &mut step);
    let (mut hashed, mut unfinished) = (Vec::new(), Vec::new());
    for ((size, hash), files) in groups_by_key(prefixes) {
        if size <= PREFIX_BYTES as u64 {
            hashed.push(((size, hash), files));
        } else {
            unfinished.extend(files);
        }
    }
    hashed.extend(groups_by_key(hash_all(
        unfinished,
        u64::MAX,
        cancel,
        &mut step,
    )));

    let groups = hashed.into_iter().map(|((size, hash), mut files)| {
        files.sort_by(|a, b| (a.modified, &a.path).cmp(&(b.modified, &b.path)));
        DupeGroup {
            size,
            hash: hash.to_hex().to_string(),
            files: files.into_iter().map(|file| file.path).collect(),
        }
    });
    let mut groups: Vec<DupeGroup> = groups.collect();
    groups.sort_by(|a, b| {
        let by_waste = b.wasted().cmp(&a.wasted());
        by_waste.then_with(|| a.files.cmp(&b.files))
    });
    groups
}

/// Mengelompokkan menurut kunci dan membuang yang sendirian.
fn groups_by_key<K: Eq + Hash>(
    items: impl IntoIterator<Item = (K, Candidate)>,
) -> Vec<(K, Vec<Candidate>)> {
    let mut groups: HashMap<K, Vec<Candidate>> = HashMap::new();
    for (key, file) in items {
        groups.entry(key).or_default().push(file);
    }
    groups
        .into_iter()
        .filter(|(_, files)| files.len() > 1)
        .collect()
}

/// Menyisakan satu path untuk tiap file di disk, karena menghapus salah satu
/// hardlink tidak mengosongkan ruang.
fn one_per_file_id(mut files: Vec<Candidate>) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files.retain(|file| file_id(&file.path).is_some_and(|id| seen.insert(id)));
    files
}

/// Nomor perangkat dan nomor file di perangkat itu.
#[cfg(unix)]
fn file_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = path.symlink_metadata().ok()?;
    Some((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn file_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let file = File::open(path).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
    Some((u64::from(info.dwVolumeSerialNumber), index))
}

/// Membaca file yang isinya hanya ada di cloud akan mengunduhnya dan justru
/// menghabiskan ruang.
#[cfg(target_os = "macos")]
fn is_cloud_only(meta: &Metadata) -> bool {
    use std::os::macos::fs::MetadataExt;
    const SF_DATALESS: u32 = 0x4000_0000;
    meta.st_flags() & SF_DATALESS != 0
}

#[cfg(windows)]
fn is_cloud_only(meta: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    };
    meta.file_attributes() & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(not(any(target_os = "macos", windows)))]
fn is_cloud_only(_meta: &Metadata) -> bool {
    false
}

/// Menghitung hash `limit` byte pertama tiap file secara paralel. File yang
/// gagal dibaca tidak ikut dalam hasil.
fn hash_all(
    files: Vec<Candidate>,
    limit: u64,
    cancel: &AtomicBool,
    step: &mut dyn FnMut(),
) -> Vec<((u64, blake3::Hash), Candidate)> {
    let threads = std::thread::available_parallelism().map_or(1, |count| count.get());
    let next = AtomicUsize::new(0);
    let mut hashes = vec![None; files.len()];
    std::thread::scope(|scope| {
        let (sender, receiver) = mpsc::channel();
        for _ in 0..threads.min(files.len()) {
            let (sender, files, next) = (sender.clone(), &files, &next);
            scope.spawn(move || {
                let mut buffer = vec![0; PREFIX_BYTES];
                while !cancel.load(Ordering::Relaxed) {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(file) = files.get(index) else {
                        break;
                    };
                    let hash = hash_file(file, limit, &mut buffer, cancel);
                    let _ = sender.send((index, hash));
                }
            });
        }
        drop(sender);
        for (index, hash) in receiver {
            hashes[index] = hash;
            step();
        }
    });
    let hashed = files.into_iter().zip(hashes);
    hashed
        .filter_map(|(file, hash)| Some(((file.size, hash?), file)))
        .collect()
}

/// `None` bila dibatalkan, gagal dibaca, atau panjangnya sudah berubah.
fn hash_file(
    file: &Candidate,
    limit: u64,
    buffer: &mut [u8],
    cancel: &AtomicBool,
) -> Option<blake3::Hash> {
    let mut reader = File::open(&file.path).ok()?.take(limit);
    let mut hasher = blake3::Hasher::new();
    while !cancel.load(Ordering::Relaxed) {
        match reader.read(buffer) {
            Ok(0) => {
                // Pertambahan di luar `limit` hanya terlihat dari panjangnya.
                let length = reader.get_ref().metadata().ok()?.len();
                let complete = length == file.size && hasher.count() == file.size.min(limit);
                return complete.then(|| hasher.finalize());
            }
            Ok(count) => {
                hasher.update(&buffer[..count]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    None
}

/// Memastikan tiap grup menyisakan minimal satu salinan. Salinan di dalam
/// folder yang dipilih ikut dihitung terpilih, dan path dibandingkan dalam
/// bentuk asli sehingga cara penulisannya tidak berpengaruh.
pub fn validate_selection(groups: &[DupeGroup], selected: &HashSet<PathBuf>) -> Result<(), String> {
    let mut deleted = HashSet::new();
    for path in selected {
        // Bentuk tertulis dipakai untuk salinan yang sudah tidak ada.
        deleted.insert(normalize(path));
        deleted.extend(resolve(path).map(|real| normalize(&real)));
        if follows_final_link(path) {
            deleted.extend(path.canonicalize().ok().map(|real| normalize(&real)));
        }
    }
    let is_selected = |file: &PathBuf| {
        let file = normalize(resolve(file).as_deref().unwrap_or(file));
        let mut parts = Path::new(&file).ancestors();
        parts.any(|part| part.to_str().is_some_and(|part| deleted.contains(part)))
    };
    for group in groups {
        if let Some(first) = group.files.first()
            && group.files.iter().all(is_selected)
        {
            return Err(format!(
                "Semua {} salinan dari \"{}\" terpilih. Sisakan minimal satu.",
                group.files.len(),
                first.display()
            ));
        }
    }
    Ok(())
}

/// Pemeriksaan terakhir tepat sebelum menghapus: salinan di `selected` yang
/// tidak boleh dihapus, beserta alasannya. Isi salinan yang dihapus dan yang
/// disimpan dibaca ulang, jadi panggil dari thread latar.
///
/// `may_keep` menerima nomor kelompok dan salinan yang disimpan; hanya yang
/// disetujuinya yang dihitung sebagai salinan yang tersisa.
pub fn unsafe_deletions(
    groups: &[DupeGroup],
    selected: &HashSet<PathBuf>,
    may_keep: impl Fn(usize, &Path) -> bool,
) -> Vec<(PathBuf, String)> {
    let all = |reason: &str| {
        let reject = |path: &PathBuf| (path.clone(), reason.to_string());
        selected.iter().map(reject).collect::<Vec<_>>()
    };
    if let Err(reason) = validate_selection(groups, selected) {
        return all(&reason);
    }
    let known: HashSet<&PathBuf> = groups.iter().flat_map(|group| &group.files).collect();
    let mut rejected: Vec<_> = selected
        .iter()
        .filter(|path| !known.contains(path))
        .map(|path| (path.clone(), "bukan bagian dari duplikat".to_string()))
        .collect();
    for (number, group) in groups.iter().enumerate() {
        let (chosen, kept): (Vec<&PathBuf>, Vec<&PathBuf>) = group
            .files
            .iter()
            .partition(|file| selected.contains(*file));
        if chosen.is_empty() {
            continue;
        }
        // Salinan di Trash bisa hilang kapan saja, jadi tidak dihitung.
        let kept_is_intact = kept
            .iter()
            .any(|file| may_keep(number, file) && !in_trash(file) && still_matches(file, group));
        for path in chosen {
            let reason = if !kept_is_intact {
                "salinan yang layak disimpan sudah hilang, berubah, atau ada di Trash"
            } else if !still_matches(path, group) {
                "isinya berubah sejak dipindai"
            } else {
                continue;
            };
            rejected.push((path.clone(), reason.to_string()));
        }
    }
    rejected
}

/// `path` masih file biasa dengan isi yang sama seperti saat dipindai.
fn still_matches(path: &Path, group: &DupeGroup) -> bool {
    if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let file = Candidate {
        path: path.to_path_buf(),
        size: group.size,
        modified: None,
    };
    let mut buffer = vec![0; PREFIX_BYTES];
    hash_file(&file, u64::MAX, &mut buffer, &AtomicBool::new(false))
        .is_some_and(|hash| hash.to_hex().as_str() == group.hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs::{self, File, FileTimes};
    use std::time::{Duration, SystemTime};

    const KB: usize = 1024;
    const MB: usize = 1024 * KB;

    fn find(root: &Path, min_bytes: usize) -> Vec<DupeGroup> {
        find_duplicates(root, min_bytes as u64, &AtomicBool::new(false), &|_| {})
    }

    /// Menulis file yang terakhir diubah `days` hari lalu.
    fn write(path: &Path, content: &[u8], days: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        let time = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
        let file = File::options().write(true).open(path).unwrap();
        file.set_times(FileTimes::new().set_modified(time)).unwrap();
    }

    fn group(files: &[&str]) -> DupeGroup {
        DupeGroup {
            size: 1,
            hash: String::new(),
            files: files.iter().map(PathBuf::from).collect(),
        }
    }

    fn select(files: &[&str]) -> HashSet<PathBuf> {
        files.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn finds_identical_not_same_size_different() {
        let dir = tempfile::tempdir().unwrap();
        let (newer, older) = (dir.path().join("a.bin"), dir.path().join("sub/b.bin"));
        let mut content = vec![7u8; 2 * MB];
        write(&newer, &content, 1);
        write(&older, &content, 5);
        let hash = blake3::hash(&content).to_hex().to_string();
        *content.last_mut().unwrap() = 8;
        write(&dir.path().join("c.bin"), &content, 9);

        let expected = DupeGroup {
            size: 2 * MB as u64,
            hash,
            files: vec![older, newer],
        };
        assert_eq!(find(dir.path(), MB), [expected]);
    }

    #[test]
    fn same_prefix_different_tail() {
        let dir = tempfile::tempdir().unwrap();
        let mut content = vec![1u8; 100 * KB];
        write(&dir.path().join("a"), &content, 0);
        content[64 * KB..].fill(2);
        write(&dir.path().join("b"), &content, 0);
        assert_eq!(find(dir.path(), KB), []);
    }

    #[test]
    fn finds_small_and_hidden_but_not_empty_or_below_minimum() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", ".cache/b"] {
            write(&dir.path().join(name), b"isi", 0);
        }
        for name in ["kosong-1", "kosong-2"] {
            write(&dir.path().join(name), b"", 0);
        }
        let groups = find(dir.path(), 0);
        assert_eq!(groups.len(), 1);
        assert_eq!((groups[0].size, groups[0].files.len()), (3, 2));
        assert_eq!(find(dir.path(), 4), []);
    }

    /// Tiga salinan 40 KB membuang 80 KB, lebih banyak dari dua salinan 70 KB.
    #[test]
    fn sorts_by_wasted_space() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a1", "a2"] {
            write(&dir.path().join(name), &vec![1; 70 * KB], 0);
        }
        for name in ["b1", "b2", "b3"] {
            write(&dir.path().join(name), &vec![2; 40 * KB], 0);
        }
        let sizes: Vec<u64> = find(dir.path(), KB).iter().map(|g| g.size).collect();
        assert_eq!(sizes, [40 * KB as u64, 70 * KB as u64]);
    }

    #[test]
    fn hardlinks_not_reported() {
        let dir = tempfile::tempdir().unwrap();
        let (original, link) = (dir.path().join("a"), dir.path().join("b"));
        write(&original, &[3; 2 * KB], 2);
        fs::hard_link(&original, &link).unwrap();
        assert_eq!(find(dir.path(), KB), []);

        let copy = dir.path().join("c");
        write(&copy, &[3; 2 * KB], 1);
        let groups = find(dir.path(), KB);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files, [original, copy]);
    }

    #[cfg(unix)]
    #[test]
    fn ignores_symlinks_and_unreadable() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return; // root bisa membaca semua file
        }
        let outside = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let content = [4; 2 * KB];
        write(&outside.path().join("luar"), &content, 0);
        std::os::unix::fs::symlink(outside.path(), dir.path().join("dir")).unwrap();
        let (one, two) = (dir.path().join("1"), dir.path().join("2"));
        write(&one, &content, 2);
        std::os::unix::fs::symlink(&one, dir.path().join("tautan")).unwrap();
        let locked = dir.path().join("terkunci");
        write(&locked, &content, 0);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(find(dir.path(), KB), []);

        write(&two, &content, 1);
        let groups = find(dir.path(), KB);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files, [one, two]);
    }

    #[test]
    fn cancel_returns_nothing() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b"] {
            write(&dir.path().join(name), &[5; 2 * KB], 0);
        }
        let groups = find_duplicates(dir.path(), 1, &AtomicBool::new(true), &|_| {});
        assert_eq!(groups, []);
    }

    /// Pembatalan di tengah pembacaan tidak boleh menghasilkan grup keliru.
    #[test]
    fn cancel_while_hashing() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b"] {
            write(&dir.path().join(name), &vec![5; 200 * KB], 0);
        }
        let cancel = AtomicBool::new(false);
        let groups = find_duplicates(dir.path(), 1, &cancel, &|_| {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed)
        });
        assert_eq!(groups, []);
    }

    #[test]
    fn progress_keeps_rising_while_hashing() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            write(&dir.path().join(name), &vec![6; 100 * KB], 0);
        }
        let seen = RefCell::new(Vec::new());
        find_duplicates(dir.path(), 1, &AtomicBool::new(false), &|n| {
            seen.borrow_mut().push(n)
        });
        // Empat entri (folder dan tiga file), lalu tiap file dibaca dua kali.
        assert_eq!(*seen.borrow(), [5, 6, 7, 8, 9, 10]);
    }

    #[test]
    fn validate_rejects_all_selected() {
        let groups = [group(&["a/1", "a/2"]), group(&["b/1", "b/2"])];
        let error = validate_selection(&groups, &select(&["a/1", "b/1", "b/2"])).unwrap_err();
        assert!(error.contains("b/1"), "{error}");
    }

    /// Menghapus folder ikut menghapus semua salinan di dalamnya.
    #[test]
    fn validate_counts_selected_parent_folder() {
        let groups = [group(&["a/1", "b/1"])];
        assert!(validate_selection(&groups, &select(&["a", "b/1"])).is_err());
        assert!(validate_selection(&groups, &select(&["a"])).is_ok());
    }

    /// Folder `Dir` berisi `a` dan `b`, beserta grup dari keduanya.
    fn real_group() -> (tempfile::TempDir, PathBuf, [DupeGroup; 1]) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("Dir");
        for name in ["a", "b"] {
            write(&dir.join(name), b"isi", 0);
        }
        let mut group = group(&[]);
        group.files = vec![dir.join("a"), dir.join("b")];
        (root, dir, [group])
    }

    #[test]
    fn validate_sees_through_parent_dir_components() {
        let (_root, dir, groups) = real_group();
        let other = dir.join("../Dir/a");
        assert!(validate_selection(&groups, &[other.clone()].into()).is_ok());
        assert!(validate_selection(&groups, &[other, dir.join("b")].into()).is_err());
    }

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn validate_ignores_case_where_the_system_does() {
        let (root, dir, groups) = real_group();
        let other = root.path().join("dir/A");
        assert!(validate_selection(&groups, &[other.clone()].into()).is_ok());
        assert!(validate_selection(&groups, &[other, dir.join("b")].into()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn validate_sees_through_symlinked_parent() {
        let (root, dir, mut groups) = real_group();
        let link = root.path().join("ln");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        let selected = [link.join("a"), dir.join("b")].into();
        assert!(validate_selection(&groups, &selected).is_err());

        // Kebalikannya: folder yang dipindai adalah link-nya.
        groups[0].files = vec![link.join("a"), link.join("b")];
        assert!(validate_selection(&groups, &[dir.clone()].into()).is_err());
    }

    /// Menghapus symlink tidak menghapus targetnya, kecuali ditulis "link/".
    #[cfg(unix)]
    #[test]
    fn validate_does_not_follow_final_symlink() {
        let (root, dir, mut groups) = real_group();
        let (to_file, to_dir) = (root.path().join("ln-a"), root.path().join("ln"));
        std::os::unix::fs::symlink(dir.join("a"), &to_file).unwrap();
        std::os::unix::fs::symlink(&dir, &to_dir).unwrap();
        let selected = [to_file, dir.join("b")].into();
        assert!(validate_selection(&groups, &selected).is_ok());
        assert!(validate_selection(&groups, &[to_dir.join("")].into()).is_err());

        groups[0].files = vec![to_dir.join("a"), to_dir.join("b")];
        assert!(validate_selection(&groups, &[to_dir].into()).is_ok());
    }

    /// Salinan yang sudah hilang tetap terhitung di dalam folder terpilih.
    #[test]
    fn validate_matches_vanished_file_in_selected_folder() {
        let (_root, dir, groups) = real_group();
        fs::remove_file(dir.join("a")).unwrap();
        assert!(validate_selection(&groups, &[dir].into()).is_err());
    }

    /// File yang bertambah setelah didata tidak boleh dianggap sudah terbaca
    /// seluruhnya hanya karena bagian awalnya cocok.
    #[test]
    fn grown_file_is_not_hashed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        let hash = |actual: usize| {
            write(&path, &vec![1; actual], 0);
            let file = Candidate {
                path: path.clone(),
                size: PREFIX_BYTES as u64,
                modified: None,
            };
            let mut buffer = vec![0; PREFIX_BYTES];
            let limit = PREFIX_BYTES as u64;
            hash_file(&file, limit, &mut buffer, &AtomicBool::new(false))
        };
        assert!(hash(PREFIX_BYTES).is_some());
        assert_eq!(hash(PREFIX_BYTES + 1), None);
    }

    #[test]
    fn validate_accepts_keep_one() {
        let groups = [group(&["a/1", "a/2", "a/3"]), group(&["b/1", "b/2"])];
        assert!(validate_selection(&groups, &select(&["a/1", "a/3", "lain"])).is_ok());
        assert!(validate_selection(&groups, &HashSet::new()).is_ok());
    }

    /// Tiga salinan berisi sama yang sudah dipindai.
    fn scanned_copies() -> (tempfile::TempDir, Vec<DupeGroup>) {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(dir.path().join(name), vec![7; PREFIX_BYTES + 10]).unwrap();
        }
        let groups = find_duplicates(dir.path(), 1, &AtomicBool::new(false), &|_| {});
        assert_eq!(groups[0].files.len(), 3);
        (dir, groups)
    }

    #[test]
    fn last_check_accepts_intact_copies() {
        let (_dir, groups) = scanned_copies();
        let selected: HashSet<_> = groups[0].files[1..].iter().cloned().collect();
        assert_eq!(unsafe_deletions(&groups, &selected, |_, _| true), []);
    }

    #[test]
    fn a_copy_in_the_trash_is_never_the_one_kept() {
        let home = tempfile::tempdir().unwrap();
        let trashed = home.path().join(".Trash/a.bin");
        let real = home.path().join("Documents/a.bin");
        // Yang di Trash lebih lama, jadi dulu dianggap yang asli.
        write(&trashed, b"isi", 1);
        write(&real, b"isi", 9);
        assert_eq!(find(home.path(), 1), []);
        assert_eq!(find(&home.path().join(".Trash"), 1), []);

        let mut group = group(&[]);
        group.size = 3;
        group.hash = blake3::hash(b"isi").to_hex().to_string();
        group.files = vec![trashed.clone(), real.clone()];
        let groups = [group];
        let rejected = unsafe_deletions(&groups, &[real.clone()].into(), |_, _| true);
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].0, real);
        assert_eq!(
            unsafe_deletions(&groups, &[trashed].into(), |_, _| true),
            []
        );
    }

    #[test]
    fn last_check_requires_an_unchanged_kept_copy() {
        for change in [
            |kept: &Path| std::fs::remove_file(kept).unwrap(),
            // Panjangnya sama, jadi hanya isinya yang membedakan.
            |kept: &Path| std::fs::write(kept, vec![8; PREFIX_BYTES + 10]).unwrap(),
        ] {
            let (_dir, groups) = scanned_copies();
            change(&groups[0].files[0]);
            let selected: HashSet<_> = groups[0].files[1..].iter().cloned().collect();
            assert_eq!(unsafe_deletions(&groups, &selected, |_, _| true).len(), 2);
        }
    }

    #[test]
    fn last_check_keeps_a_selected_copy_that_changed() {
        let (dir, groups) = scanned_copies();
        let edited = groups[0].files[2].clone();
        std::fs::write(&edited, "tulisan baru").unwrap();
        let mut selected: HashSet<_> = groups[0].files[1..].iter().cloned().collect();
        let rejected = unsafe_deletions(&groups, &selected, |_, _| true);
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].0, edited);
        // Semua terpilih, atau file yang tidak pernah dipindai.
        selected.insert(groups[0].files[0].clone());
        assert_eq!(unsafe_deletions(&groups, &selected, |_, _| true).len(), 3);
        let stranger = HashSet::from([dir.path().join("lain")]);
        assert_eq!(unsafe_deletions(&groups, &stranger, |_, _| true).len(), 1);
    }
}
