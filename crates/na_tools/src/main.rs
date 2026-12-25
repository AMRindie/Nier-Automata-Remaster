//! `na` — inspect and extract NieR:Automata data. Read-only on the game install.

mod export;
mod mods;
mod pack;
mod probe;
mod sets;
mod upscaled;
mod usage;

use na_archive::cpk::{Cpk, Entry};
use na_archive::{dat, Error, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
usage:
  na list <file.cpk>                        list every file in a CPK
  na inventory <data dir> [--deep]          count file types across every CPK;
                                            --deep also indexes DAT/DTT bundles
  na find <data dir> <ext>                  list bundles containing files with extension <ext>
  na extract <file.cpk> <out dir> [filter]  extract files whose path contains <filter>
  na dat <file> [out dir]                   list a DAT/DTT bundle on disk, or unpack it
  na model <data dir> <name>                summarize a model (e.g. pl0000) and its textures
  na check-models <data dir>                parse every .wmb in the game and report failures
  na check-models <data dir> --who <shader prefix>...   also name the models whose materials use those shaders
  na sun-probe <data dir> <trace dir> <x,y,z> <dx,dy,dz> [pass]   what a frame trace's draws put between a point
                                            and the sun (or any way): model, mesh, material, distance
  na pixel-probe <data dir> <trace dir> <x,y> <dx,dy,dz>   what stands at a pixel of a trace's
                                            picture, between it and the sun and near it: every
                                            batch of every still model at every level, and
                                            whether the game drew each
  na batches <data dir> <name>              list a model's batches: vertex group, index range, LOD,
                                            mesh and material
  na lods <data dir>                        survey every model's levels of detail: how they are
                                            named, and whether each level draws the same meshes
  na sway <data dir> <name>                 what each batch of a model would do in the wind: its
                                            shader, and the vertex colours a plant's sway reads
  na cards <data dir> <name>                whether each batch's triangles have any area as they are
                                            stored (a leaf card may be a point its shader spreads out),
                                            and the ranges of what its vertices carry
  na lay <data dir> <bundle>                print the layout inside a bundle (e.g. wd1/g11119)
  na texture <data dir> <id>                describe a texture by hex ID, from anywhere in the game
  na texture-hashes <data dir> <out file>   hash every texture's top mip, so textures can be
                                            recognised inside the running game
  na texture-list <data dir> <out.tsv>      list every texture in the game: hash, ID, size, format,
                                            mips, layers, and the index's flags and format
  na shader-hashes <data dir> <out file>    hash every compiled shader, so the bridge's frame trace
                                            can name the shaders the game uses
  na geometry-hashes <data dir> <out file>  hash every model's vertex and index buffers, so the
                                            bridge can tell which model the game is drawing
  na texture-export <data dir> <id> <out.png>
                                            save a texture's top mip as a PNG, and print the file
                                            name its replacement must have
  na texture-pack <in.png> <out.dds> [bc7|bc3|bc1|rgba8] [--data]
                                            make a replacement texture, mips included (default bc7);
                                            --data for normal and mask maps, which aren't colours
  na texture-export-set <data dir> <hash list> <out dir>
                                            export every texture whose hash is in the list (one per
                                            line) as <out dir>/colour/<hash>.png or data/<hash>.png
  na texture-pack-dir <in dir> <out dir> [bc7|bc3|bc1|rgba8] [--data]
                                            pack every <hash>.png in a folder into <out dir>/<hash>.dds,
                                            skipping ones already up to date
  na model-export <data dir> <out dir> <name>...
                                            export models (e.g. bg/bg2043) as glTF 2.0, one file per level
                                            of detail, with their textures as PNG and a README
  na area-export <data dir> <out dir> <tile>...
                                            export world tiles (e.g. wd1/g11119, the first at 0,0,0) and
                                            every prop they place as glTF 2.0: tiles/, props/, one
                                            textures/, placements.tsv, and <out dir name>.gltf with it all
  na tree-textures <data dir> <exports dir> <out dir>
                                            pack every exported texture that has been worked on (it
                                            differs from the game's) as a replacement in <out dir>/textures:
                                            the trees' upscaled textures (out dir: pack/trees)
  na texture-top <data dir> <out dir> [count]
                                            rank the open world's colour textures by the area they
                                            cover (tiles, and props by their placements) and export the
                                            most-used (default 40), each with its normal map and mask,
                                            for working on (out dir: exports/textures)
  na texture-repack <data dir> <exports dir> <pack dir>
                                            pack what a texture-top export's folders hold that differs
                                            from the game's (painted-over files, or texture sets as
                                            libraries name them: diff, nor_gl, arm, ao, rough...) into
                                            <pack dir>/textures, in the game's form; and take back what
                                            an earlier run packed from what is the game's again
  na mod-check <data dir> <mod folder>      which game texture each .dds in a mod replaces (by our
                                            16-digit names or Special K's 8-digit ones), and which none";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["list", cpk] => list(cpk),
        ["inventory", dir] => inventory(dir, false),
        ["inventory", dir, "--deep"] => inventory(dir, true),
        ["find", dir, ext] => find(dir, ext),
        ["extract", cpk, out] => extract(cpk, out, ""),
        ["extract", cpk, out, filter] => extract(cpk, out, filter),
        ["dat", file] => list_dat(file, None),
        ["dat", file, out] => list_dat(file, Some(out)),
        ["model", dir, name] => model(dir, name),
        ["check-models", dir] => check_models(dir, &[]),
        ["check-models", dir, "--who", shaders @ ..] => check_models(dir, shaders),
        ["sun-probe", dir, trace, at, way] => probe::sun_probe(dir, trace, at, way, None),
        ["sun-probe", dir, trace, at, way, pass] => probe::sun_probe(dir, trace, at, way, Some(pass)),
        ["pixel-probe", dir, trace, pixel, way] => probe::pixel_probe(dir, trace, pixel, way),
        ["batches", dir, name] => batches(dir, name),
        ["lods", dir] => lods(dir),
        ["sway", dir, name] => sway(dir, name),
        ["cards", dir, name] => cards(dir, name),
        ["materials", dir, name] => materials(dir, name),
        ["lay", dir, bundle] => print_lay(dir, bundle),
        ["texture", dir, id] => texture(dir, id),
        ["texture-hashes", dir, out] => texture_hashes(dir, out),
        ["texture-list", dir, out] => texture_list(dir, out),
        ["shader-hashes", dir, out] => shader_hashes(dir, out),
        ["geometry-hashes", dir, out] => geometry_hashes(dir, out),
        ["texture-export", dir, id, out] => texture_export(dir, id, out),
        ["texture-pack", input, out, options @ ..] => texture_pack(input, out, options),
        ["texture-export-set", dir, list, out] => texture_export_set(dir, list, out),
        ["texture-pack-dir", input, out, options @ ..] => texture_pack_dir(input, out, options),
        ["model-export", dir, out, names @ ..] if !names.is_empty() => export::export_models(dir, names, out),
        ["area-export", dir, out, tiles @ ..] if !tiles.is_empty() => export::export_area(dir, out, tiles),
        ["tree-textures", dir, exports, out] => upscaled::tree_textures(dir, exports, out),
        ["texture-top", dir, out] => usage::top_textures(dir, out, 40),
        ["texture-top", dir, out, count] => match count.parse() {
            Ok(count) => usage::top_textures(dir, out, count),
            Err(_) => Err(Error::Format(format!("{count}: not a number"))),
        },
        ["texture-repack", dir, exports, pack] => sets::repack(dir, exports, pack),
        ["mod-check", dir, folder] => mods::mod_check(dir, folder),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn list(path: &str) -> Result<()> {
    let cpk = Cpk::open(path)?;
    for e in &cpk.entries {
        let packed = if e.is_compressed() { "z" } else { " " };
        println!("{:>6} {packed} {:>12}  {}", e.id, e.size, e.path());
    }
    eprintln!("{} files", cpk.entries.len());
    Ok(())
}

#[derive(Default)]
struct Tally {
    files: u64,
    bytes: u64,
    compressed: u64,
}

impl Tally {
    fn add(&mut self, bytes: u64, compressed: bool) {
        self.files += 1;
        self.bytes += bytes;
        self.compressed += compressed as u64;
    }
}

fn cpk_paths(dir: &str) -> Result<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("cpk")))
        .collect();
    paths.sort();
    Ok(paths)
}

