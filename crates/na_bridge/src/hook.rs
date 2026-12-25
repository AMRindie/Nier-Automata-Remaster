//! Getting called by the game: at `Present`, and when it creates its device.
//!
//! Every DXGI swap chain in the process shares one implementation, so a
//! throwaway swap chain of our own is enough to find `Present` and
//! `ResizeBuffers`: their addresses are in its vtable. Those two FUNCTIONS
//! are then detoured in place (their first bytes become a jump here, and a
//! trampoline keeps the originals callable). The same goes for the D3D11
//! device's methods, which `textures` detours.
//!
//! `D3D11CreateDevice` itself is detoured first, before the slower probe, so
//! the device methods are hooked the moment the game's device exists and no
//! texture is created unseen.
//!
//! **Inline, not a vtable swap, because of Steam's overlay.** The first
//! version replaced the two vtable pointers. Steam's overlay had already
//! detoured the real `Present`; when the game later created its swap chain,
//! Steam found an unfamiliar function in the vtable (ours) and detoured that
//! too, and from then on each hook's "original" led to the other: a stack
//! overflow nine seconds into the real game. Detouring the real function
//! leaves the vtable alone, so Steam sees the function it already knows, and
//! the two hooks simply chain. This is how overlays coexist in general.
//!
//! Nothing on disk is modified; the patch is to this process's memory only.

use crate::{ao, bridge, diag, remake, scene, shaders, shadows, textures, trace};
use anyhow::Context;
use retour::RawDetour;
use std::cell::Cell;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, Once};
use windows::core::{s, w, Interface, HRESULT};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{D3D11CreateDeviceAndSwapChain, ID3D11Device, D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_MODE_DESC, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGISwapChain, DXGI_PRESENT_TEST, DXGI_SWAP_CHAIN_DESC, DXGI_SWAP_EFFECT_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPED};

/// IDXGISwapChain vtable slots (IUnknown 0-2, IDXGIObject 3-6,
/// IDXGIDeviceSubObject 7, then the swap chain's own).
const SLOT_PRESENT: usize = 8;
const SLOT_RESIZE_BUFFERS: usize = 13;

type PresentFn = unsafe extern "system" fn(*mut c_void, u32, u32) -> HRESULT;
type ResizeBuffersFn = unsafe extern "system" fn(*mut c_void, u32, u32, u32, DXGI_FORMAT, u32) -> HRESULT;
/// `D3D11CreateDevice`: adapter, driver type, software module, flags, feature
/// levels + count, SDK version, then the device, level and context it returns.
type CreateDeviceFn = unsafe extern "system" fn(
    *mut c_void,
    i32,
    *mut c_void,
    u32,
    *const i32,
    u32,
    u32,
    *mut *mut c_void,
    *mut i32,
    *mut *mut c_void,
) -> HRESULT;

/// One inline detour: where it's attached, and the trampoline that still
/// reaches the function underneath.
pub struct Hook {
    target: AtomicUsize,
    original: AtomicUsize,
}

/// Attaching patches code, one hook at a time.
static ATTACHING: Mutex<()> = Mutex::new(());

impl Hook {
    pub const fn new() -> Hook {
        Hook { target: AtomicUsize::new(0), original: AtomicUsize::new(0) }
    }

    /// Detours the function at `target` to `hook`. Returns false if this
    /// hook is already on that function. The trampoline is published BEFORE
    /// the jump is written, so a call racing the patch always finds a valid
    /// original.
    pub unsafe fn attach(&self, target: usize, hook: *const ()) -> anyhow::Result<bool> {
        let _one_at_a_time = ATTACHING.lock().unwrap_or_else(|e| e.into_inner());
        match self.target.load(Ordering::SeqCst) {
            0 => {}
            current if current == target => return Ok(false),
            current => anyhow::bail!("already attached at {current:#x}, asked for {target:#x}"),
        }
        let detour = RawDetour::new(target as *const (), hook)?;
        self.original.store(detour.trampoline() as *const () as usize, Ordering::SeqCst);
        detour.enable()?;
        self.target.store(target, Ordering::SeqCst);
        // Dropping a detour removes it; these stay for the life of the process.
        std::mem::forget(detour);
        Ok(true)
    }

