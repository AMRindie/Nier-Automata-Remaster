//! What the game is drawing: which model, which part of it, and where.
//!
//! The game's renderer sees a model as buffers. Each vertex and index buffer
//! it creates is hashed and looked up in the pack's geometry index
//! (`na_formats::geometry`, built by `na geometry-hashes`), and a buffer that
//! is recognised is tagged, on the D3D11 object itself, with the model and
//! vertex group it holds. At a draw call the tags of the bound buffers then
//! say what is being drawn, with nothing here tracking object lifetimes.
//!
//! When dumps are on, every creation is also recorded; a capture request
//! writes the record out as `buffers.csv`, with a summary in the log.
//!
//! The second half of the module puts that to use: while something wants
//! the scene (the remake view), every frame's draw calls are read for which
//! model stands where, which parts of it the game draws there, and through
//! which camera the game is looking.

use crate::config;
use crate::shadows::Pass;
use na_formats::geometry::{GeometryIndex, Stream};
use na_formats::identify::content_hash;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11DeviceChild, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_INDEX_BUFFER, D3D11_BIND_VERTEX_BUFFER,
    D3D11_BUFFER_DESC, D3D11_SUBRESOURCE_DATA,
};

/// Private-data key on recognised vertex and index buffers: a [`Tag`].
const GEOMETRY: GUID = GUID::from_u128(0x6e615f62_7269_6467_655f_67656f_6d6574);

/// What a recognised buffer holds.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tag {
    /// Index into the geometry index's model list.
    pub model: u32,
    pub group: u16,
    /// 0 vertices, 1 the extra vertex stream, 2 indices.
    pub stream: u8,
    /// How many vertex groups in the game hold these same bytes. Above 1,
    /// `model` and `group` are only the first of them.
    pub sharing: u8,
}

fn index() -> Option<&'static GeometryIndex> {
    static INDEX: OnceLock<Option<GeometryIndex>> = OnceLock::new();
    INDEX
        .get_or_init(|| {
            let path = config::pack_dir()?.join("geometry_hashes.txt");
            match GeometryIndex::read(&path) {
                Ok(index) => {
                    log!("geometry index: {} buffers of {} models", index.entries().len(), index.models().len());
                    Some(index)
                }
                Err(e) => {
                    log!("no geometry index at {}: {e}", path.display());
                    None
                }
            }
        })
        .as_ref()
}

/// The name of a tagged model, as `bundle path:file name`.
pub fn model_name(model: u32) -> &'static str {
    index().map_or("?", |index| index.model(model))
}

/// One vertex or index buffer the game created.
struct Created {
    ms: u32,
    desc: D3D11_BUFFER_DESC,
    has_data: bool,
    hash: Option<u64>,
    tag: Option<Tag>,
}

fn census() -> Option<&'static Mutex<Vec<Created>>> {
    static CENSUS: OnceLock<Option<Mutex<Vec<Created>>>> = OnceLock::new();
    CENSUS.get_or_init(|| config::dump_dir().map(|_| Mutex::new(Vec::new()))).as_ref()
}

fn elapsed_ms() -> u32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u32
}

/// Called when the game has created a buffer: a vertex or index buffer that
/// came with its contents is identified and tagged.
pub unsafe fn buffer_created(desc: &D3D11_BUFFER_DESC, initial: *const D3D11_SUBRESOURCE_DATA, buffer: *mut c_void) {
    if desc.BindFlags & (D3D11_BIND_VERTEX_BUFFER.0 | D3D11_BIND_INDEX_BUFFER.0) as u32 == 0 {
        return;
    }
    let data = initial.as_ref().map(|d| d.pSysMem).filter(|p| !p.is_null());
    let hash = data.map(|p| content_hash(std::slice::from_raw_parts(p as *const u8, desc.ByteWidth as usize)));
    let tag = hash.and_then(|hash| {
        let known = index()?.lookup(hash);
        let first = known.first()?;
        let stream = match first.stream {
            Stream::Vertices => 0,
            Stream::Extra => 1,
            Stream::Indices => 2,
        };
        Some(Tag { model: first.model, group: first.group, stream, sharing: known.len().min(255) as u8 })
    });
    if let (Some(tag), Some(child)) = (tag, ID3D11DeviceChild::from_raw_borrowed(&buffer)) {
        let _ = child.SetPrivateData(&GEOMETRY, std::mem::size_of::<Tag>() as u32, Some(&tag as *const Tag as *const c_void));
    }
    if let Some(census) = census() {
        census.lock().unwrap_or_else(|e| e.into_inner()).push(Created { ms: elapsed_ms(), desc: *desc, has_data: data.is_some(), hash, tag });
    }
}

/// What `buffer` holds, if it was recognised when it was created.
pub unsafe fn tag_of(buffer: &ID3D11Buffer) -> Option<Tag> {
    let mut tag = Tag { model: 0, group: 0, stream: 0, sharing: 0 };
    let mut size = std::mem::size_of::<Tag>() as u32;
    buffer.GetPrivateData(&GEOMETRY, &mut size, Some(&mut tag as *mut Tag as *mut c_void)).ok()?;
    (size as usize == std::mem::size_of::<Tag>()).then_some(tag)
}

/// Writes everything recorded so far to `<dir>/buffers.csv` and a summary to
/// the log. Called when a capture is requested.
pub fn write_census(dir: &Path) {
    let Some(census) = census() else { return };
    let census = census.lock().unwrap_or_else(|e| e.into_inner());
    let mut csv = String::from("ms,bytes,bind,usage,cpu_access,has_data,hash,model,group,stream,sharing\n");
    for c in census.iter() {
        csv.push_str(&format!(
            "{},{},{:#x},{},{:#x},{},{},{},{},{},{}\n",
            c.ms,
            c.desc.ByteWidth,
            c.desc.BindFlags,
            c.desc.Usage.0,
            c.desc.CPUAccessFlags,
            c.has_data as u8,
            c.hash.map(|h| format!("{h:016x}")).unwrap_or_default(),
            c.tag.map(|t| model_name(t.model)).unwrap_or_default(),
            c.tag.map(|t| t.group.to_string()).unwrap_or_default(),
            c.tag.map(|t| ["vertices", "extra", "indices"][t.stream as usize]).unwrap_or_default(),
            c.tag.map_or(0, |t| t.sharing),
        ));
    }
    if let Err(e) = std::fs::write(dir.join("buffers.csv"), csv) {
        log!("couldn't write the buffer census: {e}");
    }
    let count = |f: fn(&Created) -> bool| census.iter().filter(|c| f(c)).count();
    log!(
        "geometry census: {} vertex and index buffers created, {} with their contents, {} recognised ({} of those shared between models)",
        census.len(),
        count(|c| c.has_data),
        count(|c| c.tag.is_some()),
        count(|c| c.tag.is_some_and(|t| t.sharing > 1))
    );
}

// ---------------------------------------------------------------------------
// The scene, frame by frame: where the camera is, where the sun is, which
// models stand where, and which parts of them the game draws.
//
// A model stands where its world matrix puts it, and the game keeps that in
// a 64-byte constant buffer of its own, bound to the vertex shader's slot 11
// when the model is drawn. A constant buffer can't be read back without
// stalling the GPU, so what the game writes to buffers of that size (and of
// the camera's size) is remembered on the buffer as it is written. A draw
// call then says "these indices of this model, there" for the price of a
// few lookups.
//
// All of that happens only while something wants the scene. The game
// rarely rewrites a world matrix, so when the scene is first wanted most
// are unknown, and are read back from the GPU after all, a few a frame,
// until every buffer in use has been seen once.
//
// The parts matter as much as the place. The game draws a model at the
// level of detail its distance calls for, and of a world tile only the
// pieces in view: one draw call in a hundred and fifty, for a far tile.
//
// Not everything stands still in one place. What the vertex shader does
// besides placing a model is read off its bytecode when the game creates it
// ([`vertex_shader_kind`]):
//
// * **Instanced** draws (grass, mostly) put the same model in many places
//   at once: the buffer at slot 11 holds a world matrix per instance, and
//   each becomes a placement like any other.
// * **Swaying** draws (plants) bend their vertices in the wind by three
//   "seed" vectors the game keeps in another buffer, at slot 2. They are
//   noted beside the placement, for whoever draws it to bend it the same.
// * **Skinned** draws (characters) have no placement at all: slot 11 holds
//   a bone-to-world matrix for each bone of the draw, three rows of four
//   floats each. Those are the draw's pose.
//
// The game draws everything three times over: into a depth pre-pass, into
// the sun's shadow maps, and then into the lit scene. The first two say
// all there is to know, so the scene is settled at the first model drawn
// into the third. From then on a draw call gets an answer: whether the
// depth pre-pass drew the same part of the same placement, which is what
// lets someone draw it in the game's place ([`draw`]).

/// Private-data key on the constant buffers the scene is read from: when
/// their contents were last noted (an [`EPOCH`]), then those contents.
const CONTENTS: GUID = GUID::from_u128(0x6e615f62_7269_6467_655f_636f6e_74656e);
/// Goes up each time the scene starts being wanted. What was remembered on
/// a buffer in an earlier epoch may have been overwritten since, unseen.
static EPOCH: AtomicU32 = AtomicU32::new(1);
/// The epoch of a buffer whose contents aren't known.
const NEVER: u32 = 0;
const WORLD_BYTES: u32 = 64;
/// One bone's matrix: three rows of four floats.
const BONE_BYTES: u32 = 48;
/// The largest buffer followed. A vertex shader sees 128 instances' world
/// matrices at most (8192 bytes), but the game makes a patch of plants a
/// buffer with room for every plant of the patch, and draws the ones in
/// view from its start: buffers of up to 12,096 bytes were seen. (While
/// only 8192 were followed, the densest patches of grass stayed the
/// game's: its old grass among ours.)
const FOLLOWED_BYTES: u32 = 16384;
/// The vertex-shader constant buffer slot a swaying draw's three seed
/// vectors are in, and their size.
const SWAY_SLOT: u32 = 2;
/// The pixel-shader constant buffer slot the game's lit shaders take the
/// scene's light from (`PSParamBuffer1`), and how many floats it holds.
const LIGHT_SLOT: u32 = 2;
const LIGHT_FLOATS: usize = 32;
/// The pixel-shader texture slots of the game's fog cubes: `g_FogLUT`, and
/// `g_BeforeFogLUT`, which it is fading from when the weather or the place
/// changes. Six faces of 32 texels a side each: the fog's colour by the way
/// one looks, and in alpha how much of the fog there is that way.
const FOG_CUBE_SLOTS: [u32; 2] = [12, 19];
const FOG_CUBE_SIDE: u32 = 32;

/// One of the game's fog cubes as read back: its texels as red, green,
/// blue and amount, linear, face after face.
pub type FogCube = Arc<Vec<u8>>;

/// The fog cubes last read back, each with the texture it was read from
/// (by its address): a texture is read once, when it is first seen bound.
static FOG_CUBES: Mutex<[(usize, Option<FogCube>); 2]> = Mutex::new([(0, None), (0, None)]);

/// The game's two fog cubes as its lit shader has them bound now: the one
/// it is fading to, and the one it is fading from. Reading one back stalls
/// the frame a moment, which happens when the game changes it (a new place,
/// a change in the weather). `None` if either isn't what is expected there.
unsafe fn fog_cubes(context: &ID3D11DeviceContext) -> Option<[FogCube; 2]> {
    use windows::Win32::Graphics::Direct3D11::{ID3D11ShaderResourceView, D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_TEXTURE2D_DESC};
    let mut both: [Option<FogCube>; 2] = [None, None];
    for (which, slot) in FOG_CUBE_SLOTS.into_iter().enumerate() {
        let mut view: [Option<ID3D11ShaderResourceView>; 1] = Default::default();
        context.PSGetShaderResources(slot, Some(&mut view));
        let view = view[0].take()?;
        let texture = view.GetResource().ok()?.cast::<ID3D11Texture2D>().ok()?;
        let address = texture.as_raw() as usize;
        if let (seen, Some(cube)) = &FOG_CUBES.lock().unwrap_or_else(|e| e.into_inner())[which] {
            if *seen == address {
                both[which] = Some(cube.clone());
                continue;
            }
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        if (desc.Width, desc.Height, desc.ArraySize, desc.MipLevels) != (FOG_CUBE_SIDE, FOG_CUBE_SIDE, 6, 1) {
            return None;
        }
        let mut view_desc = D3D11_SHADER_RESOURCE_VIEW_DESC::default();
        view.GetDesc(&mut view_desc);
        let device = context.GetDevice().ok()?;
        let mut texels = Vec::with_capacity((FOG_CUBE_SIDE * FOG_CUBE_SIDE * 4 * 6) as usize);
        for face in 0..6 {
            let pixels = crate::readback::read_texture(&device, context, &texture, face, view_desc.Format.0).ok()?;
            let bgra = matches!(pixels.format, 87 | 88 | 90..=93);
            let srgb = matches!(pixels.format, 29 | 91 | 93);
            if !(bgra || matches!(pixels.format, 27..=32)) || pixels.data.len() != (FOG_CUBE_SIDE * FOG_CUBE_SIDE * 4) as usize {
                return None;
            }
            let colour = |c: u8| if srgb { (((c as f32 / 255.0 + 0.055) / 1.055).powf(2.4).max(0.0) * 255.0 + 0.5) as u8 } else { c };
            for texel in pixels.data.chunks_exact(4) {
                let (r, b) = if bgra { (texel[2], texel[0]) } else { (texel[0], texel[2]) };
                texels.extend_from_slice(&[colour(r), colour(texel[1]), colour(b), texel[3]]);
            }
        }
        let cube: FogCube = Arc::new(texels);
        FOG_CUBES.lock().unwrap_or_else(|e| e.into_inner())[which] = (address, Some(cube.clone()));
        both[which] = Some(cube);
    }
    let [Some(to), Some(before)] = both else { return None };
    Some([to, before])
}

/// `D3D11_RESOURCE_MISC_BUFFER_STRUCTURED`.
const STRUCTURED: u32 = 0x40;
/// The pixel-shader texture slot of the game's point lights
/// (`g_PointLightAryBuffer`), and how many bytes each is: its place and how
/// far it reaches, its place as the camera sees it and which meshes it is
/// for, its colour and the distance within which it is at full strength.
const LAMP_SLOT: u32 = 20;
const LAMP_BYTES: u32 = 48;
/// Likewise for its spot lights (`g_SpotLightAryBuffer`): where each is and
/// the cosine of its cone's edge, its place as the camera sees it and which
/// meshes it is for, its colour and how fast it comes up inside the edge,
/// the way to it, and one over its reach and a scale.
const SPOT_SLOT: u32 = 22;
const SPOT_BYTES: u32 = 80;

/// The pixel-shader constant buffer slot of the game's `SH` buffer: the
/// light of the surroundings, which every lit draw is handed. Its first
/// sixteen floats are `g_R_Coeffs`, `g_G_Coeffs`, `g_B_Coeffs` (for each
/// colour, how much from everywhere and how much more from one side) and
/// `g_CubeBlendRate`.
const AMBIENT_SLOT: u32 = 6;
/// What is kept of it.
pub const AMBIENT_FLOATS: usize = 16;
/// How many draws of scenery are asked what they were handed, in a frame,
/// before one lit by the cube maps has been found.
const AMBIENT_ASKED: u32 = 12;

/// The game's light for the scene, as its lit shaders are given it:
/// `PSParamBuffer1`, eight vectors.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Light(pub [f32; LIGHT_FLOATS]);

impl Light {
    /// `g_lightColor`: the sun's colour and strength here and now. About
    /// (8, 7.2, 6.4) on a clear day; nothing at all indoors.
    pub fn sun(&self) -> [f32; 3] {
        [self.0[0], self.0[1], self.0[2]]
    }

    /// `g_lightVec`: the way to the sun the game lights the scene by, if
    /// it is one (a unit vector).
    pub fn to_sun(&self) -> Option<[f32; 3]> {
        let v = [self.0[4], self.0[5], self.0[6]];
        let length = v.iter().map(|c| c * c).sum::<f32>().sqrt();
        ((length - 1.0).abs() < 0.01).then_some(v)
    }

    /// `g_FogParam` and `g_FogColor`: the game's own distance fog, as its
    /// lit shaders work it out (`ps_fp_pbs00`): how much of a surface `d`
    /// metres away is fog is `saturate((d - start) * rate) ^ power`, and
    /// the fog is this colour (times a cube map's by direction, which is
    /// not read here), in the game's light units. Start, rate and power,
    /// then the colour.
    pub fn fog(&self) -> ([f32; 3], [f32; 3]) {
        ([self.0[8], self.0[9], self.0[10]], [self.0[28], self.0[29], self.0[30]])
    }

    /// `g_SpParam.w`: how far the game has come in fading its fog from one
    /// cube map to another, 0 (all the one before) to 1.
    pub fn fog_fade(&self) -> f32 {
        if self.0[19].is_finite() {
            self.0[19].clamp(0.0, 1.0)
        } else {
            1.0
        }
    }
}

/// The pixel-shader constant buffer slot the game's light shaft passes take
/// their numbers from (`CB`). `vleparticletexture` gets how much shaft air
/// there is by distance (`Particles[4]`: sixteen amounts; then
/// `IntensitySqrtInv`), 80 bytes, and draws them into a texture;
/// `vledirectional` gets the rest (`Near_Far_Stepnum[4]`, `LightColor[4]`,
/// `LightDirView_Range15`, `ScatterParam_Range7`) and walks the air with
/// them, and `vledirectionalsimple` the same with `ParticleParam` (as much
/// air everywhere) in place of the texture. Both in a buffer of 288 bytes.
const SHAFT_SLOT: u32 = 8;
const SHAFT_AIR_BYTES: u32 = 80;
/// How many of the shaft pass's floats are kept.
pub const SHAFT_FLOATS: usize = 44;
/// How many frames the game's shafts are taken to be there after its shaft
/// pass was last seen. A place without shafts has no shaft pass.
const SHAFTS_KEPT: u32 = 30;

/// The game's light shafts as its shaft pass was last given them.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct GameShafts {
    /// `Near_Far_Stepnum[4]` (each stretch's nearest and furthest depth,
    /// and how many steps it is walked in), `LightColor[4]` (what a step
    /// of sunlit air adds, rgb; the first's w is how many stretches there
    /// are), `LightDirView_Range15` (the way the light goes, as the camera
    /// sees it; w: what depth is multiplied by to look up the amount of
    /// air), `ScatterParam_Range7` (the lobe: x / |y + z cos|^1.5, cos
    /// between the way one looks and the way the light goes), and for the
    /// simple pass `ParticleParam` (x: how much air, everywhere).
    pub numbers: [f32; SHAFT_FLOATS],
    /// Whether the simple pass drew them: as much air everywhere.
    pub simple: bool,
    /// How much shaft air there is by distance, from the pass that draws
    /// it into a texture, if that was seen and followed this frame.
    pub air: Option<[f32; 16]>,
}

/// The game's shafts as last seen; the amounts of air seen this frame; how
/// many frames ago the shaft pass was seen; and whether it was seen but
/// its numbers couldn't be read.
static SHAFTS: Mutex<(Option<GameShafts>, Option<[f32; 16]>, u32, bool)> = Mutex::new((None, None, u32::MAX, false));

/// Called before the game's shaft pass draws its amounts of air into a
/// texture.
pub unsafe fn shaft_air_drawn(context: *mut c_void) {
    let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&context) else { return };
    let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(SHAFT_SLOT, Some(&mut buffer));
    let air = buffer[0].as_ref().and_then(|buffer| remembered_floats(buffer)).and_then(|floats| <[f32; 16]>::try_from(floats.get(..16)?).ok()).filter(|air| air.iter().all(|a| a.is_finite()));
    SHAFTS.lock().unwrap_or_else(|e| e.into_inner()).1 = air;
}

