//! WMB3, NieR:Automata's model format (characters, enemies, props and
//! level geometry alike).
//!
//! The header is a list of (offset, count) pairs:
//!
//! | Section | Stride | Holds |
//! |---|---|---|
//! | bones | 0x58 | id, parent, local and world TRS, T-pose position |
//! | bone translate table | — | 3-level 16-ary map from bone id to bone index |
//! | vertex groups | 0x30 | a vertex buffer (main + "ex" stream) and an index buffer |
//! | batches | 0x1C | an index range of one vertex group, plus its bone set |
//! | LODs | 0x14 | per LOD, which batch uses which mesh and material |
//! | bone map / bone sets | — | batch-local bone slot -> bone index |
//! | materials | 0x30 | shader name, texture IDs by slot name, parameters |
//! | meshes | 0x2C | named groups with bounds |
//!
//! Coordinates are Y-up, as in D3D. UVs are used as stored (top-left origin).
//! Indices are absolute within their vertex group. They are 32-bit when
//! header flag 0x8 is set, 16-bit otherwise.

use crate::bin::{bad, Bin};
use crate::Result;

#[derive(Debug, Clone)]
pub struct Wmb {
    pub flags: u32,
    pub bounds: [f32; 6],
    pub bones: Vec<Bone>,
    /// Flat u16 array: 16 first-level slots, then 16-entry blocks they point at.
    pub bone_translate: Vec<u16>,
    pub vertex_groups: Vec<VertexGroup>,
    pub batches: Vec<Batch>,
    pub lods: Vec<Lod>,
    pub meshes: Vec<Mesh>,
    pub bone_map: Vec<u32>,
    pub bone_sets: Vec<Vec<u16>>,
    pub materials: Vec<Material>,
}

#[derive(Debug, Clone)]
pub struct Bone {
    /// The bone's number as animations refer to it.
    pub id: u16,
    pub parent: Option<u16>,
    pub local_position: [f32; 3],
    /// Euler angles, radians.
    pub local_rotation: [f32; 3],
    pub local_scale: [f32; 3],
    pub world_position: [f32; 3],
    pub world_rotation: [f32; 3],
    pub world_scale: [f32; 3],
    pub tpose_position: [f32; 3],
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    /// xyz direction, w handedness.
    pub tangent: [f32; 4],
    pub uv: [[f32; 2]; 5],
    pub color: [u8; 4],
    /// For the leaves of the game's `Plt01` shader (layout 0xc), which are
    /// stored as points, every corner of a leaf at the same position: where
    /// this corner lies from that point, in metres, as the camera sees it
    /// (right, up, towards the eye). The game's `vs_plant01` spreads the
    /// leaf out from it, so that it faces whoever looks. Zero elsewhere.
    pub card: [f32; 3],
    /// Slots into the batch's bone set, not bone indices.
    pub bone_slots: [u8; 4],
    pub bone_weights: [u8; 4],
}

#[derive(Debug, Clone)]
pub struct VertexGroup {
    /// The vertex-layout code; see [`layout`].
    pub layout: u32,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
}

