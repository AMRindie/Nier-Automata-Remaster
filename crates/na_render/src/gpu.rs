//! Device creation. Every texture the game ships is BC-compressed, so
//! `TEXTURE_COMPRESSION_BC` is the one hard requirement. Ray queries are
//! asked for where the adapter has them ([`crate::rt`]): geometry has to be
//! uploaded with them in mind from the start.

use anyhow::Context;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

/// Uploads from other threads (the in-game bridge's model loaders) and the
/// thread that records the frame, kept out of each other's way. Four
/// loaders uploading a newly come-to place while the frame was recorded
/// made its recording take 30 ms and more, and its submit 15, every time the
/// player walked somewhere new (2026-10-26): they all go through the same
/// device and queue. Now an upload goes a piece at a time (a buffer, a mip
/// level), and none begins while a frame is being recorded; the frame waits
/// for the piece under way at most.
static UPLOADS: Mutex<()> = Mutex::new(());
static RECORDING: AtomicBool = AtomicBool::new(false);

/// Where the thread that records the frame is, for a watchdog that says so
/// when a frame doesn't come (the in-game bridge's).
static AT: Mutex<&'static str> = Mutex::new("");

/// Says where the frame's thread has got to. On a thread that times its
/// pieces ([`time_this_thread`]), the time since the last place it said is
/// added to that place's ([`spent`]).
pub fn at(place: &'static str) {
    *AT.lock().unwrap_or_else(|e| e.into_inner()) = place;
    if TIMING.get() {
        let now = std::time::Instant::now();
        if let Some((since, what)) = TIMED.replace(Some((now, place))) {
            add_spent(what, now - since);
        }
    }
}

/// Ends the piece under way (the frame is done), on a thread that times.
pub fn done() {
    if TIMING.get() {
        if let Some((since, what)) = TIMED.take() {
            add_spent(what, since.elapsed());
        }
    }
}

