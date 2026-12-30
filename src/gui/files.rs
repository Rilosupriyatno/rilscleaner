//! Tab File Besar: file besar, file lama, duplikat, artefak build, dan sisa
//! agent.

use super::flow::{
    Busy, Deletion, Doomed, Event, Flow, Guard, Step, Task, ask_delete, kills_for, processes,
    unix_now,
};
use super::list::{self, Check, Hit, Row, Tag};
use super::monitor::chip;
use super::send::{Stamp, Taildrop, stamp};
use super::uninstall::{Pick, danger_button, date_cell, select_buttons};
use super::{AMBER, Confirm, DIM, TEAL, TEXT, Toast, ToastKind};
use crate::artifacts::{
    AgentSession, Artifact, ArtifactKind, agent_leftovers, classify_dir, find_artifacts,
    global_caches, mark_in_use, mark_opened,
};
use crate::dupes::{DupeGroup, find_duplicates, unsafe_deletions, validate_selection};
use crate::files::{
    DEFAULT_MIN_BYTES, OLD_DEFAULT_DAYS, OLD_DEFAULT_MIN_BYTES, ScanFilter, openers, scan_large,
};
use crate::identify::{FileKind, is_hidden, kind_of};
use crate::safety::is_protected_path;
use crate::util::{human_size, reveal};
use crate::verdict::{self, Copy, FileFacts, Verdict, users_text};
use eframe::egui;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const MB: u64 = 1024 * 1024;
const DUPE_MIN_BYTES: u64 = MB;
/// Pemakai dicari untuk sekian file terbesar seusai memindai; di Windows tiap
/// file diperiksa sendiri, jadi jauh lebih lambat.
const MAX_OPENER_CHECKS: usize = if cfg!(windows) { 200 } else { 2000 };
const IN_USE: &str = "sedang dipakai";
const OPENERS_NOTE: &str = "Pemakai milik user lain atau sistem bisa tidak terlihat, jadi file tanpa pemakai belum tentu bebas.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Big,
    Old,
    Dupes,
    Build,
    Agent,
}

impl Mode {
    const ALL: [(Mode, &str, &str); 5] = [
        (Mode::Big, "File Besar", "File di atas ukuran tertentu"),
        (
            Mode::Old,
            "File Lama",
            "File minimal 10 MB yang lama tidak dibuka atau diubah",
        ),
        (
            Mode::Dupes,
            "Duplikat",
            "File minimal 1 MB dengan isi sama persis",
        ),
        (
            Mode::Build,
            "Artefak Build",
            "Hasil build, dependensi, dan cache yang bisa dibuat ulang",
        ),
        (
            Mode::Agent,
            "Sisa Agent",
            "Folder sementara yang ditinggalkan AI agent dan test",
        ),
    ];

    fn lists_files(self) -> bool {
        matches!(self, Mode::Big | Mode::Old | Mode::Dupes)
    }

    fn can_send(self) -> bool {
        matches!(self, Mode::Big | Mode::Old)
    }
}

#[derive(Debug, Clone)]
struct Item {
    path: PathBuf,
    size: u64,
    /// Waktu untuk kolom "Diubah" atau "Terakhir dipakai".
    time: Option<SystemTime>,
    /// Keadaan file saat dipindai, bila perubahannya membatalkan penghapusan.
    stamp: Option<Stamp>,
    /// `None` untuk artefak.
    kind: Option<FileKind>,
    hidden: bool,
    /// Nomor kelompok; selalu 0 di mode tanpa kelompok.
    group: usize,
    checked: bool,
    /// Salinan duplikat yang disarankan untuk disisakan.
    original: bool,
    /// Layak menjadi satu-satunya salinan yang tersisa.
    lasting: bool,
    copy: Copy,
    modified: Option<SystemTime>,
    /// `None` bila belum diperiksa.
    users: Option<Vec<(u32, String)>>,
    artifact: Option<Artifact>,
    verdict: Verdict,
}

impl Item {
    fn file(path: PathBuf, size: u64, root: &Path) -> Self {
        Item {
            hidden: is_hidden(&path, root),
            kind: Some(kind_of(&path)),
            path,
            size,
            time: None,
            stamp: None,
            group: 0,
            checked: false,
            original: false,
            lasting: false,
            copy: Copy::No,
            modified: None,
            users: None,
            artifact: None,
            verdict: Verdict::default(),
        }
    }

    fn kind_label(&self) -> &'static str {
        match (&self.artifact, self.kind) {
            (Some(art), _) => art.kind.label(),
            (None, Some(kind)) => kind.label(),
            (None, None) => "",
        }
    }
}

#[derive(Debug, Clone)]
struct Group {
    title: String,
    open: bool,
}

/// Hasil pindai satu mode.
#[derive(Default)]
struct Page {
    scanned: bool,
    stopped: bool,
    skipped: usize,
    items: Vec<Item>,
    /// Kosong di mode tanpa kelompok.
    groups: Vec<Group>,
    /// Di mode Duplikat, nomornya sama dengan `groups`.
    dupes: Vec<DupeGroup>,
    kind: Option<FileKind>,
    hidden_only: bool,
    /// Alasan pilihan ditolak inti; hilang saat pilihannya berubah.
    block: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line {
    Group(usize),
    Item(usize),
}

impl Page {
    fn shows(&self, item: &Item) -> bool {
        (!self.hidden_only || item.hidden) && (self.kind.is_none() || item.kind == self.kind)
    }

    /// Yang dicentang dan lolos filter: yang tidak terlihat tidak pernah ikut
    /// dihapus. Isi kelompok yang ditutup tetap ikut.
    fn chosen(&self) -> impl Iterator<Item = &Item> {
        self.items
            .iter()
            .filter(|item| item.checked && self.shows(item) && !item.verdict.is_blocked())
    }

    /// Baris tabel; `items` sudah urut per kelompok.
    fn lines(&self) -> Vec<Line> {
        let mut lines = Vec::new();
        let mut last = None;
        for (i, item) in self.items.iter().enumerate() {
            if !self.shows(item) {
                continue;
            }
            if let Some(group) = self.groups.get(item.group) {
                if last != Some(item.group) {
                    lines.push(Line::Group(item.group));
                    last = Some(item.group);
                }
                if !group.open {
                    continue;
                }
            }
            lines.push(Line::Item(i));
        }
        lines
    }

    /// Alasan pilihan ini tidak boleh dihapus. Pemeriksaan cepat untuk tiap
    /// frame; inti memeriksa ulang dengan path aslinya sebelum menghapus.
    fn blocked(&self) -> Option<String> {
        if self.block.is_some() {
            return self.block.clone();
        }
        let mut kept = vec![false; self.dupes.len()];
        for item in &self.items {
            if let Some(kept) = kept.get_mut(item.group) {
                *kept |= !(item.checked && self.shows(item));
            }
        }
        let full = self
            .items
            .iter()
            .find(|item| kept.get(item.group) == Some(&false))?;
        let name = full.path.file_name().unwrap_or_default().to_string_lossy();
        Some(format!("Sisakan minimal satu salinan \"{name}\""))
    }

    fn remove(&mut self, gone: &HashSet<PathBuf>) {
        self.items.retain(|item| !gone.contains(&item.path));
        for group in &mut self.dupes {
            group.files.retain(|path| !gone.contains(path));
        }
        // Salinan terakhir bukan duplikat lagi.
        let dupes = &self.dupes;
        self.items
            .retain(|item| dupes.get(item.group).is_none_or(|g| g.files.len() > 1));
    }

    fn clear(&mut self) {
        self.block = None;
        self.items.iter_mut().for_each(|item| item.checked = false);
    }

    /// Hanya baris yang terlihat, jadi isi kelompok yang ditutup tidak ikut.
    fn select(&mut self, pick: Pick) {
        self.clear();
        for line in self.lines() {
            if let Line::Item(i) = line {
                self.items[i].checked = pick.takes(&self.items[i].verdict);
            }
        }
    }

    /// Untuk tiap kelompok duplikat: masih ada salinan layak yang tidak dipilih.
    fn kept_copies(&self) -> Vec<bool> {
        let mut kept = vec![false; self.dupes.len()];
        for item in &self.items {
            if let Some(kept) = kept.get_mut(item.group) {
                *kept |= item.lasting && !(item.checked && self.shows(item));
            }
        }
        kept
    }

