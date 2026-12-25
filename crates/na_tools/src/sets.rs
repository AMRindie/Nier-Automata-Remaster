//! Packing an export of the world's most-used textures (`na texture-top`)
//! back into the pack: `na texture-repack`.
//!
//! Each folder of the export is one colour texture of the game's with the
//! normal map and mask its materials draw it with, named in the folder's
//! `texture.txt`. What the folder holds may be
//!
//! * the game's files painted over: `<id>_albedo.png`, `<id>_normal.png`
//!   (the game's form: green pointing down, as DirectX has it) and
//!   `<id>_mask.png` (red metalness, green glossiness, blue occlusion), or
//!   `<id>_normal_gl.png` and `<id>_orm.png` (a 3D program's forms, as `na
//!   model-export` writes them), and
//! * a texture set as a library hands it out (Poly Haven, ambientCG and the
//!   like), its files named as they come: each is told by the words of its
//!   name (`diff`, `albedo`, `basecolor`, `color`; `nor` or `normal`, with
//!   `gl` or `dx`; `arm` or `orm`; `ao` or `occlusion`; `rough`; `gloss`;
//!   `metal`; `disp` or `height`), in PNG, JPEG, TGA or EXR.
//!
//! A painted-over file of the game's comes first; a set's map stands in for
//! one that is still the game's. All is turned into the game's form: a
//! set's occlusion, roughness and metalness (an `arm` map, or a map each)
//! become the mask, over the game's own where a map is missing; a normal
//! map is turned the game's way up where it isn't (as its name says, or,
//! where its name doesn't, as measured: see [`opengl`]); a colour map with
//! no alpha keeps the game's, which on a layered ground is the height its
//! layers blend by (a set's height map takes its place there, its values
//! spread as the game's were: see [`spread_like`]). Each that
//! then differs from the game's is packed as its replacement into the
//! pack's `textures/`, and what an earlier run packed and this one didn't is
//! taken away again (the export's `packed.txt` lists what it packed: nothing
//! else there is touched). Subfolders (an `Old` one, say) are not looked in.

use crate::pack;
use image::RgbaImage;
use na_archive::{Error, GameData, Result};
use na_formats::textures::{TextureIndex, TextureLibrary};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const TEXTURE_INDEX_CACHE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../cache/texture_index.txt");

/// How far, on average, a picture must be from the game's (levels of 255
/// per channel) to count as worked on: PNG round trips are exact.
const CHANGED: f64 = 0.5;

/// A normal map or mask drawn with more other colour textures than this is
/// a swatch the game shares (grass's mask is a flat 32 by 32 drawn with 429
/// others), and is not replaced from one folder: all of them would wear it.
const SHARED: usize = 8;

/// What a folder's files stand in for (its `texture.txt`).
#[derive(Default)]
struct Roles {
    albedo: Option<u32>,
    normal: Option<u32>,
    mask: Option<u32>,
    /// Drawn by a layered material, whose colour's alpha is a height.
    layered: bool,
    /// Normal maps and masks other colour textures are drawn with too: how
    /// many.
    shared: BTreeMap<u32, usize>,
}

fn hex(word: &str) -> Option<u32> {
    (word.len() == 8).then(|| u32::from_str_radix(word, 16).ok()).flatten()
}

/// The folder's `texture.txt`, or, without one, what its name and the
/// game's files in it say.
fn roles(folder: &Path, files: &[(PathBuf, String)]) -> Roles {
    let mut roles = Roles::default();
    if let Ok(text) = std::fs::read_to_string(folder.join("texture.txt")) {
        for line in text.lines().filter(|line| !line.starts_with('#')) {
            let words: Vec<&str> = line.split_whitespace().collect();
            match words.as_slice() {
                ["layered", yes, ..] => roles.layered = *yes == "yes",
                [role, id, rest @ ..] => {
                    let Some(id) = hex(id) else { continue };
                    match *role {
                        "albedo" => roles.albedo = Some(id),
                        "normal" => roles.normal = Some(id),
                        "mask" => roles.mask = Some(id),
                        _ => continue,
                    }
                    // "... also drawn with N other colour textures"
                    if let Some(n) = rest.iter().find_map(|w| w.parse::<usize>().ok()) {
                        roles.shared.insert(id, n);
                    }
                }
                _ => {}
            }
        }
        return roles;
    }
    let name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    roles.albedo = name.rsplit_once('(').and_then(|(_, rest)| hex(rest.trim_end_matches(')')));
    for (_, stem) in files {
        if let Some((id, slot)) = stem.split_once('_').and_then(|(id, slot)| Some((hex(id)?, slot))) {
            match slot.trim_end_matches(|c: char| c.is_ascii_digit()) {
                "albedo" => roles.albedo = roles.albedo.or(Some(id)),
                "normal" | "normal_gl" => roles.normal = Some(id),
                "mask" | "orm" => roles.mask = Some(id),
                _ => {}
            }
        }
    }
    roles
}

