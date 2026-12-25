//! Replacement plants: `.flora` files in the pack.
//!
//! A tree or a bush generated outside the game to stand where one of the game's own stands: fitted to
//! that model's height and spread, at as many levels of detail as the game
//! has for it. The file holds the meshes; its textures are DDS files beside
//! it, named in its materials.
//!
//! The format is the remake's own and as plain as it can be, little-endian
//! throughout:
//!
//! ```text
//! "NAFL", version u32
//! bounds: min f32 x3, max f32 x3
//! materials u32, each: kind u8 (0 wood, 1 leaves), a tint (f32 x3: what the
//!     albedo is multiplied by), then three strings (a u16 length and that
//!     many bytes of UTF-8): the albedo, normal and mask textures' file
//!     names, empty for none
//! levels u32, each: parts u32, each: material u32, vertices u32, indices u32,
//!     then the vertices (position x3, normal x3, uv x2, wind, phase x2:
//!     eleven f32) and the indices (u32)
//! replaces u32, each a string: the names of the game model's meshes these
//!     plants stand in for; none for the whole model
//! ```
//!
//! A tree or a bush that is a model of its own is replaced whole. A world
//! tile has its trees built in, as some of its meshes among its walls and
//! roads: its file holds every tree of the tile, each where the tile's
//! stood, and names the meshes that are trees, which are then left out of
//! the tile.
//!
//! A vertex's `wind` is 0 where the plant is rooted and 1 at its tips: how
//! far the wind may move it. Its `phase` is when, as a share of a cycle:
//! the limb it is on (what grows from a limb sways with it), and the spray
//! of leaves it is of (which flutters as one). Version 3 had no phase: a
//! vertex of one is given one by where it stands about the plant's foot.

use crate::bin::{bad, Bin};
use na_archive::Result;

pub const MAGIC: &[u8; 4] = b"NAFL";
pub const VERSION: u32 = 4;

/// What a material is of. The renderer lights leaves as it lights the game's
/// plants, and cuts them out of their cards by their albedo's alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Wood,
    Leaves,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Material {
    pub kind: Kind,
    /// What the albedo texture is multiplied by, linear: the textures are
    /// shared between plants, and each plant is tinted to the colour of the
    /// game's plant it stands in for.
    pub tint: [f32; 3],
    /// File names beside the `.flora` file; empty for none. The mask is as
    /// the game's own: metalness, glossiness and, in blue, occlusion (wood)
    /// or thickness (leaves).
    pub albedo: String,
    pub normal: String,
    pub mask: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub wind: f32,
    pub phase: [f32; 2],
}

/// One material's share of a level of detail.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Part {
    pub material: u32,
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Flora {
    pub bounds: ([f32; 3], [f32; 3]),
    pub materials: Vec<Material>,
    /// From the plant in full to its coarsest stand-in.
    pub levels: Vec<Vec<Part>>,
    /// The game model's meshes these stand in for, by name; empty for the
    /// whole model.
    pub replaces: Vec<String>,
}