/// Called before the game's shaft pass walks the air (`simple`: its
/// simple version).
pub unsafe fn shafts_drawn(context: *mut c_void, simple: bool) {
    let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&context) else { return };
    let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(SHAFT_SLOT, Some(&mut buffer));
    let numbers = buffer[0].as_ref().and_then(|buffer| remembered_floats(buffer)).and_then(|floats| <[f32; SHAFT_FLOATS]>::try_from(floats.get(..SHAFT_FLOATS)?).ok()).filter(|n| n.iter().all(|v| v.is_finite()));
    let mut shafts = SHAFTS.lock().unwrap_or_else(|e| e.into_inner());
    shafts.2 = 0;
    shafts.3 = numbers.is_none();
    if let Some(numbers) = numbers {
        let air = if simple { None } else { shafts.1 };
        shafts.0 = Some(GameShafts { numbers, simple, air });
    }
}

/// Called at the end of every frame.
pub fn shafts_frame_ended() {
    let mut shafts = SHAFTS.lock().unwrap_or_else(|e| e.into_inner());
    shafts.1 = None;
    shafts.2 = shafts.2.saturating_add(1);
}

/// What the game's light shafts are now: `Ok(Some)` as its shaft pass was
/// last given them, `Ok(None)` if the game has had no shaft pass lately
/// (no shafts here), `Err` if it has but its numbers couldn't be read.
pub fn game_shafts() -> Result<Option<GameShafts>, ()> {
    let shafts = SHAFTS.lock().unwrap_or_else(|e| e.into_inner());
    if shafts.2 >= SHAFTS_KEPT {
        return Ok(None);
    }
    match (shafts.0, shafts.3) {
        (Some(seen), false) => Ok(Some(seen)),
        _ => Err(()),
    }
}

/// What a vertex shader does with its model, besides placing it.
pub const SKINNED: u8 = 1;
pub const INSTANCED: u8 = 2;
pub const SWAYS: u8 = 4;
/// Private-data key on the game's vertex shaders: those flags.
const VERTEX_SHADER_KIND: GUID = GUID::from_u128(0x6e615f62_7269_6467_655f_76735f_6b696e);
/// The flags of the vertex shader bound now.
static VERTEX_SHADER: AtomicU8 = AtomicU8::new(0);

/// What a vertex shader of the game's does, from its bytecode: the names of
/// the constants it declares are in there.
pub fn vertex_shader_kind(bytecode: &[u8]) -> u8 {
    let declares = |name: &[u8]| bytecode.windows(name.len()).any(|window| window == name);
    (declares(b"g_WorldArray") as u8 * SKINNED) | (declares(b"g_WorldInstancing") as u8 * INSTANCED) | (declares(b"g_randSeed") as u8 * SWAYS)
}

/// Called when the game has created a vertex shader from `bytecode`.
pub unsafe fn vertex_shader_created(shader: *mut c_void, bytecode: &[u8]) {
    let kind = vertex_shader_kind(bytecode);
    if kind != 0 {
        if let Some(child) = ID3D11DeviceChild::from_raw_borrowed(&shader) {
            let _ = child.SetPrivateData(&VERTEX_SHADER_KIND, 1, Some(&kind as *const u8 as *const c_void));
        }
    }
}

/// Called when the game binds a vertex shader (or none).
#[inline]
pub unsafe fn vertex_shader_bound(shader: *mut c_void) {
    let mut kind = 0u8;
    if let Some(child) = ID3D11DeviceChild::from_raw_borrowed(&shader) {
        let mut size = 1u32;
        let _ = child.GetPrivateData(&VERTEX_SHADER_KIND, &mut size, Some(&mut kind as *mut u8 as *mut c_void));
    }
    VERTEX_SHADER.store(kind, Ordering::Relaxed);
}
/// The game's `SceneBuffer`: view, projection, view-projection and inverse
/// view matrices.
const CAMERA_BYTES: u32 = 256;
/// The vertex-shader constant buffer slot the camera's matrices are in.
const CAMERA_SLOT: u32 = 0;
/// The vertex-shader constant buffer slot the game's models take their world
/// matrix (or bone matrices) from.
pub const WORLD_SLOT: u32 = 11;
/// World matrices written before the bridge was listening have to be read
/// back from the GPU, which stalls: no more than this many in one frame.
const READ_BACKS_PER_FRAME: u32 = 8;

/// A quick hash for the frame's tables: their keys are pointers and small
/// numbers, looked up at every draw call, and nothing hostile chooses them.
#[derive(Default, Clone, Copy)]
pub(crate) struct Quick(u64);

impl Quick {
    #[inline]
    fn mix(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl std::hash::Hasher for Quick {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut value = [0u8; 8];
            value[..chunk.len()].copy_from_slice(chunk);
            self.mix(u64::from_le_bytes(value));
        }
    }

    fn write_u16(&mut self, value: u16) {
        self.mix(value as u64);
    }

    fn write_u32(&mut self, value: u32) {
        self.mix(value as u64);
    }

    fn write_u64(&mut self, value: u64) {
        self.mix(value);
    }

