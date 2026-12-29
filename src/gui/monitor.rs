//! Tab Monitor: kartu CPU/RAM/GPU, filter, dan tabel proses.

use super::uninstall::{CAREFUL_HELP, CLEAR, Pick, SAFE_HELP, SELECT_CAREFUL, SELECT_SAFE};
use super::{
    AMBER, BACKGROUND, BADGE_WIDTH, BORDER, Confirm, DIM, PANEL, RADIUS, RAISED, RED, TEAL, TEXT,
    Toast, ToastKind, level_summary, list, paint_badge, verdict_lines, verdict_tooltip,
};
use crate::procs::{KillOutcome, ProcFlags, ProcInfo, Sampler, Snapshot, Storage, kill_process};
use crate::util::human_size;
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, pos2, vec2};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, channel, sync_channel};
use std::time::{Duration, Instant};

const SAMPLE_EVERY: Duration = Duration::from_secs(1);
/// Jarak minimum antar-sampel supaya persen CPU bermakna.
const SAMPLE_GAP: Duration = Duration::from_millis(250);
const HISTORY: usize = 60;
/// Penghentian bisa makan ~4 detik per proses, jadi dikerjakan bersamaan.
const KILL_WORKERS: usize = 16;
const MAX_FAILURE_TOASTS: usize = 3;
/// Batas "Hentikan semua": lebih dari ini hampir pasti salah pilih.
const MAX_BULK: usize = 50;
const MIN_BULK_QUERY: usize = 3;

const SAMPLER_DEAD: &str =
    "Pembacaan proses berhenti karena kesalahan. Buka ulang RilsCleaner untuk memperbarui data.";

const ROW_HEIGHT: f32 = 44.0;
const HEADER_HEIGHT: f32 = 30.0;
const CARD_HEIGHT: f32 = 104.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Safe,
    AgentLeftover,
    Background,
    Autostart,
    Unknown,
    Stray,
}

impl Filter {
    const ALL: [(Filter, &str, &str); 7] = [
        (Filter::All, "Semua", "Semua proses di komputer ini"),
        (
            Filter::Safe,
            "Aman",
            "Ditinggalkan induknya dan tidak terlihat dipakai, jadi aman dihentikan",
        ),
        (
            Filter::AgentLeftover,
            "Sisa agent",
            "Proses dev yang ditinggalkan AI agent atau terminal yang sudah ditutup",
        ),
        (
            Filter::Background,
            "Latar belakang",
            "Berjalan tanpa jendela",
        ),
        (
            Filter::Autostart,
            "Auto-start",
            "Dijalankan otomatis saat masuk",
        ),
        (
            Filter::Unknown,
            "Tidak dikenal",
            "Berjalan dari lokasi yang tidak biasa",
        ),
        (
            Filter::Stray,
            "Yatim",
            "Skrip atau program tertinggal yang proses induknya sudah tidak ada",
        ),
    ];

