// Reflections by rays: what a surface mirrors, from what a ray sent the
// mirrored way meets in the ray world (rt.rs, `World::hit_bind`). Prepended
// to the lit pass's shader (model.wgsl) on a device that traces rays and
// reads texture arrays, for the pipelines used while reflections by rays
// are asked for; rt_reflect_none.wgsl stands in for it otherwise. Needs
// frame.wgsl, atmosphere.wgsl, ddgi_lit.wgsl and ray_cut.wgsl beside it.
//
// What a ray meets is lit as the light probes' rays light what they meet
// (ddgi_update.wgsl, `shade_ray`): the sun where a second ray reaches it,
// the lamps of the place, and the light in the shade as the probes have it
// there (or the frame's ambient light); and it shows its own colour, the
// triangle's (rt.rs), times the pattern of its albedo map where it was met.

enable wgpu_ray_query;

@group(3) @binding(0) var ray_world: acceleration_structure;
@group(3) @binding(1) var ray_bent: acceleration_structure;
@group(3) @binding(2) var<storage, read> still_colours: array<vec4<f32>>;
@group(3) @binding(3) var<storage, read> bent_colours: array<vec4<f32>>;
@group(3) @binding(4) var<storage, read> tri_colours: array<u32>;
// Beside each still geometry's colour: where its triangles' uvs are in
// `tri_colours` (plus one; 0: none), which of `hit_maps` is its albedo map
// (plus one; 0: none), its light given off, and its tiled uvs to a metre
// (a float's bits; 0: not known).
@group(3) @binding(5) var<storage, read> hit_surfaces: array<vec4<u32>>;
// The albedo maps themselves, as the GPU holds them (rt.rs, `HIT_MAPS`).
@group(3) @binding(6) var hit_maps: binding_array<texture_2d<f32>, 1024>;
@group(3) @binding(7) var hit_sampler: sampler;

fn hit_hash(x: u32) -> u32 {
    var h = x * 747796405u + 2891336453u;
    h = ((h >> ((h >> 28u) + 4u)) ^ h) * 277803737u;
    return (h >> 22u) ^ h;
}

// The colour of triangle `primitive` of a geometry whose colour is `c`, and
// whether the geometry is solid (its back its inside): as `met_colour` in
// ddgi_update.wgsl.
fn hit_colour(c: vec4<f32>, primitive: u32) -> vec4<f32> {
    let bits = bitcast<u32>(c.w);
    let solid = f32(bits & 1u);
    let first = bits >> 1u;
    if first == 0u {
        return vec4<f32>(c.rgb, solid);
    }
    let packed = unpack4x8unorm(tri_colours[first - 1u + primitive * 2u]).rgb;
    return vec4<f32>(packed * packed, solid);
}

// Whether a cut-out stops the ray: as `stopped_by` in ddgi_update.wgsl.
fn hit_stops(c: vec4<f32>, primitive: u32, bary: vec2<f32>, seed: u32) -> bool {
    let said = cut_says(c, primitive, bary);
    if said >= 0 {
        return said == 1;
    }
    let first = bitcast<u32>(c.w) >> 1u;
    if first == 0u {
        return true;
    }
    let coverage = unpack4x8unorm(tri_colours[first - 1u + primitive * 2u]).w;
    return f32(hit_hash(seed ^ (primitive * 2654435761u)) & 0xffffu) / 65535.0 < coverage;
}

// The way the triangle faces in the world; 0 where that isn't known.
fn hit_way(c: vec4<f32>, primitive: u32, to_world: mat4x3<f32>) -> vec3<f32> {
    let first = bitcast<u32>(c.w) >> 1u;
    if first == 0u {
        return vec3<f32>(0.0);
    }
    let packed = tri_colours[first - 1u + primitive * 2u + 1u];
    if packed == 0u {
        return vec3<f32>(0.0);
    }
    let way = (to_world * vec4<f32>(unpack4x8snorm(packed).xyz, 0.0)).xyz;
    return way * inverseSqrt(max(dot(way, way), 1e-12));
}

