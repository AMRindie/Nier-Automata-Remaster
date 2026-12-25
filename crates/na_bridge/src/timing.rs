//! What our changes cost.
//!
//! Only when dumps are on (there is a dump folder to report into). Timed
//! with D3D11 timestamp queries, one occurrence in sixteen, and read back
//! frames later without blocking:
//!
//! * a full-screen draw made with a replaced pixel shader bound: averaged
//!   separately for our shader and for the game's own, which runs in the same
//!   draw when replacements are switched off
//! * the whole sun shadow pass, from the atlas being bound to it being
//!   unbound: averaged separately for the enlarged atlas and for the game's
//!   own size (`shadows.native`)
//! * the ambient occlusion passes, each on its own
//!
//! and, with the CPU's clock, the time the render thread spends in the
//! ambient occlusion injection and in drawing our shadow cascade.
//!
//! **A timestamp pair measures elapsed time on the GPU, not work.** If the
//! commands between the two stamps reach the GPU in two batches, the pair
//! also counts the wait for the second batch. That happened: the ambient
//! occlusion blur, sixteen texture reads a pixel at half resolution, read as
//! 4 to 5 ms. It didn't change when the blur was made four times heavier,
//! and it shrank, millisecond for millisecond, when work was added to the
//! pass before it. So in the frames that are measured, each ambient
//! occlusion pass is followed by a `Flush`, which hands its commands to the
//! GPU at once and leaves any wait outside the pair.
//!
//! Numbers mean little while another program is using the GPU, and an average
//! that spans menus and loading screens says little: `timing.reset` in the
//! dump folder zeroes them, so a figure can be taken for one scene.

use crate::{config, shaders};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11DeviceContext, ID3D11Query, D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_QUERY_DATA_TIMESTAMP_DISJOINT, D3D11_QUERY_DESC, D3D11_QUERY_TIMESTAMP,
    D3D11_QUERY_TIMESTAMP_DISJOINT,
};

/// One occurrence in this many is timed.
const EVERY: u32 = 16;
/// Measurements that can be waiting for their results at once.
const TIMERS: usize = 16;

/// What a measurement is of.
#[derive(Clone, Copy)]
pub enum Kind {
    GameShader = 0,
    OurShader = 1,
    AtlasEnlarged = 2,
    AtlasNative = 3,
    OcclusionDepth = 4,
    OcclusionMain = 5,
    OcclusionBlur = 6,
    OcclusionApply = 7,
}

struct Timer {
    disjoint: ID3D11Query,
    start: ID3D11Query,
    end: ID3D11Query,
    /// Set while its results haven't come back.
    waiting: Option<Kind>,
    /// Started, but its end hasn't been issued yet (a pass in progress).
    open: bool,
}

#[derive(Default)]
struct State {
    timers: Vec<Timer>,
    draws: u32,
    passes: u32,
    occlusions: u32,
    /// The timer measuring the shadow pass in progress.
    pass: Option<usize>,
    /// (milliseconds summed, measurements), indexed by [`Kind`].
    totals: [(f64, u32); 8],
    /// Whether this frame's ambient occlusion is one of those being timed.
    sampling: bool,
}

// The queries are only touched on the game's render thread, under the mutex.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// CPU time spent in the ambient occlusion injection: nanoseconds, and frames.
static INJECTION: (AtomicU64, AtomicU64) = (AtomicU64::new(0), AtomicU64::new(0));
/// CPU time spent drawing our shadow cascade: nanoseconds, draws, and frames.
static CASCADE: (AtomicU64, AtomicU64, AtomicU64) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));

/// True if anything is measured at all: only when there's somewhere to report it.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| config::dump_dir().is_some())
}

unsafe fn create(context: &ID3D11DeviceContext) -> Option<State> {
    let device = context.GetDevice().ok()?;
    let query = |kind| {
        let mut query: Option<ID3D11Query> = None;
        device.CreateQuery(&D3D11_QUERY_DESC { Query: kind, MiscFlags: 0 }, Some(&mut query)).ok()?;
        query
    };
    let mut timers = Vec::new();
    for _ in 0..TIMERS {
        timers.push(Timer {
            disjoint: query(D3D11_QUERY_TIMESTAMP_DISJOINT)?,
            start: query(D3D11_QUERY_TIMESTAMP)?,
            end: query(D3D11_QUERY_TIMESTAMP)?,
            waiting: None,
            open: false,
        });
    }
    Some(State { timers, ..Default::default() })
}

