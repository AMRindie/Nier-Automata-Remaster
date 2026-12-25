//! A [`ModelAsset`] on the GPU: one vertex/index buffer pair per vertex group,
//! one bind group per material, and a draw per batch of the top LOD.
//!
//! Left to itself a model draws its most detailed level whole. Whoever
//! knows better which parts belong on screen (the game does, frame by frame)
//! can name them instead: [`GpuModel::pick`] and [`Instances::pick`].

use crate::lod::Levels;
use crate::renderer::Materials;
use crate::texture::{self, GpuTexture, Streamed};
use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use na_formats::flora::{self, Flora};
use na_formats::model::ModelAsset;
use na_formats::wmb::Material;
use crate::culling::{transform_aabb, Frustum, CAMERA_VIEW, VIEWS};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct GpuVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub tangent: [f32; 4],
    pub uv0: [f32; 2],
    pub uv1: [f32; 2],
    pub color: [u8; 4],
    /// Where the vertex is in its light map (the game's third UV set, which
    /// its `e` shaders read the light it bakes at runtime by), as halves.
    pub uv2: [u16; 2],
}

pub const VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 7] = wgpu::vertex_attr_array![
    0 => Float32x3, 1 => Float32x3, 2 => Float32x4, 3 => Float32x2, 4 => Float32x2, 5 => Unorm8x4, 18 => Float16x2
];

/// Where one draw's light is in the game's light maps, as the game hands it
/// to its `e` shaders (`RntBuffer` in `ps_fp_pbs00_xxexx`): `scale` and
/// `offset` take the vertex's light-map coordinates into the atlas
/// (`g_AryUvOffset`), `layer` is the atlas's layer (`g_RntUVParam.w`).
/// The lit pass reads them from one buffer for the frame (`light_rects` in
/// model.wgsl), a run of them for each batch of each model, one a placement.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct LightRect {
    pub scale: [f32; 2],
    pub offset: [f32; 2],
    pub layer: f32,
    /// 1 for a rect, 0 for none.
    pub on: f32,
    pub unused: [f32; 2],
}

/// The lit pass's immediates (`LightDraw` in model.wgsl): where the draw's
/// run of [`LightRect`]s starts in the frame's buffer, its placements'
/// one after the other; [`LightDraw::NONE`] for a draw that has none.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct LightDraw {
    pub first: u32,
    pub unused: [u32; 3],
}

impl LightDraw {
    pub const NONE: LightDraw = LightDraw { first: u32::MAX, unused: [0; 3] };
}

/// The bytes of the lit pass's immediates.
pub const LIGHT_IMMEDIATES: u32 = std::mem::size_of::<LightDraw>() as u32;

/// The most [`LightRect`]s a frame holds (the rest go without).
pub const MAX_LIGHT_RECTS: usize = 65536;

/// A float as a half (IEEE binary16), to the nearest; what is too large
/// for one is its infinity, what is too small nothing.
pub(crate) fn half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mant = bits & 0x7f_ffff;
    if v.is_nan() {
        return sign | 0x7e00;
    }
    if exp >= 31 {
        return sign | 0x7c00;
    }
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let m = mant | 0x80_0000;
        let shift = (14 - exp) as u32;
        return sign | ((m + (1 << (shift - 1))) >> shift) as u16;
    }
    // (A carry out of the mantissa goes on into the exponent, as it should.)
    sign | (((exp as u32) << 10 | mant >> 13) + ((mant >> 12) & 1)) as u16
}

/// A skinned vertex's bones, in a buffer of their own beside its
/// [`GpuVertex`]: slots into the draw's bone set, and their weights.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct GpuSkin {
    pub slots: [u8; 4],
    pub weights: [u8; 4],
}

pub const SKIN_ATTRIBUTES: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![6 => Uint8x4, 7 => Unorm8x4];
/// The per-draw stream of a skinned draw: where its bones start (and where
/// they did in the frame before), then its fade and its mark (see
/// [`PosedDraw`]).
pub const POSED_ATTRIBUTES: [wgpu::VertexAttribute; 8] = wgpu::vertex_attr_array![
    8 => Uint32x2, 9 => Float32x2, 10 => Float32x4, 11 => Float32x4, 12 => Float32x4, 13 => Float32x4, 14 => Float32x4, 15 => Float32x4
];
pub(crate) const POSED_BYTES: u64 = 112;

/// Per-material constants, mirrored by `Material` in `model.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct MaterialUniform {
    /// rgb; w = 1 replaces the albedo map (`g_bAlbedoOverWrite`), w = 2
    /// multiplies it (a replacement plant's tint).
    albedo_color: [f32; 4],
    /// glossiness, metallic, gloss override, metal override.
    pbr: [f32; 4],
    /// UV scale (`g_Tile_X/Y`); an unlit material's `g_Intensity`; for a
    /// plant, what its mask's thickness is scaled by (`g_Tickness`), and 0
    /// for what isn't one. Negative for a replacement plant's leaves, whose
    /// normals are their crown's and aren't turned round on a card's back.
    tile: [f32; 4],
    /// the alpha below which a cut-out is cut (0: it isn't one), use normal
    /// map, use occlusion map (`g_UseOcclusionMap`), unlit.
    flags: [f32; 4],
    /// has albedo, has mask, has normal, is a decal (its albedo's alpha is
    /// how much of it there is).
    present: [f32; 4],
    /// Layered materials: layer count (1 = plain), blend softness
    /// (`g_InterpolationRate`), 0 = PBS10 / 1 = PBS11 weighting, PBS11's
    /// "don't subtract layer-1 height" flag.
    layers: [f32; 4],
    /// Layer 2 tiling (xy, over uv1) and layer 3 tiling (zw, over uv1).
    layer_tile: [f32; 4],
    /// Glossiness of layers 1-3 (layer 1 only when its mask is overridden);
    /// fourth, 1 where the sun's shadow doesn't fall on the surface (the
    /// game's `g_ShadowParam.x` for the mesh: see [`GpuModel::set_sunless`]).
    layer_gloss: [f32; 4],
    /// Metalness of layers 1-3; fourth, which faces of a cut-out show (see
    /// [`Faces`]).
    layer_metal: [f32; 4],
    /// Detail normal tiling over uv1 (xy), use detail normal map, mask map
    /// reads uv1 (`g_UV2Use`).
    detail: [f32; 4],
    /// How the surface is lit, for the game's shaders that light it their
    /// own way: `shading[0].x` is the kind (see [`Shading`]), the rest that
    /// kind's numbers (see `fabric` in model.wgsl for hair and cloth).
    shading: [[f32; 4]; 5],
    /// How fast its textures slide over the surface, in u and v: layer 1 xy
    /// and layer 2 zw (the game's `g_UvAnimation1`/`2`), then its detail
    /// normals' (`g_DN_Animation1`/`2`), as the game's numbers: see
    /// `UV_ANIMATION` in model.wgsl. The game's `_Y` moves u and its `_X`
    /// v (measured: the desert's sand, (80, 30), drifts 30 in u and 80 in
    /// v). The desert's blown sand drifts so.
    animation: [[f32; 4]; 2],
    /// Wet where the vertex colour's alpha says (the game's `*w*` shader
    /// variants, for `g_UseEnvWet`; not with `g_UseObjWet`, whose levels the
    /// game sets at run time): on, unused, `g_WetMagAlbedo`,
    /// `g_WetConvergenceGlossiness`. See `wetness` in model.wgsl.
    wet: [f32; 4],
    /// The sea's waves as the game sets them for its draw this frame (its
    /// `vs_wtr02`'s `g_WaveParam1`, `g_WaveGeneratePos1`, `g_WaveParam2`,
    /// `g_WaveGeneratePos2`, `g_WaveOtherParam`: [`GpuModel::wave_water`]);
    /// the last's w is 1 where there are any. See `sea_wave` in model.wgsl.
    waves: [[f32; 4]; 5],
}

/// The kinds of lighting `shading[0].x` names in the material's uniform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shading {
    /// As the game's `ps_fp_pbs*`: what everything else is.
    Plain = 0,
    /// `ps_fp_hair01`: two highlights stretched along the strands, the
    /// second shifted along them and tinted, a sheen of the hair's own hue
    /// at the rim.
    Hair = 1,
    /// `ps_fp_cloth`: one highlight, stretched or not, and the sheen.
    Cloth = 2,
    /// `ps_fp_skin*`: light scattered under the skin, skin's own highlight,
    /// light through thin parts from behind, and a coloured shade in its
    /// creases (see `skin_light` in model.wgsl).
    Skin = 3,
    /// `ps_fp_eye`: the iris seen through the cornea, deeper in by the
    /// parallax map, each with its own highlight (see `eye` in model.wgsl).
    Eye = 4,
    /// An unlit colour multiplied into what is behind it ([`GpuMaterial::multiply`]).
    Multiply = 5,
    /// `ps_fp_wtr00` (still water) and `ps_fp_wtr02` (the sea): see
    /// `fs_water` in model.wgsl and [`Shading::water`].
    Water = 6,
    /// `ps_fp_wtr01`: waterfalls, foam and blown sand, a surface laid over
    /// what is behind it as see-through as it faces the eye.
    Foam = 7,
}

impl Shading {
    /// A water material's numbers (`ps_fp_wtr00/01/02`'s `PSParamBuffer1`):
    /// [0] the kind, how far its normals bend what is seen through it
    /// (`g_RefractStregth`), how much of that shows (`g_RefractBlend`), over
    /// how many metres of depth behind it its edge fades in
    /// (`g_SFParticleIntensity`); [1] the fog between the eye and the
    /// surface (`g_CamToSurface*`: colour, near); [2] between the surface
    /// and the bottom (`g_SurfaceToBottom*`: colour, near); [3] their far
    /// distances, then the blend of its second albedo map
    /// (`g_InterpolationRate`); [4] how see-through it is at a glance
    /// (`g_FresnelExpU/V`, `g_TranslucentStrength`, `g_TranslucentPow`).
    /// `level`: the world tile level the model is of (`wd1` 1, `wd4` 4; 0
    /// for what isn't a tile), for the debug view.
    fn water(m: &Material, foam: bool, level: f32) -> [[f32; 4]; 5] {
        let v = |name: &str, otherwise: f32| var(m, name).unwrap_or(otherwise);
        [
            [(if foam { Shading::Foam } else { Shading::Water }) as u32 as f32, v("g_RefractStregth", 0.1), v("g_RefractBlend", 0.2), v("g_SFParticleIntensity", 0.5).abs().max(1e-3)],
            [v("g_CamToSurfaceFogColor_X", 1.0), v("g_CamToSurfaceFogColor_Y", 1.0), v("g_CamToSurfaceFogColor_Z", 1.0), v("g_CamToSurfaceNearZ", 0.0)],
            [v("g_SurfaceToBottomFogColor_X", 0.01), v("g_SurfaceToBottomFogColor_Y", 0.02), v("g_SurfaceToBottomFogColor_Z", 0.02), v("g_SurfaceToBottomNearZ", 0.0)],
            [v("g_CamToSurfaceFarZ", 10000.0), v("g_SurfaceToBottomFarZ", 15.0), v("g_InterpolationRate", 0.1).max(1e-3), level],
            [v("g_FresnelExpU", 0.0), v("g_FresnelExpV", 0.0), v("g_TranslucentStrength", 1.0), v("g_TranslucentPow", 30.0)],
        ]
    }

    /// The numbers of the game's hair and cloth shaders, from the
    /// material's variables. Laid out as model.wgsl's `fabric` reads them.
    fn fabric(m: &Material, kind: ShaderKind) -> [[f32; 4]; 5] {
        let v = |name: &str, otherwise: f32| var(m, name).unwrap_or(otherwise);
        let hair = kind == ShaderKind::Hair;
        [
            if hair {
                [Shading::Hair as u32 as f32, v("g_SecondaryMetalic", 0.0), v("g_SecondaryGlossiness", 0.0), v("g_SecondarySpecShift", 0.0)]
            } else {
                [Shading::Cloth as u32 as f32, v("g_FuzzShadowLowerLimit", 1.0), on(m, "g_FuzzMul"), on(m, "g_FuzzReverse")]
            },
            [v("g_HilIghtIntensity", 1.0), v("g_FuzzExponent", 1.0), v("g_FuzzMaskEffective", 1.0).max(1e-3), v("g_EnvRoughnessHosei", 1.0)],
            [v("g_AnisoLightMode", 0.0), v("g_Anisotropic", 0.0), v("g_AnisoLightMode2", 0.0), if hair { v("g_SpecShift", 0.0) } else { 0.0 }],
            [v("g_Anisotropic_X", 0.0), v("g_Anisotropic_Y", 0.0), v("g_NoiseTile_X", 1.0), v("g_NoiseTile_Y", 1.0)],
            [v("g_FuzzColorCorrection_X", 1.0), v("g_FuzzColorCorrection_Y", 1.0), v("g_FuzzColorCorrection_Z", 1.0), 0.0],
        ]
    }

    /// The numbers of the game's skin shaders (`g_SkinPram`,
    /// `g_OcclusionPram`, `g_SSSSSPram`), laid out as model.wgsl's
    /// `skin_light` reads them.
    fn skin(m: &Material) -> [[f32; 4]; 5] {
        let v = |name: &str, otherwise: f32| var(m, name).unwrap_or(otherwise);
        [
            [Shading::Skin as u32 as f32, v("g_rho_s", 1.0), v("g_tuneCurvature", 1.0), on(m, "g_bUseCurvatureMap")],
            [v("g_OcclusionColor_X", 1.0), v("g_OcclusionColor_Y", 1.0), v("g_OcclusionColor_Z", 1.0), v("g_EnvRoughnessHosei", 1.0)],
            [v("g_TransMissionColor_X", 0.0), v("g_TransMissionColor_Y", 0.0), v("g_TransMissionColor_Z", 0.0), 0.0],
            [0.0; 4],
            [0.0; 4],
        ]
    }

    /// The numbers of the game's eye shader (`g_OtherPram.zw`,
    /// `g_EyeParam`), laid out as model.wgsl reads them.
    fn eye(m: &Material) -> [[f32; 4]; 5] {
        let v = |name: &str, otherwise: f32| var(m, name).unwrap_or(otherwise);
        [
            [Shading::Eye as u32 as f32, v("g_GlossinessIris", 0.4), v("g_MetallicIris", 0.0), v("g_LightIrisIntensity", 0.0)],
            [v("g_ParallaxStrength", 0.0), v("g_AddEnvCubeIntensity", 0.0), 0.0, 0.0],
            [0.0; 4],
            [0.0; 4],
            [0.0; 4],
        ]
    }
}

/// Which faces of a cut-out are drawn, in `layer_metal[3]` of its uniform.
/// The game culls on every draw it makes of the scene (frame traces of
/// 2026-10-21..26: back faces everywhere, front faces for `Plt01`'s leaves),
/// and its leaves are built for that: many cards are stored twice, back to
/// back, often with other leaves on each side (`bg2042`: 757 such pairs of
/// 1840 leaf triangles; `bg2043`'s `Plt01` leaves, 29479 of 29888), and
/// clumps are closed shapes whose far side culling takes away. Drawn from
/// both sides, those showed twice over: leaves through the holes of other
/// leaves. Ours are culled in the shader (`culled` in model.wgsl), so only
/// cut-outs: opaque pipelines draw both sides, and a replacement plant's
/// wood is wound the other way about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Faces {
    /// Both: what the game's cut-outs aren't, a replacement plant's leaves
    /// (one card for both sides), and characters'
    /// hair and cloth, whose backs are their rim's sheen (`fs_main`).
    Both = 0,
    /// Those whose winding is the game's front (clockwise), as the normals
    /// face.
    Front = 1,
    /// The others: `Plt01`'s leaves, spread from a point to face the eye.
    Back = 2,
}

impl Faces {
    fn of(m: &Material, kind: ShaderKind, alpha_test: bool) -> Faces {
        if !alpha_test || matches!(kind, ShaderKind::Hair | ShaderKind::Cloth | ShaderKind::Skin | ShaderKind::Eye) {
            Faces::Both
        } else if m.shader.to_ascii_uppercase().starts_with("PLT01") {
            Faces::Back
        } else {
            Faces::Front
        }
    }
}

/// The game's shader families, from the material's shader name prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderKind {
    Pbs,
    Skin,
    Hair,
    Cloth,
    Eye,
    Plant,
    Water,
    Glass,
    /// `CNS00`: constant color, unlit.
    Constant,
    /// `NULL00`: never drawn.
    Null,
    Other,
}

impl ShaderKind {
    pub fn of(shader: &str) -> ShaderKind {
        let s = shader.to_ascii_uppercase();
        let prefixes = [
            ("PBS", ShaderKind::Pbs),
            ("SKN", ShaderKind::Skin),
            ("HAIR", ShaderKind::Hair),
            ("CLT", ShaderKind::Cloth),
            ("EYE", ShaderKind::Eye),
            ("PLT", ShaderKind::Plant),
            ("WTR", ShaderKind::Water),
            ("GLS", ShaderKind::Glass),
            ("CNS", ShaderKind::Constant),
            ("NULL", ShaderKind::Null),
        ];
        prefixes.iter().find(|(p, _)| s.starts_with(p)).map_or(ShaderKind::Other, |&(_, k)| k)
    }
}

struct GroupBuffers {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    /// Leaves stored as points that the vertex shader spreads into cards:
    /// no triangles a ray could meet as they are.
    cards: bool,
    /// For such leaves, on a device that traces rays: each card spread out
    /// once, turned its own way ([`spread_cards`]), three floats a vertex.
    /// What rays meet of them.
    ray_positions: Option<wgpu::Buffer>,
    /// For a group with bones: a [`GpuSkin`] per vertex.
    skin: Option<wgpu::Buffer>,
}

