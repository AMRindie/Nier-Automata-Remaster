//! The game's pixel shaders: replaced with ours, or watched for.
//!
//! **Replaced.** A pack may hold `shaders/<hash>_<any name>.hlsl`, where
//! `<hash>` is the 16-hex-digit hash of a game pixel shader's bytecode (the
//! first column of `shader_hashes.txt`). When the game creates that shader,
//! the file is compiled (`main`, `ps_5_0`) and from then on bound in its
//! place. The replacement runs inside the game's own draw call, with the
//! game's textures, samplers and constant buffers bound exactly as the
//! original expects them, so it declares the same registers and the same
//! inputs. No frame data leaves D3D11 and nothing is copied: this is the
//! cheapest way for our lighting code to reach the game's frame.
//!
//! **Watched.** Some game shaders mark a point in the frame where the bridge
//! adds passes of its own (see `ao`). Those are left as they are, but the
//! bridge knows when the game has one bound: [`watched`] gives its hash.
//!
//! **Ours.** Shaders that don't replace anything live in `shaders/ours/` in
//! the pack and are built by name ([`build_ours`]).
//!
//! A shader that fails to compile is logged and the game's shader runs.
//! Creating `shaders.off` in the dump folder switches every replacement off
//! while the file exists, for comparing against the original in one session.
//! Creating `shaders.reload` there recompiles them all from their files, so a
//! shader can be edited while the game runs (`tools/check_shaders.py` first).

use crate::config;
use crate::hook::Hook;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::{s, Interface, HRESULT, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceChild, ID3D11PixelShader, ID3D11VertexShader};

/// `ID3D11DeviceContext::PSSetShader`.
const SLOT_PS_SET_SHADER: usize = 9;
static PS_SET_SHADER: Hook = Hook::new();

/// Most game shaders replaced or watched at once. The scan in `PSSetShader`
/// is linear, so this stays small; shaders past it are left alone, with a
/// log line.
const CAPACITY: usize = 128;

/// One game shader the bridge cares about. Written once, then read on every
/// `PSSetShader`.
struct Slot {
    /// The game's shader object.
    original: AtomicUsize,
    /// Ours to bind in its place, or 0 if it's only watched.
    ours: AtomicUsize,
    /// The hash of the game shader's bytecode.
    hash: AtomicU64,
}

static SLOTS: [Slot; CAPACITY] = [const { Slot { original: AtomicUsize::new(0), ours: AtomicUsize::new(0), hash: AtomicU64::new(0) } }; CAPACITY];
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ENABLED: AtomicBool = AtomicBool::new(true);
static WATCHED: AtomicU64 = AtomicU64::new(0);

pub unsafe fn hook_context(context: *mut c_void) -> anyhow::Result<()> {
    let vtable = *(context as *const *const usize);
    PS_SET_SHADER.attach(vtable.add(SLOT_PS_SET_SHADER).read(), ps_set_shader_hook as *const ())?;
    Ok(())
}

unsafe extern "system" fn ps_set_shader_hook(this: *mut c_void, shader: *mut c_void, instances: *const *mut c_void, count: u32) {
    let original: unsafe extern "system" fn(*mut c_void, *mut c_void, *const *mut c_void, u32) = std::mem::transmute(PS_SET_SHADER.original());
    let mut bind = shader;
    let mut hash = 0;
    let slots = COUNT.load(Ordering::Relaxed);
    if slots != 0 && !shader.is_null() {
        for slot in &SLOTS[..slots] {
            if slot.original.load(Ordering::Relaxed) == shader as usize {
                hash = slot.hash.load(Ordering::Relaxed);
                let ours = slot.ours.load(Ordering::Relaxed);
                if ours != 0 && ENABLED.load(Ordering::Relaxed) {
                    bind = ours as *mut c_void;
                }
                break;
            }
        }
    }
    WATCHED.store(hash, Ordering::Relaxed);
    original(this, bind, instances, count)
}

/// Binds `shader` behind the bridge's own back: [`watched`] goes on
/// describing the game's shader. For putting a shader of ours on for one of
/// the game's draws and the game's back straight after.
pub unsafe fn bind_unnoticed(context: *mut c_void, shader: *mut c_void) {
    let original: unsafe extern "system" fn(*mut c_void, *mut c_void, *const *mut c_void, u32) = std::mem::transmute(PS_SET_SHADER.original());
    original(context, shader, std::ptr::null(), 0)
}

