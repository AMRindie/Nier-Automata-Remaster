//! What stands between a point and the sun, by the game's own draws.
//!
//! `na sun-probe <data dir> <trace dir> <x,y,z> <dx,dy,dz> [pass]` reads a
//! frame trace's `draws.csv` (written by the bridge for `trace.request`),
//! takes every draw of the given pass (by default the one with the most
//! draws of the game's lit shaders), and sends a ray from the point along
//! the direction through the triangles each of those draws drew, where it
//! drew them (its index range of its model, by its placement). It prints
//! what the ray meets, nearest first: the model, the mesh and material the
//! range belongs to, and how far along the ray.
//!
//! For finding out which model makes a shadow the game has and ours hasn't
//! (or the other way round) without guessing from pictures.

use na_archive::{Error, GameData, Result};
use na_formats::model::ModelAsset;
use std::collections::HashMap;

struct Hit {
    distance: f32,
    model: String,
    what: String,
}

fn floats<const N: usize>(text: &str) -> Result<[f32; N]> {
    let values: Vec<f32> = text.split(',').map(|v| v.trim().parse::<f32>()).collect::<std::result::Result<_, _>>().map_err(|e| Error::Format(format!("{text}: {e}")))?;
    values.try_into().map_err(|_| Error::Format(format!("{text}: expected {N} numbers")))
}

