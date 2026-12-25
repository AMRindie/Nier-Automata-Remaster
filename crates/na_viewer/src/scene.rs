//! What to draw and where: model patterns become placements, world tiles go
//! on the grid with their layout props, and everything is loaded in
//! parallel, then uploaded.

use anyhow::{Context, Result};
use glam::{EulerRot, Mat4, Quat, Vec3};
use na_archive::GameData;
use na_formats::lay::Transform;
use na_formats::model::ModelAsset;
use na_formats::replace::Replacements;
use na_formats::textures::TextureLibrary;
use std::sync::atomic::{AtomicUsize, Ordering};
use na_formats::world::{self, TileId};
use na_render::grass::is_grass;
use na_render::{GpuModel, Instances, Lawn, Renderer, Turf, TurfSource};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// Where world tiles sit. They're flat-top hexagons of circumradius 100:
/// columns (the XXX in gXXXZZ) are 150 apart in x, rows (ZZ) are 173.2
/// apart in z, and odd columns are shifted half a row. Measured from shared
/// border vertices (na_formats' `world_tile_grid_seams`).
#[derive(Debug, Clone, Copy)]
pub struct Grid {
    /// x offset per column step.
    pub x: f32,
    /// z offset per row step.
    pub z: f32,
    /// Extra z offset of odd columns.
    pub odd_shift: f32,
}

impl Default for Grid {
    fn default() -> Self {
        let row = 100.0 * 3f32.sqrt();
        Grid { x: 150.0, z: row, odd_shift: -row / 2.0 }
    }
}

impl Grid {
    /// Tile-space -> world offset of `tile`, relative to `origin`.
    fn offset(&self, tile: &TileId, origin: (i32, i32)) -> Vec3 {
        let shift = |column: i32| if column.rem_euclid(2) == 1 { self.odd_shift } else { 0.0 };
        Vec3::new(
            (tile.x - origin.0) as f32 * self.x,
            0.0,
            (tile.z - origin.1) as f32 * self.z + shift(tile.x) - shift(origin.0),
        )
    }
}

/// Every model to load, with all of its world transforms.
#[derive(Default)]
pub struct Placements {
    pub models: BTreeMap<String, Vec<Mat4>>,
    pub tiles: Vec<TileId>,
}

fn glob(pattern: &str, text: &str) -> bool {
    match (pattern.as_bytes().first(), text.as_bytes().first()) {
        (None, None) => true,
        (Some(b'*'), _) => glob(&pattern[1..], text) || (!text.is_empty() && glob(pattern, &text[1..])),
        (Some(b'?'), Some(_)) => glob(&pattern[1..], &text[1..]),
        (Some(p), Some(t)) if p.eq_ignore_ascii_case(t) => glob(&pattern[1..], &text[1..]),
        _ => false,
    }
}

/// Bundle paths (no extension) matching `pattern`. Without wildcards, the
/// pattern is used as given and resolved later (bare names work).
fn expand(game: &GameData, pattern: &str) -> Vec<String> {
    if !pattern.contains(['*', '?']) {
        return vec![pattern.to_owned()];
    }
    let mut out: Vec<String> = game
        .paths()
        .filter_map(|p| p.strip_suffix(".dtt"))
        .filter(|p| glob(pattern, p))
        .map(str::to_owned)
        .collect();
    out.sort();
    out
}

fn layout_matrix(t: &Transform) -> Mat4 {
    let [rx, ry, rz] = t.rotation;
    Mat4::from_scale_rotation_translation(
        Vec3::from(t.scale),
        // X first, then Y, then Z.
        Quat::from_euler(EulerRot::ZYX, rz, ry, rx),
        Vec3::from(t.position),
    )
}

