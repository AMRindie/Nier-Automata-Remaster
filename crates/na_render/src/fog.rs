//! Fog with the sun in it: distance haze and shafts of light in one.
//!
//! The renderer's plain fog (`apply_fog` in `shaders/atmosphere.wgsl`) fades
//! each surface towards the sky by how far away it is, and knows nothing of
//! shadows. This walks the air instead (`shaders/fog.wgsl`): from the eye to
//! what each pixel shows, a few dozen steps, asking the shadow maps at each
//! whether the sun reaches the air there. Lit air scatters the sun towards
//! the eye, mostly forwards; shadowed air only glows with the sky. So haze
//! thickens with distance as before, and where a roof or a tower stands in
//! the sun's way the air behind it is darker: shafts of light, between
//! them. It is drawn at half the picture's size and laid over the picture
//! with each pixel taking its answer from the half-size pixels that are as
//! far away as it is.
//!
//! With it on, the plain fog is off: the frame's fog density is zero.
//!
//! Two kinds ([`FogSettings::classic`]). *Volumetric*, the above: the fog
//! itself is in the walk, darker in the air a shadow falls on. *Classic*:
//! the fog as the game works it out, by each pixel's distance alone, at the
//! picture's full size, and the walk only for the sun's shafts, which are
//! added over it as the game adds its own.
//!
//! A renderer whose picture goes into someone else's frame can hand the fog
//! on instead of laying it over its own picture
//! ([`crate::Renderer::fog_output`]): what is done to the picture after it
//! leaves (the in-game bridge multiplies ambient occlusion into it) is then
//! done to the surfaces, and the fog goes over the result.

use bytemuck::{Pod, Zeroable};

/// The sun's shafts as the game's own shaft pass (`vledirectional`) is
/// given them for the place and the hour: they differ a good deal from one
/// place to the next (how much the air glows, how far out it does, how much
/// of it there is at each distance, how strongly it throws the light
/// forwards).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shafts {
    /// Up to four stretches of the way out from the eye, by depth (along
    /// the way the camera looks, as the game measures them), nearest first:
    /// where each begins and ends (m), and what a metre of depth of sunlit
    /// air there adds to the picture seen across the light (rgb, in the
    /// renderer's light units). Only the first `count` are used.
    pub stretches: [([f32; 2], [f32; 3]); 4],
    pub count: u32,
    /// How the glow leans towards the sun: `a / |b - c * cos|^1.5`, `cos`
    /// between the way one looks and the way to the sun (Henyey-Greenstein:
    /// a = (1 - g)^2, b = 1 + g^2, c = 2g).
    pub lobe: [f32; 3],
    /// How much shaft air there is by depth: sixteen amounts, the k-th at
    /// depth (k / 15)^2 / `scale`, straight between them, the last on
    /// beyond. `None`: as much everywhere.
    pub air: Option<([f32; 16], f32)>,
}

/// How the air is walked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FogSettings {
    /// Steps to a pixel's walk. 0: no walk at all, and the plain distance
    /// fog instead.
    pub steps: u32,
    /// How much of the light a metre of air takes at the eye's height, 1/m:
    /// its reciprocal is where 63% of a surface is fog.
    pub density: f32,
    /// The height over which the air thins to 37%, in metres.
    pub height: f32,
    /// How strong the sun's own scattering is, the shafts, as a multiple of
    /// `shaft_light`. They are in thin air of their own that hides nothing,
    /// since near the eye, where shafts show best, there is next to no fog.
    pub shafts: f32,
    /// What a metre of sunlit air adds to the picture, seen across the
    /// light, in the renderer's units: the game's own measure of its
    /// shafts, where someone has it. `None`: a share of the sun's light.
    pub shaft_light: Option<[f32; 3]>,
    /// The fog by distance alone, as the game works its own out: none up to
    /// a distance (m), then rising by so much a metre, to a power. `None`:
    /// by `density`, thinning with height.
    pub curve: Option<[f32; 3]>,
    /// How much thicker than `density` or `curve` say: 2 hides by each
    /// distance what two such fogs one behind the other would.
    pub thick: f32,
    /// With [`crate::Renderer::fog_output`]: how many pixels at the left
    /// of the picture get no fog (whoever takes the fog has a picture of
    /// their own there).
    pub left: f32,
    /// Whether the fog's colour and amount are multiplied by the cube map
    /// last given to [`crate::Renderer::set_fog_cube`], looked up along
    /// each ray: the game's fog is one colour looking one way and another
    /// looking another, and thinner towards the sky.
    pub cube: bool,
    /// The air's own colour where the sun reaches it, in the renderer's
    /// light units. `None`: the sky's along each ray, held above the
    /// horizon, as the plain fog has it.
    pub colour: Option<[f32; 3]>,
    /// The fog as the game has it, by distance alone and at the picture's
    /// full size, with the walk only for the sun's shafts (which are then
    /// added over the fog, as the game's are). Otherwise volumetric: the
    /// fog is in the walk, and darker where a shadow falls on the air.
    pub classic: bool,
    /// The game's own shafts for the place, in place of `shaft_light`.
    pub game_shafts: Option<Shafts>,
}

