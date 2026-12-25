//! One frame of the game, taken apart.
//!
//! The draw and dispatch methods of `ID3D11DeviceContext` are detoured. They
//! normally cost one atomic load each. When a trace is requested (a file
//! named `trace.request` in the dump folder), the next whole frame is
//! recorded as a list of passes, where a pass is a run of draws into one set
//! of render targets:
//!
//! * the targets and depth buffer: size, format, and a name (`T1`, `T2`, ...)
//!   that stays with the texture for the whole frame
//! * every vertex/pixel shader pair used, how often, and which earlier
//!   targets it samples, which is what links the passes into a pipeline
//! * the constant buffers bound on each pair's first draw
//! * every draw call: which model's geometry it draws (`scene`), with what
//!   arguments, and the contents of the buffer its world matrix is in
//!   (`draws.csv`)
//! * every write the game makes to a constant buffer: when in the frame, how
//!   (`Map` or `UpdateSubresource`), and what was written. That is how to
//!   find where a matrix comes from
//! * an image of every target as the pass left it
//!
//! Shaders are named from `shader_hashes.txt` in the pack (`na shader-hashes`):
//! each shader object is tagged with a hash of its bytecode when the game
//! creates it, the same way replaced textures are tagged.
//!
//! The result is `<dump>/trace_<frame>/frame.txt`, `constants.txt` and PNGs.
//! The game stalls for the seconds this takes, once.

use crate::config;
use crate::hook::Hook;
use crate::readback::{read_buffer, read_texture, viewable, Layout};
use crate::remake::Action;
use na_formats::identify::content_hash;
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::fmt::Write as _;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceChild, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Resource,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11UnorderedAccessView, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_DEPTH_STENCIL,
    D3D11_BIND_RENDER_TARGET, D3D11_MAPPED_SUBRESOURCE, D3D11_SUBRESOURCE_DATA,
    D3D11_BIND_UNORDERED_ACCESS, D3D11_BLEND_DESC, D3D11_BUFFER_DESC, D3D11_DEPTH_STENCIL_DESC, D3D11_RASTERIZER_DESC, D3D11_DEPTH_STENCIL_VIEW_DESC, D3D11_RENDER_TARGET_VIEW_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_TEXTURE2D_DESC, D3D11_UNORDERED_ACCESS_VIEW_DESC, D3D11_VIEWPORT,
};

// ID3D11Device vtable slots.
const SLOT_CREATE_BUFFER: usize = 3;
const SLOT_CREATE_VERTEX_SHADER: usize = 12;
const SLOT_CREATE_PIXEL_SHADER: usize = 15;
const SLOT_CREATE_COMPUTE_SHADER: usize = 18;
// ID3D11DeviceContext vtable slots.
const SLOT_VS_SET_CONSTANT_BUFFERS: usize = 7;
const SLOT_VS_SET_SHADER: usize = 11;
const SLOT_IA_SET_VERTEX_BUFFERS: usize = 18;
const SLOT_CLEAR_STATE: usize = 110;
const SLOT_DRAW_INDEXED: usize = 12;
const SLOT_DRAW: usize = 13;
const SLOT_MAP: usize = 14;
const SLOT_UNMAP: usize = 15;
const SLOT_UPDATE_SUBRESOURCE: usize = 48;
const SLOT_DRAW_INDEXED_INSTANCED: usize = 20;
const SLOT_DRAW_INSTANCED: usize = 21;
const SLOT_DRAW_INDEXED_INSTANCED_INDIRECT: usize = 39;
const SLOT_DRAW_INSTANCED_INDIRECT: usize = 40;
const SLOT_DISPATCH: usize = 41;
const SLOT_EXECUTE_COMMAND_LIST: usize = 58;

static CREATE_VERTEX_SHADER: Hook = Hook::new();
static CREATE_PIXEL_SHADER: Hook = Hook::new();
static CREATE_COMPUTE_SHADER: Hook = Hook::new();
static VS_SET_SHADER: Hook = Hook::new();
static VS_SET_CONSTANT_BUFFERS: Hook = Hook::new();
static IA_SET_VERTEX_BUFFERS: Hook = Hook::new();
static CLEAR_STATE: Hook = Hook::new();
static DRAW_INDEXED: Hook = Hook::new();
static DRAW: Hook = Hook::new();
static DRAW_INDEXED_INSTANCED: Hook = Hook::new();
static DRAW_INSTANCED: Hook = Hook::new();
static DRAW_INDEXED_INSTANCED_INDIRECT: Hook = Hook::new();
static DRAW_INSTANCED_INDIRECT: Hook = Hook::new();
static DISPATCH: Hook = Hook::new();
static EXECUTE_COMMAND_LIST: Hook = Hook::new();
static CREATE_BUFFER: Hook = Hook::new();
static MAP: Hook = Hook::new();
static UNMAP: Hook = Hook::new();
static UPDATE_SUBRESOURCE: Hook = Hook::new();

/// Constant buffers the game has created, counted by size in bytes.
static BUFFERS_CREATED: Mutex<BTreeMap<u32, u32>> = Mutex::new(BTreeMap::new());
use crate::scene::WORLD_SLOT;
/// Constant buffer writes of at most this many bytes are recorded whole.
const WRITE_BYTES: usize = 368;

/// Private-data key on shader objects: the hash of the bytecode they were
/// created from.
const SHADER_HASH: GUID = GUID::from_u128(0x6e615f62_7269_6467_655f_736861_646572);

/// A trace has been asked for and starts at the next frame boundary.
static ARMED: AtomicBool = AtomicBool::new(false);
/// A frame is being recorded: the draw hooks do their work.
static RECORDING: AtomicBool = AtomicBool::new(false);
static FRAME: AtomicU64 = AtomicU64::new(0);
static TRACE: Mutex<Option<Trace>> = Mutex::new(None);

/// Largest dimension a dumped image is shrunk to.
const IMAGE_WIDTH: u32 = 1280;
/// Constant buffers are dumped for this many shader pairs per pass.
const CONSTANTS_PER_PASS: usize = 6;

pub unsafe fn hook_device(device: *mut c_void) -> anyhow::Result<()> {
    let vtable = *(device as *const *const usize);
    CREATE_VERTEX_SHADER.attach(vtable.add(SLOT_CREATE_VERTEX_SHADER).read(), create_vertex_shader_hook as *const ())?;
    CREATE_PIXEL_SHADER.attach(vtable.add(SLOT_CREATE_PIXEL_SHADER).read(), create_pixel_shader_hook as *const ())?;
    CREATE_COMPUTE_SHADER.attach(vtable.add(SLOT_CREATE_COMPUTE_SHADER).read(), create_compute_shader_hook as *const ())?;
    CREATE_BUFFER.attach(vtable.add(SLOT_CREATE_BUFFER).read(), create_buffer_hook as *const ())?;
    Ok(())
}

