//! Sun shadows: a ladder of cascades (the shader's half is
//! `shaders/shadow_common.wgsl`).
//!
//! Up to [`MAX_CASCADES`] nested orthographic boxes along the sun, all the
//! same resolution, in one depth texture array. Soft shadows are worked out
//! from the texels about a point, each at its own height (`soft_sun` in
//! `shaders/shadow_common.wgsl`); a min-depth pyramid built here by compute
//! tells it where nothing about is high enough to matter.
//!
//! Cascades are CACHED: the world is static, so a baked
//! map stays exact until the focus walks out of its box. Cascade 0 re-bakes
//! every frame; an outer one only when the sun or focus has moved far enough
//! for its own texel size to notice, or the scene changed. Selection in the
//! shader is by containment, which is what makes a frozen box safe to sample.
//!
//! Coordinates are absolute world space. NieR's world is a few kilometres
//! across, well within f32, so the cascades' camera-relative `delta` stays 0.

use crate::model::{
    DrawList, GpuMaterial, GpuSkin, GpuVertex, INSTANCE_ATTRIBUTES, INSTANCE_BYTES, POSED_ATTRIBUTES, POSED_BYTES, SKIN_ATTRIBUTES, VERTEX_ATTRIBUTES,
};
use crate::grass::{Grass, GrassPass};
use crate::renderer::Scene;
use crate::culling::{cascade_view, Frustum, SKY_VIEW};
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};

pub const MAX_CASCADES: usize = 4;
/// The maps that have a map of what is posed by bones (characters) beside
/// them, drawn every frame in the same box: the nearest two. What is posed
/// is left out of those two.
const CHAR_MAPS: usize = 2;
/// The widest the characters' maps are: a figure's shadow wants no more
/// (at `ultra` a texel of the nearest is a centimetre).
const CHAR_MAP_MAX: u32 = 2048;
/// Must match `PYRAMID_LEVELS` in `shadow_common.wgsl`: mips over 4, 8, 16
/// and 32 texels.
const PYRAMID_LEVELS: u32 = 4;
/// Whether the soft shadows read the min-depth pyramid and the nearest
/// map's second layer. The PCSS of 2026-11-02 reads neither; they stay
/// bound (and empty) so that the bindings don't change.
const PYRAMID_READ: bool = false;
const PEEL_READ: bool = false;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowSettings {
    pub enabled: bool,
    pub map_size: u32,
    pub cascades: usize,
    /// Half-extent of the crispest cascade, world units (metres).
    pub near_reach: f32,
    /// Half-extent of the last cascade: where shadows end.
    pub far_reach: f32,
    pub taps: u32,
    /// tan of the sun's angular radius. The real sun is ~0.27°, which sets
    /// how fast penumbrae widen with occluder distance.
    pub sun_tan_radius: f32,
}

impl Default for ShadowSettings {
    fn default() -> Self {
        ShadowSettings {
            enabled: true,
            map_size: 2048,
            cascades: 4,
            near_reach: 16.0,
            far_reach: 700.0,
            taps: 24,
            sun_tan_radius: 0.27f32.to_radians().tan(),
        }
    }
}

/// Two kinds of shade the sun's maps don't give, both worked out with the
/// sun's visibility, a pixel at a time (`shaders/sun_mask.wgsl`).
///
/// **How much sky a place sees.** One more depth map, looking straight
/// down on the scenery about the viewer ([`SKY_REACH`] metres each way),
/// asked a few times about each pixel: under a roof nothing of the sky is
/// overhead, beside a wall half of it. The sky's light, and the sky a
/// surface mirrors, are dimmed by it. It is drawn again only when the
/// viewer has walked some way, or the scenery changed.
///
/// **Contact shadows.** A short walk from each sunlit pixel towards the
/// sun, through the picture's own depth: whatever stands in the way within
/// a few hand's breadths (a blade of grass, a foot, a ledge) shades it.
/// That is the shadow too small for the maps, where things touch.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Occlusion {
    /// Taps a pixel asks the look-down map with. 0: the sky is seen from
    /// everywhere, and the map isn't drawn.
    pub sky: u32,
    /// Steps of a pixel's walk towards the sun. 0: none.
    pub contact: u32,
    /// Rays towards the sun's disc past everything solid
    /// ([`crate::rt::World`]), on a device that traces rays, in quarters of
    /// a ray a pixel: 2 is two rays from one pixel in four, 4 one from
    /// every pixel, 8 two from every pixel. 0: none, and the shadow maps
    /// alone say what the sun reaches. With rays, the nearest two maps are
    /// drawn with only what no ray can be sent against (leaves, wire,
    /// grass), and the rays say the rest.
    pub sun_rays: u32,
    /// Rays a pixel sends about itself, for how open its near surroundings
    /// are: the light of the surroundings is dimmed by that. 0: none.
    pub near_rays: u32,
    /// How dark that makes it: the openness the rays find is raised to
    /// this (0: not at all, 1: as found).
    pub near_strength: f32,
}

/// How many times wider than the sun's own disc the shadows take it to be,
/// maps and rays alike. The real sun's edge to a shadow is a centimetre
/// wide two metres from what casts it: a line of single pixels, which in a
/// picture drawn once a pixel with nothing to smooth it over time is a
/// staircase.
const SUN_WIDER: f32 = 2.5;

/// With rays towards the sun, how many of the nearest maps hold only what
/// no ray can be sent against. `CUT_MAPS` in shadow_common.wgsl.
const WITH_RAYS_CUT: usize = 2;
/// The maps the game's own near two stand for: what it casts only into its
/// far ones is drawn into ours from this one on.
const NEAR_MAPS: usize = 2;
/// How far the game's `SHADOW` proxies are drawn away from the sun, in
/// metres, where a model's own surfaces cast beside them (`vs_sunk` in
/// shadow_caster.wgsl, which holds the number): the hull a hand or two
/// about a rock or a building shades none of it, and the lid of boxes laid
/// over the flooded city's canyon, or a forest's roof of leaves over its
/// path, shades what is under it as the game's maps do (2026-10-30).
pub const PROXY_SINK: f32 = 1.5;

/// How far the look-down map reaches each way from the viewer, in metres.
pub const SKY_REACH: f32 = 96.0;
/// How wide about a point the sky is asked for, in metres.
const SKY_RADIUS: f32 = 3.0;
/// How far a contact shadow's walk goes, in metres, close by.
const CONTACT_REACH: f32 = 0.3;

impl ShadowSettings {
    /// The settings of a quality, 0 (lowest) to 3: the maps' size is most
    /// of it (a map twice as wide has shadows' edges half as coarse, and
    /// four times the pixels to draw), then how many taps soften an edge.
    pub fn quality(level: u8) -> ShadowSettings {
        let (map_size, taps) = match level {
            0 => (1024, 12),
            1 => (2048, 16),
            2 => (4096, 24),
            _ => (4096, 32),
        };
        // The finest: the nearest cascade drawn tighter about the viewer.
        ShadowSettings { map_size, taps, near_reach: if level >= 3 { 12.0 } else { 16.0 }, ..Default::default() }
    }
}

