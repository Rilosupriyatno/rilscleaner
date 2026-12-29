//! Kirim file terpilih ke perangkat lain lewat Tailscale: dialog pemilih
//! perangkat dan daftar pengiriman yang berjalan.

use super::flow::Task;
use super::{AMBER, DIM, PANEL, RADIUS, RED, TEAL, TEXT, checkbox, modal};
use crate::tailscale::{Peer, peers, send_file, tailscale_bin};
use crate::util::human_size;
use eframe::egui::{self, Color32, vec2};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// Ukuran dan waktu ubah file, untuk mengenali perubahan.
pub(super) type Stamp = (u64, Option<SystemTime>);

pub(super) fn stamp(path: &Path) -> Option<Stamp> {
    let meta = path.symlink_metadata().ok().filter(|m| m.is_file())?;
    Some((meta.len(), meta.modified().ok()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Queued,
    Sending,
    /// Beserta keadaan file tepat sebelum dikirim.
    Sent(Option<Stamp>),
    Failed(String),
    Cancelled,
}

impl State {
    fn is_final(&self) -> bool {
        !matches!(self, State::Queued | State::Sending)
    }

    fn text(&self) -> (String, Color32) {
        match self {
            State::Queued => ("Menunggu".into(), DIM),
            State::Sending => ("Mengirim…".into(), TEXT),
            State::Sent(_) => ("Terkirim".into(), TEAL),
            State::Failed(why) => (format!("Gagal: {why}"), RED),
            State::Cancelled => ("Dibatalkan".into(), DIM),
        }
    }
}

struct Transfer {
    path: PathBuf,
    size: u64,
    state: State,
    cancel: Arc<AtomicBool>,
}

struct Batch {
    peer: String,
    transfers: Vec<Transfer>,
    delete_after: bool,
    task: Task<(usize, State)>,
}

struct Dialog {
    files: Vec<(PathBuf, u64)>,
    peers: Option<Result<Vec<Peer>, String>>,
    task: Task<Result<Vec<Peer>, String>>,
    chosen: Option<usize>,
    delete_after: bool,
}

pub(super) struct Taildrop {
    ctx: egui::Context,
    available: bool,
    dialog: Option<Dialog>,
    batch: Option<Batch>,
}

/// Alasan `peer` tidak bisa dipilih. Tanpa nama DNS tujuannya tidak pasti,
/// karena HostName bisa sama dengan perangkat lain.
fn unavailable(peer: &Peer) -> Option<&'static str> {
    if peer.dns_name.is_empty() {
        Some("tidak punya nama DNS")
    } else if !peer.online {
        Some("offline")
    } else {
        None
    }
}

/// Kirim satu per satu. Tiap file selalu mendapat keadaan akhir.
fn run_batch(
    jobs: &[(PathBuf, Arc<AtomicBool>)],
    send: impl Fn(&Path, &AtomicBool) -> anyhow::Result<()>,
    report: impl Fn(usize, State),
) {
    for (i, (path, cancel)) in jobs.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report(i, State::Cancelled);
            continue;
        }
        report(i, State::Sending);
        let before = stamp(path);
        let state = match send(path, cancel) {
            Ok(()) => State::Sent(before),
            Err(_) if cancel.load(Ordering::Relaxed) => State::Cancelled,
            Err(e) => State::Failed(format!("{e:#}")),
        };
        report(i, state);
    }
}

impl Batch {
    /// File yang boleh ditawarkan untuk dihapus: hanya yang pasti terkirim.
    fn deletable(&self) -> Vec<(PathBuf, Stamp)> {
        if !self.delete_after {
            return Vec::new();
        }
        self.transfers
            .iter()
            .filter_map(|t| match t.state {
                State::Sent(Some(stamp)) => Some((t.path.clone(), stamp)),
                _ => None,
            })
            .collect()
    }
}

impl Taildrop {
    pub fn new(ctx: &egui::Context) -> Self {
        Taildrop {
            ctx: ctx.clone(),
            available: tailscale_bin().is_some(),
            dialog: None,
            batch: None,
        }
    }

    pub fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    fn is_sending(&self) -> bool {
        self.batch.as_ref().is_some_and(|b| !b.task.is_finished())
    }

    /// Tombol "Kirim ke perangkat…" untuk `count` file.
    pub fn button(&self, ui: &mut egui::Ui, count: usize) -> bool {
        let enabled = self.available && count > 0 && !self.is_sending();
        let why = if !self.available {
            "Tailscale tidak ditemukan"
        } else if self.is_sending() {
            "Tunggu pengiriman sebelumnya selesai"
        } else {
            "Pilih file dulu"
        };
        ui.add_enabled(enabled, egui::Button::new("Kirim ke perangkat…"))
            .on_disabled_hover_text(why)
            .clicked()
    }

    pub fn open(&mut self, files: Vec<(PathBuf, u64)>) {
        let task = Task::spawn(&self.ctx, |feed| {
            feed.send(peers().map_err(|e| format!("{e:#}")));
        });
        self.dialog = Some(Dialog {
            files,
            peers: None,
            task,
            chosen: None,
            delete_after: false,
        });
    }