    fn write_usize(&mut self, value: usize) {
        self.mix(value as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

pub(crate) type QuickMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<Quick>>;

/// The game's immediate context: the one whose bindings are followed. A
/// deferred context shares its code, so its calls arrive at the same hooks,
/// from other threads; those are answered by asking D3D11.
static IMMEDIATE: AtomicUsize = AtomicUsize::new(0);
/// What the game last bound where the scene looks at every draw call: the
/// first vertex buffer, and the constant buffer in the vertex shader's slot
/// 11. Each as (the context it was bound on, the buffer); a context of 0
/// means it isn't known. Kept from the game's own bind calls, which is
/// cheaper than asking D3D11 at every draw. Forgotten at every frame's end
/// and whenever bindings change some other way, so that nothing bound
/// behind the hooks' back is believed for long.
static BOUND_VERTICES: (AtomicUsize, AtomicUsize) = (AtomicUsize::new(0), AtomicUsize::new(0));
static BOUND_WORLD: (AtomicUsize, AtomicUsize) = (AtomicUsize::new(0), AtomicUsize::new(0));

/// Says which context is the game's immediate one.
pub fn immediate_context(context: *mut c_void) {
    IMMEDIATE.store(context as usize, Ordering::Relaxed);
}
/// Draw calls since the last report at which D3D11 had to be asked.
static ASKED: AtomicU64 = AtomicU64::new(0);
/// One draw call in this many is timed, for the cost report.
const TIMED_EVERY: u64 = 16;
/// Why the draw [`draw`] was last asked about had no model for an answer:
/// no model for its vertex buffer (0); a placement buffer too large to
/// follow (1); one still waiting to be read back (2); one that places
/// nothing (3); or a draw that came only once the frame's scene was settled
/// (4: nothing drew it before the lit pass). Then the largest placement
/// buffer that was too large, in bytes.
static LAST_WHY: AtomicU8 = AtomicU8::new(0);
/// The vertex group of the last draw `draw` named a model for (`u32::MAX`
/// if none): a draw's indices are its vertex group's.
static LAST_GROUP: AtomicU32 = AtomicU32::new(u32::MAX);

/// The vertex group of the last draw `draw` named a model for.
pub fn last_group() -> Option<u32> {
    Some(LAST_GROUP.load(Ordering::Relaxed)).filter(|group| *group != u32::MAX)
}
static UNFOLLOWED_MOST: AtomicU32 = AtomicU32::new(0);
/// How many such reasons there are.
pub const WHYS: usize = 5;

/// Why the draw last asked about wasn't known. Says something only right
/// after [`draw`] has answered `None` for a draw in one of its passes.
pub fn last_why() -> usize {
    (LAST_WHY.load(Ordering::Relaxed) as usize).min(WHYS - 1)
}

/// The largest placement buffer found too large to follow since this was
/// last asked, in bytes.
pub fn unfollowed_most() -> u32 {
    UNFOLLOWED_MOST.swap(0, Ordering::Relaxed)
}
static DRAWS: AtomicU64 = AtomicU64::new(0);

/// Called when the game binds vertex buffers.
#[inline]
pub unsafe fn vertex_buffers_bound(context: *mut c_void, start: u32, count: u32, buffers: *const *mut c_void) {
    if start == 0 && count > 0 && !buffers.is_null() && context as usize == IMMEDIATE.load(Ordering::Relaxed) {
        BOUND_VERTICES.1.store(*buffers as usize, Ordering::Relaxed);
        BOUND_VERTICES.0.store(context as usize, Ordering::Relaxed);
    }
}

/// Called when the game binds constant buffers for the vertex shader.
#[inline]
pub unsafe fn vertex_constants_bound(context: *mut c_void, start: u32, count: u32, buffers: *const *mut c_void) {
    if start <= WORLD_SLOT && WORLD_SLOT - start < count && !buffers.is_null() && context as usize == IMMEDIATE.load(Ordering::Relaxed) {
        BOUND_WORLD.1.store(*buffers.add((WORLD_SLOT - start) as usize) as usize, Ordering::Relaxed);
        BOUND_WORLD.0.store(context as usize, Ordering::Relaxed);
    }
}

/// Called when the game's bindings change by some way that isn't followed.
pub fn bindings_lost() {
    BOUND_VERTICES.0.store(0, Ordering::Relaxed);
    BOUND_WORLD.0.store(0, Ordering::Relaxed);
}

/// Whether anything wants the scene (the remake view is on). While nothing
/// does, draw calls aren't looked at.
static GATHERING: AtomicBool = AtomicBool::new(false);
/// Buffers mapped now that will be remembered when unmapped.
static MAPPED_NOW: AtomicUsize = AtomicUsize::new(0);
/// Buffer writes remembered since the last report, and the nanoseconds
/// that took.
static FOLLOWED: (AtomicU64, AtomicU64) = (AtomicU64::new(0), AtomicU64::new(0));
static MAPPED: Mutex<Vec<(usize, usize, u32)>> = Mutex::new(Vec::new());

/// The game's camera, as its `SceneBuffer` holds it: row-major 4x4 matrices
/// for column vectors (translation in the fourth column).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Camera {
    pub view: [f32; 16],
    pub projection: [f32; 16],
    pub inverse_view: [f32; 16],
}

/// One draw call's share of a model: its vertex group, its first index, and
/// how many indices. It covers one of the model's batches or a run of them.
pub type Part = (u16, u32, u32);

/// A part of a placement the game lights by its light maps: its model,
/// vertex group and first index, and where the placement stands, in
/// centimetres.
pub type LightKey = (u32, u16, u32, [i32; 3]);

/// Where a part finds its light in the light maps: the rect's scale and
/// offset in the atlas and its layer; and how many indices the draw that
/// was handed it drew (the game draws a run of batches that share a
/// material as one draw, and one rect lights the run).
pub type LightPlace = ([f32; 5], u32);

/// Where a placement stands, as a [`LightKey`] has it: from its row-major
/// world matrix.
pub fn light_spot(matrix: &[f32; 16]) -> [i32; 3] {
    [matrix[3], matrix[7], matrix[11]].map(|v| (v * 100.0).round() as i32)
}

/// A model somewhere, and what the game drew of it there in one frame.
#[derive(Clone, PartialEq, Debug)]
pub struct Placed {
    pub model: u32,
    /// Row-major world matrix.
    pub matrix: [f32; 16],
    /// What the game's lit pass drew of it: what the camera sees, decals
    /// and all. Sorted, each part once.
    pub seen: Vec<Part>,
    /// What was drawn of it into the sun's shadow maps. Likewise.
    pub cast: Vec<Part>,
    /// Into which of the game's own shadow maps any of it was drawn: a bit
    /// for each of the four ([`crate::shadows::cascade_now`]), and the
    /// eighth for one that couldn't be told.
    pub cast_in: u8,
    /// Of `cast`, what went into the game's two nearest maps (or one it
    /// couldn't be told of). The rest the game casts far off only: a coarse
    /// stand-in for distant shadows, which near the camera lies over the
    /// detailed surfaces (a roof's slab a little above the roof).
    pub near: Vec<Part>,
    /// Whether it is one of an instanced draw's many places.
    pub instanced: bool,
}

/// A skinned draw: a part of a model, and the bones that bend it this frame.
#[derive(Clone, Debug)]
pub struct Posed {
    pub model: u32,
    pub part: Part,
    /// Three rows of four floats to a bone, bone to world, in the order of
    /// the draw's bone set.
    pub rows: Arc<[[f32; 4]]>,
    /// Whether the lit pass drew it, and whether the shadow pass did.
    pub seen: bool,
    pub cast: bool,
    /// The light of its surroundings the game handed its lit draw (the
    /// `SH` buffer's first sixteen floats), if that was a measure of where
    /// the thing is.
    pub ambient: Option<[f32; AMBIENT_FLOATS]>,
    /// The first sixteen floats of the material's numbers as the game
    /// handed them to its lit draw (pixel-shader slot 1): the game changes
    /// some as it runs, which the model's file can't say.
    pub surface: Option<[f32; 16]>,
    /// The colour the game multiplies the draw's surface by, if it isn't
    /// white: its mesh colour times its instance's colour.
    pub tint: Option<[f32; 3]>,
    /// The glow over a pattern the game handed its lit draw, if it has one
    /// (`IndividualBuffer`, pixel-shader slot 5, of `ps_fp_pbs20`: A2's when
    /// she rages): `g_PatternHilightParam` then `g_AnimationParam`.
    pub glow: Option<[f32; 8]>,
}

/// One draw of a plant in the wind: which placements it drew (places in
/// [`Snapshot::placed`]), which part of their model, and the three seed
/// vectors the game gave its vertex shader for it. Each part sways by its
/// own: a tree's two kinds of leaves, a tile's ivy and its weeds, have
/// their own strengths and speeds.
#[derive(Clone, Debug, PartialEq)]
pub struct Sway {
    pub placed: Arc<[u32]>,
    pub part: Part,
    pub seeds: [f32; 12],
}

/// What is known of a (vertex buffer, slot 11 buffer) pair this frame.
#[derive(Clone)]
enum Known {
    /// Nothing that can be drawn.
    Nothing,
    /// A placement, the vertex group, and the model.
    One(u32, u16, u32),
    /// An instanced draw's placements, likewise.
    Many(Arc<[u32]>, u16, u32),
    /// A skinned draw's model, vertex group and bones.
    Bones(u32, u16, Arc<[[f32; 4]]>),
}

impl Known {
    fn model(&self) -> Option<u32> {
        match self {
            Known::Nothing => None,
            Known::One(_, _, model) | Known::Many(_, _, model) | Known::Bones(model, ..) => Some(*model),
        }
    }
}

#[derive(Default)]
struct Scene {
    // The frame being drawn.
    /// (vertex buffer, slot 11 buffer) pairs already looked at.
    pairs: QuickMap<(usize, usize), Known>,
    /// For those of them that are nothing known: why ([`LAST_WHY`]).
    whys: QuickMap<(usize, usize), u8>,
    /// The parts of models whose mesh numbers have been read, and those of
    /// them the game keeps the sun's shadow off (`g_ShadowParam.x`): for
    /// as long as the scene is gathered.
    mesh_learned: std::collections::HashSet<(u32, Part)>,
    /// Parts the game kept the sun's shadow off where it had no sun to
    /// speak of: not learned from that, but asked again under the sun.
    sunless_indoors: std::collections::HashSet<(u32, Part)>,
    /// For `meshes.log`: what each part's mesh numbers were.
    mesh_values: HashMap<(u32, Part), [f32; 12]>,
    sunless: Arc<Vec<(u32, Part)>>,
    /// Where the parts the game lights by its light maps find their light
    /// in them, as last drawn ([`LightKey`]): kept from frame to frame, since
    /// ours draws parts the game doesn't draw now. The game hands the maps
    /// out to the places it streams in as it goes, so a rect drawn anew
    /// pushes out any other that overlaps it.
    light_rects: Arc<HashMap<LightKey, LightPlace>>,
    by_place: QuickMap<(u32, [u32; 16]), u32>,
    drawing: Vec<Placed>,
    /// The game's water drawn after the scene was settled, where the scene
    /// didn't know the draw: model, world matrix, part. The next frame's
    /// scene begins with these placed, so that a tile the game draws only
    /// as water (a stream in a vertex group of its own) is ours to draw.
    water_late: Vec<(u32, [f32; 16], Part)>,
    /// The draws of plants in the wind, and which have been noted: by
    /// pair, first index and index count.
    swaying: Vec<Sway>,
    sway_noted: QuickMap<(usize, usize, u32, u32), ()>,
    /// The skinned draws, and which is which: by pair, first index and
    /// index count.
    posing: Vec<Posed>,
    posed_by: QuickMap<(usize, usize, u32, u32), u32>,
    camera_now: Option<Camera>,
    /// The light the lit pass's shaders were given, and whether it has
    /// been looked for this frame.
    light_now: Option<Light>,
    light_asked: bool,
    /// The frame's first lit draw had no cube maps bound (the prologue's
    /// first is the sky): later lit draws are looked at for them until one
    /// has, once a frame.
    cubes_pending: bool,
    /// Whether the game's light maps have been looked for this frame.
    light_maps_asked: bool,
    /// The surroundings' light, which the game hands every lit draw for
    /// itself: the numbers of the draws it lights by a measure of where
    /// they are (what moves about; `g_CubeBlendRate.x`) added up and
    /// counted, the share of its cube maps' light it gives the rest (the
    /// scenery; `g_CubeBlendRate.y`) if a draw of that kind has been seen,
    /// and how many draws of scenery have been asked. All of this frame.
    ambient_sum: [f32; AMBIENT_FLOATS],
    ambient_count: u32,
    cube_rate_now: Option<f32>,
    ambient_asked: u32,
    /// What the last frame's came to, and the cube maps' share last seen.
    ambient_made: Option<[f32; AMBIENT_FLOATS]>,
    cube_rate: Option<f32>,
    /// And its spot lights, likewise.
    spots_now: Option<Arc<Vec<[f32; 16]>>>,
    spots: Option<Arc<Vec<[f32; 16]>>>,
    /// And the lamps it was given, if they could be read.
    lamps_now: Option<Arc<Vec<[f32; 8]>>>,
    /// And its fog cubes.
    fog_cubes_now: Option<[FogCube; 2]>,
    /// The boxes of its reflection cubes, as its pass that picks them was
    /// given them this frame, and the cubes' maps as last read.
    cubes_now: Option<(u32, Arc<Vec<CubeBox>>)>,
    cube_maps_now: Option<Arc<CubeMaps>>,
    read_backs: u32,
    /// Set once the frame's scene is settled: `drawing` has become `placed`
    /// (which `pairs` now points into), and nothing more is gathered.
    settled: bool,
    // The last settled frame.
    camera: Option<Camera>,
    light: Option<Light>,
    ambient: Option<[f32; AMBIENT_FLOATS]>,
    lamps: Option<Arc<Vec<[f32; 8]>>>,
    fog_cubes: Option<[FogCube; 2]>,
    cubes: Option<Arc<Vec<CubeBox>>>,
    /// How many frames running the game's list of them wasn't seen.
    cubes_missed: u32,
    cube_maps: Option<Arc<CubeMaps>>,
    placed: Arc<Vec<Placed>>,
    /// Goes up whenever `placed` changes.
    generation: u64,
    /// This frame's draws of plants in the wind.
    sways: Arc<Vec<Sway>>,
    posed: Arc<Vec<Posed>>,
    /// Unit vector toward the sun.
    sun: Option<[f32; 3]>,
    // What gathering costs, since the last report.
    frames: u32,
    looked: u64,
    spent: Duration,
    read_back_total: u64,
    /// Looks at a draw, since the last report, that found its placement
    /// still to be read back and no reading left to the frame.
    waited: u64,
    /// `looked` and `spent` when the last frame ended: for the diagnostics
    /// run's account of each frame.
    noted: (u64, Duration),
    /// Per model, how often from one frame to the next a placement of it
    /// came or went, changed what the camera saw of it, or what it cast.
    churn: HashMap<u32, [u32; 3]>,
}

static SCENE: Mutex<Option<Scene>> = Mutex::new(None);

fn scene() -> std::sync::MutexGuard<'static, Option<Scene>> {
    SCENE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Says whether anything wants the scene gathered.
pub fn set_wanted(wanted: bool) {
    let was = GATHERING.load(Ordering::Relaxed);
    if wanted && !was {
        EPOCH.fetch_add(1, Ordering::Relaxed);
        bindings_lost();
    }
    GATHERING.store(wanted, Ordering::Relaxed);
    if was && !wanted {
        *scene() = None;
    }
}

/// True while indexed draw calls should be passed to [`draw`].
#[inline]
pub fn gathering() -> bool {
    GATHERING.load(Ordering::Relaxed)
}

/// Notes on `buffer` that it holds the `bytes` bytes at `data` as of
/// `epoch`.
unsafe fn remember(buffer: *mut c_void, data: *const c_void, bytes: u32, epoch: u32) {
    // Room for the largest; only what is used is written, or handed over.
    let mut noted = std::mem::MaybeUninit::<[u32; 1 + FOLLOWED_BYTES as usize / 4]>::uninit();
    let at = noted.as_mut_ptr() as *mut u32;
    let bytes = bytes.min(FOLLOWED_BYTES);
    at.write(epoch);
    std::ptr::copy_nonoverlapping(data as *const u8, at.add(1) as *mut u8, bytes as usize);
    if let Some(child) = ID3D11DeviceChild::from_raw_borrowed(&buffer) {
        let _ = child.SetPrivateData(&CONTENTS, 4 + bytes, Some(at as *const c_void));
    }
}

/// How many bytes of `resource` the scene follows: 0 if it isn't one of
/// the buffers the scene is read from.
unsafe fn followed_bytes(resource: *mut c_void) -> u32 {
    let Some(child) = ID3D11DeviceChild::from_raw_borrowed(&resource) else { return 0 };
    let mut size = 0u32;
    match child.GetPrivateData(&CONTENTS, &mut size, None) {
        Ok(()) => size.saturating_sub(4),
        Err(_) => 0,
    }
}

/// The contents of `buffer`, if they are exactly `N` floats and have been
/// followed since the scene was last first wanted.
unsafe fn remembered<const N: usize>(buffer: &ID3D11Buffer) -> Option<[f32; N]> {
    #[repr(C)]
    struct Noted<const N: usize> {
        epoch: u32,
        floats: [f32; N],
    }
    let mut noted = Noted { epoch: NEVER, floats: [0f32; N] };
    let mut size = std::mem::size_of::<Noted<N>>() as u32;
    buffer.GetPrivateData(&CONTENTS, &mut size, Some(&mut noted as *mut Noted<N> as *mut c_void)).ok()?;
    (size as usize == std::mem::size_of::<Noted<N>>() && noted.epoch == EPOCH.load(Ordering::Relaxed)).then_some(noted.floats)
}

/// The contents of `buffer` as floats, however many, if they have been
/// followed since the scene was last first wanted.
unsafe fn remembered_floats(buffer: &ID3D11Buffer) -> Option<Vec<f32>> {
    let mut size = 0u32;
    buffer.GetPrivateData(&CONTENTS, &mut size, None).ok()?;
    if size < 8 || size % 4 != 0 {
        return None;
    }
    let mut noted = vec![0u32; size as usize / 4];
    buffer.GetPrivateData(&CONTENTS, &mut size, Some(noted.as_mut_ptr() as *mut c_void)).ok()?;
    (noted[0] == EPOCH.load(Ordering::Relaxed)).then(|| noted[1..].iter().map(|bits| f32::from_bits(*bits)).collect())
}

/// True for the size of a constant buffer the scene is read from: the
/// camera's, the light shafts' amounts of air, or some number of world or
/// bone matrices (or of sway seeds, which are the size of one bone).
fn is_followed(bytes: u32) -> bool {
    bytes == CAMERA_BYTES || bytes == SHAFT_AIR_BYTES || (bytes <= FOLLOWED_BYTES && bytes != 0 && (bytes % WORLD_BYTES == 0 || bytes % BONE_BYTES == 0))
}

/// True for a buffer that may hold a placement, placements or bones,
/// whatever its size: a constant buffer with room for a bone at least, and
/// no larger than is followed.
fn may_place(desc: &D3D11_BUFFER_DESC) -> bool {
    desc.BindFlags & D3D11_BIND_CONSTANT_BUFFER.0 as u32 != 0 && (BONE_BYTES..=FOLLOWED_BYTES).contains(&desc.ByteWidth)
}

/// The bones in a buffer of them: whole ones only (the buffer may be longer
/// than its bones, and what is past them is whatever was there), and none
/// from the first that isn't all numbers on.
fn whole_bones(floats: &[f32]) -> &[f32] {
    let bones = floats.chunks_exact(12).take_while(|bone| bone.iter().all(|v| v.is_finite())).count();
    &floats[..bones * 12]
}

/// Called when the game has created any buffer: constant buffers of the
/// sizes the scene is read from are marked, with their contents if they
/// came with any.
pub unsafe fn constants_created(desc: &D3D11_BUFFER_DESC, initial: *const D3D11_SUBRESOURCE_DATA, buffer: *mut c_void) {
    // The game's point lights: a structured buffer of forty-eight bytes a
    // light, made anew with its contents whenever they change (it is
    // immutable). What it is made with is what it holds.
    if desc.MiscFlags & STRUCTURED != 0 && (desc.StructureByteStride == LAMP_BYTES || desc.StructureByteStride == SPOT_BYTES) && gathering() {
        if let Some(data) = initial.as_ref().map(|d| d.pSysMem).filter(|p| !p.is_null()) {
            remember(buffer, data, desc.ByteWidth.min(FOLLOWED_BYTES), EPOCH.load(Ordering::Relaxed));
        }
        return;
    }
    // Its list of where its reflection cubes are: likewise made anew with
    // its contents (the places are as the camera sees them).
    if desc.MiscFlags & STRUCTURED != 0 && desc.StructureByteStride == CUBE_VOLUME_BYTES && gathering() {
        if let Some(data) = initial.as_ref().map(|d| d.pSysMem).filter(|p| !p.is_null()) {
            let bytes = std::slice::from_raw_parts(data as *const u8, desc.ByteWidth.min(CUBE_VOLUME_BYTES * 128) as usize);
            let floats = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            // The game makes more than one of these before it uses one.
            let mut kept = CUBE_VOLUMES.lock().unwrap_or_else(|e| e.into_inner());
            kept.retain(|(address, _)| *address != buffer as usize);
            if kept.len() >= 8 {
                kept.remove(0);
            }
            kept.push((buffer as usize, floats));
        }
        return;
    }
    // A mesh colour (sixteen bytes) or a glow (thirty-two) made with its
    // numbers in it: taken now, for they may never be written again, and a
    // read from the card comes a frame or more late (hair went undyed,
    // 2026-10-26). Those made empty aren't followed: the game writes
    // hundreds of that size a frame.
    if desc.BindFlags & D3D11_BIND_CONSTANT_BUFFER.0 as u32 != 0 && matches!(desc.ByteWidth, 16 | 32) {
        if let Some(data) = initial.as_ref().map(|d| d.pSysMem).filter(|p| !p.is_null() && gathering()) {
            remember(buffer, data, desc.ByteWidth, EPOCH.load(Ordering::Relaxed));
        }
        return;
    }
    if desc.BindFlags & D3D11_BIND_CONSTANT_BUFFER.0 as u32 == 0 || !is_followed(desc.ByteWidth) {
        return;
    }
    let zeros = [0u8; FOLLOWED_BYTES as usize];
    match initial.as_ref().map(|d| d.pSysMem).filter(|p| !p.is_null() && gathering()) {
        Some(data) => remember(buffer, data, desc.ByteWidth, EPOCH.load(Ordering::Relaxed)),
        None => remember(buffer, zeros.as_ptr() as *const c_void, desc.ByteWidth, NEVER),
    }
}

/// Called when the game has mapped a resource at `memory`.
#[inline]
pub unsafe fn mapped(resource: *mut c_void, memory: *const c_void) {
    if !gathering() {
        return;
    }
    let bytes = followed_bytes(resource);
    if bytes != 0 {
        MAPPED.lock().unwrap_or_else(|e| e.into_inner()).push((resource as usize, memory as usize, bytes));
        MAPPED_NOW.fetch_add(1, Ordering::Relaxed);
    }
}

/// Called when the game is about to unmap a resource: what it wrote is
/// remembered.
#[inline]
pub unsafe fn unmapping(resource: *mut c_void) {
    if MAPPED_NOW.load(Ordering::Relaxed) == 0 {
        return;
    }
    let found = {
        let mut mapped = MAPPED.lock().unwrap_or_else(|e| e.into_inner());
        mapped.iter().position(|m| m.0 == resource as usize).map(|at| mapped.swap_remove(at))
    };
    if let Some((_, memory, bytes)) = found {
        let started = Instant::now();
        MAPPED_NOW.fetch_sub(1, Ordering::Relaxed);
        remember(resource, memory as *const c_void, bytes, EPOCH.load(Ordering::Relaxed));
        FOLLOWED.0.fetch_add(1, Ordering::Relaxed);
        FOLLOWED.1.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
}

/// Called when the game writes a whole resource with `UpdateSubresource`.
#[inline]
pub unsafe fn updated(resource: *mut c_void, data: *const c_void) {
    if !gathering() || data.is_null() {
        return;
    }
    let bytes = followed_bytes(resource);
    if bytes != 0 {
        remember(resource, data, bytes, EPOCH.load(Ordering::Relaxed));
    }
}

/// How many frames the sun of the game's shadow constants and the sun it
/// lights the scene by disagreed (and the latter was taken), and agreed.
pub static SUNS: (AtomicU64, AtomicU64) = (AtomicU64::new(0), AtomicU64::new(0));

/// Since the last report, how the colour the game multiplies a posed
/// draw by (its mesh colour: how hair is dyed) was found: known already,
/// read back now, still on its way back, or not to be had.
pub static TINTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The way to the sun for our renderer: the way the game lights the scene
/// by (`g_lightVec`), where it has one. The game's shadow constants say it
/// too, but in Pascal's village (2026-10-19) every other frame they held
/// another light's, and our shadows flipped between two layouts each frame:
/// they are taken only where there is nothing else, or where they agree.
fn sun_of(shadow: Option<[f32; 3]>, light: Option<Light>) -> Option<[f32; 3]> {
    let lit = light.and_then(|light| light.to_sun());
    match (shadow, lit) {
        (Some(a), Some(b)) => {
            let agree = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] > 0.9998;
            (if agree { &SUNS.1 } else { &SUNS.0 }).fetch_add(1, Ordering::Relaxed);
            Some(if agree { a } else { b })
        }
        (a, b) => b.or(a),
    }
}

/// Called when the game has written its sun shadow constants. `to_sun` is
/// the third row of the light's view matrix: the way to the sun.
pub fn sun_seen(to_sun: [f32; 3]) {
    if !gathering() {
        return;
    }
    let length = to_sun.iter().map(|v| v * v).sum::<f32>().sqrt();
    if (length - 1.0).abs() < 0.01 {
        scene().get_or_insert_with(Scene::default).sun = Some(to_sun);
    }
}

/// True for the matrix of a perspective camera looking down -z.
fn is_perspective(projection: &[f32]) -> bool {
    projection[12..16] == [0.0, 0.0, -1.0, 0.0] && projection[0] > 0.0 && projection[5] > 0.0
}

/// The strength of the game's sun (`g_lightColor`, any channel) below which
/// it has none to speak of: indoors it is a few ten-millionths, and the
/// clear day ours was matched to is 8.
const SUN_TO_SPEAK_OF: f32 = 0.008;

/// True for a matrix that places something: affine, and all of it numbers.
fn is_placement(matrix: &[f32; 16]) -> bool {
    matrix[12..] == [0.0, 0.0, 0.0, 1.0] && matrix.iter().all(|v| v.is_finite())
}

impl Scene {
    /// Notes that the part `key` finds its light at `rect` in the light maps
    /// (scale, offset, layer), drawing `count` indices: any other part whose
    /// rect overlaps it has been moved off, its place handed to this one.
    fn note_light(&mut self, key: LightKey, rect: [f32; 5], count: u32) {
        if self.light_rects.get(&key) == Some(&(rect, count)) {
            return;
        }
        let rects = Arc::make_mut(&mut self.light_rects);
        // (A hair inside each edge: rects that only touch don't overlap.)
        let span = |r: &[f32; 5]| ([r[2].min(r[2] + r[0]), r[3].min(r[3] + r[1])], [r[2].max(r[2] + r[0]), r[3].max(r[3] + r[1])]);
        let (low, high) = span(&rect);
        let overlap = |r: &[f32; 5]| {
            let (l, h) = span(r);
            r[4] == rect[4] && l[0] < high[0] - 1e-5 && low[0] < h[0] - 1e-5 && l[1] < high[1] - 1e-5 && low[1] < h[1] - 1e-5
        };
        // (The same rect of the same model is the same light-map system,
        // not a place taken over: a mesh's batches all share one, drawn as
        // several draws, and so may an instanced part's places. Until
        // 2026-12-20 only the same part was kept, so each batch's draw
        // threw out its siblings' rects and every batch but the last fell
        // back to the cube maps' light: slabs sky-blue with their cracks
        // and sides lit up, walls yellow.)
        rects.retain(|other, (r, _)| *other == key || other.0 == key.0 && *r == rect || !overlap(r));
        rects.insert(key, (rect, count));
    }

    /// Notes what one lit draw was handed for the light of its surroundings.
    /// The game lights a thing that moves about by a measure of where it is
    /// and the scenery by its cube maps of the place, and says which in the
    /// numbers themselves. (Taken from the frame's first lit draw for the
    /// whole scene, as it was until 2026-10-13, the scene was lit as a
    /// character one frame and as a wall the next: the first draw isn't the
    /// same thing every frame.)
    /// `draw`: which draw it was (its pair, first index and index count),
    /// which keeps a measure for itself if bones bend it.
    fn note_ambient(&mut self, ambient: [f32; AMBIENT_FLOATS], draw: (usize, usize, u32, u32)) {
        let (measured, cubes) = (ambient[12], ambient[13]);
        if measured > 0.01 && ambient[0] + ambient[4] + ambient[8] > 1e-6 {
            for (sum, value) in self.ambient_sum.iter_mut().zip(ambient) {
                *sum += value;
            }
            self.ambient_count += 1;
            if let Some(posed) = self.posed_by.get(&draw).and_then(|at| self.posing.get_mut(*at as usize)) {
                posed.ambient = Some(ambient);
            }
        }
        if cubes > 0.01 && self.cube_rate_now.is_none() {
            self.cube_rate_now = Some(cubes);
        }
    }

    /// Makes of the frame's notes the light of the surroundings for the
    /// frame's scene, and begins the notes anew: the numbers of what
    /// moves about, averaged (nothing where nothing of the kind was drawn),
    /// with the cube maps' share for the scenery where `g_CubeBlendRate.y`
    /// is, as last seen.
    fn make_ambient(&mut self) {
        let (sum, count, rate) = (std::mem::take(&mut self.ambient_sum), std::mem::take(&mut self.ambient_count), self.cube_rate_now.take());
        self.ambient_asked = 0;
        if rate.is_some() {
            self.cube_rate = rate;
        }
        self.ambient_made = (count > 0 || rate.is_some()).then(|| {
            let mut made = if count > 0 { sum.map(|value| value / count as f32) } else { [0.0; AMBIENT_FLOATS] };
            made[13] = self.cube_rate.unwrap_or(1.0);
            made
        });
    }

    /// Notes that `count` indices from `start` were drawn in `pass` of what
    /// `known` is, the (vertex buffer, slot 11 buffer) pair `pair`: as cast,
    /// in the shadow pass, or as seen, in the lit one. The depth pre-pass
    /// says nothing the lit pass doesn't say again.
    fn drew(&mut self, known: &Known, pair: (usize, usize), start: u32, count: u32, pass: Pass) {
        let shadow = match pass {
            Pass::Shadow => true,
            Pass::Colour => false,
            Pass::Depth | Pass::Other => return,
        };
        let cascade = if shadow { 1u8 << crate::shadows::cascade_now() } else { 0 };
        let mut placed = |slot: u32, group: u16| {
            let placed = &mut self.drawing[slot as usize];
            placed.cast_in |= cascade;
            if shadow { &mut placed.cast } else { &mut placed.seen }.push((group, start, count));
            if cascade & 0b1000_0011 != 0 {
                placed.near.push((group, start, count));
            }
        };
        match known {
            Known::Nothing => {}
            Known::One(slot, group, _) => placed(*slot, *group),
            Known::Many(slots, group, _) => slots.iter().for_each(|slot| placed(*slot, *group)),
            Known::Bones(model, group, rows) => {
                let at = *self.posed_by.entry((pair.0, pair.1, start, count)).or_insert_with(|| {
                    self.posing.push(Posed { model: *model, part: (*group, start, count), rows: rows.clone(), seen: false, cast: false, ambient: None, surface: None, tint: None, glow: None });
                    self.posing.len() as u32 - 1
                });
                let posed = &mut self.posing[at as usize];
                if shadow {
                    posed.cast = true;
                } else {
                    posed.seen = true;
                }
            }
        }
    }

    /// Notes the seeds of a draw of a plant in the wind: `count` indices
    /// from `start` of what `known` is.
    fn swayed(&mut self, known: &Known, pair: (usize, usize), start: u32, count: u32, seeds: Option<[f32; 12]>) {
        let Some(seeds) = seeds else { return };
        let (placed, group): (Arc<[u32]>, u16) = match known {
            Known::One(slot, group, _) => ([*slot].into(), *group),
            Known::Many(slots, group, _) => (slots.clone(), *group),
            Known::Nothing | Known::Bones(..) => return,
        };
        // Each shadow cascade draws it again, and the lit pass once more.
        if self.sway_noted.insert((pair.0, pair.1, start, count), ()).is_none() {
            self.swaying.push(Sway { placed, part: (group, start, count), seeds });
        }
    }

    /// Makes what has been gathered this frame the scene.
    fn settle(&mut self) {
        let mut placed: Vec<(u32, Placed)> = std::mem::take(&mut self.drawing).into_iter().enumerate().map(|(was, placed)| (was as u32, placed)).collect();
        for (_, placed) in &mut placed {
            // Each shadow cascade draws its casters again.
            for parts in [&mut placed.seen, &mut placed.cast, &mut placed.near] {
                parts.sort_unstable();
                parts.dedup();
            }
        }
        placed.sort_by_key(|(_, p)| (p.model, p.matrix.map(f32::to_bits)));
        // `pairs` knows the placements by where they were before sorting.
        let mut now_at = vec![0u32; placed.len()];
        for (now, (was, _)) in placed.iter().enumerate() {
            now_at[*was as usize] = now as u32;
        }
        for known in self.pairs.values_mut() {
            match known {
                Known::One(slot, ..) => *slot = now_at[*slot as usize],
                Known::Many(slots, ..) => *slots = slots.iter().map(|slot| now_at[*slot as usize]).collect(),
                Known::Nothing | Known::Bones(..) => {}
            }
        }
        for sway in &mut self.swaying {
            sway.placed = sway.placed.iter().map(|slot| now_at[*slot as usize]).collect();
        }
        self.sways = Arc::new(std::mem::take(&mut self.swaying));
        self.sway_noted.clear();
        self.posed = Arc::new(std::mem::take(&mut self.posing));
        let placed: Vec<Placed> = placed.into_iter().map(|(_, placed)| placed).collect();
        if *self.placed != placed {
            if census().is_some() {
                churn(&self.placed, &placed, &mut self.churn);
            }
            self.placed = Arc::new(placed);
            self.generation += 1;
        }
        self.camera = self.camera_now.take();
        self.light = self.light_now.take();
        self.make_ambient();
        self.ambient = self.ambient_made;
        self.lamps = self.lamps_now.take();
        self.spots = self.spots_now.take();
        self.fog_cubes = self.fog_cubes_now.take();
        // A frame without the list (the game skipped its pass, or made the
        // list where it wasn't seen) keeps the last for half a second.
        match self.cubes_now.take() {
            Some((_, cubes)) => (self.cubes, self.cubes_missed) = (Some(cubes), 0),
            None => {
                self.cubes_missed += 1;
                if self.cubes_missed > 30 {
                    self.cubes = None;
                }
            }
        }
        self.cube_maps = self.cube_maps_now.take();
        self.by_place.clear();
        self.settled = true;
    }
}

/// Looks at one indexed draw call of the game's: `count` indices from
/// `start`, of `instances` instances (0 if it isn't an instanced call), in
/// the depth pre-pass, the shadow pass or a pass that draws the lit scene.
///
/// If it draws a recognised model somewhere (where its world matrix puts
/// it, or each of its instances', or bent as its bones bend it), the answer
/// is the model, and that much of it is noted: as casting, in the shadow
/// pass, or as seen, in the lit one. The first such draw of a frame gives
/// the camera. `None` for everything else.
///
/// Once the frame's scene has been taken ([`settle_now`]) nothing more is
/// noted, but a draw is still answered.
pub unsafe fn draw(raw: *mut c_void, start: u32, count: u32, instances: u32) -> Option<u32> {
    let pass = crate::shadows::pass();
    if pass == Pass::Other && !crate::remake::water_shader(crate::shaders::watched()) {
        return None;
    }
    // Timing every draw would cost as much as looking at it.
    let timed = DRAWS.fetch_add(1, Ordering::Relaxed) % TIMED_EVERY == 0;
    let started = timed.then(Instant::now);
    let spent = || started.map_or(Duration::ZERO, |started| started.elapsed() * TIMED_EVERY as u32);
    let context = ID3D11DeviceContext::from_raw_borrowed(&raw)?;
    // What is bound, from the game's own bind calls where they were seen,
    // and from D3D11 where they weren't.
    let mut asked: ([Option<ID3D11Buffer>; 1], [Option<ID3D11Buffer>; 1]) = Default::default();
    let vertices_at = if BOUND_VERTICES.0.load(Ordering::Relaxed) == raw as usize {
        BOUND_VERTICES.1.load(Ordering::Relaxed)
    } else {
        ASKED.fetch_add(1, Ordering::Relaxed);
        context.IAGetVertexBuffers(0, 1, Some(asked.0.as_mut_ptr()), None, None);
        asked.0[0].as_ref().map_or(0, |buffer| buffer.as_raw() as usize)
    };
    let world_at = if BOUND_WORLD.0.load(Ordering::Relaxed) == raw as usize {
        BOUND_WORLD.1.load(Ordering::Relaxed)
    } else {
        context.VSGetConstantBuffers(WORLD_SLOT, Some(&mut asked.1));
        asked.1[0].as_ref().map_or(0, |buffer| buffer.as_raw() as usize)
    };
    if vertices_at == 0 || world_at == 0 {
        return None;
    }
    let pair = (vertices_at, world_at);
    let shadow = pass == Pass::Shadow;
    let kind = VERTEX_SHADER.load(Ordering::Relaxed);
    // A plant's sway seeds, from the buffer the game keeps them in: every
    // draw of a plant has its own. (The depth pre-pass says nothing the lit
    // pass doesn't say again.)
    let sway = (kind & SWAYS != 0 && kind & SKINNED == 0 && pass != Pass::Depth)
        .then(|| {
            let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
            context.VSGetConstantBuffers(SWAY_SLOT, Some(&mut buffer));
            remembered::<12>(buffer[0].as_ref()?)
        })
        .flatten();

    // A model is drawn many times a frame (each of its parts, in each
    // pass): only the first time does anything have to be found out.
    let (may_read_back, wants_camera) = {
        let mut guard = scene();
        let scene = guard.get_or_insert_with(Scene::default);
        scene.looked += 1;
        let known = scene.pairs.get(&pair).cloned();
        LAST_GROUP.store(
            match &known {
                Some(Known::One(_, group, _) | Known::Many(_, group, _) | Known::Bones(_, group, _)) => *group as u32,
                _ => u32::MAX,
            },
            Ordering::Relaxed,
        );
        match &known {
            None if scene.settled => LAST_WHY.store(4, Ordering::Relaxed),
            Some(Known::Nothing) => LAST_WHY.store(scene.whys.get(&pair).copied().unwrap_or(3), Ordering::Relaxed),
            _ => {}
        }
        // (Once settled, nothing more is gathered; but the game's water,
        // drawn later, is looked at for where it is: `water_late`.)
        if scene.settled && (known.is_some() || !crate::remake::water_shader(crate::shaders::watched())) {
            scene.spent += spent();
            return known.as_ref().and_then(Known::model);
        }
        if let Some(known) = known {
            scene.drew(&known, pair, start, count, pass);
            scene.swayed(&known, pair, start, count, sway);
            // Where a draw the game lights by its light maps finds its light
            // in them, and (once a frame) the maps themselves.
            if pass == Pass::Colour && crate::shaders::light_mapped(crate::shaders::watched()) {
                if let Known::One(_, group, model) | Known::Many(_, group, model) = &known {
                    let (rect, read_back) = light_rect(context, scene.read_backs < READ_BACKS_PER_FRAME);
                    scene.read_backs += read_back as u32;
                    scene.read_back_total += read_back as u64;
                    if let Some(rect) = rect {
                        let slots: &[u32] = match &known {
                            Known::One(slot, ..) => std::slice::from_ref(slot),
                            Known::Many(slots, ..) => slots,
                            _ => &[],
                        };
                        for slot in slots {
                            if let Some(placed) = scene.drawing.get(*slot as usize) {
                                let key = (*model, *group, start, light_spot(&placed.matrix));
                                scene.note_light(key, rect, count);
                            }
                        }
                    }
                    if !std::mem::replace(&mut scene.light_maps_asked, true) {
                        note_light_maps(context);
                    }
                }
            }
            // The light of its surroundings is each lit draw's own: every
            // draw of a thing bent by bones is asked, and draws of scenery
            // until one lit by the cube maps has been found.
            if pass == Pass::Colour && scene.light_asked && known.model().is_some() {
                let skinned = kind & SKINNED != 0;
                if skinned || (scene.cube_rate_now.is_none() && scene.ambient_asked < AMBIENT_ASKED) {
                    scene.ambient_asked += !skinned as u32;
                    if let Some(ambient) = surroundings(context) {
                        scene.note_ambient(ambient, (pair.0, pair.1, start, count));
                    }
                }
                // And what bones bend keeps its material's numbers as the
                // game hands them over now.
                // And whether the sun's shadow falls on it: once for each
                // part of each model.
                // Not where the game has no sun to speak of (indoors, a tunnel):
                // there it keeps the sun's shadow off everything it draws,
                // the tiles outside the door too, and taken from that, the
                // floors and buildings outside lay in the sun for the rest of
                // the session, whatever cast on them (2026-10-30). Such a part
                // is asked again once the sun is out.
                let sunlit = scene.light_now.is_some_and(|light| light.sun().iter().fold(0.0f32, |a, b| a.max(*b)) > SUN_TO_SPEAK_OF);
                if let Known::One(_, group, model) | Known::Many(_, group, model) = &known {
                    let part = (*group, start, count);
                    let unsure = scene.sunless_indoors.contains(&(*model, part));
                    if !scene.mesh_learned.contains(&(*model, part)) && (sunlit || !unsure) {
                        let (params, read_back) = mesh_params(context, scene.read_backs < READ_BACKS_PER_FRAME);
                        scene.read_backs += read_back as u32;
                        scene.read_back_total += read_back as u64;
                        if let Some(params) = params {
                            scene.mesh_values.insert((*model, part), params);
                            if params[8] > 0.0 && !sunlit {
                                scene.sunless_indoors.insert((*model, part));
                            } else {
                                scene.mesh_learned.insert((*model, part));
                                scene.sunless_indoors.remove(&(*model, part));
                                if params[8] > 0.0 {
                                    Arc::make_mut(&mut scene.sunless).push((*model, part));
                                }
                            }
                        }
                    }
                }
                if skinned {
                    let surface = surface(context);
                    let (tint, read_back) = tint(context, scene.read_backs < READ_BACKS_PER_FRAME);
                    scene.read_backs += read_back as u32;
                    scene.read_back_total += read_back as u64;
                    let (glow, read_back) = glow(context, scene.read_backs < READ_BACKS_PER_FRAME);
                    scene.read_backs += read_back as u32;
                    scene.read_back_total += read_back as u64;
                    if let Some(posed) = scene.posed_by.get(&(pair.0, pair.1, start, count)).and_then(|at| scene.posing.get_mut(*at as usize)) {
                        (posed.surface, posed.tint, posed.glow) = (surface, tint, glow);
                    }
                }
            }
            // The first lit draw of the frame also says how the scene is lit.
            if pass == Pass::Colour && !std::mem::replace(&mut scene.light_asked, true) {
                drop(guard);
                let (light, ambient) = (lighting(context), surroundings(context));
                if SAY_LIGHTING.swap(false, Ordering::Relaxed) {
                    say_lighting_now(context);
                }
                let (lamps, spots, cubes) = (lamps(context), spots(context), fog_cubes(context));
                let wanted = self::scene().as_ref().and_then(|scene| scene.cubes_now.as_ref().map(|(_, cubes)| cubes.clone()).or_else(|| scene.cubes.clone()));
                let wanted_now = wanted.as_deref().map_or(&[][..], |cubes| cubes.as_slice());
                let slot = cube_slot(context);
                let bound = slot != CubeSlot::Nothing;
                let maps = match slot {
                    CubeSlot::Atlas => cube_maps(context, wanted_now),
                    CubeSlot::Fixed => fixed_cube_maps(context, wanted_now),
                    CubeSlot::Nothing => CUBE_READER.lock().unwrap_or_else(|e| e.into_inner()).held.clone(),
                };
                let mut guard = self::scene();
                let scene = guard.get_or_insert_with(Scene::default);
                scene.cubes_pending = !bound;
                (scene.light_now, scene.lamps_now, scene.spots_now, scene.fog_cubes_now) = (light, lamps, spots, cubes);
                if let Some(ambient) = ambient {
                    scene.note_ambient(ambient, (pair.0, pair.1, start, count));
                }
                scene.ambient_asked += (kind & SKINNED == 0) as u32;
                scene.cube_maps_now = maps;
                return known.model();
            }
            // The cube maps, where the first lit draw had none bound.
            let slot = if pass == Pass::Colour && scene.cubes_pending { cube_slot(context) } else { CubeSlot::Nothing };
            if slot != CubeSlot::Nothing {
                scene.cubes_pending = false;
                let wanted = scene.cubes_now.as_ref().map(|(_, cubes)| cubes.clone()).or_else(|| scene.cubes.clone());
                drop(guard);
                let wanted = wanted.as_deref().map_or(&[][..], |cubes| cubes.as_slice());
                let maps = if slot == CubeSlot::Atlas { cube_maps(context, wanted) } else { fixed_cube_maps(context, wanted) };
                let mut guard = self::scene();
                let scene = guard.get_or_insert_with(Scene::default);
                scene.cube_maps_now = maps;
                return known.model();
            }
            scene.spent += spent();
            return known.model();
        }
        (scene.read_backs < READ_BACKS_PER_FRAME, scene.camera_now.is_none() && !shadow)
    };

    // What the pair is, found out without the scene locked.
    enum Found {
        Nothing,
        One(u32, u16, [f32; 16]),
        Many(u32, u16, Vec<[f32; 16]>),
        Bones(u32, u16, Arc<[[f32; 4]]>),
    }
    // The buffers are bound, so they are alive; a pointer to each is as good
    // as a reference for as long as this call lasts.
    let (vertices_raw, world_raw) = (vertices_at as *mut c_void, world_at as *mut c_void);
    let (Some(vertices), Some(world)) = (ID3D11Buffer::from_raw_borrowed(&vertices_raw), ID3D11Buffer::from_raw_borrowed(&world_raw)) else { return None };
    // Set if the world matrix had to be read back from the GPU, or couldn't
    // be because enough were this frame already.
    let (mut read_back, mut put_off) = (false, false);
    // What the game last wrote to a buffer: as noted when it was written,
    // or, for one written while nothing listened (anything that holds
    // still is written once and never again), read back from the GPU. A
    // few a frame at most: the rest wait for a later draw, or frame.
    let mut contents = |buffer: &ID3D11Buffer| -> Option<Vec<f32>> {
        if let Some(floats) = remembered_floats(buffer) {
            return Some(floats);
        }
        // Not followed yet, then: one made before the scene was wanted, or
        // one of a size nothing marked when it was made. (The game gives a
        // thing whatever buffer it has free that is large enough: one bone
        // in 64 bytes, two in 112, nineteen bushes in 1328. Read once, it
        // is followed from then on.)
        let mut desc = D3D11_BUFFER_DESC::default();
        buffer.GetDesc(&mut desc);
        if !may_place(&desc) {
            return None;
        }
        if !may_read_back || read_back {
            put_off = true;
            return None;
        }
        // Asked for now, here a frame or two later: the game draws it
        // itself meanwhile.
        let Some(bytes) = crate::readback::read_buffer_soon(&context.GetDevice().ok()?, context, buffer) else {
            put_off = true;
            return None;
        };
        remember(buffer.as_raw(), bytes.as_ptr() as *const c_void, bytes.len() as u32, EPOCH.load(Ordering::Relaxed));
        read_back = true;
        Some(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
    };
    let found = (|| {
        let tag = tag_of(vertices).filter(|tag| tag.stream == 0)?;
        let floats = contents(world)?;
        if kind & SKINNED != 0 {
            let rows: Arc<[[f32; 4]]> = whole_bones(&floats).chunks_exact(4).map(|row| [row[0], row[1], row[2], row[3]]).collect();
            return (!rows.is_empty()).then_some(Found::Bones(tag.model, tag.group, rows));
        }
        if kind & INSTANCED != 0 {
            let matrices: Vec<[f32; 16]> =
                floats.chunks_exact(16).take(instances.max(1) as usize).map(|m| <[f32; 16]>::try_from(m).unwrap()).filter(is_placement).collect();
            return Some(Found::Many(tag.model, tag.group, matrices));
        }
        // One placement: the buffer's first matrix. (The game draws a lone
        // plant from a buffer made for many.)
        let matrix: [f32; 16] = floats.get(..16)?.try_into().ok()?;
        is_placement(&matrix).then_some(Found::One(tag.model, tag.group, matrix))
    })()
    .unwrap_or(Found::Nothing);
    let placed = matches!(found, Found::One(..) | Found::Many(..) | Found::Bones(..));
    // For the log: why not, if not.
    let why: u8 = match tag_of(vertices) {
        _ if placed => 0,
        Some(tag) if tag.stream == 0 => {
            let mut desc = D3D11_BUFFER_DESC::default();
            world.GetDesc(&mut desc);
            if put_off {
                2
            } else if !may_place(&desc) {
                UNFOLLOWED_MOST.fetch_max(desc.ByteWidth, Ordering::Relaxed);
                1
            } else {
                3
            }
        }
        _ => 0,
    };
    LAST_WHY.store(why, Ordering::Relaxed);
    let camera = (placed && wants_camera)
        .then(|| {
            let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
            context.VSGetConstantBuffers(CAMERA_SLOT, Some(&mut buffer));
            let c = remembered::<64>(buffer[0].as_ref()?)?;
            let part = |at: usize| -> [f32; 16] { c[at..at + 16].try_into().unwrap() };
            (is_perspective(&c[16..32]) && c.iter().all(|v| v.is_finite())).then(|| Camera { view: part(0), projection: part(16), inverse_view: part(48) })
        })
        .flatten();

    let mut guard = scene();
    let scene = guard.get_or_insert_with(Scene::default);
    scene.read_backs += read_back as u32;
    scene.read_back_total += read_back as u64;
    scene.waited += put_off as u64;
    let mut answer = None;
    if !put_off && scene.settled && crate::remake::water_shader(crate::shaders::watched()) {
        // The game's water, after the scene was settled: placed from the
        // next frame on (`water_late`).
        match &found {
            Found::One(model, group, matrix) => scene.water_late.push((*model, *matrix, (*group, start, count))),
            Found::Many(model, group, matrices) => scene.water_late.extend(matrices.iter().map(|matrix| (*model, *matrix, (*group, start, count)))),
            Found::Nothing | Found::Bones(..) => {}
        }
    }
    if !put_off && !scene.settled {
        // Otherwise still to be looked at: a later draw, or frame, reads it.
        let mut place = |model: u32, matrix: [f32; 16], instanced: bool| {
            let slot = *scene.by_place.entry((model, matrix.map(f32::to_bits))).or_insert_with(|| {
                scene.drawing.push(Placed { model, matrix, seen: Vec::new(), cast: Vec::new(), cast_in: 0, near: Vec::new(), instanced });
                scene.drawing.len() as u32 - 1
            });
            slot
        };
        let known = match found {
            Found::Nothing => Known::Nothing,
            Found::One(model, group, matrix) => Known::One(place(model, matrix, false), group, model),
            Found::Many(model, group, matrices) => Known::Many(matrices.into_iter().map(|matrix| place(model, matrix, true)).collect(), group, model),
            Found::Bones(model, group, rows) => Known::Bones(model, group, rows),
        };
        scene.drew(&known, pair, start, count, pass);
        scene.swayed(&known, pair, start, count, sway);
        answer = known.model();
        if !placed {
            scene.whys.insert(pair, why);
        }
        scene.pairs.insert(pair, known);
    }
    // (Not from the water looked at once settled: that camera is this
    // frame's, and the next frame's would be taken for it.)
    if scene.camera_now.is_none() && !scene.settled {
        scene.camera_now = camera;
    }
    scene.spent += spent();
    answer
}

/// The light the game's lit shaders are being given now: what is in the
/// pixel shader's `PSParamBuffer1`.
unsafe fn lighting(context: &ID3D11DeviceContext) -> Option<Light> {
    let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(LIGHT_SLOT, Some(&mut buffer));
    let light = Light(remembered::<LIGHT_FLOATS>(buffer[0].as_ref()?)?);
    // Unused members hold whatever was there: only the sun is asked of it.
    light.sun().iter().all(|v| v.is_finite() && *v >= 0.0).then_some(light)
}

/// The lamps the game's lit shaders are being given now: its point lights,
/// each as where it is and how far it reaches, then its colour (in the
/// game's units) and the distance within which it is at full strength.
/// `None` if the bridge didn't see the buffer made (it was made before the
/// view was on): the game makes it anew whenever its lights change, which
/// with their places as the camera sees them in it is every frame the
/// camera moves.
unsafe fn lamps(context: &ID3D11DeviceContext) -> Option<Arc<Vec<[f32; 8]>>> {
    let mut view: [Option<windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView>; 1] = Default::default();
    context.PSGetShaderResources(LAMP_SLOT, Some(&mut view));
    let buffer = view[0].as_ref()?.GetResource().ok()?.cast::<ID3D11Buffer>().ok()?;
    let floats = remembered_floats(&buffer)?;
    let lamps = floats
        .chunks_exact(LAMP_BYTES as usize / 4)
        .filter(|lamp| lamp.iter().all(|v| v.is_finite()) && lamp[3] > 0.01 && lamp[3] < 2000.0 && lamp[8..11].iter().all(|c| *c >= 0.0) && lamp[8..11].iter().sum::<f32>() > 0.0)
        .map(|lamp| [lamp[0], lamp[1], lamp[2], lamp[3], lamp[8], lamp[9], lamp[10], lamp[11].clamp(0.0, lamp[3])])
        .collect();
    Some(Arc::new(lamps))
}

/// The spot lights the game's lit shaders are being given now, sixteen
/// numbers each as [`na_render::Scene::spots`] takes them (the colour in
/// the game's units). Only those for every mesh, or for meshes of the
/// first kind (`g_Category.z` 0, which the scenery seen so far is): a spot
/// light for another kind of mesh alone (a character's in a scene of the
/// story, say) is left out, since which mesh is of which kind isn't known
/// here. `None` if the bridge didn't see the buffer made.
unsafe fn spots(context: &ID3D11DeviceContext) -> Option<Arc<Vec<[f32; 16]>>> {
    let mut view: [Option<windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView>; 1] = Default::default();
    context.PSGetShaderResources(SPOT_SLOT, Some(&mut view));
    let buffer = view[0].as_ref()?.GetResource().ok()?.cast::<ID3D11Buffer>().ok()?;
    Some(Arc::new(game_spots(&remembered_floats(&buffer)?)))
}

/// The spot lights in the game's buffer of them (`floats`, twenty floats a
/// light), as [`na_render::Scene::spots`] takes them.
fn game_spots(floats: &[f32]) -> Vec<[f32; 16]> {
    floats
        .chunks_exact(SPOT_BYTES as usize / 4)
        .filter(|spot| spot.iter().all(|v| v.is_finite()) && spot[7] < 0.5 && spot[16] > 1e-4 && spot[8..11].iter().all(|c| *c >= 0.0) && spot[8..11].iter().sum::<f32>() > 0.0)
        .map(|spot| {
            let reach = 1.0 / spot[16];
            [spot[0], spot[1], spot[2], reach, spot[12], spot[13], spot[14], spot[3], spot[8], spot[9], spot[10], spot[11], spot[16], spot[17], 0.0, 0.0]
        })
        .collect()
}

/// Set by a `lights.log` in the dump folder: the next frame's first lit
/// draw has what the game has bound for its lighting written to the log.
static SAY_LIGHTING: AtomicBool = AtomicBool::new(false);

pub fn say_lighting() {
    SAY_LIGHTING.store(true, Ordering::Relaxed);
    SAY_CUBES.store(true, Ordering::Relaxed);
}

/// Likewise for what the game's compute pass that picks reflection cubes
/// is given, which is bound only while it runs.
static SAY_CUBES: AtomicBool = AtomicBool::new(false);

/// The compute-shader slot of the game's list of where its reflection
/// cubes are (`g_CubeInput` of `SelectCubeTex.cso`), and the bytes of one.
const CUBE_VOLUME_SLOT: u32 = 1;
const CUBE_VOLUME_BYTES: u32 = 96;

/// The lists of cube volumes the game last made, each with the buffer it
/// is in (by its address): the buffers are immutable, so these are what
/// they hold.
static CUBE_VOLUMES: Mutex<Vec<(usize, Vec<f32>)>> = Mutex::new(Vec::new());

/// The pixel-shader slot of the game's reflection cubes (`g_CubeTexArray`):
/// an array of cube maps of 16 texels a side with five levels each, four
/// 16-bit floats a texel, which the game draws into itself.
const CUBE_MAP_SLOT: u32 = 18;
const CUBE_MAP_FORMAT: i32 = 10;
/// Where each level of a side lies in its 32 by 16 texel cell of the
/// texture the maps are copied to for reading.
const CUBE_CELL: [u32; 5] = [0, 16, 24, 28, 30];
/// How many cube maps are copied for reading at a time: those never read
/// first; once all have been, the nearest to the camera every time, two of
/// the [`CUBES_CLOSE`] next nearest in turn, and one of the rest in turn.
/// (The game goes on changing its maps as the player walks. With one of
/// all the others in turn, a map two boxes away was a second and a half
/// behind the game's, and came up to it in one step.)
const CUBES_A_TURN: usize = 4;
const CUBES_CLOSE: usize = 8;

/// What the readings of the game's cube maps found, for the log.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct CubeReadings {
    /// Cube maps read, and how many of them had changed since their last
    /// reading.
    pub read: u32,
    pub changed: u32,
    /// Of those that had: the sum and the largest of the change in how
    /// bright the whole map is (0 to 1 of the brighter of the two), how
    /// many changed by more than a quarter, and the largest change of one
    /// side of a map.
    pub sum: f32,
    pub most: f32,
    pub much: u32,
    pub side_most: f32,
    /// Readings that weren't taken: see [`judge`].
    pub held_back: u32,
}

const NO_READINGS: CubeReadings = CubeReadings { read: 0, changed: 0, sum: 0.0, most: 0.0, much: 0, side_most: 0.0, held_back: 0 };

/// How much of its brightness, whole or on one side, a reading of a cube
/// map may differ by from the map held and be taken at once; and how nearly
/// a second reading must match a first that wasn't.
const CUBE_STEP: f32 = 0.25;
const CUBE_AGREES: f32 = 0.1;

/// What to make of a reading of a cube map.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Verdict {
    /// It is the map held.
    Same,
    /// A change small enough to take.
    Taken,
    /// A second reading that says what the doubted first said: taken.
    Confirmed,
    /// Unlike the map held (or there is none held) and unlike any reading
    /// before it: kept, and not used until the next says the same.
    Doubted,
    /// Wholly black: a map the game hasn't made yet, or has cleared to make
    /// over. Not used.
    Empty,
}

/// What a reading `read` of a cube map is worth, beside the map `held`
/// under its number and the reading `doubted` before it, if any. The game
/// changes its maps as the player walks, and on the way into a place a map
/// was seen to go from nothing to its light, or from its light to nothing
/// and back, in one reading: taken as it came, the shade of a whole place
/// went dark and light again.
fn judge(held: Option<&[u8]>, doubted: Option<&[u8]>, read: &[u8]) -> Verdict {
    if held == Some(read) {
        return Verdict::Same;
    }
    if cube_sides(read).iter().all(|side| *side <= 0.0) {
        return Verdict::Empty;
    }
    let far = |from: &[u8]| {
        let (whole, side) = cube_change(from, read);
        whole.max(side)
    };
    if held.is_some_and(|held| far(held) <= CUBE_STEP) {
        return Verdict::Taken;
    }
    if doubted.is_some_and(|doubted| far(doubted) <= CUBE_AGREES) {
        return Verdict::Confirmed;
    }
    Verdict::Doubted
}

/// A reading of a cube map that wasn't taken: of which map, its texels,
/// how many such there have been one after another, and the frame from
/// which it is read again.
struct Doubt {
    index: u32,
    at: [i32; 3],
    texels: Arc<Vec<u8>>,
    tries: u32,
    again: u64,
}

/// A sixteen-bit float as the game's cube maps hold them.
fn half_float(half: u16) -> f32 {
    let (exponent, fraction) = ((half >> 10) & 0x1f, (half & 0x3ff) as f32);
    let value = match exponent {
        0 => fraction * 2f32.powi(-24),
        31 => return 0.0,
        exponent => (1.0 + fraction / 1024.0) * 2f32.powi(exponent as i32 - 15),
    };
    if half >> 15 == 1 { -value } else { value }
}

/// How bright each side of a cube map is: the one texel of its smallest
/// level (`texels` as [`CubeMaps::cubes`] holds them: side by side, each
/// side's levels one after another).
fn cube_sides(texels: &[u8]) -> [f32; 6] {
    let side = texels.len() / 6;
    std::array::from_fn(|s| {
        let Some(texel) = ((s + 1) * side).checked_sub(8).and_then(|at| texels.get(at..at + 6)) else { return 0.0 };
        let c = |i: usize| half_float(u16::from_le_bytes([texel[i * 2], texel[i * 2 + 1]]));
        (0.2126 * c(0) + 0.7152 * c(1) + 0.0722 * c(2)).max(0.0)
    })
}

/// How much a cube map changed between two readings: of the whole map's
/// brightness, and the most of any one side's, each as a share of the
/// brighter of the two.
fn cube_change(was: &[u8], now: &[u8]) -> (f32, f32) {
    let (was, now) = (cube_sides(was), cube_sides(now));
    let share = |a: f32, b: f32| (a - b).abs() / a.max(b).max(1e-3);
    (share(was.iter().sum(), now.iter().sum()), (0..6).map(|s| share(was[s], now[s])).fold(0.0, f32::max))
}

/// One of the game's reflection cubes, as its list has it this frame.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct CubeBox {
    /// The three rows of the matrix from the world to the box's own axes,
    /// its middle the origin.
    pub rows: [f32; 12],
    /// Half the box's width along each of them.
    pub half: [f32; 3],
    /// Its number in the game's list, which is where its map is in the
    /// game's array of them.
    pub index: u32,
    /// Its middle in the world, in tenths of a metre: what tells a cube
    /// from another that has taken its number.
    pub at: [i32; 3],
    /// How far outside the box the camera is, in metres.
    pub far: f32,
}

