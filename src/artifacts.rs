//! Mendeteksi artefak build yang bisa dibuat ulang dan sisa kerja AI agent.
//! Modul ini hanya melaporkan; penghapusan tetap lewat `remove`.

use std::collections::HashSet;
use std::fs::DirEntry;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use walkdir::WalkDir;

use crate::procs::ProcInfo;
use crate::remove::path_size;
use crate::safety::{is_protected_path, normalize, resolve};

/// Sisa agent yang diubah kurang dari ini dianggap masih dipakai.
const RECENT: Duration = Duration::from_secs(60 * 60);
/// Batas entri yang diperiksa saat mencari waktu ubah terbaru.
const MAX_TIME_ENTRIES: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArtifactKind {
    CargoTarget,
    NodeModules,
    PythonVenv,
    PyCache,
    /// `.pytest_cache`, `.mypy_cache`, `.turbo`, `.next`.
    ToolCache,
    GradleBuild,
    GlobalCache,
    AgentScratch,
    TempTest,
}

impl ArtifactKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::CargoTarget => "Build Rust (target)",
            Self::NodeModules => "Dependensi Node (node_modules)",
            Self::PythonVenv => "Lingkungan Python (venv)",
            Self::PyCache => "Cache Python (__pycache__)",
            Self::ToolCache => "Cache alat dev",
            Self::GradleBuild => "Build Gradle",
            Self::GlobalCache => "Cache global",
            Self::AgentScratch => "Scratchpad agent",
            Self::TempTest => "Sisa test sementara",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    pub path: PathBuf,
    pub kind: ArtifactKind,
    /// Folder proyek atau sesi agent pemiliknya; untuk cache global dan sisa
    /// test, foldernya sendiri.
    pub project: PathBuf,
    pub size: u64,
    /// Waktu ubah terbaru di dalam folder.
    pub last_used: Option<SystemTime>,
    pub in_use: bool,
}

/// Jenis artefak `dir`, dari namanya dan penanda di sebelah atau di dalamnya.
/// Symlink tidak pernah dianggap artefak.
pub fn classify_dir(dir: &Path) -> Option<ArtifactKind> {
    let name = dir.file_name()?.to_str()?;
    let parent = dir.parent()?;
    let sibling = |names: &[&str]| names.iter().any(|n| parent.join(n).is_file());
    let kind = match name {
        "target" if sibling(&["Cargo.toml"]) => ArtifactKind::CargoTarget,
        "node_modules" if sibling(&["package.json"]) => ArtifactKind::NodeModules,
        ".venv" | "venv" if dir.join("pyvenv.cfg").is_file() => ArtifactKind::PythonVenv,
        "__pycache__" => ArtifactKind::PyCache,
        // `~/.turbo` berisi login, bukan cache proyek.
        ".turbo" if dirs::home_dir().is_some_and(|home| home == parent) => return None,
        ".pytest_cache" | ".mypy_cache" | ".turbo" | ".next" => ArtifactKind::ToolCache,
        "build" if sibling(&["build.gradle", "build.gradle.kts"]) => ArtifactKind::GradleBuild,
        // Tanpa penanda ini bisa jadi `~/.gradle`, yang berisi setelan user.
        ".gradle"
            if sibling(&[
                "build.gradle",
                "build.gradle.kts",
                "settings.gradle",
                "settings.gradle.kts",
            ]) =>
        {
            ArtifactKind::GradleBuild
        }
        _ => return None,
    };
    is_real_dir(dir).then_some(kind)
}

fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

/// Cari artefak build di bawah `root` tanpa mengikuti symlink, pindah disk,
/// atau masuk ke artefak yang sudah ditemukan; terbesar dulu. `progress`
/// menerima jumlah entri yang sudah diperiksa. Bila dibatalkan, hasilnya
/// adalah yang selesai diukur sampai saat itu.
pub fn find_artifacts(root: &Path, cancel: &AtomicBool, progress: &dyn Fn(u64)) -> Vec<Artifact> {
    let mut found = Vec::new();
    let mut count = 0u64;
    // Path relatif selalu ditolak `is_protected_path`.
    let root = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let mut walk = WalkDir::new(root)
        .follow_links(false)
        .same_file_system(true)
        .into_iter();
    while let Some(entry) = walk.next() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        count += 1;
        if count.is_multiple_of(1000) {
            progress(count);
        }
        let Ok(entry) = entry else {
            continue;
        };
        if !entry.file_type().is_dir() {
            continue;
        }
        if let Some(kind) = classify_dir(entry.path()) {
            walk.skip_current_dir();
            let path = entry.into_path();
            let project = path.parent().unwrap_or(&path).to_path_buf();
            found.extend(measure(path, kind, project));
        } else if entry.depth() > 0 && holds_installed_software(entry.path()) {
            walk.skip_current_dir();
        }
    }
    sort_by_size(&mut found);
    found
}

