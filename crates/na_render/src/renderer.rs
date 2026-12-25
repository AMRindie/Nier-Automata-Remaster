//! The frame, in order:
//!
//! 1. sun shadow cascades ([`crate::shadow`]);
//! 2. one HDR scene pass on a sub-pixel-jittered grid: opaque materials,
//!    alpha-tested ones, then the sky at infinity ([`crate::sky`]);
//! 3. auto-exposure meters it ([`crate::exposure`]);
//! 4. the TAA resolve ([`crate::taa`]) accumulates it into the history and
//!    presents it: exposure, the Purkinje shift and the tone curve; or DLSS
//!    or FSR ([`crate::upscale`]) make the picture from it, drawn smaller
//!    than the output, and it is presented the same way;
//! 5. the depth buffer and the motion vectors are kept for next frame's
//!    disocclusion tests.
//!
//! Lighting is in real photometric units, pre-exposed (see [`SkyState`]).
//! Anti-aliasing is temporal only: no MSAA, and a still
//! camera converges over a few frames. The scene pass writes, beside the
//! colour, where each pixel's surface was in the frame before (motion
//! vectors: `motion_px` in frame.wgsl), from last frame's placements, bones
//! and wind, which is what keeps what moves of itself from smearing.

use crate::culling::{Frustum, CAMERA_VIEW};
use crate::exposure::{Exposure, ExposureLimits};
use crate::fog::{Fog, FogSettings, FogTargets};
use crate::grass::{Grass, GrassPass, GrassSettings, Lawn, Turf};
use crate::model::{
    DrawList, GpuModel, GpuSkin, GpuVertex, Instances, LightDraw, LightRect, MaterialUniform, Poses, INSTANCE_ATTRIBUTES, INSTANCE_BYTES, INSTANCE_MOTION_ATTRIBUTES, POSED_ATTRIBUTES,
    POSED_BYTES, SKIN_ATTRIBUTES, VERTEX_ATTRIBUTES,
};
use crate::shadow::{Occlusion, ShadowSettings, Shadows};
use crate::sky::SkyState;
use crate::taa::{self, Taa, TaaInputs, TaaViews};
use crate::upscale::{self, Smoothing, Upscalers};
use crate::texture::{self, GpuTexture};
use bytemuck::{Pod, Zeroable};
use glam::{Mat3, Mat4, Vec3};
use wgpu::util::DeviceExt;

pub const HDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Where each pixel's surface was in the frame before less where it is, in
/// pixels (`motion_px` in frame.wgsl).
pub const MOTION_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;
/// How much DLSS's picture is sharpened on the way out (RCAS: 0 to 1), its
/// own sharpening being gone from its newer models.
const DLSS_SHARPNESS: f32 = 0.4;

/// The depth as the upscalers are given it: in a colour target of its own.
const DEPTH_COPY_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DebugView {
    #[default]
    Lit,
    Albedo,
    Normal,
    /// metalness, glossiness, occlusion as RGB.
    Mask,
    /// Direct-sun visibility from the shadow cascades.
    Shadow,
    /// Layered materials' blend weights: layer 2 red, layer 3 green, plain
    /// materials dark blue.
    Layers,
    /// What the wind moves, and how far: grey for what stands still, blue
    /// through green and yellow to red at 20 cm. Listed after `Detail` in
    /// the shader's numbering.
    Sway = 7,
    /// Which of the sun's shadow maps a surface takes its shadow from: the
    /// nearest red, then yellow, green and blue; grey for none.
    Cascades = 8,
    /// The level of detail each thing is drawn at, as its instances are
    /// marked ([`crate::Instances::mark`]): green for the model in full,
    /// then yellow, orange and red; grey for what has no levels.
    Detail = 6,
    /// The light in the shade alone (the probes' with global illumination
    /// on), as it falls on a mid-grey surface.
    Gi = 9,
    /// The game's baked light map, where a material has one.
    Baked = 10,
    /// The sun's light alone on each surface (no light of the surroundings),
    /// as each material's own shading has it.
    Direct = 11,
    /// Texel density: each surface coloured by the size of its albedo map,
    /// striped where a texel covers more than two pixels.
    Texels = 12,
    /// How open each pixel's near surroundings are, by the rays sent about
    /// it (ray-traced ambient occlusion), white for open.
    Near = 13,
    /// What each surface mirrors, as light arriving (before how much of it
    /// the surface gives back): rays' where they are sent, else the sky's or
    /// the cube maps'.
    Reflect = 14,
    /// Water's own workings: red how opaque it is, green how much of the
    /// bottom shows through its depth, blue how far its waves bend what is
    /// seen through it; magenta where nothing of ours is behind it.
    Water = 15,
}

impl Renderer {
    /// Asks the light probes for a report of what their rays meet
    /// ([`Renderer::take_gi_report`] a frame or two later).
    pub fn ask_gi_report(&mut self) {
        if let Some(ddgi) = self.ddgi.as_mut() {
            ddgi.ask_report();
        }
    }

    pub fn take_gi_report(&mut self) -> Option<String> {
        self.ddgi.as_mut().and_then(|ddgi| ddgi.take_report())
    }
}

impl DebugView {
    pub fn next(self) -> DebugView {
        match self {
            DebugView::Lit => DebugView::Albedo,
            DebugView::Albedo => DebugView::Normal,
            DebugView::Normal => DebugView::Mask,
            DebugView::Mask => DebugView::Shadow,
            DebugView::Shadow => DebugView::Layers,
            DebugView::Layers => DebugView::Detail,
            DebugView::Detail => DebugView::Sway,
            DebugView::Sway => DebugView::Cascades,
            DebugView::Cascades => DebugView::Gi,
            DebugView::Gi => DebugView::Baked,
            DebugView::Baked => DebugView::Direct,
            DebugView::Direct => DebugView::Texels,
            DebugView::Texels => DebugView::Near,
            DebugView::Near => DebugView::Reflect,
            DebugView::Reflect => DebugView::Water,
            DebugView::Water => DebugView::Lit,
        }
    }
}

/// What the frame's last pass writes to its output.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Present {
    /// The finished picture: exposed, tone-mapped and encoded for a display.
    #[default]
    Display,
    /// Scene-referred light, for a pipeline that exposes and tone-maps it
    /// itself (the game's): the frame's pre-exposed values times `gain`,
    /// linear, anti-aliased but nothing else. Auto-exposure isn't run, and
    /// no sky is drawn: where there are no models there is nothing.
    ///
    /// `depths` says how the reader keeps depth, for
    /// [`Renderer::depth_output`]: `near` is ours (the projection's), `p22`
    /// and `p23` the reader's projection (its clip z is `p22 * z + p23` for
    /// a view-space z), `their_near` and `their_far` its planes.
    Scene { gain: f32, depths: Depths },
}

/// See [`Present::Scene`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Depths {
    pub near: f32,
    pub p22: f32,
    pub p23: f32,
    pub their_near: f32,
    pub their_far: f32,
}

/// The format of [`Renderer::depth_output`].
pub const DEPTH_OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// The format of [`Renderer::sun_output`].
pub const SUN_OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

#[derive(Debug, Clone, Copy)]
pub struct FrameParams {
    pub view: Mat4,
    /// Un-jittered; the renderer applies TAA's jitter itself.
    pub projection: Mat4,
    pub camera_pos: Vec3,
    /// Whether the maps' shadows are filtered (soft, widening with the
    /// distance to what casts them) or hard: one tap of each map.
    pub shadow_filter: bool,
    /// Where the shadow cascades centre: what the viewer is looking at.
    pub shadow_focus: Vec3,
    pub sky: SkyState,
    pub exposure: ExposureLimits,
    /// Seconds since the previous frame, for exposure adaptation.
    pub dt: f32,
    /// Distance fog, 1/m: its reciprocal is where 63% of a surface has faded.
    pub fog_density: f32,
    /// Seconds since whenever: what moves by itself in the shaders (a
    /// replacement plant's leaves, generated grass) moves by it.
    pub time: f32,
    /// The light of the surroundings, in place of the sky's alone, where
    /// someone has measured it for the place (the game hands its own
    /// shaders such a measure with every draw): for each of red, green and
    /// blue, how much arrives from everywhere and how much more from one
    /// side (`surroundings` in `shaders/atmosphere.wgsl`), as illuminance
    /// in the renderer's units. `None`: the sky's.
    pub surroundings: Option<[[f32; 4]; 3]>,
    /// What [`Scene::cubes`] give, in the renderer's units for one of the
    /// maps' own: their light on a surface from all round it (added to
    /// `surroundings`, and like it in place of the sky's), and what a
    /// surface mirrors (in place of the sky). Nothing: not that.
    pub cube_light: [f32; 2],
    /// The game's light maps ([`Renderer::set_light_maps`]), in the
    /// renderer's units for one of the maps' own: what a draw that has a
    /// place in them takes as its light in the shade, in place of the cube
    /// maps' or the surroundings'. 0: they aren't read.
    pub light_map: f32,
    /// A replacement plant's leaves: their colour times this (rgb), and how
    /// much of the light the inside of their crown keeps (w; towards their
    /// tips it comes back).
    pub leaves: [f32; 4],
    /// Bounced sunlight ([`crate::bounce`]): how many samples a pixel
    /// gathers (0: none) and how strong it is (1: as reckoned).
    pub bounce: (u32, f32),
    /// Light probes ([`crate::ddgi`]): how many rays each probe sends a
    /// frame (0: none), and how strongly what is lit throws its light about
    /// (1: as its colour says).
    pub gi: (u32, f32),
    /// The light probes' and the traced light's quality, 0 (low) to 2
    /// (high): how many grids of probes, how far they reach, how many rays
    /// a probe sends, and how many a pixel sends.
    pub gi_quality: u8,
    /// With `gi`: the light in the shade from rays sent from every pixel
    /// (the probes then only carry light bounced more than once, and stand
    /// in beyond the picture), not from the probes.
    pub gi_rays: bool,
    /// With `gi_rays`: those rays traced as paths of so many bounces
    /// (path.wgsl), the probes standing in only beyond the last; 0 for one
    /// bounce, the probes for the rest.
    pub gi_path: u32,
    /// How [`Scene::grass`] is grown.
    pub grass: GrassSettings,
    /// What stirs the water, and its caustics.
    pub water: crate::ripples::WaterSettings,
    /// The shade the sun's maps don't give: how much sky each place sees,
    /// and the shadows of what touches. Both need the depth pre-pass and a
    /// sun.
    pub occlusion: Occlusion,
    /// Fog with the sun in it, in place of the plain distance fog (whose
    /// density `fog_density` then no longer is): see [`crate::fog`].
    pub fog: FogSettings,
    /// How the picture is anti-aliased, and whether it is drawn smaller
    /// and upscaled.
    pub smoothing: Smoothing,
    /// Reflections by rays ([`crate::rt::World::hit_bind`]), where the
    /// device can: the roughness up to which a surface sends one, and how
    /// far, in metres. `None`: what surfaces mirror is the sky's or the
    /// place's cube maps'.
    pub reflections: Option<[f32; 2]>,
    /// With `reflections`: from the screen (ssr_reflect.wgsl), not by rays.
    pub screen_reflections: bool,
    /// The negative lobe of TAA's reconstruction filter.
    pub taa_sharpness: f32,
    pub debug: DebugView,
    pub present: Present,
    /// Whether depth is laid down first, and only what shows is lit. Costs
    /// drawing everything twice and saves lighting what is hidden: worth it
    /// wherever things overlap, which is everywhere there are plants.
    pub depth_first: bool,
}

impl Default for FrameParams {
    fn default() -> Self {
        FrameParams {
            view: Mat4::IDENTITY,
            projection: Mat4::IDENTITY,
            camera_pos: Vec3::ZERO,
            shadow_filter: true,
            shadow_focus: Vec3::ZERO,
            sky: SkyState::studio(Vec3::new(0.4, 0.8, 0.45)),
            exposure: ExposureLimits::default(),
            dt: 1.0 / 60.0,
            fog_density: 1.0 / 1400.0,
            time: 0.0,
            surroundings: None,
            cube_light: [0.0; 2],
            light_map: 0.0,
            leaves: LEAVES,
            bounce: (0, 1.0),
            gi: (0, 2.0),
            gi_rays: false,
            gi_quality: 1,
            gi_path: 0,
            grass: GrassSettings::default(),
            water: crate::ripples::WaterSettings::default(),
            occlusion: Occlusion::default(),
            fog: FogSettings::default(),
            smoothing: Smoothing::Taa,
            reflections: None,
            screen_reflections: false,
            taa_sharpness: 0.3,
            debug: DebugView::Lit,
            present: Present::Display,
            depth_first: true,
        }
    }
}

/// [`FrameParams::leaves`] unless asked otherwise: measured in the game
/// against its own trees in the same view (2026-10-19, the City Ruins by
/// day). At [1, 1, 1, 0.65] our leaves were 1.4 times darker on near trees
/// and over twice on a big close one (the inside of the crown); at these the
/// median of the trees' leaves came to 1.02 of the game's, the brightest
/// tenth 1.08, and the hue the same (r/g 0.84, b/g 0.49 against 0.50).
pub const LEAVES: [f32; 4] = [1.35, 1.3, 1.15, 0.85];

/// For finding out what costs what in the lit pass: each bit leaves one
/// piece out (frame.wgsl's `skipping`; the in-game bridge's `remake.skip`).
pub static SKIP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Mirrors `Frame` in shaders/frame.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FrameUniform {
    view_proj: [[f32; 4]; 4],
    inv_view_rot: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    sun_dir: [f32; 4],
    light_dir: [f32; 4],
    light: [f32; 4],
    sky: [f32; 4],
    options: [f32; 4],
    ambient: [[f32; 4]; 3],
    ambient_on: [f32; 4],
    leaves: [f32; 4],
    prev_view_rel: [[f32; 4]; 4],
    prev_eye: [f32; 4],
    counter: [f32; 4],
    prev_view_proj: [[f32; 4]; 4],
    jitter: [f32; 4],
    before: [f32; 4],
    reflect: [f32; 4],
    light_map: [f32; 4],
}

#[derive(Clone)]
pub(crate) struct Defaults {
    pub white: GpuTexture,
    /// metal 0, gloss 0, occlusion 1. Ignored by the shader when a material
    /// has no mask map; present so every bind group is complete.
    pub mask: GpuTexture,
    pub flat_normal: GpuTexture,
    /// How much light skin scatters to a point ([`crate::skin::table`]).
    pub skin: GpuTexture,
}

/// What it takes to put a model's materials on the GPU: the bind group
/// layout every material shares, its sampler, and stand-ins for missing
/// textures. Cheap to clone (handles), so a loader thread can have its own
/// and upload models while the [`Renderer`] is busy drawing.
#[derive(Clone)]
pub struct Materials {
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    pub(crate) defaults: Defaults,
    /// The bind group layout of a skinned model's bones ([`Poses`]).
    pub(crate) bones_layout: wgpu::BindGroupLayout,
    /// The textures models have uploaded, so that two models with the same
    /// one share it.
    pub textures: texture::Shared,
    /// Changes what the GPU has of the streamed ones among them.
    pub(crate) streamer: std::sync::Arc<texture::Streamer>,
}

/// Everything one frame draws.
#[derive(Clone, Copy, Default)]
pub struct Scene<'a> {
    /// What the camera sees.
    pub seen: &'a [(&'a GpuModel, &'a Instances)],
    /// What casts shadows and holds still: the shadow cascades are cached
    /// on the strength of it.
    pub cast: &'a [(&'a GpuModel, &'a Instances)],
    /// What casts shadows and doesn't hold still. It is drawn only into the
    /// nearest cascade, which is drawn afresh every frame anyway.
    pub fleeting: &'a [(&'a GpuModel, &'a Instances)],
    /// Skinned models in this frame's pose: each with which of `poses`'
    /// draws are its own. They are seen and cast as each draw says, and
    /// cast like `fleeting`.
    pub posed: &'a [(&'a GpuModel, std::ops::Range<u32>)],
    pub poses: Option<&'a Poses>,
    /// Patches of grass, grown on the GPU: see [`crate::grass`].
    pub grass: &'a [(&'a Turf, &'a Lawn)],
    /// The lamps of the place: for each, where it is and how far it
    /// reaches, then its colour (illuminance at no distance, in the
    /// renderer's units) and the distance within which it is at full
    /// strength. The first [`MAX_LAMPS`] are lit: put the nearest first.
    pub lamps: &'a [[f32; 8]],
    /// The spot lights of the place, sixteen numbers each: where it is and
    /// how far it reaches; the way to it from what it lights, and the
    /// cosine of its cone's edge; its colour (illuminance at no distance,
    /// in the renderer's units) and how fast it comes up inside the edge;
    /// one over its reach and a scale for its fall with distance (see
    /// `spot_light` in frame.wgsl), then two unused. The first
    /// [`MAX_SPOTS`] are lit: put the nearest first.
    pub spots: &'a [[f32; 16]],
    /// The cube maps of the place ([`Renderer::set_cube`]) and the box of
    /// the world each stands for: the three rows of the matrix that takes a
    /// place in the world to the box's own axes (its middle the origin),
    /// then half its width along each, then which map is its. A surface
    /// takes the two it is in or nearest. The first [`MAX_CUBES`] count.
    pub cubes: &'a [[f32; 16]],
}

