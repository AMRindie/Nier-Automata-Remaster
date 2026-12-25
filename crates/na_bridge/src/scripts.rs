//! The mods' code, in the game: each mod's Lua script (`na_script`) and
//! native plugin ([`crate::plugins`]), run once a frame on the thread that
//! presents, before the bridge's own work at `Present`.
//!
//! What to run is [`crate::mods::runnable`]: the mods in use, in their
//! order. When the mods change ([`crate::mods::generation`]), mods turned
//! off are stopped, mods turned on are started, and a mod whose code has
//! changed on disk is started again, its options as the player left them.
//!
//! What they put over the remaster's settings is in force while they run
//! ([`in_force`]), a mod higher in the order winning, and is never written
//! to the player's settings file. Their notices are drawn by the menu's
//! overlay ([`notices`]).

use crate::mods::Runnable;
use crate::plugins::Plugin;
use na_config::Settings;
use na_menu::mods::{Control, OptionRow, Set};
use na_script::{About, Frame, Kind, Script, Value};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

struct Running {
    about: Runnable,
    /// Of its code's files, to see them change.
    stamp: u64,
    script: Option<Script>,
    plugin: Option<Plugin>,
    /// Why its script or plugin couldn't start, or stopped.
    error: Option<String>,
}

impl Running {
    fn start(about: Runnable, frame: &Frame) -> Running {
        let stamp = code_stamp(&about);
        let mut error = None;
        let script = about.script.as_ref().and_then(|entry| {
            let saved = na_mods::option_values(about.dir.parent().unwrap_or(&about.dir), &about.folder);
            let started = Script::start(About {
                name: about.name.clone(),
                folder: about.folder.clone(),
                version: about.version.clone(),
                dir: about.dir.clone(),
                entry: entry.clone(),
                saved,
                key_down,
                frame: frame.clone(),
            });
            started.map_err(|e| error = Some(e)).ok()
        });
        let plugin = about.native.as_ref().and_then(|path| {
            let loaded = Plugin::load(path, frame.clone());
            loaded.map_err(|e| error = Some(format!("native code: {e}"))).ok()
        });
        match &error {
            Some(e) => log!("mod {}: {e}", about.name),
            None => log!("mod {}: started{}{}", about.name, if script.is_some() { ", script" } else { "" }, if plugin.is_some() { ", native code" } else { "" }),
        }
        let mut running = Running { about, stamp, script, plugin, error };
        running.flush();
        running
    }

    fn stop(mut self) {
        let mut lines = self.script.take().map(Script::stop).unwrap_or_default();
        lines.extend(self.plugin.take().map(Plugin::stop).unwrap_or_default());
        for line in lines {
            log!("mod {}: {line}", self.about.name);
        }
        log!("mod {}: stopped", self.about.name);
    }

    /// Logs what it said, and notes a script that stopped.
    fn flush(&mut self) {
        let mut lines = self.script.as_mut().map(Script::take_log).unwrap_or_default();
        lines.extend(self.plugin.as_mut().map(Plugin::take_log).unwrap_or_default());
        for line in lines {
            log!("mod {}: {line}", self.about.name);
        }
        if self.error.is_none() {
            self.error = self.script.as_ref().and_then(|s| s.error()).map(str::to_owned);
        }
    }

    /// What its script and plugin ask of the game's world, together.
    fn world_ask(&mut self) -> na_script::WorldAsk {
        let asks = [self.script.as_mut().map(Script::world_ask), self.plugin.as_mut().map(Plugin::world_ask)];
        let mut ask = na_script::WorldAsk::default();
        for one in asks.into_iter().flatten() {
            ask.pause |= one.pause;
            ask.speed = one.speed.or(ask.speed);
            ask.steps = ask.steps.saturating_add(one.steps);
        }
        ask
    }

    fn overrides(&self) -> Vec<(String, String)> {
        let mut all = self.plugin.as_ref().map(Plugin::overrides).unwrap_or_default();
        all.extend(self.script.as_ref().map(Script::overrides).unwrap_or_default());
        all
    }
}

struct Scripts {
    generation: u64,
    running: Vec<Running>,
    started: Instant,
    last: Option<Instant>,
    frame: u64,
    /// The settings in force, by the settings file's keys: what scripts
    /// read, and the keys they may set.
    settings: Arc<HashMap<String, String>>,
    settings_of: Option<Settings>,
    /// Every mod's overrides together, a higher mod's last.
    overrides: Vec<(String, String)>,
}

