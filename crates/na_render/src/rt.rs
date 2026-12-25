//! Ray tracing: the world rays are sent into.
//!
//! * a device opened with ray queries where the adapter has them
//!   ([`FEATURE`]; [`crate::gpu`] and the in-game bridge both ask for it);
//! * every model's geometry uploaded so that an acceleration structure can
//!   be built straight from it ([`GpuModel::blas`]: a vertex starts with its
//!   position, three floats, and the buffers are marked as build inputs);
//! * [`Scene`]: the placed models of a frame as one structure rays can be
//!   sent into, from the same list the rasteriser draws;
//! * [`look_down`]: rays sent into such a scene from a shader, the answers
//!   read back. `na_viewer --rt-check` runs it and writes the picture.

use crate::model::HitAlbedo;
use crate::model::{GpuModel, Instances};
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

/// What a device must have for any of this.
pub const FEATURE: wgpu::Features = wgpu::Features::EXPERIMENTAL_RAY_QUERY;

/// The instance masks of what the world holds: what casts a shadow, which
/// every ray meets; and what the game keeps out of its shadows, which rays
/// towards the sun leave out (their cull mask is [`CASTS`] alone) and those
/// of the light in the shade and of reflections meet.
pub const CASTS: u8 = 0x01;
pub const LIGHT_ONLY: u8 = 0x02;

/// For how many changes of the world a placement of what stands still (the
/// first list) stays in it after it was last in the lists it is made from,
/// and no further from the eye than
/// [`LINGER_REACH`] metres. The lists are what the game lately cast into
/// its shadow maps, which follow the camera: what was behind it dropped out
/// of the world and came back as it turned or walked on, and the light in
/// the shade with it (2026-11-03).
const LINGER: u64 = 3600;
const LINGER_REACH: f32 = 300.0;

/// A placement in the world: where it is, whether it sways (it is of the
/// lists after the first), and the change of the world it was last placed
/// at.
struct Lingering {
    at: Mat4,
    sways: bool,
    seen: u64,
}

/// A quick hash for the placements' keys (the standard one cost a good
/// part of a millisecond a frame over a few thousand of them).
#[derive(Default)]
struct Quick(u64);

impl std::hash::Hasher for Quick {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0 ^ n).wrapping_mul(0x100_0000_01b3).rotate_left(29);
    }
    fn write_u32(&mut self, n: u32) {
        self.write_u64(n as u64);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

type QuickMap<K, V> = std::collections::HashMap<K, V, std::hash::BuildHasherDefault<Quick>>;

/// Whether `device` can build acceleration structures and trace into them.
pub fn supported(device: &wgpu::Device) -> bool {
    device.features().contains(FEATURE)
}

/// How many albedo maps rays can see at once (`hit_maps` in
/// rt_reflect.wgsl): the places' own, a few hundred at a time, the maps
/// themselves as the GPU holds them, bound together as one array of
/// textures. (Until 2026-11-04 each was copied 64 texels a side into a
/// layer of one array texture, and what reflections met looked of one
/// colour: a building's atlas was a few texels a part. An array of the maps
/// themselves had cost 4 ms a frame when it was bound after every change of
/// pipeline; it is bound once a pass now.)
pub const HIT_MAPS: u32 = 1024;

/// What arrays of textures indexed as a shader likes need of a device.
pub const TEXTURE_ARRAYS: wgpu::Features = wgpu::Features::TEXTURE_BINDING_ARRAY.union(wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING);

/// Whether `device` can trace rays that see textures ([`World::hit_bind`]).
pub fn textured(device: &wgpu::Device) -> bool {
    supported(device) && device.features().contains(TEXTURE_ARRAYS) && device.limits().max_binding_array_elements_per_shader_stage >= HIT_MAPS
}

/// The layout of [`World::hit_bind`]: what a shader needs to see what a ray
/// meets (rt_reflect.wgsl's group 3).
pub fn hit_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let visibility = wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::COMPUTE;
    let structure = |binding| wgpu::BindGroupLayoutEntry { binding, visibility, ty: wgpu::BindingType::AccelerationStructure { vertex_return: false }, count: None };
    let storage = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("rt-hit-bgl"),
        entries: &[
            structure(0),
            structure(1),
            storage(2),
            storage(3),
            storage(4),
            storage(5),
            wgpu::BindGroupLayoutEntry {
                binding: 6,
                visibility,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                count: std::num::NonZeroU32::new(HIT_MAPS),
            },
            wgpu::BindGroupLayoutEntry { binding: 7, visibility, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
        ],
    })
}

/// What [`World::hit_bind`]'s bind group was made of: made anew when any of
/// it is.
#[derive(PartialEq)]
struct HitHolds {
    still: wgpu::Tlas,
    bent: wgpu::Tlas,
    colours: (wgpu::Buffer, wgpu::Buffer),
    pool: wgpu::Buffer,
    surfaces: wgpu::Buffer,
}

/// The albedo maps rays see ([`World::hit_bind`]): each in a slot of its
/// own (an element of the array), by the texture, with the change of the
/// world that last placed something that has it. A map placed by nothing
/// for a while gives its slot up. `changed`: slots have been given or given
/// up since the array was last bound.
#[derive(Default)]
struct HitMaps {
    slots: Vec<Option<(HitAlbedo, u64)>>,
    of: std::collections::HashMap<usize, u32>,
    changed: bool,
}

/// Changes of the world after which a map nothing placed has had gives up
/// its slot.
const MAP_KEPT: u64 = 600;

impl HitMaps {
    fn slot(&mut self, texture: &HitAlbedo, now: u64) -> Option<u32> {
        if let Some(&slot) = self.of.get(&texture.key()) {
            if let Some(held) = self.slots[slot as usize].as_mut() {
                held.1 = now;
            }
            return Some(slot);
        }
        let free = match self.slots.iter().position(Option::is_none) {
            Some(free) => free,
            None if self.slots.len() < HIT_MAPS as usize => {
                self.slots.push(None);
                self.slots.len() - 1
            }
            None => self.slots.iter().position(|held| held.as_ref().is_some_and(|held| now - held.1 > MAP_KEPT))?,
        };
        if let Some((old, _)) = self.slots[free].take() {
            self.of.remove(&old.key());
        }
        self.slots[free] = Some((texture.clone(), now));
        self.of.insert(texture.key(), free as u32);
        self.changed = true;
        Some(free as u32)
    }

