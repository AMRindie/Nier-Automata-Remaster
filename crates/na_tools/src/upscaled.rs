//! Turning textures upscaled from an export (`na model-export`) into
//! replacements the remake's renderer can use.
//!
//! Every `<id>_<slot>.png` under the export's `*/textures/` folders is set against the game's own texture of that ID; one that
//! differs from it has been worked on, and is packed as the replacement for
//! it. What was exported for a 3D program is turned back into the game's
//! own form first: `<id>_normal_gl.png` has its green turned over again, and
//! `<id>_orm.png` is made the game's mask again (red metal, green
//! glossiness, blue occlusion, and the game's alpha). The replacements go
//! into `<out>/textures/<hash>.dds`, named as every replacement is (by the
//! hash of the game's texture); what was there before from an earlier run
//! is taken away, so that a texture put back as it was stops being
//! replaced. (The world's most-used textures, exported by `na texture-top`,
//! are packed by `sets`.)

use crate::pack;
use na_archive::{Error, GameData, Result};
use na_formats::textures::{TextureIndex, TextureLibrary};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const TEXTURE_INDEX_CACHE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../cache/texture_index.txt");

/// How far, on average, a picture must be from the game's (levels of 255
/// per channel) to count as worked on: PNG round trips are exact, so any
/// real edit is far more than this.
const CHANGED: f64 = 0.5;

/// What a file's slot says it holds, and whether it is in the game's form
/// (a layered material's slots are numbered: `albedo2`, `normal1`).
fn form(slot: &str) -> Option<(&'static str, bool)> {
    Some(match slot.trim_end_matches(|c: char| c.is_ascii_digit()) {
        "albedo" | "albedocolor" | "light" => ("colour", true),
        "normal" | "detailnormal" | "lut" | "mask" => ("data", true),
        "normal_gl" => ("normal_gl", false),
        "orm" => ("orm", false),
        _ => return None,
    })
}

pub fn tree_textures(dir: &str, exports: &str, out: &str) -> Result<()> {
    let game = GameData::open(dir)?;
    let library = TextureLibrary::new(&game, TextureIndex::load_or_build(&game, Path::new(TEXTURE_INDEX_CACHE)));
    // Every exported texture file, by the game's texture ID.
    let mut files: BTreeMap<u32, Vec<(PathBuf, String)>> = BTreeMap::new();
    for model in std::fs::read_dir(exports)?.flatten() {
        let Ok(textures) = std::fs::read_dir(model.path().join("textures")) else { continue };
        for file in textures.flatten() {
            let path = file.path();
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else { continue };
            if !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")) {
                continue;
            }
            let Some((id, slot)) = stem.split_once('_') else { continue };
            let (Ok(id), Some(_)) = (u32::from_str_radix(id, 16), form(slot)) else { continue };
            files.entry(id).or_default().push((path, slot.to_owned()));
        }
    }
    let out_dir = Path::new(out).join("textures");
    std::fs::create_dir_all(&out_dir)?;
    let mut made: Vec<String> = Vec::new();
    let mut looked = 0;
    for (id, candidates) in &files {
        let Some(texture) = library.load(*id) else { continue };
        let Some(game) = texture.decode_rgba8(0, 0) else { continue };
        looked += 1;
        // The newest worked-on file of the texture, in the game's form.
        let mut chosen: Option<(std::time::SystemTime, PathBuf, Vec<u8>, (u32, u32), bool)> = None;
        for (path, slot) in candidates {
            let Some((kind, _)) = form(slot) else { continue };
            let image = image::open(path).map_err(|e| Error::Format(format!("{}: {e}", path.display())))?.into_rgba8();
            let (width, height) = image.dimensions();
            let mut rgba = image.into_raw();
            let same_size = (width, height) == (texture.width, texture.height);
            // The game's alpha, at this picture's size, for what was made
            // without it.
            let game_alpha = |x: u32, y: u32| -> u8 {
                let (gx, gy) = ((x as u64 * texture.width as u64 / width as u64) as u32, (y as u64 * texture.height as u64 / height as u64) as u32);
                game[((gy * texture.width + gx) * 4 + 3) as usize]
            };
            // Where the game keeps two channels of a normal map, the export
            // made up the third: it goes back to what the game has there.
            let flat_blue = game.chunks_exact(4).all(|p| p[2] == game[2]).then_some(game[2]);
            match kind {
                "normal_gl" => {
                    for (i, p) in rgba.chunks_exact_mut(4).enumerate() {
                        p[1] = 255 - p[1];
                        if let Some(blue) = flat_blue {
                            p[2] = blue;
                        }
                        p[3] = game_alpha(i as u32 % width, i as u32 / width);
                    }
                }
                "orm" => {
                    for (i, p) in rgba.chunks_exact_mut(4).enumerate() {
                        let (occlusion, rough, metal) = (p[0], p[1], p[2]);
                        p.copy_from_slice(&[metal, 255 - rough, occlusion, game_alpha(i as u32 % width, i as u32 / width)]);
                    }
                }
                _ => {}
            }
            // A normal map is told apart by the two channels the game has.
            let channels = if slot.starts_with("normal") || slot == "detailnormal" { 2 } else { 3 };
            let changed = !same_size || {
                let differ: u64 = rgba.chunks_exact(4).zip(game.chunks_exact(4)).map(|(a, b)| (0..channels).map(|c| (a[c] as i32 - b[c] as i32).unsigned_abs() as u64).sum::<u64>()).sum();
                differ as f64 / (width as f64 * height as f64 * channels as f64) > CHANGED
            };
            if !changed {
                continue;
            }
            let when = std::fs::metadata(path).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            let colour = form(slot).is_some_and(|(kind, _)| kind == "colour");
            if chosen.as_ref().is_none_or(|(newest, ..)| when > *newest) {
                chosen = Some((when, path.clone(), rgba, (width, height), colour));
            }
        }
        let Some((_, path, rgba, (width, height), colour)) = chosen else { continue };
        let packed = pack::build(pack::Image { width, height, rgba }, pack::Encoding::Bc7, colour).map_err(|e| Error::Format(format!("{}: {e}", path.display())))?;
        let name = na_formats::replace::file_name(na_formats::identify::content_hash(texture.level(0, 0)));
        std::fs::write(out_dir.join(&name), packed.to_dds())?;
        println!("{id:08x}: {} ({}x{} -> {width}x{height}) -> {name}", path.display(), texture.width, texture.height);
        made.push(name);
    }
    // Replacements from an earlier run whose texture is no longer worked on.
    for old in std::fs::read_dir(&out_dir)?.flatten() {
        let name = old.file_name().to_string_lossy().into_owned();
        if name.ends_with(".dds") && !made.contains(&name) {
            std::fs::remove_file(old.path())?;
            println!("{name}: no longer upscaled, taken away");
        }
    }
    println!("{looked} textures looked at, {} upscaled, in {}", made.len(), out_dir.display());
    Ok(())
}