/// The boxes in one of the game's lists (`floats`, ninety-six bytes a
/// cube), in the world. The list gives each box's middle in the world, and
/// a matrix from where the camera sees a thing to the box's axes. The
/// camera's own turn is in every one of those matrices, and is what most of
/// them share: boxes that stand square to the world's axes, as nearly all
/// do, differ in nothing else. So no camera is needed to take the turn out
/// again, and a box doesn't shift when the camera does.
fn cube_boxes(floats: &[f32]) -> Vec<CubeBox> {
    let used: Vec<(usize, &[f32])> = floats.chunks_exact(CUBE_VOLUME_BYTES as usize / 4).enumerate().filter(|(_, e)| e[3] != 0.0 && e.iter().all(|v| v.is_finite())).collect();
    let turn = |e: &[f32]| [[e[4], e[5], e[6]], [e[8], e[9], e[10]], [e[12], e[13], e[14]]];
    let alike = |a: &[[f32; 3]; 3], b: &[[f32; 3]; 3]| (0..3).all(|i| (0..3).all(|j| (a[i][j] - b[i][j]).abs() < 1e-3));
    let Some(common) = used.iter().map(|(_, e)| turn(e)).max_by_key(|t| used.iter().filter(|(_, e)| alike(&turn(e), t)).count()) else { return Vec::new() };
    used.iter()
        .map(|(index, e)| {
            let own = turn(e);
            // The box's own turn in the world: its matrix's, with the
            // camera's taken out.
            let mut r = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0f32]];
            if !alike(&own, &common) {
                for (i, row) in r.iter_mut().enumerate() {
                    for (j, v) in row.iter_mut().enumerate() {
                        *v = (0..3).map(|k| own[i][k] * common[j][k]).sum();
                    }
                }
            }
            let middle = [e[0], e[1], e[2]];
            let half = [e[20].abs(), e[21].abs(), e[22].abs()];
            let mut rows = [0.0f32; 12];
            for i in 0..3 {
                rows[i * 4..i * 4 + 3].copy_from_slice(&r[i]);
                rows[i * 4 + 3] = -(r[i][0] * middle[0] + r[i][1] * middle[1] + r[i][2] * middle[2]);
            }
            // The camera is where the list's places are measured from.
            let far = (0..3).map(|axis| (e[7 + axis * 4] - e[7 + axis * 4].clamp(-half[axis], half[axis])).powi(2)).sum::<f32>().sqrt();
            CubeBox { rows, half, index: *index as u32, at: middle.map(|v| (v * 10.0).round() as i32), far }
        })
        .collect()
}

