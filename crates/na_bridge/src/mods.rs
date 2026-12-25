//! The mods, in the game.
//!
//! `mods/` beside the game's exe (made if it isn't there) holds one folder
//! per mod (`na_mods`). This keeps the list as the player has ordered it,
//! and from it the [`Resolver`] that says, for each of the game's textures,
//! which mod's file stands in for it: the first mod that is on and has one.
//! Below every mod come the remaster's own replacements, the pack's
//! `textures` folder.
//!
//! The F2 menu ([`crate::menu`]) turns mods on and off and moves them, as
//! changes staged ([`State::staged`]) until the player applies them, all
//! together ([`apply`]). A thread looks at the folder every
//! [`WATCH_EVERY`] and reads it again when anything in it has changed (a mod
//! added, taken out, or a file of one written). Each change counts up
//! [`generation`]: the texture hooks ([`crate::textures`]) and the remake
//! view's models ([`crate::remake`]) look at it and settle again what they
//! draw with.
//!
//! A mod's script and native plugin are run by [`crate::scripts`], which
//! asks [`runnable`] what to run. A plugin runs only if the player allowed
//! it, for that mod and that file (`na_mods::Allowed`); a mod that needs
//! its plugin and isn't allowed it is held: on, but nothing of it used.
//!
//! The menu can also have every texture the game creates written to
//! `mods/_dumped textures`, named as a mod's replacement for it would be:
//! how a mod maker finds what to replace.

use na_menu::mods::{Native, Row};
use na_mods::{Allowed, Mod, Order, Permission, Resolver, Textures};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

const WATCH_EVERY: Duration = Duration::from_secs(2);

struct State {
    dir: PathBuf,
    list: Vec<(Mod, bool)>,
    pack: Option<Arc<Textures>>,
    stamp: u64,
    allowed: Allowed,
    /// The order and on/off the player has set in the menu and not applied
    /// yet, by folder.
    staged: Option<Vec<(String, bool)>>,
}

impl State {
    /// The mods as the menu shows them: by their place in `list`, each with
    /// whether it is on, in the staged order if there is one (mods found
    /// since come after, as the list has them).
    fn shown(&self) -> Vec<(usize, bool)> {
        let Some(staged) = &self.staged else { return self.list.iter().enumerate().map(|(i, (_, on))| (i, *on)).collect() };
        let mut shown: Vec<(usize, bool)> = staged.iter().filter_map(|(folder, on)| self.list.iter().position(|(m, _)| m.folder == *folder).map(|i| (i, *on))).collect();
        for (i, (_, on)) in self.list.iter().enumerate() {
            if !shown.iter().any(|(j, _)| *j == i) {
                shown.push((i, *on));
            }
        }
        shown
    }

    /// Stages `shown` (as [`State::shown`] gives it); nothing is staged if
    /// it is what is in force.
    fn stage(&mut self, shown: Vec<(usize, bool)>) {
        let unchanged = shown.iter().enumerate().all(|(at, (i, on))| at == *i && self.list[*i].1 == *on);
        self.staged = (!unchanged).then(|| shown.iter().map(|(i, on)| (self.list[*i].0.folder.clone(), *on)).collect());
    }
}

/// Whether anything of `m` is used: it is on, and not waiting for its
/// native code to be allowed.
fn usable(m: &Mod, on: bool, allowed: &Allowed) -> bool {
    on && (m.info.native_optional || allowed.allows(m).is_none_or(|p| p == Permission::Allowed))
}

static GENERATION: AtomicU64 = AtomicU64::new(1);
static DUMPING: AtomicBool = AtomicBool::new(false);

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| {
        let dir = crate::config::mods_dir().unwrap_or_default();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log!("mods: couldn't make {} ({e})", dir.display());
        }
        let pack = crate::config::pack_dir().map(|pack| Arc::new(na_mods::pack_textures(&pack))).filter(|pack| !pack.is_empty());
        let mut state = State { dir, list: Vec::new(), pack, stamp: 0, allowed: Allowed::default(), staged: None };
        read(&mut state);
        std::thread::Builder::new()
            .name("na-mods-watch".into())
            .spawn(watch)
            .map_err(|e| log!("mods: no watching the folder ({e})"))
            .ok();
        Mutex::new(state)
    })
}

fn resolver_slot() -> &'static RwLock<Arc<Resolver>> {
    static RESOLVER: OnceLock<RwLock<Arc<Resolver>>> = OnceLock::new();
    RESOLVER.get_or_init(Default::default)
}

/// Reads the folder and the load order, and puts the result in force.
fn read(state: &mut State) {
    state.stamp = na_mods::stamp(&state.dir);
    state.allowed = Allowed::read(&state.dir);
    let order = Order::read(&state.dir.join(na_mods::ORDER_FILE));
    state.list = order.arrange(na_mods::scan(&state.dir));
    for (m, on) in &state.list {
        let said = if m.made_info { ", mod.json written for it" } else { "" };
        let held = if *on && !usable(m, *on, &state.allowed) { " (held: its native code isn't allowed)" } else { "" };
        log!("mods: {} ({}): {}{held}, {} textures{said}", m.info.name, m.folder, if *on { "on" } else { "off" }, m.textures.len());
        for problem in &m.problems {
            log!("mods:   {problem}");
        }
    }
    settle(state);
}