/// Folder berisi program terpasang. `node_modules` atau `venv` di dalamnya
/// bukan hasil build proyek user, jadi menghapusnya merusak program itu.
fn holds_installed_software(dir: &Path) -> bool {
    let (Some(name), Some(parent)) = (dir.file_name(), dir.parent()) else {
        return false;
    };
    let name = name.to_string_lossy();
    let in_hidden_dir = || {
        let parent = parent.file_name().unwrap_or_default();
        parent.to_string_lossy().starts_with('.')
    };
    match &*name {
        // Tanpa `package.json` di sebelahnya: paket global npm.
        "node_modules" => true,
        // Ekstensi editor, mis. `~/.vscode/extensions`.
        "extensions" => in_hidden_dir(),
        "Library" | "AppData" | ".local" => dirs::home_dir().is_some_and(|home| home == parent),
        _ => name.ends_with(".app"),
    }
}

/// `None` bila `path` dilindungi.
fn measure(path: PathBuf, kind: ArtifactKind, project: PathBuf) -> Option<Artifact> {
    if is_protected_path(&path).is_some() {
        return None;
    }
    Some(Artifact {
        size: path_size(&path),
        last_used: newest_change(&path),
        path,
        kind,
        project,
        in_use: false,
    })
}

fn newest_change(dir: &Path) -> Option<SystemTime> {
    WalkDir::new(dir)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter()
        .take(MAX_TIME_ENTRIES)
        .flatten()
        .filter_map(|entry| entry.metadata().ok()?.modified().ok())
        .max()
}

fn sort_by_size(arts: &mut [Artifact]) {
    arts.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
}

/// Cache unduhan milik user yang ada di komputer ini; terbesar dulu.
pub fn global_caches() -> Vec<Artifact> {
    match dirs::home_dir() {
        Some(home) => global_caches_in(&home, dirs::cache_dir().as_deref()),
        None => Vec::new(),
    }
}

fn global_caches_in(home: &Path, cache: Option<&Path>) -> Vec<Artifact> {
    let mut paths = vec![
        home.join(".cargo/registry"),
        home.join(".npm/_cacache"),
        home.join(".gradle/caches"),
    ];
    if let Some(cache) = cache {
        if cfg!(windows) {
            paths.push(cache.join("pip").join("Cache"));
            paths.push(cache.join("npm-cache").join("_cacache"));
        } else {
            paths.push(cache.join("pip"));
        }
    }
    let mut found: Vec<_> = paths
        .into_iter()
        .filter(|path| is_real_dir(path))
        .filter_map(|path| measure(path.clone(), ArtifactKind::GlobalCache, path))
        .collect();
    sort_by_size(&mut found);
    found
}

/// Tandai artefak yang proyeknya disebut di exe atau perintah sebuah proses.
/// Tanda yang sudah ada tidak pernah dihapus.
pub fn mark_in_use(arts: &mut [Artifact], procs: &[ProcInfo]) {
    let running: Vec<String> = procs
        .iter()
        .flat_map(|p| [p.exe.as_deref(), Some(Path::new(&p.cmd))])
        .flatten()
        .map(normalize)
        .collect();
    for art in arts.iter_mut().filter(|art| !art.in_use) {
        // Proses bisa memakai bentuk asli path, mis. `/private/tmp` untuk `/tmp`.
        let projects = [Some(art.project.clone()), resolve(&art.project)];
        art.in_use = projects.iter().flatten().any(|project| {
            let project = normalize(project);
            running.iter().any(|text| mentions(text, &project))
        });
    }
}