    /// Lets go of the maps nothing has placed for a while.
    fn forget(&mut self, now: u64) {
        for held in &mut self.slots {
            if held.as_ref().is_some_and(|held| now - held.1 > MAP_KEPT) {
                if let Some((old, _)) = held.take() {
                    self.of.remove(&old.key());
                    self.changed = true;
                }
            }
        }
    }
}

/// The usage a geometry buffer needs to be built from, on a device that
/// can; none on one that can't (which refuses buffers that ask for it).
pub fn build_input(device: &wgpu::Device) -> wgpu::BufferUsages {
    if supported(device) { wgpu::BufferUsages::BLAS_INPUT } else { wgpu::BufferUsages::empty() }
}

/// The usage a vertex buffer and its skins need for their vertices to be
/// bent by a compute pass, on a device that traces rays.
pub fn bend_input(device: &wgpu::Device) -> wgpu::BufferUsages {
    if supported(device) { wgpu::BufferUsages::STORAGE } else { wgpu::BufferUsages::empty() }
}

/// For finding out what costs what: with this off, nothing that bones bend
/// is put into the world (the in-game bridge's `rays.nobend` file).
pub static BEND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// A frame's placed models, as one structure to trace rays into.
pub struct Scene {
    /// Kept alive for the top level, which only refers to them.
    _models: Vec<wgpu::Blas>,
    pub tlas: wgpu::Tlas,
    /// How many placements are in it, and how many triangles they stand for.
    pub instances: u32,
    pub triangles: u64,
}

impl Scene {
    /// Builds the structures for `models`, each placed wherever its
    /// instances are, at its most detailed level. `None` if the device
    /// can't, or there is nothing to build. The work is recorded into
    /// `encoder`: the scene can be traced once that has been submitted.
    pub fn build(device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, models: &[(&GpuModel, &Instances)]) -> Option<Scene> {
        if !supported(device) {
            return None;
        }
        // One bottom level per vertex group of each model.
        let built: Vec<(Vec<crate::model::BlasParts>, &Instances)> = models.iter().map(|(model, instances)| (model.blas(device, instances.picked(), instances.left_out()), *instances)).collect();
        let count: usize = built.iter().map(|(parts, instances)| parts.len() * instances.transforms().len()).sum();
        if count == 0 {
            return None;
        }
        let mut tlas = device.create_tlas(&wgpu::CreateTlasDescriptor {
            label: Some("scene-tlas"),
            max_instances: count as u32,
            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
        });
        let (mut at, mut triangles) = (0, 0u64);
        for (model, (parts, instances)) in built.iter().enumerate() {
            for part in parts {
                for transform in instances.transforms() {
                    tlas[at] = Some(wgpu::TlasInstance::new(&part.blas, rows(transform), model as u32, 0xff));
                    at += 1;
                    triangles += part.triangles;
                }
            }
        }
        let entries: Vec<wgpu::BlasBuildEntry> = built
            .iter()
            .zip(models)
            .flat_map(|((parts, _), (model, _))| parts.iter().map(move |part| model.blas_entry(part)))
            .collect();
        encoder.build_acceleration_structures(entries.iter(), [&tlas]);
        drop(entries);
        Some(Scene { _models: built.into_iter().flat_map(|(parts, _)| parts.into_iter().map(|part| part.blas)).collect(), tlas, instances: count as u32, triangles })
    }
}

/// The still world of the frames as they come, kept as one structure to
/// trace rays into: a bottom level for each model is built the first time
/// the model is placed and kept, and the top level is built anew only when
/// what is placed, or where, has changed.
#[derive(Default)]
pub struct World {
    /// Each model's bottom levels, by where the model is in memory and its
    /// name. One set for a model, however its placements differ in what
    /// they draw of it: see [`Kept`].
    models: std::collections::HashMap<(usize, u64), Kept>,
    /// Whether something is still to be built: a model that has no bottom
    /// level yet.
    owing: bool,
    /// How many bottom levels of what stands still have been built.
    pub built: u64,
    tlas: Option<wgpu::Tlas>,
    /// How many placements the top level has room for, and how many of
    /// them were filled when it was last built.
    room: u32,
    filled: u32,
    /// What was placed when it was last built, hashed; and how often it
    /// has been built.
    placed: u64,
    changes: u64,
    /// How many placements are in it, and how many triangles they stand for.
    pub instances: u32,
    pub triangles: u64,
    /// What bones bend: each posed draw's vertices as they stand this
    /// frame and the bottom level built of them, by model, batch and which
    /// of the frame's draws of that batch it is; and the pass that bends.
    bent: std::collections::HashMap<(usize, u32, u32), Bent>,
    bend: Option<wgpu::ComputePipeline>,
    /// The one bottom level all of them are built into, a geometry each:
    /// one build a frame costs far less than one for every draw. And the
    /// top level that holds it alone.
    bent_blas: Option<(wgpu::Blas, Vec<wgpu::BlasTriangleGeometrySizeDescriptor>)>,
    bent_tlas: Option<wgpu::Tlas>,
    /// How many of the placements are such draws.
    pub moving: u32,
    /// Whether the grass was in the world last frame.
    grassed: bool,
    /// How many triangles those draws have, and how many vertices are bent
    /// for them (each draw bends its whole vertex group).
    pub bent_triangles: u64,
    pub bent_vertices: u64,
    /// How often the still world's top level and the bent one were built.
    pub still_builds: u64,
    pub bent_builds: u64,
    /// The colours rays take on: for the still world, each placement's
    /// geometries from the offset its top-level entry carries (a geometry's
    /// is at that offset plus its number); for what bends, one a geometry.
    /// Made anew with the structures they go with.
    colours: Option<(wgpu::Buffer, wgpu::Buffer)>,
    still_colours: Vec<[f32; 4]>,
    bent_colours: Vec<[f32; 4]>,
    /// What is placed, and what was lately, by model and where (the first
    /// three rows of its matrix, as bits): see [`LINGER`].
    lingering: QuickMap<((usize, u64), [u32; 12]), Lingering>,
    /// Every placed model's triangles' colours ([`GpuModel::tri_colours`]),
    /// one after another, and where each model's begin. A still geometry's
    /// colour says where its own triangles' begin, plus one, in the bits of
    /// its w above the lowest (0: none; then its colour is all there is).
    /// Written when a model is first placed; made anew, of what is placed,
    /// when full.
    tri_pool: Option<wgpu::Buffer>,
    tri_used: u64,
    tri_base: std::collections::HashMap<(usize, u64), u32>,
    /// Models whose words are being written into the pool a share a frame
    /// ([`POOL_WORDS_A_FRAME`]): where they begin, and how many are written.
    /// A model counts as in the pool only once all of its are.
    tri_pending: std::collections::HashMap<(usize, u64), (u32, u64)>,
    /// How many times a model's triangles' colours didn't fit in the pool
    /// (which is no larger than a shader may see of one buffer).
    pub tri_left_out: u64,
    /// Beside each still geometry's colour, where its triangles' uvs are in
    /// the pool (plus one; 0: none) and which of `maps` is its albedo map
    /// (plus one; 0: none): what a ray sees of its pattern.
    still_surfaces: Vec<[u32; 4]>,
    surfaces: Option<wgpu::Buffer>,
    maps: HitMaps,
    /// [`crate::texture::changes`] when the maps were last bound.
    hit_textures: u64,
    /// Everything a ray that sees textures needs, bound together, and what
    /// it was made of.
    hit: Option<(wgpu::BindGroup, HitHolds)>,
    hit_parts: Option<HitParts>,
}

