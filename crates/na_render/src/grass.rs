//! Grass grown on the GPU.
//!
//! The game's grass is a handful of models, each a patch a few metres
//! across, placed wherever grass grows. Here a patch is drawn as blades
//! instead: thousands of them, none of them stored. What is kept of a patch
//! model is where its blades stand and how tall ([`TurfSource`], read from
//! the model once: a [`Turf`] on the GPU), and each frame only where the
//! patches are (a [`Lawn`]: one instance a patch). Every vertex of every
//! blade is worked out in the vertex shader from its number
//! (`shaders/grass_blades.wgsl`): which blade, which root, how tall, which
//! way it leans, where the wind has it now.
//!
//! **Thinning.** A turf's roots are stored shuffled, so that any first few
//! of them are an even scattering of the patch. Up close a patch draws the
//! first [`GrassSettings::density`] of them; with distance the shader keeps
//! fewer and widens what it keeps, each blade shrinking into the ground
//! before it goes, so that nothing pops. So that far patches don't pay for
//! vertices they then throw away, each frame's patches are sorted into
//! bands by distance, and each band draws only as many blades as its nearest
//! patch can keep.
//!
//! **Shadows.** The same blades, in the same wind, drawn into the nearest
//! shadow cascades (the ones that are drawn afresh often enough for what
//! moves), turned to face the light and no narrower than a texel.
//!
//! **How many.** As many blades as [`GrassSettings::tall`] says, up to
//! twice a patch's roots: a root's second blade stands a little way off
//! from its first.
//!
//! **Colour.** No two blades alike: each is tinted by where it stands (two
//! scales of noise over the ground, from deep blue-green through lush to
//! olive and yellow) and by its own numbers, and a few go to straw.
//!
//! **Rays** ([`GrassRays`], [`GrassSettings::rays`]): the blades within
//! [`RAY_REACH`] of the eye, fewer of them and each wider, grown by a compute
//! pass as one triangle each into a bottom level of the ray world built anew
//! each frame: the light in the shade, paths and reflections meet them (rays
//! towards the sun leave them out: the shadow maps cast the grass).
//!
//! **Kinds** ([`GrassSettings::kind`]): the same blades with another look:
//! another palette, taller or shorter, combed by the wind, or as the game's
//! own patch is (a few broad blades). No kind costs more than our own.

use crate::culling::{transform_aabb, Frustum, VIEWS};
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use na_formats::model::ModelAsset;
use std::cell::Cell;

/// The most roots a turf holds: what a patch draws at full density.
pub const MAX_BLADES: u32 = 6144;
const BLADE_VERTICES: u32 = 7;
const BLADE_INDICES: u32 = 15;
/// The most blades a patch draws: twice its roots.
const MOST_BLADES: u32 = 2 * MAX_BLADES;
/// The kind that is the game's own grass ([`GrassSettings::kind`]), and the
/// share of the blades it grows (`count` of its look in
/// `shaders/grass_blades.wgsl`): only those are drawn.
const ORIGINAL: u32 = 4;
const ORIGINAL_SHARE: f32 = 0.06;

/// The share of a patch's blades each distance band draws, nearest first.
const BAND_SHARES: [f32; 4] = [1.0, 0.56, 0.3, 0.16];
/// Where thinning begins and where it is complete, in metres, and the share
/// of the blades left by then.
const THIN: (f32, f32, f32) = (10.0, 85.0, 0.14);
/// A cascade whose box is wider than this many metres gets no grass: a
/// blade would be a fraction of a texel there.
const SHADOW_REACH: f32 = 64.0;
/// How far from the foot of the game's blade or card its roots are
/// scattered, in metres, at the most.
const SPREAD: f32 = 0.34;
/// How wide a blade is at its foot, in metres, at full density up close.
const BLADE_WIDTH: f32 = 0.013;

/// The game's patches of grass (`bg/bgd000` and the like): the models that
/// are grown as blades instead. (Not its reeds, `bgd008`, which have seed
/// heads no blade has, nor its flowers.)
pub const PATCHES: [&str; 3] = ["bgd000", "bgd001", "bgd010"];

/// Whether a model (`bg/bgd000`, or `bg/bgd000:bgd000.wmb`) is a patch of
/// grass.
pub fn is_grass(model: &str) -> bool {
    let bundle = model.split(':').next().unwrap_or(model);
    bundle.strip_prefix("bg/").is_some_and(|stem| PATCHES.contains(&stem))
}

/// How the grass is grown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GrassSettings {
    /// The share of each turf's roots that grow a blade up close, at a
    /// `tall` of 1. 0: none at all. (A lower one is fewer, wider
    /// blades: the quality setting.)
    pub density: f32,
    /// How many blades grow, as a multiple of `density`: 0 none, up to 2.
    pub tall: f32,
    /// What kind of grass, numbered as `na_config::GrassKind` numbers them
    /// (`grass_kind` in `shaders/grass_blades.wgsl` says what each is): 0
    /// our lush green, 1 the game's colours, ..., 4 the game's own grass in
    /// colour and shape, 5 varies by where it grows.
    pub kind: u32,
    /// Whether the blades cast shadows.
    pub shadows: bool,
    /// The widest cascade (its box, in metres) the blades cast into, and
    /// the share of the blades each cascade would take that it does take.
    pub shadow_reach: f32,
    pub shadow_share: f32,
    /// How far the wind pushes a blade's tip, as a share of its height.
    pub wind: f32,
    /// What bends the grass this frame (the unused ones of no reach): it
    /// goes into a map of the ground around the camera that remembers, so
    /// that the grass rises again a moment after whoever passed.
    pub stamps: [GrassStamp; STAMPS],
    /// Seconds since the frame before, for the map: how far the grass has
    /// risen since.
    pub dt: f32,
    /// Whether the blades are in the ray world ([`GrassRays`]): the setting
    /// "Grass in ray tracing", for when they cost too much.
    pub rays: bool,
}

/// How many [`GrassSettings::stamps`] there can be.
pub const STAMPS: usize = 64;

