//! Ambient occlusion, added to a game that renders none.
//!
//! The game's material shaders can multiply each surface by an occlusion
//! texture, but with the game's own AO setting off they are also told, mesh
//! by mesh, to ignore it. So occlusion is added to the lit scene instead, by
//! four passes of ours injected at one point in the game's frame: just
//! before the full-screen draw that copies the lit opaque scene aside for
//! refraction effects (`filter09_Sub2.pso`). At that draw the game has bound
//! everything the effect needs, and nothing transparent has been drawn yet:
//!
//! * `t0`: the HDR scene colour, lit
//! * some other slot: the linear depth from the depth pre-pass
//! * `t11`: the sun shadow mask
//! * `b0`, `b10`, `b13`: the camera's and the sun's constants
//!
//! The passes (`shaders/ours/ao*.hlsl` in the pack) reuse the game's own
//! full-screen quad: each is the game's draw call made again with our pixel
//! shader, our inputs and our render target.
//!
//! 1. `ao_depth.hlsl`: the depth at half resolution, in metres
//! 2. `ao.hlsl`: occlusion from that depth, at half resolution
//! 3. `ao_blur.hlsl`: the 4x4 average that removes pass 2's sampling pattern
//! 4. `ao_apply.hlsl`: upsampled and multiplied into the game's scene colour,
//!    held back where the sun reaches
//!
//! Then everything changed is put back (render targets, viewport, blend
//! state, pixel shader, the textures in slots 0 to 3) and the game's draw
//! goes ahead. If any input is missing the frame is left alone.
//!
//! Occlusion is computed at half resolution: a quarter of the pixels, for an
//! effect that is soft anyway.
//!
//! It also has to notice when it can't run. The scene copy it hangs on has
//! been in every frame traced so far, but nothing says the game always makes
//! one, so a change either way is logged (`frame_ended`).
//!
//! How finely and how strongly come from the settings ([`set_quality`]),
//! in a constant buffer of ours at `b7` while the passes run.
//!
//! `ao.off` in the dump folder switches it off while the file exists.
//! `ao = 0` in `na_bridge.cfg` (or `NA_BRIDGE_AO=0`) switches it off for good.

use crate::{config, shaders, timing};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC, D3D11_BLEND_DEST_COLOR,
    D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_ZERO, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_RENDER_TARGET_BLEND_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R8G8_UNORM, DXGI_SAMPLE_DESC,
};

/// `filter09_Sub2.pso`: the game's copy of the lit opaque scene.
const SCENE_COPY: u64 = 0x00b6_e58d_345f_7702;
/// `modelshadernewshadowreceiver.pso`: the pass that makes the sun shadow
/// mask. Seeing it drawn is how the bridge knows the frame has a sun.
const SHADOW_MASK: u64 = 0x63fb_3637_3c54_ba3a;
/// The constant buffer slot the game keeps its camera parameters in, and
/// its size (two `float4`s).
const CAMERA_SLOT: u32 = 13;
const CAMERA_BYTES: u32 = 32;
/// Shader resource slots looked at for the linear depth, likeliest first.
const DEPTH_SLOTS: [usize; 4] = [13, 1, 6, 11];
/// Where the game leaves the sun shadow mask bound.
const MASK_SLOT: usize = 11;
/// The slots our passes bind their inputs to, and so the ones put back.
const INPUTS: usize = 4;
/// The constant buffer slot our settings go in (`AoSettings` in ao.hlsl
/// and ao_apply.hlsl); the game's buffer there is put back.
const SETTINGS_SLOT: u32 = 7;

/// Directions round each pixel and steps along each, by quality: low,
/// medium, high.
const QUALITY: [(u32, u32); 3] = [(2, 4), (3, 6), (4, 8)];
static SLICES_AND_STEPS: AtomicU32 = AtomicU32::new(QUALITY[1].0 << 16 | QUALITY[1].1);
/// The openness found is raised to this (as `f32` bits).
static STRENGTH: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// How finely occlusion is worked out and how dark it gets: the settings'
/// quality and intensity.
pub fn set_quality(level: na_config::Level, strength: f32) {
    let (slices, steps) = QUALITY[(level.pick(1, 2, 3) as usize).clamp(1, 3) - 1];
    SLICES_AND_STEPS.store(slices << 16 | steps, Ordering::Relaxed);
    STRENGTH.store(strength.max(0.0).to_bits(), Ordering::Relaxed);
}

