//! The game's textures, replaced by the mods' as the game binds them.
//!
//! The game creates every texture immutable, with all its pixels, in one
//! `CreateTexture2D` call (measured: see `docs/textures.md`), and can't be
//! told afterwards to use another. So the game's own textures are always
//! created as asked, and the swap happens where they are used:
//!
//! 1. `CreateTexture2D`: the top mip being handed over is hashed both ways
//!    a mod may name it (`na_mods`: Special K's CRC32C and our XXH3), and the
//!    hashes are stored on the D3D11 object as private data.
//! 2. `CreateShaderResourceView`: a view of a texture carrying hashes, of
//!    all of it, is remembered, until D3D11 says it is destroyed.
//! 3. `PSSetShaderResources`, `VSSetShaderResources`, `CSSetShaderResources`:
//!    each remembered view being bound is looked up in the mods
//!    ([`crate::mods::resolver`]); where a mod has a file for it, a view of
//!    that file's texture is bound instead.
//!
//! The mods' textures are read and created on a thread of their own the
//! first time a draw goes ahead with their original bound (meanwhile the
//! original is), and let go once nothing uses them. The game binds the
//! textures of the draws our renderer stands in for too, and of its sun
//! shadow pass: neither gets the mods' (the first is left out, the second
//! only cuts out shapes), so only what the game actually shows costs
//! memory. Turning a mod on or off, or reordering them, is in force at the
//! next bind.
//!
//! When the menu asks for it, every texture created is also written to
//! `mods/_dumped textures` under the name a replacement for it takes.
//!
//! When dumps are on, every creation is recorded; a capture request writes
//! the record out as `textures.csv`, with a summary in the log
//! (`tools/census.py` reads it).

use crate::config;
use crate::hook::Hook;
use na_formats::dds::{Format, Texture};
use na_formats::identify::{ContentHasher, HashIndex};
use na_formats::special_k;
use na_mods::Source;
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Graphics::Direct3D::ID3DDestructionNotifier;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11Resource, ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_IMMUTABLE,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

/// ID3D11Device vtable slots (IUnknown 0-2, then CreateBuffer,
/// CreateTexture1D, CreateTexture2D, CreateTexture3D, CreateShaderResourceView).
const SLOT_CREATE_TEXTURE2D: usize = 5;
const SLOT_CREATE_SHADER_RESOURCE_VIEW: usize = 7;
/// ID3D11DeviceContext vtable slots.
const SLOT_PS_SET_SHADER_RESOURCES: usize = 8;
const SLOT_VS_SET_SHADER_RESOURCES: usize = 25;
const SLOT_CS_SET_SHADER_RESOURCES: usize = 67;
/// `D3D11_SRV_DIMENSION_TEXTURE2D`.
const VIEW_OF_TEXTURE2D: i32 = 4;
/// `D3D11_RESOURCE_MISC_TEXTURECUBE`.
const MISC_CUBE: u32 = 0x4;
/// The most views one bind call can name (`D3D11_COMMONSHADER_INPUT_RESOURCE_SLOT_COUNT`).
const MOST_VIEWS: u32 = 128;

type CreateTexture2DFn =
    unsafe extern "system" fn(*mut c_void, *const D3D11_TEXTURE2D_DESC, *const D3D11_SUBRESOURCE_DATA, *mut *mut c_void) -> HRESULT;
type CreateShaderResourceViewFn =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *const D3D11_SHADER_RESOURCE_VIEW_DESC, *mut *mut c_void) -> HRESULT;
type SetShaderResourcesFn = unsafe extern "system" fn(*mut c_void, u32, u32, *const *mut c_void);

static CREATE_TEXTURE2D: Hook = Hook::new();
static CREATE_SHADER_RESOURCE_VIEW: Hook = Hook::new();
static PS_SET_SHADER_RESOURCES: Hook = Hook::new();
static VS_SET_SHADER_RESOURCES: Hook = Hook::new();
static CS_SET_SHADER_RESOURCES: Hook = Hook::new();

/// Private-data key of the hashes stored on a game texture ([`Tag`]).
const HASHES: GUID = GUID::from_u128(0x6e615f62_7269_6467_655f_686173_686573);

/// What is stored on a game texture: its top mip's hashes, and whether
/// Special K's could be taken.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Tag {
    xxh: u64,
    crc: u32,
    has_crc: u32,
}

