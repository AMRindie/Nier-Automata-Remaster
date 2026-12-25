//! The game's sun shadows: a larger atlas, and a cascade of our own.
//!
//! The game renders its sun shadows into a 2048x2048 atlas of four
//! 1024x1024 tiles. It uses three: a cascade 41 m across around the camera,
//! one 414 m across, and a third whose size and place depend on the area.
//! Shadows between 20 m and a few hundred metres away all come from the
//! second, at 40 cm a texel. Two things are done about that here.
//!
//! # A larger atlas
//!
//! No filter can put back detail the atlas never held, so the atlas itself is
//! made larger, by `shadow_scale` (2 by default: 4096x4096). Three things
//! have to agree for that to work:
//!
//! 1. **The textures.** The atlas is three render textures the game creates
//!    together (depth, an R32F copy and an RGBA8 one). All three are created
//!    larger, and tagged on the D3D11 object.
//! 2. **Where the game draws.** It sets a 1024x1024 viewport per cascade,
//!    in pixels of the atlas it thinks it has. While a tagged texture is the
//!    render target, viewports and scissor rectangles are scaled to match.
//!    The game may set the viewport before or after it binds the target, so
//!    what it last asked for is remembered and re-applied, scaled or not,
//!    whenever the target changes.
//! 3. **Whoever reads the atlas.** Shaders sample it by UV, which doesn't
//!    care about its size, and ours asks the texture for its dimensions.
//!
//! # A cascade of our own
//!
//! The fourth tile is free, and so is the fourth matrix in the constant
//! buffer every shadow shader reads (`ShadowView_Buffer`, 368 bytes, the only
//! buffer of that size the game creates). So a cascade is added between the
//! game's first and second: the second's box, shrunk `shadow_mid` times (3
//! by default: 138 m across) around the first's.
//!
//! * **Its matrix.** The game writes the buffer once a frame, before it
//!   draws anything. That write is caught as it is unmapped: the new matrix
//!   is worked out from the two it sits between and written into the fourth
//!   place. The game snaps its cascades to whole texels so that shadows don't
//!   crawl as the camera moves, and ours is built to land on whole texels too.
//! * **Its contents.** While the game draws its second cascade, each draw is
//!   made a second time into the fourth tile, with the casters' constant
//!   buffer (slot 5) swapped for one of ours holding the new matrix. The
//!   game has already culled those draws for the larger box, so nothing that
//!   belongs in the smaller one is missing.
//! * **Its readers.** Our receiver shader looks in it after the first
//!   cascade. The game's own shaders go through the cascades in order, so
//!   they only reach it where the other three have nothing, and it holds
//!   real shadows there too.
//!
//! The matrix is only handed to the shaders once a frame has actually drawn
//! the cascade, so a scene whose shadow pass isn't laid out as expected is
//! left exactly as it was.
//!
//! # Test switches (files in the dump folder)
//!
//! * `shadows.native`: viewports aren't scaled, so everything is drawn at the
//!   game's own size into the top-left corner of the enlarged textures. The
//!   shader reading the atlas has to be told (`ATLAS_USED` in our receiver);
//!   the game's own receiver can't be, so use the switch only with ours.
//! * `shadows.nomid`: no cascade of our own.

use crate::config;
use crate::hook::Hook;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11DeviceChild, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D, ID3D11View, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_DEPTH_STENCIL,
    D3D11_BIND_RENDER_TARGET, D3D11_BUFFER_DESC, D3D11_RENDER_TARGET_VIEW_DESC, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32_FLOAT};

/// The atlas as the game creates it, and one cascade's tile in it.
const ATLAS_SIZE: u32 = 2048;
const TILE: f32 = 1024.0;
/// Private-data key on the atlas's textures. The value is the scale.
const ENLARGED: GUID = GUID::from_u128(0x6e615f62_7269_6467_655f_736861_646f77);
/// `D3D11_KEEP_RENDER_TARGETS_AND_DEPTH_STENCIL`: the call leaves the targets alone.
const KEEP_TARGETS: u32 = 0xffff_ffff;
/// D3D11 allows this many viewports and scissor rectangles.
const MAX_RECTS: usize = 16;

/// `ShadowView_Buffer`: its size, and where things are in it, counted in floats.
const SHADOW_BUFFER_BYTES: u32 = 368;
const SHADOW_VIEW_AT: usize = 12;
const CASCADES_AT: usize = 28;
/// The vertex-shader slot shadow casters take their cascade's two matrices
/// from (`tmp_ShadowViewProj`, `tmp_ShadowView`), and that buffer's size.
const CASTER_SLOT: u32 = 5;
const CASTER_BYTES: u32 = 128;

