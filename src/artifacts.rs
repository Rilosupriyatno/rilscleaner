//! Mendeteksi artefak build yang bisa dibuat ulang dan sisa kerja AI agent.
//! Modul ini hanya melaporkan; penghapusan tetap lewat `remove`.

use std::collections::{HashMap, HashSet};
use std::fs::{self, DirEntry};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use walkdir::WalkDir;

use crate::procs::{ProcInfo, names};
use crate::remove::size_and_newest_change;
use crate::safety::{inside, is_protected_path, normalize, resolve};

/// Sisa agent yang diubah kurang dari ini dianggap masih dipakai.
const RECENT: Duration = Duration::from_secs(60 * 60);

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
    /// Proses yang terlihat memakainya; kosong bukan berarti tidak dipakai.
    pub users: Vec<(u32, String)>,
    /// [`mark_opened`] berhasil memeriksa semua file yang diwakilkan.
    pub opened_checked: bool,
    /// Sesi Claude Code pemilik scratchpad agent; `None` bila tidak diketahui.
    pub session: Option<AgentSession>,
}

/// Keadaan sesi Claude Code pemilik sisa agent, dari `~/.claude`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentSession {
    /// Masih berjalan di proses `pid`.
    Live { pid: u32, title: String },
    /// Tidak ada proses yang menjalankannya lagi.
    Ended { title: Option<String> },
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
    find_artifacts_in(root, dirs::home_dir().as_deref(), cancel, progress)
}

fn find_artifacts_in(
    root: &Path,
    home: Option<&Path>,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Vec<Artifact> {
    let home = home.and_then(resolve);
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
        if entry.depth() > 0 && holds_installed_software(entry.path(), home.as_deref()) {
            walk.skip_current_dir();
        } else if let Some(kind) = classify_dir(entry.path()) {
            walk.skip_current_dir();
            let path = entry.into_path();
            let project = path.parent().unwrap_or(&path).to_path_buf();
            found.extend(measure(path, kind, project));
        }
    }
    sort_by_size(&mut found);
    found
}

/// Folder berisi program terpasang. `node_modules` atau `venv` di dalamnya
/// bukan hasil build proyek user, jadi menghapusnya merusak program itu.
/// `home` harus sudah lewat `resolve`.
fn holds_installed_software(dir: &Path, home: Option<&Path>) -> bool {
    let (Some(name), Some(parent)) = (dir.file_name(), dir.parent()) else {
        return false;
    };
    let name = name.to_string_lossy();
    // Mis. `~/.nvm`, `~/.bun`, `~/.claude/skills`, dan data aplikasi.
    if (name.starts_with('.') || matches!(&*name, "Library" | "AppData"))
        && home.is_some()
        && resolve(parent).as_deref() == home
    {
        return true;
    }
    match &*name {
        // Tanpa `package.json` di sebelahnya: paket global npm.
        "node_modules" => !parent.join("package.json").is_file(),
        // Ekstensi editor portabel, mis. `<data>/.vscode/extensions`.
        "extensions" => parent
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.')),
        _ => name.ends_with(".app"),
    }
}

/// `None` bila `path` dilindungi.
fn measure(path: PathBuf, kind: ArtifactKind, project: PathBuf) -> Option<Artifact> {
    if is_protected_path(&path).is_some() {
        return None;
    }
    let (size, last_used) = size_and_newest_change(&path);
    Some(Artifact {
        path,
        kind,
        project,
        size,
        last_used,
        in_use: false,
        users: Vec::new(),
        opened_checked: false,
        session: None,
    })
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

/// Tandai artefak yang proyeknya disebut di exe, perintah, atau folder kerja
/// sebuah proses, dan cache global yang alatnya sedang berjalan. Tanda yang
/// sudah ada tidak pernah dihapus.
pub fn mark_in_use(arts: &mut [Artifact], procs: &[ProcInfo]) {
    struct Running<'a> {
        process: &'a ProcInfo,
        /// Program, perintah, dan folder kerja.
        texts: Vec<String>,
        /// Folder kerja, bila merupakan ruang kerja proyek.
        workspace: Option<String>,
        tools: Vec<String>,
    }
    let workspaces = open_workspaces(procs, dirs::home_dir().as_deref());
    let running: Vec<Running> = procs
        .iter()
        .map(|p| Running {
            process: p,
            texts: [p.exe.as_deref(), Some(Path::new(&p.cmd)), p.cwd.as_deref()]
                .into_iter()
                .flatten()
                .map(normalize)
                .collect(),
            workspace: p
                .cwd
                .as_deref()
                .map(normalize)
                .filter(|dir| workspaces.contains(dir)),
            // "pip3.12" dan "python3" adalah pip dan python.
            tools: names(p)
                .map(|n| {
                    n.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
                        .to_string()
                })
                .collect(),
        })
        .collect();
    for art in arts.iter_mut() {
        let shared_by = match art.kind {
            ArtifactKind::GlobalCache => cache_tools(&art.path),
            _ => &[],
        };
        // Proses bisa memakai bentuk asli path, mis. `/private/tmp` untuk `/tmp`.
        let projects: Vec<String> = [Some(art.project.clone()), resolve(&art.project)]
            .iter()
            .flatten()
            .map(|project| normalize(project))
            .collect();
        let uses = |r: &&Running| {
            r.tools.iter().any(|t| shared_by.contains(&t.as_str()))
                || projects.iter().any(|project| {
                    r.texts.iter().any(|text| mentions(text, project))
                        || r.workspace.as_ref().is_some_and(|dir| inside(project, dir))
                })
        };
        let users = running.iter().filter(uses);
        art.users = users
            .map(|r| (r.process.pid, r.process.name.clone()))
            .collect();
        art.in_use |= !art.users.is_empty();
    }
    if let Some(home) = dirs::home_dir() {
        mark_sessions(arts, procs, &home.join(".claude"));
    }
}