    /// File terkirim yang diminta user untuk dihapus, sekali saat semuanya
    /// selesai.
    pub fn poll(&mut self) -> Vec<(PathBuf, Stamp)> {
        if let Some(dialog) = &mut self.dialog {
            if let Some(result) = dialog.task.poll().pop() {
                dialog.peers = Some(result);
            } else if dialog.task.is_finished() && dialog.peers.is_none() {
                dialog.peers = Some(Err("Daftar perangkat tidak bisa dibaca".into()));
            }
        }
        let Some(batch) = self.batch.as_mut().filter(|b| !b.task.is_finished()) else {
            return Vec::new();
        };
        for (i, state) in batch.task.poll() {
            batch.transfers[i].state = state;
        }
        if !batch.task.is_finished() {
            return Vec::new();
        }
        for transfer in &mut batch.transfers {
            if !transfer.state.is_final() {
                transfer.state = State::Failed("kesalahan internal".into());
            }
        }
        batch.deletable()
    }

    fn start(&mut self, dialog: Dialog, peer: Peer) {
        let transfers: Vec<Transfer> = dialog
            .files
            .into_iter()
            .map(|(path, size)| Transfer {
                path,
                size,
                state: State::Queued,
                cancel: Arc::default(),
            })
            .collect();
        let jobs: Vec<_> = transfers
            .iter()
            .map(|t| (t.path.clone(), t.cancel.clone()))
            .collect();
        let name = peer.name.clone();
        let task = Task::spawn(&self.ctx, move |feed| {
            run_batch(
                &jobs,
                |path, cancel| send_file(path, &peer, cancel),
                |i, state| {
                    feed.send((i, state));
                },
            );
        });
        self.batch = Some(Batch {
            peer: name,
            transfers,
            delete_after: dialog.delete_after,
            task,
        });
    }

    pub fn show_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        match modal(ctx, "taildrop", 460.0, |ui| dialog.contents(ui)) {
            Some(Choice::Send(peer)) => self.start(dialog, peer),
            Some(Choice::Cancel) => {}
            None if escape => {}
            None => self.dialog = Some(dialog),
        }
    }

    /// Daftar pengiriman; tidak menggambar apa pun bila belum ada.
    pub fn show_transfers(&mut self, ui: &mut egui::Ui) {
        let Some(batch) = &self.batch else {
            return;
        };
        let finished = batch.task.is_finished();
        let mut close = false;
        egui::Frame::none()
            .fill(PANEL)
            .rounding(RADIUS)
            .inner_margin(10.0)
            .show(ui, |ui| {
                let sent = |t: &&Transfer| matches!(t.state, State::Sent(_));
                let count = batch.transfers.iter().filter(sent).count();
                ui.horizontal(|ui| {
                    if !finished {
                        ui.spinner();
                    }
                    ui.label(format!(
                        "Kirim ke {}: {count} dari {} terkirim",
                        batch.peer,
                        batch.transfers.len()
                    ));
                    if finished {
                        close = ui.button("Tutup").clicked();
                    } else if ui.button("Batalkan semua").clicked() {
                        batch.cancel_all();
                    }
                });
                egui::ScrollArea::vertical()
                    .id_salt("transfers")
                    .max_height(96.0)
                    .auto_shrink([false, true])
                    .show_rows(ui, 26.0, batch.transfers.len(), |ui, range| {
                        for t in &batch.transfers[range] {
                            t.show(ui);
                        }
                    });
            });
        ui.add_space(6.0);
        if close {
            self.batch = None;
        }
    }

    /// Batalkan pengiriman dan tunggu `tailscale` benar-benar berhenti.
    pub fn shutdown(&mut self) {
        if let Some(batch) = &mut self.batch {
            batch.cancel_all();
            batch.task.join();
        }
    }
}