/// How many lamps a frame can have, and how many spot lights.
pub const MAX_LAMPS: usize = 32;
pub const MAX_SPOTS: usize = 16;

/// How many cube maps there can be, how wide a side of one is, and how many
/// levels each has (the last a single texel a side).
pub const MAX_CUBES: usize = 128;
pub const CUBE_SIDE: u32 = 16;
pub const CUBE_LEVELS: u32 = 5;
/// The bytes of one cube map as [`Renderer::set_cube`] takes it.
pub const CUBE_BYTES: usize = 6 * (256 + 64 + 16 + 4 + 1) * 8;

/// Mirrors `Cubes` in shaders/frame.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CubesUniform {
    count: [f32; 4],
    grid: [f32; 4],
    all: [[f32; 16]; MAX_CUBES],
}

/// The grid of which cube maps can be the nearest two where, about the eye
/// (cube_grid.wgsl): cells across, up and along, as `CUBE_GRID` in
/// frame.wgsl has it; a cell's width in metres; and how many cells the eye
/// goes on before it is built again about the eye's new place.
const CUBE_GRID: [u32; 3] = [128, 32, 128];
const CUBE_CELL: f32 = 8.0;
const CUBE_GRID_STEP: f32 = 8.0;

/// Mirrors `Lamps` in shaders/frame.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct LampsUniform {
    count: [f32; 4],
    all: [[f32; 8]; MAX_LAMPS],
    spots: [[f32; 16]; MAX_SPOTS],
}

impl Materials {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Materials {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("material-bgl"),
            entries: &[
                // (The vertex stage reads the sea's waves from it.)
                uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT),
                texture_entry(1, true),
                texture_entry(2, true),
                texture_entry(3, true),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                // Layered materials: albedo 2, albedo 3, normal 2, normal 3.
                texture_entry(5, true),
                texture_entry(6, true),
                texture_entry(7, true),
                texture_entry(8, true),
                // Occlusion ("light") map and detail normal map, both over uv1.
                texture_entry(9, true),
                texture_entry(10, true),
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("material-sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 16,
            ..Default::default()
        });
        let defaults = Defaults {
            white: texture::solid(device, queue, [255, 255, 255, 255], "default-white"),
            mask: texture::solid(device, queue, [0, 0, 255, 255], "default-mask"),
            flat_normal: texture::solid(device, queue, [128, 128, 255, 255], "default-normal"),
            skin: texture::table(device, queue, crate::skin::SIZE as u32, crate::skin::table(), "skin-scattering"),
        };
        let bones_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bones-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            }],
        });
        Materials { layout, sampler, defaults, bones_layout, textures: Default::default(), streamer: std::sync::Arc::new(texture::Streamer::new(device, queue)) }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn bind_group(
        &self,
        device: &wgpu::Device,
        label: &str,
        uniform: &MaterialUniform,
        albedo: &wgpu::TextureView,
        mask: &wgpu::TextureView,
        normal: &wgpu::TextureView,
        layers: [&wgpu::TextureView; 4],
        light: &wgpu::TextureView,
        detail: &wgpu::TextureView,
    ) -> (wgpu::BindGroup, wgpu::Buffer) {
        // (Written to afterwards for water, whose textures the game slides:
        // `GpuModel::slide_water`.)
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: bytemuck::bytes_of(uniform),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bind = self.bind_group_on(device, label, &buffer, [albedo, mask, normal, layers[0], layers[1], layers[2], layers[3], light, detail]);
        (bind, buffer)
    }

    /// [`Materials::bind_group`] on a uniform buffer already made, its
    /// views in that order (albedo, mask, normal, the four layers', light,
    /// detail).
    pub(crate) fn bind_group_on(&self, device: &wgpu::Device, label: &str, buffer: &wgpu::Buffer, views: [&wgpu::TextureView; 9]) -> wgpu::BindGroup {
        let view = |i: usize| wgpu::BindingResource::TextureView(views[i]);
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: view(0) },
                wgpu::BindGroupEntry { binding: 2, resource: view(1) },
                wgpu::BindGroupEntry { binding: 3, resource: view(2) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 5, resource: view(3) },
                wgpu::BindGroupEntry { binding: 6, resource: view(4) },
                wgpu::BindGroupEntry { binding: 7, resource: view(5) },
                wgpu::BindGroupEntry { binding: 8, resource: view(6) },
                wgpu::BindGroupEntry { binding: 9, resource: view(7) },
                wgpu::BindGroupEntry { binding: 10, resource: view(8) },
            ],
        })
    }
}

struct Targets {
    /// For the screen's reflections: the frame before's picture (copied at
    /// the end of each frame) and this frame's depth (copied after the
    /// depth pre-pass), and their bind group.
    ssr_scene: wgpu::Texture,
    ssr_depth: wgpu::Texture,
    ssr_bind: wgpu::BindGroup,
    /// Whether the light in the shade by rays is worked out for every pixel
    /// (path tracing at medium and high), not one in four.
    full_light: bool,
    /// The size the frame is drawn at, and the size it is shown at (the
    /// same but where an upscaler makes the one from the other), and
    /// whether an upscaler does.
    size: (u32, u32),
    output_size: (u32, u32),
    upscaling: bool,
    scene_texture: wgpu::Texture,
    scene: wgpu::TextureView,
    /// This frame's motion vectors, and last frame's (TAA's).
    motion_texture: wgpu::Texture,
    motion: wgpu::TextureView,
    prev_motion_texture: wgpu::Texture,
    prev_motion: wgpu::TextureView,
    /// With an upscaler: the depth as it is given it, the picture it makes
    /// (at the output's size), and the fog as drawn (for the reader, who
    /// takes it at the output's size).
    depth_copy: Option<(wgpu::Texture, wgpu::TextureView)>,
    upscaled: Option<(wgpu::Texture, wgpu::TextureView)>,
    /// With an upscaler: FSR's reactive mask (`Taa::reactive`), at our size.
    reactive: Option<(wgpu::Texture, wgpu::TextureView)>,
    /// With DLSS Ray Reconstruction: its guides, as [`GUIDE_FORMATS`].
    guides: Option<[(wgpu::Texture, wgpu::TextureView); 4]>,
    /// What water is drawn over, made the first frame there is any: the
    /// lit picture and its depth as they were before it.
    under_water: std::cell::OnceCell<(wgpu::Texture, wgpu::TextureView, wgpu::Texture, wgpu::TextureView)>,
    /// What fill.wgsl writes, copied back over the picture and its motion:
    /// made the first frame it is drawn.
    filled: std::cell::OnceCell<(wgpu::Texture, wgpu::TextureView, wgpu::Texture, wgpu::TextureView)>,
    /// Handed to a reader with anti-aliasing: the fog as drawn (the
    /// reader's is settled from it), and what is settled over frames at the
    /// output's size (settle.wgsl).
    fog_small: Option<wgpu::TextureView>,
    settled: Option<Settled>,
    depth_texture: wgpu::Texture,
    depth: wgpu::TextureView,
    prev_depth_texture: wgpu::Texture,
    prev_depth: wgpu::TextureView,
    /// Ping-pong accumulators; `history_read` says which one holds last frame.
    history: [wgpu::TextureView; 2],
    /// The sun's visibility at every pixel: as first worked out, and
    /// averaged, which is what the lit pass reads.
    sun_raw: wgpu::TextureView,
    sun_raw_texture: wgpu::Texture,
    sun_mask: wgpu::TextureView,
    /// The frame before's sun mask, and whether it holds one.
    sun_mask_texture: wgpu::Texture,
    sun_history_texture: wgpu::Texture,
    sun_history: wgpu::TextureView,
    sun_history_valid: std::cell::Cell<bool>,
    /// With rays towards the sun: what this frame's found, and what they
    /// found over the frames (this frame's and the frame before's, by turns:
    /// `rays_kept_now` says which is this frame's), and whether the frame
    /// before had any.
    rays_now: wgpu::TextureView,
    rays_kept: [wgpu::TextureView; 2],
    rays_kept_now: std::cell::Cell<usize>,
    rays_kept_valid: std::cell::Cell<bool>,
    /// The lamps' light reaching each pixel (`LAMPS_FORMAT`): this frame's,
    /// kept over frames (by turns with `rays_kept_now`), and what the lit
    /// pass reads.
    lamps_now: wgpu::TextureView,
    lamps_kept: [wgpu::TextureView; 2],
    lamp_mask: wgpu::TextureView,
    /// What the two passes that make them read: the depth, and (the second)
    /// the first one's picture.
    sun_binds: [wgpu::BindGroup; 2],
    /// The frame's bind group with `sun_mask` in it, for the lit pass.
    lit_bind: wgpu::BindGroup,
    /// Where the bounced sunlight is gathered.
    bounce: crate::bounce::BounceTargets,
    /// Ray-traced global illumination's, which writes into the same light.
    screen: Option<crate::ddgi::ScreenTargets>,
    fog: FogTargets,
}

/// What settle.wgsl keeps from frame to frame, at the output's size: how
/// much of each pixel is ours, and the fog, this frame's and the frame
/// before's by turns (`now` says which is this frame's).
struct Settled {
    cover: [wgpu::TextureView; 2],
    fog: [wgpu::TextureView; 2],
    now: std::cell::Cell<usize>,
}

/// How much of a pixel is ours, and whether it is handed over as ours
/// (settle.wgsl).
const COVER_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;

/// The format of the sun's visibility, and with it the sky's: a share of
/// each, 0 to 1.
const SUN_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// How much of the lamps' light reaches each pixel past what is in the way
/// (rgb, a share each channel; sun_mask.wgsl `lamp_ratio`): this frame's,
/// kept over frames, and averaged over each pixel's surface.
const LAMPS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// What one frame's rays towards the sun found at each pixel, and how many
/// were sent (sun_mask.wgsl, `fs_mask_rays`).
const RAYS_NOW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// What they found over the frames, how many rays that is of, and how far
/// the place is (sun_rays_temporal.wgsl).
const RAYS_KEPT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// Temporal state carried between frames.
struct Temporal {
    frame: u32,
    history_read: usize,
    history_valid: bool,
    prev_view_rel: Mat4,
    prev_eye: Vec3,
    /// The frame before's projection times its view, un-jittered, and its
    /// time (`FrameParams::time`).
    prev_view_proj: Mat4,
    prev_time: f32,
    /// How the frame before was smoothed: a change starts afresh.
    smoothing: Smoothing,
}

pub struct Renderer {
    output_format: wgpu::TextureFormat,
    frame_buffer: wgpu::Buffer,
    /// The frame's lamps ([`Scene::lamps`]).
    lamps_buffer: wgpu::Buffer,
    /// The frame's cubes ([`Scene::cubes`]), and their maps.
    cubes_buffer: wgpu::Buffer,
    cube_grid: CubeGrid,
    cube_maps: wgpu::Texture,
    cube_view: wgpu::TextureView,
    cube_sampler: wgpu::Sampler,
    /// The frame's uniform and the shadow maps, with a white texel where
    /// the sun's visibility would be: for everything but the lit pass after
    /// a depth pre-pass, which has [`Targets::lit_bind`].
    frame_bind: wgpu::BindGroup,
    frame_layout: wgpu::BindGroupLayout,
    /// The two passes that work out the sun's visibility (sun_mask.wgsl),
    /// and the layout of what they read.
    sun: [wgpu::RenderPipeline; 2],
    sun_layout: wgpu::BindGroupLayout,
    /// The same two with rays in them (rt_rays.wgsl), and their layout, on
    /// a device that traces rays; and the still world they are sent into.
    sun_rays: Option<([wgpu::RenderPipeline; 3], wgpu::BindGroupLayout)>,
    pub rays: crate::rt::World,
    /// The grass as rays meet it, once it is asked for.
    grass_rays: Option<crate::grass::GrassRays>,
    /// How many frames running no rays were asked for: after a few seconds
    /// of that the still world is let go, and its memory with it.
    rays_idle: u32,
    /// What [`GpuModel::upload`] needs; clone it to upload from another thread.
    pub materials: Materials,
    /// The depth pre-pass.
    depth: ModelPipelines,
    /// The lit pass's pipelines; and the same writing DLSS Ray
    /// Reconstruction's guides beside the colour, once made: on a thread of
    /// their own the first time they are wanted (`guided_coming`), DLSS's
    /// own standing in until then; and what they are made from.
    lit: LitPipelines,
    guided: Option<LitPipelines>,
    guided_coming: Option<std::thread::JoinHandle<LitPipelines>>,
    guided_failed: bool,
    lit_kit: LitKit,
    /// The layout of what water reads: copies of the lit picture and its
    /// depth.
    water_layout: wgpu::BindGroupLayout,
    /// What the screen's reflections read (ssr_reflect.wgsl's group 3).
    ssr_bind_layout: wgpu::BindGroupLayout,
    /// The depth pre-pass of what is changing its level of detail: placed
    /// models, and posed ones.
    dissolve: [wgpu::RenderPipeline; 2],
    /// Writes [`Renderer::depth_output`]; the second, [`Renderer::sun_output`]
    /// as well.
    handover: (wgpu::RenderPipeline, wgpu::BindGroupLayout, wgpu::Buffer),
    handover_sun: wgpu::RenderPipeline,
    /// With [`Present::Scene`]: where the frame's depth is written in the
    /// reader's terms ([`DEPTH_OUTPUT_FORMAT`], as `shaders/handover.wgsl`
    /// packs it: 1 minus its depth buffer's value in the first two
    /// channels, its linear depth in the other two).
    pub depth_output: Option<wgpu::TextureView>,
    /// With [`Present::Scene`]: where the frame's fog is written for the
    /// reader to lay over the picture itself (its colour the light the air
    /// adds, in the reader's units; its alpha the share of the picture that
    /// comes through; black and 1 with the fog off), in place of our laying
    /// it over the picture. `None`: the picture comes with its fog.
    pub fog_output: Option<wgpu::TextureView>,
    /// With [`Present::Scene`] and [`Renderer::depth_output`]: where how
    /// much of the sun reaches each pixel is written (1 for all of it, and
    /// where we drew nothing), for the reader's own shadow mask: what it
    /// draws over our picture (footprints, dust, sparks) is in our shadows.
    pub sun_output: Option<wgpu::TextureView>,
    sky: wgpu::RenderPipeline,
    sky_guided: wgpu::RenderPipeline,
    taa: Taa,
    /// DLSS and FSR, where they can be had.
    upscalers: Upscalers,
    /// With an upscaler: the depth copied for it (handover.wgsl); and what
    /// the settled fog is read with.
    depth_copy: wgpu::RenderPipeline,
    /// What is handed to a reader beside an anti-aliased picture, settled
    /// over frames (settle.wgsl): its pipeline, layout and uniform.
    settle: (wgpu::RenderPipeline, wgpu::BindGroupLayout, wgpu::Buffer),
    /// Before such a picture is smoothed: what is behind our surfaces takes
    /// their colour (fill.wgsl). Its pipeline and layout.
    fill: (wgpu::RenderPipeline, wgpu::BindGroupLayout),
    linear_sampler: wgpu::Sampler,
    targets: Option<Targets>,
    temporal: Temporal,
    pub shadows: Shadows,
    /// What the shadow maps were last made for ([`Renderer::set_shadows`]).
    shadow_quality: ShadowSettings,
    /// Grass grown on the GPU: its pipelines, and what a [`Turf`] is made
    /// with ([`Grass::kit`]).
    pub grass: Grass,
    /// The water's ripples.
    ripples: crate::ripples::Ripples,
    fog: Fog,
    /// Bounced sunlight: see [`crate::bounce`].
    bounce: crate::bounce::Bounce,
    /// Light probes ([`crate::ddgi`]), where rays can be traced; and what
    /// the lit pass reads them by (stand-ins where there are none).
    ddgi: Option<crate::ddgi::Ddgi>,
    ddgi_view: crate::ddgi::DdgiView,
    /// The game's light maps ([`Renderer::set_light_maps`]): the light
    /// (irradiance) and the way most of it comes from, each an array of
    /// atlases; blank stand-ins until there are any.
    light_maps: [wgpu::TextureView; 2],
    /// Where each lit draw finds its light in them: the frame's runs of
    /// rects ([`crate::model::Instances::place_light`]).
    light_rects: wgpu::Buffer,
    pub exposure: Exposure,
    /// What the last frame drew.
    pub stats: FrameStats,
    /// For measuring where a frame's GPU time goes: if set, the frame writes
    /// ten timestamps into this set from this index on, after bringing the
    /// world rays are traced in up to date, the light probes, the shadow
    /// maps, the map of what bounces the sun's light, the depth pre-pass,
    /// the sun's visibility (and its rays), the bounced light (or global
    /// illumination's rays), the lit pass, the fog, and the resolve.
    pub marks: Option<(wgpu::QuerySet, u32)>,
}

