//! Jendela utama: tema, sidebar, dialog konfirmasi, dan toast. Semua logika ada
//! di modul inti; kerja lambat selalu di thread latar.

mod files;
mod flow;
mod list;
mod monitor;
mod send;
mod uninstall;

use crate::verdict::{Safety, Verdict, removal_effect};
use eframe::egui::{self, Color32, Rect, Rounding, Stroke, pos2, vec2};
use std::time::{Duration, Instant};

pub(crate) const BACKGROUND: Color32 = Color32::from_rgb(0x14, 0x16, 0x1c);
pub(crate) const PANEL: Color32 = Color32::from_rgb(0x1c, 0x1f, 0x27);
/// Permukaan di atas panel: chip, tombol, baris yang ditunjuk.
pub(crate) const RAISED: Color32 = Color32::from_rgb(0x28, 0x2c, 0x37);
pub(crate) const BORDER: Color32 = Color32::from_rgb(0x32, 0x37, 0x44);
pub(crate) const TEXT: Color32 = Color32::from_rgb(0xe6, 0xe8, 0xee);
pub(crate) const DIM: Color32 = Color32::from_rgb(0x9a, 0xa1, 0xb3);
pub(crate) const TEAL: Color32 = Color32::from_rgb(0x2d, 0xd4, 0xbf);
pub(crate) const GREEN: Color32 = Color32::from_rgb(0x4a, 0xde, 0x80);
pub(crate) const RED: Color32 = Color32::from_rgb(0xf8, 0x71, 0x71);
pub(crate) const AMBER: Color32 = Color32::from_rgb(0xfb, 0xbf, 0x24);
pub(crate) const RADIUS: f32 = 8.0;
const SIDEBAR_WIDTH: f32 = 180.0;
const CONTENT_MARGIN: f32 = 20.0;
const MIN_WINDOW_WIDTH: f32 = 1180.0;

/// Isi solid untuk pilihan yang aktif di sidebar dan daftar.
pub(crate) const SELECTED: Color32 = Color32::from_rgb(0x1f, 0x40, 0x43);

pub(crate) fn safety_color(level: Safety) -> Color32 {
    match level {
        Safety::Aman => GREEN,
        Safety::HatiHati => AMBER,
        Safety::Bahaya => RED,
    }
}

pub(crate) const BADGE_WIDTH: f32 = 92.0;

/// Badge keamanan di dalam `cell`, rata kiri.
pub(crate) fn paint_badge(painter: &egui::Painter, cell: Rect, level: Safety) {
    let color = safety_color(level);
    let font = egui::FontId::proportional(11.5);
    let galley = painter.layout_no_wrap(level.badge().into(), font, color);
    let size = vec2(galley.size().x + 14.0, 20.0);
    let pill = Rect::from_min_size(pos2(cell.left(), cell.center().y - 10.0), size);
    painter.rect(
        pill,
        10.0,
        color.gamma_multiply(0.12),
        Stroke::new(1.0_f32, color.gamma_multiply(0.45)),
    );
    painter.galley(pill.center() - galley.size() / 2.0, galley, color);
}

/// Badge, alasan, akibat, dan pemakai, untuk tooltip baris.
pub(crate) fn verdict_tooltip(ui: &mut egui::Ui, verdict: &Verdict, used_by: &str) {
    ui.colored_label(safety_color(verdict.level), verdict.level.badge());
    let mut line = |title: &str, value: &str| {
        if !value.is_empty() {
            ui.label(format!("{title}: {value}"));
        }
    };
    line("Alasan", &verdict.reason_text());
    line("Efek", &verdict.effect);
    line("Dipakai oleh", used_by);
}

/// Mis. "3 aman, 1 hati-hati".
pub(crate) fn level_summary(levels: impl Iterator<Item = Safety>) -> String {
    let (mut safe, mut careful) = (0, 0);
    levels.for_each(|level| match level {
        Safety::Aman => safe += 1,
        _ => careful += 1,
    });
    let parts = [(safe, "aman"), (careful, "hati-hati")];
    let parts = parts.iter().filter(|(count, _)| *count > 0);
    let parts: Vec<String> = parts.map(|(n, name)| format!("{n} {name}")).collect();
    parts.join(", ")
}