// ID3D11DeviceContext vtable slots.
const SLOT_OM_SET_RENDER_TARGETS: usize = 33;
const SLOT_OM_SET_RENDER_TARGETS_AND_UAVS: usize = 34;
const SLOT_RS_SET_VIEWPORTS: usize = 44;
const SLOT_RS_SET_SCISSOR_RECTS: usize = 45;

static OM_SET_RENDER_TARGETS: Hook = Hook::new();
static OM_SET_RENDER_TARGETS_AND_UAVS: Hook = Hook::new();
static RS_SET_VIEWPORTS: Hook = Hook::new();
static RS_SET_SCISSOR_RECTS: Hook = Hook::new();

static ENLARGED_COUNT: AtomicU32 = AtomicU32::new(0);
/// The test switch: draw into the enlarged atlas at the game's own size.
static NATIVE: AtomicBool = AtomicBool::new(false);

pub fn set_native(on: bool) {
    if NATIVE.swap(on, Ordering::Relaxed) != on && scale() > 1 {
        log!("shadow atlas drawn at {}", if on { "the game's own size (test switch)" } else { "its enlarged size" });
    }
}

/// How much viewports are scaled while the atlas is bound.
fn draw_scale() -> u32 {
    if NATIVE.load(Ordering::Relaxed) { 1 } else { scale() }
}

/// A setting read once: `read` gives its value, which mustn't be `u32::MAX`.
fn once(cell: &AtomicU32, read: impl FnOnce() -> u32) -> u32 {
    match cell.load(Ordering::Relaxed) {
        u32::MAX => {
            let value = read();
            cell.store(value, Ordering::Relaxed);
            value
        }
        value => value,
    }
}

/// How many times larger the atlas is made, each way. 1 leaves it alone.
pub fn scale() -> u32 {
    static SCALE: AtomicU32 = AtomicU32::new(u32::MAX);
    once(&SCALE, || config::number("NA_BRIDGE_SHADOW_SCALE", "shadow_scale").unwrap_or(2).clamp(1, 4))
}

/// How many times smaller than the game's second cascade ours is, each way.
/// 0: there is none.
pub fn mid_zoom() -> u32 {
    static ZOOM: AtomicU32 = AtomicU32::new(u32::MAX);
    once(&ZOOM, || match config::number("NA_BRIDGE_SHADOW_MID", "shadow_mid").unwrap_or(3) {
        0 | 1 => 0,
        zoom => zoom.min(6),
    })
}

/// Which of the game's passes its draws are going into now, as far as the
/// render targets say.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Pass {
    /// Anything else: full-screen passes, the interface.
    Other = 0,
    /// The sun's shadow maps (the atlas is the target).
    Shadow = 1,
    /// The depth pre-pass: a linear depth target with a depth buffer.
    Depth = 2,
    /// The lit scene: an HDR colour target with the depth pre-pass's own
    /// depth buffer. That is the main forward pass, and also the passes
    /// that add to it afterwards; not the side passes that draw the scene's
    /// skin, say, into buffers of their own.
    Colour = 3,
}

static PASS: AtomicU8 = AtomicU8::new(Pass::Other as u8);
/// The size of the last depth pre-pass's target (width in the high half):
/// the scene's size. A colour pass is one of that size, which leaves out
/// whatever the game renders small on the side.
static SCENE_SIZE: AtomicU64 = AtomicU64::new(0);
/// The last depth pre-pass's depth buffer (the texture, not a view of it).
static SCENE_DEPTH: AtomicUsize = AtomicUsize::new(0);
/// Whether this frame's depth pre-pass has been seen yet.
static SCENE_SEEN: AtomicBool = AtomicBool::new(false);
/// The last depth pre-pass's colour target, which holds the game's "linear
/// depth": the view the game bound, kept alive here.
static SCENE_LINEAR: Mutex<Option<ID3D11RenderTargetView>> = Mutex::new(None);

/// The scene's size, as the last depth pre-pass drew it.
pub fn scene_size() -> (u32, u32) {
    let size = SCENE_SIZE.load(Ordering::Relaxed);
    ((size >> 32) as u32, size as u32)
}