/// The game's cube maps as far as they have been read.
#[derive(Default)]
pub struct CubeMaps {
    /// For each cube read: its number in the game's list, where it was
    /// when it was read ([`CubeBox::at`]), its texels
    /// ([`na_render::CUBE_BYTES`] of them, as
    /// [`na_render::Renderer::set_cube`] takes them), and a stamp that is
    /// another whenever the texels are.
    pub cubes: Vec<(u32, [i32; 3], Arc<Vec<u8>>, u64)>,
}

/// The reading of the cube maps. A few at a time are copied to a texture
/// the CPU can read, which is looked at two frames later, when it no longer
/// has to be waited for; then the next few. The game draws into its maps as
/// it goes, so the reading never stops: the cube nearest the camera is read
/// again every time, the others in turn.
struct CubeReader {
    copy: Option<windows::Win32::Graphics::Direct3D11::ID3D11Texture2D>,
    /// The frame the last copy was begun in, and of which cubes, until it
    /// has been read.
    begun: Option<(u64, Vec<(u32, [i32; 3])>)>,
    frame: u64,
    turn: usize,
    stamp: u64,
    held: Option<Arc<CubeMaps>>,
    /// Readings not taken yet ([`judge`]).
    doubts: Vec<Doubt>,
    /// For the log: how many readings found a cube's texels changed, what
    /// the readings since the last report found, and the large changes
    /// among them, one by one.
    changes: u64,
    said: CubeReadings,
    events: Vec<String>,
}

// Used only from the thread the game draws on.
unsafe impl Send for CubeReader {}

static CUBE_READER: Mutex<CubeReader> =
    Mutex::new(CubeReader { copy: None, begun: None, frame: 0, turn: 0, stamp: 0, held: None, doubts: Vec::new(), changes: 0, said: NO_READINGS, events: Vec::new() });

/// The large changes the readings of the game's cube maps found since this
/// was last asked, a line each (the first few).
pub fn cube_events() -> Vec<String> {
    std::mem::take(&mut CUBE_READER.lock().unwrap_or_else(|e| e.into_inner()).events)
}

/// What the readings of the game's cube maps found since this was last
/// asked.
pub fn cube_readings() -> CubeReadings {
    std::mem::replace(&mut CUBE_READER.lock().unwrap_or_else(|e| e.into_inner()).said, NO_READINGS)
}

/// How many times a reading of the game's cube maps has found one changed.
pub fn cube_map_changes() -> u64 {
    CUBE_READER.lock().unwrap_or_else(|e| e.into_inner()).changes
}

/// The game's cube maps as last read, for the boxes `wanted`: called once
/// a frame, at a lit draw. What it gives is a few frames old.
/// What the draw about to be made has bound where the game's cube maps go.
#[derive(Clone, Copy, PartialEq, Debug)]
enum CubeSlot {
    Nothing,
    /// The game's array of the maps it draws, as [`cube_maps`] reads them.
    Atlas,
    /// One fixed cube map, BC1 or BC3, as [`fixed_cube_maps`] reads it: the
    /// prologue's (32 a side, six levels), where the game draws none.
    Fixed,
}

unsafe fn cube_slot(context: &ID3D11DeviceContext) -> CubeSlot {
    use windows::Win32::Graphics::Direct3D11::{ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_TEXTURE2D_DESC};
    let mut view: [Option<ID3D11ShaderResourceView>; 1] = Default::default();
    context.PSGetShaderResources(CUBE_MAP_SLOT, Some(&mut view));
    let Some(texture) = view[0].take().and_then(|view| view.GetResource().ok()).and_then(|resource| resource.cast::<ID3D11Texture2D>().ok()) else { return CubeSlot::Nothing };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    texture.GetDesc(&mut desc);
    if (desc.Width, desc.Height, desc.MipLevels, desc.Format.0) == (na_render::CUBE_SIDE, na_render::CUBE_SIDE, na_render::CUBE_LEVELS, CUBE_MAP_FORMAT) {
        return CubeSlot::Atlas;
    }
    if fixed_cube(&desc).is_some() {
        return CubeSlot::Fixed;
    }
    // (Once: what else stands there.)
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        log!(
            "remake view: the cube maps' slot holds a {}x{} texture of {} levels, {} layers, format {}, flags {:#x}, which ours can't read",
            desc.Width,
            desc.Height,
            desc.MipLevels,
            desc.ArraySize,
            desc.Format.0,
            desc.MiscFlags
        );
    }
    CubeSlot::Nothing
}

/// For a texture that is one fixed cube map ours can read: how many levels
/// down its level is as wide as ours ([`na_render::CUBE_SIDE`]), whether it
/// is BC3 (else BC1), and whether sRGB.
fn fixed_cube(desc: &windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC) -> Option<(u32, bool, bool)> {
    const TEXTURECUBE: u32 = 0x4;
    let (bc3, srgb) = match desc.Format.0 {
        71 => (false, false),
        72 => (false, true),
        77 => (true, false),
        78 => (true, true),
        _ => return None,
    };
    let side = na_render::CUBE_SIDE;
    let wide_enough = desc.Width == desc.Height && desc.Width >= side && desc.Width.is_power_of_two();
    if (desc.MiscFlags as u32) & TEXTURECUBE == 0 || desc.ArraySize != 6 || !wide_enough {
        return None;
    }
    let first = (desc.Width / side).trailing_zeros();
    (desc.MipLevels >= first + na_render::CUBE_LEVELS).then_some((first, bc3, srgb))
}

/// One 4x4 block of BC1 (or BC3's colour half), as linear RGB.
fn bc1_block(block: &[u8], srgb: bool) -> [[f32; 3]; 16] {
    let c0 = u16::from_le_bytes([block[0], block[1]]);
    let c1 = u16::from_le_bytes([block[2], block[3]]);
    let rgb = |c: u16| [((c >> 11) & 31) as f32 / 31.0, ((c >> 5) & 63) as f32 / 63.0, (c & 31) as f32 / 31.0];
    let (a, b) = (rgb(c0), rgb(c1));
    let mix = |t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
    let palette = if c0 > c1 { [a, b, mix(1.0 / 3.0), mix(2.0 / 3.0)] } else { [a, b, mix(0.5), [0.0; 3]] };
    let bits = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    let linear = |v: f32| if !srgb { v } else if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    std::array::from_fn(|i| palette[((bits >> (2 * i)) & 3) as usize].map(linear))
}

/// A float as a half float's bits (for finite values of 0 and up).
fn half_bits(v: f32) -> u16 {
    let v = v.clamp(0.0, 65504.0);
    if v < 6.1e-5 {
        return (v / 5.96e-8).round() as u16;
    }
    let bits = v.to_bits();
    let exp = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    let mantissa = (bits >> 13) & 0x3ff;
    (((exp as u32) << 10) | mantissa) as u16
}

/// The fixed cube map in the cube maps' slot, read once (a copy, mapped a
/// couple of frames later), as ours takes a map: given out for every box
/// the game has near, which it lights them all by.
struct FixedReader {
    texture: usize,
    copy: Option<(windows::Win32::Graphics::Direct3D11::ID3D11Texture2D, u64)>,
    texels: Option<Arc<Vec<u8>>>,
    frame: u64,
}

// SAFETY: the copy is only touched on the game's render thread, under the lock.
unsafe impl Send for FixedReader {}

static FIXED_READER: Mutex<FixedReader> = Mutex::new(FixedReader { texture: 0, copy: None, texels: None, frame: 0 });

unsafe fn fixed_cube_maps(context: &ID3D11DeviceContext, wanted: &[CubeBox]) -> Option<Arc<CubeMaps>> {
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    let mut reader = FIXED_READER.lock().unwrap_or_else(|e| e.into_inner());
    reader.frame += 1;
    let mut view: [Option<ID3D11ShaderResourceView>; 1] = Default::default();
    context.PSGetShaderResources(CUBE_MAP_SLOT, Some(&mut view));
    let texture = view[0].take().and_then(|view| view.GetResource().ok()).and_then(|resource| resource.cast::<ID3D11Texture2D>().ok())?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    texture.GetDesc(&mut desc);
    let (first, bc3, srgb) = fixed_cube(&desc)?;
    let at = texture.as_raw() as usize;
    if reader.texture != at {
        let frame = reader.frame;
        *reader = FixedReader { texture: at, copy: None, texels: None, frame };
        let device = context.GetDevice().ok()?;
        let copy_desc = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, ..desc };
        let mut copy: Option<ID3D11Texture2D> = None;
        if device.CreateTexture2D(&copy_desc, None, Some(&mut copy)).is_ok() {
            if let Some(copy) = copy {
                context.CopyResource(&copy, &texture);
                reader.copy = Some((copy, frame));
            }
        }
    }
    if reader.texels.is_none() {
        let (copy, when) = reader.copy.clone()?;
        if reader.frame < when + 2 {
            return None;
        }
        let block_bytes: u32 = if bc3 { 16 } else { 8 };
        let mut texels = Vec::with_capacity(na_render::CUBE_BYTES);
        for side in 0..6u32 {
            for level in 0..na_render::CUBE_LEVELS {
                let wide = na_render::CUBE_SIDE >> level;
                let sub = first + level + side * desc.MipLevels;
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                if context.Map(&copy, sub, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut mapped)).is_err() {
                    return None;
                }
                for y in 0..wide {
                    for x in 0..wide {
                        let from = (mapped.pData as *const u8).add(((y / 4) * mapped.RowPitch + (x / 4) * block_bytes) as usize);
                        let block = std::slice::from_raw_parts(from, block_bytes as usize);
                        let colour = bc1_block(&block[(block_bytes - 8) as usize..], srgb)[((y % 4) * 4 + x % 4) as usize];
                        for c in [colour[0], colour[1], colour[2], 1.0] {
                            texels.extend_from_slice(&half_bits(c).to_le_bytes());
                        }
                    }
                }
                context.Unmap(&copy, sub);
            }
        }
        log!("remake view: the game's fixed cube map ({}x{}, {}) read, for what surfaces mirror where the game draws none", desc.Width, desc.Height, if bc3 { "BC3" } else { "BC1" });
        reader.texels = Some(Arc::new(texels));
        reader.copy = None;
    }
    let texels = reader.texels.clone()?;
    let stamp = 1_000_000 + at as u64 % 1_000_000;
    Some(Arc::new(CubeMaps { cubes: wanted.iter().map(|cube| (cube.index, cube.at, texels.clone(), stamp)).collect() }))
}

