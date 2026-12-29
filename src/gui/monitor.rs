//! Tab Monitor: kartu CPU/RAM/GPU, filter, dan tabel proses.

use super::{
    AMBER, BORDER, Confirm, DIM, PANEL, RADIUS, RAISED, RED, TEAL, TEXT, Toast, ToastKind, accent,
    gradient_rect,
};
use crate::procs::{KillOutcome, ProcFlags, ProcInfo, Sampler, Snapshot, kill_process};
use crate::util::human_size;
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, pos2, vec2};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::{Duration, Instant};

const SAMPLE_EVERY: Duration = Duration::from_secs(1);
/// Jarak minimum antar-sampel supaya persen CPU bermakna.
const SAMPLE_GAP: Duration = Duration::from_millis(250);
const HISTORY: usize = 60;
/// Penghentian bisa makan ~4 detik per proses, jadi dikerjakan bersamaan.
const KILL_WORKERS: usize = 16;
const MAX_FAILURE_TOASTS: usize = 3;

const ROW_HEIGHT: f32 = 44.0;
const HEADER_HEIGHT: f32 = 30.0;
const CARD_HEIGHT: f32 = 104.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    AgentLeftover,
    Background,
    Autostart,
    Unknown,
    Orphan,
}

impl Filter {
    const ALL: [(Filter, &str, &str); 6] = [
        (Filter::All, "Semua", "Semua proses di komputer ini"),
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
            Filter::Orphan,
            "Yatim",
            "Proses induknya sudah tidak ada, termasuk skrip yang tertinggal",
        ),
    ];

    fn matches(self, flags: &ProcFlags) -> bool {
        match self {
            Filter::All => true,
            Filter::AgentLeftover => flags.agent_leftover,
            Filter::Background => flags.background,
            Filter::Autostart => flags.autostart,
            Filter::Unknown => flags.unknown,
            Filter::Orphan => flags.orphan,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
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
    /// Judul dan lebar; `Name` mengisi sisa ruang.
    const ALL: [(Column, &str, f32); 8] = [
        (Column::Name, "Nama", 0.0),
        (Column::Pid, "PID", 50.0),
        (Column::Cpu, "CPU", 54.0),
        (Column::Mem, "RAM", 68.0),
        (Column::Gpu, "GPU", 40.0),
        (Column::Port, "Port", 70.0),
        (Column::Age, "Umur", 68.0),
        (Column::Label, "Label", 176.0),
    ];

    fn is_number(self) -> bool {
        !matches!(self, Column::Name | Column::Label)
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
            Column::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            Column::Pid => a.pid.cmp(&b.pid),
            Column::Cpu => a.cpu.total_cmp(&b.cpu),
            Column::Mem => a.mem.cmp(&b.mem),
            Column::Gpu => a.gpu.unwrap_or(-1.0).total_cmp(&b.gpu.unwrap_or(-1.0)),
            // Yang tidak membuka port selalu setelah yang membuka.
            Column::Port => {
                let port = |p: &ProcInfo| p.ports.iter().min().map_or(u32::MAX, |p| (*p).into());
                port(a).cmp(&port(b))
            }
            Column::Age => a.age_secs.cmp(&b.age_secs),
            Column::Label => label_rank(&a.flags).cmp(&label_rank(&b.flags)),
        }
    }
}

const ACTION_WIDTH: f32 = 116.0;
const CELL_GAP: f32 = 14.0;

/// Label sebuah proses, yang paling penting dulu.
fn labels(f: &ProcFlags) -> Vec<(&'static str, Color32)> {
    [
        (f.protected, "Terlindung", DIM),
        (f.agent_leftover, "Sisa agent", RED),
        (f.unknown, "Tidak dikenal", AMBER),
        (f.orphan, "Yatim", Color32::from_rgb(0x60, 0xa5, 0xfa)),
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
        f.orphan,
        f.autostart,
        f.background,
    ]
    .iter()
    .fold(0, |rank, on| rank << 1 | u8::from(*on))
}

/// PID plus waktu mulai: tetap menunjuk proses yang sama walau PID dipakai ulang.
type Key = (u32, u64);

fn key(p: &ProcInfo) -> Key {
    (p.pid, p.start_time)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    key: Key,
    name: String,
}