    /// Nilai tiap file. Yang tidak ada di `openers` belum diperiksa. Duplikat yang aman langsung dicentang. Menyentuh disk, jadi hanya di
    /// thread latar.
    fn judge(&mut self, openers: &Openers, home: Option<&Path>) {
        let now = SystemTime::now();
        let dupes = !self.dupes.is_empty();
        // Yang disisakan: salinan layak yang tertua, atau yang tertua saja.
        let mut keep: Vec<Option<usize>> = vec![None; self.dupes.len()];
        if dupes {
            for (i, item) in self.items.iter_mut().enumerate() {
                item.lasting = verdict::is_lasting_copy(&item.path, home);
                item.original = false;
                if item.lasting && keep[item.group].is_none() {
                    keep[item.group] = Some(i);
                }
            }
        }
        let kept: Vec<bool> = keep.iter().map(Option::is_some).collect();
        for (i, item) in self.items.iter().enumerate() {
            if let Some(keep) = keep.get_mut(item.group) {
                keep.get_or_insert(i);
            }
        }
        for i in keep.into_iter().flatten() {
            self.items[i].original = true;
        }
        for item in &mut self.items {
            item.users = openers.get(&item.path).cloned();
            item.copy = match (dupes, item.original) {
                (false, _) => Copy::No,
                (true, true) => Copy::Original,
                (true, false) => Copy::Duplicate {
                    kept: kept[item.group],
                },
            };
            let facts = FileFacts {
                path: &item.path,
                kind: item.kind.unwrap_or(FileKind::Other),
                modified: item.modified,
                users: item.users.as_deref(),
                protected: is_protected_path(&item.path),
                copy: item.copy,
            };
            item.verdict = verdict::file(&facts, home, now);
            item.checked = dupes && item.verdict.is_safe();
        }
    }
}

fn dupe_page(dupes: Vec<DupeGroup>, root: &Path) -> Page {
    let mut items = Vec::new();
    for (group, dupe) in dupes.iter().enumerate() {
        for path in &dupe.files {
            let mut item = Item::file(path.clone(), dupe.size, root);
            item.time = stamp(path).and_then(|(_, modified)| modified);
            item.group = group;
            item.modified = item.time;
            items.push(item);
        }
    }
    let groups = dupes
        .iter()
        .map(|dupe| Group {
            title: dupe.files[0]
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            open: true,
        })
        .collect();
    Page {
        items,
        groups,
        dupes,
        ..Default::default()
    }
}

/// Keterangan sesi Claude pemilik sebuah kelompok sisa agent.
fn session_label(session: Option<&AgentSession>) -> String {
    match session {
        Some(AgentSession::Live { pid, title }) => format!("Sesi aktif \"{title}\" ({pid})"),
        Some(AgentSession::Ended { title: Some(title) }) => format!("Sesi selesai \"{title}\""),
        Some(AgentSession::Ended { title: None }) => "Sesi selesai".into(),
        None => "Sesi tidak dikenali".into(),
    }
}

/// Dikelompokkan per proyek atau sesi; kelompok terbesar dulu.
fn artifact_page(arts: Vec<Artifact>, home: Option<&Path>) -> Page {
    let mut totals: HashMap<PathBuf, u64> = HashMap::new();
    let mut sessions: HashMap<PathBuf, String> = HashMap::new();
    for art in &arts {
        *totals.entry(art.project.clone()).or_default() += art.size;
        if art.kind == ArtifactKind::AgentScratch {
            sessions.insert(art.project.clone(), session_label(art.session.as_ref()));
        }
    }
    let mut projects: Vec<(PathBuf, u64)> = totals.into_iter().collect();
    projects.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let numbers: HashMap<&PathBuf, usize> = projects
        .iter()
        .enumerate()
        .map(|(i, (project, _))| (project, i))
        .collect();
    let now = SystemTime::now();
    let mut items: Vec<Item> = arts
        .into_iter()
        .map(|art| {
            let verdict = verdict::artifact(&art, home, now);
            Item {
                path: art.path.clone(),
                size: art.size,
                time: art.last_used,
                modified: art.last_used,
                stamp: None,
                kind: None,
                hidden: false,
                group: numbers[&art.project],
                // Cache global dipakai semua proyek, jadi user memilihnya sendiri.
                checked: verdict.is_safe() && art.kind != ArtifactKind::GlobalCache,
                original: false,
                lasting: false,
                copy: Copy::No,
                users: Some(art.users.clone()),
                artifact: Some(art),
                verdict,
            }
        })
        .collect();
    items.sort_by_key(|item| (item.group, std::cmp::Reverse(item.size)));
    let groups = projects
        .iter()
        .map(|(project, _)| Group {
            title: match sessions.get(project) {
                Some(label) => format!("{label} — {}", project.display()),
                None => project.display().to_string(),
            },
            open: true,
        })
        .collect();
    Page {
        items,
        groups,
        ..Default::default()
    }
}

struct Request {
    mode: Mode,
    root: PathBuf,
    min_bytes: u64,
    days: u32,
}

/// Berjalan di thread latar.
fn scan(request: &Request, cancel: &AtomicBool, progress: &AtomicU64) -> Page {
    let step = |count| progress.store(count, Ordering::Relaxed);
    let (root, home) = (&request.root, dirs::home_dir());
    let files = |filter: ScanFilter| {
        let old = filter.older_than_days.is_some();
        let result = scan_large(root, &filter, cancel, &step);
        let items = result.files.into_iter().map(|file| Item {
            time: if old { file.last_used } else { file.modified },
            modified: file.modified,
            // File lama yang berubah lagi berarti sudah dipakai.
            stamp: old.then_some((file.size, file.modified)),
            hidden: file.hidden,
            kind: Some(file.kind),
            path: file.path,
            size: file.size,
            group: 0,
            checked: false,
            original: false,
            lasting: false,
            copy: Copy::No,
            users: None,
            artifact: None,
            verdict: Verdict::default(),
        });
        Page {
            items: items.collect(),
            skipped: result.skipped,
            ..Default::default()
        }
    };
    let mut page = match request.mode {
        Mode::Big => files(ScanFilter {
            min_bytes: request.min_bytes,
            older_than_days: None,
        }),
        Mode::Old => files(ScanFilter {
            min_bytes: OLD_DEFAULT_MIN_BYTES,
            older_than_days: Some(request.days),
        }),
        Mode::Dupes => dupe_page(find_duplicates(root, DUPE_MIN_BYTES, cancel, &step), root),
        Mode::Build => {
            let mut arts = find_artifacts(root, cancel, &step);
            let mut seen: HashSet<PathBuf> = arts.iter().map(|a| a.path.clone()).collect();
            if !cancel.load(Ordering::Relaxed) {
                arts.extend(
                    global_caches()
                        .into_iter()
                        .filter(|a| seen.insert(a.path.clone())),
                );
            }
            mark_in_use(&mut arts, &processes());
            artifact_page(arts, home.as_deref())
        }
        Mode::Agent => {
            let mut arts = agent_leftovers();
            mark_in_use(&mut arts, &processes());
            mark_opened(&mut arts);
            artifact_page(arts, home.as_deref())
        }
    };
    if request.mode.lists_files() {
        let paths = page.items.iter().take(MAX_OPENER_CHECKS);
        let paths: Vec<PathBuf> = paths.map(|item| item.path.clone()).collect();
        page.judge(&openers(&paths), home.as_deref());
    }
    page.scanned = true;
    page.stopped = cancel.load(Ordering::Relaxed);
    page
}

/// Keadaan terbaru artefak yang sama; yang hilang atau bukan artefak lagi tidak
/// ikut. Lambat, jadi hanya di thread latar.
///
/// Yang di `attempted` sudah lolos pemeriksaan lalu gagal dihapus. Percobaan itu
/// sendiri mengubah waktu dan isinya, jadi hanya pemakaian oleh proses yang
/// dinilai lagi. `leftovers` memindai sisa agent.
fn recheck(
    mode: Mode,
    arts: &[Artifact],
    attempted: &HashSet<PathBuf>,
    leftovers: &dyn Fn() -> Vec<Artifact>,
) -> Vec<Artifact> {
    let is_dir = |a: &Artifact| a.path.symlink_metadata().is_ok_and(|meta| meta.is_dir());
    let idle = |a: &Artifact| Artifact {
        in_use: false,
        ..a.clone()
    };
    let (tried, arts): (Vec<&Artifact>, Vec<&Artifact>) =
        arts.iter().partition(|a| attempted.contains(&a.path));
    let mut now: Vec<Artifact> = if arts.is_empty() {
        Vec::new()
    } else if mode == Mode::Agent {
        // Sekaligus menilai ulang waktu ubah tiap sesi.
        let wanted: HashSet<&PathBuf> = arts.iter().map(|a| &a.path).collect();
        let mut fresh = leftovers();
        fresh.retain(|a| wanted.contains(&a.path));
        fresh
    } else {
        let same = |a: &&&Artifact| match a.kind {
            ArtifactKind::GlobalCache => is_dir(a),
            kind => classify_dir(&a.path) == Some(kind),
        };
        arts.iter().filter(same).map(|a| idle(a)).collect()
    };
    now.extend(tried.into_iter().filter(|a| is_dir(a)).map(idle));
    mark_in_use(&mut now, &processes());
    mark_opened(&mut now);
    now
}

/// Artefak yang batal dihapus: hilang, atau baru terlihat dipakai setelah user
/// memilihnya. Yang sudah berlabel "sedang dipakai" saat dipilih tetap ikut.
fn newly_unsafe(chosen: &[Artifact], now: &[Artifact]) -> Vec<(PathBuf, String)> {
    chosen
        .iter()
        .filter_map(|art| {
            let reason = match now.iter().find(|n| n.path == art.path) {
                None => "sudah hilang atau berubah",
                Some(n) if n.in_use && !art.in_use => "baru saja terlihat dipakai",
                Some(_) => return None,
            };
            Some((art.path.clone(), reason.to_string()))
        })
        .collect()
}

fn prepare_artifacts(mode: Mode, mut arts: Vec<Artifact>) -> Step {
    let fresh = recheck(mode, &arts, &HashSet::new(), &agent_leftovers);
    let rejected = newly_unsafe(&arts, &fresh);
    let skipped: HashSet<&PathBuf> = rejected.iter().map(|(path, _)| path).collect();
    arts.retain(|a| !skipped.contains(&a.path));
    if arts.is_empty() {
        let text = "Semua yang dipilih baru saja dipakai atau sudah berubah. Pindai ulang.";
        return Step::End(ToastKind::Info, text.into());
    }
    let mut note = String::from(
        "Pemakaian tidak selalu terdeteksi, jadi pastikan tidak ada build atau agent yang \
         sedang memakainya.",
    );
    let in_use = arts.iter().filter(|a| a.in_use).count();
    if in_use > 0 {
        note += &format!("\nPeringatan: {in_use} item yang dipilih sedang dipakai.");
    }
    if !rejected.is_empty() {
        note += &format!(
            "\n{} item dilewati karena baru dipakai atau berubah.",
            rejected.len()
        );
    }
    let (home, now) = (dirs::home_dir(), SystemTime::now());
    let items = arts.iter().map(|art| {
        // Pemakai dan waktu ubahnya bisa berbeda dari saat dipindai.
        let latest = fresh.iter().find(|f| f.path == art.path).unwrap_or(art);
        Doomed {
            path: art.path.clone(),
            size: art.size,
            verdict: verdict::artifact(latest, home.as_deref(), now),
        }
    });
    Step::Ask(ask_delete(Deletion {
        title: format!("Hapus {} artefak?", arts.len()),
        note,
        // Tiap artefak diperiksa sekaligus: pemeriksaannya memindai ulang temp.
        batches: vec![items.collect()],
        kills: Vec::new(),
        untouched: Vec::new(),
        permanent: false,
        guard: artifact_guard(mode, arts, agent_leftovers),
    }))
}

fn artifact_guard(
    mode: Mode,
    arts: Vec<Artifact>,
    leftovers: impl Fn() -> Vec<Artifact> + Send + Sync + 'static,
) -> Guard {
    let attempted = Mutex::new(HashSet::new());
    Arc::new(move |paths| {
        let mut batch = arts.clone();
        batch.retain(|a| paths.contains(&a.path));
        let mut attempted = attempted.lock().unwrap_or_else(|e| e.into_inner());
        let rejected = newly_unsafe(&batch, &recheck(mode, &batch, &attempted, &leftovers));
        // Yang lolos langsung dihapus; bila datang lagi, itu percobaan ulang.
        let refused = |path: &PathBuf| rejected.iter().any(|(p, _)| p == path);
        attempted.extend(paths.iter().filter(|path| !refused(path)).cloned());
        rejected
    })
}

struct Chosen {
    path: PathBuf,
    size: u64,
    stamp: Option<Stamp>,
    group: usize,
    copy: Copy,
}

/// Untuk tiap kelompok: salinan layak yang tidak dipilih dan masih ada.
fn kept_copies(dupes: &[DupeGroup], chosen: &[PathBuf], home: Option<&Path>) -> Vec<bool> {
    let chosen: HashSet<&PathBuf> = chosen.iter().collect();
    let kept = |path: &PathBuf| {
        !chosen.contains(path) && verdict::is_lasting_copy(path, home) && stamp(path).is_some()
    };
    dupes.iter().map(|d| d.files.iter().any(kept)).collect()
}

/// Penilaian terakhir sebelum dialog, dengan keadaan dan pemakai sekarang.
fn doomed(chosen: Chosen, found: &Openers, home: Option<&Path>) -> Doomed {
    let facts = FileFacts {
        path: &chosen.path,
        kind: kind_of(&chosen.path),
        modified: stamp(&chosen.path).and_then(|(_, modified)| modified),
        users: found.get(&chosen.path).map(Vec::as_slice),
        protected: is_protected_path(&chosen.path),
        copy: chosen.copy,
    };
    Doomed {
        verdict: verdict::file(&facts, home, SystemTime::now()),
        path: chosen.path,
        size: chosen.size,
    }
}

/// Menolak yang bukan file biasa lagi, berubah sejak `stamps` dicatat, atau
/// tidak tercatat di sana.
fn unchanged_guard(stamps: HashMap<PathBuf, Stamp>) -> Guard {
    Arc::new(move |paths| {
        paths
            .iter()
            .filter_map(|path| {
                let reason = match (stamp(path), stamps.get(path)) {
                    (None, _) => "sudah hilang atau bukan file biasa",
                    (Some(now), Some(before)) if now == *before => return None,
                    _ => "berubah sejak dipilih",
                };
                Some((path.clone(), reason.to_string()))
            })
            .collect()
    })
}

/// `kept` dari [`kept_copies`] saat dialog disiapkan: kelompok yang waktu itu
/// menyisakan salinan layak harus tetap menyisakannya, bukan hanya salinan di
/// cache.
fn dupe_guard(groups: Vec<DupeGroup>, kept: Vec<bool>, home: Option<PathBuf>) -> Guard {
    Arc::new(move |paths| {
        let batch: HashSet<PathBuf> = paths.iter().cloned().collect();
        unsafe_deletions(&groups, &batch, |group, path| {
            !kept[group] || verdict::is_lasting_copy(path, home.as_deref())
        })
    })
}

/// `dupes` kosong di luar mode Duplikat.
fn prepare_files(chosen: Vec<Chosen>, dupes: Vec<DupeGroup>) -> Step {
    let paths: Vec<PathBuf> = chosen.iter().map(|c| c.path.clone()).collect();
    if let Err(why) = validate_selection(&dupes, &paths.iter().cloned().collect()) {
        return Step::Blocked(why);
    }
    let asked_at = unix_now();
    let found = openers(&paths);
    let home = dirs::home_dir();
    let kept = kept_copies(&dupes, &paths, home.as_deref());
    let judge = |mut chosen: Chosen| {
        if let Copy::Duplicate { .. } = chosen.copy {
            chosen.copy = Copy::Duplicate {
                kept: kept[chosen.group],
            };
        }
        doomed(chosen, &found, home.as_deref())
    };
    let (kills, untouched) = kills_for(&found, &processes(), asked_at);
    let stamps = chosen
        .iter()
        // Tanpa catatan saat dipindai (mode File Besar), keadaan sekarang yang dicatat.
        .filter_map(|c| Some((c.path.clone(), c.stamp.or_else(|| stamp(&c.path))?)))
        .collect();
    let mut batches: Vec<Vec<Doomed>> = Vec::new();
    let guard = if dupes.is_empty() {
        batches.push(chosen.into_iter().map(judge).collect());
        unchanged_guard(stamps)
    } else {
        // Per kelompok, supaya isinya dibaca ulang tepat sebelum dihapus.
        batches.resize_with(dupes.len(), Vec::new);
        for c in chosen {
            batches[c.group].push(judge(c));
        }
        batches.retain(|batch| !batch.is_empty());
        dupe_guard(dupes, kept, home)
    };
    Step::Ask(ask_delete(Deletion {
        title: format!("Hapus {} file?", paths.len()),
        note: OPENERS_NOTE.into(),
        batches,
        kills,
        untouched,
        permanent: false,
        guard,
    }))
}

struct Scan {
    mode: Mode,
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    task: Task<Page>,
}

type Openers = HashMap<PathBuf, Vec<(u32, String)>>;

pub struct Files {
    ctx: egui::Context,
    mode: Mode,
    pages: [Page; Mode::ALL.len()],
    root: String,
    build_root: String,
    min_mb: u64,
    days: u32,
    scan: Option<Scan>,
    flow: Flow,
    /// Mode yang sedang dihapus.
    deleting: Mode,
    taildrop: Taildrop,
    /// File terkirim yang menunggu giliran ditanyakan untuk dihapus.
    sent: Vec<(PathBuf, Stamp)>,
    toasts: Vec<Toast>,
}

/// `~` di awal diganti folder home.
fn expand(text: &str, home: Option<&Path>) -> PathBuf {
    let text = text.trim();
    match (text.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(text),
    }
}

impl Files {
    pub fn new(ctx: &egui::Context) -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let development = home.join("Development");
        let build_root = if development.is_dir() {
            &development
        } else {
            &home
        };
        Files {
            ctx: ctx.clone(),
            mode: Mode::Big,
            pages: Default::default(),
            root: home.display().to_string(),
            build_root: build_root.display().to_string(),
            min_mb: DEFAULT_MIN_BYTES / MB,
            days: OLD_DEFAULT_DAYS,
            scan: None,
            flow: Flow::new(ctx),
            deleting: Mode::Big,
            taildrop: Taildrop::new(ctx),
            sent: Vec::new(),
            toasts: Vec::new(),
        }
    }

