//! Light probes for bounced light (dynamic diffuse global illumination,
//! after Majercik et al. 2019): the light that surfaces throw onto one
//! another, any number of bounces, with what stands between them taken
//! into account.
//!
//! Four grids of [`COUNTS`] probes about the viewer ([`CASCADES`]: 2.5 m
//! apart near, then 8, 24 and 64 m further out), each scrolling with the
//! viewer by whole cells. Each frame every probe of the nearest grid, and of
//! one of the three others in turn, sends
//! rays into the ray world ([`crate::rt::World`]): what a ray meets is lit
//! by the sun (a second ray asks whether it reaches it), by the lamps, and
//! by the probes' own light where it is, and throws back
//! its colour's share of that (its material's average colour: the world
//! keeps one a geometry). Each probe folds its rays into a small
//! octahedral map of the light from every way, and one of how far its rays
//! got each way, keeping most of what it had (so a frame's few rays add up
//! over many frames). The lit pass reads the eight probes about each pixel
//! (`ddgi_lit.wgsl`) and adds their light.
//!
//! What the probes carry is all the light but the sun's straight on: the
//! sky's (a ray that meets nothing brings the place's cube maps' light from
//! its way, or our sky's), the lamps' and every bounce. With them on, they
//! are the light in the shade, in place of the frame's ambient light, which
//! they fade back to at the grid's edge: past the farthest grid, a few
//! hundred metres off, so that no edge of theirs is met walking about. Each
//! grid fades by how far a place is from the eye, not from the grid's
//! corner, which jumps a cell at a time: a band of the light going over from
//! one grid to the next jumped with it (2026-11-03).
//!
//! A probe that finds itself in a wall or under the ground (a quarter of its
//! rays meet insides) moves out of it, or off a surface it is too near,
//! within its cell, over its first frames in a place (RTXGI's relocation):
//! such a probe was dark and darkened what was about it, or, given up,
//! left the light to probes on the far side of the wall.
//!
//! Needs a device that traces rays.

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Quat, Vec3};

/// Probes each way in each grid: x, y (up), z.
/// (Twelve high: with eight, the nearest grid reached only a cell or so
/// above and below the eye before it gave way to the next.)
pub const COUNTS: [u32; 3] = [16, 12, 16];
const PROBES: u32 = COUNTS[0] * COUNTS[1] * COUNTS[2];
/// The grids, near first: how far apart their probes are (m), and how many
/// cells from the eye each begins to fade out, sideways and up or down. It
/// is gone a cell and a half inside its last probes ([`fade_ends`]): the
/// nearest is whole within 9 m of the eye sideways and 4 m up and down, and
/// gone at 16 and 11 m; the farthest, whole within 220 m, is gone at 420 m,
/// where the frame's own ambient light takes over.
const CASCADES: [(f32, [f32; 2]); 4] = [(2.5, [3.5, 1.5]), (8.0, [3.5, 1.5]), (24.0, [3.5, 1.5]), (64.0, [3.5, 1.5])];

/// For each quality (low, medium, high), how many rays a probe of the
/// nearest grid sends a frame, and one of the others. (High with four
/// grids of 2048 probes, all updated every frame, and four rays a pixel
/// cost 19 ms at 1440p, 2026-11-02: the coarser grids are now updated one a
/// frame, in turn.)
const QUALITY: [(u32, u32); 3] = [(64, 32), (128, 48), (160, 64)];
/// How many frames go by between two updates of one of the coarser grids.
const FAR_TURNS: u32 = CASCADES.len() as u32 - 1;
/// Every probe of both.
const ALL_PROBES: u32 = PROBES * CASCADES.len() as u32;
/// The most rays a probe sends in a frame (`MAX_RAYS` in ddgi_update.wgsl).
pub const MAX_RAYS: u32 = 192;
const IRR: u32 = 6;
const DIST: u32 = 14;
/// How much of what a probe knew it keeps each update: the nearest grid's,
/// updated every frame, and the others', every third (about as quick to
/// follow a change of light).
const HYSTERESIS: f32 = 0.97;
const FAR_HYSTERESIS: f32 = 0.94;

const ATLAS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// How many cells from the eye a grid is gone, sideways and up or down
/// (`ddgi_irradiance` in ddgi_common.wgsl): a cell and a half inside the
/// nearest its last probes can be. (The eye is between the middle two
/// cells, so on one side the grid ends a cell short of half its width.)
#[cfg(test)]
fn fade_ends() -> [f32; 2] {
    [COUNTS[0] as f32 * 0.5 - 1.5, COUNTS[1] as f32 * 0.5 - 1.5]
}

/// The grass map: cells a side, and each cell's width in metres. A map of
/// where the grass's patches stand about the viewer, for the rays: the
/// blades aren't in the ray world, and from above they are most of what
/// grassy ground looks like.
const GRASS_SIDE: u32 = 128;
const GRASS_CELL: f32 = 1.0;
/// No grass in a cell: its height.
const NO_GRASS: f32 = -1.0e9;

/// Mirrors `DdgiGrid` in ddgi_common.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct GridUniform {
    base: [f32; 4],
    counts: [f32; 4],
    params: [f32; 4],
    extra: [f32; 4],
    eye: [f32; 4],
}

