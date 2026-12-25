//! Panels that mods put on the screen: where the mod wants them, holding
//! what the mod wants, in the menus' own style ([`crate::style`]).
//!
//! A panel is placed by an [`Anchor`] (a corner, an edge's middle, or the
//! centre) and an offset from it towards the middle of the screen, in
//! points on a screen 900 points tall. It is as wide as the mod says and as
//! tall as what is in it. Its items are laid out top to bottom.
//!
//! The arrow keys (or the pad) work the panel that has the focus: up and
//! down choose among what can be changed, left and right change it, accept
//! flips a switch or presses a button. The pointer works every panel.
//! [`ui`] gives back what was changed.

use crate::style;
use egui::{pos2, vec2, Color32, CornerRadius, FontId, Rect, Sense, Stroke};

/// Where a panel is pinned.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Anchor {
    #[default]
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    BottomRight,
}

impl Anchor {
    pub fn parse(text: &str) -> Option<Anchor> {
        Some(match text.to_ascii_lowercase().replace(['-', ' '], "_").as_str() {
            "top_left" => Anchor::TopLeft,
            "top" => Anchor::Top,
            "top_right" => Anchor::TopRight,
            "left" => Anchor::Left,
            "center" | "centre" | "middle" => Anchor::Center,
            "right" => Anchor::Right,
            "bottom_left" => Anchor::BottomLeft,
            "bottom" => Anchor::Bottom,
            "bottom_right" => Anchor::BottomRight,
            _ => return None,
        })
    }

    /// Where on the screen it is, as shares of the width and height, and
    /// which way an offset from it goes (towards the middle).
    fn place(self) -> ((f32, f32), (f32, f32)) {
        match self {
            Anchor::TopLeft => ((0.0, 0.0), (1.0, 1.0)),
            Anchor::Top => ((0.5, 0.0), (1.0, 1.0)),
            Anchor::TopRight => ((1.0, 0.0), (-1.0, 1.0)),
            Anchor::Left => ((0.0, 0.5), (1.0, 1.0)),
            Anchor::Center => ((0.5, 0.5), (1.0, 1.0)),
            Anchor::Right => ((1.0, 0.5), (-1.0, 1.0)),
            Anchor::BottomLeft => ((0.0, 1.0), (1.0, -1.0)),
            Anchor::Bottom => ((0.5, 1.0), (1.0, -1.0)),
            Anchor::BottomRight => ((1.0, 1.0), (-1.0, -1.0)),
        }
    }
}

/// What a panel holds, top to bottom.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// Large spaced capitals over a ruled line.
    Title(String),
    /// Small spaced capitals over a thin line.
    Heading(String),
    /// Text wrapped to the panel's width; `size` in points, in the game's
    /// red if `alert`.
    Text { text: String, size: f32, alert: bool },
    /// Keys and what they do, side by side on one line: ("W A S D", "MOVE").
    Keys(Vec<(String, String)>),
    Toggle { id: String, label: String, on: bool, enabled: bool },
    /// `unit` follows the amount ("°", "%", " M").
    Slider { id: String, label: String, min: f64, max: f64, step: f64, value: f64, unit: String, enabled: bool },
    Choice { id: String, label: String, choices: Vec<String>, at: usize, enabled: bool },
    Button { id: String, label: String, enabled: bool },
    /// Room, in points.
    Space(f32),
}

impl Item {
    /// Its id, if it is one the player can change or press.
    pub fn id(&self) -> Option<&str> {
        match self {
            Item::Toggle { id, enabled: true, .. } | Item::Slider { id, enabled: true, .. } | Item::Choice { id, enabled: true, .. } | Item::Button { id, enabled: true, .. } => Some(id),
            _ => None,
        }
    }
}

/// How a panel looks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Look {
    /// The menus' paper.
    #[default]
    Paper,
    /// A dark strip, light ink: for a bar of key hints.
    Dark,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Panel {
    pub id: String,
    pub anchor: Anchor,
    /// From the anchor towards the middle of the screen, in points.
    pub offset: (f32, f32),
    pub width: f32,
    pub look: Look,
    pub items: Vec<Item>,
}

/// What the player did on a panel.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Toggle(bool),
    Slider(f64),
    /// The choice's index.
    Choice(usize),
    Pressed,
}

/// The inner margin.
const PAD: f32 = 16.0;

