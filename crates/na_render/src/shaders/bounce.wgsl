// Bounced sunlight, gathered (bounce.rs). Prepended: frame.wgsl.
//
// `fs_gather`, at half the picture's size: for each pixel, its place in the
// world and the plane of its surface from the depth buffer; then texels of
// the sun's map about where the pixel falls in it, each a patch of surface
// the sun lights, of its colour, facing its way. A patch of albedo r lit by
// E sends r E / pi of radiance; seen from the pixel it lights it by that
// times the cosines at both ends over the squared distance, times the area
// it stands for. Spread over a disc of `params.y` metres in the plane the
// map looks down on, `params.x` samples stand for pi R^2 / N of it each:
//   E = E_sun * R^2 / N * sum(r * cos_pixel * cos_patch / d^2).
// `fs_blur` averages each pixel with those about it on the same surface
// (the samples are turned another way at each of a 4x4 block of pixels).

struct Bounce {
    light_vp: mat4x4<f32>,
    inv_light_vp: mat4x4<f32>,
    // Samples, how far they reach (m), how strong, 1 once the map is drawn.
    params: vec4<f32>,
    // The map's texels a side, its reach (m), where it was drawn (xz).
    map: vec4<f32>,
};
@group(1) @binding(0) var<uniform> bounce: Bounce;
@group(1) @binding(1) var scene_depth: texture_depth_2d;
@group(1) @binding(2) var map_albedo: texture_2d<f32>;
@group(1) @binding(3) var map_normal: texture_2d<f32>;
@group(1) @binding(4) var map_depth: texture_depth_2d;
// For `fs_blur`: what `fs_gather` wrote.
@group(1) @binding(5) var raw: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

fn world_at(coord: vec2<i32>, depth: f32, size: vec2<f32>) -> vec3<f32> {
    let uv = (vec2<f32>(coord) + 0.5) / size;
    let h = frame.inv_view_rot * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0);
    return frame.camera_pos.xyz + h.xyz / h.w;
}

// The pixel's place and its surface's facing, from the depth around it.
fn surface(coord: vec2<i32>, size: vec2<f32>) -> array<vec3<f32>, 2> {
    let last = vec2<i32>(size) - 1;
    let depth = textureLoad(scene_depth, coord, 0);
    let here = world_at(coord, depth, size);
    let l = clamp(coord - vec2<i32>(2, 0), vec2<i32>(0), last);
    let r = clamp(coord + vec2<i32>(2, 0), vec2<i32>(0), last);
    let u = clamp(coord - vec2<i32>(0, 2), vec2<i32>(0), last);
    let d = clamp(coord + vec2<i32>(0, 2), vec2<i32>(0), last);
    let dl = textureLoad(scene_depth, l, 0);
    let dr = textureLoad(scene_depth, r, 0);
    let du = textureLoad(scene_depth, u, 0);
    let dd = textureLoad(scene_depth, d, 0);
    var across = world_at(r, dr, size) - here;
    if abs(dl - depth) < abs(dr - depth) {
        across = here - world_at(l, dl, size);
    }
    var along = world_at(d, dd, size) - here;
    if abs(du - depth) < abs(dd - depth) {
        along = here - world_at(u, du, size);
    }
    var n = cross(along, across);
    let to_eye = frame.camera_pos.xyz - here;
    n = select(normalize(to_eye), normalize(n), dot(n, n) > 1e-30);
    if dot(n, to_eye) < 0.0 {
        n = -n;
    }
    return array<vec3<f32>, 2>(here, n);
}

@fragment
fn fs_gather(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(scene_depth));
    let coord = min(vec2<i32>(at.xy) * 2, vec2<i32>(size) - 1);
    let depth = textureLoad(scene_depth, coord, 0);
    if depth <= 0.0 || bounce.params.w < 0.5 || bounce.params.x < 0.5 {
        return vec4<f32>(0.0, 0.0, 0.0, 1e6);
    }
    let s = surface(coord, size);
    let here = s[0];
    let n = s[1];
    let far = distance(here, frame.camera_pos.xyz);
    // Inside the map, and well inside: fades to nothing at its edge.
    let off = max(abs(here.x - bounce.map.z), abs(here.z - bounce.map.w));
    let inside = 1.0 - smoothstep(bounce.map.y - 2.0 * bounce.params.y, bounce.map.y - bounce.params.y, off);
    if inside <= 0.0 {
        return vec4<f32>(0.0, 0.0, 0.0, far);
    }
    let lp = bounce.light_vp * vec4<f32>(here, 1.0);
    let centre = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
    let texels = bounce.map.x;
    let reach = bounce.params.y / (2.0 * bounce.map.y);
    // Each pixel of a 4x4 block turns its samples another way.
    let cell = vec2<u32>(at.xy) & vec2<u32>(3u);
    var order = array<f32, 16>(0.0, 8.0, 2.0, 10.0, 12.0, 4.0, 14.0, 6.0, 3.0, 11.0, 1.0, 9.0, 15.0, 7.0, 13.0, 5.0);
    let turn = (order[cell.y * 4u + cell.x] + 0.5) / 16.0 * 6.2831853;
    let count = i32(bounce.params.x);
    var sum = vec3<f32>(0.0);
    for (var i = 0; i < 64; i++) {
        if i >= count {
            break;
        }
        // Spread evenly over the disc (golden angle, square-rooted radius).
        let t = (f32(i) + 0.5) / f32(count);
        let a = f32(i) * 2.3999632 + turn;
        let uv = centre + vec2<f32>(cos(a), sin(a)) * (reach * sqrt(t));
        if any(uv < vec2<f32>(0.0)) || any(uv >= vec2<f32>(1.0)) {
            continue;
        }
        let texel = vec2<i32>(uv * texels);
        let d = textureLoad(map_depth, texel, 0);
        if d >= 1.0 {
            continue;
        }
        let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
        let h = bounce.inv_light_vp * vec4<f32>(ndc, d, 1.0);
        let p = h.xyz / h.w;
        let to = here - p;
        let d2 = dot(to, to);
        if d2 < 0.01 {
            continue;
        }
        let dir = to * inverseSqrt(d2);
        let np = textureLoad(map_normal, texel, 0).xyz;
        let cos_p = dot(np, dir);
        let cos_x = -dot(n, dir);
        if cos_p <= 0.0 || cos_x <= 0.0 {
            continue;
        }
        let albedo = textureLoad(map_albedo, texel, 0).rgb;
        // Nearer than a sample's own spacing, a patch is a lamp held to the
        // surface: kept from blowing up.
        sum += albedo * (cos_p * cos_x / max(d2, 0.25));
    }
    let r = bounce.params.y;
    let light = frame.light.rgb * sum * (r * r / f32(max(count, 1))) * bounce.params.z * inside;
    return vec4<f32>(light, far);
}

@fragment
fn fs_blur(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(at.xy);
    let last = vec2<i32>(textureDimensions(raw)) - 1;
    let middle = textureLoad(raw, coord, 0);
    if middle.a > 1e5 {
        return middle;
    }
    var sum = vec3<f32>(0.0);
    var weight = 0.0;
    for (var dy = -2; dy < 2; dy++) {
        for (var dx = -2; dx < 2; dx++) {
            let c = clamp(coord + vec2<i32>(dx, dy), vec2<i32>(0), last);
            let t = textureLoad(raw, c, 0);
            // On the same surface: about as far away.
            let w = select(0.0, 1.0, abs(t.a - middle.a) < 0.04 * middle.a + 0.05);
            sum += t.rgb * w;
            weight += w;
        }
    }
    return vec4<f32>(sum / max(weight, 1.0), middle.a);
}