/// The pipelines of one way of drawing models: for opaque and for cut-out
/// materials, and the same two for skinned models.
struct ModelPipelines {
    opaque: wgpu::RenderPipeline,
    alpha_test: wgpu::RenderPipeline,
    opaque_skinned: wgpu::RenderPipeline,
    alpha_test_skinned: wgpu::RenderPipeline,
}

/// The lit pass's pipelines of one kind: lit after the pre-pass, alone
/// (without one), the decals (blended by alpha, placed and skinned, then
/// multiplied, the same), and the water (`fs_water` in model.wgsl).
struct LitSet {
    lit: ModelPipelines,
    alone: ModelPipelines,
    decals: [wgpu::RenderPipeline; 4],
    water: wgpu::RenderPipeline,
}

/// The lit pass's pipelines: those that send no rays, and those that send
/// them for what surfaces mirror (rt_reflect.wgsl), on a device that can.
struct LitPipelines {
    plain: LitSet,
    rays: Option<LitSet>,
    /// Those that find what surfaces mirror on the screen (ssr_reflect.wgsl).
    screen: LitSet,
    /// Water's depth alone, after it is shaded (`water_pipeline`).
    water_depth: wgpu::RenderPipeline,
}

/// What the model pipelines are made from: kept to make the lit pass's
/// over with DLSS Ray Reconstruction's guides, on another thread.
#[derive(Clone)]
struct LitKit {
    device: wgpu::Device,
    shader: wgpu::ShaderModule,
    /// The same, sending rays for what surfaces mirror, where the device
    /// can; and the layouts with what the rays see in group 3.
    shader_rays: Option<wgpu::ShaderModule>,
    layout: wgpu::PipelineLayout,
    skinned_layout: wgpu::PipelineLayout,
    /// The pre-pass of opaque, placed models reads nothing but the frame.
    bare_layout: wgpu::PipelineLayout,
    rays_layout: Option<wgpu::PipelineLayout>,
    skinned_rays_layout: Option<wgpu::PipelineLayout>,
    /// Water's: the frame, its material, and the copies of the picture and
    /// its depth it is drawn over.
    water_layout: wgpu::PipelineLayout,
    water_rays_layout: Option<wgpu::PipelineLayout>,
    /// The same with the screen's reflections (group 3: the frame before's
    /// picture and this frame's depth).
    shader_ssr: wgpu::ShaderModule,
    ssr_layout: wgpu::PipelineLayout,
    skinned_ssr_layout: wgpu::PipelineLayout,
    water_ssr_layout: wgpu::PipelineLayout,
}

/// What DLSS Ray Reconstruction is told of each pixel besides its colour
/// (guides.wgsl): the diffuse albedo, the specular albedo, the normal with
/// the roughness in its alpha, and how far the ray for what it mirrors went.
pub(crate) const GUIDE_FORMATS: [wgpu::TextureFormat; 4] =
    [wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureFormat::Rgba16Float, wgpu::TextureFormat::R16Float];

/// What a lit pipeline of `stage` writes: the colour, laid over what is
/// there as the stage does it (a decal by its alpha, a tint multiplied), and
/// the motion (a decal's is its surface's, already there); with `guided`,
/// the guides after them (guides.wgsl), the albedos laid over what is there
/// as the colour is (a tint leaves what is mirrored as it is), the rest as
/// the surface under a decal left them.
fn lit_targets(stage: Stage, guided: bool) -> Vec<Option<wgpu::ColorTargetState>> {
    use wgpu::{BlendComponent, BlendFactor as F, BlendOperation, BlendState, ColorWrites};
    let component = |src_factor, dst_factor| BlendComponent { src_factor, dst_factor, operation: BlendOperation::Add };
    // (A decal stays out of the target's own alpha.)
    let over = BlendState { color: component(F::SrcAlpha, F::OneMinusSrcAlpha), alpha: component(F::Zero, F::One) };
    let times = BlendState { color: component(F::Dst, F::Zero), alpha: component(F::Zero, F::One) };
    let (blend, laid) = match stage {
        Stage::Decal => (Some(over), true),
        Stage::Multiply => (Some(times), true),
        _ => (None, false),
    };
    let target = |format, blend, written: bool| Some(wgpu::ColorTargetState { format, blend, write_mask: if written { ColorWrites::ALL } else { ColorWrites::empty() } });
    let mut targets = vec![target(HDR_FORMAT, blend, true), target(MOTION_FORMAT, None, !laid)];
    if guided {
        let [diffuse, specular, normals, hit] = GUIDE_FORMATS;
        targets.extend([
            target(diffuse, blend, true),
            target(specular, blend, stage != Stage::Multiply),
            target(normals, None, !laid),
            target(hit, None, !laid),
        ]);
    }
    targets
}

/// How a lit pipeline finds what surfaces mirror besides the cube maps or
/// the sky.
#[derive(Clone, Copy, PartialEq)]
enum Mirror {
    None,
    /// Rays into the ray world (rt_reflect.wgsl; only where the device can).
    Rays,
    /// A walk over the picture's depth (ssr_reflect.wgsl).
    Screen,
}

impl Mirror {
    fn shader(self, kit: &LitKit) -> &wgpu::ShaderModule {
        match self {
            Mirror::None => &kit.shader,
            Mirror::Rays => kit.shader_rays.as_ref().expect("asked for only where there is one"),
            Mirror::Screen => &kit.shader_ssr,
        }
    }

    fn suffix(self) -> &'static str {
        match self {
            Mirror::None => "",
            Mirror::Rays => "-rays",
            Mirror::Screen => "-ssr",
        }
    }
}

/// One of the model pipelines. `mirror`: how the lit ones find what
/// surfaces mirror; `guided`: one that writes DLSS Ray Reconstruction's
/// guides too.
fn model_pipeline(kit: &LitKit, label: &str, skinned: bool, stage: Stage, mirror: Mirror, guided: bool) -> wgpu::RenderPipeline {
    let shader = mirror.shader(kit);
    let vertex_buffer = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<GpuVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &VERTEX_ATTRIBUTES,
    };
    let placed_buffers = [
        vertex_buffer.clone(),
        wgpu::VertexBufferLayout { array_stride: INSTANCE_BYTES, step_mode: wgpu::VertexStepMode::Instance, attributes: &INSTANCE_ATTRIBUTES },
    ];
    // The passes that write motion read where each placement was too.
    let placed_motion_buffers = [
        vertex_buffer.clone(),
        wgpu::VertexBufferLayout { array_stride: INSTANCE_BYTES, step_mode: wgpu::VertexStepMode::Instance, attributes: &INSTANCE_MOTION_ATTRIBUTES },
    ];
    let skinned_buffers = [
        vertex_buffer,
        wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<GpuSkin>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &SKIN_ATTRIBUTES },
        wgpu::VertexBufferLayout { array_stride: POSED_BYTES, step_mode: wgpu::VertexStepMode::Instance, attributes: &POSED_ATTRIBUTES },
    ];
    let targets = lit_targets(stage, guided);
    let lit_entry = if guided { "fs_guided" } else { "fs_main" };
    kit.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        multiview_mask: None,
        label: Some(label),
        layout: Some(match (skinned, stage, mirror) {
            (true, _, Mirror::Rays) => kit.skinned_rays_layout.as_ref().expect("as the shader"),
            (false, _, Mirror::Rays) => kit.rays_layout.as_ref().expect("as the shader"),
            (true, _, Mirror::Screen) => &kit.skinned_ssr_layout,
            (false, _, Mirror::Screen) => &kit.ssr_layout,
            (true, _, Mirror::None) => &kit.skinned_layout,
            (false, Stage::Depth { cutout: false } | Stage::Dissolve, Mirror::None) => &kit.bare_layout,
            (false, _, Mirror::None) => &kit.layout,
        }),
        vertex: {
            // What writes colour writes motion, and works out where each
            // vertex was.
            let moving = matches!(stage, Stage::Alone | Stage::Lit | Stage::Decal | Stage::Multiply);
            wgpu::VertexState {
                module: shader,
                entry_point: Some(match (skinned, moving) {
                    (true, true) => "vs_skinned_motion",
                    (true, false) => "vs_skinned",
                    (false, true) => "vs_motion",
                    (false, false) => "vs_main",
                }),
                compilation_options: Default::default(),
                buffers: match (skinned, moving) {
                    (true, _) => &skinned_buffers,
                    (false, true) => &placed_motion_buffers,
                    (false, false) => &placed_buffers,
                },
            }
        },
        fragment: match stage {
            Stage::Depth { cutout: false } => None,
            Stage::Depth { cutout: true } => Some(wgpu::FragmentState { module: shader, entry_point: Some("fs_cutout"), compilation_options: Default::default(), targets: &[] }),
            Stage::Dissolve => Some(wgpu::FragmentState { module: shader, entry_point: Some("fs_dissolve"), compilation_options: Default::default(), targets: &[] }),
            Stage::Alone | Stage::Lit | Stage::Decal | Stage::Multiply => {
                Some(wgpu::FragmentState { module: shader, entry_point: Some(lit_entry), compilation_options: Default::default(), targets: &targets })
            }
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            // The game winds front faces clockwise. Nothing is culled
            // (cloth, hair and foliage cards are single-sheet); the shader
            // flips normals on back faces.
            front_face: wgpu::FrontFace::Cw,
            cull_mode: None,
            ..Default::default()
        },
        // After a pre-pass, depth is only tested: what is at the depth laid
        // down, or a hair nearer, is what shows. (A hole in a nearer cut-out
        // passes too, and discards.) A decal lies on its surface, or a hair
        // above it: it is tested "this or nearer" too, and written as the
        // game writes it. (What multiplies writes no depth: it is only a
        // tint.)
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(!matches!(stage, Stage::Lit | Stage::Multiply)),
            depth_compare: Some(if matches!(stage, Stage::Lit | Stage::Decal | Stage::Multiply) { wgpu::CompareFunction::GreaterEqual } else { wgpu::CompareFunction::Greater }),
            stencil: Default::default(),
            bias: wgpu::DepthBiasState { constant: if matches!(stage, Stage::Lit | Stage::Decal | Stage::Multiply) { LIT_DEPTH_BIAS } else { 0 }, ..Default::default() },
        }),
        multisample: Default::default(),
        cache: None,
    })
}

/// Water's pipelines: `depth`, its depth alone (`fs_water_depth`), first;
/// then the shading, placed, over copies of the picture and its depth,
/// blended by its alpha, where its depth is the nearest water's, writing its
/// motion (and, `guided`, its guides: the albedos laid over what is under it
/// as the colour is).
fn water_pipeline(kit: &LitKit, mirror: Mirror, guided: bool) -> wgpu::RenderPipeline {
    water_pipeline_of(kit, mirror, guided, false)
}

fn water_pipeline_of(kit: &LitKit, mirror: Mirror, guided: bool, depth: bool) -> wgpu::RenderPipeline {
    use wgpu::{BlendComponent, BlendFactor as F, BlendOperation};
    let module = mirror.shader(kit);
    let vertex_buffer = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<GpuVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &VERTEX_ATTRIBUTES,
    };
    let buffers = [vertex_buffer, wgpu::VertexBufferLayout { array_stride: INSTANCE_BYTES, step_mode: wgpu::VertexStepMode::Instance, attributes: &INSTANCE_MOTION_ATTRIBUTES }];
    let mut targets = lit_targets(Stage::Lit, guided);
    let over = |alpha| wgpu::BlendState {
        color: BlendComponent { src_factor: F::SrcAlpha, dst_factor: F::OneMinusSrcAlpha, operation: BlendOperation::Add },
        alpha,
    };
    let count = targets.len();
    for target in targets.iter_mut().flatten().filter(|_| depth) {
        target.write_mask = wgpu::ColorWrites::empty();
    }
    for at in [0, 2, 3].into_iter().filter(|at| *at < count) {
        if let Some(target) = targets[at].as_mut() {
            target.blend = Some(over(if at == 0 {
                BlendComponent { src_factor: F::One, dst_factor: F::OneMinusSrcAlpha, operation: BlendOperation::Add }
            } else {
                BlendComponent { src_factor: F::Zero, dst_factor: F::One, operation: BlendOperation::Add }
            }));
        }
    }
    kit.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        multiview_mask: None,
        label: Some(&format!("water{}{}{}", if depth { "-depth" } else { mirror.suffix() }, if guided { "-guided" } else { "" }, "")),
        layout: Some(match mirror {
            Mirror::Rays => kit.water_rays_layout.as_ref().expect("as the shader"),
            Mirror::Screen => &kit.water_ssr_layout,
            Mirror::None => &kit.water_layout,
        }),
        vertex: wgpu::VertexState { module, entry_point: Some("vs_water"), compilation_options: Default::default(), buffers: &buffers },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(match (guided, depth) {
                (false, false) => "fs_water",
                (true, false) => "fs_water_guided",
                (false, true) => "fs_water_depth",
                (true, true) => "fs_water_depth_guided",
            }),
            compilation_options: Default::default(),
            targets: &targets,
        }),
        // Water is seen from both sides (a river from under a bridge).
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, front_face: wgpu::FrontFace::Cw, cull_mode: None, ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(depth),
            depth_compare: Some(if depth { wgpu::CompareFunction::Greater } else { wgpu::CompareFunction::GreaterEqual }),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        cache: None,
    })
}

/// The lit pass's pipelines, `guided` or not (see [`model_pipeline`]).
fn lit_pipelines(kit: &LitKit, guided: bool) -> LitPipelines {
    let set = |rays: Mirror| {
        let name = |what: &str| format!("model-{what}{}{}", rays.suffix(), if guided { "-guided" } else { "" });
        // Same shader; alpha-tested materials discard, and are drawn second
        // so the opaque depth they test against is complete.
        let both = |what: &str, stage: Stage| ModelPipelines {
            opaque: model_pipeline(kit, &name(&format!("{what}-opaque")), false, stage, rays, guided),
            alpha_test: model_pipeline(kit, &name(&format!("{what}-alpha-test")), false, stage, rays, guided),
            opaque_skinned: model_pipeline(kit, &name(&format!("{what}-opaque-skinned")), true, stage, rays, guided),
            alpha_test_skinned: model_pipeline(kit, &name(&format!("{what}-alpha-test-skinned")), true, stage, rays, guided),
        };
        LitSet {
            lit: both("lit", Stage::Lit),
            alone: both("alone", Stage::Alone),
            decals: [
                model_pipeline(kit, &name("decal"), false, Stage::Decal, rays, guided),
                model_pipeline(kit, &name("decal-skinned"), true, Stage::Decal, rays, guided),
                model_pipeline(kit, &name("multiply"), false, Stage::Multiply, rays, guided),
                model_pipeline(kit, &name("multiply-skinned"), true, Stage::Multiply, rays, guided),
            ],
            water: water_pipeline(kit, rays, guided),
        }
    };
    LitPipelines { plain: set(Mirror::None), rays: kit.shader_rays.is_some().then(|| set(Mirror::Rays)), screen: set(Mirror::Screen), water_depth: water_pipeline_of(kit, Mirror::None, guided, true) }
}

/// Which of a model pipeline's kinds.
#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Alone,
    Depth { cutout: bool },
    /// The depth pre-pass of opaque materials on instances that are
    /// changing their level of detail: see [`crate::Instances::fade`].
    Dissolve,
    Lit,
    Decal,
    /// A decal that multiplies what is behind it (see [`GpuMaterial::multiply`]).
    Multiply,
}

/// How much nearer the lit pass draws than the pre-pass did, in steps of the
/// depth buffer's precision: its test is "this or nearer", and nothing may
/// fail it over a last bit.
const LIT_DEPTH_BIAS: i32 = 2;