pub unsafe fn hook_context(context: *mut c_void) -> anyhow::Result<()> {
    let vtable = *(context as *const *const usize);
    let slot = |n: usize| vtable.add(n).read();
    VS_SET_SHADER.attach(slot(SLOT_VS_SET_SHADER), vs_set_shader_hook as *const ())?;
    VS_SET_CONSTANT_BUFFERS.attach(slot(SLOT_VS_SET_CONSTANT_BUFFERS), vs_set_constant_buffers_hook as *const ())?;
    IA_SET_VERTEX_BUFFERS.attach(slot(SLOT_IA_SET_VERTEX_BUFFERS), ia_set_vertex_buffers_hook as *const ())?;
    CLEAR_STATE.attach(slot(SLOT_CLEAR_STATE), clear_state_hook as *const ())?;
    DRAW_INDEXED.attach(slot(SLOT_DRAW_INDEXED), draw_indexed_hook as *const ())?;
    DRAW.attach(slot(SLOT_DRAW), draw_hook as *const ())?;
    DRAW_INDEXED_INSTANCED.attach(slot(SLOT_DRAW_INDEXED_INSTANCED), draw_indexed_instanced_hook as *const ())?;
    DRAW_INSTANCED.attach(slot(SLOT_DRAW_INSTANCED), draw_instanced_hook as *const ())?;
    DRAW_INDEXED_INSTANCED_INDIRECT.attach(slot(SLOT_DRAW_INDEXED_INSTANCED_INDIRECT), draw_indexed_instanced_indirect_hook as *const ())?;
    DRAW_INSTANCED_INDIRECT.attach(slot(SLOT_DRAW_INSTANCED_INDIRECT), draw_instanced_indirect_hook as *const ())?;
    DISPATCH.attach(slot(SLOT_DISPATCH), dispatch_hook as *const ())?;
    EXECUTE_COMMAND_LIST.attach(slot(SLOT_EXECUTE_COMMAND_LIST), execute_command_list_hook as *const ())?;
    MAP.attach(slot(SLOT_MAP), map_hook as *const ())?;
    UNMAP.attach(slot(SLOT_UNMAP), unmap_hook as *const ())?;
    UPDATE_SUBRESOURCE.attach(slot(SLOT_UPDATE_SUBRESOURCE), update_subresource_hook as *const ())?;
    Ok(())
}

/// Asks for the next whole frame to be traced into a new folder under `dump`.
pub fn request(dump: &Path) {
    let dir = dump.join(format!("trace_{}", FRAME.load(Ordering::Relaxed)));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        log!("couldn't create {}: {e}", dir.display());
        return;
    }
    *TRACE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Trace::new(dir));
    ARMED.store(true, Ordering::SeqCst);
}

/// Called at every `Present`, before anything else: one frame ends here and
/// the next begins.
pub fn frame_boundary() {
    FRAME.fetch_add(1, Ordering::Relaxed);
    if RECORDING.swap(false, Ordering::SeqCst) {
        let trace = TRACE.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut trace) = trace {
            let finished = catch_unwind(AssertUnwindSafe(|| unsafe { trace.finish() }));
            match finished {
                Ok(Ok(summary)) => log!("frame trace written to {}: {summary}", trace.dir.display()),
                Ok(Err(e)) => log!("frame trace failed: {e:#}"),
                Err(_) => log!("panic while writing the frame trace"),
            }
        }
    } else if ARMED.swap(false, Ordering::SeqCst) {
        RECORDING.store(true, Ordering::SeqCst);
    }
}

fn shader_names() -> &'static HashMap<u64, String> {
    static NAMES: OnceLock<HashMap<u64, String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let text = config::pack_dir().and_then(|p| std::fs::read_to_string(p.join("shader_hashes.txt")).ok()).unwrap_or_default();
        text.lines().filter_map(|l| l.split_once(' ')).filter_map(|(h, name)| Some((u64::from_str_radix(h, 16).ok()?, name.to_owned()))).collect()
    })
}

/// Names for shaders that aren't the game's: our replacements.
static OUR_SHADERS: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());

fn shader_name(hash: Option<u64>) -> String {
    let Some(h) = hash else { return "-".to_owned() };
    if let Some(name) = shader_names().get(&h) {
        return name.clone();
    }
    let ours = OUR_SHADERS.lock().unwrap_or_else(|e| e.into_inner());
    ours.iter().find(|(hash, _)| *hash == h).map_or_else(|| format!("{h:016x}"), |(_, name)| name.clone())
}

fn format_name(format: i32) -> String {
    let name = match format {
        2 => "RGBA32F",
        9 | 10 => "RGBA16F",
        24 => "RGB10A2",
        26 => "RG11B10F",
        27..=29 => "RGBA8",
        34 => "RG16F",
        39 => "R32-typeless",
        40 => "D32F",
        41 => "R32F",
        44 => "R24G8-typeless",
        45 => "D24S8",
        46 => "R24-X8",
        49 => "RG8",
        53 => "R16-typeless",
        54 => "R16F",
        55 => "D16",
        56 => "R16",
        61 => "R8",
        65 => "A8",
        87 | 90 | 91 => "BGRA8",
        _ => "",
    };
    if name.is_empty() { format!("DXGI{format}") } else { format!("{name}({format})") }
}

/// A texture the frame renders to or reads from.
struct Target {
    label: String,
    desc: D3D11_TEXTURE2D_DESC,
}

/// One bound render target or depth buffer.
struct Bound {
    label: String,
    texture: ID3D11Texture2D,
    subresource: u32,
    view_format: i32,
}

#[derive(Default)]
struct ShaderUse {
    draws: u32,
    /// (slot, what's bound) for inputs that are themselves render targets or buffers.
    inputs: Vec<(u32, String)>,
    /// Bound textures that aren't render targets: material textures.
    other_textures: u32,
}

#[derive(Default)]
struct Pass {
    key: ([usize; 8], usize),
    colour: Vec<(usize, Bound)>,
    depth: Option<Bound>,
    viewport: (f32, f32),
    draws: u32,
    indirect: u32,
    elements: u64,
    /// (vertex shader hash, pixel shader hash) -> use.
    shaders: BTreeMap<(Option<u64>, Option<u64>), ShaderUse>,
    /// Compute passes: the shader, its thread groups, and what it writes.
    compute: Option<(Option<u64>, [u32; 3])>,
    /// Lines describing each dumped image.
    dumps: Vec<String>,
}

struct Trace {
    dir: PathBuf,
    context: Option<ID3D11DeviceContext>,
    device: Option<ID3D11Device>,
    targets: HashMap<usize, Target>,
    order: Vec<usize>,
    passes: Vec<Pass>,
    current: Option<Pass>,
    constants: String,
    /// Texture label -> (hash of its last dumped image, that image's file).
    dumped: HashMap<String, (u64, String)>,
    command_lists: u32,
    errors: Vec<String>,
    /// Constant buffers mapped and not yet unmapped: buffer -> (memory, bytes).
    mapped: HashMap<usize, (usize, u32)>,
    writes: Vec<BufferWrite>,
    draws: Vec<DrawRow>,
}

/// One draw call, for `draws.csv`.
struct DrawRow {
    pass: usize,
    /// Bytecode hashes of the vertex and pixel shaders.
    shaders: (Option<u64>, Option<u64>),
    call: Call,
    /// What the buffers in vertex slots 0 and 1 and the index buffer hold.
    tags: [Option<crate::scene::Tag>; 3],
    strides: [u32; 2],
    /// Byte offsets of the two vertex buffers and the index buffer.
    offsets: [u32; 3],
    index_format: i32,
    /// The vertex shader's constant buffer in [`WORLD_SLOT`]: its size, and
    /// its first sixteen floats.
    world_bytes: u32,
    world_floats: Vec<f32>,
    /// The output merger and rasterizer state: whether the first target is
    /// blended, with which source and destination factors, and its write
    /// mask; whether depth is tested, written, and by which comparison; the
    /// cull mode.
    blend: [u32; 4],
    depth: [u32; 3],
    cull: u32,
    /// Who made the draw in the end: 0 the game; 1 nobody (it is in the
    /// remake view's picture, or the view leaves it out); 2 the game, left
    /// of the split only; 3 the game, painted as something it still draws.
    who: u8,
}