/// The bytecode hash of the game's pixel shader that is bound now, if it's
/// one the bridge replaces or watches; 0 otherwise. "The game's" matters:
/// for a replaced shader this is the original's hash whichever of the two is
/// actually running.
#[inline]
pub fn watched() -> u64 {
    WATCHED.load(Ordering::Relaxed)
}

/// True if replacements are switched on.
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Hash -> source file, from the pack's `shaders` folder.
fn sources() -> &'static HashMap<u64, PathBuf> {
    static SOURCES: OnceLock<HashMap<u64, PathBuf>> = OnceLock::new();
    SOURCES.get_or_init(|| {
        let Some(dir) = config::pack_dir().map(|p| p.join("shaders")) else { return HashMap::new() };
        let found: HashMap<u64, PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let hash = u64::from_str_radix(name.strip_suffix(".hlsl")?.get(..16)?, 16).ok()?;
                Some((hash, e.path()))
            })
            .collect();
        if !found.is_empty() {
            log!("{} replacement shaders in {}", found.len(), dir.display());
        }
        found
    })
}

type CreatePixelShaderFn = unsafe extern "system" fn(*mut c_void, *const c_void, usize, *mut c_void, *mut *mut c_void) -> HRESULT;

unsafe fn compile(source: &str, name: &str, target: PCSTR) -> Result<Vec<u8>, String> {
    let name = std::ffi::CString::new(name).unwrap_or_default();
    let (mut code, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    let result = D3DCompile(
        source.as_ptr() as *const c_void,
        source.len(),
        PCSTR(name.as_ptr() as *const u8),
        None,
        None,
        s!("main"),
        target,
        D3DCOMPILE_OPTIMIZATION_LEVEL3,
        0,
        &mut code,
        Some(&mut errors),
    );
    let text = |blob: &ID3DBlob| String::from_utf8_lossy(std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())).into_owned();
    match (result, code) {
        (Ok(()), Some(code)) => Ok(std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize()).to_vec()),
        (result, _) => Err(errors.as_ref().map(text).unwrap_or_else(|| format!("{result:?}"))),
    }
}

/// Compiles the shader at `path` and creates it on `device` with the
/// un-hooked `CreatePixelShader`. The new shader is named for the frame trace.
unsafe fn build(path: &Path, device: *mut c_void) -> Option<*mut c_void> {
    let name = path.file_name()?.to_string_lossy().into_owned();
    let source = match std::fs::read_to_string(path) {
        Ok(source) => source,
        Err(e) => {
            log!("{name}: {e}");
            return None;
        }
    };
    let bytecode = match compile(&source, &name, s!("ps_5_0")) {
        Ok(bytecode) => bytecode,
        Err(errors) => {
            log!("{name} didn't compile:\n{}", errors.trim_end());
            return None;
        }
    };
    let create: CreatePixelShaderFn = std::mem::transmute(crate::trace::create_pixel_shader());
    let mut ours: *mut c_void = std::ptr::null_mut();
    let result = create(device, bytecode.as_ptr() as *const c_void, bytecode.len(), std::ptr::null_mut(), &mut ours);
    if result.is_err() || ours.is_null() {
        log!("{name}: D3D11 refused the compiled shader ({result:?})");
        return None;
    }
    crate::trace::name_ours(ours, na_formats::identify::content_hash(&bytecode), format!("ours:{name}"));
    Some(ours)
}

/// Builds `shaders/ours/<name>` from the pack: a shader of ours that doesn't
/// replace one of the game's.
pub unsafe fn build_ours(device: *mut c_void, name: &str) -> Option<ID3D11PixelShader> {
    let path = config::pack_dir()?.join("shaders").join("ours").join(name);
    // `build` hands over the one reference the new shader has.
    build(&path, device).map(|shader| ID3D11PixelShader::from_raw(shader))
}