static OFF: AtomicBool = AtomicBool::new(false);
static RELOAD: AtomicBool = AtomicBool::new(false);
static FRAMES: AtomicU64 = AtomicU64::new(0);
/// Set when the shadow mask pass is drawn, cleared when occlusion is applied.
static SUN_THIS_FRAME: AtomicBool = AtomicBool::new(false);

/// The game shader whose draw the passes are injected before.
fn anchor() -> u64 {
    static ANCHOR: AtomicU64 = AtomicU64::new(0);
    match ANCHOR.load(Ordering::Relaxed) {
        0 => {
            // The stand-in host names a shader of its own here.
            let anchor = std::env::var("NA_BRIDGE_AO_ANCHOR").ok().and_then(|h| u64::from_str_radix(h.trim(), 16).ok()).unwrap_or(SCENE_COPY);
            ANCHOR.store(anchor, Ordering::Relaxed);
            anchor
        }
        anchor => anchor,
    }
}

fn configured() -> bool {
    config::number("NA_BRIDGE_AO", "ao") != Some(0)
}

/// True if the bridge wants to know when the game binds the shader with this hash.
/// (The scene copy whether or not occlusion is wanted: the remake view's fog
/// goes in there too, see [`set_veil`].)
pub fn watches(hash: u64) -> bool {
    hash == anchor() || (hash == SHADOW_MASK && configured())
}

/// The remake view's fog for the frame being drawn, if it has one: a
/// texture of the scene's size, the light the air adds in its colour and
/// the share of the scene that comes through in its alpha
/// (`remake_fog.hlsl`). It is laid over the lit scene at the scene copy,
/// after the occlusion: occlusion is a surface's, and the air in front of
/// the surface has none of it. Taken when it is drawn, so a frame's fog is
/// laid once.
struct Pending(Option<ID3D11ShaderResourceView>);
// Set and taken on the game's render thread only.
unsafe impl Send for Pending {}
static VEIL: Mutex<Pending> = Mutex::new(Pending(None));

pub fn set_veil(fog: Option<ID3D11ShaderResourceView>) {
    VEIL.lock().unwrap_or_else(|e| e.into_inner()).0 = fog;
}

/// Switches the effect off or back on, for comparing in one session.
pub fn set_off(off: bool) {
    if OFF.swap(off, Ordering::Relaxed) != off && FRAMES.load(Ordering::Relaxed) > 0 {
        log!("ambient occlusion {}", if off { "off" } else { "on" });
    }
}

/// Has the shaders rebuilt from their files before the next frame.
pub fn reload() {
    RELOAD.store(true, Ordering::Relaxed);
}

/// A texture of ours, as a target and as an input.
struct Target {
    target: ID3D11RenderTargetView,
    view: ID3D11ShaderResourceView,
}

/// What occlusion is computed in: all half the scene's size.
struct Targets {
    /// The scene's size, which these were made for.
    scene: (u32, u32),
    half: (u32, u32),
    depth: Target,
    raw: Target,
    open: Target,
}

struct Shaders {
    depth: ID3D11PixelShader,
    occlusion: ID3D11PixelShader,
    blur: ID3D11PixelShader,
    apply: ID3D11PixelShader,
}

#[derive(Default)]
struct State {
    shaders: Option<Shaders>,
    multiply: Option<ID3D11BlendState>,
    /// Our settings for the passes (`SETTINGS_SLOT`).
    settings: Option<ID3D11Buffer>,
    targets: Option<Targets>,
    /// The game's scene colour texture, and our view to draw into it.
    scene: Option<(usize, ID3D11RenderTargetView)>,
    /// For the remake view's fog: its shader, and the blend that lays it
    /// over what is there. `veil_failed` once they couldn't be made.
    veil: Option<(ID3D11PixelShader, ID3D11BlendState)>,
    veil_failed: bool,
    /// Set when something couldn't be built: nothing more is tried until a reload.
    failed: bool,
    /// What was missing the last time a frame was skipped, to log it once.
    skipped: Option<&'static str>,
}

// Used on the game's render thread only, under the mutex.
unsafe impl Send for State {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

unsafe fn texture_of(view: &ID3D11ShaderResourceView) -> Option<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)> {
    let texture: ID3D11Texture2D = view.GetResource().ok()?.cast().ok()?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    texture.GetDesc(&mut desc);
    Some((texture, desc))
}

