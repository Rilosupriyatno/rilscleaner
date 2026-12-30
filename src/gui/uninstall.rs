//! Tab Uninstaller: daftar aplikasi, sisa filenya, dan sisa aplikasi yang sudah
//! terhapus.

use super::flow::{
    Ask, Busy, Deletion, Doomed, Event, Flow, Kill, Step, Task, ask_delete, is_missing, processes,
};
use super::list::{self, Check, Hit, Row};
use super::monitor::{Target, key, truncated};
use super::{AMBER, Confirm, DIM, PANEL, RADIUS, RAISED, RED, SELECTED, TEXT, Toast, ToastKind};
use crate::apps::{
    InstalledApp, OrphanLeftover, app_processes, find_leftovers, find_orphan_leftovers,
    helper_processes, is_claimed_by_other, is_leftover_of, leftover_roots, list_apps,
    orphan_processes, removable_paths, run_uninstaller,
};
use crate::procs::ProcInfo;
use crate::remove::{path_size, size_and_newest_change};
use crate::safety::is_protected_path;
use crate::util::{TRASH, human_date, human_size, reveal};
use crate::verdict::{self, OrphanFacts, Verdict, users_text};
use eframe::egui::{self, FontId, Rect, Sense, Stroke, pos2, vec2};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

const LIST_WIDTH: f32 = 300.0;
const APP_HEIGHT: f32 = 34.0;
pub(super) const SELECT_SAFE: &str = "Pilih semua yang aman";
pub(super) const SELECT_CAREFUL: &str = "Pilih semua kecuali Bahaya";
pub(super) const CLEAR: &str = "Batalkan pilihan";
pub(super) const SAFE_HELP: &str = "Hanya baris yang terlihat dan berbadge Aman";
pub(super) const CAREFUL_HELP: &str =
    "Baris yang terlihat berbadge Aman dan Hati-hati; baca alasan Hati-hati sebelum melanjutkan";

/// Tombol pilihan massal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pick {
    Safe,
    /// Aman dan Hati-hati; Bahaya tetap harus dicentang satu per satu.
    Careful,
    Clear,
}

impl Pick {
    pub(super) fn takes(self, verdict: &Verdict) -> bool {
        match self {
            Self::Safe => verdict.is_safe(),
            Self::Careful => !verdict.is_blocked(),
            Self::Clear => false,
        }
    }
}
enum ListMessage {
    Apps(Vec<InstalledApp>),
    Size(usize, u64),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Leftover {
    path: PathBuf,
    size: Option<u64>,
    /// Lebih mungkin milik aplikasi lain, jadi tidak bisa dipilih.
    claimed: bool,
    /// Alasan dari pengaman inti.
    protected: Option<&'static str>,
    checked: bool,
    /// Centangnya diubah user; selain itu mengikuti badge-nya.
    chosen: bool,
}

impl Leftover {
    /// Hanya yang aman yang tercentang sendiri, juga setelah aplikasinya mulai
    /// atau berhenti berjalan.
    fn follow_badge(&mut self, running: Option<bool>) {
        if !self.chosen {
            self.checked = self.verdict(running).is_safe();
        }
    }

    /// `running`: proses aplikasinya masih berjalan, bila diketahui.
    fn verdict(&self, running: Option<bool>) -> Verdict {
        verdict::leftover(&self.path, self.claimed, running, self.protected)
    }
}

enum DetailMessage {
    Found {
        location_claimed: bool,
        leftovers: Vec<Leftover>,
    },
    Size(usize, u64),
}

struct Detail {
    app: InstalledApp,
    location_claimed: bool,
    leftovers: Option<Vec<Leftover>>,
    task: Task<DetailMessage>,
}

struct Orphan {
    leftover: OrphanLeftover,
    /// Pencopotan aplikasinya tercatat di log.
    confirmed: bool,
    users: Vec<(u32, String)>,
    protected: Option<&'static str>,
    sized: bool,
    checked: bool,
    verdict: Verdict,
}

impl Orphan {
    fn find(
        leftover: OrphanLeftover,
        apps: &[InstalledApp],
        removed: &[InstalledApp],
        procs: &[ProcInfo],
    ) -> Self {
        let name = leftover.path.file_name().unwrap_or_default();
        let name = name.to_string_lossy();
        let confirmed = removed.iter().any(|app| is_leftover_of(app, &name));
        let users = orphan_processes(&leftover.path, apps, procs);
        Orphan::new(leftover, confirmed, users)
    }

    /// Ukur isinya, lalu nilai dengan waktu ubah terbarunya. Lambat.
    fn measure(&mut self) {
        let (size, newest) = size_and_newest_change(&self.leftover.path);
        self.leftover.size = size;
        self.leftover.modified = newest.max(self.leftover.modified);
        self.sized = true;
        self.judge();
    }

    fn new(leftover: OrphanLeftover, confirmed: bool, users: Vec<(u32, String)>) -> Self {
        let mut orphan = Orphan {
            protected: is_protected_path(&leftover.path),
            leftover,
            confirmed,
            users,
            sized: false,
            checked: false,
            verdict: Verdict::default(),
        };
        orphan.judge();
        orphan
    }

    fn judge(&mut self) {
        let facts = OrphanFacts {
            path: &self.leftover.path,
            confirmed: self.confirmed,
            // Isi folder bisa lebih baru daripada foldernya.
            modified: self.leftover.modified.filter(|_| self.sized),
            users: &self.users,
            protected: self.protected,
        };
        self.verdict = verdict::orphan(&facts, SystemTime::now());
    }

    fn used_by(&self) -> String {
        if !self.users.is_empty() {
            users_text(Some(&self.users))
        } else if self.confirmed {
            "aplikasi sudah terhapus".into()
        } else {
            "aplikasinya tidak ditemukan lagi (perkiraan)".into()
        }
    }
}

enum OrphanMessage {
    Found(Vec<Orphan>),
    Size(usize, u64, Option<SystemTime>),
}

struct Orphans {
    rows: Option<Vec<Orphan>>,
    task: Task<OrphanMessage>,
}

enum Panel {
    Empty,
    App(Box<Detail>),
    Orphans(Orphans),
}

pub struct Uninstaller {
    ctx: egui::Context,
    /// `None` sebelum tab ini pertama kali dibuka.
    list: Option<Task<ListMessage>>,
    apps: Option<Arc<Vec<InstalledApp>>>,
    sizes: Vec<Option<u64>>,
    query: String,
    panel: Panel,
    flow: Flow,
}

/// Yang boleh dihapus saat mencopot `app`. Lokasi tebakan sudah
/// disisihkan `removable_paths`; yang lebih mungkin milik aplikasi lain
/// disisihkan di sini.
fn deletable(app: &InstalledApp, apps: &[InstalledApp], leftovers: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = removable_paths(app, leftovers);
    paths.retain(|path| !is_claimed_by_other(app, apps, path));
    paths
}

/// Lokasinya diketahui pasti, bukan tebakan.
fn has_own_location(app: &InstalledApp) -> bool {
    !app.location_derived && !app.location.as_os_str().is_empty()
}

/// Bukti untuk Sisa Yatim: RilsCleaner sendiri yang menghapus aplikasinya, bukan
/// sekadar sudah tidak ada.
fn removed_by_us(app: &InstalledApp, removed: &[PathBuf]) -> bool {
    has_own_location(app) && removed.contains(&app.location)
}

fn location_claimed(app: &InstalledApp, apps: &[InstalledApp]) -> bool {
    !app.location.as_os_str().is_empty() && is_claimed_by_other(app, apps, &app.location)
}

/// Proses milik `app`; kosong bila lokasinya dipakai bersama aplikasi lain.
fn own_processes<'a>(
    app: &InstalledApp,
    claimed: bool,
    procs: &'a [ProcInfo],
) -> Vec<&'a ProcInfo> {
    if claimed {
        return Vec::new();
    }
    let pids: HashSet<u32> = app_processes(app, procs).into_iter().collect();
    procs.iter().filter(|p| pids.contains(&p.pid)).collect()
}