/// The ladder's reaches: `count` half-extents growing geometrically from
/// `near` to `far`, so each cascade covers the same angular texel density.
pub fn cascade_reaches(near: f32, far: f32, count: usize) -> [f32; MAX_CASCADES] {
    let mut out = [near; MAX_CASCADES];
    let count = count.clamp(1, MAX_CASCADES);
    if count == 1 {
        out[0] = far.max(near);
        return out;
    }
    let ratio = (far.max(near * 1.5) / near).powf(1.0 / (count - 1) as f32);
    let mut r = near;
    for slot in out.iter_mut().take(count) {
        *slot = r;
        r *= ratio;
    }
    out[count - 1] = far.max(near);
    out
}

/// One cascade's light view-projection: an ortho box `2·reach` across,
/// centred on `focus` and snapped to the cascade's own texel grid so shadows
/// don't crawl as the focus moves. Returns the matrix and the box's depth.
pub fn cascade_light_vp(sun_dir: Vec3, focus: Vec3, reach: f32, map_size: u32) -> (Mat4, f32) {
    // A sun on the horizon would make the box infinitely long; hold it up.
    let mut sun = sun_dir.normalize();
    if sun.y < 0.12 {
        sun = (sun + Vec3::Y * (0.12 - sun.y)).normalize();
    }
    let up = if sun.y.abs() > 0.95 { Vec3::Z } else { Vec3::Y };
    let z = sun;
    let x = up.cross(z).normalize();
    let y = z.cross(x);
    let texel = 2.0 * reach / map_size as f32;
    let snap = |v: f32| (v / texel).round() * texel;
    let centre = x * snap(focus.dot(x)) + y * snap(focus.dot(y)) + z * focus.dot(z);

    // Tall enough for NieR's towers above and below the focus.
    let eye_dist = reach * 2.0 + 600.0;
    let far = eye_dist * 2.0 + 400.0;
    let view = Mat4::look_at_rh(centre + sun * eye_dist, centre, up);
    let proj = Mat4::orthographic_rh(-reach, reach, -reach, reach, 1.0, far);
    (proj * view, far - 1.0)
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CascadeGpu {
    light_vp: [[f32; 4]; 4],
    delta: [f32; 4],
    params: [f32; 4],
}

/// Mirrors `ShadowCascades` in `shadow_common.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CascadesUniform {
    c: [CascadeGpu; MAX_CASCADES],
    /// cascade count (0 = off), tan(sun radius), taps, frame (0 = still kernel).
    info: [f32; 4],
    /// The look-down map: its matrix, its reach, and in `params` 1 / map
    /// size, the box's depth, the taps (0: off) and the radius in metres.
    sky: CascadeGpu,
    /// A contact shadow's steps (0: none) and its reach in metres.
    more: [f32; 4],
    /// x: the ray flags that leave out faces of one winding, for rays
    /// towards the sun ([`RAY_CULL`]); y: [`Occlusion::near_strength`].
    rays: [f32; 4],
}

/// The ray flags that leave faces of one winding out of rays towards the
/// sun, as [`CASTER_CULL`] leaves them out of the maps: 0, or 0x10 (those
/// facing the ray) or 0x20 (those facing away). Set by [`set_ray_cull`].
/// 0x20 by default, not what the maps leave out ([`CASTER_CULL`]): a ray
/// leaves its surface a little way up, and where that isn't far enough (a
/// far pixel's depth, a surface with another just under it) it meets its
/// own surface from behind; these flags pass that by. The ray world holds
/// what the models show, a roof with its ceiling, so the ceiling stops the
/// ray where the roof is passed. (Seen 2026-10-20: with 0x10 a rooftop the
/// game shows sunlit was in shade all over; with 0x20, and in the maps
/// with the game's own rule, it is in the sun.)
static RAY_CULL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x20);