/// Records every model of `all` the camera sees, opaque materials first.
/// `bare`: the opaque pipelines have no fragment shader (and the one for
/// placed models reads no material), and these are the pipelines, for
/// placed models and for posed ones, for what is changing its level of
/// detail (which needs one, for the holes). Decals are not among the models
/// drawn: see [`draw_decals`].
fn draw_models<'a>(pass: &mut wgpu::RenderPass<'a>, pipelines: &'a ModelPipelines, all: &'a Scene<'a>, bare: Option<&'a [wgpu::RenderPipeline; 2]>) {
    // The lit pass's pipelines take each draw's place in the light maps as
    // immediates, which every draw is to be told; the pre-pass's read none.
    let lit = bare.is_none();
    let set_pipeline = |pass: &mut wgpu::RenderPass<'a>, pipeline: &'a wgpu::RenderPipeline| {
        pass.set_pipeline(pipeline);
        if lit {
            pass.set_immediates(0, bytemuck::bytes_of(&LightDraw::NONE));
        }
    };
    for (pipeline, skinned, alpha_test) in [(&pipelines.opaque, &pipelines.opaque_skinned, false), (&pipelines.alpha_test, &pipelines.alpha_test_skinned, true)] {
        set_pipeline(pass, pipeline);
        let whole = alpha_test || bare.is_none();
        for (model, instances) in all.seen.iter().filter(|(_, instances)| whole || !instances.fading()) {
            if lit {
                model.draw_lit(pass, instances, whole, |m| m.alpha_test == alpha_test && !m.decal);
            } else {
                model.draw(pass, instances, CAMERA_VIEW, DrawList::Main, whole, |m| m.alpha_test == alpha_test && !m.decal);
            }
        }
        let dissolve = bare.filter(|_| !alpha_test);
        if let Some([dissolve, _]) = dissolve {
            let mut fading = all.seen.iter().filter(|(_, instances)| instances.fading()).peekable();
            if fading.peek().is_some() {
                pass.set_pipeline(dissolve);
            }
            for (model, instances) in fading {
                model.draw(pass, instances, CAMERA_VIEW, DrawList::Main, false, |m| !m.alpha_test && !m.decal);
            }
        }
        if let (Some(poses), false) = (all.poses, all.posed.is_empty()) {
            set_pipeline(pass, skinned);
            for (model, span) in all.posed {
                model.draw_posed(pass, poses, span.clone(), false, dissolve.map(|_| false), |m| m.alpha_test == alpha_test && !m.decal);
            }
            if let Some([_, dissolve]) = dissolve.filter(|_| poses.fading()) {
                pass.set_pipeline(dissolve);
                for (model, span) in all.posed {
                    model.draw_posed(pass, poses, span.clone(), false, Some(true), |m| !m.alpha_test && !m.decal);
                }
            }
        }
    }
}

/// Records `all`'s decals, over everything [`draw_models`] drew.
fn draw_decals<'a>(pass: &mut wgpu::RenderPass<'a>, [placed, skinned, multiply, multiply_skinned]: &'a [wgpu::RenderPipeline; 4], all: &'a Scene<'a>) {
    let set_pipeline = |pass: &mut wgpu::RenderPass<'a>, pipeline: &'a wgpu::RenderPipeline| {
        pass.set_pipeline(pipeline);
        pass.set_immediates(0, bytemuck::bytes_of(&LightDraw::NONE));
    };
    for (pipelines, multiplies) in [((placed, skinned), false), ((multiply, multiply_skinned), true)] {
        set_pipeline(pass, pipelines.0);
        for (model, instances) in all.seen {
            model.draw_lit(pass, instances, true, |m| m.decal && m.multiply == multiplies);
        }
        if let (Some(poses), false) = (all.poses, all.posed.is_empty()) {
            set_pipeline(pass, pipelines.1);
            for (model, span) in all.posed {
                model.draw_posed(pass, poses, span.clone(), false, None, |m| m.decal && m.multiply == multiplies);
            }
        }
    }
}

/// What the last frame drew.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameStats {
    /// Instances that survived camera culling.
    pub camera_instances: u32,
    /// Caster instances drawn, summed over the cascades re-baked this frame.
    pub shadow_instances: u32,
    /// Cascades re-rendered this frame (the rest were served from cache).
    pub cascades_baked: u32,
    /// Patches of grass that survived camera culling.
    pub grass_patches: u32,
    /// How many placements rays were traced against, if any were.
    pub traced: u32,
    /// The light probes this frame: 0 not asked for; 1 asked for, but the
    /// device traces no rays; 2 asked for, but there was no sun or no ray
    /// world; 3 brought up to date; 4 that, and the light in the shade
    /// traced as paths.
    pub gi: u8,
    /// With 4 there: how many bounces a path is followed for.
    pub path_bounces: u32,
}

/// One of the game's light maps in the frame's bindings: an array of
/// atlases, read by the lit pass.
fn light_map_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2Array, multisampled: false },
        count: None,
    }
}

/// A light map's stand-in: one black texel, which no draw reads.
fn blank_light_map(device: &wgpu::Device, format: wgpu::TextureFormat) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("light-map-none"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() })
}

fn uniform_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

