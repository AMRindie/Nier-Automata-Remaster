//! `.lay` layouts: which props a world tile places, and where. One lives in
//! each world tile's `.dat` (`wd1/g11119.dat` → `g11119.lay`).
//!
//! ```text
//! 0x00 "LAY\0"   0x04 f32 version
//! 0x08 model list (offset, count)   4 bytes each: 2-char dir + u16 id
//! 0x10 assets     (offset, count)   0x70 each, below
//! 0x18 instances  (offset, count)   0x24 each: position, rotation, scale
//! ```
//!
//! An asset names a model (its first 6 characters, e.g. `bg0013`), places it
//! once with its own transform, and owns the next `instance_count` entries of
//! the instance array, each another copy of the same model. Positions are
//! world space. Rotations are Euler angles in radians, applied X, then Y,
//! then Z.

use crate::bin::{bad, Bin};
use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub position: [f32; 3],
    pub rotation: [f32; 3],
    pub scale: [f32; 3],
}

#[derive(Debug, Clone)]
pub struct LayAsset {
    /// Full asset name; the model is its first 6 characters.
    pub name: String,
    pub transform: Transform,
    pub unknown_index: u32,
    /// Further placements of the same model.
    pub instances: Vec<Transform>,
}

impl LayAsset {
    /// The model bundle name, e.g. `bg0013`.
    pub fn model(&self) -> &str {
        &self.name[..self.name.len().min(6)]
    }

    /// Every placement: the asset's own transform, then its instances.
    pub fn placements(&self) -> impl Iterator<Item = &Transform> {
        std::iter::once(&self.transform).chain(&self.instances)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Lay {
    /// The model list, as `dir` + 4 hex digits (e.g. `bg0013`).
    pub models: Vec<String>,
    pub assets: Vec<LayAsset>,
}

fn transform(b: &Bin, at: usize) -> Result<Transform> {
    Ok(Transform { position: b.vec3(at)?, rotation: b.vec3(at + 12)?, scale: b.vec3(at + 24)? })
}

impl Lay {
    pub fn parse(buf: &[u8]) -> Result<Lay> {
        let b = Bin::new(buf, "LAY");
        if b.bytes(0, 3)? != b"LAY" {
            return Err(bad("missing LAY magic"));
        }
        let (models_at, model_count) = (b.usize(0x08)?, b.usize(0x0c)?);
        let (assets_at, asset_count) = (b.usize(0x10)?, b.usize(0x14)?);
        let (instances_at, instance_count) = (b.usize(0x18)?, b.usize(0x1c)?);

        let models = (0..model_count)
            .map(|i| {
                let at = models_at + 4 * i;
                let dir = String::from_utf8_lossy(b.bytes(at, 2)?).into_owned();
                Ok(format!("{dir}{:04x}", b.u16(at + 2)?))
            })
            .collect::<Result<_>>()?;

        let mut next_instance = 0;
        let mut assets = Vec::with_capacity(asset_count);
        for i in 0..asset_count {
            let at = assets_at + 0x70 * i;
            let count = b.usize(at + 0x6c)?;
            if next_instance + count > instance_count {
                return Err(bad(format!("asset {i} claims instances past the end of the list")));
            }
            let instances = (next_instance..next_instance + count)
                .map(|k| transform(&b, instances_at + 0x24 * k))
                .collect::<Result<_>>()?;
            next_instance += count;
            let name = b.bytes(at, 32)?;
            let end = name.iter().position(|&c| c == 0).unwrap_or(32);
            assets.push(LayAsset {
                name: String::from_utf8_lossy(&name[..end]).into_owned(),
                transform: transform(&b, at + 32)?,
                unknown_index: b.u32(at + 0x48)?,
                instances,
            });
        }
        Ok(Lay { models, assets })
    }
}
