//! # na_script — the mods' Lua
//!
//! A mod's `script` (in its `mod.json`) is Luau: Lua 5.1 with a few
//! additions, the Lua Roblox uses. Each mod's script runs in a sandbox of
//! its own:
//!
//! * Lua's safe libraries only: no files, no programs, no loading of
//!   binaries. `require` loads other scripts of the same mod, nothing else.
//! * No call into it may take longer than [`CALL_LIMIT`] (the frame waits
//!   for it), nor may it hold more than [`MEMORY_LIMIT`].
//! * An error stops that script, and says why in the mods' menu; the game,
//!   the other mods and the rest of the mod go on.
//!
//! What it can do to the game is the `remaster` table (see `mods/MODDING.md`
//! for modders): be told of each frame, declare options that show on the
//! mod's page in the F2 menu, read the remaster's settings and override
//! them while the mod is on (never in the player's settings file), show
//! notices, read keys, log.

use mlua::{Function, Lua, Table, Variadic, VmState};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The version of the `remaster` table, `remaster.api`: counted up when
/// something is added to it.
pub const API: u32 = 2;
/// How long one call into a script may take: its start, or one event.
pub const CALL_LIMIT: Duration = Duration::from_millis(100);
/// How long the script's first run (declaring its options) may take.
pub const START_LIMIT: Duration = Duration::from_secs(1);
pub const MEMORY_LIMIT: usize = 64 << 20;
/// The events a script can be told of with `remaster.on`.
pub const EVENTS: [&str; 4] = ["frame", "option", "stop", "ui"];
/// How many panels one mod may show.
pub const MOST_PANELS: usize = 16;

/// An option's value, or what a script sets a setting to.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Text(String),
    Number(f64),
}

impl Value {
    /// As the settings file and the options' file write it.
    pub fn to_text(&self) -> String {
        match self {
            Value::Bool(on) => (if *on { "on" } else { "off" }).to_owned(),
            Value::Text(text) => text.clone(),
            Value::Number(n) => format!("{n}"),
        }
    }
}

/// What kind of option, and what it can be.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Toggle,
    Choice(Vec<String>),
    Slider { min: f64, max: f64, step: f64 },
}

impl Kind {
    /// `text` as a value of this kind, if it is one.
    pub fn read(&self, text: &str) -> Option<Value> {
        let text = text.trim();
        match self {
            Kind::Toggle => match text.to_ascii_lowercase().as_str() {
                "on" | "true" | "yes" | "1" => Some(Value::Bool(true)),
                "off" | "false" | "no" | "0" => Some(Value::Bool(false)),
                _ => None,
            },
            Kind::Choice(choices) => choices.iter().find(|c| c.eq_ignore_ascii_case(text)).map(|c| Value::Text(c.clone())),
            Kind::Slider { min, max, .. } => text.parse::<f64>().ok().filter(|n| n.is_finite()).map(|n| Value::Number(n.clamp(*min, *max))),
        }
    }

    /// Whether `value` is one this kind can be (sliders are clamped).
    fn fit(&self, value: Value) -> Option<Value> {
        match (self, value) {
            (Kind::Toggle, Value::Bool(on)) => Some(Value::Bool(on)),
            (Kind::Slider { min, max, .. }, Value::Number(n)) if n.is_finite() => Some(Value::Number(n.clamp(*min, *max))),
            (kind, value) => kind.read(&value.to_text()),
        }
    }
}

/// An option a script declared: shown on its mod's page in the F2 menu.
#[derive(Clone, Debug, PartialEq)]
pub struct Opt {
    pub id: String,
    pub label: String,
    pub help: String,
    pub kind: Kind,
    pub value: Value,
}

/// What the game is like this frame, as the scripts are told.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    /// Seconds since the last frame.
    pub dt: f64,
    /// Seconds since the game started, and frames.
    pub time: f64,
    pub frame: u64,
    pub fps: Option<f64>,
    /// Milliseconds, as the menus show it.
    pub latency: Option<f64>,
    /// The remaster's settings in force (every mod's overrides in), by the
    /// settings file's keys. Only these keys can be set.
    pub settings: Arc<HashMap<String, String>>,
    pub world: World,
    /// The mouse, while the mod has the input ([`Script::screen`]).
    pub mouse: Mouse,
    /// The game's camera as it was drawn last, if it was.
    pub camera: Option<Pose>,
}

/// A camera: where it is (metres, the game's world), which way it looks
/// (degrees: `yaw` 0 looks along +z and 90 along +x, `pitch` up from level,
/// `roll` clockwise), and its field of view from top to bottom (degrees).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pose {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f64,
    pub pitch: f64,
    pub roll: f64,
    pub fov: f64,
}

/// What a mod asks of the picture: the camera put where it says (none: the
/// game's own), the game's HUD hidden, a photo taken (once), the picture's
/// colours graded.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ViewAsk {
    pub camera: Option<Pose>,
    pub hide_hud: bool,
    pub photo: bool,
    pub grade: Option<Grade>,
}

/// The filters a grade may lay over the picture, by the names scripts use.
pub const FILTERS: [&str; 12] = ["none", "black_white", "sepia", "cinematic", "noir", "faded", "vintage", "cold", "warm", "bleach_bypass", "cross_process", "yorha"];

/// The finished picture's colours, graded (each at its neutral value
/// changes nothing): `brightness` in stops, `temperature` and `tint` -1 to
/// 1 (warm, magenta), `saturation` and `contrast` 1 as they are, `fade`
/// (lifted blacks), `vignette`, `grain`, `sharpen`, `chromatic` (colour
/// fringes) 0 to 1, `letterbox` the picture's width over its height (0:
/// none), `filter` an index into [`FILTERS`] laid over at `strength`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grade {
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub temperature: f32,
    pub tint: f32,
    pub fade: f32,
    pub vignette: f32,
    pub grain: f32,
    pub sharpen: f32,
    pub chromatic: f32,
    pub letterbox: f32,
    pub filter: u32,
    pub strength: f32,
}

impl Default for Grade {
    fn default() -> Grade {
        Grade { brightness: 0.0, contrast: 1.0, saturation: 1.0, temperature: 0.0, tint: 0.0, fade: 0.0, vignette: 0.0, grain: 0.0, sharpen: 0.0, chromatic: 0.0, letterbox: 0.0, filter: 0, strength: 1.0 }
    }
}

/// A filter's index by its name: "Black & White", "black_white" and
/// "black white" are one.
pub fn filter_index(name: &str) -> Option<u32> {
    let key: String = name.to_ascii_lowercase().replace('&', " ").split_whitespace().collect::<Vec<_>>().join("_").replace("__", "_");
    let key = match key.as_str() {
        "bw" | "b_w" | "black_and_white" | "black_white" | "monochrome" => "black_white",
        "faded_film" => "faded",
        "bleach" => "bleach_bypass",
        "cross" => "cross_process",
        other => other,
    };
    FILTERS.iter().position(|f| *f == key).map(|at| at as u32)
}

