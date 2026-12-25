//! The mods' menu: the mods in their order, first to last, each on or off,
//! with what the chosen one is under the list. The order is a priority
//! list: for each texture, the first mod that is on and has one wins it.
//!
//! Right (or a click on the arrow) opens a mod's page: the options its
//! script declared, and for a mod with a native plugin, whether its native
//! code may run. Allowing that, or turning on a mod that needs it, asks
//! first.
//!
//! It knows nothing of mods itself: it is given the rows and says what was
//! asked ([`Asked`]).

use crate::{style, Steps};

/// One mod, as the menu shows it.
#[derive(Clone, Debug, Default)]
pub struct Row {
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub on: bool,
    pub textures: usize,
    /// `.dds` files in it that aren't used.
    pub skipped: usize,
    /// Of its textures, how many it is the first to have.
    pub winning: usize,
    pub problems: Vec<String>,
    /// Its native plugin's file and whether it may run: `None` without one.
    pub native: Option<(String, Native)>,
    /// Whether the rest of it works without its plugin.
    pub native_optional: bool,
    pub script: bool,
    /// Why its script stopped, if it did.
    pub script_error: Option<String>,
    pub options: Vec<OptionRow>,
}

impl Row {
    /// On, but nothing of it used: its native code isn't allowed and it
    /// doesn't work without.
    pub fn held(&self) -> bool {
        self.on && !self.native_optional && self.native.as_ref().is_some_and(|(_, n)| *n != Native::Allowed)
    }
}

/// Whether a mod's native code may run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Native {
    Allowed,
    NotAllowed,
    /// Allowed once, but the file has changed since.
    Changed,
}

/// An option a mod's script declared.
#[derive(Clone, Debug, PartialEq)]
pub struct OptionRow {
    pub label: String,
    pub help: String,
    pub control: Control,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Toggle(bool),
    /// The choices, and which is in force.
    Choice(Vec<String>, usize),
    Slider { min: f64, max: f64, step: f64, value: f64 },
}

/// An option's new value.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Set {
    Bool(bool),
    Choice(usize),
    Number(f64),
}

/// What the player asked for this frame.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Asked {
    Toggle(usize),
    /// Move the mod `by` places (negative: up, so it wins more).
    Move(usize, isize),
    Dump(bool),
    OpenFolder,
    /// Let the mod's native code run, as its file is now; and turn the mod
    /// on with it.
    AllowNative { at: usize, turn_on: bool },
    RevokeNative(usize),
    /// The mod's `option`th option.
    SetOption { at: usize, option: usize, set: Set },
    /// Put the staged changes to the order in force, or take them back.
    Apply,
    Undo,
}

#[derive(Clone, Copy, PartialEq)]
enum Item {
    Mod(usize),
    Apply,
    Undo,
    Dump,
    Folder,
    Close,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Page {
    List,
    /// A mod's own page.
    Mod(usize),
    /// Asking before a mod's native code is let run: `turn_on` if this
    /// came from turning the mod on.
    Confirm { at: usize, turn_on: bool, from_page: bool },
}

/// How tall the part under the list is: the chosen mod's details, and the
/// keys.
const DETAILS: f32 = 250.0;
/// Steps across a slider's range when its option says none.
const SLIDER_STEPS: f64 = 20.0;

pub struct ModsMenu {
    chosen: usize,
    first: usize,
    /// The wheel since it last scrolled the list, and whether it has since
    /// the keys last moved the choice (see `Menu`'s).
    wheel: f32,
    scrolled: bool,
    page: Page,
    /// The chosen row on a mod's page or the question.
    on_page: usize,
}

impl Default for ModsMenu {
    fn default() -> ModsMenu {
        ModsMenu { chosen: 0, first: 0, wheel: 0.0, scrolled: false, page: Page::List, on_page: 0 }
    }
}

impl ModsMenu {
    pub fn new() -> ModsMenu {
        ModsMenu::default()
    }

