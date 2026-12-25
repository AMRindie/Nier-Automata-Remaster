//! Ripples on the water around the camera (`shaders/ripples.wgsl`): what
//! stands or moves in the water stirs it ([`WaterSettings::stirs`]), the
//! waves spread, turn back at the shore and die out, and the water's
//! shading bends its light and what it mirrors by them (`ripple_slope` in
//! `shaders/model.wgsl`). Where the water is the water pass itself notes
//! as it shades (the grid's level), so the simulation needs nothing of the
//! world but that.
//!
//! And what the water leaves behind: the height of the water where each
//! stir is, read back ([`Ripples::found`]), so that the caller can tell who
//! has been in it and how deep; and the ground wetted by their feet after
//! (`shaders/wet_ground.wgsl`, [`WaterSettings::prints`]), drying, which
//! the lit pass reads.

use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// How many [`WaterSettings::stirs`] and [`WaterSettings::prints`] there
/// can be.
pub const STIRS: usize = 32;
pub const PRINTS: usize = 32;

/// Cells to a side of the grid, each so many metres across, around the
/// camera: 51 metres.
pub(crate) const RIPPLE_CELLS: u32 = 512;
pub(crate) const RIPPLE_CELL: f32 = 0.1;
/// How fast ripples spread (m/s) and how fast they die out (1/s); and the
/// swell, the water sloshing, which spreads faster and lasts seconds.
const RIPPLE_SPEED: f32 = 0.9;
const RIPPLE_FADES: f32 = 1.1;
const SWELL_SPEED: f32 = 1.6;
const SWELL_FADES: f32 = 0.35;
/// The wet ground's map: cells to a side, each so many metres: 32 metres.
const WET_CELLS: u32 = 256;
const WET_CELL: f32 = 0.125;

/// One thing that stirs the water (`Stir` in `shaders/ripples.wgsl`), if
/// it crosses the surface: from its lowest point up to its highest.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct WaterStir {
    /// Where (x, its lowest point, z), and how far it reaches in metres
    /// (0: none).
    pub at: [f32; 4],
    /// How hard it pushes the water down (metres a second, each second it
    /// does), its highest point, how hard it bobs standing still (the
    /// same), and whose it is (a number of the caller's, given back by
    /// [`Ripples::found`]; 0 for nobody's).
    pub push: [f32; 4],
    /// How hard it pushes the swell down (the same), and how far that
    /// reaches in metres.
    pub swell: [f32; 4],
}

impl WaterStir {
    pub const NONE: WaterStir = WaterStir { at: [0.0; 4], push: [0.0; 4], swell: [0.0; 4] };
}

/// One wet foot on the ground (`Footprint` in `shaders/wet_ground.wgsl`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct WetPrint {
    /// Where (x, y, z), and how far it reaches in metres (0: none).
    pub at: [f32; 4],
    /// x: how wet it makes the ground, 0 to 1.
    pub wet: [f32; 4],
}

impl WetPrint {
    pub const NONE: WetPrint = WetPrint { at: [0.0; 4], wet: [0.0; 4] };
}

/// What stirs the water this frame, how bright the caustics are on what is
/// seen through it (0: none), and the wet feet on the ground; whether the
/// water shows its ripples and caustics, and whether its surface rises and
/// sinks with its waves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterSettings {
    pub stirs: [WaterStir; STIRS],
    pub caustics: f32,
    pub prints: [WetPrint; PRINTS],
    pub ripples: bool,
    pub waves: bool,
}

impl Default for WaterSettings {
    fn default() -> Self {
        WaterSettings { stirs: [WaterStir::NONE; STIRS], caustics: 1.6, prints: [WetPrint::NONE; PRINTS], ripples: true, waves: true }
    }
}

/// Mirrors `Rippling` in `shaders/ripples.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct RipplingUniform {
    origin: [i32; 4],
    step: [f32; 4],
    wave: [f32; 4],
    swells: [f32; 4],
    stirs: [WaterStir; STIRS],
}

/// Mirrors `Drying` in `shaders/wet_ground.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DryingUniform {
    origin: [i32; 4],
    step: [f32; 4],
    prints: [WetPrint; PRINTS],
}

/// Mirrors `Ripples` in `shaders/model.wgsl`: where the grid is, for the
/// water's shading.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct RipplesUniform {
    origin: [f32; 4],
    look: [f32; 4],
}

/// A copy of what the probe found, on its way back: copied this frame,
/// being mapped (and whether it has come), or free.
enum Back {
    Free,
    Copied,
    Mapping(Arc<AtomicBool>),
}

const FOUND_BYTES: u64 = STIRS as u64 * 8;