/// The target the game's depth pre-pass writes its linear depth to, if one
/// has been seen and it is still the size of the scene.
pub fn scene_linear() -> Option<ID3D11RenderTargetView> {
    SCENE_LINEAR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

#[inline]
/// Which of the game's own shadow maps it is drawing into now: 0 to 3 by
/// where its viewport is in the atlas (two maps by two), or 7 if that
/// can't be told.
pub fn cascade_now() -> u8 {
    let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let v = state.viewports[0];
    if !state.bound || state.viewport_count == 0 || v.Width <= 0.0 || v.Height <= 0.0 {
        return 7;
    }
    let (x, y) = ((v.TopLeftX / v.Width).round() as i32, (v.TopLeftY / v.Height).round() as i32);
    if (0..2).contains(&x) && (0..2).contains(&y) {
        (x + 2 * y) as u8
    } else {
        7
    }
}

pub fn pass() -> Pass {
    match PASS.load(Ordering::Relaxed) {
        1 => Pass::Shadow,
        2 => Pass::Depth,
        3 => Pass::Colour,
        _ => Pass::Other,
    }
}

/// The pass a set of render targets belongs to.
unsafe fn classify(colour: *mut c_void, depth: *mut c_void, atlas: bool) -> Pass {
    if atlas {
        return Pass::Shadow;
    }
    if depth.is_null() {
        return Pass::Other;
    }
    let Some(view) = ID3D11RenderTargetView::from_raw_borrowed(&colour) else { return Pass::Other };
    let mut desc = D3D11_RENDER_TARGET_VIEW_DESC::default();
    view.GetDesc(&mut desc);
    if desc.Format != DXGI_FORMAT_R32_FLOAT && desc.Format != DXGI_FORMAT_R11G11B10_FLOAT {
        return Pass::Other;
    }
    let size = (|| {
        let texture: ID3D11Texture2D = view.GetResource().ok()?.cast().ok()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        Some((desc.Width as u64) << 32 | desc.Height as u64)
    })();
    let Some(size) = size else { return Pass::Other };
    let depth_buffer = ID3D11View::from_raw_borrowed(&depth).and_then(|view| view.GetResource().ok()).map_or(0, |resource| resource.as_raw() as usize);
    if desc.Format == DXGI_FORMAT_R32_FLOAT {
        // The frame's first such pass is the scene's. A later one with a
        // depth buffer of its own is a side pass (the game lays down depth
        // for a character's skin on its own, for one): taking that for the
        // scene's would leave the lit pass, which uses the first one's
        // depth buffer, unrecognised.
        if SCENE_SEEN.swap(true, Ordering::Relaxed) && (size != SCENE_SIZE.load(Ordering::Relaxed) || depth_buffer != SCENE_DEPTH.load(Ordering::Relaxed)) {
            return Pass::Other;
        }
        SCENE_SIZE.store(size, Ordering::Relaxed);
        SCENE_DEPTH.store(depth_buffer, Ordering::Relaxed);
        let mut linear = SCENE_LINEAR.lock().unwrap_or_else(|e| e.into_inner());
        if linear.as_ref().map(|view| view.as_raw()) != Some(view.as_raw()) {
            *linear = Some(view.clone());
        }
        Pass::Depth
    } else if size == SCENE_SIZE.load(Ordering::Relaxed) && depth_buffer == SCENE_DEPTH.load(Ordering::Relaxed) {
        Pass::Colour
    } else {
        Pass::Other
    }
}

/// If `desc` is one of the atlas's textures, the description to create it
/// with instead (the same one, if the atlas isn't being enlarged).
pub fn enlarged(desc: &D3D11_TEXTURE2D_DESC) -> Option<D3D11_TEXTURE2D_DESC> {
    let produced = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_DEPTH_STENCIL.0) as u32;
    let is_atlas = desc.Width == ATLAS_SIZE
        && desc.Height == ATLAS_SIZE
        && desc.MipLevels == 1
        && desc.ArraySize == 1
        && desc.SampleDesc.Count == 1
        && desc.Usage == D3D11_USAGE_DEFAULT
        && desc.BindFlags & produced != 0;
    is_atlas.then(|| D3D11_TEXTURE2D_DESC { Width: ATLAS_SIZE * scale(), Height: ATLAS_SIZE * scale(), ..*desc })
}

/// Marks `texture`, just created from an [`enlarged`] description.
pub unsafe fn tag(texture: *mut c_void, desc: &D3D11_TEXTURE2D_DESC) {
    let scale = scale();
    if let Some(child) = ID3D11DeviceChild::from_raw_borrowed(&texture) {
        let _ = child.SetPrivateData(&ENLARGED, 4, Some(&scale as *const u32 as *const c_void));
    }
    let count = ENLARGED_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    if count <= 8 && scale > 1 {
        log!("shadow atlas texture (DXGI {}) created at {}x{} in place of {ATLAS_SIZE}x{ATLAS_SIZE}", desc.Format.0, desc.Width, desc.Height);
    }
}

/// True if the texture behind `view` is one of the atlas's.
unsafe fn is_atlas(view: *mut c_void) -> bool {
    let Some(view) = ID3D11View::from_raw_borrowed(&view) else { return false };
    let Ok(resource) = view.GetResource() else { return false };
    let (mut value, mut size) = (0u32, 4u32);
    resource.GetPrivateData(&ENLARGED, &mut size, Some(&mut value as *mut u32 as *mut c_void)).is_ok()
}

/// What the game last asked for, and whether the atlas is the target now.
struct State {
    bound: bool,
    viewports: [D3D11_VIEWPORT; MAX_RECTS],
    viewport_count: usize,
    scissors: [RECT; MAX_RECTS],
    scissor_count: usize,
}