    fn page(&mut self, mode: Mode) -> &mut Page {
        &mut self.pages[mode as usize]
    }

    fn start_scan(&mut self) {
        let mode = self.mode;
        let text = if mode == Mode::Build {
            &self.build_root
        } else {
            &self.root
        };
        let root = expand(text, dirs::home_dir().as_deref());
        if mode != Mode::Agent && !(root.is_absolute() && root.is_dir()) {
            let text = format!("Folder tidak ditemukan: {}", root.display());
            self.toasts.push(Toast::new(ToastKind::Error, text));
            return;
        }
        let request = Request {
            mode,
            root,
            min_bytes: self.min_mb * MB,
            days: self.days,
        };
        let (cancel, progress) = (Arc::<AtomicBool>::default(), Arc::<AtomicU64>::default());
        let (stop, count) = (cancel.clone(), progress.clone());
        let task = Task::spawn(&self.ctx, move |feed| {
            feed.send(scan(&request, &stop, &count));
        });
        *self.page(mode) = Page::default();
        self.scan = Some(Scan {
            mode,
            cancel,
            progress,
            task,
        });
    }

    /// Ambil hasil dari thread latar; mengembalikan toast untuk ditampilkan.
    pub fn poll(&mut self) -> Vec<Toast> {
        if let Some(scan) = &mut self.scan {
            let mode = scan.mode;
            if let Some(page) = scan.task.poll().pop() {
                self.scan = None;
                *self.page(mode) = page;
            } else if scan.task.is_finished() {
                self.scan = None;
                let text = "Pemindaian terhenti karena kesalahan internal.";
                self.toasts.push(Toast::new(ToastKind::Error, text));
            }
        }
        match self.flow.poll() {
            None => {}
            Some(Event::Toast(toast)) => self.toasts.push(toast),
            Some(Event::Blocked(why)) => {
                let mode = self.deleting;
                self.page(mode).block = Some(why);
            }
            Some(Event::Done(outcome)) => {
                let gone = outcome.gone();
                self.pages.iter_mut().for_each(|page| page.remove(&gone));
                self.toasts.extend(outcome.toasts());
            }
        }
        let sent = self.taildrop.poll();
        self.sent.extend(sent);
        if !self.sent.is_empty() && !self.flow.is_busy() {
            let chosen = std::mem::take(&mut self.sent)
                .into_iter()
                .map(|(path, stamp)| Chosen {
                    path,
                    size: stamp.0,
                    stamp: Some(stamp),
                    group: 0,
                    copy: Copy::No,
                })
                .collect();
            self.flow.start(Busy::new("Menyiapkan…"), move |_| {
                prepare_files(chosen, Vec::new())
            });
        }
        std::mem::take(&mut self.toasts)
    }