impl Flora {
    pub fn parse(buf: &[u8]) -> Result<Flora> {
        let b = Bin::new(buf, "flora");
        if b.bytes(0, 4)? != MAGIC {
            return Err(bad("not a .flora file"));
        }
        let version = b.u32(4)?;
        if version != VERSION && version != 3 {
            return Err(bad(format!("flora version {version} isn't {VERSION}: generate it again")));
        }
        let bounds = (b.vec3(8)?, b.vec3(20)?);
        let mut at = 32;
        let u32_at = |at: &mut usize| -> Result<u32> {
            let v = b.u32(*at)?;
            *at += 4;
            Ok(v)
        };
        let text = |at: &mut usize| -> Result<String> {
            let length = b.u16(*at)? as usize;
            let bytes = b.bytes(*at + 2, length)?;
            *at += 2 + length;
            String::from_utf8(bytes.to_vec()).map_err(|_| bad("flora: a name that isn't text"))
        };
        let mut materials = Vec::new();
        for _ in 0..u32_at(&mut at)? {
            let kind = match b.bytes(at, 1)?[0] {
                0 => Kind::Wood,
                1 => Kind::Leaves,
                other => return Err(bad(format!("flora: material kind {other}"))),
            };
            at += 1;
            let tint = b.vec3(at)?;
            at += 12;
            materials.push(Material { kind, tint, albedo: text(&mut at)?, normal: text(&mut at)?, mask: text(&mut at)? });
        }
        let mut levels = Vec::new();
        for _ in 0..u32_at(&mut at)? {
            let mut parts = Vec::new();
            for _ in 0..u32_at(&mut at)? {
                let (material, vertices, indices) = (u32_at(&mut at)?, u32_at(&mut at)? as usize, u32_at(&mut at)? as usize);
                if material as usize >= materials.len() {
                    return Err(bad(format!("flora: a part of material {material}, of {}", materials.len())));
                }
                let mut part = Part { material, vertices: Vec::with_capacity(vertices), indices: Vec::with_capacity(indices) };
                for _ in 0..vertices {
                    let f: [f32; 11] = if version == 3 {
                        let f: [f32; 9] = b.floats(at)?;
                        let around = f[2].atan2(f[0]) / std::f32::consts::TAU + 0.5;
                        [f[0], f[1], f[2], f[3], f[4], f[5], f[6], f[7], f[8], around, (around * 7.0 + f[1] * 0.37).fract()]
                    } else {
                        b.floats(at)?
                    };
                    at += if version == 3 { 36 } else { 44 };
                    part.vertices.push(Vertex { position: [f[0], f[1], f[2]], normal: [f[3], f[4], f[5]], uv: [f[6], f[7]], wind: f[8], phase: [f[9], f[10]] });
                }
                for _ in 0..indices {
                    let index = u32_at(&mut at)?;
                    if index as usize >= vertices {
                        return Err(bad(format!("flora: index {index} of {vertices} vertices")));
                    }
                    part.indices.push(index);
                }
                parts.push(part);
            }
            levels.push(parts);
        }
        if levels.is_empty() {
            return Err(bad("flora: no levels"));
        }
        let mut replaces = Vec::new();
        for _ in 0..u32_at(&mut at)? {
            replaces.push(text(&mut at)?);
        }
        Ok(Flora { bounds, materials, levels, replaces })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        for v in self.bounds.0.iter().chain(&self.bounds.1) {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&(self.materials.len() as u32).to_le_bytes());
        for material in &self.materials {
            out.push(match material.kind {
                Kind::Wood => 0,
                Kind::Leaves => 1,
            });
            for channel in material.tint {
                out.extend_from_slice(&channel.to_le_bytes());
            }
            for name in [&material.albedo, &material.normal, &material.mask] {
                out.extend_from_slice(&(name.len() as u16).to_le_bytes());
                out.extend_from_slice(name.as_bytes());
            }
        }
        out.extend_from_slice(&(self.levels.len() as u32).to_le_bytes());
        for parts in &self.levels {
            out.extend_from_slice(&(parts.len() as u32).to_le_bytes());
            for part in parts {
                for count in [part.material, part.vertices.len() as u32, part.indices.len() as u32] {
                    out.extend_from_slice(&count.to_le_bytes());
                }
                for v in &part.vertices {
                    for f in v.position.iter().chain(&v.normal).chain(&v.uv).chain([&v.wind]).chain(&v.phase) {
                        out.extend_from_slice(&f.to_le_bytes());
                    }
                }
                for index in &part.indices {
                    out.extend_from_slice(&index.to_le_bytes());
                }
            }
        }
        out.extend_from_slice(&(self.replaces.len() as u32).to_le_bytes());
        for name in &self.replaces {
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
        }
        out
    }
}