static STATE: Mutex<State> = Mutex::new(State {
    bound: false,
    viewports: [D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: 0.0, Height: 0.0, MinDepth: 0.0, MaxDepth: 0.0 }; MAX_RECTS],
    viewport_count: 0,
    scissors: [RECT { left: 0, top: 0, right: 0, bottom: 0 }; MAX_RECTS],
    scissor_count: 0,
});

type SetViewportsFn = unsafe extern "system" fn(*mut c_void, u32, *const D3D11_VIEWPORT);
type SetScissorsFn = unsafe extern "system" fn(*mut c_void, u32, *const RECT);

fn scaled_viewports(viewports: &[D3D11_VIEWPORT], by: f32) -> [D3D11_VIEWPORT; MAX_RECTS] {
    let mut out = [D3D11_VIEWPORT::default(); MAX_RECTS];
    for (o, v) in out.iter_mut().zip(viewports) {
        *o = D3D11_VIEWPORT { TopLeftX: v.TopLeftX * by, TopLeftY: v.TopLeftY * by, Width: v.Width * by, Height: v.Height * by, ..*v };
    }
    out
}

fn scaled_scissors(rects: &[RECT], by: i32) -> [RECT; MAX_RECTS] {
    let mut out = [RECT::default(); MAX_RECTS];
    for (o, r) in out.iter_mut().zip(rects) {
        *o = RECT { left: r.left * by, top: r.top * by, right: r.right * by, bottom: r.bottom * by };
    }
    out
}

/// Called after the render targets change: if the atlas came into or went
/// out of use, what the game last asked for is applied again at the right scale.
unsafe fn targets_changed(context: *mut c_void, bound: bool) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.bound == bound {
        return;
    }
    state.bound = bound;
    if bound {
        crate::timing::shadow_pass_begins(context);
    } else {
        crate::timing::shadow_pass_ends(context, draw_scale() == 1);
    }
    refresh_duplicating(&state);
    let by = if bound { draw_scale() } else { 1 };
    if by == 1 && scale() == 1 {
        return;
    }
    if state.viewport_count > 0 {
        let set: SetViewportsFn = std::mem::transmute(RS_SET_VIEWPORTS.original());
        set(context, state.viewport_count as u32, scaled_viewports(&state.viewports[..state.viewport_count], by as f32).as_ptr());
    }
    if state.scissor_count > 0 {
        let set: SetScissorsFn = std::mem::transmute(RS_SET_SCISSOR_RECTS.original());
        set(context, state.scissor_count as u32, scaled_scissors(&state.scissors[..state.scissor_count], by as i32).as_ptr());
    }
}

unsafe extern "system" fn om_set_render_targets_hook(this: *mut c_void, count: u32, views: *const *mut c_void, depth: *mut c_void) {
    let original: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void, *mut c_void) = std::mem::transmute(OM_SET_RENDER_TARGETS.original());
    if pass() == Pass::Colour {
        crate::remake::leaving_scene(this);
    }
    original(this, count, views, depth);
    let colour = if count > 0 && !views.is_null() { *views } else { std::ptr::null_mut() };
    let atlas = is_atlas(depth) || is_atlas(colour);
    let pass = classify(colour, depth, atlas);
    PASS.store(pass as u8, Ordering::Relaxed);
    said(colour, depth, pass);
    targets_changed(this, atlas);
}

/// How many more changes of render targets are to be logged
/// (`passes.log` in the dump folder asks for a few frames' worth).
static SAYING: AtomicU32 = AtomicU32::new(0);

pub fn say_passes(changes: u32) {
    SAYING.store(changes, Ordering::Relaxed);
}

/// Logs one change of render targets and what it was taken for.
unsafe fn said(colour: *mut c_void, depth: *mut c_void, pass: Pass) {
    if SAYING.load(Ordering::Relaxed) == 0 {
        return;
    }
    SAYING.fetch_sub(1, Ordering::Relaxed);
    let target = ID3D11RenderTargetView::from_raw_borrowed(&colour).map(|view| {
        let mut desc = D3D11_RENDER_TARGET_VIEW_DESC::default();
        view.GetDesc(&mut desc);
        let size = view.GetResource().ok().and_then(|resource| resource.cast::<ID3D11Texture2D>().ok()).map(|texture| {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            (desc.Width, desc.Height)
        });
        (desc.Format.0, size, view.GetResource().map_or(0, |resource| resource.as_raw() as usize))
    });
    let depth_buffer = ID3D11View::from_raw_borrowed(&depth).and_then(|view| view.GetResource().ok()).map_or(0, |resource| resource.as_raw() as usize);
    log!("targets: {target:x?} depth {depth_buffer:#x} -> {pass:?} (the scene's depth is {:#x})", SCENE_DEPTH.load(Ordering::Relaxed));
}