/// Isi [`Artifact::session`] untuk scratchpad agent yang foldernya bernama ID
/// sesi Claude Code. Sesi yang masih berjalan menjadi pemakainya.
///
/// Sesi baru dianggap selesai bila setiap proses `claude` milik user terdaftar
/// di `claude_dir/sessions`; kalau tidak, sesi lain itu bisa saja pemiliknya.
pub fn mark_sessions(arts: &mut [Artifact], procs: &[ProcInfo], claude_dir: &Path) {
    let live = live_sessions(&claude_dir.join("sessions"), procs);
    let complete = procs
        .iter()
        .filter(|p| p.own_user && matches!(p.name.as_str(), "claude" | "claude.exe"))
        .all(|p| live.values().any(|(pid, ..)| *pid == p.pid));
    let mut starts = None;
    // Lahirnya tiap folder `s/<angka>`: transkrip milik folder terakhir sebelumnya.
    let births: Vec<SystemTime> = arts
        .iter()
        .filter(|a| a.kind == ArtifactKind::AgentScratch)
        .filter(|a| {
            a.project
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(is_number)
        })
        .filter_map(|a| fs::metadata(&a.project).and_then(|m| m.created()).ok())
        .collect();
    for art in arts
        .iter_mut()
        .filter(|a| a.kind == ArtifactKind::AgentScratch)
    {
        let name = art
            .project
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let born = fs::metadata(&art.project).and_then(|m| m.created()).ok();
        let owner = if is_uuid(name) {
            live.get(name)
        } else if is_number(name) {
            // `s/<angka>` tidak memuat ID sesi; folder ini dibuat saat sesinya mulai.
            let Some(born) = born else {
                continue;
            };
            live.values()
                .filter_map(|session| {
                    let gap = session.2?.duration_since(born).ok()?;
                    (gap <= BIRTH_SLACK).then_some((gap, session))
                })
                .min_by_key(|(gap, _)| *gap)
                .map(|(_, session)| session)
        } else {
            continue;
        };
        art.session = match owner {
            Some((pid, title, _)) => {
                art.users.push((*pid, format!("sesi Claude \"{title}\"")));
                art.in_use = true;
                Some(AgentSession::Live {
                    pid: *pid,
                    title: title.clone(),
                })
            }
            None if complete => {
                let folder = art.project.parent().and_then(|p| p.file_name());
                let transcript = match (is_uuid(name), born) {
                    (true, _) => folder.map(|f| {
                        claude_dir
                            .join("projects")
                            .join(f)
                            .join(format!("{name}.jsonl"))
                    }),
                    (false, Some(born)) => {
                        let starts = starts.get_or_insert_with(|| transcript_starts(claude_dir));
                        transcript_born_with(starts, born, &births)
                    }
                    (false, None) => None,
                };
                Some(AgentSession::Ended {
                    title: transcript.as_deref().and_then(session_title),
                })
            }
            None => None,
        };
    }
}

/// Waktu pesan pertama tiap transkrip di `claude_dir/projects/*/*.jsonl`.
fn transcript_starts(claude_dir: &Path) -> Vec<(SystemTime, PathBuf)> {
    use std::io::BufRead;
    subdirs(&claude_dir.join("projects"))
        .flat_map(|dir| fs::read_dir(dir.path()).into_iter().flatten().flatten())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|path| {
            let file = fs::File::open(&path).ok()?;
            let start = std::io::BufReader::new(file)
                .lines()
                .take(20)
                .map_while(Result::ok)
                .find_map(|line| {
                    let json: serde_json::Value = serde_json::from_str(&line).ok()?;
                    parse_utc(json["timestamp"].as_str()?)
                })?;
            Some((start, path))
        })
        .collect()
}

/// Transkrip satu-satunya yang mulai tak lama setelah folder lahir pada `born`,
/// tanpa folder lain (`births`) yang lahir di antaranya.
fn transcript_born_with(
    starts: &[(SystemTime, PathBuf)],
    born: SystemTime,
    births: &[SystemTime],
) -> Option<PathBuf> {
    let mine = |t: SystemTime| {
        t.duration_since(born)
            .is_ok_and(|gap| gap <= TRANSCRIPT_SLACK)
            && !births.iter().any(|b| *b > born && *b <= t)
    };
    let mut hits = starts.iter().filter(|(t, _)| mine(*t));
    match (hits.next(), hits.next()) {
        (Some((_, path)), None) => Some(path.clone()),
        _ => None,
    }
}

/// `2026-12-29T09:57:25.262Z` sebagai waktu UTC.
fn parse_utc(text: &str) -> Option<SystemTime> {
    let num = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, s) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Hari sejak 1970-01-01 (algoritma days_from_civil).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = u64::try_from(days * 86_400 + h * 3600 + mi * 60 + s).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
}