    fn matches(self, p: &ProcInfo) -> bool {
        let flags = &p.flags;
        match self {
            Filter::All => true,
            Filter::Safe => p.verdict.is_safe(),
            Filter::AgentLeftover => flags.agent_leftover,
            Filter::Background => flags.background,
            Filter::Autostart => flags.autostart,
            Filter::Unknown => flags.unknown,
            Filter::Stray => flags.stray,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Safety,
    Name,
    Pid,
    Cpu,
    Mem,
    Gpu,
    Port,
    Age,
    Label,
}

impl Column {
    /// Judul dan lebar; `Name` dan `Label` berbagi sisa ruang.
    const ALL: [(Column, &str, f32); 9] = [
        (Column::Safety, "Keamanan", BADGE_WIDTH - 4.0),
        (Column::Name, "Nama", 0.0),
        (Column::Pid, "PID", 50.0),
        (Column::Cpu, "CPU", 54.0),
        (Column::Mem, "RAM", 68.0),
        (Column::Gpu, "GPU", 40.0),
        (Column::Port, "Port", 70.0),
        (Column::Age, "Umur", 68.0),
        (Column::Label, "Label · Induk", 0.0),
    ];

    fn is_number(self) -> bool {
        !matches!(self, Column::Safety | Column::Name | Column::Label)
    }

    /// Klik pertama pada kolom angka menampilkan yang terbesar dulu.
    fn starts_descending(self) -> bool {
        matches!(
            self,
            Column::Cpu | Column::Mem | Column::Gpu | Column::Age | Column::Label
        )
    }

    fn compare(self, a: &ProcInfo, b: &ProcInfo) -> Ordering {
        match self {
            Column::Safety => a.verdict.level.cmp(&b.verdict.level),
            Column::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            Column::Pid => a.pid.cmp(&b.pid),
            Column::Cpu => a.cpu.total_cmp(&b.cpu),
            Column::Mem => a.mem.cmp(&b.mem),
            Column::Gpu => a.gpu.unwrap_or(-1.0).total_cmp(&b.gpu.unwrap_or(-1.0)),
            Column::Port => a.ports.iter().min().cmp(&b.ports.iter().min()),
            Column::Age => a.age_secs.cmp(&b.age_secs),
            Column::Label => label_rank(&a.flags).cmp(&label_rank(&b.flags)),
        }
    }
}

/// Lebar kolom Label, tersempit dan terlebar.
const LABEL_WIDTH: (f32, f32) = (114.0, 176.0);
const ACTION_WIDTH: f32 = 84.0;
const CHECK_WIDTH: f32 = 26.0;
const CELL_GAP: f32 = 14.0;

/// Label sebuah proses, yang paling penting dulu.
fn labels(f: &ProcFlags) -> Vec<(&'static str, Color32)> {
    [
        (f.protected, "Terlindung", DIM),
        (f.agent_leftover, "Sisa agent", RED),
        (f.unknown, "Tidak dikenal", AMBER),
        (f.stray, "Yatim", Color32::from_rgb(0x60, 0xa5, 0xfa)),
        (
            f.autostart,
            "Auto-start",
            Color32::from_rgb(0xb7, 0x9c, 0xff),
        ),
        (f.background, "Latar belakang", DIM),
    ]
    .into_iter()
    .filter(|(on, ..)| *on)
    .map(|(_, name, color)| (name, color))
    .collect()
}

fn label_rank(f: &ProcFlags) -> u8 {
    [
        f.agent_leftover,
        f.unknown,
        f.stray,
        f.autostart,
        f.background,
    ]
    .iter()
    .fold(0, |rank, on| rank << 1 | u8::from(*on))
}

/// PID plus waktu mulai: tetap menunjuk proses yang sama walau PID dipakai ulang.
pub(super) type Key = (u32, u64);

pub(super) fn key(p: &ProcInfo) -> Key {
    (p.pid, p.start_time)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Target {
    pub key: Key,
    pub name: String,
}

enum KillMessage {
    Started(Vec<Key>),
    Done(Vec<(Target, KillOutcome)>),
}

/// Tombol massal yang diklik.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bulk {
    Filtered,
    Selected,
}

fn can_stop(p: &ProcInfo) -> bool {
    !p.flags.protected && !p.verdict.is_blocked()
}

struct View {
    filter: Filter,
    query: String,
    sort: Column,
    descending: bool,
}

impl View {
    /// Indeks proses yang tampil, sudah terurut.
    fn rows(&self, procs: &[ProcInfo]) -> Vec<usize> {
        let query = self.query.trim().to_lowercase();
        let mut rows: Vec<usize> = (0..procs.len())
            .filter(|i| self.filter.matches(&procs[*i]) && matches_query(&procs[*i], &query))
            .collect();
        rows.sort_by(|a, b| {
            let (a, b) = (&procs[*a], &procs[*b]);
            let order = self.sort.compare(a, b);
            let order = if self.descending {
                order.reverse()
            } else {
                order
            };
            // Ke arah mana pun, proses tanpa port selalu di akhir.
            let no_port = |p: &ProcInfo| self.sort == Column::Port && p.ports.is_empty();
            (no_port(a).cmp(&no_port(b)))
                .then(order)
                .then(a.pid.cmp(&b.pid))
        });
        rows
    }

    fn sort_by(&mut self, column: Column) {
        if self.sort == column {
            self.descending = !self.descending;
        } else {
            self.sort = column;
            self.descending = column.starts_descending();
        }
    }

    /// Alasan `targets` tidak boleh dihentikan sekaligus. Filter yang mencakup
    /// hampir seluruh komputer butuh pencarian yang cukup spesifik.
    fn bulk_block(&self, targets: &[&ProcInfo]) -> Option<String> {
        let narrow = matches!(
            self.filter,
            Filter::Safe | Filter::AgentLeftover | Filter::Stray | Filter::Autostart
        );
        let query = self.query.trim();
        // "80" juga cocok dengan banyak perintah, jadi PID/port harus tepat
        // untuk semua target.
        let exact = !query.is_empty() && targets.iter().all(|p| is_exact(p, query));
        if !narrow && query.chars().count() < MIN_BULK_QUERY && !exact {
            Some(format!(
                "Pilih chip Aman, atau cari min. {MIN_BULK_QUERY} huruf / PID / port yang tepat"
            ))
        } else if targets.is_empty() {
            Some("Tidak ada yang bisa dihentikan".into())
        } else if targets.len() > MAX_BULK {
            Some(format!(
                "Maksimal {MAX_BULK} sekaligus, persempit pencarian"
            ))
        } else {
            None
        }
    }
}

/// `query` persis PID atau salah satu port proses ini.
fn is_exact(p: &ProcInfo, query: &str) -> bool {
    p.pid.to_string() == query || p.ports.iter().any(|port| port.to_string() == query)
}

/// `query` sudah huruf kecil.
fn matches_query(p: &ProcInfo, query: &str) -> bool {
    query.is_empty()
        || p.name.to_lowercase().contains(query)
        || p.cmd.to_lowercase().contains(query)
        || is_exact(p, query)
}

/// Pertahankan urutan `previous`; proses baru ditaruh di akhir.
fn keep_order(rows: &mut [usize], procs: &[ProcInfo], previous: &[Key]) {
    let rank: HashMap<Key, usize> = previous.iter().enumerate().map(|(i, k)| (*k, i)).collect();
    rows.sort_by_key(|i| rank.get(&key(&procs[*i])).copied().unwrap_or(usize::MAX));
}

fn age_text(p: &ProcInfo) -> String {
    if p.start_time == 0 {
        "—".into()
    } else {
        human_age(p.age_secs)
    }
}

fn human_age(secs: u64) -> String {
    let (minutes, hours, days) = (secs / 60, secs / 3600, secs / 86400);
    if days > 0 {
        format!("{days} hari")
    } else if hours > 0 {
        format!("{hours} j {} m", minutes % 60)
    } else if minutes > 0 {
        format!("{minutes} mnt")
    } else {
        format!("{secs} dtk")
    }
}

fn describe(p: &ProcInfo) -> String {
    let mut line = format!("{}  ·  PID {}  ·  {}", p.name, p.pid, human_size(p.mem));
    if !p.launched_by.is_empty() {
        line += &format!("  ·  induk: {}", p.launched_by);
    }
    if !p.ports.is_empty() {
        line += &format!("  ·  port {}", port_list(&p.ports));
    }
    line
}

fn port_list(ports: &[u16]) -> String {
    let ports: Vec<_> = ports.iter().map(u16::to_string).collect();
    ports.join(", ")
}

fn failure_text(target: &Target, reason: &str) -> String {
    let mut text = format!(
        "Gagal menghentikan {} (PID {}): {reason}",
        target.name, target.key.0
    );
    // Access denied dari Windows tidak menyebut cara mengatasinya.
    if cfg!(windows) && reason.contains("(os error 5)") {
        text += " Butuh hak admin.";
    }
    text
}

pub(super) fn result_toasts(results: &[(Target, KillOutcome)]) -> Vec<Toast> {
    let mut toasts = Vec::new();
    let mut summary = |kind, wanted: &[KillOutcome], what: &str| {
        let hits: Vec<_> = results.iter().filter(|r| wanted.contains(&r.1)).collect();
        match hits[..] {
            [] => {}
            [(t, _)] => toasts.push(Toast::new(
                kind,
                format!("{} (PID {}) {what}", t.name, t.key.0),
            )),
            _ => toasts.push(Toast::new(kind, format!("{} proses {what}", hits.len()))),
        }
    };
    summary(
        ToastKind::Success,
        &[KillOutcome::Stopped, KillOutcome::Killed],
        "dihentikan",
    );
    summary(
        ToastKind::Info,
        &[KillOutcome::AlreadyGone],
        "sudah berhenti",
    );
    let failures: Vec<String> = results
        .iter()
        .filter_map(|(t, outcome)| match outcome {
            KillOutcome::Refused(why) => Some(format!("{} tidak dihentikan: {why}", t.name)),
            KillOutcome::Failed(why) => Some(failure_text(t, why)),
            _ => None,
        })
        .collect();
    let hidden = failures.len().saturating_sub(MAX_FAILURE_TOASTS);
    toasts.extend(
        failures
            .into_iter()
            .take(MAX_FAILURE_TOASTS)
            .map(|text| Toast::new(ToastKind::Error, text)),
    );
    if hidden > 0 {
        toasts.push(Toast::new(
            ToastKind::Error,
            format!("{hidden} proses lain juga gagal dihentikan"),
        ));
    }
    toasts
}

/// Memblokir sampai semua target selesai. Setiap target selalu punya hasil,
/// juga bila `kill` panik.
pub(super) fn kill_all(
    targets: Vec<Target>,
    kill: impl Fn(u32, u64) -> KillOutcome + Sync,
) -> Vec<(Target, KillOutcome)> {
    let kill = |t: &Target| {
        catch_unwind(AssertUnwindSafe(|| kill(t.key.0, t.key.1)))
            .unwrap_or_else(|_| KillOutcome::Failed("kesalahan internal".into()))
    };
    let kill = |t: &Target| {
        let outcome = kill(t);
        crate::activity::record_kill(t.key.0, &t.name, &outcome);
        outcome
    };
    let workers = targets.len().min(KILL_WORKERS);
    let queue = Mutex::new(targets.into_iter());
    let next = || queue.lock().ok()?.next();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                s.spawn(|| {
                    std::iter::from_fn(next)
                        .map(|t| {
                            let outcome = kill(&t);
                            (t, outcome)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .flatten()
            .collect()
    })
}

/// Kanal berkapasitas satu: saat jendela tidak digambar (mis. diminimalkan),
/// pengambilan sampel ikut berhenti.
fn sample_loop(tx: &SyncSender<Snapshot>, ctx: &egui::Context) {
    let mut sampler = Sampler::new();
    // Sampel pertama selalu berisi CPU 0.
    sampler.sample();
    std::thread::sleep(SAMPLE_GAP);
    loop {
        let start = Instant::now();
        if tx.send(sampler.sample()).is_err() {
            return;
        }
        ctx.request_repaint();
        std::thread::sleep(SAMPLE_EVERY.saturating_sub(start.elapsed()).max(SAMPLE_GAP));
    }
}

/// Bangunkan UI saat thread sampel berakhir, supaya kegagalannya terlihat.
pub(super) struct RepaintOnDrop(pub egui::Context);

impl Drop for RepaintOnDrop {
    fn drop(&mut self) {
        self.0.request_repaint();
    }
}

#[derive(Default)]
struct History(VecDeque<f32>);

impl History {
    /// `value` antara 0 dan 1.
    fn push(&mut self, value: f32) {
        if self.0.len() == HISTORY {
            self.0.pop_front();
        }
        self.0.push_back(value.clamp(0.0, 1.0));
    }
}

pub struct Monitor {
    ctx: egui::Context,
    snapshots: Receiver<Snapshot>,
    snapshot: Option<Snapshot>,
    /// Thread sampel mati; data di layar tidak akan diperbarui lagi.
    sampler_dead: bool,
    cpu: History,
    mem: History,
    gpu: History,
    disk: History,
    view: View,
    /// Urutan baris terakhir; dibekukan selama kursor di atas tabel supaya
    /// baris tidak berpindah tepat saat user akan mengklik.
    order: Vec<Key>,
    pointer_on_table: bool,
    stopping: HashSet<Key>,
    /// Yang dicentang; hanya yang sedang tampil yang pernah dihentikan.
    selected: HashSet<Key>,
    kills_tx: Sender<KillMessage>,
    kills: Receiver<KillMessage>,
}

impl Monitor {
    pub fn new(ctx: &egui::Context) -> Self {
        let (tx, snapshots) = sync_channel(1);
        let thread_ctx = ctx.clone();
        std::thread::spawn(move || {
            let wake = RepaintOnDrop(thread_ctx);
            // Dibuang sebelum `wake`: UI harus sudah melihat kanal terputus.
            let tx = tx;
            sample_loop(&tx, &wake.0);
        });
        Self::with_snapshots(ctx, snapshots)
    }

    fn with_snapshots(ctx: &egui::Context, snapshots: Receiver<Snapshot>) -> Self {
        let (kills_tx, kills) = channel();
        Monitor {
            ctx: ctx.clone(),
            snapshots,
            snapshot: None,
            sampler_dead: false,
            cpu: History::default(),
            mem: History::default(),
            gpu: History::default(),
            disk: History::default(),
            view: View {
                filter: Filter::All,
                query: String::new(),
                sort: Column::Mem,
                descending: true,
            },
            order: Vec::new(),
            pointer_on_table: false,
            stopping: HashSet::new(),
            selected: HashSet::new(),
            kills_tx,
            kills,
        }
    }

    /// Ambil hasil dari thread latar; mengembalikan toast untuk ditampilkan.
    pub fn poll(&mut self) -> Vec<Toast> {
        let mut toasts = Vec::new();
        loop {
            let s = match self.snapshots.try_recv() {
                Ok(s) => s,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !self.sampler_dead {
                        self.sampler_dead = true;
                        toasts.push(Toast::new(ToastKind::Error, SAMPLER_DEAD));
                    }
                    break;
                }
            };
            self.cpu.push(s.cpu_total / 100.0);
            self.mem.push(mem_fraction(&s));
            if let Some(disk) = s.storage {
                self.disk.push(disk_fraction(disk));
            }
            if let Some(gpu) = s.gpu_total {
                self.gpu.push(gpu / 100.0);
            }
            if !self.selected.is_empty() {
                let alive: HashSet<Key> = s.procs.iter().map(key).collect();
                self.selected.retain(|k| alive.contains(k));
            }
            self.snapshot = Some(s);
        }
        while let Ok(message) = self.kills.try_recv() {
            match message {
                KillMessage::Started(keys) => self.stopping.extend(keys),
                KillMessage::Done(results) => {
                    toasts.extend(result_toasts(&results));
                    for (target, outcome) in &results {
                        self.stopping.remove(&target.key);
                        let gone =
                            !matches!(outcome, KillOutcome::Refused(_) | KillOutcome::Failed(_));
                        if gone && let Some(s) = &mut self.snapshot {
                            s.procs.retain(|p| key(p) != target.key);
                        }
                    }
                }
            }
        }
        toasts
    }

    /// Proses dari sampel terakhir; kosong sebelum sampel pertama.
    pub fn procs(&self) -> &[ProcInfo] {
        self.snapshot.as_ref().map_or(&[], |s| &s.procs)
    }

    /// Mengembalikan dialog yang harus dibuka, bila user meminta penghentian.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<Confirm> {
        ui.horizontal(|ui| {
            ui.heading("Monitor");
            if self.sampler_dead && self.snapshot.is_some() {
                ui.label(egui::RichText::new(SAMPLER_DEAD).color(RED));
            }
        });
        ui.add_space(6.0);
        let Some(snapshot) = self.snapshot.take() else {
            ui.centered_and_justified(|ui| {
                if self.sampler_dead {
                    ui.label(egui::RichText::new(SAMPLER_DEAD).color(RED));
                    return;
                }
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Membaca daftar proses…");
                });
            });
            return None;
        };
        self.cards(ui, &snapshot);
        ui.add_space(10.0);
        let filter_changed = self.filters(ui, &snapshot.procs);

        let mut rows = self.view.rows(&snapshot.procs);
        if self.pointer_on_table && !filter_changed {
            keep_order(&mut rows, &snapshot.procs, &self.order);
        }
        self.order = rows.iter().map(|i| key(&snapshot.procs[*i])).collect();
        let rows: Vec<&ProcInfo> = rows.iter().map(|i| &snapshot.procs[*i]).collect();

        let bulk = self.toolbar(ui, &rows);
        let single = self.table(ui, &rows);
        let targets: Option<Vec<&ProcInfo>> = match bulk {
            Some(Bulk::Filtered) => Some(self.stoppable(&rows)),
            Some(Bulk::Selected) => Some(self.chosen(&rows)),
            None => single.map(|p| vec![p]),
        };
        let confirm = targets.map(|t| self.confirm(&t));
        self.snapshot = Some(snapshot);
        confirm
    }

