//! Temporal anti-aliasing (`shaders/taa.wgsl`), with the scene's own motion
//! vectors. The resolve writes the new history and
//! the presented image in one pass (MRT), so it's also where exposure and
//! the tone curve are applied; [`Taa::present`] does only that, for what an
//! upscaler made.

use glam::{Mat4, Vec3};

/// The sub-pixel jitter: 8 entries of the Halton(2, 3) sequence, in
/// pixels.
pub const JITTER: [[f32; 2]; 8] = [
    [0.0, -0.166_666_7],
    [-0.25, 0.166_666_7],
    [0.25, -0.388_888_9],
    [-0.375, -0.055_555_6],
    [0.125, 0.277_777_8],
    [-0.125, -0.277_777_8],
    [0.375, 0.055_555_6],
    [-0.4375, 0.388_888_9],
];

/// `projection` with a sub-pixel `jitter_px` offset, added into the z column
/// (the perspective divide turns it into an NDC shift).
pub fn jittered(mut projection: Mat4, jitter_px: [f32; 2], size: (u32, u32)) -> Mat4 {
    projection.z_axis.x += jitter_px[0] * 2.0 / size.0.max(1) as f32;
    projection.z_axis.y += jitter_px[1] * 2.0 / size.1.max(1) as f32;
    projection
}

/// FSR's reactive mask ([`Taa::reactive`]).
pub(crate) const REACTIVE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

/// Mirrors `Taa` in taa.wgsl.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct TaaUniform {
    inv_view_rel: [[f32; 4]; 4],
    prev_view_rel: [[f32; 4]; 4],
    origin_delta: [f32; 4],
    texel: [f32; 4],
    flags: [f32; 4],
    output: [f32; 4],
}

pub(crate) struct TaaInputs {
    /// Inverse of (jittered projection × rotation-only view).
    pub inv_view_rel: Mat4,
    /// Last frame's un-jittered projection × rotation-only view.
    pub prev_view_rel: Mat4,
    /// Current eye minus last frame's eye.
    pub origin_delta: Vec3,
    pub size: (u32, u32),
    pub sharpness: f32,
    pub pre_exposure: f32,
    pub jitter_px: [f32; 2],
    pub enabled: bool,
    pub history_valid: bool,
    pub debug: bool,
    pub manual_srgb: bool,
    /// `Some`: write scene-referred light times this, not a finished picture.
    pub scene_gain: Option<f32>,
    /// What is behind the picture is black, and [`TaaViews::cover`] says
    /// how much of each pixel is ours: the output is divided by it.
    pub covered: bool,
}

/// What the resolve reads and writes, at the frame's size.
pub(crate) struct TaaViews<'a> {
    pub scene: &'a wgpu::TextureView,
    pub depth: &'a wgpu::TextureView,
    pub prev_depth: &'a wgpu::TextureView,
    pub history_read: &'a wgpu::TextureView,
    pub history_write: &'a wgpu::TextureView,
    pub motion: &'a wgpu::TextureView,
    pub prev_motion: &'a wgpu::TextureView,
    /// How much of each output pixel is ours, where [`TaaInputs::covered`].
    pub cover: &'a wgpu::TextureView,
}

pub(crate) struct Taa {
    pipeline: wgpu::RenderPipeline,
    present: wgpu::RenderPipeline,
    /// FSR's reactive mask (`fs_reactive`).
    reactive: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    sampler: wgpu::Sampler,
}