/// The mouse this frame: where the pointer is (in the panels' points), how
/// far it moved and the wheel turned since the last frame, and its buttons.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mouse {
    pub x: f64,
    pub y: f64,
    pub dx: f64,
    pub dy: f64,
    pub wheel: f64,
    pub left: bool,
    pub right: bool,
    pub middle: bool,
    /// Whether the pointer is on a panel: what the mouse does there is the
    /// panel's (the wheel is then not told).
    pub on_panel: bool,
}

/// What a mod wants of the screen and the input: its panels, which has the
/// keys, and whether the game is kept from the input meanwhile.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Screen {
    pub panels: Vec<na_menu::panel::Panel>,
    pub focus: Option<String>,
    pub capture: bool,
}

/// The game's world: whether it can be paused, is, and how fast it goes.
#[derive(Clone, Debug, Default)]
pub struct World {
    pub can_pause: bool,
    pub paused: bool,
    pub speed: f64,
}

/// What a mod asks of the game's world: to stand still, to go at a speed
/// (none: as the game goes), to move on by some frames while it stands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorldAsk {
    pub pause: bool,
    pub speed: Option<f64>,
    pub steps: u32,
}

/// A mod's script, to be started.
pub struct About {
    pub name: String,
    pub folder: String,
    pub version: String,
    /// The mod's folder: `require` loads from it.
    pub dir: PathBuf,
    pub entry: PathBuf,
    /// The options' values the player last set.
    pub saved: Vec<(String, String)>,
    /// Whether a key is down, by name ("F6", "A", "SHIFT"): false whenever
    /// the game isn't the window in front or a menu of ours is open.
    pub key_down: fn(&str) -> bool,
    pub frame: Frame,
}

/// What the script's calls into Rust share: everything the host reads
/// back.
struct Shared {
    dir: PathBuf,
    /// While the script's first run lasts: options are declared then.
    loading: bool,
    options: Vec<Opt>,
    saved: HashMap<String, String>,
    overrides: Vec<(String, String)>,
    /// Text, and the time it is shown until.
    notices: Vec<(String, f64)>,
    log: Vec<String>,
    frame: Frame,
    world: WorldAsk,
    screen: Screen,
    view: ViewAsk,
    key_down: fn(&str) -> bool,
    /// When the call under way started, and how long it may take.
    call: Option<(Instant, Duration)>,
    /// Unknown settings already warned of.
    warned: Vec<String>,
}

pub struct Script {
    lua: Lua,
    failed: Option<String>,
}

const HANDLERS: &str = "na_handlers";
const MODULES: &str = "na_modules";

impl Script {
    /// Runs the mod's script, which declares its options and says which
    /// events it wants. An error, or a script that doesn't finish in
    /// [`START_LIMIT`], is returned.
    pub fn start(about: About) -> Result<Script, String> {
        let lua = Lua::new();
        let code = std::fs::read_to_string(&about.entry).map_err(|e| format!("couldn't read {}: {e}", about.entry.display()))?;
        let shared = Shared {
            dir: about.dir.clone(),
            loading: true,
            options: Vec::new(),
            saved: about.saved.into_iter().collect(),
            overrides: Vec::new(),
            notices: Vec::new(),
            log: Vec::new(),
            frame: about.frame,
            world: WorldAsk::default(),
            screen: Screen::default(),
            view: ViewAsk::default(),
            key_down: about.key_down,
            call: None,
            warned: Vec::new(),
        };
        lua.set_app_data(shared);
        install(&lua, &about.name, &about.folder, &about.version).map_err(|e| short(&e))?;
        lua.sandbox(true).map_err(|e| short(&e))?;
        lua.set_memory_limit(MEMORY_LIMIT).map_err(|e| short(&e))?;
        lua.set_interrupt(|lua| {
            let late = lua.app_data_ref::<Shared>().and_then(|s| s.call).is_some_and(|(started, limit)| started.elapsed() > limit);
            if late {
                return Err(mlua::Error::runtime("took too long: a call into a script may take 100 ms at most"));
            }
            Ok(VmState::Continue)
        });
        let name = about.entry.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let script = Script { lua, failed: None };
        script.timed(START_LIMIT, || script.lua.load(&code).set_name(format!("@{name}")).exec())?;
        script.shared().loading = false;
        Ok(script)
    }

