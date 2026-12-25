//! The look of NieR:Automata's own menus: warm paper, dark brown ink, flat
//! bars with a square marker, thin ruled lines, wide-spaced capitals.
//!
//! Everything is painted by hand on egui's painter. egui's stock widgets
//! have their own idea of what a button looks like.

use egui::epaint::text::{LayoutJob, TextFormat};
use egui::{pos2, vec2, Align2, Color32, CornerRadius, FontId, Painter, Rect, Response, Sense, Stroke, StrokeKind, Ui};
use std::sync::Arc;

/// The paper the menus are printed on, and its faint grid.
pub const PAPER: Color32 = Color32::from_rgb(209, 205, 183);
pub const GRID: Color32 = Color32::from_rgb(202, 198, 176);
/// A menu entry's bar.
pub const BAR: Color32 = Color32::from_rgb(180, 175, 154);
/// The ink: text, lines, and a selected entry's bar.
pub const INK: Color32 = Color32::from_rgb(69, 65, 56);
/// Text on a selected entry.
pub const LIGHT: Color32 = Color32::from_rgb(218, 212, 187);
/// The game's red, for what needs attention.
pub const ALERT: Color32 = Color32::from_rgb(205, 102, 77);

pub const ROW: f32 = 34.0;
/// The room under each entry's bar.
const ROW_GAP: f32 = 4.0;
/// How tall an entry is, gap and all, and a section's heading.
pub const ROW_STEP: f32 = ROW + ROW_GAP;
pub const HEADING: f32 = 14.0 + 22.0 + 6.0;
/// How much of the ink an entry that means nothing just now keeps.
const FADED: f32 = 0.4;
const GRID_STEP: f32 = 6.0;

/// Uses a system font close to the game's (a light, open sans), if the
/// machine has one; egui's own otherwise.
pub fn install_fonts(ctx: &egui::Context) {
    let candidates = [r"C:\Windows\Fonts\segoeui.ttf", r"C:\Windows\Fonts\arial.ttf"];
    let Some(bytes) = candidates.iter().find_map(|path| std::fs::read(path).ok()) else { return };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("menu".to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
    fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "menu".to_owned());
    ctx.set_fonts(fonts);
}

/// Text with the game's wide letter spacing, laid out ready to paint.
fn spaced(painter: &Painter, text: &str, size: f32, spacing: f32, color: Color32) -> Arc<egui::Galley> {
    let format = TextFormat { font_id: FontId::proportional(size), extra_letter_spacing: spacing, color, ..Default::default() };
    painter.layout_job(LayoutJob::single_section(text.to_owned(), format))
}

/// Paints the paper and its grid over `rect`.
pub fn paper(painter: &Painter, rect: Rect) {
    painter.rect_filled(rect, CornerRadius::ZERO, PAPER);
    let stroke = Stroke::new(1.0, GRID);
    let mut x = rect.left();
    while x < rect.right() {
        painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], stroke);
        x += GRID_STEP;
    }
    let mut y = rect.top();
    while y < rect.bottom() {
        painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], stroke);
        y += GRID_STEP;
    }
}

/// The menu's title: large spaced capitals over a ruled line with the
/// game's row of small squares.
/// A bar beside a list that doesn't all fit: the whole of `rect` is the
/// list, and the part of it from `from` to `to` (shares of its length) is
/// what is shown.
pub fn scroll_bar(painter: &Painter, rect: Rect, from: f32, to: f32) {
    painter.rect_filled(rect, CornerRadius::ZERO, BAR);
    let shown = Rect::from_min_max(
        egui::pos2(rect.left(), rect.top() + rect.height() * from.clamp(0.0, 1.0)),
        egui::pos2(rect.right(), rect.top() + rect.height() * to.clamp(0.0, 1.0)),
    );
    painter.rect_filled(shown, CornerRadius::ZERO, INK);
}

pub fn title(ui: &mut Ui, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 58.0), Sense::hover());
    let painter = ui.painter();
    let galley = spaced(painter, text, 30.0, 6.0, INK);
    // The game sets its titles with a soft shadow, down and to the right.
    let shadow = spaced(painter, text, 30.0, 6.0, Color32::from_rgba_unmultiplied(69, 65, 56, 60));
    painter.galley(rect.left_top() + vec2(3.0, 5.0), shadow, INK);
    painter.galley(rect.left_top() + vec2(0.0, 2.0), galley, INK);
    let y = rect.bottom() - 8.0;
    painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.5, INK));
    for i in 0..3 {
        let x = rect.left() + i as f32 * 9.0;
        painter.rect_filled(Rect::from_min_size(pos2(x, y + 4.0), vec2(5.0, 5.0)), CornerRadius::ZERO, INK);
    }
}

/// A section heading: small spaced capitals.
pub fn heading(ui: &mut Ui, text: &str) {
    ui.add_space(14.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let painter = ui.painter();
    let galley = spaced(painter, text, 13.0, 3.0, INK);
    painter.galley(rect.left_top() + vec2(2.0, 2.0), galley, INK);
    let y = rect.bottom() - 1.0;
    painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.0, INK));
    ui.add_space(6.0);
}