/// Set if anything here ever panics: from then on the hooks only forward.
static BROKEN: AtomicBool = AtomicBool::new(false);
static REPLACED_COUNT: AtomicU64 = AtomicU64::new(0);
static REPLACED_BYTES: AtomicU64 = AtomicU64::new(0);
/// Time spent reading the mods' files and creating textures from them.
static REPLACED_MICROS: AtomicU64 = AtomicU64::new(0);
/// Replacements are logged one by one up to this many.
const LOGGED_INDIVIDUALLY: u64 = 24;

/// Detours the two creation methods of `device`'s implementation. Every
/// D3D11 device in the process shares that implementation, so hooking any
/// device (ours included) hooks the game's; calling this again is harmless.
pub unsafe fn hook_device(device: *mut c_void) -> anyhow::Result<()> {
    let vtable = *(device as *const *const usize);
    let texture = CREATE_TEXTURE2D.attach(vtable.add(SLOT_CREATE_TEXTURE2D).read(), create_texture2d_hook as *const ())?;
    let view =
        CREATE_SHADER_RESOURCE_VIEW.attach(vtable.add(SLOT_CREATE_SHADER_RESOURCE_VIEW).read(), create_shader_resource_view_hook as *const ())?;
    if texture || view {
        log!("texture hooks installed; the mods' textures are put in as the game binds its own");
    }
    Ok(())
}

/// Detours the context's three binds of textures (a deferred context shares
/// the immediate one's code).
pub unsafe fn hook_context(context: *mut c_void) -> anyhow::Result<()> {
    let vtable = *(context as *const *const usize);
    let slot = |n: usize| vtable.add(n).read();
    PS_SET_SHADER_RESOURCES.attach(slot(SLOT_PS_SET_SHADER_RESOURCES), ps_set_shader_resources_hook as *const ())?;
    VS_SET_SHADER_RESOURCES.attach(slot(SLOT_VS_SET_SHADER_RESOURCES), vs_set_shader_resources_hook as *const ())?;
    CS_SET_SHADER_RESOURCES.attach(slot(SLOT_CS_SET_SHADER_RESOURCES), cs_set_shader_resources_hook as *const ())?;
    Ok(())
}

/// True if `device`'s creation methods are the ones detoured: the check that
/// the game's device really shares the implementation that was hooked.
pub unsafe fn covers(device: *mut c_void) -> bool {
    let vtable = *(device as *const *const usize);
    CREATE_TEXTURE2D.is_on(vtable.add(SLOT_CREATE_TEXTURE2D).read())
}

/// The pack's hash index, used only to put IDs in the census.
fn index() -> Option<&'static HashIndex> {
    static INDEX: OnceLock<Option<HashIndex>> = OnceLock::new();
    INDEX.get_or_init(|| HashIndex::read(&config::pack_dir()?.join("texture_hashes.txt")).ok()).as_ref()
}

/// Hashes mip 0 of a texture being created, both ways: ours (XXH3, as
/// `na_formats::identify` does offline) and Special K's. `None` for formats
/// whose layout we don't know.
unsafe fn hash_top_mip(desc: &D3D11_TEXTURE2D_DESC, data: &D3D11_SUBRESOURCE_DATA) -> Option<Tag> {
    if data.pSysMem.is_null() || desc.SampleDesc.Count != 1 {
        return None;
    }
    let format = Format::from_dxgi_family(desc.Format.0 as u32)?;
    let base = data.pSysMem as *const u8;
    let pitch = data.SysMemPitch as usize;
    let mut hasher = ContentHasher::default();
    let (row, rows) = match format.pixel_bytes() {
        Some(pixel) => (desc.Width as usize * pixel, desc.Height as usize),
        None => (format.image_size(desc.Width, 4), (desc.Height as usize).div_ceil(4)),
    };
    // Rows may be padded out to the pitch.
    if pitch > row {
        for at in 0..rows {
            hasher.update(std::slice::from_raw_parts(base.add(at * pitch), row));
        }
    } else {
        hasher.update(std::slice::from_raw_parts(base, format.image_size(desc.Width, desc.Height)));
    }
    let span = pitch.max(row) * rows.saturating_sub(1) + row;
    let level = special_k::Level { bytes: std::slice::from_raw_parts(base, span), pitch };
    let crc = special_k::texture_hash(format, desc.Width, desc.Height, &[level]).map(|(top, _)| top);
    Some(Tag { xxh: hasher.finish(), crc: crc.unwrap_or(0), has_crc: crc.is_some() as u32 })
}