    fn start_delete(&mut self) {
        let mode = self.mode;
        self.deleting = mode;
        let page = &self.pages[mode as usize];
        let busy = Busy::new("Memeriksa pemakaian…");
        if mode.lists_files() {
            let chosen = page.chosen().map(|item| Chosen {
                path: item.path.clone(),
                size: item.size,
                stamp: item.stamp,
                group: item.group,
                copy: item.copy,
            });
            let (chosen, dupes) = (chosen.collect(), page.dupes.clone());
            self.flow.start(busy, move |_| prepare_files(chosen, dupes));
        } else {
            let arts = page.chosen().filter_map(|item| item.artifact.clone());
            let arts = arts.collect();
            self.flow
                .start(busy, move |_| prepare_artifacts(mode, arts));
        }
    }

    pub fn dialog_open(&self) -> bool {
        self.taildrop.dialog_open()
    }

    pub fn show_dialog(&mut self, ctx: &egui::Context) {
        self.taildrop.show_dialog(ctx);
    }

    /// Dipanggil saat aplikasi ditutup.
    pub fn shutdown(&mut self) {
        if let Some(scan) = &self.scan {
            scan.cancel.store(true, Ordering::Relaxed);
        }
        self.taildrop.shutdown();
    }

    /// Mengembalikan dialog yang harus dibuka.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<Confirm> {
        let confirm = if ui.is_enabled() {
            self.flow.confirm()
        } else {
            None
        };
        ui.horizontal(|ui| {
            ui.heading("File Besar");
            self.flow.status(ui);
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            for (mode, name, help) in Mode::ALL {
                let active = self.mode == mode;
                if chip(ui, name, None, active).on_hover_text(help).clicked() {
                    self.mode = mode;
                }
            }
        });
        ui.add_space(4.0);
        self.scan_bar(ui);
        self.taildrop.show_transfers(ui);
        if self.flow.is_busy() {
            ui.disable();
        }
        if self.pages[self.mode as usize].scanned {
            self.results(ui);
        } else {
            let scanning = self.scan.as_ref().is_some_and(|s| s.mode == self.mode);
            let text = match self.mode {
                _ if scanning => "Memindai… hasilnya tampil setelah selesai atau dibatalkan.",
                Mode::Big | Mode::Old | Mode::Dupes => {
                    "Pilih folder lalu tekan Scan. File tersembunyi ikut dipindai; disk lain \
                     yang terpasang di dalam folder itu tidak."
                }
                Mode::Build => "Pilih folder proyek lalu tekan Scan. Cache global ikut dicari.",
                Mode::Agent => "Tekan Scan untuk mencari sisa agent di folder sementara.",
            };
            list::placeholder(ui, text);
        }
        confirm
    }

    fn scan_bar(&mut self, ui: &mut egui::Ui) {
        if let Some(scan) = &self.scan {
            ui.horizontal(|ui| {
                ui.spinner();
                let cancelling = scan.cancel.load(Ordering::Relaxed);
                let count = scan.progress.load(Ordering::Relaxed);
                let name = Mode::ALL[scan.mode as usize].1;
                ui.label(format!("Memindai {name}… {count} entri diperiksa"));
                let button = egui::Button::new(if cancelling {
                    "Membatalkan…"
                } else {
                    "Batal"
                });
                if ui.add_enabled(!cancelling, button).clicked() {
                    scan.cancel.store(true, Ordering::Relaxed);
                }
            });
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            return;
        }
        let mode = self.mode;
        // Memindai ulang akan mengganti daftar yang sedang dihapus.
        let idle = !self.flow.is_busy();
        ui.add_enabled_ui(idle, |ui| {
            if mode != Mode::Agent {
                ui.horizontal(|ui| {
                    ui.label("Folder");
                    let root = if mode == Mode::Build {
                        &mut self.build_root
                    } else {
                        &mut self.root
                    };
                    ui.add(egui::TextEdit::singleline(root).desired_width(380.0))
                        .on_hover_text("Ketik path, atau jatuhkan folder ke jendela ini");
                    for (name, path) in shortcuts() {
                        if ui.button(name).clicked() {
                            *root = path.display().to_string();
                        }
                    }
                    let dropped = ui.input(|i| i.raw.dropped_files.first()?.path.clone());
                    if let Some(path) = dropped.filter(|p| p.is_dir()) {
                        *root = path.display().to_string();
                    }
                });
            }
            ui.horizontal(|ui| {
                match mode {
                    Mode::Big => {
                        ui.label("Ukuran minimum");
                        let slider = egui::Slider::new(&mut self.min_mb, 100..=10 * 1024)
                            .logarithmic(true)
                            .custom_formatter(|mb, _| human_size(mb as u64 * MB))
                            .custom_parser(parse_mb);
                        ui.add(slider);
                    }
                    Mode::Old => {
                        ui.label("Tidak dipakai selama");
                        ui.add(egui::Slider::new(&mut self.days, 30..=1095).suffix(" hari"));
                    }
                    _ => {}
                }
                let scan = egui::Button::new(
                    egui::RichText::new("Scan")
                        .strong()
                        .color(egui::Color32::BLACK),
                )
                .fill(TEAL);
                if ui.add(scan).clicked() {
                    self.start_scan();
                }
            });
        });
        ui.add_space(4.0);
    }

    fn results(&mut self, ui: &mut egui::Ui) {
        let mode = self.mode;
        let page = &mut self.pages[mode as usize];
        if mode.lists_files() && !page.items.is_empty() {
            page.filters(ui);
        }
        let (mut delete, mut send) = (false, false);
        ui.horizontal_wrapped(|ui| {
            let blocked = page.blocked();
            let count = page.chosen().count();
            let size = page.chosen().map(|item| item.size).sum();
            let name = if mode.lists_files() {
                "Hapus Paksa terpilih"
            } else {
                "Hapus terpilih"
            };
            let text = format!("{name} ({count}  ·  {})", human_size(size));
            delete = danger_button(ui, count > 0 && blocked.is_none(), text);
            if mode.can_send() {
                send = self.taildrop.button(ui, count);
            }
            if let Some(pick) = select_buttons(ui) {
                page.select(pick);
            }
            match blocked {
                Some(why) => ui.colored_label(AMBER, why),
                None => ui.colored_label(DIM, page.summary()),
            };
        });
        ui.add_space(4.0);
        page.table(ui, mode);
        if delete {
            self.start_delete();
        } else if send {
            let files = self.pages[mode as usize].chosen();
            let files = files.map(|item| (item.path.clone(), item.size)).collect();
            self.taildrop.open(files);
        }
    }
}