/// Möller and Trumbore: how far along `dir` from `from` the ray meets the
/// triangle, either side of it; and whether the ray meets it from the side
/// its winding's normal, `(b - a) x (c - a)`, points to.
fn meets(from: [f32; 3], dir: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<(f32, bool)> {
    let sub = |p: [f32; 3], q: [f32; 3]| [p[0] - q[0], p[1] - q[1], p[2] - q[2]];
    let cross = |p: [f32; 3], q: [f32; 3]| [p[1] * q[2] - p[2] * q[1], p[2] * q[0] - p[0] * q[2], p[0] * q[1] - p[1] * q[0]];
    let dot = |p: [f32; 3], q: [f32; 3]| p[0] * q[0] + p[1] * q[1] + p[2] * q[2];
    let (e1, e2) = (sub(b, a), sub(c, a));
    let p = cross(dir, e2);
    let det = dot(e1, p);
    if det.abs() < 1e-9 {
        return None;
    }
    let t_vec = sub(from, a);
    let u = dot(t_vec, p) / det;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross(t_vec, e1);
    let v = dot(dir, q) / det;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = dot(e2, q) / det;
    // det = e1 . (dir x e2) = -dir . (e1 x e2): positive when the ray runs
    // against the wound normal, into the side it points to.
    (t > 0.01).then_some((t, det > 0.0))
}

pub fn sun_probe(dir: &str, trace: &str, at: &str, way: &str, pass: Option<&str>) -> Result<()> {
    let game = GameData::open(dir)?;
    let from = floats::<3>(at)?;
    let way = floats::<3>(way)?;
    let length = (way[0] * way[0] + way[1] * way[1] + way[2] * way[2]).sqrt().max(1e-9);
    let way = way.map(|v| v / length);
    let csv = std::fs::read_to_string(std::path::Path::new(trace).join("draws.csv"))?;
    let mut lines = csv.lines();
    let header: Vec<&str> = lines.next().unwrap_or_default().split(',').collect();
    let column = |name: &str| header.iter().position(|h| *h == name).ok_or_else(|| Error::Format(format!("draws.csv has no {name} column")));
    let (c_pass, c_ps, c_start, c_count, c_base, c_model, c_group, c_world) =
        (column("pass")?, column("ps")?, column("start")?, column("count")?, column("base_vertex")?, column("model")?, column("group")?, column("world")?);
    let rows: Vec<Vec<&str>> = lines.map(|line| line.split(',').collect()).filter(|row: &Vec<&str>| row.len() == header.len()).collect();
    let pass = match pass {
        Some(pass) => pass.to_owned(),
        None => {
            let mut lit: HashMap<&str, usize> = HashMap::new();
            for row in rows.iter().filter(|row| row[c_ps].starts_with("ps_fp_")) {
                *lit.entry(row[c_pass]).or_default() += 1;
            }
            lit.into_iter().max_by_key(|(_, n)| *n).map(|(pass, _)| pass.to_owned()).ok_or_else(|| Error::Format("no lit pass in the trace".into()))?
        }
    };
    println!("pass {pass}: from ({:.1}, {:.1}, {:.1}) towards ({:.3}, {:.3}, {:.3})", from[0], from[1], from[2], way[0], way[1], way[2]);
    let mut models: HashMap<String, Option<ModelAsset>> = HashMap::new();
    let mut hits: Vec<Hit> = Vec::new();
    let mut drawn = 0;
    for row in rows.iter().filter(|row| row[c_pass] == pass && !row[c_model].is_empty()) {
        let name = row[c_model].split(':').next().unwrap_or_default().to_owned();
        let world: Vec<f32> = row[c_world].split_whitespace().filter_map(|v| v.parse().ok()).collect();
        if world.len() < 12 {
            continue;
        }
        let (Ok(group), Ok(start), Ok(count)) = (row[c_group].parse::<usize>(), row[c_start].parse::<usize>(), row[c_count].parse::<usize>()) else { continue };
        let base: i64 = row[c_base].parse().unwrap_or(0);
        let asset = models.entry(name.clone()).or_insert_with(|| ModelAsset::load(&game, &name).ok());
        let Some(asset) = asset else { continue };
        let Some(vertices) = asset.wmb.vertex_groups.get(group) else { continue };
        let Some(indices) = vertices.indices.get(start..start + count) else { continue };
        drawn += 1;
        let place = |p: [f32; 3]| {
            std::array::from_fn(|r| world[r * 4] * p[0] + world[r * 4 + 1] * p[1] + world[r * 4 + 2] * p[2] + world[r * 4 + 3])
        };
        let mut nearest: Option<(f32, bool)> = None;
        for triangle in indices.chunks_exact(3) {
            let corner = |i: u32| vertices.vertices.get((i as i64 + base) as usize).map(|v| place(v.position));
            let (Some(a), Some(b), Some(c)) = (corner(triangle[0]), corner(triangle[1]), corner(triangle[2])) else { continue };
            if let Some((t, facing)) = meets(from, way, a, b, c) {
                if nearest.is_none_or(|(n, _)| t < n) {
                    nearest = Some((t, facing));
                }
            }
        }
        if let Some((distance, facing)) = nearest {
            // Which batch of the model that range starts with, for its mesh and material.
            let wmb = &asset.wmb;
            let what = wmb
                .lods
                .iter()
                .flat_map(|lod| wmb.lod_draws(lod).map(move |(batch, draw)| (lod, batch, draw)))
                .find(|(_, batch, _)| batch.vertex_group as usize == group && batch.index_start as usize == start)
                .map(|(lod, _, draw)| {
                    let mesh = wmb.meshes.get(draw.mesh as usize).map_or("?", |m| m.name.as_str());
                    let material = wmb.materials.get(draw.material as usize).map_or("?", |m| m.name.as_str());
                    format!("{mesh} / {material} ({})", lod.name)
                })
                .unwrap_or_else(|| format!("group {group} from {start}"));
            let side = if facing { "met on its wound side" } else { "met from behind" };
            hits.push(Hit { distance, model: name, what: format!("{what}, {count} indices, {side}") });
        }
    }
    hits.sort_by(|a, b| a.distance.total_cmp(&b.distance));
    println!("{drawn} draws looked through, {} met", hits.len());
    for hit in hits.iter().take(20) {
        println!("  {:9.1} m  {}  {}", hit.distance, hit.model, hit.what);
    }
    Ok(())
}

/// One of a trace's draws of a model at a placement: which pass, and the
/// range of a vertex group it drew.
struct Drawn<'a> {
    pass: &'a str,
    ps: &'a str,
    model: &'a str,
    world: &'a str,
    group: usize,
    start: usize,
    count: usize,
}

/// The trace's pass that made the most draws with a pixel shader whose
/// name starts with `ps`.
fn busiest<'a>(draws: &[Drawn<'a>], ps: &str) -> Option<&'a str> {
    let mut count: HashMap<&str, usize> = HashMap::new();
    for draw in draws.iter().filter(|draw| draw.ps.starts_with(ps)) {
        *count.entry(draw.pass).or_default() += 1;
    }
    count.into_iter().max_by_key(|(_, n)| *n).map(|(pass, _)| pass)
}