/// Isi dialog konfirmasi per tingkat; yang perlu hati-hati paling atas, dengan
/// alasan tiap item.
pub(crate) fn verdict_lines(items: &[(&Verdict, String)]) -> Vec<String> {
    let mut lines = Vec::new();
    for level in [Safety::Bahaya, Safety::HatiHati, Safety::Aman] {
        let group: Vec<_> = items.iter().filter(|(v, _)| v.level == level).collect();
        if group.is_empty() {
            continue;
        }
        lines.push(format!("{} ({})", level.badge(), group.len()));
        for (verdict, line) in group {
            lines.push(line.clone());
            if level != Safety::Aman && !verdict.reasons.is_empty() {
                lines.push(format!("      Alasan: {}", verdict.reason_text()));
            }
            if !verdict.effect.is_empty() {
                lines.push(format!("      Efek: {}", verdict.effect));
            }
        }
    }
    lines
}

/// Warna baris dari [`verdict_lines`]: judul kelompok berwarna, rincian redup.
fn line_color(line: &str) -> Color32 {
    let levels = [Safety::Bahaya, Safety::HatiHati, Safety::Aman];
    let title = levels
        .into_iter()
        .find(|level| line.starts_with(level.badge()));
    match title {
        Some(level) => safety_color(level),
        None if line.starts_with(' ') => DIM,
        None => TEXT,
    }
}

/// Kotak dialog di tengah layar, di atas lapisan gelap yang menahan klik dan
/// gulir ke jendela di bawahnya.
pub(crate) fn modal<R>(
    ctx: &egui::Context,
    id: &'static str,
    width: f32,
    contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let screen = ctx.screen_rect();
    egui::Area::new(egui::Id::new((id, "backdrop")))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            ui.allocate_rect(screen, egui::Sense::click_and_drag());
            ui.painter()
                .rect_filled(screen, 0.0, Color32::from_black_alpha(170));
        });
    egui::Area::new(id.into())
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .show(ctx, |ui| {
            egui::Frame::none()
                .fill(PANEL)
                .stroke(Stroke::new(1.0_f32, BORDER))
                .rounding(RADIUS * 1.5)
                .inner_margin(22.0)
                .show(ui, |ui| {
                    ui.set_width(width);
                    contents(ui)
                })
                .inner
        })
        .inner
}

/// Kotak centang bersudut; sudut bawaan tema membuatnya tampak seperti radio.
pub(crate) fn checkbox(ui: &mut egui::Ui, checked: &mut bool, text: &str) -> egui::Response {
    ui.scope(|ui| {
        let widgets = &mut ui.visuals_mut().widgets;
        for style in [
            &mut widgets.inactive,
            &mut widgets.hovered,
            &mut widgets.active,
        ] {
            style.rounding = 4.0.into();
            style.bg_stroke = Stroke::new(1.5_f32, DIM);
        }
        ui.checkbox(checked, text)
    })
    .inner
}

/// Dialog konfirmasi bersama untuk semua aksi paksa.
pub struct Confirm {
    pub title: String,
    /// Penjelasan akibat aksi, di atas daftar.
    pub note: String,
    /// Peringatan Full Disk Access, dengan tombol untuk membuka pengaturannya.
    pub warning: Option<String>,
    /// Yang akan dihentikan atau dihapus, satu per baris.
    pub lines: Vec<String>,
    /// Nilai awal pilihan "Hapus permanen"; `None` bila tidak ditampilkan.
    pub permanent: Option<bool>,
    /// Pernyataan yang harus dicentang dulu sebelum tombol setuju aktif.
    pub consent: Option<&'static str>,
    pub ok_label: String,
    /// Dipanggil sekali di thread UI saat user setuju, dengan isi pilihan
    /// "Hapus permanen". Kerja lambat harus dipindah ke thread latar.
    pub on_ok: Box<dyn FnOnce(bool)>,
}