pub struct GpuMaterial {
    pub name: String,
    pub kind: ShaderKind,
    pub alpha_test: bool,
    /// `g_Decal`: laid over what is behind it by its albedo's alpha (road
    /// damage, stains, posters). The game draws these after everything
    /// opaque, blended, and not in its depth pre-pass; so do we.
    pub decal: bool,
    /// `g_UseMultiplicationBlend` (technique "Multiplication"): what is
    /// behind it is multiplied by its colour, white leaving it be (a
    /// character's eyeshadow and lashes over the eyes). Drawn among the
    /// decals, with a blend of its own.
    pub multiply: bool,
    /// An editor helper (area cube, marker plane): unlit with core's
    /// placeholder texture and no colour override. Never drawn in the main
    /// pass.
    pub hidden: bool,
    /// False for water and glass, and where the material sets `g_OffShadowCast`.
    pub casts_shadow: bool,
    /// Casts though it sets `g_OffShadowCast`, the game casting its model's
    /// `SHADOW` proxy for it: from both sides, as the proxy (a closed hull)
    /// would, for a floor of one side seen from below is a ceiling.
    pub cast_for_proxy: bool,
    /// `ps_fp_wtr01`'s surfaces (waterfalls, foam, blown sand, a forest's
    /// fallen leaves): ours though the game's water is the game's
    /// ([`GpuModel::water_parts`]).
    pub foam: bool,
    /// `ps_fp_wtr02`'s: the sea, which rises in waves ([`GpuModel::wave_water`]).
    pub(crate) sea: bool,
    /// A cut-out that rays can be sent against: it has triangles (it isn't
    /// leaves stored as points for the vertex shader to spread into cards),
    /// and a mask of where it is hole ([`GpuModel::tri_colours`]).
    pub traced_cut: bool,
    /// Its colour on the whole, linear: what light a ray that meets it
    /// takes on (global illumination needs no more of a surface).
    pub mean_albedo: [f32; 3],
    /// For what glows (the game's unlit `CNS` materials): what its colour is
    /// multiplied by to be the light it gives off, in our units (as the lit
    /// pass draws it: `g_Intensity` times `UNLIT_SCALE`). 0 for the rest. A
    /// path that meets it takes that light on (path.wgsl).
    pub(crate) emission: f32,
    /// Its albedo map (layer 1's, for a layered one), for what a ray sees
    /// of its pattern where it meets it (`rt_reflect.wgsl`).
    pub(crate) albedo: Option<HitAlbedo>,
    bind_group: wgpu::BindGroup,
    /// The same, for a mesh the sun's shadow doesn't fall on.
    sunless_bind_group: wgpu::BindGroup,
    /// What the two were made of, where a streamed texture is among it:
    /// they are made anew when its mips on the GPU change.
    binding: Option<Box<Binding>>,
    /// For water: the two's uniforms, where the game's slides of its
    /// textures are written ([`GpuModel::slide_water`]).
    slides: Option<[wgpu::Buffer; 2]>,
}

/// Which bind group a draw's material is set in: 1, but 3 in the lit pass's
/// pipelines that send rays for reflections, where the rays' world and maps
/// are group 1. wgpu sets every group after the one a draw changes over
/// again, with all it holds: the rays' (two worlds and their maps) after
/// the material of every draw made submitting a frame take 20 ms, against
/// 4 without them (2026-11-04). Set by the renderer around those draws.
pub(crate) static MATERIAL_GROUP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

fn material_group() -> u32 {
    MATERIAL_GROUP.load(std::sync::atomic::Ordering::Relaxed)
}

/// A material's albedo map as rays see it: the texture itself, as the GPU
/// holds it when the rays are traced (a streamed one's mips change).
#[derive(Clone)]
pub(crate) enum HitAlbedo {
    Fixed(std::sync::Arc<GpuTexture>),
    Streamed(std::sync::Arc<Streamed>),
}

impl HitAlbedo {
    /// What tells one map from another.
    pub(crate) fn key(&self) -> usize {
        match self {
            HitAlbedo::Fixed(texture) => std::sync::Arc::as_ptr(texture) as usize,
            HitAlbedo::Streamed(texture) => std::sync::Arc::as_ptr(texture) as *const u8 as usize,
        }
    }

    pub(crate) fn current(&self) -> std::sync::Arc<GpuTexture> {
        match self {
            HitAlbedo::Fixed(texture) => texture.clone(),
            HitAlbedo::Streamed(texture) => texture.current(),
        }
    }
}

/// A material's bind groups as made: their uniforms, and each texture slot's
/// view (by [`Materials::bind_group`]'s order), with the generation of each
/// streamed texture it was made with.
struct Binding {
    label: String,
    buffers: [wgpu::Buffer; 2],
    views: [Bound; 9],
}

enum Bound {
    Fixed(wgpu::TextureView),
    /// The texture, whether its colour (sRGB) view is the one, and the
    /// generation bound.
    Streamed(std::sync::Arc<Streamed>, bool, u64),
}

/// A streamed texture of a model's, as the planner (`crate::stream`) sees
/// it: the batches it is drawn on, each with how many of its texels lie on
/// a metre of the batch at most (at its full size, in the model's own
/// units).
pub(crate) struct StreamUse {
    pub(crate) texture: std::sync::Arc<Streamed>,
    pub(crate) batches: Vec<(u32, f32)>,
}

impl GpuMaterial {
    /// Makes its bind groups anew if a streamed texture of its has changed
    /// since they were made.
    fn rebind(&mut self, device: &wgpu::Device, materials: &Materials) {
        let Some(binding) = &mut self.binding else { return };
        if !binding.views.iter().any(|bound| matches!(bound, Bound::Streamed(texture, _, generation) if texture.generation() != *generation)) {
            return;
        }
        let held: Vec<Option<std::sync::Arc<GpuTexture>>> = binding.views.iter().map(|bound| matches!(bound, Bound::Streamed(..)).then(|| match bound {
            Bound::Streamed(texture, ..) => texture.current(),
            Bound::Fixed(_) => unreachable!(),
        })).collect();
        let views: [&wgpu::TextureView; 9] = std::array::from_fn(|i| match (&binding.views[i], &held[i]) {
            (Bound::Fixed(view), _) => view,
            (Bound::Streamed(_, colour, _), Some(texture)) => if *colour { texture.color_view() } else { &texture.view },
            (Bound::Streamed(..), None) => unreachable!(),
        });
        self.bind_group = materials.bind_group_on(device, &binding.label, &binding.buffers[0], views);
        self.sunless_bind_group = materials.bind_group_on(device, &binding.label, &binding.buffers[1], views);
        for bound in &mut binding.views {
            if let Bound::Streamed(texture, _, generation) = bound {
                *generation = texture.generation();
            }
        }
    }

    /// What a ray takes on from it: its colour on the whole (rgb), and in
    /// w's bits (not its value) 1 for a solid surface, whose back is its
    /// inside, or 0 for a thin one (a leaf, a cut-out card), seen from
    /// either side. The ray world puts where its triangles' own colours
    /// are in the bits above ([`crate::rt::World`]).
    pub(crate) fn ray_colour(&self) -> [f32; 4] {
        let thin = self.alpha_test || self.kind == ShaderKind::Plant;
        [self.mean_albedo[0], self.mean_albedo[1], self.mean_albedo[2], f32::from_bits(!thin as u32)]
    }
}

#[derive(Debug, Clone)]
pub struct Draw {
    pub group: usize,
    pub indices: Range<u32>,
    /// Which of its group's vertices those indices name, from the lowest to
    /// past the highest: for a draw that bones bend (empty for any other).
    pub vertices: Range<u32>,
    pub material: usize,
    pub mesh: usize,
    /// Which of the model's bone sets bends it, if any.
    pub bone_set: Option<u32>,
}

/// One vertex group of a model as an acceleration structure: see
/// [`GpuModel::blas`].
pub(crate) struct BlasParts {
    group: usize,
    /// Its placements' instance mask: [`crate::rt::CASTS`], or
    /// [`crate::rt::LIGHT_ONLY`] for what casts no shadow (rays towards the
    /// sun leave it out; those of the light in the shade and reflections
    /// meet it).
    pub(crate) mask: u8,
    pub(crate) blas: wgpu::Blas,
    sizes: Vec<wgpu::BlasTriangleGeometrySizeDescriptor>,
    /// Where each geometry's indices begin in the group's index buffer.
    firsts: Vec<u32>,
    pub(crate) triangles: u64,
    /// Each geometry's colour, as a ray takes it on ([`GpuMaterial::ray_colour`]).
    pub(crate) colours: Vec<[f32; 4]>,
    /// Where each geometry's triangles' colours begin in the model's
    /// [`GpuModel::tri_colours`].
    pub(crate) tri_firsts: Vec<u32>,
    /// For a cut-out geometry: where its triangles' uv0s begin, and its
    /// mask, in the same words.
    pub(crate) cuts: Vec<Option<(u32, u32)>>,
    /// For a geometry with an albedo map: where its triangles' uv0s begin
    /// in the same words, the map, and how many of those uvs (tiled) a
    /// metre of it spans (0: not known).
    pub(crate) surfaces: Vec<Option<(u32, HitAlbedo, f32)>>,
    /// Each geometry's [`GpuMaterial::emission`].
    pub(crate) emission: Vec<f32>,
}

/// Which of a model's draw lists to record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawList {
    /// The most detailed visible LOD.
    Main,
    /// The `SHADOW` LOD's low-poly casters where the model has one, else Main.
    Shadow,
}

/// Where the game's cut-out materials are cut: its own shaders
/// (`zmap_ps_oxxxx`, `ps_fp_*_b*`, `shadowcast_ps_oxxxx`) all discard below
/// this alpha.
const GAME_ALPHA_CUT: f32 = 0.8;
/// Where a replacement plant's leaves are cut: their atlases' alpha is
/// coverage, averaged down the mips, and half is where a leaf's edge is.
const FLORA_ALPHA_CUT: f32 = 0.45;

/// `core/core`'s placeholder ("no icon") texture. Unlit materials showing it
/// mark helpers the game never draws.
const PLACEHOLDER_TEXTURE: u32 = 0x6b4c_494d;

/// For each of `batches`, the fine tile it stands in for far off, if the
/// model is a coarse world tile ([`na_formats::world::stand_ins`]).
fn stand_ins(name: &str, meshes: &[String], batches: &[Draw]) -> Vec<Option<u32>> {
    let drawn = batches.iter().map(|draw| meshes.get(draw.mesh).map_or("", String::as_str));
    na_formats::world::stand_ins(name, drawn).map_or_else(|| vec![None; batches.len()], |tiles| tiles.into_iter().map(Some).collect())
}

pub struct GpuModel {
    /// The batches the sun's shadow doesn't fall on, by their group and
    /// first index ([`GpuModel::set_sunless`]).
    sunless: std::collections::HashSet<(usize, u32)>,
    pub name: String,
    groups: Vec<GroupBuffers>,
    pub draws: Vec<Draw>,
    /// From the model's `SHADOW` LOD; empty if it has none.
    pub shadow_draws: Vec<Draw>,
    /// Model-space bounds of each draw, parallel to `draws` / `shadow_draws`.
    draw_bounds: Vec<(Vec3, Vec3)>,
    shadow_draw_bounds: Vec<(Vec3, Vec3)>,
    /// Model-space bounds of everything the shadow list draws.
    shadow_bounds: (Vec3, Vec3),
    pub materials: Vec<GpuMaterial>,
    pub mesh_names: Vec<String>,
    pub mesh_visible: Vec<bool>,
    /// With the bridge: the ranges of indices (vertex group, first, count)
    /// of its water the game drew of this model the frame before, which are
    /// all of ours it draws; `None`: all of its water (the viewer).
    pub water_shown: std::cell::RefCell<Option<Vec<(u32, u32, u32)>>>,
    /// With the bridge: the water batches of a coarse tile that stand in
    /// for fine tiles the game draws as themselves now, which have water of
    /// their own (ascending): left out.
    pub water_hidden: std::cell::RefCell<Vec<u32>>,
    /// For a replacement that stands in for some of a model's meshes only
    /// (the trees of a world tile): which of that model's batches those
    /// are, ascending. Empty for one that replaces its model whole, and for
    /// the game's own models.
    pub replaces: Vec<u32>,
    /// Bounds of everything the draws touch.
    pub bounds: (Vec3, Vec3),
    /// Every batch of the model, at every level of detail, for drawing a
    /// chosen few of them (see [`GpuModel::pick`]).
    batches: Vec<Draw>,
    batch_bounds: Vec<(Vec3, Vec3)>,
    /// Whether each of `batches` is one of the `SHADOW` LOD's proxies.
    batch_proxy: Vec<bool>,
    /// Of a coarse world tile: for each of `batches`, the fine tile it
    /// stands in for far off ([`stand_ins`]); `None` for every batch of
    /// anything else.
    stand_in: Vec<Option<u32>>,
    /// (vertex group, first index, index into `batches`), sorted.
    batch_order: Vec<(u32, u32, u32)>,
    /// Which mesh and level of detail each of `batches` draws.
    pub levels: Levels,
    /// Each bone's parent and where it stands in the model at rest.
    skeleton: Vec<(Option<u16>, Vec3)>,
    /// The model's bone sets: for each, the bone each of its slots is.
    bone_sets: Vec<Vec<u16>>,
    /// Every triangle's colour as a ray takes it on (see [`RayPaint`]),
    /// packed by [`pack_colour`], and the way it faces in the model's own
    /// space (its vertices' normals on the whole, by [`pack_normal`]; 0 for
    /// none), two words a triangle, group after group; and where each vertex
    /// group's begin (in triangles).
    tri_colours: Vec<u32>,
    group_tri_base: Vec<u32>,
    /// For a vertex group with cut-outs in it: where (in words of
    /// `tri_colours`) its triangles' uv0s begin, three words a triangle
    /// (each corner's as two halves, the triangle moved by whole tiles to
    /// lie near the origin); and for each cut-out material, where its mask
    /// begins (a word of width and height, then a bit a texel, 1 for what
    /// isn't hole).
    group_uv_base: Vec<Option<u32>>,
    mask_of: Vec<Option<u32>>,
    /// Of each batch that rays see the pattern of, by its vertex group and
    /// first index: its tiled uvs to a metre ([`BlasParts::surfaces`]).
    uv_density: HashMap<(usize, u32), f32>,
    /// Its streamed textures, for the planner.
    pub(crate) streams: Vec<StreamUse>,
    _textures: HashMap<u32, std::sync::Arc<Streamed>>,
}

/// A texture at a small mip, its texels linear, for the colour a ray takes
/// on where it meets a triangle.
struct Coarse {
    width: u32,
    height: u32,
    texels: Vec<[f32; 4]>,
}

impl Coarse {
    /// The mip of `texture` that is the first at most 32 texels on its
    /// shorter side (but at least 4).
    fn of(texture: &na_formats::dds::Texture) -> Option<Coarse> {
        let fits = |mip: u32| texture.mip_extent(mip).0.min(texture.mip_extent(mip).1);
        let mip = (0..texture.mip_count).find(|&mip| fits(mip) <= 32).filter(|&mip| fits(mip) >= 4).or_else(|| (0..texture.mip_count).rev().find(|&mip| fits(mip) >= 4)).unwrap_or(0);
        let (width, height) = texture.mip_extent(mip);
        let rgba = texture.decode_rgba8(0, mip)?;
        let linear = |c: u8| {
            let c = c as f32 / 255.0;
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        let texels: Vec<[f32; 4]> = rgba.chunks_exact(4).map(|p| [linear(p[0]), linear(p[1]), linear(p[2]), p[3] as f32 / 255.0]).collect();
        (texels.len() == (width * height) as usize && !texels.is_empty()).then_some(Coarse { width, height, texels })
    }

    /// The texel at `uv`, the texture repeating.
    fn at(&self, uv: [f32; 2]) -> [f32; 4] {
        let wrap = |t: f32, n: u32| (((t - t.floor()) * n as f32) as u32).min(n - 1);
        self.texels[(wrap(uv[1], self.height) * self.width + wrap(uv[0], self.width)) as usize]
    }

    fn mean(&self) -> [f32; 4] {
        let sum = self.texels.iter().fold([0.0f32; 4], |s, t| std::array::from_fn(|c| s[c] + t[c]));
        sum.map(|s| s / self.texels.len() as f32)
    }
}

/// How a material colours the triangles it is on, for rays: as the game's
/// shaders blend it (`ps_fp_pbs10/11`: layer 1 by its texture over uv0, the
/// others, which tile finely over uv1, by their colour on the whole, height
/// blended by the vertex colour), at one point a triangle, its middle.
struct RayPaint {
    first: Option<Coarse>,
    tile: [f32; 2],
    /// Layer 2's colour on the whole and its mean height (alpha); layer 3's.
    second: Option<[f32; 4]>,
    third: Option<[f32; 4]>,
    pbs11: bool,
    no_height: bool,
    soft: f32,
    /// The material's own colour, and whether it replaces (1) or multiplies
    /// (2) the texture's, as `MaterialUniform::albedo_color`.
    over: [f32; 4],
    fallback: [f32; 3],
}

impl RayPaint {
    fn of(m: &Material, asset: &ModelAsset, fallback: [f32; 3]) -> RayPaint {
        let kind = ShaderKind::of(&m.shader);
        let texture = |name: &str| m.texture(name).and_then(|id| asset.textures.get(&id));
        let first = texture("g_AlbedoMap").or_else(|| texture("g_AlbedoMap1"));
        let layered = kind == ShaderKind::Pbs;
        let mean = |name: &str| texture(name).and_then(Coarse::of).map(|coarse| coarse.mean());
        let second = if layered { mean("g_AlbedoMap2") } else { None };
        let third = if layered && second.is_some() { mean("g_AlbedoMap3") } else { None };
        let tile = if second.is_some() {
            [var(m, "g_MaterialTile1_X").unwrap_or(1.0), var(m, "g_MaterialTile1_Y").unwrap_or(1.0)]
        } else {
            [var(m, "g_Tile_X").unwrap_or(1.0), var(m, "g_Tile_Y").unwrap_or(1.0)]
        };
        RayPaint {
            tile,
            second,
            third,
            pbs11: m.shader.to_ascii_uppercase().starts_with("PBS11"),
            no_height: on(m, "g_DisableBlendAlpha") > 0.0,
            soft: var(m, "g_InterpolationRate").unwrap_or(0.1).max(1e-3),
            over: [
                var(m, "g_AlbedoColor_X").unwrap_or(1.0),
                var(m, "g_AlbedoColor_Y").unwrap_or(1.0),
                var(m, "g_AlbedoColor_Z").unwrap_or(1.0),
                if first.is_none() { 1.0 } else { on(m, "g_bAlbedoOverWrite") },
            ],
            first: first.and_then(Coarse::of),
            fallback,
        }
    }

    /// How much of a cut-out triangle at `uv` stops a ray: its texture's
    /// alpha there, at the small mip, which is about the share of it that
    /// isn't hole.
    fn coverage(&self, uv: [f32; 2]) -> f32 {
        self.first.as_ref().map_or(1.0, |first| first.at([uv[0] * self.tile[0], uv[1] * self.tile[1]])[3])
    }