enum KillMessage {
    Started(Vec<Key>),
    Done(Vec<(Target, KillOutcome)>),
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
            .filter(|i| self.filter.matches(&procs[*i].flags) && matches_query(&procs[*i], &query))
            .collect();
        rows.sort_by(|a, b| {
            let (a, b) = (&procs[*a], &procs[*b]);
            let order = self.sort.compare(a, b);
            let order = if self.descending {
                order.reverse()
            } else {
                order
            };
            order.then(a.pid.cmp(&b.pid))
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

    /// "Semua" tanpa pencarian berarti seluruh komputer; itu tidak pernah
    /// boleh dihentikan sekaligus.
    fn allows_bulk(&self) -> bool {
        self.filter != Filter::All || !self.query.trim().is_empty()
    }
}

/// `query` sudah huruf kecil.
fn matches_query(p: &ProcInfo, query: &str) -> bool {
    query.is_empty()
        || p.name.to_lowercase().contains(query)
        || p.cmd.to_lowercase().contains(query)
        || p.pid.to_string() == query
        || p.ports.iter().any(|port| port.to_string() == query)
}

/// Pertahankan urutan `previous`; proses baru ditaruh di akhir.
fn keep_order(rows: &mut [usize], procs: &[ProcInfo], previous: &[Key]) {
    let rank: HashMap<Key, usize> = previous.iter().enumerate().map(|(i, k)| (*k, i)).collect();
    rows.sort_by_key(|i| rank.get(&key(&procs[*i])).copied().unwrap_or(usize::MAX));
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

fn result_toasts(results: &[(Target, KillOutcome)]) -> Vec<Toast> {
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

/// Memblokir sampai semua target selesai.
fn kill_all(targets: Vec<Target>) -> Vec<(Target, KillOutcome)> {
    let workers = targets.len().min(KILL_WORKERS);
    let queue = Mutex::new(targets.into_iter());
    let next = || queue.lock().ok()?.next();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                s.spawn(|| {
                    std::iter::from_fn(next)
                        .map(|t| {
                            let outcome = kill_process(t.key.0, t.key.1);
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
    cpu: History,
    mem: History,
    gpu: History,
    view: View,
    /// Urutan baris terakhir; dibekukan selama kursor di atas tabel supaya
    /// baris tidak berpindah tepat saat user akan mengklik.
    order: Vec<Key>,
    pointer_on_table: bool,
    stopping: HashSet<Key>,
    kills_tx: Sender<KillMessage>,
    kills: Receiver<KillMessage>,
}

impl Monitor {
    pub fn new(ctx: &egui::Context) -> Self {
        let (tx, snapshots) = sync_channel(1);
        let thread_ctx = ctx.clone();
        std::thread::spawn(move || sample_loop(&tx, &thread_ctx));
        let (kills_tx, kills) = channel();
        Monitor {
            ctx: ctx.clone(),
            snapshots,
            snapshot: None,
            cpu: History::default(),
            mem: History::default(),
            gpu: History::default(),
            view: View {
                filter: Filter::All,
                query: String::new(),
                sort: Column::Mem,
                descending: true,
            },
            order: Vec::new(),
            pointer_on_table: false,
            stopping: HashSet::new(),
            kills_tx,
            kills,
        }
    }

    /// Ambil hasil dari thread latar; mengembalikan toast untuk ditampilkan.
    pub fn poll(&mut self) -> Vec<Toast> {
        while let Ok(s) = self.snapshots.try_recv() {
            self.cpu.push(s.cpu_total / 100.0);
            self.mem.push(mem_fraction(&s));
            if let Some(gpu) = s.gpu_total {
                self.gpu.push(gpu / 100.0);
            }
            self.snapshot = Some(s);
        }
        let mut toasts = Vec::new();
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

    /// Mengembalikan dialog yang harus dibuka, bila user meminta penghentian.
    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<Confirm> {
        ui.heading("Monitor");
        ui.add_space(6.0);
        let Some(snapshot) = self.snapshot.take() else {
            ui.centered_and_justified(|ui| {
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
        let targets: Option<Vec<&ProcInfo>> = if bulk {
            Some(self.stoppable(&rows))
        } else {
            single.map(|p| vec![p])
        };
        let confirm = targets.map(|t| self.confirm(&t));
        self.snapshot = Some(snapshot);
        confirm
    }

    fn stoppable<'a>(&self, rows: &[&'a ProcInfo]) -> Vec<&'a ProcInfo> {
        rows.iter()
            .copied()
            .filter(|p| !p.flags.protected && !self.stopping.contains(&key(p)))
            .collect()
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
                "Pekerjaan yang belum disimpan bisa hilang. RAM yang dipakai: {}.",
                human_size(total)
            ),
            lines: procs.iter().map(|p| describe(p)).collect(),
            permanent_toggle: false,
            ok_label: "Hentikan Paksa".into(),
            on_ok: Box::new(move |_| {
                let _ = tx.send(KillMessage::Started(
                    targets.iter().map(|t| t.key).collect(),
                ));
                std::thread::spawn(move || {
                    let _ = tx.send(KillMessage::Done(kill_all(targets)));
                    ctx.request_repaint();
                });
            }),
        }
    }

    fn cards(&self, ui: &mut egui::Ui, s: &Snapshot) {
        let gap = 14.0;
        let width = (ui.available_width() - 2.0 * gap) / 3.0;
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
    }

    /// Chip filter dan kotak cari; `true` bila pilihan berubah.
    fn filters(&mut self, ui: &mut egui::Ui, procs: &[ProcInfo]) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            for (filter, name, help) in Filter::ALL {
                let count = procs.iter().filter(|p| filter.matches(&p.flags)).count();
                let active = self.view.filter == filter;
                if chip(ui, name, count, active).on_hover_text(help).clicked() {
                    self.view.filter = filter;
                    changed = true;
                }
            }
            let search = egui::TextEdit::singleline(&mut self.view.query)
                .hint_text("Cari nama, PID, atau port")
                .margin(egui::Margin::symmetric(12.0, 6.0))
                .desired_width(f32::INFINITY);
            changed |= ui.add(search).changed();
        });
        changed
    }

    /// Ringkasan dan tombol massal; `true` bila tombolnya diklik.
    fn toolbar(&self, ui: &mut egui::Ui, rows: &[&ProcInfo]) -> bool {
        let stoppable = self.stoppable(rows).len();
        let size = vec2(ui.available_width(), 32.0);
        ui.allocate_ui_with_layout(
            size,
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let enabled = stoppable > 0 && self.view.allows_bulk();
                let button = egui::Button::new(
                    egui::RichText::new("Hentikan semua yang terfilter").color(RED),
                )
                .fill(RED.gamma_multiply(0.12))
                .stroke(Stroke::new(1.0_f32, RED.gamma_multiply(0.5)));
                let why = if self.view.allows_bulk() {
                    "Tidak ada proses yang bisa dihentikan di daftar ini"
                } else {
                    "Pilih filter atau ketik pencarian dulu"
                };
                let clicked = ui
                    .add_enabled(enabled, button)
                    .on_disabled_hover_text(why)
                    .clicked();
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let total = rows.iter().map(|p| p.mem).sum();
                    ui.label(
                        egui::RichText::new(format!(
                            "{} proses  ·  {} RAM  ·  {stoppable} bisa dihentikan",
                            rows.len(),
                            human_size(total)
                        ))
                        .color(DIM),
                    );
                });
                clicked
            },
        )
        .inner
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
                ui.label(egui::RichText::new("Tidak ada proses yang cocok. Aman!").color(DIM));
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
                    if row(ui, rect, p, self.stopping.contains(&key(p))) {
                        clicked = Some(*p);
                    }
                }
            },
        );
        clicked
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
        let color = |p: egui::Pos2| accent((p.x - rect.left()) / rect.width());
        let base = 4 * i as u32;
        for p in pair {
            fill.colored_vertex(*p, color(*p).gamma_multiply(0.25));
            fill.colored_vertex(pos2(p.x, rect.bottom()), Color32::TRANSPARENT);
        }
        fill.add_triangle(base, base + 1, base + 2);
        fill.add_triangle(base + 1, base + 2, base + 3);
        painter.line_segment([pair[0], pair[1]], Stroke::new(2.0_f32, color(pair[1])));
    }
    painter.add(egui::Shape::mesh(fill));
}