unsafe fn create_target(device: &ID3D11Device, (width, height): (u32, u32), format: DXGI_FORMAT) -> anyhow::Result<Target> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let (mut texture, mut target, mut view) = (None, None, None);
    device.CreateTexture2D(&desc, None, Some(&mut texture))?;
    let texture = texture.ok_or_else(|| anyhow::anyhow!("no texture"))?;
    device.CreateRenderTargetView(&texture, None, Some(&mut target))?;
    device.CreateShaderResourceView(&texture, None, Some(&mut view))?;
    Ok(Target { target: target.ok_or_else(|| anyhow::anyhow!("no target view"))?, view: view.ok_or_else(|| anyhow::anyhow!("no resource view"))? })
}

/// A blend state that multiplies what's in the target by what's drawn.
unsafe fn create_multiply(device: &ID3D11Device) -> anyhow::Result<ID3D11BlendState> {
    let mut desc = D3D11_BLEND_DESC::default();
    desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        SrcBlend: D3D11_BLEND_DEST_COLOR,
        DestBlend: D3D11_BLEND_ZERO,
        BlendOp: D3D11_BLEND_OP_ADD,
        SrcBlendAlpha: D3D11_BLEND_ZERO,
        DestBlendAlpha: D3D11_BLEND_ONE,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
    };
    let mut state = None;
    device.CreateBlendState(&desc, Some(&mut state))?;
    state.ok_or_else(|| anyhow::anyhow!("no blend state"))
}