// The pattern of geometry `geometry`'s albedo map where triangle `primitive`
// is met at `bary`, by a ray whose footprint there is `footprint` metres
// across: the map there over the map at the triangle's middle at the mip
// of at most 32 texels a side, which the triangle's colour was taken from
// (model.rs, `RayPaint`). 1 where there is no map.
fn hit_pattern(geometry: u32, primitive: u32, bary: vec2<f32>, footprint: f32) -> vec3<f32> {
    if geometry >= arrayLength(&hit_surfaces) {
        return vec3<f32>(1.0);
    }
    let surface = hit_surfaces[geometry];
    if surface.x == 0u || surface.y == 0u {
        return vec3<f32>(1.0);
    }
    let at = surface.x - 1u + primitive * 3u;
    let a = unpack2x16float(tri_colours[at]);
    let b = unpack2x16float(tri_colours[at + 1u]);
    let c = unpack2x16float(tri_colours[at + 2u]);
    let uv = a * (1.0 - bary.x - bary.y) + b * bary.x + c * bary.y;
    let middle = (a + b + c) / 3.0;
    let map = surface.y - 1u;
    let dims = vec2<f32>(textureDimensions(hit_maps[map]));
    // (A streamed map's sides are of the mips the GPU holds: the mips are
    // counted from those, as the sampler counts them.)
    let coarse = max(log2(max(min(dims.x, dims.y), 1.0)) - 5.0, 0.0);
    let density = bitcast<f32>(surface.w);
    var level = max(coarse - 3.0, 0.0);
    if density > 0.0 {
        level = log2(max(footprint * density * max(dims.x, dims.y), 1e-6));
    }
    level = clamp(level, 0.0, coarse);
    let fine = textureSampleLevel(hit_maps[map], hit_sampler, uv, level).rgb;
    let whole = textureSampleLevel(hit_maps[map], hit_sampler, middle, coarse).rgb;
    return clamp(fine / max(whole, vec3<f32>(0.02)), vec3<f32>(0.0), vec3<f32>(4.0));
}

// The light, other than the sun's, on a surface at `p` facing `n`: the
// probes' where they reach, the frame's ambient light beyond.
fn hit_ambient(p: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let given = ambient_light(n);
    let probed = ddgi_ambient(p, n, n);
    return mix(given, probed.rgb, probed.w);
}

// How much the colour of geometry `geometry` is multiplied by to be the light
// it gives off (what glows: rt.rs puts it beside its surface); 0 for most.
fn hit_emission(geometry: u32) -> f32 {
    if geometry >= arrayLength(&hit_surfaces) {
        return 0.0;
    }
    return bitcast<f32>(hit_surfaces[geometry].z);
}

// The sky's light coming from `way` (radiance): the place's cube maps', as
// the game has them, or our sky's.
fn hit_sky(way: vec3<f32>) -> vec3<f32> {
    if frame.ambient_on.z > 0.0 {
        return cube_light(way, 2.0) * frame.ambient_on.z / PI;
    }
    return ambient_light(way) / PI;
}

// A way over the half of the world `n` faces, cosine-weighted, for `u` (0 to
// 1 each).
fn hit_cosine(n: vec3<f32>, u: vec2<f32>) -> vec3<f32> {
    let other = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(n.y) > 0.9);
    let side_a = normalize(cross(other, n));
    let side_b = cross(n, side_a);
    let turn = u.x * 6.2831853;
    let out = sqrt(u.y);
    return normalize((side_a * cos(turn) + side_b * sin(turn)) * out + n * sqrt(max(1.0 - u.y, 0.0)));
}