    /// Draws the menu, filling `ui`, and does what `steps` ask. Returns what
    /// was asked of the mods, and whether the menu is to close. `pending`:
    /// the rows have changes in them not applied yet (Apply and Undo show).
    pub fn ui(&mut self, ui: &mut egui::Ui, rows: &[Row], dumping: bool, pending: bool, steps: Steps) -> (Option<Asked>, bool) {
        // A mod that went away while its page was open.
        if let Page::Mod(at) | Page::Confirm { at, .. } = self.page {
            if at >= rows.len() {
                self.page = Page::List;
            }
        }
        style::paper(ui.painter(), ui.max_rect());
        let mut result = (None, steps.mods);
        egui::Frame::NONE.inner_margin(egui::Margin::symmetric(28, 18)).show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            result = match self.page {
                Page::List => self.list(ui, rows, dumping, pending, steps),
                Page::Mod(at) => self.mod_page(ui, at, &rows[at], steps),
                Page::Confirm { at, turn_on, from_page } => self.confirm(ui, at, &rows[at], turn_on, from_page, steps),
            };
        });
        if steps.mods {
            result.1 = true;
        }
        result
    }

    fn list(&mut self, ui: &mut egui::Ui, rows: &[Row], dumping: bool, pending: bool, steps: Steps) -> (Option<Asked>, bool) {
        let mut items: Vec<Item> = (0..rows.len()).map(Item::Mod).collect();
        if pending {
            items.extend([Item::Apply, Item::Undo]);
        }
        items.extend([Item::Dump, Item::Folder, Item::Close]);
        let count = items.len();
        let mut close = steps.back;
        let mut asked = None;
        self.chosen = self.chosen.min(count - 1);
        if steps.down {
            self.chosen = (self.chosen + 1) % count;
        }
        if steps.up {
            self.chosen = (self.chosen + count - 1) % count;
        }
        if let Item::Mod(at) = items[self.chosen] {
            if steps.raise && at > 0 {
                asked = Some(Asked::Move(at, -1));
                self.chosen -= 1;
            } else if steps.lower && at + 1 < rows.len() {
                asked = Some(Asked::Move(at, 1));
                self.chosen += 1;
            }
        }

        style::title(ui, "MODS");
        style::heading(ui, "LOAD ORDER");
        if rows.is_empty() {
            style::paragraph(ui, "No mods yet. Put a mod's folder in the mods folder beside the game; it shows here at once.", 15.0, false);
        }
        // As many mods as fit above the tools and the details, from the
        // first that keeps the chosen one in sight.
        let room = ui.available_height() - style::HEADING - (3.0 + 2.0 * pending as u8 as f32) * style::ROW_STEP - DETAILS;
        let fit = ((room / style::ROW_STEP).floor() as usize).max(1);
        if steps.up || steps.down {
            self.scrolled = false;
        }
        self.wheel += ui.input(|input| input.smooth_scroll_delta.y);
        while self.wheel >= crate::WHEEL_NOTCH {
            self.wheel -= crate::WHEEL_NOTCH;
            self.first = self.first.saturating_sub(1);
            self.scrolled = true;
        }
        while self.wheel <= -crate::WHEEL_NOTCH {
            self.wheel += crate::WHEEL_NOTCH;
            self.first += 1;
            self.scrolled = true;
        }
        if let (Item::Mod(at), false) = (items[self.chosen], self.scrolled) {
            self.first = self.first.min(at).max((at + 1).saturating_sub(fit));
        }
        self.first = self.first.min(rows.len().saturating_sub(fit));
        let (top, right) = (ui.cursor().top(), ui.max_rect().right());
        let shown = self.first..(self.first + fit).min(rows.len());
        for at in shown.clone() {
            let row = &rows[at];
            let chosen = items[self.chosen] == Item::Mod(at);
            let marks = if row.native.is_some() { "    (native code)" } else { "" };
            let label = format!("{}    {}{marks}", at + 1, row.name);
            let response = style::toggle(ui, &label, row.on, chosen, !row.held());
            if response.clicked() || (chosen && steps.accept) {
                asked = self.toggle(at, row);
            }
            if chosen && steps.right {
                self.page = Page::Mod(at);
                self.on_page = 0;
            }
        }
        if shown.start > 0 || shown.end < rows.len() {
            let beside = egui::Rect::from_min_max(egui::pos2(right + 8.0, top + 4.0), egui::pos2(right + 12.0, ui.cursor().top() - 4.0));
            style::scroll_bar(ui.painter(), beside, shown.start as f32 / rows.len() as f32, shown.end as f32 / rows.len() as f32);
        }

        if pending {
            ui.add_space(8.0);
            let chosen = items[self.chosen] == Item::Apply;
            if style::action(ui, "Apply changes", chosen).clicked() || (chosen && steps.accept) {
                asked = Some(Asked::Apply);
            }
            let chosen = items[self.chosen] == Item::Undo;
            if style::action(ui, "Undo changes", chosen).clicked() || (chosen && steps.accept) {
                asked = Some(Asked::Undo);
            }
        }
        style::heading(ui, "TOOLS");
        let chosen = items[self.chosen] == Item::Dump;
        let response = style::toggle(ui, "Dump textures", dumping, chosen, true);
        if response.clicked() || (chosen && (steps.accept || steps.left || steps.right)) {
            asked = Some(Asked::Dump(!dumping));
        }
        let chosen = items[self.chosen] == Item::Folder;
        if style::action(ui, "Open mods folder", chosen).clicked() || (chosen && steps.accept) {
            asked = Some(Asked::OpenFolder);
        }
        let chosen = items[self.chosen] == Item::Close;
        if style::action(ui, "Close", chosen).clicked() || (chosen && steps.accept) {
            close = true;
        }

        ui.add_space((ui.available_height() - DETAILS).max(8.0));
        match items[self.chosen] {
            Item::Mod(at) => details(ui, &rows[at]),
            Item::Dump => {
                style::strip(ui, "DUMP TEXTURES");
                ui.add_space(6.0);
                style::paragraph(ui, "Every texture the game loads from now on is written to mods/_dumped textures, under the name a mod's replacement for it needs.", 15.0, false);
            }
            _ => {}
        }
        let mut notes = vec![("ENTER  ON / OFF      \u{2192}  MOD PAGE      SHIFT + \u{2191}\u{2193}  MOVE      F2  CLOSE".to_owned(), false)];
        if pending {
            notes.insert(0, ("NOT APPLIED YET        APPLY CHANGES OR UNDO CHANGES".to_owned(), true));
        }
        ui.add_space((ui.available_height() - style::notes_height(notes.len())).max(0.0));
        style::notes(ui, &notes);
        (asked, close)
    }

    /// Turning the `at`th mod on or off: a mod whose native code isn't
    /// allowed is asked about first.
    fn toggle(&mut self, at: usize, row: &Row) -> Option<Asked> {
        let asks = !row.on && row.native.as_ref().is_some_and(|(_, n)| *n != Native::Allowed);
        if asks {
            // Nothing yet: the question decides.
            self.page = Page::Confirm { at, turn_on: true, from_page: false };
            self.on_page = 0;
            return None;
        }
        Some(Asked::Toggle(at))
    }

    fn mod_page(&mut self, ui: &mut egui::Ui, at: usize, row: &Row, steps: Steps) -> (Option<Asked>, bool) {
        let count = row.options.len() + usize::from(row.native.is_some()) + 1;
        self.on_page = self.on_page.min(count - 1);
        if steps.down {
            self.on_page = (self.on_page + 1) % count;
        }
        if steps.up {
            self.on_page = (self.on_page + count - 1) % count;
        }
        let mut asked = None;
        let back = |menu: &mut ModsMenu| {
            menu.page = Page::List;
            menu.chosen = at;
        };

        style::title(ui, "MODS");
        style::heading(ui, &row.name.to_uppercase());
        if row.options.is_empty() {
            let said = if row.script && (!row.on || row.held()) { "Its options show while it is on." } else { "This mod has no options." };
            style::paragraph(ui, said, 15.0, false);
        }
        for (i, option) in row.options.iter().enumerate() {
            let chosen = self.on_page == i;
            let direction = i32::from(chosen && steps.right) - i32::from(chosen && steps.left);
            let set = match &option.control {
                Control::Toggle(on) => {
                    let response = style::toggle(ui, &option.label, *on, chosen, true);
                    (response.clicked() || (chosen && (steps.accept || direction != 0))).then_some(Set::Bool(!on))
                }
                Control::Choice(choices, now) => {
                    let names: Vec<&str> = choices.iter().map(String::as_str).collect();
                    let (_, pointed) = style::choice(ui, &option.label, &names, &[], *now, chosen, true);
                    let len = choices.len();
                    let to = match (pointed, direction) {
                        (Some(to), _) => Some(to),
                        (None, 0) if chosen && steps.accept => Some((now + 1) % len),
                        (None, 0) => None,
                        (None, d) => Some((*now as i32 + d).clamp(0, len as i32 - 1) as usize),
                    };
                    to.filter(|to| to != now).map(Set::Choice)
                }
                Control::Slider { min, max, step, value } => {
                    let share = ((value - min) / (max - min)) as f32;
                    let (_, pointed) = style::slider(ui, &option.label, share, &shown_number(*value, *step), chosen, true);
                    let step = if *step > 0.0 { *step } else { (max - min) / SLIDER_STEPS };
                    let to = match pointed {
                        Some(share) => Some(min + ((share as f64 * (max - min)) / step).round() * step),
                        None if direction != 0 => Some(min + (((value - min) / step).round() + direction as f64) * step),
                        None => None,
                    };
                    to.map(|to| to.clamp(*min, *max)).filter(|to| (to - value).abs() > 1e-9).map(Set::Number)
                }
            };
            if let Some(set) = set {
                asked = Some(Asked::SetOption { at, option: i, set });
            }
        }
        if let Some((_, native)) = &row.native {
            style::heading(ui, "NATIVE CODE");
            let i = row.options.len();
            let chosen = self.on_page == i;
            let allowed = *native == Native::Allowed;
            let response = style::toggle(ui, "Allow native code", allowed, chosen, true);
            if response.clicked() || (chosen && (steps.accept || steps.left || steps.right)) {
                if allowed {
                    asked = Some(Asked::RevokeNative(at));
                } else {
                    self.page = Page::Confirm { at, turn_on: false, from_page: true };
                    self.on_page = 0;
                }
            }
        }
        ui.add_space(16.0);
        let chosen = self.on_page == count - 1;
        if style::action(ui, "Back", chosen).clicked() || (chosen && steps.accept) || steps.back {
            back(self);
        }

        ui.add_space((ui.available_height() - DETAILS).max(8.0));
        let native_row = row.native.is_some() && self.on_page == row.options.len();
        if let Some(option) = row.options.get(self.on_page) {
            style::strip(ui, &option.label.to_uppercase());
            ui.add_space(6.0);
            if !option.help.is_empty() {
                style::paragraph(ui, &option.help, 14.0, false);
            }
        } else if let (true, Some((file, native))) = (native_row, &row.native) {
            style::strip(ui, "NATIVE CODE");
            ui.add_space(6.0);
            let said = match native {
                Native::Allowed => format!("{file} may run, as the file is now. If it changes, you're asked again."),
                Native::NotAllowed => format!("{file} doesn't run."),
                Native::Changed => format!("{file} has changed since you allowed it, so it doesn't run until you allow it again."),
            };
            style::paragraph(ui, &said, 14.0, *native == Native::Changed);
        } else {
            details(ui, row);
        }
        if let Some(error) = &row.script_error {
            style::paragraph(ui, &format!("Its script stopped: {error}"), 14.0, true);
        }
        ui.add_space((ui.available_height() - style::notes_height(1)).max(0.0));
        style::notes(ui, &[("\u{2190}\u{2192}  CHANGE      ENTER  SET      ESC  BACK      F2  CLOSE".to_owned(), false)]);
        (asked, false)
    }

    fn confirm(&mut self, ui: &mut egui::Ui, at: usize, row: &Row, turn_on: bool, from_page: bool, steps: Steps) -> (Option<Asked>, bool) {
        #[derive(Clone, Copy, PartialEq)]
        enum Answer {
            Allow,
            Without,
            Cancel,
        }
        let mut answers = vec![Answer::Allow];
        if turn_on && row.native_optional {
            answers.push(Answer::Without);
        }
        answers.push(Answer::Cancel);
        let count = answers.len();
        self.on_page = self.on_page.min(count - 1);
        if steps.down {
            self.on_page = (self.on_page + 1) % count;
        }
        if steps.up {
            self.on_page = (self.on_page + count - 1) % count;
        }
        let file = row.native.as_ref().map(|(file, _)| file.as_str()).unwrap_or_default();
        let changed = row.native.as_ref().is_some_and(|(_, n)| *n == Native::Changed);

        style::title(ui, "MODS");
        style::heading(ui, "NATIVE CODE");
        let by = if row.author.is_empty() { String::new() } else { format!(" by {}", row.author) };
        style::paragraph(ui, &format!("{}{by} comes with native code: {file}.", row.name), 16.0, false);
        if changed {
            style::paragraph(ui, "The file has changed since you allowed it.", 16.0, true);
        }
        ui.add_space(6.0);
        style::paragraph(ui, "Native code runs as part of the game and can do anything on your PC that a program you run can. Only allow it if you trust where the mod came from.", 15.0, true);
        if !row.native_optional {
            style::paragraph(ui, "The mod doesn't work without it.", 15.0, false);
        }
        ui.add_space(12.0);
        let mut picked = None;
        for (i, answer) in answers.iter().enumerate() {
            let label = match answer {
                Answer::Allow if turn_on => "Allow and turn on",
                Answer::Allow => "Allow",
                Answer::Without => "Turn on without it",
                Answer::Cancel => "Cancel",
            };
            let chosen = self.on_page == i;
            if style::action(ui, label, chosen).clicked() || (chosen && steps.accept) {
                picked = Some(*answer);
            }
        }
        if steps.back {
            picked = Some(Answer::Cancel);
        }
        let asked = match picked {
            Some(Answer::Allow) => Some(Asked::AllowNative { at, turn_on }),
            Some(Answer::Without) => Some(Asked::Toggle(at)),
            _ => None,
        };
        if picked.is_some() {
            self.page = if from_page { Page::Mod(at) } else { Page::List };
            self.on_page = if from_page { row.options.len() } else { 0 };
            self.chosen = at;
        }
        ui.add_space((ui.available_height() - style::notes_height(1)).max(0.0));
        style::notes(ui, &[("ENTER  CHOOSE      ESC  CANCEL".to_owned(), false)]);
        (asked, false)
    }
}

