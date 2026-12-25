//! Two devices, one frame.
//!
//! The game renders with its own D3D11 device; wgpu runs a D3D12 device on the
//! same adapter. They meet in one texture, created by D3D12 as shareable and
//! opened by D3D11, and take turns on it under one shared fence:
//!
//! ```text
//! game thread, at Present:
//!   D3D11  copy back buffer -> shared texture        signal fence = n
//!   D3D12  wait fence >= n; wgpu draws on shared     signal fence = n+1
//!   D3D11  wait fence >= n+1; copy shared -> back buffer
//!   ...then the game's real Present runs
//! ```
//!
//! No D3D11 state is touched beyond two `CopyResource` calls, so nothing of
//! the game's pipeline state needs saving. Everything sized to the back buffer
//! is dropped on `ResizeBuffers` and rebuilt on the next frame.
//!
//! That round trip is only made for a frame that needs it: while the menu
//! ([`crate::menu`]) or the corner panel is showing, or when a capture of
//! the frame has been asked for. Otherwise `Present` costs a look at the
//! keys the menu opens with.
//!
//! The remake view ([`crate::remake`]) uses the same two devices and the
//! same fence at another point in the frame, and in one direction only:
//! when the game's colour pass begins, wgpu draws our picture of the world
//! into a second shared texture, and the game's draws read it once the
//! fence says it's finished ([`render_in_place`]).
//!
//! Any failure disables the bridge for the rest of the session and leaves the
//! game presenting its own frames untouched.

use crate::diag::Look;
use crate::menu::Overlay;
use crate::remake::{FrameInput, Remake, View, PICTURE_FORMAT};
use crate::takeover::Takeover;
use anyhow::{bail, Context};
use na_config::Settings;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use wgpu::hal::api::Dx12;
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11Device1, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence, ID3D11RenderTargetView,
    ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_TEXTURE2D_DESC,
};
use windows::Win32::Graphics::Direct3D12::{
    ID3D12CommandQueue, ID3D12Device, ID3D12Fence, ID3D12Resource, D3D12_FENCE_FLAG_SHARED, D3D12_HEAP_FLAG_SHARED,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS, D3D12_RESOURCE_STATE_COMMON,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter3, IDXGIDevice, IDXGISwapChain, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic};

/// Frames after (re)creating the targets before a `NA_BRIDGE_DUMP` capture.
const DUMP_AFTER_FRAMES: u64 = 30;

enum State {
    Waiting,
    Running(Box<Bridge>),
    Disabled,
}

// The COM pointers inside are only ever used on the game's render thread, one
// hook at a time, under this mutex.
struct Shared(State);
unsafe impl Send for Shared {}

static STATE: Mutex<Shared> = Mutex::new(Shared(State::Waiting));

fn state() -> std::sync::MutexGuard<'static, Shared> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn disable() {
    state().0 = State::Disabled;
}

/// Called from the `Present` hook, before the game's real `Present`.
pub fn on_present(swap_chain: *mut c_void) {
    crate::watchdog::frame();
    na_render::gpu::at("waiting for the bridge's state at Present");
    let mut guard = state();
    na_render::gpu::at("the bridge at Present");
    let Some(swap_chain) = (unsafe { IDXGISwapChain::from_raw_borrowed(&swap_chain) }) else { return };
    if let State::Waiting = guard.0 {
        guard.0 = match Bridge::new(swap_chain) {
            Ok(bridge) => State::Running(Box::new(bridge)),
            Err(e) => {
                log!("bridge unavailable, the game runs unmodified: {e:#}");
                State::Disabled
            }
        };
    }
    if let State::Running(bridge) = &mut guard.0 {
        if let Err(e) = bridge.frame(swap_chain) {
            log!("frame {} failed, bridge disabled: {e:#}", bridge.frame);
            guard.0 = State::Disabled;
        }
    }
}

/// Set while the bridge is drawing our picture into the game's frame: its
/// own draw calls go through the same hooks as the game's, and are nobody's
/// business there.
static PUTTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The shader that paints what the game still draws, for the draw hooks: a
/// pointer the bridge keeps alive ([`Bridge::takeover`]).
static MARKER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[inline]
pub fn putting() -> bool {
    PUTTING.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn marker() -> Option<*mut c_void> {
    Some(MARKER.load(std::sync::atomic::Ordering::Relaxed) as *mut c_void).filter(|marker| !marker.is_null())
}

/// Called when the game's lit pass is over: this is when our picture of the
/// frame is drawn and put into the game's. Whatever goes wrong, the game's
/// frame goes on as it is.
pub unsafe fn render_in_place(context: *mut c_void) {
    // Never waited for: `Present` holds this, and never while the game draws.
    let Ok(mut guard) = STATE.try_lock() else { return };
    let State::Running(bridge) = &mut guard.0 else { return };
    PUTTING.store(true, std::sync::atomic::Ordering::Relaxed);
    let result = bridge.in_place(context);
    PUTTING.store(false, std::sync::atomic::Ordering::Relaxed);
    if let Err(e) = result {
        log!("remake view unavailable: {e:#}");
        bridge.remake_failed = true;
        bridge.set_remake_view(None);
    }
}

/// Called from the `ResizeBuffers` hook, before the game's real resize.
pub fn on_resize(_swap_chain: *mut c_void) {
    if let State::Running(bridge) = &mut state().0 {
        if let Some(t) = bridge.targets.take() {
            log!("ResizeBuffers: released the {}x{} targets", t.width, t.height);
        }
    }
}

fn wgpu_format(format: DXGI_FORMAT) -> Option<wgpu::TextureFormat> {
    use wgpu::TextureFormat as T;
    Some(match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => T::Rgba8Unorm,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => T::Rgba8UnormSrgb,
        DXGI_FORMAT_B8G8R8A8_UNORM => T::Bgra8Unorm,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => T::Bgra8UnormSrgb,
        DXGI_FORMAT_R10G10B10A2_UNORM => T::Rgb10a2Unorm,
        DXGI_FORMAT_R16G16B16A16_FLOAT => T::Rgba16Float,
        _ => return None,
    })
}

/// The textures the game's frames go to our presenter in.
struct PresenterSlots {
    size: (u32, u32),
    d3d11: Vec<ID3D11Texture2D>,
    next: usize,
}

/// A frame of the remake view to record and submit: what it is drawn into
/// and from, and the picture fence's value to signal once it is submitted.
struct PictureJob {
    remake: Arc<Mutex<Remake>>,
    output: wgpu::TextureView,
    depths: wgpu::TextureView,
    fog: wgpu::TextureView,
    sun: Option<wgpu::TextureView>,
    size: (u32, u32),
    view: View,
    input: FrameInput,
    value: u64,
}

/// The thread that records and submits the remake view's frames, so that
/// the game's own thread doesn't wait for wgpu's CPU work (about 8 ms a
/// frame in the open world, 2026-11-04: lists, posing, recording and
/// submitting). It runs one frame at a time; the game's thread waits for
/// the last one before handing it the next ([`PictureWorker::join`]), and
/// before anything that has wgpu wait for D3D11, which waits for the
/// picture (otherwise the GPU would wait on itself).
///
/// Whatever happens, each frame's fence value is signalled: the game's
/// GPU is waiting for it.
struct PictureWorker {
    jobs: std::sync::mpsc::Sender<PictureJob>,
    /// The last value signalled.
    done: Arc<(Mutex<u64>, std::sync::Condvar)>,
    fence: ID3D12Fence,
}

/// The D3D12 queue and fence, free-threaded, for the worker's thread.
struct Signaller {
    queue12: ID3D12CommandQueue,
    fence: ID3D12Fence,
}

unsafe impl Send for Signaller {}

static PICTURE_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// While `picture.sync` is in the dump folder, the game's thread waits for
/// each picture as soon as it has handed it over, as it did before the
/// worker: for comparing the two in one session.
static PICTURE_SYNC: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl PictureWorker {
    fn start(device: &wgpu::Device, queue: &wgpu::Queue, queue12: &ID3D12CommandQueue, fence: &ID3D12Fence) -> anyhow::Result<PictureWorker> {
        let (jobs, received) = std::sync::mpsc::channel::<PictureJob>();
        let done = Arc::new((Mutex::new(0u64), std::sync::Condvar::new()));
        let (device, queue, finished) = (device.clone(), queue.clone(), done.clone());
        let signaller = Signaller { queue12: queue12.clone(), fence: fence.clone() };
        std::thread::Builder::new()
            .name("na-picture".into())
            .spawn(move || {
                let signaller = signaller;
                // Where the worker's time goes, for the remake view's report.
                na_render::gpu::time_this_thread();
                for job in received {
                    let value = job.value;
                    let recorded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| record_picture(&device, &queue, job)));
                    let signalled = match recorded {
                        Ok(()) => unsafe { signaller.queue12.Signal(&signaller.fence, value) },
                        Err(_) => {
                            log!("remake view: a panic recording the picture; the view goes off");
                            PICTURE_FAILED.store(true, std::sync::atomic::Ordering::Release);
                            Err(windows::core::Error::empty())
                        }
                    };
                    // If the queue couldn't take the signal, the CPU gives it:
                    // the game's GPU must not wait for ever.
                    if signalled.is_err() {
                        let _ = unsafe { signaller.fence.Signal(value) };
                    }
                    let (count, ready) = &*finished;
                    *lock(count) = value;
                    ready.notify_all();
                }
            })
            .context("starting the picture's thread")?;
        Ok(PictureWorker { jobs, done, fence: fence.clone() })
    }

    fn send(&self, job: PictureJob) {
        let value = job.value;
        if self.jobs.send(job).is_err() {
            // No worker: the fence is signalled here, the picture left as it was.
            unsafe {
                let _ = self.fence.Signal(value);
            }
            let (count, ready) = &*self.done;
            *lock(count) = value;
            ready.notify_all();
        }
    }

    /// Waits until the job with `value` (and every one before) is done.
    fn join(&self, value: u64) {
        let (count, ready) = &*self.done;
        let mut done = lock(count);
        let started = std::time::Instant::now();
        while *done < value {
            done = ready.wait(done).unwrap_or_else(|e| e.into_inner());
        }
        let waited = started.elapsed();
        if crate::diag::on() && waited.as_secs_f32() > 0.008 {
            log!("diag: slow: waited {:.1} ms for the last picture to be submitted", waited.as_secs_f32() * 1000.0);
        }
    }
}

