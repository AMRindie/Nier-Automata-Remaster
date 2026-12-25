//! Bounced sunlight: the light sunlit surfaces throw onto what is round
//! them (one bounce of global illumination).
//!
//! A reflective shadow map (Dachsbacher and Stamminger, 2005): the scenery
//! about the viewer drawn from the sun into a map of its own, [`REACH`]
//! metres each way, holding for each texel the colour (albedo) and the
//! facing of the first surface the sun meets there, and how far along the
//! sunlight it is. Every one of those texels is lit by the sun, so each is a
//! small lamp of the sun's light times its colour. A pass at half the
//! picture's size gathers, for each pixel, the light of the texels about it
//! in the map (`shaders/bounce.wgsl`); a second averages each pixel with its
//! neighbours on the same surface; the lit pass adds the result as diffuse
//! light. Nothing of it depends on the frames before, so nothing smears or
//! trails, and it reaches what is off the picture.
//!
//! What it leaves out: whether anything stands between the lit texel and
//! the pixel (a lit wall's light reaches through a thin fence), which the
//! facing of the two keeps small; and light bounced from what moves (the
//! map is of the scenery).
//!
//! The map is drawn again when the viewer has walked a fair way, the sun
//! has moved, or what is placed has changed (not oftener than twice a
//! second).

use crate::culling::{Frustum, BOUNCE_VIEW};
use crate::model::{DrawList, GpuVertex, ShaderKind, INSTANCE_ATTRIBUTES, INSTANCE_BYTES, VERTEX_ATTRIBUTES};
use crate::renderer::Scene;
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};

/// How far the map reaches each way from where it was drawn, in metres.
pub const REACH: f32 = 40.0;
/// Its texels a side: eight centimetres each.
const SIZE: u32 = 1024;
/// How far about a pixel its light is gathered from, in metres.
const GATHER: f32 = 4.0;
/// How far the viewer walks before it is drawn again, in metres.
const REDRAW: f32 = 8.0;

const COLOUR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// The gathered light: rgb, and in alpha how far the pixel is from the eye.
pub(crate) const LIGHT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// Mirrors `Bounce` in `shaders/bounce.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BounceUniform {
    light_vp: [[f32; 4]; 4],
    inv_light_vp: [[f32; 4]; 4],
    /// Samples, how far they reach (m), how strong, whether drawn.
    params: [f32; 4],
    /// The map's texels a side, its reach (m), where it was drawn (xz).
    map: [f32; 4],
}

/// The half-size targets of one size of picture.
pub(crate) struct BounceTargets {
    raw: wgpu::TextureView,
    pub(crate) light: wgpu::TextureView,
    gather_bind: wgpu::BindGroup,
    blur_bind: wgpu::BindGroup,
}

pub(crate) struct Bounce {
    caster_buffer: wgpu::Buffer,
    caster_bind: wgpu::BindGroup,
    map_pipeline: wgpu::RenderPipeline,
    albedo: wgpu::TextureView,
    normal: wgpu::TextureView,
    depth: wgpu::TextureView,
    uniform: wgpu::Buffer,
    layout: wgpu::BindGroupLayout,
    gather: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
    /// A black texel: no bounced light, for frames without it.
    pub(crate) black: wgpu::TextureView,
    drawn_at: Option<(Vec3, Vec3)>,
    stamp: u64,
    age: u32,
    view_proj: Mat4,
}