unsafe fn cube_maps(context: &ID3D11DeviceContext, wanted: &[CubeBox]) -> Option<Arc<CubeMaps>> {
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    let mut guard = CUBE_READER.lock().unwrap_or_else(|e| e.into_inner());
    let reader = &mut *guard;
    reader.frame += 1;
    if wanted.is_empty() {
        return reader.held.clone();
    }
    let mut view: [Option<ID3D11ShaderResourceView>; 1] = Default::default();
    context.PSGetShaderResources(CUBE_MAP_SLOT, Some(&mut view));
    let Some(texture) = view[0].take().and_then(|view| view.GetResource().ok()).and_then(|resource| resource.cast::<ID3D11Texture2D>().ok()) else { return reader.held.clone() };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    texture.GetDesc(&mut desc);
    if (desc.Width, desc.Height, desc.MipLevels, desc.Format.0) != (na_render::CUBE_SIDE, na_render::CUBE_SIDE, na_render::CUBE_LEVELS, CUBE_MAP_FORMAT) {
        return reader.held.clone();
    }
    // A copy begun a couple of frames ago can be read without waiting.
    if let Some((when, which)) = reader.begun.clone() {
        if let (true, Some(copy)) = (reader.frame >= when + 2, reader.copy.clone()) {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if context.Map(&copy, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut mapped)).is_ok() {
                let mut cubes = reader.held.as_ref().map(|held| held.cubes.clone()).unwrap_or_default();
                let mut changed = false;
                for (slot, (index, at)) in which.iter().enumerate() {
                    let mut texels = Vec::with_capacity(na_render::CUBE_BYTES);
                    for side in 0..6u32 {
                        for level in 0..na_render::CUBE_LEVELS {
                            let wide = na_render::CUBE_SIDE >> level;
                            let (x, y) = (side * 32 + CUBE_CELL[level as usize], slot as u32 * na_render::CUBE_SIDE);
                            for row in 0..wide {
                                let from = (mapped.pData as *const u8).add(((y + row) * mapped.RowPitch + x * 8) as usize);
                                texels.extend_from_slice(std::slice::from_raw_parts(from, (wide * 8) as usize));
                            }
                        }
                    }
                    let old = cubes.iter().position(|(other, ..)| other == index);
                    let held = old.filter(|old| cubes[*old].1 == *at);
                    let doubt = reader.doubts.iter().position(|doubt| doubt.index == *index && doubt.at == *at);
                    reader.said.read += 1;
                    let verdict = judge(held.map(|held| cubes[held].2.as_slice()), doubt.map(|doubt| reader.doubts[doubt].texels.as_slice()), &texels);
                    // For the log: a change that is large, or wasn't taken.
                    let bright = |texels: &[u8]| cube_sides(texels).iter().sum::<f32>();
                    let step = held.map(|held| cube_change(&cubes[held].2, &texels));
                    if verdict != Verdict::Same && (verdict != Verdict::Taken) && reader.events.len() < 12 {
                        let far = wanted.iter().find(|cube| cube.index == *index).map_or(-1.0, |cube| cube.far);
                        reader.events.push(format!(
                            "map {index} ({far:.0} m from the camera) read {:.4} bright where {} was held, at frame {}: {}",
                            bright(&texels),
                            held.map_or("nothing".to_owned(), |held| format!("{:.4}", bright(&cubes[held].2))),
                            reader.frame,
                            match verdict {
                                Verdict::Confirmed => "taken, a second reading having said the same",
                                Verdict::Doubted => "held back for a second reading",
                                _ => "black, and not used",
                            }
                        ));
                    }
                    match verdict {
                        Verdict::Same => {
                            if let Some(doubt) = doubt {
                                reader.doubts.swap_remove(doubt);
                            }
                        }
                        Verdict::Taken | Verdict::Confirmed => {
                            reader.stamp += 1;
                            if let Some((whole, side)) = step {
                                reader.changes += 1;
                                let said = &mut reader.said;
                                said.changed += 1;
                                said.sum += whole;
                                said.most = said.most.max(whole);
                                said.much += (whole > 0.25) as u32;
                                said.side_most = said.side_most.max(side);
                            }
                            let read = (*index, *at, Arc::new(texels), reader.stamp);
                            match old {
                                Some(old) => cubes[old] = read,
                                None => cubes.push(read),
                            }
                            if let Some(doubt) = doubt {
                                reader.doubts.swap_remove(doubt);
                            }
                            changed = true;
                        }
                        Verdict::Doubted | Verdict::Empty => {
                            // Read again at the next turn; after a few
                            // that didn't settle it, less often, so that
                            // one restless map doesn't keep the rest from
                            // being read.
                            reader.said.held_back += 1;
                            let tries = doubt.map_or(0, |doubt| reader.doubts[doubt].tries + 1);
                            let again = reader.frame + if tries >= 2 { (8 * tries as u64).min(60) } else { 0 };
                            let kept = Doubt { index: *index, at: *at, texels: Arc::new(texels), tries, again };
                            match doubt {
                                Some(doubt) => reader.doubts[doubt] = kept,
                                None => reader.doubts.push(kept),
                            }
                        }
                    }
                }
                context.Unmap(&copy, 0);
                reader.begun = None;
                if changed {
                    reader.held = Some(Arc::new(CubeMaps { cubes }));
                }
            }
        }
    }
    if reader.begun.is_none() {
        if reader.copy.is_none() {
            let Ok(device) = context.GetDevice() else { return reader.held.clone() };
            let copy_desc = D3D11_TEXTURE2D_DESC {
                Width: 6 * 32,
                Height: na_render::CUBE_SIDE * CUBES_A_TURN as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut copy: Option<ID3D11Texture2D> = None;
            if device.CreateTexture2D(&copy_desc, None, Some(&mut copy)).is_err() {
                return reader.held.clone();
            }
            reader.copy = copy;
        }
        let Some(copy) = reader.copy.clone() else { return reader.held.clone() };
        // Which this time: what has never been read (or has another cube's
        // number now), the nearest first; else the nearest, two of the
        // next few nearest in turn, and one of the rest in turn.
        let mut near: Vec<&CubeBox> = wanted.iter().filter(|cube| cube.index * 6 + 5 < desc.ArraySize).collect();
        near.sort_by(|a, b| a.far.total_cmp(&b.far));
        // (A map with a reading in doubt counts as not read: it is read
        // again at once, or when its turn to be doubted again comes.)
        reader.doubts.retain(|doubt| wanted.iter().any(|cube| cube.index == doubt.index && cube.at == doubt.at));
        let frame = reader.frame;
        let held = |cube: &CubeBox| reader.held.as_ref().is_some_and(|held| held.cubes.iter().any(|(index, at, ..)| *index == cube.index && *at == cube.at));
        let doubted = |cube: &CubeBox| reader.doubts.iter().find(|doubt| doubt.index == cube.index && doubt.at == cube.at).map(|doubt| doubt.again);
        let mut which: Vec<(u32, [i32; 3])> = near
            .iter()
            .filter(|cube| match doubted(cube) {
                Some(again) => again <= frame,
                None => !held(cube),
            })
            .take(CUBES_A_TURN)
            .map(|cube| (cube.index, cube.at))
            .collect();
        if which.len() < CUBES_A_TURN && !near.is_empty() {
            reader.turn = reader.turn.wrapping_add(1);
            for at in cubes_in_turn(near.len(), reader.turn) {
                let cube = (near[at].index, near[at].at);
                if which.len() < CUBES_A_TURN && !which.contains(&cube) {
                    which.push(cube);
                }
            }
        }
        for (slot, (cube, _)) in which.iter().enumerate() {
            for side in 0..6u32 {
                for level in 0..na_render::CUBE_LEVELS {
                    let (x, y) = (side * 32 + CUBE_CELL[level as usize], slot as u32 * na_render::CUBE_SIDE);
                    context.CopySubresourceRegion(&copy, 0, x, y, 0, &texture, level + (cube * 6 + side) * desc.MipLevels, None);
                }
            }
        }
        if !which.is_empty() {
            reader.begun = Some((reader.frame, which));
        }
    }
    reader.held.clone()
}

/// Which of `count` cube maps, the nearest first, are read at the `turn`th
/// turn once all have been read: the nearest, two of the [`CUBES_CLOSE`]
/// next nearest, and one of the rest.
fn cubes_in_turn(count: usize, turn: usize) -> Vec<usize> {
    let mut which = vec![0];
    let close = count.saturating_sub(1).min(CUBES_CLOSE);
    for k in 0..close.min(2) {
        which.push(1 + (turn * 2 + k) % close);
    }
    let rest = count.saturating_sub(1 + close);
    if rest > 0 {
        which.push(1 + close + turn % rest);
    }
    which.truncate(CUBES_A_TURN);
    which
}

/// Called before the game dispatches any compute pass, of `groups` groups
/// of threads.
pub unsafe fn dispatching(context: &ID3D11DeviceContext, groups: u32) {
    if !gathering() {
        return;
    }
    let mut view: [Option<windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView>; 1] = Default::default();
    context.CSGetShaderResources(CUBE_VOLUME_SLOT, Some(&mut view));
    let Some(view) = view[0].take() else { return };
    let Some(buffer) = view.GetResource().ok().and_then(|r| r.cast::<ID3D11Buffer>().ok()) else { return };
    let mut desc = D3D11_BUFFER_DESC::default();
    buffer.GetDesc(&mut desc);
    if desc.MiscFlags & STRUCTURED == 0 || desc.StructureByteStride != CUBE_VOLUME_BYTES {
        return;
    }
    let floats = CUBE_VOLUMES.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(address, _)| *address == buffer.as_raw() as usize).map(|(_, floats)| floats.clone());
    if SAY_CUBES.swap(false, Ordering::Relaxed) {
        log!(
            "lighting: cube volumes: a buffer of {} bytes, usage {}, bind {:#x}, misc {:#x}, for a pass of {groups} groups; its contents {} kept",
            desc.ByteWidth,
            desc.Usage.0,
            desc.BindFlags,
            desc.MiscFlags,
            if floats.is_some() { "are" } else { "aren't" }
        );
        for cube in floats.iter().flat_map(|floats| cube_boxes(floats)) {
            log!("lighting:   cube {}: its middle at {:?} (tenths of a metre), half as wide {:.1?}, the camera {:.1} m outside it, rows {:.3?}", cube.index, cube.at, cube.half, cube.far, cube.rows);
        }
    }
    let Some(floats) = floats else { return };
    let cubes = cube_boxes(&floats);
    // The pass over the whole picture is the one that counts, if the game
    // runs it for a smaller picture too.
    let mut guard = scene();
    let scene = guard.get_or_insert_with(Scene::default);
    if scene.cubes_now.as_ref().is_none_or(|(most, _)| groups >= *most) {
        scene.cubes_now = Some((groups, Arc::new(cubes)));
    }
}

/// Writes to the log what the game's lit shader has bound for the light
/// that isn't the sun's: the fog's two cube maps (`t12`, `t19`), its
/// occlusion texture and reflection cubes (`t17`, `t18`), and its point
/// lights, its per-tile lists of them and its spot lights (`t20` to `t22`),
/// with the first few lights read back from the GPU. For finding out what
/// there is to read before reading it every frame; it stalls the frame it
/// runs in.
unsafe fn say_lighting_now(context: &ID3D11DeviceContext) {
    use windows::Win32::Graphics::Direct3D11::{ID3D11Resource, ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_TEXTURE2D_DESC};
    let Ok(device) = context.GetDevice() else { return };
    // The last is the compute stage's: where the game's reflection cubes
    // are, as its pass that picks two of them for each pixel was given them.
    for (slot, what) in [(12u32, "fog cube"), (19, "fog cube before"), (17, "occlusion"), (18, "reflection cubes"), (20, "point lights"), (21, "light lists"), (22, "spot lights"), (25, "cubes by pixel"), (1, "cube volumes (compute)")] {
        let mut view: [Option<ID3D11ShaderResourceView>; 1] = Default::default();
        if slot == 1 {
            context.CSGetShaderResources(slot, Some(&mut view));
        } else {
            context.PSGetShaderResources(slot, Some(&mut view));
        }
        let Some(view) = view[0].take() else {
            log!("lighting: t{slot} ({what}): nothing bound");
            continue;
        };
        let Ok(resource): windows::core::Result<ID3D11Resource> = view.GetResource() else { continue };
        if let Ok(texture) = resource.cast::<ID3D11Texture2D>() {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            log!(
                "lighting: t{slot} ({what}): a texture {}x{}, {} mips, {} layers, DXGI format {}, usage {}, bind {:#x}, misc {:#x}",
                desc.Width,
                desc.Height,
                desc.MipLevels,
                desc.ArraySize,
                desc.Format.0,
                desc.Usage.0,
                desc.BindFlags,
                desc.MiscFlags
            );
        } else if let Ok(buffer) = resource.cast::<ID3D11Buffer>() {
            let mut desc = D3D11_BUFFER_DESC::default();
            buffer.GetDesc(&mut desc);
            let followed = remembered_floats(&buffer).is_some();
            if desc.ByteWidth > 16 << 20 {
                log!("lighting: t{slot} ({what}): a buffer of {} bytes, {} to an element, usage {}, CPU access {:#x}, bind {:#x}, misc {:#x}", desc.ByteWidth, desc.StructureByteStride, desc.Usage.0, desc.CPUAccessFlags, desc.BindFlags, desc.MiscFlags);
                continue;
            }
            let read = crate::readback::read_buffer(&device, context, &buffer).ok();
            let floats: Vec<f32> = read.iter().flatten().collect::<Vec<_>>().chunks_exact(4).map(|b| f32::from_le_bytes([*b[0], *b[1], *b[2], *b[3]])).collect();
            let stride = (desc.StructureByteStride.max(4) / 4) as usize;
            // An element that says something: finite, and not all zero.
            let telling = floats.chunks_exact(stride).filter(|e| e.iter().all(|v| v.is_finite()) && e.iter().any(|v| *v != 0.0)).count();
            log!(
                "lighting: t{slot} ({what}): a buffer of {} bytes, {} to an element, usage {}, CPU access {:#x}, bind {:#x}, misc {:#x}; its writes {} followed; {} of its {} elements aren't empty",
                desc.ByteWidth,
                desc.StructureByteStride,
                desc.Usage.0,
                desc.CPUAccessFlags,
                desc.BindFlags,
                desc.MiscFlags,
                if followed { "are" } else { "aren't" },
                telling,
                floats.len() / stride.max(1)
            );
            if stride >= 12 {
                let most = if stride == 24 { 128 } else { 4 };
                for (i, element) in floats.chunks_exact(stride).enumerate().filter(|(_, e)| e.iter().any(|v| *v != 0.0)).take(most) {
                    log!("lighting:   element {i}: {element:.3?}");
                }
            }
        }
    }
}

/// The pixel-shader constant buffer slot of a material's own numbers (the
/// second `PSParamBuffer1`).
const SURFACE_SLOT: u32 = 1;

/// Writes to the log the mesh numbers met so far (`g_Category`,
/// `g_UvOffset`, `g_ShadowParam`), grouped by their values, with how many
/// parts have each and a few of their models: `meshes.log` in the dump
/// folder asks for it.
pub fn say_meshes() {
    let guard = scene();
    let Some(scene) = guard.as_ref() else { return };
    let mut by: Vec<([u32; 12], Vec<String>)> = Vec::new();
    for ((model, part), values) in &scene.mesh_values {
        let mut key = values.map(f32::to_bits);
        // Where the texture is moved to says nothing here.
        for v in &mut key[4..8] {
            *v = 0;
        }
        let name = format!("{} {:?}", model_name(*model).split(':').next().unwrap_or("?"), part);
        match by.iter_mut().find(|(k, _)| *k == key) {
            Some((_, names)) => names.push(name),
            None => by.push((key, vec![name])),
        }
    }
    by.sort_by_key(|(_, names)| std::cmp::Reverse(names.len()));
    log!("meshes: {} parts read, in {} kinds by their numbers (g_Category, then g_ShadowParam):", scene.mesh_values.len(), by.len());
    for (key, names) in by.iter().take(40) {
        let v = key.map(f32::from_bits);
        log!("meshes:   {:?} {:?}: {} parts, as {}", &v[0..4], &v[8..12], names.len(), names.iter().take(4).cloned().collect::<Vec<_>>().join(", "));
    }
}
/// And of a mesh's (`MeshBuffer1`: `g_Category`, `g_UvOffset`,
/// `g_ShadowParam`, then wetness the lit shaders don't use).
const MESH_SLOT: u32 = 3;

/// The first twelve floats of the mesh's numbers the game's lit shader is
/// being given now, and whether they had to be read back from the GPU for
/// it (`may_read_back`: the frame has a reading left). `g_ShadowParam.x`
/// above 0 is a mesh the sun's shadow doesn't fall on: `ps_fp_pbs00` then
/// takes the sun's shadow mask as 1. The buffer (112 bytes) isn't of a size
/// that is followed from its making: it is from when it is first met here.
unsafe fn mesh_params(context: &ID3D11DeviceContext, may_read_back: bool) -> (Option<[f32; 12]>, bool) {
    let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(MESH_SLOT, Some(&mut buffer));
    let Some(buffer) = buffer[0].take() else { return (None, false) };
    let first = |floats: &[f32]| -> Option<[f32; 12]> { floats.get(..12)?.try_into().ok() };
    if let Some(floats) = remembered_floats(&buffer) {
        return (first(&floats), false);
    }
    let mut desc = D3D11_BUFFER_DESC::default();
    buffer.GetDesc(&mut desc);
    if desc.BindFlags & D3D11_BIND_CONSTANT_BUFFER.0 as u32 == 0 || !(48..=FOLLOWED_BYTES).contains(&desc.ByteWidth) {
        return (None, false);
    }
    let read = if may_read_back { context.GetDevice().ok().and_then(|device| crate::readback::read_buffer_soon(&device, context, &buffer)) } else { None };
    // (A write followed since the copy was asked for is newer than it.)
    let Some(bytes) = read.filter(|_| remembered_floats(&buffer).is_none()) else {
        if followed_bytes(buffer.as_raw()) == 0 {
            let zeros = [0u8; FOLLOWED_BYTES as usize];
            remember(buffer.as_raw(), zeros.as_ptr() as *const c_void, desc.ByteWidth, NEVER);
        }
        return (None, false);
    };
    remember(buffer.as_raw(), bytes.as_ptr() as *const c_void, bytes.len() as u32, EPOCH.load(Ordering::Relaxed));
    let floats: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    (first(&floats), true)
}
/// Where the game has slid the textures of the mesh its lit shader is being
/// given now: `g_UvOffset` (layer 1 xy, layer 2 zw) and `g_UvOffsetDN` (its
/// detail normals'), which its CPU moves on every frame. Its water's
/// (`ps_fp_wtr01`'s waterfalls and foam add them to their uvs as they
/// are). `None` until the buffer is followed: the first look asks for it
/// to be read back.
pub unsafe fn mesh_slides(context: *mut c_void) -> Option<[f32; 8]> {
    let context = ID3D11DeviceContext::from_raw_borrowed(&context)?;
    let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(MESH_SLOT, Some(&mut buffer));
    let floats = match remembered_floats(buffer[0].as_ref()?) {
        Some(floats) => floats,
        None => {
            mesh_params(context, true);
            return None;
        }
    };
    let (uv, dn) = (floats.get(4..8)?, floats.get(20..24)?);
    Some([uv[0], uv[1], uv[2], uv[3], dn[0], dn[1], dn[2], dn[3]])
}