/// One write to a constant buffer.
struct BufferWrite {
    /// The pass that was current, or had just ended, when it was made.
    pass: usize,
    /// Draws recorded before it in the frame.
    draw: u32,
    bytes: u32,
    how: &'static str,
    /// What was written, as floats, if the buffer is small enough to keep.
    floats: Vec<f32>,
}

// Used on the game's render thread only, under the TRACE mutex.
unsafe impl Send for Trace {}

impl Trace {
    fn new(dir: PathBuf) -> Trace {
        Trace {
            dir,
            context: None,
            device: None,
            targets: HashMap::new(),
            order: Vec::new(),
            passes: Vec::new(),
            current: None,
            constants: String::new(),
            dumped: HashMap::new(),
            command_lists: 0,
            errors: Vec::new(),
            mapped: HashMap::new(),
            writes: Vec::new(),
            draws: Vec::new(),
        }
    }

    /// The size of `resource` if it's a constant buffer.
    unsafe fn constant_buffer(resource: *mut c_void) -> Option<u32> {
        let buffer: ID3D11Buffer = ID3D11Resource::from_raw_borrowed(&resource)?.cast().ok()?;
        let mut desc = D3D11_BUFFER_DESC::default();
        buffer.GetDesc(&mut desc);
        (desc.BindFlags & D3D11_BIND_CONSTANT_BUFFER.0 as u32 != 0).then_some(desc.ByteWidth)
    }

    /// Records `bytes` of constant buffer contents at `data`.
    unsafe fn wrote(&mut self, data: *const c_void, bytes: u32, how: &'static str) {
        let floats = if bytes as usize <= WRITE_BYTES && !data.is_null() {
            std::slice::from_raw_parts(data as *const f32, bytes as usize / 4).to_vec()
        } else {
            Vec::new()
        };
        let draw = self.passes.iter().map(|p| p.draws).sum::<u32>() + self.current.as_ref().map_or(0, |p| p.draws);
        self.writes.push(BufferWrite { pass: self.passes.len(), draw, bytes, how, floats });
    }

    /// The frame-long name of `texture`, given on first sight.
    unsafe fn label(&mut self, texture: &ID3D11Texture2D) -> String {
        let key = texture.as_raw() as usize;
        if let Some(t) = self.targets.get(&key) {
            return t.label.clone();
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        let label = format!("T{}", self.targets.len() + 1);
        self.targets.insert(key, Target { label: label.clone(), desc });
        self.order.push(key);
        label
    }

    unsafe fn bound(&mut self, resource: windows::core::Result<ID3D11Resource>, mip: u32, slice: u32, view_format: i32) -> Option<Bound> {
        let texture: ID3D11Texture2D = resource.ok()?.cast().ok()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        let label = self.label(&texture);
        Some(Bound { label, texture, subresource: mip + slice * desc.MipLevels.max(1), view_format })
    }

    /// Makes the pass that the context's current render targets belong to
    /// the current one, closing the previous pass if the targets changed.
    unsafe fn enter_pass(&mut self, context: &ID3D11DeviceContext) {
        let mut views: [Option<ID3D11RenderTargetView>; 8] = Default::default();
        let mut depth_view: Option<ID3D11DepthStencilView> = None;
        context.OMGetRenderTargets(Some(&mut views), Some(&mut depth_view));
        let key = (std::array::from_fn(|i| views[i].as_ref().map_or(0, |v| v.as_raw() as usize)), depth_view.as_ref().map_or(0, |v| v.as_raw() as usize));
        if self.current.as_ref().is_some_and(|p| p.key == key && p.compute.is_none()) {
            return;
        }
        self.close_pass();
        let mut pass = Pass { key, ..Default::default() };
        for (i, view) in views.iter().enumerate() {
            let Some(view) = view else { continue };
            let mut desc = D3D11_RENDER_TARGET_VIEW_DESC::default();
            view.GetDesc(&mut desc);
            // Texture2D and Texture2DArray views start with the mip slice;
            // the array form follows it with the first slice.
            let (mip, slice) = match desc.ViewDimension.0 {
                4 => (desc.Anonymous.Texture2D.MipSlice, 0),
                5 => (desc.Anonymous.Texture2DArray.MipSlice, desc.Anonymous.Texture2DArray.FirstArraySlice),
                _ => (0, 0),
            };
            if let Some(bound) = self.bound(view.GetResource(), mip, slice, desc.Format.0) {
                pass.colour.push((i, bound));
            }
        }
        if let Some(view) = &depth_view {
            let mut desc = D3D11_DEPTH_STENCIL_VIEW_DESC::default();
            view.GetDesc(&mut desc);
            let (mip, slice) = match desc.ViewDimension.0 {
                3 => (desc.Anonymous.Texture2D.MipSlice, 0),
                4 => (desc.Anonymous.Texture2DArray.MipSlice, desc.Anonymous.Texture2DArray.FirstArraySlice),
                _ => (0, 0),
            };
            pass.depth = self.bound(view.GetResource(), mip, slice, desc.Format.0);
        }
        let mut count = 1u32;
        let mut viewport = [D3D11_VIEWPORT::default(); 1];
        context.RSGetViewports(&mut count, Some(viewport.as_mut_ptr()));
        pass.viewport = (viewport[0].Width, viewport[0].Height);
        self.current = Some(pass);
    }

    /// Describes the shader resources in `views`: render targets by name,
    /// buffers by size, and a count of everything else.
    unsafe fn inputs(&mut self, views: &[Option<ID3D11ShaderResourceView>]) -> (Vec<(u32, String)>, u32) {
        let mut inputs = Vec::new();
        let mut others = 0;
        for (slot, view) in views.iter().enumerate() {
            let Some(view) = view else { continue };
            let Ok(resource) = view.GetResource() else { continue };
            if let Ok(texture) = resource.cast::<ID3D11Texture2D>() {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                let produced = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_DEPTH_STENCIL.0 | D3D11_BIND_UNORDERED_ACCESS.0) as u32;
                if desc.BindFlags & produced != 0 {
                    let mut view_desc = D3D11_SHADER_RESOURCE_VIEW_DESC::default();
                    view.GetDesc(&mut view_desc);
                    inputs.push((slot as u32, format!("{}:{}", self.label(&texture), format_name(view_desc.Format.0))));
                } else {
                    others += 1;
                }
            } else if let Ok(buffer) = resource.cast::<ID3D11Buffer>() {
                let mut desc = D3D11_BUFFER_DESC::default();
                buffer.GetDesc(&mut desc);
                inputs.push((slot as u32, format!("buffer[{} x {}]", desc.ByteWidth / desc.StructureByteStride.max(1), desc.StructureByteStride)));
            } else {
                others += 1;
            }
        }
        (inputs, others)
    }