/// Saves the order if it differs from the file's, and puts it in force.
fn settle(state: &mut State) {
    let path = state.dir.join(na_mods::ORDER_FILE);
    let order = Order::of(&state.list);
    if Order::read(&path) != order || !path.exists() {
        match order.write(&path) {
            // Our own writing isn't a change to read back.
            Ok(()) => state.stamp = na_mods::stamp(&state.dir),
            Err(e) => log!("mods: couldn't save {} ({e})", path.display()),
        }
    }
    let layers = state.list.iter().filter(|(m, on)| usable(m, *on, &state.allowed)).map(|(m, _)| m.textures.clone());
    let resolver = Resolver::new(layers.chain(state.pack.clone()).collect());
    ANY.store(!resolver.is_empty(), Ordering::Release);
    *resolver_slot().write().unwrap_or_else(|e| e.into_inner()) = Arc::new(resolver);
    GENERATION.fetch_add(1, Ordering::Release);
}

/// Whether any texture is replaced at all: when none is, binding a texture
/// costs nothing.
static ANY: AtomicBool = AtomicBool::new(false);

pub fn any() -> bool {
    ANY.load(Ordering::Acquire)
}

fn watch() {
    loop {
        std::thread::sleep(WATCH_EVERY);
        let mut state = state().lock().unwrap_or_else(|e| e.into_inner());
        if na_mods::stamp(&state.dir) != state.stamp {
            log!("mods: the folder changed; reading it again");
            read(&mut state);
        }
    }
}

/// Reads the folder now, as at startup (the folder is watched anyway).
pub fn start() {
    let state = state().lock().unwrap_or_else(|e| e.into_inner());
    let on = state.list.iter().filter(|(_, on)| *on).count();
    log!("mods: {} in {}, {on} on", state.list.len(), state.dir.display());
}

