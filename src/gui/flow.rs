//! Alur aksi paksa yang dipakai bersama: siapkan di thread latar → dialog
//! konfirmasi → periksa ulang, hentikan proses, dan hapus di thread latar.

use super::monitor::{RepaintOnDrop, Target, key, kill_all, result_toasts};
use super::{Confirm, Details, Toast, ToastKind, level_summary, verdict_lines};
use crate::activity;
use crate::privacy::{MACOS_PROTECTED, delete_warning, full_disk_access};
use crate::procs::{KillOutcome, ProcInfo, Sampler, kill_process};
use crate::remove::{
    PERMISSION_DENIED, RemoveMode, RemoveReport, elevated_reason, path_size, remove_paths,
    remove_paths_elevated,
};
use crate::util::{TRASH, human_size};
use crate::verdict::Verdict;
use eframe::egui;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

const ADMIN_CONSENT: &str = "Hapus permanen sebagai admin";

/// Pengirim hasil dari thread latar; UI dibangunkan pada tiap kiriman dan saat
/// thread berakhir.
pub(super) struct Feed<M> {
    // Dibuang sebelum `wake`: UI harus sudah melihat kanal terputus.
    tx: Sender<M>,
    wake: RepaintOnDrop,
}

impl<M> Feed<M> {
    /// `false` bila hasilnya sudah tidak ditunggu siapa pun.
    pub fn send(&self, message: M) -> bool {
        let sent = self.tx.send(message).is_ok();
        self.wake.0.request_repaint();
        sent
    }
}

/// Pekerjaan di thread latar. Membuang `Task` membuat kirimannya gagal,
/// sehingga pekerjaan yang memeriksa `Feed::send` ikut berhenti.
pub(super) struct Task<M> {
    rx: Receiver<M>,
    thread: Option<JoinHandle<()>>,
    finished: bool,
}

impl<M: Send + 'static> Task<M> {
    pub fn spawn(ctx: &egui::Context, job: impl FnOnce(&Feed<M>) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let feed = Feed {
            tx,
            wake: RepaintOnDrop(ctx.clone()),
        };
        Task {
            rx,
            thread: Some(std::thread::spawn(move || job(&feed))),
            finished: false,
        }
    }

    pub fn poll(&mut self) -> Vec<M> {
        let mut messages = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(message) => messages.push(message),
                Err(TryRecvError::Empty) => return messages,
                Err(TryRecvError::Disconnected) => {
                    self.finished = true;
                    return messages;
                }
            }
        }
    }

    /// Thread-nya sudah berakhir dan semua hasilnya sudah diambil.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn join(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Lanjutan setelah user setuju: isi pilihan "Hapus permanen" dan tanda untuk
/// berhenti menunggu. Dijalankan di thread latar.
type Next = Box<dyn FnOnce(bool, &AtomicBool) -> Step + Send>;

/// Dialog yang disiapkan thread latar.
pub(super) struct Ask {
    pub title: String,
    pub note: String,
    /// Peringatan Full Disk Access, ditampilkan dengan tombol ke pengaturannya.
    pub warning: Option<String>,
    pub lines: Vec<String>,
    /// Nilai awal pilihan "Hapus permanen"; `None` bila tidak ditawarkan.
    pub permanent: Option<bool>,
    /// Pernyataan yang wajib dicentang sebelum tombol setuju aktif.
    pub consent: Option<&'static str>,
    pub ok_label: String,
    pub busy: Busy,
    pub next: Next,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Busy {
    pub text: &'static str,
    /// User boleh berhenti menunggu.
    pub skippable: bool,
}

impl Busy {
    pub const fn new(text: &'static str) -> Self {
        Busy {
            text,
            skippable: false,
        }
    }
}

pub(super) enum Step {
    Ask(Ask),
    /// Selesai tanpa menghapus apa pun.
    End(ToastKind, String),
    /// Pilihannya tidak boleh dihapus, dengan alasan.
    Blocked(String),
    Done(Outcome),
}

pub(super) enum Event {
    Toast(Toast),
    Blocked(String),
    Done(Box<Outcome>),
}

/// Satu aksi pada satu waktu untuk satu tab.
pub(super) struct Flow {
    ctx: egui::Context,
    task: Option<(Busy, Task<Step>)>,
    /// Dialog yang menunggu ditampilkan.
    asks: VecDeque<Ask>,
    approved_tx: Sender<(Next, Busy, bool)>,
    approved: Receiver<(Next, Busy, bool)>,
    skip: Arc<AtomicBool>,
}

impl Flow {
    pub fn new(ctx: &egui::Context) -> Self {
        let (approved_tx, approved) = channel();
        Flow {
            ctx: ctx.clone(),
            task: None,
            asks: VecDeque::new(),
            approved_tx,
            approved,
            skip: Arc::default(),
        }
    }

