// Ripples on the water around the camera: a grid of the water's rise and
// how fast it is rising (`ripple_state`), which waves spread over and die
// out on, stirred by whatever stands or moves in the water, and read by the
// water's shading (`ripple_slope` in model.wgsl). Two kinds of wave in each
// cell: ripples (x, y: the rise, how fast), quick and soon gone, and the
// swell (z, w), the water itself sloshing: faster, longer, lasting seconds,
// thrown back and forth between the banks. The water's surface rises and
// sinks by both (`waved` in model.wgsl).
//
// Where the water is, and how high, the water pass says (`ripple_level`,
// written as it shades: the highest water seen in a cell, 0 for none seen):
// only what crosses the surface stirs it, and where there is no water
// (the shore, a wall) the waves turn back as from a wall. The grid wraps
// around, as the grass's map does (grass_press.wgsl): a cell of the world
// keeps its place for as long as it is within reach, and one that comes
// into reach starts out still and with no water seen.
//
// Two steps a frame, each from one half of the state to the other, so that
// the frame always ends in the first.

struct Stir {
    // Where (x, its lowest point, z) and how far it reaches, in metres.
    at: vec4<f32>,
    // x: how hard it stirs the water (metres a second, a second); y: its
    // highest point; z: how hard it bobs in place, standing still (the
    // same); w: whose it is (see `ripple_probe`).
    push: vec4<f32>,
    // x: how hard it pushes the swell down (the same), y: how far that
    // reaches.
    swell: vec4<f32>,
};

struct Rippling {
    // The grid's first cell now (x, y: over x and z), and the frame
    // before's (the same on the second step: nothing comes into reach).
    origin: vec4<i32>,
    // x: seconds this step; y: how many stirs; z: a cell's size in metres;
    // w: how many cells to a side.
    step: vec4<f32>,
    // x: how fast ripples spread (m/s); y: how fast they die out (1/s);
    // z: the time in seconds; w: how fast the swell spreads.
    wave: vec4<f32>,
    // x: how fast the swell dies out.
    swells: vec4<f32>,
    stirs: array<Stir, 32>,
};

@group(0) @binding(0) var<uniform> rippling: Rippling;
@group(0) @binding(1) var<storage, read> ripple_was: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> ripple_now: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> ripple_level: array<atomic<u32>>;
// For each stir, the height of the water where it is (far below anything
// where none has been seen) and whose stir it is: read back, so that whoever
// stood in water is wet after.
@group(0) @binding(4) var<storage, read_write> ripple_found: array<vec2<f32>, 32>;

fn ripple_wrap(a: i32, n: i32) -> i32 {
    return ((a % n) + n) % n;
}

// How hard the water is pulled back to where it rests, each kind of wave
// (1/s², for each metre it is off): without it, what only ever pushed it
// down sank the whole stream about the player below its bed, and it was
// gone (2026-11-03).
const RIPPLE_SPRING: f32 = 4.0;
const SWELL_SPRING: f32 = 2.0;

// Where the water meets a rock or the bank it laps against it a little,
// all the time: how hard, ripples and swell (m/s, a second).
const LAP_RIPPLES: f32 = 0.6;
const LAP_SWELL: f32 = 0.12;

fn ripple_hash(c: vec2<i32>) -> f32 {
    var h = u32(c.x) * 73856093u ^ u32(c.y) * 19349663u;
    h = (h ^ (h >> 13u)) * 1274126177u;
    return f32(h & 0xffffu) / 65535.0;
}

// How a stir `far` from where it is pushes, of reach `reach`: down where it
// is and up about it, as much in all as down, so that it moves the water
// aside and takes none away.
fn ripple_push(far: f32, reach: f32) -> f32 {
    return (1.0 - smoothstep(0.0, reach, far)) - 0.25 * (1.0 - smoothstep(0.0, 2.0 * reach, far));
}

// A height of the water as the level grid holds it (see model.wgsl's
// `ripple_note`): 0 is no water.
fn ripple_height(level: u32) -> f32 {
    return f32(level) / 256.0 - 2000.0;
}