/// Mirrors `DdgiGrids` in ddgi_common.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct GridsUniform {
    all: [GridUniform; 4],
}

/// Mirrors `Trace` in ddgi_update.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct TraceUniform {
    rotation: [[f32; 4]; 4],
    sun: [f32; 4],
    sun_light: [f32; 4],
    /// The grass map's corner (xz, world), its cells' size, and how many
    /// cells a side (0: no map).
    grass: [f32; 4],
    /// x: 1 to write the report's notes; y: the frame's number; z: the first
    /// slot of the coarser grid updated this frame.
    debug: [f32; 4],
}

/// Mirrors `Screen` in ddgi_update.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ScreenUniform {
    prev_view_proj: [[f32; 4]; 4],
    prev_camera: [f32; 4],
    params: [f32; 4],
    path: [f32; 4],
}

/// The least a new frame counts for in a pixel's light, where the frames
/// before had the place too: its light is made of up to 32 frames' rays.
/// (A pixel that sends more rays a frame keeps fewer frames: as steady,
/// and quicker to follow what moves.)
const SCREEN_NEW: f32 = 1.0 / 32.0;

/// How many rays a pixel sends a frame for each quality (low, medium, high).
const SCREEN_RAYS: [u32; 3] = [1, 1, 2];
/// How far apart the filter's taps are in each of its passes, in pixels.
const FILTER_STEPS: [u32; 3] = [1, 2, 4];

/// Ray-traced global illumination's half-size targets for one size of
/// picture: what each frame keeps (two, the one written and the one read,
/// changing places each frame), and the bindings that go with them.
pub(crate) struct ScreenTargets {
    trace_binds: [wgpu::BindGroup; 2],
    /// For each frame's parity, the filter's passes.
    filter_binds: [[wgpu::BindGroup; 3]; 2],
    groups: (u32, u32),
    parity: std::cell::Cell<usize>,
    fresh: std::cell::Cell<bool>,
}

/// What the lit pass reads the probes by.
#[derive(Clone)]
pub(crate) struct DdgiView {
    pub(crate) grid: wgpu::Buffer,
    pub(crate) irradiance: wgpu::TextureView,
    pub(crate) distance: wgpu::TextureView,
    pub(crate) sampler: wgpu::Sampler,
}