/// Yang pasti tidak dihapus dan sebabnya, untuk ditampilkan ke user.
fn location_note(app: &InstalledApp, claimed: bool) -> Option<String> {
    let location = app.location.display();
    if claimed {
        Some(format!(
            "Lokasi {location} dipakai bersama aplikasi lain, jadi tidak dihapus."
        ))
    } else if app.location_derived || app.location.as_os_str().is_empty() {
        let program = if app.location_derived {
            format!("Folder program ({location}) hanya perkiraan, jadi tidak dihapus RilsCleaner.")
        } else {
            "Lokasi program tidak diketahui, jadi tidak dihapus RilsCleaner.".into()
        };
        let how = if app.uninstaller.is_some() {
            "Programnya dicopot oleh uninstaller resminya."
        } else {
            "Copot programnya lewat pengelola paket atau pengaturan sistem."
        };
        Some(format!("{program} {how}"))
    } else {
        None
    }
}

/// Langkah pertama "Hapus Paksa": uninstaller resmi bila ada, selain itu
/// langsung ke konfirmasi penghapusan.
fn begin(app: InstalledApp, apps: Arc<Vec<InstalledApp>>, leftovers: Vec<PathBuf>) -> Step {
    let Some(command) = app.uninstaller.clone() else {
        return ask_remaining(&app, &apps, &leftovers, "");
    };
    let mut note = "Uninstaller resmi dijalankan dulu. Setelah selesai, RilsCleaner menanyakan \
                    lagi sebelum membersihkan sisanya."
        .to_string();
    if let Some(location) = location_note(&app, location_claimed(&app, &apps)) {
        note += "\n";
        note += &location;
    }
    Step::Ask(Ask {
        title: format!("Jalankan uninstaller {}?", app.name),
        note,
        warning: None,
        lines: vec![command],
        permanent: None,
        consent: None,
        ok_label: "Jalankan".into(),
        busy: Busy {
            text: "Menunggu uninstaller resmi selesai…",
            skippable: true,
        },
        next: Box::new(move |_, stop_waiting| {
            // Sebagian uninstaller sudah "selesai" padahal jendelanya masih ada.
            let existed = has_own_location(&app) && !is_missing(&app.location);
            let result = run_uninstaller(&app, stop_waiting);
            crate::activity::record_uninstaller(&app.name, &result);
            if result.is_ok() && existed && is_missing(&app.location) {
                crate::activity::record_app_removed(&app);
            }
            let note = match result {
                Ok(false) => "Lanjutkan hanya bila jendela uninstaller sudah selesai.".into(),
                Ok(true) => "Uninstaller selesai. Mulai ulang Windows untuk menuntaskannya.".into(),
                Err(e) => format!(
                    "Peringatan: {e:#}. Melanjutkan berarti menghapus paksa walau aplikasinya \
                     mungkin masih terpasang."
                ),
            };
            ask_remaining(&app, &apps, &leftovers, &note)
        }),
    })
}

fn ask_remaining(
    app: &InstalledApp,
    apps: &[InstalledApp],
    leftovers: &[PathBuf],
    note: &str,
) -> Step {
    let mut paths = deletable(app, apps, leftovers);
    paths.retain(|p| p.symlink_metadata().is_ok());
    let claimed = location_claimed(app, apps);
    let place = location_note(app, claimed);
    let is_location = |path: &PathBuf| *path == app.location;
    if paths.is_empty() {
        let place = place.unwrap_or_default();
        let text = format!("Tidak ada sisa {} yang perlu dihapus. {place}", app.name);
        return Step::End(ToastKind::Info, text.trim_end().into());
    }
    let procs = processes();
    let (kills, untouched) = stop_targets(app, apps, claimed, &procs, &paths);
    let running = !kills.is_empty() || !untouched.is_empty();
    let judge = |path: &PathBuf| {
        if is_location(path) {
            verdict::installed_app(running)
        } else {
            verdict::leftover(path, false, Some(running), is_protected_path(path))
        }
    };
    let doomed = paths.into_iter().map(|path| {
        let verdict = judge(&path);
        doom((path, verdict))
    });
    let doomed = doomed.collect();
    let notes = [Some(note.to_string()), place];
    let notes: Vec<String> = notes
        .into_iter()
        .flatten()
        .filter(|n| !n.is_empty())
        .collect();
    let own = app.clone();
    Step::Ask(ask_delete(Deletion {
        title: format!("Hapus paksa {}?", app.name),
        note: notes.join("\n"),
        batches: vec![doomed],
        kills,
        untouched,
        permanent: false,
        guard: Arc::new(move |paths| {
            // Aplikasi lain bisa saja dipasang selagi dialog terbuka.
            claimed_paths(&own, &list_apps(), paths)
        }),
    }))
}

/// Proses di dalam lokasi `app`, lalu pembantu dan ekstensinya di luar itu.
fn running_processes<'a>(
    app: &InstalledApp,
    apps: &[InstalledApp],
    claimed: bool,
    procs: &'a [ProcInfo],
) -> (Vec<&'a ProcInfo>, Vec<&'a ProcInfo>) {
    let own = own_processes(app, claimed, procs);
    let mut helpers: HashSet<u32> = helper_processes(app, apps, procs).into_iter().collect();
    own.iter().for_each(|p| {
        helpers.remove(&p.pid);
    });
    let helpers = procs.iter().filter(|p| helpers.contains(&p.pid));
    (own, helpers.collect())
}

