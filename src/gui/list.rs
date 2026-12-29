//! Tabel path bercentang yang dipakai tab Uninstaller dan File Besar.

use super::monitor::truncated;
use super::{
    BADGE_WIDTH, BORDER, DIM, PANEL, RADIUS, RAISED, TEAL, TEXT, paint_badge, verdict_tooltip,
};
use crate::verdict::Verdict;
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, pos2, vec2};
use std::path::Path;

pub(super) const ROW_HEIGHT: f32 = 44.0;
const HEADER_HEIGHT: f32 = 30.0;
const MARGIN: f32 = 14.0;
const GAP: f32 = 14.0;
const CHECK: f32 = 16.0;
const REVEAL_WIDTH: f32 = 84.0;
const REVEAL_HELP: &str = if cfg!(target_os = "macos") {
    "Tampilkan di Finder"
} else if cfg!(windows) {
    "Tampilkan di Explorer"
} else {
    "Buka foldernya"
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Check {
    On,
    Off,
    /// Tidak bisa dipilih.
    Locked,
}

impl From<bool> for Check {
    fn from(on: bool) -> Self {
        if on { Check::On } else { Check::Off }
    }
}

pub(super) type Tag = (String, Color32);

pub(super) struct Row<'a> {
    pub path: &'a Path,
    pub check: Check,
    pub indent: f32,
    pub tags: Vec<Tag>,
    /// Isi kolom kanan, sebanyak kolom tabelnya.
    pub cells: Vec<Tag>,
    pub verdict: &'a Verdict,
    /// Isi "Dipakai oleh" di tooltip.
    pub used_by: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hit {
    Toggle,
    Reveal,
}

/// Judul dan lebar kolom di sebelah kanan nama.
pub(super) type Columns<'a> = [(&'a str, f32)];

/// Kotak tiap kolom kanan, rata kanan sebelum tombol.
fn cells(row: Rect, columns: &Columns) -> Vec<Rect> {
    let mut right = row.right() - MARGIN - REVEAL_WIDTH - GAP;
    let mut cells: Vec<Rect> = columns
        .iter()
        .rev()
        .map(|(_, width)| {
            let cell =
                Rect::from_min_max(pos2(right - width, row.top()), pos2(right, row.bottom()));
            right -= width + GAP;
            cell
        })
        .collect();
    cells.reverse();
    cells
}

/// Kerangka tabel; `draw` dipanggil hanya untuk baris yang terlihat.
pub(super) fn table(
    ui: &mut egui::Ui,
    first: &str,
    columns: &Columns,
    count: usize,
    mut draw: impl FnMut(&mut egui::Ui, usize, Rect),
) {
    let area = ui.available_rect_before_wrap();
    ui.painter().rect_filled(area, RADIUS, PANEL);
    ui.spacing_mut().item_spacing.y = 0.0;
    let (header, _) = ui.allocate_exact_size(vec2(area.width(), HEADER_HEIGHT), Sense::hover());
    let painter = ui.painter();
    let title = |at: egui::Pos2, align: Align2, text: &str| {
        painter.text(at, align, text, FontId::proportional(12.5), DIM);
    };
    let left = pos2(header.left() + MARGIN, header.center().y);
    title(left, Align2::LEFT_CENTER, first);
    for (cell, (name, _)) in cells(header, columns).iter().zip(columns) {
        title(cell.right_center(), Align2::RIGHT_CENTER, name);
    }
    painter.hline(
        area.x_range(),
        header.bottom(),
        Stroke::new(1.0_f32, BORDER),
    );
    egui::ScrollArea::vertical().auto_shrink(false).show_rows(
        ui,
        ROW_HEIGHT,
        count,
        |ui, range| {
            ui.set_clip_rect(ui.clip_rect().intersect(area));
            for index in range {
                let size = vec2(ui.available_width(), ROW_HEIGHT);
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                draw(ui, index, rect);
            }
        },
    );
}

fn hover_fill(ui: &egui::Ui, rect: Rect) {
    if ui.rect_contains_pointer(rect) {
        ui.painter()
            .rect_filled(rect.shrink2(vec2(4.0, 1.0)), 6.0, RAISED);
    }
}

