//! Native plugins: a mod's DLL, run as part of the game once the player has
//! allowed it ([`crate::mods`]). Run by [`crate::scripts`], beside the mod's
//! script if it has one.
//!
//! A plugin exports `na_plugin_start`, and may export `na_plugin_frame` and
//! `na_plugin_stop` (C, see `mods/na_plugin.h`):
//!
//! ```c
//! int  na_plugin_start(const NaHost* host); /* 0: started */
//! void na_plugin_frame(double dt);          /* every frame, on the thread that presents */
//! void na_plugin_stop(void);                /* before it is unloaded */
//! ```
//!
//! [`NaHost`] is what the remaster offers it: what a script can do, through
//! function pointers. It stays valid until `na_plugin_stop` returns, and
//! may be called from any thread.

use na_script::{Frame, WorldAsk};
use std::ffi::{c_char, c_void, CStr};
use std::path::Path;
use std::sync::Mutex;
use windows::core::{s, HSTRING};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH};

/// The version of [`NaHost`]: counted up when something is added at its
/// end.
pub const API: u32 = 2;

#[repr(C)]
pub struct NaHost {
    pub api: u32,
    /// The struct's size in bytes, for a plugin built for a later one.
    pub size: u32,
    /// Passed back as the first argument of every function here.
    pub host: *mut c_void,
    pub log: unsafe extern "C" fn(*mut c_void, *const c_char),
    /// Text, and for how many seconds it is shown.
    pub notice: unsafe extern "C" fn(*mut c_void, *const c_char, f64),
    /// Writes a setting's value (UTF-8, ended by a 0) into `out`, `room`
    /// bytes at most, and returns its length; -1 if there is no such
    /// setting.
    pub setting: unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_char, usize) -> i64,
    /// Puts a value over a setting while the mod is on: 1 if done, 0 if
    /// there is no such setting.
    pub set_setting: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> i32,
    pub clear_setting: unsafe extern "C" fn(*mut c_void, *const c_char),
    /// Seconds since the game started, and frames.
    pub time: unsafe extern "C" fn(*mut c_void) -> f64,
    pub frame: unsafe extern "C" fn(*mut c_void) -> u64,
    // API 2: the game's world (pause.rs).
    /// 1 if this build of the game can be paused.
    pub can_pause: unsafe extern "C" fn(*mut c_void) -> i32,
    /// Asks for the world to stand still (1) or lets it go (0).
    pub pause: unsafe extern "C" fn(*mut c_void, i32),
    /// 1 while the world stands still, for any reason (a menu too).
    pub paused: unsafe extern "C" fn(*mut c_void) -> i32,
    /// The world's speed asked for: 1 the game's own, 0.25 a quarter;
    /// below 0, as the game goes.
    pub set_game_speed: unsafe extern "C" fn(*mut c_void, f64),
    pub game_speed: unsafe extern "C" fn(*mut c_void) -> f64,
    /// While it stands still, moves it on by so many frames.
    pub step: unsafe extern "C" fn(*mut c_void, u32),
}

type StartFn = unsafe extern "C" fn(*const NaHost) -> i32;
type FrameFn = unsafe extern "C" fn(f64);
type StopFn = unsafe extern "C" fn();

/// What a plugin's calls share with the remaster.
struct Ctx {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    log: Vec<String>,
    notices: Vec<(String, f64)>,
    overrides: Vec<(String, String)>,
    frame: Frame,
    world: WorldAsk,
}

impl Ctx {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

pub struct Plugin {
    module: HMODULE,
    frame_fn: Option<FrameFn>,
    stop_fn: Option<StopFn>,
    ctx: Box<Ctx>,
    _host: Box<NaHost>,
}

// The module handle and the host's pointers are only addresses; the plugin
// is called from one thread at a time, under the scripts' lock.
unsafe impl Send for Plugin {}

impl Plugin {
    pub fn load(path: &Path, frame: Frame) -> Result<Plugin, String> {
        unsafe {
            let module = LoadLibraryExW(&HSTRING::from(path.as_os_str()), None, LOAD_WITH_ALTERED_SEARCH_PATH).map_err(|e| format!("couldn't load it: {e}"))?;
            let Some(start) = GetProcAddress(module, s!("na_plugin_start")) else {
                let _ = FreeLibrary(module);
                return Err("it has no na_plugin_start".to_owned());
            };
            let start: StartFn = std::mem::transmute(start);
            let frame_fn: Option<FrameFn> = GetProcAddress(module, s!("na_plugin_frame")).map(|f| std::mem::transmute(f));
            let stop_fn: Option<StopFn> = GetProcAddress(module, s!("na_plugin_stop")).map(|f| std::mem::transmute(f));
            let ctx = Box::new(Ctx { inner: Mutex::new(Inner { frame, ..Default::default() }) });
            let host = Box::new(NaHost {
                api: API,
                size: std::mem::size_of::<NaHost>() as u32,
                host: &*ctx as *const Ctx as *mut c_void,
                log: host_log,
                notice: host_notice,
                setting: host_setting,
                set_setting: host_set_setting,
                clear_setting: host_clear_setting,
                time: host_time,
                frame: host_frame,
                can_pause: host_can_pause,
                pause: host_pause,
                paused: host_paused,
                set_game_speed: host_set_game_speed,
                game_speed: host_game_speed,
                step: host_step,
            });
            let code = start(&*host);
            if code != 0 {
                let _ = FreeLibrary(module);
                return Err(format!("na_plugin_start said {code}"));
            }
            Ok(Plugin { module, frame_fn, stop_fn, ctx, _host: host })
        }
    }

