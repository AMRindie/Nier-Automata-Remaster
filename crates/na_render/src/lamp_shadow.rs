//! Shadow maps of the place's lamps, for shadows from the maps (where no
//! rays are traced; with rays, `ray_lamp` in rt_rays.wgsl does the same
//! with rays). The game's lamps cast none: their light went through walls.
//!
//! The nearest [`LAMP_SLOTS`] point lamps each get a cube of six maps, the
//! nearest [`SPOT_SLOTS`] spot lights one map each. What holds still
//! (`Scene::cast` and `Scene::fleeting`) is drawn once into a lamp's maps
//! (`still`) and kept until the lamp moves, another lamp takes its slot or
//! the sun's maps are invalidated; one lamp's maps a frame at most. What
//! is posed by bones is drawn afresh every frame into maps of its own
//! (`moving`), only into the faces that see the viewer's surroundings. The
//! shader compares a surface with both (`lamp_map_shadow`,
//! shadow_common.wgsl).
//!
//! The scenery is culled once for all the faces, with the look-down map's
//! box about the viewer ([`crate::shadow::SKY_REACH`] each way): a lamp
//! gets maps only where it and its reach fit in that box.

use crate::culling::{Frustum, SKY_VIEW};
use crate::model::{DrawList, GpuMaterial};
use crate::renderer::Scene;
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};

/// Whether the lamps cast shadows at all (rays or maps): off, they light
/// as the game's do, through everything. For comparing in the game.
static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn enabled() -> bool {
    ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

pub const LAMP_SLOTS: usize = 4;
pub const SPOT_SLOTS: usize = 2;
const FACES: usize = 6;
/// Layers of each map array: the lamps' faces, then the spots' maps.
pub const LAYERS: usize = LAMP_SLOTS * FACES + SPOT_SLOTS;
/// A face's near plane, in metres.
const NEAR: f32 = 0.05;
/// How far about the viewer's focus what is posed is taken to be: only
/// the faces that see this box get the moving maps drawn.
const MOVING_BOX: f32 = 8.0;
/// A face sees a little more than its sixth of the sphere, so that a
/// shadow's taps across a seam find the map on either side.
const FACE_FOV_TAN: f32 = 1.1;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Mirrors `LampMaps` in shadow_common.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct LampMapsUniform {
    faces: [[[f32; 4]; 4]; LAMP_SLOTS * FACES],
    spots: [[[f32; 4]; 4]; SPOT_SLOTS],
    /// x: which light of the frame's (the lamps, then the spots; -1 none),
    /// y: near plane, z: reach, w: the faces whose moving maps hold
    /// something, as bits.
    slots: [[f32; 4]; LAMP_SLOTS + SPOT_SLOTS],
    /// x: 1 / map size, y: slots in use, z: 1 while the maps are to be read.
    info: [f32; 4],
}

/// What a slot's maps were drawn for.
#[derive(Clone, Copy, PartialEq)]
struct Key {
    at: [u32; 3],
    reach: u32,
    way: [u32; 4],
}

#[derive(Clone, Copy)]
struct Slot {
    key: Option<Key>,
    /// The still maps hold what `key` says.
    baked: bool,
    /// The light's number in the frame's list, or -1.
    light: i32,
    /// The face matrices (one for a spot).
    vps: [Mat4; FACES],
    reach: f32,
}

const EMPTY: Slot = Slot { key: None, baked: false, light: -1, vps: [Mat4::IDENTITY; FACES], reach: 0.0 };

pub(crate) struct LampMaps {
    pub size: u32,
    /// (The views keep the textures.)
    pub(crate) still_view: wgpu::TextureView,
    still_layers: Vec<wgpu::TextureView>,
    pub(crate) moving_view: wgpu::TextureView,
    moving_layers: Vec<wgpu::TextureView>,
    pub(crate) uniform: wgpu::Buffer,
    caster_buffers: Vec<wgpu::Buffer>,
    caster_binds: Vec<wgpu::BindGroup>,
    slots: [Slot; LAMP_SLOTS + SPOT_SLOTS],
    /// How many lamps' still maps were drawn last frame, and how many
    /// moving faces.
    pub baked_last_frame: u32,
    pub moving_last_frame: u32,
}

/// The caster pipelines the lamps' maps are drawn with: solid and cut-out,
/// for what is placed and for what is posed.
pub(crate) struct CasterPipelines<'a> {
    pub opaque: &'a wgpu::RenderPipeline,
    pub alpha: &'a wgpu::RenderPipeline,
    pub opaque_skinned: &'a wgpu::RenderPipeline,
    pub alpha_skinned: &'a wgpu::RenderPipeline,
}