/// What reads the maps: the layout and the sampler.
struct HitParts {
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

impl HitParts {
    fn new(device: &wgpu::Device) -> HitParts {
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("rt-hit-maps"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        HitParts { layout: hit_layout(device), sampler }
    }
}

/// A model's bottom levels.
///
/// One set for a model, built once, of everything in the model's own list
/// of shadow casters that rays can be sent against, whatever a placement
/// draws of it at the moment. What a placement draws changes all the time
/// in the game (the game culls a tile's parts for each of its shadow maps,
/// frame by frame), and building is dear: a world tile of half a million
/// triangles takes tens of milliseconds. Two designs that followed what
/// was drawn were tried and thrown out on 2026-10-13. A bottom level for
/// every set of parts filled the graphics card's memory in minutes of
/// walking about (7.7 of 8 GB, 160 ms a frame). One for a model, made over
/// whenever a part turned up that it didn't hold, kept the card building
/// for most of a minute after rays were switched on (50 ms a frame).
///
/// What this gives up: a part that a model holds and the game doesn't draw
/// at some placement is traced against there all the same. (With the new
/// vegetation on, the trunk of a tree it replaces is one such.)
struct Kept {
    parts: Vec<crate::model::BlasParts>,
    /// The change of the world it was last part of.
    used: u64,
    /// The batches it was built without (what the game hides at every
    /// placement of the model: [`Instances::leave_out`]), and the change it
    /// was built at.
    left_out: Vec<u32>,
    made: u64,
}

/// Changes of the world between two builds of one model's bottom levels for
/// another set of what it leaves out: a tile whose hidden pieces come to
/// light a few at a time as the camera turns is built again now and then,
/// not every frame.
const RELEVEL_EVERY: u64 = 180;

/// How many words of models' triangle colours are written into the pool in
/// a frame at most: a world tile's are some fifteen megabytes, and written
/// in one frame they held it up by 40 ms (2026-11-04). Meanwhile rays take
/// on its materials' colours on the whole.
const POOL_WORDS_A_FRAME: u64 = 1 << 20;

/// How many triangles of what stands still are built into bottom levels in
/// one frame at most: a place newly come to is built over a few frames,
/// and what isn't built yet casts no shadow by rays until it is. (One model
/// is never split: a tile larger than this is a frame's whole share.)
const BUILD_A_FRAME: i64 = 300_000;

/// One posed draw as rays meet it.
struct Bent {
    /// The draw's group's vertices where its bones put them, four floats
    /// each.
    out: wgpu::Buffer,
    job: wgpu::Buffer,
    bind: wgpu::BindGroup,
    /// The bone rows the bind group holds: they are made anew when a frame
    /// has more of them than ever before.
    rows: wgpu::Buffer,
    size: wgpu::BlasTriangleGeometrySizeDescriptor,
    vertices: u32,
    /// How many of them the draw's indices name: what is bent.
    named: u32,
    /// The first bone row the job buffer holds.
    first_row: Option<u32>,
    used: u64,
}

impl World {
    /// Makes the world hold `placed` (each list's models, wherever their
    /// instances are), and what was lately placed and is near `eye`
    /// ([`LINGER`]), and, where `posed` is given, each of its draws that
    /// casts a shadow, bent as its bones have it; and `grass`, the grass's
    /// bottom level as grown for rays this frame with its colour
    /// ([`crate::grass::GrassRays`]), beside what bends, met by all but rays
    /// towards the sun. Whatever has to be built for that is recorded into
    /// `encoder`. Whether there is anything to trace into afterwards.
    ///
    /// What stands still and what bends are two structures, so that the
    /// one needn't be made over because the other moved: the still world is
    /// built only when what is placed, or where, has changed, and what
    /// bends every frame. (As one structure built every frame, with two to
    /// five hundred placements and some sixty posed draws, it took three
    /// and a half milliseconds of the game's own thread a frame.)
    pub fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        placed: &[&[(&GpuModel, &Instances)]],
        posed: Option<(&crate::model::Poses, &[(&GpuModel, std::ops::Range<u32>)])>,
        eye: Vec3,
        grass: Option<(&wgpu::Blas, [f32; 4])>,
    ) -> bool {
        use std::hash::{Hash, Hasher};
        if !supported(device) {
            return false;
        }
        // What the game casts far off only is no ray's business.
        let all = || placed.iter().flat_map(|list| list.iter()).filter(|(_, instances)| !instances.is_far_only());
        // By where the model is and by its name, hashed.
        let key = |model: &GpuModel| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            model.name.hash(&mut hasher);
            (model as *const GpuModel as usize, hasher.finish())
        };
        // What bends this frame: every posed draw that casts a shadow and
        // is solid, with which of its batch's draws it is.
        let mut moving: Vec<((usize, u32, u32), &GpuModel, crate::model::PosedDraw)> = Vec::new();
        if let Some((poses, models)) = posed.filter(|_| BEND.load(std::sync::atomic::Ordering::Relaxed)) {
            let mut seen: std::collections::HashMap<(usize, u32), u32> = Default::default();
            for (model, span) in models {
                for draw in poses.draws.get(span.start as usize..(span.end as usize).min(poses.draws.len())).unwrap_or(&[]) {
                    if !draw.cast || model.bent(draw.batch).is_none() {
                        continue;
                    }
                    let which = seen.entry((*model as *const GpuModel as usize, draw.batch)).or_insert(0);
                    moving.push(((*model as *const GpuModel as usize, draw.batch, *which), model, *draw));
                    *which += 1;
                }
            }
        }
        self.changes += 1;
        let changes = self.changes;
        // What is placed now, and what of what was lately is kept: by its
        // hash, summed (so in no order), what is placed where.
        for (list, (model, instances)) in placed.iter().enumerate().flat_map(|(list, models)| models.iter().map(move |entry| (list, entry))).filter(|(_, (_, instances))| !instances.is_far_only()) {
            let k = key(model);
            for transform in instances.transforms() {
                let at = rows(transform).map(f32::to_bits);
                self.lingering.insert((k, at), Lingering { at: *transform, sways: list > 0, seen: changes });
            }
        }
        let models = &self.models;
        // Only what stands still lingers: what is in the lists after the
        // first sways or moves about (a sword, a Pod), and kept where it was
        // each frame it stood in a ray-traced shadow of every place it had
        // been, a fan of swords behind the player.
        self.lingering.retain(|(k, _), held| held.seen == changes || (!held.sways && changes - held.seen < LINGER && held.at.w_axis.truncate().distance(eye) < LINGER_REACH && models.contains_key(k)));
        let now = self
            .lingering
            .iter()
            .fold(0u64, |sum, ((k, at), held)| {
                let mut hasher = Quick::default();
                (k, at, held.sways).hash(&mut hasher);
                sum.wrapping_add(hasher.finish())
            })
            | 1;
        // What each model leaves out: what every placement of it does.
        let mut leaving: std::collections::HashMap<(usize, u64), Vec<u32>> = Default::default();
        for (model, instances) in all() {
            match leaving.entry(key(model)) {
                std::collections::hash_map::Entry::Vacant(entry) => drop(entry.insert(instances.left_out().to_vec())),
                std::collections::hash_map::Entry::Occupied(mut entry) => entry.get_mut().retain(|batch| instances.left_out().binary_search(batch).is_ok()),
            }
        }
        let relevel = |k: &(usize, u64), kept: &Kept| changes - kept.made >= RELEVEL_EVERY && leaving.get(k).is_some_and(|left| *left != kept.left_out);
        let releveling = self.models.iter().any(|(k, kept)| relevel(k, kept));
        let still = now != self.placed || self.owing || self.tlas.is_none() || releveling || !self.tri_pending.is_empty();
        // What bends: every frame. (Every other frame was tried, to halve
        // what it costs: a figure is then traced against where it stood a
        // frame ago every second frame, and its own shadow was seen to
        // flicker on it.)
        let bend = self.bent_tlas.is_none() || moving.len() as u32 != self.moving || !moving.is_empty() || grass.is_some() || self.grassed;
        if !still && !bend {
            return self.instances + self.moving > 0;
        }