/// A slider's value, to as many places as its step has.
fn shown_number(value: f64, step: f64) -> String {
    let places = if step >= 1.0 { 0 } else { (-step.log10()).ceil().clamp(0.0, 4.0) as usize };
    format!("{value:.places$}")
}

/// What the chosen mod is: under the list.
fn details(ui: &mut egui::Ui, row: &Row) {
    style::strip(ui, &row.name.to_uppercase());
    ui.add_space(6.0);
    let by: Vec<String> = [(!row.version.is_empty()).then(|| format!("Version {}", row.version)), (!row.author.is_empty()).then(|| format!("by {}", row.author))]
        .into_iter()
        .flatten()
        .collect();
    if !by.is_empty() {
        style::paragraph(ui, &by.join("    "), 15.0, false);
    }
    if !row.description.is_empty() {
        style::paragraph(ui, &row.description, 14.0, false);
    }
    ui.add_space(4.0);
    let textures = |n: usize| if n == 1 { "1 texture".to_owned() } else { format!("{n} textures") };
    let used = match (row.on, row.textures) {
        (_, 0) => None,
        (false, n) => Some(format!("{}. Off.", textures(n))),
        (true, n) if row.winning == n => Some(format!("{}, all in use.", textures(n))),
        (true, n) => Some(format!("{}, {} in use: the rest are had from mods above it.", textures(n), row.winning)),
    };
    let code = match (row.script, &row.native) {
        (true, Some(_)) => Some("A script and native code."),
        (true, None) => Some("A script."),
        (false, Some(_)) => Some("Native code."),
        (false, None) => None,
    };
    let line: Vec<String> = [used, code.map(str::to_owned)].into_iter().flatten().collect();
    style::paragraph(ui, &if line.is_empty() { "Nothing in it.".to_owned() } else { line.join("    ") }, 14.0, false);
    if row.skipped > 0 {
        style::paragraph(ui, &format!("{} files not used: not named by a texture's hash, or a second file for one.", row.skipped), 14.0, false);
    }
    if row.held() {
        style::paragraph(ui, "Its native code isn't allowed, so nothing of it is used. Allow it on the mod's page (\u{2192}).", 14.0, true);
    }
    if let Some(error) = &row.script_error {
        style::paragraph(ui, &format!("Its script stopped: {error}"), 14.0, true);
    }
    for problem in &row.problems {
        style::paragraph(ui, problem, 14.0, true);
    }
}