/// Counts up whenever what the mods put in may have changed.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Which file stands in for each texture, as things are now.
pub fn resolver() -> Arc<Resolver> {
    state();
    resolver_slot().read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The mods, in order, as the menu shows them. A mod's `winning` are the
/// textures it is the first to have: what it actually puts in.
pub fn listed() -> Vec<Row> {
    let mut rows = listed_mods();
    // The scripts' part, asked of them once the mods' lock is let go.
    for (row, folder) in &mut rows {
        if row.script {
            (row.options, row.script_error) = crate::scripts::page(folder);
        }
    }
    rows.into_iter().map(|(row, _)| row).collect()
}

fn listed_mods() -> Vec<(Row, String)> {
    let state = state().lock().unwrap_or_else(|e| e.into_inner());
    // As the menu shows them: with the changes staged.
    let shown = state.shown();
    // Who wins each texture: walk the mods that are on from the bottom up,
    // so that the first to have one is the last to claim it.
    let mut winner = std::collections::HashMap::new();
    for (place, &(i, on)) in shown.iter().enumerate().rev() {
        let m = &state.list[i].0;
        if usable(m, on, &state.allowed) {
            for crc in m.textures.by_crc.keys() {
                winner.insert((Some(*crc), 0), place);
            }
            for xxh in m.textures.by_xxh.keys() {
                winner.insert((None, *xxh), place);
            }
        }
    }
    shown
        .iter()
        .enumerate()
        .map(|(i, &(at, on))| {
            let (m, on) = (&state.list[at].0, &on);
            let native = state.allowed.allows(m).map(|permission| {
                let shown = match permission {
                    Permission::Allowed => Native::Allowed,
                    Permission::NotAllowed => Native::NotAllowed,
                    Permission::Changed => Native::Changed,
                };
                (m.info.native.clone(), shown)
            });
            let row = Row {
                name: m.info.name.clone(),
                version: m.info.version.clone(),
                author: m.info.author.clone(),
                description: m.info.description.clone(),
                on: *on,
                textures: m.textures.len(),
                skipped: m.textures.skipped.len(),
                winning: winner.values().filter(|&&w| w == i).count(),
                problems: m.problems.clone(),
                native,
                native_optional: m.info.native_optional,
                script: m.script.is_some(),
                script_error: None,
                options: Vec::new(),
            };
            (row, m.folder.clone())
        })
        .collect()
}

/// Lets the `at`th mod's native code run, as its file is now (at once:
/// it is the player's answer to a question), and stages turning the mod on
/// if `turn_on`.
pub fn allow_native(at: usize, turn_on: bool) {
    let mut state = state().lock().unwrap_or_else(|e| e.into_inner());
    let mut shown = state.shown();
    let Some(&(index, _)) = shown.get(at) else { return };
    if turn_on {
        shown[at].1 = true;
        state.stage(shown);
    }
    let State { list, allowed, dir, .. } = &mut *state;
    let Some((m, _)) = list.get_mut(index) else { return };
    let Some(hash) = m.native.as_deref().and_then(na_mods::native_hash) else { return };
    allowed.0.insert(m.folder.clone(), hash);
    if let Err(e) = allowed.write(dir) {
        log!("mods: couldn't save which native code is allowed ({e})");
    }
    log!("mods: {}: native code {} allowed ({hash:016x})", m.info.name, m.info.native);
    settle(&mut state);
}

/// Stops the `at`th mod's native code from running.
pub fn revoke_native(at: usize) {
    let mut state = state().lock().unwrap_or_else(|e| e.into_inner());
    let Some(&(index, _)) = state.shown().get(at) else { return };
    let State { list, allowed, dir, .. } = &mut *state;
    let Some((m, _)) = list.get(index) else { return };
    if allowed.0.remove(&m.folder).is_some() {
        if let Err(e) = allowed.write(dir) {
            log!("mods: couldn't save which native code is allowed ({e})");
        }
        log!("mods: {}: native code no longer allowed", m.info.name);
    }
    settle(&mut state);
}

/// A mod's code, as [`crate::scripts`] is to run it.
#[derive(Clone, Debug, PartialEq)]
pub struct Runnable {
    pub folder: String,
    pub name: String,
    pub version: String,
    pub dir: PathBuf,
    pub script: Option<PathBuf>,
    /// Its plugin, if it has one and the player allowed it.
    pub native: Option<PathBuf>,
}

/// The code of the mods in use, in priority order (the first wins).
pub fn runnable() -> Vec<Runnable> {
    let state = state().lock().unwrap_or_else(|e| e.into_inner());
    state
        .list
        .iter()
        .filter(|(m, on)| usable(m, *on, &state.allowed) && (m.script.is_some() || m.native.is_some()))
        .map(|(m, _)| Runnable {
            folder: m.folder.clone(),
            name: m.info.name.clone(),
            version: m.info.version.clone(),
            dir: state.dir.join(&m.folder),
            script: m.script.clone(),
            native: m.native.clone().filter(|_| state.allowed.allows(m) == Some(Permission::Allowed)),
        })
        .collect()
}

/// Turns the `at`th mod (as the menu shows them) on or off, staged.
pub fn toggle(at: usize) {
    let mut state = state().lock().unwrap_or_else(|e| e.into_inner());
    let mut shown = state.shown();
    if let Some((_, on)) = shown.get_mut(at) {
        *on = !*on;
        state.stage(shown);
    }
}

/// Moves the `at`th mod `by` places (negative: up, to win more), staged.
pub fn move_by(at: usize, by: isize) -> usize {
    let mut state = state().lock().unwrap_or_else(|e| e.into_inner());
    let mut shown = state.shown();
    let to = (at as isize + by).clamp(0, shown.len() as isize - 1) as usize;
    if to != at && at < shown.len() {
        let moved = shown.remove(at);
        shown.insert(to, moved);
        state.stage(shown);
    }
    to
}

/// Whether there are changes staged.
pub fn pending() -> bool {
    state().lock().unwrap_or_else(|e| e.into_inner()).staged.is_some()
}

/// Puts the staged changes in force, all together: the textures, the
/// models drawn with them and the mods' code all follow from the next
/// frame ([`generation`]).
pub fn apply() {
    let mut state = state().lock().unwrap_or_else(|e| e.into_inner());
    if state.staged.is_none() {
        return;
    }
    let shown = state.shown();
    let mut old: Vec<Option<(Mod, bool)>> = std::mem::take(&mut state.list).into_iter().map(Some).collect();
    state.list = shown.into_iter().filter_map(|(i, on)| old[i].take().map(|(m, _)| (m, on))).collect();
    state.staged = None;
    for (m, on) in &state.list {
        log!("mods: applied: {} {}", m.info.name, if *on { "on" } else { "off" });
    }
    settle(&mut state);
}

/// Takes the staged changes back.
pub fn undo() {
    state().lock().unwrap_or_else(|e| e.into_inner()).staged = None;
}

/// The `at`th mod's folder, as the menu shows them.
pub fn folder(at: usize) -> Option<String> {
    let state = state().lock().unwrap_or_else(|e| e.into_inner());
    state.shown().get(at).map(|(i, _)| state.list[*i].0.folder.clone())
}

/// The `mods` folder.
pub fn dir() -> PathBuf {
    state().lock().unwrap_or_else(|e| e.into_inner()).dir.clone()
}

/// Whether textures are written out as the game creates them.
pub fn dumping() -> bool {
    DUMPING.load(Ordering::Relaxed)
}

pub fn set_dumping(on: bool) {
    DUMPING.store(on, Ordering::Relaxed);
    log!("mods: texture dumps {}", if on { "on" } else { "off" });
}

/// Where dumped textures go.
pub fn dump_dir() -> PathBuf {
    dir().join(na_mods::DUMP_FOLDER)
}