/// One thing that bends the grass ([`GrassSettings::stamps`]; `Stamp` in
/// `shaders/grass_press.wgsl`): blades within its reach lean away from it
/// and are pressed down, most right beside it, or are swept one way (a
/// sword swung over them), or a ring of them is pushed out (a blast
/// spreading).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub struct GrassStamp {
    /// Where (x, y, z), and how far it reaches in metres (0: no stamp).
    pub at: [f32; 4],
    /// Which way it sweeps the blades (x, y: over the ground's x and z),
    /// how hard it pushes them away from where it is, and how far it
    /// presses them down (0 to 1). As shares of a blade's height: 0.6 is
    /// someone standing there.
    pub push: [f32; 4],
    /// x: only a ring this wide, `at`'s reach out from where it is.
    pub ring: [f32; 4],
}

impl GrassStamp {
    pub const NONE: GrassStamp = GrassStamp { at: [0.0; 4], push: [0.0; 4], ring: [0.0; 4] };
}

/// The map of what has bent the grass: so many cells to a side, each so
/// many metres across, around the camera.
const PRESS_CELLS: u32 = 256;
const PRESS_CELL: f32 = 0.25;

impl Default for GrassSettings {
    fn default() -> Self {
        GrassSettings { density: 0.5, tall: 1.0, kind: 0, shadows: true, shadow_reach: SHADOW_REACH, shadow_share: 1.0, wind: 0.16, stamps: [GrassStamp::NONE; STAMPS], dt: 1.0 / 60.0, rays: true }
    }
}

/// Mirrors `Pressing` in `shaders/grass_press.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PressingUniform {
    origin: [i32; 4],
    step: [f32; 4],
    stamps: [GrassStamp; STAMPS],
}

/// Mirrors `Turf` in `shaders/grass_blades.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct TurfUniform {
    foot: [f32; 4],
    tip: [f32; 4],
    count: [f32; 4],
}

/// Mirrors `Growing` in `shaders/grass_blades.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GrowingUniform {
    eye: [f32; 4],
    thin: [f32; 4],
    wind: [f32; 4],
    screen: [f32; 4],
    press: [f32; 4],
    look: [f32; 4],
    before: [f32; 4],
}

/// What it takes to put a turf on the GPU. Cheap to clone, so a loader
/// thread can have its own.
#[derive(Clone)]
pub struct GrassKit {
    layout: wgpu::BindGroupLayout,
    growing: wgpu::Buffer,
    /// The map of what has bent the grass, now and the frame before.
    press: wgpu::Buffer,
}

/// A patch model's grass, read from the model: where its blades stand.
#[derive(Debug, Clone, PartialEq)]
pub struct TurfSource {
    /// Each blade's foot in the model's own space, and its height;
    /// shuffled.
    pub roots: Vec<[f32; 4]>,
    /// The grass's colour at a blade's foot and at its tip, linear.
    pub foot: [f32; 3],
    pub tip: [f32; 3],
    /// How far its blades lean, as a share of their height.
    pub lean: f32,
    pub bounds: (Vec3, Vec3),
}

