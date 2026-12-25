//! A thread that says where the remake view's frame is stuck when it
//! doesn't come: with every ray-traced setting on, the game stood still as
//! a place loaded and the log said nothing (2026-11-04). The frame's thread
//! says where it is as it goes (`na_render::gpu::at`); if no frame has come
//! for [`STALLED`], the log gets that place, and again every while it stays.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const STALLED: Duration = Duration::from_secs(4);

/// Milliseconds since `START` when the last frame began.
static LAST: AtomicU64 = AtomicU64::new(0);
static START: OnceLock<Instant> = OnceLock::new();

/// A frame of the remake view begins.
pub fn frame() {
    let start = *START.get_or_init(|| {
        let _ = std::thread::Builder::new().name("na-watchdog".into()).spawn(watch);
        Instant::now()
    });
    LAST.store(start.elapsed().as_millis() as u64, Ordering::Relaxed);
}

fn watch() {
    let mut said = 0u64;
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let Some(start) = START.get() else { continue };
        let last = LAST.load(Ordering::Relaxed);
        let now = start.elapsed().as_millis() as u64;
        let stalled = now.saturating_sub(last);
        if stalled >= STALLED.as_millis() as u64 && (said != last || stalled % 10_000 < 1000) {
            said = last;
            log!("watchdog: no frame for {:.0} s; the frame's thread was last at: {}", stalled as f64 / 1000.0, na_render::gpu::last_at());
        }
    }
}