struct OpenConfirm {
    confirm: Confirm,
    permanent: bool,
    consented: bool,
    /// Fokus awal sudah diberikan ke "Batal".
    focused: bool,
}

impl OpenConfirm {
    fn new(confirm: Confirm) -> Self {
        OpenConfirm {
            permanent: confirm.permanent.unwrap_or(false),
            consented: confirm.consent.is_none(),
            confirm,
            focused: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Answer {
    Ok,
    Cancel,
}

impl OpenConfirm {
    fn show(&mut self, ctx: &egui::Context) -> Option<Answer> {
        let mut answer = ctx
            .input(|i| i.key_pressed(egui::Key::Escape))
            .then_some(Answer::Cancel);
        let height = ctx.screen_rect().height();
        if let Some(a) = modal(ctx, "confirm", 600.0, |ui| self.contents(ui, height)) {
            answer = Some(a);
        }
        answer
    }

    fn contents(&mut self, ui: &mut egui::Ui, screen_height: f32) -> Option<Answer> {
        let c = &self.confirm;
        ui.label(egui::RichText::new(&c.title).size(19.0).strong());
        if !c.note.is_empty() {
            ui.add_space(2.0);
            ui.label(egui::RichText::new(&c.note).color(DIM));
        }
        if let Some(warning) = &c.warning {
            ui.add_space(6.0);
            ui.label(egui::RichText::new(warning).color(AMBER));
            settings_button(ui);
        }
        ui.add_space(8.0);
        egui::Frame::none()
            .fill(BACKGROUND)
            .rounding(RADIUS)
            .inner_margin(12.0)
            .show(ui, |ui| {
                // Hanya baris yang terlihat yang digambar; daftarnya bisa ribuan.
                let row = ui.text_style_height(&egui::TextStyle::Body);
                egui::ScrollArea::vertical()
                    .max_height(
                        (screen_height - if c.warning.is_some() { 470.0 } else { 350.0 })
                            .clamp(80.0, 320.0),
                    )
                    .auto_shrink([false, true])
                    .show_rows(ui, row, c.lines.len(), |ui, range| {
                        for line in &c.lines[range] {
                            let text = egui::RichText::new(line).color(line_color(line));
                            ui.add(egui::Label::new(text).truncate());
                        }
                    });
            });
        if c.permanent.is_some() {
            ui.add_space(6.0);
            checkbox(
                ui,
                &mut self.permanent,
                "Hapus permanen (tidak bisa dikembalikan)",
            );
            let color = if self.permanent { AMBER } else { DIM };
            ui.colored_label(color, removal_effect(self.permanent));
        }
        if let Some(text) = c.consent {
            ui.add_space(6.0);
            checkbox(ui, &mut self.consented, text);
        }
        ui.add_space(12.0);
        // Tinggi dibatasi: tanpa ini dialog mempertahankan tinggi dialog sebelumnya.
        let buttons = vec2(ui.available_width(), 34.0);
        let layout = egui::Layout::right_to_left(egui::Align::Center);
        ui.allocate_ui_with_layout(buttons, layout, |ui| {
            let ok = egui::Button::new(
                egui::RichText::new(&c.ok_label)
                    .color(Color32::WHITE)
                    .strong(),
            )
            .fill(Color32::from_rgb(0xc8, 0x36, 0x3c))
            .min_size(vec2(130.0, 34.0));
            let ok = ui.add_enabled(self.consented, ok).clicked();
            let cancel = ui.add(egui::Button::new("Batal").min_size(vec2(90.0, 34.0)));
            // Area baru dinonaktifkan selama satu frame pengukuran.
            if !self.focused && cancel.enabled() {
                cancel.request_focus();
                self.focused = true;
            }
            match (ok, cancel.clicked()) {
                (_, true) => Some(Answer::Cancel),
                (true, _) => Some(Answer::Ok),
                _ => None,
            }
        })
        .inner
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToastKind {
    Success,
    Info,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Toast {
    pub kind: ToastKind,
    pub text: String,
    /// Dibuka dengan tombol "Lihat rincian".
    pub details: Option<Details>,
}

/// Daftar hasil per item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Details {
    pub title: String,
    pub lines: Vec<String>,
    /// Ada yang ditolak perlindungan macOS, jadi tawarkan pengaturannya.
    pub blocked: bool,
}

fn settings_button(ui: &mut egui::Ui) {
    if ui.button("Buka Pengaturan Full Disk Access").clicked() {
        crate::privacy::open_settings();
    }
}

impl Details {
    /// `true` bila ditutup.
    fn show(&self, ctx: &egui::Context) -> bool {
        let escape = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let height = (ctx.screen_rect().height() - 320.0).clamp(80.0, 360.0);
        modal(ctx, "details", 560.0, |ui| {
            ui.label(egui::RichText::new(&self.title).size(19.0).strong());
            if self.blocked {
                let help = "macOS melindungi data aplikasi lain; kata sandi admin tidak membantu. \
                            Aktifkan RilsCleaner di Full Disk Access, buka ulang RilsCleaner, \
                            lalu hapus sisanya lewat Uninstaller → Sisa Yatim.";
                ui.label(egui::RichText::new(help).color(AMBER));
                settings_button(ui);
            }
            ui.add_space(8.0);
            let row = ui.text_style_height(&egui::TextStyle::Body);
            egui::ScrollArea::vertical()
                .max_height(height)
                .auto_shrink([false, true])
                .show_rows(ui, row, self.lines.len(), |ui, range| {
                    for line in &self.lines[range] {
                        ui.add(egui::Label::new(line).truncate());
                    }
                });
            ui.add_space(12.0);
            ui.button("Tutup").clicked()
        }) || escape
    }
}

impl Toast {
    pub fn new(kind: ToastKind, text: impl Into<String>) -> Self {
        let text = text.into();
        Toast {
            kind,
            text,
            details: None,
        }
    }

    fn lifetime(&self) -> Duration {
        Duration::from_secs(match self.kind {
            // Cukup lama untuk membuka rinciannya.
            _ if self.details.is_some() => 60,
            ToastKind::Error => 10,
            _ => 5,
        })
    }
}

#[derive(Default)]
struct Toasts(Vec<(Toast, Instant)>);

impl Toasts {
    fn extend(&mut self, toasts: Vec<Toast>) {
        let now = Instant::now();
        self.0.extend(toasts.into_iter().map(|t| (t, now)));
    }

    /// Memberi rincian yang diminta user.
    fn show(&mut self, ctx: &egui::Context) -> Option<Details> {
        self.0.retain(|(t, born)| born.elapsed() < t.lifetime());
        if self.0.is_empty() {
            return None;
        }
        let (mut closed, mut opened) = (None, None);
        egui::Area::new("toasts".into())
            .order(egui::Order::Tooltip)
            .anchor(egui::Align2::RIGHT_BOTTOM, vec2(-20.0, -20.0))
            .show(ctx, |ui| {
                for (i, (toast, _)) in self.0.iter().enumerate() {
                    match toast_card(ui, toast) {
                        Some(ToastClick::Close) => closed = Some(i),
                        Some(ToastClick::Details) => {
                            closed = Some(i);
                            opened = toast.details.clone();
                        }
                        None => {}
                    }
                }
            });
        if let Some(i) = closed {
            self.0.remove(i);
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        opened
    }
}

enum ToastClick {
    Close,
    Details,
}

fn toast_card(ui: &mut egui::Ui, toast: &Toast) -> Option<ToastClick> {
    let color = match toast.kind {
        ToastKind::Success => TEAL,
        ToastKind::Info => DIM,
        ToastKind::Error => RED,
    };
    let card = egui::Frame::none()
        .fill(RAISED)
        .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.6)))
        .rounding(RADIUS)
        .inner_margin(egui::Margin::symmetric(14.0, 10.0))
        .show(ui, |ui| {
            ui.set_width(320.0);
            ui.horizontal_top(|ui| {
                let (dot, _) = ui.allocate_exact_size(vec2(10.0, 18.0), egui::Sense::hover());
                ui.painter().circle_filled(dot.center(), 4.0, color);
                ui.add(egui::Label::new(&toast.text).wrap().selectable(false));
            });
            toast.details.as_ref()?;
            ui.horizontal(|ui| {
                let details = ui.button("Lihat rincian").clicked();
                let close = ui.button("Tutup").clicked();
                match (details, close) {
                    (true, _) => Some(ToastClick::Details),
                    (_, true) => Some(ToastClick::Close),
                    _ => None,
                }
            })
            .inner
        });
    if toast.details.is_some() {
        // Klik di seluruh kartu akan menutupi tombolnya.
        return card.inner;
    }
    card.response
        .interact(egui::Sense::click())
        .on_hover_text("Klik untuk menutup")
        .clicked()
        .then_some(ToastClick::Close)
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Uninstall,
    Files,
    Monitor,
}

/// Ikon aplikasi untuk sidebar.
fn load_logo(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let icon = include_bytes!("../../assets/icon-256.png");
    let icon = eframe::icon_data::from_png_bytes(icon).ok()?;
    let size = [icon.width as usize, icon.height as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, &icon.rgba);
    let options = egui::TextureOptions {
        // Digambar jauh lebih kecil dari aslinya.
        mipmap_mode: Some(egui::TextureFilter::Linear),
        ..egui::TextureOptions::LINEAR
    };
    Some(ctx.load_texture("logo", image, options))
}

struct App {
    logo: Option<egui::TextureHandle>,
    tab: Tab,
    uninstaller: uninstall::Uninstaller,
    files: files::Files,
    monitor: monitor::Monitor,
    confirm: Option<OpenConfirm>,
    details: Option<Details>,
    toasts: Toasts,
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        App {
            logo: load_logo(ctx),
            tab: Tab::Monitor,
            uninstaller: uninstall::Uninstaller::new(ctx),
            files: files::Files::new(ctx),
            monitor: monitor::Monitor::new(ctx),
            confirm: None,
            details: None,
            toasts: Toasts::default(),
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(20.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            let (rect, _) = ui.allocate_exact_size(vec2(28.0, 28.0), egui::Sense::hover());
            if let Some(logo) = &self.logo {
                // Tanpa tepi kosong di sekeliling ikonnya.
                let tile = Rect::from_min_max(pos2(0.0977, 0.0977), pos2(0.9023, 0.9023));
                ui.painter().image(logo.id(), rect, tile, Color32::WHITE);
            }
            ui.label(egui::RichText::new("RilsCleaner").size(17.0).strong());
        });
        ui.add_space(22.0);
        for (tab, icon, name) in [
            (Tab::Uninstall, BROOM, "Uninstaller"),
            (Tab::Files, "📦", "File Besar"),
            (Tab::Monitor, "📊", "Monitor"),
        ] {
            if tab_button(ui, icon, name, self.tab == tab) {
                self.tab = tab;
            }
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            let button = ui.button("Buka log");
            let button = button.on_hover_text("Catatan semua penghapusan dan penghentian proses");
            if button.clicked()
                && let Err(e) = crate::activity::open_log()
            {
                let text = format!("Log tidak bisa dibuka: {e}");
                self.toasts.extend(vec![Toast::new(ToastKind::Error, text)]);
            }
        });
    }
}

const BROOM: &str = "🧹";

/// 🧹 tidak ada di font bawaan egui, jadi digambar sendiri.
fn paint_broom(painter: &egui::Painter, c: egui::Pos2, color: Color32) {
    painter.line_segment(
        [c + vec2(7.0, -7.0), c + vec2(0.0, 0.0)],
        Stroke::new(2.0_f32, color),
    );
    let bristles = [(-1.5, -3.5), (3.5, 1.5), (0.0, 7.5), (-7.5, 0.0)];
    painter.add(egui::Shape::convex_polygon(
        bristles.map(|(x, y)| c + vec2(x, y)).to_vec(),
        color,
        Stroke::NONE,
    ));
}

fn tab_button(ui: &mut egui::Ui, icon: &str, name: &str, active: bool) -> bool {
    let size = vec2(ui.available_width(), 38.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), active, name)
    });
    let painter = ui.painter();
    if active {
        painter.rect_filled(rect, RADIUS, SELECTED);
        let bar = Rect::from_min_size(rect.min + vec2(0.0, 10.0), vec2(3.0, 18.0));
        painter.rect_filled(bar, 2.0, TEAL);
    } else if response.hovered() || response.has_focus() {
        painter.rect_filled(rect, RADIUS, RAISED);
    }
    let color = if active { TEXT } else { DIM };
    let text = |x: f32, size: f32, text: &str| {
        painter.text(
            pos2(rect.left() + x, rect.center().y),
            egui::Align2::LEFT_CENTER,
            text,
            egui::FontId::proportional(size),
            color,
        );
    };
    if icon == BROOM {
        paint_broom(painter, pos2(rect.left() + 22.0, rect.center().y), color);
    } else {
        text(14.0, 16.0, icon);
    }
    text(42.0, 14.0, name);
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.toasts.extend(self.monitor.poll());
        self.toasts.extend(self.uninstaller.poll());
        self.toasts.extend(self.files.poll());

        let modal = self.confirm.is_some() || self.details.is_some() || self.files.dialog_open();
        egui::SidePanel::left("sidebar")
            .exact_width(SIDEBAR_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::none().fill(PANEL).inner_margin(10.0))
            .show(ctx, |ui| {
                if modal {
                    ui.disable();
                }
                self.sidebar(ui);
            });
        let mut request = None;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BACKGROUND)
                    .inner_margin(CONTENT_MARGIN),
            )
            .show(ctx, |ui| {
                // Juga mencegah tombol di bawah dialog dipicu lewat keyboard.
                if modal {
                    ui.disable();
                }
                match self.tab {
                    Tab::Uninstall => request = self.uninstaller.show(ui, self.monitor.procs()),
                    Tab::Files => request = self.files.show(ui),
                    Tab::Monitor => request = self.monitor.show(ui),
                }
            });
        if let Some(confirm) = request {
            self.confirm = Some(OpenConfirm::new(confirm));
            ctx.request_repaint();
        } else if let Some(answer) = self.confirm.as_mut().and_then(|c| c.show(ctx))
            && let Some(open) = self.confirm.take()
            && answer == Answer::Ok
        {
            (open.confirm.on_ok)(open.permanent);
        }
        if self.confirm.is_none() {
            self.files.show_dialog(ctx);
            if !self.files.dialog_open() && self.details.as_ref().is_some_and(|d| d.show(ctx)) {
                self.details = None;
            }
        }
        if let Some(details) = self.toasts.show(ctx) {
            self.details = Some(details);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.files.shutdown();
    }
}