    pub fn start(&mut self, busy: Busy, job: impl FnOnce(&AtomicBool) -> Step + Send + 'static) {
        self.skip = Arc::default();
        let skip = self.skip.clone();
        let task = Task::spawn(&self.ctx, move |feed| {
            feed.send(job(&skip));
        });
        self.task = Some((busy, task));
    }

    pub fn is_busy(&self) -> bool {
        self.task.is_some() || !self.asks.is_empty()
    }

    pub fn poll(&mut self) -> Option<Event> {
        // Persetujuan menunggu giliran agar hasil aksi yang berjalan tidak hilang.
        if self.task.is_none()
            && let Ok((next, busy, permanent)) = self.approved.try_recv()
        {
            self.start(busy, move |skip| next(permanent, skip));
        }
        let (_, task) = self.task.as_mut()?;
        let step = task.poll().pop();
        if step.is_none() && !task.is_finished() {
            return None;
        }
        self.task = None;
        Some(match step {
            Some(Step::Ask(ask)) => {
                self.asks.push_back(ask);
                return None;
            }
            Some(Step::End(kind, text)) => Event::Toast(Toast::new(kind, text)),
            Some(Step::Blocked(why)) => Event::Blocked(why),
            Some(Step::Done(mut outcome)) => {
                self.asks.extend(outcome.retry.take());
                Event::Done(Box::new(outcome))
            }
            None => Event::Toast(Toast::new(
                ToastKind::Error,
                "Aksi terhenti karena kesalahan internal. Pindai ulang sebelum mencoba lagi.",
            )),
        })
    }

    /// Dialog yang siap ditampilkan; hanya diberikan sekali.
    pub fn confirm(&mut self) -> Option<Confirm> {
        if self.task.is_some() {
            return None;
        }
        let ask = self.asks.pop_front()?;
        let (tx, ctx) = (self.approved_tx.clone(), self.ctx.clone());
        let (next, busy) = (ask.next, ask.busy);
        Some(Confirm {
            title: ask.title,
            note: ask.note,
            warning: ask.warning,
            lines: ask.lines,
            permanent: ask.permanent,
            consent: ask.consent,
            ok_label: ask.ok_label,
            on_ok: Box::new(move |permanent| {
                let _ = tx.send((next, busy, permanent));
                ctx.request_repaint();
            }),
        })
    }

    /// Spinner dan keterangan selama aksi berjalan.
    pub fn status(&self, ui: &mut egui::Ui) {
        let Some((busy, _)) = &self.task else {
            return;
        };
        ui.spinner();
        ui.label(busy.text);
        if busy.skippable && ui.button("Berhenti menunggu").clicked() {
            self.skip.store(true, Ordering::Relaxed);
        }
    }
}

/// Proses yang dihentikan sebelum menghapus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Kill {
    pub target: Target,
    /// Hanya dihentikan bila salah satunya jadi dihapus; kosong berarti selalu.
    pub paths: Vec<PathBuf>,
}

/// Memeriksa ulang path tepat sebelum dihapus; memberi yang ditolak beserta
/// alasannya.
pub(super) type Guard = Arc<dyn Fn(&[PathBuf]) -> Vec<(PathBuf, String)> + Send + Sync>;

pub(super) struct Plan {
    /// Tiap kelompok diperiksa lalu langsung dihapus, sebelum kelompok berikutnya.
    pub batches: Vec<Vec<PathBuf>>,
    pub kills: Vec<Kill>,
    pub guard: Guard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    Trash,
    Permanent,
    Elevated,
}

impl Method {
    /// Nama aksi di log.
    fn action(self) -> &'static str {
        match self {
            Method::Trash => "trash",
            Method::Permanent => "permanent",
            Method::Elevated => "elevated",
        }
    }
}