fn find(dir: &str, ext: &str) -> Result<()> {
    for path in cpk_paths(dir)? {
        let cpk = Cpk::open(&path)?;
        let name = path.file_name().unwrap().to_string_lossy();
        for e in &cpk.entries {
            let Some(index) = dat_index(&cpk, e)? else { continue };
            let hits: Vec<_> = index.entries.iter().filter(|d| d.extension.eq_ignore_ascii_case(ext)).collect();
            if !hits.is_empty() {
                let bytes: usize = hits.iter().map(|d| d.size).sum();
                println!("{name:<12} {:<28} {:>5} x .{ext}  {}", e.path(), hits.len(), human(bytes as u64));
            }
        }
    }
    Ok(())
}

fn inventory(dir: &str, deep: bool) -> Result<()> {
    let paths = cpk_paths(dir)?;
    let mut by_ext: BTreeMap<String, Tally> = BTreeMap::new();
    let mut by_dir: BTreeMap<String, Tally> = BTreeMap::new();
    let mut inner: BTreeMap<String, Tally> = BTreeMap::new();
    let mut failures = 0;
    for path in &paths {
        let name = path.file_name().unwrap().to_string_lossy();
        let cpk = match Cpk::open(path) {
            Ok(cpk) => cpk,
            Err(e) => {
                eprintln!("{name}: {e}");
                continue;
            }
        };
        let compressed = cpk.entries.iter().filter(|e| e.is_compressed()).count();
        println!("{name:<12} {:>6} files  {compressed:>5} compressed", cpk.entries.len());

        for e in &cpk.entries {
            by_ext.entry(e.extension()).or_default().add(e.size, e.is_compressed());
            let top = e.dir.split('/').next().unwrap_or_default().to_owned();
            by_dir.entry(top).or_default().add(e.size, e.is_compressed());
            if !deep {
                continue;
            }
            match dat_index(&cpk, e) {
                Ok(Some(index)) => {
                    for d in &index.entries {
                        inner.entry(d.extension.to_ascii_lowercase()).or_default().add(d.size as u64, false);
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    failures += 1;
                    if failures <= 10 {
                        eprintln!("  {}: {err}", e.path());
                    }
                }
            }
        }
    }

    print_tally("by extension", &by_ext);
    print_tally("by top-level directory", &by_dir);
    if deep {
        print_tally("inside DAT/DTT bundles, by extension", &inner);
        println!("\n{failures} bundles failed to index");
    }
    Ok(())
}

fn print_tally(title: &str, tally: &BTreeMap<String, Tally>) {
    println!("\n== {title} ==");
    let mut rows: Vec<_> = tally.iter().collect();
    rows.sort_by(|a, b| b.1.bytes.cmp(&a.1.bytes));
    for (key, t) in rows {
        let key = if key.is_empty() { "(none)" } else { key };
        let packed = if t.compressed > 0 { format!("  ({} compressed)", t.compressed) } else { String::new() };
        println!("{key:<16} {:>7} files {:>10}{packed}", t.files, human(t.bytes));
    }
}

/// Indexes `entry` if it's a DAT bundle, reading only its tables when it's
/// stored uncompressed.
fn dat_index(cpk: &Cpk, e: &Entry) -> Result<Option<dat::Index>> {
    if e.size < dat::HEADER_LEN as u64 {
        return Ok(None);
    }
    if e.is_compressed() {
        let bytes = cpk.read(e)?;
        return if dat::is_dat(&bytes) { dat::Index::parse(&bytes).map(Some) } else { Ok(None) };
    }
    let head = cpk.read_range(e, 0, dat::HEADER_LEN)?;
    if !dat::is_dat(&head) {
        return Ok(None);
    }
    let header = dat::Header::parse(&head)?;
    let stride = cpk.read_range(e, header.names_at as u64, 4)?;
    let stride = u32::from_le_bytes(stride.try_into().unwrap()) as usize;
    let len = header.index_len(stride).min(e.size as usize);
    dat::Index::parse(&cpk.read_range(e, 0, len)?).map(Some)
}

fn extract(path: &str, out: &str, filter: &str) -> Result<()> {
    let cpk = Cpk::open(path)?;
    let filter = filter.to_ascii_lowercase();
    let (mut files, mut bytes) = (0u64, 0u64);
    for e in cpk.entries.iter().filter(|e| e.path().to_ascii_lowercase().contains(&filter)) {
        let dest = Path::new(out).join(relative_path(&e.path())?);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let data = cpk.read(e)?;
        std::fs::write(&dest, &data)?;
        files += 1;
        bytes += data.len() as u64;
    }
    eprintln!("extracted {files} files ({}) to {out}", human(bytes));
    Ok(())
}

/// An archive path as a relative filesystem path, refusing anything that
/// could escape the output directory.
fn relative_path(archive_path: &str) -> Result<PathBuf> {
    let mut path = PathBuf::new();
    for part in archive_path.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".") {
        if part == ".." || part.contains(':') {
            return Err(Error::Format(format!("unsafe archive path {archive_path:?}")));
        }
        path.push(part);
    }
    Ok(path)
}