impl State {
    /// Makes sure everything the passes need exists for a scene of this size.
    unsafe fn prepare(&mut self, device: &ID3D11Device, scene: &ID3D11Texture2D, size: (u32, u32)) -> anyhow::Result<()> {
        if self.shaders.is_none() {
            let build = |name| shaders::build_ours(device.as_raw(), name).ok_or_else(|| anyhow::anyhow!("{name} couldn't be built"));
            self.shaders = Some(Shaders { depth: build("ao_depth.hlsl")?, occlusion: build("ao.hlsl")?, blur: build("ao_blur.hlsl")?, apply: build("ao_apply.hlsl")? });
        }
        if self.multiply.is_none() {
            self.multiply = Some(create_multiply(device)?);
        }
        if self.settings.is_none() {
            let desc = D3D11_BUFFER_DESC { ByteWidth: 16, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            let mut buffer = None;
            device.CreateBuffer(&desc, None, Some(&mut buffer))?;
            self.settings = Some(buffer.ok_or_else(|| anyhow::anyhow!("no settings buffer"))?);
        }
        if !self.targets.as_ref().is_some_and(|t| t.scene == size) {
            let half = (size.0.div_ceil(2), size.1.div_ceil(2));
            self.targets = Some(Targets {
                scene: size,
                half,
                depth: create_target(device, half, DXGI_FORMAT_R32_FLOAT)?,
                raw: create_target(device, half, DXGI_FORMAT_R16G16B16A16_FLOAT)?,
                open: create_target(device, half, DXGI_FORMAT_R8G8_UNORM)?,
            });
            log!("ambient occlusion targets created at {}x{}, for a {}x{} scene", half.0, half.1, size.0, size.1);
        }
        if !self.scene.as_ref().is_some_and(|(texture, _)| *texture == scene.as_raw() as usize) {
            let mut target = None;
            device.CreateRenderTargetView(scene, None, Some(&mut target))?;
            self.scene = Some((scene.as_raw() as usize, target.ok_or_else(|| anyhow::anyhow!("no view of the scene"))?));
        }
        Ok(())
    }

    fn skip(&mut self, missing: &'static str) {
        if self.skipped != Some(missing) {
            log!("ambient occlusion skipped: {missing}");
            self.skipped = Some(missing);
        }
    }
}

/// True if `view` shows a single-sample texture of this size in this format.
unsafe fn is_full_size(view: &ID3D11ShaderResourceView, size: (u32, u32), format: DXGI_FORMAT) -> bool {
    let mut view_desc = D3D11_SHADER_RESOURCE_VIEW_DESC::default();
    view.GetDesc(&mut view_desc);
    view_desc.Format == format && texture_of(view).is_some_and(|(_, d)| (d.Width, d.Height, d.SampleDesc.Count) == (size.0, size.1, 1))
}

/// Runs the passes. `draw_quad` makes the game's full-screen draw again with
/// whatever is bound.
unsafe fn inject(state: &mut State, context: &ID3D11DeviceContext, draw_quad: &dyn Fn()) {
    // What the game has bound, which is both our input and what to put back.
    let mut bound: [Option<ID3D11ShaderResourceView>; 16] = Default::default();
    context.PSGetShaderResources(0, Some(&mut bound));
    let Some((scene, scene_desc)) = bound[0].as_ref().and_then(|v| texture_of(v)) else { return state.skip("no scene colour in slot 0") };
    // Multisampled (the game's MSAA) is fine: our passes draw into every
    // sample of it as they would into a plain one.
    if scene_desc.BindFlags & D3D11_BIND_RENDER_TARGET.0 as u32 == 0 {
        return state.skip("the texture in slot 0 isn't a render target");
    }
    let size = (scene_desc.Width, scene_desc.Height);
    let depth = DEPTH_SLOTS.iter().copied().chain(0..bound.len()).filter_map(|slot| bound[slot].clone()).find(|v| is_full_size(v, size, DXGI_FORMAT_R32_FLOAT));
    let Some(depth) = depth else { return state.skip("no linear depth bound") };
    // The shadow mask only means something in a frame that drew one.
    let sun = SUN_THIS_FRAME.swap(false, Ordering::Relaxed);
    let mask = bound[MASK_SLOT].clone().filter(|v| sun && texture_of(v).is_some_and(|(_, d)| (d.Width, d.Height) == size));
    let mut camera: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(CAMERA_SLOT, Some(&mut camera));
    let camera_bytes = camera[0].as_ref().map_or(0, |buffer| {
        let mut desc = D3D11_BUFFER_DESC::default();
        buffer.GetDesc(&mut desc);
        desc.ByteWidth
    });
    if camera_bytes != CAMERA_BYTES {
        return state.skip("no camera constants bound");
    }
    let Ok(device) = context.GetDevice() else { return };
    if let Err(e) = state.prepare(&device, &scene, size) {
        log!("ambient occlusion can't run: {e:#}");
        state.failed = true;
        return;
    }
    let (Some(shaders), Some(multiply), Some(settings), Some(targets), Some((_, scene_target))) = (&state.shaders, &state.multiply, &state.settings, &state.targets, &state.scene) else { return };
    // x: directions, y: steps along each, z: strength.
    let packed = SLICES_AND_STEPS.load(Ordering::Relaxed);
    let values: [f32; 4] = [(packed >> 16) as f32, (packed & 0xffff) as f32, f32::from_bits(STRENGTH.load(Ordering::Relaxed)), 0.0];
    context.UpdateSubresource(settings, 0, None, values.as_ptr() as *const c_void, 0, 0);
    let mut settings_before: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(SETTINGS_SLOT, Some(&mut settings_before));
    context.PSSetConstantBuffers(SETTINGS_SLOT, Some(&[Some(settings.clone())]));

    let mut targets_before: [Option<ID3D11RenderTargetView>; 8] = Default::default();
    let mut depth_before: Option<ID3D11DepthStencilView> = None;
    context.OMGetRenderTargets(Some(&mut targets_before), Some(&mut depth_before));
    let mut shader_before: Option<ID3D11PixelShader> = None;
    context.PSGetShader(&mut shader_before, None, None);
    let (mut blend_before, mut factor_before, mut mask_before) = (None, [0f32; 4], 0u32);
    context.OMGetBlendState(Some(&mut blend_before), Some(&mut factor_before), Some(&mut mask_before));
    let mut viewports_before = [D3D11_VIEWPORT::default(); 16];
    let mut viewport_count = viewports_before.len() as u32;
    context.RSGetViewports(&mut viewport_count, Some(viewports_before.as_mut_ptr()));

    let viewport = |(width, height): (u32, u32)| {
        context.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: width as f32, Height: height as f32, MaxDepth: 1.0, ..Default::default() }]));
    };
    let pass = |target: &ID3D11RenderTargetView, inputs: [Option<&ID3D11ShaderResourceView>; INPUTS], shader: &ID3D11PixelShader| {
        // The target first: binding it unbinds it anywhere it's an input.
        context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
        context.PSSetShaderResources(0, Some(&inputs.map(|view| view.cloned())));
        context.PSSetShader(shader, None);
        draw_quad();
    };
    timing::ambient_occlusion(context, || {
        use timing::Kind;
        context.OMSetBlendState(None, None, u32::MAX);
        viewport(targets.half);
        timing::part(context, Kind::OcclusionDepth, || pass(&targets.depth.target, [Some(&depth), None, None, None], &shaders.depth));
        timing::part(context, Kind::OcclusionMain, || pass(&targets.raw.target, [Some(&targets.depth.view), None, None, None], &shaders.occlusion));
        timing::part(context, Kind::OcclusionBlur, || pass(&targets.open.target, [Some(&targets.raw.view), None, None, None], &shaders.blur));
        viewport(size);
        context.OMSetBlendState(multiply, None, u32::MAX);
        timing::part(context, Kind::OcclusionApply, || {
            pass(scene_target, [Some(&targets.open.view), Some(&targets.depth.view), Some(&depth), mask.as_ref()], &shaders.apply)
        });
    });

    context.OMSetRenderTargets(Some(&targets_before), depth_before.as_ref());
    context.RSSetViewports(Some(&viewports_before[..viewport_count as usize]));
    context.OMSetBlendState(blend_before.as_ref(), Some(&factor_before), mask_before);
    context.PSSetShaderResources(0, Some(&bound[..INPUTS]));
    context.PSSetShader(shader_before.as_ref(), None);
    context.PSSetConstantBuffers(SETTINGS_SLOT, Some(&settings_before));
    FRAMES.fetch_add(1, Ordering::Relaxed);
    state.skipped = None;
}