    fn stoppable<'a>(&self, rows: &[&'a ProcInfo]) -> Vec<&'a ProcInfo> {
        rows.iter()
            .copied()
            .filter(|p| can_stop(p) && !self.stopping.contains(&key(p)))
            .collect()
    }

    /// Yang dicentang di antara baris yang tampil.
    fn chosen<'a>(&self, rows: &[&'a ProcInfo]) -> Vec<&'a ProcInfo> {
        let mut chosen = self.stoppable(rows);
        chosen.retain(|p| self.selected.contains(&key(p)));
        chosen
    }

    /// Yang dipilih tombol `pick`, atau alasan tombolnya mati: batas dan syarat
    /// pencariannya sama dengan penghentian massal.
    fn pick<'a>(&self, rows: &[&'a ProcInfo], pick: Pick) -> Result<Vec<&'a ProcInfo>, String> {
        let mut safe = self.stoppable(rows);
        safe.retain(|p| pick.takes(&p.verdict));
        if safe.is_empty() {
            return Err(match pick {
                Pick::Safe => "Tidak ada yang berbadge Aman di daftar ini",
                _ => "Tidak ada yang berbadge Aman atau Hati-hati di daftar ini",
            }
            .into());
        }
        match self.view.bulk_block(&safe) {
            Some(why) => Err(why),
            None => Ok(safe),
        }
    }

    /// Target dibekukan di sini: yang dihentikan persis yang dibaca user.
    fn confirm(&self, procs: &[&ProcInfo]) -> Confirm {
        let targets: Vec<Target> = procs
            .iter()
            .map(|p| Target {
                key: key(p),
                name: p.name.clone(),
            })
            .collect();
        let (tx, ctx) = (self.kills_tx.clone(), self.ctx.clone());
        let title = match procs {
            [p] => format!("Hentikan paksa {}?", p.name),
            _ => format!("Hentikan paksa {} proses?", procs.len()),
        };
        let total = procs.iter().map(|p| p.mem).sum();
        Confirm {
            title,
            note: format!(
                "{} proses: {}. Pekerjaan yang belum disimpan bisa hilang. RAM yang dipakai: {}.",
                procs.len(),
                level_summary(procs.iter().map(|p| p.verdict.level)),
                human_size(total)
            ),
            warning: None,
            lines: verdict_lines(
                &procs
                    .iter()
                    .map(|p| (&p.verdict, describe(p)))
                    .collect::<Vec<_>>(),
            ),
            permanent: None,
            consent: None,
            ok_label: "Hentikan Paksa".into(),
            on_ok: Box::new(move |_| {
                let _ = tx.send(KillMessage::Started(
                    targets.iter().map(|t| t.key).collect(),
                ));
                std::thread::spawn(move || {
                    let _ = tx.send(KillMessage::Done(kill_all(targets, kill_process)));
                    ctx.request_repaint();
                });
            }),
        }
    }

    fn cards(&self, ui: &mut egui::Ui, s: &Snapshot) {
        let gap = 14.0;
        let width = (ui.available_width() - 3.0 * gap) / 4.0;
        let (area, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), CARD_HEIGHT), Sense::hover());
        let card = |i: usize| {
            let min = area.min + vec2(i as f32 * (width + gap), 0.0);
            Rect::from_min_size(min, vec2(width, CARD_HEIGHT))
        };
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let painter = ui.painter();
        paint_card(
            painter,
            card(0),
            "CPU",
            &format!("{:.0}%", s.cpu_total),
            &format!("{cores} inti  ·  {} proses", s.procs.len()),
            &self.cpu,
        );
        paint_card(
            painter,
            card(1),
            "RAM",
            &format!("{:.0}%", mem_fraction(s) * 100.0),
            &format!("{} / {}", human_size(s.mem_used), human_size(s.mem_total)),
            &self.mem,
        );
        let value = s.gpu_total.map_or("—".into(), |g| format!("{g:.0}%"));
        let detail = match s.gpu_total {
            Some(_) if cfg!(target_os = "macos") => "total saja, bukan per proses",
            Some(_) => "total",
            None => "tidak terbaca di komputer ini",
        };
        paint_card(painter, card(2), "GPU", &value, detail, &self.gpu);
        let (value, detail) = match s.storage {
            Some(d) => (
                format!("{:.0}%", disk_fraction(d) * 100.0),
                format!(
                    "{} tersedia dari {}",
                    human_size(d.available),
                    human_size(d.total)
                ),
            ),
            None => ("—".into(), "tidak terbaca di komputer ini".into()),
        };
        paint_card(painter, card(3), "Penyimpanan", &value, &detail, &self.disk);
    }

    /// Chip filter dan kotak cari; `true` bila pilihan berubah.
    fn filters(&mut self, ui: &mut egui::Ui, procs: &[ProcInfo]) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            for (filter, name, help) in Filter::ALL {
                let count = procs.iter().filter(|p| filter.matches(p)).count();
                let active = self.view.filter == filter;
                if chip(ui, name, Some(count), active)
                    .on_hover_text(help)
                    .clicked()
                {
                    self.view.filter = filter;
                    changed = true;
                }
            }
            let search = egui::TextEdit::singleline(&mut self.view.query)
                .hint_text("Cari nama, PID, port, atau perintah")
                .margin(egui::Margin::symmetric(12.0, 6.0))
                .desired_width(f32::INFINITY);
            changed |= ui.add(search).changed();
        });
        changed
    }

    /// Ringkasan, pilihan, dan tombol massal.
    fn toolbar(&mut self, ui: &mut egui::Ui, rows: &[&ProcInfo]) -> Option<Bulk> {
        let targets = self.stoppable(rows);
        let (stoppable, block) = (targets.len(), self.view.bulk_block(&targets));
        let total = rows.iter().map(|p| p.mem).sum();
        let summary = format!(
            "{} proses  ·  {} RAM  ·  {stoppable} bisa dihentikan",
            rows.len(),
            human_size(total)
        );
        ui.label(egui::RichText::new(summary).color(DIM));
        let mut clicked = None;
        ui.horizontal_wrapped(|ui| {
            let danger = |text: String| {
                egui::Button::new(egui::RichText::new(text).color(RED))
                    .fill(RED.gamma_multiply(0.12))
                    .stroke(Stroke::new(1.0_f32, RED.gamma_multiply(0.5)))
            };
            for (pick, text, help) in [
                (Pick::Safe, SELECT_SAFE, SAFE_HELP),
                (Pick::Careful, SELECT_CAREFUL, CAREFUL_HELP),
            ] {
                let picked = self.pick(rows, pick);
                let button = ui.add_enabled(picked.is_ok(), egui::Button::new(text));
                let button = match &picked {
                    Err(why) => button.on_disabled_hover_text(why),
                    Ok(_) => button.on_hover_text(help),
                };
                if button.clicked() {
                    self.selected = picked.iter().flatten().map(|p| key(p)).collect();
                }
            }
            if ui.button(CLEAR).clicked() {
                self.selected.clear();
            }
            let chosen = self.chosen(rows).len();
            let fits = (1..=MAX_BULK).contains(&chosen);
            let button = danger(format!("Hentikan terpilih ({chosen})"));
            let button = ui.add_enabled(fits, button);
            if chosen > MAX_BULK {
                button.on_disabled_hover_text(format!("Maksimal {MAX_BULK} sekaligus"));
            } else if button.clicked() {
                clicked = Some(Bulk::Selected);
            }
            let button = danger("Hentikan semua yang terfilter".into());
            if ui.add_enabled(block.is_none(), button).clicked() {
                clicked = Some(Bulk::Filtered);
            }
            if let Some(why) = block {
                let why = egui::RichText::new(why).size(12.5).color(AMBER);
                ui.add(egui::Label::new(why).truncate());
            }
        });
        clicked
    }

    /// Mengembalikan proses yang tombol hentikannya diklik.
    fn table<'a>(&mut self, ui: &mut egui::Ui, rows: &[&'a ProcInfo]) -> Option<&'a ProcInfo> {
        let area = ui.available_rect_before_wrap();
        ui.painter().rect_filled(area, RADIUS, PANEL);
        self.pointer_on_table =
            ui.rect_contains_pointer(area.with_min_y(area.top() + HEADER_HEIGHT));
        ui.spacing_mut().item_spacing.y = 0.0;

        let (header, _) = ui.allocate_exact_size(vec2(area.width(), HEADER_HEIGHT), Sense::hover());
        for ((column, title, _), cell) in Column::ALL.into_iter().zip(cells(header)) {
            if header_cell(ui, cell, column, title, &self.view) {
                self.view.sort_by(column);
                // Urutan baru dihitung di frame berikutnya.
                ui.ctx().request_repaint();
            }
        }
        ui.painter().hline(
            area.x_range(),
            header.bottom(),
            Stroke::new(1.0_f32, BORDER),
        );
        if rows.is_empty() {
            ui.centered_and_justified(|ui| {
                let text = if self.view.query.trim().is_empty() {
                    "Tidak ada proses di kategori ini. Aman!"
                } else {
                    "Tidak ada proses yang cocok dengan pencarian."
                };
                ui.label(egui::RichText::new(text).color(DIM));
            });
            return None;
        }
        let mut clicked = None;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(
            ui,
            ROW_HEIGHT,
            rows.len(),
            |ui, range| {
                ui.set_clip_rect(ui.clip_rect().intersect(area));
                for p in &rows[range] {
                    let size = vec2(ui.available_width(), ROW_HEIGHT);
                    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                    let key = key(p);
                    let checked = self.selected.contains(&key);
                    match row(ui, rect, p, self.stopping.contains(&key), checked) {
                        Some(RowHit::Stop) => clicked = Some(*p),
                        Some(RowHit::Toggle) if checked => {
                            self.selected.remove(&key);
                        }
                        Some(RowHit::Toggle) => {
                            self.selected.insert(key);
                        }
                        None => {}
                    }
                }
            },
        );
        clicked
    }
}

