//! Uploading the game's DDS textures as-is: BC blocks go to the GPU without
//! decoding.
//!
//! The texture index rarely marks anything sRGB, so color-ness is decided by
//! the material slot instead. Every texture whose format has an sRGB twin is
//! created with that twin as an extra view format, and [`GpuTexture`]
//! exposes both views.

use na_formats::dds::{Format, Texture};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct GpuTexture {
    pub texture: wgpu::Texture,
    /// The data as stored (linear unless the index says sRGB).
    pub view: wgpu::TextureView,
    /// The same data decoded as sRGB, where the format allows it.
    pub srgb_view: Option<wgpu::TextureView>,
}

impl GpuTexture {
    /// The view for color data (albedo): sRGB-decoded when possible.
    pub fn color_view(&self) -> &wgpu::TextureView {
        self.srgb_view.as_ref().unwrap_or(&self.view)
    }
}

/// (linear format, its sRGB twin)
fn formats(f: Format) -> (wgpu::TextureFormat, Option<wgpu::TextureFormat>) {
    use wgpu::TextureFormat as T;
    match f {
        Format::Bc1 => (T::Bc1RgbaUnorm, Some(T::Bc1RgbaUnormSrgb)),
        Format::Bc2 => (T::Bc2RgbaUnorm, Some(T::Bc2RgbaUnormSrgb)),
        Format::Bc3 => (T::Bc3RgbaUnorm, Some(T::Bc3RgbaUnormSrgb)),
        Format::Bc4 => (T::Bc4RUnorm, None),
        Format::Bc5 => (T::Bc5RgUnorm, None),
        Format::Bc6h => (T::Bc6hRgbUfloat, None),
        Format::Bc7 => (T::Bc7RgbaUnorm, Some(T::Bc7RgbaUnormSrgb)),
        Format::Rgba8 => (T::Rgba8Unorm, Some(T::Rgba8UnormSrgb)),
        Format::Bgra8 => (T::Bgra8Unorm, Some(T::Bgra8UnormSrgb)),
        Format::R8 => (T::R8Unorm, None),
    }
}

/// The textures that are on the GPU, by what tells one from another, each
/// for as long as some model uses it.
///
/// The game's models share textures by the hundred (a tile's concrete is
/// its neighbour's too). With a copy for every model that used one, two
/// minutes of walking about the city put our renderer's share of an 8 GB
/// card's memory from 1.6 GB to 3.9 GB, and the card began to page
/// (2026-10-13).
pub type Shared = Arc<Mutex<HashMap<u64, Weak<Streamed>>>>;

/// A model's texture, of which the GPU holds only the mips that what is
/// drawn reads, when it is large enough for that to matter: the rest wait
/// in system memory (`source`) until something comes near enough to read
/// them. Which mips are read is worked out from how far each surface is
/// and how densely its texture is laid on it (`crate::stream`), as the
/// sampler itself would pick them, and a mip sharper than that is always
/// kept too.
///
/// A 4096 texture (21 MB in BC7) seen from 30 m needs no more than its
/// 1024 mip (1.4 MB).
pub struct Streamed {
    label: String,
    /// Every mip, for a texture that is streamed; `None` for one that is
    /// always whole on the GPU.
    source: Option<Texture>,
    /// What the GPU has, and which of the source's mips is its first.
    resident: Mutex<(Arc<GpuTexture>, u32)>,
    /// Its small mips, which stay (what rays see of a texture is 64 texels
    /// a side).
    floor: Option<GpuTexture>,
    /// Counts the changes of `resident`: a material bound to it binds it
    /// anew when this has moved on.
    generation: AtomicU64,
    plan: Mutex<Plan>,
}

/// What the planner has made of a streamed texture lately.
struct Plan {
    /// The sharpest mip this round's surfaces read (none seen: `None`).
    round: Option<u32>,
    /// When what the GPU holds was last all needed (its first mip read).
    since: Instant,
    /// A change asked of the worker, not yet made.
    asked: Option<u32>,
}

/// Textures of which no side is this long are always whole on the GPU.
pub const STREAMED_FROM: u32 = 1024;
/// The GPU always keeps at least this much of a streamed texture (its
/// longest side), so nothing far away is ever waited for.
const KEPT_SIDE: u32 = 256;
/// The side of a streamed texture's `floor`.
const FLOOR_SIDE: u32 = 128;
/// How long mips no longer read stay on the GPU before they are let go:
/// what is left behind for a moment isn't uploaded again on coming back.
const HOLD: Duration = Duration::from_secs(3);

/// Counts every change of any streamed texture's residency.
static CHANGES: AtomicU64 = AtomicU64::new(0);
/// Changes asked for that add mips, and that take them away.
pub static UPS: AtomicU64 = AtomicU64::new(0);
pub static DOWNS: AtomicU64 = AtomicU64::new(0);

