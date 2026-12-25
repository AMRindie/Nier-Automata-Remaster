// The sun's visibility, worked out once a pixel from the depth the pre-pass
// laid down, instead of once for every surface drawn there. And with it, in
// the picture's second channel, how much of the sky each pixel sees
// (`sky_open`, shadow_common.wgsl); and in the first, besides the maps'
// shadow, the shadow of whatever touches the pixel's surface (`contact`).
//
// Two passes, three with rays towards the sun. `fs_mask` rebuilds each
// pixel's place in the world and the plane of its surface from the depth
// buffer and asks the cascades (shadow_common.wgsl), with one of sixteen
// kernels by where the pixel is in its 4x4 block; with rays, `fs_mask_rays`
// also sends its rays and writes what they found into a second picture.
// `fs_rays_temporal` (sun_rays_temporal.wgsl) adds those to what the same
// place's rays found in the frames before. `fs_blur` then averages each
// pixel with the fifteen around it that lie on its surface: sixteen
// kernels' worth of taps, and the pattern the kernels make is gone. The lit
// pass reads the result.
//
// The sun a pixel gets is `free + gated * rays`: `free` the share of it the
// maps let through that no ray is asked about, `gated` the share that gets
// to the pixel if the rays find the way clear, and `rays` how much of the
// sun's disc they find clear, over the frames. Without rays `gated` is 0.
//
// Prepended: frame.wgsl, shadow_common.wgsl. Group 0 is the frame's.

@group(1) @binding(0) var scene_depth: texture_depth_2d;
// For `fs_blur`: what `fs_mask` wrote.
@group(1) @binding(1) var raw_mask: texture_2d<f32>;
// For `fs_blur`: what it wrote the frame before.
@group(1) @binding(6) var sun_history: texture_2d<f32>;
// The lamps' light reaching each pixel (`lamp_ratio`): for `fs_blur`,
// this frame's (or, with rays, what is kept over frames), to average over
// each pixel's surface; for `fs_rays_temporal`, this frame's (9) and what
// it kept the frame before (10).
@group(1) @binding(9) var lamps_in: texture_2d<f32>;
@group(1) @binding(10) var lamps_before: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

// Where the pixel at `coord`, `depth` deep, is in the world.
fn world_at(coord: vec2<i32>, depth: f32, size: vec2<f32>) -> vec3<f32> {
    let uv = (vec2<f32>(coord) + 0.5) / size;
    let h = frame.inv_view_rot * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0);
    return frame.camera_pos.xyz + h.xyz / h.w;
}

// The surface at a pixel, as the depth gives it: where it is, the normal of
// its plane (turned towards the eye), and one pixel's step across and along
// it.
struct Surface {
    here: vec3<f32>,
    normal: vec3<f32>,
    across: vec3<f32>,
    along: vec3<f32>,
};

fn surface_at(coord: vec2<i32>, depth: f32, size: vec2<f32>, last: vec2<i32>) -> Surface {
    let here = world_at(coord, depth, size);
    // The surface's plane, from the neighbour on each axis that is nearer in
    // depth: the other may be a different surface altogether.
    let left = clamp(coord - vec2<i32>(1, 0), vec2<i32>(0), last);
    let right = clamp(coord + vec2<i32>(1, 0), vec2<i32>(0), last);
    let up = clamp(coord - vec2<i32>(0, 1), vec2<i32>(0), last);
    let down = clamp(coord + vec2<i32>(0, 1), vec2<i32>(0), last);
    let d_left = textureLoad(scene_depth, left, 0);
    let d_right = textureLoad(scene_depth, right, 0);
    let d_up = textureLoad(scene_depth, up, 0);
    let d_down = textureLoad(scene_depth, down, 0);
    var across = world_at(right, d_right, size) - here;
    if abs(d_left - depth) < abs(d_right - depth) {
        across = here - world_at(left, d_left, size);
    }
    var along = world_at(down, d_down, size) - here;
    if abs(d_up - depth) < abs(d_down - depth) {
        along = here - world_at(up, d_up, size);
    }
    var normal = cross(along, across);
    let length2 = dot(normal, normal);
    let to_eye = frame.camera_pos.xyz - here;
    normal = select(normalize(to_eye), normal * inverseSqrt(max(length2, 1e-30)), length2 > 1e-30);
    if dot(normal, to_eye) < 0.0 {
        normal = -normal;
    }
    return Surface(here, normal, across, along);
}