/// Lays out and draws `panel` on a screen `screen` points large. `chosen`
/// is the item the keys are on (an index into the items that have an
/// [`Item::id`]; kept by the caller), `steps` what the keys did this frame
/// if this panel has the focus. Returns the changes, each by its item's
/// id, and where the panel is. A change is also made to `panel` itself, so
/// it shows at once.
pub fn ui(ui: &mut egui::Ui, screen: egui::Vec2, panel: &mut Panel, chosen: &mut usize, steps: Option<crate::Steps>) -> (Vec<(String, Change)>, Rect) {
    let mut changes = Vec::new();
    let ids: Vec<usize> = panel.items.iter().enumerate().filter(|(_, item)| item.id().is_some()).map(|(at, _)| at).collect();
    if let Some(steps) = steps.filter(|_| !ids.is_empty()) {
        if steps.down {
            *chosen = (*chosen + 1) % ids.len();
        }
        if steps.up {
            *chosen = (*chosen + ids.len() - 1) % ids.len();
        }
    }
    *chosen = (*chosen).min(ids.len().saturating_sub(1));
    let chosen_item = steps.and(ids.get(*chosen).copied());
    // The keys' change to the chosen item.
    if let (Some(steps), Some(at)) = (steps, chosen_item) {
        let by = steps.right as i32 - steps.left as i32;
        if let Some(change) = keyed(&panel.items[at], by, steps.accept) {
            apply(&mut panel.items[at], &change);
            changes.push((panel.items[at].id().unwrap_or_default().to_owned(), change));
        }
    }

    let width = panel.width.clamp(80.0, screen.x);
    let height = height_of(ui, panel, width);
    let ((sx, sy), (dx, dy)) = panel.anchor.place();
    let mut corner = pos2(screen.x * sx + panel.offset.0 * dx, screen.y * sy + panel.offset.1 * dy);
    // The anchor is the panel's own matching corner (or middle).
    corner.x -= width * sx;
    corner.y -= height * sy;
    let corner = pos2(corner.x.clamp(0.0, (screen.x - width).max(0.0)), corner.y.clamp(0.0, (screen.y - height).max(0.0)));
    let rect = Rect::from_min_size(corner, vec2(width, height));
    match panel.look {
        Look::Paper => {
            style::paper(ui.painter(), rect);
            ui.painter().rect_stroke(rect, CornerRadius::ZERO, Stroke::new(1.5, style::INK), egui::StrokeKind::Inside);
        }
        Look::Dark => {
            ui.painter().rect_filled(rect, CornerRadius::ZERO, style::INK.gamma_multiply(0.92));
        }
    }
    let mut inside = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(PAD)).id_salt(("panel", &panel.id)));
    inside.spacing_mut().item_spacing = vec2(0.0, 0.0);
    let ink = if panel.look == Look::Dark { style::LIGHT } else { style::INK };
    let mut pointed = Vec::new();
    for (at, item) in panel.items.iter().enumerate() {
        let is_chosen = chosen_item == Some(at);
        if let Some(change) = draw(&mut inside, item, is_chosen, ink) {
            pointed.push((at, change));
        }
    }
    for (at, change) in pointed {
        if let Some(i) = ids.iter().position(|i| *i == at) {
            *chosen = i;
        }
        apply(&mut panel.items[at], &change);
        changes.push((panel.items[at].id().unwrap_or_default().to_owned(), change));
    }
    (changes, rect)
}

/// How tall a panel comes out, `width` wide.
fn height_of(ui: &egui::Ui, panel: &Panel, width: f32) -> f32 {
    let inner = width - 2.0 * PAD;
    let text_height = |text: &str, size: f32| ui.painter().layout(text.to_owned(), FontId::proportional(size), Color32::WHITE, inner - 4.0).size().y + 4.0;
    2.0 * PAD
        + panel
            .items
            .iter()
            .map(|item| match item {
                Item::Title(_) => 58.0,
                Item::Heading(_) => style::HEADING,
                Item::Text { text, size, .. } => text_height(text, *size),
                Item::Keys(_) => 26.0,
                Item::Toggle { .. } | Item::Slider { .. } | Item::Choice { .. } | Item::Button { .. } => style::ROW_STEP,
                Item::Space(room) => *room,
            })
            .sum::<f32>()
}