/// A small generator of the numbers a turf is scattered by: the same turf
/// every time.
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> f32 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// One blade or one card of the model: its foot's two ends, how tall it
/// stands, and the colours of its vertices at the foot and at the top.
struct Tuft {
    ends: [Vec3; 2],
    height: f32,
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

impl TurfSource {
    /// The grass of a model's most detailed level: every blade or card of
    /// it that a plant's material draws becomes roots along its foot, as
    /// many as its width has room for, of [`MAX_BLADES`] in all. `None` for
    /// a model with no such thing.
    pub fn from_model(asset: &ModelAsset) -> Option<TurfSource> {
        let wmb = &asset.wmb;
        let lod = wmb.main_lod()?;
        let mut tufts: Vec<Tuft> = Vec::new();
        // The colour the model's texture has where its vertices are: summed
        // by how far up its blade each is (the vertex colour's red, which
        // is what the game's wind moves it by).
        let (mut foot, mut tip) = ([0.0f64; 4], [0.0f64; 4]);
        for (batch, draw) in wmb.lod_draws(lod) {
            let material = wmb.materials.get(draw.material as usize)?;
            if !material.shader.to_ascii_uppercase().starts_with("PLT") {
                continue;
            }
            let group = wmb.vertex_groups.get(batch.vertex_group as usize)?;
            let indices = group.indices.get(batch.index_start as usize..(batch.index_start + batch.index_count) as usize)?;
            // Vertices that share a place are one: a blade's triangles hang
            // together by them.
            let mut parent: Vec<u32> = (0..group.vertices.len() as u32).collect();
            fn find(parent: &mut [u32], mut v: u32) -> u32 {
                while parent[v as usize] != v {
                    parent[v as usize] = parent[parent[v as usize] as usize];
                    v = parent[v as usize];
                }
                v
            }
            let mut by_place: std::collections::HashMap<[i32; 3], u32> = std::collections::HashMap::new();
            let mut used: Vec<u32> = indices.to_vec();
            used.sort_unstable();
            used.dedup();
            for &v in &used {
                let p = group.vertices.get(v as usize)?.position;
                let place = [(p[0] * 2000.0).round() as i32, (p[1] * 2000.0).round() as i32, (p[2] * 2000.0).round() as i32];
                let first = *by_place.entry(place).or_insert(v);
                let (a, b) = (find(&mut parent, first), find(&mut parent, v));
                parent[b as usize] = a;
            }
            for triangle in indices.chunks_exact(3) {
                let a = find(&mut parent, triangle[0]);
                for &other in &triangle[1..] {
                    let b = find(&mut parent, other);
                    parent[b as usize] = a;
                }
            }
            let mut pieces: std::collections::BTreeMap<u32, Vec<u32>> = std::collections::BTreeMap::new();
            for &v in &used {
                pieces.entry(find(&mut parent, v)).or_default().push(v);
            }
            let colours = material.texture("g_AlbedoMap").and_then(|id| asset.textures.get(&id)).and_then(Swatch::of);
            // Each piece's foot and height, by the vertex that stands for it.
            let mut spans: std::collections::HashMap<u32, (f32, f32)> = std::collections::HashMap::new();
            for (piece, vertices) in &pieces {
                let at = |v: u32| Vec3::from(group.vertices[v as usize].position);
                let (low, high) = vertices.iter().fold((f32::MAX, f32::MIN), |(low, high), &v| (low.min(at(v).y), high.max(at(v).y)));
                let height = high - low;
                if height < 0.04 {
                    continue;
                }
                // Its foot: the lowest of it, and the two of those furthest
                // apart.
                let feet: Vec<Vec3> = vertices.iter().map(|&v| at(v)).filter(|p| p.y <= low + 0.12 * height).collect();
                let mut ends = [feet[0], feet[0]];
                for _ in 0..2 {
                    for p in &feet {
                        if p.distance_squared(ends[0]) > ends[1].distance_squared(ends[0]) {
                            ends[1] = *p;
                        }
                    }
                    ends.swap(0, 1);
                }
                tufts.push(Tuft { ends, height });
                spans.insert(*piece, (low, height));
            }
            // The colours: the texture's, at a few points of every triangle,
            // each counted by the triangle's size and by how far up its
            // piece the point is.
            let Some(colours) = &colours else { continue };
            const POINTS: [[f32; 3]; 7] =
                [[0.34, 0.33, 0.33], [0.6, 0.2, 0.2], [0.2, 0.6, 0.2], [0.2, 0.2, 0.6], [0.45, 0.45, 0.1], [0.1, 0.45, 0.45], [0.45, 0.1, 0.45]];
            for triangle in indices.chunks_exact(3) {
                let Some(&(low, height)) = spans.get(&find(&mut parent, triangle[0])) else { continue };
                let corners = [0, 1, 2].map(|i| &group.vertices[triangle[i] as usize]);
                let places = corners.map(|corner| Vec3::from(corner.position));
                let area = (places[1] - places[0]).cross(places[2] - places[0]).length() as f64;
                for point in POINTS {
                    let uv = [0, 1].map(|axis| (0..3).map(|i| corners[i].uv[0][axis] * point[i]).sum::<f32>());
                    let Some(colour) = colours.at(uv) else { continue };
                    let y: f32 = (0..3).map(|i| places[i].y * point[i]).sum();
                    let up = ((y - low) / height).clamp(0.0, 1.0) as f64;
                    for (sum, weight) in [(&mut foot, (1.0 - up) * area), (&mut tip, up * area)] {
                        for c in 0..3 {
                            sum[c] += colour[c] as f64 * weight;
                        }
                        sum[3] += weight;
                    }
                }
            }
        }
        if tufts.is_empty() {
            return None;
        }
        // Roots along every foot, by its width: a card of grass is a row of
        // blades, a modelled blade is a few standing close.
        let weight = |tuft: &Tuft| tuft.ends[0].distance(tuft.ends[1]).max(0.05);
        let total: f32 = tufts.iter().map(weight).sum();
        let mut dice = Dice(tufts.len() as u64 * 0x1234_5678_9abc + (total * 1000.0) as u64);
        let mut roots: Vec<[f32; 4]> = Vec::with_capacity(MAX_BLADES as usize);
        let mut owed = 0.0f32;
        for tuft in &tufts {
            owed += weight(tuft) / total * MAX_BLADES as f32;
            let wide = tuft.ends[0].distance(tuft.ends[1]);
            let along = (tuft.ends[1] - tuft.ends[0]).normalize_or(Vec3::X);
            let across = Vec3::new(-along.z, 0.0, along.x);
            // A card's picture is of blades of every height up to its own.
            let card = wide > 0.12;
            while owed >= 1.0 && roots.len() < MAX_BLADES as usize {
                owed -= 1.0;
                // Scattered about the foot, most of them close by and a few
                // a hand or two out: the game's tufts are bunches with bare
                // ground between, and a lawn of bunches looks planted.
                let (turn, out) = (dice.next() * std::f32::consts::TAU, SPREAD * dice.next() * dice.next().sqrt());
                let spot = tuft.ends[0].lerp(tuft.ends[1], dice.next()) + (across * turn.cos() + along * turn.sin()) * out;
                let height = tuft.height * if card { 0.45 + 0.5 * dice.next() } else { 0.8 + 0.2 * dice.next() };
                roots.push([spot.x, tuft.ends[0].y.min(tuft.ends[1].y), spot.z, height.clamp(0.06, 1.8)]);
            }
        }
        if roots.is_empty() {
            return None;
        }
        // Shuffled, so that any first few are spread over the whole patch.
        for i in (1..roots.len()).rev() {
            roots.swap(i, (dice.next() * (i + 1) as f32) as usize % (i + 1));
        }
        let (low, high) = roots.iter().fold((Vec3::MAX, Vec3::MIN), |(low, high), root| {
            let foot = Vec3::new(root[0], root[1], root[2]);
            (low.min(foot - Vec3::splat(0.3)), high.max(foot + Vec3::new(0.3, root[3] * 1.3, 0.3)))
        });
        let mean = |sum: [f64; 4], otherwise: [f32; 3]| if sum[3] > 0.0 { std::array::from_fn(|c| (sum[c] / sum[3]) as f32) } else { otherwise };
        Some(TurfSource { roots, foot: mean(foot, [0.03, 0.06, 0.012]), tip: mean(tip, [0.09, 0.16, 0.035]), lean: 0.4, bounds: (low, high) })
    }
}

/// A texture's colours, shrunk to something small to look up in: each cell
/// the mean of what is opaque in it, linear.
struct Swatch {
    size: (usize, usize),
    cells: Vec<Option<[f32; 3]>>,
}

impl Swatch {
    fn of(texture: &na_formats::dds::Texture) -> Option<Swatch> {
        // A small mip, if it has one: quicker, and already averaged.
        let mip = (0..texture.mip_count).rev().find(|&mip| texture.mip_extent(mip).0.min(texture.mip_extent(mip).1) >= 64).unwrap_or(0);
        let (width, height) = texture.mip_extent(mip);
        let pixels = texture.decode_rgba8(0, mip)?;
        let size = ((width as usize).div_ceil(8).max(1), (height as usize).div_ceil(8).max(1));
        let mut sums = vec![[0.0f32; 4]; size.0 * size.1];
        for (i, pixel) in pixels.chunks_exact(4).enumerate() {
            let (x, y) = (i % width as usize, i / width as usize);
            let alpha = pixel[3] as f32 / 255.0;
            if alpha < 0.5 {
                continue;
            }
            let sum = &mut sums[y / 8 * size.0 + x / 8];
            for c in 0..3 {
                sum[c] += srgb_to_linear(pixel[c] as f32 / 255.0);
            }
            sum[3] += 1.0;
        }
        Some(Swatch { size, cells: sums.iter().map(|sum| (sum[3] > 0.0).then(|| [sum[0] / sum[3], sum[1] / sum[3], sum[2] / sum[3]])).collect() })
    }