static STATE: Mutex<Option<Scripts>> = Mutex::new(None);
/// The mods' panels and wishes for the input, by mod folder, a higher mod's
/// first: as the last frame left them, for the menus to draw.
static SCREENS: Mutex<Vec<(String, na_script::Screen)>> = Mutex::new(Vec::new());
/// The mouse as the menus last read it, for the scripts.
static MOUSE: Mutex<na_script::Mouse> = Mutex::new(na_script::Mouse { x: 0.0, y: 0.0, dx: 0.0, dy: 0.0, wheel: 0.0, left: false, right: false, middle: false, on_panel: false });
/// A photo asked for and not taken yet.
static PHOTO: AtomicBool = AtomicBool::new(false);
/// The grade the first mod in the order asks for.
static GRADE: Mutex<Option<na_script::Grade>> = Mutex::new(None);
/// Set when the overrides change, until the bridge has put them in force.
static CHANGED: AtomicBool = AtomicBool::new(false);
/// Whether keys reach the scripts: the game in front, no menu of ours open.
static KEYS_LIVE: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut Scripts) -> R) -> R {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let scripts = guard.get_or_insert_with(|| Scripts {
        generation: 0,
        running: Vec::new(),
        started: Instant::now(),
        last: None,
        frame: 0,
        settings: Arc::new(settings_map(&Settings::default())),
        settings_of: None,
        overrides: Vec::new(),
    });
    f(scripts)
}

fn settings_map(settings: &Settings) -> HashMap<String, String> {
    settings
        .to_text()
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .collect()
}

/// Of the files a mod's code is: every `.lua` in its folder, and its
/// plugin.
fn code_stamp(about: &Runnable) -> u64 {
    fn walk(dir: &Path, hasher: &mut std::collections::hash_map::DefaultHasher) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, hasher);
            } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lua")) {
                file(&path, hasher);
            }
        }
    }
    fn file(path: &Path, hasher: &mut std::collections::hash_map::DefaultHasher) {
        path.hash(hasher);
        if let Ok(meta) = std::fs::metadata(path) {
            meta.len().hash(hasher);
            meta.modified().ok().hash(hasher);
        }
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    if about.script.is_some() {
        walk(&about.dir, &mut hasher);
    }
    if let Some(native) = &about.native {
        file(native, &mut hasher);
    }
    hasher.finish()
}

impl Scripts {
    fn frame_info(&mut self, dt: f64) -> Frame {
        let (fps, latency) = crate::pace::shown().map_or((None, None), |(fps, latency)| (Some(fps as f64), latency.map(f64::from)));
        let world = na_script::World { can_pause: crate::pause::works(), paused: crate::pause::paused(), speed: crate::pause::speed() as f64 };
        let mouse = *MOUSE.lock().unwrap_or_else(|e| e.into_inner());
        Frame { dt, time: self.started.elapsed().as_secs_f64(), frame: self.frame, fps, latency, settings: self.settings.clone(), world, mouse, camera: crate::camera::current() }
    }

    /// Starts and stops mods to match what is in use.
    fn sync(&mut self) {
        let wanted = crate::mods::runnable();
        let frame = self.frame_info(0.0);
        let mut kept = Vec::new();
        for running in self.running.drain(..) {
            match wanted.iter().find(|w| w.folder == running.about.folder) {
                Some(w) if *w == running.about && code_stamp(w) == running.stamp => kept.push(running),
                _ => running.stop(),
            }
        }
        self.running = wanted
            .into_iter()
            .map(|w| match kept.iter().position(|r| r.about.folder == w.folder) {
                Some(at) => kept.swap_remove(at),
                None => Running::start(w, &frame),
            })
            .collect();
        self.merge();
    }

    /// Puts every mod's overrides together: the first mod's last, so that
    /// it wins.
    fn merge(&mut self) {
        let mut all: Vec<(String, String)> = Vec::new();
        for running in self.running.iter().rev() {
            for (key, value) in running.overrides() {
                match all.iter_mut().find(|(k, _)| *k == key) {
                    Some(entry) => entry.1 = value,
                    None => all.push((key, value)),
                }
            }
        }
        if all != self.overrides {
            log!("mods: settings put over the player's: {all:?}");
            self.overrides = all;
            CHANGED.store(true, Ordering::Release);
        }
    }
}

