//! Frames a second and latency, for the menus' corner ([`crate::menu`]).
//!
//! The latency is from the game's first read of its input after a frame is
//! presented to the next `Present` returning: how old the input the frame
//! shows is when Windows is handed it. The monitor's own delay isn't in it.
//! Both are averaged over half a second, so the numbers can be read. With
//! our presenter on, the frames it puts on screen are counted apart from the
//! game's ([`displayed`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_millis(500);

static BASE: OnceLock<Instant> = OnceLock::new();
/// When the game first read its input since the last `Present`, in
/// microseconds from [`BASE`] plus one: 0 if it hasn't yet.
static FIRST_READ: AtomicU64 = AtomicU64::new(0);
/// Frames our presenter has put on screen.
static DISPLAYED: AtomicU64 = AtomicU64::new(0);

fn micros(at: Instant) -> u64 {
    at.saturating_duration_since(*BASE.get_or_init(Instant::now)).as_micros() as u64 + 1
}

/// Called from the input hooks whenever the game reads its input.
pub fn input_read() {
    let now = micros(Instant::now());
    let _ = FIRST_READ.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
}

struct Window {
    started: Instant,
    frames: u32,
    latency: u64,
    measured: u32,
    displayed: u64,
}

impl Window {
    fn new(started: Instant) -> Window {
        Window { started, frames: 0, latency: 0, measured: 0, displayed: DISPLAYED.load(Ordering::Relaxed) }
    }
}

struct Pace {
    window: Option<Window>,
    shown: Option<(f32, Option<f32>)>,
    on_screen: Option<f32>,
}

static PACE: Mutex<Pace> = Mutex::new(Pace { window: None, shown: None, on_screen: None });

/// Called by the presenter for each frame it puts on screen.
pub fn displayed() {
    DISPLAYED.fetch_add(1, Ordering::Relaxed);
}

/// Called when the game's `Present` has returned.
pub fn presented() {
    let now = Instant::now();
    let read = FIRST_READ.swap(0, Ordering::Relaxed);
    let latency = (read != 0).then(|| micros(now).saturating_sub(read));
    let mut pace = PACE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(window) = pace.window.as_mut() else {
        pace.window = Some(Window::new(now));
        return;
    };
    window.frames += 1;
    if let Some(latency) = latency {
        window.latency += latency;
        window.measured += 1;
    }
    let span = now - window.started;
    if span >= WINDOW {
        let fps = window.frames as f32 / span.as_secs_f32();
        let latency = (window.measured > 0).then(|| window.latency as f32 / window.measured as f32 / 1000.0);
        let displayed = DISPLAYED.load(Ordering::Relaxed) - window.displayed;
        pace.shown = Some((fps, latency));
        pace.on_screen = (displayed > 0).then(|| displayed as f32 / span.as_secs_f32());
        pace.window = Some(Window::new(now));
    }
}

/// The last half second's frames a second, and latency in milliseconds if
/// the game read any input in it.
pub fn shown() -> Option<(f32, Option<f32>)> {
    PACE.lock().unwrap_or_else(|e| e.into_inner()).shown
}

/// The last half second's frames a second on screen, while our presenter
/// puts them there.
pub fn on_screen() -> Option<f32> {
    PACE.lock().unwrap_or_else(|e| e.into_inner()).on_screen
}