/// Pesan pertama sebuah sesi tertulis paling lambat sekian setelah foldernya.
const TRANSCRIPT_SLACK: Duration = Duration::from_secs(10);

/// Folder `s/<angka>` lahir sesaat sebelum sesinya tercatat mulai.
const BIRTH_SLACK: Duration = Duration::from_secs(3);

/// ID sesi ke (PID, nama, waktu mulai) dari `<pid>.json` yang prosesnya masih berjalan.
fn live_sessions(
    dir: &Path,
    procs: &[ProcInfo],
) -> HashMap<String, (u32, String, Option<SystemTime>)> {
    let alive: HashSet<u32> = procs.iter().map(|p| p.pid).collect();
    let Ok(entries) = fs::read_dir(dir) else {
        return HashMap::new();
    };
    entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| {
            let json: serde_json::Value = serde_json::from_slice(&fs::read(e.path()).ok()?).ok()?;
            let pid = u32::try_from(json["pid"].as_u64()?).ok()?;
            let id = json["sessionId"].as_str()?.to_string();
            let name = json["name"].as_str().unwrap_or("tanpa nama").to_string();
            let started = json["startedAt"]
                .as_u64()
                .map(|ms| SystemTime::UNIX_EPOCH + Duration::from_millis(ms));
            alive.contains(&pid).then_some((id, (pid, name, started)))
        })
        .collect()
}

/// Judul sesi dari transkripnya: judul buatan user, atau judul otomatis terakhir.
fn session_title(transcript: &Path) -> Option<String> {
    let text = fs::read_to_string(transcript).ok()?;
    let (mut custom, mut auto) = (None, None);
    for line in text.lines().filter(|l| l.contains("-title\"")) {
        let Ok(json) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match json["type"].as_str() {
            Some("custom-title") => custom = json["customTitle"].as_str().map(String::from),
            Some("ai-title") => auto = json["aiTitle"].as_str().map(String::from),
            _ => {}
        }
    }
    custom.or(auto).filter(|t| !t.trim().is_empty())
}

fn is_uuid(name: &str) -> bool {
    let groups: Vec<usize> = name.split('-').map(str::len).collect();
    groups == [8, 4, 4, 4, 12] && name.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Tandai artefak yang foldernya atau file terbarunya sedang dibuka proses.
///
/// Hanya sebagian isi yang diperiksa, dan pembuka milik user lain bisa tidak
/// terlihat, jadi tanpa tanda bukan berarti tidak dipakai.
pub fn mark_opened(arts: &mut [Artifact]) {
    const MAX_TOTAL: usize = 4000;
    const MAX_EACH: usize = 100;
    let each = (MAX_TOTAL / arts.len().max(1)).clamp(1, MAX_EACH);
    let probes: Vec<Vec<PathBuf>> = arts
        .iter()
        .map(|art| {
            if art.in_use {
                Vec::new()
            } else {
                newest_files(&art.path, each)
            }
        })
        .collect();
    let opened = crate::files::openers(&probes.concat());
    for (art, probes) in arts.iter_mut().zip(probes) {
        art.opened_checked = probes.iter().all(|path| opened.contains_key(path));
        for user in probes.iter().filter_map(|path| opened.get(path)).flatten() {
            if !art.users.contains(user) {
                art.users.push(user.clone());
            }
        }
        art.in_use |= !art.users.is_empty();
    }
}

/// `dir` sendiri dan `count` file di dalamnya yang terakhir diubah.
fn newest_files(dir: &Path, count: usize) -> Vec<PathBuf> {
    let mut files: Vec<(SystemTime, PathBuf)> = WalkDir::new(dir)
        .follow_links(false)
        .follow_root_links(false)
        .same_file_system(true)
        .into_iter()
        .flatten()
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.into_path())))
        .collect();
    files.sort_unstable_by(|a, b| b.cmp(a));
    std::iter::once(dir.to_path_buf())
        .chain(files.into_iter().take(count).map(|(_, path)| path))
        .collect()
}

/// Program yang memakai cache global `path` dari [`global_caches`].
fn cache_tools(path: &Path) -> &'static [&'static str] {
    if path.ends_with(".cargo/registry") {
        &["cargo", "rustc"]
    } else if path.ends_with("_cacache") {
        &["npm", "node"]
    } else if path.ends_with(".gradle/caches") {
        &["gradle", "java"]
    } else if path.ends_with("pip") || path.ends_with("pip/Cache") {
        &["pip", "python"]
    } else {
        &[]
    }
}

/// Folder kerja proses yang merupakan akar proyek: prosesnya bisa memakai
/// artefak semua proyek di dalamnya. Home dan induknya tidak dihitung, karena
/// terminal biasa terbuka di sana.
fn open_workspaces(procs: &[ProcInfo], home: Option<&Path>) -> HashSet<String> {
    const MARKERS: &[&str] = &[
        ".git",
        "package.json",
        "pnpm-workspace.yaml",
        "Cargo.toml",
        "pyproject.toml",
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
        "go.work",
    ];
    let homes: Vec<String> = home
        .into_iter()
        .flat_map(|home| [Some(home.to_path_buf()), resolve(home)])
        .flatten()
        .map(|home| normalize(&home))
        .collect();
    let dirs: HashSet<&Path> = procs.iter().filter_map(|p| p.cwd.as_deref()).collect();
    dirs.into_iter()
        .filter(|dir| dir.parent().is_some())
        .filter(|dir| MARKERS.iter().any(|marker| dir.join(marker).exists()))
        .map(normalize)
        .filter(|dir| !homes.iter().any(|home| home == dir || inside(home, dir)))
        .collect()
}

