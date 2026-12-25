//! Pausing the game's world while the game goes on drawing it: while the F1
//! or F2 menu is open, while a bookmark is taken, while `pause.on` is in the
//! dump folder, and whenever a mod asks (a photo mode: [`set_mod`],
//! [`set_speed`], [`step`]).
//!
//! The game keeps one clock for its world (found 2026-11-15; exe+0x102A260
//! in the Steam build of July 2021). Once a frame it measures how long the
//! frame took, from Windows' counter, and keeps that as the frame's step in
//! 60ths of a second, held between 1 and 2 (`clock + 0xB0`). Characters,
//! enemies, animations, physics and the camera all move by that step. (So
//! stopping Windows' counter, tried first, only held the step at its least,
//! 1: the world went on.) We detour the measuring function and, after it,
//! put our own step there: the game's times the speed asked for, or nothing
//! while paused (a frame's worth for each frame stepped). A step of nothing
//! is safe: the game then stands still (seen at its start-up logos).
//!
//! What moves with the world in our own picture (wind in the plants, the
//! grass pressed down, ripples) takes [`world_rate`] too.
//!
//! The function is found by its first bytes (see [`MEASURE`]); if another
//! build of the game doesn't have them, there is no pause and the log says
//! so ([`works`]).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION};

/// Why the world is paused: bits of these.
pub const MENU: u32 = 1;
pub const MARK: u32 = 2;
pub const FILE: u32 = 4;
pub const MOD: u32 = 8;

/// The measuring function's first bytes (`clock` in rcx): it saves rbx,
/// rdi and xmm6, then asks Windows' counter (`call [QueryPerformanceCounter]`).
const MEASURE: [u8; 30] = [
    0x48, 0x89, 0x5C, 0x24, 0x10, 0x57, 0x48, 0x83, 0xEC, 0x30, 0x48, 0x8B, 0xD9, 0x0F, 0x29, 0x74, 0x24, 0x20, 0x48, 0x8D, 0x4C, 0x24, 0x40, 0x0F, 0x28, 0xF2, 0x8B, 0xFA, 0xFF, 0x15,
];
/// Where it was in the build this was found in: looked at first.
const KNOWN_MEASURE: usize = 0x14BEA0;
/// The step's place in the clock.
const STEP: usize = 0xB0;

static MEASURE_HOOK: crate::hook::Hook = crate::hook::Hook::new();
static WORKS: AtomicBool = AtomicBool::new(false);
static REASONS: AtomicU32 = AtomicU32::new(0);
/// The world's speed asked for by a mod (f32 bits; 1 when none asked).
static SPEED: AtomicU32 = AtomicU32::new(0x3F80_0000);
/// Frames still to be moved on while paused.
static STEPS: AtomicU32 = AtomicU32::new(0);
static FOUND_AT: AtomicUsize = AtomicUsize::new(0);

type Measure = unsafe extern "system" fn(*mut u8, u32, usize, f32) -> usize;

/// The game measuring its frame; then our step in place of its.
unsafe extern "system" fn measure(clock: *mut u8, a: u32, b: usize, c: f32) -> usize {
    let original: Measure = unsafe { std::mem::transmute(MEASURE_HOOK.original()) };
    let result = unsafe { original(clock, a, b, c) };
    if !clock.is_null() {
        let step = unsafe { clock.add(STEP) as *mut f32 };
        let rate = if paused() {
            // A frame stepped: the game's own step, once.
            match STEPS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |left| left.checked_sub(1)) {
                Ok(_) => 1.0,
                Err(_) => 0.0,
            }
        } else {
            speed()
        };
        if rate != 1.0 {
            unsafe { step.write(step.read() * rate) };
        }
    }
    result
}