impl Placements {
    /// `patterns` are bundle paths, bare names, or globs (`wd1/g111*`).
    /// World tiles within `radius` grid steps of each listed tile are added.
    pub fn build(game: &GameData, patterns: &[String], radius: i32, grid: Grid, with_props: bool) -> Result<Placements> {
        let mut out = Placements::default();
        let mut tiles = Vec::new();
        for pattern in patterns {
            let matches = expand(game, pattern);
            anyhow::ensure!(!matches.is_empty(), "nothing matches {pattern}");
            for path in matches {
                match TileId::parse(&path) {
                    Some(tile) => tiles.push(tile),
                    None => out.models.entry(path).or_default().push(Mat4::IDENTITY),
                }
            }
        }
        // The first listed tile sits at the origin.
        let origin = tiles.first().map(|t| (t.x, t.z)).unwrap_or_default();
        if radius > 0 {
            let all = tiles
                .first()
                .map(|t| world::tiles(game, &t.area))
                .unwrap_or_default();
            let seeds = tiles.clone();
            tiles.extend(all.into_iter().filter(|t| {
                seeds.iter().any(|s| s.area == t.area && (s.x - t.x).abs() <= radius && (s.z - t.z).abs() <= radius)
            }));
        }
        tiles.sort();
        tiles.dedup();
        for tile in &tiles {
            let to_world = Mat4::from_translation(grid.offset(tile, origin));
            out.models.entry(tile.path()).or_default().push(to_world);
            if !with_props {
                continue;
            }
            match world::tile_layout(game, tile) {
                Ok(Some(lay)) => {
                    // `bga*` are editor markers for gameplay areas (flat-colour
                    // cubes and planes on core's placeholder texture); the
                    // game never draws them.
                    for asset in lay.assets.iter().filter(|a| !a.model().starts_with("bga")) {
                        let entry = out.models.entry(asset.model().to_owned()).or_default();
                        entry.extend(asset.placements().map(|t| to_world * layout_matrix(t)));
                    }
                }
                Ok(None) => {}
                Err(e) => log::warn!("{}: layout unreadable: {e}", tile.path()),
            }
        }
        out.tiles = tiles;
        Ok(out)
    }

    pub fn instance_count(&self) -> usize {
        self.models.values().map(Vec::len).sum()
    }
}