/// Sisa agent yang cukup meyakinkan untuk dipilih otomatis; sisanya tetap
/// didaftar. Jenis artefak lain selalu `true`.
pub fn is_clearly_abandoned(art: &Artifact, now: SystemTime) -> bool {
    const IDLE: Duration = Duration::from_secs(24 * 60 * 60);
    let idle = || {
        art.last_used
            .and_then(|time| now.duration_since(time).ok())
            .is_some_and(|age| age > IDLE)
    };
    match art.kind {
        ArtifactKind::AgentScratch => idle(),
        ArtifactKind::TempTest => {
            let name = art.path.file_name().unwrap_or_default().to_string_lossy();
            let loose = LOOSE_PREFIXES.iter().find_map(|p| name.strip_prefix(p));
            // `codex-*` juga dipakai sesi agent, yang bisa hidup tapi diam.
            loose.is_none_or(is_generated_suffix) && (!name.starts_with("codex-") || idle())
        }
        _ => true,
    }
}

/// Awalan yang juga wajar dipakai user, mis. `codex-notes`.
const LOOSE_PREFIXES: &[&str] = &["jest_", "cargo-test", "codex-"];

/// Akhiran acak dari alat: UUID, hash, waktu epoch, atau acakan `mkdtemp`.
/// Kata, kata bernomor, dan tanggal ditolak karena bisa ditulis user.
fn is_generated_suffix(suffix: &str) -> bool {
    let suffix = suffix.trim_start_matches(['-', '_', '.']);
    let has = |test: fn(&u8) -> bool| suffix.as_bytes().iter().any(test);
    let all = |test: fn(&u8) -> bool| suffix.as_bytes().iter().all(test);
    if is_uuid(suffix) {
        return true;
    }
    if !all(u8::is_ascii_alphanumeric) {
        return false;
    }
    if is_number(suffix) {
        return matches!(suffix.len(), 10 | 13 | 16 | 19);
    }
    // Pada kata bernomor, angkanya hanya di akhir.
    let digit_inside = suffix
        .as_bytes()
        .windows(2)
        .any(|pair| pair[0].is_ascii_digit() && pair[1].is_ascii_alphabetic());
    let hash = suffix.len() >= 8 && all(u8::is_ascii_hexdigit);
    let random = suffix.len() >= 6 && has(u8::is_ascii_uppercase) && has(u8::is_ascii_lowercase);
    digit_inside && (hash || random)
}

/// `text` memuat `path` secara utuh: `/a/app` tidak cocok dengan `/a/app-2`.
fn mentions(text: &str, path: &str) -> bool {
    text.match_indices(path).any(|(at, _)| {
        let next = text[at + path.len()..].chars().next();
        !next.is_some_and(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    })
}

/// Scratchpad agent dan sisa test di folder sementara sistem.
///
/// `in_use` di sini hanya berdasarkan waktu ubah, sehingga agent yang diam lebih
/// dari 60 menit tidak ditandai. Sebelum menghapus, pemanggil wajib menjalankan
/// [`mark_in_use`] dan [`crate::files::openers`].
pub fn agent_leftovers() -> Vec<Artifact> {
    let mut roots = vec![std::env::temp_dir()];
    if cfg!(unix) {
        roots.extend(["/tmp", "/private/tmp"].map(PathBuf::from));
    }
    agent_leftovers_in(&roots, SystemTime::now())
}

/// Seperti [`agent_leftovers`] untuk folder sementara tertentu; terbesar dulu.
/// Yang diubah kurang dari 60 menit sebelum `now`, atau yang waktunya tidak
/// diketahui, ditandai `in_use`. Folder dari satu sesi agent berbagi waktu ubah
/// terbaru di antara semuanya.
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
    let mut newest: HashMap<PathBuf, Option<SystemTime>> = HashMap::new();
    for art in &found {
        let time = newest.entry(art.project.clone()).or_default();
        *time = (*time).max(art.last_used);
    }
    for art in &mut found {
        art.last_used = newest[&art.project];
        art.in_use = art
            .last_used
            .and_then(|time| now.duration_since(time).ok())
            .is_none_or(|age| age < RECENT);
    }
    sort_by_size(&mut found);
    found
}

/// Folder di bawah `root` yang namanya cocok, beserta sesinya; untuk sisa test,
/// foldernya sendiri. Milik user lain dilewati.
fn leftover_candidates(root: &Path) -> Vec<(PathBuf, ArtifactKind, PathBuf)> {
    let mut found = Vec::new();
    for entry in subdirs(root).filter(is_own) {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_agent_root_name(&name) {
            for session in agent_sessions(&path) {
                for child in ["scratchpad", "tasks"] {
                    let dir = session.join(child);
                    if is_real_dir(&dir) {
                        found.push((dir, ArtifactKind::AgentScratch, session.clone()));
                    }
                }
            }
        } else if is_temp_test_name(&name) {
            found.push((path.clone(), ArtifactKind::TempTest, path));
        }
    }
    found
}