    fn at(&self, uv: [f32; 2]) -> Option<[f32; 3]> {
        let wrap = |t: f32, size: usize| ((t.rem_euclid(1.0) * size as f32) as usize).min(size - 1);
        self.cells[wrap(uv[1], self.size.1) * self.size.0 + wrap(uv[0], self.size.0)]
    }
}

/// A patch model's grass on the GPU.
pub struct Turf {
    bind: wgpu::BindGroup,
    blades: u32,
    pub(crate) bounds: (Vec3, Vec3),
    /// Its blades' colour on the whole, linear: what the light probes take
    /// the ground under a patch to be ([`crate::ddgi`]).
    pub(crate) colour: [f32; 3],
}

impl Turf {
    pub fn new(device: &wgpu::Device, kit: &GrassKit, source: &TurfSource) -> Turf {
        use wgpu::util::DeviceExt;
        let roots = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("grass-roots"),
            contents: bytemuck::cast_slice(&source.roots),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let uniform = TurfUniform {
            foot: [source.foot[0], source.foot[1], source.foot[2], BLADE_WIDTH],
            tip: [source.tip[0], source.tip[1], source.tip[2], source.lean],
            count: [source.roots.len() as f32, 0.0, 0.0, 0.0],
        };
        let look = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("grass-turf"),
            contents: bytemuck::bytes_of(&uniform),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("grass-turf-bg"),
            layout: &kit.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: look.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: roots.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: kit.growing.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: kit.press.as_entire_binding() },
            ],
        });
        // Most of a blade is nearer its tip's colour than its foot's, and
        // the lit pass takes a little past the tip at the top; and it
        // lights a blade undivided by pi (grass.wgsl), so a blade gives back
        // pi times what its colour says.
        let colour = std::array::from_fn(|c| ((source.foot[c] + (source.tip[c] - source.foot[c]) * 0.7) * 1.1 * std::f32::consts::PI).min(0.9));
        Turf { bind, blades: source.roots.len() as u32, bounds: source.bounds, colour }
    }

    /// How many blades a patch of it has at full density.
    pub fn blades(&self) -> u32 {
        self.blades
    }
}

/// Where the patches of one turf are, this frame.
pub struct Lawn {
    patches: Vec<Mat4>,
    buffer: wgpu::Buffer,
    capacity: usize,
    /// For each view, how many patches of each band its part of the buffer
    /// holds, nearest band first.
    drawn: [Cell<[u32; BAND_SHARES.len()]>; VIEWS],
}

const PATCH_BYTES: u64 = 64;

impl Lawn {
    pub fn new(device: &wgpu::Device, patches: &[Mat4]) -> Lawn {
        let capacity = patches.len().max(8).next_power_of_two();
        Lawn { patches: patches.to_vec(), buffer: Self::buffer(device, capacity), capacity, drawn: Default::default() }
    }

    fn buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("grass-patches"),
            size: capacity as u64 * PATCH_BYTES * VIEWS as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Other patches, in the same buffer if they fit.
    pub fn set(&mut self, device: &wgpu::Device, patches: &[Mat4]) {
        if patches.len() > self.capacity {
            self.capacity = patches.len().next_power_of_two();
            self.buffer = Self::buffer(device, self.capacity);
        }
        self.patches.clear();
        self.patches.extend_from_slice(patches);
        for drawn in &self.drawn {
            drawn.set(Default::default());
        }
    }

    pub fn len(&self) -> usize {
        self.patches.len()
    }

    /// Where the patches are.
    pub(crate) fn patches(&self) -> &[Mat4] {
        &self.patches
    }

    pub fn is_empty(&self) -> bool {
        self.patches.is_empty()
    }

    /// Uploads the patches of `turf` that `frustum` holds, for `view`. With
    /// an `eye` they are sorted into bands by how far from it they are.
    /// Returns how many there were.
    fn cull(&self, queue: &wgpu::Queue, turf: &Turf, view: usize, frustum: &Frustum, eye: Option<Vec3>) -> u32 {
        let mut bands: [Vec<[f32; 16]>; BAND_SHARES.len()] = Default::default();
        for patch in &self.patches {
            let (centre, extent) = transform_aabb(patch, turf.bounds.0, turf.bounds.1);
            if !frustum.intersects(centre, extent) {
                continue;
            }
            let band = eye.map_or(0, |eye| {
                let nearest = ((eye - centre).length() - extent.length()).max(0.0);
                let keep = kept(nearest);
                BAND_SHARES.iter().rposition(|share| *share >= keep).unwrap_or(0)
            });
            bands[band].push(patch.to_cols_array());
        }
        let all: Vec<[f32; 16]> = bands.iter().flatten().copied().collect();
        if !all.is_empty() {
            queue.write_buffer(&self.buffer, view as u64 * self.capacity as u64 * PATCH_BYTES, bytemuck::cast_slice(&all));
        }
        self.drawn[view].set(std::array::from_fn(|band| bands[band].len() as u32));
        all.len() as u32
    }
}

/// The share of a patch's blades kept `away` metres from the camera: what
/// `blade` in the shader keeps.
fn kept(away: f32) -> f32 {
    let t = ((away - THIN.0) / (THIN.1 - THIN.0)).clamp(0.0, 1.0);
    1.0 + (THIN.2 - 1.0) * (t * t * (3.0 - 2.0 * t))
}

/// Which of the grass's pipelines.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum GrassPass {
    /// The depth pre-pass.
    Depth,
    /// Lit, where the pre-pass's depth says this is what shows.
    Lit,
    /// Lit, testing and writing depth: all there is without a pre-pass.
    Alone,
    /// The same two, writing DLSS Ray Reconstruction's guides too.
    LitGuided,
    AloneGuided,
    /// Into a shadow cascade.
    Cast,
}