/// ID widget memakai path, bukan nomor baris, jadi klik tidak pernah mengenai
/// file lain yang baru menempati baris itu.
pub(super) fn path_row(ui: &egui::Ui, rect: Rect, row: &Row, columns: &Columns) -> Option<Hit> {
    let id = egui::Id::new(("path", row.path));
    hover_fill(ui, rect);
    let cells = cells(rect, columns);
    let locked = row.check == Check::Locked;
    let main = if locked { DIM } else { TEXT };

    let toggle_area = rect.with_max_x(rect.right() - MARGIN - REVEAL_WIDTH - GAP / 2.0);
    let sense = if locked {
        Sense::hover()
    } else {
        Sense::click()
    };
    let toggle = ui.interact(toggle_area, id, sense);
    toggle.widget_info(|| {
        let checked = row.check == Check::On;
        let label = format!("{}, {}", row.path.display(), row.verdict.level.badge());
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, !locked, checked, label)
    });
    let left = rect.left() + MARGIN + row.indent;
    let center = pos2(left + CHECK / 2.0, rect.center().y);
    checkbox(ui, center, row.check, toggle.has_focus());

    let painter = ui.painter();
    let left = left + CHECK + 10.0;
    paint_badge(painter, rect.with_min_x(left), row.verdict.level);
    let left = left + BADGE_WIDTH;
    let right = cells.first().map_or(toggle_area.right(), |c| c.left()) - GAP;
    let tags: Vec<_> = row
        .tags
        .iter()
        .map(|(text, color)| {
            let font = FontId::proportional(11.0);
            (painter.layout_no_wrap(text.clone(), font, *color), *color)
        })
        .collect();
    let tags_width: f32 = tags.iter().map(|(g, _)| g.size().x + 17.0).sum();
    let name = row
        .path
        .file_name()
        .map_or(row.path.to_string_lossy(), |n| n.to_string_lossy());
    // Tag panjang pindah ke baris kedua supaya nama tetap terbaca.
    let below = tags_width > (right - left) * 0.4;
    let name_width = right - left - if below { 0.0 } else { tags_width };
    let width = name_width.max(40.0);
    let galley = painter.layout_job(truncated(&name, 14.0, main, width));
    let (mut x, tag_top) = if below {
        (left, rect.top() + 23.0)
    } else {
        (left + galley.size().x + 8.0, rect.top() + 5.0)
    };
    painter.galley(pos2(left, rect.top() + 5.0), galley, main);
    let clip = painter.with_clip_rect(rect.with_max_x(right).intersect(ui.clip_rect()));
    for (galley, color) in tags {
        let pill = Rect::from_min_size(pos2(x, tag_top), vec2(galley.size().x + 12.0, 18.0));
        clip.rect_filled(pill, 9.0, color.gamma_multiply(0.15));
        clip.galley(pill.center() - galley.size() / 2.0, galley, color);
        x = pill.right() + 5.0;
    }
    let parent = row.path.parent().unwrap_or(row.path).to_string_lossy();
    let parent_left = if below { x + 3.0 } else { left };
    let faint = DIM.gamma_multiply(0.9);
    let galley = painter.layout_job(truncated(
        &parent,
        11.5,
        faint,
        (right - parent_left).max(0.0),
    ));
    painter.galley(pos2(parent_left, rect.top() + 24.0), galley, faint);
    for (cell, (text, color)) in cells.iter().zip(&row.cells) {
        let galley = painter.layout_job(truncated(text, 13.0, *color, cell.width()));
        let at = pos2(
            cell.right() - galley.size().x,
            cell.center().y - galley.size().y / 2.0,
        );
        painter.galley(at, galley, *color);
    }

    let reveal = reveal_button(ui, rect, id.with("reveal"));
    let toggled = toggle
        .on_hover_ui(|ui| {
            ui.set_max_width(520.0);
            ui.label(row.path.display().to_string());
            verdict_tooltip(ui, row.verdict, &row.used_by);
            for (text, color) in row.tags.iter().chain(&row.cells) {
                if text.chars().count() > 16 {
                    ui.colored_label(*color, text);
                }
            }
        })
        .clicked();
    if reveal {
        Some(Hit::Reveal)
    } else {
        toggled.then_some(Hit::Toggle)
    }
}

