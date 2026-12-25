// The ground made wet by whoever walked out of the water (footprints),
// drying: a map around the camera, which wraps as the grass's does
// (grass_press.wgsl). Each cell holds how wet the ground there is (x, 0 to
// 1) and at what height whatever wetted it stood (y). The first two
// entries are where the map is (written from the CPU): its first cell (x,
// z), then a cell's size in metres and how many cells to a side; the lit
// pass reads it (`ground_wet` in model.wgsl).

struct Footprint {
    // Where (x, y, z) and how far it reaches, in metres.
    at: vec4<f32>,
    // x: how wet it makes the ground, 0 to 1.
    wet: vec4<f32>,
};

struct Drying {
    // The map's first cell now (x, y: over x and z), and the frame
    // before's.
    origin: vec4<i32>,
    // x: seconds since the frame before; y: how many footprints; z: a
    // cell's size; w: how many cells to a side.
    step: vec4<f32>,
    prints: array<Footprint, 32>,
};

@group(0) @binding(0) var<uniform> drying: Drying;
@group(0) @binding(1) var<storage, read_write> wet_cells: array<vec2<f32>>;

// How long the ground takes to dry, in seconds (to a third of the way).
const WET_DRIES: f32 = 25.0;

fn wet_wrap(a: i32, n: i32) -> i32 {
    return ((a % n) + n) % n;
}

@compute @workgroup_size(8, 8)
fn wet_step(@builtin(global_invocation_id) id: vec3<u32>) {
    let n = i32(drying.step.w);
    let slot = vec2<i32>(id.xy);
    if slot.x >= n || slot.y >= n {
        return;
    }
    let index = 2u + u32(slot.y * n + slot.x);
    let cell = drying.origin.xy + vec2<i32>(wet_wrap(slot.x - drying.origin.x, n), wet_wrap(slot.y - drying.origin.y, n));
    let was = drying.origin.zw + vec2<i32>(wet_wrap(slot.x - drying.origin.z, n), wet_wrap(slot.y - drying.origin.w, n));
    var v = select(vec2<f32>(0.0), wet_cells[index], all(cell == was));
    v.x *= exp(-drying.step.x / WET_DRIES);
    let at = (vec2<f32>(cell) + 0.5) * drying.step.z;
    for (var i = 0; i < i32(drying.step.y); i++) {
        let print = drying.prints[i];
        let wet = print.wet.x * (1.0 - smoothstep(0.5 * print.at.w, print.at.w, distance(at, print.at.xz)));
        if wet > v.x {
            v = vec2<f32>(wet, print.at.y);
        }
    }
    wet_cells[index] = v;
}
