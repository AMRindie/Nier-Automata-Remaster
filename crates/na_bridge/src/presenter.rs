//! Our presenter: frames put on screen at the monitor's rate, whatever the
//! game's own pace (60 a second, kept by its own clock: its `Present`
//! hardly ever waits).
//!
//! **Nothing here touches the game's device from another thread.** A first
//! version shared the game's D3D11 context with a thread of ours
//! (`ID3D11Multithread`); D3D11 then routes every call through other code,
//! past the bridge's hooks, and the bridge lost sight of the game's draws
//! for the rest of the session. So the frame crosses to wgpu instead, as
//! the menu's does:
//!
//! * At the game's `Present`, after the bridge's own work there, the bridge
//!   copies the finished back buffer into one of three textures shared
//!   with wgpu and signals the shared fence ([`queue_frame`]); the game's
//!   own `Present` is then skipped ([`take_queued`]).
//! * A thread of ours ([`run`]) has a window of its own laid over the
//!   game's picture, a child of the game's window with a wgpu swap chain.
//!   At each refresh of the monitor it has the GPU wait for the newest
//!   frame's fence, draws that frame in and presents.
//!
//! The frames between the game's repeat its newest.
//!
//! With in-between frames off, none of this runs and the game presents its
//! own frames as it always has.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12Fence};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, PeekMessageW, RegisterClassExW, SetWindowPos, HWND_TOP, MSG, PM_REMOVE,
    SWP_NOACTIVATE, WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_DISABLED, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT, WS_VISIBLE,
};

/// How many of the game's frames are kept for the presenter: the one
/// shown, the one coming, and one the game is copying into.
pub const SLOTS: usize = 3;

/// Whether the settings ask for the presenter.
static WANTED: AtomicBool = AtomicBool::new(false);
/// Counted up to stop the thread under way (another starts for a new size).
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Set by the thread once its window and swap chain are ready.
static READY: AtomicBool = AtomicBool::new(false);
/// Set when this `Present`'s frame went to the presenter.
static QUEUED: AtomicBool = AtomicBool::new(false);
/// The newest of the game's frames: its slot, and the fence value its copy
/// signals.
static NEWEST: Mutex<Option<(usize, u64)>> = Mutex::new(None);
/// Frames the presenter has shown.
static SHOWN: AtomicU64 = AtomicU64::new(0);

/// From the settings: whether the presenter shows the frames.
pub fn set_wanted(wanted: bool) {
    if WANTED.swap(wanted, Ordering::AcqRel) != wanted {
        log!("presenter: {}", if wanted { "asked for" } else { "off" });
        if !wanted {
            stop();
        }
    }
}

pub fn wanted() -> bool {
    WANTED.load(Ordering::Acquire)
}

/// Ends the thread under way, if one is.
pub fn stop() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    READY.store(false, Ordering::Release);
    *NEWEST.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The bridge copied the game's frame into `slot` and signalled `fence`.
/// Returns whether the presenter takes it (its thread is ready): then the
/// game's own `Present` is skipped.
pub fn queue_frame(slot: usize, fence: u64) -> bool {
    if !READY.load(Ordering::Acquire) {
        return false;
    }
    *NEWEST.lock().unwrap_or_else(|e| e.into_inner()) = Some((slot, fence));
    QUEUED.store(true, Ordering::Release);
    true
}

/// For the `Present` hook: whether this frame went to the presenter.
pub fn take_queued() -> bool {
    QUEUED.swap(false, Ordering::AcqRel)
}