fn disk_fraction(d: Storage) -> f32 {
    if d.total == 0 {
        0.0
    } else {
        (d.used() as f64 / d.total as f64) as f32
    }
}

fn mem_fraction(s: &Snapshot) -> f32 {
    if s.mem_total == 0 {
        0.0
    } else {
        (s.mem_used as f64 / s.mem_total as f64) as f32
    }
}

fn paint_card(
    painter: &egui::Painter,
    rect: Rect,
    title: &str,
    value: &str,
    detail: &str,
    history: &History,
) {
    painter.rect_filled(rect, RADIUS, PANEL);
    let left = rect.left() + 16.0;
    let text = |y: f32, text: &str, size: f32, color: Color32| {
        painter.text(
            pos2(left, rect.top() + y),
            Align2::LEFT_CENTER,
            text,
            FontId::proportional(size),
            color,
        );
    };
    text(20.0, title, 13.0, DIM);
    text(50.0, value, 28.0, TEXT);
    text(84.0, detail, 12.0, DIM);
    let graph = Rect::from_min_max(
        pos2(rect.left() + rect.width() * 0.42, rect.top() + 16.0),
        pos2(rect.right() - 16.0, rect.top() + 66.0),
    );
    sparkline(painter, graph, history);
}

/// Titik terbaru di kanan; sumbu tegak selalu 0–100%.
fn sparkline(painter: &egui::Painter, rect: Rect, history: &History) {
    painter.hline(rect.x_range(), rect.bottom(), Stroke::new(1.0_f32, BORDER));
    let step = rect.width() / (HISTORY - 1) as f32;
    let first = HISTORY - history.0.len();
    let points: Vec<_> = history
        .0
        .iter()
        .enumerate()
        .map(|(i, v)| {
            pos2(
                rect.left() + (first + i) as f32 * step,
                rect.bottom() - v * rect.height(),
            )
        })
        .collect();
    let mut fill = egui::Mesh::default();
    for (i, pair) in points.windows(2).enumerate() {
        let base = 4 * i as u32;
        for p in pair {
            fill.colored_vertex(*p, TEAL.gamma_multiply(0.12));
            fill.colored_vertex(pos2(p.x, rect.bottom()), TEAL.gamma_multiply(0.12));
        }
        fill.add_triangle(base, base + 1, base + 2);
        fill.add_triangle(base + 1, base + 2, base + 3);
        painter.line_segment([pair[0], pair[1]], Stroke::new(2.0_f32, TEAL));
    }
    painter.add(egui::Shape::mesh(fill));
}