/// Moves on whenever a streamed texture's mips on the GPU change: models
/// then rebind their materials ([`crate::model::GpuModel::rebind`]).
pub fn changes() -> u64 {
    CHANGES.load(Ordering::Relaxed)
}

/// While set, every streamed texture is wanted whole (the in-game bridge's
/// `textures.full` file: for comparing pictures).
pub static WHOLE: AtomicBool = AtomicBool::new(false);

impl Streamed {
    /// What the GPU holds of it now.
    pub fn current(&self) -> Arc<GpuTexture> {
        self.resident.lock().unwrap_or_else(|e| e.into_inner()).0.clone()
    }

    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// A copy of it that never changes: for rays, which see it small.
    pub fn lasting(&self) -> GpuTexture {
        self.floor.clone().unwrap_or_else(|| (*self.current()).clone())
    }

    pub fn streams(&self) -> bool {
        self.source.is_some()
    }

    /// The longest side of all of it.
    pub fn side(&self) -> u32 {
        match &self.source {
            Some(source) => source.width.max(source.height),
            None => {
                let texture = &self.current().texture;
                texture.width().max(texture.height())
            }
        }
    }

    /// For the planner: this round, something reads its mips from `first`.
    pub(crate) fn need(&self, first: u32) {
        if self.source.is_none() {
            return;
        }
        let mut plan = self.plan.lock().unwrap_or_else(|e| e.into_inner());
        plan.round = Some(plan.round.map_or(first, |round| round.min(first)));
    }

    /// The last first mip the GPU may hold of it: no side shorter than
    /// [`KEPT_SIDE`], and whole blocks.
    fn last_first(&self) -> u32 {
        let Some(source) = &self.source else { return 0 };
        let mut first = 0;
        while first + 1 < source.mip_count {
            let (w, h) = source.mip_extent(first + 1);
            if w.max(h) < KEPT_SIDE || (source.format.block_bytes().is_some() && (w % 4 != 0 || h % 4 != 0)) {
                break;
            }
            first += 1;
        }
        first
    }

    /// Bytes on the GPU now, and if it were whole.
    pub fn bytes(&self) -> (u64, u64) {
        let resident = self.resident.lock().unwrap_or_else(|e| e.into_inner());
        let Some(source) = &self.source else {
            let t = &resident.0.texture;
            let all = (0..t.mip_level_count()).map(|m| mip_bytes(t.format(), t.width() >> m, t.height() >> m)).sum::<u64>() * t.depth_or_array_layers() as u64;
            return (all, all);
        };
        let from = |first: u32| (first..source.mip_count).map(|m| source.format.image_size(source.mip_extent(m).0, source.mip_extent(m).1) as u64).sum::<u64>();
        (from(resident.1), from(0))
    }
}

fn mip_bytes(format: wgpu::TextureFormat, w: u32, h: u32) -> u64 {
    let (w, h) = (w.max(1), h.max(1));
    let (bw, bh) = format.block_dimensions();
    format.block_copy_size(None).map_or(0, |size| (w.div_ceil(bw) * h.div_ceil(bh)) as u64 * size as u64)
}

/// Makes the changes the planner asks for, on a thread of its own: a
/// texture's new set of mips is made from its source and takes the old
/// one's place.
pub(crate) struct Streamer {
    jobs: Mutex<std::sync::mpsc::Sender<(Weak<Streamed>, u32)>>,
}

impl Streamer {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Streamer {
        let (send, jobs) = std::sync::mpsc::channel::<(Weak<Streamed>, u32)>();
        let (device, queue) = (device.clone(), queue.clone());
        std::thread::Builder::new()
            .name("na-texture-streamer".into())
            .spawn(move || {
                while let Ok(job) = jobs.recv() {
                    // What is waited for (more mips) before what frees memory.
                    let mut waiting: Vec<(Weak<Streamed>, u32)> = std::iter::once(job).chain(jobs.try_iter()).collect();
                    waiting.sort_by_key(|(texture, first)| texture.upgrade().is_none_or(|t| *first >= t.resident.lock().unwrap_or_else(|e| e.into_inner()).1));
                    for (texture, first) in waiting {
                    let Some(texture) = texture.upgrade() else { continue };
                    let Some(source) = &texture.source else { continue };
                    match upload_from(&device, &queue, source, first, &texture.label) {
                        Ok(made) => {
                            *texture.resident.lock().unwrap_or_else(|e| e.into_inner()) = (Arc::new(made), first);
                            texture.generation.fetch_add(1, Ordering::Relaxed);
                            CHANGES.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(e) => log::warn!("{}: its mips from {first} can't be made: {e:#}", texture.label),
                    }
                    texture.plan.lock().unwrap_or_else(|e| e.into_inner()).asked = None;
                    }
                }
            })
            .expect("the texture streamer's thread starts");
        Streamer { jobs: Mutex::new(send) }
    }

