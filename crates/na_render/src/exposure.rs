//! Auto-exposure: histogram metering (`shaders/exposure.wgsl`).
//!
//! Three compute dispatches a frame (clear, histogram, resolve) write a
//! four-float result buffer that the tonemap pass reads directly. Nothing
//! comes back to the CPU. The histogram meters ABSOLUTE luminance (the scene
//! divided by its pre-exposure) with a centre weight, averages the 30th to
//! 92nd percentile, and adapts toward it, faster when brightening.

/// [exposure, previous exposure, EV100, average cd/m²].
const RESULT_FLOATS: usize = 4;
const BINS: u64 = 256;
/// What the histogram can represent (exposure.wgsl's LOG_MIN..+LOG_RANGE).
const EV_LIMIT_LO: f32 = -8.0;
const EV_LIMIT_HI: f32 = 20.0;

#[derive(Debug, Clone, Copy)]
pub struct ExposureLimits {
    /// The floor is what keeps night dark.
    pub min_ev: f32,
    pub max_ev: f32,
    /// Stops of compensation, applied before the limits.
    pub compensation: f32,
}

impl Default for ExposureLimits {
    fn default() -> Self {
        ExposureLimits { min_ev: 2.0, max_ev: 17.0, compensation: 0.0 }
    }
}

impl ExposureLimits {
    /// Inside the histogram's range, floor never above ceiling.
    pub fn resolved(&self) -> (f32, f32) {
        let lo = self.min_ev.clamp(EV_LIMIT_LO, EV_LIMIT_HI);
        let hi = self.max_ev.clamp(EV_LIMIT_LO, EV_LIMIT_HI);
        (lo.min(hi), hi.max(lo))
    }
}

pub struct Exposure {
    clear: wgpu::ComputePipeline,
    histogram: wgpu::ComputePipeline,
    resolve: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    histogram_buf: wgpu::Buffer,
    result: wgpu::Buffer,
    /// Snap to the metered value next frame instead of adapting.
    reset: bool,
}

fn storage_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

impl Exposure {
    pub fn new(device: &wgpu::Device) -> Exposure {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("exposure-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/exposure.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("exposure-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                storage_entry(2),
                storage_entry(3),
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("exposure-layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |entry: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: Some(&pl),
                module: &shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let buffer = |label, size, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false });
        Exposure {
            clear: pipeline("clear_histogram"),
            histogram: pipeline("histogram_pass"),
            resolve: pipeline("resolve_exposure"),
            layout,
            uniform: buffer("exposure-uniform", 32, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST),
            histogram_buf: buffer("exposure-histogram", BINS * 4, wgpu::BufferUsages::STORAGE),
            result: buffer("exposure-result", (RESULT_FLOATS * 4) as u64, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST),
            reset: true,
        }
    }

    pub fn result_buffer(&self) -> &wgpu::Buffer {
        &self.result
    }

    /// Snap to the next metered value (scene cuts, first frame, screenshots).
    pub fn invalidate(&mut self) {
        self.reset = true;
    }

    /// Meters `scene` (the resolved HDR, pre-exposed by `pre_exposure`) and
    /// adapts over `dt` seconds.
    #[allow(clippy::too_many_arguments)]
    pub fn measure(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        scene: &wgpu::TextureView,
        size: (u32, u32),
        pre_exposure: f32,
        dt: f32,
        limits: ExposureLimits,
    ) {
        let (ev_min, ev_max) = limits.resolved();
        let params: [f32; 8] = [
            pre_exposure.max(1e-12),
            dt.clamp(0.0, 0.25),
            ev_min,
            ev_max,
            2.6,
            0.9,
            limits.compensation,
            if self.reset { 1.0 } else { 0.0 },
        ];
        queue.write_buffer(&self.uniform, 0, bytemuck::cast_slice(&params));
        if self.reset {
            queue.write_buffer(&self.result, 0, bytemuck::cast_slice(&[0f32; RESULT_FLOATS]));
        }
        self.reset = false;

        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("exposure-bg"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(scene) },
                wgpu::BindGroupEntry { binding: 2, resource: self.histogram_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: self.result.as_entire_binding() },
            ],
        });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("auto-exposure"), timestamp_writes: None });
        pass.set_bind_group(0, &bind, &[]);
        pass.set_pipeline(&self.clear);
        pass.dispatch_workgroups(1, 1, 1);
        pass.set_pipeline(&self.histogram);
        // Every second pixel per axis, 16x16 per group.
        let groups = |n: u32| n.div_ceil(2).div_ceil(16).max(1);
        pass.dispatch_workgroups(groups(size.0), groups(size.1), 1);
        pass.set_pipeline(&self.resolve);
        pass.dispatch_workgroups(1, 1, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_ordered_and_bounded() {
        let l = ExposureLimits { min_ev: 25.0, max_ev: -20.0, compensation: 0.0 };
        assert_eq!(l.resolved(), (EV_LIMIT_LO, EV_LIMIT_HI));
    }
}