fn texture_entry(binding: u32, filterable: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

impl Renderer {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, output_format: wgpu::TextureFormat) -> Renderer {
        Self::with_shadows(device, queue, output_format, ShadowSettings::default())
    }

    pub fn with_shadows(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        output_format: wgpu::TextureFormat,
        shadow_settings: ShadowSettings,
    ) -> Renderer {
        let [s1, s2, s3, s4, s16, s17, s18, s23, s24, s26] = Shadows::layout_entries();
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("frame-bgl"),
            entries: &[
                // The light probes' update (compute) reads the uniform, the
                // lamps and the cube maps.
                uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT | wgpu::ShaderStages::COMPUTE),
                s1,
                s2,
                s3,
                s4,
                s16,
                s17,
                s18,
                s23,
                s24,
                s26,
                texture_entry(5, false),
                // The lamps' light reaching each pixel (`lamp_mask`).
                texture_entry(25, false),
                uniform_entry(6, wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::COMPUTE),
                uniform_entry(7, wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::COMPUTE),
                wgpu::BindGroupLayoutEntry {
                    binding: 8,
                    visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::CubeArray, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 9, visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                texture_entry(10, false),
                // The probes as the lit pass reads them: path tracing
                // (compute, path.wgsl) reads them the same way.
                uniform_entry(11, wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::COMPUTE),
                wgpu::BindGroupLayoutEntry { visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::COMPUTE, ..texture_entry(12, true) },
                wgpu::BindGroupLayoutEntry { visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::COMPUTE, ..texture_entry(13, true) },
                wgpu::BindGroupLayoutEntry { binding: 14, visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::COMPUTE, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                // Which cube maps can be nearest where (cube_grid.wgsl).
                wgpu::BindGroupLayoutEntry {
                    binding: 15,
                    visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                // The game's light maps (`set_light_maps`), and where each
                // draw's light is in them (`Instances::place_light`).
                light_map_entry(19),
                light_map_entry(20),
                wgpu::BindGroupLayoutEntry {
                    binding: 21,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                // The ground wetted by feet out of the water (ripples.rs).
                wgpu::BindGroupLayoutEntry {
                    binding: 22,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let materials = Materials::new(device, queue);
        let material_layout = &materials.layout;
        let frame_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame-uniform"),
            size: std::mem::size_of::<FrameUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let lamps_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lamps-uniform"),
            size: std::mem::size_of::<LampsUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let cubes_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cubes-uniform"),
            size: std::mem::size_of::<CubesUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let cube_grid = CubeGrid::new(device, &cubes_buffer);
        let cube_maps = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cube-maps"),
            // As many as the device has layers for.
            size: wgpu::Extent3d { width: CUBE_SIDE, height: CUBE_SIDE, depth_or_array_layers: 6 * (MAX_CUBES as u32).min(device.limits().max_texture_array_layers / 6) },
            mip_level_count: CUBE_LEVELS,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let cube_view = cube_maps.create_view(&wgpu::TextureViewDescriptor { label: Some("cube-maps"), dimension: Some(wgpu::TextureViewDimension::CubeArray), ..Default::default() });
        let cube_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("cube-maps"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let shadows = Shadows::new(device, material_layout, &materials.bones_layout, None, shadow_settings);
        let bounce = crate::bounce::Bounce::new(device, queue, &frame_layout, &shadows.caster_layout, material_layout);
        // Light probes, where rays can be traced.
        let ddgi = crate::rt::supported(device).then(|| crate::ddgi::Ddgi::new(device, &frame_layout));
        let ddgi_view = ddgi.as_ref().map_or_else(|| crate::ddgi::DdgiView::none(device), |ddgi| ddgi.view.clone());
        let grass = Grass::new(device, &frame_layout, &shadows.caster_layout, HDR_FORMAT, DEPTH_FORMAT, wgpu::TextureFormat::Depth32Float, LIT_DEPTH_BIAS);
        let fog = Fog::new(device, &frame_layout, HDR_FORMAT);
        let [b1, b2, b3, b4, b16, b17, b18, b23, b24, b26] = shadows.bind_entries();
        let light_maps = [blank_light_map(device, wgpu::TextureFormat::Rgba16Float), blank_light_map(device, wgpu::TextureFormat::Rgba8Unorm)];
        let ripples = crate::ripples::Ripples::new(device);
        let light_rects = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("light-rects"),
            size: (crate::model::MAX_LIGHT_RECTS * std::mem::size_of::<LightRect>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let frame_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("frame-bg"),
            layout: &frame_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: frame_buffer.as_entire_binding() },
                b1,
                b2,
                b3,
                b4,
                b16,
                b17,
                b18,
                b23,
                b24,
                b26,
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&materials.defaults.white.view) },
                wgpu::BindGroupEntry { binding: 25, resource: wgpu::BindingResource::TextureView(&materials.defaults.white.view) },
                wgpu::BindGroupEntry { binding: 6, resource: lamps_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: cubes_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&cube_view) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::Sampler(&cube_sampler) },
                wgpu::BindGroupEntry { binding: 10, resource: wgpu::BindingResource::TextureView(&bounce.black) },
                wgpu::BindGroupEntry { binding: 11, resource: ddgi_view.grid.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 12, resource: wgpu::BindingResource::TextureView(&ddgi_view.irradiance) },
                wgpu::BindGroupEntry { binding: 13, resource: wgpu::BindingResource::TextureView(&ddgi_view.distance) },
                wgpu::BindGroupEntry { binding: 14, resource: wgpu::BindingResource::Sampler(&ddgi_view.sampler) },
                wgpu::BindGroupEntry { binding: 15, resource: cube_grid.buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 19, resource: wgpu::BindingResource::TextureView(&light_maps[0]) },
                wgpu::BindGroupEntry { binding: 20, resource: wgpu::BindingResource::TextureView(&light_maps[1]) },
                wgpu::BindGroupEntry { binding: 21, resource: light_rects.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 22, resource: ripples.wet.as_entire_binding() },
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("model-shader"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("shaders/frame.wgsl"),
                    include_str!("shaders/atmosphere.wgsl"),
                    include_str!("shaders/shadow_common.wgsl"),
                    include_str!("shaders/ddgi_common.wgsl"),
                    include_str!("shaders/ddgi_lit.wgsl"),
                    include_str!("shaders/rt_reflect_none.wgsl"),
                    include_str!("shaders/guides.wgsl"),
                    include_str!("shaders/model.wgsl")
                )
                .into(),
            ),
        });
        // The same, sending rays for what surfaces mirror.
        let textured = crate::rt::textured(device);
        // (Its groups in another order: the rays' world and maps 1, set once
        // a pass, and the material 3, set at every draw; see
        // `model::MATERIAL_GROUP`.)
        let shader_rays = textured.then(|| {
            let source = concat!(
                include_str!("shaders/rt_reflect.wgsl"),
                include_str!("shaders/ray_cut.wgsl"),
                include_str!("shaders/frame.wgsl"),
                include_str!("shaders/atmosphere.wgsl"),
                include_str!("shaders/shadow_common.wgsl"),
                include_str!("shaders/ddgi_common.wgsl"),
                include_str!("shaders/ddgi_lit.wgsl"),
                include_str!("shaders/guides.wgsl"),
                include_str!("shaders/model.wgsl")
            )
            .replace("@group(1)", "@group(9)")
            .replace("@group(3)", "@group(1)")
            .replace("@group(9)", "@group(3)");
            device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("model-rays-shader"), source: wgpu::ShaderSource::Wgsl(source.into()) })
        });
        let shader_ssr = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("model-ssr-shader"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("shaders/ssr_reflect.wgsl"),
                    include_str!("shaders/frame.wgsl"),
                    include_str!("shaders/atmosphere.wgsl"),
                    include_str!("shaders/shadow_common.wgsl"),
                    include_str!("shaders/ddgi_common.wgsl"),
                    include_str!("shaders/ddgi_lit.wgsl"),
                    include_str!("shaders/guides.wgsl"),
                    include_str!("shaders/model.wgsl")
                )
                .into(),
            ),
        });
        let ssr_bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ssr-bgl"),
            entries: &[
                texture_entry(0, true),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let hit_layout = textured.then(|| crate::rt::hit_layout(device));
        let rays_layout = hit_layout.as_ref().map(|hit| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("model-rays-layout"),
                bind_group_layouts: &[Some(&frame_layout), Some(hit), None, Some(material_layout)],
                immediate_size: crate::model::LIGHT_IMMEDIATES,
            })
        });
        let skinned_rays_layout = hit_layout.as_ref().map(|hit| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("model-skinned-rays-layout"),
                bind_group_layouts: &[Some(&frame_layout), Some(hit), Some(&materials.bones_layout), Some(material_layout)],
                immediate_size: crate::model::LIGHT_IMMEDIATES,
            })
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("model-layout"),
            bind_group_layouts: &[Some(&frame_layout), Some(material_layout)],
            immediate_size: crate::model::LIGHT_IMMEDIATES,
        });
        let skinned_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("model-skinned-layout"),
            bind_group_layouts: &[Some(&frame_layout), Some(material_layout), Some(&materials.bones_layout)],
            immediate_size: crate::model::LIGHT_IMMEDIATES,
        });
        // The lit pass writes colour, and motion beside it (the sky too).
        let hdr_target = lit_targets(Stage::Lit, false);
        // Water reads copies of the picture and its depth (group 2).
        let water_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("water-bgl"),
            entries: &[
                texture_entry(1, true),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                // The ripples' level grid, state and place (ripples.rs).
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 6,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        // (Every pipeline of model.wgsl's has room for the lit pass's
        // immediates, read or not.)
        let pipeline_layout = |label, groups: &[Option<&wgpu::BindGroupLayout>]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: groups, immediate_size: crate::model::LIGHT_IMMEDIATES })
        };
        let lit_kit = LitKit {
            device: device.clone(),
            shader,
            shader_rays,
            layout,
            skinned_layout,
            bare_layout: pipeline_layout("model-bare-layout", &[Some(&frame_layout)]),
            rays_layout,
            skinned_rays_layout,
            water_layout: pipeline_layout("water-layout", &[Some(&frame_layout), Some(material_layout), Some(&water_layout)]),
            water_rays_layout: hit_layout.as_ref().map(|hit| pipeline_layout("water-rays-layout", &[Some(&frame_layout), Some(hit), Some(&water_layout), Some(material_layout)])),
            shader_ssr,
            ssr_layout: pipeline_layout("model-ssr-layout", &[Some(&frame_layout), Some(material_layout), None, Some(&ssr_bind_layout)]),
            skinned_ssr_layout: pipeline_layout("model-skinned-ssr-layout", &[Some(&frame_layout), Some(material_layout), Some(&materials.bones_layout), Some(&ssr_bind_layout)]),
            water_ssr_layout: pipeline_layout("water-ssr-layout", &[Some(&frame_layout), Some(material_layout), Some(&water_layout), Some(&ssr_bind_layout)]),
        };
        let depth_pipeline = |label: &str, skinned: bool, stage: Stage| model_pipeline(&lit_kit, label, skinned, stage, Mirror::None, false);
        let depth = ModelPipelines {
            opaque: depth_pipeline("model-depth-opaque", false, Stage::Depth { cutout: false }),
            alpha_test: depth_pipeline("model-depth-alpha-test", false, Stage::Depth { cutout: true }),
            opaque_skinned: depth_pipeline("model-depth-opaque-skinned", true, Stage::Depth { cutout: false }),
            alpha_test_skinned: depth_pipeline("model-depth-alpha-test-skinned", true, Stage::Depth { cutout: true }),
        };
        let dissolve = [depth_pipeline("model-depth-dissolve", false, Stage::Dissolve), depth_pipeline("model-depth-dissolve-skinned", true, Stage::Dissolve)];
        let lit = lit_pipelines(&lit_kit, false);

        let handover_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("handover-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/handover.wgsl").into()),
        });
        let handover_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("handover-bgl"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::FRAGMENT),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                texture_entry(3, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
            ],
        });
        let handover_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("handover-layout"),
            bind_group_layouts: &[Some(&handover_layout)],
            immediate_size: 0,
        });
        let handover_pipeline_of = |label: &str, entry: &str, targets: &[Option<wgpu::ColorTargetState>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                multiview_mask: None,
                label: Some(label),
                layout: Some(&handover_pipeline_layout),
                vertex: wgpu::VertexState { module: &handover_shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState { module: &handover_shader, entry_point: Some(entry), compilation_options: Default::default(), targets }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                cache: None,
            })
        };
        let depth_target = Some(wgpu::ColorTargetState { format: DEPTH_OUTPUT_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL });
        let handover_pipeline = handover_pipeline_of("handover", "fs_main", &[depth_target.clone()]);
        let handover_sun = handover_pipeline_of(
            "handover-sun",
            "fs_with_sun",
            &[depth_target, Some(wgpu::ColorTargetState { format: SUN_OUTPUT_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
        );
        let depth_copy = handover_pipeline_of("depth-copy", "fs_depth", &[Some(wgpu::ColorTargetState { format: DEPTH_COPY_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })]);
        let settle = {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("settle-shader"), source: wgpu::ShaderSource::Wgsl(include_str!("shaders/settle.wgsl").into()) });
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("settle-bgl"),
                entries: &[
                    uniform_entry(0, wgpu::ShaderStages::FRAGMENT),
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                        count: None,
                    },
                    texture_entry(2, false),
                    texture_entry(3, true),
                    texture_entry(4, true),
                    texture_entry(5, true),
                    wgpu::BindGroupLayoutEntry { binding: 6, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                ],
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("settle-layout"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
            let target = |format| Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL });
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                multiview_mask: None,
                label: Some("settle"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[target(HDR_FORMAT), target(HDR_FORMAT), target(COVER_FORMAT)],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                cache: None,
            });
            let uniform = device.create_buffer(&wgpu::BufferDescriptor { label: Some("settle-uniform"), size: 32, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            (pipeline, layout, uniform)
        };
        let fill = {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("fill-shader"), source: wgpu::ShaderSource::Wgsl(include_str!("shaders/fill.wgsl").into()) });
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("fill-bgl"),
                entries: &[
                    texture_entry(0, false),
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                        count: None,
                    },
                    texture_entry(2, false),
                ],
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("fill-layout"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
            let target = |format| Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL });
            let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                multiview_mask: None,
                label: Some("fill"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[target(HDR_FORMAT), target(MOTION_FORMAT)],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                cache: None,
            });
            (pipeline, layout)
        };
        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear-clamp"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let handover_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("handover-uniform"),
            size: 64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let sun_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sun-mask-shader"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(include_str!("shaders/frame.wgsl"), include_str!("shaders/shadow_common.wgsl"), include_str!("shaders/sun_mask.wgsl"), include_str!("shaders/rt_none.wgsl")).into(),
            ),
        });
        let sun_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sun-mask-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                texture_entry(1, false),
                texture_entry(6, false),
                texture_entry(9, false),
            ],
        });
        let sun_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sun-mask-layout"),
            bind_group_layouts: &[Some(&frame_layout), Some(&sun_layout)],
            immediate_size: 0,
        });
        let target = |format| Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL });
        let sun_pipeline = |sun_shader: &wgpu::ShaderModule, sun_pipeline_layout: &wgpu::PipelineLayout, entry: &str, targets: &[Option<wgpu::ColorTargetState>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                multiview_mask: None,
                label: Some(entry),
                layout: Some(sun_pipeline_layout),
                vertex: wgpu::VertexState { module: sun_shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState { module: sun_shader, entry_point: Some(entry), compilation_options: Default::default(), targets }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                cache: None,
            })
        };
        let sun = ["fs_mask", "fs_blur"].map(|entry| sun_pipeline(&sun_shader, &sun_pipeline_layout, entry, &[target(SUN_FORMAT), target(LAMPS_FORMAT)]));
        // With rays, where the device traces them: the same passes, and the
        // still world bound beside the depth.
        let sun_rays = crate::rt::supported(device).then(|| {
            let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("sun-mask-rays-shader"),
                source: wgpu::ShaderSource::Wgsl(
                    concat!(
                        include_str!("shaders/rt_rays.wgsl"),
                        include_str!("shaders/ray_cut.wgsl"),
                        include_str!("shaders/frame.wgsl"),
                        include_str!("shaders/shadow_common.wgsl"),
                        include_str!("shaders/sun_mask.wgsl"),
                        include_str!("shaders/sun_rays_temporal.wgsl")
                    )
                    .into(),
                ),
            });
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("sun-mask-rays-bgl"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                        count: None,
                    },
                    texture_entry(1, false),
                    wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::AccelerationStructure { vertex_return: false }, count: None },
                    wgpu::BindGroupLayoutEntry { binding: 3, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::AccelerationStructure { vertex_return: false }, count: None },
                    wgpu::BindGroupLayoutEntry {
                        binding: 4,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 5,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                        count: None,
                    },
                    texture_entry(6, false),
                    texture_entry(7, false),
                    texture_entry(8, false),
                    texture_entry(9, false),
                    texture_entry(10, false),
                ],
            });
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("sun-mask-rays-layout"),
                bind_group_layouts: &[Some(&frame_layout), Some(&layout)],
                immediate_size: 0,
            });
            // The mask and this frame's rays; the rays added up over frames;
            // the average over each pixel's surface.
            let pipelines = [
                sun_pipeline(&shader, &pipeline_layout, "fs_mask_rays", &[target(SUN_FORMAT), target(RAYS_NOW_FORMAT), target(LAMPS_FORMAT)]),
                sun_pipeline(&shader, &pipeline_layout, "fs_rays_temporal", &[target(RAYS_KEPT_FORMAT), target(LAMPS_FORMAT)]),
                sun_pipeline(&shader, &pipeline_layout, "fs_blur", &[target(SUN_FORMAT), target(LAMPS_FORMAT)]),
            ];
            (pipelines, layout)
        });

        let sky_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sky-shader"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(include_str!("shaders/frame.wgsl"), include_str!("shaders/atmosphere.wgsl"), include_str!("shaders/guides.wgsl"), include_str!("shaders/sky.wgsl")).into(),
            ),
        });
        let sky_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sky-layout"),
            bind_group_layouts: &[Some(&frame_layout)],
            immediate_size: 0,
        });
        let sky_guided_target = lit_targets(Stage::Lit, true);
        let sky_pipeline = |guided: bool| device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            multiview_mask: None,
            label: Some(if guided { "sky-guided" } else { "sky" }),
            layout: Some(&sky_layout),
            vertex: wgpu::VertexState { module: &sky_shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &sky_shader,
                entry_point: Some(if guided { "fs_guided" } else { "fs_main" }),
                compilation_options: Default::default(),
                targets: if guided { &sky_guided_target } else { &hdr_target },
            }),
            primitive: Default::default(),
            // At infinity (depth 0 in reversed-Z): only where nothing was drawn.
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            cache: None,
        });
        let (sky, sky_guided) = (sky_pipeline(false), sky_pipeline(true));

        Renderer {
            output_format,
            frame_buffer,
            lamps_buffer,
            cubes_buffer,
            cube_grid,
            cube_maps,
            cube_view,
            cube_sampler,
            frame_bind,
            frame_layout,
            sun,
            sun_layout,
            sun_rays,
            rays: crate::rt::World::default(),
            grass_rays: None,
            ripples,
            rays_idle: 0,
            materials,
            depth,
            lit,
            guided: None,
            guided_coming: None,
            guided_failed: false,
            lit_kit,
            water_layout,
            ssr_bind_layout,
            dissolve,
            handover: (handover_pipeline, handover_layout, handover_uniform),
            handover_sun,
            depth_output: None,
            fog_output: None,
            sun_output: None,
            sky,
            sky_guided,
            taa: Taa::new(device, output_format, HDR_FORMAT),
            upscalers: Upscalers::new(),
            depth_copy,
            settle,
            fill,
            linear_sampler,
            targets: None,
            temporal: Temporal {
                frame: 0,
                history_read: 0,
                history_valid: false,
                prev_view_rel: Mat4::IDENTITY,
                prev_eye: Vec3::ZERO,
                prev_view_proj: Mat4::IDENTITY,
                prev_time: 0.0,
                smoothing: Smoothing::Off,
            },
            shadows,
            shadow_quality: shadow_settings,
            grass,
            fog,
            bounce,
            ddgi,
            ddgi_view,
            light_maps,
            light_rects,
            exposure: Exposure::new(device),
            stats: FrameStats::default(),
            marks: None,
        }
    }

    /// The sun's visibility as the last frame worked it out, for looking at:
    /// before its blur (`raw`) or after, as the lit pass reads it; its size
    /// and each pixel's red (the share of the sun the maps let through).
    pub fn read_sun_mask(&self, device: &wgpu::Device, queue: &wgpu::Queue, raw: bool) -> Option<(u32, u32, Vec<u8>)> {
        let t = self.targets.as_ref()?;
        let texture = if raw { &t.sun_raw_texture } else { &t.sun_mask_texture };
        let (w, h) = (texture.width(), texture.height());
        let row = (w * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("sun-read-back"), size: (row * h) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).ok()?;
        let mapped = slice.get_mapped_range();
        Some((w, h, (0..h).flat_map(|y| (0..w).map(move |x| (y, x))).map(|(y, x)| mapped[(y * row + x * 4) as usize]).collect()))
    }

    /// Makes the shadow maps over for other settings (another size of map,
    /// say), if they are other than the maps were made for. Costs a moment:
    /// the maps, their pyramids and the casters' pipelines are all made
    /// anew.
    pub fn set_shadows(&mut self, device: &wgpu::Device, settings: ShadowSettings) {
        if self.shadow_quality == settings {
            return;
        }
        self.shadow_quality = settings;
        self.shadows = Shadows::new(device, &self.materials.layout, &self.materials.bones_layout, Some(self.shadows.caster_layout.clone()), settings);
        self.bind_frame_again(device);
    }

    /// Hands the lit pass the game's light maps, `irradiance` (rgba16float)
    /// and `way` (rgba8unorm), arrays of the same size, or (`None`) none.
    /// Each lit draw finds its own in them by the rect it is drawn with
    /// ([`crate::model::Instances::set_light`]).
    pub fn set_light_maps(&mut self, device: &wgpu::Device, maps: Option<(&wgpu::Texture, &wgpu::Texture)>) {
        let array = |texture: &wgpu::Texture| texture.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        self.light_maps = match maps {
            Some((irradiance, way)) => [array(irradiance), array(way)],
            None => [blank_light_map(device, wgpu::TextureFormat::Rgba16Float), blank_light_map(device, wgpu::TextureFormat::Rgba8Unorm)],
        };
        self.bind_frame_again(device);
    }

    /// Makes the frame's bindings over, for something of them made anew.
    fn bind_frame_again(&mut self, device: &wgpu::Device) {
        let [b1, b2, b3, b4, b16, b17, b18, b23, b24, b26] = self.shadows.bind_entries();
        self.frame_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("frame-bg"),
            layout: &self.frame_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.frame_buffer.as_entire_binding() },
                b1,
                b2,
                b3,
                b4,
                b16,
                b17,
                b18,
                b23,
                b24,
                b26,
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&self.materials.defaults.white.view) },
                wgpu::BindGroupEntry { binding: 25, resource: wgpu::BindingResource::TextureView(&self.materials.defaults.white.view) },
                wgpu::BindGroupEntry { binding: 6, resource: self.lamps_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: self.cubes_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&self.cube_view) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::Sampler(&self.cube_sampler) },
                wgpu::BindGroupEntry { binding: 10, resource: wgpu::BindingResource::TextureView(&self.bounce.black) },
                wgpu::BindGroupEntry { binding: 11, resource: self.ddgi_view.grid.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 12, resource: wgpu::BindingResource::TextureView(&self.ddgi_view.irradiance) },
                wgpu::BindGroupEntry { binding: 13, resource: wgpu::BindingResource::TextureView(&self.ddgi_view.distance) },
                wgpu::BindGroupEntry { binding: 14, resource: wgpu::BindingResource::Sampler(&self.ddgi_view.sampler) },
                wgpu::BindGroupEntry { binding: 15, resource: self.cube_grid.buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 19, resource: wgpu::BindingResource::TextureView(&self.light_maps[0]) },
                wgpu::BindGroupEntry { binding: 20, resource: wgpu::BindingResource::TextureView(&self.light_maps[1]) },
                wgpu::BindGroupEntry { binding: 21, resource: self.light_rects.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 22, resource: self.ripples.wet.as_entire_binding() },
            ],
        });
        // The picture's targets hold a bind group with the old maps in it.
        self.targets = None;
        self.temporal.history_valid = false;
    }

    /// Gives the fog the cube map its colour is looked up in by direction
    /// ([`FogSettings::cube`]): six faces of [`crate::fog::FOG_CUBE`]
    /// texels a side, red, green, blue and amount a byte each, linear, in
    /// the order +x, -x, +y, -y, +z, -z.
    pub fn set_fog_cube(&self, queue: &wgpu::Queue, faces: &[u8]) {
        self.fog.set_cube(queue, faces);
    }

    /// How many cube maps the renderer has room for: [`MAX_CUBES`], or as
    /// many as the device has layers for.
    pub fn cube_room(&self) -> u32 {
        self.cube_maps.depth_or_array_layers() / 6
    }

    /// Gives the renderer one of the place's cube maps, the `which`th
    /// ([`Scene::cubes`] say where each belongs): [`CUBE_BYTES`] bytes, its
    /// six sides in the order +x, -x, +y, -y, +z, -z, each side's
    /// [`CUBE_LEVELS`] levels from the widest ([`CUBE_SIDE`] texels a side)
    /// down, each texel four 16-bit floats, linear.
    pub fn set_cube(&self, queue: &wgpu::Queue, which: u32, texels: &[u8]) {
        if which >= self.cube_room() || texels.len() != CUBE_BYTES {
            return;
        }
        let mut at = 0;
        for side in 0..6 {
            for level in 0..CUBE_LEVELS {
                let wide = CUBE_SIDE >> level;
                let bytes = (wide * wide * 8) as usize;
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo { texture: &self.cube_maps, mip_level: level, origin: wgpu::Origin3d { x: 0, y: 0, z: which * 6 + side }, aspect: wgpu::TextureAspect::All },
                    &texels[at..at + bytes],
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(wide * 8), rows_per_image: Some(wide) },
                    wgpu::Extent3d { width: wide, height: wide, depth_or_array_layers: 1 },
                );
                at += bytes;
            }
        }
    }

    /// Drop the TAA history and snap exposure (a camera cut, a new scene).
    pub fn reset_history(&mut self) {
        self.temporal.history_valid = false;
        self.exposure.invalidate();
    }

    /// Makes the frame's targets for drawing at `size` and showing at
    /// `output_size`, with an upscaler between or not, if they aren't so.
    /// `settling`: the frame is handed to a reader anti-aliased (see
    /// [`Settled`]).
    /// Whether the lit pass's pipelines that write DLSS Ray
    /// Reconstruction's guides are there; set about making them, on a
    /// thread of their own, if not.
    fn guided_ready(&mut self) -> bool {
        if self.guided.is_some() {
            return true;
        }
        if self.guided_failed {
            return false;
        }
        match self.guided_coming.take() {
            Some(coming) if coming.is_finished() => match coming.join() {
                Ok(made) => {
                    self.guided = Some(made);
                    return true;
                }
                Err(_) => self.guided_failed = true,
            },
            Some(coming) => self.guided_coming = Some(coming),
            None => {
                let kit = self.lit_kit.clone();
                self.guided_coming = std::thread::Builder::new().name("guided-pipelines".into()).spawn(move || lit_pipelines(&kit, true)).ok();
                self.guided_failed = self.guided_coming.is_none();
            }
        }
        false
    }

    /// Makes the lit pass's pipelines that write DLSS Ray Reconstruction's
    /// guides now, if they aren't yet (where a frame mustn't go without).
    pub fn wait_for_guides(&mut self) {
        if !self.guided_ready() {
            if let Some(coming) = self.guided_coming.take() {
                match coming.join() {
                    Ok(made) => self.guided = Some(made),
                    Err(_) => self.guided_failed = true,
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_targets(&mut self, device: &wgpu::Device, size: (u32, u32), output_size: (u32, u32), upscaling: bool, settling: bool, guiding: bool, full_light: bool) {
        if self.targets.as_ref().is_some_and(|t| t.size == size && t.output_size == output_size && t.upscaling == upscaling && t.settled.is_some() == settling && t.guides.is_some() == guiding && t.full_light == full_light) {
            return;
        }
        let extent = wgpu::Extent3d { width: size.0.max(1), height: size.1.max(1), depth_or_array_layers: 1 };
        let texture = |label, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        use wgpu::TextureUsages as U;
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let scene = texture("hdr-scene", HDR_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_SRC | U::COPY_DST);
        let motion_texture = texture("motion", MOTION_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_SRC | U::COPY_DST);
        let prev_motion_texture = texture("motion-prev", MOTION_FORMAT, U::TEXTURE_BINDING | U::COPY_DST);
        let depth_copy = upscaling.then(|| {
            let copy = texture("depth-copy", DEPTH_COPY_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING);
            let copy_view = view(&copy);
            (copy, copy_view)
        });
        let reactive = upscaling.then(|| {
            let mask = texture("fsr-reactive", taa::REACTIVE_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING);
            let mask_view = view(&mask);
            (mask, mask_view)
        });
        let fog_small = settling.then(|| view(&texture("fog-small", HDR_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING)));
        let guides = guiding.then(|| {
            let labels = ["guide-diffuse", "guide-specular", "guide-normals", "guide-hit"];
            std::array::from_fn(|at| {
                let guide = texture(labels[at], GUIDE_FORMATS[at], U::RENDER_ATTACHMENT | U::TEXTURE_BINDING);
                let guide_view = view(&guide);
                (guide, guide_view)
            })
        });
        let settled = settling.then(|| {
            let at_output = |label, format| {
                view(&device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: output_size.0.max(1), height: output_size.1.max(1), depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: U::RENDER_ATTACHMENT | U::TEXTURE_BINDING,
                    view_formats: &[],
                }))
            };
            Settled {
                cover: [0, 1].map(|_| at_output("cover", COVER_FORMAT)),
                fog: [0, 1].map(|_| at_output("fog-kept", HDR_FORMAT)),
                now: std::cell::Cell::new(0),
            }
        });
        let upscaled = upscaling.then(|| {
            let upscaled = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("upscaled"),
                size: wgpu::Extent3d { width: output_size.0.max(1), height: output_size.1.max(1), depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: HDR_FORMAT,
                usage: U::STORAGE_BINDING | U::TEXTURE_BINDING,
                view_formats: &[],
            });
            let upscaled_view = view(&upscaled);
            (upscaled, upscaled_view)
        });
        let depth_texture = texture("depth", DEPTH_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_SRC);
        let prev_depth_texture = texture("depth-prev", DEPTH_FORMAT, U::TEXTURE_BINDING | U::COPY_DST);
        let history = [0, 1].map(|_| view(&texture("taa-history", HDR_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING)));
        let depth = view(&depth_texture);
        let sun_raw_texture = texture("sun-raw", SUN_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_SRC);
        let sun_raw = view(&sun_raw_texture);
        // The sun's visibility, and the frame before's (copied from it once
        // a frame), which it keeps some of.
        let sun_mask_texture = texture("sun-mask", SUN_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_SRC);
        let sun_history_texture = texture("sun-history", SUN_FORMAT, U::TEXTURE_BINDING | U::COPY_DST);
        let (sun_mask, sun_history) = (view(&sun_mask_texture), view(&sun_history_texture));
        let rays_now = view(&texture("sun-rays-now", RAYS_NOW_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING));
        let rays_kept = [0, 1].map(|_| view(&texture("sun-rays-kept", RAYS_KEPT_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING)));
        let lamps_now = view(&texture("lamps-now", LAMPS_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING));
        let lamps_kept = [0, 1].map(|_| view(&texture("lamps-kept", LAMPS_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING)));
        let lamp_mask = view(&texture("lamp-mask", LAMPS_FORMAT, U::RENDER_ATTACHMENT | U::TEXTURE_BINDING));
        let sun_bind = |label, mask: &wgpu::TextureView, lamps: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &self.sun_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&depth) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(mask) },
                    wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(&sun_history) },
                    wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::TextureView(lamps) },
                ],
            })
        };
        let sun_binds = [sun_bind("sun-mask-bg", &self.materials.defaults.white.view, &self.materials.defaults.white.view), sun_bind("sun-blur-bg", &sun_raw, &lamps_now)];
        let bounce = self.bounce.targets(device, size, &depth, full_light);
        let screen = self.ddgi.as_ref().map(|ddgi| ddgi.screen_targets(device, size, &depth, &bounce.light, full_light));
        let [b1, b2, b3, b4, b16, b17, b18, b23, b24, b26] = self.shadows.bind_entries();
        let lit_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("frame-lit-bg"),
            layout: &self.frame_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.frame_buffer.as_entire_binding() },
                b1,
                b2,
                b3,
                b4,
                b16,
                b17,
                b18,
                b23,
                b24,
                b26,
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&sun_mask) },
                wgpu::BindGroupEntry { binding: 25, resource: wgpu::BindingResource::TextureView(&lamp_mask) },
                wgpu::BindGroupEntry { binding: 6, resource: self.lamps_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 7, resource: self.cubes_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(&self.cube_view) },
                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::Sampler(&self.cube_sampler) },
                wgpu::BindGroupEntry { binding: 10, resource: wgpu::BindingResource::TextureView(&bounce.light) },
                wgpu::BindGroupEntry { binding: 11, resource: self.ddgi_view.grid.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 12, resource: wgpu::BindingResource::TextureView(&self.ddgi_view.irradiance) },
                wgpu::BindGroupEntry { binding: 13, resource: wgpu::BindingResource::TextureView(&self.ddgi_view.distance) },
                wgpu::BindGroupEntry { binding: 14, resource: wgpu::BindingResource::Sampler(&self.ddgi_view.sampler) },
                wgpu::BindGroupEntry { binding: 15, resource: self.cube_grid.buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 19, resource: wgpu::BindingResource::TextureView(&self.light_maps[0]) },
                wgpu::BindGroupEntry { binding: 20, resource: wgpu::BindingResource::TextureView(&self.light_maps[1]) },
                wgpu::BindGroupEntry { binding: 21, resource: self.light_rects.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 22, resource: self.ripples.wet.as_entire_binding() },
            ],
        });
        let fog = self.fog.targets(device, size, &depth);
        let copied = |label, format| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
        };
        let (ssr_scene, ssr_depth) = (copied("ssr-scene", HDR_FORMAT), copied("ssr-depth", DEPTH_FORMAT));
        let ssr_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ssr-bg"),
            layout: &self.ssr_bind_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&ssr_scene.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&ssr_depth.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.linear_sampler) },
            ],
        });
        self.targets = Some(Targets {
            ssr_scene,
            ssr_depth,
            ssr_bind,
            full_light,
            bounce,
            screen,
            fog,
            size,
            sun_raw,
            sun_raw_texture,
            sun_mask,
            sun_mask_texture,
            sun_history_texture,
            sun_history,
            sun_history_valid: std::cell::Cell::new(false),
            rays_now,
            rays_kept,
            lamps_now,
            lamps_kept,
            lamp_mask,
            rays_kept_now: std::cell::Cell::new(0),
            rays_kept_valid: std::cell::Cell::new(false),
            sun_binds,
            lit_bind,
            output_size,
            upscaling,
            motion: view(&motion_texture),
            prev_motion: view(&prev_motion_texture),
            motion_texture,
            prev_motion_texture,
            depth_copy,
            upscaled,
            reactive,
            guides,
            under_water: std::cell::OnceCell::new(),
            filled: std::cell::OnceCell::new(),
            fog_small,
            settled,
            scene: view(&scene),
            scene_texture: scene,
            depth,
            prev_depth: view(&prev_depth_texture),
            depth_texture,
            prev_depth_texture,
            history,
        });
        self.temporal.history_valid = false;
    }

    #[allow(clippy::too_many_arguments)]
    /// Whose stirs of [`FrameParams::water`] were in water lately, and the
    /// water's height where each was (a few frames old; far below anything
    /// where no water was seen).
    pub fn water_found(&self) -> &[(u32, f32)] {
        self.ripples.found()
    }

    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        output: &wgpu::TextureView,
        size: (u32, u32),
        params: &FrameParams,
        scene: &[(&GpuModel, &Instances)],
    ) {
        self.render_with_casters(device, queue, encoder, output, size, params, scene, scene)
    }

    /// [`Renderer::render`] with the shadow casters given separately from
    /// what the camera sees: for a scene whose two lists aren't the same
    /// (each [`Instances`] can be in only one of them).
    #[allow(clippy::too_many_arguments)]
    pub fn render_with_casters(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        output: &wgpu::TextureView,
        size: (u32, u32),
        params: &FrameParams,
        scene: &[(&GpuModel, &Instances)],
        casters: &[(&GpuModel, &Instances)],
    ) {
        self.render_scene(device, queue, encoder, output, size, params, &Scene { seen: scene, cast: casters, ..Default::default() })
    }

    /// Draws one frame of `scene` into `output`.
    #[allow(clippy::too_many_arguments)]
    pub fn render_scene(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        output: &wgpu::TextureView,
        size: (u32, u32),
        params: &FrameParams,
        all: &Scene,
    ) {
        let scene = all.seen;
        // (Cut into parts finished on threads side by side, the frame's
        // commands took no less time to finish: 2.8 ms against 3.0, each part
        // slower beside the others, and submitting them twice as long, in the
        // game, 2026-11-04. So the frame is one command buffer.)
        let mut parts: Vec<wgpu::CommandEncoder> = Vec::new();
        // How the picture is smoothed here, and the size it is drawn at:
        // smaller than it is shown where an upscaler makes the one from
        // the other.
        // (DLSS Ray Reconstruction wants the lit pass's guides, whose
        // pipelines are made the first time: DLSS's own until they are.)
        let wanted = match params.smoothing {
            Smoothing::DlssRr(scale) if !self.guided_ready() => Smoothing::Dlss(scale),
            other => other,
        };
        let (smoothing, render) = self.upscalers.resolve(device, wanted, size);
        self.upscalers.tidy();
        let (output_size, size) = (size, render);
        let upscaling = smoothing.upscaler();
        let guiding = matches!(smoothing, Smoothing::DlssRr(_));
        // Handed to a reader anti-aliased: behind our picture is black, and
        // what the reader is given beside it is settled over frames.
        let settling = smoothing.temporal() && matches!(params.present, Present::Scene { .. }) && self.fog_output.is_some() && self.depth_output.is_some();
        // Path tracing at medium and high: a path from every pixel, not
        // one from each 2x2 (which is what lets Ray Reconstruction take
        // them as they come: noise of each pixel's own).
        let full_light = params.gi_rays && params.gi_path > 0 && params.gi_quality >= 1;
        self.ensure_targets(device, size, output_size, upscaling, settling, guiding, full_light);
        if smoothing != self.temporal.smoothing {
            self.temporal.history_valid = false;
        }
        let sky = &params.sky;
        let t = &self.temporal;
        let jitter = match smoothing {
            Smoothing::Off => [0.0; 2],
            Smoothing::Taa => taa::JITTER[t.frame as usize % taa::JITTER.len()],
            _ => upscale::jitter(t.frame, output_size.0 as f32 / size.0.max(1) as f32, if guiding { 32 } else { 8 }),
        };
        // How far the jitter moves the picture, in pixels, x right and y
        // down: the projection takes it in its z column (`taa::jittered`).
        let shift = [-jitter[0], jitter[1]];
        let projection = taa::jittered(params.projection, jitter, size);
        // The sky and TAA work camera-relative: rotation only.
        let view_rot = Mat4::from_mat3(Mat3::from_mat4(params.view));
        let inv_view_rel = (projection * view_rot).inverse();

        // Textures are read as sharp as the output's pixels need, not the
        // smaller picture's; and sharper still where frames are added up,
        // each of which sees another part of a texel (NVIDIA's and AMD's -1
        // for theirs; half that for ours, whose history keeps less).
        let mip_bias = (size.0 as f32 / output_size.0.max(1) as f32).log2().min(0.0)
            + match smoothing {
                Smoothing::Off => 0.0,
                Smoothing::Taa => -0.5,
                _ => -1.0,
            };
        // Every few frames, which mips of the streamed textures this reads.
        if t.frame % 4 == 0 {
            let posed: Vec<&GpuModel> = all.posed.iter().map(|(model, _)| *model).collect();
            crate::gpu::at("planning the textures");
            if crate::stream::plan(all.seen, &posed, params.camera_pos, crate::stream::sharpness(size.1, &params.projection, mip_bias)) {
                self.materials.streamer.settle(&self.materials.textures);
            }
        }

        let shadow_light = (sky.shadow_strength > 0.0).then_some(sky.light_dir);
        let v4 = |v: Vec3, w: f32| [v.x, v.y, v.z, w];
        let frame = FrameUniform {
            view_proj: (projection * params.view).to_cols_array_2d(),
            inv_view_rot: inv_view_rel.to_cols_array_2d(),
            camera_pos: v4(params.camera_pos, 1.0),
            sun_dir: v4(sky.sun_dir.normalize(), sky.sun_radius_rad),
            light_dir: v4(sky.light_dir.normalize(), 0.0),
            light: v4(sky.light_color, sky.ambient),
            sky: [sky.sky_luminance, sky.sun_illuminance, sky.day, sky.pre_exposure],
            // With the air walked, no surface fades by itself.
            options: [params.debug as u32 as f32, if params.fog.drawn() { 0.0 } else { params.fog_density }, (params.depth_first && shadow_light.is_some()) as u32 as f32, params.time],
            ambient: params.surroundings.unwrap_or_default(),
            ambient_on: {
                let cubes = if all.cubes.is_empty() { [0.0; 2] } else { params.cube_light.map(|v| v.max(0.0)) };
                // w: the bounced-light target holds the light in the shade,
                // from rays (ray-traced global illumination).
                let screen_gi = params.gi_rays && params.gi.0 > 0 && params.depth_first && shadow_light.is_some() && self.ddgi.is_some();
                [params.surroundings.is_some() as u32 as f32, cubes[1], cubes[0], screen_gi as u32 as f32]
            },
            leaves: params.leaves,
            prev_view_rel: self.temporal.prev_view_rel.to_cols_array_2d(),
            prev_eye: {
                let e = self.temporal.prev_eye;
                let valid = self.targets.as_ref().is_some_and(|targets| targets.sun_history_valid.get());
                [e.x, e.y, e.z, valid as u32 as f32]
            },
            // w: what of the lit pass to leave out, for timing (`SKIP`).
            // y: whether the frame before added up rays towards the sun
            // (sun_rays_temporal.wgsl); z: whether the shadow maps' kernels
            // turn each frame, to be added up over frames.
            counter: [
                (self.temporal.frame % 4096) as f32,
                self.targets.as_ref().is_some_and(|targets| targets.rays_kept_valid.get()) as u32 as f32,
                smoothing.temporal() as u32 as f32,
                SKIP.load(std::sync::atomic::Ordering::Relaxed) as f32,
            ],
            prev_view_proj: self.temporal.prev_view_proj.to_cols_array_2d(),
            jitter: [shift[0], shift[1], size.0 as f32, size.1 as f32],
            // (z: the mip bias, above.)
            before: [self.temporal.prev_time, self.temporal.history_valid as u32 as f32, mip_bias, settling as u32 as f32],
            reflect: [0.0; 4],
            // y: whether DLSS Ray Reconstruction denoises this frame: ours
            // then keep fewer frames of the rays' light (`denoised_after`);
            // z: whether it takes the rays' light as it comes, a path from
            // every pixel (`raw_light`); w: whether it is path traced
            // (`paths`).
            light_map: [params.light_map.max(0.0), guiding as u32 as f32, (guiding && full_light) as u32 as f32, (params.gi_rays && params.gi_path > 0) as u32 as f32],
        };
        queue.write_buffer(&self.frame_buffer, 0, bytemuck::bytes_of(&frame));
        // Where what the camera sees finds its light in the light maps.
        let mut rects: Vec<LightRect> = Vec::new();
        for (_, instances) in all.seen {
            instances.place_light(&mut rects);
        }
        if !rects.is_empty() {
            queue.write_buffer(&self.light_rects, 0, bytemuck::cast_slice(&rects));
        }
        let room = self.cube_room() as f32;
        let mut cubes = CubesUniform { count: [0.0; 4], grid: [0.0; 4], all: [[0.0; 16]; MAX_CUBES] };
        let mut boxes = 0;
        for cube in all.cubes.iter().filter(|cube| cube[15] >= 0.0 && cube[15] < room).take(MAX_CUBES) {
            cubes.all[boxes] = *cube;
            boxes += 1;
        }
        cubes.count[0] = boxes as f32;
        cubes.grid = self.cube_grid.about(params.camera_pos);
        queue.write_buffer(&self.cubes_buffer, 0, bytemuck::bytes_of(&cubes));
        self.cube_grid.build(encoder, &cubes);
        let lit = all.lamps.len().min(MAX_LAMPS);
        let spots = all.spots.len().min(MAX_SPOTS);
        let mut lamps = LampsUniform { count: [lit as f32, spots as f32, 0.0, 0.0], all: [[0.0; 8]; MAX_LAMPS], spots: [[0.0; 16]; MAX_SPOTS] };
        lamps.all[..lit].copy_from_slice(&all.lamps[..lit]);
        lamps.spots[..spots].copy_from_slice(&all.spots[..spots]);
        queue.write_buffer(&self.lamps_buffer, 0, bytemuck::bytes_of(&lamps));

        // The shadow filter's kernel rotates per frame only when TAA is there
        // to integrate it; otherwise a still dither is the better failure.
        let shadow_frame = if smoothing.temporal() { t.frame % 64 } else { 0 };
        // A pixel's width a metre off, from the projection's own scale.
        let pixel = 2.0 / (params.projection.y_axis.y.abs().max(1e-6) * size.1.max(1) as f32);
        // (Where the camera was: a blade turns to face it.)
        let before = if self.temporal.history_valid { (self.temporal.prev_eye, self.temporal.prev_time) } else { (params.camera_pos, params.time) };
        // (The ripples run on our animation's own time, which stands still
        // while the game's world is paused.)
        let world_dt = params.time - before.1;
        let world_dt = if (0.0..0.5).contains(&world_dt) { world_dt } else { params.dt };
        self.ripples.update(queue, encoder, &params.water, params.camera_pos, world_dt, params.time);
        self.grass.begin(queue, encoder, params.grass, params.camera_pos, params.time, before, pixel, self.shadows.settings.map_size);
        // Rays, where they are asked for and can be had: the still world
        // is brought up to this frame first.
        let mark = |encoder: &mut wgpu::CommandEncoder, which: u32| {
            if let Some((set, first)) = &self.marks {
                encoder.write_timestamp(set, first + which);
            }
        };
        let mut occlusion = params.occlusion;
        let wants_rays = params.depth_first && shadow_light.is_some() && self.sun_rays.is_some() && occlusion.sun_rays + occlusion.near_rays > 0;
        // (Whether there is anything to trace into yet or not, the frame
        // is drawn as one with rays: the nearest shadow maps are of other
        // things with rays than without, and a frame of the one among
        // frames of the other is a flicker.)
        // The light probes trace into the same world.
        let wants_gi = params.depth_first && shadow_light.is_some() && self.ddgi.is_some() && params.gi.0 > 0;
        // And what surfaces mirror.
        let wants_reflect = params.reflections.is_some() && !params.screen_reflections && self.lit.rays.is_some();
        // And paths of light, where the global illumination's rays are
        // traced as such.
        let wants_path = wants_gi && params.gi_rays && params.gi_path > 0;
        // And the lamps' shadows: by rays where the sun's are, else from
        // maps of their own (lamp_shadow.rs); with the sun or without
        // (indoors, where lamps are most of the light).
        let lamps_on = params.depth_first && lit + spots > 0 && self.shadows.settings.enabled && crate::lamp_shadow::enabled();
        let lamps_rays = lamps_on && self.sun_rays.is_some() && occlusion.sun_rays > 0;
        let world = (wants_rays || wants_gi || wants_reflect || lamps_rays) && {
            // The grass, where asked, grown for rays first.
            let grass = match (params.grass.rays && crate::rt::supported(device), &mut self.grass_rays) {
                (true, slot) => slot.get_or_insert_with(|| crate::grass::GrassRays::new(device, &self.grass)).update(device, queue, encoder, &self.grass, all.grass, params.camera_pos),
                (false, _) => None,
            };
            crate::gpu::at("the ray world");
            self.rays.update(device, queue, encoder, &[all.cast, all.fleeting], all.poses.map(|poses| (poses, all.posed)), params.camera_pos, grass);
            crate::gpu::at("after the ray world");
            self.rays.tlas().is_some()
        };
        mark(encoder, 0);
        let traced = wants_rays && world;
        let lamps_traced = lamps_rays && world;
        let lamps_mapped = lamps_on && !lamps_rays;
        let lamps_shadowed = lamps_traced || lamps_mapped;
        // The lamps' flags (`lamps.count`): z, their light reaching each
        // pixel is in `lamp_mask` this frame; w, the mask passes are drawn
        // for them alone, with no sun (sun_mask.wgsl).
        queue.write_buffer(&self.lamps_buffer, 8, bytemuck::cast_slice(&[lamps_shadowed as u32 as f32, (lamps_shadowed && shadow_light.is_none()) as u32 as f32]));
        let probed = wants_gi && world && self.rays.colours().is_some() && self.rays.tri_colours().is_some() && self.rays.surfaces().is_some();
        self.stats.gi = match (params.gi.0 > 0, self.ddgi.is_some(), probed) {
            (false, ..) => 0,
            (true, false, _) => 1,
            (true, true, false) => 2,
            (true, true, true) => 3,
        };
        if let (true, Some(ddgi), Some((still, bent)), Some((still_colours, bent_colours)), Some(triangles), Some(surfaces)) = (probed, self.ddgi.as_mut(), self.rays.tlas(), self.rays.colours(), self.rays.tri_colours(), self.rays.surfaces()) {
            ddgi.grass(queue, params.camera_pos, if params.grass.density > 0.0 { all.grass } else { &[] });
            crate::gpu::at("the light probes");
            ddgi.update(device, queue, encoder, (still, bent, still_colours, bent_colours, triangles, surfaces), params.camera_pos, params.gi_quality, params.gi.1, shadow_light, params.sky.light_color, &self.frame_bind);
        } else if let Some(ddgi) = &self.ddgi {
            ddgi.off(queue, params.camera_pos);
        }
        mark(encoder, 1);
        self.rays_idle = if wants_rays || wants_gi || wants_reflect { 0 } else { self.rays_idle.saturating_add(1) };
        // What the rays for what surfaces mirror see (and paths), once
        // there is a world.
        crate::gpu::at("the rays' hit maps");
        let hits = if (wants_reflect || wants_path) && world { self.rays.hit_bind(device, self.materials.defaults.white.color_view()).cloned() } else { None };
        crate::gpu::at("after the hit maps");
        let reflecting = hits.clone().filter(|_| wants_reflect);
        // Or from the screen, which needs this frame's depth first.
        let screening = params.screen_reflections && params.reflections.is_some() && params.depth_first;
        let reflecting = reflecting.filter(|_| !screening);
        // w: how wide a pixel is, in radians, as textures are read (what a
        // ray's footprint on what it meets grows by, a metre on).
        let spread = 2.0 / (size.1 as f32 * params.projection.y_axis.y.abs().max(1e-3)) * mip_bias.exp2();
        let reflect = match (params.reflections, &reflecting) {
            (Some([rough, reach]), Some(_)) => [1.0, rough, reach, spread],
            (Some([rough, reach]), None) if screening => [1.0, rough, reach, 0.0],
            _ => [0.0; 4],
        };
        queue.write_buffer(&self.frame_buffer, std::mem::offset_of!(FrameUniform, reflect) as u64, bytemuck::cast_slice(&reflect));
        if self.rays_idle == 180 {
            self.rays = crate::rt::World::default();
        }
        if !traced {
            (occlusion.sun_rays, occlusion.near_rays) = (0, 0);
        }
        self.stats.traced = if traced { self.rays.instances + (self.rays.moving > 0) as u32 } else { 0 };
        self.shadows.filtered = params.shadow_filter;
        crate::gpu::at("the shadow maps");
        self.stats.shadow_instances = self.shadows.render(queue, encoder, shadow_light, params.shadow_focus, shadow_frame, all, &self.grass, occlusion, params.camera_pos);
        self.shadows.render_lamps(queue, encoder, all, params.shadow_focus, lamps_mapped);
        crate::gpu::at("the passes after the shadow maps");
        mark(encoder, 2);
        // The probes' light has the sun's bounce in it already.
        let bouncing = params.bounce.0 > 0 && params.depth_first && shadow_light.is_some() && !(params.gi.0 > 0 && self.ddgi.is_some());
        if let Some(sun) = shadow_light.filter(|_| bouncing) {
            self.bounce.update(queue, encoder, all, params.camera_pos, sun);
        }
        self.stats.cascades_baked = self.shadows.baked_last_frame;
        mark(encoder, 3);
        crate::gpu::at("culling for the camera");
        let camera = Frustum::from_matrix(params.projection * params.view, false);
        self.stats.camera_instances =
            scene.iter().map(|(model, instances)| instances.cull(queue, model, CAMERA_VIEW, DrawList::Main, &camera)).sum();
        self.stats.grass_patches = self.grass.cull(queue, all.grass, CAMERA_VIEW, &camera, Some(params.camera_pos));

        let targets = self.targets.as_ref().unwrap();
        crate::gpu::at("the depth pre-pass");
        if params.depth_first {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some("depth"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &targets.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_bind_group(0, &self.frame_bind, &[]);
            draw_models(&mut pass, &self.depth, all, Some(&self.dissolve));
            self.grass.draw(&mut pass, GrassPass::Depth, all.grass, CAMERA_VIEW, 1.0);
            drop(pass);
            if screening {
                let whole = wgpu::Extent3d { width: size.0.max(1), height: size.1.max(1), depth_or_array_layers: 1 };
                encoder.copy_texture_to_texture(targets.depth_texture.as_image_copy(), targets.ssr_depth.as_image_copy(), whole);
            }
        }
        mark(encoder, 4);
        crate::gpu::at("the sun's visibility");
        // With the depth down, the sun's visibility: worked out once a
        // pixel, then averaged over each pixel's own surface.
        if params.depth_first && (shadow_light.is_some() || lamps_shadowed) {
            // With rays, the passes that send them, and the still world
            // beside what each reads.
            let world = self.rays.tlas().zip(self.rays.colours().zip(self.rays.tri_colours()));
            let white = &self.materials.defaults.white.view;
            let pass = |encoder: &mut wgpu::CommandEncoder, pipeline: &wgpu::RenderPipeline, bind: &wgpu::BindGroup, outputs: &[&wgpu::TextureView]| {
                let attachments: Vec<_> = outputs
                    .iter()
                    .map(|view| {
                        Some(wgpu::RenderPassColorAttachment {
                            depth_slice: None,
                            view,
                            resolve_target: None,
                            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::WHITE), store: wgpu::StoreOp::Store },
                        })
                    })
                    .collect();
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    multiview_mask: None,
                    label: Some("sun-mask"),
                    color_attachments: &attachments,
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &self.frame_bind, &[]);
                pass.set_bind_group(1, bind, &[]);
                pass.draw(0..3, 0..1);
            };
            match self.sun_rays.as_ref().zip(world).filter(|_| traced || lamps_traced) {
                Some(((pipelines, layout), ((tlas, bent), ((still_colours, _), words)))) => {
                    let bind = |label, mask: &wgpu::TextureView, rays_in: &wgpu::TextureView, rays_before: &wgpu::TextureView, lamps_in: &wgpu::TextureView, lamps_before: &wgpu::TextureView| {
                        device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some(label),
                            layout,
                            entries: &[
                                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&targets.depth) },
                                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(mask) },
                                wgpu::BindGroupEntry { binding: 2, resource: tlas.as_binding() },
                                wgpu::BindGroupEntry { binding: 3, resource: bent.as_binding() },
                                wgpu::BindGroupEntry { binding: 4, resource: still_colours.as_entire_binding() },
                                wgpu::BindGroupEntry { binding: 5, resource: words.as_entire_binding() },
                                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(&targets.sun_history) },
                                wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::TextureView(rays_in) },
                                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::TextureView(rays_before) },
                                wgpu::BindGroupEntry { binding: 9, resource: wgpu::BindingResource::TextureView(lamps_in) },
                                wgpu::BindGroupEntry { binding: 10, resource: wgpu::BindingResource::TextureView(lamps_before) },
                            ],
                        })
                    };
                    // This frame's sum of rays goes where the one before
                    // last's was.
                    let before = targets.rays_kept_now.get();
                    let now = 1 - before;
                    let kept = &targets.rays_kept;
                    let lamps = &targets.lamps_kept;
                    pass(encoder, &pipelines[0], &bind("sun-mask-rays-bg", white, white, white, white, white), &[&targets.sun_raw, &targets.rays_now, &targets.lamps_now]);
                    pass(encoder, &pipelines[1], &bind("sun-rays-kept-bg", white, &targets.rays_now, &kept[before], &targets.lamps_now, &lamps[before]), &[&kept[now], &lamps[now]]);
                    pass(encoder, &pipelines[2], &bind("sun-blur-rays-bg", &targets.sun_raw, &kept[now], white, &lamps[now], white), &[&targets.sun_mask, &targets.lamp_mask]);
                    targets.rays_kept_now.set(now);
                    targets.rays_kept_valid.set(true);
                }
                None => {
                    pass(encoder, &self.sun[0], &targets.sun_binds[0], &[&targets.sun_raw, &targets.lamps_now]);
                    pass(encoder, &self.sun[1], &targets.sun_binds[1], &[&targets.sun_mask, &targets.lamp_mask]);
                    targets.rays_kept_valid.set(false);
                }
            }
            // Kept for the next frame, which keeps some of it.
            encoder.copy_texture_to_texture(targets.sun_mask_texture.as_image_copy(), targets.sun_history_texture.as_image_copy(), targets.sun_mask_texture.size());
            targets.sun_history_valid.set(true);
        } else {
            targets.sun_history_valid.set(false);
            targets.rays_kept_valid.set(false);
        }
        mark(encoder, 5);
        crate::gpu::at("the bounced light");
        // Bounced sunlight, gathered (or cleared to none) for the lit pass.
        // Or, with ray-traced global illumination, its light in the same
        // place.
        let screen_gi = params.gi_rays && probed;
        if let (true, Some(ddgi), Some(screen)) = (screen_gi, self.ddgi.as_mut(), targets.screen.as_ref()) {
            // (Paths give back what surfaces' colours say, no more: the
            // bounce strength is for the probes and the rays.)
            let path = hits.as_ref().filter(|_| wants_path && ddgi.traces_paths()).map(|hits| (hits, params.gi_path, 1.0));
            if path.is_some() {
                self.stats.gi = 4;
                self.stats.path_bounces = params.gi_path;
            }
            ddgi.screen(queue, encoder, &self.frame_bind, screen, projection * params.view, params.camera_pos, path, params.gi_quality);
        } else if params.depth_first {
            self.bounce.gather(queue, encoder, &self.frame_bind, &targets.bounce, if bouncing { params.bounce.0 } else { 0 }, params.bounce.1, params.camera_pos);
        }
        mark(encoder, 6);
        crate::gpu::at("the lit pass");
        // The lit pass's pipelines; with DLSS Ray Reconstruction, those
        // that write its guides beside the colour (and the guides' targets
        // with the colour's: cleared to the open sky's, guides.wgsl).
        let family = if guiding { self.guided.as_ref().expect("ready, or Ray Reconstruction isn't what smooths") } else { &self.lit };
        let guide_attachments = |load: bool| -> Vec<Option<wgpu::RenderPassColorAttachment>> {
            let clears = [wgpu::Color::TRANSPARENT, wgpu::Color { r: 0.5, g: 0.5, b: 0.5, a: 0.0 }, wgpu::Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }, wgpu::Color::TRANSPARENT];
            targets.guides.iter().flatten().zip(clears).map(|((_, view), clear)| {
                Some(wgpu::RenderPassColorAttachment {
                    depth_slice: None,
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: if load { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(clear) }, store: wgpu::StoreOp::Store },
                })
            }).collect()
        };
        {
            let depth_load = if params.depth_first { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(0.0) };
            let mut attachments = vec![
                Some(wgpu::RenderPassColorAttachment {
                    depth_slice: None,
                    view: &targets.scene,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                }),
                Some(wgpu::RenderPassColorAttachment {
                    depth_slice: None,
                    view: &targets.motion,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                }),
            ];
            if guiding {
                attachments.extend(guide_attachments(false));
            }
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some("scene"),
                color_attachments: &attachments,
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &targets.depth,
                    depth_ops: Some(wgpu::Operations { load: depth_load, store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_bind_group(0, if params.depth_first { &targets.lit_bind } else { &self.frame_bind }, &[]);
            // With reflections by rays, the pipelines that send them, the
            // rays' world and maps group 1 (`model::MATERIAL_GROUP`).
            // (Bound once: every bind of it has wgpu look over each of its
            // maps, and it stays bound as the pipelines change.)
            let set = match (family.rays.as_ref(), reflecting.as_ref()) {
                _ if screening => {
                    pass.set_bind_group(3, &targets.ssr_bind, &[]);
                    &family.screen
                }
                (Some(set), Some(rays)) => {
                    pass.set_bind_group(1, rays, &[]);
                    crate::model::MATERIAL_GROUP.store(3, std::sync::atomic::Ordering::Relaxed);
                    set
                }
                _ => &family.plain,
            };
            draw_models(&mut pass, if params.depth_first { &set.lit } else { &set.alone }, all, None);
            draw_decals(&mut pass, &set.decals, all);
            crate::model::MATERIAL_GROUP.store(1, std::sync::atomic::Ordering::Relaxed);
            let grass = match (params.depth_first, guiding) {
                (true, false) => GrassPass::Lit,
                (false, false) => GrassPass::Alone,
                (true, true) => GrassPass::LitGuided,
                (false, true) => GrassPass::AloneGuided,
            };
            self.grass.draw(&mut pass, grass, all.grass, CAMERA_VIEW, 1.0);
            // A frame handed to another renderer comes with its depth, and
            // where that says "nothing" the other's sky shows. Ours is
            // drawn there all the same where the picture is anti-aliased:
            // an edge against the sky is blended with what is behind it,
            // better our sky than black; and the sky's motion is the
            // camera's turn.
            if params.present == Present::Display || smoothing.temporal() {
                pass.set_pipeline(if guiding { &self.sky_guided } else { &self.sky });
                pass.draw(0..3, 0..1);
            }
        }
        crate::gpu::at("the water");
        // Water, over what is under it: the picture and its depth as they
        // are now, copied for it to see through.
        let watery: Vec<&(&GpuModel, &Instances)> = all.seen.iter().filter(|(model, _)| model.has_water()).collect();
        let water_drawn = !watery.is_empty();
        if water_drawn {
            let whole = wgpu::Extent3d { width: size.0.max(1), height: size.1.max(1), depth_or_array_layers: 1 };
            let (scene_copy, scene_view, depth_copy, depth_view) = targets.under_water.get_or_init(|| {
                let made = |label, format, usage| {
                    device.create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: whole,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | usage,
                        view_formats: &[],
                    })
                };
                let copied = wgpu::TextureUsages::COPY_DST;
                let (scene_copy, depth_copy) = (made("under-water", HDR_FORMAT, copied), made("under-water-depth", DEPTH_FORMAT, copied));
                let (scene_view, depth_view) = (scene_copy.create_view(&Default::default()), depth_copy.create_view(&Default::default()));
                (scene_copy, scene_view, depth_copy, depth_view)
            });
            encoder.copy_texture_to_texture(targets.scene_texture.as_image_copy(), scene_copy.as_image_copy(), whole);
            encoder.copy_texture_to_texture(targets.depth_texture.as_image_copy(), depth_copy.as_image_copy(), whole);
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("water-bg"),
                layout: &self.water_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(scene_view) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(depth_view) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.linear_sampler) },
                    wgpu::BindGroupEntry { binding: 4, resource: self.ripples.level.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: self.ripples.state.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 6, resource: self.ripples.place.as_entire_binding() },
                ],
            });
            let kept = |view| {
                Some(wgpu::RenderPassColorAttachment { depth_slice: None, view, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })
            };
            let mut attachments = vec![kept(&targets.scene), kept(&targets.motion)];
            if guiding {
                attachments.extend(guide_attachments(true));
            }
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some("water"),
                color_attachments: &attachments,
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &targets.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_bind_group(0, if params.depth_first { &targets.lit_bind } else { &self.frame_bind }, &[]);
            pass.set_bind_group(2, &bind, &[]);
            // Every plane of water shaded over what is behind it (tested
            // against the scene's depth alone); then the nearest's depth
            // written, for what comes after.
            match (family.rays.as_ref(), reflecting.as_ref()) {
                _ if screening => {
                    pass.set_pipeline(&family.screen.water);
                    pass.set_bind_group(3, &targets.ssr_bind, &[]);
                }
                (Some(set), Some(rays)) => {
                    pass.set_pipeline(&set.water);
                    pass.set_bind_group(1, rays, &[]);
                    crate::model::MATERIAL_GROUP.store(3, std::sync::atomic::Ordering::Relaxed);
                }
                _ => pass.set_pipeline(&family.plain.water),
            }
            pass.set_immediates(0, bytemuck::bytes_of(&LightDraw::NONE));
            for (model, instances) in &watery {
                model.draw_water(&mut pass, instances);
            }
            crate::model::MATERIAL_GROUP.store(1, std::sync::atomic::Ordering::Relaxed);
            pass.set_pipeline(&family.water_depth);
            pass.set_immediates(0, bytemuck::bytes_of(&LightDraw::NONE));
            for (model, instances) in &watery {
                model.draw_water(&mut pass, instances);
            }
        }
        crate::gpu::at("the fog");
        // The picture as it is now, for the next frame's reflections from
        // the screen.
        if screening {
            let whole = wgpu::Extent3d { width: size.0.max(1), height: size.1.max(1), depth_or_array_layers: 1 };
            encoder.copy_texture_to_texture(targets.scene_texture.as_image_copy(), targets.ssr_scene.as_image_copy(), whole);
        }
        // (Settled over frames below, at the output's size, where the
        // picture is anti-aliased.)
        let hand = match (&self.fog_output, params.present) {
            (Some(output), Present::Scene { gain, .. }) => Some((targets.fog_small.as_ref().unwrap_or(output), gain)),
            _ => None,
        };
        mark(encoder, 7);
        if params.fog.drawn() && params.debug == DebugView::Lit {
            let forward = -params.view.row(2).truncate().normalize_or_zero();
            self.fog.render(queue, encoder, &self.frame_bind, &targets.fog, &targets.scene, hand, params.fog, forward.to_array());
        } else if let Some((output, _)) = hand {
            // No fog: nothing added, everything through.
            encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some("fog-none"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    depth_slice: None,
                    view: output,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
        }
        mark(encoder, 8);

        if params.present == Present::Display {
            self.exposure.measure(device, queue, encoder, &targets.scene, size, sky.pre_exposure, params.dt, params.exposure);
        }

        // Handed over smoothed: what is behind our edges takes their colour
        // and motion (fill.wgsl), in place of the black that made every edge
        // against the reader's sky dark.
        if targets.settled.is_some() && smoothing.temporal() {
            let whole = wgpu::Extent3d { width: size.0.max(1), height: size.1.max(1), depth_or_array_layers: 1 };
            let (colour_tex, colour_view, motion_tex, motion_view) = targets.filled.get_or_init(|| {
                let made = |label, format| {
                    device.create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: whole,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                        view_formats: &[],
                    })
                };
                let (colour, motion) = (made("filled", HDR_FORMAT), made("filled-motion", MOTION_FORMAT));
                let (colour_view, motion_view) = (colour.create_view(&Default::default()), motion.create_view(&Default::default()));
                (colour, colour_view, motion, motion_view)
            });
            let (pipeline, layout) = &self.fill;
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("fill-bg"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&targets.scene) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&targets.depth) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&targets.motion) },
                ],
            });
            let attachment = |view| {
                Some(wgpu::RenderPassColorAttachment {
                    depth_slice: None,
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some("fill"),
                color_attachments: &[attachment(colour_view), attachment(motion_view)],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);
            encoder.copy_texture_to_texture(colour_tex.as_image_copy(), targets.scene_texture.as_image_copy(), whole);
            encoder.copy_texture_to_texture(motion_tex.as_image_copy(), targets.motion_texture.as_image_copy(), whole);
        }

        crate::gpu::at("settling and handing over");
        // What is handed over beside the picture, settled over frames: how
        // much of each pixel is ours, and the fog.
        let now = targets.settled.as_ref().map_or(0, |settled| 1 - settled.now.get());
        if let (Some(settled), Some(fog_small), Some(fog_output)) = (&targets.settled, &targets.fog_small, &self.fog_output) {
            let (pipeline, layout, uniform) = &self.settle;
            let before = 1 - now;
            queue.write_buffer(
                uniform,
                0,
                bytemuck::cast_slice(&[
                    size.0 as f32 / output_size.0.max(1) as f32,
                    size.1 as f32 / output_size.1.max(1) as f32,
                    shift[0],
                    shift[1],
                    self.temporal.history_valid as u32 as f32,
                    1.0,
                    0.0,
                    0.0f32,
                ]),
            );
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("settle-bg"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&targets.depth) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&targets.motion) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(fog_small) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&settled.fog[before]) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&settled.cover[before]) },
                    wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&self.linear_sampler) },
                ],
            });
            let attachment = |view| {
                Some(wgpu::RenderPassColorAttachment {
                    depth_slice: None,
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some("settle"),
                color_attachments: &[attachment(fog_output), attachment(&settled.fog[now]), attachment(&settled.cover[now])],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);
            settled.now.set(now);
        }
        let cover = targets.settled.as_ref().map_or(&self.materials.defaults.white.view, |settled| &settled.cover[now]);

        // What the handover passes read: our depth, the sun, how much of
        // each pixel is ours, and how ours is to the output's size.
        let (handover_pipeline, handover_layout, handover_uniform) = &self.handover;
        let bind_with = |depth: &wgpu::TextureView, under: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("handover-bg"),
                layout: handover_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: handover_uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(depth) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&targets.sun_mask) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(cover) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(under) },
                ],
            })
        };
        let handover_bind = bind_with(&targets.depth, &targets.depth);
        // The game's own linear depth has no water in it: its water writes
        // none, and its effects drawn after (the prologue's sea of clouds,
        // the flight units' trails) fade by it. Ours handed over with the sea
        // in it, and the clouds over the sea faded out to a hard edge
        // (2026-11-04). So the game's linear depth is from before our water
        // (handover.wgsl); its depth buffer, and which pixels are ours, still
        // with it.
        let game_bind = match targets.under_water.get() {
            Some((_, _, _, under)) if water_drawn => bind_with(&targets.depth, under),
            _ => handover_bind.clone(),
        };
        let full_screen = |encoder: &mut wgpu::CommandEncoder, label: &str, pipeline: &wgpu::RenderPipeline, outputs: &[&wgpu::TextureView], bind: &wgpu::BindGroup| {
            let attachments: Vec<_> = outputs
                .iter()
                .map(|view| {
                    Some(wgpu::RenderPassColorAttachment {
                        depth_slice: None,
                        view,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })
                })
                .collect();
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some(label),
                color_attachments: &attachments,
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, bind, &[]);
            pass.draw(0..3, 0..1);
        };

        let t = &self.temporal;
        let inputs = TaaInputs {
            inv_view_rel,
            prev_view_rel: t.prev_view_rel,
            origin_delta: params.camera_pos - t.prev_eye,
            size,
            sharpness: params.taa_sharpness,
            pre_exposure: sky.pre_exposure,
            jitter_px: jitter,
            enabled: smoothing == Smoothing::Taa,
            history_valid: t.history_valid,
            debug: params.debug != DebugView::Lit,
            manual_srgb: !self.output_format.is_srgb(),
            scene_gain: match params.present {
                Present::Display => None,
                Present::Scene { gain, .. } => Some(gain),
            },
            // (Not divided by how much of each pixel is ours: what is
            // behind our edges is their own colour, fill.wgsl.)
            covered: false,
        };
        let (read, write) = (t.history_read, 1 - t.history_read);
        let views = TaaViews {
            scene: &targets.scene,
            depth: &targets.depth,
            prev_depth: &targets.prev_depth,
            history_read: &targets.history[read],
            history_write: &targets.history[write],
            motion: &targets.motion,
            prev_motion: &targets.prev_motion,
            cover,
        };
        let mut history_read = read;
        match (&targets.depth_copy, &targets.upscaled) {
            (Some((depth_copy, depth_copy_view)), Some((upscaled, upscaled_view))) => {
                full_screen(encoder, "depth-copy", &self.depth_copy, &[depth_copy_view], &handover_bind);
                let fsr = matches!(smoothing, Smoothing::Fsr(_));
                let reactive = targets.reactive.as_ref().filter(|_| fsr);
                if let Some((_, mask)) = reactive {
                    self.taa.reactive(device, queue, encoder, &inputs, &views, mask, self.exposure.result_buffer());
                }
                let frame = upscale::Frame {
                    colour: &targets.scene_texture,
                    depth: depth_copy,
                    motion: &targets.motion_texture,
                    output: upscaled,
                    render: size,
                    output_size,
                    shift,
                    reset: !t.history_valid,
                    dt: params.dt,
                    reactive: reactive.map(|(mask, _)| mask),
                    // The projection is reversed and infinite: its w column
                    // holds the near plane.
                    near: params.projection.w_axis.z.abs().max(1e-4),
                    fov_y: 2.0 * (1.0 / params.projection.y_axis.y.abs().max(1e-6)).atan(),
                    // (NGX takes matrices row-major, a row vector on the
                    // left: glam's column-major arrays as they are.)
                    guides: targets.guides.as_ref().filter(|_| guiding).map(|[diffuse, specular, normals, hit]| upscale::Guides {
                        diffuse: &diffuse.0,
                        specular: &specular.0,
                        normals: &normals.0,
                        hit: &hit.0,
                        world_to_view: params.view.to_cols_array(),
                        view_to_clip: params.projection.to_cols_array(),
                    }),
                };
                crate::gpu::at("the upscaler");
                let made = self.upscalers.run(device, queue, encoder, &mut parts, smoothing, &frame);
                // What the upscaler made, sharpened a little (FSR sharpens
                // its own); or, if it made nothing, the frame as drawn,
                // stretched.
                let inputs = TaaInputs { sharpness: if made && !fsr { DLSS_SHARPNESS } else { 0.0 }, ..inputs };
                self.taa.present(device, queue, encoder, &inputs, if made { upscaled_view } else { &targets.scene }, &views, output, self.exposure.result_buffer());
            }
            _ => {
                self.taa.resolve(device, queue, encoder, &inputs, &views, output, self.exposure.result_buffer());
                history_read = write;
            }
        }
        // Last frame's depth and motion are for TAA to tell what has been
        // uncovered.
        if smoothing == Smoothing::Taa {
            let whole = wgpu::Extent3d { width: size.0.max(1), height: size.1.max(1), depth_or_array_layers: 1 };
            encoder.copy_texture_to_texture(targets.depth_texture.as_image_copy(), targets.prev_depth_texture.as_image_copy(), whole);
            encoder.copy_texture_to_texture(targets.motion_texture.as_image_copy(), targets.prev_motion_texture.as_image_copy(), whole);
        }
        if let Present::Scene { depths, .. } = params.present {
            let far = depths.their_far.max(depths.their_near + 1e-3);
            queue.write_buffer(
                handover_uniform,
                0,
                // The fourth: whether the sun mask holds this frame's sun.
                // The third row: our pixels to one of the output's, and
                // whether which are ours goes by the settled coverage. The
                // last: how far the jitter moved our picture.
                bytemuck::cast_slice(&[
                    depths.near,
                    depths.p22,
                    depths.p23,
                    (params.depth_first && shadow_light.is_some()) as u32 as f32,
                    depths.their_near,
                    1.0 / (far - depths.their_near),
                    0.0,
                    0.0,
                    size.0 as f32 / output_size.0.max(1) as f32,
                    size.1 as f32 / output_size.1.max(1) as f32,
                    settling as u32 as f32,
                    0.0,
                    shift[0],
                    shift[1],
                    0.0,
                    0.0f32,
                ]),
            );
            if let Some(depth_output) = &self.depth_output {
                let outputs: Vec<&wgpu::TextureView> = std::iter::once(depth_output).chain(&self.sun_output).collect();
                full_screen(encoder, "handover", if self.sun_output.is_some() { &self.handover_sun } else { handover_pipeline }, &outputs, &game_bind);
            }
        }
        mark(encoder, 9);

        self.temporal = Temporal {
            frame: t.frame.wrapping_add(1),
            history_read,
            history_valid: smoothing.temporal(),
            prev_view_rel: params.projection * view_rot,
            prev_eye: params.camera_pos,
            prev_view_proj: params.projection * params.view,
            prev_time: params.time,
            smoothing,
        };
        crate::model::next_frame();
    }
}