/// The first 256 bytes a vertex shader of `pass` was handed in slot 0
/// (`constants.txt`): the camera's view, its projection and their product,
/// four rows each.
fn camera_block(constants: &str, pass: &str) -> Option<[f32; 64]> {
    let head = format!("pass {pass} vs ");
    let mut lines = constants.lines();
    while let Some(line) = lines.next() {
        if line.starts_with(&head) && line.ends_with("slot 0: 256 bytes") {
            let mut values = [0.0f32; 64];
            for row in 0..16 {
                let numbers: Vec<f32> = lines.next()?.split(':').nth(1)?.split_whitespace().filter_map(|v| v.parse().ok()).collect();
                values[row * 4..row * 4 + 4].copy_from_slice(numbers.get(..4)?);
            }
            return Some(values);
        }
    }
    None
}

/// What a ray met of one batch of one placement, nearest.
struct Met {
    distance: f32,
    placement: usize,
    batch: usize,
    facing: bool,
}

/// A triangle of a batch of a placement, where it stands.
struct Tri {
    corners: [glam::Vec3; 3],
    placement: usize,
    batch: usize,
}

/// Of `tris`, what a ray meets, by batch, nearest first.
fn cast(tris: &[&Tri], from: glam::Vec3, way: glam::Vec3) -> Vec<Met> {
    let mut nearest: HashMap<(usize, usize), (f32, bool)> = HashMap::new();
    for tri in tris {
        if let Some((t, facing)) = meets(from.into(), way.into(), tri.corners[0].into(), tri.corners[1].into(), tri.corners[2].into()) {
            let entry = nearest.entry((tri.placement, tri.batch)).or_insert((f32::MAX, facing));
            if t < entry.0 {
                *entry = (t, facing);
            }
        }
    }
    let mut met: Vec<Met> = nearest.into_iter().map(|((placement, batch), (distance, facing))| Met { distance, placement, batch, facing }).collect();
    met.sort_by(|a, b| a.distance.total_cmp(&b.distance));
    met
}