    unsafe fn dump_constants(&mut self, context: &ID3D11DeviceContext, pass: usize, stage: &str, shader: &str, buffers: &[Option<ID3D11Buffer>]) {
        let Some(device) = self.device.clone() else { return };
        for (slot, buffer) in buffers.iter().enumerate() {
            let Some(buffer) = buffer else { continue };
            match read_buffer(&device, context, buffer) {
                Ok(bytes) => {
                    let _ = writeln!(self.constants, "pass {pass} {stage} {shader} slot {slot}: {} bytes", bytes.len());
                    for (row, chunk) in bytes.chunks(16).take(96).enumerate() {
                        let floats: Vec<String> =
                            chunk.chunks_exact(4).map(|f| format!("{:>14.6}", f32::from_le_bytes([f[0], f[1], f[2], f[3]]))).collect();
                        let _ = writeln!(self.constants, "  {:>4}: {}", row * 16, floats.join(" "));
                    }
                }
                Err(e) => {
                    let _ = writeln!(self.constants, "pass {pass} {stage} {shader} slot {slot}: unreadable ({e:#})");
                }
            }
        }
    }

    /// Notes what one draw call draws: the geometry bound, as far as it was
    /// recognised, and the buffer the vertex shader takes its world matrix from.
    unsafe fn draw_row(&mut self, context: &ID3D11DeviceContext, call: Call, shaders: (Option<u64>, Option<u64>)) {
        let mut vertex_buffers: [Option<ID3D11Buffer>; 2] = Default::default();
        let (mut strides, mut offsets) = ([0u32; 2], [0u32; 2]);
        context.IAGetVertexBuffers(0, 2, Some(vertex_buffers.as_mut_ptr()), Some(strides.as_mut_ptr()), Some(offsets.as_mut_ptr()));
        let (mut index_buffer, mut index_format, mut index_offset) = (None, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(0), 0u32);
        context.IAGetIndexBuffer(Some(&mut index_buffer), Some(&mut index_format), Some(&mut index_offset));
        let tag = |buffer: &Option<ID3D11Buffer>| buffer.as_ref().and_then(|b| crate::scene::tag_of(b));
        let mut world: [Option<ID3D11Buffer>; 1] = Default::default();
        context.VSGetConstantBuffers(WORLD_SLOT, Some(&mut world));
        let (mut world_bytes, mut world_floats) = (0u32, Vec::new());
        if let (Some(buffer), Some(device)) = (&world[0], self.device.clone()) {
            let mut desc = D3D11_BUFFER_DESC::default();
            buffer.GetDesc(&mut desc);
            world_bytes = desc.ByteWidth;
            if let Ok(bytes) = read_buffer(&device, context, buffer) {
                world_floats = bytes.chunks_exact(4).take(16).map(|f| f32::from_le_bytes([f[0], f[1], f[2], f[3]])).collect();
            }
        }
        // Unset states are D3D11's defaults.
        let (mut blend, mut depth, mut cull) = ([0, 2, 1, 15], [1, 1, 2], 3);
        let mut state = None;
        context.OMGetBlendState(Some(&mut state), None, None);
        if let Some(state) = state {
            let mut desc = D3D11_BLEND_DESC::default();
            state.GetDesc(&mut desc);
            let target = desc.RenderTarget[0];
            blend = [target.BlendEnable.0 as u32, target.SrcBlend.0 as u32, target.DestBlend.0 as u32, target.RenderTargetWriteMask as u32];
        }
        let mut state = None;
        context.OMGetDepthStencilState(Some(&mut state), None);
        if let Some(state) = state {
            let mut desc = D3D11_DEPTH_STENCIL_DESC::default();
            state.GetDesc(&mut desc);
            depth = [desc.DepthEnable.0 as u32, desc.DepthWriteMask.0 as u32, desc.DepthFunc.0 as u32];
        }
        if let Ok(state) = context.RSGetState() {
            let mut desc = D3D11_RASTERIZER_DESC::default();
            state.GetDesc(&mut desc);
            cull = desc.CullMode.0 as u32;
        }
        self.draws.push(DrawRow {
            blend,
            depth,
            cull,
            who: 0,
            pass: self.passes.len(),
            shaders,
            call,
            tags: [tag(&vertex_buffers[0]), tag(&vertex_buffers[1]), tag(&index_buffer)],
            strides,
            offsets: [offsets[0], offsets[1], index_offset],
            index_format: index_format.0,
            world_bytes,
            world_floats,
        });
    }

    /// Says who made the draw call last recorded.
    fn made_by(&mut self, who: u8) {
        if let Some(draw) = self.draws.last_mut() {
            draw.who = who;
        }
    }

    /// Records one draw call, before it happens.
    unsafe fn draw(&mut self, context: &ID3D11DeviceContext, call: Call) {
        let (elements, indirect) = (call.count as u64 * call.instances.max(1) as u64, call.indirect);
        if self.context.is_none() {
            self.context = Some(context.clone());
            self.device = context.GetDevice().ok();
        }
        self.enter_pass(context);
        let (mut vertex, mut pixel) = (None, None);
        context.VSGetShader(&mut vertex, None, None);
        context.PSGetShader(&mut pixel, None, None);
        let pair = (vertex.as_ref().and_then(|s| shader_hash(s)), pixel.as_ref().and_then(|s| shader_hash(s)));
        let index = self.passes.len();
        let first_use = !self.current.as_ref().unwrap().shaders.contains_key(&pair);
        if first_use {
            let mut views: [Option<ID3D11ShaderResourceView>; 32] = Default::default();
            context.PSGetShaderResources(0, Some(&mut views));
            let (inputs, other_textures) = self.inputs(&views);
            if self.current.as_ref().unwrap().shaders.len() < CONSTANTS_PER_PASS {
                let mut buffers: [Option<ID3D11Buffer>; 14] = Default::default();
                context.VSGetConstantBuffers(0, Some(&mut buffers));
                self.dump_constants(context, index, "vs", &shader_name(pair.0), &buffers);
                let mut buffers: [Option<ID3D11Buffer>; 14] = Default::default();
                context.PSGetConstantBuffers(0, Some(&mut buffers));
                self.dump_constants(context, index, "ps", &shader_name(pair.1), &buffers);
            }
            self.current.as_mut().unwrap().shaders.insert(pair, ShaderUse { draws: 0, inputs, other_textures });
        }
        let pass = self.current.as_mut().unwrap();
        pass.draws += 1;
        pass.indirect += indirect as u32;
        pass.elements += elements;
        pass.shaders.get_mut(&pair).unwrap().draws += 1;
        self.draw_row(context, call, pair);
    }

    /// Records one compute dispatch, after it has happened, as a pass of its own.
    unsafe fn dispatch(&mut self, context: &ID3D11DeviceContext, groups: [u32; 3]) {
        if self.context.is_none() {
            self.context = Some(context.clone());
            self.device = context.GetDevice().ok();
        }
        self.close_pass();
        let mut shader = None;
        context.CSGetShader(&mut shader, None, None);
        let hash = shader.as_ref().and_then(|s| shader_hash(s));
        let mut pass = Pass { compute: Some((hash, groups)), ..Default::default() };
        let mut outputs: [Option<ID3D11UnorderedAccessView>; 8] = Default::default();
        context.CSGetUnorderedAccessViews(0, Some(&mut outputs));
        for (i, view) in outputs.iter().enumerate() {
            let Some(view) = view else { continue };
            let mut desc = D3D11_UNORDERED_ACCESS_VIEW_DESC::default();
            view.GetDesc(&mut desc);
            if let Some(bound) = self.bound(view.GetResource(), 0, 0, desc.Format.0) {
                pass.colour.push((i, bound));
            }
        }
        let mut views: [Option<ID3D11ShaderResourceView>; 32] = Default::default();
        context.CSGetShaderResources(0, Some(&mut views));
        let (inputs, other_textures) = self.inputs(&views);
        let mut buffers: [Option<ID3D11Buffer>; 14] = Default::default();
        context.CSGetConstantBuffers(0, Some(&mut buffers));
        self.dump_constants(context, self.passes.len(), "cs", &shader_name(hash), &buffers);
        pass.shaders.insert((None, hash), ShaderUse { draws: 1, inputs, other_textures });
        self.current = Some(pass);
        self.close_pass();
    }