/// Whether the game reads a view in `format` as sRGB.
fn is_srgb(format: i32) -> bool {
    Format::from_dxgi(format as u32).is_some_and(|(_, srgb)| srgb)
}

/// The game's device, for making the mods' textures on.
static DEVICE: Mutex<Option<ID3D11Device>> = Mutex::new(None);

/// One view of a game texture that the mods may stand in for.
struct Watched {
    tag: Tag,
    srgb: bool,
    /// What it was last settled to, and at which [`crate::mods::generation`].
    generation: u64,
    choice: Choice,
}

enum Choice {
    /// No mod has it: the game's own is bound.
    Own,
    /// A mod's file, read or being read.
    Mod(Key),
}

/// One of the mods' files, as read for views that are sRGB or not.
type Key = (Arc<Source>, bool);

enum Made {
    Loading,
    Ready(ID3D11ShaderResourceView),
    /// It can't be used (the reason was logged).
    Failed,
}

#[derive(Default)]
struct Swaps {
    /// The game's views, by address.
    views: HashMap<usize, Watched>,
    /// The mods' textures made so far, and when a draw that went ahead last
    /// had each bound.
    made: HashMap<Key, (Made, Instant)>,
    /// Which slots hold views the mods have, as the game last bound them.
    /// The game binds the textures of the draws our renderer stands in for
    /// too, and of its shadow pass, which need none: what a mod has is only
    /// made, and only counts as used, once a draw goes ahead with it bound
    /// ([`drawing`]).
    bound: Vec<Bound>,
}

/// One slot holding a view the mods have.
struct Bound {
    /// 0 pixel, 1 vertex, 2 compute shader.
    stage: u8,
    slot: u32,
    key: Key,
    /// The last frame ([`FRAME`]) a draw went ahead with it.
    drawn: u64,
}

/// Whether [`Swaps::bound`] has anything in it, and the frame's number.
static ANY_BOUND: AtomicBool = AtomicBool::new(false);
static FRAME: AtomicU64 = AtomicU64::new(1);

/// Called as one of the game's draws goes ahead (not one left out for our
/// renderer's picture): the mods' textures bound for it are made if they
/// aren't yet, and count as used, unless it draws into the sun's shadow
/// atlas. Each at most once a frame.
pub fn drawing() {
    if !ANY_BOUND.load(Ordering::Relaxed) || crate::shadows::pass() == crate::shadows::Pass::Shadow {
        return;
    }
    let frame = FRAME.load(Ordering::Relaxed);
    let mut swaps = swaps().lock().unwrap_or_else(|e| e.into_inner());
    let Swaps { made, bound, .. } = &mut *swaps;
    for b in bound.iter_mut().filter(|b| b.drawn != frame) {
        b.drawn = frame;
        match made.get_mut(&b.key) {
            Some((_, used)) => *used = Instant::now(),
            None => {
                made.insert(b.key.clone(), (Made::Loading, Instant::now()));
                if loader().lock().unwrap_or_else(|e| e.into_inner()).send(b.key.clone()).is_err() {
                    made.insert(b.key.clone(), (Made::Failed, Instant::now()));
                }
            }
        }
    }
}

/// At the end of each frame.
pub fn frame_ended() {
    FRAME.fetch_add(1, Ordering::Relaxed);
}

/// The game's bindings were all undone (`ClearState`, a command list).
pub fn bindings_lost() {
    if ANY_BOUND.swap(false, Ordering::Relaxed) {
        swaps().lock().unwrap_or_else(|e| e.into_inner()).bound.clear();
    }
}

fn swaps() -> &'static Mutex<Swaps> {
    static SWAPS: OnceLock<Mutex<Swaps>> = OnceLock::new();
    SWAPS.get_or_init(Default::default)
}

/// The thread that reads the mods' files: asked with a file, told nothing
/// back but through [`Swaps::made`].
fn loader() -> &'static Mutex<Sender<Key>> {
    static LOADER: OnceLock<Mutex<Sender<Key>>> = OnceLock::new();
    LOADER.get_or_init(|| {
        let (send, receive) = channel();
        if let Err(e) = std::thread::Builder::new().name("na-mod-textures".into()).spawn(move || load_loop(receive)) {
            log!("mods: no thread for their textures ({e})");
        }
        Mutex::new(send)
    })
}

/// What a mod's texture no draw has gone ahead with for this long costs is
/// given back.
const KEPT_UNBOUND: Duration = Duration::from_secs(30);