    /// The colour (linear) at `uv` (uv0), where the vertex colour is
    /// `paint` (0 to 1).
    fn colour(&self, uv: [f32; 2], paint: [f32; 4]) -> [f32; 3] {
        let over = self.over;
        if over[3] > 0.5 && over[3] < 1.5 {
            return [over[0], over[1], over[2]];
        }
        let Some(first) = &self.first else { return self.fallback };
        let one = first.at([uv[0] * self.tile[0], uv[1] * self.tile[1]]);
        let mut rgb = [one[0], one[1], one[2]];
        if let Some(second) = self.second {
            let w2 = if self.pbs11 {
                let h1 = if self.no_height { 0.0 } else { one[3] };
                ((paint[0] - h1) / self.soft).clamp(0.0, 1.0) * second[3]
            } else {
                ((paint[0] - one[3]) / self.soft).clamp(0.0, 1.0)
            };
            rgb = std::array::from_fn(|c| rgb[c] + (second[c] - rgb[c]) * w2);
            if let Some(third) = self.third {
                let w3 = ((paint[1] - second[3]) / self.soft).clamp(0.0, 1.0);
                rgb = std::array::from_fn(|c| rgb[c] + (third[c] - rgb[c]) * w3);
            }
        }
        if over[3] > 1.5 {
            rgb = std::array::from_fn(|c| rgb[c] * over[c]);
        }
        rgb
    }
}

/// A way as four signed bytes (`unpack4x8snorm` in `ddgi_update.wgsl`), the
/// fourth 127 so that no packed way is 0.
fn pack_normal(n: Vec3) -> u32 {
    let n = n.normalize_or_zero();
    if n == Vec3::ZERO {
        return 0;
    }
    let byte = |c: f32| ((c.clamp(-1.0, 1.0) * 127.0).round() as i8) as u8 as u32;
    byte(n.x) | byte(n.y) << 8 | byte(n.z) << 16 | 127 << 24
}

/// A float as the 16 bits of a half (`unpack2x16float`): near enough for
/// texture coordinates kept within a few tiles of the origin.
fn half_bits(x: f32) -> u32 {
    if x == 0.0 || !x.is_finite() {
        return 0;
    }
    let bits = x.to_bits();
    let sign = (bits >> 16) & 0x8000;
    let exponent = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mantissa = bits & 0x7f_ffff;
    if exponent <= 0 {
        return sign;
    }
    if exponent >= 31 {
        return sign | 0x7bff;
    }
    sign | (exponent as u32) << 10 | (mantissa + 0x1000) >> 13
}

/// A triangle's three uv0s (times `tile`), moved by whole tiles to lie
/// near the origin, as three words of two halves each.
fn pack_uvs(corners: [[f32; 2]; 3], tile: [f32; 2]) -> [u32; 3] {
    let uv = corners.map(|c| [c[0] * tile[0], c[1] * tile[1]]);
    let shift = [0, 1].map(|k| uv.iter().map(|c| c[k]).fold(f32::MAX, f32::min).floor());
    uv.map(|c| half_bits(c[0] - shift[0]) | half_bits(c[1] - shift[1]) << 16)
}

/// Where `texture` is hole, as rays see a cut-out: its alpha at a mip of
/// at most 128 texels a side, a bit a texel (1 for at least `cut`), after a
/// word of width and height.
fn cut_mask(texture: &na_formats::dds::Texture, cut: f32) -> Option<Vec<u32>> {
    let fits = |mip: u32| texture.mip_extent(mip).0.max(texture.mip_extent(mip).1);
    let mip = (0..texture.mip_count).find(|&mip| fits(mip) <= 128).unwrap_or(texture.mip_count.saturating_sub(1));
    let (width, height) = texture.mip_extent(mip);
    let rgba = texture.decode_rgba8(0, mip)?;
    if width == 0 || height == 0 || width > 0xffff || height > 0xffff || rgba.len() < (width * height * 4) as usize {
        return None;
    }
    let mut words = vec![0u32; 1 + ((width * height) as usize).div_ceil(32)];
    words[0] = width | height << 16;
    for (i, texel) in rgba.chunks_exact(4).take((width * height) as usize).enumerate() {
        if texel[3] as f32 >= cut * 255.0 {
            words[1 + i / 32] |= 1 << (i % 32);
        }
    }
    Some(words)
}

/// A linear colour as four bytes, each the square root of its channel (for
/// the dark end's sake): `ddgi_update.wgsl` unpacks and squares it. The
/// fourth is how much of the triangle stops a ray (1 for a solid one).
fn pack_colour(rgb: [f32; 3]) -> u32 {
    pack_colour_covering(rgb, 1.0)
}

fn pack_colour_covering(rgb: [f32; 3], coverage: f32) -> u32 {
    let byte = |c: f32| (c.clamp(0.0, 1.0).sqrt() * 255.0 + 0.5) as u32;
    byte(rgb[0]) | byte(rgb[1]) << 8 | byte(rgb[2]) << 16 | ((coverage.clamp(0.0, 1.0) * 255.0 + 0.5) as u32) << 24
}

/// Triangles smaller than this (square metres) are left out of a batch's
/// density: slivers that never cover enough pixels to be seen at the mip
/// their texture is read at.
const LEAST_AREA: f32 = 1e-5;

/// For the planner: each streamed texture of each material, with the
/// batches the material is drawn on and the most texels the texture lays
/// on a metre of each (the densest of uv0 and uv1 over the batch's
/// triangles, times the slot's tiling and the texture's side). Within one
/// material the density varies by tens of times (a tile's rocks: its
/// densest triangles ten times the 99th part in a hundred by area), so it
/// is the most, batch by batch. A batch with no area of its own (leaves
/// stored as points) has its textures read whole.
fn stream_uses(wmb: &na_formats::wmb::Wmb, batches: &[Draw], slots: &[Vec<(std::sync::Arc<Streamed>, f32)>]) -> Vec<StreamUse> {
    // Uv units a metre at most, batch by batch.
    let density: Vec<f32> = batches
        .iter()
        .map(|d| {
            let Some(group) = wmb.vertex_groups.get(d.group) else { return f32::INFINITY };
            let second = group.uv_sets() > 1;
            let indices = group.indices.get(d.indices.start as usize..d.indices.end as usize).unwrap_or(&[]);
            let mut most: Option<f32> = None;
            for corners in indices.chunks_exact(3) {
                let [Some(a), Some(b), Some(c)] = [0, 1, 2].map(|k| group.vertices.get(corners[k] as usize)) else { continue };
                let area = (Vec3::from(b.position) - Vec3::from(a.position)).cross(Vec3::from(c.position) - Vec3::from(a.position)).length() * 0.5;
                if area < LEAST_AREA {
                    continue;
                }
                let uv_area = |set: usize| {
                    let (p, q, r) = (glam::Vec2::from(a.uv[set]), glam::Vec2::from(b.uv[set]), glam::Vec2::from(c.uv[set]));
                    ((q - p).perp_dot(r - p) * 0.5).abs()
                };
                let density = (uv_area(0).max(if second { uv_area(1) } else { 0.0 }) / area).sqrt();
                if density.is_finite() {
                    most = Some(most.map_or(density, |m| m.max(density)));
                }
            }
            most.unwrap_or(f32::INFINITY)
        })
        .collect();
    let mut uses = Vec::new();
    for (material, slots) in slots.iter().enumerate() {
        let drawn: Vec<u32> = (0..batches.len() as u32).filter(|&b| batches[b as usize].material == material).collect();
        if drawn.is_empty() {
            continue;
        }
        for (texture, tile) in slots {
            let side = texture.side() as f32;
            uses.push(StreamUse { texture: texture.clone(), batches: drawn.iter().map(|&b| (b, density[b as usize] * tile * side)).collect() });
        }
    }
    uses
}

/// Leaves stored as points (`vs_plant01`'s), spread out for rays: each
/// corner where its card puts it, the card turned not to the eye, which a
/// ray has none of, but its own way, by where it stands. Leaves turned every
/// way stop rays from every way, as a crown does. Three floats a vertex.
fn spread_cards(vertices: &[na_formats::wmb::Vertex]) -> Vec<[f32; 3]> {
    vertices
        .iter()
        .map(|v| {
            let at = Vec3::from(v.position);
            // Two numbers from 0 to 1, the same for every corner of a card.
            let bits = at.to_array().map(f32::to_bits);
            let mut h = bits[0].wrapping_mul(0x9e37_79b1) ^ bits[1].wrapping_mul(0x85eb_ca77) ^ bits[2].wrapping_mul(0xc2b2_ae3d);
            h ^= h >> 15;
            h = h.wrapping_mul(0x2c1b_3c6d);
            h ^= h >> 12;
            let (u, w) = ((h & 0xffff) as f32 / 65535.0, (h >> 16) as f32 / 65535.0);
            // The card's face, evenly over the sphere; its right and up in it.
            let z = 1.0 - 2.0 * u;
            let r = (1.0 - z * z).max(0.0).sqrt();
            let turn = w * std::f32::consts::TAU;
            let face = Vec3::new(r * turn.cos(), z, r * turn.sin());
            let other = if face.y.abs() > 0.9 { Vec3::X } else { Vec3::Y };
            let right = other.cross(face).normalize();
            let up = face.cross(right);
            (at + right * v.card[0] + up * v.card[1] + face * v.card[2]).to_array()
        })
        .collect()
}

/// An unlit material's colour is in the game's light units; ours are a
/// tenth of them (`UNLIT_SCALE` in model.wgsl).
const UNLIT_SCALE: f32 = 0.1;

/// How much brighter the lit pass makes a plant than its colour says (its
/// sun isn't divided by pi: `PLANT_SUN` in model.wgsl, 0.6, against 1/pi):
/// a ray takes a plant's colour on as bright as it is seen.
const PLANT_BRIGHTER: f32 = 0.6 * std::f32::consts::PI;

fn var(m: &Material, name: &str) -> Option<f32> {
    m.variables.iter().find(|(n, _)| n == name).map(|&(_, v)| v)
}

fn on(m: &Material, name: &str) -> f32 {
    (var(m, name).unwrap_or(0.0) != 0.0) as u32 as f32
}

impl GpuModel {
    pub fn upload(device: &wgpu::Device, queue: &wgpu::Queue, materials: &Materials, asset: &ModelAsset) -> anyhow::Result<GpuModel> {
        let shared = materials;
        let wmb = &asset.wmb;
        // Of a world tile (`wd4/g40708`): its level.
        let tile_level = asset.path.split('/').find_map(|part| part.strip_prefix("wd").and_then(|n| n.parse::<u8>().ok())).map_or(0.0, f32::from);

        // A texture goes to the GPU only once a material's slot names it:
        // a model's archive holds others no slot of ours reads (cube maps,
        // the game's own lookup tables), which cost as much memory as any.
        // Each with what the GPU had of it when the materials were made.
        type Fetched = Option<(std::sync::Arc<Streamed>, std::sync::Arc<GpuTexture>)>;
        let textures: HashMap<u32, std::cell::OnceCell<Fetched>> = asset.textures.keys().map(|&id| (id, Default::default())).collect();
        let fetch = |id: u32| -> Option<&GpuTexture> {
            let (cell, tex) = (textures.get(&id)?, asset.textures.get(&id)?);
            cell.get_or_init(|| {
                texture::upload_shared(device, queue, &shared.textures, texture::content_key(tex), tex, &format!("{}:{id:08x}", asset.path), true)
                    .map_err(|e| log::warn!("skipping texture {id:08x}: {e}"))
                    .ok()
                    .map(|streamed| {
                        let current = streamed.current();
                        (streamed, current)
                    })
            })
            .as_ref()
            .map(|(_, current)| &**current)
        };
        // The streamed texture a slot's view was taken from.
        let streamed_of = |view: &GpuTexture| -> Option<std::sync::Arc<Streamed>> {
            textures.values().filter_map(|cell| cell.get()?.as_ref()).find(|(streamed, current)| streamed.streams() && std::ptr::eq(&**current, view)).map(|(streamed, _)| streamed.clone())
        };
        // Each material's slots' streamed textures, and how much each slot's
        // tiling multiplies the texels on a metre.
        let mut streamed_slots: Vec<Vec<(std::sync::Arc<Streamed>, f32)>> = Vec::new();

        // Which vertex groups are leaves stored as points, for the vertex
        // shader to spread out as the game's `vs_plant01` does: those that
        // carry the corners, and that only that shader's materials draw.
        let mut cards: Vec<Option<bool>> = vec![None; wmb.vertex_groups.len()];
        for lod in &wmb.lods {
            for (batch, d) in wmb.lod_draws(lod) {
                let plant01 = wmb.materials[d.material as usize].shader.to_ascii_uppercase().starts_with("PLT01");
                if let Some(of_group) = cards.get_mut(batch.vertex_group as usize) {
                    *of_group = Some(of_group.unwrap_or(true) && plant01);
                }
            }
        }
        let groups: Vec<GroupBuffers> = wmb
            .vertex_groups
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let colored = g.has_color();
                let card = g.has_cards() && cards[i] == Some(true);
                // Layers, occlusion and detail maps read uv1; a group with one
                // UV set would have them all sample a single texel.
                let second_uv = g.uv_sets() > 1;
                let vertices: Vec<GpuVertex> = g
                    .vertices
                    .iter()
                    .map(|v| GpuVertex {
                        position: v.position,
                        normal: v.normal,
                        // A leaf's corner rides where the tangent would,
                        // and a w beyond +-2 says so (`card_corner` in
                        // model.wgsl).
                        tangent: if card { [v.card[0], v.card[1], v.card[2], 3f32.copysign(v.tangent[3])] } else { v.tangent },
                        uv0: v.uv[0],
                        uv1: if second_uv { v.uv[1] } else { v.uv[0] },
                        // Without colours: white, and dry (alpha is wetness).
                        color: if colored { v.color } else { [255, 255, 255, 0] },
                        uv2: v.uv[2].map(half),
                    })
                    .collect();
                GroupBuffers {
                    cards: card,
                    ray_positions: (card && crate::rt::supported(device)).then(|| {
                        crate::gpu::buffer_init(device, queue, &wgpu::util::BufferInitDescriptor {
                            label: Some(&format!("{}:cards{i}", asset.path)),
                            contents: bytemuck::cast_slice(&spread_cards(&g.vertices)),
                            usage: crate::rt::build_input(device),
                        })
                    }),
                    vertices: crate::gpu::buffer_init(device, queue, &wgpu::util::BufferInitDescriptor {
                        label: Some(&format!("{}:vg{i}", asset.path)),
                        contents: bytemuck::cast_slice(&vertices),
                        usage: wgpu::BufferUsages::VERTEX | crate::rt::build_input(device) | crate::rt::bend_input(device),
                    }),
                    indices: crate::gpu::buffer_init(device, queue, &wgpu::util::BufferInitDescriptor {
                        label: Some(&format!("{}:ib{i}", asset.path)),
                        contents: bytemuck::cast_slice(&g.indices),
                        usage: wgpu::BufferUsages::INDEX | crate::rt::build_input(device),
                    }),
                    skin: g.has_skin().then(|| {
                        let skin: Vec<GpuSkin> = g.vertices.iter().map(|v| GpuSkin { slots: v.bone_slots, weights: v.bone_weights }).collect();
                        crate::gpu::buffer_init(device, queue, &wgpu::util::BufferInitDescriptor {
                            label: Some(&format!("{}:skin{i}", asset.path)),
                            contents: bytemuck::cast_slice(&skin),
                            usage: wgpu::BufferUsages::VERTEX | crate::rt::bend_input(device),
                        })
                    }),
                }
            })
            .collect();