impl DdgiView {
    /// Stand-ins for a device that has no probes: the lit pass reads none.
    pub(crate) fn none(device: &wgpu::Device) -> DdgiView {
        let grid = device.create_buffer(&wgpu::BufferDescriptor { label: Some("ddgi-none"), size: std::mem::size_of::<GridsUniform>() as u64, usage: wgpu::BufferUsages::UNIFORM, mapped_at_creation: false });
        let texture = || {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("ddgi-none"),
                    size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: ATLAS_FORMAT,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        DdgiView { grid, irradiance: texture(), distance: texture(), sampler: device.create_sampler(&Default::default()) }
    }
}

pub(crate) struct Ddgi {
    grid: wgpu::Buffer,
    trace: wgpu::Buffer,
    rays: wgpu::Buffer,
    /// Each slot's world cell and for how many updates its probe has been
    /// there; after all of them, how far each slot's probe has moved from
    /// its cell's corner (xyz), out of what it stood in.
    state: wgpu::Buffer,
    /// The atlases as of the last frame (read by everyone), and those the
    /// frame's blend writes (copied over the first afterwards).
    irradiance: wgpu::Texture,
    distance: wgpu::Texture,
    next_irradiance: wgpu::Texture,
    next_distance: wgpu::Texture,
    pub(crate) view: DdgiView,
    layout: wgpu::BindGroupLayout,
    screen_world_layout: wgpu::BindGroupLayout,
    trace_pipeline: wgpu::ComputePipeline,
    irradiance_pipeline: wgpu::ComputePipeline,
    distance_pipeline: wgpu::ComputePipeline,
    settle_pipeline: wgpu::ComputePipeline,
    relocate_pipeline: wgpu::ComputePipeline,
    frame: u32,
    /// Whether the probes have been brought up to date at least once.
    started: bool,
    /// Each cell's grass colour (rgb, linear) and the height its patch
    /// stands at (w; [`NO_GRASS`] for none); the cell its corner is at, and
    /// how many patches it was made of (to know when to make it again).
    grass_map: wgpu::Buffer,
    grass_corner: Option<(i32, i32)>,
    grass_patches: usize,
    /// A report of what the near grid's rays met, asked for
    /// ([`Ddgi::ask_report`]): the copy of them the frame it was asked for,
    /// read the frame after; and the rays a probe sent then.
    report: Report,
    /// For the report: each near ray's colour and the sun's share on it.
    notes: wgpu::Buffer,
    /// Ray-traced global illumination ([`Ddgi::screen`]): its passes, the
    /// layouts of their own bindings, its uniform; the probes' bindings as
    /// the last update made them; the view of the frame before, and how
    /// many frames it has been at.
    screen_trace: wgpu::ComputePipeline,
    screen_filter: wgpu::ComputePipeline,
    /// The same traced as paths (path.wgsl), where the device reads the
    /// albedo maps rays see.
    screen_path: Option<wgpu::ComputePipeline>,
    trace_layout: wgpu::BindGroupLayout,
    filter_layout: wgpu::BindGroupLayout,
    /// The filter's step for each of its passes.
    filter_steps: [wgpu::Buffer; 3],
    screen_uniform: wgpu::Buffer,
    last_bind: Option<wgpu::BindGroup>,
    prev: Option<(Mat4, Vec3)>,
    screen_frame: u32,
}

#[derive(Default)]
enum Report {
    #[default]
    None,
    Asked,
    Copied(wgpu::Buffer, wgpu::Buffer, u32, [f32; 3]),
    /// Being mapped: the two buffers, the rays a probe sent, the sun's
    /// light, how many of the two have arrived, and the frame it began.
    Mapping(wgpu::Buffer, wgpu::Buffer, u32, [f32; 3], std::sync::Arc<std::sync::atomic::AtomicUsize>, u32),
    Ready(String),
}

impl Ddgi {
    /// `frame_layout`: the frame's bind group's, which the update reads
    /// (its uniform, the lamps and the cube maps).
    pub(crate) fn new(device: &wgpu::Device, frame_layout: &wgpu::BindGroupLayout) -> Ddgi {
        let atlas = |label, side: u32| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: COUNTS[0] * COUNTS[2] * (side + 2), height: COUNTS[1] * CASCADES.len() as u32 * (side + 2), depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: ATLAS_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let (irradiance, distance) = (atlas("ddgi-irradiance", IRR), atlas("ddgi-distance", DIST));
        let (next_irradiance, next_distance) = (atlas("ddgi-irradiance-next", IRR), atlas("ddgi-distance-next", DIST));
        let buffer = |label, size: u64, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false });
        use wgpu::BufferUsages as B;
        let grid = buffer("ddgi-grid", std::mem::size_of::<GridsUniform>() as u64, B::UNIFORM | B::COPY_DST);
        let trace = buffer("ddgi-trace", std::mem::size_of::<TraceUniform>() as u64, B::UNIFORM | B::COPY_DST);
        let rays = buffer("ddgi-rays", ALL_PROBES as u64 * MAX_RAYS as u64 * 16, B::STORAGE | B::COPY_SRC);
        // (Each slot's world cell and age, then where its probe has moved
        // to: one buffer, a stage having few.)
        let state = buffer("ddgi-state", ALL_PROBES as u64 * 32, B::STORAGE | B::COPY_DST);
        let grass_map = buffer("ddgi-grass", (GRASS_SIDE * GRASS_SIDE) as u64 * 16, B::STORAGE | B::COPY_DST);
        let notes = buffer("ddgi-notes", PROBES as u64 * MAX_RAYS as u64 * 16, B::STORAGE | B::COPY_SRC);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("ddgi"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        use wgpu::{BindingType as T, ShaderStages as S};
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: S::COMPUTE, ty, count: None };
        let uniform = T::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None };
        let storage = |read_only| T::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None };
        let sampled = T::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false };
        let written = T::StorageTexture { access: wgpu::StorageTextureAccess::WriteOnly, format: ATLAS_FORMAT, view_dimension: wgpu::TextureViewDimension::D2 };
        let shared = [
            entry(0, uniform),
            entry(1, uniform),
            entry(2, T::AccelerationStructure { vertex_return: false }),
            entry(3, T::AccelerationStructure { vertex_return: false }),
            entry(4, storage(true)),
            entry(5, storage(true)),
            entry(6, storage(false)),
            entry(7, sampled),
            entry(8, sampled),
            entry(9, T::Sampler(wgpu::SamplerBindingType::Filtering)),
            entry(12, storage(false)),
            entry(13, storage(true)),
            entry(14, storage(true)),
            entry(15, storage(false)),
            // What each still geometry is beside its colour (what glows).
            entry(16, storage(true)),
        ];
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ddgi-bgl"),
            entries: &[shared.as_slice(), &[entry(10, written), entry(11, written)]].concat(),
        });
        // The same without the atlases the update writes, for the passes of
        // ray-traced global illumination: a stage may have only four
        // storage textures, and those passes have three of their own.
        let screen_world_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("rtgi-world-bgl"), entries: &shared });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ddgi-update"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    "enable wgpu_ray_query;\n",
                    include_str!("shaders/frame.wgsl"),
                    include_str!("shaders/atmosphere.wgsl"),
                    include_str!("shaders/ddgi_update.wgsl"),
                    include_str!("shaders/screen_gi.wgsl"),
                    include_str!("shaders/ray_cut.wgsl"),
                    include_str!("shaders/ddgi_common.wgsl")
                )
                .into(),
            ),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("ddgi-layout"), bind_group_layouts: &[Some(frame_layout), Some(&layout)], immediate_size: 0 });
        let depth = T::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false };
        let loaded = T::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false };
        let screen_layout = |label, entries: &[wgpu::BindGroupLayoutEntry]| device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries });
        let trace_layout = screen_layout("rtgi-trace-bgl", &[entry(0, uniform), entry(1, depth), entry(2, loaded), entry(3, written), entry(6, loaded), entry(7, written), entry(8, written)]);
        let filter_layout = screen_layout("rtgi-filter-bgl", &[entry(4, written), entry(5, loaded), entry(9, loaded), entry(10, loaded), entry(11, uniform)]);
        let screen_pipeline = |entry, own: &wgpu::BindGroupLayout| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(entry), bind_group_layouts: &[Some(frame_layout), Some(&screen_world_layout), Some(own)], immediate_size: 0 });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&layout),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let screen_trace = screen_pipeline("screen_trace", &trace_layout);
        let screen_filter = screen_pipeline("screen_filter", &filter_layout);
        // Paths: the ray world as reflections see it (rt.rs's `hit_layout`,
        // group 3), and the probes as the lit pass reads them (the frame's).
        let screen_path = crate::rt::textured(device).then(|| {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("path"),
                source: wgpu::ShaderSource::Wgsl(
                    concat!(
                        include_str!("shaders/rt_reflect.wgsl"),
                        include_str!("shaders/ray_cut.wgsl"),
                        include_str!("shaders/frame.wgsl"),
                        include_str!("shaders/atmosphere.wgsl"),
                        include_str!("shaders/ddgi_common.wgsl"),
                        include_str!("shaders/ddgi_lit.wgsl"),
                        include_str!("shaders/guides.wgsl"),
                        include_str!("shaders/screen_gi.wgsl"),
                        include_str!("shaders/path.wgsl")
                    )
                    .into(),
                ),
            });
            let hit_layout = crate::rt::hit_layout(device);
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("path-layout"),
                bind_group_layouts: &[Some(frame_layout), None, Some(&trace_layout), Some(&hit_layout)],
                immediate_size: 0,
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("screen_path"),
                layout: Some(&layout),
                module: &shader,
                entry_point: Some("screen_path"),
                compilation_options: Default::default(),
                cache: None,
            })
        });
        let filter_steps = FILTER_STEPS.map(|gap| {
            use wgpu::util::DeviceExt;
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("rtgi-step"), contents: bytemuck::cast_slice(&[gap as f32, 0.0, 0.0, 0.0]), usage: B::UNIFORM })
        });
        let screen_uniform = buffer("rtgi-screen", std::mem::size_of::<ScreenUniform>() as u64, B::UNIFORM | B::COPY_DST);
        let pipeline = |entry| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipeline_layout),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        Ddgi {
            trace_pipeline: pipeline("trace"),
            irradiance_pipeline: pipeline("blend_irradiance"),
            distance_pipeline: pipeline("blend_distance"),
            settle_pipeline: pipeline("settle"),
            relocate_pipeline: pipeline("relocate"),
            view: DdgiView { grid: grid.clone(), irradiance: irradiance.create_view(&Default::default()), distance: distance.create_view(&Default::default()), sampler },
            grid,
            trace,
            rays,
            state,
            irradiance,
            distance,
            next_irradiance,
            next_distance,
            layout,
            screen_world_layout,
            frame: 0,
            started: false,
            grass_map,
            grass_corner: None,
            grass_patches: 0,
            report: Report::None,
            notes,
            screen_trace,
            screen_filter,
            screen_path,
            trace_layout,
            filter_layout,
            filter_steps,
            screen_uniform,
            last_bind: None,
            prev: None,
            screen_frame: 0,
        }
    }

    /// The grids' uniform for this frame: about `eye`, at `quality` (0 low
    /// to 2 high: how many rays a probe sends), lit surfaces throwing back
    /// `strength` times what their colour says; `on`: whether the lit pass
    /// is to read the probes.
    fn grid_uniform(&self, eye: Vec3, quality: u8, strength: f32, on: bool) -> GridsUniform {
        let (near_rays, far_rays) = QUALITY[(quality as usize).min(2)];
        let grid = |cascade: usize| {
            let (spacing, fade) = CASCADES[cascade];
            let cell = (eye / spacing).floor();
            let base = cell - Vec3::new(COUNTS[0] as f32, COUNTS[1] as f32, COUNTS[2] as f32) * 0.5;
            let (rays, kept) = if cascade == 0 { (near_rays, HYSTERESIS) } else { (far_rays, FAR_HYSTERESIS) };
            GridUniform {
                base: [base.x, base.y, base.z, spacing],
                counts: [COUNTS[0] as f32, COUNTS[1] as f32, COUNTS[2] as f32, rays.clamp(16, MAX_RAYS) as f32],
                params: [kept, strength, (on && self.started) as u32 as f32, spacing * 24.0],
                extra: [(PROBES * cascade as u32) as f32, fade[0], fade[1], if cascade == 0 { CASCADES.len() as f32 } else { 0.0 }],
                eye: [eye.x, eye.y, eye.z, 0.0],
            }
        };
        GridsUniform { all: [grid(0), grid(1), grid(2), grid(3)] }
    }

    /// The first slot of the coarser grid updated in frame `frame`.
    fn far_first(frame: u32) -> u32 {
        PROBES * (1 + frame % FAR_TURNS)
    }

    /// The half-size targets for a picture of `size` (`full`: its own
    /// size), reading its `depth` and writing its light into `light` (as
    /// large, rgba16float with storage; the bounced-light target, which the
    /// lit pass reads).
    pub(crate) fn screen_targets(&self, device: &wgpu::Device, size: (u32, u32), depth: &wgpu::TextureView, light: &wgpu::TextureView, full: bool) -> ScreenTargets {
        let half = if full { (size.0.max(1), size.1.max(1)) } else { (size.0.div_ceil(2).max(1), size.1.div_ceil(2).max(1)) };
        let kept = || {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("rtgi-kept"),
                    size: wgpu::Extent3d { width: half.0, height: half.1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: ATLAS_FORMAT,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let half_texture = kept;
        let (kept, moments) = ([half_texture(), half_texture()], [half_texture(), half_texture()]);
        let (planes, between) = (half_texture(), [half_texture(), half_texture()]);
        let bind = |layout: &wgpu::BindGroupLayout, entries: &[wgpu::BindGroupEntry]| device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("rtgi-bg"), layout, entries });
        let view = |binding, view| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(view) };
        let uniform = || wgpu::BindGroupEntry { binding: 0, resource: self.screen_uniform.as_entire_binding() };
        // Frame `p` reads what frame `p - 1` kept and keeps into the other.
        let trace_binds = [0, 1].map(|p: usize| {
            bind(&self.trace_layout, &[uniform(), view(1, depth), view(2, &kept[1 - p]), view(3, &kept[p]), view(6, &moments[1 - p]), view(7, &moments[p]), view(8, &planes)])
        });
        // Then the filter: what was kept, through the two in between, into
        // the light the lit pass reads.
        let filter_binds = [0, 1].map(|p: usize| {
            let chain = [(&kept[p], &between[0]), (&between[0], &between[1]), (&between[1], light)];
            [0, 1, 2].map(|pass| {
                let (from, to) = chain[pass];
                bind(&self.filter_layout, &[view(4, to), view(5, from), view(9, &moments[p]), view(10, &planes), wgpu::BindGroupEntry { binding: 11, resource: self.filter_steps[pass].as_entire_binding() }])
            })
        });
        ScreenTargets { trace_binds, filter_binds, groups: (half.0.div_ceil(8), half.1.div_ceil(8)), parity: std::cell::Cell::new(0), fresh: std::cell::Cell::new(true) }
    }

    /// Ray-traced global illumination for this frame, into the targets'
    /// light: after [`Ddgi::update`] (whose bindings it uses: the ray world,
    /// the probes for light bounced more than once) and the depth pre-pass.
    /// `view_proj`, `eye`: this frame's view.
    /// `path`: traced as paths instead (path.wgsl), of so many bounces,
    /// in the ray world as `hits` (rt.rs's `World::hit_bind`) holds it,
    /// surfaces giving back so much of their colour.
    /// `quality` (0 low to 2 high): how many rays a pixel sends a frame.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn screen(&mut self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, frame: &wgpu::BindGroup, targets: &ScreenTargets, view_proj: Mat4, eye: Vec3, path: Option<(&wgpu::BindGroup, u32, f32)>, quality: u8) {
        let Some(bind) = &self.last_bind else { return };
        let path = path.zip(self.screen_path.as_ref());
        let rays = if path.is_some() { 1 } else { SCREEN_RAYS[(quality as usize).min(2)] };
        self.screen_frame = self.screen_frame.wrapping_add(1);
        let (prev_view_proj, prev_camera) = self.prev.unwrap_or((view_proj, eye));
        let fresh = targets.fresh.replace(false) || self.prev.is_none();
        let uniform = ScreenUniform {
            prev_view_proj: prev_view_proj.to_cols_array_2d(),
            prev_camera: [prev_camera.x, prev_camera.y, prev_camera.z, 0.0],
            params: [(self.screen_frame % 65536) as f32, SCREEN_NEW * rays as f32, (!fresh) as u32 as f32, CASCADES[1].0 * 24.0],
            path: path.map_or([0.0, 0.0, rays as f32, 0.0], |((_, bounces, strength), _)| [bounces as f32, strength, 1.0, 0.0]),
        };
        queue.write_buffer(&self.screen_uniform, 0, bytemuck::bytes_of(&uniform));
        let p = targets.parity.get();
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("rtgi"), timestamp_writes: None });
        pass.set_bind_group(0, frame, &[]);
        match path {
            Some(((hits, _, _), pipeline)) => {
                pass.set_pipeline(pipeline);
                pass.set_bind_group(3, hits, &[]);
            }
            None => {
                pass.set_pipeline(&self.screen_trace);
                pass.set_bind_group(1, bind, &[]);
            }
        }
        pass.set_bind_group(2, &targets.trace_binds[p], &[]);
        pass.dispatch_workgroups(targets.groups.0, targets.groups.1, 1);
        pass.set_bind_group(1, bind, &[]);
        pass.set_pipeline(&self.screen_filter);
        for bind in &targets.filter_binds[p] {
            pass.set_bind_group(2, bind, &[]);
            pass.dispatch_workgroups(targets.groups.0, targets.groups.1, 1);
        }
        drop(pass);
        targets.parity.set(1 - p);
        self.prev = Some((view_proj, eye));
    }

    /// Whether this device can trace the light in the shade as paths.
    pub(crate) fn traces_paths(&self) -> bool {
        self.screen_path.is_some()
    }

    /// Asks for a report of what the near grid's rays meet, for the log:
    /// the rays are copied at the next update and read at the one after.
    pub(crate) fn ask_report(&mut self) {
        if matches!(self.report, Report::None) {
            self.report = Report::Asked;
        }
    }

    /// The report asked for, once it is ready.
    pub(crate) fn take_report(&mut self) -> Option<String> {
        match std::mem::take(&mut self.report) {
            Report::Ready(text) => Some(text),
            other => {
                self.report = other;
                None
            }
        }
    }

    /// Sums up the copied rays, once both buffers are mapped. (It waited
    /// for the card here, for everything queued: 40 ms and more of the
    /// game's frame every ten seconds with rays on, half the hitches of a
    /// walk, 2026-10-26.)
    fn read_report(staging: &wgpu::Buffer, notes: &wgpu::Buffer, count: u32, sun_light: [f32; 3]) -> String {
        let data = staging.slice(..).get_mapped_range();
        let all: &[[f32; 4]] = bytemuck::cast_slice(&data);
        let noted = notes.slice(..).get_mapped_range();
        let noted: &[[f32; 4]] = bytemuck::cast_slice(&noted);
        let reach = CASCADES[0].0 * 24.0;
        let (mut sky, mut dark, mut lit) = ((0usize, [0f64; 3]), 0usize, (0usize, [0f64; 3], 0f64));
        let mut inside = 0usize;
        // Of what was met and lit: its colour on the whole, how much of it
        // the sun reached, and how squarely; and the same for what rays
        // going down met.
        let (mut colour, mut sunlit, mut facing, mut cosine) = ([0f64; 3], 0usize, 0usize, 0f64);
        let (mut down, mut down_sunlit, mut down_colour) = (0usize, 0usize, [0f64; 3]);
        // How far off what stood in the sun's way was, in bands.
        let bands = [0.05f32, 0.3, 1.0, 3.0, 10.0, 30.0, 100.0, f32::MAX];
        let mut blockers = [0usize; 8];
        for (probe, notes) in all.chunks_exact(MAX_RAYS as usize).zip(noted.chunks_exact(MAX_RAYS as usize)) {
            for (ray, note) in probe[..count as usize].iter().zip(&notes[..count as usize]) {
                let going_down = note[3] > 5.0;
                let note = [note[0], note[1], note[2], if going_down { note[3] - 10.0 } else { note[3] }];
                if ray[3] < reach - 1e-3 && ray[0] + ray[1] + ray[2] > 0.0 {
                    (0..3).for_each(|c| colour[c] += note[c] as f64);
                    if note[3] >= 0.0 {
                        facing += 1;
                    }
                    if note[2] >= 0.0 {
                        blockers[bands.iter().position(|&band| note[2] < band).unwrap_or(7)] += 1;
                    }
                    if note[3] > 0.0 {
                        sunlit += 1;
                        cosine += note[3] as f64;
                    }
                    if going_down {
                        down += 1;
                        (0..3).for_each(|c| down_colour[c] += note[c] as f64);
                        if note[3] > 0.0 {
                            down_sunlit += 1;
                        }
                    }
                }
                if ray[3] < 0.0 {
                    inside += 1;
                } else if ray[3] >= reach - 1e-3 {
                    sky.0 += 1;
                    (0..3).for_each(|c| sky.1[c] += ray[c] as f64);
                } else if ray[0] + ray[1] + ray[2] <= 0.0 {
                    dark += 1;
                } else {
                    lit.0 += 1;
                    (0..3).for_each(|c| lit.1[c] += ray[c] as f64);
                    lit.2 += ray[3] as f64;
                }
            }
        }
        let total = (sky.0 + dark + inside + lit.0).max(1) as f64;
        let mean = |sum: [f64; 3], n: usize| sum.map(|v| (v / n.max(1) as f64 * 1e4).round() / 1e4);
        let notes = format!(
            "; the sun's way stopped within 5 cm, 30 cm, 1, 3, 10, 30, 100 m, further: {:?}; what they met: coloured (rg) {:?} on the whole, {:.0}% facing the sun, {:.0}% sunlit (at {:.2} on the whole); of the rays going down, 60 degrees or less off straight ({} that met something lit): coloured {:?}, {:.0}% sunlit",
            blockers,
            mean(colour, lit.0),
            facing as f64 / lit.0.max(1) as f64 * 100.0,
            sunlit as f64 / lit.0.max(1) as f64 * 100.0,
            cosine / sunlit.max(1) as f64,
            down,
            mean(down_colour, down),
            down_sunlit as f64 / down.max(1) as f64 * 100.0,
        );
        format!(
            "of {} rays of the near grid: {:.0}% to the sky, bringing {:?} (radiance); {:.0}% met something unlit; {:.0}% met an inside (left out of the light); {:.0}% met something lit, {:.1} m off on the whole, bringing {:?}; the sun's light {:?}{}",
            total,
            sky.0 as f64 / total * 100.0,
            mean(sky.1, sky.0),
            dark as f64 / total * 100.0,
            inside as f64 / total * 100.0,
            lit.0 as f64 / total * 100.0,
            lit.2 / lit.0.max(1) as f64,
            mean(lit.1, lit.0),
            sun_light,
            notes,
        )
    }

    /// Brings the grass map up to date about `eye`, if it has wandered or
    /// the patches have changed: each patch's colour stamped over the cells
    /// its turf covers. `lawns` empty (or the grass off): no map.
    pub(crate) fn grass(&mut self, queue: &wgpu::Queue, eye: Vec3, lawns: &[(&crate::grass::Turf, &crate::grass::Lawn)]) {
        let patches: usize = lawns.iter().map(|(_, lawn)| lawn.len()).sum();
        if patches == 0 {
            self.grass_corner = None;
            self.grass_patches = 0;
            return;
        }
        let half = (GRASS_SIDE / 2) as i32;
        let wanted = ((eye.x / GRASS_CELL).floor() as i32 - half, (eye.z / GRASS_CELL).floor() as i32 - half);
        let wandered = self.grass_corner.is_none_or(|(x, z)| (wanted.0 - x).abs() > 8 || (wanted.1 - z).abs() > 8);
        if !wandered && patches == self.grass_patches {
            return;
        }
        let corner = if wandered { wanted } else { self.grass_corner.unwrap_or(wanted) };
        let side = GRASS_SIDE as i32;
        let mut cells = vec![[0.0f32, 0.0, 0.0, NO_GRASS]; (GRASS_SIDE * GRASS_SIDE) as usize];
        for (turf, lawn) in lawns {
            let (low, high) = turf.bounds;
            let (middle, reach) = ((low + high) * 0.5, (high - low) * 0.5);
            for patch in lawn.patches() {
                let at = patch.transform_point3(middle);
                let scale = patch.x_axis.truncate().length().max(patch.z_axis.truncate().length());
                let radius = reach.x.max(reach.z) * scale;
                let cell = |v: f32| (v / GRASS_CELL).floor() as i32;
                for z in cell(at.z - radius)..=cell(at.z + radius) {
                    for x in cell(at.x - radius)..=cell(at.x + radius) {
                        let (i, j) = (x - corner.0, z - corner.1);
                        if i < 0 || j < 0 || i >= side || j >= side {
                            continue;
                        }
                        let centre = Vec3::new((x as f32 + 0.5) * GRASS_CELL, at.y, (z as f32 + 0.5) * GRASS_CELL);
                        if (centre - at).length() > radius + GRASS_CELL * 0.5 {
                            continue;
                        }
                        let foot = patch.transform_point3(Vec3::new(middle.x, low.y, middle.z)).y;
                        cells[(j * side + i) as usize] = [turf.colour[0], turf.colour[1], turf.colour[2], foot];
                    }
                }
            }
        }
        queue.write_buffer(&self.grass_map, 0, bytemuck::cast_slice(&cells));
        self.grass_corner = Some(corner);
        self.grass_patches = patches;
    }

    /// Switches the probes off for the lit pass (they keep what they
    /// learnt, for when they come back on).
    pub(crate) fn off(&self, queue: &wgpu::Queue, eye: Vec3) {
        queue.write_buffer(&self.grid, 0, bytemuck::bytes_of(&self.grid_uniform(eye, 0, 1.0, false)));
    }

    /// Brings the probes up to date about `eye`, at `quality` (0 low to 2
    /// high), the sun towards `sun` with `sun_light` of light (none where
    /// `sun` is none).
    /// `world`: the ray world's two top levels, its colour tables and its
    /// triangles' colours;
    /// `frame`: the frame's bind group, for the sky's light and the lamps.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        world: (&wgpu::Tlas, &wgpu::Tlas, &wgpu::Buffer, &wgpu::Buffer, &wgpu::Buffer, &wgpu::Buffer),
        eye: Vec3,
        quality: u8,
        strength: f32,
        sun: Option<Vec3>,
        sun_light: Vec3,
        frame: &wgpu::BindGroup,
    ) {
        self.frame = self.frame.wrapping_add(1);
        // The previous frame's light is read for the next bounce only once
        // there is any.
        let grid = self.grid_uniform(eye, quality, strength, true);
        let rays = QUALITY[(quality as usize).min(2)].0;
        // The nearest grid's probes, then one coarser grid's.
        let probes = PROBES * 2;
        queue.write_buffer(&self.grid, 0, bytemuck::bytes_of(&grid));
        // Golden-ratio steps about a fixed tilted axis: every frame another
        // turn, never the same twice in a long while.
        let turn = Quat::from_axis_angle(Vec3::new(0.3, 0.8, 0.5).normalize(), self.frame as f32 * 2.399_963) * Quat::from_axis_angle(Vec3::X, self.frame as f32 * 0.618_034 * std::f32::consts::TAU);
        let side = if self.grass_corner.is_some() { GRASS_SIDE as f32 } else { 0.0 };
        let corner = self.grass_corner.unwrap_or_default();
        let trace = TraceUniform {
            rotation: Mat4::from_quat(turn).to_cols_array_2d(),
            sun: sun.map_or([0.0, 1.0, 0.0, 0.0], |s| [s.x, s.y, s.z, 1.0]),
            sun_light: [sun_light.x, sun_light.y, sun_light.z, crate::shadow::ray_cull() as f32],
            grass: [corner.0 as f32 * GRASS_CELL, corner.1 as f32 * GRASS_CELL, GRASS_CELL, side],
            debug: [matches!(self.report, Report::Asked) as u32 as f32, (self.frame % 65536) as f32, Self::far_first(self.frame) as f32, 0.0],
        };
        queue.write_buffer(&self.trace, 0, bytemuck::bytes_of(&trace));
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let shared = [
            wgpu::BindGroupEntry { binding: 0, resource: self.grid.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: self.trace.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: world.0.as_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: world.1.as_binding() },
            wgpu::BindGroupEntry { binding: 4, resource: world.2.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 5, resource: world.3.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 6, resource: self.rays.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(&self.view.irradiance) },
            wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&self.view.distance) },
            wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::Sampler(&self.view.sampler) },
            wgpu::BindGroupEntry { binding: 12, resource: self.state.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 13, resource: world.4.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 14, resource: self.grass_map.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 15, resource: self.notes.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 16, resource: world.5.as_entire_binding() },
        ];
        let screen_bind = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("rtgi-world-bg"), layout: &self.screen_world_layout, entries: &shared });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ddgi-bg"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.grid.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: self.trace.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: world.0.as_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: world.1.as_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: world.2.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: world.3.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: self.rays.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(&self.view.irradiance) },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&self.view.distance) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::Sampler(&self.view.sampler) },
                wgpu::BindGroupEntry { binding: 10, resource: wgpu::BindingResource::TextureView(&view(&self.next_irradiance)) },
                wgpu::BindGroupEntry { binding: 11, resource: wgpu::BindingResource::TextureView(&view(&self.next_distance)) },
                wgpu::BindGroupEntry { binding: 12, resource: self.state.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 13, resource: world.4.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 14, resource: self.grass_map.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 15, resource: self.notes.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 16, resource: world.5.as_entire_binding() },
                ],
        });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("ddgi"), timestamp_writes: None });
            pass.set_bind_group(0, frame, &[]);
            pass.set_bind_group(1, &bind, &[]);
            pass.set_pipeline(&self.trace_pipeline);
            pass.dispatch_workgroups(rays.clamp(16, MAX_RAYS).div_ceil(64), probes, 1);
            // (Before the blends: the distances' blend writes where each
            // probe now stands into its square, for the lit pass.)
            pass.set_pipeline(&self.relocate_pipeline);
            pass.dispatch_workgroups(probes.div_ceil(64), 1, 1);
            pass.set_pipeline(&self.irradiance_pipeline);
            pass.dispatch_workgroups(probes, 1, 1);
            pass.set_pipeline(&self.distance_pipeline);
            pass.dispatch_workgroups(probes, 1, 1);
            pass.set_pipeline(&self.settle_pipeline);
            pass.dispatch_workgroups(probes.div_ceil(64), 1, 1);
        }
        for (from, to) in [(&self.next_irradiance, &self.irradiance), (&self.next_distance, &self.distance)] {
            encoder.copy_texture_to_texture(from.as_image_copy(), to.as_image_copy(), from.size());
        }
        self.started = true;
        self.last_bind = Some(screen_bind);
        self.report = match std::mem::take(&mut self.report) {
            Report::Asked => {
                let size = PROBES as u64 * MAX_RAYS as u64 * 16;
                let staging = device.create_buffer(&wgpu::BufferDescriptor { label: Some("ddgi-report"), size, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
                encoder.copy_buffer_to_buffer(&self.rays, 0, &staging, 0, size);
                let notes = device.create_buffer(&wgpu::BufferDescriptor { label: Some("ddgi-report-notes"), size, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
                encoder.copy_buffer_to_buffer(&self.notes, 0, &notes, 0, size);
                Report::Copied(staging, notes, rays.clamp(16, MAX_RAYS), sun_light.to_array())
            }
            // Submitted by now: mapped without waiting, read once both have
            // come (the bridge polls the device every frame).
            Report::Copied(staging, notes, count, light) => {
                let arrived = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                for buffer in [&staging, &notes] {
                    let arrived = arrived.clone();
                    buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
                        if result.is_ok() {
                            arrived.fetch_add(1, std::sync::atomic::Ordering::Release);
                        }
                    });
                }
                Report::Mapping(staging, notes, count, light, arrived, self.frame)
            }
            Report::Mapping(staging, notes, count, light, arrived, _) if arrived.load(std::sync::atomic::Ordering::Acquire) == 2 => {
                Report::Ready(Self::read_report(&staging, &notes, count, light))
            }
            // Never came: given up.
            Report::Mapping(.., began) if self.frame.wrapping_sub(began) > 600 => Report::None,
            other => other,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grid_fits_its_dispatches() {
        assert!(ALL_PROBES <= 65535, "one row of workgroups a probe");
        assert!(MAX_RAYS % 64 == 0 && MAX_RAYS >= 64);
        // The atlases stay within a texture's usual limit.
        assert!(COUNTS[0] * COUNTS[2] * (DIST + 2) <= 8192);
        // Two grids' worth of slots are updated a frame: the nearest and
        // one other, never the nearest twice.
        assert!((0..FAR_TURNS * 2).all(|frame| Ddgi::far_first(frame) >= PROBES && Ddgi::far_first(frame) < ALL_PROBES));
        // Each grid fades out before its last probes.
        for (_, fade) in CASCADES {
            let ends = fade_ends();
            assert!(fade[0] < ends[0] && fade[1] < ends[1]);
        }
    }
}