fn list_dat(path: &str, out: Option<&str>) -> Result<()> {
    let bytes = std::fs::read(path)?;
    let index = dat::Index::parse(&bytes)?;
    for e in &index.entries {
        println!("{:>12}  {}", e.size, e.name);
        if let Some(out) = out {
            let dest = Path::new(out).join(relative_path(&e.name)?);
            std::fs::create_dir_all(dest.parent().unwrap())?;
            std::fs::write(dest, index.bytes(&bytes, e)?)?;
        }
    }
    eprintln!("{} files", index.entries.len());
    Ok(())
}

fn model(dir: &str, name: &str) -> Result<()> {
    let game = na_archive::GameData::open(dir)?;
    let asset = na_formats::model::ModelAsset::load(&game, name)?;
    let wmb = &asset.wmb;
    println!("{}: flags {:#x}, {} bones, {} meshes", asset.path, wmb.flags, wmb.bones.len(), wmb.meshes.len());
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for v in wmb.vertex_groups.iter().flat_map(|g| &g.vertices) {
        for k in 0..3 {
            lo[k] = lo[k].min(v.position[k]);
            hi[k] = hi[k].max(v.position[k]);
        }
    }
    println!("  header bounds {:?}", wmb.bounds);
    println!("  vertex bounds {lo:.1?} .. {hi:.1?}");
    for (i, g) in wmb.vertex_groups.iter().enumerate() {
        println!(
            "  vertex group {i}: layout {:#x}, {} vertices, {} indices, {} UV sets{}{}",
            g.layout,
            g.vertices.len(),
            g.indices.len(),
            g.uv_sets(),
            if g.has_skin() { ", skinned" } else { "" },
            if g.has_color() { ", colored" } else { "" },
        );
    }
    for lod in &wmb.lods {
        println!("  LOD {:?} level {}: {} draws from batch {}", lod.name, lod.level, lod.draws.len(), lod.batch_start);
        if std::env::var_os("NA_VERBOSE").is_some() {
            for d in &lod.draws {
                let mesh = wmb.meshes.get(d.mesh as usize).map_or("?", |m| m.name.as_str());
                let mat = wmb.materials.get(d.material as usize).map_or("?", |m| m.name.as_str());
                println!("      draw: mesh {mesh:?} material {mat:?} group {} col {:?}", d.vertex_group, d.col_tree_node);
            }
        }
    }
    for (i, m) in wmb.materials.iter().enumerate() {
        let slots: Vec<String> = m.textures.iter().map(|(s, id)| format!("{s}={id:08x}")).collect();
        println!("  material {i} {:?} shader {} [{}]", m.name, m.shader, slots.join(" "));
        if std::env::var_os("NA_VARIABLES").is_some() {
            println!("    {}", m.variables.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join(" "));
        }
        if std::env::var_os("NA_VERBOSE").is_some() {
            let vars: Vec<String> = m.variables.iter().map(|(n, v)| format!("{n}={v}")).collect();
            println!("      technique {} vars: {}", m.technique, vars.join(" "));
            for g in &m.parameter_groups {
                println!("      params[{}]: {:?}", g.index, g.values);
            }
        }
    }
    let mesh_names: Vec<&str> = wmb.meshes.iter().map(|m| m.name.as_str()).collect();
    println!("  meshes: {}", mesh_names.join(", "));
    let resolved = wmb.bones.iter().enumerate().filter(|(i, b)| wmb.bone_index(b.id) == Some(*i)).count();
    println!("  bone id lookup resolves {resolved}/{} bones", wmb.bones.len());
    for (id, t) in &asset.textures {
        println!(
            "  texture {id:08x}: {}x{} {:?}{} {} mips{}",
            t.width,
            t.height,
            t.format,
            if t.srgb { " sRGB" } else { "" },
            t.mip_count,
            if t.cube { " cube" } else { "" }
        );
    }
    if !asset.missing.is_empty() {
        let ids: Vec<String> = asset.missing.iter().map(|id| format!("{id:08x}")).collect();
        println!("  textures not in the model's own pack: {}", ids.join(" "));
    }
    Ok(())
}

/// Every material of a model with all it says: technique, textures and
/// variables.
fn materials(dir: &str, name: &str) -> Result<()> {
    let game = na_archive::GameData::open(dir)?;
    let asset = na_formats::model::ModelAsset::load(&game, name)?;
    for (i, m) in asset.wmb.materials.iter().enumerate() {
        println!("material {i} {:?} shader {} technique {:?}", m.name, m.shader, m.technique);
        let textures: Vec<String> = m.textures.iter().map(|(slot, id)| format!("{slot}={id:08x}")).collect();
        println!("  textures: {}", textures.join(" "));
        let variables: Vec<String> = m.variables.iter().map(|(name, value)| format!("{name}={value}")).collect();
        println!("  variables: {}", variables.join(" "));
        for group in &m.parameter_groups {
            println!("  parameters {}: {:?}", group.index, group.values);
        }
    }
    Ok(())
}