fn load_loop(asked: Receiver<Key>) {
    let mut swept = Instant::now();
    loop {
        match asked.recv_timeout(Duration::from_secs(2)) {
            Ok(key) => {
                let made = catch_unwind(AssertUnwindSafe(|| unsafe { make(&key) })).unwrap_or(None);
                let made = made.map_or(Made::Failed, Made::Ready);
                swaps().lock().unwrap_or_else(|e| e.into_inner()).made.insert(key, (made, Instant::now()));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if swept.elapsed() > Duration::from_secs(2) {
            swept = Instant::now();
            sweep();
        }
    }
}

/// Lets go of the mods' textures nothing will bind: no view settled on
/// them, or none bound them for a while. A file changed or turned off is
/// no longer settled on once its views have been bound again.
fn sweep() {
    let mut swaps = swaps().lock().unwrap_or_else(|e| e.into_inner());
    let Swaps { views, made, .. } = &mut *swaps;
    let wanted: std::collections::HashSet<&Key> = views.values().filter_map(|view| if let Choice::Mod(key) = &view.choice { Some(key) } else { None }).collect();
    let before = made.len();
    made.retain(|key, (state, bound)| matches!(state, Made::Loading) || (wanted.contains(key) && bound.elapsed() < KEPT_UNBOUND));
    if made.len() < before {
        log!("mods: {} textures let go ({} kept)", before - made.len(), made.len());
    }
}

/// Reads one of the mods' files and makes a texture and a view of it, on
/// the game's device, behind the hooks' back.
unsafe fn make((source, srgb): &Key) -> Option<ID3D11ShaderResourceView> {
    let started = Instant::now();
    let name = source.path.display();
    let device = DEVICE.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    let new = match std::fs::read(&source.path).map_err(|e| e.to_string()).and_then(|bytes| Texture::parse_dds(&bytes).map_err(|e| e.to_string())) {
        Ok(new) => new,
        Err(e) => {
            log!("mods: {name}: {e}");
            return None;
        }
    };
    if let Some(reason) = na_mods::unusable(&new) {
        log!("mods: {name}: {reason}");
        return None;
    }
    let format = new.format.to_dxgi(*srgb).or(new.format.to_dxgi(false))? as i32;
    let desc = D3D11_TEXTURE2D_DESC {
        Width: new.width,
        Height: new.height,
        MipLevels: new.mip_count,
        ArraySize: 1,
        Format: DXGI_FORMAT(format),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let levels: Vec<D3D11_SUBRESOURCE_DATA> = (0..new.mip_count)
        .map(|mip| {
            let bytes = new.level(0, mip);
            D3D11_SUBRESOURCE_DATA { pSysMem: bytes.as_ptr() as *const c_void, SysMemPitch: new.row_pitch(mip) as u32, SysMemSlicePitch: bytes.len() as u32 }
        })
        .collect();
    // The originals, not the hooks: this is no texture of the game's.
    let create: CreateTexture2DFn = std::mem::transmute(CREATE_TEXTURE2D.original());
    let mut texture = std::ptr::null_mut();
    let result = create(device.as_raw(), &desc, levels.as_ptr(), &mut texture);
    if result.is_err() || texture.is_null() {
        log!("mods: {name}: D3D11 refused it ({result:?}); the game's texture stays");
        return None;
    }
    let texture = ID3D11Resource::from_raw(texture);
    let create_view: CreateShaderResourceViewFn = std::mem::transmute(CREATE_SHADER_RESOURCE_VIEW.original());
    let mut view = std::ptr::null_mut();
    let result = create_view(device.as_raw(), texture.as_raw(), std::ptr::null(), &mut view);
    if result.is_err() || view.is_null() {
        log!("mods: {name}: D3D11 refused a view of it ({result:?})");
        return None;
    }
    let count = REPLACED_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    REPLACED_BYTES.fetch_add(new.data.len() as u64, Ordering::Relaxed);
    REPLACED_MICROS.fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
    if count <= LOGGED_INDIVIDUALLY {
        log!("mods: {name}: {}x{} {:?}, {} mips, in {:.0} ms", new.width, new.height, new.format, new.mip_count, started.elapsed().as_secs_f64() * 1000.0);
    } else if count == LOGGED_INDIVIDUALLY + 1 {
        log!("mods: (further textures are counted, not listed)");
    }
    Some(ID3D11ShaderResourceView::from_raw(view))
}

/// The view to bind for the game's `view` in `slot` of `stage`: a mod's, if
/// one stands in for it and is ready; `None` binds the game's own. A view a
/// mod has is noted as bound there.
fn swap_for(swaps: &mut Swaps, stage: u8, slot: u32, view: usize, generation: u64, resolver: &mut Option<Arc<na_mods::Resolver>>) -> Option<ID3D11ShaderResourceView> {
    let watched = swaps.views.get_mut(&view)?;
    if watched.generation != generation {
        watched.generation = generation;
        let resolver = resolver.get_or_insert_with(crate::mods::resolver);
        let tag = watched.tag;
        watched.choice = match resolver.find((tag.has_crc != 0).then_some(tag.crc), tag.xxh) {
            Some(source) => Choice::Mod((source.clone(), watched.srgb)),
            None => Choice::Own,
        };
    }
    let Choice::Mod(key) = &watched.choice else { return None };
    swaps.bound.push(Bound { stage, slot, key: key.clone(), drawn: 0 });
    ANY_BOUND.store(true, Ordering::Relaxed);
    match swaps.made.get(key) {
        Some((Made::Ready(ours), _)) => Some(ours.clone()),
        _ => None,
    }
}

/// The game binding `count` views from `start`: any the mods stand in for
/// are swapped for theirs.
unsafe fn bind(original: SetShaderResourcesFn, stage: u8, this: *mut c_void, start: u32, count: u32, views: *const *mut c_void) {
    if views.is_null() || count == 0 || count > MOST_VIEWS || BROKEN.load(Ordering::Relaxed) || !crate::mods::any() {
        return original(this, start, count, views);
    }
    let given = std::slice::from_raw_parts(views, count as usize);
    let attempt = catch_unwind(AssertUnwindSafe(|| {
        // (Nothing is allocated unless something is swapped.)
        let mut ours: Vec<(usize, ID3D11ShaderResourceView)> = Vec::new();
        let generation = crate::mods::generation();
        let mut resolver = None;
        let mut swaps = swaps().lock().unwrap_or_else(|e| e.into_inner());
        // What these slots held is replaced.
        if !swaps.bound.is_empty() {
            swaps.bound.retain(|b| b.stage != stage || b.slot < start || b.slot >= start + count);
        }
        for (i, view) in given.iter().enumerate() {
            if !view.is_null() {
                if let Some(swap) = swap_for(&mut swaps, stage, start + i as u32, *view as usize, generation, &mut resolver) {
                    ours.push((i, swap));
                }
            }
        }
        ANY_BOUND.store(!swaps.bound.is_empty(), Ordering::Relaxed);
        ours
    }));
    match attempt {
        Ok(ours) if !ours.is_empty() => {
            let mut bound = given.to_vec();
            for (i, view) in &ours {
                bound[*i] = view.as_raw();
            }
            // `ours` holds a reference to each until D3D11 has its own.
            original(this, start, count, bound.as_ptr());
        }
        Ok(_) => original(this, start, count, views),
        Err(_) => {
            BROKEN.store(true, Ordering::Relaxed);
            log!("panic while swapping textures: texture hooks now only forward");
            original(this, start, count, views)
        }
    }
}

unsafe extern "system" fn ps_set_shader_resources_hook(this: *mut c_void, start: u32, count: u32, views: *const *mut c_void) {
    bind(std::mem::transmute(PS_SET_SHADER_RESOURCES.original()), 0, this, start, count, views)
}

unsafe extern "system" fn vs_set_shader_resources_hook(this: *mut c_void, start: u32, count: u32, views: *const *mut c_void) {
    bind(std::mem::transmute(VS_SET_SHADER_RESOURCES.original()), 1, this, start, count, views)
}

unsafe extern "system" fn cs_set_shader_resources_hook(this: *mut c_void, start: u32, count: u32, views: *const *mut c_void) {
    bind(std::mem::transmute(CS_SET_SHADER_RESOURCES.original()), 2, this, start, count, views)
}

/// Called by D3D11 as one of the game's watched views is destroyed.
unsafe extern "system" fn view_destroyed(view: *mut c_void) {
    swaps().lock().unwrap_or_else(|e| e.into_inner()).views.remove(&(view as usize));
}

/// The hashes stored on a game texture, if it has them.
unsafe fn tag_of(resource: *mut c_void) -> Option<Tag> {
    let resource = ID3D11Resource::from_raw_borrowed(&resource)?;
    let mut tag = Tag::default();
    let mut size = std::mem::size_of::<Tag>() as u32;
    resource.GetPrivateData(&HASHES, &mut size, Some(&mut tag as *mut Tag as *mut c_void)).ok()?;
    (size as usize == std::mem::size_of::<Tag>()).then_some(tag)
}

/// Writes the texture being created to the dumps' folder, as a mod's
/// replacement for it would be named, if it isn't there already.
unsafe fn dump(desc: &D3D11_TEXTURE2D_DESC, initial: *const D3D11_SUBRESOURCE_DATA, tag: Tag) {
    let Some((format, srgb)) = Format::from_dxgi(desc.Format.0 as u32).or_else(|| Some((Format::from_dxgi_family(desc.Format.0 as u32)?, false))) else { return };
    let name = if tag.has_crc != 0 { format!("{:08X}.dds", tag.crc) } else { na_formats::replace::file_name(tag.xxh) };
    let dir = crate::mods::dump_dir();
    let path = dir.join(&name);
    if path.exists() {
        return;
    }
    // Every mip, rows packed tight.
    let mut texture = Texture { width: desc.Width, height: desc.Height, mip_count: desc.MipLevels.max(1), layers: 1, cube: false, format, srgb, data: Vec::new() };
    for mip in 0..texture.mip_count {
        let level = &*initial.add(mip as usize);
        let height = texture.mip_extent(mip).1;
        let row = texture.row_pitch(mip);
        let rows = if format.block_bytes().is_some() { (height as usize).div_ceil(4) } else { height as usize };
        let base = level.pSysMem as *const u8;
        if base.is_null() {
            return;
        }
        for at in 0..rows {
            texture.data.extend_from_slice(std::slice::from_raw_parts(base.add(at * level.SysMemPitch as usize), row));
        }
    }
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&path, texture.to_dds())) {
        log!("mods: couldn't dump {name} ({e})");
    }
}

unsafe extern "system" fn create_texture2d_hook(
    this: *mut c_void,
    desc: *const D3D11_TEXTURE2D_DESC,
    initial: *const D3D11_SUBRESOURCE_DATA,
    texture: *mut *mut c_void,
) -> HRESULT {
    let original: CreateTexture2DFn = std::mem::transmute(CREATE_TEXTURE2D.original());
    // A null output only asks whether the description is valid.
    if desc.is_null() || texture.is_null() || initial.is_null() || BROKEN.load(Ordering::Relaxed) {
        // A render texture of the sun shadow atlas is created larger.
        if !desc.is_null() && !texture.is_null() && initial.is_null() {
            if let Some(larger) = crate::shadows::enlarged(&*desc) {
                let result = original(this, &larger, initial, texture);
                if result.is_ok() && !(*texture).is_null() {
                    crate::shadows::tag(*texture, &larger);
                    record(&larger, None, None, false, result);
                    return result;
                }
                log!("D3D11 refused a {}x{} shadow atlas texture ({result:?}); the game's size is used", larger.Width, larger.Height);
            }
        }
        let result = original(this, desc, initial, texture);
        if !desc.is_null() && !texture.is_null() {
            record(&*desc, None, None, false, result);
        }
        return result;
    }
    let d = &*desc;
    // Only plain 2D textures: no arrays, cube maps or render targets.
    let plain = d.ArraySize == 1 && d.MiscFlags & MISC_CUBE == 0 && d.BindFlags == D3D11_BIND_SHADER_RESOURCE.0 as u32;
    let tag = if plain { catch_unwind(AssertUnwindSafe(|| hash_top_mip(d, &*initial))).unwrap_or_else(|_| {
        BROKEN.store(true, Ordering::Relaxed);
        log!("panic while hashing a texture: texture hooks now only forward");
        None
    }) } else { None };
    if let Some(tag) = tag.filter(|_| crate::mods::dumping()) {
        let _ = catch_unwind(AssertUnwindSafe(|| dump(d, initial, tag)));
    }
    let result = original(this, desc, initial, texture);
    if let (Some(tag), true) = (tag, result.is_ok() && !(*texture).is_null()) {
        if let Some(created) = ID3D11Texture2D::from_raw_borrowed(&*texture) {
            let _ = created.SetPrivateData(&HASHES, std::mem::size_of::<Tag>() as u32, Some(&tag as *const Tag as *const c_void));
        }
        let mut device = DEVICE.lock().unwrap_or_else(|e| e.into_inner());
        if device.as_ref().is_none_or(|known| known.as_raw() != this) {
            *device = ID3D11Device::from_raw_borrowed(&this).cloned();
        }
    }
    let has_mod = tag.is_some_and(|tag| crate::mods::resolver().find((tag.has_crc != 0).then_some(tag.crc), tag.xxh).is_some());
    record(d, Some((*initial).SysMemPitch), tag.map(|tag| tag.xxh), has_mod, result);
    result
}

unsafe extern "system" fn create_shader_resource_view_hook(
    this: *mut c_void,
    resource: *mut c_void,
    desc: *const D3D11_SHADER_RESOURCE_VIEW_DESC,
    view: *mut *mut c_void,
) -> HRESULT {
    let original: CreateShaderResourceViewFn = std::mem::transmute(CREATE_SHADER_RESOURCE_VIEW.original());
    let result = original(this, resource, desc, view);
    if resource.is_null() || view.is_null() || result.is_err() || (*view).is_null() || BROKEN.load(Ordering::Relaxed) {
        return result;
    }
    let made = *view;
    let attempt = catch_unwind(AssertUnwindSafe(|| {
        if !desc.is_null() {
            count_view(resource, &*desc);
        }
        // An address D3D11 hands out again is a new view.
        let mut swaps = swaps().lock().unwrap_or_else(|e| e.into_inner());
        swaps.views.remove(&(made as usize));
        let tag = tag_of(resource)?;
        // Views of all of a texture only: one of a few mips of it would
        // be another thing in a texture of another size.
        let format = match desc.as_ref() {
            Some(d) if d.ViewDimension.0 == VIEW_OF_TEXTURE2D && d.Anonymous.Texture2D.MostDetailedMip == 0 => d.Format.0,
            Some(_) => return None,
            None => {
                let texture = ID3D11Resource::from_raw_borrowed(&resource)?.cast::<ID3D11Texture2D>().ok()?;
                let mut texture_desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut texture_desc);
                texture_desc.Format.0
            }
        };
        swaps.views.insert(made as usize, Watched { tag, srgb: is_srgb(format), generation: 0, choice: Choice::Own });
        drop(swaps);
        let notifier = ID3D11ShaderResourceView::from_raw_borrowed(&made)?.cast::<ID3DDestructionNotifier>().ok();
        if notifier.is_none_or(|notifier| notifier.RegisterDestructionCallback(Some(view_destroyed), made).is_err()) {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                log!("mods: D3D11 can't say when a view is destroyed here; views are forgotten when their address is reused");
            }
        }
        Some(())
    }));
    if attempt.is_err() {
        BROKEN.store(true, Ordering::Relaxed);
        log!("panic while noting a texture view: texture hooks now only forward");
    }
    result
}