/// Finds the world clock's measuring and detours it. Called once the
/// game's code is all there (at its first frame).
pub fn install() {
    if WORKS.load(Ordering::Acquire) || FOUND_AT.load(Ordering::Acquire) == usize::MAX {
        return;
    }
    let Some(code) = text() else {
        FOUND_AT.store(usize::MAX, Ordering::Release);
        log!("pause: the game's code wasn't found; no pause");
        return;
    };
    let base = image_base();
    let text_start = code.as_ptr() as usize - base;
    let matches = |at: usize| code.get(at..at + MEASURE.len()) == Some(&MEASURE[..]);
    let known = KNOWN_MEASURE.checked_sub(text_start).filter(|at| matches(*at));
    let found = known.or_else(|| {
        let all: Vec<usize> = (0..code.len().saturating_sub(MEASURE.len())).filter(|at| matches(*at)).collect();
        (all.len() == 1).then(|| all[0])
    });
    let Some(at) = found else {
        FOUND_AT.store(usize::MAX, Ordering::Release);
        log!("pause: the world's clock wasn't found in this build of the game; no pause");
        return;
    };
    let target = code.as_ptr() as usize + at;
    FOUND_AT.store(target, Ordering::Release);
    match unsafe { MEASURE_HOOK.attach(target, measure as *const ()) } {
        Ok(_) => {
            WORKS.store(true, Ordering::Release);
            log!("pause: the world's clock is measured at exe+{:#x}; detoured", target - base);
        }
        Err(error) => log!("pause: couldn't detour the world's clock at exe+{:#x}: {error:#}", target - base),
    }
}

/// Whether the world can be paused in this game.
pub fn works() -> bool {
    WORKS.load(Ordering::Acquire)
}

/// Pauses the world for `reason`, or lets it go for it.
pub fn set(reason: u32, on: bool) {
    if on {
        REASONS.fetch_or(reason, Ordering::AcqRel);
    } else {
        REASONS.fetch_and(!reason, Ordering::AcqRel);
    }
}

/// `pause.on` in the dump folder: what it holds doesn't matter.
pub fn file(text: Option<&str>) {
    set(FILE, text.is_some());
}

/// A mod's pause (the photo mode's).
pub fn set_mod(on: bool) {
    set(MOD, on);
}

/// Whether the world stands still now.
pub fn paused() -> bool {
    works() && REASONS.load(Ordering::Acquire) != 0
}

/// The world's speed a mod asked for: 1 is the game's own, 0.25 a quarter.
pub fn set_speed(speed: f32) {
    let speed = if speed.is_finite() { speed.clamp(0.0, 4.0) } else { 1.0 };
    SPEED.store(speed.to_bits(), Ordering::Relaxed);
}

pub fn speed() -> f32 {
    f32::from_bits(SPEED.load(Ordering::Relaxed))
}

/// While paused, moves the world on by `frames` of the game's frames.
pub fn step(frames: u32) {
    let _ = STEPS.fetch_update(Ordering::AcqRel, Ordering::Acquire, |left| Some(left.saturating_add(frames).min(600)));
}

/// How fast the world goes now, as a share of real time, for what moves
/// with it in our own picture.
pub fn world_rate() -> f32 {
    if !works() {
        1.0
    } else if paused() {
        if STEPS.load(Ordering::Relaxed) > 0 { 1.0 } else { 0.0 }
    } else {
        speed()
    }
}

fn image_base() -> usize {
    unsafe { GetModuleHandleW(None).map(|module| module.0 as usize).unwrap_or(0) }
}

/// The exe's code: its `.text` section, as loaded.
fn text() -> Option<&'static [u8]> {
    let base = image_base();
    if base == 0 {
        return None;
    }
    // The section table, from the PE headers in memory.
    let read_u32 = |at: usize| unsafe { (at as *const u32).read_unaligned() };
    let read_u16 = |at: usize| unsafe { (at as *const u16).read_unaligned() };
    let pe = base + read_u32(base + 0x3C) as usize;
    let sections = read_u16(pe + 6) as usize;
    let optional = read_u16(pe + 20) as usize;
    let table = pe + 24 + optional;
    for i in 0..sections {
        let at = table + i * 40;
        let name = unsafe { std::slice::from_raw_parts(at as *const u8, 8) };
        if name.starts_with(b".text") {
            let (size, start) = (read_u32(at + 8) as usize, read_u32(at + 12) as usize);
            // (Only what is committed and readable is looked at.)
            let mut info = MEMORY_BASIC_INFORMATION::default();
            if unsafe { VirtualQuery(Some((base + start) as *const _), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
                return None;
            }
            return Some(unsafe { std::slice::from_raw_parts((base + start) as *const u8, size) });
        }
    }
    None
}
