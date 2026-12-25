//! # na_example_plugin — a native plugin for the remaster's mods
//!
//! Built as `example_plugin.dll` for the stand-in game's check of the mods'
//! native code (`na_bridge_host`), and a start for anyone writing one in
//! Rust. It says hello in a notice, and how many frames it ran for when it
//! stops. `mods/na_plugin.h` is the same interface for C and C++.

use std::ffi::{c_char, c_void, CString};
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

/// `NaHost` from `mods/na_plugin.h`.
#[repr(C)]
pub struct NaHost {
    pub api: u32,
    pub size: u32,
    pub host: *mut c_void,
    pub log: unsafe extern "C" fn(*mut c_void, *const c_char),
    pub notice: unsafe extern "C" fn(*mut c_void, *const c_char, f64),
    pub setting: unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_char, usize) -> i64,
    pub set_setting: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> i32,
    pub clear_setting: unsafe extern "C" fn(*mut c_void, *const c_char),
    pub time: unsafe extern "C" fn(*mut c_void) -> f64,
    pub frame: unsafe extern "C" fn(*mut c_void) -> u64,
}

static HOST: AtomicPtr<NaHost> = AtomicPtr::new(std::ptr::null_mut());
static FRAMES: AtomicU64 = AtomicU64::new(0);

fn host() -> Option<&'static NaHost> {
    unsafe { HOST.load(Ordering::Acquire).as_ref() }
}

fn log(text: &str) {
    if let (Some(host), Ok(text)) = (host(), CString::new(text)) {
        unsafe { (host.log)(host.host, text.as_ptr()) };
    }
}

fn notice(text: &str, seconds: f64) {
    if let (Some(host), Ok(text)) = (host(), CString::new(text)) {
        unsafe { (host.notice)(host.host, text.as_ptr(), seconds) };
    }
}

/// A setting's value, by its name in `na_bridge_settings.txt`.
fn setting(key: &str) -> Option<String> {
    let (host, key) = (host()?, CString::new(key).ok()?);
    let mut out = [0u8; 64];
    let len = unsafe { (host.setting)(host.host, key.as_ptr(), out.as_mut_ptr() as *mut c_char, out.len()) };
    (len >= 0).then(|| String::from_utf8_lossy(&out[..(len as usize).min(out.len() - 1)]).into_owned())
}

#[no_mangle]
pub unsafe extern "C" fn na_plugin_start(host: *const NaHost) -> i32 {
    if host.is_null() || (*host).api < 1 {
        return 1;
    }
    HOST.store(host as *mut NaHost, Ordering::Release);
    FRAMES.store(0, Ordering::Relaxed);
    notice("EXAMPLE PLUGIN   NATIVE CODE IS RUNNING", 5.0);
    log(&format!("started; level of detail is {}", setting("level_of_detail").unwrap_or_default()));
    0
}

#[no_mangle]
pub extern "C" fn na_plugin_frame(_dt: f64) {
    FRAMES.fetch_add(1, Ordering::Relaxed);
}

#[no_mangle]
pub extern "C" fn na_plugin_stop() {
    log(&format!("stopped after {} frames", FRAMES.load(Ordering::Relaxed)));
    HOST.store(std::ptr::null_mut(), Ordering::Release);
}