        let proxied = wmb.shadow_lod().is_some();
        let materials = wmb
            .materials
            .iter()
            .map(|m| {
                let kind = ShaderKind::of(&m.shader);
                // Layered shaders (PBS11) name their slots g_AlbedoMap1/2,
                // g_NormalMap1/2; until layers are blended, layer 1 stands in.
                let slot = |name: &str| {
                    m.texture(name)
                        .or_else(|| m.texture(&format!("{name}1")))
                        .and_then(fetch)
                };
                let (albedo, mask, normal) = (slot("g_AlbedoMap"), slot("g_MaskMap"), slot("g_NormalMap"));
                let (light, detail) = (slot("g_LightMap"), slot("g_DetailNormalMap"));
                // A plant's table of what light comes through a leaf. Plants
                // have no layers, so it rides in the second layer's slot.
                let lut = slot("g_LUT").filter(|_| kind == ShaderKind::Plant);
                // Height-blended layers (decoded from ps_fp_pbs10/pbs11): layer
                // 1 tiles over uv0, the others over uv1; vertex colour R (and G
                // for the third layer) drives the blend against each layer's
                // height in its albedo alpha.
                let layer = |name: &str, n: u32| m.texture(&format!("{name}{n}")).and_then(fetch);
                let layer_count = match kind {
                    ShaderKind::Pbs if m.texture("g_AlbedoMap3").is_some() => 3,
                    ShaderKind::Pbs if m.texture("g_AlbedoMap2").is_some() => 2,
                    _ => 1,
                };
                let pbs11 = m.shader.to_ascii_uppercase().starts_with("PBS11");
                let tile = |n: u32, axis: &str| var(m, &format!("g_MaterialTile{n}_{axis}")).unwrap_or(1.0);
                // PBS11 packs both layers' tiling in g_MaterialTile1/2.
                let water = kind == ShaderKind::Water;
                let foam = water && m.shader.to_ascii_uppercase().starts_with("WTR01");
                let sea = water && m.shader.to_ascii_uppercase().starts_with("WTR02");
                let (tile1, tile2, tile3) = if layer_count > 1 {
                    ([tile(1, "X"), tile(1, "Y")], [tile(2, "X"), tile(2, "Y")], [tile(3, "X"), tile(3, "Y")])
                } else if water {
                    // Water: its albedo maps by g_MaterialTile1/2; its second
                    // and third normal maps (still water, the sea) or its two
                    // detail normals (foam) by these.
                    let (second, third) = if foam { ("g_DetailNormalTile1", "g_DetailNormalTile2") } else { ("g_NormalTile1", "g_NormalTile2") };
                    let pair = |name: &str| [var(m, &format!("{name}_X")).unwrap_or(1.0), var(m, &format!("{name}_Y")).unwrap_or(1.0)];
                    ([tile(1, "X"), tile(1, "Y")], pair(second), pair(third))
                } else {
                    ([var(m, "g_Tile_X").unwrap_or(1.0), var(m, "g_Tile_Y").unwrap_or(1.0)], [1.0; 2], [1.0; 2])
                };
                // `ps_fp_pbs20`'s pattern (`g_SpreadPatternMap`) rides in the
                // second layer's albedo slot: it has no layers.
                let spread = slot("g_SpreadPatternMap").filter(|_| kind == ShaderKind::Pbs && layer_count == 1);
                // A colour multiplied into what is behind it: a decal of a kind.
                let multiply = kind == ShaderKind::Constant && on(m, "g_UseMultiplicationBlend") > 0.0;
                let decal = on(m, "g_Decal") > 0.0 || multiply;
                // `g_1BitMask` alone: a plant without it (grass blades are
                // modelled, not cut out of cards) is drawn whole by the game.
                let alpha_test = !decal && on(m, "g_1BitMask") > 0.0;
                let uniform = MaterialUniform {
                    albedo_color: [
                        var(m, "g_AlbedoColor_X").unwrap_or(1.0),
                        var(m, "g_AlbedoColor_Y").unwrap_or(1.0),
                        var(m, "g_AlbedoColor_Z").unwrap_or(1.0),
                        if albedo.is_none() { 1.0 } else { on(m, "g_bAlbedoOverWrite") },
                    ],
                    // Layered shaders name layer 1's values g_Glossiness1 / g_Metallic1.
                    pbr: [
                        var(m, "g_Glossiness").or(var(m, "g_Glossiness1")).unwrap_or(0.3),
                        var(m, "g_Metallic").or(var(m, "g_Metallic1")).unwrap_or(0.0),
                        on(m, "g_bGlossinessOverWrite"),
                        on(m, "g_bMetalicOverWrite"),
                    ],
                    tile: [
                        tile1[0],
                        tile1[1],
                        var(m, "g_Intensity").unwrap_or(1.0),
                        if kind == ShaderKind::Plant { var(m, "g_Tickness").unwrap_or(1.0).max(1e-3) } else { 0.0 },
                    ],
                    flags: [
                        if alpha_test { GAME_ALPHA_CUT } else { 0.0 },
                        var(m, "g_UseNormalMap").map_or(1.0, |v| (v != 0.0) as u32 as f32),
                        on(m, "g_UseOcclusionMap"),
                        (kind == ShaderKind::Constant) as u32 as f32,
                    ],
                    present: [albedo.is_some() as u32 as f32, mask.is_some() as u32 as f32, normal.is_some() as u32 as f32, decal as u32 as f32],
                    layers: [
                        layer_count as f32,
                        var(m, "g_InterpolationRate").unwrap_or(0.1).max(1e-3),
                        pbs11 as u32 as f32,
                        on(m, "g_DisableBlendAlpha"),
                    ],
                    layer_tile: [tile2[0], tile2[1], tile3[0], tile3[1]],
                    layer_gloss: [
                        var(m, "g_Glossiness1").or(var(m, "g_Glossiness")).unwrap_or(0.3),
                        var(m, "g_Glossiness2").unwrap_or(0.3),
                        var(m, "g_Glossiness3").unwrap_or(0.3),
                        0.0,
                    ],
                    layer_metal: [
                        var(m, "g_Metallic1").or(var(m, "g_Metallic")).unwrap_or(0.0),
                        var(m, "g_Metallic2").unwrap_or(0.0),
                        var(m, "g_Metallic3").unwrap_or(0.0),
                        Faces::of(m, kind, alpha_test) as u32 as f32,
                    ],
                    detail: [
                        var(m, "g_DetailNormalTile_X").unwrap_or(1.0),
                        var(m, "g_DetailNormalTile_Y").unwrap_or(1.0),
                        if detail.is_some() { on(m, "g_UseDetailNormalMap") } else { 0.0 },
                        on(m, "g_UV2Use"),
                    ],
                    animation: {
                        // A plain material's one layer is `g_UvAnimation`.
                        let rate = |name: &str, axis: &str| var(m, &format!("{name}_{axis}")).unwrap_or(0.0);
                        let first = |name: &str, axis: &str| var(m, &format!("{name}1_{axis}")).or(var(m, &format!("{name}_{axis}"))).unwrap_or(0.0);
                        // Still water and the sea slide their second and third
                        // normal maps by g_Normal_Animation1/2.
                        let normals = if water && !foam { "g_Normal_Animation" } else { "g_DN_Animation" };
                        [
                            [first("g_UvAnimation", "Y"), first("g_UvAnimation", "X"), rate("g_UvAnimation2", "Y"), rate("g_UvAnimation2", "X")],
                            [first(normals, "Y"), first(normals, "X"), rate(&format!("{normals}2"), "Y"), rate(&format!("{normals}2"), "X")],
                        ]
                    },
                    waves: [[0.0; 4]; 5],
                    // (Water: its second albedo map's tiling, over uv1; and
                    // whether it is the sea, `ps_fp_wtr02`, which is lit as a
                    // surface rather than seen through: see `water` in
                    // model.wgsl; w: 1 once the game slides it, set by
                    // `slide_water`, never the sea flag's slot.)
                    wet: if water {
                        [tile(2, "X"), tile(2, "Y"), sea as u32 as f32, 0.0]
                    } else {
                        [
                            (on(m, "g_UseEnvWet") > 0.0 && on(m, "g_UseObjWet") == 0.0 && matches!(kind, ShaderKind::Pbs)) as u32 as f32,
                            0.0,
                            var(m, "g_WetMagAlbedo").unwrap_or(1.0),
                            var(m, "g_WetConvergenceGlossiness").unwrap_or(0.0),
                        ]
                    },
                    shading: match kind {
                        ShaderKind::Hair | ShaderKind::Cloth => Shading::fabric(m, kind),
                        ShaderKind::Skin => Shading::skin(m),
                        ShaderKind::Eye => Shading::eye(m),
                        ShaderKind::Water => Shading::water(m, foam, tile_level),
                        _ if multiply => [[Shading::Multiply as u32 as f32, 0.0, 0.0, 0.0], [0.0; 4], [0.0; 4], [0.0; 4], [0.0; 4]],
                        // The plain shader's light map on the sun (`g_UseLightMap`);
                        // and `ps_fp_pbs20`'s glow over a pattern (A2's when she
                        // rages): how far it fades in, how wide its band is, how
                        // it is laid over (1 added, 2 taken away, 3 multiplied,
                        // 0 in place), and whether there is a pattern.
                        _ => [
                            [Shading::Plain as u32 as f32, if light.is_some() { on(m, "g_UseLightMap") } else { 0.0 }, 0.0, 0.0],
                            [
                                var(m, "g_PatternBlendFallOff").unwrap_or(0.5).max(1e-4),
                                var(m, "g_PatternHilightRange").unwrap_or(0.5).max(1e-4),
                                if on(m, "g_AddBlend") > 0.0 {
                                    1.0
                                } else if on(m, "g_SubBlend") + on(m, "g_SubtractBlend") > 0.0 {
                                    2.0
                                } else if on(m, "g_MulBlend") + on(m, "g_MultiplyBlend") > 0.0 {
                                    3.0
                                } else {
                                    0.0
                                },
                                spread.is_some() as u32 as f32,
                            ],
                            [0.0; 4],
                            [0.0; 4],
                            [0.0; 4],
                        ],
                    },
                };
                // Skin has no layers either: its curvature map rides in the
                // second layer's normal slot, and the table of scattered
                // light (`crate::skin`) in the third's.
                // (The eye's parallax map rides in the same slot.)
                let curvature = match kind {
                    ShaderKind::Skin => slot("g_CurvatureMap"),
                    ShaderKind::Eye => slot("g_ParallaxMap"),
                    _ => None,
                };
                let skin = kind == ShaderKind::Skin;
                // Hair and cloth have no layers; their second mask (`g_MaskMap2`:
                // red, where the highlight is stretched; green, where the rim's
                // sheen shows) rides in the third layer's albedo slot.
                let mask2 = slot("g_MaskMap2").filter(|_| matches!(kind, ShaderKind::Hair | ShaderKind::Cloth));
                let d = &shared.defaults;
                let placeholder = m.texture("g_AlbedoMap") == Some(PLACEHOLDER_TEXTURE);
                let mut sunless = uniform;
                sunless.layer_gloss[3] = 1.0;
                // Each slot's texture, whether its colour view is read, and
                // how its tiling stretches it (the layers' slots by the
                // larger of the tilings they may be read with).
                let tile_of = |xy: [f32; 2]| xy[0].abs().max(xy[1].abs()).max(1e-3);
                let first_tile = tile_of([uniform.tile[0], uniform.tile[1]]);
                let layer_tile = first_tile.max(tile_of([uniform.layer_tile[0], uniform.layer_tile[1]])).max(tile_of([uniform.layer_tile[2], uniform.layer_tile[3]]));
                // (A cut-out's albedo is also read for its shape by the shadow
                // maps, from the sun, which the planner doesn't follow:
                // always whole.)
                let picked: [(&GpuTexture, bool, f32); 9] = [
                    (albedo.unwrap_or(&d.white), true, if alpha_test { f32::INFINITY } else { first_tile }),
                    (mask.unwrap_or(&d.mask), false, first_tile),
                    (normal.unwrap_or(&d.flat_normal), false, first_tile),
                    match (lut, spread) {
                        // (A table, read at its first mip: always whole.)
                        (Some(lut), _) => (lut, false, f32::INFINITY),
                        (None, Some(spread)) => (spread, true, first_tile),
                        _ => (layer("g_AlbedoMap", 2).unwrap_or(&d.white), true, layer_tile),
                    },
                    match mask2 {
                        Some(mask2) => (mask2, false, first_tile),
                        None => (layer("g_AlbedoMap", 3).unwrap_or(&d.white), true, layer_tile),
                    },
                    match curvature {
                        Some(curvature) => (curvature, false, first_tile),
                        None => (layer("g_NormalMap", 2).unwrap_or(&d.flat_normal), false, layer_tile),
                    },
                    (if skin { &d.skin } else { layer("g_NormalMap", 3).unwrap_or(&d.flat_normal) }, false, layer_tile),
                    (light.unwrap_or(&d.white), false, 1.0),
                    (detail.unwrap_or(&d.flat_normal), false, tile_of([uniform.detail[0], uniform.detail[1]]).max(1.0)),
                ];
                let views: [&wgpu::TextureView; 9] = picked.map(|(texture, colour, _)| if colour { texture.color_view() } else { &texture.view });
                let bound: [Bound; 9] = std::array::from_fn(|i| {
                    let (texture, colour, _) = picked[i];
                    match streamed_of(texture) {
                        Some(streamed) => {
                            let generation = streamed.generation();
                            Bound::Streamed(streamed, colour, generation)
                        }
                        None => Bound::Fixed(views[i].clone()),
                    }
                });
                streamed_slots.push(picked.iter().filter_map(|&(texture, _, tile)| Some((streamed_of(texture)?, tile))).collect());
                let make = |uniform: &MaterialUniform| {
                    shared.bind_group(device, &m.name, uniform, views[0], views[1], views[2], [views[3], views[4], views[5], views[6]], views[7], views[8])
                };
                // Its colour on the whole: the albedo map's smallest mip of a
                // few texels, averaged, times the colour the material sets.
                let mean_albedo = {
                    let over = uniform.albedo_color;
                    let mapped = m
                        .texture("g_AlbedoMap")
                        .or_else(|| m.texture("g_AlbedoMap1"))
                        .and_then(|id| asset.textures.get(&id))
                        .and_then(|texture| {
                            let mip = (0..texture.mip_count).rev().find(|&mip| texture.mip_extent(mip).0.min(texture.mip_extent(mip).1) >= 4).unwrap_or(0);
                            let rgba = texture.decode_rgba8(0, mip)?;
                            let linear = |c: u8| {
                                let c = c as f32 / 255.0;
                                if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
                            };
                            let (mut sum, mut n) = ([0.0f32; 3], 0.0f32);
                            for p in rgba.chunks_exact(4).filter(|p| p[3] >= 128) {
                                for c in 0..3 {
                                    sum[c] += linear(p[c]);
                                }
                                n += 1.0;
                            }
                            (n > 0.0).then(|| sum.map(|s| s / n))
                        });
                    match (mapped, over[3]) {
                        (Some(mean), w) if w > 1.5 => std::array::from_fn(|c| mean[c] * over[c]),
                        (Some(mean), w) if w < 0.5 => mean,
                        _ => [over[0], over[1], over[2]],
                    }
                };
                let (made, made_sunless) = (make(&uniform), make(&sunless));
                let binding = bound.iter().any(|bound| matches!(bound, Bound::Streamed(..))).then(|| {
                    Box::new(Binding { label: m.name.clone(), buffers: [made.1.clone(), made_sunless.1.clone()], views: bound })
                });
                GpuMaterial {
                    name: m.name.clone(),
                    kind,
                    alpha_test,
                    decal,
                    multiply,
                    hidden: kind == ShaderKind::Constant && placeholder && on(m, "g_bAlbedoOverWrite") == 0.0,
                    // A model with a `SHADOW` proxy has the game cast the
                    // proxy for its solid surfaces, and they say so with
                    // `g_OffShadowCast`: we cast the surfaces themselves
                    // (see `whole_of`), so it means nothing for them. The
                    // floors and walls of a building in the city
                    // (`wd3/g31221`'s `Rebuild_floor`, 2026-10-27) were left
                    // out by it, and the sun lay on the floors inside.
                    // Leaves alike, through the cut-out casters as ever: a
                    // forest's canopy (`wd1/g11515`'s `kaj_fartree_06`,
                    // `Plt00`) is cast by the game only as its proxy's
                    // hulls, and the path beneath was sunlit (2026-10-30).
                    casts_shadow: (on(m, "g_OffShadowCast") == 0.0 || (proxied && matches!(kind, ShaderKind::Pbs | ShaderKind::Plant)))
                        && !decal
                        && !matches!(kind, ShaderKind::Water | ShaderKind::Glass | ShaderKind::Null),
                    cast_for_proxy: proxied && kind == ShaderKind::Pbs && on(m, "g_OffShadowCast") != 0.0 && !decal,
                    foam,
                    sea,
                    mean_albedo,
                    emission: if kind == ShaderKind::Constant { var(m, "g_Intensity").unwrap_or(1.0).max(0.0) * UNLIT_SCALE } else { 0.0 },
                    traced_cut: false,
                    albedo: albedo.filter(|_| !placeholder).map(|albedo| streamed_of(albedo).map_or_else(|| HitAlbedo::Fixed(std::sync::Arc::new(albedo.clone())), HitAlbedo::Streamed)),
                    slides: (kind == ShaderKind::Water).then(|| [made.1.clone(), made_sunless.1.clone()]),
                    bind_group: made.0,
                    sunless_bind_group: made_sunless.0,
                    binding,
                }
            })
            .collect::<Vec<_>>();

        let draw_list = |lod: Option<&na_formats::wmb::Lod>| -> Vec<Draw> {
            let Some(lod) = lod else { return Vec::new() };
            wmb.lod_draws(lod)
                .filter(|(_, d)| materials[d.material as usize].kind != ShaderKind::Null)
                .map(|(batch, d)| Draw {
                    group: batch.vertex_group as usize,
                    indices: batch.index_start..batch.index_start + batch.index_count,
                    vertices: batch
                        .bone_set
                        .and_then(|_| wmb.vertex_groups.get(batch.vertex_group as usize)?.indices.get(batch.index_start as usize..(batch.index_start + batch.index_count) as usize))
                        .filter(|indices| !indices.is_empty())
                        .map_or(0..0, |indices| {
                            let (low, high) = indices.iter().fold((u32::MAX, 0), |(low, high), &index| (low.min(index), high.max(index)));
                            low..high + 1
                        }),
                    material: d.material as usize,
                    mesh: d.mesh as usize,
                    bone_set: batch.bone_set,
                })
                .collect()
        };
        let draws = draw_list(wmb.main_lod());
        let shadow_draws = draw_list(wmb.shadow_lod());