// Whether something close by stands between a point and the sun: a short
// walk from the point towards the sun through the picture's own depth. 0 if
// something is in the way, 1 if nothing. The shadow maps' texels are a
// hand's breadth at best; this is for what is smaller than that, where a
// blade of grass or a foot meets the ground.
fn contact(here: vec3<f32>, normal: vec3<f32>, start: f32, size: vec2<f32>) -> f32 {
    let steps = i32(cascades.more.x);
    if steps <= 0 {
        return 1.0;
    }
    let to_sun = normalize(frame.light_dir.xyz);
    let far = distance(here, frame.camera_pos.xyz);
    // Further off a pixel is wider, and the walk longer with it.
    let reach = cascades.more.y * clamp(far / 10.0, 0.7, 5.0);
    let from_here = here + normal * (0.003 * far + 0.008);
    for (var i = 0; i < 32; i++) {
        if i >= steps {
            break;
        }
        let t = (f32(i) + 0.3 + start) / f32(steps);
        let clip = frame.view_proj * vec4<f32>(from_here + to_sun * (reach * t), 1.0);
        if clip.w <= 0.0 {
            break;
        }
        let ndc = clip.xyz / clip.w;
        let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
        if uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0 {
            break;
        }
        let depth = textureLoad(scene_depth, vec2<i32>(uv * size), 0);
        if depth <= 0.0 {
            continue;
        }
        // How far in front of the walk's point what the picture has there
        // is (our depth is the near plane over the distance).
        let ahead = clip.w * (1.0 - ndc.z / depth);
        if ahead > 0.015 + 0.002 * far && ahead < 0.3 + 0.01 * far {
            return 0.0;
        }
    }
    return 1.0;
}