fn apply_theme(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut(|style| {
        use egui::{FontId, TextStyle};
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(11.5)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Heading, FontId::proportional(22.0)),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
        style.spacing.item_spacing = vec2(8.0, 6.0);
        style.spacing.button_padding = vec2(12.0, 6.0);

        let v = &mut style.visuals;
        v.panel_fill = BACKGROUND;
        v.window_fill = PANEL;
        v.window_stroke = Stroke::new(1.0_f32, BORDER);
        v.window_rounding = Rounding::same(RADIUS);
        v.menu_rounding = Rounding::same(RADIUS);
        v.extreme_bg_color = PANEL;
        v.selection.bg_fill = TEAL.gamma_multiply(0.35);
        v.selection.stroke = Stroke::new(1.0_f32, TEAL);
        for (w, fill, stroke) in [
            (&mut v.widgets.noninteractive, PANEL, BORDER),
            (&mut v.widgets.inactive, RAISED, BORDER),
            (&mut v.widgets.hovered, BORDER, DIM),
            (&mut v.widgets.active, BORDER, TEAL),
        ] {
            w.rounding = Rounding::same(RADIUS);
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0_f32, stroke);
            w.fg_stroke = Stroke::new(1.0_f32, TEXT);
        }
    });
}

/// Font bawaan egui tidak punya semua huruf nama proses (mis. aksara Asia);
/// pakai font sistem sebagai cadangan.
fn add_fallback_font(ctx: &egui::Context) {
    const CANDIDATES: &[&str] = &[
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        r"C:\Windows\Fonts\seguisym.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
    ];
    let Some(bytes) = CANDIDATES.iter().find_map(|p| std::fs::read(p).ok()) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts
        .font_data
        .insert("fallback".into(), egui::FontData::from_owned(bytes));
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("fallback".into());
    }
    ctx.set_fonts(fonts);
}