/// Proses `app` yang dihentikan sebelum `paths` dihapus, dan keterangan untuk
/// yang dibiarkan. Pembantu dan ekstensinya di luar lokasi aplikasi ikut
/// dihentikan bersama sisa filenya. Bila lokasinya ditolak saat diperiksa
/// ulang, aplikasinya tetap berjalan.
fn stop_targets(
    app: &InstalledApp,
    apps: &[InstalledApp],
    claimed: bool,
    procs: &[ProcInfo],
    paths: &[PathBuf],
) -> (Vec<Kill>, Vec<String>) {
    let location: Vec<PathBuf> = paths
        .iter()
        .filter(|path| **path == app.location)
        .cloned()
        .collect();
    let (mut kills, mut untouched) = (Vec::new(), Vec::new());
    let (own, helpers) = running_processes(app, apps, claimed, procs);
    let with_location = own.into_iter().map(|p| (p, &location[..]));
    for (p, paths) in with_location.chain(helpers.into_iter().map(|p| (p, paths))) {
        if p.flags.protected {
            untouched.push(format!(
                "Tetap berjalan (dilindungi): {} (PID {})",
                p.name, p.pid
            ));
        } else {
            kills.push(Kill {
                target: Target {
                    key: key(p),
                    name: p.name.clone(),
                },
                paths: paths.to_vec(),
            });
        }
    }
    (kills, untouched)
}

/// Yang dipakai aplikasi selain `own`. Daftar aplikasi yang kosong berarti gagal
/// dibaca, jadi semuanya ditolak.
fn claimed_paths(
    own: &InstalledApp,
    apps: &[InstalledApp],
    paths: &[PathBuf],
) -> Vec<(PathBuf, String)> {
    let reason = if apps.is_empty() {
        "daftar aplikasi tidak terbaca"
    } else {
        "dipakai aplikasi lain"
    };
    paths
        .iter()
        .filter(|path| apps.is_empty() || is_claimed_by_other(own, apps, path))
        .map(|path| (path.clone(), reason.to_string()))
        .collect()
}

/// Dengan ukuran terbaru. Lambat, jadi hanya di thread latar.
fn doom((path, verdict): (PathBuf, Verdict)) -> Doomed {
    Doomed {
        size: path_size(&path),
        path,
        verdict,
    }
}

/// Dinilai ulang: aplikasinya bisa mulai berjalan, atau isinya berubah, sejak
/// daftarnya dibuat.
fn ask_orphans(paths: Vec<PathBuf>) -> Step {
    let removed = crate::activity::removed_apps();
    ask_judged_orphans(judge_orphans(paths, &list_apps(), &removed, &processes()))
}

fn judge_orphans(
    paths: Vec<PathBuf>,
    apps: &[InstalledApp],
    removed: &[InstalledApp],
    procs: &[ProcInfo],
) -> Vec<Doomed> {
    let judge = |path: PathBuf| {
        let leftover = OrphanLeftover {
            path,
            size: 0,
            modified: None,
        };
        let mut orphan = Orphan::find(leftover, apps, removed, procs);
        orphan.measure();
        Doomed {
            path: orphan.leftover.path,
            size: orphan.leftover.size,
            verdict: orphan.verdict,
        }
    };
    paths.into_iter().map(judge).collect()
}

fn ask_judged_orphans(chosen: Vec<Doomed>) -> Step {
    let unsure = chosen.iter().any(|item| !item.verdict.is_safe());
    let note = if unsure {
        format!(
            "Sebagian hanya perkiraan dan mungkin masih dipakai program lain. Biarkan lewat \
             {TRASH} supaya bisa dikembalikan."
        )
    } else {
        String::new()
    };
    Step::Ask(ask_delete(Deletion {
        title: format!("Hapus {} sisa yatim?", chosen.len()),
        note,
        batches: vec![chosen],
        kills: Vec::new(),
        untouched: Vec::new(),
        permanent: false,
        guard: Arc::new(|paths| still_orphans(paths, &list_apps(), &leftover_roots())),
    }))
}

/// Path yang ternyata bukan (lagi) sisa yatim. Tanpa daftar aplikasi, semua
/// tampak yatim, jadi semuanya ditolak.
fn still_orphans(
    paths: &[PathBuf],
    apps: &[InstalledApp],
    roots: &[PathBuf],
) -> Vec<(PathBuf, String)> {
    let orphans: HashSet<PathBuf> = if apps.is_empty() {
        HashSet::new()
    } else {
        let found = find_orphan_leftovers(apps, roots);
        found.into_iter().map(|o| o.path).collect()
    };
    paths
        .iter()
        .filter(|path| !orphans.contains(*path))
        .map(|path| (path.clone(), "sekarang tampak masih dipakai".to_string()))
        .collect()
}

impl Uninstaller {
    pub fn new(ctx: &egui::Context) -> Self {
        Uninstaller {
            ctx: ctx.clone(),
            list: None,
            apps: None,
            sizes: Vec::new(),
            query: String::new(),
            panel: Panel::Empty,
            flow: Flow::new(ctx),
        }
    }

    fn load(&mut self) {
        self.list = Some(Task::spawn(&self.ctx, |feed| {
            let apps = list_apps();
            if !feed.send(ListMessage::Apps(apps.clone())) {
                return;
            }
            for (i, app) in apps.iter().enumerate() {
                // Lokasi tebakan bisa jadi folder aplikasi induknya.
                let known = !app.location_derived && !app.location.as_os_str().is_empty();
                if known && !feed.send(ListMessage::Size(i, path_size(&app.location))) {
                    return;
                }
            }
        }));
    }

    fn open_app(&mut self, app: InstalledApp) {
        let Some(apps) = self.apps.clone() else {
            return;
        };
        let target = app.clone();
        let task = Task::spawn(&self.ctx, move |feed| {
            let paths = find_leftovers(&target, &leftover_roots());
            let leftovers: Vec<Leftover> = paths
                .iter()
                .map(|path| {
                    let claimed = is_claimed_by_other(&target, &apps, path);
                    Leftover {
                        path: path.clone(),
                        size: None,
                        claimed,
                        protected: is_protected_path(path),
                        checked: false,
                        chosen: false,
                    }
                })
                .collect();
            let found = DetailMessage::Found {
                location_claimed: location_claimed(&target, &apps),
                leftovers,
            };
            if !feed.send(found) {
                return;
            }
            for (i, path) in paths.iter().enumerate() {
                if !feed.send(DetailMessage::Size(i, path_size(path))) {
                    return;
                }
            }
        });
        self.panel = Panel::App(Box::new(Detail {
            app,
            location_claimed: false,
            leftovers: None,
            task,
        }));
    }

    fn open_orphans(&mut self) {
        let Some(apps) = self.apps.clone().filter(|apps| !apps.is_empty()) else {
            return;
        };
        let task = Task::spawn(&self.ctx, move |feed| {
            let found = find_orphan_leftovers(&apps, &leftover_roots());
            let (removed, procs) = (crate::activity::removed_apps(), processes());
            let rows = found
                .iter()
                .map(|orphan| Orphan::find(orphan.clone(), &apps, &removed, &procs));
            if !feed.send(OrphanMessage::Found(rows.collect())) {
                return;
            }
            for (i, orphan) in found.iter().enumerate() {
                // Isi folder bisa lebih baru daripada foldernya.
                let (size, newest) = size_and_newest_change(&orphan.path);
                let modified = newest.max(orphan.modified);
                if !feed.send(OrphanMessage::Size(i, size, modified)) {
                    return;
                }
            }
        });
        self.panel = Panel::Orphans(Orphans { rows: None, task });
    }