    /// Ends the current pass: its targets are read back and saved as they
    /// stand, and it joins the list.
    unsafe fn close_pass(&mut self) {
        let Some(mut pass) = self.current.take() else { return };
        let index = self.passes.len();
        let (Some(device), Some(context)) = (self.device.clone(), self.context.clone()) else {
            self.passes.push(pass);
            return;
        };
        let bound: Vec<(String, &Bound)> =
            pass.colour.iter().map(|(i, b)| (format!("rt{i}"), b)).chain(pass.depth.iter().map(|b| ("depth".to_owned(), b))).collect();
        let mut dumps = Vec::new();
        for (slot, target) in bound {
            let line = match read_texture(&device, &context, &target.texture, target.subresource, target.view_format).map(|p| (viewable(&p, IMAGE_WIDTH), p)) {
                Ok((Some(view), pixels)) => {
                    let ranges: Vec<String> = view.ranges.iter().map(|(lo, hi, mean)| format!("{lo:.4}..{hi:.4} (mean {mean:.4})")).collect();
                    let hash = content_hash(&view.colour) ^ view.alpha.as_deref().map_or(0, content_hash);
                    let file = match self.dumped.get(&target.label) {
                        Some((seen, file)) if *seen == hash => format!("unchanged since {file}"),
                        _ => {
                            let file = format!("p{index:03}_{slot}_{}.png", target.label);
                            if let Err(e) = image::save_buffer(self.dir.join(&file), &view.colour, view.width, view.height, image::ColorType::Rgba8) {
                                self.errors.push(format!("{file}: {e}"));
                            }
                            if let Some(alpha) = &view.alpha {
                                let _ = image::save_buffer(
                                    self.dir.join(file.replace(".png", "_a.png")),
                                    alpha,
                                    view.width,
                                    view.height,
                                    image::ColorType::Rgba8,
                                );
                            }
                            self.dumped.insert(target.label.clone(), (hash, file.clone()));
                            file
                        }
                    };
                    let layout = Layout::of(pixels.format).map_or(String::new(), |l| format!("{l:?}"));
                    format!("{slot} {}: {file} ({}; {layout} channels {})", target.label, view.note, ranges.join(", "))
                }
                Ok((None, _)) => format!("{slot} {}: not viewable", target.label),
                Err(e) => format!("{slot} {}: not read ({e:#})", target.label),
            };
            dumps.push(line);
        }
        pass.dumps = dumps;
        self.passes.push(pass);
    }

    /// Closes the last pass and writes the trace out. Returns a one-line summary.
    unsafe fn finish(&mut self) -> anyhow::Result<String> {
        self.close_pass();
        let mut out = String::new();
        let draws: u32 = self.passes.iter().map(|p| p.draws).sum();
        let compute = self.passes.iter().filter(|p| p.compute.is_some()).count();
        let summary = format!("{} passes ({compute} compute), {draws} draws, {} textures rendered to or read back", self.passes.len(), self.order.len());
        writeln!(out, "frame {}: {summary}", FRAME.load(Ordering::Relaxed))?;
        if self.command_lists > 0 {
            writeln!(out, "{} command lists were executed: draws recorded on deferred contexts aren't in this trace", self.command_lists)?;
        }
        writeln!(out, "\ntextures (bind: R render target, D depth, U unordered access, S shader resource):")?;
        for key in &self.order {
            let t = &self.targets[key];
            let d = &t.desc;
            let bind: String = [(D3D11_BIND_RENDER_TARGET.0, 'R'), (D3D11_BIND_DEPTH_STENCIL.0, 'D'), (D3D11_BIND_UNORDERED_ACCESS.0, 'U'), (8, 'S')]
                .iter()
                .filter(|(bit, _)| d.BindFlags & *bit as u32 != 0)
                .map(|(_, c)| *c)
                .collect();
            let extra = [
                (d.MipLevels > 1).then(|| format!("{} mips", d.MipLevels)),
                (d.ArraySize > 1).then(|| format!("{} layers", d.ArraySize)),
                (d.SampleDesc.Count > 1).then(|| format!("{}x MSAA", d.SampleDesc.Count)),
            ];
            let extra: Vec<String> = extra.into_iter().flatten().collect();
            writeln!(out, "  {:<5} {:>5}x{:<5} {:<20} {bind:<4} {}", t.label, d.Width, d.Height, format_name(d.Format.0), extra.join(", "))?;
        }
        for (index, pass) in self.passes.iter().enumerate() {
            writeln!(out)?;
            let describe = |b: &Bound| format!("{}:{}", b.label, format_name(b.view_format));
            if let Some((shader, groups)) = pass.compute {
                writeln!(out, "pass {index}: compute {} [{} x {} x {} groups]", shader_name(shader), groups[0], groups[1], groups[2])?;
                let outputs: Vec<String> = pass.colour.iter().map(|(i, b)| format!("u{i}={}", describe(b))).collect();
                writeln!(out, "  writes: {}", outputs.join("  "))?;
            } else {
                let targets: Vec<String> = pass.colour.iter().map(|(i, b)| format!("rt{i}={}", describe(b))).collect();
                writeln!(
                    out,
                    "pass {index}: {} draws{}, {} vertices or indices, viewport {}x{}",
                    pass.draws,
                    if pass.indirect > 0 { format!(" ({} indirect)", pass.indirect) } else { String::new() },
                    pass.elements,
                    pass.viewport.0,
                    pass.viewport.1
                )?;
                writeln!(out, "  targets: {}  depth={}", targets.join("  "), pass.depth.as_ref().map_or("-".to_owned(), describe))?;
            }
            for ((vertex, pixel), used) in &pass.shaders {
                let reads: Vec<String> = used.inputs.iter().map(|(slot, what)| format!("t{slot}={what}")).collect();
                let name = if pass.compute.is_some() { String::new() } else { format!("{} / {} x{}", shader_name(*vertex), shader_name(*pixel), used.draws) };
                writeln!(out, "  {name}  reads: {} (+{} other textures)", if reads.is_empty() { "-".to_owned() } else { reads.join(" ") }, used.other_textures)?;
            }
            for dump in &pass.dumps {
                writeln!(out, "  -> {dump}")?;
            }
        }
        for error in &self.errors {
            writeln!(out, "error: {error}")?;
        }
        std::fs::write(self.dir.join("frame.txt"), out)?;

        // Constant buffer writes: a summary by size, then each one.
        let mut buffers = String::new();
        let created = BUFFERS_CREATED.lock().unwrap_or_else(|e| e.into_inner());
        let list: Vec<String> = created.iter().map(|(bytes, count)| format!("{count} x {bytes} B")).collect();
        writeln!(buffers, "constant buffers created since the game started: {}", list.join(", "))?;
        let mut by_size: BTreeMap<(u32, &str), u32> = BTreeMap::new();
        for w in &self.writes {
            *by_size.entry((w.bytes, w.how)).or_default() += 1;
        }
        let list: Vec<String> = by_size.iter().map(|((bytes, how), count)| format!("{count} x {bytes} B by {how}")).collect();
        writeln!(buffers, "writes in this frame: {}\n", list.join(", "))?;
        for w in &self.writes {
            // A leading 4x4 that looks like a transform says the most: its
            // scale along x, and where it sends the origin.
            let head = match w.floats.get(..16) {
                Some(m) => {
                    let scale = (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt();
                    format!("first row |{scale:.6}| ({:.6} {:.6} {:.6} {:.4}), last row ({} {} {} {})", m[0], m[1], m[2], m[3], m[12], m[13], m[14], m[15])
                }
                None => w.floats.iter().map(|f| format!("{f:.5}")).collect::<Vec<_>>().join(" "),
            };
            writeln!(buffers, "after draw {:>4} (pass {:>2}): {:>4} B by {:<6} {head}", w.draw, w.pass, w.bytes, w.how)?;
            if w.bytes == 368 {
                for cascade in 0..4 {
                    let m = &w.floats[28 + 16 * cascade..44 + 16 * cascade];
                    writeln!(buffers, "        matrix {cascade} at byte {}: |{:.6}| x {:.5} y {:.5}", 112 + 64 * cascade, (m[0] * m[0] + m[1] * m[1] + m[2] * m[2]).sqrt(), m[3], m[7])?;
                }
            }
        }
        std::fs::write(self.dir.join("buffers.txt"), buffers)?;

        // Every draw call.
        let mut csv = String::from(
            "pass,vs,ps,indexed,count,start,base_vertex,instances,indirect,model,group,sharing,extra_ok,index_ok,stride0,stride1,offset0,offset1,index_offset,index_format,world_bytes,world,blend,src,dst,write_mask,ztest,zwrite,zfunc,cull,who\n",
        );
        for d in &self.draws {
            let [vertices, extra, indices] = d.tags;
            // The other two buffers belong with the first if they hold the same group's streams.
            let same = |other: Option<crate::scene::Tag>, stream: u8| match (vertices, other) {
                (Some(v), Some(o)) => ((o.model, o.group, o.stream) == (v.model, v.group, stream)) as u8,
                _ => 0,
            };
            let floats: Vec<String> = d.world_floats.iter().map(|f| format!("{f}")).collect();
            writeln!(
                csv,
                "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                d.pass,
                shader_name(d.shaders.0),
                shader_name(d.shaders.1),
                d.call.indexed as u8,
                d.call.count,
                d.call.start,
                d.call.base_vertex,
                d.call.instances,
                d.call.indirect as u8,
                vertices.map(|t| crate::scene::model_name(t.model)).unwrap_or_default(),
                vertices.map(|t| t.group.to_string()).unwrap_or_default(),
                vertices.map_or(0, |t| t.sharing),
                same(extra, 1),
                same(indices, 2),
                d.strides[0],
                d.strides[1],
                d.offsets[0],
                d.offsets[1],
                d.offsets[2],
                d.index_format,
                d.world_bytes,
                floats.join(" "),
                d.blend[0],
                d.blend[1],
                d.blend[2],
                d.blend[3],
                d.depth[0],
                d.depth[1],
                d.depth[2],
                d.cull,
                d.who,
            )?;
        }
        std::fs::write(self.dir.join("draws.csv"), csv)?;
        std::fs::write(self.dir.join("constants.txt"), &self.constants)?;
        Ok(summary)
    }
}

/// The bytecode hash a shader object was tagged with when it was created.
unsafe fn shader_hash<T: Interface>(shader: &T) -> Option<u64> {
    let child: ID3D11DeviceChild = shader.cast().ok()?;
    let (mut hash, mut size) = (0u64, 8u32);
    child.GetPrivateData(&SHADER_HASH, &mut size, Some(&mut hash as *mut u64 as *mut c_void)).ok()?;
    (size == 8).then_some(hash)
}

/// The names of the vertex and pixel shaders bound now, as far as they are
/// known (a hash for one that isn't in the pack's list, nothing for none).
pub unsafe fn bound_shaders(context: *mut c_void) -> (String, String) {
    let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&context) else { return Default::default() };
    let (mut vertex, mut pixel) = (None, None);
    context.VSGetShader(&mut vertex, None, None);
    context.PSGetShader(&mut pixel, None, None);
    (shader_name(vertex.as_ref().and_then(|shader| shader_hash(shader))), shader_name(pixel.as_ref().and_then(|shader| shader_hash(shader))))
}

