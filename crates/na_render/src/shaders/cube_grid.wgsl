// Which of the place's cube maps can be the nearest two anywhere in each
// cell of a grid about the eye (`find_cubes` in frame.wgsl reads it): so
// that a pixel weighs those few, not all of them. Built again when the eye
// has gone on a few cells or the cube maps changed (renderer.rs).

struct Cube {
    x: vec4<f32>,
    y: vec4<f32>,
    z: vec4<f32>,
    half: vec4<f32>,
};
struct Cubes {
    count: vec4<f32>,
    // xyz: the grid's lowest corner in the world; w: a cell's width.
    grid: vec4<f32>,
    all: array<Cube, 128>,
};
@group(0) @binding(0) var<uniform> cubes: Cubes;
// Per cell, up to eight cube maps' numbers a byte each, lowest first, 255
// after the last; `CUBE_GRID_FULL` in the first byte where more than eight
// can be the nearest two.
@group(0) @binding(1) var<storage, read_write> grid: array<vec2<u32>>;

const GRID: vec3<u32> = vec3<u32>(128u, 32u, 128u);
const CUBE_GRID_FULL: u32 = 254u;

// How far `p` is from the cube's box, in the box's own measure, and how much
// further that can be anywhere within `r` metres of `p`.
fn reach(cube: Cube, p: vec3<f32>, r: f32) -> vec2<f32> {
    let here = vec4<f32>(p, 1.0);
    let q = vec3<f32>(dot(cube.x, here), dot(cube.y, here), dot(cube.z, here));
    let outside = q - clamp(q, -cube.half.xyz, cube.half.xyz);
    // The most the matrix stretches a metre.
    let stretch = sqrt(dot(cube.x.xyz, cube.x.xyz) + dot(cube.y.xyz, cube.y.xyz) + dot(cube.z.xyz, cube.z.xyz));
    return vec2<f32>(length(outside), stretch * r);
}

@compute @workgroup_size(4, 4, 4)
fn build(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id >= GRID) {
        return;
    }
    let cell = cubes.grid.w;
    let centre = cubes.grid.xyz + (vec3<f32>(id) + 0.5) * cell;
    let r = 0.8660254 * cell;
    let count = min(i32(cubes.count.x), 128);
    // The two least of how far each box can be at most from the cell.
    var most = vec2<f32>(1e30);
    for (var i = 0; i < count; i++) {
        let d = reach(cubes.all[i], centre, r);
        let far = d.x + d.y;
        if far < most.x {
            most = vec2<f32>(far, most.x);
        } else if far < most.y {
            most.y = far;
        }
    }
    // Every box that can be as near as the second of those somewhere in
    // the cell can be one of the nearest two there.
    var packed = vec2<u32>(0xffffffffu);
    var n = 0u;
    for (var i = 0; i < count; i++) {
        let d = reach(cubes.all[i], centre, r);
        // (With a little to spare for rounding.)
        if d.x - d.y > most.y * 1.0001 + 1e-3 {
            continue;
        }
        if n == 8u {
            packed = vec2<u32>(0xffffff00u | CUBE_GRID_FULL, 0xffffffffu);
            break;
        }
        let shift = (n % 4u) * 8u;
        let byte = u32(i) << shift;
        let mask = ~(0xffu << shift);
        if n < 4u {
            packed.x = (packed.x & mask) | byte;
        } else {
            packed.y = (packed.y & mask) | byte;
        }
        n++;
    }
    grid[id.x + GRID.x * (id.y + GRID.y * id.z)] = packed;
}