fn batches(dir: &str, name: &str) -> Result<()> {
    let game = na_archive::GameData::open(dir)?;
    let asset = na_formats::model::ModelAsset::load(&game, name)?;
    let wmb = &asset.wmb;
    println!("batch,group,vertex_start,index_start,vertex_count,index_count,skinned,lod,level,mesh,material,shader,mesh_index");
    for lod in &wmb.lods {
        for (i, d) in lod.draws.iter().enumerate() {
            let index = lod.batch_start as usize + i;
            let Some(b) = wmb.batches.get(index) else { continue };
            let material = &wmb.materials[d.material as usize];
            println!(
                "{index},{},{},{},{},{},{},{},{},{},{},{},{}",
                b.vertex_group,
                b.vertex_start,
                b.index_start,
                b.vertex_count,
                b.index_count,
                b.bone_set.is_some() as u8,
                lod.name,
                lod.level,
                wmb.meshes.get(d.mesh as usize).map_or("?", |m| m.name.as_str()),
                material.name,
                material.shader,
                d.mesh
            );
        }
    }
    Ok(())
}

/// Whether each batch's triangles have any area as they are stored, and the
/// ranges of everything its vertices carry: positions, the UV sets, normals.
/// A batch of leaves whose triangles are all points is spread out by its
/// vertex shader, from something in those other numbers.
fn cards(dir: &str, name: &str) -> Result<()> {
    let game = na_archive::GameData::open(dir)?;
    let asset = na_formats::model::ModelAsset::load(&game, name)?;
    let wmb = &asset.wmb;
    for lod in &wmb.lods {
        for (i, d) in lod.draws.iter().enumerate() {
            let index = lod.batch_start as usize + i;
            let Some(b) = wmb.batches.get(index) else { continue };
            let group = &wmb.vertex_groups[b.vertex_group as usize];
            let indices = &group.indices[b.index_start as usize..(b.index_start + b.index_count) as usize];
            let at = |v: u32| glam_like(group.vertices[v as usize].position);
            let (mut flat, mut area) = (0usize, 0f64);
            for t in indices.chunks_exact(3) {
                let (a, b, c) = (at(t[0]), at(t[1]), at(t[2]));
                let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
                let cross = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
                let twice = (cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2]).sqrt();
                flat += (twice < 1e-9) as usize;
                area += twice / 2.0;
            }
            let triangles = indices.len() / 3;
            let mut used: Vec<u32> = indices.to_vec();
            used.sort_unstable();
            used.dedup();
            let range = |of: &dyn Fn(&na_formats::wmb::Vertex) -> f32| {
                let values = used.iter().map(|&v| of(&group.vertices[v as usize]));
                (values.clone().fold(f32::MAX, f32::min), values.fold(f32::MIN, f32::max))
            };
            println!(
                "batch {index} {} {} layout {:#x}: {triangles} triangles, {flat} without area, {:.4} m2 each on average; {} vertices",
                lod.name,
                wmb.materials[d.material as usize].shader,
                group.layout,
                area / triangles.max(1) as f64,
                used.len()
            );
            for axis in 0..3 {
                let (low, high) = range(&|v| v.position[axis]);
                let (nl, nh) = range(&|v| v.normal[axis]);
                println!("  position {}: {low:.3} to {high:.3}; normal {nl:.3} to {nh:.3}", ["x", "y", "z"][axis]);
            }
            for set in 0..5 {
                let (ul, uh) = range(&|v| v.uv[set][0]);
                let (vl, vh) = range(&|v| v.uv[set][1]);
                if (ul, uh, vl, vh) != (0.0, 0.0, 0.0, 0.0) {
                    println!("  uv{set}: u {ul:.3} to {uh:.3}, v {vl:.3} to {vh:.3}");
                }
            }
            for axis in 0..3 {
                let (low, high) = range(&|v| v.card[axis]);
                if (low, high) != (0.0, 0.0) {
                    println!("  card {}: {low:.3} to {high:.3}", ["right", "up", "towards the eye"][axis]);
                }
            }
            let (tl, th) = range(&|v| v.tangent[3]);
            println!("  tangent w {tl:.2} to {th:.2}; colour a {:.2} to {:.2}", range(&|v| v.color[3] as f32 / 255.0).0, range(&|v| v.color[3] as f32 / 255.0).1);
            let channel = |c: usize| range(&move |v| v.color[c] as f32 / 255.0);
            println!("  colour r {:.2?}, g {:.2?}, b {:.2?}", channel(0), channel(1), channel(2));
            // Which side of each triangle its winding calls front (the
            // game's: clockwise as seen), against its vertices' normals and
            // against the way out of the batch's middle; and how many
            // triangles have a twin of the same corners wound the other way.
            let middle = used.iter().fold([0f64; 3], |s, &v| {
                let p = group.vertices[v as usize].position;
                [s[0] + p[0] as f64, s[1] + p[1] as f64, s[2] + p[2] as f64]
            });
            let middle = middle.map(|s| s / used.len().max(1) as f64);
            let (mut along, mut outward, mut twins) = (0usize, 0usize, 0usize);
            let mut corners = std::collections::HashSet::new();
            let key = |t: [u32; 3]| t.map(|v| at(v).map(|x| (x * 1e4).round() as i64));
            for t in indices.chunks_exact(3) {
                let (a, b, c) = (at(t[0]), at(t[1]), at(t[2]));
                let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
                // Clockwise seen from the front in a left-handed view is
                // anticlockwise in the model's right-handed terms: u x v.
                let front = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
                let n = [0, 1, 2].map(|k| t.iter().map(|&i| group.vertices[i as usize].normal[k] as f64).sum::<f64>());
                along += ((front[0] * n[0] + front[1] * n[1] + front[2] * n[2]) > 0.0) as usize;
                let out = [0, 1, 2].map(|k| (a[k] + b[k] + c[k]) / 3.0 - middle[k]);
                outward += ((front[0] * out[0] + front[1] * out[1] + front[2] * out[2]) > 0.0) as usize;
                let mut sorted = key([t[0], t[1], t[2]]);
                // The same corners in the other order: one turn of the three
                // keeps the winding, a swap reverses it.
                let start = (0..3).min_by_key(|&i| sorted[i]).unwrap_or(0);
                sorted.rotate_left(start);
                let reversed = [sorted[0], sorted[2], sorted[1]];
                if corners.contains(&reversed) {
                    twins += 1;
                }
                corners.insert(sorted);
            }
            println!(
                "  winding: {:.0}% along its normals, {:.0}% facing out of the middle; {twins} back-to-back pairs",
                100.0 * along as f64 / triangles.max(1) as f64,
                100.0 * outward as f64 / triangles.max(1) as f64
            );
        }
    }
    Ok(())
}