impl LampMaps {
    pub fn new(device: &wgpu::Device, caster_layout: &wgpu::BindGroupLayout, size: u32) -> LampMaps {
        let array = |label| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: LAYERS as u32 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let layers = |texture: &wgpu::Texture| -> Vec<wgpu::TextureView> {
            (0..LAYERS as u32)
                .map(|layer| {
                    texture.create_view(&wgpu::TextureViewDescriptor {
                        label: Some("lamp-map-layer"),
                        dimension: Some(wgpu::TextureViewDimension::D2),
                        base_array_layer: layer,
                        array_layer_count: Some(1),
                        ..Default::default()
                    })
                })
                .collect()
        };
        let whole = |texture: &wgpu::Texture| texture.create_view(&wgpu::TextureViewDescriptor { label: Some("lamp-maps"), dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        let (still, moving) = (array("lamp-maps-still"), array("lamp-maps-moving"));
        let (still_view, moving_view) = (whole(&still), whole(&moving));
        let (still_layers, moving_layers) = (layers(&still), layers(&moving));
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lamp-maps-uniform"),
            size: std::mem::size_of::<LampMapsUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let caster_buffers: Vec<wgpu::Buffer> = (0..LAYERS)
            .map(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("lamp-caster-uniform"),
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
                    label: Some("lamp-caster-bg"),
                    layout: caster_layout,
                    entries: &[wgpu::BindGroupEntry { binding: 0, resource: b.as_entire_binding() }],
                })
            })
            .collect();
        LampMaps {
            size,
            still_view,
            still_layers,
            moving_view,
            moving_layers,
            uniform,
            caster_buffers,
            caster_binds,
            slots: [EMPTY; LAMP_SLOTS + SPOT_SLOTS],
            baked_last_frame: 0,
            moving_last_frame: 0,
        }
    }

    /// Forgets what the still maps hold: drawn again as the frames go by.
    pub fn invalidate(&mut self) {
        for slot in &mut self.slots {
            slot.baked = false;
        }
    }

    /// Says the maps aren't to be read this frame (no lamps, or the lamps'
    /// shadows are the rays').
    pub fn off(&self, queue: &wgpu::Queue) {
        let data = LampMapsUniform { info: [1.0 / self.size as f32, 0.0, 0.0, 0.0], ..Zeroable::zeroed() };
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&data));
    }

    /// Draws what is due this frame and publishes the maps for sampling.
    /// `sky_vp`: the look-down map's box about the viewer, which the
    /// scenery is culled with when a lamp's still maps are drawn. `focus`:
    /// where the viewer is looking, about which what is posed is taken to
    /// be. `hard`: one tap a shadow (the setting's "Shadow filtering" off).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render(&mut self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, all: &Scene, focus: Vec3, sky_vp: Mat4, pipelines: CasterPipelines) {
        let sky_reach = crate::shadow::SKY_REACH * 0.9;
        // The lights that get maps: the nearest that fit the culled box.
        let key_of = |at: [f32; 3], reach: f32, way: [f32; 4]| Key { at: at.map(f32::to_bits), reach: reach.to_bits(), way: way.map(f32::to_bits) };
        let mut wanted: Vec<(Key, i32, Vec3, f32, [Mat4; FACES], bool)> = Vec::new();
        let lit = all.lamps.len().min(crate::renderer::MAX_LAMPS);
        for (i, lamp) in all.lamps.iter().take(lit).enumerate() {
            let at = Vec3::new(lamp[0], lamp[1], lamp[2]);
            let reach = lamp[3];
            if reach < 0.5 || lamp[4] + lamp[5] + lamp[6] <= 0.0 || at.distance(focus) + reach > sky_reach {
                continue;
            }
            wanted.push((key_of([lamp[0], lamp[1], lamp[2]], reach, [0.0; 4]), i as i32, at, reach, cube_vps(at, reach), false));
            if wanted.len() == LAMP_SLOTS {
                break;
            }
        }
        let mut spots_wanted: Vec<(Key, i32, Vec3, f32, [Mat4; FACES], bool)> = Vec::new();
        for (i, spot) in all.spots.iter().take(crate::renderer::MAX_SPOTS).enumerate() {
            let at = Vec3::new(spot[0], spot[1], spot[2]);
            let reach = spot[3];
            // `way` points from what is lit towards the light; the light
            // shines the other way. `spot[7]`: the cosine of its cone's edge.
            let way = -Vec3::new(spot[4], spot[5], spot[6]);
            let cone = spot[7].clamp(0.0, 0.999);
            // (A reach past `FILL_REACH` in frame.wgsl is a fill light,
            // which casts no shadow.)
            if reach < 0.5 || reach >= 15.0 || way.length_squared() < 0.5 || spot[8] + spot[9] + spot[10] <= 0.0 || at.distance(focus) + reach > sky_reach || cone < 0.26 {
                continue;
            }
            let fov = 2.0 * cone.acos() + 0.1;
            let up = if way.normalize().y.abs() > 0.95 { Vec3::Z } else { Vec3::Y };
            let vp = Mat4::perspective_rh(fov.min(2.8), 1.0, NEAR, reach) * Mat4::look_at_rh(at, at + way.normalize(), up);
            spots_wanted.push((key_of([spot[0], spot[1], spot[2]], reach, [spot[4], spot[5], spot[6], spot[7]]), (lit + i) as i32, at, reach, [vp; FACES], true));
            if spots_wanted.len() == SPOT_SLOTS {
                break;
            }
        }
        // Into the slots: a light keeps the slot whose maps are its; the
        // rest take the free ones.
        for (first, count, wanted) in [(0, LAMP_SLOTS, &wanted), (LAMP_SLOTS, SPOT_SLOTS, &spots_wanted)] {
            let slots = &mut self.slots[first..first + count];
            let mut taken = vec![false; wanted.len()];
            for slot in slots.iter_mut() {
                match slot.key.and_then(|key| wanted.iter().position(|(k, ..)| *k == key)) {
                    Some(i) => {
                        taken[i] = true;
                        slot.light = wanted[i].1;
                    }
                    None => *slot = EMPTY,
                }
            }
            for (_, light) in wanted.iter().enumerate().filter(|(i, _)| !taken[*i]) {
                if let Some(slot) = slots.iter_mut().find(|slot| slot.key.is_none()) {
                    *slot = Slot { key: Some(light.0), baked: false, light: light.1, vps: light.4, reach: light.3 };
                }
            }
        }
        for (s, slot) in self.slots.iter().enumerate() {
            let faces = if s < LAMP_SLOTS { FACES } else { 1 };
            for face in 0..faces {
                queue.write_buffer(&self.caster_buffers[layer_of(s, face)], 0, bytemuck::bytes_of(&slot.vps[face].to_cols_array()));
            }
        }

        let casts = |m: &GpuMaterial| m.casts_shadow;
        // One light's still maps a frame.
        self.baked_last_frame = 0;
        if let Some(s) = self.slots.iter().position(|slot| slot.key.is_some() && !slot.baked) {
            let frustum = Frustum::from_matrix(sky_vp, true);
            for (model, instances) in all.cast.iter().chain(all.fleeting) {
                instances.cull(queue, model, SKY_VIEW, DrawList::Shadow, &frustum);
            }
            let faces = if s < LAMP_SLOTS { FACES } else { 1 };
            for face in 0..faces {
                let layer = layer_of(s, face);
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    multiview_mask: None,
                    label: Some("lamp-map"),
                    color_attachments: &[],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &self.still_layers[layer],
                        depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                pass.set_bind_group(0, &self.caster_binds[layer], &[]);
                for (pipeline, alpha_test) in [(pipelines.opaque, false), (pipelines.alpha, true)] {
                    pass.set_pipeline(pipeline);
                    for (model, instances) in all.cast.iter().chain(all.fleeting) {
                        // Not the game's proxies beside a model's own
                        // surfaces: a hull about a room would darken it.
                        let beside = instances.is_picked();
                        model.draw_where(&mut pass, instances, SKY_VIEW, DrawList::Shadow, true, |m, proxy| casts(m) && m.alpha_test == alpha_test && !(proxy && beside));
                    }
                }
            }
            self.slots[s].baked = true;
            self.baked_last_frame = 1;
        }

        // What is posed, into the faces that see the viewer's surroundings.
        self.moving_last_frame = 0;
        let posed = all.poses.map(|poses| (poses, all.posed)).filter(|(_, posed)| !posed.is_empty());
        let mut moving_bits = [0u32; LAMP_SLOTS + SPOT_SLOTS];
        if let Some((poses, posed)) = posed {
            for s in 0..self.slots.len() {
                let slot = self.slots[s];
                if slot.key.is_none() {
                    continue;
                }
                let faces = if s < LAMP_SLOTS { FACES } else { 1 };
                for face in 0..faces {
                    let frustum = Frustum::from_matrix(slot.vps[face], true);
                    if !frustum.intersects(focus, Vec3::splat(MOVING_BOX)) {
                        continue;
                    }
                    let layer = layer_of(s, face);
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        multiview_mask: None,
                        label: Some("lamp-map-moving"),
                        color_attachments: &[],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: &self.moving_layers[layer],
                            depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                            stencil_ops: None,
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                    });
                    pass.set_bind_group(0, &self.caster_binds[layer], &[]);
                    for (pipeline, alpha_test) in [(pipelines.opaque_skinned, false), (pipelines.alpha_skinned, true)] {
                        pass.set_pipeline(pipeline);
                        for (model, span) in posed {
                            model.draw_posed(&mut pass, poses, span.clone(), true, None, |m| casts(m) && m.alpha_test == alpha_test);
                        }
                    }
                    moving_bits[s] |= 1 << face;
                    self.moving_last_frame += 1;
                }
            }
        }

        let mut data = LampMapsUniform { info: [1.0 / self.size as f32, (LAMP_SLOTS + SPOT_SLOTS) as f32, 1.0, 0.0], ..Zeroable::zeroed() };
        for (s, slot) in self.slots.iter().enumerate() {
            // Read only once its still maps are drawn.
            let on = slot.key.is_some() && slot.baked;
            data.slots[s] = [if on { slot.light as f32 } else { -1.0 }, NEAR, slot.reach, moving_bits[s] as f32];
            if s < LAMP_SLOTS {
                for face in 0..FACES {
                    data.faces[s * FACES + face] = slot.vps[face].to_cols_array_2d();
                }
            } else {
                data.spots[s - LAMP_SLOTS] = slot.vps[0].to_cols_array_2d();
            }
        }
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&data));
    }
}

