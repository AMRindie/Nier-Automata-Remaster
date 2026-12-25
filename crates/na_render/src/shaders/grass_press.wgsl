// What has bent the grass, kept from frame to frame: a map of the ground
// around the camera (`press_grass` brings it up to this frame), which the
// blades read (`pressed_at` in grass_blades.wgsl).
//
// A cell of the map holds which way the blades there lean (x, y: over the
// ground's x and z, a share of a blade's height), how far they are pressed
// down (z, 0 to 1), and at what height whatever bent them was (w): blades
// on a bridge over someone aren't bent by them. The map wraps around: a
// cell of the world keeps its place in it for as long as it is within
// reach, and a place that comes into reach starts out unbent. The second
// half of the buffer is the map as it was the frame before, for the
// blades' motion.

struct Stamp {
    // Where (x, y, z) and how far it reaches, in metres.
    at: vec4<f32>,
    // Which way it sweeps the blades (x, y: over x and z), how hard it
    // pushes them away from where it is, and how far it presses them down.
    push: vec4<f32>,
    // x: a ring this wide, `at.w` out from where it is (a blast spreading
    // out), instead of everything within reach.
    ring: vec4<f32>,
};

struct Pressing {
    // The map's first cell now (x, y: over x and z), and the frame
    // before's.
    origin: vec4<i32>,
    // x: seconds since the frame before; y: how many stamps; z: a cell's
    // size in metres; w: how many cells to a side.
    step: vec4<f32>,
    stamps: array<Stamp, 64>,
};

@group(0) @binding(0) var<uniform> pressing: Pressing;
@group(0) @binding(1) var<storage, read_write> pressed_grass: array<vec4<f32>>;

fn press_wrap(a: i32, n: i32) -> i32 {
    return ((a % n) + n) % n;
}

// How long the grass takes to rise again, and to lean back (seconds, to
// two thirds of the way), and to give way to what presses it.
const PRESS_RISES: f32 = 0.45;
const PRESS_STRAIGHTENS: f32 = 0.35;
const PRESS_YIELDS: f32 = 0.08;

@compute @workgroup_size(8, 8)
fn press_grass(@builtin(global_invocation_id) id: vec3<u32>) {
    let n = i32(pressing.step.w);
    let slot = vec2<i32>(id.xy);
    if slot.x >= n || slot.y >= n {
        return;
    }
    let index = u32(slot.y * n + slot.x);
    let cell = pressing.origin.xy + vec2<i32>(press_wrap(slot.x - pressing.origin.x, n), press_wrap(slot.y - pressing.origin.y, n));
    let was = pressing.origin.zw + vec2<i32>(press_wrap(slot.x - pressing.origin.z, n), press_wrap(slot.y - pressing.origin.w, n));
    var v = select(vec4<f32>(0.0), pressed_grass[index], all(cell == was));
    pressed_grass[u32(n * n) + index] = v;

    let dt = pressing.step.x;
    let held = v;
    v.x *= exp(-dt / PRESS_STRAIGHTENS);
    v.y *= exp(-dt / PRESS_STRAIGHTENS);
    v.z *= exp(-dt / PRESS_RISES);

    // This frame's: the strongest lean and press of any stamp.
    let at = (vec2<f32>(cell) + 0.5) * pressing.step.z;
    var shove = vec2<f32>(0.0);
    var press = 0.0;
    var strongest = 0.0;
    var height = v.w;
    for (var i = 0; i < i32(pressing.step.y); i++) {
        let stamp = pressing.stamps[i];
        let off = at - stamp.at.xz;
        let far = length(off);
        var weight = 0.0;
        if stamp.ring.x > 0.0 {
            weight = 1.0 - smoothstep(0.0, stamp.ring.x, abs(far - stamp.at.w));
        } else {
            // Squared, so that it comes on slowly from the outside in.
            let reach = 1.0 - smoothstep(0.0, stamp.at.w, far);
            weight = reach * reach;
        }
        if weight <= 0.0 {
            continue;
        }
        let lean = (off / max(far, 0.25) * stamp.push.z + stamp.push.xy) * weight;
        let down = stamp.push.w * weight;
        if dot(lean, lean) > dot(shove, shove) {
            shove = lean;
        }
        press = max(press, down);
        let strength = max(length(lean), down);
        if strength > strongest {
            strongest = strength;
            height = stamp.at.y;
        }
    }
    // What is pressed harder than it was comes down to it from where it
    // was, not from where it would have risen to: under someone standing
    // still the grass stays as far down as they press it.
    let give = 1.0 - exp(-dt / PRESS_YIELDS);
    if dot(shove, shove) > dot(v.xy, v.xy) {
        v.x = mix(held.x, shove.x, give);
        v.y = mix(held.y, shove.y, give);
    }
    if press > v.z {
        v.z = mix(held.z, press, give);
    }
    if strongest > 0.01 && strongest >= 0.5 * max(length(v.xy), v.z) {
        v.w = height;
    }
    pressed_grass[index] = v;
}