/// One `CreateTexture2D` call.
struct Created {
    ms: u32,
    desc: D3D11_TEXTURE2D_DESC,
    /// Row pitch of the first subresource's data, if data was given.
    pitch: Option<u32>,
    hash: Option<u64>,
    /// The first ID sharing the hash, and how many share it.
    id: Option<(u32, usize)>,
    /// A mod had a texture for it as it was created.
    replaced: bool,
    ok: bool,
}

#[derive(Default)]
struct Census {
    created: Vec<Created>,
    /// (texture format, view format) -> views created.
    views: BTreeMap<(i32, i32), u32>,
}

fn census() -> Option<&'static Mutex<Census>> {
    static CENSUS: OnceLock<Option<Mutex<Census>>> = OnceLock::new();
    CENSUS.get_or_init(|| config::dump_dir().map(|_| Mutex::new(Census::default()))).as_ref()
}

fn elapsed_ms() -> u32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u32
}

/// The largest size the game has made each texture at, by its ID, as its
/// pixels identify it: for the diagnostics run to hold ours against
/// ([`crate::diag::textures`]). Kept while dumps are on.
static MADE: Mutex<Option<std::collections::HashMap<u32, (u32, u32)>>> = Mutex::new(None);

/// The largest size the game has made the texture `id` at, if it has.
pub fn game_made(id: u32) -> Option<(u32, u32)> {
    MADE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&id).copied()
}