/// Folder sesi di `<akar>/<sesi>`, `<akar>/s/<sesi>`, atau
/// `<akar>/<proyek>/<sesi>`.
fn agent_sessions(agent_root: &Path) -> Vec<PathBuf> {
    subdirs(agent_root)
        .flat_map(|group| {
            std::iter::once(group.path()).chain(subdirs(&group.path()).map(|s| s.path()))
        })
        .filter(|dir| {
            dir.file_name()
                .is_some_and(|n| is_session_id(&n.to_string_lossy()))
        })
        .collect()
}

/// `claude-<uid>`; di Windows `claude` saja.
fn is_agent_root_name(name: &str) -> bool {
    (cfg!(windows) && name == "claude") || name.strip_prefix("claude-").is_some_and(is_number)
}

/// Angka atau UUID. Wajib memuat angka agar kata seperti "facade" tidak cocok.
fn is_session_id(name: &str) -> bool {
    name.len() >= 8
        && name.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        && name.bytes().any(|b| b.is_ascii_digit())
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Hanya bentuk nama yang dibuat alat; `tmpl-project` bisa jadi kerja user.
fn is_temp_test_name(name: &str) -> bool {
    let alphanumeric = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric());
    if let Some(random) = name.strip_prefix(".tmp") {
        // Crate tempfile.
        random.len() == 6 && alphanumeric(random)
    } else if let Some(random) = name.strip_prefix("tmp.") {
        // `mktemp`.
        random.len() >= 6 && alphanumeric(random)
    } else if let Some(number) = name.strip_prefix("tmp-") {
        is_number(number)
    } else if let Some(random) = name.strip_prefix("tmp") {
        // `mkdtemp` Python.
        random.len() == 8
            && random
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    } else {
        name.starts_with("pytest-of-") || LOOSE_PREFIXES.iter().any(|p| name.starts_with(p))
    }
}

/// `/tmp` dipakai bersama; folder user lain bukan urusan user ini.
#[cfg(unix)]
fn is_own(entry: &DirEntry) -> bool {
    // SAFETY: geteuid tidak punya prasyarat dan tidak pernah gagal.
    let uid = unsafe { libc::geteuid() };
    entry.metadata().is_ok_and(|meta| owned_by(&meta, uid))
}

#[cfg(not(unix))]
fn is_own(_entry: &DirEntry) -> bool {
    true
}