/// Angka di kotak slider: "2 GB", "700 MB", atau megabyte tanpa satuan.
fn parse_mb(text: &str) -> Option<f64> {
    let text = text.trim().to_lowercase().replace(',', ".");
    let (number, scale) = if let Some(number) = text.strip_suffix("gb") {
        (number, 1024.0)
    } else {
        (text.strip_suffix("mb").unwrap_or(&text), 1.0)
    };
    Some(number.trim().parse::<f64>().ok()? * scale)
}

fn shortcuts() -> Vec<(&'static str, PathBuf)> {
    let temp = if cfg!(windows) {
        ("%TEMP%", std::env::temp_dir())
    } else {
        ("/tmp", PathBuf::from("/tmp"))
    };
    let home = dirs::home_dir();
    let development = home.as_ref().map(|h| h.join("Development"));
    [
        ("Home", home),
        ("Downloads", dirs::download_dir()),
        (temp.0, Some(temp.1)),
        ("Development", development.filter(|p| p.is_dir())),
    ]
    .into_iter()
    .filter_map(|(name, path)| Some((name, path?)))
    .collect()
}

impl Page {
    fn summary(&self) -> String {
        let total = self.items.iter().map(|item| item.size).sum();
        let mut text = format!("{} item, {}", self.items.len(), human_size(total));
        if self.skipped > 0 {
            text += &format!("  ·  {} tidak terbaca", self.skipped);
        }
        if self.stopped {
            text += "  ·  dibatalkan, hasil belum lengkap";
        }
        text
    }

    fn filters(&mut self, ui: &mut egui::Ui) {
        let mut kinds: Vec<(FileKind, usize)> = Vec::new();
        for kind in self.items.iter().filter_map(|item| item.kind) {
            match kinds.iter_mut().find(|(k, _)| *k == kind) {
                Some((_, count)) => *count += 1,
                None => kinds.push((kind, 1)),
            }
        }
        kinds.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        ui.horizontal_wrapped(|ui| {
            let hidden = self.items.iter().filter(|item| item.hidden).count();
            if chip(ui, "Hanya tersembunyi", Some(hidden), self.hidden_only).clicked() {
                self.hidden_only = !self.hidden_only;
                self.block = None;
            }
            for (kind, count) in kinds {
                let active = self.kind == Some(kind);
                if chip(ui, kind.label(), Some(count), active).clicked() {
                    self.kind = (!active).then_some(kind);
                    self.block = None;
                }
            }
        });
    }

    fn table(&mut self, ui: &mut egui::Ui, mode: Mode) {
        let lines = self.lines();
        if lines.is_empty() {
            let text = if !self.items.is_empty() {
                "Tidak ada yang cocok dengan filter."
            } else if self.stopped {
                "Pemindaian dibatalkan sebelum menemukan apa pun."
            } else {
                "Tidak ditemukan apa pun. Bersih!"
            };
            list::placeholder(ui, text);
            return;
        }
        let time = match mode {
            Mode::Big | Mode::Dupes => "Diubah",
            _ => "Terakhir dipakai",
        };
        let files = [
            ("Dipakai oleh", 130.0),
            ("Jenis", 90.0),
            ("Ukuran", 76.0),
            (time, 100.0),
        ];
        let artifacts = [
            ("Dipakai oleh", 130.0),
            ("Jenis", 150.0),
            ("Ukuran", 76.0),
            (time, 100.0),
        ];
        let columns: &list::Columns = if mode.lists_files() {
            &files
        } else {
            &artifacts
        };
        let details = self.group_details();
        let kept = self.kept_copies();
        let indent = if self.groups.is_empty() { 0.0 } else { 20.0 };
        list::table(ui, "Nama", columns, lines.len(), |ui, i, rect| {
            let item = match lines[i] {
                Line::Group(g) => {
                    let id = egui::Id::new(("group", mode as usize, g));
                    let group = &mut self.groups[g];
                    if list::group_row(ui, rect, id, group.open, &group.title, &details[g]) {
                        group.open = !group.open;
                    }
                    return;
                }
                Line::Item(i) => &mut self.items[i],
            };
            let users = item.users.as_deref();
            let verdict = match item.copy {
                Copy::Duplicate { kept: true } if !kept[item.group] => {
                    item.verdict.without_kept_copy()
                }
                _ => item.verdict.clone(),
            };
            let cells = vec![
                users_cell(users),
                (item.kind_label().into(), DIM),
                (human_size(item.size), TEXT),
                date_cell(item.time),
            ];
            let row = Row {
                path: &item.path,
                check: if item.verdict.is_blocked() {
                    Check::Locked
                } else {
                    Check::from(item.checked)
                },
                indent,
                tags: tags(item),
                cells,
                verdict: &verdict,
                used_by: users_text(users),
            };
            match list::path_row(ui, rect, &row, columns) {
                Some(Hit::Toggle) => {
                    item.checked = !item.checked;
                    self.block = None;
                }
                Some(Hit::Reveal) => reveal(&item.path),
                None => {}
            }
        });
    }