/// Whether the pixel shader bound now is one of the game's lit materials
/// (`ps_fp_*`), the shaders of scene geometry: not an effect's (a Pod's
/// bullets are drawn with `PS_BASE_*` from no model, 2026-10-26).
pub unsafe fn bound_pixel_shades_scenery(context: *mut c_void) -> bool {
    let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&context) else { return true };
    let mut pixel = None;
    context.PSGetShader(&mut pixel, None, None);
    let Some(hash) = pixel.as_ref().and_then(|shader| shader_hash(shader)) else { return true };
    static KNOWN: Mutex<Option<HashMap<u64, bool>>> = Mutex::new(None);
    *KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).entry(hash).or_insert_with(|| {
        // A shader the pack doesn't name may be anything: count it.
        shader_names().get(&hash).is_none_or(|name| name.starts_with("ps_fp_"))
    })
}

type CreateShaderFn = unsafe extern "system" fn(*mut c_void, *const c_void, usize, *mut c_void, *mut *mut c_void) -> HRESULT;

/// The un-hooked `ID3D11Device::CreatePixelShader`.
pub fn create_pixel_shader() -> usize {
    CREATE_PIXEL_SHADER.original()
}

/// Gives one of our own shaders a name for traces to print.
pub unsafe fn name_ours(shader: *mut c_void, hash: u64, name: String) {
    tag_shader(shader, hash);
    OUR_SHADERS.lock().unwrap_or_else(|e| e.into_inner()).push((hash, name));
}

unsafe fn tag_shader(shader: *mut c_void, hash: u64) {
    if let Some(child) = ID3D11DeviceChild::from_raw_borrowed(&shader) {
        let _ = child.SetPrivateData(&SHADER_HASH, 8, Some(&hash as *const u64 as *const c_void));
    }
}

/// Creates the shader, then tags the new object with its bytecode's hash.
/// For a pixel shader the pack replaces, ours is created alongside.
unsafe fn create_shader(hook: &Hook, this: *mut c_void, bytecode: *const c_void, length: usize, linkage: *mut c_void, shader: *mut *mut c_void) -> HRESULT {
    let original: CreateShaderFn = std::mem::transmute(hook.original());
    let result = original(this, bytecode, length, linkage, shader);
    if result.is_ok() && !shader.is_null() && !(*shader).is_null() && !bytecode.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let hash = content_hash(std::slice::from_raw_parts(bytecode as *const u8, length));
            tag_shader(*shader, hash);
            if std::ptr::eq(hook, &CREATE_PIXEL_SHADER) {
                // (A shader that reads the game's light maps names their
                // buffer in its reflection.)
                let light_mapped = std::slice::from_raw_parts(bytecode as *const u8, length).windows(9).any(|name| name == b"RntBuffer");
                crate::shaders::created(this, *shader, hash, light_mapped);
            }
            if std::ptr::eq(hook, &CREATE_VERTEX_SHADER) {
                crate::scene::vertex_shader_created(*shader, std::slice::from_raw_parts(bytecode as *const u8, length));
            }
        }));
    }
    result
}