    fn shared(&self) -> mlua::AppDataRefMut<'_, Shared> {
        self.lua.app_data_mut::<Shared>().expect("a script's shared state")
    }

    /// Runs `call` within `limit`.
    fn timed<R>(&self, limit: Duration, call: impl FnOnce() -> mlua::Result<R>) -> Result<R, String> {
        self.shared().call = Some((Instant::now(), limit));
        let result = call();
        self.shared().call = None;
        result.map_err(|e| short(&e))
    }

    /// Tells the script's handlers of `event`, if it hasn't failed. An
    /// error stops it.
    fn tell(&mut self, event: &str, args: impl mlua::IntoLuaMulti + Clone) {
        if self.failed.is_some() {
            return;
        }
        let handlers: Option<Table> = self.lua.named_registry_value::<Table>(HANDLERS).ok().and_then(|all| all.get::<Option<Table>>(event).ok().flatten());
        let Some(handlers) = handlers else { return };
        let list: Vec<Function> = handlers.sequence_values::<Function>().filter_map(Result::ok).collect();
        for handler in list {
            if let Err(e) = self.timed(CALL_LIMIT, || handler.call::<()>(args.clone())) {
                self.fail(format!("in its \"{event}\" handler: {e}"));
                return;
            }
        }
    }

    fn fail(&mut self, why: String) {
        let mut shared = self.shared();
        shared.log.push(format!("stopped: {why}"));
        // What it had put in force goes with it.
        shared.overrides.clear();
        shared.notices.clear();
        shared.world = WorldAsk::default();
        shared.screen = Screen::default();
        shared.view = ViewAsk::default();
        drop(shared);
        self.failed = Some(why);
    }

    /// A frame: what the game is like, then the script's "frame" handlers.
    pub fn frame(&mut self, frame: Frame) {
        let dt = frame.dt;
        {
            let mut shared = self.shared();
            let now = frame.time;
            shared.notices.retain(|(_, until)| *until > now);
            shared.frame = frame;
        }
        self.tell("frame", dt);
    }

    /// The player set an option on the mod's page. Returns whether it is
    /// one of the script's and the value is one it can be.
    pub fn set_option(&mut self, id: &str, value: Value) -> bool {
        let set = {
            let mut shared = self.shared();
            let Some(option) = shared.options.iter_mut().find(|o| o.id == id) else { return false };
            let Some(value) = option.kind.fit(value) else { return false };
            option.value = value.clone();
            value
        };
        let value = match set {
            Value::Bool(on) => mlua::Value::Boolean(on),
            Value::Number(n) => mlua::Value::Number(n),
            Value::Text(text) => match self.lua.create_string(&text) {
                Ok(s) => mlua::Value::String(s),
                Err(_) => return true,
            },
        };
        self.tell("option", (id.to_owned(), value));
        true
    }

    /// The mod is turned off, or its script is to be read again.
    pub fn stop(mut self) -> Vec<String> {
        self.tell("stop", ());
        self.take_log()
    }

    pub fn options(&self) -> Vec<Opt> {
        self.shared().options.clone()
    }

    /// The options' values, to be saved.
    pub fn values(&self) -> Vec<(String, String)> {
        self.shared().options.iter().map(|o| (o.id.clone(), o.value.to_text())).collect()
    }

    /// The settings the script has put in force, by key.
    pub fn overrides(&self) -> Vec<(String, String)> {
        self.shared().overrides.clone()
    }

    /// What it asks of the game's world; the frames it asked to step are
    /// taken.
    pub fn world_ask(&mut self) -> WorldAsk {
        let mut shared = self.shared();
        let ask = shared.world.clone();
        shared.world.steps = 0;
        ask
    }

    /// What it asks of the picture; a photo asked for is taken.
    pub fn view_ask(&mut self) -> ViewAsk {
        let mut shared = self.shared();
        let ask = shared.view;
        shared.view.photo = false;
        ask
    }

    /// Its panels, and what it wants of the input.
    pub fn screen(&self) -> Screen {
        self.shared().screen.clone()
    }

    /// The player changed something on one of its panels: the panel is
    /// changed to match, and the script's "ui" handlers are told (the
    /// panel's id, the item's id, its value: true or false, a number, the
    /// choice's text, or true for a button).
    pub fn panel_changed(&mut self, panel: &str, id: &str, change: na_menu::panel::Change) {
        use na_menu::panel::{Change, Item};
        let value = {
            let mut shared = self.shared();
            let Some(item) = shared.screen.panels.iter_mut().find(|p| p.id == panel).and_then(|p| p.items.iter_mut().find(|item| item.id() == Some(id))) else { return };
            match (item, change) {
                (Item::Toggle { on, .. }, Change::Toggle(now)) => {
                    *on = now;
                    Value::Bool(now)
                }
                (Item::Slider { value, .. }, Change::Slider(now)) => {
                    *value = now;
                    Value::Number(now)
                }
                (Item::Choice { choices, at, .. }, Change::Choice(now)) if now < choices.len() => {
                    *at = now;
                    Value::Text(choices[now].clone())
                }
                (Item::Button { .. }, Change::Pressed) => Value::Bool(true),
                _ => return,
            }
        };
        let value = match value {
            Value::Bool(on) => mlua::Value::Boolean(on),
            Value::Number(n) => mlua::Value::Number(n),
            Value::Text(text) => match self.lua.create_string(&text) {
                Ok(s) => mlua::Value::String(s),
                Err(_) => return,
            },
        };
        self.tell("ui", (panel.to_owned(), id.to_owned(), value));
    }

    /// The notices it is showing.
    pub fn notices(&self) -> Vec<String> {
        self.shared().notices.iter().map(|(text, _)| text.clone()).collect()
    }

    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.shared().log)
    }

    /// Why it stopped, if it did.
    pub fn error(&self) -> Option<&str> {
        self.failed.as_deref()
    }
}

/// An error, without the traceback: what a player or modder reads first.
fn short(e: &mlua::Error) -> String {
    let text = e.to_string();
    let text = text.split("stack traceback").next().unwrap_or_default().trim();
    text.strip_prefix("runtime error: ").unwrap_or(text).to_owned()
}

fn shared(lua: &Lua) -> mlua::Result<mlua::AppDataRefMut<'_, Shared>> {
    lua.app_data_mut::<Shared>().ok_or_else(|| mlua::Error::runtime("the script's state is gone"))
}

/// A Lua value as text, the way `print` writes it.
fn text_of(value: &mlua::Value) -> String {
    match value {
        mlua::Value::Nil => "nil".to_owned(),
        mlua::Value::Boolean(b) => b.to_string(),
        mlua::Value::Integer(i) => i.to_string(),
        mlua::Value::Number(n) => format!("{n}"),
        mlua::Value::String(s) => s.to_string_lossy(),
        other => other.type_name().to_owned(),
    }
}

/// A Lua value as an option's value or a setting's.
fn value_of(value: &mlua::Value) -> Option<Value> {
    match value {
        mlua::Value::Boolean(b) => Some(Value::Bool(*b)),
        mlua::Value::Integer(i) => Some(Value::Number(*i as f64)),
        mlua::Value::Number(n) => Some(Value::Number(*n)),
        mlua::Value::String(s) => Some(Value::Text(s.to_string_lossy())),
        _ => None,
    }
}

fn to_lua(lua: &Lua, value: &Value) -> mlua::Result<mlua::Value> {
    Ok(match value {
        Value::Bool(b) => mlua::Value::Boolean(*b),
        Value::Number(n) => mlua::Value::Number(*n),
        Value::Text(text) => mlua::Value::String(lua.create_string(text)?),
    })
}