/// One menu entry's bar with its marker and label: dark when it is the one
/// `chosen` with the keys, or the pointer is on it, and its ink faded when
/// it isn't `enabled` (it means nothing as the other settings stand).
/// Returns the bar, the response, and the colour to paint on it with.
fn entry(ui: &mut Ui, label: &str, sense: Sense, chosen: bool, enabled: bool) -> (Rect, Response, Color32) {
    let sense = if enabled { sense } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), sense);
    ui.add_space(ROW_GAP);
    let selected = chosen || response.hovered() || response.dragged();
    let (bar, ink) = if selected { (INK, LIGHT) } else { (BAR, INK) };
    let ink = if enabled { ink } else { ink.gamma_multiply(FADED) };
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::ZERO, bar);
    if selected {
        // The game's selected entries carry a thin line above and below.
        for y in [rect.top() - 3.0, rect.bottom() + 2.0] {
            painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(1.0, INK));
        }
    }
    painter.rect_filled(Rect::from_center_size(pos2(rect.left() + 17.0, rect.center().y), vec2(11.0, 11.0)), CornerRadius::ZERO, ink);
    painter.text(pos2(rect.left() + 34.0, rect.center().y), Align2::LEFT_CENTER, label, FontId::proportional(16.0), ink);
    (rect, response, ink)
}

/// An entry that is on or off, showing which. Clicking anywhere on it is
/// reported by the response; flipping it is the caller's business.
pub fn toggle(ui: &mut Ui, label: &str, on: bool, chosen: bool, enabled: bool) -> Response {
    let (rect, response, ink) = entry(ui, label, Sense::click(), chosen, enabled);
    let painter = ui.painter();
    // ON and OFF side by side, the one in force in a box.
    let mut x = rect.right() - 14.0;
    for (text, active) in [("OFF", !on), ("ON", on)] {
        let cell = Rect::from_min_max(pos2(x - 52.0, rect.top() + 6.0), pos2(x, rect.bottom() - 6.0));
        if active {
            painter.rect_stroke(cell, CornerRadius::ZERO, Stroke::new(1.5, ink), StrokeKind::Inside);
        }
        let color = if active { ink } else { ink.gamma_multiply(0.45) };
        painter.text(cell.center(), Align2::CENTER_CENTER, text, FontId::proportional(14.0), color);
        x -= 58.0;
    }
    response
}

/// An entry that is one of a few things, all shown side by side, the one
/// in force (`at`) in a box. Returns the response and, if the pointer has
/// just picked one, which.
/// `can` says which options can be had here; the others are drawn faint.
pub fn choice(ui: &mut Ui, label: &str, options: &[&str], can: &[bool], at: usize, chosen: bool, enabled: bool) -> (Response, Option<usize>) {
    let (rect, response, ink) = entry(ui, label, Sense::click(), chosen, enabled);
    let painter = ui.painter();
    let clicked = response.clicked().then(|| response.interact_pointer_pos()).flatten();
    let mut pointed = None;
    // More than fit in a row: the one in force between two arrows, which
    // step through the others.
    if options.len() > 4 {
        let cell = Rect::from_min_max(pos2(rect.right() - 14.0 - 4.0 * 82.0 + 6.0, rect.top() + 6.0), pos2(rect.right() - 14.0, rect.bottom() - 6.0));
        painter.rect_stroke(cell, CornerRadius::ZERO, Stroke::new(1.5, ink), StrokeKind::Inside);
        painter.text(cell.center(), Align2::CENTER_CENTER, options[at.min(options.len() - 1)], FontId::proportional(14.0), ink);
        painter.text(cell.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, "\u{25C0}", FontId::proportional(13.0), ink.gamma_multiply(if at > 0 { 1.0 } else { 0.3 }));
        painter.text(cell.right_center() - vec2(12.0, 0.0), Align2::RIGHT_CENTER, "\u{25B6}", FontId::proportional(13.0), ink.gamma_multiply(if at + 1 < options.len() { 1.0 } else { 0.3 }));
        if let Some(pointer) = clicked.filter(|pointer| cell.expand2(vec2(3.0, 6.0)).contains(*pointer)) {
            pointed = Some(if pointer.x < cell.center().x { at.saturating_sub(1) } else { (at + 1).min(options.len() - 1) });
        }
        return (response, pointed);
    }
    // Fewer than four share the room four take, so that every row's
    // options end where the others' do and long words fit.
    let pitch = 4.0 * 82.0 / options.len() as f32;
    let mut x = rect.right() - 14.0;
    for (i, text) in options.iter().enumerate().rev() {
        let cell = Rect::from_min_max(pos2(x - pitch + 6.0, rect.top() + 6.0), pos2(x, rect.bottom() - 6.0));
        if i == at {
            painter.rect_stroke(cell, CornerRadius::ZERO, Stroke::new(1.5, ink), StrokeKind::Inside);
        }
        let color = match (i == at, can.get(i).copied().unwrap_or(true)) {
            (true, _) => ink,
            (false, true) => ink.gamma_multiply(0.45),
            (false, false) => ink.gamma_multiply(0.15),
        };
        painter.text(cell.center(), Align2::CENTER_CENTER, *text, FontId::proportional(14.0), color);
        if clicked.is_some_and(|pointer| cell.expand2(vec2(3.0, 6.0)).contains(pointer)) {
            pointed = Some(i);
        }
        x -= pitch;
    }
    (response, pointed)
}