// The light falling on a surface at `p` facing `n` from all about it but the
// sun and the lamps, by one ray the path goes on with (path tracing, in
// place of the probes' guess at what a reflection meets): what that ray meets
// lit by the sun and the lamps, or the sky. Irradiance: pi times what the
// cosine-weighted ray brings.
fn hit_bounce(p: vec3<f32>, n: vec3<f32>, seed: u32) -> vec3<f32> {
    let u = vec2<f32>(f32(hit_hash(seed) & 0xffffu), f32(hit_hash(seed ^ 0x2545f491u) & 0xffffu)) / 65535.0;
    let way = hit_cosine(n, u);
    let origin = p + n * 0.03;
    var query: ray_query;
    rayQueryInitialize(&query, ray_world, RayDesc(0u, 0xffu, 0.02, 500.0, origin, way));
    while rayQueryProceed(&query) {
        let candidate = rayQueryGetCandidateIntersection(&query);
        if candidate.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit_stops(still_colours[candidate.instance_custom_data + candidate.geometry_index], candidate.primitive_index, candidate.barycentrics, seed ^ 0x51ed27u) {
            rayQueryConfirmIntersection(&query);
        }
    }
    let hit = rayQueryGetCommittedIntersection(&query);
    var t = 500.0;
    var colour = vec3<f32>(0.0);
    var glow = 0.0;
    var facing = vec3<f32>(0.0);
    var met = false;
    var inside = false;
    if hit.kind != RAY_QUERY_INTERSECTION_NONE {
        let geometry = hit.instance_custom_data + hit.geometry_index;
        let entry = still_colours[geometry];
        let c = hit_colour(entry, hit.primitive_index);
        t = hit.t;
        // (Light bounced on a path: the map's coarser mips do.)
        colour = c.rgb * hit_pattern(geometry, hit.primitive_index, hit.barycentrics, hit.t * 0.05);
        glow = hit_emission(geometry);
        facing = hit_way(entry, hit.primitive_index, hit.object_to_world);
        met = true;
        inside = hit.front_face && c.w > 0.5;
    }
    var other: ray_query;
    rayQueryInitialize(&other, ray_bent, RayDesc(0u, 0xffu, 0.02, t, origin, way));
    while rayQueryProceed(&other) {}
    let bent = rayQueryGetCommittedIntersection(&other);
    if bent.kind != RAY_QUERY_INTERSECTION_NONE {
        let c = hit_colour(bent_colours[bent.instance_custom_data + bent.geometry_index], bent.primitive_index);
        t = bent.t;
        colour = c.rgb;
        glow = 0.0;
        facing = vec3<f32>(0.0);
        met = true;
        inside = bent.front_face && c.w > 0.5;
    }
    if !met {
        return hit_sky(way) * PI;
    }
    if inside {
        return vec3<f32>(0.0);
    }
    let at = origin + way * t;
    var m = -way;
    if dot(facing, facing) > 0.5 {
        m = select(-facing, facing, dot(facing, way) < 0.0);
    }
    var light = lamp_light(at, m);
    let to_sun = normalize(frame.light_dir.xyz);
    let cos_sun = dot(m, to_sun);
    if cos_sun > 0.0 && max(frame.light.r, max(frame.light.g, frame.light.b)) > 0.0 {
        var shadow: ray_query;
        rayQueryInitialize(&shadow, ray_world, RayDesc(4u, RAY_CASTS, 0.0, 2000.0, at + m * (0.02 + 0.002 * t) - way * 0.02, to_sun));
        while rayQueryProceed(&shadow) {
            let candidate = rayQueryGetCandidateIntersection(&shadow);
            if candidate.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit_stops(still_colours[candidate.instance_custom_data + candidate.geometry_index], candidate.primitive_index, candidate.barycentrics, seed ^ 0x9e3779b9u) {
                rayQueryConfirmIntersection(&shadow);
            }
        }
        if rayQueryGetCommittedIntersection(&shadow).kind == RAY_QUERY_INTERSECTION_NONE {
            light += frame.light.rgb * cos_sun;
        }
    }
    let strongest = max(colour.r, max(colour.g, colour.b));
    return (colour * min(1.0, 0.95 / max(strongest, 1e-4)) / PI * light + colour * glow) * PI;
}