/// What a library's map is, by the words of its file's name.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Map {
    Albedo,
    /// Whether it says it is OpenGL's way up (`Some(true)`), DirectX's
    /// (`Some(false)`), or doesn't say.
    Normal(Option<bool>),
    Arm,
    Ao,
    Rough,
    Gloss,
    Metal,
    Height,
}

/// Read from the end of the name, where libraries say what a map is (before
/// its size and format: `rough_plaster_brick_04_disp_2k`, whose first word
/// is no roughness; `Concrete034_2K-PNG_NormalGL`).
fn map_of(stem: &str) -> Option<Map> {
    let lower = stem.to_ascii_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).collect();
    // `gl` or `dx` after `nor`: which way up the normal is.
    let mut way: Option<bool> = None;
    for word in words.iter().rev() {
        let starts = |w: &str| word.starts_with(w);
        let map = match *word {
            "gl" | "opengl" => {
                way = Some(true);
                continue;
            }
            "dx" | "directx" => {
                way = Some(false);
                continue;
            }
            "arm" | "orm" => Map::Arm,
            "ao" => Map::Ao,
            "bump" => Map::Height,
            "col" => Map::Albedo,
            _ if starts("normalgl") => Map::Normal(Some(true)),
            _ if starts("normaldx") => Map::Normal(Some(false)),
            _ if starts("nor") => Map::Normal(way),
            _ if starts("ambientocclusion") || starts("occlusion") => Map::Ao,
            _ if starts("rough") => Map::Rough,
            _ if starts("gloss") || starts("smooth") => Map::Gloss,
            _ if starts("metal") => Map::Metal,
            _ if starts("disp") || starts("height") => Map::Height,
            _ if starts("diff") || starts("albedo") || starts("basecolo") || starts("color") || starts("colour") => Map::Albedo,
            // A size, a format, a number, or the set's own name.
            _ => continue,
        };
        return Some(map);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_by_name() {
        assert_eq!(map_of("rough_plaster_brick_04_disp_2k"), Some(Map::Height));
        assert_eq!(map_of("rough_plaster_brick_04_rough_2k"), Some(Map::Rough));
        assert_eq!(map_of("rough_plaster_brick_04_ao_2k"), Some(Map::Ao));
        assert_eq!(map_of("rough_plaster_brick_04_arm_2k"), Some(Map::Arm));
        assert_eq!(map_of("rough_plaster_brick_04_nor_gl_2k"), Some(Map::Normal(Some(true))));
        assert_eq!(map_of("rough_plaster_brick_04_nor_dx_2k"), Some(Map::Normal(Some(false))));
        assert_eq!(map_of("rough_plaster_brick_04_diff_2k"), Some(Map::Albedo));
        assert_eq!(map_of("Concrete034_2K-PNG_NormalGL"), Some(Map::Normal(Some(true))));
        assert_eq!(map_of("Concrete034_2K-PNG_Color"), Some(Map::Albedo));
        assert_eq!(map_of("Concrete034_2K-PNG_AmbientOcclusion"), Some(Map::Ao));
        assert_eq!(map_of("Concrete034_2K-PNG_Displacement"), Some(Map::Height));
        assert_eq!(map_of("Concrete034_2K-PNG_Metalness"), Some(Map::Metal));
        assert_eq!(map_of("Ground_Albedo"), Some(Map::Albedo));
        assert_eq!(map_of("Ground_Normal"), Some(Map::Normal(None)));
        assert_eq!(map_of("notes"), None);
    }
}