fn glam_like(p: [f32; 3]) -> [f64; 3] {
    [p[0] as f64, p[1] as f64, p[2] as f64]
}

/// What each batch of a model would do in the wind. The game's plant vertex
/// shaders move a vertex by its colour's red (how far) and green (a phase),
/// so for each batch: whether its shader is a plant's, whether its vertices
/// have colours at all, the range and mean of red and green over the
/// vertices it uses, and how red goes with height (a blade of grass is
/// still at its foot).
fn sway(dir: &str, name: &str) -> Result<()> {
    let game = na_archive::GameData::open(dir)?;
    let asset = na_formats::model::ModelAsset::load(&game, name)?;
    let wmb = &asset.wmb;
    println!("batch,lod,mesh,shader,group,coloured,vertices,red_min,red_mean,red_max,green_min,green_mean,green_max,red_with_height");
    for lod in &wmb.lods {
        for (i, d) in lod.draws.iter().enumerate() {
            let index = lod.batch_start as usize + i;
            let Some(b) = wmb.batches.get(index) else { continue };
            let group = &wmb.vertex_groups[b.vertex_group as usize];
            let mut used: Vec<u32> = group.indices[b.index_start as usize..(b.index_start + b.index_count) as usize].to_vec();
            used.sort_unstable();
            used.dedup();
            let vertices: Vec<&na_formats::wmb::Vertex> = used.iter().map(|&v| &group.vertices[v as usize]).collect();
            let n = vertices.len().max(1) as f32;
            let stat = |channel: usize| {
                let values = vertices.iter().map(|v| v.color[channel] as f32 / 255.0);
                (values.clone().fold(f32::MAX, f32::min), values.clone().sum::<f32>() / n, values.fold(f32::MIN, f32::max))
            };
            let (red, green) = (stat(0), stat(1));
            let mean_y = vertices.iter().map(|v| v.position[1]).sum::<f32>() / n;
            // How each channel goes with height, and how much it differs
            // between vertices that stand at the same place.
            let with = |channel: usize| {
                let mean = stat(channel).1;
                let (mut both, mut values, mut heights) = (0.0, 0.0, 0.0);
                for v in &vertices {
                    let (c, y) = (v.color[channel] as f32 / 255.0 - mean, v.position[1] - mean_y);
                    both += c * y;
                    values += c * c;
                    heights += y * y;
                }
                if values > 0.0 && heights > 0.0 { both / (values * heights).sqrt() } else { 0.0 }
            };
            let with_height = with(0);
            let mut by_place: std::collections::HashMap<[u32; 3], Vec<&na_formats::wmb::Vertex>> = std::collections::HashMap::new();
            for v in &vertices {
                by_place.entry(v.position.map(f32::to_bits)).or_default().push(v);
            }
            let shared = by_place.values().filter(|at| at.len() > 1).count();
            let apart = |of: &dyn Fn(&na_formats::wmb::Vertex) -> [f32; 3]| {
                by_place.values().filter(|at| at.len() > 1).filter(|at| at.iter().any(|v| of(v).iter().zip(of(at[0])).any(|(a, b)| (a - b).abs() > 0.02))).count()
            };
            eprintln!(
                "  batch {index}: blue {:.2}/{:.2}/{:.2} alpha {:.2}/{:.2}/{:.2}; with height: red {:.2} green {:.2} blue {:.2} alpha {:.2}; {} places hold several vertices, of which {} differ in normal and {} in red",
                stat(2).0, stat(2).1, stat(2).2, stat(3).0, stat(3).1, stat(3).2,
                with(0), with(1), with(2), with(3),
                shared,
                apart(&|v| v.normal),
                apart(&|v| [v.color[0] as f32 / 255.0, 0.0, 0.0])
            );
            println!(
                "{index},{},{},{},{},{},{},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2}",
                lod.name,
                wmb.meshes.get(d.mesh as usize).map_or("?", |m| m.name.as_str()),
                wmb.materials[d.material as usize].shader,
                b.vertex_group,
                group.has_color() as u8,
                vertices.len(),
                red.0,
                red.1,
                red.2,
                green.0,
                green.1,
                green.2,
                with_height
            );
        }
    }
    Ok(())
}