// What a surface at `p` mirrors along `way`, no further than `reach`
// metres: the light from what a ray that way meets (rgb, radiance), and w 1;
// or w 0 where it met nothing, or the inside of something, and what the
// surface mirrors is left as it was (the sky, the place's cube maps).
// `seed`: the ray's dice, for cut-outs with no mask.
fn traced_reflection(p: vec3<f32>, way: vec3<f32>, reach: f32, seed: u32) -> vec4<f32> {
    var query: ray_query;
    rayQueryInitialize(&query, ray_world, RayDesc(0u, 0xffu, 0.0, reach, p, way));
    while rayQueryProceed(&query) {
        let candidate = rayQueryGetCandidateIntersection(&query);
        if candidate.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit_stops(still_colours[candidate.instance_custom_data + candidate.geometry_index], candidate.primitive_index, candidate.barycentrics, seed) {
            rayQueryConfirmIntersection(&query);
        }
    }
    let hit = rayQueryGetCommittedIntersection(&query);
    var t = reach;
    var colour = vec3<f32>(0.0);
    var met = false;
    // The game's front faces are what the ray tracer calls back faces.
    var inside = false;
    var facing = vec3<f32>(0.0);
    var glow = 0.0;
    if hit.kind != RAY_QUERY_INTERSECTION_NONE {
        t = hit.t;
        let geometry = hit.instance_custom_data + hit.geometry_index;
        let entry = still_colours[geometry];
        let c = hit_colour(entry, hit.primitive_index);
        facing = hit_way(entry, hit.primitive_index, hit.object_to_world);
        // The ray's footprint there: a pixel's width over the way from the
        // eye to the mirror and on to what it met.
        let footprint = (distance(p, frame.camera_pos.xyz) + hit.t) * frame.reflect.w;
        colour = c.rgb * hit_pattern(geometry, hit.primitive_index, hit.barycentrics, footprint);
        glow = hit_emission(geometry);
        met = true;
        inside = hit.front_face && c.w > 0.5;
    }
    var other: ray_query;
    rayQueryInitialize(&other, ray_bent, RayDesc(0u, 0xffu, 0.0, t, p, way));
    while rayQueryProceed(&other) {}
    let bent = rayQueryGetCommittedIntersection(&other);
    if bent.kind != RAY_QUERY_INTERSECTION_NONE {
        t = bent.t;
        let c = hit_colour(bent_colours[bent.instance_custom_data + bent.geometry_index], bent.primitive_index);
        facing = vec3<f32>(0.0);
        colour = c.rgb;
        glow = 0.0;
        met = true;
        inside = bent.front_face && c.w > 0.5;
    }
    if !met || inside {
        return vec4<f32>(0.0);
    }
    // (How far it went: DLSS Ray Reconstruction's guide, guides.wgsl.)
    guide_hit = t;
    let at = p + way * t;
    var n = -way;
    if dot(facing, facing) > 0.5 {
        n = select(-facing, facing, dot(facing, way) < 0.0);
    }
    // Path traced, the path goes on from what the reflection met; else the
    // probes say what lights it from about it.
    var light = lamp_light(at, n);
    if paths() {
        light += hit_bounce(at, n, seed ^ 0x6a09e667u);
    } else {
        light += hit_ambient(at, n);
    }
    let to_sun = normalize(frame.light_dir.xyz);
    let cos_sun = dot(n, to_sun);
    if cos_sun > 0.0 && max(frame.light.r, max(frame.light.g, frame.light.b)) > 0.0 {
        var shadow: ray_query;
        rayQueryInitialize(&shadow, ray_world, RayDesc(4u, RAY_CASTS, 0.0, 2000.0, at + n * (0.02 + 0.002 * t) - way * 0.02, to_sun));
        while rayQueryProceed(&shadow) {
            let candidate = rayQueryGetCandidateIntersection(&shadow);
            if candidate.kind == RAY_QUERY_INTERSECTION_TRIANGLE && hit_stops(still_colours[candidate.instance_custom_data + candidate.geometry_index], candidate.primitive_index, candidate.barycentrics, seed ^ 0x9e3779b9u) {
                rayQueryConfirmIntersection(&shadow);
            }
        }
        if rayQueryGetCommittedIntersection(&shadow).kind == RAY_QUERY_INTERSECTION_NONE {
            light += frame.light.rgb * cos_sun;
        }
    }
    return vec4<f32>(colour / PI * light + colour * glow, 1.0);
}