unsafe extern "system" fn om_set_render_targets_and_uavs_hook(
    this: *mut c_void,
    count: u32,
    views: *const *mut c_void,
    depth: *mut c_void,
    uav_start: u32,
    uav_count: u32,
    uavs: *const *mut c_void,
    initial_counts: *const u32,
) {
    let original: unsafe extern "system" fn(*mut c_void, u32, *const *mut c_void, *mut c_void, u32, u32, *const *mut c_void, *const u32) =
        std::mem::transmute(OM_SET_RENDER_TARGETS_AND_UAVS.original());
    if count != KEEP_TARGETS && pass() == Pass::Colour {
        crate::remake::leaving_scene(this);
    }
    original(this, count, views, depth, uav_start, uav_count, uavs, initial_counts);
    if count != KEEP_TARGETS {
        let colour = if count > 0 && !views.is_null() { *views } else { std::ptr::null_mut() };
        let atlas = is_atlas(depth) || is_atlas(colour);
        PASS.store(classify(colour, depth, atlas) as u8, Ordering::Relaxed);
        targets_changed(this, atlas);
    }
}

unsafe extern "system" fn rs_set_viewports_hook(this: *mut c_void, count: u32, viewports: *const D3D11_VIEWPORT) {
    let original: SetViewportsFn = std::mem::transmute(RS_SET_VIEWPORTS.original());
    if viewports.is_null() || count as usize > MAX_RECTS {
        return original(this, count, viewports);
    }
    let asked = std::slice::from_raw_parts(viewports, count as usize);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.viewports[..asked.len()].copy_from_slice(asked);
    state.viewport_count = asked.len();
    refresh_duplicating(&state);
    if state.bound {
        original(this, count, scaled_viewports(asked, draw_scale() as f32).as_ptr())
    } else {
        original(this, count, viewports)
    }
}

unsafe extern "system" fn rs_set_scissor_rects_hook(this: *mut c_void, count: u32, rects: *const RECT) {
    let original: SetScissorsFn = std::mem::transmute(RS_SET_SCISSOR_RECTS.original());
    if rects.is_null() || count as usize > MAX_RECTS {
        return original(this, count, rects);
    }
    let asked = std::slice::from_raw_parts(rects, count as usize);
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    state.scissors[..asked.len()].copy_from_slice(asked);
    state.scissor_count = asked.len();
    if state.bound {
        original(this, count, scaled_scissors(asked, draw_scale() as i32).as_ptr())
    } else {
        original(this, count, rects)
    }
}

pub unsafe fn hook_context(context: *mut c_void) -> anyhow::Result<()> {
    let vtable = *(context as *const *const usize);
    let slot = |n: usize| vtable.add(n).read();
    OM_SET_RENDER_TARGETS.attach(slot(SLOT_OM_SET_RENDER_TARGETS), om_set_render_targets_hook as *const ())?;
    OM_SET_RENDER_TARGETS_AND_UAVS.attach(slot(SLOT_OM_SET_RENDER_TARGETS_AND_UAVS), om_set_render_targets_and_uavs_hook as *const ())?;
    RS_SET_VIEWPORTS.attach(slot(SLOT_RS_SET_VIEWPORTS), rs_set_viewports_hook as *const ())?;
    RS_SET_SCISSOR_RECTS.attach(slot(SLOT_RS_SET_SCISSOR_RECTS), rs_set_scissor_rects_hook as *const ())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// A cascade of our own.

/// The game's `ShadowView_Buffer`s. Each is pinned (one reference kept for
/// good), so an address here can never come to mean some other buffer:
/// their memory is written to when they're unmapped.
static SHADOW_BUFFERS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
/// Where the one being written is mapped, or 0.
static MAPPED: AtomicUsize = AtomicUsize::new(0);
/// True while the game is drawing its second cascade and ours is wanted:
/// every draw is to be made twice.
static DUPLICATING: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Mid {
    /// What our casters' buffer should hold for the frame being drawn: the
    /// cascade's `tmp_ShadowViewProj`, then `tmp_ShadowView`. None: there is
    /// no cascade of ours this frame.
    matrices: Option<[f32; 32]>,
    /// Whether `buffer` holds `matrices`.
    uploaded: bool,
    buffer: Option<ID3D11Buffer>,
    /// Draws made into our tile in the frame being drawn, and in the last one.
    draws: u32,
    last_draws: u32,
    /// CPU time those draws have taken this frame.
    cpu: Duration,
    /// The test switch.
    off: bool,
}

// Used on the game's render thread only, under the mutex.
unsafe impl Send for Mid {}

static MID: Mutex<Mid> =
    Mutex::new(Mid { matrices: None, uploaded: false, buffer: None, draws: 0, last_draws: 0, cpu: Duration::ZERO, off: false });

fn mid() -> std::sync::MutexGuard<'static, Mid> {
    MID.lock().unwrap_or_else(|e| e.into_inner())
}