#[cfg(unix)]
fn owned_by(meta: &std::fs::Metadata, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.uid() == uid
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

        // Folder `extensions` milik proyek biasa tetap dicari.
        let project = tmp.path().join("proyek/extensions/x");
        touch(project.join("package.json"));
        mkdir(project.join("node_modules"));
        assert_eq!(paths(&scan(tmp.path())), [project.join("node_modules")]);
    }

    /// Alat terpasang di folder tersembunyi home tidak dicari, tetapi folder
    /// tersembunyi di dalam proyek tetap dicari.
    #[test]
    fn hidden_and_app_data_folders_of_home_are_not_searched() {
        let home = TempDir::new().unwrap();
        let project = |dir: &str| {
            touch(home.path().join(dir).join("package.json"));
            mkdir(home.path().join(dir).join("node_modules"))
        };
        for dir in [
            ".bun/install/global",
            ".claude/skills/a",
            ".agents/skills/a",
            ".local/share/a",
            "Library/Application Support/a",
            "AppData/Local/a",
        ] {
            project(dir);
        }
        touch(home.path().join(".venv/pyvenv.cfg"));
        let worktree = project("Dev/a/.claude/worktrees/b");
        let library = project("Dev/a/Library");
        let scan = |root: &Path| {
            find_artifacts_in(root, Some(home.path()), &AtomicBool::new(false), &|_| {})
        };
        assert_eq!(paths(&scan(home.path())), [&*worktree, &*library]);
        // Penulisan lain untuk home yang sama.
        assert_eq!(scan(&home.path().canonicalize().unwrap()).len(), 2);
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

    /// Interpreter `.venv` sering symlink ke luar proyek dan perintahnya relatif,
    /// jadi hanya folder kerjanya yang menunjuk ke proyek.
    #[test]
    fn working_directory_marks_project() {
        let tmp = TempDir::new().unwrap();
        for name in ["a", "a-2"] {
            touch(tmp.path().join(name).join(".venv/pyvenv.cfg"));
        }
        mkdir(tmp.path().join("a/src"));
        for cwd in ["a", "a/src"] {
            let mut found = scan(tmp.path());
            let python = ProcInfo {
                name: "python3".into(),
                exe: Some("/usr/bin/python3".into()),
                cmd: "python script.py".into(),
                cwd: Some(tmp.path().join(cwd)),
                ..Default::default()
            };
            mark_in_use(&mut found, &[python]);
            assert_eq!(found.len(), 2);
            for art in &found {
                assert_eq!(art.in_use, art.project == tmp.path().join("a"));
            }
        }
    }

    #[test]
    fn process_at_the_workspace_root_uses_nested_projects() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("mono");
        touch(root.join("pnpm-workspace.yaml"));
        touch(root.join("packages/web/package.json"));
        mkdir(root.join("packages/web/node_modules"));
        touch(tmp.path().join("lain/package.json"));
        mkdir(tmp.path().join("lain/node_modules"));
        let at = |cwd: &Path| {
            let proc = ProcInfo {
                name: "node".into(),
                cwd: Some(cwd.to_path_buf()),
                ..Default::default()
            };
            let mut found = scan(tmp.path());
            assert_eq!(found.len(), 2);
            mark_in_use(&mut found, &[proc]);
            found.retain(|art| art.in_use);
            found.into_iter().map(|a| a.path).collect::<Vec<_>>()
        };
        assert_eq!(at(&root), [root.join("packages/web/node_modules")]);
        // Bukan akar proyek.
        assert!(at(&root.join("packages")).is_empty());
        assert!(at(tmp.path()).is_empty());

        let shell = ProcInfo {
            cwd: Some(root.clone()),
            ..Default::default()
        };
        let shell = std::slice::from_ref(&shell);
        assert_eq!(open_workspaces(shell, None).len(), 1);
        assert!(open_workspaces(shell, Some(&root)).is_empty());
        assert!(open_workspaces(shell, Some(&root.join("packages"))).is_empty());
    }

    #[test]
    fn loose_names_need_a_generated_suffix() {
        let now = SystemTime::now();
        let certain = |name: &str, idle: Duration| {
            let art = Artifact {
                path: Path::new("/tmp").join(name),
                kind: ArtifactKind::TempTest,
                project: PathBuf::new(),
                size: 0,
                last_used: Some(now - idle),
                in_use: false,
                users: Vec::new(),
                opened_checked: false,
                session: None,
            };
            is_clearly_abandoned(&art, now)
        };
        for name in [
            "codex-aB3dE6",
            "codex-0b9f1c2e-1a2b-4c3d-8e9f-001122334455",
            "jest_1a2b3c4d",
            "cargo-testxY7zQ1",
            "cargo-test-1735480000000",
            "pytest-of-rilo",
            ".tmpAbc123",
        ] {
            assert!(certain(name, 25 * HOUR), "{name}");
        }
        for name in [
            "codex-notes",
            "codex-notes2",
            "codex-Project2",
            "codex-2024-12-01",
            "codex-20241201",
            "codex-",
            "jest_rs",
            "jest_config",
            "cargo-tests",
            "cargo-test-saya",
        ] {
            assert!(!certain(name, 1000 * HOUR), "{name}");
        }
        // Sesi codex bisa hidup tapi diam; sisa test tidak.
        assert!(!certain("codex-aB3dE6", 23 * HOUR));
        assert!(certain("jest_1a2b3c4d", 2 * HOUR));
    }

    #[test]
    fn global_cache_is_in_use_while_its_tool_runs() {
        let home = TempDir::new().unwrap();
        let cache = home.path().join("cache");
        let pip = cache.join(if cfg!(windows) { "pip/Cache" } else { "pip" });
        let cargo = mkdir(home.path().join(".cargo/registry"));
        let npm = mkdir(home.path().join(".npm/_cacache"));
        let gradle = mkdir(home.path().join(".gradle/caches"));
        mkdir(pip.clone());
        for (name, expected) in [
            ("cargo", Some(&cargo)),
            ("rustc.exe", Some(&cargo)),
            ("npm", Some(&npm)),
            ("node", Some(&npm)),
            ("pip3", Some(&pip)),
            ("pip3.12", Some(&pip)),
            ("Python", Some(&pip)),
            ("python3.12", Some(&pip)),
            ("gradle", Some(&gradle)),
            ("java", Some(&gradle)),
            ("bash", None),
            ("cargo-ship", None),
        ] {
            let mut found = global_caches_in(home.path(), Some(&cache));
            assert_eq!(found.len(), 4);
            let proc = ProcInfo {
                name: name.into(),
                ..Default::default()
            };
            mark_in_use(&mut found, &[proc]);
            let used: Vec<_> = found.iter().filter(|a| a.in_use).map(|a| &a.path).collect();
            assert_eq!(used, expected.into_iter().collect::<Vec<_>>(), "{name}");
        }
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
        let old = agent.join("s/000000000001/scratchpad");
        let new = agent.join("s/000000000002/scratchpad");
        let tasks = agent.join("56d7271c-8ac2-4ad6-bef7-662284196216/tasks");
        sparse(old.join("sub/x"), 30);
        sparse(new.join("sub/x"), 20);
        sparse(tasks.join("x.output"), 10);
        mkdir(agent.join("s/000000000003/lain"));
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
        assert_eq!(found[0].project, agent.join("s/000000000001"));
    }

    /// Di Windows namanya tanpa nomor user.
    #[test]
    fn agent_folder_without_user_id_only_on_windows() {
        let tmp = TempDir::new().unwrap();
        let dir = mkdir(tmp.path().join("claude").join("s/000000000001/scratchpad"));
        let found = agent_leftovers_in(&[tmp.path().to_path_buf()], SystemTime::now());
        let expected: &[&Path] = if cfg!(windows) { &[&dir] } else { &[] };
        assert_eq!(paths(&found), expected);
    }

    #[test]
    fn agent_sessions_inside_project_folders_are_found() {
        let tmp = TempDir::new().unwrap();
        let session = tmp
            .path()
            .join("claude-501/-Users-a-Dev/56d7271c-8ac2-4ad6-bef7-662284196216");
        let expected = [
            mkdir(session.join("scratchpad")),
            mkdir(session.join("tasks")),
        ];
        mkdir(session.join("started"));
        let found = agent_leftovers_in(&[tmp.path().to_path_buf()], SystemTime::now());
        assert_eq!(paths(&found), expected);
        assert!(found.iter().all(|a| a.project == session));
    }

    #[test]
    fn utc_timestamps_parse() {
        let t = parse_utc("2026-12-29T09:57:25.262Z").unwrap();
        let secs = t.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(secs, 1_798_538_245);
        assert_eq!(parse_utc("bukan waktu"), None);
    }

    #[test]
    fn numbered_folder_takes_the_only_transcript_born_with_it() {
        let born = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let at = |s, p: &str| {
            (
                SystemTime::UNIX_EPOCH + Duration::from_secs(s),
                PathBuf::from(p),
            )
        };
        let later = SystemTime::UNIX_EPOCH + Duration::from_secs(1004);
        let found = |starts: &[_], births: &[_]| transcript_born_with(starts, born, births);
        assert_eq!(
            found(&[at(1006, "a"), at(900, "b")], &[born]),
            Some("a".into())
        );
        assert_eq!(
            found(&[at(1006, "a"), at(1009, "b")], &[born]),
            None,
            "dua calon"
        );
        assert_eq!(found(&[at(1030, "a")], &[born]), None, "terlalu jauh");
        assert_eq!(
            found(&[at(1006, "a")], &[born, later]),
            None,
            "milik folder berikutnya"
        );
    }

    #[test]
    fn claude_sessions_are_named_live_or_ended() {
        let tmp = TempDir::new().unwrap();
        let claude = tmp.path().join(".claude");
        let (live, ended) = (
            "11111111-2222-3333-4444-555555555555",
            "a1aaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        );
        let pad = |id: &str| {
            mkdir(
                tmp.path()
                    .join(format!("claude-501/-Users-a-Dev/{id}/scratchpad")),
            )
        };
        let (live_pad, ended_pad) = (pad(live), pad(ended));
        let hashed = mkdir(tmp.path().join("claude-501/s/123456789012/scratchpad"));
        fs::create_dir_all(claude.join("sessions")).unwrap();
        fs::write(
            claude.join("sessions/42.json"),
            format!(
                r#"{{"pid":42,"sessionId":"{live}","name":"Riset","startedAt":{}}}"#,
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_millis()
                    + 500
            ),
        )
        .unwrap();
        // Berkas sesi yang prosesnya sudah tidak ada tidak dihitung.
        fs::write(
            claude.join("sessions/9.json"),
            format!(r#"{{"pid":9,"sessionId":"{ended}","name":"Lama"}}"#),
        )
        .unwrap();
        fs::create_dir_all(claude.join("projects/-Users-a-Dev")).unwrap();
        fs::write(
            claude.join(format!("projects/-Users-a-Dev/{ended}.jsonl")),
            concat!(
                r#"{"type":"ai-title","aiTitle":"Judul awal"}"#,
                "\n",
                r#"{"type":"message","text":"-title\""}"#,
                "\n",
                r#"{"type":"ai-title","aiTitle":"Bersihkan cache"}"#,
                "\n"
            ),
        )
        .unwrap();
        let claude_proc = |pid| ProcInfo {
            pid,
            name: "claude".into(),
            own_user: true,
            ..Default::default()
        };
        let judge = |procs: &[ProcInfo]| {
            let mut arts = agent_leftovers_in(&[tmp.path().to_path_buf()], SystemTime::now());
            mark_sessions(&mut arts, procs, &claude);
            let of = |path: &Path| arts.iter().find(|a| a.path == path).unwrap().clone();
            (of(&live_pad), of(&ended_pad), of(&hashed))
        };

        let (l, e, h) = judge(&[claude_proc(42)]);
        assert_eq!(
            l.session,
            Some(AgentSession::Live {
                pid: 42,
                title: "Riset".into()
            })
        );
        assert!(l.in_use);
        assert_eq!(l.users, [(42, "sesi Claude \"Riset\"".to_string())]);
        assert_eq!(
            e.session,
            Some(AgentSession::Ended {
                title: Some("Bersihkan cache".into())
            })
        );
        assert!(e.users.is_empty());
        // `s/<angka>` dikenali dari waktu lahirnya: dibuat saat sesi 42 mulai.
        assert!(matches!(
            h.session,
            Some(AgentSession::Live { pid: 42, .. })
        ));

        // Ada proses claude yang tidak terdaftar: bisa saja pemiliknya.
        let (_, e, _) = judge(&[claude_proc(42), claude_proc(77)]);
        assert_eq!(e.session, None);
    }

    #[test]
    fn user_work_in_temp_is_not_a_leftover() {
        let tmp = TempDir::new().unwrap();
        for dir in [
            "tmpl-project",
            "claude/src/tasks",
            "claude-code-fork/src/tasks",
            "claude-code-fork/s/000000000001/scratchpad",
            "claude-501/src/tasks",
            "claude-501/proyek/facade-decade/tasks",
            "claude-/s/000000000001/scratchpad",
        ] {
            mkdir(tmp.path().join(dir));
        }
        let found = agent_leftovers_in(&[tmp.path().to_path_buf()], SystemTime::now());
        assert_eq!(found, []);
    }

    /// Satu folder yang baru dipakai berarti seluruh sesinya masih berjalan.
    #[test]
    fn recent_change_applies_to_the_whole_session() {
        let tmp = TempDir::new().unwrap();
        let project = tmp.path().join("claude-501/-Users-a");
        let active = project.join("00000000-0001");
        let idle = project.join("00000000-0002");
        for session in [&active, &idle] {
            for child in ["scratchpad", "tasks"] {
                age(&mkdir(session.join(child)), 2 * HOUR);
            }
        }
        touch(active.join("tasks/x.output"));
        let found = agent_leftovers_in(&[tmp.path().to_path_buf()], SystemTime::now());
        assert_eq!(found.len(), 4);
        for art in &found {
            assert_eq!(art.in_use, art.project == active, "{}", art.path.display());
        }
    }

    /// Satu file baru di antara ribuan file lama tetap terlihat, di mana pun
    /// urutannya.
    #[test]
    fn recent_file_among_many_is_noticed() {
        let tmp = TempDir::new().unwrap();
        let dir = mkdir(tmp.path().join("claude-501/s/000000000001/scratchpad"));
        for i in 0..10_050 {
            File::create(dir.join(i.to_string())).unwrap();
        }
        age(&dir, 2 * HOUR);
        let last = WalkDir::new(&dir).into_iter().last().unwrap().unwrap();
        File::options()
            .write(true)
            .open(last.path())
            .unwrap()
            .set_modified(SystemTime::now())
            .unwrap();
        let found = agent_leftovers_in(&[tmp.path().to_path_buf()], SystemTime::now());
        assert!(found[0].in_use);
    }

    #[cfg(unix)]
    #[test]
    fn only_own_entries_count() {
        use std::os::unix::fs::MetadataExt;
        let tmp = TempDir::new().unwrap();
        let meta = tmp.path().metadata().unwrap();
        assert!(owned_by(&meta, meta.uid()));
        assert!(!owned_by(&meta, meta.uid() + 1));
    }

    #[test]
    fn generated_temp_names() {
        for name in [
            ".tmpAbc123",
            "tmpab_4xyz9",
            "tmp.N4JPfOw4CJ",
            "tmp-12345",
            "pytest-of-rilo",
            "jest_rs",
            "cargo-test-x",
            "codex-x",
        ] {
            assert!(is_temp_test_name(name), "{name}");
        }
        for name in [
            "tmp",
            ".tmp",
            "tmp.",
            "tmp-",
            ".tmpAbc",
            ".tmpAbc1234",
            ".tmpAbc-12",
            "tmpdir",
            "tmpAB_4xyz9",
            "tmpl-project",
            "tmp-lama",
            "tmp.my-app",
            "random-dir",
        ] {
            assert!(!is_temp_test_name(name), "{name}");
        }
    }

    #[test]
    fn recent_limit_is_60_minutes() {
        let tmp = TempDir::new().unwrap();
        mkdir(tmp.path().join("tmpabcd1234"));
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
        for name in [".tmpAbc123", "pytest-of-rilo", "random-dir"] {
            mkdir(tmp.path().join(name));
        }
        let found = agent_leftovers_in(&[tmp.path().to_path_buf()], SystemTime::now());
        assert_eq!(
            paths(&found),
            [
                tmp.path().join(".tmpAbc123"),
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
        let inner = mkdir(outer.join("tmpinner_01"));
        let child = mkdir(inner.join("tmpchild_01"));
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
        mkdir(real.path().join("s/000000000001/scratchpad"));
        let tmp = TempDir::new().unwrap();
        let link = |to: &Path, name: &str| {
            std::os::unix::fs::symlink(to, tmp.path().join(name)).unwrap();
        };
        link(real.path(), "claude-501");
        link(real.path(), "tmplink_001");
        mkdir(tmp.path().join("claude-502"));
        link(&real.path().join("s"), "claude-502/s");
        mkdir(tmp.path().join("claude-503/s/000000000001"));
        link(
            &real.path().join("s/000000000001/scratchpad"),
            "claude-503/s/000000000001/scratchpad",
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

    #[test]
    fn open_file_inside_marks_only_its_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let mut arts: Vec<Artifact> = ["a", "b"]
            .iter()
            .map(|name| {
                let path = dir.path().join(name);
                std::fs::create_dir_all(path.join("dalam")).unwrap();
                std::fs::write(path.join("dalam/log.txt"), "isi").unwrap();
                measure(path.clone(), ArtifactKind::AgentScratch, path).unwrap()
            })
            .collect();
        let _open = std::fs::File::open(arts[1].path.join("dalam/log.txt")).unwrap();
        mark_opened(&mut arts);
        assert_eq!([arts[0].in_use, arts[1].in_use], [false, true]);
    }

    #[test]
    fn newest_files_are_probed_first() {
        let dir = tempfile::tempdir().unwrap();
        for (name, age) in [("lama", 500), ("baru", 5), ("tengah", 50)] {
            let file = std::fs::File::create(dir.path().join(name)).unwrap();
            file.set_modified(SystemTime::now() - Duration::from_secs(age))
                .unwrap();
        }
        let probes = newest_files(dir.path(), 2);
        let expected = [
            dir.path().to_path_buf(),
            dir.path().join("baru"),
            dir.path().join("tengah"),
        ];
        assert_eq!(probes, expected);
    }
}
