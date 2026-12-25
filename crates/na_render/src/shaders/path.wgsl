
// Path-traced global illumination (the GI type "PATH TRACED"): the light in
// the shade of every pixel's surface, as `screen_trace` (ddgi_update.wgsl)
// finds it, but followed further. From each pixel's surface a path goes on
// from whatever it meets, up to as many bounces as asked (`screen.path.x`),
// each next way cosine-weighted; every surface met is lit by the sun (where
// a ray towards it gets out) and by the lamps of the place (the next event
// estimate), and gives back its own colour with its albedo map's pattern in
// it (rt_reflect.wgsl), as much as it says and no more; a path that leaves
// the world brings the sky's light. After the first bounce a path goes on
// by Russian roulette, as likely as it still carries light, what it carries
// raised to make up for those that stop: no probes stand in for what lies
// beyond (they did until 2026-11-03).
// Kept over frames and filtered as `screen_trace`'s is (screen_gi.wgsl), or
// handed over raw to DLSS Ray Reconstruction where it denoises. Prepended:
// rt_reflect.wgsl (the ray world and the maps, group 3) and what it needs;
// screen_gi.wgsl.

// What a path's ray met: whether anything, and whether the inside of
// something; how far; its colour; and the way it faces (0 where unknown).
struct PathHit {
    met: bool,
    inside: bool,
    t: f32,
    colour: vec3<f32>,
    facing: vec3<f32>,
    // What its colour is times to be the light it gives off (what glows).
    glow: f32,
};

fn path_hit(origin: vec3<f32>, way: vec3<f32>, reach: f32, seed: u32) -> PathHit {
    var query: ray_query;
    rayQueryInitialize(&query, ray_world, RayDesc(0u, 0xffu, 0.02, reach, origin, way));
    while rayQueryProceed(&query) {
        let candidate = rayQueryGetCandidateIntersection(&query);
        if candidate.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit_stops(still_colours[candidate.instance_custom_data + candidate.geometry_index], candidate.primitive_index, candidate.barycentrics, seed) {
            rayQueryConfirmIntersection(&query);
        }
    }
    let hit = rayQueryGetCommittedIntersection(&query);
    var found = PathHit(false, false, reach, vec3<f32>(0.0), vec3<f32>(0.0), 0.0);
    if hit.kind != RAY_QUERY_INTERSECTION_NONE {
        let geometry = hit.instance_custom_data + hit.geometry_index;
        let entry = still_colours[geometry];
        let c = hit_colour(entry, hit.primitive_index);
        // (The game's front faces are what the ray tracer calls back faces.)
        found = PathHit(
            true,
            hit.front_face && c.w > 0.5,
            hit.t,
            c.rgb * hit_pattern(geometry, hit.primitive_index, hit.barycentrics, hit.t * 0.05),
            hit_way(entry, hit.primitive_index, hit.object_to_world),
            hit_emission(geometry),
        );
    }
    var other: ray_query;
    rayQueryInitialize(&other, ray_bent, RayDesc(0u, 0xffu, 0.02, found.t, origin, way));
    while rayQueryProceed(&other) {}
    let bent = rayQueryGetCommittedIntersection(&other);
    if bent.kind != RAY_QUERY_INTERSECTION_NONE {
        let c = hit_colour(bent_colours[bent.instance_custom_data + bent.geometry_index], bent.primitive_index);
        found = PathHit(true, bent.front_face && c.w > 0.5, bent.t, c.rgb, vec3<f32>(0.0), 0.0);
    }
    return found;
}

// The sun's light on a surface at `p` facing `n`, met `t` along a ray going
// `way`: where a ray towards the sun gets out.
fn path_sun(p: vec3<f32>, n: vec3<f32>, way: vec3<f32>, t: f32, seed: u32) -> vec3<f32> {
    let to_sun = normalize(frame.light_dir.xyz);
    let cos_sun = dot(n, to_sun);
    if cos_sun <= 0.0 || max(frame.light.r, max(frame.light.g, frame.light.b)) <= 0.0 {
        return vec3<f32>(0.0);
    }
    var shadow: ray_query;
    rayQueryInitialize(&shadow, ray_world, RayDesc(4u, RAY_CASTS, 0.0, 2000.0, p + n * (0.02 + 0.002 * t) - way * 0.02, to_sun));
    while rayQueryProceed(&shadow) {
        let candidate = rayQueryGetCandidateIntersection(&shadow);
        if candidate.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit_stops(still_colours[candidate.instance_custom_data + candidate.geometry_index], candidate.primitive_index, candidate.barycentrics, seed ^ 0x9e3779b9u) {
            rayQueryConfirmIntersection(&shadow);
        }
    }
    if rayQueryGetCommittedIntersection(&shadow).kind != RAY_QUERY_INTERSECTION_NONE {
        return vec3<f32>(0.0);
    }
    return frame.light.rgb * cos_sun;
}