        let draw_bounds = |d: &Draw| {
            let group = &wmb.vertex_groups[d.group];
            let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for &i in &group.indices[d.indices.start as usize..d.indices.end as usize] {
                let p = Vec3::from(group.vertices[i as usize].position);
                lo = lo.min(p);
                hi = hi.max(p);
            }
            if lo.x > hi.x { (Vec3::ZERO, Vec3::ZERO) } else { (lo, hi) }
        };
        let union = |bounds: &mut dyn Iterator<Item = (Vec3, Vec3)>| {
            let (lo, hi) = bounds.fold((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)), |(a, b), (lo, hi)| (a.min(lo), b.max(hi)));
            if lo.x > hi.x { (Vec3::ZERO, Vec3::ZERO) } else { (lo, hi) }
        };
        let main_bounds: Vec<(Vec3, Vec3)> = draws.iter().map(draw_bounds).collect();
        let shadow_draw_bounds: Vec<(Vec3, Vec3)> = shadow_draws.iter().map(draw_bounds).collect();
        // What's visible, for framing: hidden helpers don't count.
        let (min, max) = union(&mut draws.iter().zip(&main_bounds).filter(|(d, _)| !materials[d.material].hidden).map(|(_, b)| *b));
        let shadow_bounds = if shadow_draws.is_empty() {
            union(&mut main_bounds.iter().copied())
        } else {
            union(&mut shadow_draw_bounds.iter().copied())
        };
        let shadow_lod = wmb.shadow_lod().map(|lod| lod as *const na_formats::wmb::Lod);
        let (mut batches, mut batch_proxy, mut batch_levels) = (Vec::new(), Vec::new(), Vec::new());
        for lod in &wmb.lods {
            let of_lod = draw_list(Some(lod));
            let proxy = shadow_lod == Some(lod as *const _);
            batch_proxy.resize(batch_proxy.len() + of_lod.len(), proxy);
            // `LOD0` to `LOD3` are numbered 0 to 3; the proxies, -1.
            let level = u8::try_from(lod.level).ok().filter(|_| !proxy);
            batch_levels.extend(of_lod.iter().map(|draw| (level.map(|level| (draw.mesh as u32, level)), !materials[draw.material].hidden)));
            batches.extend(of_lod);
        }
        let batch_bounds = batches.iter().map(draw_bounds).collect();
        let mut batch_order: Vec<(u32, u32, u32)> = batches.iter().enumerate().map(|(i, d)| (d.group as u32, d.indices.start, i as u32)).collect();
        batch_order.sort_unstable();

        // Every triangle's colour for rays, by the material of the batch it
        // is in, at its middle.
        let paints: Vec<RayPaint> = wmb.materials.iter().zip(&materials).map(|(m, gpu)| RayPaint::of(m, asset, gpu.mean_albedo)).collect();
        let mut group_tri_base = Vec::with_capacity(wmb.vertex_groups.len());
        let mut tri_colours = Vec::new();
        for g in &wmb.vertex_groups {
            group_tri_base.push(tri_colours.len() as u32 / 2);
            for _ in 0..g.indices.len() / 3 {
                tri_colours.extend_from_slice(&[pack_colour([0.2; 3]), 0]);
            }
        }
        for d in &batches {
            let (Some(g), Some(paint)) = (wmb.vertex_groups.get(d.group), paints.get(d.material)) else { continue };
            let colored = g.has_color();
            for t in d.indices.start / 3..d.indices.end / 3 {
                let corners = [0, 1, 2].map(|k| g.indices.get(t as usize * 3 + k).and_then(|&i| g.vertices.get(i as usize)));
                let [Some(a), Some(b), Some(c)] = corners else { continue };
                let uv = std::array::from_fn(|k| (a.uv[0][k] + b.uv[0][k] + c.uv[0][k]) / 3.0);
                let shade = if colored { std::array::from_fn(|k| (a.color[k] as f32 + b.color[k] as f32 + c.color[k] as f32) / 765.0) } else { [1.0; 4] };
                let at = (group_tri_base[d.group] + t) as usize * 2;
                let plant = materials.get(d.material).is_some_and(|m| m.kind == ShaderKind::Plant);
                let cut = materials.get(d.material).is_some_and(|m| m.alpha_test);
                let colour = paint.colour(uv, shade).map(|c| if plant { c * PLANT_BRIGHTER } else { c });
                tri_colours[at] = pack_colour_covering(colour, if cut { paint.coverage(uv) } else { 1.0 });
                tri_colours[at + 1] = pack_normal(Vec3::from(a.normal) + Vec3::from(b.normal) + Vec3::from(c.normal));
            }
        }
        // Cut-outs, for rays: each material's mask, and the uv0s of the
        // triangles of each vertex group that has any (not leaves stored as
        // points: they have none).
        let mut materials = materials;
        let mut mask_of = vec![None; materials.len()];
        for (i, (m, gpu)) in wmb.materials.iter().zip(materials.iter_mut()).enumerate() {
            if !gpu.alpha_test {
                continue;
            }
            let texture = m.texture("g_AlbedoMap").or_else(|| m.texture("g_AlbedoMap1")).and_then(|id| asset.textures.get(&id));
            if let Some(mask) = texture.and_then(|texture| cut_mask(texture, 0.5)) {
                mask_of[i] = Some(tri_colours.len() as u32);
                tri_colours.extend_from_slice(&mask);
            }
        }
        // And every other geometry's that rays can meet and that has an
        // albedo map: what a ray sees of the map's pattern where it meets it.
        let mut group_uv_base = vec![None; wmb.vertex_groups.len()];
        let mut uv_density = HashMap::new();
        for d in &batches {
            let cuts = mask_of.get(d.material).copied().flatten().is_some() && !groups[d.group].cards;
            let seen = materials.get(d.material).is_some_and(|m| m.albedo.is_some() && m.casts_shadow) && d.bone_set.is_none() && !groups[d.group].cards;
            let (true, Some(g), Some(paint)) = (cuts || seen, wmb.vertex_groups.get(d.group), paints.get(d.material)) else { continue };
            let base = *group_uv_base[d.group].get_or_insert_with(|| {
                let at = tri_colours.len() as u32;
                tri_colours.resize(tri_colours.len() + g.indices.len() / 3 * 3, 0);
                at
            });
            // (And the batch's tiled uvs to a metre, at the middle of its
            // triangles by area: the mip a ray reads its map at.)
            let mut densities: Vec<(f32, f32)> = Vec::new();
            for t in d.indices.start / 3..d.indices.end / 3 {
                let corners = [0, 1, 2].map(|k| g.indices.get(t as usize * 3 + k).and_then(|&i| g.vertices.get(i as usize)));
                let [Some(a), Some(b), Some(c)] = corners else { continue };
                let at = (base + t * 3) as usize;
                tri_colours[at..at + 3].copy_from_slice(&pack_uvs([a.uv[0], b.uv[0], c.uv[0]], paint.tile));
                let area = (Vec3::from(b.position) - Vec3::from(a.position)).cross(Vec3::from(c.position) - Vec3::from(a.position)).length() * 0.5;
                let tiled = |v: &na_formats::wmb::Vertex| glam::Vec2::new(v.uv[0][0] * paint.tile[0], v.uv[0][1] * paint.tile[1]);
                let uv_area = ((tiled(b) - tiled(a)).perp_dot(tiled(c) - tiled(a)) * 0.5).abs();
                if area > LEAST_AREA && uv_area.is_finite() {
                    densities.push(((uv_area / area).sqrt(), area));
                }
            }
            if !densities.is_empty() {
                densities.sort_by(|x, y| x.0.total_cmp(&y.0));
                let half = densities.iter().map(|m| m.1).sum::<f32>() / 2.0;
                let mut under = 0.0;
                let middle = densities.iter().find(|m| {
                    under += m.1;
                    under >= half
                });
                uv_density.insert((d.group, d.indices.start), middle.map_or(0.0, |m| m.0));
            }
            if cuts {
                materials[d.material].traced_cut = true;
            }
        }

        let streams = stream_uses(wmb, &batches, &streamed_slots);
        let mesh_names: Vec<String> = wmb.meshes.iter().map(|m| m.name.clone()).collect();
        Ok(GpuModel {
            sunless: Default::default(),
            name: asset.path.clone(),
            groups,
            draws,
            shadow_draws,
            draw_bounds: main_bounds,
            shadow_draw_bounds,
            shadow_bounds,
            materials,
            stand_in: stand_ins(&asset.path, &mesh_names, &batches),
            mesh_names,
            mesh_visible: vec![true; wmb.meshes.len()],
            water_shown: Default::default(),
            water_hidden: Default::default(),
            replaces: Vec::new(),
            bounds: (min, max),
            batches,
            batch_bounds,
            batch_proxy,
            batch_order,
            levels: Levels::new(batch_levels),
            skeleton: wmb.bones.iter().map(|bone| (bone.parent, Vec3::from(bone.world_position))).collect(),
            bone_sets: wmb
                .bone_sets
                .iter()
                .map(|set| set.iter().map(|&mapped| wmb.bone_map.get(mapped as usize).map_or(u16::MAX, |&bone| bone as u16)).collect())
                .collect(),
            tri_colours,
            group_tri_base,
            group_uv_base,
            mask_of,
            uv_density,
            streams,
            _textures: textures.into_iter().filter_map(|(id, cell)| Some((id, cell.into_inner()?.map(|(streamed, _)| streamed)?))).collect(),
        })
    }

    /// A replacement plant from the pack (see [`na_formats::flora`]), as a
    /// model like any other: its levels of detail are its batches' levels,
    /// its wood one mesh and its leaves another. Its textures are DDS files
    /// in `folder`. `name` is for labels.
    pub fn from_flora(device: &wgpu::Device, queue: &wgpu::Queue, materials: &Materials, flora: &Flora, folder: &std::path::Path, name: &str) -> anyhow::Result<GpuModel> {
        let shared = materials;
        // Each texture file once, whoever names it.
        let mut files: Vec<&str> = flora.materials.iter().flat_map(|m| [m.albedo.as_str(), m.normal.as_str(), m.mask.as_str()]).filter(|f| !f.is_empty()).collect();
        files.sort_unstable();
        files.dedup();
        let mut textures = HashMap::new();
        // The leaves' albedo maps as read, for the rays' masks.
        let leaf_albedos: Vec<&str> = flora.materials.iter().filter(|m| m.kind == flora::Kind::Leaves).map(|m| m.albedo.as_str()).collect();
        let mut masks: HashMap<String, Vec<u32>> = HashMap::new();
        for (id, file) in files.iter().enumerate() {
            let loaded = std::fs::read(folder.join(file))
                .map_err(anyhow::Error::from)
                .and_then(|bytes| na_formats::dds::Texture::parse_dds(&bytes).map_err(anyhow::Error::from))
                .and_then(|tex| {
                    if leaf_albedos.contains(file) {
                        if let Some(mask) = cut_mask(&tex, FLORA_ALPHA_CUT) {
                            masks.insert(file.to_string(), mask);
                        }
                    }
                    texture::upload_shared(device, queue, &shared.textures, texture::texture_key((folder, file), &tex), &tex, &format!("{name}:{file}"), false)
                });
            match loaded {
                Ok(texture) => {
                    textures.insert(id as u32, texture);
                }
                Err(e) => log::warn!("{name}: texture {file}: {e:#}"),
            }
        }
        // (Never streamed: what the GPU has of them doesn't change.)
        let current: HashMap<u32, std::sync::Arc<GpuTexture>> = textures.iter().map(|(&id, streamed): (&u32, &std::sync::Arc<Streamed>)| (id, streamed.current())).collect();
        let texture = |file: &str| files.binary_search(&file).ok().and_then(|id| current.get(&(id as u32))).map(|texture| &**texture);
        let d = &shared.defaults;
        let gpu_materials: Vec<GpuMaterial> = flora
            .materials
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let leaves = m.kind == flora::Kind::Leaves;
                let (albedo, normal, mask) = (texture(&m.albedo), texture(&m.normal), texture(&m.mask));
                let on = |there: bool| there as u32 as f32;
                let uniform = MaterialUniform {
                    albedo_color: [m.tint[0], m.tint[1], m.tint[2], 2.0],
                    // Rough and unmetallic where no mask says.
                    pbr: [0.2, 0.0, on(mask.is_none()), 1.0],
                    tile: [1.0, 1.0, 1.0, if leaves { -1.0 } else { 0.0 }],
                    flags: [if leaves { FLORA_ALPHA_CUT } else { 0.0 }, on(normal.is_some()), 0.0, 0.0],
                    present: [on(albedo.is_some()), on(mask.is_some()), on(normal.is_some()), 0.0],
                    layers: [1.0, 0.1, 0.0, 0.0],
                    layer_tile: [1.0; 4],
                    layer_gloss: [0.2; 4],
                    layer_metal: [0.0; 4],
                    detail: [1.0, 1.0, 0.0, 0.0],
                    shading: [[0.0; 4]; 5],
                    animation: [[0.0; 4]; 2],
                    wet: [0.0; 4],
                    waves: [[0.0; 4]; 5],
                };
                let (bind_group, _) = shared.bind_group(
                        device,
                        &format!("{name}:material{i}"),
                        &uniform,
                        albedo.unwrap_or(&d.white).color_view(),
                        &mask.unwrap_or(&d.mask).view,
                        &normal.unwrap_or(&d.flat_normal).view,
                        [d.white.color_view(), d.white.color_view(), &d.flat_normal.view, &d.flat_normal.view],
                        &d.white.view,
                        &d.flat_normal.view,
                    );
                GpuMaterial {
                    name: format!("{name}:{}", if leaves { "leaves" } else { "wood" }),
                    kind: if leaves { ShaderKind::Plant } else { ShaderKind::Pbs },
                    alpha_test: leaves,
                    decal: false,
                    multiply: false,
                    hidden: false,
                    casts_shadow: true,
                    cast_for_proxy: false,
                    foam: false,
                    sea: false,
                    // Tinted to come to the game's own plant's colour:
                    // about a bark's or a leaf's.
                    mean_albedo: if leaves { [m.tint[0] * 0.06, m.tint[1] * 0.09, m.tint[2] * 0.03] } else { [m.tint[0] * 0.12, m.tint[1] * 0.1, m.tint[2] * 0.08] },
                    emission: 0.0,
                    traced_cut: false,
                    albedo: albedo.map(|albedo| HitAlbedo::Fixed(std::sync::Arc::new(albedo.clone()))),
                    sunless_bind_group: bind_group.clone(),
                    binding: None,
                    bind_group,
                    slides: None,
                }
            })
            .collect();

        let (mut groups, mut batches, mut batch_bounds, mut batch_levels) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        // Each batch's triangles' uv0s, for the rays.
        let mut batch_uvs: Vec<Option<Vec<[u32; 3]>>> = Vec::new();
        for (level, parts) in flora.levels.iter().enumerate() {
            for part in parts.iter().filter(|part| !part.indices.is_empty()) {
                // (Every part's: the bark's too, for what rays see of it.)
                batch_uvs.push(Some({
                    part.indices
                        .chunks_exact(3)
                        .map(|t| {
                            let uv = |i: u32| part.vertices.get(i as usize).map_or([0.0; 2], |v| v.uv);
                            pack_uvs([uv(t[0]), uv(t[1]), uv(t[2])], [1.0, 1.0])
                        })
                        .collect()
                }));
                let tangents = flora_tangents(part);
                let (low, high) = part.vertices.iter().fold((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)), |(low, high), v| (low.min(v.position.into()), high.max(v.position.into())));
                let (middle, reach) = ((low + high) * 0.5, ((high - low) * 0.5).max(Vec3::splat(0.05)));
                let vertices: Vec<GpuVertex> = part
                    .vertices
                    .iter()
                    .zip(&tangents)
                    .map(|(v, tangent)| GpuVertex {
                        position: v.position,
                        normal: v.normal,
                        tangent: *tangent,
                        uv0: v.uv,
                        // When the wind moves it: its limb's and its spray's phase
                        // (no second uv set reads it: a plant's maps all read uv0).
                        uv1: v.phase,
                        // Red is how far the wind may move it, as on the game's
                        // plants. Blue is how far out from the middle of its
                        // part's leaves it is: a crown is darker inside.
                        color: [(v.wind.clamp(0.0, 1.0) * 255.0) as u8, 51, (((Vec3::from(v.position) - middle) / reach).length().clamp(0.0, 1.0) * 255.0) as u8, 255],
                        uv2: [0; 2],
                    })
                    .collect();
                let (lo, hi) = part.vertices.iter().fold((Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)), |(lo, hi), v| (lo.min(v.position.into()), hi.max(v.position.into())));
                batches.push(Draw { group: groups.len(), indices: 0..part.indices.len() as u32, vertices: 0..0, material: part.material as usize, mesh: part.material as usize, bone_set: None });
                batch_bounds.push((lo, hi));
                batch_levels.push((Some((part.material, level.min(u8::MAX as usize) as u8)), true));
                groups.push(GroupBuffers {
                    cards: false,
                    ray_positions: None,
                    vertices: crate::gpu::buffer_init(device, queue, &wgpu::util::BufferInitDescriptor {
                        label: Some(&format!("{name}:lod{level}:vertices")),
                        contents: bytemuck::cast_slice(&vertices),
                        usage: wgpu::BufferUsages::VERTEX | crate::rt::build_input(device) | crate::rt::bend_input(device),
                    }),
                    indices: crate::gpu::buffer_init(device, queue, &wgpu::util::BufferInitDescriptor {
                        label: Some(&format!("{name}:lod{level}:indices")),
                        contents: bytemuck::cast_slice(&part.indices),
                        usage: wgpu::BufferUsages::INDEX | crate::rt::build_input(device),
                    }),
                    skin: None,
                });
            }
        }
        anyhow::ensure!(!batches.is_empty(), "{name}: a replacement with nothing in it");
        let full = batch_levels.iter().take_while(|(level, _)| level.is_some_and(|(_, level)| level == 0)).count();
        let batch_order = (0..batches.len() as u32).map(|batch| (batch, 0, batch)).collect();
        // A replacement's triangles take its materials' colours on the whole.
        let mut group_tri_base = Vec::with_capacity(batches.len());
        let mut tri_colours = Vec::new();
        for d in &batches {
            group_tri_base.push(tri_colours.len() as u32 / 2);
            // Leaves are cut out of their cards: about half of one is leaf.
            let colour = match gpu_materials.get(d.material) {
                Some(m) if m.alpha_test => pack_colour_covering(m.mean_albedo.map(|c| c * PLANT_BRIGHTER), 0.5),
                Some(m) => pack_colour(m.mean_albedo),
                None => pack_colour([0.2; 3]),
            };
            for _ in 0..d.indices.end / 3 {
                tri_colours.extend_from_slice(&[colour, 0]);
            }
        }
        // The leaves' masks, and each leaves batch's uv0s.
        let mut gpu_materials = gpu_materials;
        let mut mask_of = vec![None; gpu_materials.len()];
        for (i, m) in flora.materials.iter().enumerate() {
            if let Some(mask) = masks.get(&m.albedo) {
                mask_of[i] = Some(tri_colours.len() as u32);
                tri_colours.extend_from_slice(mask);
            }
        }
        let mut group_uv_base = vec![None; batches.len()];
        for (b, (d, uvs)) in batches.iter().zip(&batch_uvs).enumerate() {
            let Some(uvs) = uvs else { continue };
            group_uv_base[b] = Some(tri_colours.len() as u32);
            tri_colours.extend(uvs.iter().flatten());
            if mask_of.get(d.material).copied().flatten().is_some() && gpu_materials[d.material].alpha_test {
                gpu_materials[d.material].traced_cut = true;
            }
        }
        Ok(GpuModel {
            sunless: Default::default(),
            name: name.to_owned(),
            groups,
            draws: batches[..full].to_vec(),
            shadow_draws: Vec::new(),
            draw_bounds: batch_bounds[..full].to_vec(),
            shadow_draw_bounds: Vec::new(),
            shadow_bounds: (flora.bounds.0.into(), flora.bounds.1.into()),
            materials: gpu_materials,
            mesh_names: flora.materials.iter().map(|m| if m.kind == flora::Kind::Leaves { "leaves" } else { "wood" }.to_owned()).collect(),
            mesh_visible: vec![true; flora.materials.len()],
            water_shown: Default::default(),
            water_hidden: Default::default(),
            replaces: Vec::new(),
            bounds: (flora.bounds.0.into(), flora.bounds.1.into()),
            stand_in: vec![None; batches.len()],
            batches,
            batch_bounds,
            batch_proxy: vec![false; batch_levels.len()],
            batch_order,
            levels: Levels::new(batch_levels),
            skeleton: Vec::new(),
            bone_sets: Vec::new(),
            tri_colours,
            group_tri_base,
            group_uv_base,
            mask_of,
            uv_density: HashMap::new(),
            streams: Vec::new(),
            _textures: textures,
        })
    }

    /// The batches that lie inside `parts`, each a (vertex group, first
    /// index, index count): the form the game's own draw calls take, one of
    /// which covers one batch or a run of them. For [`Instances::pick`].
    /// Also returns how many of the parts weren't made up of whole batches
    /// exactly: those can't be drawn as the game draws them.
    /// For the shadows of what holds still: the whole of the model, all of
    /// it that casts and shows, each mesh at the level the camera last drew
    /// it at (`camera`, by mesh: [`Levels::per_mesh`]) and the rest at the
    /// nearest level to the camera's, or to what the game cast (`picked`),
    /// or the coarsest. The game's `SHADOW` proxies that it cast as well, but
    /// sunk away from the sun when drawn: a proxy is a rough hull for the
    /// game's soft maps on its own coarse levels, and on the meshes ours
    /// draw its faces stuck through as hard black polygons where it was cast
    /// as it stands (a rock at level of detail ultra, 2026-10-26). Nor a
    /// mesh at two levels: a piece drawn coarse far
    /// off, cast again at the near pieces' level, stuck up through itself.
    /// Of what the game cast, the helpers that only cast (a hidden material,
    /// a mesh not shown) cast too. `leave_out` (sorted) is left out: what
    /// the game never draws ([`GpuModel::unknown_batches`]).
    pub fn whole_of(&self, picked: &[u32], leave_out: &[u32], camera: &[(u32, u8)]) -> Vec<u32> {
        let proxy = |batch: &u32| self.batch_proxy.get(*batch as usize).copied().unwrap_or(false);
        let real: Vec<u32> = picked.iter().copied().filter(|batch| !proxy(batch)).collect();
        let at_level: Vec<u32> = if self.levels.many() {
            let base = camera.iter().map(|(_, level)| *level).min().or_else(|| self.levels.drawn(&real).iter().map(|(_, level)| *level).min()).unwrap_or(u8::MAX);
            self.levels.per_mesh(camera, base)
        } else {
            (0..self.batches.len() as u32).filter(|batch| !proxy(batch)).collect()
        };
        let shows = |batch: &u32| {
            self.batches.get(*batch as usize).is_some_and(|draw| {
                self.materials.get(draw.material).is_some_and(|m| m.casts_shadow && !m.hidden) && self.mesh_visible.get(draw.mesh).copied().unwrap_or(true)
            })
        };
        let mut whole: Vec<u32> = at_level.into_iter().filter(shows).filter(|batch| leave_out.binary_search(batch).is_err()).collect();
        if whole.is_empty() {
            // Nothing of its own that casts: what the game cast stands.
            return picked.to_vec();
        }
        whole.extend(real.iter().copied().filter(|batch| !shows(batch)));
        // And the proxies the game cast, which the shadow maps sink away
        // from the sun ([`crate::shadow::PROXY_SINK`]): the shade an artist
        // laid over a place as a proxy alone, with nothing of the model's
        // own under it, is theirs (a lid of boxes over the flooded city's
        // canyon, `wd1/g11519`'s `shade`; a forest path's `s_michi`,
        // 2026-10-30).
        whole.extend(picked.iter().copied().filter(proxy));
        whole.sort_unstable();
        whole.dedup();
        whole
    }

    /// The batches a placement of this model is never to cast, nor rays to
    /// meet, given `known` (sorted): what the game has drawn of the placement
    /// so far, in any of its passes. A mesh the game has drawn at some level,
    /// or through its `SHADOW` proxy, is known at every level, so that it
    /// casts at the level the camera draws it; a mesh of one level only is
    /// known batch by batch, for a desert's coarse tiles (`wd2`, each as
    /// large as nine fine ones) are one ground mesh whose pieces under the
    /// fine tiles the game never draws: cast, they stuck up through the dunes
    /// as angular shadows (2026-10-26). (Guessing it from what stood in the
    /// camera's view and wasn't drawn was tried first: the game leaves out a
    /// batch in view for other reasons too, and a canyon's roof of shade
    /// went, 2026-10-26.) Sorted. Proxies themselves are never in it (they
    /// are left out by [`GpuModel::whole_of`]).
    pub fn unknown_batches(&self, known: &[u32]) -> Vec<u32> {
        // The game casting the proxy is the game casting all of it (save a
        // coarse tile's, whose pieces stand in for tiles drawn as
        // themselves). Inside a building of the city (`wd3/g31221`,
        // 2026-10-27) the game drew its roof in no pass, the proxy alone in
        // its shadow maps: left out, the roof let the sun onto the floor,
        // in the maps and to the rays alike.
        let proxy = |batch: &u32| self.batch_proxy.get(*batch as usize).copied().unwrap_or(false);
        let meshes: std::collections::HashSet<usize> = known.iter().filter_map(|&batch| self.batches.get(batch as usize)).map(|draw| draw.mesh).collect();
        if !self.has_stand_ins() && known.iter().any(proxy) {
            // Save a mesh with proxies of its own, none of them cast and
            // nothing of it drawn: another state of the model, which the game
            // shows instead of this one. A tile of the factory
            // (`wd1/g10822`) holds three of a fallen structure
            // (`g10822break_01` to `_03`), each with its proxies; the game
            // drew and cast the third alone, and the first two, met by our
            // rays, shaded the rubble and darkened its light (2026-11-05).
            let proxied: std::collections::HashSet<usize> =
                (0..self.batches.len() as u32).filter(|batch| proxy(batch)).filter_map(|batch| self.batches.get(batch as usize)).map(|draw| draw.mesh).collect();
            return (0..self.batches.len() as u32)
                .filter(|batch| !proxy(batch))
                .filter(|&batch| self.batches.get(batch as usize).is_some_and(|draw| proxied.contains(&draw.mesh) && !meshes.contains(&draw.mesh)))
                .collect();
        }
        (0..self.batches.len() as u32)
            .filter(|&batch| {
                if self.batch_proxy.get(batch as usize).copied().unwrap_or(false) || known.binary_search(&batch).is_ok() {
                    return false;
                }
                match self.levels.of(batch) {
                    Some((mesh, _)) if self.levels.several(mesh) => !meshes.contains(&(mesh as usize)),
                    _ => true,
                }
            })
            .collect()
    }

    /// Whether `batch` is one of the `SHADOW` LOD's proxies.
    pub fn is_proxy(&self, batch: u32) -> bool {
        self.batch_proxy.get(batch as usize).copied().unwrap_or(false)
    }

    /// The number of the world tile this model is (`wd3/g31219`: 31219).
    pub fn tile(&self) -> Option<u32> {
        na_formats::world::tile_number(&self.name)
    }

    /// The fine tile `batch` stands in for far off, if this is a coarse
    /// world tile ([`stand_ins`]).
    pub fn stands_in(&self, batch: u32) -> Option<u32> {
        self.stand_in.get(batch as usize).copied().flatten()
    }

    pub fn has_stand_ins(&self) -> bool {
        self.stand_in.iter().any(Option::is_some)
    }

    /// The batches that stand in for a tile `drawn` says the game draws as
    /// itself: never to cast nor to meet rays, for the fine tile's own
    /// surfaces are there. Ascending.
    pub fn stand_ins_for(&self, drawn: impl Fn(u32) -> bool) -> Vec<u32> {
        (0..self.stand_in.len() as u32).filter(|&batch| self.stands_in(batch).is_some_and(&drawn)).collect()
    }

    pub fn pick(&self, parts: &[(u32, u32, u32)]) -> (Vec<u32>, usize) {
        let (mut picked, mut empty) = (Vec::new(), 0);
        for &(group, start, count) in parts {
            let end = start.saturating_add(count);
            let mut covered = 0u64;
            let from = self.batch_order.partition_point(|&(g, s, _)| (g, s) < (group, start));
            for &(g, s, batch) in &self.batch_order[from..] {
                if g != group || s >= end {
                    break;
                }
                let indices = &self.batches[batch as usize].indices;
                if indices.end <= end {
                    picked.push(batch);
                    covered += (indices.end - indices.start) as u64;
                }
            }
            empty += (covered != count as u64) as usize;
        }
        picked.sort_unstable();
        picked.dedup();
        (picked, empty)
    }

    /// A bottom-level acceleration structure for each vertex group that
    /// what casts shadows of the model draws from, each draw a geometry of
    /// its own: `picked` (batches from [`GpuModel::pick`]) if given, as the
    /// shadow maps take them, else the model's own list of casters. Not yet
    /// built: [`GpuModel::blas_entry`] gives what building one takes.
    /// Everything is taken as it stands in the model's own space and as
    /// opaque, and what can't be is left out ([`GpuModel::traced`]).
    ///
    /// Never a `SHADOW` LOD's proxies, though the shadow maps take them as
    /// the game does: what the model shows instead. A proxy is a closed box
    /// about a building, its top where the roof is; with a depth bias a map
    /// makes nothing of the roof standing on its own box, but a ray leaving
    /// the roof a couple of centimetres up started inside it, and every ray
    /// of the light in the shade met the box from within and came back
    /// black (a pitch black rooftop under the giant tree, rays of
    /// the global illumination, 2026-10-20), and the light probes were in
    /// boxes as big as houses. And a box is only the rough shape of what
    /// rays are there to be exact about.
    /// `leave_out`: batches the game hides on purpose (the coarse pieces of
    /// a desert tile under the fine ones, 2026-10-26), whose draws aren't
    /// built in: rays of the light in the shade met them inside the cliffs
    /// and darkened the walls in their shapes.
    pub(crate) fn blas(&self, device: &wgpu::Device, picked: Option<&[u32]>, leave_out: &[u32]) -> Vec<BlasParts> {
        // A pick's proxies are left out; one of proxies alone is the whole.
        let real: Option<Vec<u32>> = picked.map(|picked| picked.iter().copied().filter(|&batch| !self.batch_proxy.get(batch as usize).copied().unwrap_or(false)).collect());
        let picked = real.as_deref().filter(|real| !real.is_empty());
        let left: std::collections::HashSet<(usize, u32)> = leave_out.iter().filter_map(|&batch| self.batches.get(batch as usize)).map(|draw| (draw.group, draw.indices.start)).collect();
        let draws: Vec<(&Draw, u8)> = self
            .resolved(picked, DrawList::Main)
            .map(|(draw, _, _)| draw)
            .filter(|draw| !left.contains(&(draw.group, draw.indices.start)))
            .filter_map(|draw| Some((draw, self.traced(draw, picked.is_some())?)))
            .collect();
        let mut groups: Vec<(usize, u8)> = draws.iter().map(|(draw, mask)| (draw.group, *mask)).collect();
        groups.sort_unstable();
        groups.dedup();
        groups
            .into_iter()
            .map(|(group, mask)| {
                let vertices = (self.groups[group].vertices.size() / std::mem::size_of::<GpuVertex>() as u64) as u32;
                let of: Vec<&Draw> = draws.iter().filter(|(draw, m)| draw.group == group && *m == mask).map(|(draw, _)| *draw).collect();
                let sizes: Vec<wgpu::BlasTriangleGeometrySizeDescriptor> = of
                    .iter()
                    .map(|draw| wgpu::BlasTriangleGeometrySizeDescriptor {
                        vertex_format: wgpu::VertexFormat::Float32x3,
                        vertex_count: vertices,
                        index_format: Some(wgpu::IndexFormat::Uint32),
                        index_count: Some(draw.indices.end - draw.indices.start),
                        // A cut-out isn't opaque: a ray decides for itself
                        // whether it met one (light probes), or passes it.
                        flags: if self.materials.get(draw.material).is_some_and(|m| m.alpha_test) { wgpu::AccelerationStructureGeometryFlags::empty() } else { wgpu::AccelerationStructureGeometryFlags::OPAQUE },
                    })
                    .collect();
                let blas = device.create_blas(
                    &wgpu::CreateBlasDescriptor {
                        label: Some("model-blas"),
                        // Built while the game runs, a tile at a time as
                        // the player walks: a build twice as quick is worth
                        // more than rays a tenth faster.
                        flags: wgpu::AccelerationStructureFlags::PREFER_FAST_BUILD,
                        update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                    },
                    wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors: sizes.clone() },
                );
                let triangles = sizes.iter().map(|size| size.index_count.unwrap_or(0) as u64 / 3).sum();
                let colours = of.iter().map(|draw| self.materials.get(draw.material).map_or([0.2, 0.2, 0.2, f32::from_bits(1)], GpuMaterial::ray_colour)).collect();
                let base = self.group_tri_base.get(group).copied().unwrap_or(0);
                let tri_firsts = of.iter().map(|draw| base + draw.indices.start / 3).collect();
                let cuts = of
                    .iter()
                    .map(|draw| {
                        let mask = self.mask_of.get(draw.material).copied().flatten()?;
                        let uvs = self.group_uv_base.get(group).copied().flatten()?;
                        self.materials.get(draw.material).filter(|m| m.alpha_test)?;
                        Some((uvs + draw.indices.start / 3 * 3, mask))
                    })
                    .collect();
                let surfaces = of
                    .iter()
                    .map(|draw| {
                        let uvs = self.group_uv_base.get(group).copied().flatten()?;
                        let albedo = self.materials.get(draw.material)?.albedo.clone()?;
                        let density = self.uv_density.get(&(draw.group, draw.indices.start)).copied().unwrap_or(0.0);
                        Some((uvs + draw.indices.start / 3 * 3, albedo, density))
                    })
                    .collect();
                let emission = of.iter().map(|draw| self.materials.get(draw.material).map_or(0.0, |m| m.emission)).collect();
                BlasParts { emission, group, mask, blas, sizes, firsts: of.iter().map(|draw| draw.indices.start).collect(), triangles, colours, tri_firsts, cuts, surfaces }
            })
            .collect()
    }

    /// Whether rays are traced against `draw`, and with which instance mask:
    /// what stands as it was made (what bones bend isn't where its vertices
    /// say) and shows. What casts a shadow in the maps is met by every ray
    /// ([`crate::rt::CASTS`]); a solid surface or a plant the game keeps out
    /// of its shadows (`g_OffShadowCast`: the leaves of many of its trees)
    /// only by those of the light in the shade and of reflections
    /// ([`crate::rt::LIGHT_ONLY`]): left out, the light came through the
    /// game's canopies and walls as if they weren't there. Never water, glass, decals or unlit helpers.
    /// `chosen`: the draw is one somebody picked, who knows it shows;
    /// otherwise the model's hidden meshes and helpers are left out, as
    /// they are everywhere.
    fn traced(&self, draw: &Draw, chosen: bool) -> Option<u8> {
        let material = self.materials.get(draw.material)?;
        // A cut-out goes in as not opaque: a ray looks at its mask (where
        // it has one; the light probes' throw dice by how much is leaf
        // where it hasn't). Leaves stored as points, by their cards spread
        // out for rays.
        let group = &self.groups[draw.group];
        let cut_ok = !material.alpha_test || !group.cards || group.ray_positions.is_some();
        let shows = chosen || (!material.hidden && self.mesh_visible.get(draw.mesh).copied().unwrap_or(true));
        if draw.bone_set.is_some() || !cut_ok || !shows {
            return None;
        }
        if material.casts_shadow {
            return Some(crate::rt::CASTS);
        }
        // (And what glows, which lights what is about it: path.wgsl.)
        (matches!(material.kind, ShaderKind::Pbs | ShaderKind::Plant | ShaderKind::Constant) && !material.decal && !material.multiply).then_some(crate::rt::LIGHT_ONLY)
    }

    /// What bending `batch` for rays takes, if it is bent by bones and is
    /// something rays are traced against: its group's vertices, their
    /// skins and indices, how many vertices there are, which of them the
    /// batch's indices name, and which indices are the batch's.
    #[allow(clippy::type_complexity)]
    pub(crate) fn bent(&self, batch: u32) -> Option<(&wgpu::Buffer, &wgpu::Buffer, &wgpu::Buffer, u32, Range<u32>, Range<u32>)> {
        let draw = self.batches.get(batch as usize)?;
        let material = self.materials.get(draw.material)?;
        if material.alpha_test || !material.casts_shadow {
            return None;
        }
        let group = &self.groups[draw.group];
        let vertices = (group.vertices.size() / std::mem::size_of::<GpuVertex>() as u64) as u32;
        let named = if draw.vertices.is_empty() || draw.vertices.end > vertices { 0..vertices } else { draw.vertices.clone() };
        Some((&group.vertices, group.skin.as_ref()?, &group.indices, vertices, named, draw.indices.clone()))
    }

    /// Every triangle's colour as a ray takes it on, and its way: two words
    /// a triangle (see [`BlasParts::tri_firsts`]).
    pub(crate) fn tri_colours(&self) -> &[u32] {
        &self.tri_colours
    }

    /// The colour a ray takes on from a batch: its material's on the whole.
    pub(crate) fn batch_colour(&self, batch: u32) -> [f32; 4] {
        self.batches.get(batch as usize).and_then(|draw| self.materials.get(draw.material)).map_or([0.2, 0.2, 0.2, f32::from_bits(1)], GpuMaterial::ray_colour)
    }

    /// What building `part` (from [`GpuModel::blas`]) takes.
    pub(crate) fn blas_entry<'a>(&'a self, part: &'a BlasParts) -> wgpu::BlasBuildEntry<'a> {
        let buffers = &self.groups[part.group];
        let (vertex_buffer, vertex_stride) = match &buffers.ray_positions {
            Some(positions) => (positions, 12),
            None => (&buffers.vertices, std::mem::size_of::<GpuVertex>() as u64),
        };
        let geometries = part
            .firsts
            .iter()
            .zip(&part.sizes)
            .map(|(first, size)| wgpu::BlasTriangleGeometry {
                size,
                vertex_buffer,
                first_vertex: 0,
                vertex_stride,
                index_buffer: Some(&buffers.indices),
                first_index: Some(*first),
                transform_buffer: None,
                transform_buffer_offset: None,
            })
            .collect();
        wgpu::BlasBuildEntry { blas: &part.blas, geometry: wgpu::BlasGeometries::TriangleGeometries(geometries) }
    }

    /// Whether `batch` (as [`GpuModel::pick`] numbers them) has bones to be
    /// posed by.
    /// Says the sun's shadow doesn't fall on `batches` (the game sets that
    /// mesh by mesh, `g_ShadowParam.x` in its `MeshBuffer1`, and its lit
    /// shaders then take the sun as if nothing stood in its way: a pillar
    /// the artists wanted flat). Gives whether anything changed.
    pub fn set_sunless(&mut self, batches: &[u32]) -> bool {
        let mut changed = false;
        for batch in batches {
            if let Some(draw) = self.batches.get(*batch as usize) {
                changed |= self.sunless.insert((draw.group, draw.indices.start));
            }
        }
        changed
    }

    /// Slides the textures of the water drawn from `start` in vertex group
    /// `group` to where the game has them this frame: `g_UvOffset` (layer 1
    /// xy, layer 2 zw), then `g_UvOffsetDN`, which its CPU moves on. From
    /// then on the material's own rates are left be (`slid` in model.wgsl).
    pub fn slide_water(&self, queue: &wgpu::Queue, group: u32, start: u32, slides: [f32; 8]) {
        let Some(draw) = self.batches.iter().find(|draw| draw.group as u32 == group && draw.indices.contains(&start)) else { return };
        let Some(buffers) = self.materials.get(draw.material).and_then(|material| material.slides.as_ref()) else { return };
        let at = std::mem::offset_of!(MaterialUniform, animation) as u64;
        let given = std::mem::offset_of!(MaterialUniform, wet) as u64 + 12;
        for buffer in buffers {
            queue.write_buffer(buffer, at, bytemuck::cast_slice(&slides));
            queue.write_buffer(buffer, given, bytemuck::cast_slice(&[1.0f32]));
        }
    }

    /// Raises the sea drawn from `start` in vertex group `group` in the
    /// waves the game gives its draw this frame (`vs_wtr02`'s five numbers,
    /// see [`MaterialUniform::waves`]).
    pub fn wave_water(&self, queue: &wgpu::Queue, group: u32, start: u32, waves: [f32; 20]) {
        let Some(draw) = self.batches.iter().find(|draw| draw.group as u32 == group && draw.indices.contains(&start)) else { return };
        let Some(buffers) = self.materials.get(draw.material).filter(|material| material.sea).and_then(|material| material.slides.as_ref()) else { return };
        let mut waves = waves;
        waves[19] = 1.0;
        let at = std::mem::offset_of!(MaterialUniform, waves) as u64;
        for buffer in buffers {
            queue.write_buffer(buffer, at, bytemuck::cast_slice(&waves));
        }
    }

    pub fn skinned(&self, batch: u32) -> bool {
        self.batches.get(batch as usize).is_some_and(|draw| self.groups[draw.group].skin.is_some())
    }

    /// Whether `batch` is hair (its material's shader is the game's `HAIR`).
    pub fn hair(&self, batch: u32) -> bool {
        self.batches.get(batch as usize).and_then(|draw| self.materials.get(draw.material)).is_some_and(|material| material.kind == ShaderKind::Hair)
    }

    /// The bones `batch` is bent by, in the order its draw's rows come in:
    /// each a place in [`GpuModel::skeleton`]. Empty for a batch without.
    pub fn bones(&self, batch: u32) -> &[u16] {
        let set = self.batches.get(batch as usize).and_then(|draw| draw.bone_set);
        set.and_then(|set| self.bone_sets.get(set as usize)).map_or(&[], Vec::as_slice)
    }

    /// Each bone's parent, and where the bone stands in the model at rest.
    pub fn skeleton(&self) -> &[(Option<u16>, Vec3)] {
        &self.skeleton
    }

    /// How tall the model stands, if it is a tree: something with leaves
    /// that is at least three metres high. Its foot is taken to be at its
    /// own origin, as the game's trees' are. (Not a tile's worth of trees,
    /// each with a foot of its own.)
    pub fn tree_height(&self) -> Option<f32> {
        let height = self.bounds.1.y;
        (height >= 3.0 && self.replaces.is_empty() && self.materials.iter().any(|material| material.kind == ShaderKind::Plant)).then_some(height)
    }

    /// The model's batches (at every level of detail, and its shadow
    /// proxies) that draw meshes of these names, in order.
    /// Makes anew the bind groups of its materials whose streamed textures'
    /// mips on the GPU have changed (see [`crate::texture::changes`]).
    pub fn rebind(&mut self, device: &wgpu::Device, materials: &Materials) {
        for material in &mut self.materials {
            material.rebind(device, materials);
        }
    }

    /// The bounds of one of its batches, in its own space.
    pub(crate) fn batch_bounds(&self, batch: u32) -> Option<(Vec3, Vec3)> {
        self.batch_bounds.get(batch as usize).copied()
    }

    pub fn batches_of(&self, meshes: &[String]) -> Vec<u32> {
        (0..self.batches.len() as u32).filter(|&batch| self.mesh_names.get(self.batches[batch as usize].mesh).is_some_and(|name| meshes.contains(name))).collect()
    }

    /// Every batch a model is drawn with when nothing says which: its
    /// finest level's.
    pub fn finest(&self) -> Vec<u32> {
        self.levels.whole(0)
    }

    /// The material `batch` sways by, if it moves in the wind: if its
    /// material is a plant's. (The game's other shaders know nothing of the
    /// wind, whatever their vertices' colours say.) Each plant material has
    /// its own strength and speed, so batches sway together by material.
    pub fn sway_material(&self, batch: u32) -> Option<u32> {
        let draw = self.batches.get(batch as usize)?;
        (self.materials[draw.material].kind == ShaderKind::Plant).then_some(draw.material as u32)
    }

    /// What some instances draw of this model in `list`: each draw, its
    /// bounds, and whether it is a `SHADOW` proxy. `picked` (batches from
    /// [`GpuModel::pick`]) stands in for the list when given.
    fn resolved<'a>(&'a self, picked: Option<&'a [u32]>, list: DrawList) -> impl Iterator<Item = (&'a Draw, &'a (Vec3, Vec3), bool)> + 'a {
        let whole = picked.is_none().then(|| {
            let (draws, bounds, proxies) = self.list(list);
            draws.iter().zip(bounds).map(move |(draw, bounds)| (draw, bounds, proxies))
        });
        let chosen = picked.map(|picked| {
            picked.iter().map(move |&batch| (&self.batches[batch as usize], &self.batch_bounds[batch as usize], self.batch_proxy[batch as usize]))
        });
        whole.into_iter().flatten().chain(chosen.into_iter().flatten())
    }

    /// What batch `batch` draws as the game names a part: its vertex group,
    /// first index and how many; and its material.
    pub fn batch_part(&self, batch: u32) -> Option<(u16, u32, u32, usize)> {
        self.batches.get(batch as usize).map(|d| (d.group as u16, d.indices.start, d.indices.end - d.indices.start, d.material))
    }

    /// Hides every mesh whose name contains one of `patterns` (case-insensitive).
    pub fn hide_meshes(&mut self, patterns: &[String]) {
        for (name, visible) in self.mesh_names.iter().zip(&mut self.mesh_visible) {
            let lower = name.to_ascii_lowercase();
            if patterns.iter().any(|p| !p.is_empty() && lower.contains(&p.to_ascii_lowercase())) {
                *visible = false;
            }
        }
    }

    /// How many draws the shadow pass would record: part of the fingerprint
    /// that tells the cascade cache its casters changed.
    pub(crate) fn caster_count(&self) -> usize {
        let (draws, _, _) = self.list(DrawList::Shadow);
        draws.iter().filter(|d| self.mesh_visible.get(d.mesh).copied().unwrap_or(true)).count()
    }

    /// The draws `list` resolves to, their bounds, and whether they're
    /// `SHADOW` proxies.
    fn list(&self, list: DrawList) -> (&[Draw], &[(Vec3, Vec3)], bool) {
        if list == DrawList::Shadow && !self.shadow_draws.is_empty() {
            (&self.shadow_draws, &self.shadow_draw_bounds, true)
        } else {
            (&self.draws, &self.draw_bounds, false)
        }
    }

    /// Records `list`'s draws whose material passes `filter`, for the
    /// instances that survived culling for `view` (see [`Instances::cull`]).
    /// Hidden helper materials are skipped, except in a `SHADOW` LOD, where
    /// placeholder materials are what the casters wear.
    pub(crate) fn draw<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        instances: &'a Instances,
        view: usize,
        list: DrawList,
        // False for a pipeline that reads no material: none is bound.
        materials: bool,
        filter: impl Fn(&GpuMaterial) -> bool,
    ) {
        self.draw_where(pass, instances, view, list, materials, |material, _| filter(material));
    }

    /// [`GpuModel::draw`], the filter told besides whether each draw is a
    /// `SHADOW` proxy.
    pub(crate) fn draw_where<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        instances: &'a Instances,
        view: usize,
        list: DrawList,
        materials: bool,
        filter: impl Fn(&GpuMaterial, bool) -> bool,
    ) {
        self.draw_inner(pass, instances, view, list, materials, false, filter);
    }

    /// Records what the camera sees of these instances for the lit pass
    /// (whose pipelines take a [`LightDraw`] as immediates): as
    /// [`GpuModel::draw`], each batch that has a place in the game's light
    /// maps told where its placements' rects are ([`Instances::place_light`]).
    pub(crate) fn draw_lit<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, instances: &'a Instances, materials: bool, filter: impl Fn(&GpuMaterial) -> bool) {
        self.draw_inner(pass, instances, CAMERA_VIEW, DrawList::Main, materials, true, |material, _| filter(material));
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_inner<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        instances: &'a Instances,
        view: usize,
        list: DrawList,
        materials: bool,
        lit: bool,
        filter: impl Fn(&GpuMaterial, bool) -> bool,
    ) {
        let count = instances.visible[view].get();
        if count == 0 {
            return;
        }
        // The rects, where the camera has every placement in order.
        let placed = instances.light_placed.borrow();
        let light = (lit && !placed.is_empty() && view == CAMERA_VIEW && list == DrawList::Main && count as usize == instances.light.len()).then_some(&*placed);
        let mut none_set = lit;
        if lit {
            pass.set_immediates(0, bytemuck::bytes_of(&LightDraw::NONE));
        }
        let masks = instances.draw_masks.borrow();
        let mask = &masks[view];
        let region = instances.region(view);
        pass.set_vertex_buffer(1, instances.buffer.slice(region..region + count as u64 * INSTANCE_BYTES));
        let mut bound_group = usize::MAX;
        let chosen = instances.picked.is_some();
        for (i, (d, _, proxies)) in self.resolved(instances.picked.as_deref(), list).enumerate() {
            let material = &self.materials[d.material];
            // What was picked is drawn: whoever picked it knows it shows.
            // (Water has a pass of its own: `draw_water`.)
            let shown = chosen || (!(material.hidden && !proxies) && self.mesh_visible.get(d.mesh).copied().unwrap_or(true));
            if !shown || material.kind == ShaderKind::Water || !mask.get(i).copied().unwrap_or(true) || !filter(material, proxies) {
                continue;
            }
            if d.group != bound_group {
                let g = &self.groups[d.group];
                pass.set_vertex_buffer(0, g.vertices.slice(..));
                pass.set_index_buffer(g.indices.slice(..), wgpu::IndexFormat::Uint32);
                bound_group = d.group;
            }
            if materials {
                let sunless = !self.sunless.is_empty() && self.sunless.contains(&(d.group, d.indices.start));
                pass.set_bind_group(material_group(), if sunless { &material.sunless_bind_group } else { &material.bind_group }, &[]);
            }
            if let Some(first) = light.and_then(|placed| placed.binary_search_by_key(&(i as u32), |(at, _)| *at).ok().map(|at| placed[at].1)) {
                pass.set_immediates(0, bytemuck::bytes_of(&LightDraw { first, unused: [0; 3] }));
                none_set = false;
            } else if lit && !none_set {
                pass.set_immediates(0, bytemuck::bytes_of(&LightDraw::NONE));
                none_set = true;
            }
            pass.draw_indexed(d.indices.clone(), 0, 0..count);
        }
    }

    /// The bounds, in the model's own space, of its most detailed draws of
    /// meshes whose names hold `name`; `None` if none do.
    pub fn bounds_of(&self, name: &str) -> Option<(Vec3, Vec3)> {
        self.draws
            .iter()
            .zip(&self.draw_bounds)
            .filter(|(d, _)| self.mesh_names.get(d.mesh).is_some_and(|mesh| mesh.contains(name)))
            .map(|(_, bounds)| *bounds)
            .reduce(|(lo, hi), (l, h)| (lo.min(l), hi.max(h)))
    }

    /// The water batches that stand in for a tile `drawn` says the game
    /// draws as itself (ascending).
    pub fn water_stand_ins_for(&self, drawn: impl Fn(u32) -> bool) -> Vec<u32> {
        self.stand_ins_for(drawn).into_iter().filter(|&batch| self.materials[self.batches[batch as usize].material].kind == ShaderKind::Water).collect()
    }

    /// Whether any of the model's most detailed draws is water.
    /// Whether any of its water is the sea (which rises in waves).
    pub fn has_sea(&self) -> bool {
        self.materials.iter().any(|material| material.sea)
    }

    /// Its unlit parts (`CNS`), as the game draws them: vertex group, first
    /// index and count of each batch.
    pub fn unlit_parts(&self) -> Vec<(u32, u32, u32)> {
        self.batches
            .iter()
            .filter(|draw| self.materials.get(draw.material).is_some_and(|material| material.kind == ShaderKind::Constant))
            .map(|draw| (draw.group as u32, draw.indices.start, draw.indices.end - draw.indices.start))
            .collect()
    }

    pub fn has_water(&self) -> bool {
        self.draws.iter().any(|d| self.materials[d.material].kind == ShaderKind::Water)
    }

    /// Records the model's water, for every instance that survived culling
    /// for the camera: the parts the game drew (`water_shown`), or else the
    /// most detailed level's. (The game draws its water after its lit pass,
    /// so the draws picked from that never hold it; and drawing all of a
    /// model's water drew a far tile's over the near tile's that the game
    /// leaves out, in seams and steps, 2026-10-27.)
    pub(crate) fn draw_water<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, instances: &'a Instances) {
        let count = instances.visible[crate::culling::CAMERA_VIEW].get();
        if count == 0 {
            return;
        }
        let water = |d: &&Draw| self.materials[d.material].kind == ShaderKind::Water;
        let hidden = self.water_hidden.borrow();
        // Each water part, or as much of it as the game drew.
        let parts: Vec<(&'a Draw, std::ops::Range<u32>)> = match self.water_shown.borrow().as_deref() {
            Some(shown) => self
                .batches
                .iter()
                .enumerate()
                .filter(|(batch, _)| hidden.binary_search(&(*batch as u32)).is_err())
                .map(|(_, d)| d)
                .filter(water)
                .flat_map(|d| {
                    shown.iter().filter(move |shown| shown.0 as usize == d.group).filter_map(move |&(_, start, count)| {
                        let (from, to) = (start.max(d.indices.start), (start + count).min(d.indices.end));
                        (from < to).then_some((d, from..to))
                    })
                })
                .collect(),
            None => self.draws.iter().filter(water).map(|d| (d, d.indices.clone())).collect(),
        };
        if parts.is_empty() {
            return;
        }
        let region = instances.region(crate::culling::CAMERA_VIEW);
        pass.set_vertex_buffer(1, instances.buffer.slice(region..region + count as u64 * INSTANCE_BYTES));
        let mut bound_group = usize::MAX;
        for (d, indices) in parts {
            if d.group != bound_group {
                let g = &self.groups[d.group];
                pass.set_vertex_buffer(0, g.vertices.slice(..));
                pass.set_index_buffer(g.indices.slice(..), wgpu::IndexFormat::Uint32);
                bound_group = d.group;
            }
            pass.set_bind_group(material_group(), &self.materials[d.material].bind_group, &[]);
            pass.draw_indexed(indices, 0, 0..count);
        }
    }

    /// The water batches' parts as the game draws them (vertex group, index
    /// start and count): what the bridge keeps the game from drawing once
    /// ours does. `foam_only`: only those of `ps_fp_wtr01` ([`GpuMaterial::foam`]).
    pub fn water_parts(&self, foam_only: bool) -> Vec<(u32, u32, u32)> {
        self.batches
            .iter()
            .filter(|d| self.materials[d.material].kind == ShaderKind::Water && (self.materials[d.material].foam || !foam_only))
            .map(|d| (d.group as u32, d.indices.start, d.indices.end - d.indices.start))
            .collect()
    }

    /// Records those of `poses`' draws in `span` (this model's) whose
    /// material passes `filter`: those the camera sees, or (`casting`)
    /// those that cast shadows. The pass must have a skinned pipeline set.
    pub(crate) fn draw_posed<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        poses: &'a Poses,
        span: Range<u32>,
        casting: bool,
        // Only the draws that are changing their level of detail, or only
        // those that aren't; `None` for all of them.
        fading: Option<bool>,
        filter: impl Fn(&GpuMaterial) -> bool,
    ) {
        let mut bound = false;
        let mut bound_group = usize::MAX;
        for i in span.start as usize..(span.end as usize).min(poses.draws.len()) {
            let posed = &poses.draws[i];
            if !(if casting { posed.cast } else { posed.seen }) || fading.is_some_and(|fading| fading != (posed.fade != 0.0)) {
                continue;
            }
            let Some(d) = self.batches.get(posed.batch as usize) else { continue };
            let material = &self.materials[d.material];
            let Some(skin) = &self.groups[d.group].skin else { continue };
            if !filter(material) {
                continue;
            }
            if !bound {
                pass.set_bind_group(2, &poses.bind, &[]);
                pass.set_vertex_buffer(2, poses.firsts.slice(..));
                bound = true;
            }
            if d.group != bound_group {
                let g = &self.groups[d.group];
                pass.set_vertex_buffer(0, g.vertices.slice(..));
                pass.set_vertex_buffer(1, skin.slice(..));
                pass.set_index_buffer(g.indices.slice(..), wgpu::IndexFormat::Uint32);
                bound_group = d.group;
            }
            pass.set_bind_group(material_group(), &material.bind_group, &[]);
            // The "instance" picks this draw's entry in the first-row stream.
            pass.draw_indexed(d.indices.clone(), 0, i as u32..i as u32 + 1);
        }
    }
}