/// `icon` adalah PNG untuk ikon jendela (dan Dock di macOS).
pub fn run(icon: &[u8]) -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("RilsCleaner")
        .with_app_id("rilscleaner")
        .with_inner_size([1280.0, 760.0])
        .with_min_inner_size([MIN_WINDOW_WIDTH, 560.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(icon) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "RilsCleaner",
        options,
        Box::new(|cc| {
            apply_theme(&cc.egui_ctx);
            add_fallback_font(&cc.egui_ctx);
            Ok(Box::new(App::new(&cc.egui_ctx)))
        }),
    )
}

/// Titik tengah tulisan `text` yang digambar.
#[cfg(test)]
pub(crate) fn position_of(shapes: &[egui::epaint::ClippedShape], text: &str) -> egui::Pos2 {
    let found = shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Text(t) if t.galley.text() == text => Some(t.pos + t.galley.size() / 2.0),
        _ => None,
    });
    found.unwrap_or_else(|| panic!("{text} tidak digambar"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    fn open(called: &Rc<Cell<Option<bool>>>) -> OpenConfirm {
        let called = called.clone();
        OpenConfirm::new(Confirm {
            title: "Hentikan?".into(),
            note: String::new(),
            warning: None,
            lines: vec!["node".into()],
            permanent: Some(false),
            consent: None,
            ok_label: "Hentikan".into(),
            on_ok: Box::new(move |permanent| called.set(Some(permanent))),
        })
    }

    fn press(key: egui::Key) -> egui::RawInput {
        egui::RawInput {
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            ..Default::default()
        }
    }

    /// Fokus awal ada di "Batal": Enter membatalkan, tidak pernah menyetujui.
    #[test]
    fn enter_and_escape_cancel() {
        let ctx = egui::Context::default();
        let called = Rc::new(Cell::new(None));
        for key in [egui::Key::Enter, egui::Key::Escape] {
            let mut dialog = open(&called);
            let mut answer = None;
            for input in [Default::default(), Default::default(), press(key)] {
                assert_eq!(answer, None);
                let _ = ctx.run(input, |ctx| answer = answer.or(dialog.show(ctx)));
            }
            assert_eq!(answer, Some(Answer::Cancel), "{key:?}");
            assert_eq!(called.get(), None);
            assert!(!dialog.permanent);
        }
    }

    #[test]
    fn toast_button_opens_the_details() {
        let ctx = egui::Context::default();
        let details = Details {
            title: "1 gagal, 0 sudah tidak ada".into(),
            lines: vec!["Gagal: a  ·  alasan".into()],
            blocked: true,
        };
        let mut toasts = Toasts::default();
        toasts.extend(vec![Toast {
            details: Some(details.clone()),
            ..Toast::new(ToastKind::Error, "Gagal 1")
        }]);
        let mut opened = None;
        let mut run = |events| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| opened = opened.take().or(toasts.show(ctx)))
        };
        run(Vec::new());
        let pos = position_of(&run(Vec::new()).shapes, "Lihat rincian");
        run(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            run(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            }]);
        }
        assert_eq!(opened, Some(details.clone()));
        assert!(toasts.0.is_empty());
        let mut output = Default::default();
        for _ in 0..2 {
            output = ctx.run(Default::default(), |ctx| {
                assert!(!details.show(ctx));
            });
        }
        position_of(&output.shapes, "Gagal: a  ·  alasan");
        position_of(&output.shapes, "Buka Pengaturan Full Disk Access");
    }

    #[test]
    fn consent_must_be_ticked_before_the_button_works() {
        const CONSENT: &str = "Hapus permanen sebagai admin";
        let ctx = egui::Context::default();
        let mut confirm = open(&Rc::default()).confirm;
        confirm.title = "Gagal".into();
        confirm.permanent = None;
        confirm.consent = Some(CONSENT);
        let mut dialog = OpenConfirm::new(confirm);
        let mut click = |text: &str| {
            let mut answer = None;
            let mut run = |events| {
                let input = egui::RawInput {
                    events,
                    ..Default::default()
                };
                ctx.run(input, |ctx| answer = answer.or(dialog.show(ctx)))
            };
            run(Vec::new());
            let pos = position_of(&run(Vec::new()).shapes, text);
            run(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                run(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                }]);
            }
            answer
        };
        assert_eq!(click("Hentikan"), None);
        assert_eq!(click(CONSENT), None);
        assert_eq!(click("Hentikan"), Some(Answer::Ok));
    }

    #[test]
    fn long_list_draws_only_visible_lines() {
        let shapes = |count| {
            let ctx = egui::Context::default();
            let mut dialog = open(&Rc::default());
            dialog.confirm.lines = vec!["file".into(); count];
            let mut shapes = 0;
            for _ in 0..3 {
                let out = ctx.run(Default::default(), |ctx| {
                    dialog.show(ctx);
                });
                shapes = out.shapes.len();
            }
            shapes
        };
        assert_eq!(shapes(100_000), shapes(100));
    }

    /// egui mengingat ukuran dialog; dialog pendek tidak boleh mewarisi tinggi
    /// dialog panjang sebelumnya.
    #[test]
    fn dialog_height_follows_its_contents() {
        let ctx = egui::Context::default();
        let mut heights = Vec::new();
        for count in [1, 6, 1] {
            let mut dialog = open(&Rc::default());
            dialog.confirm.lines = vec!["node".into(); count];
            for _ in 0..3 {
                let _ = ctx.run(Default::default(), |ctx| {
                    dialog.show(ctx);
                });
            }
            let rect = ctx.memory(|m| m.area_rect("confirm")).unwrap();
            heights.push(rect.height());
        }
        assert!(heights[1] > heights[0] + 50.0, "{heights:?}");
        assert!((heights[2] - heights[0]).abs() < 1.0, "{heights:?}");
    }

    #[test]
    fn logo_loads_and_badges_have_glyphs() {
        let ctx = egui::Context::default();
        assert_eq!(load_logo(&ctx).unwrap().size(), [256, 256]);
        let _ = ctx.run(Default::default(), |ctx| {
            let font = egui::FontId::proportional(11.5);
            for level in [Safety::Aman, Safety::HatiHati, Safety::Bahaya] {
                assert!(ctx.fonts(|f| f.has_glyphs(&font, level.badge())));
            }
        });
    }

    #[test]
    fn confirm_lines_are_grouped_with_reasons() {
        let verdict = |level, reason: &str| Verdict {
            level,
            reasons: vec![reason.into()],
            effect: "Akibat.".into(),
        };
        let safe = verdict(Safety::Aman, "cache");
        let careful = verdict(Safety::HatiHati, "punya jendela");
        let items = [
            (&safe, "a".to_string()),
            (&careful, "b".into()),
            (&safe, "c".into()),
        ];
        assert_eq!(
            verdict_lines(&items),
            [
                "⚠ Hati-hati (1)",
                "b",
                "      Alasan: punya jendela",
                "      Efek: Akibat.",
                "✔ Aman (2)",
                "a",
                "      Efek: Akibat.",
                "c",
                "      Efek: Akibat.",
            ]
        );
        let levels = || items.iter().map(|(v, _)| v.level);
        assert_eq!(level_summary(levels()), "2 aman, 1 hati-hati");
        assert_eq!(level_summary(levels().take(1)), "1 aman");
        assert_eq!(line_color("✔ Aman (2)"), GREEN);
    }

    #[test]
    fn sidebar_icons_have_glyphs() {
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |ctx| {
            let font = egui::FontId::proportional(16.0);
            for icon in ['📦', '📊'] {
                assert!(ctx.fonts(|f| f.has_glyph(&font, icon)), "{icon}");
            }
        });
    }
}