impl Taa {
    pub fn new(device: &wgpu::Device, output_format: wgpu::TextureFormat, history_format: wgpu::TextureFormat) -> Taa {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("taa-shader"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(include_str!("shaders/tonemap_common.wgsl"), include_str!("shaders/taa.wgsl")).into(),
            ),
        });
        let tex = |binding, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("taa-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex(1, wgpu::TextureSampleType::Float { filterable: true }),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                tex(3, wgpu::TextureSampleType::Float { filterable: true }),
                tex(4, wgpu::TextureSampleType::Depth),
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex(6, wgpu::TextureSampleType::Depth),
                tex(7, wgpu::TextureSampleType::Float { filterable: false }),
                tex(8, wgpu::TextureSampleType::Float { filterable: false }),
                tex(9, wgpu::TextureSampleType::Float { filterable: false }),
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("taa-layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let target = |format| Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            multiview_mask: None,
            label: Some("taa-resolve"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[target(history_format), target(output_format)],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            cache: None,
        });
        let present = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            multiview_mask: None,
            label: Some("taa-present"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_present"),
                compilation_options: Default::default(),
                targets: &[target(output_format)],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            cache: None,
        });
        let reactive = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            multiview_mask: None,
            label: Some("taa-reactive"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_reactive"),
                compilation_options: Default::default(),
                targets: &[target(REACTIVE_FORMAT)],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("taa-uniform"),
            size: std::mem::size_of::<TaaUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("taa-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Taa { pipeline, present, reactive, layout, uniform, sampler }
    }

    #[allow(clippy::too_many_arguments)]
    fn bind(&self, device: &wgpu::Device, queue: &wgpu::Queue, inputs: &TaaInputs, scene: &wgpu::TextureView, views: &TaaViews, exposure: &wgpu::Buffer) -> wgpu::BindGroup {
        let i = inputs;
        let flag = |b: bool| b as u32 as f32;
        let uniform = TaaUniform {
            inv_view_rel: i.inv_view_rel.to_cols_array_2d(),
            prev_view_rel: i.prev_view_rel.to_cols_array_2d(),
            origin_delta: [i.origin_delta.x, i.origin_delta.y, i.origin_delta.z, flag(i.debug)],
            texel: [1.0 / i.size.0.max(1) as f32, 1.0 / i.size.1.max(1) as f32, i.sharpness, i.pre_exposure],
            flags: [flag(i.enabled), flag(i.history_valid), i.jitter_px[0], i.jitter_px[1]],
            output: [flag(i.manual_srgb), flag(i.scene_gain.is_some()), i.scene_gain.unwrap_or(1.0), flag(i.covered)],
        };
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniform));
        let view = |binding, view| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(view) };
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("taa-bg"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniform.as_entire_binding() },
                view(1, scene),
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                view(3, views.history_read),
                view(4, views.depth),
                wgpu::BindGroupEntry { binding: 5, resource: exposure.as_entire_binding() },
                view(6, views.prev_depth),
                view(7, views.motion),
                view(8, views.prev_motion),
                view(9, views.cover),
            ],
        })
    }

    fn draw(encoder: &mut wgpu::CommandEncoder, label: &str, pipeline: &wgpu::RenderPipeline, bind: &wgpu::BindGroup, outputs: &[&wgpu::TextureView]) {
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
    }

    /// Accumulates the frame into the history and presents it to `output`.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        inputs: &TaaInputs,
        views: &TaaViews,
        output: &wgpu::TextureView,
        exposure: &wgpu::Buffer,
    ) {
        let bind = self.bind(device, queue, inputs, views.scene, views, exposure);
        Self::draw(encoder, "taa-resolve", &self.pipeline, &bind, &[views.history_write, output]);
    }

    /// Draws FSR's reactive mask for the frame into `output`
    /// ([`REACTIVE_FORMAT`], at the frame's size). With the inputs the
    /// frame is then presented with: the uniform is the one buffer.
    #[allow(clippy::too_many_arguments)]
    pub fn reactive(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        inputs: &TaaInputs,
        views: &TaaViews,
        output: &wgpu::TextureView,
        exposure: &wgpu::Buffer,
    ) {
        let bind = self.bind(device, queue, inputs, views.scene, views, exposure);
        Self::draw(encoder, "taa-reactive", &self.reactive, &bind, &[output]);
    }

    /// Presents `source` (what an upscaler made, at `output`'s size) to
    /// `output`, exposed and tone-mapped as the resolve would.
    #[allow(clippy::too_many_arguments)]
    pub fn present(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        inputs: &TaaInputs,
        source: &wgpu::TextureView,
        views: &TaaViews,
        output: &wgpu::TextureView,
        exposure: &wgpu::Buffer,
    ) {
        let bind = self.bind(device, queue, inputs, source, views, exposure);
        Self::draw(encoder, "taa-present", &self.present, &bind, &[output]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_shifts_ndc_by_the_negated_offset() {
        let proj = Mat4::perspective_infinite_reverse_rh(1.0, 1.0, 0.1);
        let j = jittered(proj, [0.5, 0.0], (100, 100));
        let p = glam::Vec4::new(0.0, 0.0, -10.0, 1.0);
        let (a, b) = (proj * p, j * p);
        let shift = b.x / b.w - a.x / a.w;
        // Half a pixel at 100 px wide is 0.01 NDC, negated by the divide.
        assert!((shift + 0.01).abs() < 1e-6, "{shift}");
    }
}