/// The worker's part of a frame: the remake view records it, and it is
/// submitted. A frame with nothing of ours in it clears the picture's
/// depth to nought (where it is, the game's own picture stays) and its fog
/// to no fog (black, and all of what is behind coming through: alpha 1),
/// so the put and the fog already in the game's command stream change
/// nothing. (Fog cleared to alpha 0 blacked out the title screen's scene,
/// 2026-11-04.)
fn record_picture(device: &wgpu::Device, queue: &wgpu::Queue, job: PictureJob) {
    let PictureJob { remake, output, depths, fog, sun, size, view, input, .. } = job;
    let ms = |spent: std::time::Duration| spent.as_secs_f32() * 1000.0;
    // The model loaders hold off while the frame is recorded and
    // submitted (`na_render::gpu::recording`).
    let recording = na_render::gpu::recording();
    let mut remake = lock(&remake);
    let mut encoder = device.create_command_encoder(&Default::default());
    na_render::gpu::at("the remake view's frame");
    let drew = remake.render(device, queue, &mut encoder, &output, &depths, &fog, sun.as_ref(), size, view, input);
    if !drew {
        for (target, cleared) in [(&depths, wgpu::Color::TRANSPARENT), (&fog, wgpu::Color::BLACK)] {
            encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some("picture cleared"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    depth_slice: None,
                    view: target,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(cleared), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
        }
    }
    let submitting = std::time::Instant::now();
    na_render::gpu::at("finishing the commands");
    let commands = encoder.finish();
    na_render::gpu::at("submitting the frame");
    queue.submit([commands]);
    na_render::gpu::done();
    if drew {
        remake.submitted();
    }
    drop(recording);
    let submit = submitting.elapsed();
    crate::diag::note(|notes| notes.submit = ms(submit));
}

/// Our picture of the game's scene, in textures both devices can use: wgpu
/// draws them, the game's device reads them into its own frame.
/// The game's light maps (the light, and the way it mostly comes from) as
/// copied into textures both devices share: which of the game's they are
/// copies of, and ours on each side.
struct LightMapCopies {
    of: [usize; 2],
    ours11: [ID3D11Texture2D; 2],
}

/// How often the game's light maps are copied over, in frames: they change
/// slowly. The copy is made as the game presents (`Bridge::copy_light_maps_late`),
/// so that what wgpu waits for in the next frame is long done.
const LIGHT_MAP_EVERY: u64 = 4;

struct Picture {
    size: (u32, u32),
    /// The colour, as the game's device sees it and as wgpu does.
    resource: ID3D11ShaderResourceView,
    view: wgpu::TextureView,
    /// Its depth in the game's terms (`na_render::DEPTH_OUTPUT_FORMAT`).
    depths_resource: ID3D11ShaderResourceView,
    depths_view: wgpu::TextureView,
    /// Its fog, apart from it: laid over the scene later in the game's
    /// frame, after the ambient occlusion (`crate::ao::set_veil`).
    fog_resource: ID3D11ShaderResourceView,
    fog_view: wgpu::TextureView,
    /// How much of the sun reaches each pixel (`na_render::SUN_OUTPUT_FORMAT`),
    /// for the game's shadow mask: `None` if the texture couldn't be shared.
    sun: Option<(ID3D11ShaderResourceView, wgpu::TextureView)>,
}

/// Everything sized and formatted to the game's back buffer.
struct Targets {
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    /// The shared texture as the game's device sees it.
    shared11: ID3D11Texture2D,
    /// The same memory as wgpu sees it.
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    pipeline: wgpu::RenderPipeline,
    /// Frames drawn since these targets were created.
    frames: u64,
    /// CPU time the bridge has spent in `frame` on these targets.
    cpu: std::time::Duration,
}

/// A bookmark of the diagnostics run being taken: where its files go, the
/// pictures to take ([`crate::diag::MARK_STEPS`]), the one it is at, the
/// frames still to wait before the next thing, and whether a trace and a
/// burst follow the pictures (then, the frames left until it is over).
struct Mark {
    dir: PathBuf,
    steps: &'static [(&'static str, Look, u32)],
    at: usize,
    wait: u32,
    thorough: bool,
    /// Its pictures at half size (the automatic ones: many are taken).
    small: bool,
    after: Option<u32>,
}

/// Of the automatic bookmarks (`marks.auto`), every how manyth is a
/// thorough one, with a trace and a burst. A trace holds the game up for a
/// few seconds, so not all of them.
const AUTO_THOROUGH_EVERY: u32 = 4;

/// Frames the view is given to settle after a bookmark's pictures, before
/// its trace; and frames kept after that for the trace and the burst.
const MARK_SETTLE: u32 = 30;
const MARK_TAIL: u32 = 20;

struct Bridge {
    device11: ID3D11Device,
    context: ID3D11DeviceContext,
    context4: ID3D11DeviceContext4,
    fence11: ID3D11Fence,
    device12: ID3D12Device,
    queue12: ID3D12CommandQueue,
    fence12: ID3D12Fence,
    fence_value: u64,
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// Kept for our presenter's window (`crate::presenter`).
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    /// The textures the game's frames go to our presenter in, while it is
    /// on: on both devices, their size, and the next one to copy into.
    presenter: Option<PresenterSlots>,
    overlay_shader: wgpu::ShaderModule,
    overlay_layout: wgpu::BindGroupLayout,
    overlay_uniform: wgpu::Buffer,
    overlay_bind: wgpu::BindGroup,
    /// A mod's colour grade, made the first time one asks.
    grading: Option<crate::grade::Grading>,
    targets: Option<Targets>,
    frame: u64,
    dump_dir: Option<PathBuf>,
    /// The live settings, and when the file they came from was written.
    settings: Settings,
    settings_written: Option<std::time::SystemTime>,
    /// Which file the settings were last read from (`live_settings_path`).
    settings_from: Option<std::path::PathBuf>,
    /// The small panel in the corner that shows the bridge is drawing:
    /// while `panel.on` is in the dump folder.
    panel: bool,
    /// A capture of the next frame has been asked for (`true`: full size).
    capture_pending: Option<bool>,
    /// A burst of captures under way: how many frames are still to be
    /// written, of how many; and where to, if not the dump folder.
    burst: (u32, u32),
    burst_dir: Option<PathBuf>,
    /// While `marks.auto` is in the dump folder: every how long a quick
    /// bookmark is taken by itself; when the last was, and how many so far.
    auto_marks: Option<std::time::Duration>,
    auto_last: std::time::Instant,
    auto_count: u32,
    /// A bookmark of the diagnostics run being taken.
    mark: Option<Mark>,
    /// The settings menu, made with the first frame (it draws in the
    /// frame's format).
    overlay: Option<(wgpu::TextureFormat, Overlay)>,
    /// The remake view's settings; `None` while the view is off.
    remake_view: Option<View>,
    /// Kept once made: switching the view off and on again shouldn't load
    /// the world a second time.
    remake: Option<Arc<Mutex<Remake>>>,
    /// The thread that records and submits the remake view's frames
    /// ([`PictureWorker`]), and the fence it signals each one done with: a
    /// fence of its own, as the game's thread signals the other in an order
    /// of its own.
    pictures: Option<PictureWorker>,
    picture_fence12: ID3D12Fence,
    picture_fence11: ID3D11Fence,
    picture_value: u64,
    picture: Option<Picture>,
    /// What puts the picture into the game's frame.
    takeover: Option<Takeover>,
    /// Set when the remake view can't work, with the reason logged.
    remake_failed: bool,
    /// Our copies of the game's light maps ([`Bridge::copy_light_maps`]),
    /// and whether making them failed (said once, not tried again).
    light_maps: Option<LightMapCopies>,
    light_maps_failed: bool,
    /// The fence value the last copy of them at `Present` signalled, until
    /// wgpu has been told to wait for it.
    light_maps_copied: Option<u64>,
    /// CPU time the game's thread spent handing the picture over, and how
    /// often, since the last report.
    in_place: (std::time::Duration, u32),
    /// Of that, the time the game's thread waited for the last picture to
    /// be submitted.
    waited_for_pictures: std::time::Duration,
    /// When the last frame was presented, and the time between presents
    /// summed since the last report.
    presented: Option<std::time::Instant>,
    intervals: (std::time::Duration, u32),
}

