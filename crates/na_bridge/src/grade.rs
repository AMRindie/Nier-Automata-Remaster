//! A mod's colour grade on the finished picture ([`na_script::Grade`]):
//! brightness, white balance, contrast, saturation, filters, fade,
//! vignette, grain, sharpening, colour fringes, letterbox (grade.wgsl).
//!
//! At `Present`, on the frame the bridge shares with wgpu, before the menus
//! and panels are drawn on it (they aren't graded): the frame is copied, and
//! the copy drawn back through the grade.

use na_script::Grade;

pub struct Grading {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    /// The copy of the frame, its size, and what reads it.
    copy: Option<(wgpu::Texture, (u32, u32), wgpu::BindGroup)>,
    started: std::time::Instant,
}

impl Grading {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Grading {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("grade"), source: wgpu::ShaderSource::Wgsl(include_str!("grade.wgsl").into()) });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("grade"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("grade"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("grade"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(format.into())] }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor { label: Some("grade"), size: 64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        Grading { pipeline, layout, uniform, copy: None, started: std::time::Instant::now() }
    }

    /// Grades `frame` (whose view is `view`, `size` pixels) as `grade` says.
    pub fn apply(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, frame: &wgpu::Texture, view: &wgpu::TextureView, size: (u32, u32), grade: &Grade) {
        if self.copy.as_ref().is_none_or(|(texture, at, _)| *at != size || texture.format() != frame.format()) {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("grade copy"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: frame.format(),
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("grade"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&texture.create_view(&Default::default())) },
                    wgpu::BindGroupEntry { binding: 1, resource: self.uniform.as_entire_binding() },
                ],
            });
            self.copy = Some((texture, size, bind));
        }
        let Some((copy, _, bind)) = &self.copy else { return };
        let numbers: [f32; 16] = [
            grade.brightness,
            grade.contrast,
            grade.saturation,
            grade.temperature,
            grade.tint,
            grade.fade,
            grade.vignette,
            grade.grain,
            grade.sharpen,
            grade.chromatic,
            grade.letterbox,
            if grade.filter == 0 { 0.0 } else { grade.strength },
            grade.filter as f32,
            self.started.elapsed().as_secs_f32() % 1000.0,
            size.0 as f32,
            size.1 as f32,
        ];
        queue.write_buffer(&self.uniform, 0, bytemuck::cast_slice(&numbers));
        encoder.copy_texture_to_texture(frame.as_image_copy(), copy.as_image_copy(), wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            multiview_mask: None,
            label: Some("grade"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                depth_slice: None,
                view,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_grade_shader_validates() {
        use wgpu::naga;
        let src = include_str!("grade.wgsl");
        let module = naga::front::wgsl::parse_str(src).unwrap_or_else(|e| panic!("{}", e.emit_to_string(src)));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty()).validate(&module).unwrap_or_else(|e| panic!("{e:?}"));
    }
}