thread_local! {
    static TIMING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TIMED: std::cell::Cell<Option<(std::time::Instant, &'static str)>> = const { std::cell::Cell::new(None) };
}

/// By place: the time spent from it to the next, and how many times.
static SPENT: Mutex<Vec<(&'static str, std::time::Duration, u32)>> = Mutex::new(Vec::new());

fn add_spent(what: &'static str, took: std::time::Duration) {
    let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
    match spent.iter_mut().find(|(place, ..)| *place == what) {
        Some(entry) => {
            entry.1 += took;
            entry.2 += 1;
        }
        None => spent.push((what, took, 1)),
    }
}

/// Has [`at`] time the pieces of this thread's work: the thread that
/// records the frames.
pub fn time_this_thread() {
    TIMING.set(true);
}

/// The time spent from each place to the next since this was last asked,
/// and how many times, in the order first met.
pub fn spent() -> Vec<(&'static str, std::time::Duration, u32)> {
    std::mem::take(&mut *SPENT.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Where the frame's thread last said it was.
pub fn last_at() -> &'static str {
    AT.try_lock().map(|at| *at).unwrap_or("(busy)")
}

/// Held while a frame is recorded and submitted: see [`UPLOADS`].
pub struct Recording(#[allow(dead_code)] MutexGuard<'static, ()>);

impl Drop for Recording {
    fn drop(&mut self) {
        RECORDING.store(false, Ordering::Relaxed);
    }
}

/// Keeps uploads from other threads back until the result is dropped.
pub fn recording() -> Recording {
    RECORDING.store(true, Ordering::Relaxed);
    Recording(UPLOADS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// One piece of an upload, held: see [`upload_piece`]. Timed, for
/// [`longest_piece`].
pub struct Piece {
    _held: MutexGuard<'static, ()>,
    began: std::time::Instant,
    what: &'static str,
}

impl Drop for Piece {
    fn drop(&mut self) {
        let took = self.began.elapsed();
        let mut longest = LONGEST.lock().unwrap_or_else(|e| e.into_inner());
        if took > longest.0 {
            *longest = (took, self.what);
        }
    }
}

/// The longest piece of an upload held since [`longest_piece`] was last
/// asked, and what it was.
static LONGEST: Mutex<(std::time::Duration, &'static str)> = Mutex::new((std::time::Duration::ZERO, ""));

/// The longest piece of an upload since this was last asked, and what it
/// was (the frame waits for one under way: 116 ms at worst on a walk,
/// 2026-11-03).
pub fn longest_piece() -> (std::time::Duration, &'static str) {
    std::mem::take(&mut *LONGEST.lock().unwrap_or_else(|e| e.into_inner()))
}

/// One piece of an upload (`what` it is): waits while a frame is being
/// recorded, and keeps the next from beginning until the piece is done.
/// (On a thread that never records, as in the viewer, it never waits.)
pub fn upload_piece(what: &'static str) -> Piece {
    while RECORDING.load(Ordering::Relaxed) {
        std::thread::sleep(std::time::Duration::from_micros(500));
    }
    let held = UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
    Piece { _held: held, began: std::time::Instant::now(), what }
}

/// [`wgpu::util::DeviceExt::create_buffer_init`], a piece of an upload at a
/// time: the buffer made in one, its contents written in bands of
/// [`BAND_BYTES`], each a piece of its own. (Made mapped, a world tile's
/// vertex buffer needed a staging buffer as large beside it, and making the
/// two took up to 108 ms, which the frame waited for, 2026-11-03.)
pub fn buffer_init(device: &wgpu::Device, queue: &wgpu::Queue, descriptor: &wgpu::util::BufferInitDescriptor) -> wgpu::Buffer {
    let size = (descriptor.contents.len() as u64).div_ceil(wgpu::COPY_BUFFER_ALIGNMENT).max(1) * wgpu::COPY_BUFFER_ALIGNMENT;
    let buffer = {
        let _piece = upload_piece("making a buffer");
        device.create_buffer(&wgpu::BufferDescriptor { label: descriptor.label, size, usage: descriptor.usage | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
    };
    // (A last band that isn't a whole number of words is padded.)
    let whole = descriptor.contents.len() / 4 * 4;
    for start in (0..whole).step_by(BAND_BYTES) {
        let end = (start + BAND_BYTES).min(whole);
        let _piece = upload_piece("a buffer's band");
        queue.write_buffer(&buffer, start as u64, &descriptor.contents[start..end]);
    }
    if whole < descriptor.contents.len() {
        let mut last = [0u8; 4];
        last[..descriptor.contents.len() - whole].copy_from_slice(&descriptor.contents[whole..]);
        let _piece = upload_piece("a buffer's band");
        queue.write_buffer(&buffer, whole as u64, &last);
    }
    buffer
}

/// How much of a buffer one piece of an upload writes.
const BAND_BYTES: usize = 4 << 20;

pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

pub fn instance() -> wgpu::Instance {
    wgpu::Instance::new(wgpu::InstanceDescriptor {
        // `WGPU_BACKEND=dx12` (or vulkan) chooses; the in-game bridge is
        // always D3D12, so that is the one to check things against.
        backends: wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY),
        flags: wgpu::InstanceFlags::default(),
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        backend_options: wgpu::BackendOptions::default(),
        display: None,
    })
}

/// What a device asking for `features` has to say about wgpu's experimental
/// ones: ray queries are one of them.
pub fn experimental(features: wgpu::Features) -> wgpu::ExperimentalFeatures {
    if features.intersects(wgpu::Features::all_experimental_mask()) {
        // SAFETY: the token's contract is an acknowledgement that these
        // APIs may have bugs. Ray queries are used only by `crate::rt`.
        unsafe { wgpu::ExperimentalFeatures::enabled() }
    } else {
        wgpu::ExperimentalFeatures::disabled()
    }
}

/// What the renderer needs of every device beside what it is given: the
/// lit pass is told each draw's place in the game's light maps as
/// immediates (`LightRect` in model.rs).
pub const IMMEDIATES: wgpu::Features = wgpu::Features::IMMEDIATES;

/// What of ray tracing to ask `adapter` for: ray queries where it has them.
pub fn rays_wanted(adapter: &wgpu::Adapter) -> wgpu::Features {
    let rays = adapter.features() & crate::rt::FEATURE;
    // And arrays of textures, for what the rays meet to show its maps.
    if rays.is_empty() { rays } else { rays | (adapter.features() & crate::rt::TEXTURE_ARRAYS) }
}

/// The limits to open a device with: wgpu's defaults, and, for one that asks
/// for ray queries, as much of acceleration structures as the adapter has
/// (the defaults allow none).
pub fn limits(adapter: &wgpu::Adapter, features: wgpu::Features) -> wgpu::Limits {
    let mut limits = wgpu::Limits::default();
    if features.contains(IMMEDIATES) {
        limits.max_immediate_size = adapter.limits().max_immediate_size;
    }
    // The cube maps of a place are one array of their sides: as many layers
    // as the adapter has, up to what the most of them take.
    limits.max_texture_array_layers = adapter.limits().max_texture_array_layers.clamp(limits.max_texture_array_layers, 6 * crate::renderer::MAX_CUBES as u32);
    // The passes that write motion read a placement as it was in the frame
    // before too (eighteen vertex inputs), and hand where a point was to the
    // fragment stage beside all else (fifteen values and the facing flag).
    // D3D12 has thirty-two of each.
    limits.max_vertex_attributes = adapter.limits().max_vertex_attributes.clamp(limits.max_vertex_attributes, 24);
    limits.max_inter_stage_shader_variables = adapter.limits().max_inter_stage_shader_variables.clamp(limits.max_inter_stage_shader_variables, 28);
    // The lit pass reads more textures than the sixteen of the defaults.
    limits.max_sampled_textures_per_shader_stage = adapter.limits().max_sampled_textures_per_shader_stage.clamp(limits.max_sampled_textures_per_shader_stage, 32);
    // And the albedo maps rays see are one array of them (rt.rs).
    if features.contains(crate::rt::TEXTURE_ARRAYS) {
        let most = crate::rt::HIT_MAPS + 64;
        limits.max_binding_array_elements_per_shader_stage = adapter.limits().max_binding_array_elements_per_shader_stage.min(most.max(limits.max_binding_array_elements_per_shader_stage));
        limits.max_sampled_textures_per_shader_stage = adapter.limits().max_sampled_textures_per_shader_stage.min(most).max(limits.max_sampled_textures_per_shader_stage);
    }
    // The water with reflections by rays reads nine storage buffers: the
    // ray world's, the wet ground and the ripples' (ripples.rs). D3D12 and
    // Vulkan on any card of these years have far more.
    limits.max_storage_buffers_per_shader_stage = adapter.limits().max_storage_buffers_per_shader_stage.clamp(limits.max_storage_buffers_per_shader_stage, 16);
    // The lit pass with DLSS Ray Reconstruction's guides writes six
    // targets, 38 bytes a pixel as wgpu counts them (32 by default; D3D12
    // has no limit to speak of).
    limits.max_color_attachment_bytes_per_sample = adapter.limits().max_color_attachment_bytes_per_sample.clamp(limits.max_color_attachment_bytes_per_sample, 64);
    if features.contains(crate::rt::FEATURE) { limits.using_acceleration_structure_values(adapter.limits()) } else { limits }
}

impl Gpu {
    /// Picks the high-performance adapter (one that can present to `surface`,
    /// when given) and opens a device on it.
    pub fn new(instance: wgpu::Instance, surface: Option<&wgpu::Surface<'_>>) -> anyhow::Result<Gpu> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: surface,
            force_fallback_adapter: false,
        }))
        .context("no compatible GPU adapter")?;
        let info = adapter.get_info();
        log::info!("adapter: {} ({:?})", info.name, info.backend);

        let required = wgpu::Features::TEXTURE_COMPRESSION_BC | IMMEDIATES;
        anyhow::ensure!(
            adapter.features().contains(required),
            "{} lacks BC texture compression (every game texture uses it) or immediates",
            info.name
        );
        let ray_queries = rays_wanted(&adapter);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("na-device"),
            required_features: required | ray_queries,
            required_limits: limits(&adapter, required | ray_queries),
            experimental_features: experimental(ray_queries),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .context("requesting GPU device")?;
        Ok(Gpu { instance, adapter, device, queue })
    }
}