pub(super) struct Outcome {
    method: Method,
    pub kills: Vec<(Target, KillOutcome)>,
    pub report: RemoveReport,
    /// Tawaran mencoba lagi dengan hak admin untuk yang gagal.
    retry: Option<Ask>,
}

impl Plan {
    pub fn delete(self, permanent: bool) -> Step {
        let (method, mode) = if permanent {
            (Method::Permanent, RemoveMode::Permanent)
        } else {
            (Method::Trash, RemoveMode::Trash)
        };
        let guard = self.guard.clone();
        let mut outcome = self.run(method, |paths| remove_paths(paths, mode), kill_process);
        outcome.retry = elevation_offer(&outcome.report, guard);
        Step::Done(outcome)
    }

    fn run(
        self,
        method: Method,
        remove: impl Fn(&[PathBuf]) -> RemoveReport,
        kill: impl Fn(u32, u64) -> KillOutcome + Sync,
    ) -> Outcome {
        let mut report = RemoveReport::default();
        let mut killed = Vec::new();
        let mut waiting = self.kills;
        for batch in self.batches {
            let rejected = (self.guard)(&batch);
            let blocked: HashSet<&PathBuf> = rejected.iter().map(|(path, _)| path).collect();
            let allowed: Vec<PathBuf> = batch
                .iter()
                .filter(|path| !blocked.contains(path))
                .cloned()
                .collect();
            let rejected = RemoveReport {
                refused: rejected,
                ..Default::default()
            };
            activity::record_removal(method.action(), &rejected);
            report.refused.extend(rejected.refused);
            if allowed.is_empty() {
                continue;
            }
            let (now, later) = waiting.into_iter().partition(|k: &Kill| {
                k.paths.is_empty() || k.paths.iter().any(|path| allowed.contains(path))
            });
            waiting = later;
            killed.extend(kill_all(now.into_iter().map(|k| k.target).collect(), &kill));
            let part = remove(&allowed);
            activity::record_removal(method.action(), &part);
            report.removed.extend(part.removed);
            report.refused.extend(part.refused);
            report.failed.extend(part.failed);
            report.freed_bytes += part.freed_bytes;
        }
        Outcome {
            method,
            kills: killed,
            report,
            retry: None,
        }
    }
}

impl Outcome {
    /// Path yang sudah tidak ada: baru dihapus atau memang sudah hilang.
    pub fn gone(&self) -> HashSet<PathBuf> {
        let missing = |path: &&PathBuf| is_missing(path);
        let left = self.report.failed.iter().chain(&self.report.refused);
        self.report
            .removed
            .iter()
            .chain(left.map(|(path, _)| path).filter(missing))
            .cloned()
            .collect()
    }

    pub fn toasts(&self) -> Vec<Toast> {
        let mut toasts = result_toasts(&self.kills);
        toasts.extend(summary_toast(self.method, &self.report, is_missing));
        toasts
    }
}

/// Satu ringkasan: yang terhapus, yang gagal, dan yang memang sudah tidak ada
/// dihitung terpisah, masing-masing di barisnya sendiri. Alasan per item ada di
/// rinciannya.
fn summary_toast(
    method: Method,
    report: &RemoveReport,
    missing: impl Fn(&Path) -> bool,
) -> Option<Toast> {
    let (gone, failed): (Vec<_>, Vec<_>) = report
        .failed
        .iter()
        .chain(&report.refused)
        .partition(|(path, _)| missing(path));
    let mut text = Vec::new();
    if !report.removed.is_empty() {
        let (count, size) = (report.removed.len(), human_size(report.freed_bytes));
        text.push(match method {
            Method::Trash => format!(
                "Terhapus {count} ({size}), dipindahkan ke {TRASH}. Ruangnya kembali setelah \
                 {TRASH} dikosongkan."
            ),
            _ => format!("Terhapus {count} ({size})"),
        });
    }
    if !failed.is_empty() {
        text.push(format!("Gagal {}", failed.len()));
    }
    if !gone.is_empty() {
        text.push(format!("Sudah tidak ada {}", gone.len()));
    }
    let kind = match (failed.is_empty(), report.removed.is_empty()) {
        (false, _) => ToastKind::Error,
        (true, false) => ToastKind::Success,
        (true, true) => ToastKind::Info,
    };
    let mut lines = Vec::new();
    for (path, why) in &failed {
        let name = path.file_name().unwrap_or(path.as_os_str());
        lines.push(format!("Gagal: {}  ·  {why}", name.to_string_lossy()));
        lines.push(format!("      {}", path.display()));
    }
    lines.extend(
        gone.iter()
            .map(|(path, _)| format!("Sudah tidak ada: {}", path.display())),
    );
    let details = (!lines.is_empty()).then(|| Details {
        title: format!("{} gagal, {} sudah tidak ada", failed.len(), gone.len()),
        lines,
        blocked: failed.iter().any(|(_, why)| why == MACOS_PROTECTED),
    });
    (!text.is_empty()).then(|| Toast {
        details,
        ..Toast::new(kind, text.join("\n"))
    })
}