impl Default for FogSettings {
    fn default() -> Self {
        FogSettings { steps: 0, density: 1.0 / 420.0, height: 55.0, shafts: 1.0, shaft_light: None, curve: None, thick: 1.0, left: 0.0, cube: false, colour: None, classic: false, game_shafts: None }
    }
}

impl FogSettings {
    /// Whether the fog pass is drawn: with steps to walk, or with the
    /// game's curve to follow (with no steps, the fog without shafts). The
    /// plain fog of the lit pass otherwise.
    pub fn drawn(&self) -> bool {
        self.steps > 0 || self.curve.is_some()
    }
}

/// How far a walk goes, in metres: the shadow maps end before this.
const REACH: f32 = 900.0;
/// The share of the air's glow left where the sun doesn't reach.
const SHADE: f32 = 0.42;
/// How much the sun scatters forwards.
const FORWARD: f32 = 0.57;
/// How far below the eye the ground is taken to be, in metres: the air is
/// thickest from there down. (The camera follows someone on foot.)
const GROUND: f32 = 2.0;

const LIGHT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const FAR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;

/// Mirrors `Fog` in `shaders/fog.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FogUniform {
    air: [f32; 4],
    more: [f32; 4],
    tint: [f32; 4],
    curve: [f32; 4],
    out: [f32; 4],
    shaft: [f32; 4],
    game: [f32; 4],
    lobe: [f32; 4],
    forward: [f32; 4],
    stretch: [[f32; 4]; 4],
    stretch_light: [[f32; 4]; 4],
    amounts: [[f32; 4]; 4],
}

/// What a walk is drawn into and read from, at one size of picture.
pub(crate) struct FogTargets {
    light: wgpu::TextureView,
    far: wgpu::TextureView,
    /// For the blend, which reads them; and for the march, which draws into
    /// them and so reads stand-ins.
    bind: wgpu::BindGroup,
    march_bind: wgpu::BindGroup,
}

/// How wide a face of the fog's cube map is, in texels.
pub const FOG_CUBE: u32 = 32;

pub(crate) struct Fog {
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
    /// The cube map a fog's colour can be looked up in by direction: white
    /// until one is given.
    cube: wgpu::Texture,
    cube_view: wgpu::TextureView,
    sampler: wgpu::Sampler,
    march: wgpu::RenderPipeline,
    blend: wgpu::RenderPipeline,
    /// The blend's answer written out as it is, for someone else to lay
    /// over a picture.
    hand: wgpu::RenderPipeline,
}