@compute @workgroup_size(8, 8)
fn ripple_step(@builtin(global_invocation_id) id: vec3<u32>) {
    let n = i32(rippling.step.w);
    let slot = vec2<i32>(id.xy);
    if slot.x >= n || slot.y >= n {
        return;
    }
    let index = u32(slot.y * n + slot.x);
    let origin = rippling.origin.xy;
    let cell = origin + vec2<i32>(ripple_wrap(slot.x - origin.x, n), ripple_wrap(slot.y - origin.y, n));
    let was = rippling.origin.zw + vec2<i32>(ripple_wrap(slot.x - rippling.origin.z, n), ripple_wrap(slot.y - rippling.origin.w, n));
    if any(cell != was) {
        atomicStore(&ripple_level[index], 0u);
        ripple_now[index] = vec4<f32>(0.0);
        return;
    }
    let level = atomicLoad(&ripple_level[index]);
    if level == 0u {
        ripple_now[index] = vec4<f32>(0.0);
        return;
    }
    var state = ripple_was[index];
    let h = state.xz;
    // The pull of the neighbours: none from beyond the grid or from where
    // there is no water (what reaches a shore turns back).
    var around = vec2<f32>(0.0);
    var walls = 0.0;
    for (var i = 0; i < 4; i++) {
        let d = select(vec2<i32>(select(-1, 1, i == 1), 0), vec2<i32>(0, select(-1, 1, i == 3)), i >= 2);
        let c = cell + d;
        var other = h;
        if all(c >= origin) && all(c < origin + vec2<i32>(n)) {
            let j = u32(ripple_wrap(c.y, n) * n + ripple_wrap(c.x, n));
            if atomicLoad(&ripple_level[j]) != 0u {
                other = ripple_was[j].xz;
            } else {
                walls += 1.0;
            }
        }
        around += other;
    }
    let dt = rippling.step.x;
    let size = rippling.step.z;
    let speeds = vec2<f32>(rippling.wave.x, rippling.wave.w);
    let pull = speeds * speeds * (around - 4.0 * h) / (size * size) * dt;
    state.y = (state.y + pull.x - RIPPLE_SPRING * h.x * dt) * exp(-rippling.wave.y * dt);
    state.w = (state.w + pull.y - SWELL_SPRING * h.y * dt) * exp(-rippling.swells.x * dt);
    // Lapping: ripples of their own at each cell of the edge, and a slow
    // swell along it, coming and going.
    if walls > 0.0 {
        let time = rippling.wave.z;
        let place = (vec2<f32>(cell) + 0.5) * rippling.step.z;
        let own = 6.2831853 * ripple_hash(cell);
        state.y += LAP_RIPPLES * sin(time * 4.7 + own) * dt;
        state.w += LAP_SWELL * (sin(time * 1.3 + dot(place, vec2<f32>(0.7, 0.9))) + 0.5 * sin(time * 2.1 + dot(place, vec2<f32>(-1.1, 0.4)))) * dt;
    }

    // Whatever crosses the surface here pushes it down, by how near it is.
    let surface = ripple_height(level);
    let at = (vec2<f32>(cell) + 0.5) * size;
    for (var i = 0; i < i32(rippling.step.y); i++) {
        let stir = rippling.stirs[i];
        if stir.at.y > surface + 0.15 || stir.push.y < surface - 0.05 {
            continue;
        }
        let far = distance(at, stir.at.xz);
        if stir.swell.y > 0.0 && far < 2.0 * stir.swell.y {
            state.w -= stir.swell.x * ripple_push(far, stir.swell.y) * dt;
        }
        if far >= 2.0 * stir.at.w {
            continue;
        }
        let near = ripple_push(far, stir.at.w);
        // Standing still, it bobs a little: the water rises and falls
        // about it.
        let bob = stir.push.z * sin(rippling.wave.z * 5.5 + stir.at.x * 3.1 + stir.at.z * 1.7);
        state.y -= (stir.push.x + bob) * near * dt;
    }
    state.x = clamp(h.x + state.y * dt, -0.25, 0.25);
    state.z = clamp(h.y + state.w * dt, -0.3, 0.3);
    ripple_now[index] = state;
}

@compute @workgroup_size(32)
fn ripple_probe(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= 32u {
        return;
    }
    var found = vec2<f32>(-1.0e9, 0.0);
    if i < u32(rippling.step.y) {
        let stir = rippling.stirs[i];
        let n = i32(rippling.step.w);
        let origin = rippling.origin.xy;
        let c = vec2<i32>(floor(stir.at.xz / rippling.step.z));
        if all(c >= origin) && all(c < origin + vec2<i32>(n)) {
            let level = atomicLoad(&ripple_level[u32(ripple_wrap(c.y, n) * n + ripple_wrap(c.x, n))]);
            if level != 0u {
                found.x = ripple_height(level);
            }
        }
        found.y = stir.push.w;
    }
    ripple_found[i] = found;
}