pub(super) fn chip(
    ui: &mut egui::Ui,
    name: &str,
    count: Option<usize>,
    active: bool,
) -> egui::Response {
    let font = FontId::proportional(13.0);
    let (name_color, count_color) = if active {
        (BACKGROUND, BACKGROUND)
    } else {
        (TEXT, DIM)
    };
    let painter = ui.painter();
    let label = painter.layout_no_wrap(name.into(), font.clone(), name_color);
    let count = count.map(|n| painter.layout_no_wrap(n.to_string(), font, count_color));
    let count_width = count.as_ref().map_or(0.0, |g| g.size().x + 6.0);
    let size = vec2(label.size().x + count_width + 24.0, 30.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), active, name)
    });
    let painter = ui.painter();
    if active {
        painter.rect_filled(rect, 15.0, TEAL);
    } else {
        let hot = response.hovered() || response.has_focus();
        painter.rect_filled(rect, 15.0, if hot { BORDER } else { RAISED });
    }
    let y = |galley: &egui::Galley| rect.center().y - galley.size().y / 2.0;
    painter.galley(pos2(rect.left() + 12.0, y(&label)), label, TEXT);
    if let Some(count) = count {
        let x = rect.right() - 12.0 - count.size().x;
        painter.galley(pos2(x, y(&count)), count, DIM);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Kotak tiap kolom data di dalam `row`; ruang tombol ada di kanan.
fn cells(row: Rect) -> [Rect; Column::ALL.len()] {
    let gaps = CELL_GAP * Column::ALL.len() as f32;
    let fixed: f32 = Column::ALL.iter().map(|c| c.2).sum();
    let mut inner = row.shrink2(vec2(14.0, 0.0));
    inner.min.x += CHECK_WIDTH;
    let spare = inner.width() - fixed - gaps - ACTION_WIDTH;
    let label = (spare - 200.0).clamp(LABEL_WIDTH.0, LABEL_WIDTH.1);
    let name = (spare - label).max(80.0);
    let mut x = inner.left();
    Column::ALL.map(|(column, _, width)| {
        let width = match column {
            Column::Name => name,
            Column::Label => label,
            _ => width,
        };
        let cell = Rect::from_min_size(pos2(x, row.top()), vec2(width, row.height()));
        x += width + CELL_GAP;
        cell
    })
}

fn header_cell(ui: &egui::Ui, cell: Rect, column: Column, title: &str, view: &View) -> bool {
    let response = ui.interact(cell, ui.id().with(("header", title)), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), title)
    });
    let sorted = view.sort == column;
    let color = if sorted || response.hovered() || response.has_focus() {
        TEXT
    } else {
        DIM
    };
    let (align, x) = if column.is_number() {
        (Align2::RIGHT_CENTER, cell.right())
    } else {
        (Align2::LEFT_CENTER, cell.left())
    };
    let painter = ui.painter();
    let text = painter.text(
        pos2(x, cell.center().y),
        align,
        title,
        FontId::proportional(12.5),
        color,
    );
    if sorted {
        let x = if column.is_number() {
            text.left() - 9.0
        } else {
            text.right() + 9.0
        };
        let c = pos2(x, cell.center().y);
        let tip = if view.descending { 3.0 } else { -3.0 };
        painter.add(egui::Shape::convex_polygon(
            vec![
                c + vec2(-4.0, -tip),
                c + vec2(4.0, -tip),
                c + vec2(0.0, tip),
            ],
            TEAL,
            Stroke::NONE,
        ));
    }
    let response = match column {
        Column::Cpu => response.on_hover_text("Persen dari satu inti; bisa lebih dari 100%"),
        Column::Gpu if cfg!(target_os = "macos") => {
            response.on_hover_text("macOS tidak menyediakan GPU per proses")
        }
        _ => response,
    };
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