    pub fn frame(&mut self, frame: &Frame) {
        {
            let mut inner = self.ctx.lock();
            inner.notices.retain(|(_, until)| *until > frame.time);
            inner.frame = frame.clone();
        }
        if let Some(frame_fn) = self.frame_fn {
            unsafe { frame_fn(frame.dt) };
        }
    }

    /// Stops it and lets go of the DLL.
    pub fn stop(mut self) -> Vec<String> {
        unsafe {
            if let Some(stop_fn) = self.stop_fn {
                stop_fn();
            }
            let _ = FreeLibrary(self.module);
        }
        self.take_log()
    }

    pub fn overrides(&self) -> Vec<(String, String)> {
        self.ctx.lock().overrides.clone()
    }

    /// What it asks of the game's world; the steps asked for are taken.
    pub fn world_ask(&mut self) -> WorldAsk {
        let mut inner = self.ctx.lock();
        let ask = inner.world.clone();
        inner.world.steps = 0;
        ask
    }

    pub fn notices(&self) -> Vec<String> {
        self.ctx.lock().notices.iter().map(|(text, _)| text.clone()).collect()
    }

    pub fn take_log(&mut self) -> Vec<String> {
        std::mem::take(&mut self.ctx.lock().log)
    }
}

unsafe fn ctx<'a>(host: *mut c_void) -> Option<&'a Ctx> {
    (host as *const Ctx).as_ref()
}

unsafe fn text(text: *const c_char) -> Option<String> {
    (!text.is_null()).then(|| CStr::from_ptr(text).to_string_lossy().into_owned())
}

unsafe extern "C" fn host_log(host: *mut c_void, line: *const c_char) {
    if let (Some(ctx), Some(line)) = (ctx(host), text(line)) {
        ctx.lock().log.push(line);
    }
}

unsafe extern "C" fn host_notice(host: *mut c_void, line: *const c_char, seconds: f64) {
    if let (Some(ctx), Some(line)) = (ctx(host), text(line)) {
        let mut inner = ctx.lock();
        let until = inner.frame.time + if seconds.is_finite() { seconds.clamp(0.1, 60.0) } else { 4.0 };
        inner.notices.retain(|(t, _)| *t != line);
        inner.notices.push((line, until));
        let len = inner.notices.len();
        if len > 4 {
            inner.notices.drain(..len - 4);
        }
    }
}

unsafe extern "C" fn host_setting(host: *mut c_void, key: *const c_char, out: *mut c_char, room: usize) -> i64 {
    let (Some(ctx), Some(key)) = (ctx(host), text(key)) else { return -1 };
    let Some(value) = ctx.lock().frame.settings.get(&key.to_ascii_lowercase()).cloned() else { return -1 };
    if !out.is_null() && room > 0 {
        let n = value.len().min(room - 1);
        std::ptr::copy_nonoverlapping(value.as_ptr(), out as *mut u8, n);
        *out.add(n) = 0;
    }
    value.len() as i64
}

unsafe extern "C" fn host_set_setting(host: *mut c_void, key: *const c_char, value: *const c_char) -> i32 {
    let (Some(ctx), Some(key), Some(value)) = (ctx(host), text(key), text(value)) else { return 0 };
    let key = key.to_ascii_lowercase();
    let mut inner = ctx.lock();
    if !inner.frame.settings.contains_key(&key) {
        return 0;
    }
    match inner.overrides.iter_mut().find(|(k, _)| *k == key) {
        Some(entry) => entry.1 = value,
        None => inner.overrides.push((key, value)),
    }
    1
}

unsafe extern "C" fn host_clear_setting(host: *mut c_void, key: *const c_char) {
    if let (Some(ctx), Some(key)) = (ctx(host), text(key)) {
        let key = key.to_ascii_lowercase();
        ctx.lock().overrides.retain(|(k, _)| *k != key);
    }
}

unsafe extern "C" fn host_time(host: *mut c_void) -> f64 {
    ctx(host).map_or(0.0, |ctx| ctx.lock().frame.time)
}

unsafe extern "C" fn host_frame(host: *mut c_void) -> u64 {
    ctx(host).map_or(0, |ctx| ctx.lock().frame.frame)
}

unsafe extern "C" fn host_can_pause(host: *mut c_void) -> i32 {
    ctx(host).map_or(0, |ctx| ctx.lock().frame.world.can_pause as i32)
}

unsafe extern "C" fn host_pause(host: *mut c_void, on: i32) {
    if let Some(ctx) = ctx(host) {
        ctx.lock().world.pause = on != 0;
    }
}

unsafe extern "C" fn host_paused(host: *mut c_void) -> i32 {
    ctx(host).map_or(0, |ctx| ctx.lock().frame.world.paused as i32)
}

unsafe extern "C" fn host_set_game_speed(host: *mut c_void, speed: f64) {
    if let Some(ctx) = ctx(host) {
        ctx.lock().world.speed = (speed.is_finite() && speed >= 0.0).then(|| speed.min(4.0));
    }
}

unsafe extern "C" fn host_game_speed(host: *mut c_void) -> f64 {
    ctx(host).map_or(1.0, |ctx| ctx.lock().frame.world.speed)
}

unsafe extern "C" fn host_step(host: *mut c_void, frames: u32) {
    if let Some(ctx) = ctx(host) {
        let mut inner = ctx.lock();
        inner.world.steps = inner.world.steps.saturating_add(frames).min(600);
    }
}