/// The sea's waves the game's `vs_wtr02` is being given now: its vertex
/// shader's `PSParamBuffer1` (slot 1, five float4s: `g_WaveParam1`,
/// `g_WaveGeneratePos1`, `g_WaveParam2`, `g_WaveGeneratePos2`,
/// `g_WaveOtherParam`), which the game's CPU sets each frame. `None` until
/// the buffer is followed: the first look asks for it to be read back.
pub unsafe fn sea_waves(context: *mut c_void) -> Option<[f32; 20]> {
    let context = ID3D11DeviceContext::from_raw_borrowed(&context)?;
    let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.VSGetConstantBuffers(1, Some(&mut buffer));
    let buffer = buffer[0].take()?;
    if let Some(floats) = remembered_floats(&buffer) {
        return floats.get(..20)?.try_into().ok();
    }
    let mut desc = D3D11_BUFFER_DESC::default();
    buffer.GetDesc(&mut desc);
    if desc.BindFlags & D3D11_BIND_CONSTANT_BUFFER.0 as u32 == 0 || !(80..=FOLLOWED_BYTES).contains(&desc.ByteWidth) {
        return None;
    }
    // Followed from now on; this once, read back.
    let read = context.GetDevice().ok().and_then(|device| crate::readback::read_buffer_soon(&device, context, &buffer));
    match read {
        Some(bytes) => {
            remember(buffer.as_raw(), bytes.as_ptr() as *const c_void, bytes.len() as u32, EPOCH.load(Ordering::Relaxed));
            let floats: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
            floats.get(..20)?.try_into().ok()
        }
        None => {
            if followed_bytes(buffer.as_raw()) == 0 {
                let zeros = [0u8; FOLLOWED_BYTES as usize];
                remember(buffer.as_raw(), zeros.as_ptr() as *const c_void, desc.ByteWidth, NEVER);
            }
            None
        }
    }
}

/// Where the game's `e` shaders are told a draw's place in its light maps
/// (`RntBuffer`: `g_RntUVParam`, `g_AryUvOffset`; thirty-two bytes).
const LIGHT_RECT_SLOT: u32 = 9;
const LIGHT_RECT_BYTES: u32 = 32;

/// Where the draw the game is making now finds its light in the game's
/// light maps: the rect's scale and offset in the atlas (`g_AryUvOffset`)
/// and its layer (`g_RntUVParam.w`). Second, whether the buffer had to be
/// read back from the GPU for it (`may_read_back`). Followed from when it is
/// first met here, as the mesh's numbers are.
unsafe fn light_rect(context: &ID3D11DeviceContext, may_read_back: bool) -> (Option<[f32; 5]>, bool) {
    let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(LIGHT_RECT_SLOT, Some(&mut buffer));
    let Some(buffer) = buffer[0].take() else { return (None, false) };
    let rect = |f: &[f32]| -> Option<[f32; 5]> {
        let rect = [*f.get(4)?, *f.get(5)?, *f.get(6)?, *f.get(7)?, *f.get(3)?];
        (rect.iter().all(|v| v.is_finite()) && rect[0] != 0.0 && rect[1] != 0.0 && rect[4] >= 0.0).then_some(rect)
    };
    if let Some(floats) = remembered_floats(&buffer) {
        return (rect(&floats), false);
    }
    let mut desc = D3D11_BUFFER_DESC::default();
    buffer.GetDesc(&mut desc);
    if desc.BindFlags & D3D11_BIND_CONSTANT_BUFFER.0 as u32 == 0 || desc.ByteWidth != LIGHT_RECT_BYTES {
        return (None, false);
    }
    let read = if may_read_back { context.GetDevice().ok().and_then(|device| crate::readback::read_buffer_soon(&device, context, &buffer)) } else { None };
    let Some(bytes) = read.filter(|_| remembered_floats(&buffer).is_none()) else {
        if followed_bytes(buffer.as_raw()) == 0 {
            let zeros = [0u8; FOLLOWED_BYTES as usize];
            remember(buffer.as_raw(), zeros.as_ptr() as *const c_void, desc.ByteWidth, NEVER);
        }
        return (None, false);
    };
    remember(buffer.as_raw(), bytes.as_ptr() as *const c_void, bytes.len() as u32, EPOCH.load(Ordering::Relaxed));
    let floats: Vec<f32> = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    (rect(&floats), true)
}

/// Where the game's `e` shaders read its light maps: the light (`t10`, an
/// array of rgba16float atlases) and the way it mostly comes from (`t15`,
/// rgba8).
const LIGHT_MAP_SLOTS: [u32; 2] = [10, 15];
const LIGHT_MAP_FORMATS: [i32; 2] = [10, 28];

/// The game's light maps as last seen bound.
struct LightMaps(Option<[ID3D11Texture2D; 2]>);
// Used only from the thread the game draws on.
unsafe impl Send for LightMaps {}
static LIGHT_MAPS: Mutex<LightMaps> = Mutex::new(LightMaps(None));

/// Notes the light maps bound for the draw the game is making now, if they
/// are what its `e` shaders read.
unsafe fn note_light_maps(context: &ID3D11DeviceContext) {
    use windows::Win32::Graphics::Direct3D11::{ID3D11ShaderResourceView, D3D11_TEXTURE2D_DESC};
    let found = LIGHT_MAP_SLOTS.map(|slot| {
        let mut view: [Option<ID3D11ShaderResourceView>; 1] = Default::default();
        context.PSGetShaderResources(slot, Some(&mut view));
        view[0].take().and_then(|view| view.GetResource().ok()).and_then(|resource| resource.cast::<ID3D11Texture2D>().ok())
    });
    let [Some(light), Some(way)] = found else { return };
    let desc = |texture: &ID3D11Texture2D| {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        desc
    };
    let (a, b) = (desc(&light), desc(&way));
    if (a.Format.0, b.Format.0) != (LIGHT_MAP_FORMATS[0], LIGHT_MAP_FORMATS[1]) || (a.Width, a.Height, a.ArraySize) != (b.Width, b.Height, b.ArraySize) || a.SampleDesc.Count != 1 {
        return;
    }
    LIGHT_MAPS.lock().unwrap_or_else(|e| e.into_inner()).0 = Some([light, way]);
}

/// The game's light maps (the light, the way it mostly comes from), once
/// a draw that reads them has been seen.
pub fn light_maps() -> Option<[ID3D11Texture2D; 2]> {
    LIGHT_MAPS.lock().unwrap_or_else(|e| e.into_inner()).0.clone()
}

/// Those of the model's colour (`ModelBuffer`: `g_MeshColor`, sixteen bytes)
/// and of its instances' colours (`g_InstancingExParams`, a colour each).
const MESH_COLOUR_SLOT: u32 = 4;
const INSTANCE_COLOUR_SLOT: u32 = 8;

/// The colour the game's lit shader is multiplying the surface by now, if
/// it isn't white: `g_MeshColor` times the first instance's colour (every
/// lit shader of the game's does that; `ps_fp_hair01` to the hair's
/// texture, which is how hair is dyed). Second, whether the mesh colour
/// had to be read back from the GPU for it (`may_read_back`: the frame has
/// a reading left). A buffer of sixteen bytes isn't followed until it has
/// been met here: the game writes hundreds of that size a frame.
unsafe fn tint(context: &ID3D11DeviceContext, may_read_back: bool) -> (Option<[f32; 3]>, bool) {
    let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(MESH_COLOUR_SLOT, Some(&mut buffer));
    let Some(mesh_buffer) = buffer[0].take() else { return (None, false) };
    let (mesh, read_back) = match remembered::<4>(&mesh_buffer) {
        Some(mesh) => {
            TINTS[0].fetch_add(1, Ordering::Relaxed);
            (mesh, false)
        }
        None => {
            let mut desc = D3D11_BUFFER_DESC::default();
            mesh_buffer.GetDesc(&mut desc);
            if desc.ByteWidth != 16 || desc.BindFlags & D3D11_BIND_CONSTANT_BUFFER.0 as u32 == 0 {
                return (None, false);
            }
            let read = if may_read_back { context.GetDevice().ok().and_then(|device| crate::readback::read_buffer_soon(&device, context, &mesh_buffer)).filter(|bytes| bytes.len() >= 16) } else { None };
            TINTS[if read.is_some() { 1 } else if may_read_back { 2 } else { 3 }].fetch_add(1, Ordering::Relaxed);
            let Some(bytes) = read else {
                // Followed from now on at least: the next write says.
                if followed_bytes(mesh_buffer.as_raw()) == 0 {
                    remember(mesh_buffer.as_raw(), [0u8; 16].as_ptr() as *const c_void, 16, NEVER);
                }
                return (None, false);
            };
            remember(mesh_buffer.as_raw(), bytes.as_ptr() as *const c_void, 16, EPOCH.load(Ordering::Relaxed));
            (std::array::from_fn(|i| f32::from_le_bytes([bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2], bytes[i * 4 + 3]])), true)
        }
    };
    context.PSGetConstantBuffers(INSTANCE_COLOUR_SLOT, Some(&mut buffer));
    let instance = buffer[0].as_ref().and_then(|buffer| remembered_floats(buffer)).filter(|floats| floats.len() >= 3).map_or([1.0; 3], |floats| [floats[0], floats[1], floats[2]]);
    let tint: [f32; 3] = std::array::from_fn(|c| mesh[c] * instance[c]);
    ((tint.iter().all(|v| v.is_finite() && *v >= 0.0) && tint.iter().any(|v| (v - 1.0).abs() > 0.004)).then_some(tint), read_back)
}

/// Where `ps_fp_pbs20` takes its glow over a pattern from
/// (`IndividualBuffer`: thirty-two bytes).
const GLOW_SLOT: u32 = 5;

/// The glow the game's lit shader is being given now, if a buffer of the
/// glow's size is bound where `ps_fp_pbs20` reads it and isn't all zero:
/// `g_PatternHilightParam` (its colour, and how far it has spread) and
/// `g_AnimationParam` (where its bright band is). Second, whether it had to
/// be read back from the GPU (`may_read_back`). Followed from when it is
/// first met here, as the mesh colour is.
unsafe fn glow(context: &ID3D11DeviceContext, may_read_back: bool) -> (Option<[f32; 8]>, bool) {
    let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(GLOW_SLOT, Some(&mut buffer));
    let Some(glow_buffer) = buffer[0].take() else { return (None, false) };
    let (glow, read_back) = match remembered::<8>(&glow_buffer) {
        Some(glow) => (glow, false),
        None => {
            let mut desc = D3D11_BUFFER_DESC::default();
            glow_buffer.GetDesc(&mut desc);
            if desc.ByteWidth != 32 || desc.BindFlags & D3D11_BIND_CONSTANT_BUFFER.0 as u32 == 0 {
                return (None, false);
            }
            let read = if may_read_back { context.GetDevice().ok().and_then(|device| crate::readback::read_buffer_soon(&device, context, &glow_buffer)).filter(|bytes| bytes.len() >= 32) } else { None };
            let Some(bytes) = read else {
                if followed_bytes(glow_buffer.as_raw()) == 0 {
                    remember(glow_buffer.as_raw(), [0u8; 32].as_ptr() as *const c_void, 32, NEVER);
                }
                return (None, false);
            };
            remember(glow_buffer.as_raw(), bytes.as_ptr() as *const c_void, 32, EPOCH.load(Ordering::Relaxed));
            (std::array::from_fn(|i| f32::from_le_bytes([bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2], bytes[i * 4 + 3]])), true)
        }
    };
    ((glow.iter().all(|v| v.is_finite()) && glow.iter().any(|v| *v != 0.0)).then_some(glow), read_back)
}

/// The first sixteen floats of the material's numbers the game's lit
/// shader is being given now, if the bridge has followed what the game
/// wrote there.
unsafe fn surface(context: &ID3D11DeviceContext) -> Option<[f32; 16]> {
    let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(SURFACE_SLOT, Some(&mut buffer));
    remembered_floats(buffer[0].as_ref()?)?.get(..16)?.try_into().ok()
}

/// The light of the surroundings the game's lit shaders are being given
/// now: the first floats of its `SH` buffer, if the bridge has followed
/// what the game wrote there.
unsafe fn surroundings(context: &ID3D11DeviceContext) -> Option<[f32; AMBIENT_FLOATS]> {
    let mut buffer: [Option<ID3D11Buffer>; 1] = Default::default();
    context.PSGetConstantBuffers(AMBIENT_SLOT, Some(&mut buffer));
    let floats = remembered_floats(buffer[0].as_ref()?)?;
    let kept: [f32; AMBIENT_FLOATS] = floats.get(..AMBIENT_FLOATS)?.try_into().ok()?;
    kept.iter().all(|v| v.is_finite()).then_some(kept)
}

/// Counts, per model, the differences between two frames' placements
/// (both sorted): placements that came or went, that changed what the
/// camera saw of them, and that changed what they cast.
fn churn(old: &[Placed], new: &[Placed], into: &mut HashMap<u32, [u32; 3]>) {
    let key = |p: &Placed| (p.model, p.matrix.map(f32::to_bits));
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < new.len() {
        let order = match (old.get(i), new.get(j)) {
            (Some(a), Some(b)) => key(a).cmp(&key(b)),
            (Some(_), None) => std::cmp::Ordering::Less,
            _ => std::cmp::Ordering::Greater,
        };
        match order {
            std::cmp::Ordering::Equal => {
                let counts = into.entry(new[j].model).or_default();
                counts[1] += (old[i].seen != new[j].seen) as u32;
                counts[2] += (old[i].cast != new[j].cast) as u32;
                (i, j) = (i + 1, j + 1);
            }
            std::cmp::Ordering::Less => {
                into.entry(old[i].model).or_default()[0] += 1;
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                into.entry(new[j].model).or_default()[0] += 1;
                j += 1;
            }
        }
    }
    into.retain(|_, counts| *counts != [0; 3]);
}

/// Makes what the game has drawn so far this frame the scene ([`snapshot`]
/// then gives it). The caller says when: once the game's lit pass is over.
pub fn settle_now() {
    let mut guard = scene();
    let scene = guard.get_or_insert_with(Scene::default);
    if !scene.settled {
        scene.settle();
    }
}

/// Called at every `Present`: a frame nobody took the scene of is settled
/// now, and the next one begins.
pub fn frame_ended() {
    crate::readback::frame_ended();
    if !gathering() {
        return;
    }
    bindings_lost();
    let mut guard = scene();
    let scene = guard.get_or_insert_with(Scene::default);
    if !scene.settled {
        scene.settle();
    }
    if crate::diag::on() {
        // Since the last frame ended (the report sets both to nought).
        let (looked, spent) = (scene.looked.saturating_sub(scene.noted.0), scene.spent.saturating_sub(scene.noted.1));
        let read_backs = scene.read_backs;
        crate::diag::note(|notes| (notes.scene_draws, notes.scene_ms, notes.read_backs) = (looked as u32, spent.as_secs_f32() * 1000.0, read_backs));
    }
    scene.noted = (scene.looked, scene.spent);
    scene.settled = false;
    scene.light_asked = false;
    scene.cubes_pending = false;
    scene.light_maps_asked = false;
    scene.pairs.clear();
    scene.whys.clear();
    scene.posed_by.clear();
    scene.read_backs = 0;
    scene.frames += 1;
    // The water the last frame drew late, placed from the start of this one
    // (the lit pass's own draws of the same placements join these).
    for (model, matrix, part) in std::mem::take(&mut scene.water_late) {
        let slot = *scene.by_place.entry((model, matrix.map(f32::to_bits))).or_insert_with(|| {
            scene.drawing.push(Placed { model, matrix, seen: Vec::new(), cast: Vec::new(), cast_in: 0, near: Vec::new(), instanced: false });
            scene.drawing.len() as u32 - 1
        });
        let seen = &mut scene.drawing[slot as usize].seen;
        if !seen.contains(&part) {
            seen.push(part);
        }
    }
}

/// The scene as the game last drew it: this frame's, once it has been
/// settled; the last frame's until then.
pub struct Snapshot {
    pub camera: Camera,
    /// The game's own light for the scene, if a lit draw was seen.
    pub light: Option<Light>,
    /// The light of the surroundings as the game's lit draws were given it
    /// (its `SH` buffer: three colours' four numbers, then
    /// `g_CubeBlendRate`), if the bridge could read it. The numbers are
    /// those of what moves about, averaged (all zero if nothing did); the
    /// rate's second is the share of the cube maps' light the scenery has.
    pub ambient: Option<[f32; AMBIENT_FLOATS]>,
    /// The game's lamps for the place (its point lights): where each is
    /// and how far it reaches, then its colour in the game's units and the
    /// distance within which it is at full strength. `None` if they
    /// couldn't be read.
    pub lamps: Option<Arc<Vec<[f32; 8]>>>,
    /// And its spot lights, as [`na_render::Scene::spots`] takes them but
    /// for the colour, which is in the game's units.
    pub spots: Option<Arc<Vec<[f32; 16]>>>,
    /// The game's fog cubes (the one it is fading to, then the one it is
    /// fading from), if they could be read; [`Light::fog_fade`] says how
    /// far the fade has come.
    pub fog_cubes: Option<[FogCube; 2]>,
    /// The boxes of the game's reflection cubes, and the maps of those
    /// that have been read.
    pub cubes: Option<Arc<Vec<CubeBox>>>,
    pub cube_maps: Option<Arc<CubeMaps>>,
    pub to_sun: Option<[f32; 3]>,
    /// Sorted by model, then by matrix.
    pub placed: Arc<Vec<Placed>>,
    /// Changes whenever `placed` does.
    pub generation: u64,
    /// The draws of plants in the wind.
    pub sways: Arc<Vec<Sway>>,
    /// The skinned draws.
    pub posed: Arc<Vec<Posed>>,
    /// The parts of models the game keeps the sun's shadow off, in the
    /// order they were found (only ever added to while the scene is
    /// gathered).
    pub sunless: Arc<Vec<(u32, Part)>>,
    /// Where the parts the game lights by its light maps find their light
    /// in them: by model, vertex group, first index and where the placement
    /// stands (cm), the rect's scale and offset in the atlas and its layer,
    /// and how many indices the draw covered ([`LightPlace`]).
    pub light_rects: Arc<HashMap<LightKey, LightPlace>>,
}

/// `None` while the game isn't drawing a world (a menu, a loading screen).
pub fn snapshot() -> Option<Snapshot> {
    let guard = scene();
    let scene = guard.as_ref()?;
    Some(Snapshot {
        camera: scene.camera?,
        light: scene.light,
        ambient: scene.ambient,
        lamps: scene.lamps.clone(),
        spots: scene.spots.clone(),
        fog_cubes: scene.fog_cubes.clone(),
        cubes: scene.cubes.clone(),
        cube_maps: scene.cube_maps.clone(),
        to_sun: sun_of(scene.sun, scene.light),
        placed: scene.placed.clone(),
        generation: scene.generation,
        sways: scene.sways.clone(),
        posed: scene.posed.clone(),
        sunless: scene.sunless.clone(),
        light_rects: scene.light_rects.clone(),
    })
}

/// What gathering has cost per frame since the last call.
pub struct Cost {
    /// Draw calls looked at, and the milliseconds that took (timed at one
    /// draw in sixteen); and at how many of them D3D11 had to be asked what
    /// was bound.
    pub draws: f64,
    pub draws_ms: f64,
    pub asked: f64,
    /// Buffer writes remembered, and the milliseconds that took.
    pub writes: f64,
    pub writes_ms: f64,
    /// World matrices read back from the GPU since the start, and how
    /// many looks at a draw had to wait for theirs since the last call.
    pub read_back: u64,
    pub waited: u64,
}

pub fn cost() -> Option<Cost> {
    let mut guard = scene();
    let scene = guard.as_mut()?;
    let frames = scene.frames.max(1) as f64;
    let cost = Cost {
        draws: scene.looked as f64 / frames,
        draws_ms: scene.spent.as_secs_f64() * 1000.0 / frames,
        asked: ASKED.swap(0, Ordering::Relaxed) as f64 / frames,
        writes: FOLLOWED.0.swap(0, Ordering::Relaxed) as f64 / frames,
        writes_ms: FOLLOWED.1.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames,
        read_back: scene.read_back_total,
        waited: std::mem::take(&mut scene.waited),
    };
    (scene.frames, scene.looked, scene.spent, scene.noted) = (0, 0, Duration::ZERO, (0, Duration::ZERO));
    Some(cost)
}