    /// Ends a round of the planner's: each streamed texture that was seen
    /// gets the mips its surfaces read, at once if it has fewer, after
    /// [`HOLD`] if it has more. A texture nothing drew this round keeps
    /// what it has: what the game isn't drawing may be just behind the
    /// camera.
    pub(crate) fn settle(&self, shared: &Shared) {
        let now = Instant::now();
        let whole = WHOLE.load(Ordering::Relaxed);
        // (Never waited for on the frame's thread: busy, and the round is
        // left for the next.)
        let Ok(held) = shared.try_lock() else { return };
        let live: Vec<Arc<Streamed>> = held.values().filter_map(Weak::upgrade).filter(|t| t.streams()).collect();
        drop(held);
        for texture in live {
            let first = texture.resident.lock().unwrap_or_else(|e| e.into_inner()).1;
            let mut plan = texture.plan.lock().unwrap_or_else(|e| e.into_inner());
            let round = plan.round.take();
            let round = if whole { Some(0) } else { round };
            let (Some(round), None) = (round.map(|round| round.min(texture.last_first())), plan.asked) else { continue };
            let wanted = if round < first {
                Some(round)
            } else if round == first {
                plan.since = now;
                None
            } else {
                (now - plan.since > HOLD).then_some(round)
            };
            if let Some(wanted) = wanted {
                if wanted < first { &UPS } else { &DOWNS }.fetch_add(1, Ordering::Relaxed);
                log::debug!("{}: mips from {wanted} on the GPU (were from {first})", texture.label);
                plan.asked = Some(wanted);
                plan.since = now;
                let _ = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).send((Arc::downgrade(&texture), wanted));
            }
        }
    }
}

/// Of every texture models have: how many are streamed, and the bytes the
/// GPU holds of them all and would if all were whole.
pub fn residency(shared: &Shared) -> Option<(usize, u64, u64)> {
    let live: Vec<Arc<Streamed>> = shared.try_lock().ok()?.values().filter_map(Weak::upgrade).collect();
    let streamed = live.iter().filter(|t| t.streams()).count();
    let (held, whole) = live.iter().map(|t| t.bytes()).fold((0, 0), |(a, b), (c, d)| (a + c, b + d));
    Some((streamed, held, whole))
}

/// `tex` on the GPU: the one already there under `key`, or else uploaded
/// now and kept under it. `key` has to say all that could make two
/// textures differ: [`content_key`] or [`texture_key`] makes one. A
/// `streamable` texture of [`STREAMED_FROM`] or more a side is kept in
/// system memory too, for [`Streamed`] to take mips from.
pub fn upload_shared(device: &wgpu::Device, queue: &wgpu::Queue, shared: &Shared, key: u64, tex: &Texture, label: &str, streamable: bool) -> anyhow::Result<Arc<Streamed>> {
    // The list isn't held while uploading: an upload waits for the frame
    // being recorded, which may look at the list ([`Streamer::settle`]).
    if let Some(found) = shared.lock().unwrap_or_else(|e| e.into_inner()).get(&key).and_then(Weak::upgrade) {
        return Ok(found);
    }
    let streams = streamable && tex.width.max(tex.height) >= STREAMED_FROM && tex.layers == 1 && !tex.cube && tex.mip_count > 1;
    let floor = streams
        .then(|| (0..tex.mip_count).find(|&m| {
            let (w, h) = tex.mip_extent(m);
            w.max(h) <= FLOOR_SIDE && (tex.format.block_bytes().is_none() || (w % 4 == 0 && h % 4 == 0))
        }))
        .flatten()
        .and_then(|first| upload_from(device, queue, tex, first, label).ok());
    let made = Arc::new(Streamed {
        label: label.to_owned(),
        source: streams.then(|| tex.clone()),
        resident: Mutex::new((Arc::new(upload(device, queue, tex, label)?), 0)),
        floor,
        generation: AtomicU64::new(0),
        plan: Mutex::new(Plan { round: None, since: Instant::now(), asked: None }),
    });
    let mut held = shared.lock().unwrap_or_else(|e| e.into_inner());
    // (Another loader may have made the same meanwhile: one is kept.)
    if let Some(found) = held.get(&key).and_then(Weak::upgrade) {
        return Ok(found);
    }
    held.insert(key, Arc::downgrade(&made));
    // Now and then, what nobody uses any more is struck off the list.
    if held.len() % 128 == 0 {
        held.retain(|_, texture| texture.strong_count() > 0);
    }
    Ok(made)
}

/// A key for [`upload_shared`]: `name` (the game's number for a texture, or
/// a file's path), and what a replacement of the same name could differ in.
pub fn texture_key(name: impl std::hash::Hash, tex: &Texture) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    name.hash(&mut hasher);
    (tex.width, tex.height, tex.layers, tex.mip_count, tex.srgb, tex.data.len()).hash(&mut hasher);
    hasher.finish()
}