/// The first of a set's maps of a kind.
fn find(maps: &[(Map, PathBuf)], kind: impl Fn(&Map) -> bool) -> Option<PathBuf> {
    maps.iter().find(|(m, _)| kind(m)).map(|(_, p)| p.clone())
}

fn read(path: &Path) -> Result<RgbaImage> {
    Ok(image::open(path).map_err(|e| Error::Format(format!("{}: {e}", path.display())))?.into_rgba8())
}

/// A height map's values given the spread of the game's height in the
/// alpha it replaces, each keeping its rank: the highest of it the highest
/// still, but as high as the game's highest. A layered ground blends a
/// layer in where the vertex colour passes the height below it, against a
/// spread the game's art was made for: a library's height is often far
/// flatter (Material-461-A's dry grass: 90% of it within 0.47 to 0.58,
/// where the game's ran from 0.08 to 0.90), and put in as it was, every
/// pixel was about the same height, the edge between the layers a smooth
/// line along the vertex colours and the share of each layer changed. It is
/// blurred by a pixel first, so that an 8-bit map stretched far has no
/// steps: its ties are broken by its neighbours.
fn spread_like(height: &RgbaImage, game_alpha: &[u8]) -> Vec<u8> {
    let (w, h) = height.dimensions();
    let at = |x: i64, y: i64| height.get_pixel(x.rem_euclid(w as i64) as u32, y.rem_euclid(h as i64) as u32).0[0] as f32;
    let soft: Vec<f32> = (0..h as i64)
        .flat_map(|y| (0..w as i64).map(move |x| (x, y)))
        .map(|(x, y)| (4.0 * at(x, y) + at(x - 1, y) + at(x + 1, y) + at(x, y - 1) + at(x, y + 1)) / 8.0)
        .collect();
    let mut order: Vec<u32> = (0..soft.len() as u32).collect();
    order.sort_by(|&a, &b| soft[a as usize].total_cmp(&soft[b as usize]));
    let mut target = game_alpha.to_vec();
    target.sort_unstable();
    let mut out = vec![0u8; soft.len()];
    for (rank, &i) in order.iter().enumerate() {
        out[i as usize] = target[rank * target.len() / order.len()];
    }
    out
}

fn sized(image: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    if image.dimensions() == (width, height) {
        image.clone()
    } else {
        image::imageops::resize(image, width, height, image::imageops::FilterType::Triangle)
    }
}

/// Whether a normal map is OpenGL's way up (green pointing up the picture)
/// rather than the game's (DirectX's, down), measured: the slopes a normal
/// map gives (-x/z across, -y/z down) are those of a surface only when read
/// the right way up, and then they have no curl (what is gained going round
/// any little square is nothing); read the wrong way, they curl. Checked on
/// a Poly Haven DirectX map against its height map (slopes correlate 0.89):
/// curl 0.05 as stored, 0.23 turned over.
fn opengl(normal: &RgbaImage) -> (bool, f64, f64) {
    let small = sized(normal, normal.width().min(512), normal.height().min(512));
    let (w, h) = small.dimensions();
    let slope = |x: u32, y: u32| {
        let p = small.get_pixel(x % w, y % h).0;
        let (nx, ny, nz) = (p[0] as f64 / 127.5 - 1.0, p[1] as f64 / 127.5 - 1.0, (p[2] as f64 / 127.5 - 1.0).max(0.2));
        (-nx / nz, -ny / nz)
    };
    let (mut stored, mut turned) = (0.0, 0.0);
    for y in 0..h {
        for x in 0..w {
            let dq_dx = slope(x + 1, y).1 - slope(x + w - 1, y).1;
            let dp_dy = slope(x, y + 1).0 - slope(x, y + h - 1).0;
            stored += (dq_dx - dp_dy).abs();
            turned += (-dq_dx - dp_dy).abs();
        }
    }
    let n = (w * h) as f64;
    (turned < stored, stored / n, turned / n)
}