/// Once a frame, from the `Present` hook.
pub fn frame() {
    with(|scripts| {
        let now = Instant::now();
        let dt = scripts.last.replace(now).map_or(0.0, |last| (now - last).as_secs_f64());
        scripts.frame += 1;
        let generation = crate::mods::generation();
        if generation != scripts.generation {
            scripts.generation = generation;
            scripts.sync();
        }
        if scripts.running.is_empty() {
            // (A mod turned off lets the world go, and the camera.)
            crate::pause::set_mod(false);
            crate::pause::set_speed(1.0);
            crate::camera::set(None);
            crate::hud::set_hidden(false);
            *GRADE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            SCREENS.lock().unwrap_or_else(|e| e.into_inner()).clear();
            return;
        }
        let frame = scripts.frame_info(dt);
        // The world: paused while any mod asks, at the speed the first in
        // the player's order asks for.
        let (mut pause, mut speed, mut steps) = (false, None, 0u32);
        // The picture: the camera of the first in the order that sets one.
        let (mut camera, mut hide_hud, mut photo, mut screens, mut grade) = (None, false, false, Vec::new(), None);
        for running in &mut scripts.running {
            if let Some(script) = &mut running.script {
                script.frame(frame.clone());
            }
            if let Some(plugin) = &mut running.plugin {
                plugin.frame(&frame);
            }
            running.flush();
            let ask = running.world_ask();
            pause |= ask.pause;
            speed = speed.or(ask.speed);
            steps = steps.saturating_add(ask.steps);
            if let Some(script) = &mut running.script {
                let view = script.view_ask();
                camera = camera.or(view.camera);
                grade = grade.or(view.grade);
                hide_hud |= view.hide_hud;
                photo |= view.photo;
                screens.push((running.about.folder.clone(), script.screen()));
            }
        }
        crate::camera::set(camera);
        crate::hud::set_hidden(hide_hud);
        *GRADE.lock().unwrap_or_else(|e| e.into_inner()) = grade;
        if photo {
            PHOTO.store(true, Ordering::Release);
        }
        *SCREENS.lock().unwrap_or_else(|e| e.into_inner()) = screens;
        crate::pause::set_mod(pause);
        crate::pause::set_speed(speed.unwrap_or(1.0) as f32);
        if steps > 0 {
            crate::pause::step(steps);
        }
        scripts.merge();
    });
}

/// Whether the overrides changed since this was last asked.
pub fn take_changed() -> bool {
    CHANGED.swap(false, Ordering::AcqRel)
}

/// `settings` with what the mods put over them.
pub fn in_force(settings: &Settings) -> Settings {
    with(|scripts| {
        let mut text = settings.to_text();
        for (key, value) in &scripts.overrides {
            text.push_str(&format!("{key} = {value}\n"));
        }
        let result = if scripts.overrides.is_empty() { *settings } else { Settings::parse(&text) };
        if scripts.settings_of != Some(result) {
            scripts.settings_of = Some(result);
            scripts.settings = Arc::new(settings_map(&result));
        }
        result
    })
}

/// A mod's options and why its code stopped, for its page in the menu.
pub fn page(folder: &str) -> (Vec<OptionRow>, Option<String>) {
    with(|scripts| {
        let Some(running) = scripts.running.iter().find(|r| r.about.folder == folder) else { return (Vec::new(), None) };
        let options = running.script.as_ref().map(Script::options).unwrap_or_default();
        let rows = options
            .into_iter()
            .map(|option| OptionRow {
                label: option.label,
                help: option.help,
                control: match (option.kind, option.value) {
                    (Kind::Toggle, Value::Bool(on)) => Control::Toggle(on),
                    (Kind::Choice(choices), value) => {
                        let at = choices.iter().position(|c| *c == value.to_text()).unwrap_or(0);
                        Control::Choice(choices, at)
                    }
                    (Kind::Slider { min, max, step }, Value::Number(value)) => Control::Slider { min, max, step, value },
                    (_, value) => Control::Choice(vec![value.to_text()], 0),
                },
            })
            .collect();
        (rows, running.error.clone())
    })
}

/// The player set a mod's option on its page: the script is told, and the
/// value saved.
pub fn set_option(folder: &str, option: usize, set: Set) {
    let mods_dir = crate::mods::dir();
    with(|scripts| {
        let Some(running) = scripts.running.iter_mut().find(|r| r.about.folder == folder) else { return };
        let Some(script) = running.script.as_mut() else { return };
        let Some(declared) = script.options().into_iter().nth(option) else { return };
        let value = match (set, &declared.kind) {
            (Set::Bool(on), _) => Value::Bool(on),
            (Set::Choice(at), Kind::Choice(choices)) => match choices.get(at) {
                Some(choice) => Value::Text(choice.clone()),
                None => return,
            },
            (Set::Number(n), _) => Value::Number(n),
            _ => return,
        };
        if script.set_option(&declared.id, value) {
            if let Err(e) = na_mods::save_option_values(&mods_dir, folder, &script.values()) {
                log!("mod {}: couldn't save its options ({e})", running.about.name);
            }
        }
        running.flush();
        scripts.merge();
    });
}