fn chip(ui: &mut egui::Ui, name: &str, count: usize, active: bool) -> egui::Response {
    let font = FontId::proportional(13.0);
    let (name_color, count_color) = if active {
        (Color32::WHITE, Color32::WHITE)
    } else {
        (TEXT, DIM)
    };
    let painter = ui.painter();
    let label = painter.layout_no_wrap(name.into(), font.clone(), name_color);
    let count = painter.layout_no_wrap(count.to_string(), font, count_color);
    let size = vec2(label.size().x + count.size().x + 30.0, 30.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), active, name)
    });
    let painter = ui.painter();
    if active {
        gradient_rect(painter, rect, 15.0, 0.75);
    } else {
        let hot = response.hovered() || response.has_focus();
        painter.rect_filled(rect, 15.0, if hot { BORDER } else { RAISED });
    }
    let y = |galley: &egui::Galley| rect.center().y - galley.size().y / 2.0;
    let count_x = rect.right() - 12.0 - count.size().x;
    painter.galley(pos2(rect.left() + 12.0, y(&label)), label, TEXT);
    painter.galley(pos2(count_x, y(&count)), count, DIM);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Kotak tiap kolom data di dalam `row`; ruang tombol ada di kanan.
fn cells(row: Rect) -> [Rect; Column::ALL.len()] {
    let gaps = CELL_GAP * Column::ALL.len() as f32;
    let fixed: f32 = Column::ALL.iter().map(|c| c.2).sum();
    let inner = row.shrink2(vec2(14.0, 0.0));
    let name = (inner.width() - fixed - gaps - ACTION_WIDTH).max(80.0);
    let mut x = inner.left();
    Column::ALL.map(|(column, _, width)| {
        let width = if column == Column::Name { name } else { width };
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

fn truncated(text: &str, size: f32, color: Color32, width: f32) -> egui::text::LayoutJob {
    let mut job =
        egui::text::LayoutJob::simple_singleline(text.into(), FontId::proportional(size), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    job
}

/// `true` bila tombol hentikan diklik. ID widget memakai kunci proses, bukan
/// nomor baris, jadi klik tidak pernah mengenai proses lain yang baru saja
/// menempati baris itu.
fn row(ui: &mut egui::Ui, rect: Rect, p: &ProcInfo, stopping: bool) -> bool {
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
    let [name, pid, cpu, mem, gpu, port, age, label] = cells(rect);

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
    number(age, human_age(p.age_secs), faint);
    paint_labels(ui, label, &p.flags);

    let details = rect.with_max_x(label.right());
    ui.interact(details, id.with("details"), Sense::hover())
        .on_hover_ui(|ui| details_tooltip(ui, p));

    let action = Rect::from_center_size(
        pos2(rect.right() - 14.0 - ACTION_WIDTH / 2.0, rect.center().y),
        vec2(ACTION_WIDTH, 28.0),
    );
    if stopping {
        ui.painter().text(
            action.center(),
            Align2::CENTER_CENTER,
            "Menghentikan…",
            FontId::proportional(13.0),
            DIM,
        );
        false
    } else {
        !p.flags.protected && stop_button(ui, action, id.with("stop"), &p.name)
    }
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
        let pill = Rect::from_min_size(pos2(x, cell.center().y - 10.0), vec2(width, 20.0));
        painter.rect_filled(pill, 10.0, color.gamma_multiply(0.15));
        let at = pill.center() - galley.size() / 2.0;
        painter.galley(at, galley, *color);
        x += width + 5.0;
    }
}

fn details_tooltip(ui: &mut egui::Ui, p: &ProcInfo) {
    ui.set_max_width(520.0);
    ui.strong(format!("{} (PID {})", p.name, p.pid));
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
        "Hentikan Paksa",
        FontId::proportional(13.0),
        text,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        node.flags.orphan = true;
        node.ports = vec![8765];
        let mut bash = proc(20, "Bash", 9);
        bash.flags.orphan = true;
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
        assert_eq!(find(Filter::Orphan, ""), [20, 30]);
        assert_eq!(find(Filter::Orphan, " LOOP "), [20]);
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

    #[test]
    fn bulk_needs_a_filter_or_search() {
        assert!(!view(Filter::All, "  ", Column::Mem, true).allows_bulk());
        assert!(view(Filter::All, "node", Column::Mem, true).allows_bulk());
        assert!(view(Filter::Orphan, "", Column::Mem, true).allows_bulk());
    }

    #[test]
    fn bulk_skips_protected_and_already_stopping() {
        let mut monitor = Monitor::new(&egui::Context::default());
        let mut procs = sample();
        procs[0].flags.protected = true;
        monitor.stopping.insert((20, 1000));
        let rows: Vec<_> = procs.iter().collect();
        let left: Vec<_> = monitor.stoppable(&rows).iter().map(|p| p.pid).collect();
        assert_eq!(left, [10]);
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