/// The renderer's part of the grass: its pipelines, and what every turf
/// shares.
pub struct Grass {
    kit: GrassKit,
    depth: wgpu::RenderPipeline,
    lit: wgpu::RenderPipeline,
    alone: wgpu::RenderPipeline,
    lit_guided: wgpu::RenderPipeline,
    alone_guided: wgpu::RenderPipeline,
    caster: wgpu::RenderPipeline,
    indices: wgpu::Buffer,
    /// What brings the map of what has bent the grass up to a frame, and
    /// the map's first cell the frame before (none: nothing in it yet).
    pressing: wgpu::ComputePipeline,
    pressing_bind: wgpu::BindGroup,
    pressing_uniform: wgpu::Buffer,
    pressed_from: Option<[i32; 2]>,
    /// What the last frame was grown with.
    settings: GrassSettings,
}

impl Grass {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        device: &wgpu::Device,
        frame_layout: &wgpu::BindGroupLayout,
        caster_layout: &wgpu::BindGroupLayout,
        hdr_format: wgpu::TextureFormat,
        depth_format: wgpu::TextureFormat,
        shadow_format: wgpu::TextureFormat,
        lit_depth_bias: i32,
    ) -> Grass {
        use wgpu::util::DeviceExt;
        // (Compute too: the grass grown for rays, `GrassRays`.)
        let uniform = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT | wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("grass-bgl"),
            entries: &[
                uniform(0),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                uniform(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let growing = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("grass-growing"),
            size: std::mem::size_of::<GrowingUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // The map of what has bent the grass, and what keeps it.
        let press = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("grass-press"),
            size: 2 * (PRESS_CELLS * PRESS_CELLS) as u64 * 16,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let pressing_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("grass-pressing"),
            size: std::mem::size_of::<PressingUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let pressing_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("grass-pressing-bgl"),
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
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: false }, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let pressing_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("grass-pressing-bg"),
            layout: &pressing_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: pressing_uniform.as_entire_binding() }, wgpu::BindGroupEntry { binding: 1, resource: press.as_entire_binding() }],
        });
        let pressing_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("grass-press"), source: wgpu::ShaderSource::Wgsl(include_str!("shaders/grass_press.wgsl").into()) });
        let pressing = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("grass-press"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("grass-press"), bind_group_layouts: &[Some(&pressing_layout)], immediate_size: 0 })),
            module: &pressing_shader,
            entry_point: Some("press_grass"),
            compilation_options: Default::default(),
            cache: None,
        });
        // Every blade's triangles, for as many blades of a kind as a patch
        // can have: two to each of its three pairs but the last, and the
        // tip.
        let indices: Vec<u32> = (0..MOST_BLADES).flat_map(|blade| [0, 1, 2, 1, 3, 2, 2, 3, 4, 3, 5, 4, 4, 5, 6].map(|corner| blade * BLADE_VERTICES + corner)).collect();
        let indices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("grass-indices"),
            contents: bytemuck::cast_slice(&indices),
            usage: wgpu::BufferUsages::INDEX,
        });

        let lit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("grass-shader"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(
                    include_str!("shaders/frame.wgsl"),
                    include_str!("shaders/atmosphere.wgsl"),
                    include_str!("shaders/shadow_common.wgsl"),
                    include_str!("shaders/ddgi_common.wgsl"),
                    include_str!("shaders/ddgi_lit.wgsl"),
                    include_str!("shaders/grass_blades.wgsl"),
                    include_str!("shaders/guides.wgsl"),
                    include_str!("shaders/grass.wgsl")
                )
                .into(),
            ),
        });
        let caster_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("grass-caster-shader"),
            source: wgpu::ShaderSource::Wgsl(concat!(include_str!("shaders/grass_blades.wgsl"), include_str!("shaders/grass_caster.wgsl")).into()),
        });
        let lit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("grass-layout"),
            bind_group_layouts: &[Some(frame_layout), Some(&layout)],
            immediate_size: 0,
        });
        let caster_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("grass-caster-layout"),
            bind_group_layouts: &[Some(caster_layout), Some(&layout)],
            immediate_size: 0,
        });
        let attributes = wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4];
        let patches = [wgpu::VertexBufferLayout { array_stride: PATCH_BYTES, step_mode: wgpu::VertexStepMode::Instance, attributes: &attributes }];
        // Colour, and the blades' motion beside it (as the models').
        let hdr_target = [
            Some(wgpu::ColorTargetState { format: hdr_format, blend: None, write_mask: wgpu::ColorWrites::ALL }),
            Some(wgpu::ColorTargetState { format: crate::renderer::MOTION_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL }),
        ];
        // And DLSS Ray Reconstruction's guides after them.
        let guided_target: Vec<_> = hdr_target
            .iter()
            .cloned()
            .chain(crate::renderer::GUIDE_FORMATS.map(|format| Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })))
            .collect();
        let pipeline = |pass: GrassPass| {
            let cast = pass == GrassPass::Cast;
            let lit = matches!(pass, GrassPass::Lit | GrassPass::LitGuided);
            let guided = matches!(pass, GrassPass::LitGuided | GrassPass::AloneGuided);
            let shaded = pass != GrassPass::Depth && !cast;
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                multiview_mask: None,
                label: Some(match pass {
                    GrassPass::Depth => "grass-depth",
                    GrassPass::Lit => "grass-lit",
                    GrassPass::Alone => "grass-alone",
                    GrassPass::LitGuided => "grass-lit-guided",
                    GrassPass::AloneGuided => "grass-alone-guided",
                    GrassPass::Cast => "grass-caster",
                }),
                layout: Some(if cast { &caster_pipeline_layout } else { &lit_layout }),
                vertex: wgpu::VertexState {
                    module: if cast { &caster_shader } else { &lit_shader },
                    entry_point: Some(if shaded { "vs_lit" } else { "vs_main" }),
                    compilation_options: Default::default(),
                    buffers: &patches,
                },
                fragment: shaded.then(|| wgpu::FragmentState {
                    module: &lit_shader,
                    entry_point: Some(if guided { "fs_guided" } else { "fs_main" }),
                    compilation_options: Default::default(),
                    targets: if guided { &guided_target } else { &hdr_target },
                }),
                // A blade is seen from both sides.
                primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
                depth_stencil: Some(if cast {
                    wgpu::DepthStencilState {
                        format: shadow_format,
                        depth_write_enabled: Some(true),
                        depth_compare: Some(wgpu::CompareFunction::Less),
                        stencil: Default::default(),
                        bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 },
                    }
                } else {
                    // As the models' own: see `Stage` in renderer.rs.
                    wgpu::DepthStencilState {
                        format: depth_format,
                        depth_write_enabled: Some(!lit),
                        depth_compare: Some(if lit { wgpu::CompareFunction::GreaterEqual } else { wgpu::CompareFunction::Greater }),
                        stencil: Default::default(),
                        bias: wgpu::DepthBiasState { constant: if lit { lit_depth_bias } else { 0 }, ..Default::default() },
                    }
                }),
                multisample: Default::default(),
                cache: None,
            })
        };
        Grass {
            depth: pipeline(GrassPass::Depth),
            lit: pipeline(GrassPass::Lit),
            alone: pipeline(GrassPass::Alone),
            lit_guided: pipeline(GrassPass::LitGuided),
            alone_guided: pipeline(GrassPass::AloneGuided),
            caster: pipeline(GrassPass::Cast),
            kit: GrassKit { layout, growing, press },
            indices,
            pressing,
            pressing_bind,
            pressing_uniform,
            pressed_from: None,
            settings: GrassSettings::default(),
        }
    }

    /// What [`Turf::new`] needs; clone it to make turfs on another thread.
    pub fn kit(&self) -> GrassKit {
        self.kit.clone()
    }

    /// Sets this frame's grass growing: `pixel` is how wide a pixel is a
    /// metre from the camera, `time` in seconds; `before` where the camera
    /// was in the frame before and that frame's time (a blade then is where
    /// it was, for its motion). Records into `encoder` what brings the map
    /// of what has bent the grass up to this frame.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin(&mut self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, settings: GrassSettings, eye: Vec3, time: f32, before: (Vec3, f32), pixel: f32, shadow_map: u32) {
        self.settings = settings;
        // The map, centred on the camera: what was bent where the camera
        // was is kept where the two overlap.
        let half = (PRESS_CELLS / 2) as i32;
        let origin = [(eye.x / PRESS_CELL).floor() as i32 - half, (eye.z / PRESS_CELL).floor() as i32 - half];
        if self.growing() {
            let mut pressing = PressingUniform { origin: [0; 4], step: [settings.dt.clamp(0.0, 0.25), 0.0, PRESS_CELL, PRESS_CELLS as f32], stamps: [GrassStamp::NONE; STAMPS] };
            let stamps = settings.stamps.iter().filter(|stamp| stamp.at[3] > 0.0);
            for (slot, stamp) in pressing.stamps.iter_mut().zip(stamps) {
                *slot = *stamp;
                pressing.step[1] += 1.0;
            }
            // Nothing to keep the first time: a first cell a whole map away
            // is one that no cell of this frame's map was in.
            let from = self.pressed_from.unwrap_or([origin[0] + PRESS_CELLS as i32, origin[1]]);
            pressing.origin = [origin[0], origin[1], from[0], from[1]];
            queue.write_buffer(&self.pressing_uniform, 0, bytemuck::bytes_of(&pressing));
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("grass-press"), timestamp_writes: None });
            pass.set_pipeline(&self.pressing);
            pass.set_bind_group(0, &self.pressing_bind, &[]);
            pass.dispatch_workgroups(PRESS_CELLS.div_ceil(8), PRESS_CELLS.div_ceil(8), 1);
            self.pressed_from = Some(origin);
        } else {
            self.pressed_from = None;
        }
        let growing = GrowingUniform {
            eye: [eye.x, eye.y, eye.z, time],
            thin: [THIN.0, THIN.1, THIN.2, settings.density.clamp(0.0, 1.0)],
            // The game's own wind blows this way (its `g_randSeed3`).
            wind: [0.7068, 0.7075, settings.wind, 1.6],
            screen: [pixel, shadow_map as f32, 0.0, 0.0],
            press: [origin[0] as f32, origin[1] as f32, if self.pressed_from.is_some() { PRESS_CELL } else { 0.0 }, PRESS_CELLS as f32],
            look: [settings.tall.clamp(0.0, 2.0), settings.kind.min(5) as f32, 0.0, 0.0],
            before: [before.0.x, before.0.y, before.0.z, before.1],
        };
        queue.write_buffer(&self.kit.growing, 0, bytemuck::bytes_of(&growing));
    }

    /// Of the blades a shadow map would take, the share it does.
    pub(crate) fn shadow_share(&self) -> f32 {
        self.settings.shadow_share.clamp(0.0, 1.0)
    }

    pub(crate) fn growing(&self) -> bool {
        self.settings.density > 0.0 && self.settings.tall > 0.0
    }

    /// Whether the grass casts into a cascade whose box is `reach` metres
    /// to a side.
    pub(crate) fn casts(&self, reach: f32) -> bool {
        self.growing() && self.settings.shadows && reach <= self.settings.shadow_reach
    }

    /// Picks what `view` sees of every lawn. Returns how many patches.
    pub(crate) fn cull(&self, queue: &wgpu::Queue, grass: &[(&Turf, &Lawn)], view: usize, frustum: &Frustum, eye: Option<Vec3>) -> u32 {
        if !self.growing() {
            return 0;
        }
        grass.iter().map(|(turf, lawn)| lawn.cull(queue, turf, view, frustum, eye)).sum()
    }

    /// Records every lawn as `view` last culled it. `share`: of the blades
    /// each band would draw, how many to draw (a shadow map needs fewer).
    pub(crate) fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, which: GrassPass, grass: &'a [(&'a Turf, &'a Lawn)], view: usize, share: f32) {
        if !self.growing() || grass.iter().all(|(_, lawn)| lawn.drawn[view].get().iter().all(|patches| *patches == 0)) {
            return;
        }
        pass.set_pipeline(match which {
            GrassPass::Depth => &self.depth,
            GrassPass::Lit => &self.lit,
            GrassPass::Alone => &self.alone,
            GrassPass::LitGuided => &self.lit_guided,
            GrassPass::AloneGuided => &self.alone_guided,
            GrassPass::Cast => &self.caster,
        });
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        let density = self.settings.density.clamp(0.0, 1.0);
        for (turf, lawn) in grass {
            let bands = lawn.drawn[view].get();
            if bands.iter().all(|patches| *patches == 0) {
                continue;
            }
            pass.set_bind_group(1, &turf.bind, &[]);
            let from = view as u64 * lawn.capacity as u64 * PATCH_BYTES;
            pass.set_vertex_buffer(0, lawn.buffer.slice(from..from + lawn.capacity as u64 * PATCH_BYTES));
            // The game's own kind grows only a few of the blades.
            let kind = if self.settings.kind == ORIGINAL { ORIGINAL_SHARE } else { 1.0 };
            let full = turf.blades as f32 * density * self.settings.tall.min(2.0) * kind;
            let mut first = 0;
            for (band, patches) in bands.into_iter().enumerate() {
                let blades = ((full * BAND_SHARES[band] * share).ceil() as u32).clamp(1, (2 * turf.blades).min(MOST_BLADES));
                if patches > 0 {
                    pass.draw_indexed(0..blades * BLADE_INDICES, 0, first..first + patches);
                }
                first += patches;
            }
        }
    }
}