pub(super) fn checkbox(ui: &egui::Ui, center: egui::Pos2, check: Check, focused: bool) {
    let painter = ui.painter();
    let rect = Rect::from_center_size(center, vec2(CHECK, CHECK));
    match check {
        Check::On => {
            painter.rect_filled(rect, 4.0, TEAL);
            let mark = [(-4.0, 0.0), (-1.0, 3.5), (4.5, -3.5)].map(|(x, y)| center + vec2(x, y));
            let stroke = Stroke::new(2.0_f32, PANEL);
            painter.line_segment([mark[0], mark[1]], stroke);
            painter.line_segment([mark[1], mark[2]], stroke);
        }
        Check::Off => {
            painter.rect_stroke(rect, 4.0, Stroke::new(1.5_f32, DIM));
        }
        Check::Locked => {
            painter.rect_stroke(rect, 4.0, Stroke::new(1.0_f32, BORDER));
        }
    }
    if focused {
        painter.rect_stroke(rect.expand(3.0), 6.0, Stroke::new(1.0_f32, Color32::WHITE));
    }
}

fn reveal_button(ui: &egui::Ui, row: Rect, id: egui::Id) -> bool {
    let rect = Rect::from_center_size(
        pos2(row.right() - MARGIN - REVEAL_WIDTH / 2.0, row.center().y),
        vec2(REVEAL_WIDTH, 26.0),
    );
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), REVEAL_HELP)
    });
    let hot = response.hovered() || response.has_focus();
    let (fill, color) = if hot { (BORDER, TEXT) } else { (RAISED, DIM) };
    ui.painter().rect_filled(rect, RADIUS, fill);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        "Tampilkan",
        FontId::proportional(12.5),
        color,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(REVEAL_HELP)
        .clicked()
}

/// Kepala kelompok yang bisa dibuka-tutup; `true` bila diklik.
pub(super) fn group_row(
    ui: &egui::Ui,
    rect: Rect,
    id: egui::Id,
    open: bool,
    title: &str,
    detail: &str,
) -> bool {
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::CollapsingHeader,
            ui.is_enabled(),
            open,
            title,
        )
    });
    hover_fill(ui, rect);
    let painter = ui.painter();
    let c = pos2(rect.left() + MARGIN + 6.0, rect.center().y);
    let triangle = if open {
        [(-5.0, -3.0), (5.0, -3.0), (0.0, 4.0)]
    } else {
        [(-3.0, -5.0), (4.0, 0.0), (-3.0, 5.0)]
    };
    painter.add(egui::Shape::convex_polygon(
        triangle.map(|(x, y)| c + vec2(x, y)).to_vec(),
        if response.has_focus() { TEAL } else { DIM },
        Stroke::NONE,
    ));
    let detail = painter.layout_no_wrap(detail.into(), FontId::proportional(13.0), DIM);
    let left = rect.left() + MARGIN + 20.0;
    let right = rect.right() - MARGIN - detail.size().x;
    let galley = painter.layout_job(truncated(title, 14.0, TEXT, (right - left - GAP).max(40.0)));
    let y = |galley: &egui::Galley| rect.center().y - galley.size().y / 2.0;
    painter.galley(pos2(left, y(&galley)), galley, TEXT);
    painter.galley(pos2(right, y(&detail)), detail, DIM);
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(title)
        .clicked()
}

/// Tulisan di tengah area kosong.
pub(super) fn placeholder(ui: &mut egui::Ui, text: &str) {
    let area = ui.available_rect_before_wrap();
    ui.painter().rect_filled(area, RADIUS, PANEL);
    ui.centered_and_justified(|ui| {
        ui.label(egui::RichText::new(text).color(DIM));
    });
}
