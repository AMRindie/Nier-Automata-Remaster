//! Which of the game's textures are seen most, so that they can be worked
//! on first: `na texture-top`.
//!
//! Every tile of the open world (`wd1` to `wd5`) and every prop its layouts
//! place there is gone through at its most detailed level, and each colour
//! texture (a material's `g_AlbedoMap`, or a layered one's `g_AlbedoMap1`
//! to `3`) is credited with the area of the triangles that wear it, in square
//! metres of the world: a prop's once for each place it stands, by the
//! square of its scale. A layered ground's every layer is credited with all
//! of the ground (which of them shows where is the vertex colours' say).
//! What is drawn over more than [`BACKDROP`] at once is left out: the sky's
//! dome, the sea, the far hills, which are vast and never seen up close
//! (counted, the dome alone was 450 square kilometres).
//!
//! The most-used are exported, each into a folder of its own with the
//! normal map and the mask that go with it in the same material (and
//! layer), as `<id>_albedo.png`, `<id>_normal.png` and `<id>_mask.png`, the
//! game's own pictures, and `texture.txt`, which names them for `na
//! texture-repack` (which packs back what is changed in the folder, or a
//! texture set put there: see `sets`); `INDEX.txt` says what each is and
//! where it is used, and `usage.tsv` lists every colour texture of the world
//! by area.

use na_archive::{Error, GameData, Result};
use na_formats::model::ModelAsset;
use na_formats::textures::{TextureIndex, TextureLibrary};
use na_formats::wmb::Wmb;
use na_formats::world;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

const TEXTURE_INDEX_CACHE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../cache/texture_index.txt");

/// A batch wider than this, in metres, is a backdrop (a world tile is 150
/// by 173 m).
const BACKDROP: f64 = 450.0;

/// Placeholders the game's materials name and nobody sees: a UV test grid,
/// in the albedo slot of 61 models' water, shadow-only and unlit materials.
const PLACEHOLDERS: [u32; 1] = [0x6b4c_494d];

/// A colour texture smaller than this on a side is a swatch, not a picture
/// worth working on.
const SMALLEST: u32 = 128;