/// The name a model's replacement goes by in the pack's `flora` folder:
/// `bg/bg2043` is `bg_bg2043.flora`.
pub fn file_name(model: &str) -> String {
    format!("{}.flora", model.split(':').next().unwrap_or(model).replace('/', "_"))
}

/// The game's trees: its tree models (not its bushes, nor its grass), by
/// their bundles' names (`bg/bg2043` is `bg2043`). The rest of the pack's
/// plants are bushes.
pub const TREES: [&str; 11] = ["bg0055", "bg200f", "bg2040", "bg2042", "bg2043", "bgd00a", "bgd00b", "bgd043", "bgd055", "bg2082", "bgd082"];

/// Whether the pack's plant file `file` (as [`file_name`] names it, with a
/// path or without) stands in for one of the game's [`TREES`].
pub fn is_tree_file(file: &str) -> bool {
    let name = file.rsplit(['/', '\\']).next().unwrap_or(file);
    name.strip_suffix(".flora").and_then(|stem| stem.split('_').nth(1)).is_some_and(|bundle| TREES.contains(&bundle))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plant_files_are_told_trees_or_bushes() {
        assert!(is_tree_file("bg_bg2043.flora"));
        assert!(is_tree_file(r"pack\flora\bg_bgd00a.flora"));
        assert!(!is_tree_file("bg_bg2016.flora"), "a bush");
        assert!(!is_tree_file("oak_bark.dds"));
        assert_eq!(file_name("bg/bg2043:bg2043.wmb"), "bg_bg2043.flora");
    }

    #[test]
    fn what_is_written_is_what_is_read() {
        let flora = Flora {
            bounds: ([-1.0, 0.0, -1.5], [1.0, 6.5, 1.5]),
            materials: vec![
                Material { kind: Kind::Wood, tint: [1.0; 3], albedo: "oak_bark.dds".into(), normal: "oak_bark_n.dds".into(), mask: String::new() },
                Material { kind: Kind::Leaves, tint: [0.8, 1.1, 0.6], albedo: "oak_leaf.dds".into(), normal: String::new(), mask: "oak_leaf_m.dds".into() },
            ],
            levels: vec![
                vec![
                    Part {
                        material: 0,
                        vertices: vec![Vertex { position: [0.0, 1.0, 2.0], normal: [0.0, 1.0, 0.0], uv: [0.25, 0.75], wind: 0.5, phase: [0.125, 0.625] }; 3],
                        indices: vec![0, 1, 2],
                    },
                    Part { material: 1, vertices: vec![Vertex::default(); 4], indices: vec![0, 1, 2, 2, 1, 3] },
                ],
                vec![Part { material: 1, vertices: vec![Vertex::default(); 3], indices: vec![2, 1, 0] }],
            ],
            replaces: vec!["bigtree_11219_00".into(), "far_tree".into()],
        };
        assert_eq!(Flora::parse(&flora.to_bytes()).unwrap(), flora);
        assert_eq!(file_name("bg/bg2043:bg2043.wmb"), "bg_bg2043.flora");
    }

    #[test]
    fn a_file_that_is_cut_short_or_not_one_is_refused() {
        let flora = Flora {
            bounds: ([0.0; 3], [1.0; 3]),
            materials: vec![Material { kind: Kind::Wood, tint: [1.0; 3], albedo: String::new(), normal: String::new(), mask: String::new() }],
            levels: vec![vec![Part { material: 0, vertices: vec![Vertex::default(); 3], indices: vec![0, 1, 2] }]],
            replaces: Vec::new(),
        };
        let bytes = flora.to_bytes();
        assert!(Flora::parse(&bytes[..bytes.len() - 5]).is_err());
        assert!(Flora::parse(b"DDS ....").is_err());
        let mut out_of_range = bytes.clone();
        // The last index, before the count of meshes replaced.
        let last = out_of_range.len() - 8;
        out_of_range[last..last + 4].copy_from_slice(&9u32.to_le_bytes());
        assert!(Flora::parse(&out_of_range).is_err(), "an index past the vertices");
    }
}