/// A query's result if it's ready. Never waits for the GPU.
unsafe fn result<T: Default>(context: &ID3D11DeviceContext, query: &ID3D11Query) -> Option<T> {
    let mut data = T::default();
    // Through the vtable: "not ready yet" is a success code, which the
    // wrapper would report as plain success.
    let code = (Interface::vtable(context).GetData)(
        context.as_raw(),
        query.as_raw(),
        &mut data as *mut T as *mut c_void,
        std::mem::size_of::<T>() as u32,
        D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
    );
    (code.0 == 0).then_some(data)
}

impl State {
    /// Takes in the results of earlier measurements that have arrived.
    unsafe fn collect(&mut self, context: &ID3D11DeviceContext) {
        for timer in &mut self.timers {
            let (Some(kind), false) = (timer.waiting, timer.open) else { continue };
            let Some(disjoint) = result::<D3D11_QUERY_DATA_TIMESTAMP_DISJOINT>(context, &timer.disjoint) else { continue };
            let (Some(start), Some(end)) = (result::<u64>(context, &timer.start), result::<u64>(context, &timer.end)) else { continue };
            timer.waiting = None;
            // "Disjoint" means the counter jumped (a power state change, say).
            if !disjoint.Disjoint.as_bool() && disjoint.Frequency > 0 && end >= start {
                let total = &mut self.totals[kind as usize];
                total.0 += (end - start) as f64 * 1000.0 / disjoint.Frequency as f64;
                total.1 += 1;
            }
        }
    }

    /// Starts a measurement on a free timer, if there is one.
    unsafe fn begin(&mut self, context: &ID3D11DeviceContext) -> Option<usize> {
        let index = self.timers.iter().position(|t| t.waiting.is_none() && !t.open)?;
        let timer = &mut self.timers[index];
        context.Begin(&timer.disjoint);
        context.End(&timer.start);
        timer.open = true;
        Some(index)
    }

    unsafe fn end(&mut self, context: &ID3D11DeviceContext, index: usize, kind: Kind) {
        let timer = &mut self.timers[index];
        context.End(&timer.end);
        context.End(&timer.disjoint);
        timer.open = false;
        timer.waiting = Some(kind);
    }
}

/// Locks the state, creating it on first use, and runs `with` on it.
unsafe fn with_state<R>(context: *mut c_void, with: impl FnOnce(&mut State, &ID3D11DeviceContext) -> R) -> Option<R> {
    let context = ID3D11DeviceContext::from_raw_borrowed(&context)?;
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        *guard = create(context);
    }
    guard.as_mut().map(|state| with(state, context))
}

/// Runs `draw`, a full-screen draw with a replaced shader, timing it now and then.
pub unsafe fn timed(context: *mut c_void, draw: impl FnOnce()) {
    if !on() {
        return draw();
    }
    let started = with_state(context, |state, context| {
        state.collect(context);
        state.draws += 1;
        if state.draws % EVERY == 0 { state.begin(context) } else { None }
    })
    .flatten();
    draw();
    if let Some(index) = started {
        let kind = if shaders::enabled() { Kind::OurShader } else { Kind::GameShader };
        with_state(context, |state, context| state.end(context, index, kind));
    }
}

/// Runs `work`, the ambient occlusion passes. Now and then, the [`part`]
/// calls made inside it are timed. There is no pair of stamps around the
/// whole of it: the last stamp of such a pair would sit unsent until the
/// game's next commands, and measure that wait.
pub unsafe fn ambient_occlusion(context: &ID3D11DeviceContext, work: impl FnOnce()) {
    if !on() {
        return work();
    }
    with_state(context.as_raw(), |state, context| {
        state.collect(context);
        state.occlusions += 1;
        state.sampling = state.occlusions % EVERY == 0;
    });
    work();
    with_state(context.as_raw(), |state, _| state.sampling = false);
}

/// Runs `work`, one part of the ambient occlusion passes, timing it in the
/// frames [`ambient_occlusion`] is timing.
pub unsafe fn part(context: &ID3D11DeviceContext, kind: Kind, work: impl FnOnce()) {
    if !on() {
        return work();
    }
    let started = with_state(context.as_raw(), |state, context| if state.sampling { state.begin(context) } else { None }).flatten();
    work();
    if let Some(index) = started {
        with_state(context.as_raw(), |state, context| state.end(context, index, kind));
        // So the GPU has all of this part now, and no wait for more of the
        // frame's commands falls between its two stamps.
        context.Flush();
    }
}