/// Switches our cascade off or back on, for comparing in one session.
pub fn set_mid_off(off: bool) {
    let mut mid = mid();
    if mid.off != off && mid_zoom() > 0 {
        log!("our shadow cascade {}", if off { "off (test switch)" } else { "on" });
    }
    mid.off = off;
}

/// Called when the game has created a buffer.
pub unsafe fn buffer_created(desc: &D3D11_BUFFER_DESC, buffer: *mut c_void) {
    if desc.ByteWidth != SHADOW_BUFFER_BYTES || desc.BindFlags & D3D11_BIND_CONSTANT_BUFFER.0 as u32 == 0 {
        return;
    }
    let Some(free) = SHADOW_BUFFERS.iter().find(|slot| slot.load(Ordering::Relaxed) == 0) else {
        return log!("more {SHADOW_BUFFER_BYTES}-byte constant buffers than expected; this one isn't watched");
    };
    if let Some(child) = ID3D11DeviceChild::from_raw_borrowed(&buffer) {
        std::mem::forget(child.clone());
        free.store(buffer as usize, Ordering::Relaxed);
    }
}

/// True if `resource` is one of the game's shadow constant buffers.
#[inline]
pub fn is_shadow_buffer(resource: *mut c_void) -> bool {
    SHADOW_BUFFERS.iter().any(|slot| slot.load(Ordering::Relaxed) == resource as usize) && !resource.is_null()
}

/// Called when a shadow constant buffer has been mapped at `memory`.
pub fn mapped(memory: usize) {
    MAPPED.store(memory, Ordering::Relaxed);
}