// A number from 0 to 1 for a pixel, unlike its neighbours' (interleaved
// gradient noise).
fn pixel_noise(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

// Four numbers from 0 to 1 for a pixel, unlike its neighbours' and unlike
// each other (PCG, twice).
fn pixel_hash(p: vec2<u32>) -> vec4<f32> {
    var v = p.x * 1973u + p.y * 9277u + 26699u;
    var out = vec4<f32>(0.0);
    for (var i = 0; i < 4; i++) {
        v = v * 747796405u + 2891336453u;
        let w = ((v >> ((v >> 28u) + 4u)) ^ v) * 277803737u;
        out[i] = f32((w >> 22u) ^ w) * (1.0 / 4294967296.0);
    }
    return out;
}

// The `n`th of a sequence of points in four dimensions that fill them
// evenly whatever the count (from the root of x^5 = x + 1), each pixel's
// sequence starting elsewhere: the first two are where on the sun's disc a
// ray goes, the last two where in the pixel it starts from. Rays sent
// towards the sun one frame after another go where the frames before
// haven't been: added up over frames they are many rays well spread over
// the disc and the pixel, not a few rays many times. (The four have to be
// of one sequence: with the same step for where on the disc and where in
// the pixel, the two went together, and each pixel saw the disc from one
// line across itself; a soft edge came out as two.)
fn spread_point(n: f32, start: vec4<f32>) -> vec4<f32> {
    return fract(start + n * vec4<f32>(0.85667488, 0.73389185, 0.62870672, 0.53859725));
}

// What `fs_mask` works out of a pixel. The sun it gets is `free + gated *`
// what rays towards the sun find (see the top). `open`: how much of the sky
// it sees; `near`: how open its near surroundings are (from rays, at the
// pixels that send them; 1 elsewhere). `ray`: this frame's rays towards the
// sun from the pixel, the share that got through; `sent`: how many it sent.
struct Mask {
    free: f32,
    gated: f32,
    open: f32,
    near: f32,
    ray: f32,
    sent: f32,
};

fn mask_at(at: vec4<f32>, with_rays: bool) -> Mask {
    var m = Mask(1.0, 0.0, 1.0, 1.0, 1.0, 0.0);
    let coord = vec2<i32>(at.xy);
    let depth = textureLoad(scene_depth, coord, 0);
    // (Drawn without a sun, for the lamps' shadows alone: `fs_blur`.)
    if depth <= 0.0 || lamps.count.w > 0.5 {
        return m;
    }
    let last = vec2<i32>(textureDimensions(scene_depth)) - 1;
    let size = vec2<f32>(last + 1);
    let s = surface_at(coord, depth, size, last);
    let here = s.here;
    let normal = s.normal;
    let phase = shadow_phase_ordered(at.xy);
    m.open = sky_open(here, normal, phase);
    // Rays about the surface, where the frame asks for them
    // (`cascades.more.w`), from one pixel in four (an even column of an
    // even row): `fs_blur` shares what they find among the pixels round
    // about that lie on the same surface. The pixels that send are a grid
    // of their own, and each of a block of four by four of them sends its
    // rays another way: eight pixels square hold every way once, and
    // `fs_blur` averages just such a square.
    let sends_near = (coord.x & 1) == 0 && (coord.y & 1) == 0;
    if with_rays && sends_near && cascades.more.w > 0.5 {
        // As dark as the setting asks (`cascades.rays.y`).
        m.near = pow(ray_near(here, normal, shadow_phase_ordered(floor(at.xy * 0.5)), i32(cascades.more.w)), cascades.rays.y);
    }
    // A surface turned well away from the light is dark whatever is in the
    // way; the lit pass doesn't ask about it.
    if dot(normal, normalize(frame.light_dir.xyz)) < -0.2 {
        m.free = 0.0;
        return m;
    }
    // The sun. Without rays, the maps say what reaches the pixel. With
    // them, rays say it of everything solid, and the nearest maps, which
    // then hold only what no ray can be sent against, say it of what sways
    // and of grass; out where those maps end, the maps that hold everything
    // take over, and the rays fade out. (One thing shadowed by a ray and by
    // a map at once would have the map's soft edge round the ray's sharp
    // one.)
    let quarters = i32(cascades.more.z);
    if with_rays && quarters > 0 {
        let cut = sun_shadow_cut(here, normal, phase);
        var whole = 1.0;
        if cut.y < 1.0 {
            whole = sun_shadow_turned(here, normal, phase);
        }
        m.free = whole * (1.0 - cut.y);
        m.gated = cut.x * cut.y;
    } else {
        m.free = sun_shadow_turned(here, normal, phase);
    }
    if m.free + m.gated > 0.01 {
        let touched = contact(here, normal, phase.y, size);
        m.free *= touched;
        m.gated *= touched;
    }
    if !with_rays || quarters <= 0 || m.gated <= 0.004 {
        return m;
    }
    // Four quarters and more: a ray or two from every pixel. Fewer: so
    // many rays from one pixel of each two by two, another each frame, so
    // that every pixel has sent its own every fourth frame.
    let frame_number = frame.counter.x;
    let every = quarters >= 4;
    var rays = quarters / 4;
    if !every {
        let quad = vec2<f32>(floor(at.xy * 0.5));
        let turn = u32(frame_number + floor(pixel_noise(quad) * 4.0)) & 3u;
        let mine = u32(coord.x & 1) + 2u * u32(coord.y & 1);
        if mine != turn {
            return m;
        }
        rays = quarters;
    }
    // Each pixel's sequence of rays starts somewhere of its own, and goes
    // on frame by frame (sun_rays_temporal.wgsl adds them up).
    // (By a hash of the pixel, which is like none of its neighbours': with
    // a pattern that varies smoothly along some line, as the noise the
    // kernels turn by does, neighbours along it erred alike, and a soft
    // edge was crossed by fine lines.)
    let start = pixel_hash(vec2<u32>(at.xy));
    var through = 0.0;
    for (var i = 0; i < 4; i++) {
        if i >= rays {
            break;
        }
        let n = frame_number * f32(rays) + f32(i);
        let u = spread_point(n, start);
        // From somewhere in the pixel, not always its middle: over the
        // frames the pixel's whole width, so that an edge crossing it comes
        // out as the share of the pixel it covers.
        let spot = u.zw - 0.5;
        let from_here = here + s.across * spot.x + s.along * spot.y;
        through += ray_sun(from_here, normal, vec2<f32>(u.x * 6.2831853, u.y), 1);
    }
    m.sent = f32(rays);
    // The rays look SUN_RAY_REACH towards the sun; what is further, a far
    // map says.
    m.ray = through / f32(rays) * sun_shadow_beyond(here, normal, SUN_RAY_REACH, phase);
    return m;
}

// How much of the lamps' light reaches the pixel at `at`, past what is in
// the way: for each of the strongest lights there (`strongest_lights`), a
// ray towards it (`with_rays`) or its maps (`lamp_map_shadow`); the rest
// taken as clear. Each channel its own share, so that a red lamp's shadow
// in a blue lamp's light is blue, not dim (rgb); w: 1 where any lamp
// lights the pixel, for the averages to leave out where none does.
fn lamp_ratio(s: Surface, with_rays: bool, at: vec4<f32>) -> vec4<f32> {
    if lamps.count.z < 0.5 {
        return vec4<f32>(1.0);
    }
    let lights = strongest_lights(s.here, s.normal);
    if lights.all <= 0.0 {
        return vec4<f32>(1.0, 1.0, 1.0, 0.0);
    }
    let phase = shadow_phase_ordered(at.xy);
    let start = pixel_hash(vec2<u32>(at.xy));
    var strongest = vec3<f32>(0.0);
    var through = vec3<f32>(0.0);
    for (var j = 0; j < LIGHT_RAYS; j++) {
        let k = lights.which[j];
        if k < 0 {
            continue;
        }
        let light = light_on(k, s.here, s.normal);
        strongest += light;
        var clear = 1.0;
        if with_rays {
            clear = ray_lamp(k, s, start, j);
        } else {
            clear = lamp_map_shadow(k, s.here, s.normal, phase);
        }
        through += light * clear;
    }
    let rest = max(lamp_light(s.here, s.normal) - strongest, vec3<f32>(0.0));
    let whole = strongest + rest;
    let ratio = select(vec3<f32>(1.0), (through + rest) / max(whole, vec3<f32>(1e-5)), whole > vec3<f32>(1e-5));
    return vec4<f32>(clamp(ratio, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

// `lamp_ratio` of the pixel at `at`, from the depth there.
fn lamps_at(at: vec4<f32>, with_rays: bool) -> vec4<f32> {
    let coord = vec2<i32>(at.xy);
    let depth = textureLoad(scene_depth, coord, 0);
    if depth <= 0.0 || lamps.count.z < 0.5 {
        return vec4<f32>(1.0, 1.0, 1.0, 0.0);
    }
    let last = vec2<i32>(textureDimensions(scene_depth)) - 1;
    let size = vec2<f32>(last + 1);
    return lamp_ratio(surface_at(coord, depth, size, last), with_rays, at);
}

struct MaskLamps {
    @location(0) mask: vec4<f32>,
    @location(1) lamps: vec4<f32>,
};

@fragment
fn fs_mask(@builtin(position) at: vec4<f32>) -> MaskLamps {
    let m = mask_at(at, false);
    return MaskLamps(vec4<f32>(m.free, m.open, m.near, m.gated), lamps_at(at, false));
}

struct MaskOut {
    @location(0) mask: vec4<f32>,
    // What this frame's rays towards the sun found from the pixel (x), and
    // how many it sent, in quarters (y): for sun_rays_temporal.wgsl.
    @location(1) rays: vec4<f32>,
    // And the lamps' light reaching it, by this frame's rays towards them.
    @location(2) lamps: vec4<f32>,
};

@fragment
fn fs_mask_rays(@builtin(position) at: vec4<f32>) -> MaskOut {
    let m = mask_at(at, true);
    return MaskOut(vec4<f32>(m.free, m.open, m.near, m.gated), vec4<f32>(m.ray, m.sent * 0.25, 0.0, 0.0), lamps_at(at, true));
}

// The lamps' light reaching the pixel at `at`, averaged over the pixels of
// the block about it that lie on its surface (as `blur_mask` averages the
// sun's).
fn blur_lamps(at: vec4<f32>) -> vec4<f32> {
    let coord = vec2<i32>(at.xy);
    let own = textureLoad(lamps_in, coord, 0);
    let depth = textureLoad(scene_depth, coord, 0);
    if depth <= 0.0 || lamps.count.z < 0.5 || own.a < 0.5 {
        return own;
    }
    let last = vec2<i32>(textureDimensions(scene_depth)) - 1;
    let size = vec2<f32>(last + 1);
    let s = surface_at(coord, depth, size, last);
    let foot = max(distance(world_at(coord + vec2<i32>(1, 0), depth, size), s.here), 1e-5);
    let blur = select(2, 0, cascades.rays.w > 0.5);
    var sum = vec3<f32>(0.0);
    var weight = 0.0;
    for (var dy = -blur; dy < max(blur, 1); dy++) {
        for (var dx = -blur; dx < max(blur, 1); dx++) {
            let c = clamp(coord + vec2<i32>(dx, dy), vec2<i32>(0), last);
            let d = textureLoad(scene_depth, c, 0);
            let there = textureLoad(lamps_in, c, 0);
            let off = abs(dot(s.normal, world_at(c, d, size) - s.here)) / foot;
            let w = select(0.0, exp(-off * off), d > 0.0) * there.a;
            sum += w * there.rgb;
            weight += w;
        }
    }
    if weight < 1e-4 {
        return own;
    }
    return vec4<f32>(sum / weight, 1.0);
}

struct BlurOut {
    @location(0) mask: vec4<f32>,
    @location(1) lamps: vec4<f32>,
};

@fragment
fn fs_blur(@builtin(position) at: vec4<f32>) -> BlurOut {
    return BlurOut(blur_mask(at), blur_lamps(at));
}

fn blur_mask(at: vec4<f32>) -> vec4<f32> {
    let coord = vec2<i32>(at.xy);
    let depth = textureLoad(scene_depth, coord, 0);
    if depth <= 0.0 {
        return vec4<f32>(1.0);
    }
    let last = vec2<i32>(textureDimensions(scene_depth)) - 1;
    let size = vec2<f32>(last + 1);
    let s = surface_at(coord, depth, size, last);
    // A pixel's width where this one is, across the line of sight.
    let foot = max(distance(world_at(coord + vec2<i32>(1, 0), depth, size), s.here), 1e-5);
    // The sun and the sky, averaged over the pixels of the block about this
    // one that lie on its surface: in its plane, to within about a pixel's
    // width. (By the plane and not by the depth alone: a wall's pixels by
    // the corner of a floor are about as far off as the floor's, and gave
    // the floor the wall's shadow there; and a surface seen along its
    // length is many depths across a few pixels, and had only itself to
    // average with.)
    var sum = vec2<f32>(0.0);
    var squares = 0.0;
    var weight = 0.0;
    // The same by depth alone, for what has hardly any of its own plane
    // about it (a blade, a wire, a leaf seen edge on, whose plane the depth
    // doesn't give).
    var near_sum = vec2<f32>(0.0);
    var near_weight = 0.0;
    // Hard shadows aren't averaged with their neighbours: a kernel that
    // doesn't turn leaves nothing to smooth, and averaged, their edges were
    // four pixels soft.
    let blur = select(2, 0, cascades.rays.w > 0.5);
    for (var dy = -blur; dy < max(blur, 1); dy++) {
        for (var dx = -blur; dx < max(blur, 1); dx++) {
            let c = clamp(coord + vec2<i32>(dx, dy), vec2<i32>(0), last);
            let d = textureLoad(scene_depth, c, 0);
            let there = textureLoad(raw_mask, c, 0);
            let sun = there.r + there.a * rays_clear_at(c);
            let off = abs(dot(s.normal, world_at(c, d, size) - s.here)) / foot;
            let w = select(0.0, exp(-off * off), d > 0.0);
            sum += w * vec2<f32>(sun, there.g);
            squares += w * sun * sun;
            weight += w;
            let alike = select(0.0, 1.0, abs(d - depth) < 0.02 * depth);
            near_sum += alike * vec2<f32>(sun, there.g);
            near_weight += alike;
        }
    }
    // Where its own plane gives fewer than four, those by depth make up the
    // number.
    let lack = clamp((4.0 - weight) / 3.0, 0.0, 1.0);
    let own = mix(sum / max(weight, 1e-4), near_sum / max(near_weight, 1.0), lack);
    // What the rays about the surface found, from the pixels that sent
    // any: every other one of every other row. The sixteen of them about
    // the pixel, eight pixels square, count alike: that many hold each of
    // the ways the rays were sent once, so every pixel's average is of the
    // same ways and no pattern of them is left in the picture.
    var near = 1.0;
    var near_spread = 0.0;
    if cascades.more.w > 0.5 {
        var rays = 0.0;
        var ray_squares = 0.0;
        var sent = 0.0;
        var every_ray = 0.0;
        var every = 0.0;
        for (var dy = -2; dy < 2; dy++) {
            for (var dx = -2; dx < 2; dx++) {
                let c = (coord / 2 + vec2<i32>(dx, dy)) * 2;
                if c.x < 0 || c.y < 0 || c.x > last.x || c.y > last.y {
                    continue;
                }
                let d = textureLoad(scene_depth, c, 0);
                // How like the pixel's own surface the sender's is, by
                // depth: where none is alike (an edge, a leaf, a blade), the
                // likest still counts most, not all of them alike.
                let off = abs(d - depth) / (0.03 * depth);
                let alike = exp(-off * off) + 1e-4;
                let same = select(0.0, 1.0, off < 1.0);
                let there = textureLoad(raw_mask, c, 0).b;
                rays += same * there;
                ray_squares += same * there * there;
                sent += same;
                every_ray += alike * there;
                every += alike;
            }
        }
        near = select(every_ray / max(every, 1e-4), rays / max(sent, 1e-4), sent > 2.5);
        let mean = rays / max(sent, 1.0);
        near_spread = sqrt(max(ray_squares / max(sent, 1.0) - mean * mean, 0.0));
    }
    let now = vec4<f32>(own.x, own.y, near, 1.0);
    // Of the frame before, what is kept: with temporal anti-aliasing the
    // maps' kernels turn every frame (`frame.counter.z`), and most of what
    // the same place had then is kept, as far as it is within what this
    // frame's pixels about it vary by (so that a shadow that moves, or what
    // comes into view, doesn't trail what was there); and the rays about
    // the surface are kept likewise. (The rays towards the sun are added up
    // over frames before this, sun_rays_temporal.wgsl.)
    // (Not the sun's, any more: with temporal anti-aliasing or an upscaler
    // the picture is added up over frames after this, and kept here as well
    // a moving shadow trailed twice over: heavy ghosting on
    // shadows with TAA or an upscaler. The maps' kernels
    // still turn every frame, for those to add up.)
    let keep_sun = false;
    let keep_near = cascades.more.w > 0.5;
    if frame.prev_eye.w < 0.5 || !(keep_sun || keep_near) {
        return now;
    }
    let clip = frame.prev_view_rel * vec4<f32>(s.here - frame.prev_eye.xyz, 1.0);
    if clip.w <= 0.0 {
        return now;
    }
    let uv = vec2<f32>(clip.x / clip.w * 0.5 + 0.5, 0.5 - clip.y / clip.w * 0.5);
    if any(uv < vec2<f32>(0.0)) || any(uv >= vec2<f32>(1.0)) {
        return now;
    }
    let before = textureLoad(sun_history, vec2<i32>(uv * size), 0);
    var out = now;
    if keep_sun {
        let mean = sum.x / max(weight, 1e-4);
        let spread = sqrt(max(squares / max(weight, 1e-4) - mean * mean, 0.0)) + 0.04;
        out.x = mix(clamp(before.x, now.x - spread, now.x + spread), now.x, 0.25);
    }
    if keep_near {
        let spread = near_spread + 0.04;
        out.z = mix(clamp(before.z, now.z - spread, now.z + spread), now.z, 0.25);
    }
    return out;
}