/// The mods' panels, by mod folder, a higher mod's first.
pub fn screens() -> Vec<(String, na_script::Screen)> {
    SCREENS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The player changed something on a mod's panel.
pub fn panel_changed(folder: &str, panel: &str, id: &str, change: na_menu::panel::Change) {
    with(|scripts| {
        let Some(running) = scripts.running.iter_mut().find(|r| r.about.folder == folder) else { return };
        if let Some(script) = running.script.as_mut() {
            script.panel_changed(panel, id, change);
            // (What it showed, as changed, at once.)
            if let Some(entry) = SCREENS.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().find(|(f, _)| f == folder) {
                entry.1 = script.screen();
            }
        }
        running.flush();
        scripts.merge();
    });
}

/// The mouse, for the scripts (the menus read it).
pub fn set_mouse(mouse: na_script::Mouse) {
    *MOUSE.lock().unwrap_or_else(|e| e.into_inner()) = mouse;
}

/// Whether a photo was asked for; it is then the caller's to take.
pub fn take_photo() -> bool {
    PHOTO.swap(false, Ordering::AcqRel)
}

/// The grade a mod asks for the picture.
pub fn grade() -> Option<na_script::Grade> {
    *GRADE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The notices the mods are showing.
pub fn notices() -> Vec<String> {
    with(|scripts| {
        scripts
            .running
            .iter()
            .flat_map(|r| r.plugin.as_ref().map(Plugin::notices).unwrap_or_default().into_iter().chain(r.script.as_ref().map(Script::notices).unwrap_or_default()))
            .collect()
    })
}

pub fn set_keys_live(live: bool) {
    KEYS_LIVE.store(live, Ordering::Relaxed);
}

/// Whether a key is down, by the name scripts give it.
fn key_down(name: &str) -> bool {
    if !KEYS_LIVE.load(Ordering::Relaxed) {
        return false;
    }
    virtual_key(name).is_some_and(|key| unsafe { GetAsyncKeyState(key) } < 0)
}

/// Windows' number for a key named as `mods/MODDING.md` lists them.
fn virtual_key(name: &str) -> Option<i32> {
    let bytes = name.as_bytes();
    if bytes.len() == 1 && (bytes[0].is_ascii_uppercase() || bytes[0].is_ascii_digit()) {
        return Some(bytes[0] as i32);
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<i32>().ok()).filter(|n| (1..=24).contains(n)) {
        return Some(0x6f + n);
    }
    if let Some(n) = name.strip_prefix("NUM").and_then(|n| n.parse::<i32>().ok()).filter(|n| (0..=9).contains(n)) {
        return Some(0x60 + n);
    }
    Some(match name {
        "SHIFT" => 0x10,
        "CTRL" | "CONTROL" => 0x11,
        "ALT" => 0x12,
        "SPACE" => 0x20,
        "ENTER" | "RETURN" => 0x0d,
        "ESCAPE" | "ESC" => 0x1b,
        "TAB" => 0x09,
        "BACKSPACE" => 0x08,
        "LEFT" => 0x25,
        "UP" => 0x26,
        "RIGHT" => 0x27,
        "DOWN" => 0x28,
        "INSERT" => 0x2d,
        "DELETE" => 0x2e,
        "HOME" => 0x24,
        "END" => 0x23,
        "PAGEUP" => 0x21,
        "PAGEDOWN" => 0x22,
        "." | ">" | "PERIOD" => 0xbe,
        "," | "<" | "COMMA" => 0xbc,
        "-" | "MINUS" => 0xbd,
        "=" | "+" | "PLUS" => 0xbb,
        "/" | "SLASH" => 0xbf,
        ";" | "SEMICOLON" => 0xba,
        "'" | "QUOTE" => 0xde,
        "[" => 0xdb,
        "]" => 0xdd,
        "`" | "GRAVE" => 0xc0,
        "MOUSE1" => 0x01,
        "MOUSE2" => 0x02,
        "MOUSE3" => 0x04,
        "MOUSE4" => 0x05,
        "MOUSE5" => 0x06,
        _ => return None,
    })
}