/// Loads every model's CPU-side asset on all cores, pulling textures that
/// live outside a model's own pack from `library`, then swapping in the
/// pack's `replacements`. Models that fail to load are logged and skipped.
/// Also returns how many textures were replaced.
pub fn load_assets(
    game: &GameData,
    placements: &Placements,
    library: &TextureLibrary,
    replacements: &Replacements,
) -> (Vec<(ModelAsset, Vec<Mat4>)>, usize) {
    let work: Mutex<Vec<(&String, &Vec<Mat4>)>> = Mutex::new(placements.models.iter().collect());
    let done = Mutex::new(Vec::new());
    let replaced = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let Some((path, transforms)) = work.lock().unwrap().pop() else { break };
                match ModelAsset::load(game, path) {
                    Ok(mut asset) => {
                        asset.resolve_missing(library);
                        replaced.fetch_add(asset.apply_replacements(replacements), Ordering::Relaxed);
                        done.lock().unwrap().push((asset, transforms.clone()))
                    }
                    Err(e) => log::warn!("{path}: {e}"),
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    (done, replaced.into_inner())
}

pub struct Scene {
    pub items: Vec<(GpuModel, Instances)>,
    /// Grass grown in place of the models that are patches of it.
    pub turfs: Vec<(Turf, Lawn)>,
    pub bounds: (Vec3, Vec3),
}

impl Scene {
    pub fn upload(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &Renderer,
        assets: &[(ModelAsset, Vec<Mat4>)],
        hide: &[String],
        // A folder of replacement plants, and which of their levels to show.
        flora: Option<(&std::path::Path, u8)>,
        // Whether patches of grass are grown on the GPU.
        grass: bool,
    ) -> Result<Scene> {
        let (mut min, mut max) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        let mut items = Vec::with_capacity(assets.len());
        let mut turfs = Vec::new();
        let kit = renderer.grass.kit();
        for (asset, transforms) in assets {
            if let Some(source) = Some(asset).filter(|asset| grass && is_grass(&asset.path)).and_then(TurfSource::from_model) {
                log::info!(
                    "{}: grown as grass, {} blades to a patch; foot {:.3?}, tip {:.3?}",
                    asset.path,
                    source.roots.len(),
                    source.foot,
                    source.tip
                );
                for m in transforms {
                    for corner in [source.bounds.0, source.bounds.1] {
                        let p = m.transform_point3(corner);
                        (min, max) = (min.min(p), max.max(p));
                    }
                }
                turfs.push((Turf::new(device, &kit, &source), Lawn::new(device, transforms)));
                continue;
            }
            let mut model = GpuModel::upload(device, queue, &renderer.materials, asset).with_context(|| asset.path.clone())?;
            model.hide_meshes(hide);
            let mut instances = Instances::new(device, transforms);
            // Its replacement from the pack, if it has one, at the level asked for.
            let replacement = flora.map(|(folder, level)| (folder, level, folder.join(na_formats::flora::file_name(&asset.path)))).filter(|(.., file)| file.exists());
            if let Some((folder, level, file)) = replacement {
                let parsed = na_formats::flora::Flora::parse(&std::fs::read(&file)?).with_context(|| file.display().to_string())?;
                let mut new = GpuModel::from_flora(device, queue, &renderer.materials, &parsed, folder, &asset.path)?;
                if !parsed.replaces.is_empty() {
                    // Some of the model's meshes only: the rest of it stays,
                    // and the replacement is drawn with it.
                    let replaced = model.batches_of(&parsed.replaces);
                    let mut rest = Instances::new(device, transforms);
                    rest.pick(Some(model.finest().into_iter().filter(|batch| replaced.binary_search(batch).is_err()).collect()));
                    log::info!("{}: {} of its batches are replaced by {}", asset.path, replaced.len(), file.display());
                    new.replaces = replaced;
                    items.push((std::mem::replace(&mut model, new), rest));
                } else {
                    model = new;
                }
                let level = level.min(parsed.levels.len() as u8 - 1);
                let batches: Vec<u32> = (0..model.levels.len() as u32).filter(|batch| model.levels.of(*batch).is_some_and(|(_, of)| of == level)).collect();
                instances.pick(Some(batches));
                instances.bend(&vec![[0.0, 0.0, 0.0, 0.012]; transforms.len()]);
                log::info!("{}: its replacement from {}, level {level} of {}", asset.path, file.display(), parsed.levels.len());
            }
            let (lo, hi) = model.bounds;
            for m in transforms {
                for i in 0..8 {
                    let corner = Vec3::new(
                        if i & 1 == 0 { lo.x } else { hi.x },
                        if i & 2 == 0 { lo.y } else { hi.y },
                        if i & 4 == 0 { lo.z } else { hi.z },
                    );
                    let p = m.transform_point3(corner);
                    min = min.min(p);
                    max = max.max(p);
                }
            }
            items.push((model, instances));
        }
        if items.is_empty() && turfs.is_empty() {
            (min, max) = (Vec3::ZERO, Vec3::ZERO);
        }
        Ok(Scene { items, turfs, bounds: (min, max) })
    }

    pub fn grass_list(&self) -> Vec<(&Turf, &Lawn)> {
        self.turfs.iter().map(|(turf, lawn)| (turf, lawn)).collect()
    }

    pub fn draw_list(&self) -> Vec<(&GpuModel, &Instances)> {
        self.items.iter().map(|(m, i)| (m, i)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globbing() {
        assert!(glob("wd1/g111*", "wd1/g11119"));
        assert!(glob("wd1/g11?19", "wd1/g11119"));
        assert!(!glob("wd1/g112*", "wd1/g11119"));
        assert!(glob("*", "anything"));
    }

    #[test]
    fn layout_rotation_is_x_then_y_then_z() {
        let t = Transform { position: [0.0; 3], rotation: [0.3, 0.5, 0.7], scale: [1.0; 3] };
        let expected = Mat4::from_rotation_z(0.7) * Mat4::from_rotation_y(0.5) * Mat4::from_rotation_x(0.3);
        assert!(layout_matrix(&t).abs_diff_eq(expected, 1e-5));
    }
}