/// The change the keys make to `item`: `by` left (-1) or right (+1), or
/// accept.
fn keyed(item: &Item, by: i32, accept: bool) -> Option<Change> {
    match item {
        Item::Toggle { on, .. } if by != 0 || accept => Some(Change::Toggle(!on)),
        Item::Slider { min, max, step, value, .. } if by != 0 => {
            let step = if *step > 0.0 { *step } else { (max - min) / 20.0 };
            let next = (value + step * by as f64).clamp(*min, *max);
            (next != *value).then_some(Change::Slider(next))
        }
        Item::Choice { choices, at, .. } if by != 0 && !choices.is_empty() => {
            let next = (*at as i32 + by).clamp(0, choices.len() as i32 - 1) as usize;
            (next != *at).then_some(Change::Choice(next))
        }
        Item::Button { .. } if accept => Some(Change::Pressed),
        _ => None,
    }
}

fn apply(item: &mut Item, change: &Change) {
    match (item, change) {
        (Item::Toggle { on, .. }, Change::Toggle(now)) => *on = *now,
        (Item::Slider { value, .. }, Change::Slider(now)) => *value = *now,
        (Item::Choice { at, .. }, Change::Choice(now)) => *at = *now,
        _ => {}
    }
}

/// Draws one item; gives what the pointer did to it.
fn draw(ui: &mut egui::Ui, item: &Item, chosen: bool, ink: Color32) -> Option<Change> {
    match item {
        Item::Title(text) => {
            style::title(ui, text);
            None
        }
        Item::Heading(text) => {
            style::heading(ui, text);
            None
        }
        Item::Text { text, size, alert } => {
            let color = if *alert { style::ALERT } else { ink };
            let galley = ui.painter().layout(text.clone(), FontId::proportional(*size), color, ui.available_width() - 4.0);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), galley.size().y + 4.0), Sense::hover());
            ui.painter().galley(rect.left_top() + vec2(2.0, 2.0), galley, color);
            None
        }
        Item::Keys(keys) => {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
            let painter = ui.painter();
            let mut x = rect.left();
            for (key, what) in keys {
                // The key in a box, what it does beside it.
                let galley = painter.layout_no_wrap(key.clone(), FontId::proportional(13.0), ink);
                let cell = Rect::from_min_size(pos2(x, rect.top() + 2.0), vec2(galley.size().x + 14.0, 22.0));
                painter.rect_stroke(cell, CornerRadius::ZERO, Stroke::new(1.2, ink), egui::StrokeKind::Inside);
                painter.galley(pos2(cell.left() + 7.0, cell.center().y - galley.size().y / 2.0), galley, ink);
                x = cell.right() + 8.0;
                let label = painter.layout_no_wrap(what.clone(), FontId::proportional(13.0), ink);
                painter.galley(pos2(x, cell.center().y - label.size().y / 2.0), label.clone(), ink);
                x += label.size().x + 26.0;
            }
            None
        }
        Item::Toggle { label, on, enabled, .. } => style::toggle(ui, label, *on, chosen, *enabled).clicked().then_some(Change::Toggle(!on)),
        Item::Slider { label, min, max, step, value, unit, enabled, .. } => {
            let share = if max > min { ((value - min) / (max - min)) as f32 } else { 0.0 };
            let (_, pointed) = style::slider(ui, label, share, &format!("{}{unit}", shown(*value, *step)), chosen, *enabled);
            pointed.and_then(|share| {
                let raw = min + (max - min) * share as f64;
                let snapped = if *step > 0.0 { (min + ((raw - min) / step).round() * step).clamp(*min, *max) } else { raw };
                (snapped != *value).then_some(Change::Slider(snapped))
            })
        }
        Item::Choice { label, choices, at, enabled, .. } => {
            let options: Vec<&str> = choices.iter().map(String::as_str).collect();
            let (_, pointed) = style::choice(ui, label, &options, &[], *at, chosen, *enabled);
            pointed.filter(|i| i != at).map(Change::Choice)
        }
        Item::Button { label, enabled, .. } => {
            if !enabled {
                return None;
            }
            style::action(ui, label, chosen).clicked().then_some(Change::Pressed)
        }
        Item::Space(room) => {
            ui.add_space(*room);
            None
        }
    }
}

/// A slider's amount in words: whole numbers when its step is whole.
pub fn shown(value: f64, step: f64) -> String {
    if step >= 1.0 && step.fract() == 0.0 {
        format!("{value:.0}")
    } else if step >= 0.1 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    }
}

/// The pointer the mods' panels are worked with, where the game shows none.
pub fn pointer(painter: &egui::Painter, at: egui::Pos2) {
    let points = vec![at, at + vec2(0.0, 18.0), at + vec2(5.0, 13.5), at + vec2(12.0, 13.0)];
    painter.add(egui::Shape::convex_polygon(points, style::LIGHT, Stroke::new(1.5, style::INK)));
}