    /// The function underneath, for the hook to call.
    pub fn original(&self) -> usize {
        self.original.load(Ordering::SeqCst)
    }

    pub fn is_on(&self, target: usize) -> bool {
        self.target.load(Ordering::SeqCst) == target
    }
}

static PRESENT: Hook = Hook::new();
static RESIZE_BUFFERS: Hook = Hook::new();
static CREATE_DEVICE: Hook = Hook::new();

/// True once the game (not our probe) has been seen creating a device.
static GAME_DEVICE_SEEN: AtomicBool = AtomicBool::new(false);

pub fn game_device_seen() -> bool {
    GAME_DEVICE_SEEN.load(Ordering::SeqCst)
}

/// Detours `D3D11CreateDevice`, then finds the swap chain's `Present` and
/// `ResizeBuffers` and detours both.
pub fn install() -> anyhow::Result<()> {
    unsafe {
        // Quick, and first: from here on a device can't appear unnoticed.
        let d3d11 = LoadLibraryW(w!("d3d11.dll")).context("loading d3d11.dll")?;
        let create_device = GetProcAddress(d3d11, s!("D3D11CreateDevice")).context("d3d11.dll has no D3D11CreateDevice")?;
        CREATE_DEVICE.attach(create_device as usize, create_device_hook as *const ()).context("detouring D3D11CreateDevice")?;
        crate::input::install();

        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("na_bridge probe"),
            WS_OVERLAPPED,
            0,
            0,
            64,
            64,
            None,
            None,
            None,
            None,
        )
        .context("creating the probe window")?;
        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC { Width: 64, Height: 64, Format: DXGI_FORMAT_R8G8B8A8_UNORM, ..Default::default() },
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 1,
            OutputWindow: window,
            Windowed: true.into(),
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            Flags: 0,
        };
        let mut swap_chain: Option<IDXGISwapChain> = None;
        let mut device: Option<ID3D11Device> = None;
        PROBING.set(true);
        let created = D3D11CreateDeviceAndSwapChain(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_FLAG(0),
            None,
            D3D11_SDK_VERSION,
            Some(&desc),
            Some(&mut swap_chain),
            Some(&mut device),
            None,
            None,
        );
        PROBING.set(false);
        let result = created.context("creating the probe swap chain").and_then(|()| {
            let swap_chain = swap_chain.context("probe swap chain missing")?;
            let vtable = *(swap_chain.as_raw() as *const *const usize);
            PRESENT.attach(vtable.add(SLOT_PRESENT).read(), present_hook as *const ()).context("detouring Present")?;
            RESIZE_BUFFERS.attach(vtable.add(SLOT_RESIZE_BUFFERS).read(), resize_buffers_hook as *const ()).context("detouring ResizeBuffers")?;
            // In case the game's device was created before any of this ran.
            hook_device(device.context("probe device missing")?.as_raw())?;
            Ok(())
        });
        let _ = DestroyWindow(window);
        result
    }
}

/// Detours the methods of `device` and of its immediate context that the
/// bridge listens to. Every D3D11 device in the process shares one
/// implementation, so doing this for any device does it for the game's, and
/// doing it again is harmless.
unsafe fn hook_device(device: *mut c_void) -> anyhow::Result<()> {
    textures::hook_device(device).context("detouring the device's texture methods")?;
    trace::hook_device(device).context("detouring the device's shader methods")?;
    let context = ID3D11Device::from_raw_borrowed(&device).context("no device")?.GetImmediateContext().context("no immediate context")?;
    trace::hook_context(context.as_raw()).context("detouring the context's draw methods")?;
    shaders::hook_context(context.as_raw()).context("detouring PSSetShader")?;
    shadows::hook_context(context.as_raw()).context("detouring the render target and viewport methods")?;
    textures::hook_context(context.as_raw()).context("detouring the context's texture binds")?;
    Ok(())
}