/// Builds `shaders/ours/<name>` from the pack as a vertex shader.
pub unsafe fn build_ours_vertex(device: *mut c_void, name: &str) -> Option<ID3D11VertexShader> {
    let path = config::pack_dir()?.join("shaders").join("ours").join(name);
    let source = std::fs::read_to_string(&path).map_err(|e| log!("{name}: {e}")).ok()?;
    let bytecode = compile(&source, name, s!("vs_5_0")).map_err(|errors| log!("{name} didn't compile:\n{}", errors.trim_end())).ok()?;
    let device = ID3D11Device::from_raw_borrowed(&device)?;
    let mut shader = None;
    device.CreateVertexShader(&bytecode, None, Some(&mut shader)).map_err(|e| log!("{name}: D3D11 refused the compiled shader ({e})")).ok()?;
    shader
}

/// What it takes to build a replacement again: used by [`reload`].
struct Built {
    slot: usize,
    path: PathBuf,
    device: usize,
}

static BUILT: Mutex<Vec<Built>> = Mutex::new(Vec::new());

/// Remembers the game's shader `original`. Returns its slot.
unsafe fn remember(original: *mut c_void, ours: *mut c_void, hash: u64) -> Option<usize> {
    let slot = COUNT.load(Ordering::SeqCst);
    if slot >= CAPACITY {
        return None;
    }
    // The game's object is pinned (one reference, never returned), so its
    // address can't be reused by another shader while it's in the table.
    if let Some(child) = ID3D11DeviceChild::from_raw_borrowed(&original) {
        std::mem::forget(child.clone());
    }
    SLOTS[slot].hash.store(hash, Ordering::SeqCst);
    SLOTS[slot].ours.store(ours as usize, Ordering::SeqCst);
    SLOTS[slot].original.store(original as usize, Ordering::SeqCst);
    COUNT.store(slot + 1, Ordering::SeqCst);
    Some(slot)
}

/// The game's pixel shaders that read its light maps (its `e` shaders,
/// which name `RntBuffer`), by hash, sorted.
static LIGHT_MAPPED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// Whether the game's pixel shader that hashes to `hash` lights what it
/// draws by the game's light maps.
pub fn light_mapped(hash: u64) -> bool {
    hash != 0 && LIGHT_MAPPED.lock().unwrap_or_else(|e| e.into_inner()).binary_search(&hash).is_ok()
}

/// Called when the game has created a pixel shader whose bytecode hashes to
/// `hash`. If the pack replaces it, ours is built and the pair remembered;
/// if the bridge only watches for it, it's remembered on its own (as one
/// that reads the light maps is, `light_mapped`).
pub unsafe fn created(device: *mut c_void, original: *mut c_void, hash: u64, light_mapped: bool) {
    if light_mapped {
        let mut known = LIGHT_MAPPED.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(at) = known.binary_search(&hash) {
            known.insert(at, hash);
        }
    }
    if let Some(path) = sources().get(&hash) {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let Some(ours) = build(path, device) else {
            log!("{name}: the game's shader stays");
            return;
        };
        match remember(original, ours, hash) {
            Some(slot) => {
                BUILT.lock().unwrap_or_else(|e| e.into_inner()).push(Built { slot, path: path.clone(), device: device as usize });
                log!("{name} replaces the game's pixel shader {hash:016x}");
            }
            None => log!("{name}: more than {CAPACITY} shaders replaced or watched; this one runs unreplaced"),
        }
    } else if (light_mapped || crate::ao::watches(hash) || crate::remake::watches(hash) || crate::hud::watches(hash)) && remember(original, std::ptr::null_mut(), hash).is_none() {
        log!("more than {CAPACITY} shaders replaced or watched; {hash:016x} goes unwatched");
    }
}

/// Recompiles every replacement from its file, for editing a shader while
/// the game runs. One that no longer compiles keeps its previous version.
/// The shaders being replaced are never released: this is a development aid.
pub unsafe fn reload() {
    let built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    let mut reloaded = 0;
    for b in built.iter() {
        if let Some(ours) = build(&b.path, b.device as *mut c_void) {
            SLOTS[b.slot].ours.store(ours as usize, Ordering::SeqCst);
            reloaded += 1;
        }
    }
    log!("{reloaded} of {} replacement shaders reloaded", built.len());
    crate::ao::reload();
}

/// Switches all replacements on or off. They take effect from the next time
/// the game binds each shader, which is every frame.
pub fn set_enabled(on: bool) {
    if ENABLED.swap(on, Ordering::Relaxed) != on && !BUILT.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
        log!("replacement shaders {}", if on { "on" } else { "off: the game's own shaders run" });
    }
}