unsafe extern "system" fn create_vertex_shader_hook(this: *mut c_void, bytecode: *const c_void, length: usize, linkage: *mut c_void, shader: *mut *mut c_void) -> HRESULT {
    create_shader(&CREATE_VERTEX_SHADER, this, bytecode, length, linkage, shader)
}

unsafe extern "system" fn create_pixel_shader_hook(this: *mut c_void, bytecode: *const c_void, length: usize, linkage: *mut c_void, shader: *mut *mut c_void) -> HRESULT {
    create_shader(&CREATE_PIXEL_SHADER, this, bytecode, length, linkage, shader)
}

unsafe extern "system" fn create_compute_shader_hook(this: *mut c_void, bytecode: *const c_void, length: usize, linkage: *mut c_void, shader: *mut *mut c_void) -> HRESULT {
    create_shader(&CREATE_COMPUTE_SHADER, this, bytecode, length, linkage, shader)
}

thread_local! {
    /// True while this thread is inside the trace's own work. The trace reads
    /// textures and buffers back with `Map`, which is one of the calls it
    /// records, and it mustn't record itself (or wait on its own lock).
    static TRACING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Runs `record` on the trace in progress. A panic ends the trace.
unsafe fn recording(this: *mut c_void, record: impl FnOnce(&mut Trace, &ID3D11DeviceContext)) {
    if TRACING.replace(true) {
        return;
    }
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&this) else { return };
        if let Some(trace) = TRACE.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            record(trace, context);
        }
    }));
    TRACING.set(false);
    if outcome.is_err() {
        RECORDING.store(false, Ordering::SeqCst);
        log!("panic while recording a draw: the frame trace is abandoned");
    }
}

unsafe extern "system" fn create_buffer_hook(this: *mut c_void, desc: *const D3D11_BUFFER_DESC, initial: *const c_void, buffer: *mut *mut c_void) -> HRESULT {
    if let Some(desc) = desc.as_ref() {
        if desc.BindFlags & D3D11_BIND_CONSTANT_BUFFER.0 as u32 != 0 && !buffer.is_null() {
            *BUFFERS_CREATED.lock().unwrap_or_else(|e| e.into_inner()).entry(desc.ByteWidth).or_default() += 1;
        }
    }
    let original: unsafe extern "system" fn(*mut c_void, *const D3D11_BUFFER_DESC, *const c_void, *mut *mut c_void) -> HRESULT =
        std::mem::transmute(CREATE_BUFFER.original());
    let result = original(this, desc, initial, buffer);
    if result.is_ok() && !desc.is_null() && !buffer.is_null() && !(*buffer).is_null() {
        crate::shadows::buffer_created(&*desc, *buffer);
        crate::scene::buffer_created(&*desc, initial as *const D3D11_SUBRESOURCE_DATA, *buffer);
        crate::scene::constants_created(&*desc, initial as *const D3D11_SUBRESOURCE_DATA, *buffer);
    }
    result
}

unsafe extern "system" fn map_hook(this: *mut c_void, resource: *mut c_void, subresource: u32, map_type: i32, flags: u32, mapped: *mut D3D11_MAPPED_SUBRESOURCE) -> HRESULT {
    let original: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, i32, u32, *mut D3D11_MAPPED_SUBRESOURCE) -> HRESULT =
        std::mem::transmute(MAP.original());
    let result = original(this, resource, subresource, map_type, flags, mapped);
    if result.is_ok() && !mapped.is_null() {
        if crate::shadows::is_shadow_buffer(resource) {
            crate::shadows::mapped((*mapped).pData as usize);
        }
        crate::scene::mapped(resource, (*mapped).pData);
    }
    if RECORDING.load(Ordering::Relaxed) && result.is_ok() && !mapped.is_null() {
        let memory = (*mapped).pData as usize;
        recording(this, |t, _| {
            if let Some(bytes) = Trace::constant_buffer(resource) {
                t.mapped.insert(resource as usize, (memory, bytes));
            }
        });
    }
    result
}

unsafe extern "system" fn unmap_hook(this: *mut c_void, resource: *mut c_void, subresource: u32) {
    // Before the trace looks: it should record what the shaders will see.
    if crate::shadows::is_shadow_buffer(resource) {
        crate::shadows::unmapping();
    }
    crate::scene::unmapping(resource);
    if RECORDING.load(Ordering::Relaxed) {
        recording(this, |t, _| {
            if let Some((memory, bytes)) = t.mapped.remove(&(resource as usize)) {
                t.wrote(memory as *const c_void, bytes, "map");
            }
        });
    }
    let original: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) = std::mem::transmute(UNMAP.original());
    original(this, resource, subresource)
}

unsafe extern "system" fn update_subresource_hook(this: *mut c_void, resource: *mut c_void, subresource: u32, region: *const c_void, data: *const c_void, row_pitch: u32, depth_pitch: u32) {
    if region.is_null() {
        crate::scene::updated(resource, data);
    }
    if RECORDING.load(Ordering::Relaxed) {
        recording(this, |t, _| {
            if let Some(bytes) = Trace::constant_buffer(resource) {
                t.wrote(data, bytes, "update");
            }
        });
    }
    let original: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *const c_void, *const c_void, u32, u32) = std::mem::transmute(UPDATE_SUBRESOURCE.original());
    original(this, resource, subresource, region, data, row_pitch, depth_pitch)
}

/// A draw call's arguments.
#[derive(Clone, Copy, Default)]
pub struct Call {
    pub indexed: bool,
    /// Indices or vertices per instance.
    pub count: u32,
    /// The first index, or the first vertex of a non-indexed draw.
    pub start: u32,
    pub base_vertex: i32,
    /// 0 for a draw that isn't instanced.
    pub instances: u32,
    pub indirect: bool,
}

/// Makes `draw` as the game asked for it, and once more into our shadow
/// cascade if the game is drawing the cascade ours is taken from.
#[inline]
unsafe fn drawn(this: *mut c_void, call: Call, draw: impl Fn()) {
    if RECORDING.load(Ordering::Relaxed) {
        recording(this, |t, c| t.draw(c, call));
    }
    // The HUD, while a mod has it hidden (hud.rs).
    if crate::hud::leaves_out(crate::shaders::watched()) {
        return;
    }
    // With the remake view on, what the game draws of the scene may be in
    // our picture instead, and some of its draws mark where the frame is.
    let mut action = Action::Game;
    if crate::remake::on() && !crate::bridge::putting() {
        let watched = crate::shaders::watched();
        if watched != 0 && crate::remake::watches(watched) && crate::remake::watched(this, watched) {
            if RECORDING.load(Ordering::Relaxed) {
                recording(this, |t, _| t.made_by(1));
            }
            return;
        }
        // The game's water, known by its shader and its vertex buffer
        // (it comes in a pass the scene doesn't follow, in vertex groups
        // the scene may never have seen drawn).
        // (The scene looks at it too, for where it is: see `water_late`.)
        let water = (call.indexed && !call.indirect && crate::remake::water_shader(watched))
            .then(|| {
                if crate::scene::gathering() {
                    crate::scene::draw(this, call.start, call.count, call.instances);
                }
                crate::remake::water(this, call.start, call.count)
            })
            .flatten();
        if let Some(taken) = water {
            action = taken;
        } else if call.indexed && !call.indirect && crate::scene::gathering() {
            action = match crate::scene::draw(this, call.start, call.count, call.instances) {
                Some(model) => crate::remake::decide(this, model, call.start, call.count),
                None => crate::remake::unknown(this),
            };
        }
    }
    if action != Action::Game && RECORDING.load(Ordering::Relaxed) {
        recording(this, |t, _| {
            t.made_by(match action {
                Action::Skip => 1,
                Action::Left => 2,
                _ => 3,
            })
        });
    }
    if action != Action::Skip {
        crate::textures::drawing();
    }
    match action {
        Action::Game => draw(),
        Action::Skip => {}
        Action::Left => crate::remake::left_of_split(this, &draw),
        Action::Marked => crate::remake::marked(this, &draw),
    }
    if crate::shadows::duplicating() {
        crate::shadows::duplicate(this, || {
            if RECORDING.load(Ordering::Relaxed) {
                recording(this, |t, c| t.draw(c, call));
            }
            draw()
        });
    }
}

