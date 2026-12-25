// Rays into the still world (rt.rs, `World`), for the pass that works out
// each pixel's light before the lit pass (sun_mask.wgsl): how much of the
// sun's disc a place sees, and how open its near surroundings are.
//
// Prepended to frame.wgsl, shadow_common.wgsl and sun_mask.wgsl on a device
// that traces rays; rt_none.wgsl stands in for it on one that doesn't.

enable wgpu_ray_query;

// What stands still, and what bones bend (one thing, built anew as they
// move): two structures, so that the first needn't be made over for the
// second's sake.
@group(1) @binding(2) var ray_world: acceleration_structure;
@group(1) @binding(3) var ray_bent: acceleration_structure;
// The still world's colour table and its words (rt.rs): for cut-outs, which
// are in it as not opaque, where each is hole (ray_cut.wgsl).
@group(1) @binding(4) var<storage, read> still_colours: array<vec4<f32>>;
@group(1) @binding(5) var<storage, read> tri_colours: array<u32>;
// The rays towards the sun over frames (sun_rays_temporal.wgsl): for
// `fs_rays_temporal`, this frame's rays (7) and what it wrote the frame
// before (8); for `fs_blur`, what it wrote this frame (7).
@group(1) @binding(7) var rays_in: texture_2d<f32>;
@group(1) @binding(8) var rays_before: texture_2d<f32>;

// The share of the sun's disc the rays find clear from the pixel at `c`,
// over the frames (for `fs_blur`).
fn rays_clear_at(c: vec2<i32>) -> f32 {
    return textureLoad(rays_in, c, 0).x;
}

// How far a ray looks for what stands near a surface, in metres; and how
// much of the surroundings' light the most closed-in corner keeps.
const RAY_NEAR_REACH: f32 = 2.5;
const RAY_NEAR_FLOOR: f32 = 0.3;

// How far a ray from `origin` along `way` gets before it meets something:
// `reach` if nothing. `any`: any meeting will do, not the nearest.
fn ray_reach(origin: vec3<f32>, way: vec3<f32>, reach: f32, any: bool) -> f32 {
    // Towards the sun, the faces the shadow maps leave out are left out.
    // and so is what casts no shadow.
    return ray_reach_with(origin, way, reach, any, select(0u, 4u | u32(cascades.rays.x), any), select(0xffu, RAY_CASTS, any));
}

// `ray_reach`, with the ray's `flags` and `mask` given.
fn ray_reach_with(origin: vec3<f32>, way: vec3<f32>, reach: f32, any: bool, flags: u32, mask: u32) -> f32 {
    var query: ray_query;
    rayQueryInitialize(&query, ray_world, RayDesc(flags, mask, 0.0, reach, origin, way));
    // A cut-out stops the ray where its mask says it isn't hole.
    while rayQueryProceed(&query) {
        let candidate = rayQueryGetCandidateIntersection(&query);
        if candidate.kind == RAY_QUERY_INTERSECTION_TRIANGLE && cut_says(still_colours[candidate.instance_custom_data + candidate.geometry_index], candidate.primitive_index, candidate.barycentrics) == 1 {
            rayQueryConfirmIntersection(&query);
        }
    }
    let hit = rayQueryGetCommittedIntersection(&query);
    let still = select(reach, hit.t, hit.kind != RAY_QUERY_INTERSECTION_NONE);
    if any && still < reach {
        return still;
    }
    // And no further than that into what bends.
    var other: ray_query;
    rayQueryInitialize(&other, ray_bent, RayDesc(flags, mask, 0.0, still, origin, way));
    while rayQueryProceed(&other) {}
    let met = rayQueryGetCommittedIntersection(&other);
    return select(still, met.t, met.kind != RAY_QUERY_INTERSECTION_NONE);
}

// Two directions square to `n` and to each other.
fn ray_frame(n: vec3<f32>) -> mat2x3<f32> {
    let other = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(n.y) > 0.9);
    let a = normalize(cross(other, n));
    return mat2x3<f32>(a, cross(n, a));
}