impl Bridge {
    fn new(swap_chain: &IDXGISwapChain) -> anyhow::Result<Bridge> {
        unsafe {
            let device11: ID3D11Device = swap_chain.GetDevice().context("swap chain has no D3D11 device")?;
            let context = device11.GetImmediateContext().context("no immediate context")?;
            crate::scene::immediate_context(context.as_raw());
            let context4: ID3D11DeviceContext4 = context.cast().context("D3D11.3 context (fences) unavailable")?;
            let device5: ID3D11Device5 = device11.cast().context("D3D11.4 device (fences) unavailable")?;

            // wgpu on the game's adapter.
            let adapter_desc = device11.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?;
            let name = String::from_utf16_lossy(&adapter_desc.Description);
            log!("game device: {} ({:04x}:{:04x})", name.trim_end_matches('\0'), adapter_desc.VendorId, adapter_desc.DeviceId);
            crate::menu::set_card(name.trim_end_matches('\0'), adapter_desc.VendorId);
            // Two things that would mean textures went by unseen.
            if !crate::textures::covers(device11.as_raw()) {
                log!("the game's device has its own CreateTexture2D, not the one hooked: its textures aren't seen");
            } else if !crate::hook::game_device_seen() {
                log!("the game's device existed before the hooks did: its earliest textures weren't seen");
            }
            // Ray queries on D3D12 need shader model 6.5, which only DXC
            // compiles to: without `dxcompiler.dll` wgpu falls back to FXC
            // (5.1), and an RTX card shows no ray tracing, DDGI or path
            // tracing. On this machine it came from the Vulkan SDK on PATH;
            // elsewhere (an RTX 4070, 2026-11-04) it wasn't there. So the
            // pack ships one and it is named here.
            let dxc = [crate::config::exe_dir(), crate::config::pack_dir()].into_iter().flatten().map(|dir| dir.join("dxcompiler.dll")).find(|path| path.exists());
            let open = |compiler: wgpu::Dx12Compiler| {
                let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                    backends: wgpu::Backends::DX12,
                    flags: wgpu::InstanceFlags::empty(),
                    memory_budget_thresholds: Default::default(),
                    backend_options: wgpu::BackendOptions {
                        dx12: wgpu::Dx12BackendOptions { shader_compiler: compiler, ..Default::default() },
                        ..Default::default()
                    },
                    display: None,
                });
                let adapter = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::DX12)).into_iter().find(|a| {
                    let info = a.get_info();
                    info.vendor == adapter_desc.VendorId && info.device == adapter_desc.DeviceId
                });
                adapter.map(|adapter| (instance, adapter))
            };
            let (instance, adapter) = match &dxc {
                Some(path) => open(wgpu::Dx12Compiler::DynamicDxc { dxc_path: path.display().to_string() }).or_else(|| {
                    log!("shaders: {} wouldn't load; trying wgpu's own choice", path.display());
                    open(wgpu::Dx12Compiler::Auto)
                }),
                None => open(wgpu::Dx12Compiler::Auto),
            }
            .context("wgpu found no D3D12 adapter matching the game's")?;
            log!(
                "shaders: {}",
                match &dxc {
                    Some(path) => format!("DXC from {}", path.display()),
                    None => "no dxcompiler.dll beside the game or in the pack: DXC only if one is on PATH, else FXC (no ray tracing)".to_owned(),
                }
            );
            // Every texture the game ships is BC-compressed: the remake
            // view needs to read them. Timestamps are for measuring it. For ray
            // queries, the models loaded on this device
            // have to be loaded as something rays can be traced into
            // (`na_render::rt`), and that is decided here.
            let features = adapter.features()
                & (wgpu::Features::TEXTURE_COMPRESSION_BC | wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS | na_render::gpu::IMMEDIATES)
                | na_render::gpu::rays_wanted(&adapter);
            let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("na-bridge"),
                required_features: features,
                required_limits: na_render::gpu::limits(&adapter, features),
                experimental_features: na_render::gpu::experimental(features),
                // Small blocks: the card's memory is shared with the game's
                // own device, and what large blocks set aside and don't
                // use (a gigabyte, measured) is what the game then lacks.
                // wgpu's own "memory usage" blocks go up to 64 MB: after a
                // walk through many tiles, 1.5 GB of them were set aside
                // and empty (3.0 GB in use in 4.5), and the card's memory
                // full and paging, 2026-11-02. A block is given back only
                // once all of it is free; smaller ones are, sooner.
                memory_hints: wgpu::MemoryHints::Manual { suballocated_device_memory_block_size: 4 << 20..16 << 20 },
                trace: wgpu::Trace::Off,
            }))
            .context("opening the wgpu device")?;
            // wgpu's own answer to an error nobody catches is to panic,
            // which on one of our threads would go unseen.
            device.on_uncaptured_error(std::sync::Arc::new(|e| log!("wgpu error: {e}")));
            log!(
                "ray tracing: {}",
                if na_render::rt::supported(&device) {
                    "the device has ray queries"
                } else if dxc.is_none() {
                    "no ray queries (if the card has them: dxcompiler.dll is missing, and FXC can't compile them)"
                } else {
                    "this adapter has no ray queries"
                }
            );
            let (device12, queue12) = {
                let hal = device.as_hal::<Dx12>().context("wgpu device isn't D3D12")?;
                (hal.raw_device().clone(), hal.raw_queue().clone())
            };

            // One fence both APIs can signal and wait on.
            let fence12: ID3D12Fence = device12.CreateFence(0, D3D12_FENCE_FLAG_SHARED).context("creating the shared fence")?;
            let handle = device12.CreateSharedHandle(&fence12, None, GENERIC_ALL.0, PCWSTR::null())?;
            let mut fence11: Option<ID3D11Fence> = None;
            let opened = device5.OpenSharedFence(handle, &mut fence11);
            let _ = CloseHandle(handle);
            opened.context("opening the shared fence on D3D11")?;
            let fence11 = fence11.context("shared fence missing")?;
            let picture_fence12: ID3D12Fence = device12.CreateFence(0, D3D12_FENCE_FLAG_SHARED).context("creating the picture's fence")?;
            let handle = device12.CreateSharedHandle(&picture_fence12, None, GENERIC_ALL.0, PCWSTR::null())?;
            let mut picture_fence11: Option<ID3D11Fence> = None;
            let opened = device5.OpenSharedFence(handle, &mut picture_fence11);
            let _ = CloseHandle(handle);
            opened.context("opening the picture's fence on D3D11")?;
            let picture_fence11 = picture_fence11.context("picture fence missing")?;

            let overlay_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("overlay"),
                source: wgpu::ShaderSource::Wgsl(include_str!("overlay.wgsl").into()),
            });
            let overlay_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("overlay"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                }],
            });
            let overlay_uniform = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("overlay"),
                size: 16,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let overlay_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("overlay"),
                layout: &overlay_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: overlay_uniform.as_entire_binding() }],
            });

            log!("bridge ready: wgpu D3D12 device on {}, shared fence open on both sides", adapter.get_info().name);
            // Pausing the game (`crate::clock`) is off: stopping its clock
            // didn't stop its world (2026-11-04, its frame limiter found
            // and let run, the camera and subtitles went on). Shelved.
            // DLSS's and FSR's libraries are beside the game (or in the
            // pack), and NVIDIA's may keep its log in the dump folder.
            let game = crate::config::exe_dir().unwrap_or_default();
            na_render::upscale::set_folders(
                [Some(game.clone()), crate::config::pack_dir()].into_iter().flatten().collect(),
                crate::config::dump_dir().unwrap_or(game),
            );
            Ok(Bridge {
                device11,
                context,
                context4,
                fence11,
                device12,
                queue12,
                fence12,
                fence_value: 0,
                device,
                queue,
                overlay_shader,
                overlay_layout,
                overlay_uniform,
                overlay_bind,
                grading: None,
                targets: None,
                frame: 0,
                dump_dir: crate::config::dump_dir(),
                settings: Settings::default(),
                settings_written: None,
                settings_from: None,
                panel: false,
                capture_pending: None,
                burst: (0, 0),
                burst_dir: None,
                mark: None,
                auto_marks: None,
                auto_last: std::time::Instant::now(),
                auto_count: 0,
                overlay: None,
                remake_view: None,
                remake: None,
                picture: None,
                takeover: None,
                remake_failed: false,
                light_maps: None,
                light_maps_failed: false,
                light_maps_copied: None,
                in_place: Default::default(),
                waited_for_pictures: Default::default(),
                presented: None,
                intervals: Default::default(),
                instance,
                adapter,
                presenter: None,
                pictures: None,
                picture_fence12,
                picture_fence11,
                picture_value: 0,
            })
        }
    }

    /// Makes a texture both devices can use: created by D3D12, opened by
    /// the game's D3D11 device, and wrapped for wgpu to draw into.
    unsafe fn shared_texture(
        &self,
        label: &'static str,
        size: (u32, u32),
        dxgi_format: DXGI_FORMAT,
        format: wgpu::TextureFormat,
    ) -> anyhow::Result<(ID3D11Texture2D, wgpu::Texture)> {
        self.shared_layers(label, size, 1, dxgi_format, format, wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC)
    }

    /// The same of `layers` layers, which wgpu uses as `usage` says.
    unsafe fn shared_layers(
        &self,
        label: &'static str,
        (width, height): (u32, u32),
        layers: u32,
        dxgi_format: DXGI_FORMAT,
        format: wgpu::TextureFormat,
        usage: wgpu::TextureUsages,
    ) -> anyhow::Result<(ID3D11Texture2D, wgpu::Texture)> {
        // SIMULTANEOUS_ACCESS is what lets two devices use the texture without
        // either having to hand it back in a particular resource state.
        let mut resource: Option<ID3D12Resource> = None;
        self.device12
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_SHARED,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: width as u64,
                    Height: height,
                    DepthOrArraySize: layers as u16,
                    MipLevels: 1,
                    Format: dxgi_format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut resource,
            )
            .context("creating the shared texture")?;
        let resource = resource.context("shared texture missing")?;

        let handle = self.device12.CreateSharedHandle(&resource, None, GENERIC_ALL.0, PCWSTR::null())?;
        let shared11: windows::core::Result<ID3D11Texture2D> = self.device11.cast::<ID3D11Device1>()?.OpenSharedResource1(handle);
        let _ = CloseHandle(handle);
        let shared11 = shared11.context("opening the shared texture on the game's device")?;

        let size = wgpu::Extent3d { width, height, depth_or_array_layers: layers };
        let hal_texture = wgpu::hal::dx12::Device::texture_from_raw(resource, format, wgpu::TextureDimension::D2, size, 1, 1);
        let texture = self.device.create_texture_from_hal::<Dx12>(
            hal_texture,
            &wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            },
        );
        Ok((shared11, texture))
    }

    /// Copies the game's finished frame into the next of the presenter's
    /// textures and tells the presenter, which (once its window is ready)
    /// shows it in place of the game's own `Present`. Makes the textures and
    /// starts the presenter's thread the first time, and again for a new
    /// size; lets them go once the presenter is off.
    unsafe fn hand_to_presenter(&mut self, back_buffer: &ID3D11Texture2D, desc: &D3D11_TEXTURE2D_DESC, window: windows::Win32::Foundation::HWND) -> anyhow::Result<()> {
        if !crate::presenter::wanted() {
            self.presenter = None;
            return Ok(());
        }
        let size = (desc.Width, desc.Height);
        if self.presenter.as_ref().is_none_or(|p| p.size != size) {
            self.presenter = None;
            let format = wgpu_format(desc.Format).with_context(|| format!("back buffer format {:?}", desc.Format))?;
            let mut d3d11 = Vec::new();
            let mut slots = Vec::new();
            for _ in 0..crate::presenter::SLOTS {
                let (on11, on12) = self.shared_layers("presenter", size, 1, desc.Format, format, wgpu::TextureUsages::TEXTURE_BINDING)?;
                d3d11.push(on11);
                slots.push(on12);
            }
            crate::presenter::start(crate::presenter::Start {
                instance: self.instance.clone(),
                adapter: self.adapter.clone(),
                device: self.device.clone(),
                queue: self.queue.clone(),
                queue12: self.queue12.clone(),
                fence12: self.fence12.clone(),
                parent: window,
                slots,
            });
            self.presenter = Some(PresenterSlots { size, d3d11, next: 0 });
        }
        // The presenter's thread has wgpu wait for D3D11, which waits for
        // the picture: it must have been submitted first.
        self.join_pictures();
        let slots = self.presenter.as_mut().unwrap();
        let slot = slots.next;
        slots.next = (slot + 1) % crate::presenter::SLOTS;
        self.context.CopyResource(&slots.d3d11[slot], back_buffer);
        self.fence_value += 1;
        self.context4.Signal(&self.fence11, self.fence_value).context("D3D11 fence signal")?;
        self.context.Flush();
        crate::presenter::queue_frame(slot, self.fence_value);
        Ok(())
    }

    /// Builds the shared texture and everything keyed to the back buffer's
    /// size and format.
    unsafe fn create_targets(&self, desc: &D3D11_TEXTURE2D_DESC) -> anyhow::Result<Targets> {
        let format = wgpu_format(desc.Format).with_context(|| format!("back buffer format {:?} isn't supported", desc.Format))?;
        if desc.SampleDesc.Count != 1 {
            bail!("multisampled back buffers ({}x) aren't supported", desc.SampleDesc.Count);
        }
        let (shared11, texture) = self.shared_texture("shared-frame", (desc.Width, desc.Height), desc.Format, format)?;
        let view = texture.create_view(&Default::default());

        let layout = self.device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("overlay"),
            bind_group_layouts: &[Some(&self.overlay_layout)],
            immediate_size: 0,
        });
        let pipeline = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            multiview_mask: None,
            label: Some("overlay"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &self.overlay_shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &self.overlay_shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::COLOR,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            cache: None,
        });

        log!("targets created: {}x{} {:?} shared between D3D11 and wgpu ({format:?})", desc.Width, desc.Height, desc.Format);
        Ok(Targets {
            width: desc.Width,
            height: desc.Height,
            format: desc.Format,
            shared11,
            texture,
            view,
            pipeline,
            frames: 0,
            cpu: Default::default(),
        })
    }

    fn frame(&mut self, swap_chain: &IDXGISwapChain) -> anyhow::Result<()> {
        unsafe {
            // Only the swap chain of the device the bridge was built on.
            let device: ID3D11Device = swap_chain.GetDevice()?;
            if device != self.device11 {
                return Ok(());
            }
            // A minimized game keeps calling Present (NieR does, uncapped), and
            // nobody is looking: the frame passes through untouched.
            let window = swap_chain.GetDesc().map(|d| d.OutputWindow).unwrap_or_default();
            if IsIconic(window).as_bool() {
                return Ok(());
            }
            let back_buffer: ID3D11Texture2D = swap_chain.GetBuffer(0).context("getting the back buffer")?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            back_buffer.GetDesc(&mut desc);
            let stale = self.targets.as_ref().is_some_and(|t| (t.width, t.height, t.format) != (desc.Width, desc.Height, desc.Format));
            if stale {
                self.targets = None;
            }
            if self.targets.is_none() {
                self.targets = Some(self.create_targets(&desc)?);
            }
            let targets = self.targets.as_mut().unwrap();
            let started = std::time::Instant::now();
            if let Some(last) = self.presented.replace(started) {
                self.intervals.0 += started - last;
                self.intervals.1 += 1;
            }

            // The menu: its keys are read every frame, and what it changes
            // is in force from the next.
            let format = targets.texture.format();
            if !self.overlay.as_ref().is_some_and(|(made_for, _)| *made_for == format) {
                self.overlay = Some((format, Overlay::new(&self.device, format)));
            }
            let overlay = &mut self.overlay.as_mut().unwrap().1;
            let before = self.settings;
            let updated = overlay.update(GetForegroundWindow() == window, (targets.width, targets.height), &mut self.settings);
            crate::pointer::set_ui(overlay.input_is_ours(), window);
            if updated {
                if let Some(path) = live_settings_path(self.dump_dir.as_deref()) {
                    match self.settings.save(&path) {
                        // Our own writing of the file isn't news to read back.
                        Ok(()) => self.settings_written = std::fs::metadata(&path).and_then(|m| m.modified()).ok(),
                        Err(e) => log!("couldn't save the settings to {}: {e}", path.display()),
                    }
                }
            }
            let settings_changed = self.settings != before;
            // Applied: nothing of the last frame's picture is still being
            // recorded while the changes go into force.
            if settings_changed {
                if let Some(pictures) = &self.pictures {
                    pictures.join(self.picture_value);
                }
            }

            // The frame is shared with wgpu only if something is to be drawn
            // on it or it is to be captured.
            let dump = self.dump_dir.is_some() && targets.frames + 1 == DUMP_AFTER_FRAMES;
            // A mod's photo: this frame, without our panels on it.
            let photo = crate::scripts::take_photo();
            let (panel, menu) = (self.panel && !photo, overlay.showing() && !photo);
            // And while F1 or F2 is open.
            crate::pause::set(crate::pause::MENU, overlay.is_open());
            let marking = self.mark.as_ref().is_some_and(|mark| mark.wait == 0 && mark.at < mark.steps.len());
            let grade = crate::scripts::grade();
            if panel || menu || dump || marking || photo || grade.is_some() || self.capture_pending.is_some() || self.burst.0 > 0 {
                // wgpu is about to wait for D3D11, which waits for the
                // picture: it must have been submitted first.
                if let Some(pictures) = &self.pictures {
                    pictures.join(self.picture_value);
                }
                // The game's frame goes in.
                self.context.CopyResource(&targets.shared11, &back_buffer);
                self.fence_value += 1;
                self.context4.Signal(&self.fence11, self.fence_value).context("D3D11 fence signal")?;
                self.context.Flush();
                // wgpu's turn, once D3D11's copy has landed.
                self.queue12.Wait(&self.fence12, self.fence_value).context("D3D12 fence wait")?;
            }
            if panel || menu || grade.is_some() {
                let time = self.frame as f32 / 60.0;
                self.queue.write_buffer(&self.overlay_uniform, 0, bytemuck::cast_slice(&[desc.Width as f32, desc.Height as f32, time, 0.0]));
                let mut encoder = self.device.create_command_encoder(&Default::default());
                // A mod's grade first: the menus and panels go on top of it.
                if let Some(grade) = &grade {
                    let grading = self.grading.get_or_insert_with(|| crate::grade::Grading::new(&self.device, targets.texture.format()));
                    grading.apply(&self.device, &self.queue, &mut encoder, &targets.texture, &targets.view, (targets.width, targets.height), grade);
                }
                if panel {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        multiview_mask: None,
                        label: Some("overlay"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            depth_slice: None,
                            view: &targets.view,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                    });
                    pass.set_pipeline(&targets.pipeline);
                    pass.set_bind_group(0, &self.overlay_bind, &[]);
                    pass.draw(0..3, 0..1);
                }
                if menu {
                    overlay.draw(&self.device, &self.queue, &mut encoder, &targets.view, (targets.width, targets.height));
                }
                self.queue.submit([encoder.finish()]);
                self.fence_value += 1;
                self.queue12.Signal(&self.fence12, self.fence_value).context("D3D12 fence signal")?;

                // And the result goes back, once wgpu's work has landed.
                self.context4.Wait(&self.fence11, self.fence_value).context("D3D11 fence wait")?;
                self.context.CopyResource(&back_buffer, &targets.shared11);
            }

            // With in-between frames asked for, the frame goes to our
            // presenter, which shows it in place of the game's `Present`.
            if let Err(e) = self.hand_to_presenter(&back_buffer, &desc, window) {
                log!("presenter unavailable: {e:#}");
                crate::presenter::set_wanted(false);
                self.presenter = None;
            }
            let targets = self.targets.as_mut().unwrap();
            targets.frames += 1;
            targets.cpu += started.elapsed();
            self.frame += 1;
            if targets.frames == DUMP_AFTER_FRAMES || targets.frames == 600 {
                // The first frame builds pipelines, so the early average runs high.
                log!(
                    "{} frames presented at {}x{}, {:.3} ms of CPU per frame in the bridge's Present work",
                    targets.frames,
                    targets.width,
                    targets.height,
                    targets.cpu.as_secs_f64() * 1000.0 / targets.frames as f64
                );
            }
            if dump {
                let (w, h) = (targets.width, targets.height);
                if let Some(dir) = self.dump_dir.clone() {
                    let path = dir.join(format!("bridge_{w}x{h}.png"));
                    match self.capture(&path, 1) {
                        Ok(()) => log!("wrote {}", path.display()),
                        Err(e) => log!("dump failed: {e:#}"),
                    }
                }
            }
            if let Some(full) = self.capture_pending.take() {
                self.serve_capture(full);
            }
            if photo {
                self.take_photo();
            }
            // A burst: this frame and the ones after it, one file each, at
            // half size. For looking at what moves from one frame to the next.
            if let (true, Some(dir)) = (self.burst.0 > 0, self.burst_dir.clone().or_else(|| self.dump_dir.clone())) {
                crate::diag::flag("burst");
                let index = self.burst.1 - self.burst.0;
                if let Err(e) = self.capture(&dir.join(format!("burst_{index:02}.png")), 2) {
                    log!("burst capture failed: {e:#}");
                    self.burst.0 = 1;
                }
                self.burst.0 -= 1;
                if self.burst.0 == 0 {
                    log!("burst of {} frames written to {}", self.burst.1, dir.display());
                    self.burst_dir = None;
                }
            }
            // The diagnostics run: what this frame was, a bookmark's next
            // step, and F9 for a new one.
            if crate::diag::on() {
                self.diagnose(menu, settings_changed, GetForegroundWindow() == window);
            }
            crate::scan::each_frame();
            crate::camera::each_frame();
            // A look at two files every 20 frames is the whole cost of
            // being adjustable from outside, and watchable.
            if self.frame % 20 == 0 || settings_changed || crate::scripts::take_changed() {
                if !settings_changed {
                    self.read_settings();
                }
                self.serve_requests();
            }
            if self.frame == 1800 {
                crate::input::report_once();
            }
            if self.frame % 600 == 0 {
                crate::textures::log_replaced();
                self.report_remake();
            }
            self.copy_light_maps_late()?;
            let _ = self.device.poll(wgpu::PollType::Poll);
            Ok(())
        }
    }

    /// Draws our picture of the scene as the game has drawn it this frame,
    /// has the game's device wait for it, and puts it into what the game is
    /// drawing into now: the lit scene and its depth buffer. `raw` is the
    /// game's context, in the middle of its frame: its state is left as it
    /// was found.
    unsafe fn in_place(&mut self, raw: *mut c_void) -> anyhow::Result<()> {
        let Some(view) = self.remake_view else { return Ok(()) };
        let started = std::time::Instant::now();
        let context = ID3D11DeviceContext::from_raw_borrowed(&raw).context("no context")?;
        // The picture is the size of what the game is drawing into now.
        let mut bound: [Option<ID3D11RenderTargetView>; 1] = Default::default();
        context.OMGetRenderTargets(Some(&mut bound), None);
        let target: ID3D11Texture2D = bound[0].as_ref().context("no colour target bound")?.GetResource()?.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        target.GetDesc(&mut desc);
        let size = (desc.Width, desc.Height);

        if self.takeover.is_none() {
            let takeover = Takeover::new(&self.device11)?;
            MARKER.store(crate::takeover::marker_pointer(&takeover) as usize, std::sync::atomic::Ordering::Relaxed);
            self.takeover = Some(takeover);
        }
        if !self.picture.as_ref().is_some_and(|picture| picture.size == size) {
            let (shared11, texture) = self.shared_texture("remake-picture", size, DXGI_FORMAT_R16G16B16A16_FLOAT, PICTURE_FORMAT)?;
            let (depths11, depths) = self.shared_texture("remake-depths", size, DXGI_FORMAT_R16G16B16A16_FLOAT, na_render::DEPTH_OUTPUT_FORMAT)?;
            let (fog11, fog) = self.shared_texture("remake-fog", size, DXGI_FORMAT_R16G16B16A16_FLOAT, PICTURE_FORMAT)?;
            let sun = self.shared_texture("remake-sun", size, DXGI_FORMAT_R8_UNORM, na_render::SUN_OUTPUT_FORMAT);
            if let Err(error) = &sun {
                log!("remake view: no texture for the sun at each pixel ({error:#}): what the game draws over ours goes unshadowed");
            }
            let view11 = |texture: &ID3D11Texture2D| -> anyhow::Result<ID3D11ShaderResourceView> {
                let mut resource = None;
                self.device11.CreateShaderResourceView(texture, None, Some(&mut resource)).context("a view of the picture for the game's device")?;
                resource.context("no view")
            };
            self.picture = Some(Picture {
                size,
                resource: view11(&shared11)?,
                view: texture.create_view(&Default::default()),
                depths_resource: view11(&depths11)?,
                depths_view: depths.create_view(&Default::default()),
                fog_resource: view11(&fog11)?,
                fog_view: fog.create_view(&Default::default()),
                sun: match sun {
                    Ok((sun11, sun)) => Some((view11(&sun11)?, sun.create_view(&Default::default()))),
                    Err(_) => None,
                },
            });
            log!("remake view: picture created at {}x{}, shared between wgpu and the game's device", size.0, size.1);
        }
        // The last frame's picture must be submitted before this one's, and
        // before anything here touches the remake view.
        let joined = std::time::Instant::now();
        self.join_pictures();
        let waited = joined.elapsed();
        if PICTURE_FAILED.load(std::sync::atomic::Ordering::Acquire) {
            anyhow::bail!("recording the picture failed (logged above)");
        }
        if self.remake.is_none() {
            self.remake = Some(Arc::new(Mutex::new(Remake::new(&self.device, &self.queue, PICTURE_FORMAT)?)));
        }
        // The remake is told how full the card's memory is (a few calls
        // that touch nothing: cheap enough for every frame).
        if let (Some(memory), Some(remake)) = (self.video_memory(), &self.remake) {
            lock(remake).memory = memory;
        }
        self.copy_light_maps(context)?;
        if self.pictures.is_none() {
            self.pictures = Some(PictureWorker::start(&self.device, &self.queue, &self.queue12, &self.picture_fence12)?);
        }
        let (Some(picture), Some(remake), Some(takeover), Some(pictures)) = (&self.picture, &self.remake, &self.takeover, &self.pictures) else { return Ok(()) };

        // The game's lit pass is over: what it drew is the frame's scene.
        let settling = std::time::Instant::now();
        na_render::gpu::at("settling the scene");
        crate::scene::settle_now();
        let input = FrameInput::take();
        let settled = settling.elapsed();
        if crate::diag::on() && settled.as_secs_f32() > 0.008 {
            log!("diag: slow: settling the scene {:.1} ms", settled.as_secs_f32() * 1000.0);
        }
        let ms = |spent: std::time::Duration| spent.as_secs_f32() * 1000.0;
        if !input.has_world() {
            crate::diag::note(|notes| notes.ours = ms(started.elapsed()));
            return Ok(());
        }
        // The picture is recorded and submitted on the worker's thread
        // while the game goes on. The game's draws that read it come after
        // this wait in its command stream, so its GPU waits for the
        // picture; its CPU doesn't.
        self.picture_value += 1;
        let value = self.picture_value;
        pictures.send(PictureJob {
            remake: remake.clone(),
            output: picture.view.clone(),
            depths: picture.depths_view.clone(),
            fog: picture.fog_view.clone(),
            sun: picture.sun.as_ref().map(|(_, view)| view.clone()),
            size,
            view,
            input,
            value,
        });
        if PICTURE_SYNC.load(std::sync::atomic::Ordering::Relaxed) {
            pictures.join(value);
        }
        self.context4.Wait(&self.picture_fence11, value).context("D3D11 fence wait")?;
        // The linear depth goes with it, if the game's own is this size.
        let linear = crate::shadows::scene_linear().filter(|_| crate::shadows::scene_size() == size);
        let sun = picture.sun.as_ref().map(|(resource, _)| resource);
        let putting = std::time::Instant::now();
        takeover.put(context, &picture.resource, &picture.depths_resource, sun, linear.as_ref(), size, crate::remake::split_at(size.0));
        if crate::diag::on() && putting.elapsed().as_secs_f32() > 0.008 {
            log!("diag: slow: putting the picture in the game's frame {:.1} ms", putting.elapsed().as_secs_f32() * 1000.0);
        }
        // The frame's fog goes over the scene further on, after the ambient
        // occlusion; not over a debug view, which it would hide.
        crate::ao::set_veil(Some(picture.fog_resource.clone()).filter(|_| !crate::remake::debugging()));
        let took = started.elapsed();
        self.in_place.0 += took;
        self.in_place.1 += 1;
        self.waited_for_pictures += waited;
        // `wait` is now the time the game's thread waited for the last
        // frame's picture to be submitted.
        crate::diag::note(|notes| (notes.ours, notes.wait) = (ms(took), ms(waited)));
        Ok(())
    }

    /// Waits until every picture handed to the worker has been submitted
    /// (and its fence signal with it).
    fn join_pictures(&self) {
        if let Some(pictures) = &self.pictures {
            pictures.join(self.picture_value);
        }
    }

    /// Copies the game's light maps (once a draw that reads them has been
    /// seen) into ours every [`LIGHT_MAP_EVERY`] frames, and has wgpu wait
    /// for the copy: made, and handed to the remake view, when the game's
    /// are new.
    unsafe fn copy_light_maps(&mut self, context: &ID3D11DeviceContext) -> anyhow::Result<()> {
        let Some(game) = crate::scene::light_maps().filter(|_| !self.light_maps_failed) else { return Ok(()) };
        let of = [game[0].as_raw() as usize, game[1].as_raw() as usize];
        let fresh = self.light_maps.as_ref().is_none_or(|copies| copies.of != of);
        if fresh {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            game[0].GetDesc(&mut desc);
            let usage = wgpu::TextureUsages::TEXTURE_BINDING;
            let size = (desc.Width, desc.Height);
            let made = self.shared_layers("remake-light-map", size, desc.ArraySize, DXGI_FORMAT_R16G16B16A16_FLOAT, wgpu::TextureFormat::Rgba16Float, usage).and_then(|light| {
                Ok((light, self.shared_layers("remake-light-way", size, desc.ArraySize, DXGI_FORMAT_R8G8B8A8_UNORM, wgpu::TextureFormat::Rgba8Unorm, usage)?))
            });
            let ((light11, light), (way11, way)) = match made {
                Ok(made) => made,
                Err(error) => {
                    log!("remake view: the game's light maps can't be shared ({error:#}); what they light is lit by the cube maps");
                    self.light_maps_failed = true;
                    return Ok(());
                }
            };
            log!("remake view: the game's light maps, {} atlases of {}x{}, are copied for ours every {LIGHT_MAP_EVERY} frames", desc.ArraySize, desc.Width, desc.Height);
            if let Some(remake) = &self.remake {
                lock(remake).set_light_maps([light, way]);
            }
            self.light_maps = Some(LightMapCopies { of, ours11: [light11, way11] });
        }
        if fresh {
            let Some(copies) = &self.light_maps else { return Ok(()) };
            context.CopyResource(&copies.ours11[0], &game[0]);
            context.CopyResource(&copies.ours11[1], &game[1]);
            self.fence_value += 1;
            self.context4.Signal(&self.fence11, self.fence_value).context("D3D11 fence signal")?;
            context.Flush();
            self.queue12.Wait(&self.fence12, self.fence_value).context("D3D12 fence wait")?;
        } else if let Some(copied) = self.light_maps_copied.take() {
            self.queue12.Wait(&self.fence12, copied).context("D3D12 fence wait")?;
        }
        Ok(())
    }

    /// The copy of the game's light maps every [`LIGHT_MAP_EVERY`] frames,
    /// made as the game presents: after the frame's draws, which wgpu's
    /// picture of it was done before (the game's device waited for it), and
    /// long before the next frame's picture, which waits for the copy.
    unsafe fn copy_light_maps_late(&mut self) -> anyhow::Result<()> {
        if self.frame % LIGHT_MAP_EVERY != 0 {
            return Ok(());
        }
        let (Some(copies), Some(game)) = (&self.light_maps, crate::scene::light_maps()) else { return Ok(()) };
        if copies.of != [game[0].as_raw() as usize, game[1].as_raw() as usize] {
            return Ok(());
        }
        self.context.CopyResource(&copies.ours11[0], &game[0]);
        self.context.CopyResource(&copies.ours11[1], &game[1]);
        self.fence_value += 1;
        self.context4.Signal(&self.fence11, self.fence_value).context("D3D11 fence signal")?;
        self.light_maps_copied = Some(self.fence_value);
        Ok(())
    }

    /// What the game's process holds of the graphics card's own memory
    /// and what it may, in megabytes.
    fn video_memory(&self) -> Option<(u64, u64)> {
        use windows::Win32::Graphics::Dxgi::{IDXGIAdapter3, IDXGIDevice, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO};
        unsafe {
            let adapter = self.device11.cast::<IDXGIDevice>().ok()?.GetAdapter().ok()?.cast::<IDXGIAdapter3>().ok()?;
            let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own).ok()?;
            Some((own.CurrentUsage >> 20, own.Budget >> 20))
        }
    }

    /// Logs how much of the graphics card's memory the game's process
    /// holds (its own device's and ours together) and may hold, and how
    /// much of that our renderer has; `detailed`: and what our renderer's
    /// is in, the largest first. A card whose memory is full pages, and the
    /// game then crawls whatever is drawn.
    fn report_memory(&self, detailed: bool) {
        use windows::Win32::Graphics::Dxgi::{IDXGIAdapter3, IDXGIDevice, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO};
        let mb = |bytes: u64| bytes / (1 << 20);
        let video = unsafe {
            self.device11.cast::<IDXGIDevice>().ok().and_then(|device| device.GetAdapter().ok()).and_then(|adapter| adapter.cast::<IDXGIAdapter3>().ok()).map(|adapter| {
                let (mut own, mut shared) = (DXGI_QUERY_VIDEO_MEMORY_INFO::default(), DXGI_QUERY_VIDEO_MEMORY_INFO::default());
                let _ = adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own);
                let _ = adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared);
                (own, shared)
            })
        };
        let ours = self.device.generate_allocator_report();
        let (used, set_aside) = ours.as_ref().map_or((0, 0), |report| (report.total_allocated_bytes, report.total_reserved_bytes));
        match video {
            Some((own, shared)) => log!(
                "memory: the game's process holds {} MB of the card's own memory, of {} MB it may, and {} MB of the system's on the card's behalf; of that our renderer has {} MB in use in {} MB set aside",
                mb(own.CurrentUsage),
                mb(own.Budget),
                mb(shared.CurrentUsage),
                mb(used),
                mb(set_aside)
            ),
            None => log!("memory: our renderer has {} MB in use in {} MB set aside (what the process holds of the card's couldn't be asked)", mb(used), mb(set_aside)),
        }
        if let Some((streamed, held, whole)) = self.remake.as_ref().and_then(|remake| lock(remake).texture_residency()) {
            log!(
                "memory: the models' textures: {} MB on the card of {} MB whole ({streamed} of them streamed; {} changes that added mips and {} that took them away so far; {} rounds of planning left out for want of a camera)",
                mb(held),
                mb(whole),
                na_render::texture::UPS.load(std::sync::atomic::Ordering::Relaxed),
                na_render::texture::DOWNS.load(std::sync::atomic::Ordering::Relaxed),
                na_render::stream::SKIPPED.load(std::sync::atomic::Ordering::Relaxed)
            );
        }
        if let (true, Some(report)) = (detailed, ours) {
            // By what each thing is called, numbers left out.
            let mut kinds: std::collections::HashMap<String, (u64, u32)> = Default::default();
            for allocation in &report.allocations {
                let name: String = allocation.name.chars().filter(|c| !c.is_ascii_digit()).take(48).collect();
                let kind = kinds.entry(name).or_default();
                (kind.0, kind.1) = (kind.0 + allocation.size, kind.1 + 1);
            }
            let mut kinds: Vec<_> = kinds.into_iter().collect();
            kinds.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
            for (name, (bytes, count)) in kinds.iter().take(28) {
                log!("memory:   {:>6} MB in {:>5} of '{}'", mb(*bytes), count, name);
            }
            log!("memory:   ({} kinds in all, {} things)", kinds.len(), report.allocations.len());
            // The models' textures, named `<model>:<the game's number>`.
            let is_texture = |name: &str| name.rsplit_once(':').is_some_and(|(_, id)| id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit()));
            let mut textures: Vec<_> = report.allocations.iter().filter(|a| is_texture(&a.name)).collect();
            textures.sort_by(|a, b| b.size.cmp(&a.size));
            let total: u64 = textures.iter().map(|a| a.size).sum();
            let mut by_size: std::collections::BTreeMap<u64, (u64, u32)> = Default::default();
            for a in &textures {
                let bucket = by_size.entry(a.size.next_power_of_two() >> 20).or_default();
                (bucket.0, bucket.1) = (bucket.0 + a.size, bucket.1 + 1);
            }
            log!("memory:   textures: {} MB in {}; by size up to {:?} (MB: total, count)", mb(total), textures.len(), by_size.iter().rev().map(|(cap, (bytes, n))| (*cap, mb(*bytes), *n)).collect::<Vec<_>>());
            for a in textures.iter().take(12) {
                log!("memory:     {:>5.1} MB '{}'", a.size as f64 / (1 << 20) as f64, a.name);
            }
        }
    }

    /// Logs what the remake view is drawing and what it costs.
    fn report_remake(&mut self) {
        self.report_memory(false);
        let (Some(_), Some(remake)) = (self.remake_view, &self.remake) else { return };
        lock(remake).report();
        // Where the picture's thread spends its time, per frame.
        let spent = na_render::gpu::spent();
        let frames = spent.iter().find(|(place, ..)| *place == "the remake view's frame").map_or(0, |(_, _, n)| *n);
        if frames > 0 {
            let mut parts: Vec<_> = spent.iter().map(|(place, took, _)| (*place, took.as_secs_f64() * 1000.0 / frames as f64)).collect();
            // (What ran alongside, on threads of its own, isn't of the whole.)
            let whole: f64 = parts.iter().filter(|(place, _)| !place.starts_with("(alongside)")).map(|(_, ms)| ms).sum();
            parts.sort_by(|a, b| b.1.total_cmp(&a.1));
            let said: Vec<String> = parts.iter().filter(|(_, ms)| *ms >= 0.05).map(|(place, ms)| format!("{ms:.2} {place}")).collect();
            log!("remake view: the picture's thread, {whole:.2} ms a frame ({frames} frames): {}", said.join(", "));
        }
        if self.in_place.1 > 0 {
            log!(
                "remake view: {:.2} ms of CPU per frame on the game's thread in its colour pass to hand the picture over, of it {:.2} waiting for the last picture to be submitted (the recording is on a thread of its own) ({} frames)",
                self.in_place.0.as_secs_f64() * 1000.0 / self.in_place.1 as f64,
                self.waited_for_pictures.as_secs_f64() * 1000.0 / self.in_place.1 as f64,
                self.in_place.1
            );
            self.in_place = Default::default();
            self.waited_for_pictures = Default::default();
        }
    }

    /// Reads the shared texture back through wgpu and writes it as a PNG,
    /// box-filtered down by `divisor` per axis (1 = full size).
    fn capture(&self, path: &std::path::Path, divisor: u32) -> anyhow::Result<()> {
        let t = self.targets.as_ref().context("no targets")?;
        let bgra = matches!(t.texture.format(), wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        let rgba = matches!(t.texture.format(), wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb);
        anyhow::ensure!(bgra || rgba, "capturing {:?} isn't implemented", t.texture.format());
        let row = (t.width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("capture"),
            size: (row * t.height) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            t.texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(t.height) },
            },
            wgpu::Extent3d { width: t.width, height: t.height, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        self.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None })?;
        let mapped = slice.get_mapped_range();

        let d = divisor.max(1) as usize;
        let (w, h) = (t.width as usize / d, t.height as usize / d);
        let (red, blue) = if bgra { (2, 0) } else { (0, 2) };
        let mut pixels = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let mut sum = [0u32; 3];
                for sy in 0..d {
                    let line = &mapped[(y * d + sy) * row as usize..];
                    for sx in 0..d {
                        let px = &line[(x * d + sx) * 4..][..4];
                        sum[0] += px[red] as u32;
                        sum[1] += px[1] as u32;
                        sum[2] += px[blue] as u32;
                    }
                }
                let n = (d * d) as u32;
                pixels.extend([(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8, 255]);
            }
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Written under another name, then renamed: a reader never sees half a file.
        let partial = path.with_extension("partial");
        image::save_buffer_with_format(&partial, &pixels, w as u32, h as u32, image::ColorType::Rgba8, image::ImageFormat::Png)?;
        std::fs::rename(&partial, path)?;
        Ok(())
    }

    /// The diagnostics run's part of a frame at `Present`: says what made
    /// the frame no measure of the game's, notes the card's memory, writes
    /// down the last count of who drew the scene, takes a bookmark's next
    /// step, and starts a bookmark on F9 (with the game's window in front,
    /// `focused`) or for a leftover found. `overlay`: the menu or its notice
    /// was drawn on the frame.
    fn diagnose(&mut self, overlay: bool, settings_changed: bool, focused: bool) {
        for (when, what) in [(overlay, "overlay"), (settings_changed, "settings"), (self.remake_view.is_none(), "view off"), (self.mark.is_some(), "mark")] {
            if when {
                crate::diag::flag(what);
            }
        }
        let memory = self.video_memory();
        // What our renderer holds, now and then: listing it takes a while.
        let ours = if self.frame % 300 == 0 {
            crate::diag::flag("memory report");
            self.device.generate_allocator_report().map(|report| report.total_allocated_bytes >> 20)
        } else {
            None
        };
        crate::diag::note(|notes| (notes.memory, notes.ours_mb) = (memory, ours.or(notes.ours_mb)));
        // (Not while a bookmark switches the view about.)
        // Not waited for: while the worker records a picture the census
        // waits for a later frame.
        let leftover = self.remake.as_ref().filter(|_| self.mark.is_none()).and_then(|remake| remake.try_lock().ok()?.note_census());
        self.step_mark();
        let pressed = crate::input::mark_pressed() && focused;
        // Input recorded or replayed (F8, `record.request`, `replay.request`),
        // with the F9 marks where they were made.
        let replayed_mark = crate::record::frame(self.dump_dir.as_deref(), focused, pressed);
        if self.mark.is_none() {
            // With automatic bookmarks on, the scene is one that moves fast:
            // F9 takes the quick kind too.
            // (Paused, the game stands still for all of a thorough one.)
            let steps: &'static [(&'static str, Look, u32)] = if self.auto_marks.is_some() && !crate::pause::works() { &crate::diag::QUICK_STEPS } else { &crate::diag::MARK_STEPS };
            // (`marks.auto` holding 0: none by themselves, F9 quick still.)
            if pressed || replayed_mark {
                self.start_mark(if replayed_mark { "replay" } else { "f9" }, steps, true, false);
            } else if let Some(label) = leftover {
                self.start_mark(&label, &crate::diag::LEFTOVER_STEPS, false, false);
            } else if let Some(every) = self.auto_marks.filter(|every| !every.is_zero() && crate::diag::on() && crate::diag::world()) {
                if self.auto_last.elapsed() >= every {
                    self.auto_last = std::time::Instant::now();
                    self.auto_count += 1;
                    let thorough = self.auto_count % AUTO_THOROUGH_EVERY == 0;
                    self.start_mark("auto", &crate::diag::QUICK_STEPS, thorough, !thorough);
                }
            }
        }
        // The game stands still while a bookmark is taken.
        // (Not for its trace: that holds the game up for seconds.)
        crate::pause::set(crate::pause::MARK, self.mark.as_ref().is_some_and(|mark| mark.after.is_none()));
    }

    /// Starts a bookmark: its folder, an account of the moment in it
    /// (`info.txt`), and its first picture's look from the next frame on.
    fn start_mark(&mut self, label: &str, steps: &'static [(&'static str, Look, u32)], thorough: bool, small: bool) {
        let Some(dir) = crate::diag::mark_dir(label) else { return };
        let mut info = format!("{}\n\nin force: {:?}\nsettings: {:?}\n\n", crate::diag::recent(), self.remake_view, self.settings);
        if let Some(remake) = &self.remake {
            info += &lock(remake).describe();
        }
        if let Err(e) = std::fs::write(dir.join("info.txt"), info) {
            log!("diag: couldn't write a bookmark's account: {e}");
        }
        let (_, look, settle) = steps[0];
        self.look(look);
        self.mark = Some(Mark { dir, steps, at: 0, wait: settle.saturating_sub(1), thorough, small, after: None });
    }

    /// Has the frames that follow drawn as a bookmark's picture wants. (The
    /// game's own picture comes last: nothing here switches the view back.)
    fn look(&mut self, look: Look) {
        match look {
            Look::Game => self.set_remake_view(None),
            Look::Ours | Look::Who | Look::Debug(_) => {
                crate::remake::set_who(look == Look::Who);
                crate::remake::set_debug(match look {
                    Look::Debug(name) => Some(name),
                    _ => None,
                });
            }
        }
    }

    /// A bookmark's next step, if it has waited long enough for it: the
    /// picture this frame is drawn for, and the next one's look; once they
    /// are all taken, the view as it was, then (for a thorough one) a trace
    /// and a burst once it has settled.
    fn step_mark(&mut self) {
        let Some(mark) = self.mark.as_mut() else { return };
        if mark.wait > 0 {
            mark.wait -= 1;
            return;
        }
        if mark.at < mark.steps.len() {
            let (name, look, _) = mark.steps[mark.at];
            let path = mark.dir.join(format!("{name}.png"));
            mark.at += 1;
            let next = mark.steps.get(mark.at).copied();
            // Every pixel where the detail is the point.
            let divisor = if !mark.small && matches!(look, Look::Ours | Look::Game | Look::Debug("texels")) { 1 } else { 2 };
            // A quick thorough one traces the game's own frame next.
            if name == "game" && mark.thorough && mark.steps.len() == crate::diag::QUICK_STEPS.len() {
                crate::trace::request(&mark.dir.join("game"));
            }
            if let Err(e) = self.capture(&path, divisor) {
                log!("diag: a bookmark's picture failed: {e:#}");
            }
            match next {
                Some((_, look, settle)) => {
                    self.look(look);
                    if let Some(mark) = self.mark.as_mut() {
                        mark.wait = settle.saturating_sub(1);
                    }
                }
                None => {
                    // As the settings and the files in the dump folder say.
                    crate::remake::set_who(false);
                    crate::remake::set_debug(None);
                    self.serve_requests();
                    match self.mark.as_mut() {
                        Some(mark) if mark.thorough => mark.wait = MARK_SETTLE,
                        _ => self.mark = None,
                    }
                }
            }
            return;
        }
        match mark.after {
            None => {
                mark.after = Some(MARK_TAIL);
                crate::trace::request(&mark.dir);
                self.burst = (8, 8);
                self.burst_dir = Some(mark.dir.clone());
            }
            Some(0) => {
                log!("diag: bookmark taken: {}", mark.dir.display());
                self.mark = None;
            }
            Some(left) => mark.after = Some(left - 1),
        }
    }

    /// Switches the remake view: `None` is off, otherwise how it is set up.
    fn set_remake_view(&mut self, view: Option<View>) {
        let view = view.filter(|_| !self.remake_failed);
        // Only switching it is worth a line: its settings change with
        // every notch of a slider in the menu.
        if view.is_some() != self.remake_view.is_some() {
            match view {
                Some(view) => log!("remake view on: {view:?}"),
                None => log!("remake view off"),
            }
            crate::scene::set_wanted(view.is_some());
        }
        crate::remake::set_mode(view.map(|view| view.split));
        self.remake_view = view;
    }

    /// Logs how much video memory this process (the game and the bridge
    /// together) is using, against what Windows currently budgets it.
    fn log_video_memory(&self) {
        let info = unsafe {
            (|| -> windows::core::Result<DXGI_QUERY_VIDEO_MEMORY_INFO> {
                let adapter: IDXGIAdapter3 = self.device11.cast::<IDXGIDevice>()?.GetAdapter()?.cast()?;
                let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)?;
                Ok(info)
            })()
        };
        if let Ok(info) = info {
            log!("video memory: {} MB in use, {} MB budget", info.CurrentUsage >> 20, info.Budget >> 20);
        }
    }

    /// Reads the live settings file again if it has been written since it
    /// was last read.
    fn read_settings(&mut self) {
        let Some(path) = live_settings_path(self.dump_dir.as_deref()) else { return };
        let written = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if written == self.settings_written && self.settings_from.as_ref() == Some(&path) {
            return;
        }
        self.settings_written = written;
        self.settings_from = Some(path.clone());
        let settings = Settings::load(&path);
        if settings != self.settings {
            log!("settings read from {}: {settings:?}", path.display());
            if let Some((_, overlay)) = &mut self.overlay {
                overlay.settings_changed(&self.settings, &settings);
            }
            self.settings = settings;
        }
    }

    /// Puts the settings into force, together with what a script may have
    /// asked for with files in the dump folder, and takes requests made
    /// there: `capture.request` (the next frame is written as `capture.png`,
    /// at half size unless the file contains the word "full"),
    /// `burst.request` (holding a number: that many consecutive frames are
    /// written as `burst_00.png` and so on, at half size),
    /// `trace.request`, `shaders.reload`, `timing.reset`.
    fn serve_requests(&mut self) {
        // The player's settings, with what the mods' scripts and plugins
        // put over them while they are on (never saved).
        let settings = crate::scripts::in_force(&self.settings);
        crate::presenter::set_wanted(settings.in_between != na_config::InBetween::Off);
        let dir = self.dump_dir.clone();
        let flag = |name: &str| dir.as_ref().is_some_and(|dir| dir.join(name).exists());
        // `remake.on` in the dump folder switches the view on whatever the
        // settings say, and may say how it is set up; `remake.off` switches
        // it off whatever they say.
        let scripted = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.on")).ok()).map(|text| View::parse(&text));
        // Path tracing (also the menu's GI type) and reflections by rays: by
        // `remake.pathtrace` and `remake.rayreflect` (low, medium or high).
        let level = |file: &str| dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join(file)).ok()).and_then(|text| na_config::Level::parse(&text));
        let on = |level: Option<na_config::Level>| level.filter(|level| *level != na_config::Level::Off);
        let (path, reflect) = (on(level("remake.pathtrace")), on(level("remake.rayreflect")));
        let view = scripted.or_else(|| settings.remake.then(|| View::with_rays(&settings, path, reflect)));
        // `remake.lod` names the level of detail, whoever switched the view on.
        let lod = crate::remake::scripted_lod(dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.lod")).ok()).as_deref());
        let view = view.map(|view| View { lod: lod.unwrap_or(view.lod), ..view });
        // `remake.flora` says `on` or `off`: the pack's plants or the game's.
        let flora = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.flora")).ok()).map(|text| !text.trim().eq_ignore_ascii_case("off"));
        let view = view.map(|view| View { flora: flora.unwrap_or(view.flora), ..view });
        // `remake.trees` says `generated`, `upscaled` or `original`.
        let trees = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.trees")).ok()).and_then(|text| na_config::Trees::parse(&text));
        let view = view.map(|view| View { trees: trees.unwrap_or(view.trees), ..view });
        // `remake.grass` says `off`, `low`, `medium` or `high`.
        let grass = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.grass")).ok()).and_then(|text| na_config::Grass::parse(&text));
        let view = view.map(|view| View { grass: grass.unwrap_or(view.grass), ..view });
        // `remake.grasstype` names a kind of grass (as `grass_type` does),
        // and may go on with the density.
        let grass_type = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.grasstype")).ok());
        let view = view.map(|view| match grass_type.as_deref().map(|text| text.split_whitespace().collect::<Vec<_>>()) {
            Some(words) => {
                let amount = |at: usize, otherwise: f32| words.get(at).and_then(|n| n.parse::<f32>().ok()).filter(|n| n.is_finite()).map_or(otherwise, |n| n.clamp(0.0, 2.0));
                View {
                    grass_kind: words.first().and_then(|word| na_config::GrassKind::parse(word)).unwrap_or(view.grass_kind),
                    grass_tall: amount(1, view.grass_tall),
                    ..view
                }
            }
            None => view,
        });
        // `remake.shadows` says `low`, `medium`, `high` or `ultra`.
        let shadows = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.shadows")).ok()).and_then(|text| na_config::Shadows::parse(&text));
        let view = view.map(|view| View { shadows: shadows.unwrap_or(view.shadows), ..view });
        // `remake.ambient` says `sky` or `game`.
        let ambient = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.ambient")).ok()).and_then(|text| na_config::Ambient::parse(&text));
        let view = view.map(|view| View { ambient_game: ambient.map_or(view.ambient_game, |ambient| ambient == na_config::Ambient::Game), ..view });
        // `remake.reflections` likewise.
        let mirrored = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.reflections")).ok()).and_then(|text| na_config::Ambient::parse(&text));
        let view = view.map(|view| View { mirror_game: mirrored.map_or(view.mirror_game, |mirrored| mirrored == na_config::Ambient::Game), ..view });
        // `remake.sky` and `remake.contact` say `off`, `low`, `medium` or `high`.
        let (sky, contact) = (level("remake.sky"), level("remake.contact"));
        // And `remake.rayshadows` and `remake.rayocclusion`.
        let (ray_sun, ray_near) = (level("remake.rayshadows"), level("remake.rayocclusion"));
        // `remake.lights` too.
        let lights = level("remake.lights");
        let view = view.map(|view| View { lamps: lights.map_or(view.lamps, |level| level.pick(8, 16, 32)), ..view });
        let view = view.map(|view| View {
            sky_taps: sky.map_or(view.sky_taps, |level| level.pick(3, 5, 8)),
            contact_steps: contact.map_or(view.contact_steps, |level| level.pick(6, 10, 16)),
            sun_rays: ray_sun.map_or(view.sun_rays, |level| level.pick(2, 4, 8)),
            near_rays: ray_near.map_or(view.near_rays, |level| level.pick(1, 2, 4)),
            ..view
        });
        // `remake.fog` says `off`, `low`, `medium` or `high`.
        let fog = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.fog")).ok()).and_then(|text| na_config::Fog::parse(&text));
        let view = view.map(|view| View { fog: fog.unwrap_or(view.fog), ..view });
        // `remake.fogtype` says `volumetric` or `classic`.
        let fog_type = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.fogtype")).ok()).and_then(|text| na_config::FogType::parse(&text));
        let view = view.map(|view| View { fog_classic: fog_type.map_or(view.fog_classic, |kind| kind == na_config::FogType::Classic), ..view });
        // `remake.leaves` holds four numbers: the generated trees' leaf colour
        // gain (r g b) and how much light a crown's inside keeps.
        let leaves = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.leaves")).ok()).and_then(|text| {
            let n: Vec<f32> = text.split_whitespace().filter_map(|n| n.parse().ok()).filter(|n: &f32| n.is_finite()).collect();
            (n.len() == 4).then(|| [n[0].clamp(0.0, 4.0), n[1].clamp(0.0, 4.0), n[2].clamp(0.0, 4.0), n[3].clamp(0.0, 1.0)])
        });
        let view = view.map(|view| View { leaves: leaves.unwrap_or(view.leaves), ..view });
        // `remake.bounce` says `off`, `low`, `medium` or `high`, and may go
        // on with how strong (1: as reckoned).
        let bounce = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.bounce")).ok()).and_then(|text| {
            let mut words = text.split_whitespace();
            let level = na_config::Level::parse(words.next()?)?;
            let strength = words.next().and_then(|n| n.parse::<f32>().ok()).filter(|n| n.is_finite()).map_or(1.0, |n| n.clamp(0.0, 8.0));
            Some((level.pick(8, 16, 32), strength))
        });
        let view = view.map(|view| View { bounce: bounce.unwrap_or(view.bounce), ..view });
        // `remake.gi` the same, for the light probes, and may go on with the
        // bounce's strength (else the setting's).
        let gi = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.gi")).ok()).and_then(|text| {
            let mut words = text.split_whitespace();
            let level = na_config::Level::parse(words.next()?)?;
            let strength = words.next().and_then(|n| n.parse::<f32>().ok()).filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 8.0));
            Some((level.pick(64, 128, 192), strength))
        });
        let view = view.map(|view| View { gi: gi.map_or(view.gi, |(rays, strength)| (rays, strength.unwrap_or(view.gi.1))), ..view });
        // `remake.gitype` says `probes`, `rays` or `path`.
        let gi_type = dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.gitype")).ok()).and_then(|text| na_config::GiType::parse(&text));
        let view = view.map(|view| match gi_type {
            Some(kind) => View {
                gi_rays: kind == na_config::GiType::Rays || view.gi_path > 0,
                gi_path: view.gi_path,
                ..view
            },
            None => view,
        });
        let view = view.filter(|_| !flag("remake.off"));
        // Our water by the settings; `remake.water` and `remake.gamewater`
        // in the dump folder say whose whatever they say.
        crate::remake::set_ours_water(flag("remake.water") || (settings.water == na_config::Water::New && !flag("remake.gamewater")));
        crate::remake::set_water_effects(settings.water_ripples, settings.water_waves);
        // `diag.on`, while it is there, keeps a diagnostics run going, by
        // the name it holds; and the run is told what is in force.
        if let Some(dir) = &dir {
            crate::diag::serve(dir, std::fs::read_to_string(dir.join("diag.on")).ok().as_deref());
            crate::diag::config(format!("view {view:?}; settings {:?}", settings));
        }
        // A bookmark taking its pictures says how the frame is drawn.
        let marking = self.mark.as_ref().is_some_and(|mark| mark.at < mark.steps.len());
        if !marking {
            self.set_remake_view(view);
        }
        // What the settings no longer hold is off unless a file here asks
        // for it: our filter for the game's own sun shadows (`shaders.on`),
        // its extra cascade (`shadows.mid`), the corner panel (`panel.on`).
        crate::shaders::set_enabled(flag("shaders.on") && !flag("shaders.off"));
        // `lampshadows.off`: the lamps light through everything, as the
        // game's do (for comparing).
        na_render::lamp_shadow::set_enabled(!flag("lampshadows.off"));
        PICTURE_SYNC.store(flag("picture.sync"), std::sync::atomic::Ordering::Relaxed);
        crate::shadows::set_native(flag("shadows.native"));
        crate::shadows::set_mid_off(!flag("shadows.mid") || flag("shadows.nomid"));
        self.panel = flag("panel.on");
        // The occlusion from the picture's depth, where it is the one asked
        // for (the rays' is the remake view's).
        crate::ao::set_off(settings.occlusion != na_config::Occlusion::Screen || path.is_some() || settings.path_tracing || flag("ao.off"));
        crate::ao::set_quality(settings.occlusion_quality, settings.occlusion_strength);
        crate::remake::set_one_pass(flag("remake.onepass"));
        if !marking {
            crate::remake::set_who(flag("remake.who"));
        }
        crate::remake::set_grass_shadow(dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("grass.shadow")).ok()).and_then(|text| {
            let numbers: Vec<f32> = text.split_whitespace().filter_map(|n| n.parse().ok()).collect();
            (numbers.len() == 2).then(|| [numbers[0], numbers[1]])
        }));
        if !marking {
            crate::remake::set_debug(dir.as_ref().and_then(|dir| std::fs::read_to_string(dir.join("remake.debug")).ok()).as_deref());
        }
        let Some(dir) = &dir else { return };
        // `mark.request`: a bookmark of the diagnostics run, as F9 takes,
        // named by what the file holds.
        let mark = dir.join("mark.request");
        if mark.exists() {
            let label: String = std::fs::read_to_string(&mark).unwrap_or_default().trim().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(24).collect();
            let _ = std::fs::remove_file(&mark);
            if crate::diag::on() && self.mark.is_none() {
                self.start_mark(if label.is_empty() { "request" } else { &label }, &crate::diag::MARK_STEPS, true, false);
            }
        }
        // `scan.request`: commands for the memory scanner (scan.rs).
        crate::scan::serve(dir);
        // `pause.on`, while it is there: the game's world paused.
        crate::pause::file(std::fs::read_to_string(dir.join("pause.on")).ok().as_deref());
        // `marks.auto`, while it is there: a quick bookmark every so many
        // seconds (what it holds; 5 if nothing), for a scene that moves too
        // fast to press F9 in; 0, none by themselves, and F9's quick.
        self.auto_marks = std::fs::read_to_string(dir.join("marks.auto")).ok().map(|text| {
            let seconds = text.trim().parse::<f32>().unwrap_or(5.0);
            std::time::Duration::from_secs_f32(if seconds <= 0.0 { 0.0 } else { seconds.clamp(1.0, 600.0) })
        });
        // `passes.log`: how the game's next few hundred changes of render
        // targets are taken (which pass each is), into the log.
        let passes = dir.join("passes.log");
        if passes.exists() {
            let _ = std::fs::remove_file(&passes);
            crate::shadows::say_passes(240);
        }
        // `sway.log`: the seeds of a few swaying placements, for the next
        // few frames, into the log.
        let sways = dir.join("sway.log");
        if sways.exists() {
            let _ = std::fs::remove_file(&sways);
            crate::remake::say_sways(6);
        }
        // `casters.log`: the casters near the camera and which of the
        // game's shadow maps each went into, once. `casters.near`, while it
        // is there, holds a number whose bits name the game's maps whose
        // scenery may cast ours (for trying out).
        // `shadows.cull`: which faces of what is solid our shadow maps
        // leave out, `back`, `front` or `none`, while it is there.
        if let Some(mode) = std::fs::read_to_string(dir.join("shadows.cull")).ok().map(|text| match text.trim() {
            "none" => 0,
            "back" => 1,
            _ => 2,
        }) {
            na_render::shadow::set_caster_cull(mode);
        }
        // `shadows.raycull`: likewise for rays towards the sun, `facing`
        // (the faces a ray meets head on) or `away`.
        if let Some(flags) = std::fs::read_to_string(dir.join("shadows.raycull")).ok().map(|text| match text.trim() {
            "facing" => 0x10,
            "away" => 0x20,
            _ => 0,
        }) {
            na_render::shadow::set_ray_cull(flags);
        }
        let meshes = dir.join("meshes.log");
        if meshes.exists() {
            let _ = std::fs::remove_file(&meshes);
            crate::scene::say_meshes();
        }
        let casters = dir.join("casters.log");
        if casters.exists() {
            let _ = std::fs::remove_file(&casters);
            crate::remake::say_casters();
        }
        crate::remake::set_near_casters(std::fs::read_to_string(dir.join("casters.near")).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0));
        // `memory.log`: what holds the graphics card's memory, once.
        let memory = dir.join("memory.log");
        if memory.exists() {
            let _ = std::fs::remove_file(&memory);
            self.report_memory(true);
        }
        // `textures.full`, while it is there: every streamed texture whole
        // on the GPU (for comparing pictures with and without streaming).
        na_render::texture::WHOLE.store(dir.join("textures.full").exists(), std::sync::atomic::Ordering::Relaxed);
        // `rays.nobend`, while it is there: nothing that bones bend is traced
        // against (for finding out what the bending costs).
        na_render::rt::BEND.store(!dir.join("rays.nobend").exists(), std::sync::atomic::Ordering::Relaxed);
        // `remake.skip` holds a number: what of the lit pass to leave out,
        // for timing (bits as frame.wgsl's `skipping` has them).
        na_render::renderer::SKIP.store(std::fs::read_to_string(dir.join("remake.skip")).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0), std::sync::atomic::Ordering::Relaxed);
        // `lights.log`: what the game has bound for its lighting, once.
        let lights = dir.join("lights.log");
        if lights.exists() {
            let _ = std::fs::remove_file(&lights);
            crate::scene::say_lighting();
        }
        let reset = dir.join("timing.reset");
        if reset.exists() {
            let _ = std::fs::remove_file(&reset);
            crate::timing::reset();
        }
        let reload = dir.join("shaders.reload");
        if reload.exists() {
            let _ = std::fs::remove_file(&reload);
            unsafe { crate::shaders::reload() };
        }
        let trace = dir.join("trace.request");
        if trace.exists() {
            let _ = std::fs::remove_file(&trace);
            crate::trace::request(dir);
        }
        // `burst.request` holds how many consecutive frames to write, as
        // `burst_00.png` and so on (16 at most).
        let burst = dir.join("burst.request");
        if burst.exists() {
            let frames = std::fs::read_to_string(&burst).ok().and_then(|text| text.trim().parse::<u32>().ok()).unwrap_or(8).clamp(1, 16);
            let _ = std::fs::remove_file(&burst);
            self.burst = (frames, frames);
        }
        let request = dir.join("capture.request");
        if request.exists() {
            // The request file may say "full" to get every pixel.
            self.capture_pending = Some(std::fs::read_to_string(&request).is_ok_and(|text| text.contains("full")));
            let _ = std::fs::remove_file(&request);
        }
    }

    /// A mod's photo: the frame just shared with wgpu, at full size, in
    /// `photos` beside the game's exe, named by the time.
    fn take_photo(&mut self) {
        let Some(dir) = crate::config::exe_dir().map(|dir| dir.join("photos")) else { return };
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log!("photo: couldn't make {}: {e}", dir.display());
            return;
        }
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let name = format!("NieR Automata {:04}-{:02}-{:02} {:02}.{:02}.{:02}.{:03}.png", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds);
        let path = dir.join(name);
        match self.capture(&path, 1) {
            Ok(()) => log!("photo: {}", path.display()),
            Err(e) => log!("photo failed: {e:#}"),
        }
    }

    /// Writes the frame just shared with wgpu as `capture.png` in the dump
    /// folder, and with it everything a script might want to know.
    fn serve_capture(&mut self, full: bool) {
        let Some(dir) = self.dump_dir.clone() else { return };
        let dir = &dir;
        crate::diag::flag("capture");
        match self.capture(&dir.join("capture.png"), if full { 1 } else { 2 }) {
            Ok(()) => log!("capture written (frame {}{})", self.frame, if full { ", full size" } else { "" }),
            Err(e) => log!("capture failed: {e:#}"),
        }
        crate::textures::write_census(dir);
        crate::scene::write_census(dir);
        crate::timing::report();
        self.report_remake();
        if self.intervals.1 > 0 {
            let ms = self.intervals.0.as_secs_f64() * 1000.0 / self.intervals.1 as f64;
            log!("frames: {ms:.2} ms apart ({:.0} a second) over the last {}", 1000.0 / ms, self.intervals.1);
            self.intervals = Default::default();
        }
        self.log_video_memory();
    }
}

/// The settings file in force: `settings.override` in the dump folder while
/// it is there (a script's settings for a test, the user's own file left as
/// it is: the menu then saves to the override too), else the user's.
fn live_settings_path(dump: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    dump.map(|dir| dir.join("settings.override")).filter(|path| path.exists()).or_else(crate::config::settings_path)
}