pub(super) fn truncated(
    text: &str,
    size: f32,
    color: Color32,
    width: f32,
) -> egui::text::LayoutJob {
    let mut job =
        egui::text::LayoutJob::simple_singleline(text.into(), FontId::proportional(size), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    job
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowHit {
    Stop,
    Toggle,
}

/// ID widget memakai kunci proses, bukan
/// nomor baris, jadi klik tidak pernah mengenai proses lain yang baru saja
/// menempati baris itu.
fn row(
    ui: &mut egui::Ui,
    rect: Rect,
    p: &ProcInfo,
    stopping: bool,
    checked: bool,
) -> Option<RowHit> {
    let id = egui::Id::new(("process", key(p)));
    if ui.rect_contains_pointer(rect) {
        ui.painter()
            .rect_filled(rect.shrink2(vec2(4.0, 1.0)), 6.0, RAISED);
    }
    let muted = p.flags.protected || stopping;
    let main = if muted {
        DIM.gamma_multiply(0.75)
    } else {
        TEXT
    };
    let faint = DIM.gamma_multiply(if muted { 0.65 } else { 0.9 });
    let [safety, name, pid, cpu, mem, gpu, port, age, label] = cells(rect);
    paint_badge(ui.painter(), safety, p.verdict.level);

    let painter = ui.painter();
    let line = |y: f32, text: &str, size: f32, color: Color32| {
        let galley = painter.layout_job(truncated(text, size, color, name.width()));
        painter.galley(pos2(name.left(), rect.top() + y), galley, color);
    };
    line(5.0, &p.name, 14.0, main);
    let command = if p.cmd.is_empty() {
        p.exe.as_ref().map(|e| e.display().to_string())
    } else {
        Some(p.cmd.clone())
    };
    line(24.0, command.as_deref().unwrap_or("—"), 11.5, faint);

    let number = |cell: Rect, text: String, color: Color32| {
        painter.with_clip_rect(cell.intersect(ui.clip_rect())).text(
            cell.right_center(),
            Align2::RIGHT_CENTER,
            text,
            FontId::proportional(13.5),
            color,
        );
    };
    let hot = |on: bool| if on && !muted { AMBER } else { main };
    number(pid, p.pid.to_string(), faint);
    number(cpu, format!("{:.1}%", p.cpu), hot(p.cpu >= 50.0));
    number(mem, human_size(p.mem), hot(p.mem >= 1 << 30));
    number(gpu, p.gpu.map_or("—".into(), |g| format!("{g:.0}%")), main);
    let ports = match p.ports[..] {
        [] => String::new(),
        [one] => one.to_string(),
        [first, ..] => format!("{first} +{}", p.ports.len() - 1),
    };
    number(port, ports, if muted { main } else { TEAL });
    number(age, age_text(p), faint);
    paint_labels(ui, label.with_max_y(rect.top() + 24.0), &p.flags);
    let launcher = truncated(&p.launched_by, 11.5, faint, label.width());
    let launcher = ui.painter().layout_job(launcher);
    let at = pos2(label.left(), rect.top() + 25.0);
    ui.painter().galley(at, launcher, faint);

    let details = rect.with_max_x(label.right());
    let free = can_stop(p) && !stopping;
    let sense = if free { Sense::click() } else { Sense::hover() };
    let toggle = ui.interact(details, id.with("details"), sense);
    toggle.widget_info(|| {
        let label = format!("{} (PID {}), {}", p.name, p.pid, p.verdict.level.badge());
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, free, checked, label)
    });
    let state = if free {
        list::Check::from(checked)
    } else {
        list::Check::Locked
    };
    let center = pos2(rect.left() + 14.0 + 8.0, rect.center().y);
    list::checkbox(ui, center, state, toggle.has_focus());
    let toggled = toggle.on_hover_ui(|ui| details_tooltip(ui, p)).clicked();

    let action = Rect::from_center_size(
        pos2(rect.right() - 14.0 - ACTION_WIDTH / 2.0, rect.center().y),
        vec2(ACTION_WIDTH, 28.0),
    );
    if stopping {
        ui.painter().text(
            action.center(),
            Align2::CENTER_CENTER,
            "Berhenti…",
            FontId::proportional(13.0),
            DIM,
        );
    } else if can_stop(p) && stop_button(ui, action, id.with("stop"), &p.name) {
        return Some(RowHit::Stop);
    }
    toggled.then_some(RowHit::Toggle)
}

fn paint_labels(ui: &egui::Ui, cell: Rect, flags: &ProcFlags) {
    let painter = ui.painter();
    let labels = labels(flags);
    let mut x = cell.left();
    for (i, (name, color)) in labels.iter().enumerate() {
        let galley = painter.layout_no_wrap((*name).into(), FontId::proportional(11.5), *color);
        let width = galley.size().x + 14.0;
        // Sisakan tempat untuk "+n" bila masih ada label setelah ini.
        let reserve = if i + 1 < labels.len() { 22.0 } else { 0.0 };
        if x + width + reserve > cell.right() {
            let rest = format!("+{}", labels.len() - i);
            let at = pos2(x + 2.0, cell.center().y);
            painter.text(
                at,
                Align2::LEFT_CENTER,
                rest,
                FontId::proportional(11.5),
                DIM,
            );
            return;
        }
        let pill = Rect::from_min_size(pos2(x, cell.center().y - 9.0), vec2(width, 18.0));
        painter.rect_filled(pill, 9.0, color.gamma_multiply(0.15));
        let at = pill.center() - galley.size() / 2.0;
        painter.galley(at, galley, *color);
        x += width + 5.0;
    }
}

fn details_tooltip(ui: &mut egui::Ui, p: &ProcInfo) {
    ui.set_max_width(520.0);
    ui.strong(format!("{} (PID {})", p.name, p.pid));
    verdict_tooltip(ui, &p.verdict, &p.launched_by);
    let mut line = |title: &str, value: String| {
        if !value.is_empty() {
            ui.label(egui::RichText::new(format!("{title}: {value}")).color(DIM));
        }
    };
    let path = |p: &Option<std::path::PathBuf>| {
        p.as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    };
    // Baris perintah bisa sampai ratusan KB.
    line("Perintah", p.cmd.chars().take(600).collect());
    line("Program", path(&p.exe));
    line("Folder kerja", path(&p.cwd));
    line("Induk", p.ppid.map(|p| p.to_string()).unwrap_or_default());
    line("Port", port_list(&p.ports));
    let labels: Vec<_> = labels(&p.flags).into_iter().map(|l| l.0).collect();
    line("Label", labels.join(", "));
}

fn stop_button(ui: &egui::Ui, rect: Rect, id: egui::Id, name: &str) -> bool {
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| {
        let label = format!("Hentikan Paksa {name}");
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    let hot = response.hovered() || response.has_focus();
    let (fill, text) = if hot {
        (Color32::from_rgb(0xc8, 0x36, 0x3c), Color32::WHITE)
    } else {
        (RED.gamma_multiply(0.12), RED)
    };
    ui.painter().rect_filled(rect, RADIUS, fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        "Hentikan",
        FontId::proportional(13.0),
        text,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

#[cfg(test)]
mod tests {
    use super::super::{CONTENT_MARGIN, MIN_WINDOW_WIDTH, SIDEBAR_WIDTH};
    use super::*;
    use crate::verdict::Safety;

    fn proc(pid: u32, name: &str, mem: u64) -> ProcInfo {
        ProcInfo {
            pid,
            name: name.into(),
            mem,
            start_time: 1000,
            ..Default::default()
        }
    }

    fn view(filter: Filter, query: &str, sort: Column, descending: bool) -> View {
        View {
            filter,
            query: query.into(),
            sort,
            descending,
        }
    }

    fn sample() -> Vec<ProcInfo> {
        let mut node = proc(30, "node", 5);
        node.flags.agent_leftover = true;
        node.flags.stray = true;
        node.ports = vec![8765];
        let mut bash = proc(20, "Bash", 9);
        bash.flags.stray = true;
        bash.cmd = "/bin/bash /tmp/Loop.sh".into();
        vec![node, bash, proc(10, "init", 5)]
    }

    fn pids(v: &View, procs: &[ProcInfo]) -> Vec<u32> {
        v.rows(procs).into_iter().map(|i| procs[i].pid).collect()
    }

    #[test]
    fn filters_and_searches() {
        let procs = sample();
        let find = |filter, query| pids(&view(filter, query, Column::Pid, false), &procs);
        assert_eq!(find(Filter::All, ""), [10, 20, 30]);
        assert_eq!(find(Filter::AgentLeftover, ""), [30]);
        assert_eq!(find(Filter::Stray, ""), [20, 30]);
        assert_eq!(find(Filter::Stray, " LOOP "), [20]);
        assert_eq!(find(Filter::All, "8765"), [30]);
        assert_eq!(find(Filter::All, "10"), [10]);
        assert!(find(Filter::Autostart, "").is_empty());
    }

    #[test]
    fn sorts_with_stable_ties() {
        let procs = sample();
        let sorted = |column, desc| pids(&view(Filter::All, "", column, desc), &procs);
        assert_eq!(sorted(Column::Mem, true), [20, 10, 30]);
        assert_eq!(sorted(Column::Mem, false), [10, 30, 20]);
        assert_eq!(sorted(Column::Name, false), [20, 10, 30]);
        assert_eq!(sorted(Column::Port, false), [30, 10, 20]);
        assert_eq!(sorted(Column::Port, true), [30, 10, 20]);
        assert_eq!(sorted(Column::Label, true), [30, 20, 10]);
    }

    #[test]
    fn frozen_order_keeps_rows_in_place() {
        let procs = sample();
        let mut rows = vec![0, 1, 2];
        // PID 30 dipakai ulang: bukan proses yang sama, jadi pindah ke akhir.
        keep_order(&mut rows, &procs, &[(30, 1), (10, 1000), (20, 1000)]);
        assert_eq!(rows, [2, 1, 0]);
    }

    fn blocked(filter: Filter, query: &str, targets: &[ProcInfo]) -> bool {
        let targets: Vec<_> = targets.iter().collect();
        view(filter, query, Column::Mem, true)
            .bulk_block(&targets)
            .is_some()
    }

    #[test]
    fn narrow_filters_allow_bulk_without_search() {
        for filter in [
            Filter::Safe,
            Filter::AgentLeftover,
            Filter::Stray,
            Filter::Autostart,
        ] {
            assert!(!blocked(filter, "", &sample()), "{filter:?}");
            assert!(!blocked(filter, "a", &sample()), "{filter:?}");
            assert!(blocked(filter, "", &[]), "{filter:?}");
        }
    }

    #[test]
    fn broad_filters_need_a_specific_search() {
        let procs = sample();
        for filter in [Filter::All, Filter::Background, Filter::Unknown] {
            for query in ["", "   ", "a", " no ", "é1"] {
                assert!(blocked(filter, query, &procs), "{filter:?} {query:?}");
            }
            assert!(!blocked(filter, "nod", &procs), "{filter:?}");
        }
    }

    #[test]
    fn short_number_allows_bulk_only_when_every_target_matches_exactly() {
        let mut web = proc(40, "nginx", 1);
        web.ports = vec![80, 443];
        assert!(!blocked(Filter::All, "80", &[web.clone()]));
        assert!(!blocked(Filter::All, "40", &[web.clone()]));
        // Proses kedua hanya cocok lewat isi perintahnya.
        let mut other = proc(41, "tool", 1);
        other.cmd = "tool --size 80".into();
        assert!(blocked(Filter::All, "80", &[web, other]));
    }

    #[test]
    fn bulk_is_capped() {
        let procs: Vec<_> = (0..=MAX_BULK as u32)
            .map(|i| proc(100 + i, "node", 1))
            .collect();
        for (filter, query) in [(Filter::AgentLeftover, ""), (Filter::All, "node")] {
            assert!(!blocked(filter, query, &procs[..MAX_BULK]));
            assert!(blocked(filter, query, &procs));
        }
    }

    #[test]
    fn columns_fit_before_the_button_at_minimum_width() {
        let content = MIN_WINDOW_WIDTH - SIDEBAR_WIDTH - 2.0 * CONTENT_MARGIN;
        for width in [content, 980.0, 1600.0] {
            let row = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, ROW_HEIGHT));
            let cells = cells(row);
            for pair in cells.windows(2) {
                assert!(pair[0].right() < pair[1].left(), "{width}");
            }
            let button = row.right() - 14.0 - ACTION_WIDTH;
            assert!(cells[8].right() < button, "{width}");
            assert!(cells[1].width() >= 130.0, "{width}");
        }
    }

    #[test]
    fn dead_sampler_is_reported_once() {
        let (tx, rx) = sync_channel(1);
        let mut monitor = Monitor::with_snapshots(&egui::Context::default(), rx);
        assert!(monitor.poll().is_empty());
        tx.send(Snapshot::default()).unwrap();
        drop(tx);
        assert_eq!(monitor.poll(), [Toast::new(ToastKind::Error, SAMPLER_DEAD)]);
        assert!(monitor.sampler_dead && monitor.snapshot.is_some());
        assert!(monitor.poll().is_empty());
    }

    #[test]
    fn panicking_kill_still_clears_every_target() {
        let (_tx, rx) = sync_channel(1);
        let mut monitor = Monitor::with_snapshots(&egui::Context::default(), rx);
        let targets: Vec<Target> = (0..40)
            .map(|i| Target {
                key: (i, 1),
                name: "node".into(),
            })
            .collect();
        let keys = targets.iter().map(|t| t.key).collect();
        monitor.kills_tx.send(KillMessage::Started(keys)).unwrap();
        monitor.poll();
        assert_eq!(monitor.stopping.len(), 40);
        let results = kill_all(targets, |pid, _| {
            assert!(pid % 2 == 0, "sengaja panik");
            KillOutcome::Stopped
        });
        monitor.kills_tx.send(KillMessage::Done(results)).unwrap();
        let toasts = monitor.poll();
        assert!(monitor.stopping.is_empty());
        assert_eq!(toasts[0].text, "20 proses dihentikan");
        assert_eq!(toasts[1].kind, ToastKind::Error);
    }

    #[test]
    fn bulk_skips_protected_and_already_stopping() {
        let (_tx, rx) = sync_channel(1);
        let mut monitor = Monitor::with_snapshots(&egui::Context::default(), rx);
        let mut procs = sample();
        procs[0].flags.protected = true;
        monitor.stopping.insert((20, 1000));
        let rows: Vec<_> = procs.iter().collect();
        let left: Vec<_> = monitor.stoppable(&rows).iter().map(|p| p.pid).collect();
        assert_eq!(left, [10]);
    }

    #[test]
    fn select_safe_takes_visible_safe_rows_within_the_caps() {
        let (_tx, rx) = sync_channel(1);
        let mut monitor = Monitor::with_snapshots(&egui::Context::default(), rx);
        let mut procs = sample();
        procs.push(proc(40, "node", 1));
        procs.push(proc(50, "node", 1));
        procs[0].verdict.level = Safety::Aman;
        procs[1].verdict.level = Safety::HatiHati;
        procs[2].verdict.level = Safety::Bahaya;
        procs[3].verdict.level = Safety::Aman;
        procs[4].verdict.level = Safety::Aman;
        procs[4].flags.protected = true;
        let rows: Vec<_> = procs.iter().collect();
        let safe = |m: &Monitor, rows: &[&ProcInfo]| {
            let safe = m.pick(rows, Pick::Safe);
            safe.map(|s| s.iter().map(|p| p.pid).collect::<Vec<_>>())
        };
        // Semua proses tanpa pencarian terlalu luas untuk pilihan massal.
        assert!(safe(&monitor, &rows).is_err());
        monitor.view.query = "node".into();
        assert_eq!(safe(&monitor, &rows), Ok(vec![30, 40]));
        let careful = monitor.pick(&rows, Pick::Careful).unwrap();
        let careful: Vec<_> = careful.iter().map(|p| p.verdict.level).collect();
        assert!(careful.contains(&Safety::HatiHati), "{careful:?}");
        assert!(!careful.contains(&Safety::Bahaya));
        monitor.view.query.clear();
        monitor.view.filter = Filter::Safe;
        assert_eq!(pids(&monitor.view, &procs).len(), 3);
        assert_eq!(safe(&monitor, &rows), Ok(vec![30, 40]));
        assert_eq!(safe(&monitor, &rows[..1]), Ok(vec![30]));
        assert!(safe(&monitor, &rows[1..3]).is_err());

        monitor.selected = procs.iter().map(key).collect();
        let chosen: Vec<_> = monitor.chosen(&rows).iter().map(|p| p.pid).collect();
        assert_eq!(
            chosen,
            [30, 20, 40],
            "Bahaya dan terlindung tidak pernah ikut"
        );
        assert_eq!(
            monitor.chosen(&rows[..1]).len(),
            1,
            "yang tersembunyi tidak ikut"
        );

        let many: Vec<_> = (0..=MAX_BULK as u32)
            .map(|i| {
                let mut p = proc(100 + i, "node", 1);
                p.verdict.level = Safety::Aman;
                p
            })
            .collect();
        let many: Vec<_> = many.iter().collect();
        assert!(safe(&monitor, &many).is_err());
        assert_eq!(safe(&monitor, &many[1..]).unwrap().len(), MAX_BULK);
    }

    #[test]
    fn confirm_shows_levels_with_reasons() {
        let (_tx, rx) = sync_channel(1);
        let monitor = Monitor::with_snapshots(&egui::Context::default(), rx);
        let mut p = proc(40, "node", 1);
        p.verdict.reasons = vec!["punya jendela yang terbuka".into()];
        p.launched_by = "zsh (6)".into();
        let confirm = monitor.confirm(&[&p]);
        assert!(confirm.note.contains("1 hati-hati"), "{}", confirm.note);
        assert_eq!(confirm.lines[0], "⚠ Hati-hati (1)");
        assert!(confirm.lines[1].contains("induk: zsh (6)"));
        assert!(confirm.lines[2].contains("punya jendela"));
    }

    #[test]
    fn unknown_start_time_has_no_age() {
        let mut p = proc(1, "x", 1);
        p.start_time = 0;
        assert_eq!(age_text(&p), "—");
    }

    #[test]
    fn formats_age() {
        for (secs, text) in [
            (0, "0 dtk"),
            (59, "59 dtk"),
            (60, "1 mnt"),
            (3599, "59 mnt"),
            (3 * 3600 + 20 * 60, "3 j 20 m"),
            (86400 * 2 + 5, "2 hari"),
        ] {
            assert_eq!(human_age(secs), text);
        }
    }

    #[test]
    fn toasts_report_every_outcome() {
        let result = |pid, outcome| {
            let name = "node".to_string();
            (
                Target {
                    key: (pid, 1),
                    name,
                },
                outcome,
            )
        };
        let toasts = result_toasts(&[
            result(1, KillOutcome::Stopped),
            result(2, KillOutcome::Killed),
            result(3, KillOutcome::AlreadyGone),
            result(4, KillOutcome::Failed("butuh hak admin".into())),
        ]);
        assert_eq!(
            toasts,
            [
                Toast::new(ToastKind::Success, "2 proses dihentikan"),
                Toast::new(ToastKind::Info, "node (PID 3) sudah berhenti"),
                Toast::new(
                    ToastKind::Error,
                    "Gagal menghentikan node (PID 4): butuh hak admin"
                ),
            ]
        );
        let many: Vec<_> = (0..10)
            .map(|i| result(i, KillOutcome::Failed("x".into())))
            .collect();
        let toasts = result_toasts(&many);
        assert_eq!(toasts.len(), MAX_FAILURE_TOASTS + 1);
        assert!(toasts[MAX_FAILURE_TOASTS].text.starts_with("7 proses lain"));
    }
}