/// Adds one frame's CPU time in the ambient occlusion injection.
pub fn injection(took: Duration) {
    if on() {
        INJECTION.0.fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
        INJECTION.1.fetch_add(1, Ordering::Relaxed);
    }
}

/// Adds one frame's drawing of our shadow cascade.
pub fn mid_cascade(took: Duration, draws: u32) {
    if on() {
        CASCADE.0.fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
        CASCADE.1.fetch_add(draws as u64, Ordering::Relaxed);
        CASCADE.2.fetch_add(1, Ordering::Relaxed);
    }
}

/// The sun shadow atlas has just become the render target.
pub unsafe fn shadow_pass_begins(context: *mut c_void) {
    if !on() {
        return;
    }
    with_state(context, |state, context| {
        state.collect(context);
        state.passes += 1;
        if state.pass.is_none() && state.passes % EVERY == 0 {
            state.pass = state.begin(context);
        }
    });
}

/// The sun shadow atlas has just stopped being the render target. `native`
/// says the pass drew at the game's own size, not the enlarged one.
pub unsafe fn shadow_pass_ends(context: *mut c_void, native: bool) {
    if !on() {
        return;
    }
    with_state(context, |state, context| {
        if let Some(index) = state.pass.take() {
            state.end(context, index, if native { Kind::AtlasNative } else { Kind::AtlasEnlarged });
        }
    });
}

/// Logs the averages so far, if anything has been measured.
pub fn report() {
    let guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = guard.as_ref() else { return };
    let average = |kind: Kind| match state.totals[kind as usize] {
        (_, 0) => "not measured".to_owned(),
        (sum, count) => format!("{:.3} ms (n={count})", sum / count as f64),
    };
    let measured = |kinds: &[Kind]| kinds.iter().any(|k| state.totals[*k as usize].1 > 0);
    if measured(&[Kind::OurShader, Kind::GameShader]) {
        log!("GPU time of full-screen draws with a replaced shader: ours {}, the game's {}", average(Kind::OurShader), average(Kind::GameShader));
    }
    const OCCLUSION: [Kind; 4] = [Kind::OcclusionDepth, Kind::OcclusionMain, Kind::OcclusionBlur, Kind::OcclusionApply];
    if measured(&OCCLUSION) {
        let sum: f64 = OCCLUSION.iter().map(|k| state.totals[*k as usize]).filter(|t| t.1 > 0).map(|(sum, count)| sum / count as f64).sum();
        log!(
            "GPU time of ambient occlusion: {sum:.3} ms; depth {}, occlusion {}, blur {}, apply {}",
            average(Kind::OcclusionDepth),
            average(Kind::OcclusionMain),
            average(Kind::OcclusionBlur),
            average(Kind::OcclusionApply)
        );
    }
    let (nanos, frames) = (INJECTION.0.load(Ordering::Relaxed), INJECTION.1.load(Ordering::Relaxed));
    if frames > 0 {
        log!("CPU time of the ambient occlusion injection: {:.3} ms a frame (n={frames})", nanos as f64 / frames as f64 / 1e6);
    }
    let (nanos, draws, frames) = (CASCADE.0.load(Ordering::Relaxed), CASCADE.1.load(Ordering::Relaxed), CASCADE.2.load(Ordering::Relaxed));
    if frames > 0 {
        log!(
            "CPU time of drawing our shadow cascade: {:.3} ms a frame for {} draws (n={frames})",
            nanos as f64 / frames as f64 / 1e6,
            draws / frames
        );
    }
    if measured(&[Kind::AtlasEnlarged, Kind::AtlasNative]) {
        log!("GPU time of the sun shadow pass: enlarged atlas {}, the game's size {}", average(Kind::AtlasEnlarged), average(Kind::AtlasNative));
    }
}

/// Forgets every average, so the next report covers only what follows.
pub fn reset() {
    if let Some(state) = STATE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        state.totals = Default::default();
    }
    for counter in [&INJECTION.0, &INJECTION.1, &CASCADE.0, &CASCADE.1, &CASCADE.2] {
        counter.store(0, Ordering::Relaxed);
    }
}