impl VertexGroup {
    pub fn has_skin(&self) -> bool {
        layout(self.layout).is_some_and(|(main, _)| main.contains(&Attr::Bones))
    }
    /// Whether the vertices carry [`Vertex::card`].
    pub fn has_cards(&self) -> bool {
        layout(self.layout).is_some_and(|(_, ex)| ex.contains(&Attr::Card))
    }
    pub fn has_color(&self) -> bool {
        layout(self.layout).is_some_and(|(main, ex)| main.contains(&Attr::Color) || ex.contains(&Attr::Color))
    }
    /// How many UV sets carry data.
    pub fn uv_sets(&self) -> usize {
        layout(self.layout).map_or(1, |(main, ex)| {
            1 + main.iter().chain(ex).filter(|a| matches!(a, Attr::Uv(_))).count()
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Batch {
    pub vertex_group: u32,
    /// `None` for static batches.
    pub bone_set: Option<u32>,
    pub vertex_start: u32,
    pub index_start: u32,
    pub vertex_count: u32,
    pub index_count: u32,
}

#[derive(Debug, Clone)]
pub struct Lod {
    pub name: String,
    /// -1 for the top level.
    pub level: i32,
    pub batch_start: u32,
    /// One per batch, from `batch_start`.
    pub draws: Vec<LodDraw>,
}

#[derive(Debug, Clone, Copy)]
pub struct LodDraw {
    pub vertex_group: u32,
    pub mesh: u32,
    pub material: u32,
    pub col_tree_node: Option<u32>,
    pub mesh_material_pair: u32,
    pub world_data: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct Mesh {
    pub name: String,
    pub bounds: [f32; 6],
    pub materials: Vec<u16>,
    pub bones: Vec<u16>,
}

#[derive(Debug, Clone)]
pub struct Material {
    pub name: String,
    /// The shader family, e.g. `PBS00_XXXXX`.
    pub shader: String,
    pub technique: String,
    /// Slot name (`g_AlbedoMap`, `g_NormalMap`, …) -> texture ID.
    pub textures: Vec<(String, u32)>,
    pub parameter_groups: Vec<ParameterGroup>,
    pub variables: Vec<(String, f32)>,
}

impl Material {
    pub fn texture(&self, slot: &str) -> Option<u32> {
        self.textures.iter().find(|(s, _)| s == slot).map(|&(_, id)| id)
    }
}

#[derive(Debug, Clone)]
pub struct ParameterGroup {
    pub index: i32,
    pub values: Vec<f32>,
}

/// One attribute after the 20-byte base (position f32×3, tangent u8×4, UV0 f16×2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attr {
    /// f16×3 + 2 bytes of padding.
    Normal,
    /// f16×2, UV set n.
    Uv(usize),
    /// u8×4.
    Color,
    /// u8×4 bone slots + u8×4 weights.
    Bones,
    /// f32×3: where a corner of a leaf lies from the leaf's point, as the
    /// camera sees it. See [`Vertex::card`].
    Card,
}

impl Attr {
    fn size(self) -> usize {
        match self {
            Attr::Normal | Attr::Bones => 8,
            Attr::Uv(_) | Attr::Color => 4,
            Attr::Card => 12,
        }
    }
}

const BASE_VERTEX: usize = 20;
/// The header version of 99% of the game's models.
const VERSION: u32 = 0x2016_0116;

/// The (main stream, ex stream) attributes of a vertex-layout code, in
/// storage order. `None` for codes not seen in the game's data.
pub fn layout(code: u32) -> Option<(&'static [Attr], &'static [Attr])> {
    use Attr::*;
    Some(match code {
        0x0 => (&[Normal], &[]),
        0x1 => (&[Uv(1)], &[Normal]),
        0x3 => (&[Color], &[Normal]),
        0x4 => (&[Uv(1), Color], &[Normal]),
        0x5 => (&[Uv(1), Color], &[Normal, Uv(2)]),
        0x7 => (&[Bones], &[Uv(1), Normal]),
        0x8 => (&[Bones], &[Uv(1), Normal, Uv(2)]),
        0xa => (&[Bones], &[Uv(1), Color, Normal]),
        0xb => (&[Bones], &[Uv(1), Color, Normal, Uv(2)]),
        0xc => (&[Uv(1), Color], &[Normal, Card]),
        0xe => (&[Uv(1), Color], &[Normal, Uv(2), Uv(3)]),
        _ => return None,
    })
}

/// Where one vertex group's three buffers sit in a `.wmb` file, byte for
/// byte as the game hands them to the GPU.
#[derive(Debug, Clone)]
pub struct GroupStreams {
    pub vertices: std::ops::Range<usize>,
    pub vertex_stride: usize,
    /// The second vertex stream (normals and extra UV sets). Empty for
    /// layouts that have none.
    pub extra: std::ops::Range<usize>,
    pub extra_stride: usize,
    pub indices: std::ops::Range<usize>,
    /// 2 or 4 bytes an index.
    pub index_size: usize,
    pub vertex_count: usize,
    pub index_count: usize,
}

/// The raw buffers of every vertex group in the `.wmb` file `buf`, read from
/// its headers alone.
pub fn group_streams(buf: &[u8]) -> Result<Vec<GroupStreams>> {
    let b = Bin::new(buf, "WMB");
    if b.bytes(0, 4)? != b"WMB3" {
        return Err(bad("missing WMB3 magic"));
    }
    if b.u32(0x04)? != VERSION {
        return Err(bad("WMB3 version not supported"));
    }
    let index_size = if b.u32(0x0c)? & 0x8 != 0 { 4 } else { 2 };
    let (groups_at, group_count) = (b.usize(0x28 + 8 * 2)?, b.usize(0x2c + 8 * 2)?);
    (0..group_count)
        .map(|i| {
            let at = groups_at + 0x30 * i;
            let (vertices_at, extra_at) = (b.usize(at)?, b.usize(at + 0x04)?);
            let (vertex_stride, extra_stride) = (b.usize(at + 0x10)?, b.usize(at + 0x14)?);
            let vertex_count = b.usize(at + 0x20)?;
            let (indices_at, index_count) = (b.usize(at + 0x28)?, b.usize(at + 0x2c)?);
            let extra_bytes = if extra_at == 0 { 0 } else { vertex_count * extra_stride };
            Ok(GroupStreams {
                vertices: vertices_at..vertices_at + vertex_count * vertex_stride,
                vertex_stride,
                extra: extra_at..extra_at + extra_bytes,
                extra_stride,
                indices: indices_at..indices_at + index_count * index_size,
                index_size,
                vertex_count,
                index_count,
            })
        })
        .collect()
}

impl Wmb {
    pub fn parse(buf: &[u8]) -> Result<Wmb> {
        let b = Bin::new(buf, "WMB");
        if b.bytes(0, 4)? != b"WMB3" {
            return Err(bad("missing WMB3 magic"));
        }
        // ~1% of files (some bg/ba/effect models) carry version 0x10000 with a
        // different header layout; not decoded.
        let version = b.u32(0x04)?;
        if version != VERSION {
            return Err(bad(format!("WMB3 version {version:#x} not supported")));
        }
        let flags = b.u32(0x0c)?;
        let bounds = b.floats::<6>(0x10)?;
        let section = |n: usize| -> Result<(usize, usize)> { Ok((b.usize(0x28 + 8 * n)?, b.usize(0x2c + 8 * n)?)) };
        let (bones_at, bone_count) = section(0)?;
        let (translate_at, translate_size) = section(1)?;
        let (groups_at, group_count) = section(2)?;
        let (batches_at, batch_count) = section(3)?;
        let (lods_at, lod_count) = section(4)?;
        // section 5: collision tree nodes, section 11: world data — not needed to draw.
        let (bone_map_at, bone_map_count) = section(6)?;
        let (bone_sets_at, bone_set_count) = section(7)?;
        let (materials_at, material_count) = section(8)?;
        let (meshes_at, mesh_count) = section(9)?;

        let bones = (0..bone_count).map(|i| bone(&b, bones_at + 0x58 * i)).collect::<Result<_>>()?;
        let bone_translate = if translate_at == 0 { Vec::new() } else { b.u16s(translate_at, translate_size / 2)? };
        let wide_indices = flags & 0x8 != 0;
        let vertex_groups = (0..group_count)
            .map(|i| vertex_group(&b, groups_at + 0x30 * i, wide_indices).map_err(|e| bad(format!("vertex group {i}: {e}"))))
            .collect::<Result<_>>()?;
        let batches = (0..batch_count).map(|i| batch(&b, batches_at + 0x1c * i)).collect::<Result<_>>()?;
        let lods = (0..lod_count).map(|i| lod(&b, lods_at + 0x14 * i)).collect::<Result<_>>()?;
        let meshes = (0..mesh_count).map(|i| mesh(&b, meshes_at + 0x2c * i)).collect::<Result<_>>()?;
        let bone_map = (0..bone_map_count).map(|i| b.u32(bone_map_at + 4 * i)).collect::<Result<_>>()?;
        let bone_sets = (0..bone_set_count)
            .map(|i| {
                let at = bone_sets_at + 8 * i;
                b.u16s(b.usize(at)?, b.usize(at + 4)?)
            })
            .collect::<Result<_>>()?;
        let materials = (0..material_count).map(|i| material(&b, materials_at + 0x30 * i)).collect::<Result<_>>()?;

        let wmb = Wmb { flags, bounds, bones, bone_translate, vertex_groups, batches, lods, meshes, bone_map, bone_sets, materials };
        wmb.validate()?;
        Ok(wmb)
    }

    /// Bone index for an animation's bone id, via the translate table.
    pub fn bone_index(&self, id: u16) -> Option<usize> {
        let t = &self.bone_translate;
        let step = |slot: usize| t.get(slot).copied().filter(|&v| v != 0xffff).map(usize::from);
        let l1 = step(((id >> 8) & 0xf) as usize)?;
        let l2 = step(l1 + ((id >> 4) & 0xf) as usize)?;
        let l3 = step(l2 + (id & 0xf) as usize)?;
        (l3 < self.bones.len()).then_some(l3)
    }

    /// The bone index a batch-local bone slot refers to.
    pub fn skin_bone(&self, batch: &Batch, slot: u8) -> Option<usize> {
        let set = self.bone_sets.get(batch.bone_set? as usize)?;
        let mapped = *set.get(slot as usize)? as usize;
        self.bone_map.get(mapped).map(|&b| b as usize)
    }

    /// The most detailed visible LOD: level 0, else the lowest non-negative
    /// level. Level -1 is not "top": it marks the `SHADOW` LOD.
    pub fn main_lod(&self) -> Option<&Lod> {
        self.lods.iter().filter(|l| l.level >= 0).min_by_key(|l| l.level)
    }

    /// The game's own shadow-caster set (`SHADOW`, level -1): low-poly proxies,
    /// often with placeholder materials, never meant to be seen.
    pub fn shadow_lod(&self) -> Option<&Lod> {
        self.lods.iter().find(|l| l.level < 0 || l.name.eq_ignore_ascii_case("SHADOW"))
    }

    /// A LOD's draws, paired with their batches.
    pub fn lod_draws<'a>(&'a self, lod: &'a Lod) -> impl Iterator<Item = (&'a Batch, &'a LodDraw)> {
        lod.draws
            .iter()
            .enumerate()
            .filter_map(move |(i, d)| self.batches.get(lod.batch_start as usize + i).map(|b| (b, d)))
    }

    fn validate(&self) -> Result<()> {
        for (i, batch) in self.batches.iter().enumerate() {
            let group = self
                .vertex_groups
                .get(batch.vertex_group as usize)
                .ok_or_else(|| bad(format!("batch {i} uses missing vertex group {}", batch.vertex_group)))?;
            let range = batch.index_start as usize..(batch.index_start + batch.index_count) as usize;
            let indices = group
                .indices
                .get(range)
                .ok_or_else(|| bad(format!("batch {i} index range past end of its group")))?;
            if let Some(&bad_index) = indices.iter().find(|&&v| v as usize >= group.vertices.len()) {
                return Err(bad(format!("batch {i} indexes vertex {bad_index} of {}", group.vertices.len())));
            }
        }
        for lod in &self.lods {
            for d in &lod.draws {
                if d.material as usize >= self.materials.len() {
                    return Err(bad(format!("LOD {} draws missing material {}", lod.name, d.material)));
                }
            }
        }
        Ok(())
    }
}

fn opt(v: u32) -> Option<u32> {
    (v != u32::MAX).then_some(v)
}

fn bone(b: &Bin, at: usize) -> Result<Bone> {
    let parent = b.u16(at + 2)?;
    Ok(Bone {
        id: b.u16(at)?,
        parent: (parent != 0xffff).then_some(parent),
        local_position: b.vec3(at + 4)?,
        local_rotation: b.vec3(at + 16)?,
        local_scale: b.vec3(at + 28)?,
        world_position: b.vec3(at + 40)?,
        world_rotation: b.vec3(at + 52)?,
        world_scale: b.vec3(at + 64)?,
        tpose_position: b.vec3(at + 76)?,
    })
}

fn vertex_group(b: &Bin, at: usize, wide_indices: bool) -> Result<VertexGroup> {
    let main_at = b.usize(at)?;
    let ex_at = b.usize(at + 0x04)?;
    let main_stride = b.usize(at + 0x10)?;
    let ex_stride = b.usize(at + 0x14)?;
    let count = b.usize(at + 0x20)?;
    let code = b.u32(at + 0x24)?;
    let indices_at = b.usize(at + 0x28)?;
    let index_count = b.usize(at + 0x2c)?;

    let (main, ex) = layout(code).ok_or_else(|| bad(format!("unknown vertex layout {code:#x}")))?;
    let expect_main = BASE_VERTEX + main.iter().map(|a| a.size()).sum::<usize>();
    let expect_ex = ex.iter().map(|a| a.size()).sum::<usize>();
    if main_stride != expect_main || (count > 0 && ex_stride != expect_ex) {
        return Err(bad(format!(
            "layout {code:#x}: strides {main_stride}/{ex_stride}, expected {expect_main}/{expect_ex}"
        )));
    }

    let mut vertices = Vec::with_capacity(count);
    for i in 0..count {
        let m = main_at + i * main_stride;
        let tangent = b.bytes(m + 12, 4)?;
        let mut v = Vertex {
            position: b.vec3(m)?,
            tangent: tangent.iter().map(|&t| (t as f32 - 127.0) / 127.0).collect::<Vec<_>>().try_into().unwrap(),
            ..Vertex::default()
        };
        v.uv[0] = [b.f16(m + 16)?, b.f16(m + 18)?];
        read_attrs(b, m + BASE_VERTEX, main, &mut v)?;
        read_attrs(b, ex_at + i * ex_stride, ex, &mut v)?;
        vertices.push(v);
    }

    let indices = if wide_indices {
        (0..index_count).map(|i| b.u32(indices_at + 4 * i)).collect::<Result<_>>()?
    } else {
        b.u16s(indices_at, index_count)?.into_iter().map(u32::from).collect()
    };
    Ok(VertexGroup { layout: code, vertices, indices })
}

fn read_attrs(b: &Bin, mut at: usize, attrs: &[Attr], v: &mut Vertex) -> Result<()> {
    for &attr in attrs {
        match attr {
            Attr::Normal => v.normal = [b.f16(at)?, b.f16(at + 2)?, b.f16(at + 4)?],
            Attr::Uv(n) => v.uv[n] = [b.f16(at)?, b.f16(at + 2)?],
            Attr::Color => v.color = b.bytes(at, 4)?.try_into().unwrap(),
            Attr::Card => v.card = b.vec3(at)?,
            Attr::Bones => {
                v.bone_slots = b.bytes(at, 4)?.try_into().unwrap();
                v.bone_weights = b.bytes(at + 4, 4)?.try_into().unwrap();
            }
        }
        at += attr.size();
    }
    Ok(())
}

fn batch(b: &Bin, at: usize) -> Result<Batch> {
    Ok(Batch {
        vertex_group: b.u32(at)?,
        bone_set: opt(b.u32(at + 4)?),
        vertex_start: b.u32(at + 8)?,
        index_start: b.u32(at + 12)?,
        vertex_count: b.u32(at + 16)?,
        index_count: b.u32(at + 20)?,
    })
}

fn lod(b: &Bin, at: usize) -> Result<Lod> {
    let draws_at = b.usize(at + 12)?;
    let draws = (0..b.usize(at + 16)?)
        .map(|i| {
            let d = draws_at + 0x18 * i;
            Ok(LodDraw {
                vertex_group: b.u32(d)?,
                mesh: b.u32(d + 4)?,
                material: b.u32(d + 8)?,
                col_tree_node: opt(b.u32(d + 12)?),
                mesh_material_pair: b.u32(d + 16)?,
                world_data: opt(b.u32(d + 20)?),
            })
        })
        .collect::<Result<_>>()?;
    Ok(Lod { name: b.c_str(b.usize(at)?)?, level: b.i32(at + 4)?, batch_start: b.u32(at + 8)?, draws })
}

fn mesh(b: &Bin, at: usize) -> Result<Mesh> {
    Ok(Mesh {
        name: b.c_str(b.usize(at)?)?,
        bounds: b.floats::<6>(at + 4)?,
        materials: b.u16s(b.usize(at + 28)?, b.usize(at + 32)?)?,
        bones: b.u16s(b.usize(at + 36)?, b.usize(at + 40)?)?,
    })
}

fn material(b: &Bin, at: usize) -> Result<Material> {
    let (textures_at, texture_count) = (b.usize(at + 24)?, b.usize(at + 28)?);
    let (groups_at, group_count) = (b.usize(at + 32)?, b.usize(at + 36)?);
    let (vars_at, var_count) = (b.usize(at + 40)?, b.usize(at + 44)?);
    Ok(Material {
        name: b.c_str(b.usize(at + 8)?)?,
        shader: b.c_str(b.usize(at + 12)?)?,
        technique: b.c_str(b.usize(at + 16)?)?,
        textures: (0..texture_count)
            .map(|i| Ok((b.c_str(b.usize(textures_at + 8 * i)?)?, b.u32(textures_at + 8 * i + 4)?)))
            .collect::<Result<_>>()?,
        parameter_groups: (0..group_count)
            .map(|i| {
                let g = groups_at + 12 * i;
                let (values_at, n) = (b.usize(g + 4)?, b.usize(g + 8)?);
                Ok(ParameterGroup {
                    index: b.i32(g)?,
                    values: (0..n).map(|k| b.f32(values_at + 4 * k)).collect::<Result<_>>()?,
                })
            })
            .collect::<Result<_>>()?,
        variables: (0..var_count)
            .map(|i| Ok((b.c_str(b.usize(vars_at + 8 * i)?)?, b.f32(vars_at + 8 * i + 4)?)))
            .collect::<Result<_>>()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_strides_match_known_sizes() {
        // (code, main stride, ex stride). Every code but 0x0 occurs in the
        // game, and `na check-models` validates them against real headers.
        for (code, main, ex) in [(0x0, 28, 0), (0x1, 24, 8), (0x4, 28, 8), (0x7, 28, 12), (0xb, 28, 20), (0xc, 28, 20), (0xe, 28, 16)] {
            let (m, e) = layout(code).unwrap();
            assert_eq!(BASE_VERTEX + m.iter().map(|a| a.size()).sum::<usize>(), main, "main {code:#x}");
            assert_eq!(e.iter().map(|a| a.size()).sum::<usize>(), ex, "ex {code:#x}");
        }
    }
}