    /// Keterangan kanan tiap kepala kelompok.
    fn group_details(&self) -> Vec<String> {
        let mut sums = vec![(0u64, 0u64); self.groups.len()];
        for item in &self.items {
            if let Some((count, size)) = sums.get_mut(item.group) {
                *count += 1;
                *size += item.size;
            }
        }
        sums.iter()
            .enumerate()
            .map(|(g, (count, size))| match self.dupes.get(g) {
                Some(dupe) => format!(
                    "{} × {count} salinan  ·  terbuang {}",
                    human_size(dupe.size),
                    human_size(dupe.size * count.saturating_sub(1))
                ),
                None => format!("{count} item  ·  {}", human_size(*size)),
            })
            .collect()
    }
}

/// Ringkas; daftar lengkapnya di tooltip.
fn users_cell(users: Option<&verdict::Users>) -> Tag {
    match users {
        None | Some([]) => (users_text(users), DIM),
        Some([(pid, name)]) => (format!("{name} ({pid})"), AMBER),
        Some([(pid, name), rest @ ..]) => (format!("{name} ({pid}) +{}", rest.len()), AMBER),
    }
}

fn tags(item: &Item) -> Vec<Tag> {
    let in_use = item.artifact.as_ref().is_some_and(|a| a.in_use);
    let shared = item
        .artifact
        .as_ref()
        .is_some_and(|a| a.kind == ArtifactKind::GlobalCache);
    [
        (item.original, "asli", TEAL),
        (item.hidden, "👁 tersembunyi", DIM),
        (in_use, IN_USE, AMBER),
        (shared, "dipakai semua proyek", DIM),
    ]
    .into_iter()
    .filter(|(on, ..)| *on)
    .map(|(_, text, color)| (text.into(), color))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verdict::Safety;
    use std::fs::write;

    fn art(path: &Path, kind: ArtifactKind, in_use: bool) -> Artifact {
        Artifact {
            path: path.into(),
            kind,
            project: path.parent().unwrap().into(),
            size: 10,
            last_used: None,
            in_use,
            users: Vec::new(),
            opened_checked: true,
            session: None,
        }
    }

    /// Dua grup: tiga salinan `a*` dan dua salinan `b*`.
    fn dupes() -> (tempfile::TempDir, Page) {
        // Nama bawaan tempfile diawali titik, sehingga dianggap tersembunyi.
        let dir = tempfile::Builder::new().prefix("uji").tempdir().unwrap();
        for (name, text) in [
            ("a1", "aa"),
            ("a2", "aa"),
            ("a3", "aa"),
            ("b1", "b"),
            ("b2", "b"),
        ] {
            let path = dir.path().join(name);
            write(&path, text).unwrap();
            let old = SystemTime::now() - Duration::from_secs(40 * 86_400);
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(old).unwrap();
        }
        let groups = find_duplicates(dir.path(), 1, &AtomicBool::new(false), &|_| {});
        let mut page = dupe_page(groups, dir.path());
        let paths = page.items.iter().map(|item| item.path.clone());
        let openers = paths.map(|path| (path, Vec::new())).collect();
        page.judge(&openers, Some(dir.path()));
        assert_eq!((page.items.len(), page.groups.len()), (5, 2));
        (dir, page)
    }

    #[test]
    fn every_copy_but_the_oldest_is_preselected() {
        let (_dir, mut page) = dupes();
        for (g, group) in page.dupes.iter().enumerate() {
            let items: Vec<_> = page.items.iter().filter(|i| i.group == g).collect();
            assert_eq!(items[0].path, group.files[0]);
            assert!(items[0].original && !items[0].checked);
            assert!(items[1..].iter().all(|i| i.checked && !i.original));
        }
        assert_eq!(page.blocked(), None);
        page.clear();
        assert_eq!(page.chosen().count(), 0);
        page.select(Pick::Safe);
        assert_eq!(page.chosen().count(), 3);
    }

    #[test]
    fn selecting_a_whole_group_blocks_deletion_until_it_changes() {
        let (_dir, mut page) = dupes();
        page.items[0].checked = true;
        assert!(page.blocked().unwrap().contains("minimal satu"));
        let chosen = page.chosen().map(|i| Chosen {
            path: i.path.clone(),
            size: i.size,
            stamp: None,
            group: i.group,
            copy: i.copy,
        });
        let step = prepare_files(chosen.collect(), page.dupes.clone());
        assert!(matches!(step, Step::Blocked(why) if why.contains("Sisakan minimal satu")));
        page.items[0].checked = false;
        assert_eq!(page.blocked(), None);
        page.block = Some("ditolak inti".into());
        assert_eq!(page.blocked().as_deref(), Some("ditolak inti"));
    }

    #[test]
    fn duplicates_are_deleted_only_while_a_kept_copy_is_intact() {
        let (dir, page) = dupes();
        let paths: Vec<PathBuf> = page.chosen().map(|i| i.path.clone()).collect();
        let kept = kept_copies(&page.dupes, &paths, Some(dir.path()));
        assert_eq!(kept, [true, true]);
        let guard = dupe_guard(page.dupes.clone(), kept, Some(dir.path().into()));
        assert_eq!(guard(&paths), []);
        std::fs::remove_file(&page.dupes[0].files[0]).unwrap();
        let rejected: Vec<PathBuf> = guard(&paths).into_iter().map(|(p, _)| p).collect();
        assert_eq!(rejected, page.dupes[0].files[1..]);
    }

    #[test]
    fn last_copy_leaves_the_duplicate_list() {
        let (_dir, mut page) = dupes();
        let gone = page.dupes[0].files[..2].iter().cloned().collect();
        page.remove(&gone);
        assert!(page.items.iter().all(|i| i.group == 1));
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.lines(), [Line::Group(1), Line::Item(0), Line::Item(1)]);
        assert_eq!(page.blocked(), None);
    }

    #[test]
    fn filtered_out_files_are_never_deleted_but_collapsed_ones_are() {
        let root = Path::new("/r");
        let mut page = Page {
            items: ["/r/a.mp4", "/r/.b.mp4", "/r/c.zip"]
                .iter()
                .map(|p| Item::file(p.into(), 1, root))
                .collect(),
            ..Default::default()
        };
        page.items.iter_mut().for_each(|i| i.checked = true);
        page.kind = Some(FileKind::Video);
        assert_eq!(page.chosen().count(), 2);
        page.hidden_only = true;
        let left: Vec<_> = page.chosen().map(|i| i.path.clone()).collect();
        assert_eq!(left, [PathBuf::from("/r/.b.mp4")]);
        assert_eq!(page.lines(), [Line::Item(1)]);

        let (_dir, mut page) = dupes();
        page.groups[0].open = false;
        assert_eq!(page.chosen().count(), 3);
        assert_eq!(page.lines()[..2], [Line::Group(0), Line::Group(1)]);
    }

    #[test]
    fn shared_or_busy_artifacts_are_not_preselected() {
        use ArtifactKind::*;
        let home = Path::new("/home/saya");
        // Tercentang sejak awal, lalu setelah "Pilih semua yang aman".
        let check = |path: &str, kind, in_use| {
            let art = art(Path::new(path), kind, in_use);
            let mut page = artifact_page(vec![art], Some(home));
            let first = page.items[0].checked;
            page.select(Pick::Safe);
            (first, page.items[0].checked)
        };
        assert_eq!(
            check("/home/saya/dev/app/target", CargoTarget, false),
            (true, true)
        );
        assert_eq!(
            check("/home/saya/dev/app/target", CargoTarget, true),
            (false, false)
        );
        assert_eq!(
            check("/home/saya/.npm/_npx/1/node_modules", NodeModules, false),
            (false, false)
        );
        // Aman, tetapi dipakai semua proyek: user yang memilihnya.
        assert_eq!(
            check("/home/saya/Library/Caches/pip", GlobalCache, false),
            (false, true)
        );
    }

    #[test]
    fn select_safe_takes_only_visible_safe_rows() {
        let level = |level| Verdict {
            level,
            ..Default::default()
        };
        let mut page = Page::default();
        for (name, safety) in [
            ("a.mp4", Safety::Aman),
            ("b.mp4", Safety::HatiHati),
            ("c.mp4", Safety::Bahaya),
            ("d.zip", Safety::Aman),
        ] {
            let mut item = Item::file(Path::new("/r").join(name), 1, Path::new("/r"));
            item.verdict = level(safety);
            page.items.push(item);
        }
        let checked = |page: &Page| page.items.iter().map(|i| i.checked).collect::<Vec<_>>();
        page.select(Pick::Safe);
        assert_eq!(checked(&page), [true, false, false, true]);
        page.kind = Some(FileKind::Video);
        page.select(Pick::Safe);
        assert_eq!(checked(&page), [true, false, false, false]);
        // "Pilih semua" pun tidak pernah memilih yang berbahaya.
        page.select(Pick::Careful);
        assert_eq!(checked(&page), [true, true, false, false]);
        page.items[2].checked = true;
        assert_eq!(page.chosen().count(), 2);
        page.clear();
        assert_eq!(checked(&page), [false; 4]);

        // Isi kelompok yang ditutup tidak terlihat.
        let (_dir, mut page) = dupes();
        page.groups[0].open = false;
        page.select(Pick::Safe);
        assert!(page.chosen().all(|item| item.group == 1));
        assert_eq!(page.blocked(), None);
    }

    #[test]
    fn artifact_that_became_busy_or_vanished_is_skipped() {
        let paths = ["/p/a", "/p/b", "/p/c", "/p/d"].map(Path::new);
        let kind = ArtifactKind::CargoTarget;
        let chosen = [
            art(paths[0], kind, false),
            art(paths[1], kind, false),
            // Dipilih user walau berlabel sedang dipakai.
            art(paths[2], kind, true),
            art(paths[3], kind, false),
        ];
        let now = [
            art(paths[0], kind, false),
            art(paths[1], kind, true),
            art(paths[2], kind, true),
        ];
        let rejected: Vec<_> = newly_unsafe(&chosen, &now)
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        assert_eq!(rejected, [paths[1], paths[3]]);
    }

    #[test]
    fn recheck_drops_a_folder_that_is_no_longer_an_artifact() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        write(dir.path().join("Cargo.toml"), "").unwrap();
        let chosen = [art(&target, ArtifactKind::CargoTarget, false)];
        let check = || recheck(Mode::Build, &chosen, &HashSet::new(), &Vec::new);
        assert_eq!(check().len(), 1);
        std::fs::remove_file(dir.path().join("Cargo.toml")).unwrap();
        assert!(check().is_empty());
    }

    #[test]
    fn artifacts_and_files_default_to_trash() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        write(dir.path().join("Cargo.toml"), "").unwrap();
        let arts = vec![art(&target, ArtifactKind::CargoTarget, false)];
        let Step::Ask(ask) = prepare_artifacts(Mode::Build, arts) else {
            panic!("harus bertanya");
        };
        assert_eq!(ask.permanent, Some(false));
        let file = dir.path().join("Cargo.toml");
        let chosen = Chosen {
            path: file,
            size: 0,
            stamp: None,
            group: 0,
            copy: Copy::No,
        };
        let Step::Ask(ask) = prepare_files(vec![chosen], Vec::new()) else {
            panic!("harus bertanya");
        };
        assert_eq!(ask.permanent, Some(false));
        assert!(ask.note.contains("belum tentu bebas"));
    }

    #[test]
    fn agent_leftovers_need_a_day_of_silence_to_be_preselected() {
        let now = SystemTime::now();
        let hours = |h: u64| Some(now - Duration::from_secs(h * 3600));
        let check = |path: &str, kind, last_used| {
            let art = Artifact {
                last_used,
                ..art(Path::new(path), kind, false)
            };
            let page = artifact_page(vec![art], Some(Path::new("/home/saya")));
            assert_eq!(page.items.len(), 1, "tetap didaftar");
            page.items[0].checked
        };
        let pad = "/tmp/claude-1/s/12345678/scratchpad";
        assert!(!check(pad, ArtifactKind::AgentScratch, hours(2)));
        assert!(!check(pad, ArtifactKind::AgentScratch, None));
        assert!(check(pad, ArtifactKind::AgentScratch, hours(25)));
        let test = ArtifactKind::TempTest;
        assert!(!check("/tmp/codex-notes", test, hours(100)));
        assert!(!check("/tmp/tmp.aB3dE6", test, hours(2)));
        assert!(check("/tmp/tmp.aB3dE6", test, hours(25)));
    }

    /// Satu kelompok, tertua dulu, semuanya sudah diperiksa dan lama tidak diubah.
    #[cfg(unix)]
    fn old_group(paths: &[&str]) -> Page {
        let files: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        let openers = files.iter().map(|p| (p.clone(), Vec::new())).collect();
        let dupe = DupeGroup {
            size: 1,
            hash: String::new(),
            files,
        };
        let mut page = dupe_page(vec![dupe], Path::new("/"));
        for item in &mut page.items {
            item.modified = Some(SystemTime::UNIX_EPOCH);
        }
        page.judge(&openers, Some(Path::new("/home/saya")));
        page
    }

    #[cfg(unix)]
    fn checked(page: &Page) -> Vec<bool> {
        page.items.iter().map(|i| i.checked).collect()
    }

    // Path contoh bergaya Unix (`/home`, `Library/Caches`).
    #[cfg(unix)]
    #[test]
    fn copies_in_managed_folders_are_listed_but_not_preselected() {
        let mut page = old_group(&[
            "/home/saya/Documents/a.bin",
            "/home/saya/.config/x/a.bin",
            "/home/saya/Downloads/a.bin",
        ]);
        assert_eq!(checked(&page), [false, false, true]);
        page.select(Pick::Safe);
        assert_eq!(checked(&page), [false, false, true]);
        // Yang pemakainya belum diperiksa tidak pernah dianggap aman.
        page.judge(&Openers::new(), Some(Path::new("/home/saya")));
        assert_eq!(checked(&page), [false; 3]);
        page.select(Pick::Safe);
        assert_eq!(checked(&page), [false; 3]);
    }

    // Path contoh bergaya Unix (`/home`, `Library/Caches`).
    #[cfg(unix)]
    #[test]
    fn the_kept_copy_is_never_in_a_cache() {
        let cache = "/home/saya/Library/Caches/x/a.bin";
        let mut page = old_group(&[cache, "/home/saya/Documents/a.bin"]);
        assert!(page.items[1].original && !page.items[0].original);
        assert_eq!(checked(&page), [true, false]);
        assert_eq!(page.kept_copies(), [true]);
        page.items[1].checked = true;
        assert_eq!(page.kept_copies(), [false]);

        // Semua salinan di cache: tidak ada yang aman dihapus.
        let mut page = old_group(&[cache, "/home/saya/.cache/a.bin"]);
        assert!(page.items[0].original);
        page.select(Pick::Safe);
        assert_eq!(checked(&page), [false, false]);
    }

    /// Salinan di Documents hilang atau berubah selagi dialog terbuka: salinan di
    /// cache tidak cukup untuk meneruskan penghapusan.
    #[test]
    fn deletion_is_refused_when_only_a_cache_copy_would_remain() {
        let dir = tempfile::Builder::new().prefix("uji").tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let names = ["Library/Caches/a", "Documents/b", "Downloads/c"];
        let [cache, document, download] = names.map(|name| home.join(name));
        for path in [&cache, &document, &download] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            write(path, "sama").unwrap();
        }
        let groups = find_duplicates(&home, 1, &AtomicBool::new(false), &|_| {});
        let guard_for = |chosen: &[PathBuf]| {
            let kept = kept_copies(&groups, chosen, Some(&home));
            dupe_guard(groups.clone(), kept, Some(home.clone()))
        };
        let chosen = std::slice::from_ref(&download);
        let guard = guard_for(chosen);
        assert_eq!(guard(chosen), []);
        write(&document, "beda").unwrap();
        assert_eq!(guard(chosen).len(), 1, "berubah");
        std::fs::remove_file(&document).unwrap();
        assert_eq!(guard(chosen).len(), 1, "hilang");
        write(&document, "sama").unwrap();
        assert_eq!(guard(chosen), []);

        // User sendiri memilih semua salinan layak, setelah diperingatkan.
        let both = [document, download];
        assert_eq!(guard_for(&both)(&both), []);
    }

    #[test]
    fn dialog_judges_again_with_the_copies_left_now() {
        let (dir, page) = dupes();
        let group = &page.dupes[0];
        let home = Some(dir.path());
        let chosen = |i: usize| vec![group.files[i].clone()];
        assert!(kept_copies(&page.dupes, &chosen(1), home)[0]);
        assert!(!kept_copies(&page.dupes, &group.files, home)[0]);
        let item = |copy| Chosen {
            path: group.files[1].clone(),
            size: 2,
            stamp: None,
            group: 0,
            copy,
        };
        let copy = Copy::Duplicate { kept: true };
        let checked = Openers::from([(group.files[1].clone(), Vec::new())]);
        assert!(doomed(item(copy), &checked, home).verdict.is_safe());
        // lsof gagal: tidak ada yang diperiksa.
        assert!(!doomed(item(copy), &Openers::new(), home).verdict.is_safe());
        // Baru diubah sejak dipindai.
        write(&group.files[1], "aa").unwrap();
        assert!(!doomed(item(copy), &checked, home).verdict.is_safe());
    }

    #[test]
    fn big_file_changed_while_the_dialog_is_open_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("besar");
        write(&path, "x").unwrap();
        let chosen = Chosen {
            path: path.clone(),
            size: 1,
            stamp: None,
            group: 0,
            copy: Copy::No,
        };
        let Step::Ask(ask) = prepare_files(vec![chosen], Vec::new()) else {
            panic!("harus bertanya");
        };
        write(&path, "tulisan baru").unwrap();
        // Permanen, supaya kegagalan tes tidak mengotori Trash user.
        (ask.next)(true, &AtomicBool::new(false));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "tulisan baru");
    }

    #[test]
    fn changed_or_replaced_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let [same, changed, folder, growing] =
            ["same", "changed", "folder", "growing"].map(|name| dir.path().join(name));
        for path in [&same, &changed, &growing] {
            write(path, "x").unwrap();
        }
        std::fs::create_dir(&folder).unwrap();
        let stamps = [&same, &changed].map(|p| (p.clone(), stamp(p).unwrap()));
        let guard = unchanged_guard(HashMap::from(stamps));
        write(&changed, "lebih panjang").unwrap();
        // Tanpa catatan tidak bisa dipastikan sama, jadi ditolak.
        write(&growing, "lebih panjang").unwrap();
        let rejected = guard(&[same, changed.clone(), folder.clone(), growing.clone()]);
        let rejected: Vec<_> = rejected.into_iter().map(|(p, _)| p).collect();
        assert_eq!(rejected, [changed, folder, growing]);
    }

    #[test]
    fn no_visible_opener_is_not_reported_as_unused() {
        assert_eq!(users_cell(Some(&[])).0, "tidak terdeteksi");
        assert_eq!(users_cell(None).0, "belum diperiksa");
        assert_eq!(users_cell(Some(&[(12, "tail".into())])).0, "tail (12)");
        let two = [(12, "tail".into()), (13, "node".into())];
        assert_eq!(users_cell(Some(&two)).0, "tail (12) +1");
    }

    #[test]
    fn reads_folder_and_size_input() {
        let home = Some(Path::new("/home/saya"));
        assert_eq!(
            expand(" ~/Downloads ", home),
            Path::new("/home/saya/Downloads")
        );
        assert_eq!(expand("~", home), Path::new("/home/saya"));
        assert_eq!(expand("~lain/x", home), Path::new("~lain/x"));
        assert_eq!(parse_mb("2 GB"), Some(2048.0));
        assert_eq!(parse_mb("1,5gb"), Some(1536.0));
        assert_eq!(parse_mb("700"), Some(700.0));
        assert_eq!(parse_mb("x"), None);
    }

    #[test]
    fn every_mode_draws_with_and_without_results() {
        let ctx = egui::Context::default();
        let mut tab = Files::new(&ctx);
        let (_dir, page) = dupes();
        let file = Item::file("/r/.a.mp4".into(), 5, Path::new("/r"));
        let shared = art(Path::new("/r/cache"), ArtifactKind::GlobalCache, true);
        for (mode, ..) in Mode::ALL {
            tab.mode = mode;
            for filled in [false, true] {
                if filled {
                    *tab.page(mode) = match mode {
                        Mode::Dupes => dupe_page(page.dupes.clone(), Path::new("/")),
                        Mode::Big | Mode::Old => Page {
                            items: vec![file.clone()],
                            ..Default::default()
                        },
                        _ => artifact_page(vec![shared.clone()], None),
                    };
                    tab.page(mode).scanned = true;
                }
                for _ in 0..3 {
                    let _ = ctx.run(Default::default(), |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            assert!(tab.show(ui).is_none());
                        });
                    });
                }
            }
        }
    }

    #[test]
    fn hidden_badge_has_a_glyph() {
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |ctx| {
            let font = egui::FontId::proportional(11.0);
            assert!(ctx.fonts(|f| f.has_glyph(&font, '👁')));
        });
    }

    /// Sesi agent berumur dua jam di `root`, lalu hasil pindainya.
    #[cfg(unix)]
    fn old_session(root: &Path) -> (PathBuf, Vec<Artifact>) {
        let pad = root.join("claude-501/s/123456789012/scratchpad");
        std::fs::create_dir_all(&pad).unwrap();
        let old = SystemTime::now() - Duration::from_secs(7200);
        for name in ["a", "b"] {
            write(pad.join(name), "isi").unwrap();
        }
        for path in [pad.join("a"), pad.join("b"), pad.clone()] {
            let file = std::fs::File::open(path).unwrap();
            file.set_modified(old).unwrap();
        }
        let arts = leftovers_in(root);
        assert_eq!(arts.len(), 1);
        assert!(!arts[0].in_use);
        (arts[0].path.clone(), arts)
    }

    #[cfg(unix)]
    fn leftovers_in(root: &Path) -> Vec<Artifact> {
        let now = SystemTime::now();
        crate::artifacts::agent_leftovers_in(&[root.to_path_buf()], now)
    }

    #[cfg(unix)]
    #[test]
    fn retry_ignores_only_the_changes_of_its_own_failed_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let (pad, arts) = old_session(dir.path());
        let root = dir.path().to_path_buf();
        let scan = move || leftovers_in(&root);
        let paths = [pad.clone()];
        let retried = artifact_guard(Mode::Agent, arts.clone(), scan.clone());
        assert_eq!(retried(&paths), []);
        // Terhapus sebagian: waktu ubah foldernya menjadi sekarang.
        std::fs::remove_file(pad.join("a")).unwrap();
        assert_eq!(retried(&paths), []);
        let first = artifact_guard(Mode::Agent, arts, scan);
        assert_eq!(first(&paths).len(), 1);
        // Proses yang sungguh memakainya tetap menghentikan percobaan ulang.
        let _open = std::fs::File::open(pad.join("b")).unwrap();
        assert_eq!(retried(&paths).len(), 1);
    }

    /// Skenario tab ini dari Scan sampai Trash dengan `tail` sungguhan yang
    /// menahan file 600 MB. Item ujinya dihapus lagi dari Trash.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "memakai Finder dan Trash sungguhan"]
    fn e2e_big_file_held_by_tail_is_found_and_trashed() {
        use super::super::flow::e2e::{approve, take_from_trash, watch};
        use std::process::Command;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let big = root.join(format!("rilsdummy-{}-big.bin", std::process::id()));
        let file = std::fs::File::create(&big).unwrap();
        std::io::Write::write_all(&mut &file, &vec![7; (600 * MB) as usize]).unwrap();
        drop(file);
        let tail = watch(Command::new("/usr/bin/tail").arg("-f").arg(&big));

        let mut tab = Files::new(&egui::Context::default());
        tab.root = root.display().to_string();
        assert_eq!(tab.min_mb, 500);
        tab.start_scan();
        while tab.scan.is_some() {
            assert_eq!(tab.poll(), []);
            std::thread::sleep(Duration::from_millis(20));
        }
        let page = tab.page(Mode::Big);
        assert_eq!(page.items.len(), 1);
        let shown = users_cell(page.items[0].users.as_deref()).0;
        println!("Dipakai oleh: {shown}");
        assert!(shown.starts_with("tail ("));
        page.items[0].checked = true;
        tab.start_delete();
        let (lines, outcome) = approve(&mut tab.flow, false);
        println!("dialog: {lines:#?}\nhasil: {:#?}", outcome.report);
        println!("proses: {:?}", outcome.kills);
        let trashed = take_from_trash(&big);
        assert!(lines[0].starts_with("Hentikan: tail (PID "));
        assert_eq!(outcome.kills.len(), 1);
        println!("status keluar tail: {:?}", tail.join().unwrap());
        assert!(!big.exists());
        assert!(trashed);
    }
}