    /// Ambil hasil dari thread latar; mengembalikan toast untuk ditampilkan.
    pub fn poll(&mut self) -> Vec<Toast> {
        for message in self.list.as_mut().map(Task::poll).unwrap_or_default() {
            match message {
                ListMessage::Apps(apps) => {
                    self.sizes = vec![None; apps.len()];
                    self.apps = Some(Arc::new(apps));
                }
                ListMessage::Size(i, size) => self.sizes[i] = Some(size),
            }
        }
        match &mut self.panel {
            Panel::Empty => {}
            Panel::App(detail) => detail.poll(),
            Panel::Orphans(orphans) => orphans.poll(),
        }
        match self.flow.poll() {
            None => Vec::new(),
            Some(Event::Toast(toast)) => {
                // Uninstaller resmi bisa sudah menghapus semuanya.
                if matches!(self.panel, Panel::App(_)) {
                    self.after_delete(&HashSet::new());
                }
                vec![toast]
            }
            Some(Event::Blocked(why)) => vec![Toast::new(ToastKind::Error, why)],
            Some(Event::Done(outcome)) => {
                if let Panel::App(detail) = &self.panel
                    && removed_by_us(&detail.app, &outcome.report.removed)
                {
                    crate::activity::record_app_removed(&detail.app);
                }
                self.after_delete(&outcome.gone());
                outcome.toasts()
            }
        }
    }

    fn after_delete(&mut self, gone: &HashSet<PathBuf>) {
        match std::mem::replace(&mut self.panel, Panel::Empty) {
            Panel::Orphans(mut orphans) => {
                if let Some(rows) = &mut orphans.rows {
                    rows.retain(|r| !gone.contains(&r.leftover.path));
                }
                self.panel = Panel::Orphans(orphans);
            }
            Panel::App(detail) => {
                let app = detail.app;
                if app.location.symlink_metadata().is_ok() {
                    self.open_app(app);
                }
                self.load();
            }
            Panel::Empty => {}
        }
    }

    /// Mengembalikan dialog yang harus dibuka.
    pub fn show(&mut self, ui: &mut egui::Ui, procs: &[ProcInfo]) -> Option<Confirm> {
        if self.list.is_none() {
            self.load();
        }
        let confirm = if ui.is_enabled() {
            self.flow.confirm()
        } else {
            None
        };
        ui.horizontal(|ui| {
            ui.heading("Uninstaller");
            let loading = self.apps.is_none();
            if ui
                .add_enabled(
                    !loading && !self.flow.is_busy(),
                    egui::Button::new("Muat ulang"),
                )
                .clicked()
            {
                self.panel = Panel::Empty;
                self.load();
            }
            self.flow.status(ui);
        });
        ui.add_space(6.0);
        if self.flow.is_busy() {
            ui.disable();
        }
        let area = ui.available_rect_before_wrap();
        let left = area.with_max_x(area.left() + LIST_WIDTH);
        let right = area.with_min_x(left.right() + 16.0);
        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(left), |ui| self.sidebar(ui));
        ui.allocate_new_ui(
            egui::UiBuilder::new().max_rect(right),
            |ui| match &mut self.panel {
                Panel::Empty => list::placeholder(ui, "Pilih aplikasi di sebelah kiri."),
                Panel::App(detail) => {
                    let apps = self.apps.clone().unwrap_or_default();
                    if detail.show(ui, procs, &apps) && !apps.is_empty() {
                        let app = detail.app.clone();
                        let leftovers = detail.checked();
                        self.flow.start(Busy::new("Menyiapkan…"), move |_| {
                            begin(app, apps, leftovers)
                        });
                    }
                }
                Panel::Orphans(orphans) => {
                    if orphans.show(ui) {
                        let paths = orphans.checked();
                        self.flow
                            .start(Busy::new("Menyiapkan…"), move |_| ask_orphans(paths));
                    }
                }
            },
        );
        confirm
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("Cari aplikasi")
                .margin(egui::Margin::symmetric(12.0, 6.0))
                .desired_width(f32::INFINITY),
        );
        let Some(apps) = self.apps.clone() else {
            let failed = self.list.as_ref().is_some_and(Task::is_finished);
            list::placeholder(
                ui,
                if failed {
                    "Daftar aplikasi tidak bisa dibaca."
                } else {
                    "Membaca daftar aplikasi…"
                },
            );
            return;
        };
        let orphans_open = matches!(self.panel, Panel::Orphans(_));
        ui.add_enabled_ui(!apps.is_empty(), |ui| {
            let size = vec2(ui.available_width(), 48.0);
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            let title = "Sisa Yatim (aplikasi sudah terhapus)";
            entry(ui, rect, &response, orphans_open, title);
            let text = |y: f32, text: &str, size: f32, color| {
                let width = rect.width() - 24.0;
                let galley = ui.painter().layout_job(truncated(text, size, color, width));
                let at = pos2(rect.left() + 12.0, rect.top() + y);
                ui.painter().galley(at, galley, color);
            };
            text(7.0, title, 13.5, TEXT);
            text(27.0, "File yang mungkin ditinggalkan", 11.5, DIM);
            if response.clicked() {
                self.open_orphans();
            }
        });
        let query = self.query.trim().to_lowercase();
        let rows: Vec<usize> = (0..apps.len())
            .filter(|i| apps[*i].name.to_lowercase().contains(&query))
            .collect();
        if rows.is_empty() {
            list::placeholder(ui, "Tidak ada aplikasi yang cocok.");
            return;
        }
        let mut clicked = None;
        ui.spacing_mut().item_spacing.y = 2.0;
        let scroll = egui::ScrollArea::vertical().id_salt("apps");
        scroll
            .auto_shrink(false)
            .show_rows(ui, APP_HEIGHT, rows.len(), |ui, range| {
                for i in &rows[range] {
                    let app = &apps[*i];
                    let active = matches!(&self.panel, Panel::App(d) if d.app == *app);
                    if app_entry(ui, app, self.sizes[*i], active) {
                        clicked = Some(app.clone());
                    }
                }
            });
        if let Some(app) = clicked {
            self.open_app(app);
        }
    }
}

fn entry(ui: &egui::Ui, rect: Rect, response: &egui::Response, active: bool, name: &str) {
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), active, name)
    });
    if active {
        ui.painter().rect_filled(rect, RADIUS, SELECTED);
    } else {
        let hot = response.hovered() || response.has_focus();
        let fill = if hot { RAISED } else { PANEL };
        ui.painter().rect_filled(rect, RADIUS, fill);
    }
}