/// How far from the eye the grass is in the ray world, in metres; the most
/// blades of a patch that go in, and of all the patches.
pub const RAY_REACH: f32 = 20.0;
const RAY_BLADES: u32 = 768;
const RAY_ROOM: u32 = 65536;
/// The most patches that go in, nearest first.
const RAY_PATCHES: usize = 256;

/// Mirrors `RayJob` in `shaders/grass_rays.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct RayJob {
    first: u32,
    patches: u32,
    blades: u32,
    out: u32,
    total: u32,
    widen: f32,
    unused: [u32; 2],
}

/// The grass as rays meet it: see the module's "Rays". One bottom level,
/// of room for [`RAY_ROOM`] blades, built anew each frame; what isn't
/// filled is triangles of no size.
pub(crate) struct GrassRays {
    grow: wgpu::ComputePipeline,
    clear: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    patches: wgpu::Buffer,
    blades: wgpu::Buffer,
    /// A job's uniform for each turf grown in a frame, and one for the
    /// clearing; made as more are needed.
    jobs: Vec<(wgpu::Buffer, wgpu::BindGroup)>,
    blas: wgpu::Blas,
    size: wgpu::BlasTriangleGeometrySizeDescriptor,
    /// How many blades went in last frame.
    pub(crate) grown: u32,
}

