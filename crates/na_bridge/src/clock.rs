//! (Shelved: nothing calls [`install`] now.)
#![allow(dead_code)]

//! Pausing the game while it goes on drawing: while the F1 or F2 menu is
//! open, while a bookmark is taken (the prologue's flight moved on in the
//! forty frames one took, 2026-11-04), and while `pause.on` is in the dump
//! folder.
//!
//! The game's own code is handed a clock that stands still. Its pointers to
//! Windows' clocks (`QueryPerformanceCounter`, `timeGetTime`,
//! `GetTickCount`, `GetTickCount64`), wherever its image holds them (its
//! import table, after SteamStub has filled it), are pointed here. Nothing
//! else in the process (our renderer, DLSS, Windows' own) goes through
//! those, so only the game sees the pause. Once it is over the game's time
//! goes on from where it stood, so no time is seen to have passed.
//!
//! Whether the game's world stops with its clock, and whether its frame
//! limiter, waiting for time to pass, lets frames through at all, only the
//! game can say. So: if no frame comes for [`NO_FRAME`] while paused, the
//! pause is undone and pausing is off for the session ([`works`] says so,
//! and the log). (A trace holds the game up for seconds: bookmarks let the
//! game go before theirs.)

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{s, w, PCSTR, PCWSTR};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Memory::{VirtualProtect, VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_PROTECTION_FLAGS, PAGE_READWRITE};

/// Why the game is paused: bits of these.
pub const MENU: u32 = 1;
pub const MARK: u32 = 2;
pub const FILE: u32 = 4;

const NO_FRAME: Duration = Duration::from_millis(600);

type Qpc = unsafe extern "system" fn(*mut i64) -> i32;
type Ms32 = unsafe extern "system" fn() -> u32;
type Ms64 = unsafe extern "system" fn() -> u64;

/// The real functions, as the game's pointers held them.
struct Real {
    qpc: Qpc,
    frequency: i64,
    time_get_time: Option<Ms32>,
    tick_count: Option<Ms32>,
    tick_count_64: Option<Ms64>,
}

static REAL: OnceLock<Real> = OnceLock::new();

/// The game's time is the real one less `lag` ticks, and less what has
/// passed since `since` while paused.
struct State {
    lag: i64,
    since: Option<(i64, Instant, u64)>,
}

static STATE: Mutex<State> = Mutex::new(State { lag: 0, since: None });
static REASONS: AtomicU32 = AtomicU32::new(0);
static BROKEN: AtomicBool = AtomicBool::new(false);
/// Which clocks stand still while paused (bits of [`QPC`] and the rest):
/// the frame limiter may wait on one the world doesn't run by.
static STOPPED: AtomicU32 = AtomicU32::new(QPC | TIME_GET_TIME | TICK_COUNT | TICK_COUNT_64);
const QPC: u32 = 1;
const TIME_GET_TIME: u32 = 2;
const TICK_COUNT: u32 = 4;
const TICK_COUNT_64: u32 = 8;
/// The last value handed to the game: it never goes back.
static LAST_TICKS: AtomicU64 = AtomicU64::new(0);
static FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_FRAME_MS: AtomicU64 = AtomicU64::new(0);
static START: OnceLock<Instant> = OnceLock::new();

fn lock() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn real_ticks(real: &Real) -> i64 {
    let mut now = 0i64;
    unsafe { (real.qpc)(&mut now) };
    now
}

/// How far behind the real clock the game's is, in ticks, now.
fn lag(now: i64) -> i64 {
    lags(now).1
}

/// The lag from the pauses before this one, and with this one's so far.
fn lags(now: i64) -> (i64, i64) {
    let state = lock();
    (state.lag, state.lag + state.since.map_or(0, |(at, _, _)| (now - at).max(0)))
}

/// The places in the game's code that ask for `QueryPerformanceCounter`:
/// where, how often since the last frame, and whether it is a wait (its
/// frame limiter: it asked [`WAIT_CALLS`] times in a frame while paused).
/// A wait is handed the time as it runs, less the pauses before, so that
/// frames still come; everything else is handed the stopped clock.
struct Site {
    at: AtomicUsize,
    calls: AtomicU32,
    waits: AtomicBool,
}

const SITES: usize = 64;
const WAIT_CALLS: u32 = 32;
static SITE: [Site; SITES] = [const { Site { at: AtomicUsize::new(0), calls: AtomicU32::new(0), waits: AtomicBool::new(false) } }; SITES];
/// A wait newly found, for the watchdog to log (from the hook it can't).
static NEW_WAIT: AtomicUsize = AtomicUsize::new(0);
static PAUSED: AtomicBool = AtomicBool::new(false);