/// Puts `remaster`, `require` and `print` in the script's world.
fn install(lua: &Lua, name: &str, folder: &str, version: &str) -> mlua::Result<()> {
    let globals = lua.globals();
    let api = lua.create_table()?;
    lua.set_named_registry_value(HANDLERS, lua.create_table()?)?;
    lua.set_named_registry_value(MODULES, lua.create_table()?)?;

    let about = lua.create_table()?;
    about.set("name", name)?;
    about.set("folder", folder)?;
    about.set("version", version)?;
    api.set("mod", about)?;
    api.set("api", API)?;

    let log = lua.create_function(|lua, args: Variadic<mlua::Value>| {
        let line = args.iter().map(text_of).collect::<Vec<_>>().join("\t");
        shared(lua)?.log.push(line);
        Ok(())
    })?;
    api.set("log", log.clone())?;
    globals.set("print", log)?;

    api.set(
        "on",
        lua.create_function(|lua, (event, handler): (String, Function)| {
            if !EVENTS.contains(&event.as_str()) {
                return Err(mlua::Error::runtime(format!("there is no event \"{event}\" (there are {})", EVENTS.join(", "))));
            }
            let all: Table = lua.named_registry_value(HANDLERS)?;
            let list: Table = match all.get::<Option<Table>>(event.as_str())? {
                Some(list) => list,
                None => {
                    let list = lua.create_table()?;
                    all.set(event.as_str(), &list)?;
                    list
                }
            };
            list.push(handler)
        })?,
    )?;

    api.set(
        "option",
        lua.create_function(|lua, def: Table| {
            let id: String = def.get::<Option<String>>("id")?.ok_or_else(|| mlua::Error::runtime("an option needs an id"))?;
            let label = def.get::<Option<String>>("label")?.unwrap_or_else(|| id.clone());
            let help = def.get::<Option<String>>("help")?.unwrap_or_default();
            let default = value_of(&def.get::<mlua::Value>("default")?).ok_or_else(|| mlua::Error::runtime(format!("option \"{id}\" needs a default")))?;
            let kind = if let Some(choices) = def.get::<Option<Vec<String>>>("choices")? {
                if choices.is_empty() {
                    return Err(mlua::Error::runtime(format!("option \"{id}\" has no choices")));
                }
                Kind::Choice(choices)
            } else if let (Some(min), Some(max)) = (def.get::<Option<f64>>("min")?, def.get::<Option<f64>>("max")?) {
                if !(min < max) {
                    return Err(mlua::Error::runtime(format!("option \"{id}\": min must be below max")));
                }
                Kind::Slider { min, max, step: def.get::<Option<f64>>("step")?.filter(|s| *s > 0.0).unwrap_or((max - min) / 20.0) }
            } else {
                Kind::Toggle
            };
            let default = kind.fit(default).ok_or_else(|| mlua::Error::runtime(format!("option \"{id}\": its default isn't one of its values")))?;
            let mut shared = shared(lua)?;
            if !shared.loading {
                return Err(mlua::Error::runtime("options are declared when the script starts, not later"));
            }
            if shared.options.iter().any(|o| o.id == id) {
                return Err(mlua::Error::runtime(format!("there are two options \"{id}\"")));
            }
            let value = shared.saved.get(&id).and_then(|saved| kind.read(saved)).unwrap_or(default);
            shared.options.push(Opt { id, label, help, kind, value: value.clone() });
            drop(shared);
            to_lua(lua, &value)
        })?,
    )?;

    api.set(
        "get",
        lua.create_function(|lua, id: String| {
            let value = shared(lua)?.options.iter().find(|o| o.id == id).map(|o| o.value.clone());
            value.map(|v| to_lua(lua, &v)).transpose()
        })?,
    )?;

    api.set("setting", lua.create_function(|lua, key: String| Ok(shared(lua)?.frame.settings.get(&key.to_ascii_lowercase()).cloned()))?)?;

    api.set(
        "set_setting",
        lua.create_function(|lua, (key, value): (String, mlua::Value)| {
            let key = key.to_ascii_lowercase();
            let value = value_of(&value).ok_or_else(|| mlua::Error::runtime("a setting is set to a boolean, a number or a string"))?;
            let mut shared = shared(lua)?;
            if !shared.frame.settings.contains_key(&key) {
                if !shared.warned.contains(&key) {
                    shared.warned.push(key.clone());
                    shared.log.push(format!("there is no setting \"{key}\""));
                }
                return Ok(false);
            }
            let text = value.to_text();
            match shared.overrides.iter_mut().find(|(k, _)| *k == key) {
                Some(entry) => entry.1 = text,
                None => shared.overrides.push((key, text)),
            }
            Ok(true)
        })?,
    )?;

    api.set(
        "clear_setting",
        lua.create_function(|lua, key: String| {
            let key = key.to_ascii_lowercase();
            shared(lua)?.overrides.retain(|(k, _)| *k != key);
            Ok(())
        })?,
    )?;

    api.set(
        "notice",
        lua.create_function(|lua, (text, seconds): (String, Option<f64>)| {
            let mut shared = shared(lua)?;
            let until = shared.frame.time + seconds.unwrap_or(4.0).clamp(0.1, 60.0);
            shared.notices.retain(|(t, _)| *t != text);
            shared.notices.push((text, until));
            // A handful at most: the oldest go.
            let len = shared.notices.len();
            if len > 4 {
                shared.notices.drain(..len - 4);
            }
            Ok(())
        })?,
    )?;

    // Panels of its own on the screen, and the input.
    api.set(
        "panel",
        lua.create_function(|lua, spec: Table| {
            let panel = panel_of(&spec).map_err(mlua::Error::runtime)?;
            let mut shared = shared(lua)?;
            let panels = &mut shared.screen.panels;
            match panels.iter().position(|p| p.id == panel.id) {
                Some(at) => panels[at] = panel,
                None if panels.len() < MOST_PANELS => panels.push(panel),
                None => return Err(mlua::Error::runtime(format!("a mod may show {MOST_PANELS} panels at most"))),
            }
            Ok(())
        })?,
    )?;
    api.set(
        "close_panel",
        lua.create_function(|lua, id: String| {
            let mut shared = shared(lua)?;
            shared.screen.panels.retain(|p| p.id != id);
            if shared.screen.focus.as_deref() == Some(id.as_str()) {
                shared.screen.focus = None;
            }
            Ok(())
        })?,
    )?;
    api.set(
        "focus",
        lua.create_function(|lua, id: Option<String>| {
            shared(lua)?.screen.focus = id;
            Ok(())
        })?,
    )?;
    api.set(
        "capture_input",
        lua.create_function(|lua, on: Option<bool>| {
            shared(lua)?.screen.capture = on.unwrap_or(true);
            Ok(())
        })?,
    )?;
    api.set(
        "mouse",
        lua.create_function(|lua, ()| {
            let mouse = shared(lua)?.frame.mouse;
            let table = lua.create_table()?;
            table.set("x", mouse.x)?;
            table.set("y", mouse.y)?;
            table.set("dx", mouse.dx)?;
            table.set("dy", mouse.dy)?;
            table.set("wheel", mouse.wheel)?;
            table.set("left", mouse.left)?;
            table.set("right", mouse.right)?;
            table.set("middle", mouse.middle)?;
            table.set("on_panel", mouse.on_panel)?;
            Ok(table)
        })?,
    )?;

    // The camera, the HUD, photos.
    api.set(
        "camera",
        lua.create_function(|lua, ()| {
            let Some(pose) = shared(lua)?.frame.camera else { return Ok(None) };
            Ok(Some(pose_table(lua, &pose)?))
        })?,
    )?;
    api.set(
        "set_camera",
        lua.create_function(|lua, spec: Table| {
            let mut shared = shared(lua)?;
            let base = shared.view.camera.or(shared.frame.camera).unwrap_or(Pose { fov: 50.0, ..Default::default() });
            let get = |key: &str, default: f64| spec.get::<Option<f64>>(key).ok().flatten().filter(|n| n.is_finite()).unwrap_or(default);
            let pose = Pose {
                x: get("x", base.x),
                y: get("y", base.y),
                z: get("z", base.z),
                yaw: get("yaw", base.yaw),
                pitch: get("pitch", base.pitch).clamp(-89.0, 89.0),
                roll: get("roll", base.roll).clamp(-180.0, 180.0),
                fov: get("fov", base.fov).clamp(5.0, 150.0),
            };
            shared.view.camera = Some(pose);
            Ok(())
        })?,
    )?;
    api.set(
        "release_camera",
        lua.create_function(|lua, ()| {
            shared(lua)?.view.camera = None;
            Ok(())
        })?,
    )?;
    api.set(
        "hide_hud",
        lua.create_function(|lua, on: Option<bool>| {
            shared(lua)?.view.hide_hud = on.unwrap_or(true);
            Ok(())
        })?,
    )?;
    api.set(
        "set_grade",
        lua.create_function(|lua, spec: Table| {
            let mut shared = shared(lua)?;
            let mut grade = shared.view.grade.unwrap_or_default();
            let get = |key: &str, now: f32, low: f32, high: f32| spec.get::<Option<f64>>(key).ok().flatten().filter(|n| n.is_finite()).map_or(now, |n| (n as f32).clamp(low, high));
            grade.brightness = get("brightness", grade.brightness, -4.0, 4.0);
            grade.contrast = get("contrast", grade.contrast, 0.0, 3.0);
            grade.saturation = get("saturation", grade.saturation, 0.0, 3.0);
            grade.temperature = get("temperature", grade.temperature, -1.0, 1.0);
            grade.tint = get("tint", grade.tint, -1.0, 1.0);
            grade.fade = get("fade", grade.fade, 0.0, 1.0);
            grade.vignette = get("vignette", grade.vignette, 0.0, 1.0);
            grade.grain = get("grain", grade.grain, 0.0, 1.0);
            grade.sharpen = get("sharpen", grade.sharpen, 0.0, 1.0);
            grade.chromatic = get("chromatic", grade.chromatic, 0.0, 1.0);
            grade.letterbox = get("letterbox", grade.letterbox, 0.0, 4.0);
            grade.strength = get("strength", grade.strength, 0.0, 1.0);
            if let Some(name) = spec.get::<Option<String>>("filter").ok().flatten() {
                grade.filter = filter_index(&name).ok_or_else(|| mlua::Error::runtime(format!("no filter \"{name}\": {}", FILTERS.join(", "))))?;
            }
            shared.view.grade = Some(grade);
            Ok(())
        })?,
    )?;
    api.set(
        "clear_grade",
        lua.create_function(|lua, ()| {
            shared(lua)?.view.grade = None;
            Ok(())
        })?,
    )?;
    api.set(
        "take_photo",
        lua.create_function(|lua, ()| {
            shared(lua)?.view.photo = true;
            Ok(())
        })?,
    )?;

    // The game's world: paused, slowed, stepped (a photo mode's).
    api.set("can_pause", lua.create_function(|lua, ()| Ok(shared(lua)?.frame.world.can_pause))?)?;
    api.set("paused", lua.create_function(|lua, ()| Ok(shared(lua)?.frame.world.paused))?)?;
    api.set(
        "pause",
        lua.create_function(|lua, on: Option<bool>| {
            shared(lua)?.world.pause = on.unwrap_or(true);
            Ok(())
        })?,
    )?;
    api.set("game_speed", lua.create_function(|lua, ()| Ok(shared(lua)?.frame.world.speed))?)?;
    api.set(
        "set_game_speed",
        lua.create_function(|lua, speed: Option<f64>| {
            shared(lua)?.world.speed = speed.filter(|s| s.is_finite()).map(|s| s.clamp(0.0, 4.0));
            Ok(())
        })?,
    )?;
    api.set(
        "step",
        lua.create_function(|lua, frames: Option<u32>| {
            let mut shared = shared(lua)?;
            shared.world.steps = shared.world.steps.saturating_add(frames.unwrap_or(1)).min(600);
            Ok(())
        })?,
    )?;

    api.set("time", lua.create_function(|lua, ()| Ok(shared(lua)?.frame.time))?)?;
    api.set("frame", lua.create_function(|lua, ()| Ok(shared(lua)?.frame.frame))?)?;
    api.set("fps", lua.create_function(|lua, ()| Ok(shared(lua)?.frame.fps))?)?;
    api.set("latency", lua.create_function(|lua, ()| Ok(shared(lua)?.frame.latency))?)?;
    api.set(
        "key_down",
        lua.create_function(|lua, name: String| {
            let key_down = shared(lua)?.key_down;
            Ok(key_down(&name.to_ascii_uppercase()))
        })?,
    )?;

    globals.set("remaster", api)?;

    globals.set(
        "require",
        lua.create_function(|lua, name: String| {
            let modules: Table = lua.named_registry_value(MODULES)?;
            if let Some(loaded) = modules.get::<Option<mlua::Value>>(name.as_str())? {
                return Ok(loaded);
            }
            let relative = name.replace('.', "/") + ".lua";
            let stays = name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-./".contains(&b))
                && Path::new(&relative).components().all(|c| matches!(c, Component::Normal(_)));
            if !stays {
                return Err(mlua::Error::runtime(format!("require \"{name}\": only scripts in the mod's own folder can be loaded")));
            }
            let path = shared(lua)?.dir.join(&relative);
            let code = std::fs::read_to_string(&path).map_err(|e| mlua::Error::runtime(format!("require \"{name}\": {e}")))?;
            let result: mlua::Value = lua.load(&code).set_name(format!("@{relative}")).call(())?;
            let result = if result.is_nil() { mlua::Value::Boolean(true) } else { result };
            modules.set(name.as_str(), &result)?;
            Ok(result)
        })?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("na_script_test_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (file, text) in files {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    fn no_keys(_: &str) -> bool {
        false
    }

    fn f6_down(name: &str) -> bool {
        name == "F6"
    }

    fn settings() -> Arc<HashMap<String, String>> {
        Arc::new([("haze", "1"), ("fog_type", "volumetric"), ("fog_density", "1"), ("fog_distance", "1"), ("light_shafts", "1"), ("in_between_frames", "off")].into_iter().map(|(k, v)| (k.to_owned(), v.to_owned())).collect())
    }

    fn start(dir: &Path, saved: Vec<(String, String)>, key_down: fn(&str) -> bool) -> Result<Script, String> {
        Script::start(About {
            name: "Test".into(),
            folder: "Test".into(),
            version: "1".into(),
            dir: dir.to_owned(),
            entry: dir.join("main.lua"),
            saved,
            key_down,
            frame: Frame { settings: settings(), ..Default::default() },
        })
    }

    fn frame(script: &mut Script, time: f64) {
        script.frame(Frame { dt: 1.0 / 60.0, time, frame: (time * 60.0) as u64, fps: Some(60.0), latency: Some(20.0), settings: settings(), world: World::default(), mouse: Mouse::default(), camera: None });
    }

    #[test]
    fn a_script_pauses_slows_and_steps_the_world() {
        let dir = folder(
            "world",
            &[(
                "main.lua",
                r#"
                remaster.on("frame", function(dt)
                    if remaster.key_down("F6") and remaster.can_pause() then
                        remaster.pause(not remaster.paused())
                        remaster.set_game_speed(0.25)
                        remaster.step(2)
                        remaster.step()
                    end
                end)
                remaster.on("stop", function() remaster.pause(false) end)
                "#,
            )],
        );
        let mut script = start(&dir, Vec::new(), f6_down).unwrap();
        assert_eq!(script.world_ask(), WorldAsk::default());
        script.frame(Frame { dt: 1.0 / 60.0, time: 1.0, settings: settings(), world: World { can_pause: true, paused: false, speed: 1.0 }, ..Default::default() });
        assert_eq!(script.world_ask(), WorldAsk { pause: true, speed: Some(0.25), steps: 3 });
        // (Steps are taken once; the pause and the speed stay asked.)
        assert_eq!(script.world_ask(), WorldAsk { pause: true, speed: Some(0.25), steps: 0 });
        script.frame(Frame { dt: 1.0 / 60.0, time: 1.1, settings: settings(), world: World { can_pause: true, paused: true, speed: 0.25 }, ..Default::default() });
        assert!(!script.world_ask().pause);
        // Where the game can't pause, nothing is asked.
        let mut script = start(&dir, Vec::new(), f6_down).unwrap();
        script.frame(Frame { dt: 1.0 / 60.0, time: 1.0, settings: settings(), ..Default::default() });
        assert_eq!(script.world_ask(), WorldAsk::default());
    }

    #[test]
    fn a_script_shows_panels_and_hears_what_is_changed_on_them() {
        use na_menu::panel::{Anchor, Change, Item};
        let dir = folder(
            "panels",
            &[(
                "main.lua",
                r#"
                local fov = 50
                local function show()
                    remaster.panel{
                        id = "settings", anchor = "bottom_left", x = 24, y = 30, width = 460, title = "PHOTO MODE",
                        items = {
                            { heading = "CAMERA" },
                            { slider = "fov", label = "FIELD OF VIEW", min = 20, max = 110, step = 1, value = fov, unit = "°" },
                            { toggle = "hud", label = "HIDE HUD", value = true },
                            { choice = "look", choices = {"Natural", "Film"}, value = "film" },
                            { button = "photo", label = "TAKE PHOTO" },
                            { keys = { {"W A S D", "MOVE"}, {">", "NEXT FRAME"} } },
                        },
                    }
                end
                show()
                remaster.panel{ id = "bar", anchor = "bottom", dark = true, items = { { text = "hi" } } }
                remaster.focus("settings")
                remaster.capture_input(true)
                remaster.on("ui", function(panel, id, value)
                    print(panel, id, value)
                    if id == "fov" then fov = value; show() end
                end)
                "#,
            )],
        );
        let mut script = start(&dir, Vec::new(), f6_down).unwrap();
        let screen = script.screen();
        assert_eq!(screen.panels.len(), 2);
        assert_eq!((screen.focus.as_deref(), screen.capture), (Some("settings"), true));
        let settings = &screen.panels[0];
        assert_eq!((settings.anchor, settings.offset, settings.width), (Anchor::BottomLeft, (24.0, 30.0), 460.0));
        assert_eq!(settings.items[0], Item::Title("PHOTO MODE".into()));
        assert_eq!(settings.items[3], Item::Toggle { id: "hud".into(), label: "HIDE HUD".into(), on: true, enabled: true });
        assert!(matches!(&settings.items[4], Item::Choice { id, at: 1, .. } if id == "look"), "the value matched to its choice");
        assert!(matches!(&settings.items[5], Item::Button { label, .. } if label == "TAKE PHOTO"));
        script.panel_changed("settings", "fov", Change::Slider(70.0));
        script.panel_changed("settings", "look", Change::Choice(0));
        script.panel_changed("settings", "photo", Change::Pressed);
        assert_eq!(script.take_log(), ["settings\tfov\t70", "settings\tlook\tNatural", "settings\tphoto\ttrue"]);
        assert!(matches!(&script.screen().panels[0].items[2], Item::Slider { value, .. } if *value == 70.0));
        // A bad panel is an error that says where.
        let dir = folder("bad_panel", &[("main.lua", r#"remaster.panel{ id = "x", items = { { slider = "s", min = 2, max = 1 } } }"#)]);
        let error = start(&dir, Vec::new(), f6_down).err().unwrap();
        assert!(error.contains("item 1 of panel \"x\"") && error.contains("max must be above min"), "{error}");
    }

    /// The Photo Mode mod the remaster ships (`mods/Photo Mode`) opens on
    /// its key: panels up, the input and the camera taken, the world frozen;
    /// W moves the camera; the key again gives everything back.
    #[test]
    fn the_shipped_photo_mode_opens_moves_and_closes() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static DOWN: AtomicU32 = AtomicU32::new(0);
        const F3: u32 = 1;
        const W: u32 = 2;
        fn keys(name: &str) -> bool {
            let down = DOWN.load(Ordering::Relaxed);
            (name == "F3" && down & F3 != 0) || (name == "W" && down & W != 0)
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mods/Photo Mode");
        let mut script = Script::start(About {
            name: "Photo Mode".into(),
            folder: "Photo Mode".into(),
            version: "1.0".into(),
            dir: dir.clone(),
            entry: dir.join("main.lua"),
            saved: Vec::new(),
            key_down: keys,
            frame: Frame { settings: settings(), ..Default::default() },
        })
        .unwrap();
        let mut settings = (*settings()).clone();
        settings.insert("gain".into(), "10".into());
        let camera = Pose { x: 1.0, y: 2.0, z: 3.0, yaw: 0.0, pitch: 0.0, roll: 0.0, fov: 50.0 };
        let frame = |time: f64| Frame { dt: 0.5, time, settings: Arc::new(settings.clone()), world: World { can_pause: true, paused: false, speed: 1.0 }, camera: Some(camera), ..Default::default() };
        DOWN.store(F3, Ordering::Relaxed);
        script.frame(frame(1.0));
        assert_eq!(script.error(), None);
        let screen = script.screen();
        assert_eq!(screen.panels.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["settings", "controls"]);
        assert!(screen.capture && screen.focus.as_deref() == Some("settings"));
        assert!(script.world_ask().pause);
        let view = script.view_ask();
        assert!(view.hide_hud);
        assert_eq!(view.grade, Some(Grade::default()), "a neutral grade to start");
        assert_eq!(script.overrides().iter().find(|(k, _)| k == "fog_density").map(|(_, v)| v.as_str()), Some("1"));
        // Its filters and its pages.
        script.panel_changed("settings", "page", na_menu::panel::Change::Choice(1));
        script.panel_changed("settings", "filter", na_menu::panel::Change::Choice(2));
        script.panel_changed("settings", "contrast", na_menu::panel::Change::Slider(1.4));
        let grade = script.view_ask().grade.unwrap();
        assert_eq!((grade.filter, grade.contrast), (filter_index("sepia").unwrap(), 1.4));
        script.panel_changed("settings", "page", na_menu::panel::Change::Choice(2));
        script.panel_changed("settings", "letterbox", na_menu::panel::Change::Choice(2));
        assert_eq!(script.view_ask().grade.unwrap().letterbox, 2.39);
        script.panel_changed("settings", "fog_distance", na_menu::panel::Change::Slider(2.5));
        assert_eq!(script.overrides().iter().find(|(k, _)| k == "fog_distance").map(|(_, v)| v.as_str()), Some("2.5"));
        // The page's reset puts back only its own; the reset of all, all.
        script.panel_changed("settings", "reset_page", na_menu::panel::Change::Pressed);
        let grade = script.view_ask().grade.unwrap();
        assert_eq!((grade.letterbox, grade.filter, grade.contrast), (0.0, filter_index("sepia").unwrap(), 1.4));
        script.panel_changed("settings", "reset_all", na_menu::panel::Change::Pressed);
        assert_eq!(script.view_ask().grade, Some(Grade::default()));
        assert_eq!(script.error(), None);
        // A frame of W at 4 m/s (a long frame counts as a tenth of a
        // second): 0.4 m along +z, where it looks.
        DOWN.store(W, Ordering::Relaxed);
        script.frame(frame(1.5));
        let moved = script.view_ask().camera.unwrap();
        assert!((moved.z - 3.4).abs() < 1e-6 && (moved.x - 1.0).abs() < 1e-6, "{moved:?}");
        // A press of the photo button on the panel.
        script.panel_changed("settings", "photo", na_menu::panel::Change::Pressed);
        assert!(script.view_ask().photo);
        DOWN.store(F3, Ordering::Relaxed);
        script.frame(frame(2.0));
        assert_eq!(script.error(), None);
        let (screen, view) = (script.screen(), script.view_ask());
        assert!(screen.panels.is_empty() && !screen.capture && view.camera.is_none() && !view.hide_hud && !script.world_ask().pause);
        assert!(script.overrides().is_empty());
    }

    #[test]
    fn filters_are_found_by_the_names_people_write() {
        for (name, filter) in [("None", "none"), ("Black & White", "black_white"), ("bw", "black_white"), ("Faded Film", "faded"), ("Bleach Bypass", "bleach_bypass"), ("Cross Process", "cross_process"), ("YoRHa", "yorha"), ("Cinematic", "cinematic")] {
            assert_eq!(filter_index(name).map(|at| FILTERS[at as usize]), Some(filter), "{name}");
        }
        assert_eq!(filter_index("Instagram"), None);
    }

    #[test]
    fn options_settings_and_notices() {
        let dir = folder(
            "options",
            &[(
                "main.lua",
                r#"
                local fog = remaster.option{ id = "fog", label = "Fog", choices = {"As set", "None", "Thick"}, default = "As set" }
                local loud = remaster.option{ id = "loud", label = "Say hello", default = true }
                remaster.option{ id = "speed", min = 0, max = 2, default = 1 }
                local function apply(value)
                    if value == "None" then remaster.set_setting("haze", 0)
                    elseif value == "Thick" then remaster.set_setting("haze", 2.5)
                    else remaster.clear_setting("haze") end
                end
                apply(fog)
                remaster.on("option", function(id, value) if id == "fog" then apply(value) end end)
                remaster.on("frame", function(dt)
                    if remaster.key_down("F6") then remaster.notice("F6 at " .. remaster.setting("haze"), 2) end
                end)
                if loud then print("hello from", remaster.mod.name, remaster.api) end
                "#,
            )],
        );
        let mut script = start(&dir, vec![("fog".into(), "thick".into()), ("loud".into(), "nonsense".into())], f6_down).unwrap();
        let options = script.options();
        assert_eq!(options.len(), 3);
        assert_eq!(options[0].value, Value::Text("Thick".into()), "the saved value, matched to the choice's case");
        assert_eq!(options[1].value, Value::Bool(true), "a saved value that can't be read is the default");
        assert_eq!(options[2].kind, Kind::Slider { min: 0.0, max: 2.0, step: 0.1 });
        assert_eq!(script.overrides(), [("haze".to_owned(), "2.5".to_owned())]);
        assert_eq!(script.take_log(), [format!("hello from\tTest\t{API}")]);

        assert!(script.set_option("fog", Value::Text("None".into())));
        assert_eq!(script.overrides(), [("haze".to_owned(), "0".to_owned())]);
        assert!(!script.set_option("fog", Value::Text("Purple".into())));
        assert!(!script.set_option("nope", Value::Bool(true)));
        assert!(script.set_option("speed", Value::Number(9.0)));
        assert_eq!(script.values()[2], ("speed".to_owned(), "2".to_owned()), "clamped");

        frame(&mut script, 10.0);
        assert_eq!(script.notices(), ["F6 at 1"]);
        frame(&mut script, 13.0);
        assert_eq!(script.notices(), ["F6 at 1"], "shown again each frame the key is down");
        assert!(script.error().is_none());
        assert!(script.stop().is_empty());
    }

    #[test]
    fn an_error_stops_the_script_and_what_it_set() {
        let dir = folder(
            "error",
            &[("main.lua", "remaster.set_setting('haze', 3)\nremaster.on('frame', function() if remaster.time() > 5 then error('broken') end end)")],
        );
        let mut script = start(&dir, Vec::new(), no_keys).unwrap();
        frame(&mut script, 1.0);
        assert!(script.error().is_none());
        assert_eq!(script.overrides().len(), 1);
        frame(&mut script, 6.0);
        let error = script.error().unwrap();
        assert!(error.contains("broken") && error.contains("main.lua:2"), "{error}");
        assert!(script.overrides().is_empty());
        let error = start(&folder("syntax", &[("main.lua", "remaster.log(")]), Vec::new(), no_keys).err().unwrap();
        assert!(error.contains("main.lua"), "{error}");
        let error = start(&folder("late", &[("main.lua", "remaster.on('frame', function() remaster.option{ id = 'x', default = true } end)")]), Vec::new(), no_keys);
        let mut late = error.unwrap();
        frame(&mut late, 1.0);
        assert!(late.error().unwrap().contains("when the script starts"));
    }

    #[test]
    fn the_sandbox_holds() {
        let dir = folder(
            "sandbox",
            &[
                ("main.lua", "local util = require('lib.util')\nremaster.log(util.twice(21), io == nil, os.execute == nil, loadfile == nil)\nremaster.on('frame', function() while true do end end)"),
                ("lib/util.lua", "return { twice = function(x) return x * 2 end }"),
                ("escape.lua", "require('..secret')"),
                ("unknown.lua", "remaster.log(remaster.set_setting('no_such_thing', 1))"),
            ],
        );
        std::fs::write(dir.parent().unwrap().join("secret.lua"), "return 1").ok();
        let mut script = start(&dir, Vec::new(), no_keys).unwrap();
        assert_eq!(script.take_log(), ["42\ttrue\ttrue\ttrue"]);
        let started = Instant::now();
        frame(&mut script, 1.0);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(script.error().unwrap().contains("took too long"), "{:?}", script.error());

        let escape = Script::start(About { entry: dir.join("escape.lua"), ..about(&dir) }).err().unwrap();
        assert!(escape.contains("own folder"), "{escape}");
        let mut unknown = Script::start(About { entry: dir.join("unknown.lua"), ..about(&dir) }).unwrap();
        assert_eq!(unknown.take_log(), ["there is no setting \"no_such_thing\"", "false"]);
    }

    fn about(dir: &Path) -> About {
        About {
            name: "Test".into(),
            folder: "Test".into(),
            version: String::new(),
            dir: dir.to_owned(),
            entry: dir.join("main.lua"),
            saved: Vec::new(),
            key_down: no_keys,
            frame: Frame { settings: settings(), ..Default::default() },
        }
    }
}

/// A panel from a script's table (see `remaster.panel` in MODDING.md).
fn panel_of(spec: &Table) -> Result<na_menu::panel::Panel, String> {
    use na_menu::panel::{Anchor, Item, Look, Panel};
    let id: String = spec.get::<Option<String>>("id").ok().flatten().ok_or("a panel needs an id")?;
    let anchor = match spec.get::<Option<String>>("anchor").ok().flatten() {
        Some(text) => Anchor::parse(&text).ok_or_else(|| format!("no anchor \"{text}\": top_left, top, top_right, left, center, right, bottom_left, bottom, bottom_right"))?,
        None => Anchor::TopLeft,
    };
    let number = |key: &str, default: f64| spec.get::<Option<f64>>(key).ok().flatten().filter(|n| n.is_finite()).unwrap_or(default);
    let look = if spec.get::<Option<bool>>("dark").ok().flatten().unwrap_or(false) { Look::Dark } else { Look::Paper };
    let mut items = Vec::new();
    if let Some(title) = spec.get::<Option<String>>("title").ok().flatten() {
        items.push(Item::Title(title));
    }
    let list: Option<Table> = spec.get("items").ok().flatten();
    for (n, entry) in list.iter().flat_map(|list| list.sequence_values::<Table>()).enumerate() {
        let entry = entry.map_err(|_| format!("item {} of panel \"{id}\" isn't a table", n + 1))?;
        items.push(item_of(&entry).map_err(|why| format!("item {} of panel \"{id}\": {why}", n + 1))?);
        if items.len() > 64 {
            return Err(format!("panel \"{id}\" has more than 64 items"));
        }
    }
    Ok(Panel { id, anchor, offset: (number("x", 24.0) as f32, number("y", 24.0) as f32), width: number("width", 420.0) as f32, look, items })
}

fn item_of(entry: &Table) -> Result<na_menu::panel::Item, String> {
    use na_menu::panel::Item;
    let text = |key: &str| entry.get::<Option<String>>(key).ok().flatten();
    let number = |key: &str| entry.get::<Option<f64>>(key).ok().flatten().filter(|n| n.is_finite());
    let flag = |key: &str| entry.get::<Option<bool>>(key).ok().flatten();
    let label = |id: &str| text("label").unwrap_or_else(|| id.to_ascii_uppercase());
    let enabled = flag("enabled").unwrap_or(true);
    if let Some(title) = text("title") {
        return Ok(Item::Title(title));
    }
    if let Some(heading) = text("heading") {
        return Ok(Item::Heading(heading));
    }
    if let Some(body) = text("text") {
        return Ok(Item::Text { text: body, size: number("size").unwrap_or(15.0).clamp(8.0, 48.0) as f32, alert: flag("alert").unwrap_or(false) });
    }
    if let Some(keys) = entry.get::<Option<Table>>("keys").ok().flatten() {
        let mut pairs = Vec::new();
        for pair in keys.sequence_values::<Table>() {
            let pair = pair.map_err(|_| "each of keys is a pair: {\"KEY\", \"WHAT IT DOES\"}")?;
            pairs.push((pair.get::<String>(1).map_err(|_| "a key's first is its name")?, pair.get::<Option<String>>(2).ok().flatten().unwrap_or_default()));
        }
        return Ok(Item::Keys(pairs));
    }
    if let Some(id) = text("toggle") {
        return Ok(Item::Toggle { label: label(&id), on: flag("value").unwrap_or(false), enabled, id });
    }
    if let Some(id) = text("slider") {
        let (min, max) = (number("min").unwrap_or(0.0), number("max").unwrap_or(1.0));
        if !(max > min) {
            return Err(format!("slider \"{id}\": max must be above min"));
        }
        let step = number("step").unwrap_or((max - min) / 20.0).max(0.0);
        return Ok(Item::Slider { label: label(&id), min, max, step, value: number("value").unwrap_or(min).clamp(min, max), unit: text("unit").unwrap_or_default(), enabled, id });
    }
    if let Some(id) = text("choice") {
        let choices: Vec<String> = entry.get::<Option<Table>>("choices").ok().flatten().map(|list| list.sequence_values::<String>().filter_map(Result::ok).collect()).unwrap_or_default();
        if choices.is_empty() {
            return Err(format!("choice \"{id}\" has no choices"));
        }
        let at = text("value").and_then(|value| choices.iter().position(|c| c.eq_ignore_ascii_case(&value))).unwrap_or(0);
        return Ok(Item::Choice { label: label(&id), choices, at, enabled, id });
    }
    if let Some(id) = text("button") {
        return Ok(Item::Button { label: label(&id), enabled, id });
    }
    if let Some(room) = number("space") {
        return Ok(Item::Space(room.clamp(0.0, 400.0) as f32));
    }
    Err("it is none of title, heading, text, keys, toggle, slider, choice, button, space".to_owned())
}

fn pose_table(lua: &Lua, pose: &Pose) -> mlua::Result<Table> {
    let table = lua.create_table()?;
    for (key, value) in [("x", pose.x), ("y", pose.y), ("z", pose.z), ("yaw", pose.yaw), ("pitch", pose.pitch), ("roll", pose.roll), ("fov", pose.fov)] {
        table.set(key, value)?;
    }
    Ok(table)
}