        let mut fresh: Vec<(&GpuModel, (usize, u64))> = Vec::new();
        // (Timed: where a frame that takes a place in goes, for the log.)
        let began = std::time::Instant::now();
        let mut made = std::time::Duration::ZERO;
        let mut pooled = std::time::Duration::ZERO;
        if still {
            self.still_builds += 1;
            // A bottom level for each model that has none yet, as far as
            // the frame's share of building goes.
            let mut budget = BUILD_A_FRAME;
            let mut lacking = false;
            for (model, _) in all() {
                let k = key(model);
                let left = leaving.get(&k).cloned().unwrap_or_default();
                match self.models.get_mut(&k) {
                    // Built again without what is now known to be hidden.
                    Some(kept) if budget > 0 && relevel(&k, kept) && !fresh.iter().any(|(_, f)| *f == k) => {
                        let making = std::time::Instant::now();
                        let parts = model.blas(device, None, &left);
                        made += making.elapsed();
                        budget -= parts.iter().map(|part| part.triangles as i64).sum::<i64>();
                        self.built += parts.len() as u64;
                        *kept = Kept { parts, used: changes, left_out: left, made: changes };
                        fresh.push((*model, k));
                    }
                    Some(kept) => kept.used = changes,
                    None if budget > 0 => {
                        let making = std::time::Instant::now();
                        let parts = model.blas(device, None, &left);
                        made += making.elapsed();
                        budget -= parts.iter().map(|part| part.triangles as i64).sum::<i64>();
                        self.built += parts.len() as u64;
                        self.models.insert(k, Kept { parts, used: changes, left_out: left, made: changes });
                        fresh.push((*model, k));
                    }
                    None => lacking = true,
                }
            }
            self.owing = lacking;
            // What hasn't been placed for a long while is forgotten.
            self.models.retain(|_, kept| changes - kept.used < 4000);
            // A model that has no bottom level yet (the frame's share of
            // building was spent) is left out of the world until it has:
            // its shadow comes a few frames after it does. (Tracing
            // nothing at all until everything was built was tried: every
            // model that came into view then switched all the shadows from
            // the rays' to the maps' and back, which flickered.)
            self.placed = if lacking { 0 } else { now };
            // What the world holds, by model and whether it sways.
            let mut held: std::collections::BTreeMap<((usize, u64), bool), Vec<Mat4>> = Default::default();
            for ((k, _), lingering) in &self.lingering {
                if self.models.contains_key(k) {
                    held.entry((*k, lingering.sways)).or_default().push(lingering.at);
                }
            }
            for ((k, _), _) in &held {
                if let Some(kept) = self.models.get_mut(k) {
                    kept.used = changes;
                }
            }
            let count: usize = held.iter().map(|((k, _), transforms)| self.models.get(k).map_or(0, |kept| kept.parts.len()) * transforms.len()).sum();
            if self.tlas.is_none() || count as u32 > self.room {
                self.room = (count as u32 * 3 / 2).max(256);
                self.filled = 0;
                self.tlas = Some(device.create_tlas(&wgpu::CreateTlasDescriptor {
                    label: Some("world-tlas"),
                    max_instances: self.room,
                    flags: wgpu::AccelerationStructureFlags::PREFER_FAST_BUILD,
                    update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                }));
            }
            // Every placed model's triangles' colours in the pool.
            let pooling = std::time::Instant::now();
            self.tri_base.retain(|k, _| self.models.contains_key(k));
            self.tri_pending.retain(|k, _| self.models.contains_key(k));
            let mut placed_models: Vec<(&GpuModel, (usize, u64))> = all().map(|(model, _)| (*model, key(model))).filter(|(_, k)| self.models.contains_key(k)).collect();
            placed_models.sort_unstable_by_key(|(_, k)| *k);
            placed_models.dedup_by_key(|(_, k)| *k);
            let missing: u64 = placed_models.iter().filter(|(_, k)| !self.tri_base.contains_key(k) && !self.tri_pending.contains_key(k)).map(|(model, _)| model.tri_colours().len() as u64).sum();
            let room = self.tri_pool.as_ref().map_or(0, |pool| pool.size() / 4);
            // No larger than the device lets a shader see of one buffer.
            // (Unbounded, it doubled past that after a long walk with rays
            // on, 256 MB against 128: every pass that reads it failed from
            // then on, every frame, and the picture stood still while the
            // game went on. 2026-10-20.)
            let limits = device.limits();
            let most = (u64::from(limits.max_storage_buffer_binding_size).min(limits.max_buffer_size) / 4).max(1 << 20);
            if self.tri_pool.is_none() || self.tri_used + missing > room {
                let live: u64 = placed_models.iter().map(|(model, _)| model.tri_colours().len() as u64).sum();
                let size = (live * 2).max(1 << 20).next_power_of_two().min(most);
                // Made anew if that makes it larger, or empties it of what
                // isn't placed any more to some purpose; else it stays as
                // it is, and what doesn't fit goes without (below).
                if self.tri_pool.is_none() || size > room || live < room * 3 / 4 {
                    let made = device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("rt-triangle-colours"),
                        size: size * 4,
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
                        mapped_at_creation: false,
                    });
                    // What is placed and already in the old pool is copied
                    // over by the card, packed together; only what has just
                    // come is written from here. (Written again from here,
                    // every placed model's words, it was 20 to 80 ms of the
                    // frame each time a place was walked into, 2026-11-04.)
                    let old = self.tri_pool.take();
                    let mut kept = std::collections::HashMap::new();
                    let mut used = 0u64;
                    if let Some(old) = &old {
                        for (model, k) in &placed_models {
                            let Some(&base) = self.tri_base.get(k) else { continue };
                            let words = model.tri_colours().len() as u64;
                            if used + words > size {
                                continue;
                            }
                            if words > 0 {
                                encoder.copy_buffer_to_buffer(old, base as u64 * 4, &made, used * 4, words * 4);
                            }
                            kept.insert(*k, used as u32);
                            used += words;
                        }
                    }
                    self.tri_pool = Some(made);
                    self.tri_base = kept;
                    self.tri_used = used;
                    self.tri_pending.clear();
                }
            }
            if let Some(pool) = &self.tri_pool {
                let room = pool.size() / 4;
                let mut share = POOL_WORDS_A_FRAME;
                for (model, k) in &placed_models {
                    if self.tri_base.contains_key(k) {
                        continue;
                    }
                    let colours = model.tri_colours();
                    let (base, written) = match self.tri_pending.get(k) {
                        Some(&pending) => pending,
                        None => {
                            // A model that doesn't fit has no colours of its
                            // triangles: rays take on its materials' colours
                            // on the whole, and pass its cut-outs, as they
                            // pass what sways.
                            if self.tri_used + colours.len() as u64 > room {
                                self.tri_left_out += 1;
                                continue;
                            }
                            let base = self.tri_used as u32;
                            self.tri_used += colours.len() as u64;
                            (base, 0)
                        }
                    };
                    let count = (colours.len() as u64 - written).min(share);
                    if count > 0 {
                        let from = written as usize;
                        queue.write_buffer(pool, (base as u64 + written) * 4, bytemuck::cast_slice(&colours[from..from + count as usize]));
                        share -= count;
                    }
                    if written + count >= colours.len() as u64 {
                        self.tri_pending.remove(k);
                        self.tri_base.insert(*k, base);
                    } else {
                        self.tri_pending.insert(*k, (base, written + count));
                    }
                    if share == 0 {
                        break;
                    }
                }
            }
            pooled = pooling.elapsed();
            let World { models, tlas, still_colours, tri_base, still_surfaces, maps, .. } = self;
            let tlas = tlas.as_mut().expect("made above");
            let (mut at, mut triangles) = (0usize, 0u64);
            still_colours.clear();
            still_surfaces.clear();
            // What the lists after the first hold sways (`fleeting`): the
            // ray world has it still, so its cut-outs keep no mask (the
            // rays towards the sun pass them, and the shadow maps, which
            // sway them, say their shadow).
            for ((k, sways), transforms) in &held {
                let (k, sways) = (*k, *sways);
                let Some(kept) = models.get(&k) else { continue };
                let base = tri_base.get(&k).copied();
                for part in &kept.parts {
                    let offset = still_colours.len() as u32;
                    // Where its triangles' colours are, beside whether it is
                    // solid, in w's bits.
                    still_colours.extend(part.colours.iter().zip(&part.tri_firsts).zip(&part.cuts).map(|((colour, first), cut)| {
                        let solid = colour[3].to_bits() & 1;
                        let at = base.map_or(0, |base| (base + first * 2 + 1) << 1);
                        // A cut-out's colour on the whole gives way to where
                        // its uvs and its mask are (plus one; 0: none).
                        let (r, g) = match (cut, base) {
                            (Some(_), Some(_)) if sways => (f32::from_bits(0), f32::from_bits(0)),
                            (Some((uvs, mask)), Some(base)) => (f32::from_bits(base + uvs + 1), f32::from_bits(base + mask + 1)),
                            (Some(_), None) => (f32::from_bits(0), f32::from_bits(0)),
                            (None, _) => (colour[0], colour[1]),
                        };
                        [r, g, colour[2], f32::from_bits(at | solid)]
                    }));
                    // And what it sees of the geometry's albedo map.
                    // (Its light given off, if it glows, in z's bits.)
                    still_surfaces.extend(part.surfaces.iter().zip(&part.emission).map(|(surface, emission)| match (surface, base) {
                        (Some((uvs, albedo, density)), Some(base)) => match maps.slot(albedo, changes) {
                            Some(slot) => [base + uvs + 1, slot + 1, emission.to_bits(), density.to_bits()],
                            None => [0, 0, emission.to_bits(), 0],
                        },
                        _ => [0, 0, emission.to_bits(), 0],
                    }));
                    for transform in transforms {
                        tlas[at] = Some(wgpu::TlasInstance::new(&part.blas, rows(transform), offset & 0xff_ffff, part.mask));
                        at += 1;
                        triangles += part.triangles;
                    }
                }
            }
            for gone in at..self.filled as usize {
                tlas[gone] = None;
            }
            self.maps.forget(changes);
            (self.filled, self.instances, self.triangles) = (at as u32, at as u32, triangles);
        }

        if bend {
            self.bent.retain(|_, bent| changes - bent.used < 600);
            // The bending: one compute pass over every posed draw.
            if let (false, Some((poses, _))) = (moving.is_empty(), posed) {
                let pipeline = self.bend.get_or_insert_with(|| {
                    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("rt-bend"), source: wgpu::ShaderSource::Wgsl(include_str!("shaders/rt_bend.wgsl").into()) });
                    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label: Some("rt-bend"), layout: None, module: &shader, entry_point: Some("main"), compilation_options: Default::default(), cache: None })
                });
                for (which, model, draw) in &moving {
                    let Some((vertices, skins, _, vertex_count, named, indices)) = model.bent(draw.batch) else { continue };
                    let stale = self.bent.get(which).is_some_and(|bent| bent.vertices != vertex_count || bent.size.index_count != Some(indices.end - indices.start));
                    if stale {
                        self.bent.remove(which);
                    }
                    let bind = |out: &wgpu::Buffer, job: &wgpu::Buffer| {
                        device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some("rt-bend"),
                            layout: &pipeline.get_bind_group_layout(0),
                            entries: &[
                                wgpu::BindGroupEntry { binding: 0, resource: vertices.as_entire_binding() },
                                wgpu::BindGroupEntry { binding: 1, resource: skins.as_entire_binding() },
                                wgpu::BindGroupEntry { binding: 2, resource: poses.rows().as_entire_binding() },
                                wgpu::BindGroupEntry { binding: 3, resource: out.as_entire_binding() },
                                wgpu::BindGroupEntry { binding: 4, resource: job.as_entire_binding() },
                            ],
                        })
                    };
                    let bent = self.bent.entry(*which).or_insert_with(|| {
                        let out = device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("rt-bent"),
                            size: vertex_count.max(1) as u64 * 16,
                            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::BLAS_INPUT,
                            mapped_at_creation: false,
                        });
                        let job = device.create_buffer(&wgpu::BufferDescriptor { label: Some("rt-bend-job"), size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
                        let size = wgpu::BlasTriangleGeometrySizeDescriptor {
                            vertex_format: wgpu::VertexFormat::Float32x3,
                            vertex_count,
                            index_format: Some(wgpu::IndexFormat::Uint32),
                            index_count: Some(indices.end - indices.start),
                            flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
                        };
                        Bent { bind: bind(&out, &job), out, job, rows: poses.rows().clone(), size, vertices: vertex_count, named: named.end - named.start, first_row: None, used: 0 }
                    });
                    if bent.rows != *poses.rows() {
                        bent.bind = bind(&bent.out, &bent.job);
                        bent.rows = poses.rows().clone();
                    }
                    bent.used = changes;
                    if bent.first_row != Some(draw.first_row) {
                        queue.write_buffer(&bent.job, 0, bytemuck::cast_slice(&[draw.first_row, named.end - named.start, named.start, 0]));
                        bent.first_row = Some(draw.first_row);
                    }
                }
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("rt-bend"), timestamp_writes: None });
                pass.set_pipeline(pipeline);
                for (which, ..) in &moving {
                    if let Some(bent) = self.bent.get(which) {
                        pass.set_bind_group(0, &bent.bind, &[]);
                        pass.dispatch_workgroups(bent.named.div_ceil(64), 1, 1);
                    }
                }
            }
            moving.retain(|(which, ..)| self.bent.contains_key(which));
            // Their one bottom level, made anew when the draws aren't the
            // ones it was made for.
            let sizes: Vec<wgpu::BlasTriangleGeometrySizeDescriptor> = moving.iter().map(|(which, ..)| self.bent[which].size.clone()).collect();
            let same = self.bent_blas.as_ref().is_some_and(|(_, made)| made.len() == sizes.len() && made.iter().zip(&sizes).all(|(a, b)| a.vertex_count == b.vertex_count && a.index_count == b.index_count));
            if moving.is_empty() {
                self.bent_blas = None;
            } else if !same {
                let blas = device.create_blas(
                    &wgpu::CreateBlasDescriptor { label: Some("bent-blas"), flags: wgpu::AccelerationStructureFlags::PREFER_FAST_BUILD, update_mode: wgpu::AccelerationStructureUpdateMode::Build },
                    wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors: sizes.clone() },
                );
                self.bent_blas = Some((blas, sizes));
            }
            // A top level of its own, of that one thing: it stands where
            // its bones put it, and needs no placing.
            // (And the grass beside it.)
            let top = self.bent_tlas.get_or_insert_with(|| {
                device.create_tlas(&wgpu::CreateTlasDescriptor {
                    label: Some("bent-tlas"),
                    max_instances: 2,
                    flags: wgpu::AccelerationStructureFlags::PREFER_FAST_BUILD,
                    update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                })
            });
            top[0] = self.bent_blas.as_ref().map(|(blas, _)| wgpu::TlasInstance::new(blas, rows(&Mat4::IDENTITY), 0, 0xff));
            top[1] = grass.map(|(blas, _)| wgpu::TlasInstance::new(blas, rows(&Mat4::IDENTITY), moving.len() as u32, LIGHT_ONLY));
            self.grassed = grass.is_some();
            self.moving = moving.len() as u32;
            self.bent_colours = moving.iter().map(|(_, model, draw)| model.batch_colour(draw.batch)).chain(grass.map(|(_, colour)| colour)).collect();
            self.bent_triangles = self.bent_blas.as_ref().map_or(0, |(_, sizes)| sizes.iter().map(|size| size.index_count.unwrap_or(0) as u64 / 3).sum());
            self.bent_vertices = moving.iter().map(|(which, ..)| self.bent[which].named as u64).sum();
            self.bent_builds += 1;
        }

        let mut entries: Vec<wgpu::BlasBuildEntry> = fresh.iter().flat_map(|(model, k)| self.models[k].parts.iter().map(move |part| model.blas_entry(part))).collect();
        if let (true, Some((blas, sizes))) = (bend, self.bent_blas.as_ref()) {
            let geometries = moving
                .iter()
                .zip(sizes)
                .filter_map(|((which, model, draw), size)| {
                    let (_, _, indices, _, _, range) = model.bent(draw.batch)?;
                    Some(wgpu::BlasTriangleGeometry {
                        size,
                        vertex_buffer: &self.bent[which].out,
                        first_vertex: 0,
                        vertex_stride: 16,
                        index_buffer: Some(indices),
                        first_index: Some(range.start),
                        transform_buffer: None,
                        transform_buffer_offset: None,
                    })
                })
                .collect();
            entries.push(wgpu::BlasBuildEntry { blas, geometry: wgpu::BlasGeometries::TriangleGeometries(geometries) });
        }
        // The colour tables, grown as needed and written when they change.
        let room = |n: usize| (n.max(64).next_power_of_two() * 16) as u64;
        let fits = self.colours.as_ref().is_some_and(|(s, b)| s.size() >= room(self.still_colours.len()) && b.size() >= room(self.bent_colours.len()));
        if !fits {
            let buffer = |label, n: usize| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: room(n) * 2, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            self.colours = Some((buffer("rt-still-colours", self.still_colours.len()), buffer("rt-bent-colours", self.bent_colours.len())));
        }
        // The surfaces beside the still colours, one for one.
        let surfaces_fit = self.surfaces.as_ref().is_some_and(|surfaces| surfaces.size() >= room(self.still_surfaces.len()));
        if !surfaces_fit {
            self.surfaces = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("rt-still-surfaces"),
                size: room(self.still_surfaces.len()) * 2,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        }
        if let (Some(surfaces), true) = (&self.surfaces, (still || !surfaces_fit) && !self.still_surfaces.is_empty()) {
            queue.write_buffer(surfaces, 0, bytemuck::cast_slice(&self.still_surfaces));
        }
        if let Some((still_buffer, bent_buffer)) = &self.colours {
            if (still || !fits) && !self.still_colours.is_empty() {
                queue.write_buffer(still_buffer, 0, bytemuck::cast_slice(&self.still_colours));
            }
            if (bend || !fits) && !self.bent_colours.is_empty() {
                queue.write_buffer(bent_buffer, 0, bytemuck::cast_slice(&self.bent_colours));
            }
        }
        let tops: Vec<&wgpu::Tlas> = [self.tlas.as_ref().filter(|_| still), self.bent_tlas.as_ref().filter(|_| bend)].into_iter().flatten().collect();
        let before_build = began.elapsed();
        let building = std::time::Instant::now();
        let built_now = entries.len();
        let triangles_now: u64 = fresh.iter().map(|(_, k)| self.models.get(k).map_or(0, |kept| kept.parts.iter().map(|part| part.triangles).sum::<u64>())).sum();
        encoder.build_acceleration_structures(entries.iter(), tops);
        drop(entries);
        let build = building.elapsed();
        if before_build + build > std::time::Duration::from_millis(6) {
            log::warn!(
                "the ray world took {:.1} ms to update: {:.1} making {} models' bottom levels ({triangles_now} triangles), {:.1} the triangles' colours, {:.1} the rest before building, {:.1} recording {built_now} builds",
                (before_build + build).as_secs_f32() * 1000.0,
                made.as_secs_f32() * 1000.0,
                fresh.len(),
                pooled.as_secs_f32() * 1000.0,
                before_build.saturating_sub(made + pooled).as_secs_f32() * 1000.0,
                build.as_secs_f32() * 1000.0
            );
        }
        self.instances + self.moving > 0 && self.tlas.is_some() && self.bent_tlas.is_some()
    }

    /// is one.
    /// The colour tables rays take their colour from (still, bent): see
    /// `colours` in [`World`].
    pub fn colours(&self) -> Option<(&wgpu::Buffer, &wgpu::Buffer)> {
        self.colours.as_ref().map(|(s, b)| (s, b))
    }

    /// Every placed model's triangles' colours: see `tri_pool` in [`World`].
    pub(crate) fn tri_colours(&self) -> Option<&wgpu::Buffer> {
        self.tri_pool.as_ref()
    }

    /// What each still geometry is beside its colour (`still_surfaces`:
    /// its light given off among it), once there is any.
    pub(crate) fn surfaces(&self) -> Option<&wgpu::Buffer> {
        self.surfaces.as_ref()
    }

    pub fn tlas(&self) -> Option<(&wgpu::Tlas, &wgpu::Tlas)> {
        self.tlas.as_ref().zip(self.bent_tlas.as_ref())
    }

    /// Everything a shader needs to see what a ray meets, its pattern too,
    /// bound together as [`hit_layout`] lays it out: the still world and
    /// what bends, their colour tables, the triangles' words, the surfaces
    /// and the albedo maps' array. `None` until there is a world, or on a device
    /// that can't ([`textured`]).
    /// `blank`: what the slots no map has hold (a white texture made
    /// beforehand: this runs while the frame is recorded, when nothing may be
    /// uploaded, `crate::gpu::upload_piece`; a texture made here hung the
    /// game, 2026-11-04).
    pub fn hit_bind(&mut self, device: &wgpu::Device, blank: &wgpu::TextureView) -> Option<&wgpu::BindGroup> {
        if !textured(device) {
            return None;
        }
        let holds = HitHolds {
            still: self.tlas.clone()?,
            bent: self.bent_tlas.clone()?,
            colours: self.colours.clone()?,
            pool: self.tri_pool.clone()?,
            surfaces: self.surfaces.clone()?,
        };
        // Made anew too when a map comes or goes, or a streamed one's mips
        // on the GPU change (`crate::texture::changes`).
        let textures = crate::texture::changes();
        if self.hit.as_ref().is_none_or(|(_, held)| *held != holds) || self.maps.changed || textures != self.hit_textures {
            // (How often, for the log.)
            static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            static SINCE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
            let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            let mut since = SINCE.lock().unwrap_or_else(|e| e.into_inner());
            if since.is_none_or(|at| at.elapsed().as_secs() >= 10) {
                log::warn!("the rays' maps: bound anew {made} times so far, {} of {HIT_MAPS} slots held", self.maps.slots.iter().filter(|slot| slot.is_some()).count());
                *since = Some(std::time::Instant::now());
            }
            drop(since);
            self.maps.changed = false;
            self.hit_textures = textures;
            let parts = self.hit_parts.get_or_insert_with(|| HitParts::new(device));
            let held: Vec<Option<std::sync::Arc<crate::texture::GpuTexture>>> = self.maps.slots.iter().map(|slot| slot.as_ref().map(|(map, _)| map.current())).collect();
            let views: Vec<&wgpu::TextureView> = (0..HIT_MAPS as usize).map(|i| held.get(i).and_then(Option::as_ref).map_or(blank, |map| map.color_view())).collect();
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("rt-hit"),
                layout: &parts.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: holds.still.as_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: holds.bent.as_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: holds.colours.0.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 3, resource: holds.colours.1.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 4, resource: holds.pool.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 5, resource: holds.surfaces.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureViewArray(&views) },
                    wgpu::BindGroupEntry { binding: 7, resource: wgpu::BindingResource::Sampler(&parts.sampler) },
                ],
            });
            self.hit = Some((bind, holds));
        }
        self.hit.as_ref().map(|(bind, _)| bind)
    }

    /// How many models have bottom levels now.
    pub fn kept(&self) -> usize {
        self.models.len()
    }

}