pub(crate) struct Ripples {
    step: wgpu::ComputePipeline,
    probe: wgpu::ComputePipeline,
    /// Each step's numbers and what it reads and writes: the first from
    /// the state's first half into its second, the second back.
    steps: [(wgpu::Buffer, wgpu::BindGroup); 2],
    /// The state's first half, the level grid, and where the grid is.
    pub(crate) state: wgpu::Buffer,
    pub(crate) level: wgpu::Buffer,
    pub(crate) place: wgpu::Buffer,
    /// What the probe found, and copies of it coming back.
    found: wgpu::Buffer,
    backs: Vec<(wgpu::Buffer, Back)>,
    /// The latest that came back: whose, and the water's height there.
    latest: Vec<(u32, f32)>,
    /// The grid's first cell the frame before.
    from: Option<[i32; 2]>,
    /// The wet ground: what dries it and wets it, its numbers, the map, and
    /// its first cell the frame before.
    wet_step: wgpu::ComputePipeline,
    wet_uniform: wgpu::Buffer,
    wet_bind: wgpu::BindGroup,
    pub(crate) wet: wgpu::Buffer,
    wet_from: Option<[i32; 2]>,
}

impl Ripples {
    pub(crate) fn new(device: &wgpu::Device) -> Ripples {
        let cells = (RIPPLE_CELLS * RIPPLE_CELLS) as u64;
        let buffer = |label, size, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false });
        let storage = wgpu::BufferUsages::STORAGE;
        let halves = [buffer("ripples-a", cells * 16, storage), buffer("ripples-b", cells * 16, storage)];
        let level = buffer("ripples-level", cells * 4, storage);
        let found = buffer("ripples-found", FOUND_BYTES, storage | wgpu::BufferUsages::COPY_SRC);
        let place = buffer("ripples-place", std::mem::size_of::<RipplesUniform>() as u64, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None }, count: None };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ripples-bgl"),
            entries: &[
                entry(0, wgpu::BufferBindingType::Uniform),
                entry(1, wgpu::BufferBindingType::Storage { read_only: true }),
                entry(2, wgpu::BufferBindingType::Storage { read_only: false }),
                entry(3, wgpu::BufferBindingType::Storage { read_only: false }),
                entry(4, wgpu::BufferBindingType::Storage { read_only: false }),
            ],
        });
        let steps = [0, 1].map(|from| {
            let uniform = buffer("ripples-step", std::mem::size_of::<RipplingUniform>() as u64, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ripples-bg"),
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: halves[from].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: halves[1 - from].as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: level.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: found.as_entire_binding() },
                ],
            });
            (uniform, bind)
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("ripples"), source: wgpu::ShaderSource::Wgsl(include_str!("shaders/ripples.wgsl").into()) });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("ripples"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = |entry| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label: Some(entry), layout: Some(&pipeline_layout), module: &shader, entry_point: Some(entry), compilation_options: Default::default(), cache: None })
        };
        let (step, probe) = (pipeline("ripple_step"), pipeline("ripple_probe"));
        let backs = (0..3).map(|_| (buffer("ripples-found-back", FOUND_BYTES, wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ), Back::Free)).collect();

        // The wet ground: two entries of where it is, then its cells.
        let wet = buffer("wet-ground", (2 + (WET_CELLS * WET_CELLS) as u64) * 8, storage | wgpu::BufferUsages::COPY_DST);
        let wet_uniform = buffer("wet-ground-step", std::mem::size_of::<DryingUniform>() as u64, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
        let wet_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("wet-ground-bgl"),
            entries: &[entry(0, wgpu::BufferBindingType::Uniform), entry(1, wgpu::BufferBindingType::Storage { read_only: false })],
        });
        let wet_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("wet-ground-bg"),
            layout: &wet_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wet_uniform.as_entire_binding() }, wgpu::BindGroupEntry { binding: 1, resource: wet.as_entire_binding() }],
        });
        let wet_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("wet-ground"), source: wgpu::ShaderSource::Wgsl(include_str!("shaders/wet_ground.wgsl").into()) });
        let wet_step = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("wet-ground"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("wet-ground"), bind_group_layouts: &[Some(&wet_layout)], immediate_size: 0 })),
            module: &wet_shader,
            entry_point: Some("wet_step"),
            compilation_options: Default::default(),
            cache: None,
        });
        let [state, _] = halves;
        Ripples { step, probe, steps, state, level, place, found, backs, latest: Vec::new(), from: None, wet_step, wet_uniform, wet_bind, wet, wet_from: None }
    }

    /// Whose stirs were in water lately, and the water's height where each
    /// was: the latest the GPU has given back (a few frames old). A height
    /// far below anything is no water seen there.
    pub(crate) fn found(&self) -> &[(u32, f32)] {
        &self.latest
    }

    /// Brings the ripples and the wet ground up to this frame, `dt` seconds
    /// on, `time` the frame's time: recorded into `encoder`, before the
    /// water is shaded.
    pub(crate) fn update(&mut self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, settings: &WaterSettings, eye: Vec3, dt: f32, time: f32) {
        // What came back since: the copies made earlier are submitted by
        // now, so they can be mapped (the caller polls the device).
        for (buffer, back) in &mut self.backs {
            match back {
                Back::Mapping(come) if come.load(Ordering::Acquire) => {
                    let data = buffer.slice(..).get_mapped_range();
                    let found: &[[f32; 2]] = bytemuck::cast_slice(&data);
                    self.latest = found.iter().filter(|f| f[1] > 0.5).map(|f| (f[1] as u32, f[0])).collect();
                    drop(data);
                    buffer.unmap();
                    *back = Back::Free;
                }
                Back::Copied => {
                    let come = Arc::new(AtomicBool::new(false));
                    let told = come.clone();
                    buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| told.store(result.is_ok(), Ordering::Release));
                    *back = Back::Mapping(come);
                }
                _ => {}
            }
        }

        let half = (RIPPLE_CELLS / 2) as i32;
        let origin = [(eye.x / RIPPLE_CELL).floor() as i32 - half, (eye.z / RIPPLE_CELL).floor() as i32 - half];
        // Nothing kept the first time: a first cell a whole grid away is one
        // no cell of this frame's grid was in.
        let from = self.from.unwrap_or([origin[0] + RIPPLE_CELLS as i32, origin[1]]);
        let mut uniform = RipplingUniform {
            origin: [origin[0], origin[1], from[0], from[1]],
            step: [dt.clamp(0.0, 0.05) * 0.5, 0.0, RIPPLE_CELL, RIPPLE_CELLS as f32],
            wave: [RIPPLE_SPEED, RIPPLE_FADES, time, SWELL_SPEED],
            swells: [SWELL_FADES, 0.0, 0.0, 0.0],
            stirs: [WaterStir::NONE; STIRS],
        };
        for (slot, stir) in uniform.stirs.iter_mut().zip(settings.stirs.iter().filter(|stir| stir.at[3] > 0.0)) {
            *slot = *stir;
            uniform.step[1] += 1.0;
        }
        queue.write_buffer(&self.steps[0].0, 0, bytemuck::bytes_of(&uniform));
        uniform.origin = [origin[0], origin[1], origin[0], origin[1]];
        queue.write_buffer(&self.steps[1].0, 0, bytemuck::bytes_of(&uniform));
        queue.write_buffer(&self.place, 0, bytemuck::bytes_of(&RipplesUniform { origin: [origin[0] as f32, origin[1] as f32, RIPPLE_CELL, RIPPLE_CELLS as f32], look: [if settings.ripples { settings.caustics.max(0.0) } else { 0.0 }, settings.ripples as u32 as f32, settings.waves as u32 as f32, 0.0] }));
        // (A pass to a step: the second reads what the first wrote.)
        for (_, bind) in &self.steps {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("ripples"), timestamp_writes: None });
            pass.set_pipeline(&self.step);
            pass.set_bind_group(0, bind, &[]);
            pass.dispatch_workgroups(RIPPLE_CELLS.div_ceil(8), RIPPLE_CELLS.div_ceil(8), 1);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("ripples-probe"), timestamp_writes: None });
            pass.set_pipeline(&self.probe);
            pass.set_bind_group(0, &self.steps[1].1, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        if let Some((buffer, back)) = self.backs.iter_mut().find(|(_, back)| matches!(back, Back::Free)) {
            encoder.copy_buffer_to_buffer(&self.found, 0, buffer, 0, FOUND_BYTES);
            *back = Back::Copied;
        }
        self.from = Some(origin);

        // The wet ground.
        let half = (WET_CELLS / 2) as i32;
        let origin = [(eye.x / WET_CELL).floor() as i32 - half, (eye.z / WET_CELL).floor() as i32 - half];
        let from = self.wet_from.unwrap_or([origin[0] + WET_CELLS as i32, origin[1]]);
        let mut drying = DryingUniform { origin: [origin[0], origin[1], from[0], from[1]], step: [dt.clamp(0.0, 0.25), 0.0, WET_CELL, WET_CELLS as f32], prints: [WetPrint::NONE; PRINTS] };
        for (slot, print) in drying.prints.iter_mut().zip(settings.prints.iter().filter(|print| print.at[3] > 0.0)) {
            *slot = *print;
            drying.step[1] += 1.0;
        }
        queue.write_buffer(&self.wet_uniform, 0, bytemuck::bytes_of(&drying));
        queue.write_buffer(&self.wet, 0, bytemuck::cast_slice(&[origin[0] as f32, origin[1] as f32, WET_CELL, WET_CELLS as f32]));
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("wet-ground"), timestamp_writes: None });
        pass.set_pipeline(&self.wet_step);
        pass.set_bind_group(0, &self.wet_bind, &[]);
        pass.dispatch_workgroups(WET_CELLS.div_ceil(8), WET_CELLS.div_ceil(8), 1);
        self.wet_from = Some(origin);
    }
}