/// What the game's models have by way of levels of detail: how their LODs
/// are named and numbered, and whether a model's levels draw the same
/// meshes.
fn lods(dir: &str) -> Result<()> {
    use na_formats::wmb::Wmb;
    use std::collections::BTreeSet;
    let mut names: BTreeMap<(String, i32), usize> = BTreeMap::new();
    let mut shapes: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();
    let (mut models, mut many, mut same, mut fewer, mut other) = (0, 0, 0, 0, 0);
    let mut odd: Vec<String> = Vec::new();
    for path in cpk_paths(dir)? {
        let cpk = Cpk::open(&path)?;
        for e in &cpk.entries {
            let Some(index) = dat_index(&cpk, e)? else { continue };
            let whole = if e.is_compressed() { Some(cpk.read(e)?) } else { None };
            for d in index.entries.iter().filter(|d| d.extension.eq_ignore_ascii_case("wmb")) {
                let bytes = match &whole {
                    Some(b) => index.bytes(b, d)?.to_vec(),
                    None => cpk.read_range(e, d.offset as u64, d.size)?,
                };
                let Ok(wmb) = Wmb::parse(&bytes) else { continue };
                models += 1;
                for lod in &wmb.lods {
                    *names.entry((lod.name.clone(), lod.level)).or_default() += 1;
                }
                let shape: Vec<String> = wmb.lods.iter().map(|lod| format!("{}({})", lod.name, lod.level)).collect();
                let entry = shapes.entry(shape.join(" ")).or_default();
                entry.0 += 1;
                if entry.1.len() < 3 {
                    entry.1.push(d.name.clone());
                }
                let levels: Vec<(&str, BTreeSet<u32>)> = wmb
                    .lods
                    .iter()
                    .filter(|lod| lod.name.starts_with("LOD"))
                    .map(|lod| (lod.name.as_str(), lod.draws.iter().map(|draw| draw.mesh).collect()))
                    .collect();
                if levels.len() < 2 {
                    continue;
                }
                many += 1;
                let first = &levels[0].1;
                if levels.iter().all(|(_, meshes)| meshes == first) {
                    same += 1;
                } else if levels.windows(2).all(|pair| pair[1].1.is_subset(&pair[0].1)) {
                    fewer += 1;
                    if odd.len() < 12 {
                        odd.push(format!("{} (fewer: {})", d.name, levels.iter().map(|(name, meshes)| format!("{name} {}", meshes.len())).collect::<Vec<_>>().join(", ")));
                    }
                } else {
                    other += 1;
                    if odd.len() < 24 {
                        odd.push(format!("{} (other: {})", d.name, levels.iter().map(|(name, meshes)| format!("{name} {meshes:?}")).collect::<Vec<_>>().join(", ")));
                    }
                }
            }
        }
    }
    println!("{models} models; {many} with more than one LOD level: {same} draw the same meshes at every level, {fewer} drop meshes as the level coarsens, {other} otherwise");
    println!("lod names and levels:");
    for ((name, level), count) in &names {
        println!("  {name} level {level}: {count}");
    }
    println!("shapes:");
    let mut shapes: Vec<_> = shapes.into_iter().collect();
    shapes.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
    for (shape, (count, examples)) in shapes.iter().take(30) {
        println!("  {count} x [{shape}] e.g. {}", examples.join(", "));
    }
    println!("models whose levels differ in meshes:");
    for line in &odd {
        println!("  {line}");
    }
    Ok(())
}

/// Parses every model; with `who`, also names the models whose materials
/// use any of those shaders (by prefix, as `PLT01`), and the materials.
fn check_models(dir: &str, who: &[&str]) -> Result<()> {
    use na_formats::wmb::Wmb;
    let mut parsed = 0;
    let mut failures: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut layouts: BTreeMap<u32, usize> = BTreeMap::new();
    let mut shaders: BTreeMap<String, usize> = BTreeMap::new();
    for path in cpk_paths(dir)? {
        let cpk = Cpk::open(&path)?;
        for e in &cpk.entries {
            let Some(index) = dat_index(&cpk, e)? else { continue };
            let whole = if e.is_compressed() { Some(cpk.read(e)?) } else { None };
            for d in index.entries.iter().filter(|d| d.extension.eq_ignore_ascii_case("wmb")) {
                let bytes = match &whole {
                    Some(b) => index.bytes(b, d)?.to_vec(),
                    None => cpk.read_range(e, d.offset as u64, d.size)?,
                };
                match Wmb::parse(&bytes) {
                    Ok(wmb) => {
                        parsed += 1;
                        for g in &wmb.vertex_groups {
                            *layouts.entry(g.layout).or_default() += 1;
                        }
                        for m in &wmb.materials {
                            let shader = m.shader.to_ascii_uppercase();
                            if who.iter().any(|w| shader.starts_with(&w.to_ascii_uppercase())) {
                                println!("{shader} {}:{} material {:?}", e.path(), d.name, m.name);
                            }
                            *shaders.entry(shader).or_default() += 1;
                        }
                    }
                    Err(err) => failures.entry(err.to_string()).or_default().push(format!("{}:{}", e.path(), d.name)),
                }
            }
        }
    }
    let failed: usize = failures.values().map(Vec::len).sum();
    println!("{parsed} models parsed, {failed} failed");
    for (err, paths) in &failures {
        println!("  {} x {err}\n      e.g. {}", paths.len(), paths.iter().take(3).cloned().collect::<Vec<_>>().join(", "));
    }
    println!("vertex layouts (groups): {}", layouts.iter().map(|(k, v)| format!("{k:#x}={v}")).collect::<Vec<_>>().join(" "));
    let mut shaders: Vec<_> = shaders.into_iter().collect();
    shaders.sort_by(|a, b| b.1.cmp(&a.1));
    println!("material shaders ({} kinds):", shaders.len());
    for chunk in shaders.chunks(6) {
        println!("  {}", chunk.iter().map(|(s, n)| format!("{s} {n}")).collect::<Vec<_>>().join(", "));
    }
    Ok(())
}

fn print_lay(dir: &str, bundle: &str) -> Result<()> {
    let game = na_archive::GameData::open(dir)?;
    let bytes = game.read(&format!("{bundle}.dat"))?;
    let index = dat::Index::parse(&bytes)?;
    let entry = index
        .entries
        .iter()
        .find(|e| e.extension.eq_ignore_ascii_case("lay"))
        .ok_or_else(|| Error::Format(format!("{bundle}.dat holds no .lay")))?;
    let lay = na_formats::lay::Lay::parse(index.bytes(&bytes, entry)?)?;
    println!("{} models: {}", lay.models.len(), lay.models.join(" "));
    for a in &lay.assets {
        let t = &a.transform;
        println!(
            "  {:<24} pos {:>8.2} {:>8.2} {:>8.2}  rot {:>6.2} {:>6.2} {:>6.2}  scale {:.2} {:.2} {:.2}  +{} instances  (idx {})",
            a.name, t.position[0], t.position[1], t.position[2], t.rotation[0], t.rotation[1], t.rotation[2],
            t.scale[0], t.scale[1], t.scale[2], a.instances.len(), a.unknown_index
        );
    }
    Ok(())
}