thread_local! {
    /// True on the presenter's thread.
    static ITS_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether this is the presenter's thread: its swap chain's `Present` and
/// `ResizeBuffers` go through the bridge's hooks like the game's, and are
/// to be let through untouched.
pub fn on_its_thread() -> bool {
    ITS_THREAD.get()
}

/// Frames the presenter has shown, for tests.
#[no_mangle]
pub extern "system" fn na_bridge_presenter_shown() -> u64 {
    SHOWN.load(Ordering::Relaxed)
}

/// What the presenter's thread works with: the bridge's wgpu device, its
/// D3D12 queue and the shared fence, the game's window, and the textures
/// the game's frames are copied into.
pub struct Start {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub queue12: ID3D12CommandQueue,
    pub fence12: ID3D12Fence,
    pub parent: HWND,
    pub slots: Vec<wgpu::Texture>,
}

// D3D12 queues and fences are free-threaded; the window handle is only a
// number.
unsafe impl Send for Start {}

/// Starts a thread for these slots, ending any before it.
pub fn start(start: Start) {
    stop();
    let generation = GENERATION.load(Ordering::Acquire);
    let spawned = std::thread::Builder::new().name("na-presenter".into()).spawn(move || {
        ITS_THREAD.set(true);
        if let Err(e) = unsafe { run(start, generation) } {
            log!("presenter: stopped: {e:#}");
        }
        if GENERATION.load(Ordering::Acquire) == generation {
            READY.store(false, Ordering::Release);
        }
    });
    if let Err(e) = spawned {
        log!("presenter: no thread ({e})");
    }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(window, message, wparam, lparam)
}

/// The game's window's inside, in pixels.
unsafe fn client_size(window: HWND) -> (u32, u32) {
    let mut rect = RECT::default();
    let _ = GetClientRect(window, &mut rect);
    ((rect.right - rect.left).max(1) as u32, (rect.bottom - rect.top).max(1) as u32)
}

/// The presenter's thread, until it is no longer wanted or a new one is
/// started.
unsafe fn run(start: Start, generation: u64) -> anyhow::Result<()> {
    use anyhow::Context;
    let current = || GENERATION.load(Ordering::Acquire) == generation && WANTED.load(Ordering::Acquire);
    let instance = GetModuleHandleW(None)?;
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        lpszClassName: w!("na_presenter"),
        ..Default::default()
    };
    // Registered once for the process; a second time fails harmlessly.
    RegisterClassExW(&class);
    let mut size = client_size(start.parent);
    // A child of the game's window, over its picture: it takes no input
    // (disabled, see-through to the mouse) and never becomes active.
    let window = CreateWindowExW(
        WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
        w!("na_presenter"),
        w!("na_presenter"),
        WS_CHILD | WS_VISIBLE | WS_DISABLED | WS_CLIPSIBLINGS,
        0,
        0,
        size.0 as i32,
        size.1 as i32,
        Some(start.parent),
        None,
        Some(instance.into()),
        None,
    )
    .context("creating the presenter's window")?;
    let result = (|| -> anyhow::Result<()> {
        let mut handle = raw_window_handle::Win32WindowHandle::new(std::num::NonZeroIsize::new(window.0 as isize).context("no window handle")?);
        handle.hinstance = std::num::NonZeroIsize::new(instance.0 as isize);
        let surface = start
            .instance
            .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle { raw_display_handle: Some(raw_window_handle::RawDisplayHandle::Windows(raw_window_handle::WindowsDisplayHandle::new())), raw_window_handle: raw_window_handle::RawWindowHandle::Win32(handle) })
            .context("creating the presenter's surface")?;
        let caps = surface.get_capabilities(&start.adapter);
        // A format that isn't sRGB: the game's frame is already in the
        // screen's encoding, and goes through as it is.
        let format = caps.formats.iter().copied().find(|f| !f.is_srgb()).context("no surface format that isn't sRGB")?;
        let mut config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.0,
            height: size.1,
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 1,
        };
        surface.configure(&start.device, &config);
        let blit = Blit::new(&start.device, format, &start.slots);
        log!("presenter: on, {}x{} in {format:?}", size.0, size.1);
        READY.store(true, Ordering::Release);
        let (started, shown_before) = (Instant::now(), SHOWN.load(Ordering::Relaxed));
        while current() {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, Some(window), 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            // The game's window may change size before its swap chain does.
            let now = client_size(start.parent);
            if now != size {
                size = now;
                let _ = SetWindowPos(window, Some(HWND_TOP), 0, 0, size.0 as i32, size.1 as i32, SWP_NOACTIVATE);
                (config.width, config.height) = size;
                surface.configure(&start.device, &config);
            }
            let Some((slot, fence)) = *NEWEST.lock().unwrap_or_else(|e| e.into_inner()) else {
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            };
            // Waits for the next refresh (one frame queued at most).
            let frame = match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
                wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                    surface.configure(&start.device, &config);
                    continue;
                }
                _ => continue,
            };
            // The GPU waits for D3D11's copy of the frame to have landed.
            start.queue12.Wait(&start.fence12, fence).context("D3D12 fence wait")?;
            let view = frame.texture.create_view(&Default::default());
            let mut encoder = start.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("presenter") });
            blit.draw(&mut encoder, &view, slot);
            start.queue.submit([encoder.finish()]);
            frame.present();
            SHOWN.fetch_add(1, Ordering::Relaxed);
            crate::pace::displayed();
        }
        let shown = SHOWN.load(Ordering::Relaxed) - shown_before;
        let seconds = started.elapsed().as_secs_f64();
        log!("presenter: off; {shown} frames shown in {seconds:.1} s ({:.1} a second)", shown as f64 / seconds.max(0.001));
        Ok(())
    })();
    let _ = DestroyWindow(window);
    result
}

/// Draws one of the slots over the whole of the presenter's window.
struct Blit {
    pipeline: wgpu::RenderPipeline,
    binds: Vec<wgpu::BindGroup>,
}

impl Blit {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat, slots: &[wgpu::Texture]) -> Blit {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("presenter"), source: wgpu::ShaderSource::Wgsl(include_str!("presenter.wgsl").into()) });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("presenter"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("presenter"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            multiview_mask: None,
            label: Some("presenter"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            cache: None,
        });
        let binds = slots
            .iter()
            .map(|slot| {
                let view = slot.create_view(&Default::default());
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("presenter"),
                    layout: &layout,
                    entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
                })
            })
            .collect();
        Blit { pipeline, binds }
    }

    fn draw(&self, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, slot: usize) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            multiview_mask: None,
            label: Some("presenter"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                depth_slice: None,
                view: target,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.binds[slot], &[]);
        pass.draw(0..3, 0..1);
    }
}