thread_local! {
    /// True while this thread is creating the probe device.
    static PROBING: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "system" fn create_device_hook(
    adapter: *mut c_void,
    driver_type: i32,
    software: *mut c_void,
    flags: u32,
    levels: *const i32,
    level_count: u32,
    sdk_version: u32,
    device: *mut *mut c_void,
    level: *mut i32,
    context: *mut *mut c_void,
) -> HRESULT {
    let original: CreateDeviceFn = std::mem::transmute(CREATE_DEVICE.original());
    let result = original(adapter, driver_type, software, flags, levels, level_count, sdk_version, device, level, context);
    if result.is_ok() && !device.is_null() && !(*device).is_null() {
        let created = *device;
        guarded(|| {
            if let Err(e) = hook_device(created) {
                log!("couldn't hook a new device: {e:#}");
            }
            if !PROBING.get() && !GAME_DEVICE_SEEN.swap(true, Ordering::SeqCst) {
                log!("the game created its D3D11 device (flags {flags:#x}); its texture methods are hooked from the start");
            }
        });
    }
    result
}

/// Runs bridge code so that nothing it does can take the game down with it:
/// a panic disables the bridge and the game carries on unmodified.
fn guarded(f: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(f)).is_err() {
        log!("panic inside a hook: the bridge is now disabled");
        bridge::disable();
    }
}

thread_local! {
    /// True while this thread is inside the bridge's Present work.
    static IN_PRESENT: Cell<bool> = const { Cell::new(false) };
}
static FIRST_PRESENT: Once = Once::new();

unsafe extern "system" fn present_hook(this: *mut c_void, sync_interval: u32, flags: u32) -> HRESULT {
    let original: PresentFn = std::mem::transmute(PRESENT.original());
    // Our presenter's own swap chain shares DXGI's `Present` with the
    // game's: its frames are none of the bridge's business.
    if crate::presenter::on_its_thread() {
        return original(this, sync_interval, flags);
    }
    FIRST_PRESENT.call_once(|| {
        log!("first Present reached the hook (sync {sync_interval}, flags {flags:#x})");
        // (The game's code is all there by its first frame.)
        crate::pause::install();
    });
    // A TEST present only asks whether presenting would succeed. And if some
    // other hook ever routes a Present back through here while the bridge is
    // already working on this thread, it must not run twice.
    // For the diagnostics run: when the hook was entered, and when the
    // bridge's work here was done.
    let mut timed = None;
    if flags & DXGI_PRESENT_TEST.0 == 0 && !IN_PRESENT.replace(true) {
        let entered = std::time::Instant::now();
        guarded(trace::frame_boundary);
        guarded(ao::frame_ended);
        guarded(shadows::frame_ended);
        guarded(textures::frame_ended);
        guarded(scene::frame_ended);
        guarded(remake::frame_ended);
        guarded(crate::scripts::frame);
        guarded(|| bridge::on_present(this));
        IN_PRESENT.set(false);
        timed = Some((entered, std::time::Instant::now()));
    }
    // A frame our presenter took is shown by it (`crate::presenter`).
    let result = if timed.is_some() && crate::presenter::take_queued() { HRESULT(0) } else { original(this, sync_interval, flags) };
    if let Some((entered, handed)) = timed {
        guarded(crate::pace::presented);
        guarded(crate::clock::presented);
        guarded(|| diag::presented(entered, handed));
    }
    result
}

unsafe extern "system" fn resize_buffers_hook(
    this: *mut c_void,
    buffer_count: u32,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    flags: u32,
) -> HRESULT {
    let original: ResizeBuffersFn = std::mem::transmute(RESIZE_BUFFERS.original());
    // Our presenter's swap chain, resized with its window: not the game's.
    if crate::presenter::on_its_thread() {
        return original(this, buffer_count, width, height, format, flags);
    }
    // DXGI refuses to resize while anything still references the back
    // buffers, so the bridge lets go of everything sized to them first.
    guarded(|| bridge::on_resize(this));
    original(this, buffer_count, width, height, format, flags)
}