/// Lays the remake view's fog over the lit scene, if this frame has one
/// ([`set_veil`]): one more of the game's full-screen draw, with our shader,
/// the fog as its input and the scene as its target.
unsafe fn lay_veil(state: &mut State, context: &ID3D11DeviceContext, draw_quad: &dyn Fn()) {
    let Some(fog) = VEIL.lock().unwrap_or_else(|e| e.into_inner()).0.take() else { return };
    if state.veil_failed {
        return;
    }
    let mut bound: [Option<ID3D11ShaderResourceView>; 1] = Default::default();
    context.PSGetShaderResources(0, Some(&mut bound));
    let Some((scene, scene_desc)) = bound[0].as_ref().and_then(|v| texture_of(v)) else { return };
    let same_size = texture_of(&fog).is_some_and(|(_, desc)| (desc.Width, desc.Height) == (scene_desc.Width, scene_desc.Height));
    // Multisampled (the game's MSAA) is fine, as for the occlusion. Until
    // 2026-10-26 it was passed by, and with MSAA on there was no fog.
    if scene_desc.BindFlags & D3D11_BIND_RENDER_TARGET.0 as u32 == 0 || !same_size {
        return veil_skipped(if same_size { "the scene in slot 0 isn't a render target" } else { "the scene isn't the fog's size" });
    }
    let Ok(device) = context.GetDevice() else { return };
    if state.veil.is_none() {
        let mut desc = D3D11_BLEND_DESC::default();
        desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            // The scene's own alpha stays what it was.
            SrcBlendAlpha: D3D11_BLEND_ZERO,
            DestBlendAlpha: D3D11_BLEND_ONE,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend = None;
        let made = device.CreateBlendState(&desc, Some(&mut blend)).ok().and(blend).zip(shaders::build_ours(device.as_raw(), "remake_fog.hlsl"));
        match made {
            Some((blend, shader)) => state.veil = Some((shader, blend)),
            None => {
                log!("the remake view's fog can't be laid over the scene: remake_fog.hlsl isn't in the pack's shaders/ours folder, or didn't compile");
                state.veil_failed = true;
                return;
            }
        }
    }
    if !state.scene.as_ref().is_some_and(|(texture, _)| *texture == scene.as_raw() as usize) {
        let mut target = None;
        if device.CreateRenderTargetView(&scene, None, Some(&mut target)).is_err() {
            return;
        }
        let Some(target) = target else { return };
        state.scene = Some((scene.as_raw() as usize, target));
    }
    let (Some((shader, blend)), Some((_, scene_target))) = (&state.veil, &state.scene) else { return };

    let mut targets_before: [Option<ID3D11RenderTargetView>; 8] = Default::default();
    let mut depth_before: Option<ID3D11DepthStencilView> = None;
    context.OMGetRenderTargets(Some(&mut targets_before), Some(&mut depth_before));
    let mut shader_before: Option<ID3D11PixelShader> = None;
    context.PSGetShader(&mut shader_before, None, None);
    let (mut blend_before, mut factor_before, mut mask_before) = (None, [0f32; 4], 0u32);
    context.OMGetBlendState(Some(&mut blend_before), Some(&mut factor_before), Some(&mut mask_before));
    let mut viewports_before = [D3D11_VIEWPORT::default(); 16];
    let mut viewport_count = viewports_before.len() as u32;
    context.RSGetViewports(&mut viewport_count, Some(viewports_before.as_mut_ptr()));

    // The target first: binding it unbinds it where it is an input.
    context.OMSetRenderTargets(Some(&[Some(scene_target.clone())]), None);
    context.PSSetShaderResources(0, Some(&[Some(fog)]));
    context.PSSetShader(shader, None);
    context.OMSetBlendState(blend, None, u32::MAX);
    context.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: scene_desc.Width as f32, Height: scene_desc.Height as f32, MaxDepth: 1.0, ..Default::default() }]));
    draw_quad();

    context.OMSetRenderTargets(Some(&targets_before), depth_before.as_ref());
    context.RSSetViewports(Some(&viewports_before[..viewport_count as usize]));
    context.OMSetBlendState(blend_before.as_ref(), Some(&factor_before), mask_before);
    context.PSSetShaderResources(0, Some(&bound));
    context.PSSetShader(shader_before.as_ref(), None);
}