/// The models whose placements changed most from frame to frame since the
/// last call, most restless first: for finding what keeps a scene from
/// holding still. Kept only when dumps are on.
pub fn restless() -> Vec<String> {
    let mut guard = scene();
    let Some(scene) = guard.as_mut() else { return Vec::new() };
    let mut models: Vec<(u32, [u32; 3])> = scene.churn.drain().collect();
    models.sort_by_key(|(model, counts)| (std::cmp::Reverse(counts.iter().sum::<u32>()), *model));
    models
        .iter()
        .take(8)
        .map(|(model, [moved, seen, cast])| format!("{}: came or went {moved} times, changed for the camera {seen}, for shadows {cast}", model_name(*model)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mesh_s_batches_keep_the_light_map_system_they_share() {
        // A mesh drawn in three draws, all three in one system (g31318's
        // road and slabs, 2026-12-20); then another model is given part of
        // that place in the atlas, and the mesh's rects go.
        let mut scene = Scene::default();
        let here = [15000, 0, 25980];
        let rect = [0.0547, 0.0508, 0.0547, 0.0, 0.0];
        for (start, count) in [(1_515_477, 6717), (1_522_194, 21_444), (1_543_821, 2430)] {
            scene.note_light((7, 0, start, here), rect, count);
        }
        assert_eq!(scene.light_rects.len(), 3);
        // Another place of the same model in its own system: kept too.
        scene.note_light((7, 0, 1_515_477, [0, 0, 0]), [0.0547, 0.0508, 0.2, 0.0, 0.0], 6717);
        assert_eq!(scene.light_rects.len(), 4);
        scene.note_light((9, 0, 0, here), [0.02, 0.02, 0.06, 0.01, 0.0], 300);
        assert_eq!(scene.light_rects.len(), 2);
        assert!(scene.light_rects.keys().all(|key| key.0 == 9 || key.3 == [0, 0, 0]));
    }

    #[test]
    fn the_game_s_spot_lights_are_taken_as_the_renderer_wants_them() {
        // One for every mesh, ten metres' reach; one for another kind of
        // mesh alone; one with no colour; one for the first kind (as the
        // seven in the room inside the Factory are).
        let spot = |category: f32, colour: f32| -> [f32; 20] {
            [1.0, 2.0, 3.0, 0.9, 0.0, 0.0, 0.0, category, colour, colour * 0.5, 0.0, 8.0, 0.0, -1.0, 0.0, 0.0, 0.1, 1.5, 0.0, 0.0]
        };
        let floats: Vec<f32> = [spot(-1.0, 2.0), spot(3.0, 2.0), spot(-1.0, 0.0), spot(0.0, 2.0)].concat();
        let spots = game_spots(&floats);
        assert_eq!(spots.len(), 2);
        assert_eq!(spots[0], [1.0, 2.0, 3.0, 10.0, 0.0, -1.0, 0.0, 0.9, 2.0, 1.0, 0.0, 8.0, 0.1, 1.5, 0.0, 0.0]);
    }

    #[test]
    fn a_buffer_of_bones_may_be_longer_than_its_bones() {
        // Two bones in a buffer of 112 bytes, as the game was seen to draw
        // one: the row past them isn't a bone.
        let mut floats = vec![0.5f32; 28];
        assert_eq!(whole_bones(&floats).len(), 24);
        assert_eq!(whole_bones(&floats[..24]).len(), 24);
        assert_eq!(whole_bones(&floats[..8]).len(), 0);
        // Whatever isn't a number ends them.
        floats[13] = f32::NAN;
        assert_eq!(whole_bones(&floats).len(), 12);
        let desc = |bytes: u32, bind: u32| D3D11_BUFFER_DESC { ByteWidth: bytes, BindFlags: bind, ..Default::default() };
        let constant = D3D11_BIND_CONSTANT_BUFFER.0 as u32;
        assert!(may_place(&desc(112, constant)) && may_place(&desc(1328, constant)) && may_place(&desc(48, constant)) && may_place(&desc(FOLLOWED_BYTES, constant)));
        assert!(!may_place(&desc(32, constant)) && !may_place(&desc(FOLLOWED_BYTES + 16, constant)) && !may_place(&desc(112, 1)));
    }

    #[test]
    fn the_light_of_the_surroundings_is_taken_by_kind_of_draw() {
        let mut scene = Scene::default();
        let handed = |everywhere: f32, measured: f32, cubes: f32| -> [f32; AMBIENT_FLOATS] {
            let mut ambient = [0.0; AMBIENT_FLOATS];
            (ambient[0], ambient[4], ambient[8]) = (everywhere, everywhere, everywhere);
            (ambient[3], ambient[7], ambient[11]) = (1.0, 1.0, 1.0);
            (ambient[12], ambient[13], ambient[15]) = (measured, cubes, 1.0);
            ambient
        };
        // A wall (lit by the cube maps), then two characters (each lit by
        // its own measure), in whichever order.
        for order in [[0, 1, 2], [2, 0, 1], [1, 2, 0]] {
            for which in order {
                scene.note_ambient([handed(0.0, 0.0, 1.0), handed(0.2, 1.0, 0.0), handed(0.4, 1.0, 0.0)][which], (which, 0, 0, 0));
            }
            scene.make_ambient();
            let made = scene.ambient_made.expect("something lit was drawn");
            assert!((made[0] - 0.3).abs() < 1e-6 && (made[8] - 0.3).abs() < 1e-6, "the characters' numbers, averaged: {made:?}");
            assert_eq!((made[12], made[13]), (1.0, 1.0), "the characters by their measure, the scenery by the cube maps");
        }
        // A frame with scenery only: no measure, the cube maps as before.
        scene.note_ambient(handed(0.0, 0.0, 0.5), (0, 0, 0, 0));
        scene.make_ambient();
        let made = scene.ambient_made.unwrap();
        assert_eq!((made[0], made[12], made[13]), (0.0, 0.0, 0.5));
        // Characters only: the cube maps' share as last seen.
        // And a character keeps its own measure, for itself.
        scene.posed_by.insert((7, 8, 0, 30), 0);
        scene.posing.push(Posed { model: 3, part: (0, 0, 30), rows: [[0.0; 4]; 3].into(), seen: true, cast: false, ambient: None, surface: None, tint: None, glow: None });
        scene.note_ambient(handed(0.2, 1.0, 0.0), (7, 8, 0, 30));
        assert_eq!(scene.posing[0].ambient.map(|ambient| ambient[0]), Some(0.2));
        scene.make_ambient();
        assert_eq!(scene.ambient_made.unwrap()[13], 0.5);
        // Nothing lit at all (a loading screen): nothing.
        scene.make_ambient();
        assert_eq!(scene.ambient_made, None);
    }

    #[test]
    fn a_cube_map_that_leaps_is_taken_only_when_a_second_reading_agrees() {
        let cube = |grey: f32| -> Vec<u8> {
            // Half floats by hand: 1.0 is 0x3c00, 2.0 0x4000, 1.25 0x3d00, 1.0625 0x3c40.
            let bits: u16 = match grey {
                g if g == 0.0 => 0,
                g if g == 1.0 => 0x3c00,
                g if g == 1.0625 => 0x3c40,
                g if g == 1.25 => 0x3d00,
                g if g == 2.0 => 0x4000,
                _ => unreachable!(),
            };
            let mut texels = vec![0u8; na_render::CUBE_BYTES];
            let side = texels.len() / 6;
            for s in 0..6 {
                for c in 0..3 {
                    texels[(s + 1) * side - 8 + c * 2..][..2].copy_from_slice(&bits.to_le_bytes());
                }
            }
            texels
        };
        let (black, one, near_one, more, two) = (cube(0.0), cube(1.0), cube(1.0625), cube(1.25), cube(2.0));
        let judge = |held: Option<&Vec<u8>>, doubted: Option<&Vec<u8>>, read: &Vec<u8>| judge(held.map(Vec::as_slice), doubted.map(Vec::as_slice), read);
        assert_eq!(judge(Some(&one), None, &one), Verdict::Same);
        assert_eq!(judge(Some(&one), None, &more), Verdict::Taken, "a fifth brighter: taken as it comes");
        // Twice as bright in one reading: only when the next says so too.
        assert_eq!(judge(Some(&one), None, &two), Verdict::Doubted);
        assert_eq!(judge(Some(&one), Some(&two), &two), Verdict::Confirmed);
        assert_eq!(judge(Some(&one), Some(&two), &near_one), Verdict::Taken, "it was a moment's leap: the map held stands");
        // A map never read: its first reading is in doubt too.
        assert_eq!(judge(None, None, &one), Verdict::Doubted);
        assert_eq!(judge(None, Some(&one), &near_one), Verdict::Confirmed);
        assert_eq!(judge(None, Some(&one), &two), Verdict::Doubted);
        // Black is a map that isn't made: never taken, whatever is held.
        assert_eq!(judge(None, None, &black), Verdict::Empty);
        assert_eq!(judge(None, Some(&black), &black), Verdict::Empty);
        assert_eq!(judge(Some(&one), Some(&black), &black), Verdict::Empty);
    }

    #[test]
    fn near_cube_maps_are_read_oftener_than_far_ones() {
        let mut read = vec![0u32; 47];
        for turn in 0..76 {
            let which = cubes_in_turn(47, turn);
            assert!(which.len() <= CUBES_A_TURN);
            let mut once = which.clone();
            once.sort_unstable();
            once.dedup();
            assert_eq!(once.len(), which.len(), "no map twice in a turn");
            for at in which {
                read[at] += 1;
            }
        }
        assert_eq!(read[0], 76, "the nearest every turn");
        assert!(read[1..=CUBES_CLOSE].iter().all(|n| *n == 19), "the next few every fourth turn: {read:?}");
        assert!(read[1 + CUBES_CLOSE..].iter().all(|n| *n == 2), "the rest in turn: {read:?}");
        // A place with few maps: every one is still read, none twice a turn.
        assert_eq!(cubes_in_turn(1, 5), [0]);
        assert_eq!(cubes_in_turn(2, 5), [0, 1]);
        assert_eq!(cubes_in_turn(3, 5), [0, 1, 2]);
    }

    #[test]
    fn a_cube_maps_change_is_measured_by_its_smallest_level() {
        assert_eq!(half_float(0x3c00), 1.0);
        assert_eq!(half_float(0x4000), 2.0);
        assert_eq!(half_float(0x3800), 0.5);
        assert_eq!(half_float(0xc000), -2.0);
        assert_eq!(half_float(0), 0.0);
        // Six sides of 341 texels, eight bytes each: the last is the level
        // of one texel.
        let cube = |sides: [u16; 6]| -> Vec<u8> {
            let mut texels = vec![0u8; na_render::CUBE_BYTES];
            let side = texels.len() / 6;
            for (s, grey) in sides.iter().enumerate() {
                for c in 0..3 {
                    texels[(s + 1) * side - 8 + c * 2..][..2].copy_from_slice(&grey.to_le_bytes());
                }
            }
            texels
        };
        let (one, two) = (0x3c00, 0x4000);
        assert_eq!(cube_change(&cube([one; 6]), &cube([one; 6])), (0.0, 0.0));
        let (whole, side) = cube_change(&cube([one; 6]), &cube([two; 6]));
        assert!((whole - 0.5).abs() < 1e-3 && (side - 0.5).abs() < 1e-3, "{whole} {side}");
        // One side alone: little of the whole, half of the side.
        let (whole, side) = cube_change(&cube([one; 6]), &cube([two, one, one, one, one, one]));
        assert!((whole - 1.0 / 7.0).abs() < 1e-3 && (side - 0.5).abs() < 1e-3, "{whole} {side}");
    }

    #[test]
    fn cube_boxes_are_put_in_the_world_without_a_camera() {
        // A camera turned 40 degrees about the upright, at (10, 2, -5): one
        // box square to the world at (30, 0, 20), one turned a quarter
        // about the upright at the origin, and three more square ones.
        let (sin, cos) = 40f32.to_radians().sin_cos();
        // The camera's turn, world to view, by rows; the list's matrix for a
        // box square to the world is its transpose.
        let view = [[cos, 0.0, -sin], [0.0, 1.0, 0.0], [sin, 0.0, cos]];
        let eye = [10.0, 2.0, -5.0f32];
        let entry = |middle: [f32; 3], own: [[f32; 3]; 3], half: [f32; 3]| {
            let mut e = vec![middle[0], middle[1], middle[2], 1.0];
            for i in 0..3 {
                for j in 0..3 {
                    e.push((0..3).map(|k| own[i][k] * view[j][k]).sum());
                }
                e.push((0..3).map(|k| own[i][k] * (eye[k] - middle[k])).sum());
            }
            e.extend([0.0; 4]);
            e.extend([half[0], half[1], half[2], 0.0]);
            e
        };
        let square = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let quarter = [[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [-1.0, 0.0, 0.0]];
        let mut floats = entry([30.0, 0.0, 20.0], square, [5.0, 5.0, 5.0]);
        floats.extend(entry([0.0, 0.0, 0.0], quarter, [1.0, 2.0, 3.0]));
        for i in 0..3 {
            floats.extend(entry([100.0 * i as f32, 0.0, 0.0], square, [2.0; 3]));
        }
        floats.extend([0.0; 24]);
        let boxes = cube_boxes(&floats);
        assert_eq!(boxes.len(), 5);
        assert_eq!((boxes[0].index, boxes[0].at), (0, [300, 0, 200]));
        let near = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
        assert!(near(&boxes[0].rows, &[1.0, 0.0, 0.0, -30.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, -20.0]), "{:?}", boxes[0].rows);
        assert!(near(&boxes[1].rows, &[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0]), "{:?}", boxes[1].rows);
        // The camera is 15 m along x and 20 m along z outside the first.
        assert!((boxes[0].far - 25.0).abs() < 1e-2, "{}", boxes[0].far);
    }

    #[test]
    fn only_affine_matrices_place_models() {
        let mut matrix = [0f32; 16];
        assert!(!is_placement(&matrix), "a buffer never written to");
        for i in [0, 5, 10, 15] {
            matrix[i] = 1.0;
        }
        matrix[3] = 150.0;
        assert!(is_placement(&matrix));
        matrix[14] = -1.0;
        assert!(!is_placement(&matrix), "a projection");
        matrix[14] = 0.0;
        matrix[7] = f32::NAN;
        assert!(!is_placement(&matrix));
    }

    #[test]
    fn the_camera_is_a_perspective_looking_down_minus_z() {
        // 50 degrees up and down, 16:9, as the game's is.
        let f = 1.0 / (25f32.to_radians()).tan();
        let mut projection = [0f32; 16];
        (projection[0], projection[5], projection[10], projection[11], projection[14]) = (f * 9.0 / 16.0, f, -1.00001, -0.1, -1.0);
        assert!(is_perspective(&projection));
        let mut identity = [0f32; 16];
        for i in [0, 5, 10, 15] {
            identity[i] = 1.0;
        }
        assert!(!is_perspective(&identity), "the buffer the game's 2D drawing uses");
    }

    #[test]
    fn a_frame_s_draws_become_each_placement_s_parts() {
        let mut scene = Scene::default();
        let matrix = [1.0, 0.0, 0.0, 5.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let placed = |model| Placed { model, matrix, seen: Vec::new(), cast: Vec::new(), cast_in: 0, near: Vec::new(), instanced: false };
        scene.drawing.push(placed(7));
        let (first, pair) = (Known::One(0, 2, 7), (100, 200));
        // The depth pre-pass (which says nothing new), two shadow cascades,
        // then the lit pass.
        for pass in [Pass::Depth, Pass::Shadow, Pass::Shadow, Pass::Colour] {
            scene.drew(&first, pair, 300, 60, pass);
            scene.drew(&first, pair, 0, 120, pass);
        }
        scene.drew(&Known::One(0, 3, 7), (103, 200), 0, 9, Pass::Shadow);
        // A decal: in the lit pass only.
        scene.drew(&first, pair, 500, 12, Pass::Colour);
        // A second placement, which sorts before the first, and sways.
        scene.drawing.push(placed(3));
        scene.drew(&Known::One(1, 0, 3), (101, 201), 0, 30, Pass::Colour);
        scene.swayed(&Known::One(1, 0, 3), (101, 201), 0, 30, Some([0.5; 12]));
        scene.swayed(&Known::One(1, 0, 3), (101, 201), 0, 30, Some([0.5; 12]));
        // An instanced draw of both places at once, and a skinned draw.
        scene.drew(&Known::Many([0, 1].into(), 5, 7), (104, 204), 0, 6, Pass::Colour);
        let bones = Known::Bones(9, 1, [[1.0, 0.0, 0.0, 2.0]; 6].into());
        scene.drew(&bones, (105, 205), 12, 24, Pass::Depth);
        assert!(scene.posing.is_empty(), "the depth pre-pass notes nothing");
        scene.drew(&bones, (105, 205), 12, 24, Pass::Colour);
        scene.drew(&bones, (105, 205), 12, 24, Pass::Shadow);
        scene.pairs.insert(pair, first);
        scene.pairs.insert((101, 201), Known::One(1, 0, 3));
        scene.pairs.insert((104, 204), Known::Many([0, 1].into(), 5, 7));
        scene.pairs.insert((102, 202), Known::Nothing);
        scene.settle();
        assert!(scene.settled);
        assert_eq!(scene.generation, 1);
        assert_eq!(scene.placed.len(), 2);
        assert_eq!((scene.placed[0].model, scene.placed[1].model), (3, 7));
        assert_eq!(scene.placed[1].seen, [(2, 0, 120), (2, 300, 60), (2, 500, 12), (5, 0, 6)]);
        assert_eq!(scene.placed[1].cast, [(2, 0, 120), (2, 300, 60), (3, 0, 9)]);
        assert_eq!(scene.placed[0].seen, [(0, 0, 30), (5, 0, 6)]);
        // The sway went with its placement, noted once.
        assert_eq!(*scene.sways, [Sway { placed: [0].into(), part: (0, 0, 30), seeds: [0.5; 12] }]);
        // The buffers still lead to their placements.
        assert!(matches!(scene.pairs[&pair], Known::One(1, 2, 7)));
        assert!(matches!(scene.pairs[&(101, 201)], Known::One(0, 0, 3)));
        assert_eq!(scene.pairs[&pair].model(), Some(7));
        assert_eq!(scene.pairs[&(102, 202)].model(), None);
        assert!(matches!(&scene.pairs[&(104, 204)], Known::Many(slots, 5, 7) if **slots == [1, 0]));
        // One skinned draw, seen and casting.
        assert_eq!(scene.posed.len(), 1);
        assert_eq!((scene.posed[0].model, scene.posed[0].part, scene.posed[0].rows.len()), (9, (1, 12, 24), 6));
        assert!(scene.posed[0].seen && scene.posed[0].cast);
        // The same again changes nothing.
        scene.drawing = scene.placed.to_vec();
        scene.settle();
        assert_eq!(scene.generation, 1);
    }

    #[test]
    fn a_vertex_shader_s_bytecode_says_what_it_does() {
        assert_eq!(vertex_shader_kind(b"...SceneBuffer.g_View.g_Proj..."), 0);
        assert_eq!(vertex_shader_kind(b"..skinningBuffer.g_WorldArray..."), SKINNED);
        assert_eq!(vertex_shader_kind(b"..g_WorldInstancing..ParamBuffer.g_randSeed.g_randSeed2.."), INSTANCED | SWAYS);
        assert!(is_followed(64) && is_followed(48) && is_followed(3024) && is_followed(448) && is_followed(256));
        // A patch of grass with room for 189 plants, as the game was seen
        // to make one.
        assert!(is_followed(8192) && is_followed(10624) && is_followed(12096) && is_followed(16384));
        assert!(!is_followed(112) && !is_followed(16) && !is_followed(32768));
    }

}

#[cfg(test)]
mod fixed_cube_tests {
    use super::{bc1_block, half_bits};

    #[test]
    fn a_fixed_cube_map_decodes_as_its_colours() {
        assert_eq!(half_bits(1.0), 0x3c00);
        assert_eq!(half_bits(0.5), 0x3800);
        assert_eq!(half_bits(0.0), 0);
        // White and black ends, every texel the second (index 1), then the
        // first two rows the third (a third of the way).
        let mut block = [0xff, 0xff, 0x00, 0x00, 0x55, 0x55, 0x55, 0x55];
        assert!(bc1_block(&block, false).iter().all(|c| c.iter().all(|v| *v == 0.0)));
        block[4..8].copy_from_slice(&[0xaa, 0xaa, 0x55, 0x55]);
        let texels = bc1_block(&block, false);
        assert!((texels[0][1] - 2.0 / 3.0).abs() < 1e-6 && texels[15][0] == 0.0);
        // sRGB: a third of the way to white (index 3) is darker in light.
        let grey = bc1_block(&[0xff, 0xff, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff], true)[0][0];
        assert!((grey - 0.0908).abs() < 0.002, "{grey}");
    }
}