fn app_entry(ui: &mut egui::Ui, app: &InstalledApp, size: Option<u64>, active: bool) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), APP_HEIGHT), Sense::hover());
    let id = egui::Id::new(("app", &app.name, &app.id, &app.location));
    let response = ui.interact(rect, id, Sense::click());
    entry(ui, rect, &response, active, &app.name);
    let painter = ui.painter();
    let size = size.map_or("—".into(), human_size);
    let size = painter.layout_no_wrap(size, FontId::proportional(12.0), DIM);
    let y = |galley: &egui::Galley| rect.center().y - galley.size().y / 2.0;
    let right = rect.right() - 16.0 - size.size().x;
    let width = right - rect.left() - 24.0;
    let name = painter.layout_job(truncated(&app.name, 13.5, TEXT, width));
    painter.galley(pos2(rect.left() + 12.0, y(&name)), name, TEXT);
    painter.galley(pos2(right, y(&size)), size, DIM);
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

pub(super) fn danger_button(ui: &mut egui::Ui, enabled: bool, text: String) -> bool {
    let button = egui::Button::new(egui::RichText::new(text).color(RED))
        .fill(RED.gamma_multiply(0.12))
        .stroke(Stroke::new(1.0_f32, RED.gamma_multiply(0.5)));
    ui.add_enabled(enabled, button).clicked()
}

pub(super) fn select_buttons(ui: &mut egui::Ui) -> Option<Pick> {
    let mut pick = None;
    if ui.button(SELECT_SAFE).on_hover_text(SAFE_HELP).clicked() {
        pick = Some(Pick::Safe);
    }
    if ui
        .button(SELECT_CAREFUL)
        .on_hover_text(CAREFUL_HELP)
        .clicked()
    {
        pick = Some(Pick::Careful);
    }
    if ui.button(CLEAR).clicked() {
        pick = Some(Pick::Clear);
    }
    pick
}

fn size_cell(size: Option<u64>) -> list::Tag {
    match size {
        Some(size) => (human_size(size), TEXT),
        None => ("…".into(), DIM),
    }
}

impl Detail {
    fn poll(&mut self) {
        for message in self.task.poll() {
            match message {
                DetailMessage::Found {
                    location_claimed,
                    leftovers,
                } => {
                    self.location_claimed = location_claimed;
                    self.leftovers = Some(leftovers);
                }
                DetailMessage::Size(i, size) => {
                    if let Some(leftovers) = &mut self.leftovers {
                        leftovers[i].size = Some(size);
                    }
                }
            }
        }
    }

    fn checked(&self) -> Vec<PathBuf> {
        let leftovers = self.leftovers.iter().flatten();
        leftovers
            .filter(|l| l.checked && !l.claimed && l.protected.is_none())
            .map(|l| l.path.clone())
            .collect()
    }

    /// `true` bila "Hapus Paksa" diklik.
    fn show(&mut self, ui: &mut egui::Ui, procs: &[ProcInfo], apps: &[InstalledApp]) -> bool {
        let app = &self.app;
        ui.label(egui::RichText::new(&app.name).size(18.0).strong());
        let dim = |ui: &mut egui::Ui, text: String| {
            ui.add(egui::Label::new(egui::RichText::new(text).color(DIM)).wrap());
        };
        if !app.location.as_os_str().is_empty() {
            dim(ui, format!("Lokasi: {}", app.location.display()));
        }
        if let Some(note) = location_note(app, self.location_claimed) {
            ui.add(egui::Label::new(egui::RichText::new(note).color(AMBER)).wrap());
        }
        let (mut running, helpers) = running_processes(app, apps, self.location_claimed, procs);
        running.extend(helpers);
        dim(ui, process_summary(&running));
        // Sebelum daftar proses terbaca, belum tentu aplikasinya berhenti.
        let running = (!procs.is_empty()).then_some(!running.is_empty());
        for leftover in self.leftovers.iter_mut().flatten() {
            leftover.follow_badge(running);
        }
        let used_by = if running == Some(true) {
            format!("{} (sedang berjalan)", app.name)
        } else {
            app.name.clone()
        };
        ui.add_space(4.0);

        let mut clicked = false;
        ui.horizontal_wrapped(|ui| {
            let ready = self.leftovers.is_some();
            clicked = danger_button(ui, ready, "Hapus Paksa".into());
            if let Some(pick) = select_buttons(ui) {
                for leftover in self.leftovers.iter_mut().flatten() {
                    // "Pilih semua yang aman" kembali mengikuti badge-nya.
                    leftover.chosen = pick != Pick::Safe;
                    leftover.checked = !leftover.claimed && pick.takes(&leftover.verdict(running));
                }
            }
            let rows = self.leftovers.as_deref().unwrap_or_default();
            let chosen = rows.iter().filter(|l| l.checked);
            let total = chosen.clone().filter_map(|l| l.size).sum();
            let text = format!(
                "{} dari {} sisa dipilih  ·  {}",
                chosen.count(),
                rows.len(),
                human_size(total)
            );
            ui.label(egui::RichText::new(text).color(DIM));
        });
        ui.add_space(4.0);
        let Some(rows) = &mut self.leftovers else {
            let text = if self.task.is_finished() {
                "Sisa aplikasi tidak bisa dicari."
            } else {
                "Mencari sisa aplikasi…"
            };
            list::placeholder(ui, text);
            return false;
        };
        if rows.is_empty() {
            list::placeholder(ui, "Tidak ditemukan sisa di luar lokasi aplikasi.");
            return clicked;
        }
        let columns = [("Ukuran", 80.0)];
        list::table(ui, "Sisa aplikasi", &columns, rows.len(), |ui, i, rect| {
            let leftover = &mut rows[i];
            let verdict = leftover.verdict(running);
            let row = Row {
                path: &leftover.path,
                check: if leftover.claimed || verdict.is_blocked() {
                    Check::Locked
                } else {
                    leftover.checked.into()
                },
                indent: 0.0,
                tags: if leftover.claimed {
                    vec![("mungkin milik aplikasi lain".into(), AMBER)]
                } else {
                    Vec::new()
                },
                cells: vec![size_cell(leftover.size)],
                verdict: &verdict,
                used_by: if leftover.claimed {
                    "mungkin aplikasi lain".into()
                } else {
                    used_by.clone()
                },
            };
            match list::path_row(ui, rect, &row, &columns) {
                Some(Hit::Toggle) => {
                    leftover.checked = !leftover.checked;
                    leftover.chosen = true;
                }
                Some(Hit::Reveal) => reveal(&leftover.path),
                None => {}
            }
        });
        clicked
    }
}

fn process_summary(running: &[&ProcInfo]) -> String {
    const SHOWN: usize = 4;
    if running.is_empty() {
        return "Tidak ada prosesnya yang terlihat berjalan.".into();
    }
    let names: Vec<String> = running
        .iter()
        .take(SHOWN)
        .map(|p| format!("{} ({})", p.name, p.pid))
        .collect();
    let more = match running.len().saturating_sub(SHOWN) {
        0 => String::new(),
        n => format!(" dan {n} lainnya"),
    };
    format!("Sedang berjalan: {}{more}", names.join(", "))
}