/// The matrix of our cascade, from the game's buffer contents: its second
/// cascade's box, made `zoom` times smaller around its first's.
fn mid_cascade(floats: &[f32], zoom: f32) -> Option<[f32; 16]> {
    let cascade = |index: usize| &floats[CASCADES_AT + 16 * index..][..16];
    let (first, second, fourth) = (cascade(0), cascade(1), cascade(3));
    // The fourth place has to be free, and the first two plain orthographic boxes.
    let affine = |m: &[f32]| m[12] == 0.0 && m[13] == 0.0 && m[14] == 0.0 && m[15] == 1.0;
    if fourth.iter().any(|v| *v != 0.0) || !affine(first) || !affine(second) {
        return None;
    }
    let length = |m: &[f32]| (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt();
    let (fine, coarse) = (length(first), length(second));
    // Ours has to fit between them, and they have to look the same way:
    // then one is the other, scaled and shifted.
    let together = (first[0] * second[0] + first[1] * second[1] + first[2] * second[2]) / (fine * coarse);
    if !(coarse > 0.0 && fine > coarse * zoom * 1.5 && together > 0.9999) {
        return None;
    }
    let ratio = coarse / fine;
    // The game keeps each cascade's shift a whole number of its texels.
    // Shrinking the second about a point that is itself on its texel grid
    // keeps ours on whole texels too, of both its own grid and the second's.
    let texel = 2.0 / TILE;
    let limit = 1.0 - 1.0 / zoom;
    let mut matrix = [0f32; 16];
    matrix.copy_from_slice(second);
    for row in 0..2 {
        // The first cascade's centre, in the second's clip space. Kept far
        // enough from the second's edge that ours doesn't hang over it.
        let centre = second[row * 4 + 3] - ratio * first[row * 4 + 3];
        let about = (centre.clamp(-limit, limit) / texel).round() * texel;
        for column in 0..3 {
            matrix[row * 4 + column] *= zoom;
        }
        matrix[row * 4 + 3] = zoom * (second[row * 4 + 3] - about);
    }
    Some(matrix)
}

/// Called just before a shadow constant buffer is unmapped: works out our
/// cascade from what the game wrote, and writes it in beside the game's.
pub unsafe fn unmapping() {
    let memory = MAPPED.swap(0, Ordering::Relaxed);
    if memory == 0 {
        return;
    }
    let floats = std::slice::from_raw_parts_mut(memory as *mut f32, SHADOW_BUFFER_BYTES as usize / 4);
    // The light's view matrix looks along the sunlight: its third row is
    // the way back to the sun.
    crate::scene::sun_seen([floats[SHADOW_VIEW_AT + 8], floats[SHADOW_VIEW_AT + 9], floats[SHADOW_VIEW_AT + 10]]);
    if mid_zoom() == 0 {
        return;
    }
    let mut mid = mid();
    mid.matrices = None;
    mid.uploaded = false;
    if mid.off {
        return;
    }
    let Some(matrix) = mid_cascade(floats, mid_zoom() as f32) else { return };
    let mut matrices = [0f32; 32];
    matrices[..16].copy_from_slice(&matrix);
    matrices[16..].copy_from_slice(&floats[SHADOW_VIEW_AT..SHADOW_VIEW_AT + 16]);
    mid.matrices = Some(matrices);
    // The shaders are only told once the cascade has really been drawn: a
    // matrix pointing at an empty tile would mean "nothing casts a shadow here".
    if mid.last_draws > 0 {
        floats[CASCADES_AT + 48..CASCADES_AT + 64].copy_from_slice(&matrix);
        // Its per-cascade parameters are the second cascade's, since it has
        // the same depth range (g_ShadowFarInv) and the same tile size
        // (g_BokeOffset), except the depth bias (g_DepthOffset): that hides
        // the atlas's coarseness, and ours is that much less coarse.
        floats[3] = floats[1];
        floats[4 + 3] = floats[4 + 1] / mid_zoom() as f32;
        floats[8 + 3] = floats[8 + 1];
    }
}

/// Works out afresh whether draws are to be made twice.
fn refresh_duplicating(state: &State) {
    let second_tile = state.viewport_count == 1 && {
        let v = &state.viewports[0];
        (v.TopLeftX, v.TopLeftY, v.Width, v.Height) == (TILE, 0.0, TILE, TILE)
    };
    DUPLICATING.store(state.bound && second_tile && mid().matrices.is_some(), Ordering::Relaxed);
}

/// True while every draw the game makes should be made a second time, with
/// [`duplicate`].
#[inline]
pub fn duplicating() -> bool {
    DUPLICATING.load(Ordering::Relaxed)
}

impl Mid {
    /// Our casters' constant buffer, holding this frame's matrices.
    unsafe fn caster_buffer(&mut self, context: &ID3D11DeviceContext) -> Option<ID3D11Buffer> {
        let matrices = self.matrices?;
        if self.buffer.is_none() {
            let desc = D3D11_BUFFER_DESC { ByteWidth: CASTER_BYTES, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            let mut buffer = None;
            if let Err(e) = context.GetDevice().and_then(|device| device.CreateBuffer(&desc, None, Some(&mut buffer))) {
                log!("our shadow cascade can't be drawn: {e}");
                self.matrices = None;
                return None;
            }
            self.buffer = buffer;
        }
        let buffer = self.buffer.clone()?;
        if !self.uploaded {
            context.UpdateSubresource(&buffer, 0, None, matrices.as_ptr() as *const c_void, 0, 0);
            self.uploaded = true;
        }
        Some(buffer)
    }
}

/// Makes a draw of the game's second cascade again, into our tile with our
/// matrix. `draw` repeats the game's draw call as it was.
pub unsafe fn duplicate(raw: *mut c_void, draw: impl FnOnce()) {
    let started = Instant::now();
    let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&raw) else { return };
    let mut mid = mid();
    let Some(ours) = mid.caster_buffer(context) else { return };

    // What's in force for the game's own draw, to put back.
    let mut game_buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.VSGetConstantBuffers(CASTER_SLOT, Some(&mut game_buffer));
    let (mut viewports, mut viewport_count) = ([D3D11_VIEWPORT::default(); MAX_RECTS], MAX_RECTS as u32);
    context.RSGetViewports(&mut viewport_count, Some(viewports.as_mut_ptr()));
    let (mut scissors, mut scissor_count) = ([RECT::default(); MAX_RECTS], MAX_RECTS as u32);
    context.RSGetScissorRects(&mut scissor_count, Some(scissors.as_mut_ptr()));

    // Straight to D3D11: these aren't the game's requests, and mustn't be
    // remembered or scaled as if they were.
    let set_viewports: SetViewportsFn = std::mem::transmute(RS_SET_VIEWPORTS.original());
    let set_scissors: SetScissorsFn = std::mem::transmute(RS_SET_SCISSOR_RECTS.original());
    let tile = TILE * draw_scale() as f32;
    let viewport = D3D11_VIEWPORT { TopLeftX: tile, TopLeftY: tile, Width: tile, Height: tile, MinDepth: viewports[0].MinDepth, MaxDepth: viewports[0].MaxDepth };
    let scissor = RECT { left: tile as i32, top: tile as i32, right: 2 * tile as i32, bottom: 2 * tile as i32 };
    context.VSSetConstantBuffers(CASTER_SLOT, Some(&[Some(ours)]));
    set_viewports(raw, 1, &viewport);
    set_scissors(raw, 1, &scissor);
    draw();
    context.VSSetConstantBuffers(CASTER_SLOT, Some(&game_buffer));
    set_viewports(raw, viewport_count, viewports.as_ptr());
    set_scissors(raw, scissor_count, scissors.as_ptr());

    mid.draws += 1;
    mid.cpu += started.elapsed();
}

/// Called at every `Present`: closes the frame's account of our cascade.
pub fn frame_ended() {
    SCENE_SEEN.store(false, Ordering::Relaxed);
    if mid_zoom() == 0 {
        return;
    }
    let mut mid = mid();
    if (mid.draws > 0) != (mid.last_draws > 0) {
        if mid.draws > 0 {
            log!("our shadow cascade is being drawn: {} draws in its first frame, {} times finer than the game's second", mid.draws, mid_zoom());
        } else if !mid.off {
            log!("our shadow cascade is no longer being drawn");
        }
    }
    if mid.draws > 0 {
        crate::timing::mid_cascade(mid.cpu, mid.draws);
    }
    mid.last_draws = mid.draws;
    mid.draws = 0;
    mid.cpu = Duration::ZERO;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shadow buffer with two cascades looking the same way: `fine` metres
    /// across, shifted by `fine_shift` texels, and ten times that.
    fn buffer(fine: f32, fine_shift: [f32; 2], coarse_shift: [f32; 2]) -> Vec<f32> {
        let mut floats = vec![0f32; SHADOW_BUFFER_BYTES as usize / 4];
        let texel = 2.0 / TILE;
        for (index, (across, shift)) in [(fine, fine_shift), (fine * 10.0, coarse_shift)].into_iter().enumerate() {
            let m = &mut floats[CASCADES_AT + 16 * index..][..16];
            (m[0], m[3]) = (2.0 / across, shift[0] * texel);
            (m[6], m[7]) = (2.0 / across, shift[1] * texel);
            (m[9], m[11], m[15]) = (0.001, 0.5, 1.0);
        }
        floats
    }

    fn apply(m: &[f32], point: [f32; 3]) -> [f32; 2] {
        [m[0] * point[0] + m[1] * point[1] + m[2] * point[2] + m[3], m[4] * point[0] + m[5] * point[1] + m[6] * point[2] + m[7]]
    }

    #[test]
    fn our_cascade_surrounds_the_first_and_stays_on_whole_texels() {
        let floats = buffer(40.0, [-37.0, 112.0], [-301.0, 77.0]);
        let (first, second) = (&floats[CASCADES_AT..][..16], &floats[CASCADES_AT + 16..][..16]);
        let ours = mid_cascade(&floats, 3.0).unwrap();

        // Three times finer than the second, and looking the same way.
        assert!((ours[0] / second[0] - 3.0).abs() < 1e-6 && (ours[6] / second[6] - 3.0).abs() < 1e-6);
        assert_eq!(&ours[8..], &second[8..], "depth is the second cascade's");

        // Every corner of the first cascade's box is inside ours.
        for corner in [[-1.0f32, -1.0], [1.0, -1.0], [-1.0, 1.0], [1.0, 1.0]] {
            let world = [(corner[0] - first[3]) / first[0], 0.0, (corner[1] - first[7]) / first[6]];
            let inside = apply(&ours, world);
            assert!(inside[0].abs() < 0.99 && inside[1].abs() < 0.99, "{corner:?} lands at {inside:?}");
        }

        // Its shift is a whole number of the second cascade's texels, which
        // is a whole number of its own.
        let texel = 2.0 / TILE;
        for shift in [ours[3], ours[7]] {
            assert!(((shift / texel).round() - shift / texel).abs() < 1e-3, "{shift}");
        }
    }

    #[test]
    fn our_cascade_stays_inside_the_second() {
        // The first cascade right in the second's corner: ours is held back
        // so that it doesn't hang over the edge.
        let texel = 2.0 / TILE;
        let floats = buffer(40.0, [0.0, 0.0], [0.95 / texel, -0.95 / texel]);
        let second = &floats[CASCADES_AT + 16..][..16];
        let ours = mid_cascade(&floats, 3.0).unwrap();
        for corner in [[-1.0f32, -1.0], [1.0, 1.0]] {
            let world = [(corner[0] - ours[3]) / ours[0], 0.0, (corner[1] - ours[7]) / ours[6]];
            let inside = apply(second, world);
            assert!(inside[0].abs() < 1.003 && inside[1].abs() < 1.003, "{inside:?}");
        }
    }

    #[test]
    fn no_cascade_of_ours_where_it_doesn_t_fit() {
        // The game using its fourth cascade.
        let mut floats = buffer(40.0, [0.0, 0.0], [0.0, 0.0]);
        floats[CASCADES_AT + 48 + 15] = 1.0;
        assert!(mid_cascade(&floats, 3.0).is_none());
        // Cascades too close in size for one to go between.
        let mut floats = buffer(40.0, [0.0, 0.0], [0.0, 0.0]);
        for value in &mut floats[CASCADES_AT + 16..][..8] {
            *value *= 4.0;
        }
        assert!(mid_cascade(&floats, 3.0).is_none());
        // No sun: nothing written.
        assert!(mid_cascade(&vec![0f32; 92], 3.0).is_none());
    }
}