/// A tangent for each vertex of a replacement plant's part, from how its
/// texture runs across its triangles: along +u, with the sign that makes
/// `cross(normal, tangent) * w` run along +v, as the game's meshes have them.
fn flora_tangents(part: &flora::Part) -> Vec<[f32; 4]> {
    let mut along = vec![(Vec3::ZERO, Vec3::ZERO); part.vertices.len()];
    for triangle in part.indices.chunks_exact(3) {
        let [a, b, c] = [triangle[0] as usize, triangle[1] as usize, triangle[2] as usize].map(|i| &part.vertices[i]);
        let (e1, e2) = (Vec3::from(b.position) - Vec3::from(a.position), Vec3::from(c.position) - Vec3::from(a.position));
        let (u1, v1, u2, v2) = (b.uv[0] - a.uv[0], b.uv[1] - a.uv[1], c.uv[0] - a.uv[0], c.uv[1] - a.uv[1]);
        let det = u1 * v2 - u2 * v1;
        if det.abs() < 1e-12 {
            continue;
        }
        let (t, bitangent) = ((e1 * v2 - e2 * v1) / det, (e2 * u1 - e1 * u2) / det);
        for &i in triangle {
            along[i as usize].0 += t;
            along[i as usize].1 += bitangent;
        }
    }
    part.vertices
        .iter()
        .zip(along)
        .map(|(v, (t, bitangent))| {
            let n = Vec3::from(v.normal);
            let t = (t - n * n.dot(t)).normalize_or_zero();
            let t = if t == Vec3::ZERO { n.any_orthonormal_vector() } else { t };
            let w = if n.cross(t).dot(bitangent) < 0.0 { -1.0 } else { 1.0 };
            [t.x, t.y, t.z, w]
        })
        .collect()
}