impl Fog {
    pub(crate) fn new(device: &wgpu::Device, frame_layout: &wgpu::BindGroupLayout, scene_format: wgpu::TextureFormat) -> Fog {
        let texture = |binding: u32, sample_type: wgpu::TextureSampleType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let unfiltered = wgpu::TextureSampleType::Float { filterable: false };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fog-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                texture(1, wgpu::TextureSampleType::Depth),
                texture(2, unfiltered),
                texture(3, unfiltered),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::Cube, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 5, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let cube = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fog-cube"),
            size: wgpu::Extent3d { width: FOG_CUBE, height: FOG_CUBE, depth_or_array_layers: 6 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let cube_view = cube.create_view(&wgpu::TextureViewDescriptor { label: Some("fog-cube"), dimension: Some(wgpu::TextureViewDimension::Cube), ..Default::default() });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("fog-cube"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("fog-uniform"),
            size: std::mem::size_of::<FogUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fog-shader"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("shaders/frame.wgsl"),
                    include_str!("shaders/atmosphere.wgsl"),
                    include_str!("shaders/shadow_common.wgsl"),
                    include_str!("shaders/fog.wgsl")
                )
                .into(),
            ),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fog-layout"),
            bind_group_layouts: &[Some(frame_layout), Some(&layout)],
            immediate_size: 0,
        });
        let plain = |format| Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL });
        // The picture times what comes through, plus what the air adds; and
        // the picture's alpha becomes what comes through, for whoever lays
        // the picture over a sky of their own.
        let over = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::SrcAlpha, operation: wgpu::BlendOperation::Add };
        let through = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Zero, dst_factor: wgpu::BlendFactor::SrcAlpha, operation: wgpu::BlendOperation::Add };
        let pipeline = |label, entry, targets: &[Option<wgpu::ColorTargetState>]| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                multiview_mask: None,
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some(entry), compilation_options: Default::default(), targets }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                cache: None,
            })
        };
        Fog {
            march: pipeline("fog-march", "fs_march", &[plain(LIGHT_FORMAT), plain(FAR_FORMAT)]),
            blend: pipeline(
                "fog-blend",
                "fs_blend",
                &[Some(wgpu::ColorTargetState { format: scene_format, blend: Some(wgpu::BlendState { color: over, alpha: through }), write_mask: wgpu::ColorWrites::ALL })],
            ),
            hand: pipeline("fog-hand", "fs_blend", &[plain(scene_format)]),
            layout,
            uniform,
            cube,
            cube_view,
            sampler,
        }
    }

    /// The cube map a fog's colour is looked up in ([`FogSettings::cube`]):
    /// six faces of [`FOG_CUBE`] texels a side, four bytes a texel (red,
    /// green, blue, and how much of the fog there is that way), one face
    /// after another in the order +x, -x, +y, -y, +z, -z. Linear values.
    pub(crate) fn set_cube(&self, queue: &wgpu::Queue, faces: &[u8]) {
        if faces.len() != (FOG_CUBE * FOG_CUBE * 4 * 6) as usize {
            return;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &self.cube, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            faces,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(FOG_CUBE * 4), rows_per_image: Some(FOG_CUBE) },
            wgpu::Extent3d { width: FOG_CUBE, height: FOG_CUBE, depth_or_array_layers: 6 },
        );
    }

    /// The targets for a picture of `size`, whose depth is `depth`.
    pub(crate) fn targets(&self, device: &wgpu::Device, size: (u32, u32), depth: &wgpu::TextureView) -> FogTargets {
        let texture = |label, format| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: size.0.div_ceil(2).max(1), height: size.1.div_ceil(2).max(1), depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let (light, far) = (texture("fog-light", LIGHT_FORMAT), texture("fog-far", FAR_FORMAT));
        // One bind group for both passes; the march doesn't read its own
        // targets, and gets stand-ins of the same kind in their place.
        let bind = |light: &wgpu::TextureView, far: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("fog-bg"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(depth) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(light) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(far) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&self.cube_view) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            })
        };
        let spare = (texture("fog-light-spare", LIGHT_FORMAT), texture("fog-far-spare", FAR_FORMAT));
        FogTargets { bind: bind(&light, &far), light, far, march_bind: bind(&spare.0, &spare.1) }
    }

    /// Walks the air and lays it over `scene`; or, with `hand` (a target
    /// and what the fog's light is multiplied by for it), writes the fog
    /// there for someone else to lay over a picture, and leaves `scene` as
    /// it is. `frame` is the frame's bind group (its uniform and the shadow
    /// maps); `forward` the way the camera looks.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::BindGroup,
        targets: &FogTargets,
        scene: &wgpu::TextureView,
        hand: Option<(&wgpu::TextureView, f32)>,
        settings: FogSettings,
        forward: [f32; 3],
    ) {
        let shafts = settings.game_shafts.filter(|shafts| shafts.count > 0);
        let count = shafts.map_or(0, |shafts| shafts.count.min(4));
        let reach = shafts.map_or(0.0, |shafts| shafts.stretches[..count as usize].iter().map(|(span, _)| span[1]).fold(0.0, f32::max));
        let uniform = FogUniform {
            air: [settings.density.max(0.0), settings.height.max(1.0), settings.steps as f32, settings.shafts],
            more: [REACH, SHADE, FORWARD, GROUND],
            tint: settings.colour.map_or([0.0; 4], |c| [c[0], c[1], c[2], 1.0]),
            curve: settings.curve.map_or([0.0; 4], |c| [c[0], c[1], c[2], 1.0]),
            out: [hand.map_or(1.0, |(_, scale)| scale), if hand.is_some() { settings.left } else { 0.0 }, settings.thick.max(0.0), settings.cube as u32 as f32],
            shaft: settings.shaft_light.map_or([0.0; 4], |c| [c[0], c[1], c[2], 1.0]),
            game: [settings.classic as u32 as f32, count as f32, shafts.and_then(|shafts| shafts.air).map_or(0.0, |(_, scale)| scale.max(0.0)), shafts.and_then(|shafts| shafts.air).is_some() as u32 as f32],
            lobe: shafts.map_or([0.0; 4], |shafts| [shafts.lobe[0], shafts.lobe[1], shafts.lobe[2], 1.0]),
            forward: [forward[0], forward[1], forward[2], reach],
            stretch: std::array::from_fn(|i| shafts.map_or([0.0; 4], |shafts| [shafts.stretches[i].0[0], shafts.stretches[i].0[1], 0.0, 0.0])),
            stretch_light: std::array::from_fn(|i| shafts.map_or([0.0; 4], |shafts| {
                let c = shafts.stretches[i].1;
                [c[0], c[1], c[2], 0.0]
            })),
            amounts: std::array::from_fn(|i| shafts.and_then(|shafts| shafts.air).map_or([1.0; 4], |(amounts, _)| std::array::from_fn(|j| amounts[i * 4 + j]))),
        };
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&uniform));
        let attachment = |view, load| Some(wgpu::RenderPassColorAttachment { depth_slice: None, view, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } });
        for (label, pipeline, bind, views) in [
            ("fog-march", &self.march, &targets.march_bind, vec![attachment(&targets.light, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)), attachment(&targets.far, wgpu::LoadOp::Clear(wgpu::Color::BLACK))]),
            match hand {
                Some((target, _)) => ("fog-hand", &self.hand, &targets.bind, vec![attachment(target, wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }))]),
                None => ("fog-blend", &self.blend, &targets.bind, vec![attachment(scene, wgpu::LoadOp::Load)]),
            },
        ] {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                multiview_mask: None,
                label: Some(label),
                color_attachments: &views,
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