impl Bounce {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue, frame_layout: &wgpu::BindGroupLayout, caster_layout: &wgpu::BindGroupLayout, material_layout: &wgpu::BindGroupLayout) -> Bounce {
        let texture = |label, format, size: u32| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: size, height: size, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
        };
        let albedo = texture("bounce-albedo", COLOUR_FORMAT, SIZE).create_view(&Default::default());
        let normal = texture("bounce-normal", COLOUR_FORMAT, SIZE).create_view(&Default::default());
        let depth = texture("bounce-depth", DEPTH_FORMAT, SIZE).create_view(&Default::default());
        let black_texture = texture("bounce-black", LIGHT_FORMAT, 1);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &black_texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &[0u8; 8],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(8), rows_per_image: Some(1) },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let black = black_texture.create_view(&Default::default());
        let caster_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bounce-caster"),
            size: 64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let caster_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bounce-caster-bg"),
            layout: caster_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: caster_buffer.as_entire_binding() }],
        });
        let map_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("bounce-map"), source: wgpu::ShaderSource::Wgsl(include_str!("shaders/bounce_map.wgsl").into()) });
        let map_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bounce-map-layout"),
            bind_group_layouts: &[Some(caster_layout), Some(material_layout)],
            immediate_size: 0,
        });
        let buffers = [
            wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<GpuVertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &VERTEX_ATTRIBUTES },
            wgpu::VertexBufferLayout { array_stride: INSTANCE_BYTES, step_mode: wgpu::VertexStepMode::Instance, attributes: &INSTANCE_ATTRIBUTES },
        ];
        let colour = Some(wgpu::ColorTargetState { format: COLOUR_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL });
        let map_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            multiview_mask: None,
            label: Some("bounce-map"),
            layout: Some(&map_layout),
            vertex: wgpu::VertexState { module: &map_shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &buffers },
            fragment: Some(wgpu::FragmentState { module: &map_shader, entry_point: Some("fs_main"), compilation_options: Default::default(), targets: &[colour.clone(), colour] }),
            // Seen from the sun, whichever way a surface was wound.
            primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bounce-uniform"),
            size: std::mem::size_of::<BounceUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let tex = |binding: u32, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bounce-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex(1, wgpu::TextureSampleType::Depth),
                tex(2, float),
                tex(3, float),
                tex(4, wgpu::TextureSampleType::Depth),
                tex(5, float),
            ],
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bounce"),
            source: wgpu::ShaderSource::Wgsl(concat!(include_str!("shaders/frame.wgsl"), include_str!("shaders/bounce.wgsl")).into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bounce-layout"),
            bind_group_layouts: &[Some(frame_layout), Some(&layout)],
            immediate_size: 0,
        });
        let pass = |label, entry| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                multiview_mask: None,
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format: LIGHT_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                cache: None,
            })
        };
        Bounce {
            gather: pass("bounce-gather", "fs_gather"),
            blur: pass("bounce-blur", "fs_blur"),
            caster_buffer,
            caster_bind,
            map_pipeline,
            albedo,
            normal,
            depth,
            uniform,
            layout,
            black,
            drawn_at: None,
            stamp: 0,
            age: 0,
            view_proj: Mat4::IDENTITY,
        }
    }

    /// The half-size targets for a picture of `size` whose depth is `depth`.
    /// `full`: at the picture's own size, not half (path tracing's light
    /// is written here at medium and high).
    pub(crate) fn targets(&self, device: &wgpu::Device, size: (u32, u32), depth: &wgpu::TextureView, full: bool) -> BounceTargets {
        let (width, height) = if full { size } else { (size.0.div_ceil(2), size.1.div_ceil(2)) };
        let texture = |label| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: width.max(1), height: height.max(1), depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: LIGHT_FORMAT,
                    // Storage too: ray-traced global illumination writes
                    // its light here instead (ddgi.rs, `screen`).
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let (raw, light) = (texture("bounce-raw"), texture("bounce-light"));
        let bind = |label, input: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(depth) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&self.albedo) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&self.normal) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&self.depth) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(input) },
                ],
            })
        };
        BounceTargets { gather_bind: bind("bounce-gather-bg", &self.black), blur_bind: bind("bounce-blur-bg", &raw), raw, light }
    }

    /// The map's matrix about `focus` with the sun towards `sun`: looking
    /// down the sunlight, snapped to whole texels.
    fn view_proj(focus: Vec3, sun: Vec3) -> Mat4 {
        let up = if sun.y.abs() > 0.95 { Vec3::Z } else { Vec3::Y };
        let x = up.cross(sun).normalize();
        let y = sun.cross(x);
        let texel = 2.0 * REACH / SIZE as f32;
        let snap = |v: f32| (v / texel).round() * texel;
        let centre = x * snap(focus.dot(x)) + y * snap(focus.dot(y)) + sun * focus.dot(sun);
        let back = REACH * 2.0 + 300.0;
        let view = Mat4::look_at_rh(centre + sun * back, centre, up);
        Mat4::orthographic_rh(-REACH, REACH, -REACH, REACH, 1.0, back * 2.0) * view
    }

    /// Draws the map about `focus` where due (see the module's notes).
    /// Returns how many placements it was drawn with, 0 when it wasn't.
    pub(crate) fn update(&mut self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, all: &Scene, focus: Vec3, sun: Vec3) -> u32 {
        let placed = all.cast.iter().chain(all.fleeting).fold(0u64, |h, (_, instances)| h.wrapping_mul(0x100_0000_01b3) ^ instances.count as u64);
        self.age = self.age.saturating_add(1);
        let sun = sun.normalize_or(Vec3::Y);
        let due = match self.drawn_at {
            None => true,
            Some((at, was)) => Vec3::new(focus.x - at.x, 0.0, focus.z - at.z).length() > REDRAW || (focus.y - at.y).abs() > REDRAW || was.dot(sun) < 0.99995 || (placed != self.stamp && self.age >= 30),
        };
        if !due {
            return 0;
        }
        (self.stamp, self.age, self.drawn_at) = (placed, 0, Some((focus, sun)));
        self.view_proj = Self::view_proj(focus, sun);
        queue.write_buffer(&self.caster_buffer, 0, bytemuck::bytes_of(&self.view_proj.to_cols_array()));
        let frustum = Frustum::from_matrix(self.view_proj, true);
        let drawn = all.cast.iter().chain(all.fleeting).map(|(model, instances)| instances.cull(queue, model, BOUNCE_VIEW, DrawList::Shadow, &frustum)).sum();
        let target = |view| Some(wgpu::RenderPassColorAttachment { depth_slice: None, view, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store } });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            multiview_mask: None,
            label: Some("bounce-map"),
            color_attachments: &[target(&self.albedo), target(&self.normal)],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &self.depth,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&self.map_pipeline);
        pass.set_bind_group(0, &self.caster_bind, &[]);
        // What the sun meets: everything that casts a shadow, but water and
        // glass, decals and helpers; and not the game's proxies, which are
        // the shadow maps' alone.
        let solid = |m: &crate::model::GpuMaterial| m.casts_shadow && !m.decal && !m.hidden && !matches!(m.kind, ShaderKind::Water | ShaderKind::Glass | ShaderKind::Null);
        for (model, instances) in all.cast.iter().chain(all.fleeting) {
            let beside = instances.is_picked();
            model.draw_where(&mut pass, instances, BOUNCE_VIEW, DrawList::Shadow, true, |m, proxy| solid(m) && !(proxy && beside));
        }
        drawn
    }

    /// Gathers the bounced light for the picture into `targets`: `samples`
    /// a pixel (0: none, and the targets left alone), times `strength`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn gather(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, frame: &wgpu::BindGroup, targets: &BounceTargets, samples: u32, strength: f32, focus: Vec3) {
        let uniform = BounceUniform {
            light_vp: self.view_proj.to_cols_array_2d(),
            inv_light_vp: self.view_proj.inverse().to_cols_array_2d(),
            params: [samples.min(64) as f32, GATHER, strength, self.drawn_at.is_some() as u32 as f32],
            map: [SIZE as f32, REACH, focus.x, focus.z],
        };
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniform));
        for (label, pipeline, target, bind) in [("bounce-gather", &self.gather, &targets.raw, &targets.gather_bind), ("bounce-blur", &self.blur, &targets.light, &targets.blur_bind)] {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    depth_slice: None,
                    view: target,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, frame, &[]);
            pass.set_bind_group(1, bind, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_map_looks_down_the_sunlight() {
        let sun = Vec3::new(0.3, 0.8, -0.5).normalize();
        let focus = Vec3::new(120.0, 4.0, -30.0);
        let vp = Bounce::view_proj(focus, sun);
        // Further towards the sun is nearer in the map's depth.
        let (a, b) = (vp * focus.extend(1.0), vp * (focus + sun * 5.0).extend(1.0));
        assert!(b.z < a.z, "{} {}", a.z, b.z);
        // The focus is in the middle, and REACH sideways is at the edge.
        assert!(a.x.abs() < 0.01 && a.y.abs() < 0.01);
        let side = up_cross(sun);
        let edge = vp * (focus + side * REACH).extend(1.0);
        assert!((edge.x.abs() - 1.0).abs() < 0.01, "{}", edge.x);
        assert!(GATHER * 4.0 < REACH);
    }

    fn up_cross(sun: Vec3) -> Vec3 {
        Vec3::Y.cross(sun).normalize()
    }
}