pub(super) fn is_missing(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Hanya untuk yang masih ada dan gagal karena hak akses. Menghitung ukuran,
/// jadi panggil dari thread latar.
fn elevation_offer(report: &RemoveReport, guard: Guard) -> Option<Ask> {
    let left: Vec<&(PathBuf, String)> = report
        .failed
        .iter()
        .filter(|(path, why)| why == PERMISSION_DENIED && !is_missing(path))
        .collect();
    if left.is_empty() {
        return None;
    }
    let total = left.iter().map(|(path, _)| path_size(path)).sum();
    let plan = Plan {
        batches: vec![left.iter().map(|(path, _)| path.clone()).collect()],
        kills: Vec::new(),
        guard,
    };
    Some(Ask {
        title: format!("{} item gagal dihapus", left.len()),
        note: format!(
            "Total {}. Coba dengan izin admin? Item ini akan dihapus PERMANEN, tidak lewat {TRASH}. \
             Sistem akan meminta kata sandi atau persetujuan.",
            human_size(total)
        ),
        warning: None,
        lines: left
            .iter()
            .map(|(path, why)| {
                let name = path.file_name().unwrap_or(path.as_os_str());
                format!(
                    "{}  ·  {why}  ·  {}",
                    name.to_string_lossy(),
                    path.display()
                )
            })
            .collect(),
        permanent: None,
        consent: Some(ADMIN_CONSENT),
        ok_label: "Coba dengan izin admin".into(),
        busy: Busy::new("Menghapus dengan izin admin…"),
        next: Box::new(move |_, _| {
            Step::Done(plan.run(Method::Elevated, remove_elevated, kill_process))
        }),
    })
}

fn remove_elevated(paths: &[PathBuf]) -> RemoveReport {
    let sizes: Vec<u64> = paths.iter().map(|p| path_size(p)).collect();
    let error = remove_paths_elevated(paths).err();
    let error = error.map(|e| format!("{e:#}"));
    let mut report = RemoveReport::default();
    for (path, size) in paths.iter().zip(sizes) {
        if is_missing(path) {
            report.freed_bytes += size;
            report.removed.push(path.clone());
        } else {
            let reason = match &error {
                Some(error) => elevated_reason(path, error),
                None => "masih ada setelah dihapus".into(),
            };
            report.failed.push((path.clone(), reason));
        }
    }
    report
}

/// Satu path yang akan dihapus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Doomed {
    pub path: PathBuf,
    pub size: u64,
    pub verdict: Verdict,
}

/// Yang akan dihapus dan proses yang akan dihentikan, untuk [`ask_delete`].
pub(super) struct Deletion {
    pub title: String,
    /// Peringatan khusus, setelah ringkasan jumlah dan ukuran.
    pub note: String,
    pub batches: Vec<Vec<Doomed>>,
    pub kills: Vec<Kill>,
    /// Pemakai yang tidak akan dihentikan.
    pub untouched: Vec<String>,
    pub permanent: bool,
    pub guard: Guard,
}