/// The array layer of slot `s`'s face `face`.
fn layer_of(s: usize, face: usize) -> usize {
    if s < LAMP_SLOTS {
        s * FACES + face
    } else {
        LAMP_SLOTS * FACES + (s - LAMP_SLOTS)
    }
}

/// The six faces of a lamp's cube at `at`, each a little wider than a
/// right angle: +x, -x, +y, -y, +z, -z, as `lamp_map_shadow` picks them.
fn cube_vps(at: Vec3, reach: f32) -> [Mat4; FACES] {
    let proj = Mat4::perspective_rh(2.0 * FACE_FOV_TAN.atan(), 1.0, NEAR, reach.max(NEAR * 2.0));
    let face = |way: Vec3, up: Vec3| proj * Mat4::look_at_rh(at, at + way, up);
    [face(Vec3::X, Vec3::Y), face(Vec3::NEG_X, Vec3::Y), face(Vec3::Y, Vec3::Z), face(Vec3::NEG_Y, Vec3::Z), face(Vec3::Z, Vec3::Y), face(Vec3::NEG_Z, Vec3::Y)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_face_sees_its_sixth_of_the_world() {
        let at = Vec3::new(3.0, 2.0, -1.0);
        let vps = cube_vps(at, 10.0);
        let ways = [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y, Vec3::Z, Vec3::NEG_Z];
        for (face, way) in ways.iter().enumerate() {
            // Straight out along the face's axis: the middle of its map, 4 m
            // deep, between near and far.
            let clip = vps[face] * (at + *way * 4.0).extend(1.0);
            let ndc = clip.truncate() / clip.w;
            assert!(ndc.x.abs() < 1e-4 && ndc.y.abs() < 1e-4, "face {face}: {ndc}");
            assert!(ndc.z > 0.0 && ndc.z < 1.0, "face {face}: depth {}", ndc.z);
            // A point a face over is behind or outside this face.
            let other = at + ways[(face + 2) % 6] * 4.0;
            let clip = vps[face] * other.extend(1.0);
            assert!(clip.w <= 0.0 || (clip.x / clip.w).abs() > 1.0 || (clip.y / clip.w).abs() > 1.0, "face {face} sees {other}");
        }
    }

    #[test]
    fn layers_are_faces_then_spots() {
        assert_eq!(layer_of(0, 5), 5);
        assert_eq!(layer_of(3, 0), 18);
        assert_eq!(layer_of(LAMP_SLOTS, 0), 24);
        assert_eq!(layer_of(LAMP_SLOTS + 1, 0), LAYERS - 1);
    }
}