fn texture(dir: &str, id: &str) -> Result<()> {
    use na_formats::dds::Format;
    use na_formats::textures::{TextureIndex, TextureLibrary};
    let id = u32::from_str_radix(id, 16).map_err(|_| Error::Format(format!("{id}: not a hex texture ID")))?;
    let game = na_archive::GameData::open(dir)?;
    let library = TextureLibrary::new(&game, TextureIndex::build(&game));
    let bundle = library.index().bundle(id).ok_or_else(|| Error::Format(format!("{id:08x}: no such texture")))?.to_owned();
    let t = library.load(id).ok_or_else(|| Error::Format(format!("{id:08x}: couldn't be read from {bundle}")))?;
    println!(
        "{id:08x} in {bundle}: {}x{} {:?}{} {} mips, {} layers{}",
        t.width, t.height, t.format, if t.srgb { " sRGB" } else { "" }, t.mip_count, t.layers, if t.cube { " (cube)" } else { "" }
    );
    // The smallest mip is the texture's average colour, near enough: decode
    // its first block's endpoints (BC1/BC3 store two RGB565 colours).
    let last = t.level(0, t.mip_count - 1);
    let colour = |at: usize| {
        let c = u16::from_le_bytes([last[at], last[at + 1]]);
        [(c >> 11) as f32 / 31.0, ((c >> 5) & 63) as f32 / 63.0, (c & 31) as f32 / 31.0]
    };
    match t.format {
        Format::Bc1 => println!("  1x1 mip endpoints: {:.2?} / {:.2?}", colour(0), colour(2)),
        Format::Bc3 => println!("  1x1 mip endpoints: {:.2?} / {:.2?}, alpha {} / {}", colour(8), colour(10), last[0], last[1]),
        Format::Rgba8 | Format::Bgra8 => println!("  1x1 mip texel: {:?}", &last[..4]),
        _ => {}
    }
    Ok(())
}

fn texture_hashes(dir: &str, out: &str) -> Result<()> {
    use na_formats::identify::HashIndex;
    use std::collections::{HashMap, HashSet};
    let game = na_archive::GameData::open(dir)?;
    let started = std::time::Instant::now();
    let (index, stats) = HashIndex::build(&game);
    index.write(Path::new(out))?;

    let mut ids_per_hash: HashMap<u64, usize> = HashMap::new();
    let mut hashes_per_id: HashMap<u32, usize> = HashMap::new();
    for e in index.entries() {
        *ids_per_hash.entry(e.hash).or_default() += 1;
        *hashes_per_id.entry(e.id).or_default() += 1;
    }
    let ids: HashSet<u32> = index.entries().iter().map(|e| e.id).collect();
    println!(
        "{} textures in {} packs ({} read) hashed in {:.1} s",
        stats.textures,
        stats.packs,
        human(stats.bytes),
        started.elapsed().as_secs_f32()
    );
    println!("{} entries: {} distinct images, {} texture IDs", index.len(), ids_per_hash.len(), ids.len());
    println!(
        "{} images are shared by more than one ID; {} IDs have more than one image",
        ids_per_hash.values().filter(|&&n| n > 1).count(),
        hashes_per_id.values().filter(|&&n| n > 1).count()
    );
    if stats.unreadable > 0 {
        println!("{} textures couldn't be read", stats.unreadable);
    }
    if stats.unpaired > 0 {
        println!("{} texture indexes had no pack beside them", stats.unpaired);
    }
    println!("wrote {out}");
    Ok(())
}

/// The bundles of compiled shaders (raw DXBC, one file per shader).
const SHADER_BUNDLES: [&str; 5] = ["shader.dat", "shader2.dat", "shadereff.dat", "autoshadereff.dat", "shadereffcs.dat"];

fn shader_hashes(dir: &str, out: &str) -> Result<()> {
    let game = na_archive::GameData::open(dir)?;
    let mut rows = Vec::new();
    for bundle in SHADER_BUNDLES {
        let bytes = game.read(bundle)?;
        let index = dat::Index::parse(&bytes)?;
        for entry in &index.entries {
            let shader = index.bytes(&bytes, entry)?;
            if shader.starts_with(b"DXBC") {
                rows.push(format!("{:016x} {}", na_formats::identify::content_hash(shader), entry.name));
            }
        }
    }
    rows.sort();
    rows.dedup();
    if let Some(parent) = Path::new(out).parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(out, rows.join("\n") + "\n")?;
    println!("{} shaders hashed into {out}", rows.len());
    Ok(())
}

fn geometry_hashes(dir: &str, out: &str) -> Result<()> {
    use na_formats::geometry::GeometryIndex;
    use std::collections::HashMap;
    let game = na_archive::GameData::open(dir)?;
    let started = std::time::Instant::now();
    let (index, stats) = GeometryIndex::build(&game);
    index.write(Path::new(out))?;
    let mut per_hash: HashMap<u64, usize> = HashMap::new();
    for e in index.entries() {
        *per_hash.entry(e.hash).or_default() += 1;
    }
    println!(
        "{} buffers of {} models ({}) hashed in {:.1} s",
        stats.streams,
        stats.models,
        human(stats.bytes),
        started.elapsed().as_secs_f32()
    );
    println!("{} distinct buffers; {} are shared by more than one vertex group", per_hash.len(), per_hash.values().filter(|&&n| n > 1).count());
    if stats.unreadable > 0 {
        println!("{} models couldn't be read", stats.unreadable);
    }
    println!("wrote {out}");
    Ok(())
}

fn texture_list(dir: &str, out: &str) -> Result<()> {
    use na_formats::identify::for_each_texture;
    use std::sync::Mutex;
    let game = na_archive::GameData::open(dir)?;
    let rows = Mutex::new(Vec::new());
    for_each_texture(&game, &|seen| {
        let Ok(t) = seen.texture() else { return };
        let row = format!(
            "{:016x}\t{:08x}\t{}\t{}\t{:?}\t{}\t{}\t{:#010x}\t{}",
            seen.known.hash,
            seen.known.id,
            t.width,
            t.height,
            t.format,
            t.mip_count,
            t.layers,
            seen.flags,
            seen.index_format.map_or("-".to_owned(), |f| f.to_string()),
        );
        rows.lock().unwrap().push(row);
    });
    let mut rows = rows.into_inner().unwrap();
    rows.sort();
    rows.dedup();
    let text = format!("hash\tid\twidth\theight\tformat\tmips\tlayers\tflags\tindex_format\n{}\n", rows.join("\n"));
    std::fs::write(out, text)?;
    println!("{} textures listed in {out}", rows.len());
    Ok(())
}