pub(super) fn ask_delete(d: Deletion) -> Ask {
    let items: Vec<&Doomed> = d.batches.iter().flatten().collect();
    let total = items.iter().map(|item| item.size).sum();
    let mut note = format!(
        "{} item, total {}: {}.",
        items.len(),
        human_size(total),
        level_summary(items.iter().map(|item| item.verdict.level))
    );
    if !d.kills.is_empty() {
        note += &format!(
            " {} proses akan dihentikan; pekerjaan yang belum disimpan bisa hilang.",
            d.kills.len()
        );
    }
    if !d.note.is_empty() {
        note += "\n";
        note += &d.note;
    }
    let paths = items.iter().map(|item| item.path.as_path());
    let warning = delete_warning(paths, full_disk_access());
    let mut lines: Vec<String> = d
        .kills
        .iter()
        .map(|k| format!("Hentikan: {} (PID {})", k.target.name, k.target.key.0))
        .collect();
    lines.extend(d.untouched);
    let described: Vec<(&Verdict, String)> = items
        .iter()
        .map(
            |Doomed {
                 path,
                 size,
                 verdict,
             }| {
                // Nama di depan: ujung baris yang panjang terpotong.
                let name = path.file_name().unwrap_or(path.as_os_str());
                let (name, size) = (name.to_string_lossy(), human_size(*size));
                (verdict, format!("{name}  ·  {size}  ·  {}", path.display()))
            },
        )
        .collect();
    lines.extend(verdict_lines(&described));
    let ok_label = if d.kills.is_empty() {
        "Hapus"
    } else {
        "Hapus Paksa"
    };
    let plan = Plan {
        batches: d
            .batches
            .into_iter()
            .map(|batch| batch.into_iter().map(|item| item.path).collect())
            .collect(),
        kills: d.kills,
        guard: d.guard,
    };
    Ask {
        title: d.title,
        note,
        warning,
        lines,
        permanent: Some(d.permanent),
        consent: None,
        ok_label: ok_label.into(),
        busy: Busy::new("Menghapus…"),
        next: Box::new(move |permanent, _| plan.delete(permanent)),
    }
}

/// Daftar proses saat ini, dibaca langsung; lambat, jadi hanya di thread latar.
pub(super) fn processes() -> Vec<ProcInfo> {
    Sampler::new().sample().procs
}

pub(super) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Pemakai file dari `files::openers` yang diperiksa pada `asked_at`, dibagi
/// menjadi yang bisa dihentikan dan keterangan untuk yang dibiarkan.
pub(super) fn kills_for(
    openers: &HashMap<PathBuf, Vec<(u32, String)>>,
    procs: &[ProcInfo],
    asked_at: u64,
) -> (Vec<Kill>, Vec<String>) {
    let mut by_pid: BTreeMap<u32, (&str, Vec<PathBuf>)> = BTreeMap::new();
    for (path, users) in openers {
        for (pid, name) in users {
            let (_, paths) = by_pid.entry(*pid).or_insert((name, Vec::new()));
            paths.push(path.clone());
        }
    }
    let (mut kills, mut untouched) = (Vec::new(), Vec::new());
    for (pid, (name, mut paths)) in by_pid {
        // Proses yang mulai setelah pemeriksaan hanya memakai ulang PID-nya.
        let found = procs
            .iter()
            .find(|p| p.pid == pid && p.start_time <= asked_at);
        match found {
            Some(p) if !p.flags.protected => {
                paths.sort();
                kills.push(Kill {
                    target: Target {
                        key: key(p),
                        name: p.name.clone(),
                    },
                    paths,
                });
            }
            Some(_) => untouched.push(format!("Tetap berjalan (dilindungi): {name} (PID {pid})")),
            None => untouched.push(format!("Tidak bisa dihentikan: {name} (PID {pid})")),
        }
    }
    (kills, untouched)
}

/// Alat bantu tes ujung ke ujung dengan proses, Finder, dan Trash sungguhan.
#[cfg(all(test, target_os = "macos"))]
pub(super) mod e2e {
    use super::*;
    use std::process::{Command, ExitStatus};
    use std::time::{Duration, Instant};