fn site(caller: usize) -> Option<&'static Site> {
    for site in &SITE {
        let at = site.at.load(Ordering::Relaxed);
        if at == caller {
            return Some(site);
        }
        if at == 0 {
            match site.at.compare_exchange(0, caller, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return Some(site),
                Err(other) if other == caller => return Some(site),
                Err(_) => continue,
            }
        }
    }
    None
}

/// What the game's pointer to `QueryPerformanceCounter` now leads to: hands
/// the caller's return address on to [`qpc_from`].
#[unsafe(naked)]
unsafe extern "system" fn qpc_hook(_out: *mut i64) -> i32 {
    core::arch::naked_asm!("mov rdx, [rsp]", "jmp {from}", from = sym qpc_from);
}

unsafe extern "system" fn qpc_from(out: *mut i64, caller: usize) -> i32 {
    let Some(real) = REAL.get() else { return 0 };
    let now = real_ticks(real);
    let stopping = STOPPED.load(Ordering::Relaxed) & QPC != 0;
    let paused = PAUSED.load(Ordering::Relaxed);
    let waits = site(caller).is_some_and(|site| {
        let calls = site.calls.fetch_add(1, Ordering::Relaxed) + 1;
        if paused && calls > WAIT_CALLS && !site.waits.swap(true, Ordering::Relaxed) {
            NEW_WAIT.store(caller, Ordering::Relaxed);
        }
        site.waits.load(Ordering::Relaxed)
    });
    let (before, all) = lags(now);
    let handed = if !stopping {
        now.max(0) as u64
    } else if waits {
        // (Not kept from going back, nor holding the others' up.)
        (now - before).max(0) as u64
    } else {
        let game = (now - all).max(0) as u64;
        LAST_TICKS.fetch_max(game, Ordering::Relaxed).max(game)
    };
    if !out.is_null() {
        unsafe { *out = handed as i64 };
    }
    1
}

fn lag_ms(real: &Real, clock: u32) -> u64 {
    if STOPPED.load(Ordering::Relaxed) & clock == 0 {
        return 0;
    }
    let now = real_ticks(real);
    (lag(now) as i128 * 1000 / real.frequency.max(1) as i128) as u64
}

unsafe extern "system" fn time_get_time_hook() -> u32 {
    let Some(real) = REAL.get() else { return 0 };
    let Some(f) = real.time_get_time else { return 0 };
    unsafe { f() }.wrapping_sub(lag_ms(real, TIME_GET_TIME) as u32)
}

unsafe extern "system" fn tick_count_hook() -> u32 {
    let Some(real) = REAL.get() else { return 0 };
    let Some(f) = real.tick_count else { return 0 };
    unsafe { f() }.wrapping_sub(lag_ms(real, TICK_COUNT) as u32)
}

unsafe extern "system" fn tick_count_64_hook() -> u64 {
    let Some(real) = REAL.get() else { return 0 };
    let Some(f) = real.tick_count_64 else { return 0 };
    unsafe { f() }.saturating_sub(lag_ms(real, TICK_COUNT_64))
}

/// Where `name` really is: what `modules` export it as (the game's pointer
/// holds whichever the loader settled on, forwarders followed).
fn addresses(modules: &[PCWSTR], names: &[PCSTR]) -> Vec<usize> {
    let mut found = Vec::new();
    for module in modules {
        let Ok(handle) = (unsafe { GetModuleHandleW(*module) }) else { continue };
        for name in names {
            if let Some(f) = unsafe { GetProcAddress(handle, *name) } {
                let at = f as usize;
                if !found.contains(&at) {
                    found.push(at);
                }
            }
        }
    }
    found
}

/// The game's image: (start, the sections that aren't code, as start and
/// length).
unsafe fn image_data() -> Option<Vec<(usize, usize)>> {
    let base = unsafe { GetModuleHandleW(PCWSTR::null()) }.ok()?.0 as usize;
    let read32 = |at: usize| unsafe { std::ptr::read_unaligned(at as *const u32) };
    let read16 = |at: usize| unsafe { std::ptr::read_unaligned(at as *const u16) };
    let nt = base + read32(base + 0x3C) as usize;
    if read32(nt) != 0x4550 {
        return None;
    }
    let sections = read16(nt + 6) as usize;
    let first = nt + 24 + read16(nt + 20) as usize;
    let mut out = Vec::new();
    for i in 0..sections {
        let header = first + i * 40;
        let size = read32(header + 8) as usize;
        let rva = read32(header + 12) as usize;
        let flags = read32(header + 36);
        // Not code (SteamStub's own section is code that may be written).
        const EXECUTE: u32 = 0x2000_0000;
        const WRITE: u32 = 0x8000_0000;
        if (flags & EXECUTE == 0 || flags & WRITE != 0) && size > 0 {
            out.push((base + rva, size));
        }
    }
    Some(out)
}