/// One draw of a skinned model in a pose.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PosedDraw {
    /// Which batch, as [`GpuModel::pick`] numbers them.
    pub batch: u32,
    /// Where its bones start in the rows given to [`Poses::set`].
    pub first_row: u32,
    /// Where the same bones as they stood in the frame before start, in the
    /// same rows: what its motion is worked out from. `first_row` for none
    /// (then only the camera's motion is its).
    pub prev_first_row: u32,
    /// Whether the camera sees it, and whether it casts shadows.
    pub seen: bool,
    pub cast: bool,
    /// How far it is into a change of level of detail, as
    /// [`Instances::fade`] has it: 0 for no change.
    pub fade: f32,
    /// As [`Instances::mark`]: its level of detail plus one, for the debug
    /// view that colours by it.
    pub mark: f32,
    /// The light of its surroundings as the game measured it for this
    /// draw: for each of red, green and blue the four numbers
    /// `surroundings` in `atmosphere.wgsl` takes, as illuminance in our
    /// units. All zero for none: it is lit as the frame says.
    pub light: [[f32; 4]; 3],
    /// A colour of the game's for the draw's surface, and what to do with
    /// it: 2, multiply the surface's own colour by it (the game's mesh
    /// colour: hair the player has dyed is its texture times this); 1, in
    /// place of the surface's own; all zero for none.
    pub paint: [f32; 4],
    /// The game's glow over a pattern for the draw (`IndividualBuffer`
    /// of `ps_fp_pbs20`: A2's when she rages): its colour and how far it
    /// has spread (`g_PatternHilightParam`), and where its bright band is
    /// (`g_AnimationParam.x`). All zero for none.
    pub glow: [[f32; 4]; 2],
}

/// Every skinned model as it stands this frame: each of their draws with
/// the bones that draw is bent by, all in one buffer (it changes every
/// frame, and one write is cheaper than one per model). Bones are
/// bone-to-world matrices, three rows of four floats each (the translation
/// in each row's fourth), so a posed model needs no placing. Which draws are
/// which model's is the caller's to know ([`crate::renderer::Scene::posed`]).
pub struct Poses {
    layout: wgpu::BindGroupLayout,
    rows: wgpu::Buffer,
    row_capacity: u64,
    pub(crate) bind: wgpu::BindGroup,
    pub(crate) firsts: wgpu::Buffer,
    first_capacity: u64,
    pub(crate) draws: Vec<PosedDraw>,
}

impl Poses {
    pub fn new(device: &wgpu::Device, materials: &Materials) -> Poses {
        let layout = materials.bones_layout.clone();
        let (rows, bind) = Self::rows_buffer(device, &layout, 3 * 64);
        Poses { layout, rows, row_capacity: 3 * 64, bind, firsts: Self::firsts_buffer(device, 16), first_capacity: 16, draws: Vec::new() }
    }