/// What is known of one colour texture's use.
#[derive(Default)]
struct Use {
    /// Square metres of the world that wear it.
    area: f64,
    /// Which models (tiles and props) wear it, and how much of it each.
    models: BTreeMap<String, f64>,
    /// The shaders of the materials that wear it.
    shaders: BTreeSet<String>,
    /// The textures beside it in the same material and layer, by slot
    /// (`normal`, `mask`), each with the area they share.
    mates: BTreeMap<(&'static str, u32), f64>,
    /// How many times it repeats over a square metre, area-weighted.
    repeats: f64,
    /// Whether a layered material draws it (its alpha is then a height).
    layered: bool,
}

/// What a model's colour textures cover of it, in its own square metres.
struct Covered {
    id: u32,
    area: f64,
    /// Its normal map and mask, by slot.
    mates: Vec<(&'static str, u32)>,
    shader: String,
    repeat: f64,
    layered: bool,
}

fn model_use(wmb: &Wmb) -> Vec<Covered> {
    let mut out = Vec::new();
    let Some(lod) = wmb.main_lod() else { return out };
    for (batch, draw) in wmb.lod_draws(lod) {
        let Some(material) = wmb.materials.get(draw.material as usize) else { continue };
        if material.shader.to_ascii_uppercase().starts_with("NULL") {
            continue;
        }
        let Some(group) = wmb.vertex_groups.get(batch.vertex_group as usize) else { continue };
        let Some(indices) = group.indices.get(batch.index_start as usize..(batch.index_start + batch.index_count) as usize) else { continue };
        let at = |i: u32| {
            let v = &group.vertices[i as usize];
            [0, 1, 2].map(|k| (v.position[k] + v.card[k]) as f64)
        };
        let triangle = |t: &[u32]| {
            let [a, b, c] = [at(t[0]), at(t[1]), at(t[2])];
            let (u, w) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
            let n = [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0]];
            0.5 * (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt()
        };
        let valid = |t: &&[u32]| t.iter().all(|&i| (i as usize) < group.vertices.len());
        let area: f64 = indices.chunks_exact(3).filter(valid).map(triangle).sum();
        let (low, high) = indices.iter().filter(|&&i| (i as usize) < group.vertices.len()).map(|&i| at(i)).fold(([f64::MAX; 3], [f64::MIN; 3]), |(l, h), p| ([0, 1, 2].map(|k| l[k].min(p[k])), [0, 1, 2].map(|k| h[k].max(p[k]))));
        let across = ((high[0] - low[0]).powi(2) + (high[1] - low[1]).powi(2) + (high[2] - low[2]).powi(2)).sqrt();
        if area <= 0.0 || across > BACKDROP {
            continue;
        }
        let variable = |name: &str| material.variables.iter().find(|(n, _)| n == name).map(|(_, v)| *v as f64);
        // A plain material's one layer, or a layered one's (`g_AlbedoMap1`
        // to `3`, each with its own normal map and mask beside it).
        for layer in ["", "1", "2", "3"] {
            let Some(id) = material.texture(&format!("g_AlbedoMap{layer}")) else { continue };
            let mates: Vec<(&'static str, u32)> = [("normal", "g_NormalMap"), ("mask", "g_MaskMap")].iter().filter_map(|(slot, name)| material.texture(&format!("{name}{layer}")).map(|id| (*slot, id))).collect();
            // How often it repeats over its uvs.
            let tiled = |x: &str, y: &str| variable(x).unwrap_or(1.0) * variable(y).unwrap_or(1.0);
            let repeat = if layer.is_empty() { tiled("g_Tile_X", "g_Tile_Y") } else { tiled(&format!("g_MaterialTile{layer}_X"), &format!("g_MaterialTile{layer}_Y")) };
            out.push(Covered { id, area, mates, shader: material.shader.clone(), repeat, layered: material.texture("g_AlbedoMap2").is_some() });
        }
    }
    out
}

pub fn top_textures(dir: &str, out: &str, count: usize) -> Result<()> {
    let game = GameData::open(dir)?;
    let library = TextureLibrary::new(&game, TextureIndex::load_or_build(&game, Path::new(TEXTURE_INDEX_CACHE)));
    let mut uses: BTreeMap<u32, Use> = BTreeMap::new();
    let credit = |uses: &mut BTreeMap<u32, Use>, model: &str, wmb: &Wmb, times: f64| {
        for covered in model_use(wmb) {
            let (area, entry) = (covered.area * times, uses.entry(covered.id).or_default());
            entry.area += area;
            *entry.models.entry(model.to_owned()).or_default() += area;
            entry.shaders.insert(covered.shader);
            for mate in covered.mates {
                *entry.mates.entry(mate).or_default() += area;
            }
            entry.repeats += covered.repeat * area;
            entry.layered |= covered.layered;
        }
    };
    // The tiles, and how many times (by the square of their scale) each
    // prop stands in them.
    let mut props: BTreeMap<String, f64> = BTreeMap::new();
    let mut tiles = 0;
    for area in ["wd1", "wd2", "wd3", "wd4", "wd5"] {
        for tile in world::tiles(&game, area) {
            let path = tile.path();
            if let Ok(asset) = ModelAsset::load(&game, &path) {
                credit(&mut uses, &path, &asset.wmb, 1.0);
                tiles += 1;
            }
            if let Ok(Some(lay)) = world::tile_layout(&game, &tile) {
                // `bga*` are editor markers for gameplay areas.
                for asset in lay.assets.iter().filter(|a| !a.model().starts_with("bga")) {
                    let times: f64 = asset.placements().map(|t| (t.scale[0] * t.scale[1] * t.scale[2]).abs().powf(2.0 / 3.0) as f64).sum();
                    *props.entry(asset.model().to_owned()).or_default() += times;
                }
            }
        }
    }
    let placed: f64 = props.values().sum();
    for (model, times) in &props {
        if let Ok(asset) = ModelAsset::load(&game, model) {
            credit(&mut uses, &asset.path, &asset.wmb, *times);
        }
    }
    println!("{tiles} tiles and {} props ({placed:.0} placements) looked at; {} colour textures in use", props.len(), uses.len());

    // Which colour textures each normal map and mask is drawn with.
    let mut drawn_with: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
    for (id, u) in &uses {
        for (_, mate) in u.mates.keys() {
            drawn_with.entry(*mate).or_default().insert(*id);
        }
    }

    // Most first; only pictures worth working on.
    let mut ranked: Vec<(u32, &Use)> = uses.iter().map(|(id, u)| (*id, u)).collect();
    ranked.sort_by(|a, b| b.1.area.total_cmp(&a.1.area));
    std::fs::create_dir_all(out)?;
    let mut tsv = String::from("rank\tid\tarea_m2\twidth\theight\tmodels\tshaders\ttop_models\n");
    let mut index = String::new();
    let mut exported = 0;
    // The same picture is stored under several IDs, and replaced by one
    // file for all of them: exported once (05 and 11 of the first export
    // were one concrete).
    let mut pictures: BTreeMap<u64, String> = BTreeMap::new();
    for (rank, (id, u)) in ranked.iter().enumerate() {
        let texture = library.load(*id);
        let (width, height) = texture.as_ref().map_or((0, 0), |t| (t.width, t.height));
        let mut top: Vec<(&String, &f64)> = u.models.iter().collect();
        top.sort_by(|a, b| b.1.total_cmp(a.1));
        let names: Vec<String> = top.iter().take(4).map(|(m, a)| format!("{m} {a:.0}")).collect();
        let shaders: Vec<&str> = u.shaders.iter().map(String::as_str).collect();
        let _ = writeln!(tsv, "{}\t{id:08x}\t{:.0}\t{width}\t{height}\t{}\t{}\t{}", rank + 1, u.area, u.models.len(), shaders.join(","), names.join("; "));
        if exported >= count || PLACEHOLDERS.contains(id) {
            continue;
        }
        let Some(texture) = texture.filter(|t| t.width.min(t.height) >= SMALLEST && t.layers == 1) else { continue };
        let Some(rgba) = texture.decode_rgba8(0, 0) else { continue };
        let picture = na_formats::identify::content_hash(texture.level(0, 0));
        if let Some(first) = pictures.get(&picture) {
            println!("    {id:08x} is the same picture as {first}: not exported again");
            continue;
        }
        pictures.insert(picture, format!("{:02} ({id:08x})", exported + 1));
        // One colour all over: nothing to paint.
        let first = &rgba[..4];
        if rgba.chunks_exact(4).all(|p| p.iter().zip(first).all(|(a, b)| (*a as i32 - *b as i32).abs() <= 2)) {
            continue;
        }
        exported += 1;
        let folder = Path::new(out).join(format!("{exported:02} {id:08x}"));
        std::fs::create_dir_all(&folder)?;
        let save = |id: u32, slot: &str, rgba: &[u8], width: u32, height: u32| -> Result<String> {
            let name = format!("{id:08x}_{slot}.png");
            image::save_buffer(folder.join(&name), rgba, width, height, image::ColorType::Rgba8).map_err(|e| Error::Format(format!("{name}: {e}")))?;
            Ok(name)
        };
        let mut files = vec![save(*id, "albedo", &rgba, width, height)?];
        // What the folder stands in for, for `na texture-repack`.
        let mut roles = format!("# What this folder's files replace, for na texture-repack: keep this file.
albedo {id:08x}
");
        // Its normal map and mask: those it shares the most of the world with.
        for slot in ["normal", "mask"] {
            let Some((&(_, mate), _)) = u.mates.iter().filter(|((s, _), _)| *s == slot).max_by(|a, b| a.1.total_cmp(b.1)) else { continue };
            let Some(t) = library.load(mate) else { continue };
            let Some(pixels) = t.decode_rgba8(0, 0) else { continue };
            files.push(format!("{} ({}x{})", save(mate, slot, &pixels, t.width, t.height)?, t.width, t.height));
            let others = drawn_with.get(&mate).map_or(0, |with| with.len().saturating_sub(1));
            let _ = writeln!(roles, "{slot} {mate:08x}{}", if others > 0 { format!(" also drawn with {others} other colour textures") } else { String::new() });
        }
        let _ = writeln!(roles, "layered {}", if u.layered { "yes" } else { "no" });
        std::fs::write(folder.join("texture.txt"), roles)?;
        let repeat = u.repeats / u.area.max(1e-6);
        let _ = writeln!(
            index,
            "{exported:02} {id:08x}: {width}x{height}, {:.0} m2 of the world{}\n    files: {}\n    shaders: {}\n    used most by: {}\n",
            u.area,
            if (repeat - 1.0).abs() > 0.05 { format!(", tiled {repeat:.1}x over its uvs") } else { String::new() },
            files.join(", "),
            shaders.join(", "),
            names.join("; ")
        );
        println!("{exported:02} {id:08x}: {width}x{height}, {:.0} m2, {} models", u.area, u.models.len());
    }
    std::fs::write(Path::new(out).join("usage.tsv"), tsv)?;
    std::fs::write(Path::new(out).join("INDEX.txt"), format!("{}{index}", INDEX_HEAD))?;
    println!("{exported} exported to {out}; every colour texture of the world by area in usage.tsv");
    Ok(())
}

const INDEX_HEAD: &str = "\
The open world's most-used textures, most first (na texture-top).

Each folder holds a colour texture (<id>_albedo.png) and the normal map and
mask the game draws with it, exactly as the game has them, and texture.txt,
which says which of the game's textures the folder stands for (keep it).
Two ways to change them, which can be mixed:

  * Paint over the game's files, at any size (keep the file names; a ground
    texture repeats, so keep its edges meeting).
  * Drop a texture set into the folder as a library names it (Poly Haven,
    ambientCG...): colour (diff, albedo, basecolor, color), normal (nor_gl,
    nor_dx, NormalGL...), arm/orm, ao, roughness, gloss, metalness, and
    displacement/height, as PNG, JPEG, TGA or EXR. They are put into the
    game's form for you. A painted-over game file wins over a set's map.

Then, from the repository:

    target/release/na texture-repack \"$NA_DATA\" exports/textures pack

It says what it took from where; restart the game to see the result. Files
in subfolders (an Old folder, say) are not looked at, and folders can be
renamed.

What the game's maps hold, and what is done with a set's:

    albedo  colour (sRGB). Its alpha matters: a cut-out where the material
            cuts, and on a layered ground (texture.txt: layered yes) the
            height that decides where this layer shows through the one
            under it. A colour map without alpha keeps the game's; on a
            layered ground a set's height map becomes it, stretched to the
            game's range (where the game's alpha is flat, as grass's is,
            nothing blends by it and a height map is not used).
    normal  red and green the normal, green pointing down (DirectX). A
            set's OpenGL normal is turned over (by its name, or measured
            when the name doesn't say).
    mask    red metalness, green glossiness (1 - roughness), blue
            occlusion: made from a set's arm map, or its ao, roughness and
            metalness maps, over the game's where one is missing.

Height has no other use: the renderer draws no relief from it. A
normal map or mask that texture.txt says is drawn with other colour
textures changes on those too.

Sizes: 2048 is 5.6 MB of video memory a texture, 4096 is 22 MB, and the
card has 8 GB for the game and the remake together.

";
