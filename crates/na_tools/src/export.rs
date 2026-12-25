//! Exporting the game's models as glTF 2.0, to work on in a 3D program.
//!
//! `model-export`: each model goes into a folder of its own: one `.gltf`
//! (with its `.bin`) for every level of detail the model has, and its
//! textures as PNG files in `textures/`.
//!
//! `area-export`: a part of the open world, to remake. Each world tile at
//! its finest level in `tiles/` (placed on the world grid, so tiles opened
//! together line up), every prop the tiles place in `props/` (each once,
//! every level of detail), one `textures/` for all of them, the props'
//! placements in `placements.tsv`, and `<area>.gltf`: the tiles with every
//! prop standing where the game puts it, made of the same `.bin` files.
//!
//! What a 3D program needs is made from the game's own textures:
//!
//! * `<id>_albedo.png`: the colour, as the game has it (alpha is a cut-out
//!   where the material cuts).
//! * `<id>_normal_gl.png`: the normal map with green turned over (the game
//!   reads it the other way round from glTF), and its blue made up where
//!   the game stores two channels only. `<id>_normal.png` is the game's.
//! * `<id>_orm.png`: the game's mask (red metal, green glossiness, blue
//!   occlusion) as glTF wants it: red occlusion, green roughness, blue
//!   metal. `<id>_mask.png` is the game's.
//! * Every other texture a material names, as it is (`<id>_<slot>.png`).
//!
//! The geometry is the game's: metres, Y up, the triangles turned to glTF's
//! winding. Each of the game's meshes is one glTF mesh (one object in a 3D
//! program), a primitive per material. A texture that repeats over a
//! surface (`g_Tile`) has the repeat baked into the first UV set. The leaves
//! of the game's `Plt01` plants are stored as single points that the game's
//! vertex shader spreads into a card facing the camera; here each card is
//! spread facing +Z. Vertex colours (which say how far a plant's vertex
//! sways) are kept as the custom attribute `_COLOR`, not as a colour: in
//! glTF a colour would tint the model. A README beside them lists each
//! material's shader, its textures and its numbers.