fn texture_export(dir: &str, id: &str, out: &str) -> Result<()> {
    use na_formats::textures::{TextureIndex, TextureLibrary};
    let id = u32::from_str_radix(id, 16).map_err(|_| Error::Format(format!("{id}: not a hex texture ID")))?;
    let game = na_archive::GameData::open(dir)?;
    let library = TextureLibrary::new(&game, TextureIndex::build(&game));
    let t = library.load(id).ok_or_else(|| Error::Format(format!("{id:08x}: no such texture in a model or world bundle")))?;
    let rgba = t.decode_rgba8(0, 0).ok_or_else(|| Error::Format(format!("{id:08x}: {:?} can't be decoded", t.format)))?;
    image::save_buffer(out, &rgba, t.width, t.height, image::ColorType::Rgba8).map_err(|e| Error::Format(format!("{out}: {e}")))?;
    let hash = na_formats::identify::content_hash(t.level(0, 0));
    println!("{id:08x}: {}x{} {:?}, {} mips -> {out}", t.width, t.height, t.format, t.mip_count);
    println!("replacement file: textures/{}", na_formats::replace::file_name(hash));
    Ok(())
}

/// The encoding and colour-or-data choice from a pack command's options.
fn pack_options(options: &[&str]) -> Result<(pack::Encoding, bool)> {
    let mut encoding = pack::Encoding::Bc7;
    let mut colour = true;
    for option in options {
        match (*option, pack::Encoding::parse(option)) {
            (_, Some(e)) => encoding = e,
            ("--data", _) => colour = false,
            _ => return Err(Error::Format(format!("{option}: expected bc7, bc3, bc1, rgba8 or --data"))),
        }
    }
    Ok((encoding, colour))
}

/// Reads a PNG and writes it as a replacement texture.
fn pack_file(input: &Path, out: &Path, encoding: pack::Encoding, colour: bool) -> Result<na_formats::dds::Texture> {
    let image = image::open(input).map_err(|e| Error::Format(format!("{}: {e}", input.display())))?.into_rgba8();
    let image = pack::Image { width: image.width(), height: image.height(), rgba: image.into_raw() };
    let texture = pack::build(image, encoding, colour).map_err(|e| Error::Format(format!("{}: {e}", input.display())))?;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(out, texture.to_dds())?;
    Ok(texture)
}

fn texture_export_set(dir: &str, list: &str, out: &str) -> Result<()> {
    use na_formats::identify::for_each_texture;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    let wanted: HashSet<u64> = std::fs::read_to_string(list)?
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|token| token.len() == 16)
        .filter_map(|token| u64::from_str_radix(token, 16).ok())
        .collect();
    let game = na_archive::GameData::open(dir)?;
    for kind in ["colour", "data"] {
        std::fs::create_dir_all(Path::new(out).join(kind))?;
    }
    let done = Mutex::new(HashSet::new());
    let (colour, data, skipped) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    for_each_texture(&game, &|seen| {
        let hash = seen.known.hash;
        if !wanted.contains(&hash) || !done.lock().unwrap().insert(hash) {
            return;
        }
        let pixels = seen.texture().ok().filter(|t| t.layers == 1).and_then(|t| Some((t.decode_rgba8(0, 0)?, t)));
        let Some((rgba, t)) = pixels else {
            skipped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let kind = if t.srgb { "colour" } else { "data" };
        let path = Path::new(out).join(kind).join(format!("{hash:016x}.png"));
        let saved = image::save_buffer(&path, &rgba, t.width, t.height, image::ColorType::Rgba8).is_ok();
        let counter = match (saved, t.srgb) {
            (false, _) => &skipped,
            (true, true) => &colour,
            (true, false) => &data,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    });
    let (colour, data, skipped) = (colour.into_inner(), data.into_inner(), skipped.into_inner());
    println!("{} of {} exported to {out}: {colour} colour, {data} data", colour + data, wanted.len());
    if skipped > 0 {
        println!("{skipped} couldn't be exported (cube maps, or formats that aren't decoded)");
    }
    let missing = wanted.len() - done.into_inner().unwrap().len();
    if missing > 0 {
        println!("{missing} hashes aren't textures in this game's data");
    }
    Ok(())
}

fn texture_pack_dir(input: &str, out: &str, options: &[&str]) -> Result<()> {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::Mutex;
    let (encoding, colour) = pack_options(options)?;
    let mut images: Vec<PathBuf> = std::fs::read_dir(input)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")))
        .collect();
    images.sort();
    let total = images.len();
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let started = std::time::Instant::now();
    let work = Mutex::new(images);
    let (packed, fresh, bytes) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicU64::new(0));
    let failures = Mutex::new(Vec::new());
    // The compressor is single-threaded per image; images are independent.
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let Some(image) = work.lock().unwrap().pop() else { break };
                let target = Path::new(out).join(image.file_stem().unwrap_or_default()).with_extension("dds");
                if matches!((modified(&image), modified(&target)), (Some(source), Some(built)) if built >= source) {
                    fresh.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                match pack_file(&image, &target, encoding, colour) {
                    Ok(texture) => {
                        packed.fetch_add(1, Ordering::Relaxed);
                        bytes.fetch_add(texture.data.len() as u64, Ordering::Relaxed);
                    }
                    Err(e) => failures.lock().unwrap().push(e.to_string()),
                }
            });
        }
    });
    println!(
        "{} of {total} packed into {out} as {encoding:?} ({}, {:.1} s); {} already up to date",
        packed.into_inner(),
        human(bytes.into_inner()),
        started.elapsed().as_secs_f32(),
        fresh.into_inner()
    );
    let failures = failures.into_inner().unwrap();
    for failure in &failures {
        eprintln!("  {failure}");
    }
    if failures.is_empty() { Ok(()) } else { Err(Error::Format(format!("{} images couldn't be packed", failures.len()))) }
}

fn texture_pack(input: &str, out: &str, options: &[&str]) -> Result<()> {
    let (encoding, colour) = pack_options(options)?;
    let started = std::time::Instant::now();
    let texture = pack_file(Path::new(input), Path::new(out), encoding, colour)?;
    println!(
        "{out}: {}x{} {:?}, {} mips, {} ({}, {:.1} s)",
        texture.width,
        texture.height,
        texture.format,
        texture.mip_count,
        human(texture.data.len() as u64),
        if colour { "colour" } else { "data" },
        started.elapsed().as_secs_f32()
    );
    Ok(())
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", UNITS[unit]) }
}