/// What a vertex shader does with a model (skins it, sways it, draws it
/// many times) decides how the scene reads the draws made with it.
unsafe extern "system" fn vs_set_shader_hook(this: *mut c_void, shader: *mut c_void, instances: *const *mut c_void, count: u32) {
    if crate::scene::gathering() {
        crate::scene::vertex_shader_bound(shader);
    }
    let original: unsafe extern "system" fn(*mut c_void, *mut c_void, *const *mut c_void, u32) = std::mem::transmute(VS_SET_SHADER.original());
    original(this, shader, instances, count)
}

/// The scene looks at what is bound at every draw call; following the
/// game's own bind calls saves asking D3D11 each time.
unsafe extern "system" fn vs_set_constant_buffers_hook(this: *mut c_void, start: u32, count: u32, buffers: *const *mut c_void) {
    if crate::scene::gathering() {
        crate::scene::vertex_constants_bound(this, start, count, buffers);
    }
    let original: unsafe extern "system" fn(*mut c_void, u32, u32, *const *mut c_void) = std::mem::transmute(VS_SET_CONSTANT_BUFFERS.original());
    original(this, start, count, buffers)
}

unsafe extern "system" fn ia_set_vertex_buffers_hook(this: *mut c_void, start: u32, count: u32, buffers: *const *mut c_void, strides: *const u32, offsets: *const u32) {
    if crate::scene::gathering() {
        crate::scene::vertex_buffers_bound(this, start, count, buffers);
    }
    let original: unsafe extern "system" fn(*mut c_void, u32, u32, *const *mut c_void, *const u32, *const u32) =
        std::mem::transmute(IA_SET_VERTEX_BUFFERS.original());
    original(this, start, count, buffers, strides, offsets)
}

unsafe extern "system" fn clear_state_hook(this: *mut c_void) {
    crate::scene::bindings_lost();
    crate::textures::bindings_lost();
    let original: unsafe extern "system" fn(*mut c_void) = std::mem::transmute(CLEAR_STATE.original());
    original(this)
}

unsafe extern "system" fn draw_indexed_hook(this: *mut c_void, index_count: u32, start_index: u32, base_vertex: i32) {
    let original: unsafe extern "system" fn(*mut c_void, u32, u32, i32) = std::mem::transmute(DRAW_INDEXED.original());
    let call = Call { indexed: true, count: index_count, start: start_index, base_vertex, ..Default::default() };
    drawn(this, call, || original(this, index_count, start_index, base_vertex))
}

unsafe extern "system" fn draw_hook(this: *mut c_void, vertex_count: u32, start_vertex: u32) {
    let original: unsafe extern "system" fn(*mut c_void, u32, u32) = std::mem::transmute(DRAW.original());
    let call = Call { count: vertex_count, start: start_vertex, ..Default::default() };
    let game_draw = || drawn(this, call, || original(this, vertex_count, start_vertex));
    // Full-screen passes are plain draws. One made with a shader the bridge
    // replaces is measured; one it watches for may get passes of ours first,
    // each of which is this same draw made again, through this hook, with
    // our shader bound (so a trace records them, in the order they happen).
    let watched = crate::shaders::watched();
    if watched != 0 && !crate::remake::watches(watched) && !crate::hud::watches(watched) && !crate::bridge::putting() {
        return crate::ao::draw(this, watched, game_draw, &|| draw_hook(this, vertex_count, start_vertex));
    }
    game_draw()
}

unsafe extern "system" fn draw_indexed_instanced_hook(this: *mut c_void, index_count: u32, instances: u32, start_index: u32, base_vertex: i32, start_instance: u32) {
    let original: unsafe extern "system" fn(*mut c_void, u32, u32, u32, i32, u32) = std::mem::transmute(DRAW_INDEXED_INSTANCED.original());
    let call = Call { indexed: true, count: index_count, start: start_index, base_vertex, instances, ..Default::default() };
    drawn(this, call, || original(this, index_count, instances, start_index, base_vertex, start_instance))
}

unsafe extern "system" fn draw_instanced_hook(this: *mut c_void, vertex_count: u32, instances: u32, start_vertex: u32, start_instance: u32) {
    let original: unsafe extern "system" fn(*mut c_void, u32, u32, u32, u32) = std::mem::transmute(DRAW_INSTANCED.original());
    let call = Call { count: vertex_count, start: start_vertex, instances, ..Default::default() };
    drawn(this, call, || original(this, vertex_count, instances, start_vertex, start_instance))
}

unsafe extern "system" fn draw_indexed_instanced_indirect_hook(this: *mut c_void, arguments: *mut c_void, offset: u32) {
    if RECORDING.load(Ordering::Relaxed) {
        recording(this, |t, c| t.draw(c, Call { indexed: true, indirect: true, ..Default::default() }));
    }
    let original: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) = std::mem::transmute(DRAW_INDEXED_INSTANCED_INDIRECT.original());
    crate::textures::drawing();
    original(this, arguments, offset)
}

unsafe extern "system" fn draw_instanced_indirect_hook(this: *mut c_void, arguments: *mut c_void, offset: u32) {
    if RECORDING.load(Ordering::Relaxed) {
        recording(this, |t, c| t.draw(c, Call { indirect: true, ..Default::default() }));
    }
    let original: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) = std::mem::transmute(DRAW_INSTANCED_INDIRECT.original());
    crate::textures::drawing();
    original(this, arguments, offset)
}

unsafe extern "system" fn dispatch_hook(this: *mut c_void, x: u32, y: u32, z: u32) {
    let original: unsafe extern "system" fn(*mut c_void, u32, u32, u32) = std::mem::transmute(DISPATCH.original());
    if let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&this) {
        crate::scene::dispatching(context, x.saturating_mul(y).saturating_mul(z));
    }
    crate::textures::drawing();
    original(this, x, y, z);
    // After the fact, so that what it wrote can be read back.
    if RECORDING.load(Ordering::Relaxed) {
        recording(this, |t, c| t.dispatch(c, [x, y, z]));
    }
}

unsafe extern "system" fn execute_command_list_hook(this: *mut c_void, list: *mut c_void, restore: i32) {
    crate::scene::bindings_lost();
    crate::textures::bindings_lost();
    if RECORDING.load(Ordering::Relaxed) {
        recording(this, |t, _| t.command_lists += 1);
    }
    let original: unsafe extern "system" fn(*mut c_void, *mut c_void, i32) = std::mem::transmute(EXECUTE_COMMAND_LIST.original());
    original(this, list, restore)
}
