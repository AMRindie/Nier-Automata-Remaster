//! Open-world areas (`wd1` … `wd5`): a grid of tiles named `<area>/gXXXZZ`
//! (XXX = grid x, ZZ = grid z). Each tile is a tile-local WMB in its `.dtt`
//! plus a [`Lay`] of props in its `.dat`, positioned in the same tile-local
//! space.
//!
//! Where a tile sits in the world is not stored in the tile. The grid
//! spacing and direction are measured (`tests/game_data.rs`) and applied by
//! the caller.

use crate::lay::Lay;
use crate::Result;
use na_archive::{dat, GameData};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileId {
    pub area: String,
    pub x: i32,
    pub z: i32,
}

impl TileId {
    /// `wd1/g11119` -> area `wd1`, x 111, z 19.
    pub fn parse(path: &str) -> Option<TileId> {
        let (area, name) = path.rsplit_once('/')?;
        let digits = name.strip_prefix('g')?;
        if digits.len() != 5 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(TileId { area: area.to_owned(), x: digits[..3].parse().ok()?, z: digits[3..].parse().ok()? })
    }

    pub fn path(&self) -> String {
        format!("{}/g{:03}{:02}", self.area, self.x, self.z)
    }
}

/// Every tile of `area` that has a model bundle, sorted.
pub fn tiles(game: &GameData, area: &str) -> Vec<TileId> {
    let prefix = format!("{}/", area.to_ascii_lowercase());
    let mut tiles: Vec<TileId> = game
        .paths()
        .filter(|p| p.starts_with(&prefix) && p.ends_with(".dtt"))
        .filter_map(|p| TileId::parse(p.trim_end_matches(".dtt")))
        .collect();
    tiles.sort();
    tiles
}

/// The number of the world tile a bundle path names (`wd4/g40708`: 40708);
/// `None` for anything else. Numbers don't repeat across areas.
pub fn tile_number(path: &str) -> Option<u32> {
    let stem = path.rsplit('/').next()?.strip_prefix('g')?;
    (stem.len() == 5 && stem.bytes().all(|b| b.is_ascii_digit())).then(|| stem.parse().ok()).flatten()
}

/// Of a coarse tile, for each of `meshes` (the mesh each of its batches
/// draws): the fine tile it stands in for far off. `None` if the tile at
/// `path` isn't a coarse one.
///
/// The game's far-off tiles (`wd2` for `wd1`'s, `wd4` for `wd1`'s and
/// `wd3`'s) are the fine tiles' meshes simplified, each named after its
/// tile (`wd4/g40708`'s `g31219__build_11219_15` is `wd3/g31219`'s
/// `_build_11219_15`), and the game draws a tile one way or the other,
/// never both in a pass (seven frames of the fifth diagnostics walk,
/// 2026-10-26). A coarse tile has every mesh named after another tile: a
/// few fine ones carry a mesh named after a neighbour, which is their own.
pub fn stand_ins<'a>(path: &str, meshes: impl IntoIterator<Item = &'a str>) -> Option<Vec<u32>> {
    let own = tile_number(path)?;
    meshes.into_iter().map(|mesh| mesh.split_once('_').and_then(|(tile, _)| tile_number(tile)).filter(|tile| *tile != own)).collect()
}

/// The prop layout in the tile's `.dat`, if it has one.
pub fn tile_layout(game: &GameData, tile: &TileId) -> Result<Option<Lay>> {
    let Ok(bytes) = game.read(&format!("{}.dat", tile.path())) else { return Ok(None) };
    let index = dat::Index::parse(&bytes)?;
    let Some(entry) = index.entries.iter().find(|e| e.extension.eq_ignore_ascii_case("lay")) else { return Ok(None) };
    Lay::parse(index.bytes(&bytes, entry)?).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coarse_tile_stands_in_for_the_tiles_its_meshes_are_named_after() {
        // wd4/g40708, as the game has it.
        let coarse = ["g31219__build_11219_15", "g31219_GROUND_31219", "g31318_GROUND_31318_road00", "g31219__build_11219_15"];
        assert_eq!(stand_ins("wd4/g40708", coarse), Some(vec![31219, 31219, 31318, 31219]));
        // A fine tile with a mesh named after a neighbour: its own.
        assert_eq!(stand_ins("wd1/g11113", ["g11112_buildings", "building_normal_A"]), None);
        // A fine tile's meshes named after itself.
        assert_eq!(stand_ins("wd1/g11613", ["g11613_ruin"]), None);
        assert_eq!(stand_ins("bg/bg2043", ["g31219_x"]), None);
        assert_eq!(tile_number("wd3/g31219"), Some(31219));
        assert_eq!(tile_number("bg/bgd004"), None);
    }

    #[test]
    fn tile_ids() {
        let t = TileId::parse("wd1/g11119").unwrap();
        assert_eq!((t.area.as_str(), t.x, t.z), ("wd1", 111, 19));
        assert_eq!(t.path(), "wd1/g11119");
        assert!(TileId::parse("bg/bgd000").is_none());
        assert!(TileId::parse("wda/ga0001").is_none());
    }
}
