//! Checks against the real game install. They need `NA_DATA` (set by
//! `.cargo/config.toml`) and are ignored by default:
//! `cargo test -p na_formats -- --ignored --nocapture`

use na_archive::GameData;
use na_formats::model::ModelAsset;

fn game() -> GameData {
    GameData::open(env!("NA_DATA")).expect("open game data")
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// Measures, per triangle corner, how the stored tangent frame relates to the
/// mesh's actual UV directions (dP/du, dP/dv). The renderer's normal-map
/// convention (`model.wgsl`) rests on these results.
#[test]
#[ignore]
fn tangent_frame_convention() {
    let asset = ModelAsset::load(&game(), "pl0000").unwrap();
    let (mut t_along_u, mut t_against_u) = (0, 0);
    let (mut w_xyz_along_u, mut w_xyz_against_u) = (0, 0);
    let (mut b_is_dv, mut b_is_minus_dv) = (0, 0);
    for g in &asset.wmb.vertex_groups {
        for tri in g.indices.chunks_exact(3) {
            let v = [tri[0], tri[1], tri[2]].map(|i| &g.vertices[i as usize]);
            let (e1, e2) = (sub(v[1].position, v[0].position), sub(v[2].position, v[0].position));
            let (du1, dv1) = (v[1].uv[0][0] - v[0].uv[0][0], v[1].uv[0][1] - v[0].uv[0][1]);
            let (du2, dv2) = (v[2].uv[0][0] - v[0].uv[0][0], v[2].uv[0][1] - v[0].uv[0][1]);
            let det = du1 * dv2 - du2 * dv1;
            if det.abs() < 1e-8 {
                continue;
            }
            let dpdu = [0, 1, 2].map(|k| (e1[k] * dv2 - e2[k] * dv1) / det);
            let dpdv = [0, 1, 2].map(|k| (e2[k] * du1 - e1[k] * du2) / det);
            let t = [v[0].tangent[0], v[0].tangent[1], v[0].tangent[2]];
            let w = if v[0].tangent[3] < 0.0 { -1.0 } else { 1.0 };
            if dot(t, dpdu) > 0.0 { t_along_u += 1 } else { t_against_u += 1 }
            let tw = t.map(|c| c * w);
            if dot(tw, dpdu) > 0.0 { w_xyz_along_u += 1 } else { w_xyz_against_u += 1 }
            let b = cross(v[0].normal, tw);
            if dot(b, dpdv) > 0.0 { b_is_dv += 1 } else { b_is_minus_dv += 1 }
        }
    }
    println!("stored xyz along +u: {t_along_u}, against: {t_against_u}");
    println!("xyz*w along +u: {w_xyz_along_u}, against: {w_xyz_against_u}");
    println!("cross(N, xyz*w) along +v: {b_is_dv}, against: {b_is_minus_dv}");
    // Measured 99.9% and 99.8% on pl0000; the rest are UV seams and mirrors.
    assert!(t_along_u > 99 * t_against_u, "tangent xyz should run along +u");
    assert!(b_is_dv > 99 * b_is_minus_dv, "cross(N, T) * w should run along +v");
}

/// Where world tiles sit. Neighbouring tiles share their border vertices
/// exactly, so the right grid layout makes many vertices of different tiles
/// coincide. Counts coinciding border vertices for each hex-grid hypothesis.
#[test]
#[ignore]
fn world_tile_grid_seams() {
    let game = game();
    let center = (111, 19);
    let mut tiles = Vec::new();
    for x in center.0 - 2..=center.0 + 2 {
        for z in center.1 - 2..=center.1 + 2 {
            if let Ok(a) = ModelAsset::load(&game, &format!("wd1/g{x:03}{z:02}")) {
                // Border vertices only: further than 80 from the tile centre.
                let border: Vec<[f32; 3]> = a
                    .wmb
                    .vertex_groups
                    .iter()
                    .flat_map(|g| &g.vertices)
                    .map(|v| v.position)
                    .filter(|p| (p[0] * p[0] + p[2] * p[2]).sqrt() > 80.0 && p[0].abs() < 160.0 && p[2].abs() < 160.0)
                    .collect();
                tiles.push(((x, z), border));
            }
        }
    }
    println!("{} tiles around g{}{}", tiles.len(), center.0, center.1);
    let h = 100.0 * 3f32.sqrt();
    let mut results = Vec::new();
    for sx in [150.0f32, -150.0] {
        for sz in [h, -h] {
            for shift in [h / 2.0, -h / 2.0] {
                let key = |p: [f32; 3], x: i32, z: i32| {
                    let ox = (x - center.0) as f32 * sx;
                    let oz = (z - center.1) as f32 * sz + if x % 2 != 0 { shift } else { 0.0 };
                    (((p[0] + ox) * 20.0).round() as i64, (p[1] * 20.0).round() as i64, ((p[2] + oz) * 20.0).round() as i64)
                };
                let mut owner: std::collections::HashMap<(i64, i64, i64), (i32, i32)> = Default::default();
                let mut shared = 0;
                for ((x, z), verts) in &tiles {
                    for &p in verts {
                        match owner.entry(key(p, *x, *z)) {
                            std::collections::hash_map::Entry::Occupied(e) if *e.get() != (*x, *z) => shared += 1,
                            std::collections::hash_map::Entry::Occupied(_) => {}
                            std::collections::hash_map::Entry::Vacant(e) => {
                                e.insert((*x, *z));
                            }
                        }
                    }
                }
                results.push((shared, format!("hex x{sx:+} z{sz:+.1} odd-col shift {shift:+.1}")));
            }
        }
    }
    results.sort_by(|a, b| b.0.cmp(&a.0));
    for (shared, name) in &results {
        println!("{shared:>8} shared border vertices  {name}");
    }
    // Measured: 15160 vs 14073 for the runner-up and ~1000 or fewer once z
    // runs the wrong way. na_viewer's `Grid::default` uses this layout.
    assert_eq!(results[0].1, "hex x+150 z+173.2 odd-col shift -86.6");
}