/// A placement as an acceleration structure takes it: the first three rows
/// of the matrix.
fn rows(m: &Mat4) -> [f32; 12] {
    let r = m.transpose().to_cols_array();
    r[..12].try_into().unwrap()
}

/// Sends `size.0 x size.1` rays straight down into `scene` over the box
/// from `low` to `high`, from just above it, and gives back how far each
/// went before it hit something: a height map of the scene from above,
/// `None` where a ray hit nothing. A check that tracing works end to end.
pub fn look_down(device: &wgpu::Device, queue: &wgpu::Queue, scene: &Scene, (low, high): (Vec3, Vec3), size: (u32, u32)) -> anyhow::Result<Vec<Option<f32>>> {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("rt-look-down"),
        source: wgpu::ShaderSource::Wgsl(include_str!("shaders/rt_look_down.wgsl").into()),
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("rt-look-down"),
        layout: None,
        module: &shader,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    });
    let reach = (high.y - low.y).max(1.0) + 2.0;
    let view: [f32; 16] = [
        // The corner the first ray starts above, then a step across and a
        // step along, then the way down and how far to look.
        low.x,
        high.y + 1.0,
        low.z,
        0.0,
        (high.x - low.x) / size.0 as f32,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        (high.z - low.z) / size.1 as f32,
        0.0,
        0.0,
        -1.0,
        0.0,
        reach,
    ];
    let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("rt-look-down-view"),
        contents: bytemuck::cast_slice(&[bytemuck::cast::<[f32; 16], [u32; 16]>(view).as_slice(), &[size.0, size.1, 0, 0]].concat()),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let bytes = size.0 as u64 * size.1 as u64 * 4;
    let buffer = |label, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: bytes, usage, mapped_at_creation: false });
    let out = buffer("rt-look-down-out", wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
    let read = buffer("rt-look-down-read", wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("rt-look-down"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: scene.tlas.as_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: out.as_entire_binding() },
        ],
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("rt-look-down"), timestamp_writes: None });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.dispatch_workgroups(size.0.div_ceil(8), size.1.div_ceil(8), 1);
    }
    encoder.copy_buffer_to_buffer(&out, 0, &read, 0, bytes);
    queue.submit([encoder.finish()]);
    let (sent, done) = std::sync::mpsc::channel();
    read.slice(..).map_async(wgpu::MapMode::Read, move |result| {
        let _ = sent.send(result);
    });
    device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None })?;
    done.recv()??;
    let distances: Vec<f32> = bytemuck::cast_slice(&read.slice(..).get_mapped_range()).to_vec();
    Ok(distances.into_iter().map(|t| (t >= 0.0).then_some(t)).collect())
}