/// Which of the place's cube maps can be the nearest two in each cell of a
/// grid about the eye (cube_grid.wgsl), so that a pixel weighs those few and
/// not all of them (`find_cubes` in frame.wgsl). Built again only when the
/// eye has gone on [`CUBE_GRID_STEP`] cells or the cube maps changed.
struct CubeGrid {
    buffer: wgpu::Buffer,
    pipeline: wgpu::ComputePipeline,
    bind: wgpu::BindGroup,
    /// What it was last built for.
    built: Option<CubesUniform>,
}

impl CubeGrid {
    fn new(device: &wgpu::Device, cubes: &wgpu::Buffer) -> CubeGrid {
        let cells = CUBE_GRID.iter().product::<u32>() as u64;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("cube-grid"), size: cells * 8, usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("cube-grid-bgl"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::COMPUTE),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cube-grid-bg"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: cubes.as_entire_binding() }, wgpu::BindGroupEntry { binding: 1, resource: buffer.as_entire_binding() }],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("cube-grid"), source: wgpu::ShaderSource::Wgsl(include_str!("shaders/cube_grid.wgsl").into()) });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("cube-grid"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("cube-grid-layout"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 })),
            module: &shader,
            entry_point: Some("build"),
            compilation_options: Default::default(),
            cache: None,
        });
        CubeGrid { buffer, pipeline, bind, built: None }
    }

    /// The grid's lowest corner and a cell's width, for an eye at `eye`:
    /// where it was last built while the eye is within a few cells of its
    /// middle.
    fn about(&self, eye: Vec3) -> [f32; 4] {
        let span = Vec3::new(CUBE_GRID[0] as f32, CUBE_GRID[1] as f32, CUBE_GRID[2] as f32) * CUBE_CELL;
        let step = CUBE_GRID_STEP * CUBE_CELL;
        if let Some(built) = &self.built {
            let corner = Vec3::from_slice(&built.grid[..3]);
            if ((corner + span * 0.5) - eye).abs().max_element() <= step {
                return built.grid;
            }
        }
        let corner = (eye / step).round() * step - span * 0.5;
        [corner.x, corner.y, corner.z, CUBE_CELL]
    }

    /// Builds the grid for `cubes` (as written for this frame), unless it
    /// was built for the same.
    fn build(&mut self, encoder: &mut wgpu::CommandEncoder, cubes: &CubesUniform) {
        if self.built.as_ref().is_some_and(|built| bytemuck::bytes_of(built) == bytemuck::bytes_of(cubes)) {
            return;
        }
        self.built = Some(*cubes);
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("cube-grid"), timestamp_writes: None });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.dispatch_workgroups(CUBE_GRID[0] / 4, CUBE_GRID[1] / 4, CUBE_GRID[2] / 4);
    }
}