/// `text` memuat `path` secara utuh: `/a/app` tidak cocok dengan `/a/app-2`.
fn mentions(text: &str, path: &str) -> bool {
    text.match_indices(path).any(|(at, _)| {
        let next = text[at + path.len()..].chars().next();
        !next.is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    })
}

/// Scratchpad agent dan sisa test di folder sementara sistem.
pub fn agent_leftovers() -> Vec<Artifact> {
    let mut roots = vec![std::env::temp_dir()];
    if cfg!(unix) {
        roots.extend(["/tmp", "/private/tmp"].map(PathBuf::from));
    }
    agent_leftovers_in(&roots, SystemTime::now())
}

/// Seperti [`agent_leftovers`] untuk folder sementara tertentu; terbesar dulu.
/// Yang diubah kurang dari 60 menit sebelum `now`, atau yang waktunya tidak
/// diketahui, ditandai `in_use`.
pub fn agent_leftovers_in(tmp_roots: &[PathBuf], now: SystemTime) -> Vec<Artifact> {
    let mut seen = HashSet::new();
    let roots: Vec<(&PathBuf, PathBuf)> = tmp_roots
        .iter()
        .filter_map(|root| Some((root, root.canonicalize().ok()?)))
        .filter(|(_, real)| seen.insert(real.clone()))
        .collect();
    let mut found = Vec::new();
    for (root, _) in &roots {
        for (path, kind, project) in leftover_candidates(root) {
            let Ok(real) = path.canonicalize() else {
                continue;
            };
            // Folder sementara bisa berada di dalam folder sementara lain.
            if roots.iter().any(|(_, root)| root.starts_with(&real)) || !seen.insert(real) {
                continue;
            }
            found.extend(measure(path, kind, project));
        }
    }
    for art in &mut found {
        art.in_use = art
            .last_used
            .and_then(|time| now.duration_since(time).ok())
            .is_none_or(|age| age < RECENT);
    }
    sort_by_size(&mut found);
    found
}

/// Folder di bawah `root` yang namanya cocok, beserta proyek atau sesinya.
fn leftover_candidates(root: &Path) -> Vec<(PathBuf, ArtifactKind, PathBuf)> {
    let mut found = Vec::new();
    for entry in subdirs(root) {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        // Di Windows namanya hanya `claude`, tanpa nomor user.
        if name == "claude" || name.starts_with("claude-") {
            for group in subdirs(&path) {
                // `s/<sesi>/scratchpad`, selain itu `<sesi>/tasks`.
                let dirs = if group.file_name() == "s" {
                    subdirs(&group.path())
                        .map(|session| (session.path(), "scratchpad"))
                        .collect()
                } else {
                    vec![(group.path(), "tasks")]
                };
                for (session, child) in dirs {
                    let dir = session.join(child);
                    if is_real_dir(&dir) {
                        found.push((dir, ArtifactKind::AgentScratch, session));
                    }
                }
            }
        } else if is_temp_test_name(&name) {
            found.push((path.clone(), ArtifactKind::TempTest, path));
        }
    }
    found
}