impl GrassRays {
    pub(crate) fn new(device: &wgpu::Device, grass: &Grass) -> GrassRays {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("grass-rays"),
            source: wgpu::ShaderSource::Wgsl(concat!(include_str!("shaders/grass_blades.wgsl"), include_str!("shaders/grass_rays.wgsl")).into()),
        });
        let storage = |binding, read_only| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("grass-rays-bgl"),
            entries: &[
                storage(0, true),
                storage(1, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("grass-rays"), bind_group_layouts: &[Some(&layout), Some(&grass.kit.layout)], immediate_size: 0 });
        let pipeline = |entry| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label: Some(entry), layout: Some(&pipeline_layout), module: &shader, entry_point: Some(entry), compilation_options: Default::default(), cache: None })
        };
        let patches = device.create_buffer(&wgpu::BufferDescriptor { label: Some("grass-rays-patches"), size: RAY_PATCHES as u64 * 64, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let blades = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("grass-rays-blades"),
            size: RAY_ROOM as u64 * 3 * 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::BLAS_INPUT,
            mapped_at_creation: false,
        });
        let size = wgpu::BlasTriangleGeometrySizeDescriptor {
            vertex_format: wgpu::VertexFormat::Float32x3,
            vertex_count: RAY_ROOM * 3,
            index_format: None,
            index_count: None,
            flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
        };
        let blas = device.create_blas(
            &wgpu::CreateBlasDescriptor { label: Some("grass-blas"), flags: wgpu::AccelerationStructureFlags::PREFER_FAST_BUILD, update_mode: wgpu::AccelerationStructureUpdateMode::Build },
            wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors: vec![size.clone()] },
        );
        GrassRays { grow: pipeline("grow_for_rays"), clear: pipeline("clear_for_rays"), layout, patches, blades, jobs: Vec::new(), blas, size, grown: 0 }
    }

    /// Grows the blades of `grass` within [`RAY_REACH`] of `eye` for rays
    /// (after [`Grass::begin`]), and builds their bottom level: recorded into
    /// `encoder`. Gives it and the grass's colour as a ray takes it on
    /// (thin, its rgb what its turfs' are on the whole), or none where no
    /// grass grows near.
    pub(crate) fn update(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, kit: &Grass, grass: &[(&Turf, &Lawn)], eye: Vec3) -> Option<(&wgpu::Blas, [f32; 4])> {
        self.grown = 0;
        if !kit.growing() {
            return None;
        }
        // The patches near the eye, nearest first, of each turf.
        let mut near: Vec<(f32, usize, Mat4)> = Vec::new();
        for (which, (turf, lawn)) in grass.iter().enumerate() {
            for patch in lawn.patches() {
                let (centre, extent) = transform_aabb(patch, turf.bounds.0, turf.bounds.1);
                let away = ((eye - centre).length() - extent.length()).max(0.0);
                if away < RAY_REACH {
                    near.push((away, which, *patch));
                }
            }
        }
        if near.is_empty() {
            return None;
        }
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        near.truncate(RAY_PATCHES);
        // Each turf's patches together, and how many blades of each.
        let density = kit.settings.density.clamp(0.0, 1.0);
        let kind = if kit.settings.kind == ORIGINAL { ORIGINAL_SHARE } else { 1.0 };
        let mut order: Vec<(usize, Vec<Mat4>)> = Vec::new();
        for (_, which, patch) in &near {
            match order.iter_mut().find(|(w, _)| w == which) {
                Some((_, patches)) => patches.push(*patch),
                None => order.push((*which, vec![*patch])),
            }
        }
        let mut matrices: Vec<[f32; 16]> = Vec::new();
        let mut planned: Vec<(usize, RayJob)> = Vec::new();
        let mut out = 0u32;
        for (which, patches) in &order {
            let turf = grass[*which].0;
            let full = (turf.blades as f32 * density * kit.settings.tall.min(2.0) * kind).max(1.0);
            let blades = (full.ceil() as u32).min(RAY_BLADES).max(1);
            let room = (RAY_ROOM - out) / blades;
            let count = (patches.len() as u32).min(room);
            if count == 0 {
                break;
            }
            planned.push((*which, RayJob { first: matrices.len() as u32, patches: count, blades, out, total: RAY_ROOM, widen: (full / blades as f32).clamp(1.0, 6.0), unused: [0; 2] }));
            matrices.extend(patches[..count as usize].iter().map(Mat4::to_cols_array));
            out += count * blades;
        }
        queue.write_buffer(&self.patches, 0, bytemuck::cast_slice(&matrices));
        while self.jobs.len() < planned.len() + 1 {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("grass-rays-job"), size: std::mem::size_of::<RayJob>() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("grass-rays-bg"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.patches.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: self.blades.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: buffer.as_entire_binding() },
                ],
            });
            self.jobs.push((buffer, bind));
        }
        let clearing = RayJob { first: 0, patches: 0, blades: 0, out, total: RAY_ROOM, widen: 1.0, unused: [0; 2] };
        for (at, (_, job)) in planned.iter().enumerate() {
            queue.write_buffer(&self.jobs[at].0, 0, bytemuck::bytes_of(job));
        }
        queue.write_buffer(&self.jobs[planned.len()].0, 0, bytemuck::bytes_of(&clearing));
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("grass-rays"), timestamp_writes: None });
            pass.set_pipeline(&self.grow);
            for (at, (which, job)) in planned.iter().enumerate() {
                pass.set_bind_group(0, &self.jobs[at].1, &[]);
                pass.set_bind_group(1, &grass[*which].0.bind, &[]);
                pass.dispatch_workgroups((job.patches * job.blades).div_ceil(64), 1, 1);
            }
            if out < RAY_ROOM {
                pass.set_pipeline(&self.clear);
                pass.set_bind_group(0, &self.jobs[planned.len()].1, &[]);
                pass.set_bind_group(1, &grass[order[0].0].0.bind, &[]);
                pass.dispatch_workgroups((RAY_ROOM - out).div_ceil(64), 1, 1);
            }
        }
        let geometry = wgpu::BlasTriangleGeometry {
            size: &self.size,
            vertex_buffer: &self.blades,
            first_vertex: 0,
            vertex_stride: 16,
            index_buffer: None,
            first_index: None,
            transform_buffer: None,
            transform_buffer_offset: None,
        };
        let entry = wgpu::BlasBuildEntry { blas: &self.blas, geometry: wgpu::BlasGeometries::TriangleGeometries(vec![geometry]) };
        encoder.build_acceleration_structures(std::iter::once(&entry), std::iter::empty());
        self.grown = out;
        // Its colour, the turfs' grown on the whole, by how many blades each.
        let mut colour = [0.0f32; 3];
        let mut weight = 0.0;
        for (which, job) in &planned {
            let n = (job.patches * job.blades) as f32;
            (0..3).for_each(|c| colour[c] += grass[*which].0.colour[c] * n);
            weight += n;
        }
        let colour = colour.map(|c| c / weight.max(1.0));
        Some((&self.blas, [colour[0], colour[1], colour[2], f32::from_bits(0)]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thinning_runs_from_all_of_a_patch_to_its_floor() {
        assert_eq!(kept(0.0), 1.0);
        assert_eq!(kept(THIN.0), 1.0);
        assert!((kept(THIN.1) - THIN.2).abs() < 1e-6);
        assert!((kept(1000.0) - THIN.2).abs() < 1e-6);
        let mut last = 1.0;
        for metres in 0..120 {
            let now = kept(metres as f32);
            assert!(now <= last, "never more blades further off");
            last = now;
        }
    }

    #[test]
    fn every_band_can_draw_what_its_nearest_patch_keeps() {
        // The band a patch lands in is the last whose share covers what is
        // kept at the patch's nearest point.
        for metres in [0.0f32, 5.0, 12.0, 30.0, 50.0, 70.0, 200.0] {
            let keep = kept(metres);
            let band = BAND_SHARES.iter().rposition(|share| *share >= keep).unwrap_or(0);
            assert!(BAND_SHARES[band] >= keep, "{metres} m: band {band} draws {} of the blades, {keep} are kept", BAND_SHARES[band]);
        }
        assert!(*BAND_SHARES.last().unwrap() >= THIN.2, "the last band reaches the floor");
    }

    #[test]
    fn a_patch_can_draw_twice_its_roots() {
        assert_eq!(MOST_BLADES, 2 * MAX_BLADES);
        assert!(MOST_BLADES * BLADE_VERTICES < i32::MAX as u32);
        assert_eq!(GrassSettings::default().tall, 1.0, "as many blades as the quality grows, unless asked");
    }

    #[test]
    fn the_shader_knows_every_kind() {
        // `GrassKind`'s order (na_config) is the shader's numbering: one
        // case for each look but the plain one, and the varied one last.
        let blades = include_str!("shaders/grass_blades.wgsl");
        for kind in 1..5 {
            assert!(blades.contains(&format!("case {kind}u:")), "kind {kind} has a look");
        }
        assert!(blades.contains("const VARIED: u32 = 5u;"));
        assert!(blades.contains(&format!("case {ORIGINAL}u:")) && blades.contains(&format!("l.count = {ORIGINAL_SHARE};")), "the game's own kind grows the share drawn");
    }

    #[test]
    fn dice_are_the_same_every_time_and_within_bounds() {
        let (mut a, mut b) = (Dice(7), Dice(7));
        for _ in 0..1000 {
            let n = a.next();
            assert_eq!(n, b.next());
            assert!((0.0..1.0).contains(&n));
        }
    }
}