    fn rows_buffer(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, rows: u64) -> (wgpu::Buffer, wgpu::BindGroup) {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bone-rows"),
            size: rows * 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bone-rows"),
            layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }],
        });
        (buffer, bind)
    }

    fn firsts_buffer(device: &wgpu::Device, draws: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bone-first-rows"),
            size: draws * POSED_BYTES,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Gives this frame's poses: every draw's bone rows, one after another,
    /// and the draws that use them.
    pub fn set(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, rows: &[[f32; 4]], draws: Vec<PosedDraw>) {
        if rows.len() as u64 > self.row_capacity {
            self.row_capacity = (rows.len() as u64).next_power_of_two();
            (self.rows, self.bind) = Self::rows_buffer(device, &self.layout, self.row_capacity);
        }
        if draws.len() as u64 > self.first_capacity {
            self.first_capacity = (draws.len() as u64).next_power_of_two();
            self.firsts = Self::firsts_buffer(device, self.first_capacity);
        }
        if !rows.is_empty() {
            queue.write_buffer(&self.rows, 0, bytemuck::cast_slice(rows));
        }
        // First rows (now and before), fade, mark, then the light's twelve
        // numbers, the paint's four and the glow's eight: a hundred and
        // twelve bytes a draw.
        let firsts: Vec<u32> = draws
            .iter()
            .flat_map(|draw| {
                [draw.first_row, draw.prev_first_row, draw.fade.to_bits(), draw.mark.to_bits()]
                    .into_iter()
                    .chain(draw.light.into_iter().flatten().chain(draw.paint).chain(draw.glow.into_iter().flatten()).map(f32::to_bits))
            })
            .collect();
        if !firsts.is_empty() {
            queue.write_buffer(&self.firsts, 0, bytemuck::cast_slice(&firsts));
        }
        self.draws = draws;
    }

    pub fn is_empty(&self) -> bool {
        self.draws.is_empty()
    }

    /// The frame's bone rows, for whatever else bends vertices by them.
    pub(crate) fn rows(&self) -> &wgpu::Buffer {
        &self.rows
    }

    /// Whether any draw is partway through a change of level of detail.
    pub(crate) fn fading(&self) -> bool {
        self.draws.iter().any(|draw| draw.fade != 0.0)
    }
}

/// What the instance buffer holds for one placement: its world transform by
/// column, then the game's three plant-sway vectors (zeros for what doesn't
/// sway). The sway reads only three numbers of each vector: the first's
/// fourth says whether the instances move about, the second's is their
/// mark and the third's is the placement's fade (see
/// [`Instances::measured`], [`Instances::mark`] and [`Instances::fade`]).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct InstanceData {
    transform: [f32; 16],
    sway: [f32; 12],
    /// See [`Instances::bend`].
    bend: [f32; 4],
    /// The placement as it stood in the frame before, for its motion: its
    /// transform by row, three rows; then the two sway phases and the lean
    /// (`Before` in model.wgsl).
    before: [f32; 16],
}

pub(crate) const INSTANCE_BYTES: u64 = std::mem::size_of::<InstanceData>() as u64;

/// Every placement of one model, culled per view each frame.
///
/// The vertex buffer (a mat4 per instance in locations 6–9, and its plant
/// sway in 10–12) holds one region per view (camera, each shadow cascade).
/// [`Instances::cull`]
/// compacts the placements that view can see into its region. A model placed
/// once (a world tile) is culled per DRAW instead, since its hundreds of
/// draws spread over a tile while it has only the one transform.
pub struct Instances {
    buffer: wgpu::Buffer,
    transforms: Vec<glam::Mat4>,
    /// Each placement's plant sway; empty when none of them sways.
    sways: Vec<[f32; 12]>,
    /// How far each placement is into a change of level of detail; empty
    /// when none of them is changing.
    fades: Vec<f32>,
    /// How each placement leans in the wind; empty when none does.
    bends: Vec<[f32; 4]>,
    mark: f32,
    /// 1 if these are things that move about: see [`Instances::measured`].
    measured: f32,
    capacity: u64,
    visible: [Cell<u32>; VIEWS],
    /// Per view, which draws survive (single-instance models only).
    draw_masks: RefCell<[Vec<bool>; VIEWS]>,
    /// The batches to draw in place of the model's own lists, if chosen.
    picked: Option<Vec<u32>>,
    /// Batches the game hides at these placements on purpose, which rays
    /// aren't to meet either (sorted; see [`crate::rt::World`]).
    left_out: Vec<u32>,
    /// What the game casts into its far shadow maps only (a coarse
    /// stand-in for distant shadows): drawn into ours only from the third
    /// on, and never met by rays.
    far_only: bool,
    /// For each placement, where its batches' light is in the game's light
    /// maps: by batch (sorted), [`LightRect`]s. Empty for none.
    light: Vec<Vec<(u32, LightRect)>>,
    /// The same as runs, one for each batch that any placement has a rect
    /// for: the batch's place in what was picked, and a rect a placement
    /// (off for one that has none).
    light_runs: Vec<(u32, Vec<LightRect>)>,
    /// Where this frame's buffer holds those runs ([`Instances::place_light`]):
    /// the batch's place in what was picked, and the first rect's.
    light_placed: RefCell<Vec<(u32, u32)>>,
    /// Per view, what its region of the buffer holds: most placements
    /// don't move, and what is already there needn't be written again.
    written: RefCell<[Vec<u8>; VIEWS]>,
    /// The frame these were last changed in, and what they held before
    /// that: where they stood in the frame before, while it is this frame.
    changed: u64,
    before: Before,
    pub count: u32,
}

pub const INSTANCE_ATTRIBUTES: [wgpu::VertexAttribute; 8] = wgpu::vertex_attr_array![
    6 => Float32x4, 7 => Float32x4, 8 => Float32x4, 9 => Float32x4, 10 => Float32x4, 11 => Float32x4, 12 => Float32x4, 13 => Float32x4
];
/// [`INSTANCE_ATTRIBUTES`] and the placement as it stood in the frame
/// before, for the passes that write motion (`vs_motion` in model.wgsl).
pub const INSTANCE_MOTION_ATTRIBUTES: [wgpu::VertexAttribute; 12] = wgpu::vertex_attr_array![
    6 => Float32x4, 7 => Float32x4, 8 => Float32x4, 9 => Float32x4, 10 => Float32x4, 11 => Float32x4, 12 => Float32x4, 13 => Float32x4,
    14 => Float32x4, 15 => Float32x4, 16 => Float32x4, 17 => Float32x4
];

/// The renderer's frame count: what tells [`Instances`] that a change of
/// theirs was made this frame, and that what they held before it is where
/// they stood in the frame before.
static FRAME: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) fn frame_number() -> u64 {
    FRAME.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn next_frame() {
    FRAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// What [`Instances`] held before the first change made to them in a frame.
#[derive(Default)]
struct Before {
    transforms: Vec<glam::Mat4>,
    sways: Vec<[f32; 12]>,
    bends: Vec<[f32; 4]>,
}

impl Instances {
    pub fn new(device: &wgpu::Device, transforms: &[glam::Mat4]) -> Instances {
        let capacity = transforms.len().max(1) as u64;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("instances"),
            size: capacity * INSTANCE_BYTES * VIEWS as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Instances {
            buffer,
            transforms: transforms.to_vec(),
            sways: Vec::new(),
            fades: Vec::new(),
            bends: Vec::new(),
            mark: 0.0,
            measured: 0.0,
            written: RefCell::new(Default::default()),
            capacity,
            visible: Default::default(),
            draw_masks: RefCell::new(Default::default()),
            picked: None,
            left_out: Vec::new(),
            far_only: false,
            light: Vec::new(),
            light_runs: Vec::new(),
            light_placed: RefCell::new(Vec::new()),
            changed: 0,
            before: Before::default(),
            count: transforms.len() as u32,
        }
    }

    /// Keeps what these hold, the first time they are changed in a frame:
    /// it is where they stood in the frame before.
    fn changing(&mut self) {
        let now = frame_number();
        if self.changed != now {
            self.changed = now;
            self.before.transforms.clone_from(&self.transforms);
            self.before.sways.clone_from(&self.sways);
            self.before.bends.clone_from(&self.bends);
        }
    }

    /// Says which batches the game hides at these placements on purpose
    /// (sorted): rays are traced past them.
    pub fn leave_out(&mut self, batches: Vec<u32>) {
        self.left_out = batches;
    }

    pub(crate) fn left_out(&self) -> &[u32] {
        &self.left_out
    }

    /// Says whether these placements cast into the far shadow maps only.
    pub fn far_only(&mut self, far: bool) {
        self.far_only = far;
    }

    pub fn is_far_only(&self) -> bool {
        self.far_only
    }

    /// Whether these draw batches picked for them, not a whole list: then
    /// a `SHADOW` proxy among them stands beside the model's own surfaces
    /// ([`GpuModel::whole_of`]), not for them.
    pub(crate) fn is_picked(&self) -> bool {
        self.picked.is_some()
    }

    /// Chooses what these instances draw of their model: `batches` from
    /// [`GpuModel::pick`], in every view, in place of the model's most
    /// detailed level (and of its `SHADOW` proxies in shadow views). `None`
    /// goes back to those.
    pub fn pick(&mut self, batches: Option<Vec<u32>>) {
        self.picked = batches;
        for visible in &self.visible {
            visible.set(0);
        }
    }

    /// How many draws these instances make of `model` as shadow casters,
    /// before culling: part of what tells the shadow cache its casters changed.
    pub(crate) fn caster_count(&self, model: &GpuModel) -> usize {
        self.picked.as_ref().map_or_else(|| model.caster_count(), Vec::len)
    }

    /// Says where each placement's batches find their light in the game's
    /// light maps (`light[placement]`: batch and rect, sorted by batch).
    /// Read only where the batches were picked ([`Instances::pick`]): the
    /// camera then has every placement in order.
    pub fn set_light(&mut self, light: Vec<Vec<(u32, LightRect)>>) {
        self.light_runs = match &self.picked {
            Some(picked) if !light.is_empty() => picked
                .iter()
                .enumerate()
                .filter_map(|(at, batch)| {
                    let run: Vec<LightRect> = light.iter().map(|of| of.binary_search_by_key(batch, |(b, _)| *b).map_or(LightRect::default(), |found| of[found].1)).collect();
                    run.iter().any(|rect| rect.on > 0.5).then_some((at as u32, run))
                })
                .collect(),
            _ => Vec::new(),
        };
        self.light = light;
        self.light_placed.borrow_mut().clear();
    }

    /// Puts these placements' runs of light-map rects at the end of
    /// `rects` (the frame's, at most [`MAX_LIGHT_RECTS`]), for the lit pass
    /// to find them there.
    pub(crate) fn place_light(&self, rects: &mut Vec<LightRect>) {
        let mut placed = self.light_placed.borrow_mut();
        placed.clear();
        for (at, run) in &self.light_runs {
            if rects.len() + run.len() > MAX_LIGHT_RECTS {
                break;
            }
            placed.push((*at, rects.len() as u32));
            rects.extend_from_slice(run);
        }
    }

    /// What [`Instances::set_light`] last said.
    pub fn light(&self) -> &[Vec<(u32, LightRect)>] {
        &self.light
    }

    /// The batches these placements draw in place of the model's own
    /// lists, if any were chosen.
    pub fn picked(&self) -> Option<&[u32]> {
        self.picked.as_deref()
    }

    pub fn transforms(&self) -> &[glam::Mat4] {
        &self.transforms
    }

    /// Replaces the placements, keeping the GPU buffer while they fit in it.
    /// Nothing is visible in any view until that view is culled again; the
    /// shadow cascades are culled only when re-baked, so whoever moves
    /// casters should also call [`crate::shadow::Shadows::invalidate`].
    pub fn set(&mut self, device: &wgpu::Device, transforms: &[glam::Mat4]) {
        if transforms.len() as u64 > self.capacity {
            let picked = self.picked.take();
            *self = Instances::new(device, transforms);
            self.picked = picked;
            return;
        }
        self.changing();
        self.transforms.clear();
        self.transforms.extend_from_slice(transforms);
        self.sways.clear();
        self.fades.clear();
        self.bends.clear();
        self.mark = 0.0;
        self.measured = 0.0;
        self.count = transforms.len() as u32;
        for visible in &self.visible {
            visible.set(0);
        }
    }

    /// Says that these placements are not the ones held before (another
    /// model's, say, in a reused list): they have no motion of their own
    /// this frame. Call after [`Instances::set`].
    pub fn unmoved(&mut self) {
        self.changing();
        self.before = Before::default();
    }

    /// Gives each placement its plant sway for this frame: the game's three
    /// `g_randSeed` vectors, one after another. Call after [`Instances::set`],
    /// with as many as there are placements (or none, for no sway).
    pub fn sway(&mut self, sways: &[[f32; 12]]) {
        self.changing();
        self.sways.clear();
        if sways.len() == self.transforms.len() {
            self.sways.extend_from_slice(sways);
        }
    }

    pub fn sways(&self) -> &[[f32; 12]] {
        &self.sways
    }

    /// Leans each placement in a wind of the caller's making, as a tree
    /// leans: how far its top is pushed over along the world's x and z, in
    /// metres, and how tall it is in the model's own space (`bent` in
    /// `model.wgsl` spreads that down the tree); and, fourth, how far its
    /// leaves flutter, in metres, where the game's wind doesn't move them
    /// (a replacement plant's). Call after [`Instances::set`], with as many
    /// as there are placements (or none).
    pub fn bend(&mut self, bends: &[[f32; 4]]) {
        self.changing();
        self.bends.clear();
        if bends.len() == self.transforms.len() {
            self.bends.extend_from_slice(bends);
        }
    }

    /// Says how far each placement is into a change of level of detail,
    /// during which it is drawn at both levels, each through the holes of
    /// the other (`gives_way` in `model.wgsl`): 0 for no change, up to 1 on
    /// what is coming in, down to -1 on what is going out. Call after
    /// [`Instances::set`], with as many as there are placements (or none).
    pub fn fade(&mut self, fades: &[f32]) {
        self.fades.clear();
        if fades.len() == self.transforms.len() && fades.iter().any(|fade| *fade != 0.0) {
            self.fades.extend_from_slice(fades);
        }
    }

    /// Whether any placement is partway through a change: holes are then
    /// cut in whatever these instances draw, in the depth pre-pass too.
    pub fn fading(&self) -> bool {
        !self.fades.is_empty()
    }

    /// A number for [`crate::DebugView::Detail`] to colour these instances
    /// by: the level of detail they are drawn at plus one, or 0 for none to
    /// speak of. Call after [`Instances::set`].
    pub fn mark(&mut self, mark: f32) {
        self.mark = mark;
    }

    /// Says these are things that move about (a weapon, a crate), which
    /// the game lights by a measure of where they are, as it does what
    /// bones bend, and not by the place's cube maps as it does scenery
    /// (`ambient_light` in `atmosphere.wgsl`). Call after
    /// [`Instances::set`].
    pub fn measured(&mut self, measured: bool) {
        self.measured = measured as u32 as f32;
    }

    fn region(&self, view: usize) -> u64 {
        view as u64 * self.capacity * INSTANCE_BYTES
    }

    /// Culls `model`'s `list` against `frustum` for `view` and uploads the
    /// survivors. Returns how many instances survived.
    pub fn cull(&self, queue: &wgpu::Queue, model: &GpuModel, view: usize, list: DrawList, frustum: &Frustum) -> u32 {
        let mut masks = self.draw_masks.borrow_mut();
        // Where they stood in the frame before: as they were before this
        // frame's change, if they were changed this frame and are as many;
        // otherwise where they stand.
        let moved = self.changed == frame_number() && self.before.transforms.len() == self.transforms.len();
        let data = |i: usize| {
            let mut sway = self.sways.get(i).copied().unwrap_or_default();
            (sway[3], sway[7], sway[11]) = (self.measured, self.mark, self.fades.get(i).copied().unwrap_or(0.0));
            let bend = self.bends.get(i).copied().unwrap_or_default();
            let (was, was_sway, was_bend) = if moved {
                (self.before.transforms[i], self.before.sways.get(i).copied().unwrap_or(sway), self.before.bends.get(i).copied().unwrap_or(bend))
            } else {
                (self.transforms[i], sway, bend)
            };
            let rows = was.transpose().to_cols_array();
            let mut before = [0.0; 16];
            before[..12].copy_from_slice(&rows[..12]);
            before[12..].copy_from_slice(&[was_sway[1], was_sway[5], was_bend[0], was_bend[1]]);
            InstanceData { transform: self.transforms[i].to_cols_array(), sway, bend, before }
        };
        // What was picked for the camera was in someone's view already, and
        // their bounds (a plant in the wind, a tile's one piece) are better
        // than ours.
        let kept: Vec<InstanceData> = if view == CAMERA_VIEW && list == DrawList::Main && self.picked.is_some() {
            masks[view].clear();
            (0..self.transforms.len()).map(data).collect()
        } else if self.transforms.len() == 1 {
            let m = self.transforms[0];
            masks[view] = model
                .resolved(self.picked.as_deref(), list)
                .map(|(_, &(lo, hi), _)| {
                    let (c, e) = transform_aabb(&m, lo, hi);
                    frustum.intersects(c, e)
                })
                .collect();
            if masks[view].iter().any(|&v| v) { vec![data(0)] } else { Vec::new() }
        } else {
            masks[view].clear();
            let (lo, hi) = if list == DrawList::Shadow { model.shadow_bounds } else { model.bounds };
            (0..self.transforms.len())
                .filter(|&i| {
                    let (c, e) = transform_aabb(&self.transforms[i], lo, hi);
                    frustum.intersects(c, e)
                })
                .map(data)
                .collect()
        };
        let bytes: &[u8] = bytemuck::cast_slice(&kept);
        let written = &mut self.written.borrow_mut()[view];
        if !kept.is_empty() && written.as_slice() != bytes {
            queue.write_buffer(&self.buffer, self.region(view), bytes);
            written.clear();
            written.extend_from_slice(bytes);
        }
        self.visible[view].set(kept.len() as u32);
        kept.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batches(meshes: &[usize]) -> Vec<Draw> {
        meshes.iter().map(|&mesh| Draw { group: 0, indices: 0..3, vertices: 0..0, material: 0, mesh, bone_set: None }).collect()
    }

    #[test]
    fn stand_ins_go_by_the_mesh_each_batch_draws() {
        let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let coarse = names(&["g31219__build_11219_15", "g31318_GROUND_31318_road00", "helper"]);
        assert_eq!(stand_ins("wd4/g40708", &coarse, &batches(&[0, 1, 0])), [Some(31219), Some(31318), Some(31219)], "the helper no batch draws doesn't count");
        assert_eq!(stand_ins("wd4/g40708", &coarse, &batches(&[0, 2])), [None, None]);
    }
}