fn is_temp_test_name(name: &str) -> bool {
    [".tmp", "tmp", "pytest-of-", "jest_", "cargo-test", "codex-"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// Subfolder langsung `dir`, tanpa symlink; kosong bila tidak bisa dibaca.
/// `dir` sendiri boleh symlink, seperti `/tmp` di macOS.
fn subdirs(dir: &Path) -> impl Iterator<Item = DirEntry> + use<> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File, FileTimes};
    use tempfile::TempDir;

    fn touch(path: PathBuf) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        File::create(path).unwrap();
    }

    fn sparse(path: PathBuf, bytes: u64) {
        touch(path.clone());
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_len(bytes)
            .unwrap();
    }

    fn mkdir(path: PathBuf) -> PathBuf {
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn scan(root: &Path) -> Vec<Artifact> {
        find_artifacts(root, &AtomicBool::new(false), &|_| {})
    }

    fn paths(arts: &[Artifact]) -> Vec<&Path> {
        arts.iter().map(|a| a.path.as_path()).collect()
    }

    /// Mundurkan waktu ubah `dir` beserta semua isinya.
    fn age(dir: &Path, by: Duration) {
        let times = FileTimes::new().set_modified(SystemTime::now() - by);
        for entry in WalkDir::new(dir).contents_first(true) {
            let entry = entry.unwrap();
            let mut options = File::options();
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
                const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
                options
                    .access_mode(FILE_WRITE_ATTRIBUTES)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
            }
            #[cfg(unix)]
            options.read(true);
            let file = options.open(entry.path()).unwrap();
            file.set_times(times).unwrap();
        }
    }

    const HOUR: Duration = Duration::from_secs(60 * 60);

    #[test]
    fn cargo_target_needs_manifest() {
        let tmp = TempDir::new().unwrap();
        let a = mkdir(tmp.path().join("a/target"));
        let b = mkdir(tmp.path().join("b/target"));
        touch(tmp.path().join("a/Cargo.toml"));
        assert_eq!(classify_dir(&a), Some(ArtifactKind::CargoTarget));
        assert_eq!(classify_dir(&b), None);
    }

    #[test]
    fn node_modules_needs_package_json() {
        let tmp = TempDir::new().unwrap();
        let dir = mkdir(tmp.path().join("node_modules"));
        assert_eq!(classify_dir(&dir), None);
        touch(tmp.path().join("package.json"));
        assert_eq!(classify_dir(&dir), Some(ArtifactKind::NodeModules));
    }

    #[test]
    fn venv_needs_pyvenv_cfg() {
        let tmp = TempDir::new().unwrap();
        for name in ["venv", ".venv"] {
            let dir = mkdir(tmp.path().join(name));
            assert_eq!(classify_dir(&dir), None);
            touch(dir.join("pyvenv.cfg"));
            assert_eq!(classify_dir(&dir), Some(ArtifactKind::PythonVenv));
        }
    }

    #[test]
    fn pycache_always() {
        let tmp = TempDir::new().unwrap();
        let dir = mkdir(tmp.path().join("__pycache__"));
        assert_eq!(classify_dir(&dir), Some(ArtifactKind::PyCache));
    }

    #[test]
    fn tool_caches_by_name() {
        let tmp = TempDir::new().unwrap();
        for name in [".pytest_cache", ".mypy_cache", ".turbo", ".next"] {
            let dir = mkdir(tmp.path().join(name));
            assert_eq!(classify_dir(&dir), Some(ArtifactKind::ToolCache), "{name}");
        }
        touch(tmp.path().join("x/.next"));
        assert_eq!(classify_dir(&tmp.path().join("x/.next")), None);
    }

    #[test]
    fn gradle_build_needs_build_gradle() {
        for marker in ["build.gradle", "build.gradle.kts"] {
            let tmp = TempDir::new().unwrap();
            let build = mkdir(tmp.path().join("build"));
            let state = mkdir(tmp.path().join(".gradle"));
            assert_eq!(classify_dir(&build), None);
            assert_eq!(classify_dir(&state), None);
            touch(tmp.path().join(marker));
            assert_eq!(classify_dir(&build), Some(ArtifactKind::GradleBuild));
            assert_eq!(classify_dir(&state), Some(ArtifactKind::GradleBuild));
        }
    }

    #[test]
    fn does_not_descend_into_artifact() {
        let tmp = TempDir::new().unwrap();
        let a = tmp.path().join("a");
        touch(a.join("package.json"));
        touch(a.join("node_modules/x/package.json"));
        mkdir(a.join("node_modules/x/node_modules"));
        let found = scan(tmp.path());
        assert_eq!(paths(&found), [a.join("node_modules")]);
        assert_eq!(found[0].project, a);
        assert!(!found[0].in_use);
    }

    /// Menghapus isi program terpasang merusaknya, walau bentuknya sama
    /// dengan proyek.
    #[test]
    fn installed_software_is_not_searched() {
        let tmp = TempDir::new().unwrap();
        for dir in [
            "X.app/Contents/Resources/app",
            "node/lib/node_modules/alat",
            ".vscode/extensions/ekstensi",
        ] {
            touch(tmp.path().join(dir).join("package.json"));
            mkdir(tmp.path().join(dir).join("node_modules"));
        }
        assert_eq!(scan(tmp.path()), []);

        let home = dirs::home_dir().unwrap();
        for name in ["Library", "AppData", ".local"] {
            assert!(holds_installed_software(&home.join(name)), "{name}");
            assert!(!holds_installed_software(&tmp.path().join(name)), "{name}");
        }
        assert!(!holds_installed_software(
            &tmp.path().join("proyek/extensions")
        ));
    }

    #[test]
    fn size_and_sort() {
        const MB: u64 = 1024 * 1024;
        let tmp = TempDir::new().unwrap();
        let small = tmp.path().join("a");
        let large = tmp.path().join("b");
        for (project, bytes) in [(&small, MB), (&large, 3 * MB)] {
            touch(project.join("Cargo.toml"));
            sparse(project.join("target/debug/app"), bytes);
        }
        let found = scan(tmp.path());
        assert_eq!(paths(&found), [large.join("target"), small.join("target")]);
        assert_eq!([found[0].size, found[1].size], [3 * MB, MB]);
        assert!(found[0].last_used.is_some());
    }

    #[test]
    fn cancel_stops_the_scan() {
        let tmp = TempDir::new().unwrap();
        mkdir(tmp.path().join("__pycache__"));
        let found = find_artifacts(tmp.path(), &AtomicBool::new(true), &|_| {});
        assert_eq!(found, []);
    }

    #[test]
    fn in_use_marks_running_project() {
        let tmp = TempDir::new().unwrap();
        // "a-2" berawalan sama dengan "a" tetapi proyek lain.
        for name in ["a", "a-2", "c", "d"] {
            touch(tmp.path().join(name).join("Cargo.toml"));
            mkdir(tmp.path().join(name).join("target"));
        }
        let mut found = scan(tmp.path());
        found.sort_by(|x, y| x.path.cmp(&y.path));
        let in_use = |arts: &[Artifact]| -> Vec<String> {
            let used = arts.iter().filter(|a| a.in_use);
            used.map(|a| a.project.file_name().unwrap().to_string_lossy().into())
                .collect()
        };
        let by_exe = ProcInfo {
            exe: Some(tmp.path().join("a/target/debug/app")),
            ..Default::default()
        };
        mark_in_use(&mut found, &[by_exe]);
        assert_eq!(in_use(&found), ["a"]);

        // Bentuk asli path juga dikenali, dan tanda lama tetap ada.
        let real = tmp.path().canonicalize().unwrap().join("c");
        let by_cmd = ProcInfo {
            cmd: format!("cargo run --manifest-path={}/Cargo.toml", real.display()),
            ..Default::default()
        };
        mark_in_use(&mut found, &[by_cmd]);
        assert_eq!(in_use(&found), ["a", "c"]);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_not_followed() {
        let real = TempDir::new().unwrap();
        touch(real.path().join("a/Cargo.toml"));
        let target = mkdir(real.path().join("a/target"));
        let tmp = TempDir::new().unwrap();
        std::os::unix::fs::symlink(real.path(), tmp.path().join("link")).unwrap();
        // Artefak yang berupa symlink juga tidak dihitung.
        touch(tmp.path().join("b/Cargo.toml"));
        std::os::unix::fs::symlink(&target, tmp.path().join("b/target")).unwrap();
        assert_eq!(scan(tmp.path()), []);
    }

    #[test]
    fn global_caches_only_existing() {
        let home = TempDir::new().unwrap();
        let cache = home.path().join("cache");
        sparse(home.path().join(".cargo/registry/x.crate"), 10);
        let pip = cache.join(if cfg!(windows) { "pip/Cache" } else { "pip" });
        sparse(pip.join("y"), 20);
        let found = global_caches_in(home.path(), Some(&cache));
        assert_eq!(paths(&found), [pip, home.path().join(".cargo/registry")]);
        assert!(found.iter().all(|a| a.kind == ArtifactKind::GlobalCache));
    }

    #[test]
    fn agent_scratch_found_and_recent_is_in_use() {
        let tmp = TempDir::new().unwrap();
        let agent = tmp.path().join("claude-501");
        let old = agent.join("s/A/scratchpad");
        let new = agent.join("s/B/scratchpad");
        let tasks = agent.join("sesi/tasks");
        sparse(old.join("sub/x"), 30);
        sparse(new.join("sub/x"), 20);
        sparse(tasks.join("x.output"), 10);
        mkdir(agent.join("s/C/lain"));
        age(&old, 2 * HOUR);
        age(&tasks, 2 * HOUR);
        // Satu file baru di dalam sudah cukup.
        age(&new, 2 * HOUR);
        File::options()
            .write(true)
            .open(new.join("sub/x"))
            .unwrap()
            .set_modified(SystemTime::now())
            .unwrap();

        let found = agent_leftovers_in(&[tmp.path().to_path_buf()], SystemTime::now());
        assert_eq!(paths(&found), [&*old, &*new, &*tasks]);
        assert_eq!(
            found.iter().map(|a| a.in_use).collect::<Vec<_>>(),
            [false, true, false]
        );
        assert!(found.iter().all(|a| a.kind == ArtifactKind::AgentScratch));
        assert_eq!(found[0].project, agent.join("s/A"));
    }

    /// Di Windows namanya tanpa nomor user.
    #[test]
    fn agent_folder_without_user_id_is_found() {
        let tmp = TempDir::new().unwrap();
        let dir = mkdir(tmp.path().join("claude").join("s/A/scratchpad"));
        let found = agent_leftovers_in(&[tmp.path().to_path_buf()], SystemTime::now());
        assert_eq!(paths(&found), [dir]);
    }

    #[test]
    fn recent_limit_is_60_minutes() {
        let tmp = TempDir::new().unwrap();
        mkdir(tmp.path().join("tmpabc"));
        let roots = [tmp.path().to_path_buf()];
        let changed = agent_leftovers_in(&roots, SystemTime::now())[0]
            .last_used
            .unwrap();
        let in_use = |now| agent_leftovers_in(&roots, now)[0].in_use;
        assert!(in_use(changed + HOUR - Duration::from_secs(1)));
        assert!(!in_use(changed + HOUR));
        // Waktu ubah di masa depan: jangan dianggap lama.
        assert!(in_use(changed - HOUR));
    }

    #[test]
    fn temp_test_dirs_matched() {
        let tmp = TempDir::new().unwrap();
        for name in [".tmpAbc", "pytest-of-rilo", "random-dir"] {
            mkdir(tmp.path().join(name));
        }
        let found = agent_leftovers_in(&[tmp.path().to_path_buf()], SystemTime::now());
        assert_eq!(
            paths(&found),
            [
                tmp.path().join(".tmpAbc"),
                tmp.path().join("pytest-of-rilo")
            ]
        );
        assert!(found.iter().all(|a| a.kind == ArtifactKind::TempTest));
        assert_eq!(found[0].project, found[0].path);
    }

    /// `$TMPDIR` bisa berada di dalam folder sementara lain yang namanya cocok.
    #[test]
    fn temp_roots_are_never_returned_and_counted_once() {
        let tmp = TempDir::new().unwrap();
        let outer = tmp.path().to_path_buf();
        let inner = mkdir(outer.join("tmpdir"));
        let child = mkdir(inner.join("tmpchild"));
        let roots = [
            outer.clone(),
            inner,
            outer.join("."),
            outer.join("tidak-ada"),
        ];
        let found = agent_leftovers_in(&roots, SystemTime::now());
        assert_eq!(paths(&found), [child]);
    }

    #[cfg(unix)]
    #[test]
    fn leftover_symlinks_are_ignored() {
        let real = TempDir::new().unwrap();
        mkdir(real.path().join("s/A/scratchpad"));
        let tmp = TempDir::new().unwrap();
        let link = |to: &Path, name: &str| {
            std::os::unix::fs::symlink(to, tmp.path().join(name)).unwrap();
        };
        link(real.path(), "claude-501");
        link(real.path(), "tmplink");
        mkdir(tmp.path().join("claude-502"));
        link(&real.path().join("s"), "claude-502/s");
        mkdir(tmp.path().join("claude-503/s/A"));
        link(
            &real.path().join("s/A/scratchpad"),
            "claude-503/s/A/scratchpad",
        );
        assert_eq!(
            agent_leftovers_in(&[tmp.path().to_path_buf()], SystemTime::now()),
            []
        );
    }

    #[test]
    fn real_locations_do_not_panic() {
        for art in agent_leftovers() {
            assert!(!art.kind.label().is_empty());
        }
    }
}