// Where a ray from the surface at `here` starts: off it by more the
// further away it is, since that is how much less exactly its place is
// known from the depth buffer.
fn ray_start(here: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    return here + normal * (0.012 + 0.0025 * distance(frame.camera_pos.xyz, here));
}

// How much of the sun's disc the surface at `here` sees: `rays` rays, each
// to another spot of the disc by `phase` (an angle, and a share of the
// disc's radius).
fn ray_sun(here: vec3<f32>, normal: vec3<f32>, phase: vec2<f32>, rays: i32) -> f32 {
    let to_sun = normalize(frame.light_dir.xyz);
    let origin = ray_start(here, normal);
    let round = ray_frame(to_sun);
    // As wide a disc as the maps' filter takes the sun's to be.
    let wide = max(cascades.info.y, 0.002);
    var seen = 0.0;
    for (var i = 0; i < rays; i++) {
        let turn = phase.x + f32(i) * 2.399963;
        let out = sqrt(fract(phase.y + f32(i) * 0.618034)) * wide;
        let way = normalize(to_sun + (round[0] * cos(turn) + round[1] * sin(turn)) * out);
        // No further than SUN_RAY_REACH: beyond, the maps say (sun_mask.wgsl).
        seen += select(0.0, 1.0, ray_reach(origin, way, SUN_RAY_REACH, true) >= SUN_RAY_REACH);
    }
    return seen / f32(max(rays, 1));
}

// How open the surroundings of the surface at `here` are: `rays` rays over
// the half of the world it faces, more of them towards its normal, each
// counting for how far it gets within `RAY_NEAR_REACH`.
fn ray_near(here: vec3<f32>, normal: vec3<f32>, phase: vec2<f32>, rays: i32) -> f32 {
    let origin = ray_start(here, normal);
    let round = ray_frame(normal);
    var open = 0.0;
    for (var i = 0; i < rays; i++) {
        let turn = phase.x + 1.3 + f32(i) * 2.399963;
        let u = fract(phase.y + 0.37 + f32(i) * 0.618034);
        let side = sqrt(u);
        let way = normalize((round[0] * cos(turn) + round[1] * sin(turn)) * side + normal * sqrt(1.0 - u));
        // By the root of the distance: what is a hand's breadth off shades
        // much, what is a metre off little.
        open += sqrt(ray_reach(origin, way, RAY_NEAR_REACH, false) / RAY_NEAR_REACH);
    }
    // Never black: light comes round a corner too.
    return mix(RAY_NEAR_FLOOR, 1.0, open / f32(max(rays, 1)));
}

// Whether light `k` (`light_on`'s numbering) reaches the surface `s`: one
// ray towards a spot of the lamp's disc (`LAMP_RADIUS`), another each
// frame (`spread_point`, from `start`; `j`: which of the frame's lamp
// rays this is). Over the frames (sun_rays_temporal.wgsl) and the pixels
// about (`fs_blur`) that is the soft edge of the lamp's shadow.
fn ray_lamp(k: i32, s: Surface, start: vec4<f32>, j: i32) -> f32 {
    let origin = ray_start(s.here, s.normal);
    let at = light_place(k);
    let to = at - origin;
    let far = length(to);
    let stop = light_ray_stop(far);
    if stop <= 0.05 {
        return 1.0;
    }
    let u = spread_point(frame.counter.x * 4.0 + f32(j), start);
    let round = ray_frame(to / far);
    let turn = u.x * 6.2831853;
    let out = sqrt(u.y) * LAMP_RADIUS;
    let way = normalize(to + (round[0] * cos(turn) + round[1] * sin(turn)) * out);
    // No face left out, as the lamps' maps leave none out: a lamp lights
    // from any side, and an open hull's skin met from inside is a wall.
    return select(0.0, 1.0, ray_reach_with(origin, way, stop, true, 4u, RAY_CASTS) >= stop);
}