/// How far a picture is from the game's, in levels of 255, over the first
/// `channels` channels; anything of another size counts as far.
fn differs(image: &RgbaImage, game: &RgbaImage, channels: usize) -> bool {
    if image.dimensions() != game.dimensions() {
        return true;
    }
    let total: u64 = image.as_raw().chunks_exact(4).zip(game.as_raw().chunks_exact(4)).map(|(a, b)| (0..channels).map(|c| (a[c] as i32 - b[c] as i32).unsigned_abs() as u64).sum::<u64>()).sum();
    total as f64 / (image.width() as f64 * image.height() as f64 * channels as f64) > CHANGED
}

pub fn repack(dir: &str, exports: &str, pack: &str) -> Result<()> {
    let game = GameData::open(dir)?;
    let library = TextureLibrary::new(&game, TextureIndex::load_or_build(&game, Path::new(TEXTURE_INDEX_CACHE)));
    let out_dir = Path::new(pack).join("textures");
    std::fs::create_dir_all(&out_dir)?;
    let game_image = |id: u32| -> Option<(RgbaImage, u64)> {
        let texture = library.load(id)?;
        let pixels = texture.decode_rgba8(0, 0)?;
        Some((RgbaImage::from_raw(texture.width, texture.height, pixels)?, na_formats::identify::content_hash(texture.level(0, 0))))
    };
    let mut folders: Vec<PathBuf> = std::fs::read_dir(exports)?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    folders.sort();
    // What this run packs, and from which folder.
    let mut made: BTreeMap<String, String> = BTreeMap::new();
    for folder in &folders {
        let label = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut files: Vec<(PathBuf, String)> = std::fs::read_dir(folder)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|x| ["png", "jpg", "jpeg", "tga", "exr"].contains(&x.to_string_lossy().to_ascii_lowercase().as_str())))
            .filter_map(|p| Some((p.clone(), p.file_stem()?.to_string_lossy().into_owned())))
            .collect();
        files.sort();
        let roles = roles(folder, &files);
        // The game's files, by (id, slot), and a set's maps.
        let mut named: BTreeMap<(u32, String), PathBuf> = BTreeMap::new();
        let mut maps: Vec<(Map, PathBuf)> = Vec::new();
        for (path, stem) in &files {
            if let Some((id, slot)) = stem.split_once('_').and_then(|(id, slot)| Some((hex(id)?, slot.to_owned()))) {
                named.insert((id, slot), path.clone());
            } else if let Some(map) = map_of(stem) {
                maps.push((map, path.clone()));
            } else {
                println!("{label}: {} is none of the maps this knows, left alone", path.display());
            }
        }
        let map = |kind: &dyn Fn(&Map) -> bool| find(&maps, kind);
        let name = |path: &Path| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut said: Vec<String> = Vec::new();
        // Each replacement: the game's texture, its hash, the picture,
        // whether it is a colour, and where it came from.
        let mut out: Vec<(u32, u64, RgbaImage, bool, String)> = Vec::new();

        // The colour.
        if let Some((id, (game, hash))) = roles.albedo.and_then(|id| Some((id, game_image(id)?))) {
            let painted = named.get(&(id, "albedo".to_owned())).map(|p| read(p).map(|i| (i, p.clone()))).transpose()?.filter(|(i, _)| differs(i, &game, 3) || differs(i, &game, 4));
            let mut chosen = match painted {
                Some((image, path)) => Some((image, name(&path))),
                None => map(&|m| *m == Map::Albedo).map(|p| read(&p).map(|i| (i, name(&p)))).transpose()?,
            };
            // A height only where the game's has one: a layer whose alpha the
            // game left flat (grass's, all 255) is one nothing ever covers,
            // and given a height, the layer above it showed through it.
            let flat = game.pixels().all(|p| p.0[3] == game.get_pixel(0, 0).0[3]);
            let height = map(&|m| *m == Map::Height).filter(|_| roles.layered && !flat);
            if let Some(path) = map(&|m| *m == Map::Height).filter(|_| roles.layered && flat) {
                println!("{label}: {} not used: the game's texture has no height (its alpha is flat), so nothing blends by it", name(&path));
            }
            if chosen.is_none() && height.is_some() {
                chosen = Some((game.clone(), "the game's colour".to_owned()));
            }
            if let Some((mut image, from)) = chosen {
                let (w, h) = image.dimensions();
                let mut how = format!("colour from {from}");
                if let Some(path) = &height {
                    let height = sized(&read(path)?, w, h);
                    let game_alpha: Vec<u8> = game.pixels().map(|p| p.0[3]).collect();
                    image.pixels_mut().zip(spread_like(&height, &game_alpha)).for_each(|(p, a)| p.0[3] = a);
                    how += &format!(", its layers' height from {}, spread as the game's height was", name(path));
                } else if image.pixels().all(|p| p.0[3] == 255) && game.pixels().any(|p| p.0[3] < 255) {
                    let alpha = sized(&game, w, h);
                    image.pixels_mut().zip(alpha.pixels()).for_each(|(p, q)| p.0[3] = q.0[3]);
                    how += if roles.layered { ", the game's alpha kept (its layers' height)" } else { ", the game's alpha kept (its cut-out)" };
                }
                if differs(&image, &game, 4) {
                    out.push((id, hash, image, true, how));
                }
            }
        }

        // The normal map.
        if let Some((id, (game, hash))) = roles.normal.and_then(|id| Some((id, game_image(id)?))) {
            let painted = named.get(&(id, "normal".to_owned())).map(|p| read(p).map(|i| (i, p.clone(), None))).transpose()?.filter(|(i, ..)| differs(i, &game, 2));
            let gl = named.get(&(id, "normal_gl".to_owned())).map(|p| read(p).map(|i| (i, p.clone(), Some(true)))).transpose()?;
            let set = maps.iter().find_map(|(m, p)| if let Map::Normal(gl) = m { Some((p.clone(), *gl)) } else { None });
            let chosen = match (painted, gl, set) {
                (Some(painted), ..) => Some(painted),
                (None, Some(gl), _) => Some(gl),
                (None, None, Some((path, gl))) => Some((read(&path)?, path, gl)),
                _ => None,
            };
            if let Some((mut image, path, says)) = chosen {
                let (measured, stored, turned) = opengl(&image);
                let turn = says.unwrap_or(measured);
                let why = match says {
                    Some(true) => "OpenGL by its name".to_owned(),
                    Some(false) => "DirectX by its name".to_owned(),
                    None => format!("measured {} (curl {stored:.3} as it is, {turned:.3} turned over)", if measured { "OpenGL" } else { "DirectX" }),
                };
                if says.is_some_and(|gl| gl != measured) {
                    println!("{label}: {} says {} but measures the other way; going by its name", name(&path), if turn { "OpenGL" } else { "DirectX" });
                }
                let (w, h) = image.dimensions();
                let alpha = sized(&game, w, h);
                for (p, q) in image.pixels_mut().zip(alpha.pixels()) {
                    if turn {
                        p.0[1] = 255 - p.0[1];
                    }
                    p.0[3] = q.0[3];
                }
                out.push((id, hash, image, false, format!("normal from {}, {why}{}", name(&path), if turn { ", turned the game's way up" } else { "" })));
            }
        }

        // A set's surface maps with no mask to go into: the game's material
        // has none of its own for this layer.
        if roles.mask.is_none() {
            let unused: Vec<String> = maps.iter().filter(|(m, _)| matches!(m, Map::Arm | Map::Ao | Map::Rough | Map::Gloss | Map::Metal)).map(|(_, p)| name(p)).collect();
            if !unused.is_empty() {
                println!("{label}: {} not used: the game's material has no mask of its own for this texture", unused.join(", "));
            }
        }
        // The mask: the game's, painted over, or made of a set's maps over
        // the game's own.
        if let Some((id, (game, hash))) = roles.mask.and_then(|id| Some((id, game_image(id)?))) {
            let painted = named.get(&(id, "mask".to_owned())).map(|p| read(p).map(|i| (i, p.clone()))).transpose()?.filter(|(i, _)| differs(i, &game, 3));
            let orm = named.get(&(id, "orm".to_owned())).cloned().or_else(|| map(&|m| *m == Map::Arm));
            let single = |kind: Map| map(&move |m| *m == kind);
            let (ao, rough, gloss, metal) = (single(Map::Ao), single(Map::Rough), single(Map::Gloss), single(Map::Metal));
            if let Some((image, path)) = painted {
                out.push((id, hash, image, false, format!("mask from {}", name(&path))));
            } else if orm.is_some() || ao.is_some() || rough.is_some() || gloss.is_some() || metal.is_some() {
                // Each map read once, as it can be (an EXR this can't read
                // leaves its channel to the arm map or the game's).
                let mut used: Vec<String> = Vec::new();
                let mut load = |path: &Option<PathBuf>| -> Option<RgbaImage> {
                    let path = path.as_ref()?;
                    match read(path) {
                        Ok(image) => {
                            used.push(name(path));
                            Some(image)
                        }
                        Err(e) => {
                            println!("{label}: {e}; left out");
                            None
                        }
                    }
                };
                let (orm, ao, rough, gloss, metal) = (load(&orm), load(&ao), load(&rough), load(&gloss), load(&metal));
                let (w, h) = [&orm, &ao, &rough, &gloss, &metal].iter().filter_map(|m| m.as_ref().map(|m| m.dimensions())).max().unwrap_or(game.dimensions());
                let mut mask = sized(&game, w, h);
                let fit = |m: &Option<RgbaImage>| m.as_ref().map(|m| sized(m, w, h));
                let (orm, ao, rough, gloss, metal) = (fit(&orm), fit(&ao), fit(&rough), fit(&gloss), fit(&metal));
                for (i, p) in mask.pixels_mut().enumerate() {
                    let (x, y) = (i as u32 % w, i as u32 / w);
                    let at = |m: &Option<RgbaImage>, c: usize| m.as_ref().map(|m| m.get_pixel(x, y).0[c]);
                    // Red metalness, green glossiness, blue occlusion; alpha
                    // the game's.
                    if let Some(v) = at(&metal, 0).or(at(&orm, 2)) {
                        p.0[0] = v;
                    }
                    if let Some(v) = at(&gloss, 0).or(at(&rough, 0).or(at(&orm, 1)).map(|r| 255 - r)) {
                        p.0[1] = v;
                    }
                    if let Some(v) = at(&ao, 0).or(at(&orm, 0)) {
                        p.0[2] = v;
                    }
                }
                out.push((id, hash, mask, false, format!("mask from {}", used.join(", "))));
            }
        }
        if let Some(path) = map(&|m| *m == Map::Height).filter(|_| !roles.layered) {
            println!("{label}: {} not used: the renderer has no relief from height (only a layered ground's colour alpha is one)", name(&path));
        }
        for (id, hash, image, colour, how) in out {
            let file = na_formats::replace::file_name(hash);
            if let Some(other) = made.get(&file) {
                println!("{label}: {id:08x} is also packed from {other}; this one wins");
            }
            if let Some(&n) = roles.shared.get(&id).filter(|n| **n > SHARED) {
                println!("{label}: {id:08x} not packed: it is drawn with {n} other colour textures, which would all wear it (a swatch the game shares, such as a flat mask)");
                continue;
            }
            if let Some(n) = roles.shared.get(&id).filter(|n| **n > 0) {
                println!("{label}: note, {id:08x} is also drawn with {n} other colour texture{}: it changes there too", if *n == 1 { "" } else { "s" });
            }
            let (width, height) = image.dimensions();
            let packed = pack::build(pack::Image { width, height, rgba: image.into_raw() }, pack::Encoding::Bc7, colour).map_err(|e| Error::Format(format!("{label}: {id:08x}: {e}")))?;
            std::fs::write(out_dir.join(&file), packed.to_dds())?;
            made.insert(file, label.clone());
            said.push(how);
        }
        if !said.is_empty() {
            println!("{label}:\n    {}", said.join("\n    "));
        }
    }
    // What an earlier run packed and this one didn't.
    let list = Path::new(exports).join("packed.txt");
    for name in std::fs::read_to_string(&list).unwrap_or_default().lines().filter(|name| name.ends_with(".dds") && !made.contains_key(*name)) {
        let old = out_dir.join(name);
        if old.exists() {
            std::fs::remove_file(old)?;
            println!("{name}: no longer worked on, taken away");
        }
    }
    std::fs::write(&list, made.keys().map(|name| format!("{name}\n")).collect::<String>())?;
    println!("{} folders looked at, {} textures packed into {}", folders.len(), made.len(), out_dir.display());
    Ok(())
}