impl Orphans {
    fn poll(&mut self) {
        let was_finished = self.task.is_finished();
        for message in self.task.poll() {
            match message {
                OrphanMessage::Found(found) => {
                    self.rows = Some(found);
                }
                OrphanMessage::Size(i, size, modified) => {
                    if let Some(rows) = &mut self.rows {
                        rows[i].leftover.size = size;
                        rows[i].leftover.modified = modified;
                        rows[i].sized = true;
                        rows[i].judge();
                    }
                }
            }
        }
        // Baru diurutkan di akhir: nomor baris dipakai selama ukuran dihitung.
        if !was_finished
            && self.task.is_finished()
            && let Some(rows) = &mut self.rows
        {
            rows.sort_by_key(|r| std::cmp::Reverse(r.leftover.size));
        }
    }

    fn checked(&self) -> Vec<PathBuf> {
        let rows = self.rows.iter().flatten();
        rows.filter(|r| r.checked && !r.verdict.is_blocked())
            .map(|r| r.leftover.path.clone())
            .collect()
    }

    /// `true` bila "Hapus terpilih" diklik.
    fn show(&mut self, ui: &mut egui::Ui) -> bool {
        ui.label(egui::RichText::new("Sisa Yatim").size(18.0).strong());
        let help = "Mungkin ditinggalkan aplikasi yang sudah dihapus. Ini perkiraan: periksa \
                    dulu sebelum mencentang.";
        ui.add(egui::Label::new(egui::RichText::new(help).color(AMBER)).wrap());
        ui.add_space(4.0);
        let measured = self.task.is_finished();
        let Some(rows) = &mut self.rows else {
            let text = if measured {
                "Sisa yatim tidak bisa dicari."
            } else {
                "Mencari sisa aplikasi yang sudah terhapus…"
            };
            list::placeholder(ui, text);
            return false;
        };
        let mut clicked = false;
        ui.horizontal_wrapped(|ui| {
            let select = ui.add_enabled_ui(measured, select_buttons).inner;
            if let Some(pick) = select {
                for row in rows.iter_mut() {
                    row.checked = pick.takes(&row.verdict);
                }
            }
            let chosen = rows.iter().filter(|r| r.checked);
            let (count, size) = (
                chosen.clone().count(),
                chosen.map(|r| r.leftover.size).sum(),
            );
            // Menghapus selagi diukur akan menggeser nomor baris.
            clicked = danger_button(ui, count > 0 && measured, "Hapus terpilih".into());
            let all = rows.iter().map(|r| r.leftover.size).sum();
            let mut text = format!(
                "{count} dipilih ({})  ·  {} item, {}",
                human_size(size),
                rows.len(),
                human_size(all)
            );
            if !measured {
                text += "  ·  menghitung ukuran…";
            }
            ui.label(egui::RichText::new(text).color(DIM));
        });
        ui.add_space(4.0);
        if rows.is_empty() {
            list::placeholder(ui, "Tidak ada sisa yatim yang ditemukan.");
            return false;
        }
        let columns = [("Ukuran", 80.0), ("Diubah", 100.0)];
        list::table(ui, "Mungkin yatim", &columns, rows.len(), |ui, i, rect| {
            let orphan = &mut rows[i];
            let row = Row {
                path: &orphan.leftover.path,
                check: if orphan.verdict.is_blocked() {
                    Check::Locked
                } else {
                    orphan.checked.into()
                },
                indent: 0.0,
                tags: vec![if orphan.confirmed {
                    ("aplikasi sudah terhapus".into(), DIM)
                } else {
                    ("mungkin yatim".into(), DIM)
                }],
                cells: vec![
                    size_cell(orphan.sized.then_some(orphan.leftover.size)),
                    date_cell(orphan.leftover.modified),
                ],
                verdict: &orphan.verdict,
                used_by: orphan.used_by(),
            };
            match list::path_row(ui, rect, &row, &columns) {
                Some(Hit::Toggle) => orphan.checked = !orphan.checked,
                Some(Hit::Reveal) => reveal(&orphan.leftover.path),
                None => {}
            }
        });
        clicked
    }
}