/// Points every pointer of the game's to one of `from` at `to`. How many.
unsafe fn repoint(sections: &[(usize, usize)], from: &[usize], to: usize) -> u32 {
    let mut count = 0;
    for &(start, length) in sections {
        let mut at = start;
        let end = start + length;
        while at < end {
            let mut info = MEMORY_BASIC_INFORMATION::default();
            if unsafe { VirtualQuery(Some(at as *const _), &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
                break;
            }
            let region_end = (info.BaseAddress as usize + info.RegionSize).min(end);
            if info.State == MEM_COMMIT && info.Protect.0 & 0x101 == 0 {
                // (Not PAGE_NOACCESS nor a guard page.)
                let mut slot = (at + 7) & !7;
                while slot + 8 <= region_end {
                    let value = unsafe { std::ptr::read_volatile(slot as *const usize) };
                    if from.contains(&value) {
                        let mut old = PAGE_PROTECTION_FLAGS(0);
                        if unsafe { VirtualProtect(slot as *const _, 8, PAGE_READWRITE, &mut old) }.is_ok() {
                            unsafe { std::ptr::write_volatile(slot as *mut usize, to) };
                            let _ = unsafe { VirtualProtect(slot as *const _, 8, old, &mut old) };
                            count += 1;
                        }
                    }
                    slot += 8;
                }
            }
            at = region_end;
        }
    }
    count
}

/// Points the game's clocks here. Called once the game has presented a
/// frame (its import table is filled by then).
pub fn install() {
    if REAL.get().is_some() {
        return;
    }
    let kernel = [w!("kernel32.dll"), w!("kernelbase.dll"), w!("ntdll.dll")];
    let winmm = [w!("winmm.dll"), w!("winmmbase.dll")];
    let qpc = addresses(&kernel, &[s!("QueryPerformanceCounter"), s!("RtlQueryPerformanceCounter")]);
    let frequency = addresses(&kernel, &[s!("QueryPerformanceFrequency")]);
    let (Some(&qpc_at), Some(&frequency_at)) = (qpc.first(), frequency.first()) else {
        BROKEN.store(true, Ordering::Relaxed);
        return log!("pause: no QueryPerformanceCounter found; the game can't be paused");
    };
    let time_get_time = addresses(&winmm, &[s!("timeGetTime")]);
    let tick_count = addresses(&kernel, &[s!("GetTickCount")]);
    let tick_count_64 = addresses(&kernel, &[s!("GetTickCount64")]);
    let mut hz = 0i64;
    unsafe { std::mem::transmute::<usize, Qpc>(frequency_at)(&mut hz) };
    let real = Real {
        qpc: unsafe { std::mem::transmute::<usize, Qpc>(qpc_at) },
        frequency: hz,
        time_get_time: time_get_time.first().map(|&at| unsafe { std::mem::transmute::<usize, Ms32>(at) }),
        tick_count: tick_count.first().map(|&at| unsafe { std::mem::transmute::<usize, Ms32>(at) }),
        tick_count_64: tick_count_64.first().map(|&at| unsafe { std::mem::transmute::<usize, Ms64>(at) }),
    };
    LAST_TICKS.store(real_ticks(&real).max(0) as u64, Ordering::Relaxed);
    let _ = REAL.set(real);
    let Some(sections) = (unsafe { image_data() }) else {
        BROKEN.store(true, Ordering::Relaxed);
        return log!("pause: the game's image couldn't be read; the game can't be paused");
    };
    let counts = unsafe {
        [
            repoint(&sections, &qpc, qpc_hook as *const () as usize),
            repoint(&sections, &time_get_time, time_get_time_hook as *const () as usize),
            repoint(&sections, &tick_count, tick_count_hook as *const () as usize),
            repoint(&sections, &tick_count_64, tick_count_64_hook as *const () as usize),
        ]
    };
    log!(
        "pause: the game's pointers to its clocks taken over: QueryPerformanceCounter {}, timeGetTime {}, GetTickCount {}, GetTickCount64 {}",
        counts[0],
        counts[1],
        counts[2],
        counts[3]
    );
    if counts[0] == 0 && counts[1] == 0 {
        BROKEN.store(true, Ordering::Relaxed);
        return log!("pause: none of the game's clocks found; the game can't be paused");
    }
    START.get_or_init(Instant::now);
    let _ = std::thread::Builder::new().name("na-pause-watch".into()).spawn(watch);
}

/// Whether pausing is to be had (not undone for the session because the
/// game stopped presenting under it).
pub fn works() -> bool {
    REAL.get().is_some() && !BROKEN.load(Ordering::Relaxed)
}

/// `pause.on`'s text, while it is there: which clocks stand still
/// (`qpc`, `tgt`, `tick`, `tick64`; all if it names none). A new text
/// gives pausing another chance after it failed.
pub fn file(text: Option<&str>) {
    static LAST: Mutex<Option<String>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(text) = text {
        if last.as_deref() != Some(text) {
            *last = Some(text.to_owned());
            let mut bits = 0;
            for word in text.split_whitespace() {
                bits |= match word {
                    "qpc" => QPC,
                    "tgt" => TIME_GET_TIME,
                    "tick" => TICK_COUNT,
                    "tick64" => TICK_COUNT_64,
                    _ => 0,
                };
            }
            if bits == 0 {
                bits = QPC | TIME_GET_TIME | TICK_COUNT | TICK_COUNT_64;
            }
            apply(false);
            STOPPED.store(bits, Ordering::Relaxed);
            if REAL.get().is_some() {
                BROKEN.store(false, Ordering::Relaxed);
            }
            log!("pause: clocks stopped while paused: {bits:#x} ({})", text.trim());
        }
    }
    drop(last);
    set(FILE, text.is_some());
}

/// Pauses for `reason`, or ends that reason's pause.
pub fn set(reason: u32, on: bool) {
    let reasons = if on { REASONS.fetch_or(reason, Ordering::Relaxed) | reason } else { REASONS.fetch_and(!reason, Ordering::Relaxed) & !reason };
    apply(reasons != 0 && works());
}

fn apply(pause: bool) {
    let Some(real) = REAL.get() else { return };
    let now = real_ticks(real);
    let mut state = lock();
    match (pause, state.since) {
        (true, None) => {
            state.since = Some((now, Instant::now(), FRAMES.load(Ordering::Relaxed)));
            PAUSED.store(true, Ordering::Relaxed);
        }
        (false, Some((at, _, _))) => {
            state.lag += (now - at).max(0);
            state.since = None;
            PAUSED.store(false, Ordering::Relaxed);
        }
        _ => {}
    }
}

/// The game presented a frame. While paused its limiter may not hold it
/// back (its target is from the stopped clock): held to 60 here.
pub fn presented() {
    FRAMES.fetch_add(1, Ordering::Relaxed);
    for site in &SITE {
        site.calls.store(0, Ordering::Relaxed);
    }
    let Some(start) = START.get() else { return };
    let now = start.elapsed().as_millis() as u64;
    let last = LAST_FRAME_MS.swap(now, Ordering::Relaxed);
    if PAUSED.load(Ordering::Relaxed) && now < last + 16 {
        std::thread::sleep(Duration::from_millis(last + 16 - now));
        LAST_FRAME_MS.store(start.elapsed().as_millis() as u64, Ordering::Relaxed);
    }
}

fn watch() {
    let start = *START.get_or_init(Instant::now);
    let base = unsafe { GetModuleHandleW(PCWSTR::null()) }.map_or(0, |module| module.0 as usize);
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let found = NEW_WAIT.swap(0, Ordering::Relaxed);
        if found != 0 {
            log!("pause: the game's code at exe+{:#x} waits on its clock (its frame limiter): it is let run while paused", found.wrapping_sub(base));
        }
        let Some((_, began, frames_then)) = lock().since else { continue };
        let frames = FRAMES.load(Ordering::Relaxed) - frames_then;
        let quiet = start.elapsed().saturating_sub(Duration::from_millis(LAST_FRAME_MS.load(Ordering::Relaxed)));
        // (A frame that began before the pause may still have come.)
        if quiet > NO_FRAME && began.elapsed() > NO_FRAME {
            BROKEN.store(true, Ordering::Relaxed);
            apply(false);
            log!(
                "pause: the game presented nothing for {} ms with its clocks {:#x} stopped ({frames} frames came in the pause): its frame limiter waits on them; pausing is off for this session",
                quiet.as_millis(),
                STOPPED.load(Ordering::Relaxed)
            );
        }
    }
}