pub fn set_ray_cull(flags: u32) {
    RAY_CULL.store(flags & 0x30, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn ray_cull() -> u32 {
    RAY_CULL.load(std::sync::atomic::Ordering::Relaxed)
}

/// What a cascade's map was last baked for.
#[derive(Debug, Clone, Copy)]
struct CascadeCache {
    baked_sun: Vec3,
    baked_focus: Vec3,
    /// Frozen until the next bake; receivers sample with exactly this.
    light_vp: Mat4,
    depth: f32,
    reach: f32,
    valid: bool,
    /// Casters it holds came or went ([`Shadows::invalidate_within`]): to
    /// be drawn again, but good to sample until it is.
    dirty: bool,
}

/// Whether the box `min`..`max` falls, seen from the light, within the map
/// `light_vp` draws: across it, at any depth (what is nearer the sun than
/// the map's box still casts into it).
fn covers(light_vp: &Mat4, min: Vec3, max: Vec3) -> bool {
    let (mut lo, mut hi) = (glam::Vec2::splat(f32::INFINITY), glam::Vec2::splat(f32::NEG_INFINITY));
    for corner in 0..8 {
        let at = Vec3::new(if corner & 1 == 0 { min.x } else { max.x }, if corner & 2 == 0 { min.y } else { max.y }, if corner & 4 == 0 { min.z } else { max.z });
        let clip = *light_vp * at.extend(1.0);
        let xy = clip.truncate().truncate() / clip.w.max(1e-6);
        (lo, hi) = (lo.min(xy), hi.max(xy));
    }
    lo.x <= 1.0 && hi.x >= -1.0 && lo.y <= 1.0 && hi.y >= -1.0
}

impl CascadeCache {
    const INVALID: CascadeCache =
        CascadeCache { baked_sun: Vec3::Y, baked_focus: Vec3::ZERO, light_vp: Mat4::IDENTITY, depth: 1.0, reach: 1.0, valid: false, dirty: false };

    /// The re-bake test. The thresholds scale with the cascade's reach
    /// because its texels do: a far cascade can tolerate a sun angle or a
    /// walk that would visibly shift a near one.
    fn stale(&self, index: usize, reach: f32, sun: Vec3, focus: Vec3) -> bool {
        index == 0
            || !self.valid
            || self.dirty
            || (self.reach - reach).abs() > reach * 0.01
            || sun.angle_between(self.baked_sun) > 0.007 * (reach / 100.0).clamp(1.0, 8.0)
            || (focus - self.baked_focus).length() > (reach * 0.06).max(8.0)
    }
}

/// Which faces of what is solid are left out of the sun's shadow maps: 0
/// none, 1 those facing away from the camera's sense of front (the game's
/// winding, clockwise) as the sun sees them, 2 the others. The game's own
/// shadow pass leaves out back faces: a surface of one side turned away from
/// the sun casts nothing in its picture. Set by [`set_caster_cull`].
///
/// 1 by default: the game's own back faces, its fronts that look at the sun
/// kept. Seen 2026-10-20 in a ruined building of the desert's housing
/// (`wd3/g31318`), whose shadow in the game is its `SHADOW` LOD, a closed
/// box about it: the game's picture is dark inside and its nearest map dark
/// all over; ours, with 2, left out the box's top (its front looks at the
/// sun: a ray from the floor meets it on the side its winding's normal
/// points to, as a ray from above meets the floor) and kept its bottom, and
/// the floor inside was in the sun. (2 had been chosen on 2026-10-19 at a
/// pillar where a one-sided surface above it shaded it in ours and not in
/// the game's; no placement in the traces is mirrored, so that surface is
/// to be looked for again if it comes back.)
static CASTER_CULL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);

pub fn set_caster_cull(mode: u8) {
    CASTER_CULL.store(mode.min(2), std::sync::atomic::Ordering::Relaxed);
}

pub struct Shadows {
    pub settings: ShadowSettings,
    /// The caster cull mode the cascades were last drawn with.
    cull: u8,
    /// What is solid, with its back faces left out, and with its front
    /// faces (see [`CASTER_CULL`]); still and bent by bones.
    opaque_culled: [wgpu::RenderPipeline; 2],
    opaque_culled_skinned: [wgpu::RenderPipeline; 2],
    /// The game's `SHADOW` proxies beside a model's own surfaces, sunk away
    /// from the sun ([`PROXY_SINK`]): solid with no face left out, solid
    /// with each of [`CASTER_CULL`]'s, and cut out.
    sunk: [wgpu::RenderPipeline; 4],
    cache: [CascadeCache; MAX_CASCADES],
    /// The look-down map's; what was placed when it was last drawn, and how
    /// many frames ago that was.
    sky_cache: CascadeCache,
    sky_stamp: u64,
    sky_age: u32,
    /// Fingerprint of the scene the cache was baked from.
    scene_stamp: u64,
    /// Set once the caller says where its casters changed
    /// ([`Shadows::invalidate_within`]): the fingerprint then no longer
    /// counts them.
    regions_known: bool,
    /// Whether the maps' shadows are filtered or hard (`cascades.rays.w`).
    pub filtered: bool,
    /// How many cascades the last frame re-rendered.
    pub baked_last_frame: u32,
    /// The draws of the game's proxies, sunk, in the cascades re-rendered
    /// last frame (for the log's `casters.log`).
    pub sunk_last_frame: u32,
    /// Frames drawn: what moves is drawn into a far cascade afresh only
    /// every few of them.
    frames: u32,
    array: wgpu::Texture,
    array_view: wgpu::TextureView,
    layer_views: Vec<wgpu::TextureView>,
    sampler: wgpu::Sampler,
    /// For reading depths four texels at a time (`textureGather`).
    gather_sampler: wgpu::Sampler,
    /// What is posed by bones, a layer for each of the nearest
    /// [`CHAR_MAPS`] maps, in that map's box: a shadow map holds only the
    /// highest thing over each texel, so under a bridge's soft edge the
    /// figure in it wasn't in the map at all, and its shadow was smeared by
    /// the coarser map, or cut off where the bridge began (2026-11-02).
    /// The nearest map's second layer: the first thing the sun meets
    /// under the first, a few centimetres down at least. A shadow map holds
    /// only the highest thing over each texel, so a bush under a branch's
    /// soft edge wasn't in it, and its shadow was smeared, or cut off where
    /// the branch began (2026-11-02). Drawn whenever that map is; read by
    /// the soft shadows with the first (`map_hides`).
    peel_view: wgpu::TextureView,
    /// Its casters, as the nearest map's: solid with no face left out, with
    /// each of [`CASTER_CULL`]'s, and cut out.
    peel_pipelines: [wgpu::RenderPipeline; 4],
    /// The nearest map, for the second layer's casters to be compared with.
    peel_bind: wgpu::BindGroup,
    chars_view: wgpu::TextureView,
    chars_layers: Vec<wgpu::TextureView>,
    uniform: wgpu::Buffer,
    caster_buffers: Vec<wgpu::Buffer>,
    caster_binds: Vec<wgpu::BindGroup>,
    /// What a caster's pipeline has in its first bind group: the cascade's
    /// matrix.
    pub(crate) caster_layout: wgpu::BindGroupLayout,
    opaque_caster: wgpu::RenderPipeline,
    alpha_caster: wgpu::RenderPipeline,
    /// The same two, for skinned models.
    opaque_caster_skinned: wgpu::RenderPipeline,
    alpha_caster_skinned: wgpu::RenderPipeline,
    pyramid: Pyramid,
    /// The lamps' maps ([`crate::lamp_shadow`]).
    pub(crate) lamp_maps: crate::lamp_shadow::LampMaps,
}

impl Shadows {
    /// `caster_layout`: one made before ([`Shadows::caster_layout`]), for
    /// maps made over at another size: pipelines built on the old one (the
    /// grass's) then go on working.
    pub fn new(
        device: &wgpu::Device,
        material_layout: &wgpu::BindGroupLayout,
        bones_layout: &wgpu::BindGroupLayout,
        caster_layout: Option<wgpu::BindGroupLayout>,
        settings: ShadowSettings,
    ) -> Shadows {
        let size = settings.map_size;
        let array = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadow-cascades"),
            // One layer more than there are cascades: the look-down map.
            size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: MAX_CASCADES as u32 + 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let array_view = array.create_view(&wgpu::TextureViewDescriptor {
            label: Some("shadow-cascades-array"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let layer_views: Vec<wgpu::TextureView> = (0..MAX_CASCADES as u32 + 1)
            .map(|layer| {
                array.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("shadow-cascade-layer"),
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: layer,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        // As wide as the map: the soft shadows read the two texel for texel.
        let peel_size = size;
        let peel_view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("shadow-peel"),
                size: wgpu::Extent3d { width: peel_size, height: peel_size, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let chars_size = size.min(CHAR_MAP_MAX);
        let chars = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadow-chars"),
            size: wgpu::Extent3d { width: chars_size, height: chars_size, depth_or_array_layers: CHAR_MAPS as u32 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let chars_view = chars.create_view(&wgpu::TextureViewDescriptor { label: Some("shadow-chars-array"), dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        let chars_layers = (0..CHAR_MAPS as u32)
            .map(|layer| {
                chars.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("shadow-chars-layer"),
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: layer,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow-compare"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let gather_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow-gather"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shadow-cascades-uniform"),
            size: std::mem::size_of::<CascadesUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let caster_layout = caster_layout.unwrap_or_else(|| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("shadow-caster-bgl"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                }],
            })
        });
        let caster_buffers: Vec<wgpu::Buffer> = (0..MAX_CASCADES + 1)
            .map(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("shadow-caster-uniform"),
                    size: 64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            })
            .collect();
        let caster_binds = caster_buffers
            .iter()
            .map(|b| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("shadow-caster-bg"),
                    layout: &caster_layout,
                    entries: &[wgpu::BindGroupEntry { binding: 0, resource: b.as_entire_binding() }],
                })
            })
            .collect();

        // The lamps' maps: a quarter the size of the sun's, within bounds
        // (a lamp lights a room, not a landscape).
        let lamp_maps = crate::lamp_shadow::LampMaps::new(device, &caster_layout, (size / 4).clamp(256, 1024));

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shadow-caster"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/shadow_caster.wgsl").into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow-caster-layout"),
            bind_group_layouts: &[Some(&caster_layout), Some(material_layout)],
            immediate_size: 0,
        });
        let skinned_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow-caster-skinned-layout"),
            bind_group_layouts: &[Some(&caster_layout), Some(material_layout), Some(bones_layout)],
            immediate_size: 0,
        });
        let vertex_buffer = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<GpuVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &VERTEX_ATTRIBUTES,
        };
        // The caster shaders read only some of each stream's attributes;
        // wgpu is content with a layout that offers more.
        let placed_buffers = [
            vertex_buffer.clone(),
            wgpu::VertexBufferLayout { array_stride: INSTANCE_BYTES, step_mode: wgpu::VertexStepMode::Instance, attributes: &INSTANCE_ATTRIBUTES },
        ];
        let skinned_buffers = [
            vertex_buffer,
            wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<GpuSkin>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &SKIN_ATTRIBUTES },
            wgpu::VertexBufferLayout { array_stride: POSED_BYTES, step_mode: wgpu::VertexStepMode::Instance, attributes: &POSED_ATTRIBUTES },
        ];
        let made = |alpha_test: bool, skinned: bool, cull: Option<wgpu::Face>, entry: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                multiview_mask: None,
                label: Some(if alpha_test { "shadow-caster-alpha" } else { "shadow-caster" }),
                layout: Some(if skinned { &skinned_layout } else { &layout }),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(if skinned { "vs_skinned" } else { entry }),
                    compilation_options: Default::default(),
                    buffers: if skinned { &skinned_buffers } else { &placed_buffers },
                },
                fragment: alpha_test.then(|| wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_alpha_test"),
                    compilation_options: Default::default(),
                    targets: &[],
                }),
                primitive: wgpu::PrimitiveState { front_face: wgpu::FrontFace::Cw, cull_mode: cull, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    // Standard 0..1 depth here (not the main pass's reversed-Z).
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: Default::default(),
                    bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 },
                }),
                multisample: Default::default(),
                cache: None,
            })
        };
        let culled = |alpha_test: bool, skinned: bool, cull: Option<wgpu::Face>| made(alpha_test, skinned, cull, "vs_main");
        let caster = |alpha_test: bool, skinned: bool| culled(alpha_test, skinned, None);
        let sunk = [
            made(false, false, None, "vs_sunk"),
            made(false, false, Some(wgpu::Face::Back), "vs_sunk"),
            made(false, false, Some(wgpu::Face::Front), "vs_sunk"),
            made(true, false, None, "vs_sunk"),
        ];
        let opaque_caster = caster(false, false);
        let alpha_caster = caster(true, false);
        let opaque_caster_skinned = caster(false, true);
        let alpha_caster_skinned = caster(true, true);
        let opaque_culled = [culled(false, false, Some(wgpu::Face::Back)), culled(false, false, Some(wgpu::Face::Front))];
        let opaque_culled_skinned = [culled(false, true, Some(wgpu::Face::Back)), culled(false, true, Some(wgpu::Face::Front))];
        // The second layer's: as a caster's, with the first layer to
        // compare with in group 3 (group 2 is the skinned casters' bones).
        let peel_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shadow-peel-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                count: None,
            }],
        });
        let peel_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow-peel-layout"),
            bind_group_layouts: &[Some(&caster_layout), Some(material_layout), None, Some(&peel_layout)],
            immediate_size: 0,
        });
        let peel = |alpha_test: bool, cull: Option<wgpu::Face>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                multiview_mask: None,
                label: Some("shadow-peel"),
                layout: Some(&peel_pipeline_layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &placed_buffers },
                fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some(if alpha_test { "fs_peel_alpha" } else { "fs_peel" }), compilation_options: Default::default(), targets: &[] }),
                primitive: wgpu::PrimitiveState { front_face: wgpu::FrontFace::Cw, cull_mode: cull, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: Default::default(),
                    bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 },
                }),
                multisample: Default::default(),
                cache: None,
            })
        };
        let peel_pipelines = [peel(false, None), peel(false, Some(wgpu::Face::Back)), peel(false, Some(wgpu::Face::Front)), peel(true, None)];
        let peel_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shadow-peel-bg"),
            layout: &peel_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&layer_views[0]) }],
        });
        let pyramid = Pyramid::new(device, &array_view, &chars_view, size);

        Shadows {
            lamp_maps,
            settings,
            cull: 1,
            opaque_culled,
            opaque_culled_skinned,
            sunk,
            cache: [CascadeCache::INVALID; MAX_CASCADES],
            sky_cache: CascadeCache::INVALID,
            sky_stamp: 0,
            sky_age: 0,
            scene_stamp: 0,
            regions_known: false,
            filtered: true,
            baked_last_frame: 0,
            sunk_last_frame: 0,
            frames: 0,
            array,
            array_view,
            layer_views,
            sampler,
            gather_sampler,
            peel_view,
            peel_pipelines,
            peel_bind,
            chars_view,
            chars_layers,
            uniform,
            caster_buffers,
            caster_binds,
            caster_layout,
            opaque_caster,
            alpha_caster,
            opaque_caster_skinned,
            alpha_caster_skinned,
            pyramid,
        }
    }

    /// Layout entries for bindings 1–4 and 16–18 of the frame bind group.
    pub(crate) fn layout_entries() -> [wgpu::BindGroupLayoutEntry; 10] {
        let fragment = wgpu::ShaderStages::FRAGMENT;
        // The maps themselves are for vertex shaders too: grass asks once a
        // vertex, not once a pixel.
        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;
        [
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: both,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: both,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: both,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: fragment,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 16,
                visibility: both,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 17,
                visibility: fragment,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 18,
                visibility: fragment,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::NonFiltering),
                count: None,
            },
            // The lamps' maps (lamp_shadow.rs): their matrices, what holds
            // still in them, and what is posed.
            wgpu::BindGroupLayoutEntry {
                binding: 23,
                visibility: both,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 24,
                visibility: both,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2Array, multisampled: false },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 26,
                visibility: both,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2Array, multisampled: false },
                count: None,
            },
        ]
    }

    pub(crate) fn bind_entries(&self) -> [wgpu::BindGroupEntry<'_>; 10] {
        [
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&self.array_view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            wgpu::BindGroupEntry { binding: 3, resource: self.uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&self.pyramid.sampled) },
            wgpu::BindGroupEntry { binding: 16, resource: wgpu::BindingResource::TextureView(&self.chars_view) },
            wgpu::BindGroupEntry { binding: 17, resource: wgpu::BindingResource::TextureView(&self.peel_view) },
            wgpu::BindGroupEntry { binding: 18, resource: wgpu::BindingResource::Sampler(&self.gather_sampler) },
            wgpu::BindGroupEntry { binding: 23, resource: self.lamp_maps.uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 24, resource: wgpu::BindingResource::TextureView(&self.lamp_maps.still_view) },
            wgpu::BindGroupEntry { binding: 26, resource: wgpu::BindingResource::TextureView(&self.lamp_maps.moving_view) },
        ]
    }

    /// Draws the lamps' maps that are due this frame and publishes them
    /// (`on`), or says they aren't to be read (the lamps' shadows are the
    /// rays', or there are none). After [`Shadows::render`].
    pub(crate) fn render_lamps(&mut self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, all: &Scene, focus: Vec3, on: bool) {
        if !on || !self.settings.enabled {
            self.lamp_maps.off(queue);
            return;
        }
        let sky_vp = if self.sky_cache.valid { self.sky_cache.light_vp } else { cascade_light_vp(Vec3::Y, focus, SKY_REACH, self.settings.map_size).0 };
        let pipelines = crate::lamp_shadow::CasterPipelines {
            opaque: &self.opaque_caster,
            alpha: &self.alpha_caster,
            opaque_skinned: &self.opaque_caster_skinned,
            alpha_skinned: &self.alpha_caster_skinned,
        };
        self.lamp_maps.render(queue, encoder, all, focus, sky_vp, pipelines);
    }

    /// Forces every cascade to re-bake next frame (casters changed in a way
    /// the scene fingerprint can't see).
    pub fn invalidate(&mut self) {
        self.cache = [CascadeCache::INVALID; MAX_CASCADES];
        self.sky_cache = CascadeCache::INVALID;
        self.lamp_maps.invalidate();
    }

    /// The cascades' depths as last drawn, for looking at: each one's matrix
    /// and its map, `map_size` square, every `step`th texel each way. Waits
    /// for the card.
    pub fn read_back(&self, device: &wgpu::Device, queue: &wgpu::Queue, step: u32) -> Vec<(Mat4, u32, Vec<f32>)> {
        let size = self.settings.map_size;
        let count = self.settings.cascades.clamp(1, MAX_CASCADES);
        let row = size * 4;
        let mut maps = Vec::new();
        for i in 0..count {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("shadow-read-back"), size: (row * size) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo { texture: &self.array, mip_level: 0, origin: wgpu::Origin3d { x: 0, y: 0, z: i as u32 }, aspect: wgpu::TextureAspect::DepthOnly },
                wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(size) } },
                wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
            );
            queue.submit([encoder.finish()]);
            let slice = buffer.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            if device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).is_err() {
                break;
            }
            let mapped = slice.get_mapped_range();
            let depths: &[f32] = bytemuck::cast_slice(&mapped);
            let step = step.max(1);
            let side = size / step;
            let map = (0..side * side).map(|at| depths[((at / side) * step * size + (at % side) * step) as usize]).collect();
            maps.push((self.cache[i].light_vp, side, map));
        }
        maps
    }

    /// The soft shadows' pyramid as last built, at `level`, for each
    /// cascade: each side and its texels. Waits for the card.
    pub fn read_pyramid(&self, device: &wgpu::Device, queue: &wgpu::Queue, level: u32) -> Vec<(u32, Vec<f32>)> {
        let level = level.min(PYRAMID_LEVELS - 1);
        let side = self.pyramid.dims[level as usize];
        let row = (side * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let mut out = Vec::new();
        for layer in 0..MAX_CASCADES as u32 {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("pyramid-read-back"), size: (row * side) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo { texture: &self.pyramid.tex, mip_level: level, origin: wgpu::Origin3d { x: 0, y: 0, z: layer }, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(side) } },
                wgpu::Extent3d { width: side, height: side, depth_or_array_layers: 1 },
            );
            queue.submit([encoder.finish()]);
            let slice = buffer.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            if device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).is_err() {
                break;
            }
            let mapped = slice.get_mapped_range();
            let texels: Vec<f32> = (0..side).flat_map(|y| bytemuck::cast_slice::<u8, f32>(&mapped[(y * row) as usize..(y * row + side * 4) as usize]).to_vec()).collect();
            out.push((side, texels));
        }
        out
    }

    /// Forces the cascades that hold any of `changed` (world-space boxes of
    /// casters that came or went) to re-bake next frame, and only those.
    /// A caster entering at the edge of the farthest map then costs that map
    /// alone, where it used to cost all four: in a walk through the desert
    /// every other frame dropped all of them (2026-10-26). Once called, the
    /// caller is taken to say every change, and the scene's fingerprint no
    /// longer counts the casters.
    ///
    /// A map so touched is only marked: it is drawn again as [`Shadows::render`]
    /// gets to it (one map a frame beside the nearest), and sampled as it was
    /// until then. While walking, tiles and levels of detail came and went in
    /// a quarter of all frames, each time redrawing three or four 4096 maps at
    /// once: 43 ms frames against 28, 2026-11-02.
    pub fn invalidate_within(&mut self, changed: &[(Vec3, Vec3)]) {
        self.regions_known = true;
        for cache in self.cache.iter_mut().filter(|cache| cache.valid) {
            if changed.iter().any(|(min, max)| covers(&cache.light_vp, *min, *max)) {
                cache.dirty = true;
            }
        }
        if !changed.is_empty() {
            self.lamp_maps.invalidate();
        }
    }

    /// Re-bakes the cascades that have gone stale around `focus` (culling and
    /// rendering their casters, rebuilding their pyramids) and publishes
    /// every cascade's matrix for sampling. `light` is the direction toward
    /// the casting light, `None` when nothing is bright enough to cast.
    /// Returns the caster instances drawn, summed over the re-baked cascades.
    pub(crate) fn render(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        light: Option<Vec3>,
        focus: Vec3,
        frame: u32,
        all: &Scene,
        grass: &Grass,
        occlusion: Occlusion,
        eye: Vec3,
    ) -> u32 {
        let scene = all.cast;
        let cull = CASTER_CULL.load(std::sync::atomic::Ordering::Relaxed);
        if cull != self.cull {
            self.cull = cull;
            self.invalidate();
        }
        let s = self.settings;
        let sun_dir = light.unwrap_or(Vec3::Y).normalize();
        let count = if s.enabled && light.is_some() { s.cascades.clamp(1, MAX_CASCADES) } else { 0 };
        let reaches = cascade_reaches(s.near_reach, s.far_reach, s.cascades);

        // A different set of casters invalidates every map.
        // With rays towards the sun, the nearest maps are of other things.
        let with_rays = occlusion.sun_rays > 0 && count > WITH_RAYS_CUT;
        let stamp = if self.regions_known {
            (with_rays as u64) << 63
        } else {
            scene.iter().fold(scene.len() as u64 ^ ((with_rays as u64) << 63), |h, (model, instances)| {
                h.wrapping_mul(0x100_0000_01b3) ^ (instances.count as u64) ^ ((instances.caster_count(model) as u64) << 32)
            })
        };
        if stamp != self.scene_stamp {
            self.scene_stamp = stamp;
            self.invalidate();
        }

        // What moves casts into every cascade: the nearest is drawn afresh
        // every frame, the second every other, the third every fourth, the
        // last every eighth, and never two of those in one frame. A shadow
        // 60 m off that is a frame or three late is nobody's trouble.
        self.frames = self.frames.wrapping_add(1);
        // Grass moves too, where it casts.
        let grown = grass.casts(reaches[0]) && all.grass.iter().any(|(_, lawn)| !lawn.is_empty());
        let moving = !all.fleeting.is_empty() || !all.posed.is_empty() || grown;
        let due = |i: usize| i > 0 && moving && self.frames % (1 << i) == (1 << i) / 2;

        let mut bake = [false; MAX_CASCADES];
        let mut data = CascadesUniform::zeroed();
        data.info = [count as f32, s.sun_tan_radius * SUN_WIDER, s.taps as f32, frame as f32];
        // Beside the nearest (drawn every frame), one map a frame: the
        // nearest of those that want it, unless a map has nothing in it yet
        // (which can't wait).
        let mut spare = 1;
        for i in 0..count {
            let wanted = self.cache[i].stale(i, reaches[i], sun_dir, focus) || due(i);
            let now = i == 0 || !self.cache[i].valid || spare > 0;
            if wanted && now {
                if i > 0 && self.cache[i].valid {
                    spare -= 1;
                }
                let (light_vp, depth) = cascade_light_vp(sun_dir, focus, reaches[i], s.map_size);
                self.cache[i] = CascadeCache { baked_sun: sun_dir, baked_focus: focus, light_vp, depth, reach: reaches[i], valid: true, dirty: false };
                queue.write_buffer(&self.caster_buffers[i], 0, bytemuck::bytes_of(&light_vp.to_cols_array()));
                bake[i] = true;
            }
            let c = &self.cache[i];
            data.c[i] = CascadeGpu {
                light_vp: c.light_vp.to_cols_array_2d(),
                delta: [0.0, 0.0, 0.0, c.reach],
                params: [1.0 / s.map_size as f32, c.depth, 0.0, 0.0],
            };
        }
        // The look-down map: the scenery about the viewer from straight
        // above. Its box moves only when the viewer has walked a good way.
        // It holds everything that is placed, whether it holds still or not:
        // a building whose ivy sways is in `fleeting` whole, and is still a
        // roof. So what is placed changing is a reason to draw it again
        // too, though not oftener than twice a second.
        let moved = Vec3::new(focus.x - self.sky_cache.baked_focus.x, 0.0, focus.z - self.sky_cache.baked_focus.z).length();
        let placed = scene.iter().chain(all.fleeting).fold(0u64, |h, (_, instances)| h.wrapping_mul(0x100_0000_01b3) ^ instances.count as u64);
        self.sky_age = self.sky_age.saturating_add(1);
        let changed = placed != self.sky_stamp && self.sky_age >= 30;
        let bake_sky = occlusion.sky > 0 && s.enabled && (!self.sky_cache.valid || moved > 12.0 || changed);
        if bake_sky {
            (self.sky_stamp, self.sky_age) = (placed, 0);
        }
        if bake_sky {
            let (light_vp, depth) = cascade_light_vp(Vec3::Y, focus, SKY_REACH, s.map_size);
            self.sky_cache = CascadeCache { baked_sun: Vec3::Y, baked_focus: focus, light_vp, depth, reach: SKY_REACH, valid: true, dirty: false };
            queue.write_buffer(&self.caster_buffers[MAX_CASCADES], 0, bytemuck::bytes_of(&light_vp.to_cols_array()));
        }
        let sky_on = occlusion.sky > 0 && self.sky_cache.valid;
        data.sky = CascadeGpu {
            light_vp: self.sky_cache.light_vp.to_cols_array_2d(),
            delta: [0.0, 0.0, 0.0, SKY_REACH],
            params: [1.0 / s.map_size as f32, self.sky_cache.depth, if sky_on { occlusion.sky.min(16) as f32 } else { 0.0 }, SKY_RADIUS],
        };
        data.more = [occlusion.contact.min(32) as f32, CONTACT_REACH, if with_rays { occlusion.sun_rays.min(16) as f32 } else { 0.0 }, occlusion.near_rays.min(16) as f32];
        // z: whether anything is posed, and so in the characters' maps.
        let posing = all.poses.is_some() && !all.posed.is_empty();
        // w: 1 for hard shadows (`filtered` off).
        data.rays = [RAY_CULL.load(std::sync::atomic::Ordering::Relaxed) as f32, occlusion.near_strength.max(0.0), posing as u32 as f32, (!self.filtered) as u32 as f32];
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&data));
        self.baked_last_frame = bake.iter().filter(|&&b| b).count() as u32;

        let casts = |m: &GpuMaterial| m.casts_shadow;
        let mut drawn = 0;
        let sunk = std::cell::Cell::new(0u32);
        for i in (0..count).filter(|&i| bake[i]) {
            let view = cascade_view(i);
            let vp = Mat4::from_cols_array_2d(&data.c[i].light_vp);
            // The box, stretched toward the light: casters above it still
            // shadow what's inside.
            let frustum = Frustum::from_matrix(vp, true);
            drawn += scene.iter().map(|(model, instances)| instances.cull(queue, model, view, DrawList::Shadow, &frustum)).sum::<u32>();
            let fleeting = all.fleeting;
            let posed = all.poses.map(|poses| (poses, all.posed));
            drawn += fleeting.iter().map(|(model, instances)| instances.cull(queue, model, view, DrawList::Shadow, &frustum)).sum::<u32>();
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some("shadow-cascade"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.layer_views[i],
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_bind_group(0, &self.caster_binds[i], &[]);
            let here_sunk = |instances: &crate::model::Instances| instances.is_picked() && (i >= NEAR_MAPS || !instances.is_far_only());
            let (opaque, opaque_skinned) = match cull {
                1 | 2 => (&self.opaque_culled[cull as usize - 1], &self.opaque_culled_skinned[cull as usize - 1]),
                _ => (&self.opaque_caster, &self.opaque_caster_skinned),
            };
            for (pipeline, skinned, alpha_test) in [(opaque, opaque_skinned, false), (&self.alpha_caster, &self.alpha_caster_skinned, true)] {
                // What is solid is the rays' in the nearest maps; and so are
                // the cut-outs that hold still and that rays can be sent
                // against (by their masks). What sways, and leaves stored as
                // points, stay the maps': the ray world has them still.
                if with_rays && i < WITH_RAYS_CUT && !alpha_test {
                    continue;
                }
                let rays_have = |m: &crate::model::GpuMaterial| with_rays && i < WITH_RAYS_CUT && m.traced_cut;
                pass.set_pipeline(pipeline);
                // What the game casts far off only isn't for the near maps.
                let here = |instances: &crate::model::Instances| i >= NEAR_MAPS || !instances.is_far_only();
                // (The game's proxies beside a model's own surfaces are
                // drawn sunk, below.)
                for (model, instances) in scene.iter().filter(|(_, instances)| here(instances)) {
                    let beside = instances.is_picked();
                    model.draw_where(&mut pass, instances, view, DrawList::Shadow, true, |m, proxy| {
                        casts(m) && m.alpha_test == alpha_test && !rays_have(m) && !m.cast_for_proxy && !(proxy && beside)
                    });
                }
                // What casts in place of its model's proxy, from both sides
                // (`GpuMaterial::cast_for_proxy`).
                if !alpha_test {
                    pass.set_pipeline(&self.opaque_caster);
                    for (model, instances) in scene.iter().filter(|(_, instances)| here(instances)) {
                        let beside = instances.is_picked();
                        model.draw_where(&mut pass, instances, view, DrawList::Shadow, true, |m, proxy| casts(m) && m.cast_for_proxy && !rays_have(m) && !(proxy && beside));
                    }
                    pass.set_pipeline(pipeline);
                }
                for (model, instances) in fleeting.iter().filter(|(_, instances)| here(instances)) {
                    let beside = instances.is_picked();
                    model.draw_where(&mut pass, instances, view, DrawList::Shadow, true, |m, proxy| casts(m) && m.alpha_test == alpha_test && !(proxy && beside));
                }
                // (What is posed has maps of its own beside the nearest:
                // below.)
                if let Some((poses, posed)) = posed.filter(|(_, posed)| !posed.is_empty() && i >= CHAR_MAPS) {
                    pass.set_pipeline(skinned);
                    for (model, span) in posed {
                        model.draw_posed(&mut pass, poses, span.clone(), true, None, |m| casts(m) && m.alpha_test == alpha_test);
                    }
                }
            }
            // The game's proxies beside a model's own surfaces, sunk away
            // from the sun ([`PROXY_SINK`]). Not the rays' to have, whatever
            // they trace: the ray world is the models' own surfaces.
            for (pipeline, alpha_test) in [(&self.sunk[cull.min(2) as usize], false), (&self.sunk[3], true)] {
                pass.set_pipeline(pipeline);
                for (model, instances) in scene.iter().chain(fleeting).filter(|(_, instances)| here_sunk(instances)) {
                    model.draw_where(&mut pass, instances, view, DrawList::Shadow, true, |m, proxy| {
                        let drawn = proxy && casts(m) && m.alpha_test == alpha_test;
                        sunk.set(sunk.get() + drawn as u32);
                        drawn
                    });
                }
            }
            // Grass, where a blade is still something to a texel: fewer
            // blades the coarser the map, each as wide as a texel at least.
            if grown && grass.casts(reaches[i]) {
                let texel = 2.0 * reaches[i] / s.map_size as f32;
                // Thinned by the distance from the camera, as the camera
                // sees it: the shader keeps no more of a patch's blades for
                // a shadow than for the picture. (Without it every patch in
                // a cascade was drawn at all its blades, most of them made
                // nothing in the shader: three and a half milliseconds of
                // GPU in a field, 2026-10-14.)
                grass.cull(queue, all.grass, view, &frustum, Some(eye));
                grass.draw(&mut pass, GrassPass::Cast, all.grass, view, (0.011 / texel).clamp(0.2, 0.7) * grass.shadow_share());
            }
        }
        self.sunk_last_frame = sunk.get();
        // The nearest map's second layer, whenever that map is drawn: its
        // casters again (what is posed has a map of its own), each kept
        // only where it lies under the first layer. Not drawn while no
        // filter reads it ([`PEEL_READ`]).
        if PEEL_READ && count > 0 && bake[0] {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some("shadow-peel"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.peel_view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_bind_group(0, &self.caster_binds[0], &[]);
            pass.set_bind_group(3, &self.peel_bind, &[]);
            let view = cascade_view(0);
            let rays_have = |m: &crate::model::GpuMaterial| with_rays && m.traced_cut;
            let here = |instances: &crate::model::Instances| !instances.is_far_only();
            let opaque = &self.peel_pipelines[match cull {
                1 | 2 => cull as usize,
                _ => 0,
            }];
            for (pipeline, alpha_test) in [(opaque, false), (&self.peel_pipelines[3], true)] {
                if with_rays && !alpha_test {
                    continue;
                }
                pass.set_pipeline(pipeline);
                for (model, instances) in scene.iter().chain(all.fleeting).filter(|(_, instances)| here(instances)) {
                    let beside = instances.is_picked();
                    model.draw_where(&mut pass, instances, view, DrawList::Shadow, true, |m, proxy| {
                        casts(m) && m.alpha_test == alpha_test && !rays_have(m) && !m.cast_for_proxy && !(proxy && beside)
                    });
                }
            }
        }
        // What is posed, into the maps of its own beside the nearest, in
        // their boxes: every frame, for it moves.
        for i in 0..count.min(CHAR_MAPS) {
            let posed = all.poses.map(|poses| (poses, all.posed)).filter(|(_, posed)| !posed.is_empty());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some("shadow-chars"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.chars_layers[i],
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            let Some((poses, posed)) = posed else { continue };
            pass.set_bind_group(0, &self.caster_binds[i], &[]);
            let opaque_skinned = match cull {
                1 | 2 => &self.opaque_culled_skinned[cull as usize - 1],
                _ => &self.opaque_caster_skinned,
            };
            for (skinned, alpha_test) in [(opaque_skinned, false), (&self.alpha_caster_skinned, true)] {
                // As in the maps beside them: what is solid is the rays'.
                if with_rays && i < WITH_RAYS_CUT && !alpha_test {
                    continue;
                }
                pass.set_pipeline(skinned);
                for (model, span) in posed {
                    model.draw_posed(&mut pass, poses, span.clone(), true, None, |m| casts(m) && m.alpha_test == alpha_test);
                }
            }
        }
        if bake_sky {
            // What is placed, not what is posed: the sky a place sees
            // doesn't flicker with who walks under it.
            let frustum = Frustum::from_matrix(self.sky_cache.light_vp, true);
            drawn += scene.iter().chain(all.fleeting).map(|(model, instances)| instances.cull(queue, model, SKY_VIEW, DrawList::Shadow, &frustum)).sum::<u32>();
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some("shadow-look-down"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.layer_views[MAX_CASCADES],
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_bind_group(0, &self.caster_binds[MAX_CASCADES], &[]);
            for (pipeline, alpha_test) in [(&self.opaque_caster, false), (&self.alpha_caster, true)] {
                pass.set_pipeline(pipeline);
                for (model, instances) in scene.iter().chain(all.fleeting) {
                    // Not the game's proxies beside a model's own surfaces:
                    // a hull a hand over a roof would take its sky.
                    let beside = instances.is_picked();
                    model.draw_where(&mut pass, instances, SKY_VIEW, DrawList::Shadow, true, |m, proxy| casts(m) && m.alpha_test == alpha_test && !(proxy && beside));
                }
            }
        }
        // A cached cascade's map hasn't moved, so neither has its pyramid;
        // but the characters' maps beside the nearest are drawn every frame,
        // and are in theirs. Not built while no filter reads it
        // ([`PYRAMID_READ`]).
        for i in (0..count).filter(|&i| PYRAMID_READ && (bake[i] || i < CHAR_MAPS)) {
            self.pyramid.build(encoder, i);
        }
        drawn
    }
}

/// Min-depth pyramids over the cascades,
/// the characters' maps taken in for the maps that have them. R32Float
/// because depth formats can't be storage-bound.
struct Pyramid {
    top_pipeline: wgpu::ComputePipeline,
    reduce_pipeline: wgpu::ComputePipeline,
    /// `[cascade][level]` bind groups: level 0 reads the cascade array, level
    /// L reads level L-1.
    binds: Vec<Vec<wgpu::BindGroup>>,
    dims: Vec<u32>,
    sampled: wgpu::TextureView,
    tex: wgpu::Texture,
}

/// Dynamic-offset stride for the per-dispatch params.
const PARAM_STRIDE: u64 = 256;

impl Pyramid {
    fn new(device: &wgpu::Device, cascades: &wgpu::TextureView, chars: &wgpu::TextureView, map_size: u32) -> Pyramid {
        let module = |label, src: &str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(src.into()) })
        };
        let top_mod = module("shadow-pyramid-top", include_str!("shaders/shadow_pyramid_top.wgsl"));
        let reduce_mod = module("shadow-pyramid-reduce", include_str!("shaders/shadow_pyramid_reduce.wgsl"));

        let entry = |binding, ty| wgpu::BindGroupLayoutEntry { binding, visibility: wgpu::ShaderStages::COMPUTE, ty, count: None };
        let storage = wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: wgpu::TextureFormat::R32Float,
            view_dimension: wgpu::TextureViewDimension::D2,
        };
        let params = wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: wgpu::BufferSize::new(16),
        };
        let top_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shadow-pyramid-top-bgl"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                ),
                entry(1, storage),
                entry(2, params),
                entry(
                    3,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                ),
            ],
        });
        let reduce_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shadow-pyramid-reduce-bgl"),
            entries: &[
                entry(
                    0,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(1, storage),
                entry(2, params),
            ],
        });
        let pipeline = |label, layout: &wgpu::BindGroupLayout, module: &wgpu::ShaderModule| {
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(label),
                layout: Some(&pl),
                module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let top_pipeline = pipeline("shadow-pyramid-top", &top_layout, &top_mod);
        let reduce_pipeline = pipeline("shadow-pyramid-reduce", &reduce_layout, &reduce_mod);

        let top = (map_size / 4).max(1);
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadow-pyramid"),
            size: wgpu::Extent3d { width: top, height: top, depth_or_array_layers: MAX_CASCADES as u32 },
            mip_level_count: PYRAMID_LEVELS,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let dims: Vec<u32> = (0..PYRAMID_LEVELS).map(|l| (top >> l).max(1)).collect();
        // `[cascade][level]`: one mip of one layer each, so a level can be
        // read while the next is written.
        let slices: Vec<Vec<wgpu::TextureView>> = (0..MAX_CASCADES)
            .map(|layer| {
                (0..PYRAMID_LEVELS)
                    .map(|level| {
                        tex.create_view(&wgpu::TextureViewDescriptor {
                            label: Some("shadow-pyramid-slice"),
                            dimension: Some(wgpu::TextureViewDimension::D2),
                            base_mip_level: level,
                            mip_level_count: Some(1),
                            base_array_layer: layer as u32,
                            array_layer_count: Some(1),
                            ..Default::default()
                        })
                    })
                    .collect()
            })
            .collect();

        // Params per (cascade, level): source size (square), the cascade
        // layer, and whether the characters' map of it is taken in.
        let mut param_bytes = vec![0u8; PARAM_STRIDE as usize * MAX_CASCADES * PYRAMID_LEVELS as usize];
        for c in 0..MAX_CASCADES {
            for l in 0..PYRAMID_LEVELS as usize {
                let src = if l == 0 { map_size } else { dims[l - 1] };
                let at = (c * PYRAMID_LEVELS as usize + l) * PARAM_STRIDE as usize;
                for (i, v) in [src, src, c as u32, (c < CHAR_MAPS) as u32].iter().enumerate() {
                    param_bytes[at + 4 * i..at + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
        }
        let params_buf = wgpu::util::DeviceExt::create_buffer_init(
            device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("shadow-pyramid-params"),
                contents: &param_bytes,
                usage: wgpu::BufferUsages::UNIFORM,
            },
        );
        let param = wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &params_buf, offset: 0, size: wgpu::BufferSize::new(16) });

        let binds = (0..MAX_CASCADES)
            .map(|c| {
                (0..PYRAMID_LEVELS)
                    .map(|l| {
                        let l = l as usize;
                        let mut entries = vec![
                            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&slices[c][l]) },
                            wgpu::BindGroupEntry { binding: 2, resource: param.clone() },
                        ];
                        let layout = if l == 0 {
                            entries.push(wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(cascades) });
                            entries.push(wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(chars) });
                            &top_layout
                        } else {
                            entries.push(wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&slices[c][l - 1]) });
                            &reduce_layout
                        };
                        device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("shadow-pyramid-bg"), layout, entries: &entries })
                    })
                    .collect()
            })
            .collect();
        let sampled = tex.create_view(&wgpu::TextureViewDescriptor {
            label: Some("shadow-pyramid-array"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        Pyramid { top_pipeline, reduce_pipeline, binds, dims, sampled, tex }
    }

    fn build(&self, encoder: &mut wgpu::CommandEncoder, cascade: usize) {
        let groups = |n: u32| n.div_ceil(8).max(1);
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("shadow-pyramid"), timestamp_writes: None });
        for (l, bind) in self.binds[cascade].iter().enumerate() {
            pass.set_pipeline(if l == 0 { &self.top_pipeline } else { &self.reduce_pipeline });
            let offset = ((cascade * PYRAMID_LEVELS as usize + l) as u64 * PARAM_STRIDE) as u32;
            pass.set_bind_group(0, bind, &[offset]);
            pass.dispatch_workgroups(groups(self.dims[l]), groups(self.dims[l]), 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_redraws_only_the_maps_it_falls_in() {
        // Two maps about the origin, 20 m and 200 m across, the sun overhead.
        let sun = Vec3::Y;
        let near = cascade_light_vp(sun, Vec3::ZERO, 10.0, 1024).0;
        let far = cascade_light_vp(sun, Vec3::ZERO, 100.0, 1024).0;
        let small = |x: f32| (Vec3::new(x - 1.0, 0.0, -1.0), Vec3::new(x + 1.0, 30.0, 1.0));
        let (by, off) = (small(0.0), small(60.0));
        assert!(covers(&near, by.0, by.1) && covers(&far, by.0, by.1));
        assert!(!covers(&near, off.0, off.1) && covers(&far, off.0, off.1));
        // High above the map, it still casts into it.
        assert!(covers(&near, Vec3::new(-1.0, 500.0, -1.0), Vec3::new(1.0, 501.0, 1.0)));
    }

    #[test]
    fn a_cascade_is_baked_again_only_when_it_would_show() {
        let sun = Vec3::new(0.3, 0.8, 0.2).normalize();
        let baked = CascadeCache { baked_sun: sun, baked_focus: Vec3::ZERO, light_vp: Mat4::IDENTITY, depth: 1.0, reach: 200.0, valid: true, dirty: false };
        // The first cascade never caches; an invalid one always bakes.
        assert!(baked.stale(0, 200.0, sun, Vec3::ZERO));
        assert!(CascadeCache::INVALID.stale(2, 200.0, sun, Vec3::ZERO));
        // Unchanged: reuse.
        assert!(!baked.stale(2, 200.0, sun, Vec3::ZERO));
        // Focus: 6% of the reach (12 m here) is the limit.
        assert!(!baked.stale(2, 200.0, sun, Vec3::new(11.0, 0.0, 0.0)));
        assert!(baked.stale(2, 200.0, sun, Vec3::new(13.0, 0.0, 0.0)));
        // Sun: 0.007 rad x (reach / 100) = 0.014 rad here.
        // Turn about an axis perpendicular to the sun, so `a` is the true angle.
        let turned = |a: f32| glam::Quat::from_axis_angle(sun.cross(Vec3::Y).normalize(), a) * sun;
        assert!(!baked.stale(2, 200.0, turned(0.008), Vec3::ZERO));
        assert!(baked.stale(2, 200.0, turned(0.03), Vec3::ZERO));
        // A changed reach (quality setting) re-bakes.
        assert!(baked.stale(2, 260.0, sun, Vec3::ZERO));
    }

    #[test]
    fn reaches_are_geometric_and_pinned() {
        let r = cascade_reaches(16.0, 700.0, 4);
        assert_eq!(r[0], 16.0);
        assert_eq!(r[3], 700.0);
        let (a, b) = (r[1] / r[0], r[2] / r[1]);
        assert!((a - b).abs() < 1e-3);
    }

    #[test]
    fn focus_lands_mid_box_at_mid_depth_range() {
        let sun = Vec3::new(0.3, 0.8, 0.2).normalize();
        let focus = Vec3::new(120.0, 15.0, -40.0);
        let (vp, _) = cascade_light_vp(sun, focus, 50.0, 2048);
        let p = vp.project_point3(focus);
        // Within one texel of the centre (snapping), inside 0..1 depth.
        assert!(p.x.abs() < 2.0 / 2048.0 * 2.0 && p.y.abs() < 2.0 / 2048.0 * 2.0, "{p}");
        assert!(p.z > 0.0 && p.z < 1.0);
        // A point further along the sun is nearer the light: smaller depth.
        assert!(vp.project_point3(focus + sun * 10.0).z < p.z);
    }
}