impl Batch {
    fn cancel_all(&self) {
        for transfer in &self.transfers {
            transfer.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Transfer {
    fn show(&self, ui: &mut egui::Ui) {
        let size = vec2(ui.available_width(), 26.0);
        let layout = egui::Layout::right_to_left(egui::Align::Center);
        ui.allocate_ui_with_layout(size, layout, |ui| {
            if !self.state.is_final() {
                let cancelling = self.cancel.load(Ordering::Relaxed);
                let button = egui::Button::new("Batal").small();
                if ui.add_enabled(!cancelling, button).clicked() {
                    self.cancel.store(true, Ordering::Relaxed);
                }
            }
            let (text, color) = self.state.text();
            let short: String = text.chars().take(60).collect();
            ui.colored_label(color, short).on_hover_text(text);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let name = self.path.file_name().unwrap_or_default().to_string_lossy();
                let label = format!("{name}  ·  {}", human_size(self.size));
                ui.add(egui::Label::new(label).truncate());
            });
        });
    }
}

enum Choice {
    Send(Peer),
    Cancel,
}

impl Dialog {
    fn contents(&mut self, ui: &mut egui::Ui) -> Option<Choice> {
        let total = self.files.iter().map(|(_, size)| size).sum();
        ui.label(
            egui::RichText::new(format!("Kirim {} file ke perangkat", self.files.len()))
                .size(19.0)
                .strong(),
        );
        let note = format!("Total {}, lewat Tailscale (Taildrop).", human_size(total));
        ui.label(egui::RichText::new(note).color(DIM));
        ui.add_space(8.0);
        match &self.peers {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Membaca daftar perangkat…");
                });
            }
            Some(Err(why)) => {
                ui.colored_label(RED, why);
            }
            Some(Ok(peers)) if peers.is_empty() => {
                ui.colored_label(AMBER, "Tidak ada perangkat lain di tailnet ini.");
            }
            Some(Ok(peers)) => {
                egui::ScrollArea::vertical()
                    .max_height(240.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for (i, peer) in peers.iter().enumerate() {
                            let why = unavailable(peer);
                            let mut text = format!("{}  ·  {}", peer.name, peer.os);
                            if let Some(why) = why {
                                text += &format!("  ·  {why}");
                            }
                            let radio = egui::RadioButton::new(self.chosen == Some(i), text);
                            let response = ui.add_enabled(why.is_none(), radio);
                            if response.on_hover_text(&peer.dns_name).clicked() {
                                self.chosen = Some(i);
                            }
                        }
                    });
            }
        }
        ui.add_space(6.0);
        checkbox(
            ui,
            &mut self.delete_after,
            "Hapus setelah terkirim (ditanyakan lagi sebelum menghapus)",
        );
        ui.add_space(12.0);
        let peer = match (&self.peers, self.chosen) {
            (Some(Ok(peers)), Some(i)) => peers.get(i).filter(|p| unavailable(p).is_none()),
            _ => None,
        };
        let buttons = vec2(ui.available_width(), 34.0);
        let layout = egui::Layout::right_to_left(egui::Align::Center);
        ui.allocate_ui_with_layout(buttons, layout, |ui| {
            let send = egui::Button::new("Kirim").min_size(vec2(110.0, 34.0));
            if ui.add_enabled(peer.is_some(), send).clicked() {
                return peer.cloned().map(Choice::Send);
            }
            let cancel = egui::Button::new("Batal").min_size(vec2(90.0, 34.0));
            ui.add(cancel).clicked().then_some(Choice::Cancel)
        })
        .inner
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn peer(dns_name: &str, online: bool) -> Peer {
        Peer {
            name: "pc".into(),
            dns_name: dns_name.into(),
            os: "windows".into(),
            online,
        }
    }

    #[test]
    fn only_online_peers_with_a_dns_name_can_be_chosen() {
        assert_eq!(unavailable(&peer("pc.ts.net", true)), None);
        assert_eq!(unavailable(&peer("pc.ts.net", false)), Some("offline"));
        assert!(unavailable(&peer("", true)).is_some());
    }

    fn batch(paths: &[PathBuf], delete_after: bool) -> Batch {
        Batch {
            peer: "pc".into(),
            transfers: paths
                .iter()
                .map(|path| Transfer {
                    path: path.clone(),
                    size: 1,
                    state: State::Queued,
                    cancel: Arc::default(),
                })
                .collect(),
            delete_after,
            task: Task::spawn(&egui::Context::default(), |_| {}),
        }
    }

    #[test]
    fn only_files_really_sent_are_offered_for_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["ok", "gagal", "batal", "antre"].map(|name| dir.path().join(name));
        paths.iter().for_each(|p| std::fs::write(p, "isi").unwrap());
        let mut batch = batch(&paths, true);
        batch.transfers[3].cancel.store(true, Ordering::Relaxed);
        let jobs: Vec<_> = batch
            .transfers
            .iter()
            .map(|t| (t.path.clone(), t.cancel.clone()))
            .collect();
        let states = RefCell::new(Vec::new());
        run_batch(
            &jobs,
            |path, cancel| {
                if path.ends_with("batal") {
                    cancel.store(true, Ordering::Relaxed);
                }
                anyhow::ensure!(path.ends_with("ok"), "putus");
                Ok(())
            },
            |i, state| states.borrow_mut().push((i, state)),
        );
        for (i, state) in states.into_inner() {
            batch.transfers[i].state = state;
        }
        assert!(batch.transfers.iter().all(|t| t.state.is_final()));
        assert_eq!(batch.transfers[1].state, State::Failed("putus".into()));
        assert_eq!(batch.transfers[2].state, State::Cancelled);
        assert_eq!(batch.transfers[3].state, State::Cancelled);
        let sent = batch.deletable();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0], (paths[0].clone(), stamp(&paths[0]).unwrap()));
        batch.delete_after = false;
        assert!(batch.deletable().is_empty());
    }

    #[test]
    fn shutdown_cancels_and_waits_for_the_running_send() {
        let ctx = egui::Context::default();
        let mut taildrop = Taildrop::new(&ctx);
        let mut batch = batch(&["/x".into()], true);
        let cancel = batch.transfers[0].cancel.clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let done = stopped.clone();
        batch.task = Task::spawn(&ctx, move |_| {
            while !cancel.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            done.store(true, Ordering::Relaxed);
        });
        taildrop.batch = Some(batch);
        taildrop.shutdown();
        assert!(stopped.load(Ordering::Relaxed));
    }
}