/// `na pixel-probe <data dir> <trace dir> <x,y> <dx,dy,dz>`: what stands at
/// a pixel of a frame trace's picture, what stands between it and the sun,
/// and what stands near it, among every batch of every still model the
/// trace drew, at every level of detail, `SHADOW` proxies too. Each batch
/// is marked by whether the game drew it in its depth pass (the camera's
/// view) and how many times in its shadow pass. For finding what of ours
/// casts a shadow, or meets a near-occlusion ray, that the game's picture
/// hasn't, from a bookmark: its pictures are the trace's size, so a pixel
/// of `ours.png` is the same pixel here.
pub fn pixel_probe(dir: &str, trace: &str, pixel: &str, way: &str) -> Result<()> {
    use glam::{Mat4, Vec3, Vec4};
    let game = GameData::open(dir)?;
    let pixel = floats::<2>(pixel)?;
    let sun = Vec3::from(floats::<3>(way)?).normalize();
    let trace = std::path::Path::new(trace);
    let csv = std::fs::read_to_string(trace.join("draws.csv"))?;
    let constants = std::fs::read_to_string(trace.join("constants.txt"))?;
    let frame = std::fs::read_to_string(trace.join("frame.txt"))?;
    let mut lines = csv.lines();
    let header: Vec<&str> = lines.next().unwrap_or_default().split(',').collect();
    let column = |name: &str| header.iter().position(|h| *h == name).ok_or_else(|| Error::Format(format!("draws.csv has no {name} column")));
    let (c_pass, c_ps, c_start, c_count, c_model, c_group, c_world) =
        (column("pass")?, column("ps")?, column("start")?, column("count")?, column("model")?, column("group")?, column("world")?);
    let rows: Vec<Vec<&str>> = lines.map(|line| line.split(',').collect()).filter(|row: &Vec<&str>| row.len() == header.len()).collect();
    let mut draws: Vec<Drawn> = Vec::new();
    for row in &rows {
        let (Ok(group), Ok(start), Ok(count)) = (row[c_group].parse(), row[c_start].parse(), row[c_count].parse()) else { continue };
        if row[c_model].is_empty() || row[c_world].split_whitespace().count() < 12 {
            continue;
        }
        let model = row[c_model].split(':').next().unwrap_or_default();
        draws.push(Drawn { pass: row[c_pass], ps: row[c_ps], model, world: row[c_world], group, start, count });
    }
    let depth = busiest(&draws, "zmap_").ok_or_else(|| Error::Format("no depth pass in the trace".into()))?;
    let shadow = busiest(&draws, "shadowcast_").unwrap_or("-");
    let block = camera_block(&constants, depth).ok_or_else(|| Error::Format(format!("no camera for pass {depth} in constants.txt")))?;
    let size: Vec<f32> = frame
        .lines()
        .find(|line| line.starts_with(&format!("pass {depth}:")))
        .and_then(|line| line.split("viewport ").nth(1))
        .map(|size| size.split('x').filter_map(|v| v.trim().parse().ok()).collect())
        .unwrap_or_default();
    let [width, height] = size[..] else { return Err(Error::Format(format!("no viewport for pass {depth} in frame.txt"))) };
    let rows_of = |at: usize| Mat4::from_cols_slice(&block[at..at + 16]).transpose();
    let (view, view_projection) = (rows_of(0), rows_of(32));
    let camera = view.inverse().w_axis.truncate();
    let ndc = Vec4::new((pixel[0] + 0.5) / width * 2.0 - 1.0, 1.0 - (pixel[1] + 0.5) / height * 2.0, 0.5, 1.0);
    let far = view_projection.inverse() * ndc;
    let look = (far.truncate() / far.w - camera).normalize();
    println!(
        "depth pass {depth}, shadow pass {shadow}; camera ({:.2}, {:.2}, {:.2}); pixel ({}, {}) looks ({:.3}, {:.3}, {:.3})",
        camera.x, camera.y, camera.z, pixel[0], pixel[1], look.x, look.y, look.z
    );

    // Every placement the two passes drew, and what the game drew of each.
    let mut placements: Vec<(&str, &str)> = Vec::new();
    for draw in draws.iter().filter(|draw| draw.pass == depth || draw.pass == shadow) {
        if !placements.contains(&(draw.model, draw.world)) {
            placements.push((draw.model, draw.world));
        }
    }
    let mut models: HashMap<&str, Option<ModelAsset>> = HashMap::new();
    for (model, _) in &placements {
        models.entry(model).or_insert_with(|| ModelAsset::load(&game, model).ok());
    }
    // (placement, batch) -> (drawn in the depth pass, times in the shadow pass).
    let mut game_drew: HashMap<(usize, usize), (bool, u32)> = HashMap::new();
    for draw in draws.iter().filter(|draw| draw.pass == depth || draw.pass == shadow) {
        let Some(placement) = placements.iter().position(|p| *p == (draw.model, draw.world)) else { continue };
        let Some(Some(asset)) = models.get(draw.model) else { continue };
        for (batch, b) in asset.wmb.batches.iter().enumerate() {
            let (from, to) = (b.index_start as usize, (b.index_start + b.index_count) as usize);
            if b.vertex_group as usize == draw.group && from >= draw.start && to <= draw.start + draw.count {
                let drew = game_drew.entry((placement, batch)).or_default();
                if draw.pass == depth {
                    drew.0 = true;
                } else {
                    drew.1 += 1;
                }
            }
        }
    }
    // The triangles of every batch where they stand; what bones bend left out.
    let mut tris: Vec<Tri> = Vec::new();
    for (placement, (model, world)) in placements.iter().enumerate() {
        let Some(Some(asset)) = models.get(model) else { continue };
        let values: Vec<f32> = world.split_whitespace().filter_map(|v| v.parse().ok()).collect();
        let world = Mat4::from_cols_array(&[values[0], values[1], values[2], values[3], values[4], values[5], values[6], values[7], values[8], values[9], values[10], values[11], 0.0, 0.0, 0.0, 1.0]).transpose();
        for (batch, b) in asset.wmb.batches.iter().enumerate() {
            let Some(group) = asset.wmb.vertex_groups.get(b.vertex_group as usize).filter(|g| !g.has_skin()) else { continue };
            let range = b.index_start as usize..(b.index_start + b.index_count) as usize;
            for triangle in group.indices.get(range).unwrap_or_default().chunks_exact(3) {
                let corner = |i: u32| group.vertices.get(i as usize).map(|v| world.transform_point3(Vec3::from(v.position)));
                if let (Some(a), Some(b), Some(c)) = (corner(triangle[0]), corner(triangle[1]), corner(triangle[2])) {
                    tris.push(Tri { corners: [a, b, c], placement, batch });
                }
            }
        }
    }
    // The mesh, material and level each batch of a model draws.
    let batch_is = |wmb: &na_formats::wmb::Wmb, batch: usize| -> Option<(String, String, String)> {
        wmb.lods.iter().find_map(|lod| {
            let draw = lod.draws.get(batch.checked_sub(lod.batch_start as usize)?)?;
            let mesh = wmb.meshes.get(draw.mesh as usize).map_or("?", |m| m.name.as_str());
            let material = wmb.materials.get(draw.material as usize).map_or("?", |m| m.name.as_str());
            Some((mesh.to_owned(), material.to_owned(), lod.name.clone()))
        })
    };
    // Of each coarse tile, by batch, the fine tile it stands in for; and
    // the tiles the game drew as themselves, whose stand-ins ours leaves
    // out of its shadows and rays (as the bridge does, `Looked::hide`).
    let stand_ins: HashMap<usize, Vec<u32>> = placements
        .iter()
        .enumerate()
        .filter_map(|(at, (model, _))| {
            let wmb = &models.get(model)?.as_ref()?.wmb;
            let meshes: Vec<String> = (0..wmb.batches.len()).map(|batch| batch_is(wmb, batch).map_or_else(String::new, |(mesh, _, _)| mesh)).collect();
            na_formats::world::stand_ins(model, meshes.iter().map(String::as_str)).map(|tiles| (at, tiles))
        })
        .collect();
    let stands_in = |placement: usize, batch: usize| stand_ins.get(&placement).and_then(|tiles| tiles.get(batch)).copied();
    let fine: std::collections::HashSet<u32> = game_drew
        .keys()
        .filter(|(placement, batch)| stands_in(*placement, *batch).is_none())
        .filter_map(|(placement, _)| na_formats::world::tile_number(placements[*placement].0))
        .collect();
    let left_out = |placement: usize, batch: usize| stands_in(placement, batch).filter(|tile| fine.contains(tile));
    let name = |placement: usize, batch: usize| -> String {
        let (model, _) = placements[placement];
        let Some(Some(asset)) = models.get(model) else { return model.to_owned() };
        let what = batch_is(&asset.wmb, batch).map_or_else(|| "?".into(), |(mesh, material, lod)| format!("{mesh} / {material} ({lod})"));
        let drew = match game_drew.get(&(placement, batch)).copied().unwrap_or_default() {
            (true, 0) => "the game drew it for the camera only".to_owned(),
            (true, n) => format!("the game drew it for the camera and {n}x in its shadow pass"),
            (false, 0) => "the game didn't draw it".to_owned(),
            (false, n) => format!("the game drew it {n}x in its shadow pass only"),
        };
        let ours = left_out(placement, batch).map_or_else(String::new, |tile| format!("; ours leaves it out, a stand-in for g{tile}, which the game draws as itself"));
        format!("{model} #{placement} batch {batch}: {what}; {drew}{ours}")
    };
    // What the camera sees there: the nearest of what the game drew for it.
    let seen: Vec<&Tri> = tris.iter().filter(|tri| game_drew.get(&(tri.placement, tri.batch)).is_some_and(|(lit, _)| *lit)).collect();
    let Some(here) = cast(&seen, camera, look).into_iter().next() else {
        println!("the pixel's ray meets nothing the game drew");
        return Ok(());
    };
    let point = camera + look * here.distance;
    let corners = seen
        .iter()
        .filter(|tri| (tri.placement, tri.batch) == (here.placement, here.batch))
        .find(|tri| meets(camera.into(), look.into(), tri.corners[0].into(), tri.corners[1].into(), tri.corners[2].into()).is_some_and(|(t, _)| t <= here.distance + 1e-4))
        .map(|tri| tri.corners);
    let mut normal = corners.map_or(-look, |[a, b, c]| (b - a).cross(c - a).normalize());
    if normal.dot(look) > 0.0 {
        normal = -normal;
    }
    println!("at {:.2} m: ({:.2}, {:.2}, {:.2}), facing ({:.2}, {:.2}, {:.2})", here.distance, point.x, point.y, point.z, normal.x, normal.y, normal.z);
    println!("  {}", name(here.placement, here.batch));
    let from = point + normal * 0.02;
    let all: Vec<&Tri> = tris.iter().collect();
    println!("towards the sun ({:.3}, {:.3}, {:.3}), n.l {:.2}:", sun.x, sun.y, sun.z, normal.dot(sun));
    for met in cast(&all, from, sun).iter().take(25) {
        println!("  {:8.2} m  {}{}", met.distance, name(met.placement, met.batch), if met.facing { "" } else { ", from behind" });
    }
    // Near: what rays over the hemisphere meet first within the near
    // occlusion's reach, by batch: how many rays, and the nearest meeting.
    const REACH: f32 = 2.5;
    const RAYS: usize = 256;
    let close: Vec<&Tri> = tris
        .iter()
        .filter(|tri| {
            let (lo, hi) = (tri.corners[0].min(tri.corners[1]).min(tri.corners[2]), tri.corners[0].max(tri.corners[1]).max(tri.corners[2]));
            (from.clamp(lo, hi) - from).length() <= REACH
        })
        .collect();
    let side = if normal.y.abs() < 0.9 { Vec3::Y } else { Vec3::X };
    let (t, b) = (normal.cross(side).normalize(), normal.cross(normal.cross(side).normalize()));
    let near = |tris: &[&Tri]| {
        let mut near: HashMap<(usize, usize), (u32, f32)> = HashMap::new();
        for i in 0..RAYS {
            // Cosine-weighted, along a Fibonacci spiral.
            let u = (i as f32 + 0.5) / RAYS as f32;
            let (r, phi) = (u.sqrt(), i as f32 * 2.399_963);
            let way = (t * r * phi.cos() + b * r * phi.sin() + normal * (1.0 - u).sqrt()).normalize();
            if let Some(met) = cast(tris, from, way).into_iter().next().filter(|met| met.distance <= REACH) {
                let entry = near.entry((met.placement, met.batch)).or_insert((0, f32::MAX));
                entry.0 += 1;
                entry.1 = entry.1.min(met.distance);
            }
        }
        let mut near: Vec<((usize, usize), (u32, f32))> = near.into_iter().collect();
        near.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
        near
    };
    let all_near = near(&close);
    println!("near, {RAYS} rays out to {REACH} m: {} met something", all_near.iter().map(|(_, (n, _))| n).sum::<u32>());
    for ((placement, batch), (rays, nearest)) in all_near.iter().take(15) {
        println!("  {rays:4} rays, nearest {nearest:.2} m  {}", name(*placement, *batch));
    }
    // Ours traces each mesh at its finest level, no proxies, and leaves
    // out stand-ins as above.
    let finest = |placement: usize, batch: usize| -> bool {
        let Some(Some(asset)) = models.get(placements[placement].0) else { return false };
        let wmb = &asset.wmb;
        let level = |name: &str| name.strip_prefix("LOD").and_then(|n| n.parse::<u32>().ok());
        let Some((mesh, _, lod)) = batch_is(wmb, batch) else { return false };
        let Some(this) = level(&lod) else { return false };
        let mut levels = (0..wmb.batches.len()).filter_map(|b| batch_is(wmb, b)).filter(|(m, _, _)| *m == mesh).filter_map(|(_, _, lod)| level(&lod));
        levels.all(|other| other >= this)
    };
    let mut traced: HashMap<(usize, usize), bool> = HashMap::new();
    for tri in &close {
        traced.entry((tri.placement, tri.batch)).or_insert_with(|| left_out(tri.placement, tri.batch).is_none() && finest(tri.placement, tri.batch));
    }
    let ours: Vec<&Tri> = close.iter().copied().filter(|tri| traced[&(tri.placement, tri.batch)]).collect();
    if ours.len() != close.len() {
        let ours_near = near(&ours);
        println!("  as ours traces (finest levels, no proxies, stand-ins left out): {} met something", ours_near.iter().map(|(_, (n, _))| n).sum::<u32>());
        for ((placement, batch), (rays, nearest)) in ours_near.iter().take(6) {
            println!("    {rays:4} rays, nearest {nearest:.2} m  {}", name(*placement, *batch));
        }
    }
    Ok(())
}