// The sky's light coming from `way`: as `sky_radiance` in ddgi_update.wgsl.
fn path_sky(way: vec3<f32>) -> vec3<f32> {
    if frame.ambient_on.z > 0.0 {
        return cube_light(way, 2.0) * frame.ambient_on.z / PI;
    }
    return ambient_light(way) / PI;
}

// A way over the half of the world `n` faces, cosine-weighted, for `u`
// (0 to 1 each).
fn cosine_way(n: vec3<f32>, u: vec2<f32>) -> vec3<f32> {
    let other = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(n.y) > 0.9);
    let side_a = normalize(cross(other, n));
    let side_b = cross(n, side_a);
    let turn = u.x * 6.2831853;
    let out = sqrt(u.y);
    return normalize((side_a * cos(turn) + side_b * sin(turn)) * out + n * sqrt(max(1.0 - u.y, 0.0)));
}

@compute @workgroup_size(8, 8)
fn screen_path(@builtin(global_invocation_id) id: vec3<u32>) {
    let half = textureDimensions(kept);
    if id.x >= half.x || id.y >= half.y {
        return;
    }
    let full = vec2<i32>(textureDimensions(screen_depth));
    let size = vec2<f32>(full);
    let number = u32(screen.params.x);
    let coord = screen_pixel(id.xy, full);
    let depth = textureLoad(screen_depth, coord, 0);
    if depth <= 0.0 {
        textureStore(keeping, id.xy, vec4<f32>(0.0, 0.0, 0.0, SCREEN_NONE));
        textureStore(keeping_moments, id.xy, vec4<f32>(0.0));
        textureStore(planes_out, id.xy, vec4<f32>(0.0));
        return;
    }
    let here = screen_world(coord, depth, size);
    let normal = screen_normal(coord, depth, here, size);
    let far = distance(here, frame.camera_pos.xyz);
    find_cubes(here);
    // The first ray as `screen_trace`'s: the pixel's own place in an R2
    // sequence, a step on each frame. The bounces after it by dice.
    let seed = hit_hash(id.x * 1973u + id.y * 9277u);
    let start = vec2<f32>(f32(seed & 0xffffu), f32(hit_hash(seed) & 0xffffu)) / 65535.0;
    var way = cosine_way(normal, fract(start + f32(number % 4096u) * vec2<f32>(0.7548777, 0.5698403)));
    var origin = here + normal * (0.02 + 0.002 * far);
    // The probes' light here: what a path whose first ray met the inside
    // of something takes instead, and what a pixel with nothing kept
    // starts from.
    let probed = ddgi_ambient(here, normal, normalize(frame.camera_pos.xyz - here));
    let prior = mix(ambient_light(normal), probed.rgb, probed.w);
    let bounces = u32(screen.path.x);
    // How much of the light a surface met carries on: what each gives back
    // (never all of it, its hue kept), all of it multiplied up.
    var carried = vec3<f32>(1.0);
    var light = vec3<f32>(0.0);
    var lost = false;
    var dice = hit_hash(seed ^ (number * 0x5bd1e995u));
    for (var bounce = 0u; bounce < bounces; bounce++) {
        let hit = path_hit(origin, way, screen.params.w, dice);
        if !hit.met {
            light += carried * path_sky(way);
            break;
        }
        if hit.inside {
            lost = bounce == 0u;
            break;
        }
        // What glows gives its light off, and goes on no further.
        if hit.glow > 0.0 {
            light += carried * hit.colour * hit.glow;
            break;
        }
        let p = origin + way * hit.t;
        var n = -way;
        if dot(hit.facing, hit.facing) > 0.5 {
            n = select(-hit.facing, hit.facing, dot(hit.facing, way) < 0.0);
        }
        let strongest = max(hit.colour.r, max(hit.colour.g, hit.colour.b));
        let albedo = hit.colour * min(screen.path.y, 0.95 / max(strongest, 1e-4));
        let arriving = lamp_light(p, n) + path_sun(p, n, way, hit.t, dice);
        light += carried * albedo / PI * arriving;
        // Sent on cosine-weighted, the next ray's light counts its
        // surface's colour times.
        carried *= albedo;
        dice = hit_hash(dice + 0x68bc21ebu);
        // Past the first bounce, on as likely as it still carries light.
        if bounce >= 1u {
            let go_on = clamp(max(carried.r, max(carried.g, carried.b)), 0.05, 0.95);
            if f32(dice & 0xffffu) / 65535.0 >= go_on {
                break;
            }
            carried /= go_on;
            dice = hit_hash(dice ^ 0x7f4a7c15u);
        }
        let u = vec2<f32>(f32(dice & 0xffffu), f32(hit_hash(dice ^ 0x2545f491u) & 0xffffu)) / 65535.0;
        origin = p + n * (0.02 + 0.002 * hit.t);
        way = cosine_way(n, u);
    }
    keep_light(id.xy, here, normal, far, select(light * PI, prior, lost), prior);
}