pub(super) fn date_cell(time: Option<SystemTime>) -> list::Tag {
    (time.map_or("—".into(), human_date), DIM)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn app(name: &str, id: &str, location: &Path) -> InstalledApp {
        InstalledApp {
            name: name.into(),
            id: Some(id.into()),
            location: location.into(),
            ..Default::default()
        }
    }

    /// Folder sementara dengan `Foo.app` dan sisa milik Foo serta Foo Canary.
    fn fixture() -> (tempfile::TempDir, Vec<InstalledApp>, [PathBuf; 2]) {
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path
        };
        let apps = vec![
            app("Foozle", "com.contoh.foozle", &make("Apps/Foozle.app")),
            app(
                "Foozle Canary",
                "com.contoh.foozle.canary",
                &make("Apps/Foozle Canary.app"),
            ),
        ];
        let leftovers = [
            make("Caches/com.contoh.foozle"),
            make("Caches/com.contoh.foozle.canary"),
        ];
        (dir, apps, leftovers)
    }

    #[test]
    fn deletes_location_and_own_leftovers_but_not_another_apps() {
        let (_dir, apps, [own, other]) = fixture();
        let paths = deletable(&apps[0], &apps, &[own.clone(), other]);
        assert_eq!(paths, [apps[0].location.clone(), own]);
    }

    #[test]
    fn location_holding_another_app_is_kept_with_its_processes() {
        let (dir, mut apps, [own, _]) = fixture();
        // Aplikasi lain terpasang di dalam bundle ini.
        apps[1].location = apps[0].location.join("Contents/Lain.app");
        assert_eq!(
            deletable(&apps[0], &apps, std::slice::from_ref(&own)),
            [own]
        );
        assert!(location_claimed(&apps[0], &apps));
        let procs = [ProcInfo {
            pid: 9,
            exe: Some(apps[0].location.join("Contents/MacOS/x")),
            ..Default::default()
        }];
        assert_eq!(own_processes(&apps[0], false, &procs).len(), 1);
        assert!(own_processes(&apps[0], true, &procs).is_empty());
        drop(dir);
    }

    #[test]
    fn derived_location_is_never_deleted_and_the_user_is_told() {
        let (_dir, mut apps, [own, _]) = fixture();
        apps[0].location_derived = true;
        assert_eq!(
            deletable(&apps[0], &apps, std::slice::from_ref(&own)),
            [own]
        );
        let note = location_note(&apps[0], false).unwrap();
        assert!(note.contains("tidak dihapus") && note.contains("pengelola paket"));
        apps[0].uninstaller = Some("x".into());
        let note = location_note(&apps[0], false).unwrap();
        assert!(note.contains("uninstaller resmi"));
        assert_eq!(location_note(&apps[1], false), None);
    }

    #[test]
    fn official_uninstaller_is_asked_before_anything_is_deleted() {
        let (_dir, mut apps, [own, _]) = fixture();
        apps[0].uninstaller = Some("copot foozle".into());
        let step = begin(apps[0].clone(), Arc::new(apps), vec![own]);
        let Step::Ask(ask) = step else {
            panic!("harus bertanya dulu");
        };
        assert_eq!(ask.lines, ["copot foozle"]);
        assert!(ask.permanent.is_none() && ask.busy.skippable);
    }

    #[test]
    fn force_uninstall_defaults_to_trash() {
        let (_dir, apps, [own, _]) = fixture();
        let Step::Ask(ask) = begin(apps[0].clone(), Arc::new(apps), vec![own.clone()]) else {
            panic!("harus bertanya dulu");
        };
        assert_eq!(ask.permanent, Some(false));
        assert!(ask.lines.iter().any(|l| l.contains("Foozle.app")));
        assert!(
            ask.lines
                .iter()
                .any(|l| l.starts_with("com.contoh.foozle  ·"))
        );
    }

    #[test]
    fn unreadable_app_list_refuses_every_removal() {
        let own = app("Foozle", "com.contoh.foozle", Path::new("/x/Foozle.app"));
        let paths = [
            PathBuf::from("/x/Foozle.app"),
            "/x/com.contoh.foozle".into(),
        ];
        assert_eq!(claimed_paths(&own, &[], &paths).len(), 2);
        assert_eq!(claimed_paths(&own, std::slice::from_ref(&own), &paths), []);
    }

    #[test]
    fn orphan_is_refused_once_its_app_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("com.vendorx.gadgetzilla");
        std::fs::create_dir(&path).unwrap();
        let (paths, roots) = ([path], [dir.path().to_path_buf()]);
        let other = app(
            "Lainnya",
            "org.lainnya.aplikasi",
            Path::new("/x/Lainnya.app"),
        );
        let own = app(
            "Gadgetzilla",
            "com.vendorx.gadgetzilla",
            Path::new("/x/Gadgetzilla.app"),
        );
        assert_eq!(
            still_orphans(&paths, std::slice::from_ref(&other), &roots),
            []
        );
        assert_eq!(still_orphans(&paths, &[other, own], &roots).len(), 1);
        // Daftar aplikasi yang gagal dibaca membuat semuanya tampak yatim.
        assert_eq!(still_orphans(&paths, &[], &roots).len(), 1);
    }

    /// Semua panel digambar tanpa panik dan baris terkunci tidak bisa dipilih.
    #[test]
    fn panels_draw_and_claimed_rows_stay_out_of_the_selection() {
        let (_dir, apps, [own, other]) = fixture();
        let ctx = egui::Context::default();
        let mut tab = Uninstaller::new(&ctx);
        tab.list = Some(Task::spawn(&ctx, |_| {}));
        tab.sizes = vec![Some(5), None];
        tab.apps = Some(Arc::new(apps.clone()));
        let row = |path: PathBuf, claimed| Leftover {
            path,
            size: Some(1),
            claimed,
            protected: None,
            // Walau tercentang, yang terkunci tetap tidak ikut.
            checked: true,
            chosen: true,
        };
        let draw = |tab: &mut Uninstaller| {
            for _ in 0..3 {
                let output = ctx.run(Default::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        assert!(tab.show(ui, &[]).is_none());
                    });
                });
                // egui menulis peringatan di layar bila ada ID widget kembar.
                let drawn = format!("{:?}", output.shapes);
                assert!(!drawn.contains("use of ScrollArea ID"));
                assert!(!drawn.contains("use of widget ID"));
            }
        };
        draw(&mut tab);
        let detail = Detail {
            app: apps[0].clone(),
            location_claimed: false,
            leftovers: Some(vec![row(own.clone(), false), row(other, true)]),
            task: Task::spawn(&ctx, |_| {}),
        };
        assert_eq!(detail.checked(), std::slice::from_ref(&own));
        tab.panel = Panel::App(Box::new(detail));
        draw(&mut tab);
        let orphan = OrphanLeftover {
            path: own,
            size: 0,
            modified: None,
        };
        let task = Task::spawn(&ctx, move |feed| {
            feed.send(OrphanMessage::Found(vec![Orphan::new(
                orphan,
                true,
                Vec::new(),
            )]));
        });
        let mut orphans = Orphans { rows: None, task };
        orphans.task.join();
        orphans.poll();
        assert_eq!(orphans.rows.as_ref().map(Vec::len), Some(1));
        assert!(orphans.checked().is_empty());
        let row = &mut orphans.rows.as_mut().unwrap()[0];
        // Sebelum isinya diukur, waktu ubahnya belum pasti.
        assert!(!row.verdict.is_safe());
        row.leftover.modified = Some(SystemTime::UNIX_EPOCH);
        row.sized = true;
        row.judge();
        assert!(row.verdict.is_safe(), "{:?}", row.verdict);
        tab.panel = Panel::Orphans(orphans);
        draw(&mut tab);
    }

    #[test]
    fn app_is_stopped_only_together_with_its_location() {
        let (_dir, apps, [own, _]) = fixture();
        let app = &apps[0];
        let procs = [ProcInfo {
            pid: 9,
            exe: Some(app.location.join("Contents/MacOS/x")),
            ..Default::default()
        }];
        let paths = deletable(app, &apps, std::slice::from_ref(&own));
        assert!(paths.contains(&own));
        let (kills, _) = stop_targets(app, &apps, false, &procs, &paths);
        // `Plan` melewati proses yang semua path-nya ditolak pemeriksaan ulang.
        assert_eq!(kills[0].paths, std::slice::from_ref(&app.location));
    }

    // Sisa contoh bergaya macOS (`Library/Caches`).
    #[cfg(unix)]
    #[test]
    fn select_safe_ticks_only_safe_leftovers() {
        let ctx = egui::Context::default();
        let row = |path: &str, claimed, protected| Leftover {
            path: path.into(),
            size: Some(1),
            claimed,
            protected,
            checked: true,
            chosen: false,
        };
        let mut detail = Detail {
            app: app("Foozle", "com.contoh.foozle", Path::new("/x/Foozle.app")),
            location_claimed: false,
            leftovers: Some(vec![
                row("/U/a/Library/Caches/com.contoh.foozle", false, None),
                row("/U/a/Library/Application Support/Foozle", false, None),
                row("/U/a/Library/Logs/Foozle", true, None),
                row("/U/a/Library/Logs/Foozle2", false, Some("folder sistem")),
            ]),
            task: Task::spawn(&ctx, |_| {}),
        };
        let other = [ProcInfo {
            pid: 77,
            name: "lain".into(),
            ..Default::default()
        }];
        let running = [ProcInfo {
            exe: Some("/x/Foozle.app/Contents/MacOS/x".into()),
            ..other[0].clone()
        }];
        // Bawaan: hanya yang aman, dan mengikuti keadaan aplikasinya.
        let mut ticks = |procs: &[ProcInfo]| {
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    detail.show(ui, procs, &[]);
                });
            });
            let rows = detail.leftovers.iter().flatten();
            rows.map(|l| l.checked).collect::<Vec<_>>()
        };
        assert_eq!(ticks(&[]), [false; 4], "proses belum terbaca");
        assert_eq!(ticks(&other), [true, false, false, false]);
        assert_eq!(ticks(&running), [false; 4]);
        assert_eq!(ticks(&other), [true, false, false, false]);

        let mut click = |text: &str| {
            let mut run = |events| {
                let input = egui::RawInput {
                    events,
                    ..Default::default()
                };
                ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        detail.show(ui, &other, &[]);
                    });
                })
            };
            run(Vec::new());
            let pos = super::super::position_of(&run(Vec::new()).shapes, text);
            run(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                run(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                }]);
            }
            let rows = detail.leftovers.iter().flatten();
            rows.map(|l| l.checked).collect::<Vec<_>>()
        };
        assert_eq!(click(SELECT_SAFE), [true, false, false, false]);
        // Milik aplikasi lain dan folder sistem tidak pernah ikut.
        assert_eq!(click(SELECT_CAREFUL), [true, true, false, false]);
        assert_eq!(click(CLEAR), [false; 4]);
    }

    #[test]
    fn orphans_are_judged_again_before_the_dialog() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("com.contoh.foozle");
        std::fs::create_dir(&path).unwrap();
        let file = path.join("data");
        std::fs::write(&file, "isi").unwrap();
        let removed = [app("Foozle", "com.contoh.foozle", Path::new(""))];
        let judge = |procs: &[ProcInfo]| {
            let mut items = judge_orphans(vec![path.clone()], &[], &removed, procs);
            items.remove(0)
        };
        let old = SystemTime::now() - std::time::Duration::from_secs(40 * 86_400);
        for path in [&file, &path] {
            let mut open = std::fs::File::options();
            open.read(true);
            // Windows hanya membuka folder dengan FILE_FLAG_BACKUP_SEMANTICS.
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                open.write(true).custom_flags(0x0200_0000);
            }
            open.open(path).unwrap().set_modified(old).unwrap();
        }
        assert!(judge(&[]).verdict.is_safe());
        assert_eq!(judge(&[]).size, 3);
        let helper = ProcInfo {
            pid: 8,
            name: "com.contoh.foozle.Helper".into(),
            ..Default::default()
        };
        assert!(!judge(&[helper]).verdict.is_safe());
        std::fs::write(&file, "baru").unwrap();
        assert!(!judge(&[]).verdict.is_safe());
    }

    #[test]
    fn only_our_own_removal_is_recorded() {
        let mut own = app("Foozle", "com.contoh.foozle", Path::new("/x/Foozle.app"));
        let removed = [PathBuf::from("/x/Foozle.app")];
        assert!(removed_by_us(&own, &removed));
        assert!(!removed_by_us(&own, &[]), "sudah hilang sebelumnya");
        own.location_derived = true;
        assert!(!removed_by_us(&own, &removed));
    }

    #[test]
    fn helpers_outside_the_app_are_stopped_unless_protected() {
        let (_dir, apps, [own, _]) = fixture();
        let app = &apps[0];
        let helper = |pid, protected| {
            let mut p = ProcInfo {
                pid,
                name: "AB12CD34EF.com.contoh.foozle.Helper".into(),
                exe: Some(PathBuf::from("/x/Helper")),
                ..Default::default()
            };
            p.flags.protected = protected;
            p
        };
        let inside = ProcInfo {
            exe: Some(app.location.join("com.contoh.foozle.Helper")),
            ..helper(3, false)
        };
        let procs = [helper(1, false), helper(2, true), inside];
        let paths = deletable(app, &apps, std::slice::from_ref(&own));
        let (kills, untouched) = stop_targets(app, &apps, false, &procs, &paths);
        let stopped: Vec<_> = kills.iter().map(|k| k.target.key.0).collect();
        assert_eq!(stopped, [3, 1]);
        assert_eq!(kills[1].paths, paths);
        // Ringkasan panel menyebut proses yang sama dengan dialognya.
        let (mut shown, helpers) = running_processes(app, &apps, false, &procs);
        shown.extend(helpers);
        let shown: Vec<_> = shown.iter().map(|p| p.pid).collect();
        assert_eq!(shown, [3, 1, 2]);
        assert!(untouched.len() == 1 && untouched[0].contains("PID 2"));
    }

    /// Pencopotan sungguhan atas aplikasi buatan di folder sementara: proses,
    /// Finder, dan Trash asli. Item ujinya dihapus lagi dari Trash.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "memakai Finder dan Trash sungguhan"]
    fn e2e_dummy_app_is_stopped_and_trashed_with_its_leftover() {
        use super::super::flow::e2e::{approve, take_from_trash, watch};
        use std::process::Command;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let name = format!("Rilsdummy{}", std::process::id());
        let id = format!("com.example.{}", name.to_lowercase());
        let location = root.join(format!("Applications/{name}.app"));
        let caches = root.join("Library/Caches");
        let leftover = caches.join(&id);
        std::fs::create_dir_all(location.join("Contents/MacOS")).unwrap();
        std::fs::create_dir_all(&leftover).unwrap();
        std::fs::write(leftover.join("cache.bin"), vec![0; 4096]).unwrap();
        let program = location.join("Contents/MacOS/dummy");
        // Salinan program sistem ditolak macOS, jadi dibuat sendiri.
        let source = root.join("dummy.c");
        let code = "#include <unistd.h>\nint main(void) { sleep(600); return 0; }\n";
        std::fs::write(&source, code).unwrap();
        let mut cc = Command::new("cc");
        let compiled = cc.arg(&source).arg("-o").arg(&program).status();
        assert!(compiled.unwrap().success());
        let running = watch(&mut Command::new(&program));

        let app = app(&name, &id, &location);
        let found = find_leftovers(&app, &[caches]);
        assert_eq!(found, std::slice::from_ref(&leftover));
        let mut flow = Flow::new(&egui::Context::default());
        let apps = Arc::new(vec![app.clone()]);
        flow.start(Busy::new("x"), move |_| begin(app, apps, found));
        let (lines, outcome) = approve(&mut flow, false);
        println!("dialog: {lines:#?}\nhasil: {:#?}", outcome.report);
        println!("proses: {:?}", outcome.kills);
        let trashed = [&location, &leftover].map(|p| take_from_trash(p));
        assert!(lines[0].starts_with("Hentikan: dummy"));
        assert_eq!(outcome.kills.len(), 1);
        println!("status keluar: {:?}", running.join().unwrap());
        assert!(!location.exists() && !leftover.exists());
        assert_eq!(trashed, [true, true]);
    }
}