    /// Jalankan proses dan langsung tuai saat berakhir.
    pub fn watch(command: &mut Command) -> JoinHandle<ExitStatus> {
        let quiet = command.stdout(std::process::Stdio::null());
        let mut child = quiet.spawn().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            child.try_wait().unwrap().is_none(),
            "proses uji tidak jalan"
        );
        std::thread::spawn(move || child.wait().unwrap())
    }

    /// Setujui dialog berikutnya; memberi isi daftarnya dan hasil aksinya.
    pub fn approve(flow: &mut Flow, permanent: bool) -> (Vec<String>, Box<Outcome>) {
        let start = Instant::now();
        let mut lines = None;
        while start.elapsed() < Duration::from_secs(120) {
            match flow.poll() {
                Some(Event::Done(outcome)) => return (lines.unwrap(), outcome),
                Some(Event::Toast(toast)) => panic!("{}", toast.text),
                Some(Event::Blocked(why)) => panic!("{why}"),
                None => {}
            }
            if let Some(confirm) = flow.confirm() {
                assert_eq!(confirm.permanent, Some(permanent));
                lines = Some(confirm.lines);
                (confirm.on_ok)(permanent);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("tidak selesai");
    }

    /// Hapus permanen item uji bernama sama dari Trash; `false` bila tidak ada.
    pub fn take_from_trash(original: &Path) -> bool {
        let name = original.file_name().unwrap();
        assert!(name.to_string_lossy().to_lowercase().contains("rilsdummy"));
        let path = dirs::home_dir().unwrap().join(".Trash").join(name);
        let removed = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        println!("di Trash: {} -> {removed:?}", path.display());
        removed.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    fn accept() -> Guard {
        Arc::new(|_| Vec::new())
    }

    fn kill(pid: u32, paths: &[&Path]) -> Kill {
        Kill {
            target: Target {
                key: (pid, 1),
                name: "tail".into(),
            },
            paths: paths.iter().map(|p| p.to_path_buf()).collect(),
        }
    }

    fn permanent(paths: &[PathBuf]) -> RemoveReport {
        remove_paths(paths, RemoveMode::Permanent)
    }

    #[test]
    fn guard_keeps_files_and_their_processes_alive() {
        let dir = tempfile::tempdir().unwrap();
        let [keep, gone] = ["simpan", "hapus"].map(|name| dir.path().join(name));
        std::fs::write(&keep, "isi").unwrap();
        std::fs::write(&gone, "isi").unwrap();
        let refused = keep.clone();
        let plan = Plan {
            batches: vec![vec![keep.clone()], vec![gone.clone()]],
            kills: vec![kill(1, &[&keep]), kill(2, &[&gone]), kill(3, &[])],
            guard: Arc::new(move |paths| {
                let hit = paths.iter().filter(|p| **p == refused);
                hit.map(|p| (p.clone(), "berubah".into())).collect()
            }),
        };
        let stopped = Mutex::new(Vec::new());
        let outcome = plan.run(Method::Permanent, permanent, |pid, _| {
            // Pemakai dihentikan sebelum file-nya dihapus.
            assert!(dir.path().join("hapus").exists());
            stopped.lock().unwrap().push(pid);
            KillOutcome::Stopped
        });
        let mut stopped = stopped.into_inner().unwrap();
        stopped.sort();
        assert_eq!(stopped, [2, 3]);
        assert!(keep.exists() && !gone.exists());
        assert_eq!(outcome.report.refused, [(keep, "berubah".to_string())]);
        assert_eq!(outcome.gone(), HashSet::from([gone]));
        let texts: Vec<_> = outcome.toasts().into_iter().map(|t| t.text).collect();
        assert_eq!(texts[1], "Terhapus 1 (3 B)\nGagal 1");
    }

    #[test]
    fn summary_separates_removed_failed_and_missing() {
        let mut report = RemoveReport {
            removed: vec!["/x/App.app".into()],
            freed_bytes: 2048,
            ..Default::default()
        };
        let summary = |report: &RemoveReport| {
            let missing = |p: &Path| p.starts_with("/hilang");
            summary_toast(Method::Permanent, report, missing).unwrap()
        };
        let toast = summary(&report);
        assert_eq!(toast.text, "Terhapus 1 (2.0 KB)");
        assert!(toast.kind == ToastKind::Success && toast.details.is_none());

        let push = |list: &mut Vec<_>, path: &str, why: &str| {
            list.push((PathBuf::from(path), why.to_string()));
        };
        push(&mut report.failed, "/hilang/a", "tidak ditemukan");
        push(&mut report.failed, "/x/data", MACOS_PROTECTED);
        push(&mut report.refused, "/x/sistem", "folder sistem");
        let toast = summary(&report);
        assert_eq!(
            toast.text,
            "Terhapus 1 (2.0 KB)\nGagal 2\nSudah tidak ada 1"
        );
        assert_eq!(toast.kind, ToastKind::Error);
        let details = toast.details.unwrap();
        assert!(details.blocked);
        assert_eq!(
            details.lines,
            [
                format!("Gagal: data  ·  {MACOS_PROTECTED}"),
                "      /x/data".into(),
                "Gagal: sistem  ·  folder sistem".into(),
                "      /x/sistem".into(),
                "Sudah tidak ada: /hilang/a".into(),
            ]
        );

        report.removed.clear();
        report.refused.clear();
        report.failed.truncate(1);
        let toast = summary(&report);
        assert_eq!(toast.text, "Sudah tidak ada 1");
        assert_eq!(toast.kind, ToastKind::Info);
        let trash = RemoveReport {
            removed: vec!["/x".into()],
            ..Default::default()
        };
        let toast = summary_toast(Method::Trash, &trash, |_| false).unwrap();
        assert!(toast.text.contains(TRASH));
        assert!(summary_toast(Method::Trash, &RemoveReport::default(), |_| true).is_none());
    }

    #[test]
    fn protected_by_macos_is_never_offered_to_admin() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        std::fs::write(&path, "x").unwrap();
        let report = RemoveReport {
            failed: vec![(path, MACOS_PROTECTED.into())],
            ..Default::default()
        };
        assert!(elevation_offer(&report, accept()).is_none());
    }

    #[test]
    fn refused_paths_that_vanished_count_as_gone() {
        let dir = tempfile::tempdir().unwrap();
        let [here, vanished] = ["ada", "hilang"].map(|name| dir.path().join(name));
        std::fs::write(&here, "x").unwrap();
        let plan = Plan {
            batches: vec![vec![here, vanished.clone()]],
            kills: Vec::new(),
            guard: Arc::new(|paths| {
                let reject = |p: &PathBuf| (p.clone(), "berubah".to_string());
                paths.iter().map(reject).collect()
            }),
        };
        let outcome = plan.run(Method::Permanent, permanent, |_, _| KillOutcome::Stopped);
        assert_eq!(outcome.gone(), HashSet::from([vanished]));
    }

    #[test]
    fn guard_runs_again_for_each_batch_after_earlier_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let files = ["a", "b"].map(|name| dir.path().join(name));
        files.iter().for_each(|f| std::fs::write(f, "x").unwrap());
        // Seperti duplikat: menolak bila salinan terakhir.
        let all = files.clone();
        let plan = Plan {
            batches: files.iter().map(|f| vec![f.clone()]).collect(),
            kills: Vec::new(),
            guard: Arc::new(move |paths| {
                let left = all.iter().filter(|f| f.exists()).count();
                let reject = |p: &PathBuf| (p.clone(), "terakhir".to_string());
                if left > 1 {
                    Vec::new()
                } else {
                    paths.iter().map(reject).collect()
                }
            }),
        };
        plan.run(Method::Permanent, permanent, |_, _| KillOutcome::Stopped);
        assert_eq!(files.map(|f| f.exists()), [false, true]);
    }

    #[test]
    fn elevation_is_offered_only_for_what_still_exists() {
        let dir = tempfile::tempdir().unwrap();
        let left = dir.path().join("ada");
        std::fs::write(&left, vec![0; 2048]).unwrap();
        let mut report = RemoveReport::default();
        let missing = dir.path().join("hilang");
        report.failed.push((missing, PERMISSION_DENIED.into()));
        assert!(elevation_offer(&report, accept()).is_none());
        report.failed.push((left.clone(), PERMISSION_DENIED.into()));
        let ask = elevation_offer(&report, accept()).unwrap();
        assert_eq!(ask.lines.len(), 1);
        assert!(ask.lines[0].contains(PERMISSION_DENIED));
        assert!(ask.note.contains("Total 2.0 KB"), "{}", ask.note);
        assert!(ask.note.contains("PERMANEN") && ask.permanent.is_none());
    }

    #[test]
    fn elevation_needs_permission_denied_and_explicit_consent() {
        let dir = tempfile::tempdir().unwrap();
        let [generic, denied] = ["umum", "ditolak"].map(|name| dir.path().join(name));
        std::fs::write(&generic, "x").unwrap();
        std::fs::write(&denied, "x").unwrap();
        let mut report = RemoveReport::default();
        report
            .failed
            .push((generic, "Finder tidak menjawab".into()));
        assert!(elevation_offer(&report, accept()).is_none());
        report.failed.push((denied, PERMISSION_DENIED.into()));
        let ask = elevation_offer(&report, accept()).unwrap();
        assert_eq!(ask.lines.len(), 1);
        assert!(ask.lines[0].starts_with("ditolak  ·"));
        assert_eq!(ask.consent, Some("Hapus permanen sebagai admin"));
    }

    #[test]
    fn openers_become_targets_with_their_start_time() {
        let proc = |pid, start_time, protected| {
            let mut p = ProcInfo {
                pid,
                start_time,
                name: format!("p{pid}"),
                ..Default::default()
            };
            p.flags.protected = protected;
            p
        };
        let procs = [proc(5, 100, false), proc(6, 100, true), proc(7, 901, false)];
        let (a, b) = (PathBuf::from("/a"), PathBuf::from("/b"));
        let users = |pids: &[u32]| pids.iter().map(|p| (*p, "x".to_string())).collect();
        let openers = HashMap::from([(a.clone(), users(&[5, 6])), (b.clone(), users(&[5, 7, 8]))]);
        let (kills, untouched) = kills_for(&openers, &procs, 900);
        assert_eq!(kills.len(), 1);
        assert_eq!(kills[0].target.key, (5, 100));
        assert_eq!(kills[0].paths, [a, b]);
        assert_eq!(untouched.len(), 3);
        assert!(untouched[0].contains("dilindungi"));
    }

    fn wait(flow: &mut Flow) -> Option<Event> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            let event = flow.poll();
            if event.is_some() || !flow.asks.is_empty() {
                return event;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("tidak selesai");
    }

    #[test]
    fn flow_deletes_only_after_approval() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, "x").unwrap();
        let mut flow = Flow::new(&egui::Context::default());
        let path = file.clone();
        flow.start(Busy::new("siap"), move |_| {
            Step::Ask(ask_delete(Deletion {
                title: "Hapus?".into(),
                note: String::new(),
                batches: vec![vec![Doomed {
                    path,
                    size: 1,
                    verdict: Verdict::default(),
                }]],
                kills: Vec::new(),
                untouched: Vec::new(),
                permanent: true,
                guard: accept(),
            }))
        });
        assert!(wait(&mut flow).is_none());
        let confirm = flow.confirm().unwrap();
        assert_eq!(confirm.permanent, Some(true));
        assert!(flow.confirm().is_none() && file.exists());
        (confirm.on_ok)(true);
        let Some(Event::Done(outcome)) = wait(&mut flow) else {
            panic!("seharusnya selesai");
        };
        assert_eq!(outcome.report.removed, std::slice::from_ref(&file));
        assert!(!file.exists() && !flow.is_busy());
    }

    #[test]
    fn crashed_job_does_not_leave_the_tab_busy() {
        let mut flow = Flow::new(&egui::Context::default());
        flow.start(Busy::new("x"), |_| panic!("sengaja"));
        assert!(matches!(wait(&mut flow), Some(Event::Toast(t)) if t.kind == ToastKind::Error));
        assert!(!flow.is_busy());
    }

    #[test]
    fn approval_waits_for_the_running_job() {
        let ctx = egui::Context::default();
        let mut flow = Flow::new(&ctx);
        let ask = |text: &'static str| {
            Step::Ask(Ask {
                title: text.into(),
                note: String::new(),
                lines: Vec::new(),
                permanent: None,
                consent: None,
                warning: None,
                ok_label: "Ya".into(),
                busy: Busy::new("x"),
                next: Box::new(move |_, _| Step::End(ToastKind::Info, text.into())),
            })
        };
        flow.start(Busy::new("x"), move |_| ask("satu"));
        wait(&mut flow);
        let confirm = flow.confirm().unwrap();
        // Aksi lain mulai selagi dialog terbuka.
        flow.start(Busy::new("x"), move |_| ask("dua"));
        (confirm.on_ok)(false);
        wait(&mut flow);
        let is =
            |event, text| matches!(event, Some(Event::Toast(Toast { text: t, .. })) if t == text);
        let start = Instant::now();
        let mut event = None;
        while event.is_none() && start.elapsed() < Duration::from_secs(10) {
            event = flow.poll();
        }
        assert!(is(event, "satu"));
        assert_eq!(flow.confirm().unwrap().title, "dua");
    }
}