/// Called at every `Present`: notes whether the frame just ended got its
/// occlusion, and logs when that changes.
/// Says once why the fog wasn't laid over a frame.
fn veil_skipped(why: &'static str) {
    static SAID: Mutex<Option<&'static str>> = Mutex::new(None);
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said != Some(why) {
        log!("the remake view's fog wasn't laid over a frame: {why}");
        *said = Some(why);
    }
}

pub fn frame_ended() {
    // A fog nobody laid (the frame had no scene copy) isn't the next frame's.
    if VEIL.lock().unwrap_or_else(|e| e.into_inner()).0.take().is_some() {
        veil_skipped("the frame had no scene copy for it to go at (another anti-aliasing setting may use another pass)");
    }
    static SEEN: AtomicU64 = AtomicU64::new(0);
    static RUNNING: AtomicBool = AtomicBool::new(false);
    /// Frames in a row without occlusion before it's called stopped: menus
    /// and loading screens come and go.
    const PATIENCE: u64 = 300;
    static MISSED: AtomicU64 = AtomicU64::new(0);
    let frames = FRAMES.load(Ordering::Relaxed);
    if SEEN.swap(frames, Ordering::Relaxed) != frames {
        MISSED.store(0, Ordering::Relaxed);
        if !RUNNING.swap(true, Ordering::Relaxed) {
            log!("ambient occlusion running");
        }
    } else if MISSED.fetch_add(1, Ordering::Relaxed) + 1 == PATIENCE && RUNNING.swap(false, Ordering::Relaxed) && !OFF.load(Ordering::Relaxed) {
        log!("ambient occlusion stopped: no frame in the last {PATIENCE} had the scene copy it runs before");
    }
}

/// Called for a full-screen draw with a watched or replaced shader bound,
/// before the game's draw (`game_draw`) is made.
pub unsafe fn draw(context: *mut c_void, watched: u64, game_draw: impl FnOnce(), draw_quad: &dyn Fn()) {
    if watched == SHADOW_MASK {
        SUN_THIS_FRAME.store(true, Ordering::Relaxed);
    }
    if watched != anchor() {
        // A replaced shader's own draw: only measured.
        return timing::timed(context, game_draw);
    }
    if let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&context) {
        let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let state = guard.get_or_insert_with(State::default);
        if RELOAD.swap(false, Ordering::Relaxed) {
            state.shaders = None;
            state.failed = false;
            state.veil = None;
            state.veil_failed = false;
        }
        if configured() && !OFF.load(Ordering::Relaxed) && !state.failed {
            let started = std::time::Instant::now();
            inject(state, context, draw_quad);
            timing::injection(started.elapsed());
        }
        // The fog after the occlusion, and whether or not there was any.
        lay_veil(state, context, draw_quad);
    }
    game_draw()
}