/// A key for [`upload_shared`] by what a texture holds, every mip of it:
/// the game keeps many of its images under two numbers or more (3344 of
/// 15362 in its archives), and a replacement may stand in for several.
pub fn content_key(tex: &Texture) -> u64 {
    texture_key(na_formats::identify::ContentHasher::of(&tex.data), tex)
}

/// The most of a texture's pixels uploaded as one piece (see [`upload`]).
const UPLOAD_BAND_BYTES: u32 = 4 << 20;

pub fn upload(device: &wgpu::Device, queue: &wgpu::Queue, tex: &Texture, label: &str) -> anyhow::Result<GpuTexture> {
    upload_from(device, queue, tex, 0, label)
}

/// [`upload`] of `tex`'s mips from `first` on: a texture as large as its
/// mip `first`.
pub fn upload_from(device: &wgpu::Device, queue: &wgpu::Queue, tex: &Texture, first: u32, label: &str) -> anyhow::Result<GpuTexture> {
    let (linear, srgb) = formats(tex.format);
    let (base, other) = match (tex.srgb, srgb) {
        (true, Some(s)) => (s, Some(linear)),
        (_, s) => (linear, s),
    };
    let (width, height) = tex.mip_extent(first);
    if tex.format.block_bytes().is_some() {
        anyhow::ensure!(width % 4 == 0 && height % 4 == 0, "{label}: {width}x{height} isn't a multiple of the 4x4 block size");
    }
    // A cubemap is uploaded whole but only its first face is viewed
    // here.
    let size = wgpu::Extent3d { width, height, depth_or_array_layers: tex.layers };
    let max_mips = 32 - width.max(height).leading_zeros();
    let mip_count = tex.mip_count.saturating_sub(first).clamp(1, max_mips);
    let piece = crate::gpu::upload_piece("making a texture");
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: mip_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: base,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: other.as_slice(),
    });

    drop(piece);
    for layer in 0..tex.layers {
        for mip in 0..mip_count {
            let (w, h) = tex.mip_extent(first + mip);
            let (bytes_per_row, rows, row_height) = match tex.format.block_bytes() {
                Some(block) => (w.div_ceil(4) * block as u32, h.div_ceil(4), 4),
                None => (w * tex.format.pixel_bytes().unwrap() as u32, h, 1),
            };
            // A band of rows at a time, each a piece of its own: a mip of an
            // upscaled texture is tens of megabytes, which the frame being
            // recorded waited for whole (`crate::gpu::upload_piece`).
            let data = tex.level(layer, first + mip);
            let band = (UPLOAD_BAND_BYTES / bytes_per_row.max(1)).max(1);
            let mut row = 0;
            while row < rows {
                let count = band.min(rows - row);
                let bytes = &data[(row * bytes_per_row) as usize..((row + count) * bytes_per_row) as usize];
                let _piece = crate::gpu::upload_piece("a texture's band");
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: mip,
                        origin: wgpu::Origin3d { x: 0, y: row * row_height, z: layer },
                        aspect: wgpu::TextureAspect::All,
                    },
                    bytes,
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bytes_per_row), rows_per_image: Some(count) },
                    wgpu::Extent3d { width: w, height: (count * row_height).min(h - row * row_height), depth_or_array_layers: 1 }.physical_size(base),
                );
                row += count;
            }
        }
    }

    let view_as = |format| {
        texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some(label),
            format: Some(format),
            dimension: Some(wgpu::TextureViewDimension::D2),
            array_layer_count: Some(1),
            ..Default::default()
        })
    };
    Ok(GpuTexture { view: view_as(linear), srgb_view: srgb.map(view_as), texture })
}

/// A 1×1 RGBA8 texture of one color, for material slots with nothing bound.
/// A square table of RGBA bytes, `size` a side, read as it is (linear).
pub fn table(device: &wgpu::Device, queue: &wgpu::Queue, size: u32, rgba: Vec<u8>, label: &str) -> GpuTexture {
    let tex = Texture { width: size, height: size, mip_count: 1, layers: 1, cube: false, format: Format::Rgba8, srgb: false, data: rgba };
    upload(device, queue, &tex, label).expect("an RGBA8 table uploads")
}

pub fn solid(device: &wgpu::Device, queue: &wgpu::Queue, rgba: [u8; 4], label: &str) -> GpuTexture {
    let tex = Texture {
        width: 1,
        height: 1,
        mip_count: 1,
        layers: 1,
        cube: false,
        format: Format::Rgba8,
        srgb: false,
        data: rgba.to_vec(),
    };
    upload(device, queue, &tex, label).expect("1x1 RGBA8 upload can't fail")
}