use glam::{EulerRot, Mat4, Quat, Vec3};
use na_archive::{Error, GameData, Result};
use na_formats::lay::Transform;
use na_formats::model::ModelAsset;
use na_formats::textures::{TextureIndex, TextureLibrary};
use na_formats::wmb::{Lod, Material, Wmb};
use na_formats::world::{tile_layout, TileId};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Where the game-wide texture index is cached (the repository's `cache/`).
const TEXTURE_INDEX_CACHE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../cache/texture_index.txt");
/// Where the game's own shaders cut a cut-out material.
const GAME_ALPHA_CUT: f32 = 0.8;

/// The PNG files made of one texture, by what they are for; paths from the
/// export's root.
#[derive(Default, Clone)]
struct Made {
    albedo: Option<String>,
    normal_gl: Option<String>,
    orm: Option<String>,
}

/// The textures written so far, into one folder.
struct Textures {
    /// The export's root; `folder` is `root/textures`.
    root: PathBuf,
    made: HashMap<u32, Made>,
    written: HashSet<(u32, String)>,
    /// Each texture as a material slot names it (`g_AlbedoMap1`), by ID and
    /// short slot name: its PNG, from the root.
    files: HashMap<(u32, String), String>,
}

impl Textures {
    fn new(root: &Path) -> Result<Textures> {
        std::fs::create_dir_all(root.join("textures"))?;
        Ok(Textures { root: root.to_owned(), made: HashMap::new(), written: HashSet::new(), files: HashMap::new() })
    }
}

pub fn export_models(dir: &str, names: &[&str], out: &str) -> Result<()> {
    let game = GameData::open(dir)?;
    let library = TextureLibrary::new(&game, TextureIndex::load_or_build(&game, Path::new(TEXTURE_INDEX_CACHE)));
    for name in names {
        let asset = ModelAsset::load(&game, name)?;
        let stem = asset.path.rsplit('/').next().unwrap_or(&asset.path).to_owned();
        let folder = Path::new(out).join(&stem);
        let mut textures = Textures::new(&folder)?;
        export_textures(&asset, &library, &mut textures)?;
        let (levels, _) = export_levels(&asset, &textures, &folder, "", false)?;
        std::fs::write(folder.join("README.txt"), readme(&asset, &levels, "model-export", "textures/"))?;
        write_blender_script(&folder)?;
        print_levels(&asset, &folder, &levels);
    }
    Ok(())
}

/// Exports world tiles and the props they place; see the module notes.
/// The first tile is the area's origin.
pub fn export_area(dir: &str, out: &str, tiles: &[&str]) -> Result<()> {
    let game = GameData::open(dir)?;
    let library = TextureLibrary::new(&game, TextureIndex::load_or_build(&game, Path::new(TEXTURE_INDEX_CACHE)));
    let root = Path::new(out);
    let area = root.file_name().map_or_else(|| "area".to_owned(), |n| n.to_string_lossy().into_owned());
    let tiles: Vec<TileId> = tiles.iter().map(|t| TileId::parse(t).ok_or_else(|| Error::Format(format!("{t}: not a world tile (e.g. wd1/g11119)")))).collect::<Result<_>>()?;
    let origin = (tiles[0].x, tiles[0].z);
    let mut textures = Textures::new(root)?;
    std::fs::create_dir_all(root.join("tiles"))?;
    std::fs::create_dir_all(root.join("props"))?;

    // What goes into the whole area's scene: a piece and where it stands.
    let mut pieces: Vec<Piece> = Vec::new();
    let mut placed: Vec<(usize, String, Mat4)> = Vec::new();
    let mut props: BTreeMap<String, Option<usize>> = BTreeMap::new();
    let mut table = String::from("tile\tasset\tmodel\tx\ty\tz\trot_x\trot_y\trot_z\tscale_x\tscale_y\tscale_z\n");
    let mut tile_lines = Vec::new();

    for tile in &tiles {
        let name = tile.path();
        let stem = format!("g{:03}{:02}", tile.x, tile.z);
        let to_area = Mat4::from_translation(grid_offset(tile, origin));
        let asset = ModelAsset::load(&game, &name)?;
        export_textures(&asset, &library, &mut textures)?;
        let Some(lod) = asset.wmb.lods.iter().filter(|lod| lod.level >= 0).min_by_key(|lod| lod.level) else {
            println!("{name}: no levels of detail");
            continue;
        };
        let piece = export_lod(&asset.wmb, lod, &textures, root, &format!("tiles/{stem}"))?;
        write_gltf(&root.join("tiles").join(format!("{stem}.gltf")), "../", &[&piece], &[(0, stem.clone(), to_area)])?;
        let line = format!("tiles/{stem}.gltf: {name}, {} meshes, {} triangles", piece.meshes.len(), piece.triangles);
        std::fs::write(root.join("tiles").join(format!("{stem}.txt")), readme(&asset, &[line.clone()], "area-export", "../textures/"))?;
        println!("{line}");
        tile_lines.push(line);
        pieces.push(piece);
        placed.push((pieces.len() - 1, stem.clone(), to_area));

        let Some(layout) = tile_layout(&game, tile)? else { continue };
        for entry in &layout.assets {
            let model = entry.model().to_owned();
            if !props.contains_key(&model) {
                let finest = match ModelAsset::load(&game, &model) {
                    Ok(prop) => {
                        let folder = root.join("props").join(&model);
                        std::fs::create_dir_all(&folder)?;
                        export_textures(&prop, &library, &mut textures)?;
                        let (levels, finest) = export_levels(&prop, &textures, root, &format!("props/{model}/"), true)?;
                        std::fs::write(folder.join("README.txt"), readme(&prop, &levels, "area-export", "../../textures/"))?;
                        print_levels(&prop, &folder, &levels);
                        finest.map(|piece| {
                            pieces.push(piece);
                            pieces.len() - 1
                        })
                    }
                    Err(e) => {
                        println!("  {model}: {e}");
                        None
                    }
                };
                props.insert(model.clone(), finest);
            }
            for (i, t) in entry.placements().enumerate() {
                if let Some(piece) = props[&model] {
                    placed.push((piece, format!("{} {i}", entry.name), to_area * layout_matrix(t)));
                }
                let p = (to_area * layout_matrix(&Transform { rotation: [0.0; 3], scale: [1.0; 3], ..*t })).w_axis;
                let _ = writeln!(
                    table,
                    "{stem}\t{}\t{model}\t{:.3}\t{:.3}\t{:.3}\t{:.4}\t{:.4}\t{:.4}\t{:.3}\t{:.3}\t{:.3}",
                    entry.name, p.x, p.y, p.z, t.rotation[0], t.rotation[1], t.rotation[2], t.scale[0], t.scale[1], t.scale[2]
                );
            }
        }
    }

    let all: Vec<&Piece> = pieces.iter().collect();
    write_gltf(&root.join(format!("{area}.gltf")), "", &all, &placed)?;
    std::fs::write(root.join("placements.tsv"), table)?;
    std::fs::write(root.join("README.txt"), area_readme(&area, &tiles, &tile_lines, &props, placed.len() - tile_lines.len()))?;
    write_blender_script(root)?;
    println!("{area}.gltf: {} tiles, {} props, {} placements", tile_lines.len(), props.len(), placed.len() - tile_lines.len());
    Ok(())
}

/// The Blender script that builds the game's shading from the materials'
/// `extras` (`blender_materials.py`), as `<root>/na_materials.py`, told
/// where the export is.
fn write_blender_script(root: &Path) -> Result<()> {
    let at = std::path::absolute(root)?;
    let script = include_str!("blender_materials.py").replace("@ROOT@", &at.to_string_lossy());
    std::fs::write(root.join("na_materials.py"), script)?;
    Ok(())
}

fn print_levels(asset: &ModelAsset, folder: &Path, levels: &[String]) {
    println!("{}: {} levels of detail -> {}", asset.path, levels.len(), folder.display());
    for level in levels {
        println!("  {level}");
    }
    if !asset.missing.is_empty() {
        println!("  (textures looked up elsewhere in the game: {})", asset.missing.iter().map(|id| format!("{id:08x}")).collect::<Vec<_>>().join(" "));
    }
}

/// Writes every level of detail of `asset` as `<root>/<at><stem>_lod<n>.gltf`.
/// Returns a line on each, and the finest level's piece if `keep`.
fn export_levels(asset: &ModelAsset, textures: &Textures, root: &Path, at: &str, keep: bool) -> Result<(Vec<String>, Option<Piece>)> {
    let stem = asset.path.rsplit('/').next().unwrap_or(&asset.path).to_owned();
    let up = "../".repeat(at.matches('/').count());
    let mut levels = Vec::new();
    let mut finest = None;
    let mut lods: Vec<&Lod> = asset.wmb.lods.iter().filter(|lod| lod.level >= 0).collect();
    lods.sort_by_key(|lod| lod.level);
    for lod in lods {
        let file = format!("{stem}_lod{}", lod.level);
        let piece = export_lod(&asset.wmb, lod, &textures, root, &format!("{at}{file}"))?;
        write_gltf(&root.join(format!("{at}{file}.gltf")), &up, &[&piece], &[(0, file.clone(), Mat4::IDENTITY)])?;
        levels.push(format!("{file}.gltf: level {} (\"{}\"), {} triangles, {} vertices", lod.level, lod.name, piece.triangles, piece.vertices));
        if keep && finest.is_none() {
            finest = Some(piece);
        }
    }
    Ok((levels, finest))
}

/// Where a world tile sits, relative to the `origin` tile: the hex grid
/// measured in `na_formats/tests/game_data.rs` (`world_tile_grid_seams`),
/// as `na_viewer`'s `Grid::default` has it.
fn grid_offset(tile: &TileId, origin: (i32, i32)) -> Vec3 {
    let row = 100.0 * 3f32.sqrt();
    let shift = |column: i32| if column.rem_euclid(2) == 1 { -row / 2.0 } else { 0.0 };
    Vec3::new((tile.x - origin.0) as f32 * 150.0, 0.0, (tile.z - origin.1) as f32 * row + shift(tile.x) - shift(origin.0))
}

/// A layout placement in its tile's space.
fn layout_matrix(t: &Transform) -> Mat4 {
    let [rx, ry, rz] = t.rotation;
    // X first, then Y, then Z.
    Mat4::from_scale_rotation_translation(Vec3::from(t.scale), Quat::from_euler(EulerRot::ZYX, rz, ry, rx), Vec3::from(t.position))
}

/// A slot's short name: `g_AlbedoMap` -> `albedo`, `g_NormalMap2` -> `normal2`.
fn slot_name(slot: &str) -> String {
    let name = slot.trim_start_matches("g_");
    let layer = name.trim_start_matches(|c: char| !c.is_ascii_digit());
    let name = name.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end_matches("Map");
    format!("{}{layer}", name.to_ascii_lowercase())
}

/// Writes every texture the model's materials name that isn't written yet,
/// and what glTF needs of the colour, normal and mask maps.
fn export_textures(asset: &ModelAsset, library: &TextureLibrary, out: &mut Textures) -> Result<()> {
    let folder = out.root.join("textures");
    for material in &asset.wmb.materials {
        for (slot, id) in &material.textures {
            // `g_AlbedoMap1` (a layer of a layered ground) -> `albedo1`.
            let slot = slot_name(slot);
            // Reflection cubes are the place's light, not the model's.
            if matches!(slot.as_str(), "env" | "irradiance") || !out.written.insert((*id, slot.clone())) {
                continue;
            }
            let Some(texture) = asset.textures.get(id).cloned().or_else(|| library.load(*id)) else {
                println!("  {id:08x} ({slot}): not found in the game");
                continue;
            };
            let Some(rgba) = texture.decode_rgba8(0, 0) else {
                println!("  {id:08x} ({slot}): {:?} can't be decoded", texture.format);
                continue;
            };
            let save = |file: &str, pixels: &[u8]| -> Result<String> {
                image::save_buffer(folder.join(file), pixels, texture.width, texture.height, image::ColorType::Rgba8).map_err(|e| Error::Format(format!("{file}: {e}")))?;
                Ok(format!("textures/{file}"))
            };
            let raw = save(&format!("{id:08x}_{slot}.png"), &rgba)?;
            out.files.insert((*id, slot.clone()), raw.clone());
            let kind = slot.trim_end_matches(|c: char| c.is_ascii_digit()).to_owned();
            let entry = out.made.entry(*id).or_default();
            match kind.as_str() {
                "albedo" if entry.albedo.is_none() => entry.albedo = Some(raw),
                "normal" | "detailnormal" if entry.normal_gl.is_none() => entry.normal_gl = Some(save(&format!("{id:08x}_normal_gl.png"), &normal_for_gltf(&rgba))?),
                "mask" if entry.orm.is_none() => entry.orm = Some(save(&format!("{id:08x}_orm.png"), &orm_for_gltf(&rgba))?),
                _ => {}
            }
        }
    }
    Ok(())
}

/// The game's normal map as glTF reads one: green turned over, and blue
/// made from red and green where the game keeps two channels only.
fn normal_for_gltf(rgba: &[u8]) -> Vec<u8> {
    let two_channels = rgba.chunks_exact(4).all(|p| p[2] == 0) || rgba.chunks_exact(4).all(|p| p[2] == 255);
    let mut out = rgba.to_vec();
    for p in out.chunks_exact_mut(4) {
        let (x, y) = (p[0] as f32 / 127.5 - 1.0, p[1] as f32 / 127.5 - 1.0);
        p[1] = 255 - p[1];
        if two_channels {
            let z = (1.0 - x * x - y * y).max(0.0).sqrt();
            p[2] = ((z * 0.5 + 0.5) * 255.0).round() as u8;
        }
        p[3] = 255;
    }
    out
}

/// The game's mask (red metal, green glossiness, blue occlusion) as glTF's
/// occlusion-roughness-metal texture (red, green, blue).
fn orm_for_gltf(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for p in rgba.chunks_exact(4) {
        out.extend_from_slice(&[p[2], 255 - p[1], p[0], 255]);
    }
    out
}

fn variable(material: &Material, name: &str) -> Option<f32> {
    material.variables.iter().find(|(n, _)| n == name).map(|&(_, v)| v)
}

/// How the first UV set repeats its textures: `g_Tile`, or for a layered
/// ground (PBS10/11) and water their first layer's `g_MaterialTile1`, as
/// the game's shaders (and our renderer) take them.
fn uv_tile(material: &Material) -> [f32; 2] {
    let layered = material.texture("g_AlbedoMap2").is_some() || material.shader.to_ascii_uppercase().starts_with("WTR");
    let axis = |a: &str| {
        variable(material, &format!("g_Tile_{a}"))
            .or_else(|| if layered { variable(material, &format!("g_MaterialTile1_{a}")) } else { None })
            .unwrap_or(1.0)
    };
    [axis("X"), axis("Y")]
}

/// The game's material for glTF's `extras`: its shader, each slot's PNG
/// (and the glTF-ready normal map made from it), and its numbers. Texture
/// paths are from the export's root; `write_gltf` makes them the file's own.
fn material_extras(material: &Material, textures: &Textures) -> String {
    let (mut slots, mut normals) = (Vec::new(), Vec::new());
    for (slot, id) in &material.textures {
        let Some(file) = textures.files.get(&(*id, slot_name(slot))) else { continue };
        slots.push(format!("\"{}\":\"{}\"", escape(slot), escape(file)));
        let gl = textures.made.get(id).and_then(|m| m.normal_gl.as_ref()).filter(|_| slot_name(slot).contains("normal"));
        if let Some(gl) = gl {
            normals.push(format!("\"{}\":\"{}\"", escape(slot), escape(gl)));
        }
    }
    let values: Vec<String> = material.variables.iter().filter(|(_, v)| v.is_finite()).map(|(name, v)| format!("\"{}\":{v}", escape(name))).collect();
    format!(
        "{{\"na_shader\":\"{}\",\"na_textures\":{{{}}},\"na_normal_gl\":{{{}}},\"na_values\":{{{}}}}}",
        escape(&material.shader),
        slots.join(","),
        normals.join(","),
        values.join(",")
    )
}

/// Whether the game cuts the material out by its colour's alpha.
fn cut_out(material: &Material) -> bool {
    variable(material, "g_1BitMask").unwrap_or(0.0) > 0.0 || material.shader.to_ascii_uppercase().starts_with("PLT")
}

/// One level of one model, its `.bin` written: what a glTF file needs to
/// show it. Indices are its own; `write_gltf` moves them along when it puts
/// several pieces in one file.
struct Piece {
    /// The `.bin`, from the export's root.
    bin: String,
    bin_length: usize,
    /// Offset, length, target.
    views: Vec<(usize, usize, u32)>,
    accessors: Vec<Accessor>,
    materials: Vec<GltfMaterial>,
    /// A name and its primitives, one per game mesh.
    meshes: Vec<(String, Vec<Primitive>)>,
    triangles: usize,
    vertices: usize,
}

struct Accessor {
    view: usize,
    component: u32,
    count: usize,
    kind: &'static str,
    extra: String,
}

struct GltfMaterial {
    name: String,
    /// `baseColorFactor`, if the game tints or replaces the colour.
    colour_factor: Option<[f32; 3]>,
    /// The game's own material as `extras` (a JSON object), for the
    /// Blender script to build the game's shading from.
    extras: String,
    /// Images, from the export's root.
    colour: Option<String>,
    orm: Option<String>,
    normal: Option<String>,
    metallic: f32,
    roughness: f32,
    /// The mask's gloss or metal is replaced by the numbers above.
    overwrite: bool,
    cut: bool,
}

struct Primitive {
    /// POSITION, NORMAL, TANGENT, TEXCOORD_0, TEXCOORD_1, _COLOR.
    attributes: [usize; 6],
    indices: usize,
    material: usize,
}

/// The binary part of a piece being made, and its views and accessors.
#[derive(Default)]
struct Bin {
    bytes: Vec<u8>,
    views: Vec<(usize, usize, u32)>,
    accessors: Vec<Accessor>,
}

impl Bin {
    /// Adds `data` as a view and an accessor of `count` elements; returns
    /// the accessor's number.
    fn add(&mut self, data: &[u8], count: usize, component: u32, kind: &'static str, extra: String, target: u32) -> usize {
        while self.bytes.len() % 4 != 0 {
            self.bytes.push(0);
        }
        self.views.push((self.bytes.len(), data.len(), target));
        self.bytes.extend_from_slice(data);
        self.accessors.push(Accessor { view: self.views.len() - 1, component, count, kind, extra });
        self.accessors.len() - 1
    }

    fn floats(&mut self, values: &[f32], width: usize, kind: &'static str, bounds: bool) -> usize {
        let extra = if bounds {
            let (mut low, mut high) = (vec![f32::MAX; width], vec![f32::MIN; width]);
            for chunk in values.chunks_exact(width) {
                for i in 0..width {
                    low[i] = low[i].min(chunk[i]);
                    high[i] = high[i].max(chunk[i]);
                }
            }
            let list = |v: &[f32]| v.iter().map(|x| format!("{x}")).collect::<Vec<_>>().join(",");
            format!(",\"min\":[{}],\"max\":[{}]", list(&low), list(&high))
        } else {
            String::new()
        };
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.add(&bytes, values.len() / width, 5126, kind, extra, 34962)
    }
}

/// Writes one level of detail's geometry as `<root>/<file>.bin` and returns
/// the piece that shows it.
fn export_lod(wmb: &Wmb, lod: &Lod, textures: &Textures, root: &Path, file: &str) -> Result<Piece> {
    let made = &textures.made;
    let mut bin = Bin::default();
    // Materials as glTF has them, by the game's material number.
    let mut materials: BTreeMap<u32, usize> = BTreeMap::new();
    let mut gltf_materials: Vec<GltfMaterial> = Vec::new();
    // Primitives by the game's mesh, in the order the meshes come.
    let mut meshes: Vec<(u32, String, Vec<Primitive>)> = Vec::new();
    let (mut triangles, mut vertex_total) = (0usize, 0usize);

    for (batch, draw) in wmb.lod_draws(lod) {
        let Some(material) = wmb.materials.get(draw.material as usize) else { continue };
        if material.shader.to_ascii_uppercase().starts_with("NULL") {
            continue;
        }
        let Some(group) = wmb.vertex_groups.get(batch.vertex_group as usize) else { continue };
        let Some(indices) = group.indices.get(batch.index_start as usize..(batch.index_start + batch.index_count) as usize) else { continue };
        // The vertices this draw uses, numbered afresh.
        let mut renumber: HashMap<u32, u32> = HashMap::new();
        let mut used: Vec<u32> = Vec::new();
        let mut local: Vec<u32> = Vec::with_capacity(indices.len());
        for &v in indices {
            let at = *renumber.entry(v).or_insert_with(|| {
                used.push(v);
                used.len() as u32 - 1
            });
            local.push(at);
        }
        if used.iter().any(|&v| v as usize >= group.vertices.len()) {
            continue;
        }
        // Turned to glTF's winding.
        for triangle in local.chunks_exact_mut(3) {
            triangle.swap(1, 2);
        }
        let tile = uv_tile(material);
        let (mut positions, mut normals, mut tangents, mut uv0, mut uv1, mut colours) = (vec![], vec![], vec![], vec![], vec![], vec![]);
        for &v in &used {
            let vertex = &group.vertices[v as usize];
            // A leaf stored as a point: spread facing +Z.
            let p = vertex.position;
            let c = vertex.card;
            positions.extend_from_slice(&[p[0] + c[0], p[1] + c[1], p[2] + c[2]]);
            let n = vertex.normal;
            let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            normals.extend_from_slice(&if length > 1e-6 { [n[0] / length, n[1] / length, n[2] / length] } else { [0.0, 1.0, 0.0] });
            let t = vertex.tangent;
            let length = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt();
            let t = if length > 1e-6 { [t[0] / length, t[1] / length, t[2] / length] } else { [1.0, 0.0, 0.0] };
            tangents.extend_from_slice(&[t[0], t[1], t[2], if vertex.tangent[3] < 0.0 { -1.0 } else { 1.0 }]);
            uv0.extend_from_slice(&[vertex.uv[0][0] * tile[0], vertex.uv[0][1] * tile[1]]);
            uv1.extend_from_slice(&vertex.uv[1]);
            colours.extend_from_slice(&vertex.color);
        }
        let position = bin.floats(&positions, 3, "VEC3", true);
        let normal = bin.floats(&normals, 3, "VEC3", false);
        let tangent = bin.floats(&tangents, 4, "VEC4", false);
        let first_uv = bin.floats(&uv0, 2, "VEC2", false);
        let second_uv = bin.floats(&uv1, 2, "VEC2", false);
        let colour = bin.add(&colours, used.len(), 5121, "VEC4", ",\"normalized\":true".into(), 34962);
        let index_bytes: Vec<u8> = local.iter().flat_map(|i| i.to_le_bytes()).collect();
        let index = bin.add(&index_bytes, local.len(), 5125, "SCALAR", String::new(), 34963);

        let gltf_material = *materials.entry(draw.material).or_insert_with(|| {
            // A layered ground (PBS10) shows as its first layer.
            let maps = |slot: &str| material.texture(slot).or_else(|| material.texture(&format!("{slot}1"))).and_then(|id| made.get(&id)).cloned().unwrap_or_default();
            let colour = maps("g_AlbedoMap").albedo;
            let tint = ["X", "Y", "Z"].map(|axis| variable(material, &format!("g_AlbedoColor_{axis}")).unwrap_or(1.0));
            // As the game's shaders take it: no colour map, or an
            // overwrite of 1, is the colour alone; 2 multiplies.
            let overwrite = variable(material, "g_bAlbedoOverWrite").unwrap_or(0.0);
            let (colour, colour_factor) = match colour {
                None => (None, Some(tint)),
                Some(_) if overwrite > 1.5 => (colour, Some(tint)),
                Some(_) if overwrite > 0.5 => (None, Some(tint)),
                Some(_) => (colour, None),
            };
            let flag = |name: &str| variable(material, name).unwrap_or(0.0) != 0.0;
            gltf_materials.push(GltfMaterial {
                name: material.name.clone(),
                colour_factor,
                extras: material_extras(material, textures),
                colour,
                orm: maps("g_MaskMap").orm,
                normal: maps("g_NormalMap").normal_gl,
                metallic: variable(material, "g_Metallic").or(variable(material, "g_Metallic1")).unwrap_or(0.0),
                roughness: 1.0 - variable(material, "g_Glossiness").or(variable(material, "g_Glossiness1")).unwrap_or(0.3),
                overwrite: flag("g_bGlossinessOverWrite") || flag("g_bMetalicOverWrite"),
                cut: cut_out(material),
            });
            gltf_materials.len() - 1
        });
        let primitive = Primitive { attributes: [position, normal, tangent, first_uv, second_uv, colour], indices: index, material: gltf_material };
        match meshes.iter_mut().find(|(mesh, ..)| *mesh == draw.mesh) {
            Some((.., primitives)) => primitives.push(primitive),
            None => {
                let name = wmb.meshes.get(draw.mesh as usize).map_or_else(|| format!("mesh{}", draw.mesh), |mesh| mesh.name.clone());
                meshes.push((draw.mesh, name, vec![primitive]));
            }
        }
        triangles += local.len() / 3;
        vertex_total += used.len();
    }

    std::fs::write(root.join(format!("{file}.bin")), &bin.bytes)?;
    Ok(Piece {
        bin: format!("{file}.bin"),
        bin_length: bin.bytes.len(),
        views: bin.views,
        accessors: bin.accessors,
        materials: gltf_materials,
        meshes: meshes.into_iter().map(|(_, name, primitives)| (name, primitives)).collect(),
        triangles,
        vertices: vertex_total,
    })
}

/// Writes a glTF file showing `pieces` where `placed` puts them (a piece's
/// number, a name, a matrix). `up` leads from the file's folder to the
/// export's root.
fn write_gltf(path: &Path, up: &str, pieces: &[&Piece], placed: &[(usize, String, Mat4)]) -> Result<()> {
    let (mut buffers, mut views, mut accessors, mut materials, mut textures, mut images, mut meshes) = (vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
    let mut image_of: HashMap<String, usize> = HashMap::new();
    // Each piece's first mesh in the file.
    let mut first_mesh = Vec::new();
    for (b, piece) in pieces.iter().enumerate() {
        buffers.push(format!("{{\"uri\":\"{up}{}\",\"byteLength\":{}}}", piece.bin, piece.bin_length));
        let (view_base, accessor_base, material_base) = (views.len(), accessors.len(), materials.len());
        for &(offset, length, target) in &piece.views {
            views.push(format!("{{\"buffer\":{b},\"byteOffset\":{offset},\"byteLength\":{length},\"target\":{target}}}"));
        }
        for a in &piece.accessors {
            accessors.push(format!("{{\"bufferView\":{},\"componentType\":{},\"count\":{},\"type\":\"{}\"{}}}", view_base + a.view, a.component, a.count, a.kind, a.extra));
        }
        for m in &piece.materials {
            let mut texture = |uri: &str| -> usize {
                let image = *image_of.entry(uri.to_owned()).or_insert_with(|| {
                    images.push(format!("{{\"uri\":\"{up}{uri}\"}}"));
                    images.len() - 1
                });
                textures.push(format!("{{\"sampler\":0,\"source\":{image}}}"));
                textures.len() - 1
            };
            let mut pbr = String::new();
            let mut extra = String::new();
            if let Some(uri) = m.orm.as_ref().filter(|_| !m.overwrite) {
                let at = texture(uri);
                let _ = write!(pbr, "\"metallicFactor\":1,\"roughnessFactor\":1,\"metallicRoughnessTexture\":{{\"index\":{at}}}");
                let _ = write!(extra, ",\"occlusionTexture\":{{\"index\":{at}}}");
            } else {
                let _ = write!(pbr, "\"metallicFactor\":{},\"roughnessFactor\":{}", m.metallic, m.roughness);
            }
            if let Some(uri) = &m.colour {
                let _ = write!(pbr, ",\"baseColorTexture\":{{\"index\":{}}}", texture(uri));
            }
            if let Some([r, g, b]) = m.colour_factor {
                let _ = write!(pbr, ",\"baseColorFactor\":[{r},{g},{b},1]");
            }
            if let Some(uri) = &m.normal {
                let _ = write!(extra, ",\"normalTexture\":{{\"index\":{}}}", texture(uri));
            }
            if m.cut {
                let _ = write!(extra, ",\"alphaMode\":\"MASK\",\"alphaCutoff\":{GAME_ALPHA_CUT},\"doubleSided\":true");
            }
            let extras = m.extras.replace("\"textures/", &format!("\"{up}textures/"));
            materials.push(format!("{{\"name\":\"{}\",\"pbrMetallicRoughness\":{{{pbr}}}{extra},\"extras\":{extras}}}", escape(&m.name)));
        }
        first_mesh.push(meshes.len());
        for (name, primitives) in &piece.meshes {
            let primitives: Vec<String> = primitives
                .iter()
                .map(|p| {
                    let [position, normal, tangent, uv0, uv1, colour] = p.attributes.map(|a| accessor_base + a);
                    format!(
                        "{{\"attributes\":{{\"POSITION\":{position},\"NORMAL\":{normal},\"TANGENT\":{tangent},\"TEXCOORD_0\":{uv0},\"TEXCOORD_1\":{uv1},\"_COLOR\":{colour}}},\"indices\":{},\"material\":{}}}",
                        accessor_base + p.indices,
                        material_base + p.material
                    )
                })
                .collect();
            meshes.push(format!("{{\"name\":\"{}\",\"primitives\":[{}]}}", escape(name), primitives.join(",")));
        }
    }
    // A node per placement, holding a node per mesh (a node has one parent,
    // so placements share meshes, not nodes).
    let mut nodes: Vec<String> = Vec::new();
    let mut roots: Vec<usize> = Vec::new();
    for (piece, name, matrix) in placed {
        let children: Vec<usize> = (0..pieces[*piece].meshes.len())
            .map(|m| {
                nodes.push(format!("{{\"name\":\"{}\",\"mesh\":{}}}", escape(&pieces[*piece].meshes[m].0), first_mesh[*piece] + m));
                nodes.len() - 1
            })
            .collect();
        let transform = if *matrix == Mat4::IDENTITY {
            String::new()
        } else {
            format!(",\"matrix\":[{}]", matrix.to_cols_array().iter().map(|v| format!("{v}")).collect::<Vec<_>>().join(","))
        };
        nodes.push(format!(
            "{{\"name\":\"{}\",\"children\":[{}]{transform}}}",
            escape(name),
            children.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(",")
        ));
        roots.push(nodes.len() - 1);
    }
    let scene = path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let list = |items: &[String]| items.join(",");
    let json = format!(
        "{{\"asset\":{{\"version\":\"2.0\",\"generator\":\"na model-export (NieR:Automata remaster)\"}},\"scene\":0,\"scenes\":[{{\"name\":\"{}\",\"nodes\":[{}]}}],\"nodes\":[{}],\"meshes\":[{}],\"materials\":[{}],\"textures\":[{}],\"images\":[{}],\"samplers\":[{{\"magFilter\":9729,\"minFilter\":9987,\"wrapS\":10497,\"wrapT\":10497}}],\"buffers\":[{}],\"bufferViews\":[{}],\"accessors\":[{}]}}",
        escape(&scene),
        roots.iter().map(|r| r.to_string()).collect::<Vec<_>>().join(","),
        list(&nodes),
        list(&meshes),
        list(&materials),
        list(&textures),
        list(&images),
        list(&buffers),
        list(&views),
        list(&accessors),
    );
    std::fs::write(path, json)?;
    Ok(())
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

/// What a 3D program can't be told in the glTF: where it came from, and each
/// material's game shader, textures and numbers. `textures` leads to the
/// texture folder.
fn readme(asset: &ModelAsset, levels: &[String], command: &str, textures: &str) -> String {
    let mut text = format!(
        "{} from NieR:Automata, exported by `na {command}`.\n\n\
         Units are metres, Y is up. One file per level of detail (0 is the finest):\n",
        asset.path
    );
    for level in levels {
        let _ = writeln!(text, "  {level}");
    }
    let _ = write!(
        text,
        "\nNotes:\n\
         - Each of the game's meshes is one object, with a part per material.\n\
         - Leaves of Plt01 materials are cards the game turns to face the camera; here each faces +Z.\n\
         - Cut-out materials (alphaMode MASK) are cut at alpha 0.8, as the game cuts them.\n\
         - `_COLOR` holds the game's vertex colours: on plants red is how far a vertex sways in the wind,\n  green offsets its timing.\n\
         - Repeating textures have their repeat (g_Tile) baked into the first UV set.\n\
         - Layered ground (PBS10) blends up to three textures by the vertex colours; the glTF shows layer 1.\n\
         - {textures}: <id>_<slot>.png as the game has them; <id>_normal_gl.png and <id>_orm.png made for glTF.\n\n\
         Materials:\n",
    );
    for (i, material) in asset.wmb.materials.iter().enumerate() {
        let _ = writeln!(text, "  {i} \"{}\": shader {}", material.name, material.shader);
        for (slot, id) in &material.textures {
            let _ = writeln!(text, "      {slot} = {id:08x}");
        }
        let numbers: Vec<String> = material
            .variables
            .iter()
            .filter(|(name, _)| name.starts_with("g_") && !name.starts_with("g_Ligh") && !name.starts_with("g_LightColor"))
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        let _ = writeln!(text, "      {}", numbers.join(" "));
    }
    text
}

fn area_readme(area: &str, tiles: &[TileId], tile_lines: &[String], props: &BTreeMap<String, Option<usize>>, placements: usize) -> String {
    let mut text = format!(
        "{area}: NieR:Automata world tiles and their props, exported by `na area-export`.\n\n\
         {area}.gltf     everything, props standing where the game puts them ({placements} placements).\n\
         \x20               Open this to see the whole place. It uses the same .bin files as the rest.\n\
         tiles/          one file per world tile, finest level only. Tiles opened together line up\n\
         \x20               ({} is at 0,0,0). Each building, road, ground piece is its own object.\n\
         props/          each prop once, every level of detail (lod0 is the finest).\n\
         textures/       every texture, once. Paint over these; normal_gl and orm are made for glTF.\n\
         na_materials.py Blender script: after importing, run it (Scripting tab, Run Script) to give\n\
         \x20               every material the game's shading: layered ground, overrides, cut-outs, decals.\n\
         placements.tsv  every prop placement: tile, asset, model, position (area space), rotation\n\
         \x20               (radians, X then Y then Z), scale.\n\n\
         Units are metres, Y up. Each tile's .txt and each prop's README.txt list its materials,\n\
         the game shader and textures of each.\n\n\
         Mesh names: `nolowmap_` parts are left out of the game's far versions; `_FAR`, `enkei` and\n\
         `ENKEI` are far-view stand-ins; `ShadowModel` only casts shadows; `bigtree` are the great trees.\n\n\
         Tiles:\n",
        tiles[0].path()
    );
    for line in tile_lines {
        let _ = writeln!(text, "  {line}");
    }
    let _ = writeln!(text, "\nProps ({}):", props.len());
    for (model, piece) in props {
        let _ = writeln!(text, "  {model}{}", if piece.is_none() { " (couldn't be read)" } else { "" });
    }
    text
}