/// An entry with an amount: a ruled track with a square handle, and the
/// amount in words at the right. `share` is where the handle stands, 0 to 1.
/// Returns the response and, if the pointer is setting it, the share it
/// points at.
pub fn slider(ui: &mut Ui, label: &str, share: f32, shown: &str, chosen: bool, enabled: bool) -> (Response, Option<f32>) {
    let (rect, response, ink) = entry(ui, label, Sense::click_and_drag(), chosen, enabled);
    let track = Rect::from_min_max(pos2(rect.left() + rect.width() * 0.46, rect.center().y), pos2(rect.right() - 92.0, rect.center().y));
    let pointed = response.interact_pointer_pos().map(|pointer| ((pointer.x - track.left()) / track.width()).clamp(0.0, 1.0));
    let painter = ui.painter();
    painter.line_segment([track.left_center(), track.right_center()], Stroke::new(1.5, ink));
    for end in [track.left(), track.right()] {
        painter.line_segment([pos2(end, track.center().y - 4.0), pos2(end, track.center().y + 4.0)], Stroke::new(1.5, ink));
    }
    let handle = pos2(track.left() + pointed.unwrap_or(share).clamp(0.0, 1.0) * track.width(), track.center().y);
    painter.rect_filled(Rect::from_center_size(handle, vec2(11.0, 17.0)), CornerRadius::ZERO, ink);
    painter.text(pos2(rect.right() - 14.0, rect.center().y), Align2::RIGHT_CENTER, shown, FontId::proportional(14.0), ink);
    (response, pointed)
}

/// An entry that does something when chosen.
pub fn action(ui: &mut Ui, label: &str, chosen: bool) -> Response {
    entry(ui, label, Sense::click(), chosen, true).1
}

/// Lines at the bottom of the menu, each with whether it is a warning (in
/// the game's red).
pub fn notes(ui: &mut Ui, lines: &[(String, bool)]) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), notes_height(lines.len())), Sense::hover());
    let painter = ui.painter();
    painter.line_segment([rect.left_top(), rect.right_top()], Stroke::new(1.0, INK));
    for (i, (line, alert)) in lines.iter().enumerate() {
        let at = pos2(rect.left() + 2.0, rect.top() + 8.0 + 22.0 * i as f32);
        painter.text(at, Align2::LEFT_TOP, line, FontId::proportional(14.0), if *alert { ALERT } else { INK });
    }
}

/// Text wrapped to the width of `ui`, in ink or (`alert`) the game's red.
pub fn paragraph(ui: &mut Ui, text: &str, size: f32, alert: bool) {
    let color = if alert { ALERT } else { INK };
    let galley = ui.painter().layout(text.to_owned(), FontId::proportional(size), color, ui.available_width() - 4.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), galley.size().y + 4.0), Sense::hover());
    ui.painter().galley(rect.left_top() + vec2(2.0, 2.0), galley, color);
}

pub fn notes_height(lines: usize) -> f32 {
    if lines == 0 { 0.0 } else { 8.0 + 22.0 * lines as f32 }
}

/// The dark strip with spaced capitals that heads one of the game's info
/// boxes, the width of `ui`.
pub fn strip(ui: &mut Ui, text: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::ZERO, INK);
    let galley = spaced(painter, text, 13.0, 3.0, LIGHT);
    painter.galley(rect.left_top() + vec2(12.0, 6.0), galley, LIGHT);
}

/// A one-line notice in the game's style: a dark strip with spaced capitals.
/// For telling whoever is playing that the menu exists and how to open it.
pub fn notice(painter: &Painter, at: egui::Pos2, text: &str) {
    let galley = spaced(painter, text, 13.0, 3.0, LIGHT);
    let rect = Rect::from_min_size(at, galley.size() + vec2(40.0, 14.0));
    painter.rect_filled(rect, CornerRadius::ZERO, INK);
    painter.rect_filled(Rect::from_center_size(pos2(rect.left() + 14.0, rect.center().y), vec2(8.0, 8.0)), CornerRadius::ZERO, LIGHT);
    painter.galley(rect.left_top() + vec2(28.0, 7.0), galley, LIGHT);
}

/// A [`notice`] whose top right corner is `at`.
pub fn corner_notice(painter: &Painter, at: egui::Pos2, text: &str) {
    let width = spaced(painter, text, 13.0, 3.0, LIGHT).size().x + 40.0;
    notice(painter, at - vec2(width, 0.0), text);
}