/// The largest copy of the texture `id` in the game's data.
pub fn largest_copy(id: u32) -> Option<(u32, u32)> {
    static LARGEST: OnceLock<std::collections::HashMap<u32, (u32, u32)>> = OnceLock::new();
    let largest = LARGEST.get_or_init(|| {
        let mut largest = std::collections::HashMap::new();
        for known in index().map(|index| index.entries()).unwrap_or_default() {
            let size = (known.width as u32, known.height as u32);
            let kept: &mut (u32, u32) = largest.entry(known.id).or_insert(size);
            if size.0 as u64 * size.1 as u64 > kept.0 as u64 * kept.1 as u64 {
                *kept = size;
            }
        }
        largest
    });
    largest.get(&id).copied()
}

fn record(desc: &D3D11_TEXTURE2D_DESC, pitch: Option<u32>, hash: Option<u64>, replaced: bool, result: HRESULT) {
    let Some(census) = census() else { return };
    let id = hash.and_then(|h| {
        let known = index()?.lookup(h);
        if result.is_ok() && !known.is_empty() {
            let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
            let made = made.get_or_insert_with(Default::default);
            for k in known {
                let size = (k.width as u32, k.height as u32);
                let kept = made.entry(k.id).or_insert(size);
                if size.0 as u64 * size.1 as u64 > kept.0 as u64 * kept.1 as u64 {
                    *kept = size;
                }
            }
        }
        known.first().map(|k| (k.id, known.len()))
    });
    let row = Created { ms: elapsed_ms(), desc: *desc, pitch, hash, id, replaced, ok: result.is_ok() };
    census.lock().unwrap_or_else(|e| e.into_inner()).created.push(row);
}

unsafe fn count_view(resource: *mut c_void, desc: &D3D11_SHADER_RESOURCE_VIEW_DESC) {
    let Some(census) = census() else { return };
    let Some(texture) = ID3D11Resource::from_raw_borrowed(&resource).and_then(|r| r.cast::<ID3D11Texture2D>().ok()) else { return };
    let mut texture_desc = D3D11_TEXTURE2D_DESC::default();
    texture.GetDesc(&mut texture_desc);
    *census.lock().unwrap_or_else(|e| e.into_inner()).views.entry((texture_desc.Format.0, desc.Format.0)).or_default() += 1;
}

/// Logs how many of the mods' textures have been made so far, if that has
/// changed since it was last logged.
pub fn log_replaced() {
    static LOGGED: AtomicU64 = AtomicU64::new(0);
    let count = REPLACED_COUNT.load(Ordering::Relaxed);
    if LOGGED.swap(count, Ordering::Relaxed) != count {
        log!(
            "mods: {count} textures made so far: {:.1} MB of pixels, {:.2} s spent reading and creating them (off the game's threads)",
            REPLACED_BYTES.load(Ordering::Relaxed) as f64 / 1048576.0,
            REPLACED_MICROS.load(Ordering::Relaxed) as f64 / 1e6
        );
    }
}

/// Writes everything recorded so far to `<dir>/textures.csv` and a summary to
/// the log. Called when a capture is requested.
pub fn write_census(dir: &Path) {
    log_replaced();
    let Some(census) = census() else { return };
    let census = census.lock().unwrap_or_else(|e| e.into_inner());
    let mut csv = String::from("ms,width,height,format,mips,array,usage,bind,misc,has_data,pitch,hash,id,ids_sharing,replaced,ok\n");
    for c in &census.created {
        let d = &c.desc;
        csv.push_str(&format!(
            "{},{},{},{},{},{},{},{:#x},{:#x},{},{},{},{},{},{},{}\n",
            c.ms,
            d.Width,
            d.Height,
            d.Format.0,
            d.MipLevels,
            d.ArraySize,
            d.Usage.0,
            d.BindFlags,
            d.MiscFlags,
            c.pitch.is_some() as u8,
            c.pitch.unwrap_or(0),
            c.hash.map(|h| format!("{h:016x}")).unwrap_or_default(),
            c.id.map(|(id, _)| format!("{id:08x}")).unwrap_or_default(),
            c.id.map_or(0, |(_, n)| n),
            c.replaced as u8,
            c.ok as u8,
        ));
    }
    if let Err(e) = std::fs::write(dir.join("textures.csv"), csv) {
        log!("couldn't write the texture census: {e}");
    }
    let count = |f: fn(&Created) -> bool| census.created.iter().filter(|c| f(c)).count();
    log!(
        "texture census: {} created, {} with pixel data, {} hashed, {} identified, {} with a mod's texture",
        census.created.len(),
        count(|c| c.pitch.is_some()),
        count(|c| c.hash.is_some()),
        count(|c| c.id.is_some()),
        count(|c| c.replaced)
    );
    let views: Vec<String> = census.views.iter().map(|((texture, view), n)| format!("{texture}->{view} x{n}")).collect();
    log!("shader resource views by (texture format -> view format): {}", views.join(", "));
}
