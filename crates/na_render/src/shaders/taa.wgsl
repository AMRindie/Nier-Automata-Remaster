// Temporal anti-aliasing resolve + present.
//
//   1. Reproject the history by the scene's own motion vectors (`motion_px`
//      in frame.wgsl: what moves of itself, characters, plants in the wind,
//      writes where it was), taken from the NEAREST surface of the 3x3 so
//      edges go with the foreground. A still camera reads its history back
//      exactly.
//   2. Rebuild a grid-stable current sample with a Mitchell kernel centred on
//      where the jittered sample actually landed.
//   3. Clip history to a YCoCg variance box from the 3x3 neighbourhood,
//      gamma tightening as motion grows.
//   4. Reject disoccluded history: by last frame's depth where the surface
//      moved only with the camera, and wherever this pixel's motion isn't
//      the motion last frame had where it came from (what a moving body
//      uncovers: its old place had its motion, not the background's).
//   5. Blend with luma weighting, then expose and tonemap for the output.
//      The history's alpha counts the frames in it: one just uncovered
//      takes the plain average of the frames it has (1/2, 1/3, ...) until
//      the usual share is the smaller, rather than keeping its one noisy
//      first frame at 94%.
//
// Prepended: tonemap_common.wgsl.

struct Taa {
    // Current, JITTERED camera-relative inverse view-proj (rotation only).
    inv_view_rel: mat4x4<f32>,
    // Previous frame's UN-jittered camera-relative view-proj.
    prev_view_rel: mat4x4<f32>,
    // xyz: current eye - previous eye. w: debug view (show raw scene).
    origin_delta: vec4<f32>,
    // xy: 1/size, z: sharpness (Mitchell negative lobe; for fs_present,
    // how much RCAS sharpens), w: pre-exposure.
    texel: vec4<f32>,
    // x: enabled, y: history valid, zw: this frame's jitter in pixels.
    flags: vec4<f32>,
    // x: manual sRGB encode. y: write scene-referred light (no exposure, no
    // tone curve), times z. w: 1 if what is behind our picture is black and
    // `cover_tex` says how much of each pixel is ours, by which it is divided
    // on the way out (settle.wgsl).
    output: vec4<f32>,
};

@group(0) @binding(0) var<uniform> taa: Taa;
@group(0) @binding(1) var scene_tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
@group(0) @binding(3) var history_tex: texture_2d<f32>;
@group(0) @binding(4) var depth_tex: texture_depth_2d;
// [exposure, previous exposure, EV100, average cd/m²] from exposure.wgsl.
@group(0) @binding(5) var<storage, read> expo: array<f32, 4>;
@group(0) @binding(6) var prev_depth_tex: texture_depth_2d;
// This frame's motion, and last frame's (pixels, where it was less where it
// is: `motion_px`).
@group(0) @binding(7) var motion_tex: texture_2d<f32>;
@group(0) @binding(8) var prev_motion_tex: texture_2d<f32>;
@group(0) @binding(9) var cover_tex: texture_2d<f32>;

// How much of the pixel being presented is ours (see `output.w`).
var<private> cover_here: f32 = 1.0;

fn cover_at(coord: vec2<i32>) -> f32 {
    if (taa.output.w < 0.5) {
        return 1.0;
    }
    // (Below about this a pixel isn't handed over as ours: settle.wgsl.)
    return max(textureLoad(cover_tex, coord, 0).r, 0.15);
}

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    var out: VsOut;
    out.clip = vec4<f32>(p[vi], 0.0, 1.0);
    out.uv = vec2<f32>(p[vi].x * 0.5 + 0.5, 0.5 - p[vi].y * 0.5);
    return out;
}

fn rgb_to_ycocg(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(0.25 * c.r + 0.5 * c.g + 0.25 * c.b, 0.5 * c.r - 0.5 * c.b, -0.25 * c.r + 0.5 * c.g - 0.25 * c.b);
}

fn ycocg_to_rgb(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(c.x + c.y - c.z, c.x + c.z, c.x - c.y - c.z);
}

// Mitchell-Netravali with B = 1 - 2C; `c` sets the negative lobe (sharpness).
fn mitchell(x: f32, c: f32) -> f32 {
    let t = abs(x);
    if (t < 1.0) {
        return ((2.0 - c) * t - (3.0 - c)) * t * t + 1.0;
    }
    if (t < 2.0) {
        return c * (((-t + 5.0) * t - 8.0) * t + 4.0);
    }
    return 0.0;
}

// Clip toward the box centre (not clamp per axis), so hue is preserved.
fn clip_aabb(amin: vec3<f32>, amax: vec3<f32>, hist: vec3<f32>) -> vec3<f32> {
    let center = 0.5 * (amax + amin);
    let extent = 0.5 * (amax - amin) + vec3<f32>(1e-5);
    let v = hist - center;
    let unit = v / extent;
    let a = max(abs(unit.x), max(abs(unit.y), abs(unit.z)));
    if (a > 1.0) {
        return center + v / a;
    }
    return hist;
}

// 5-tap Catmull-Rom history fetch: bilinear softens a moving camera's
// history every frame; Catmull-Rom keeps it sharp.
fn sample_history(uv: vec2<f32>, scale: f32) -> vec3<f32> {
    let texel = taa.texel.xy;
    let position = uv / texel;
    let center = floor(position - 0.5) + 0.5;
    let f = position - center;
    let f2 = f * f;
    let f3 = f2 * f;
    let w0 = -0.5 * f3 + f2 - 0.5 * f;
    let w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
    let w2 = -1.5 * f3 + 2.0 * f2 + 0.5 * f;
    let w3 = 0.5 * f3 - 0.5 * f2;
    let w12 = w1 + w2;
    let tc0 = (center - 1.0) * texel;
    let tc12 = (center + w2 / w12) * texel;
    let tc3 = (center + 2.0) * texel;
    var col = vec3<f32>(0.0);
    var wsum = 0.0;
    let cw0 = w0.x * w12.y; col += textureSampleLevel(history_tex, samp, vec2<f32>(tc0.x, tc12.y), 0.0).rgb * cw0; wsum += cw0;
    let cw1 = w12.x * w0.y; col += textureSampleLevel(history_tex, samp, vec2<f32>(tc12.x, tc0.y), 0.0).rgb * cw1; wsum += cw1;
    let cw2 = w12.x * w12.y; col += textureSampleLevel(history_tex, samp, vec2<f32>(tc12.x, tc12.y), 0.0).rgb * cw2; wsum += cw2;
    let cw3 = w3.x * w12.y; col += textureSampleLevel(history_tex, samp, vec2<f32>(tc3.x, tc12.y), 0.0).rgb * cw3; wsum += cw3;
    let cw4 = w12.x * w3.y; col += textureSampleLevel(history_tex, samp, vec2<f32>(tc12.x, tc3.y), 0.0).rgb * cw4; wsum += cw4;
    return col * scale / max(wsum, 1e-5);
}

// Non-finite input (NaN/inf) would spread through the 3x3 neighbourhood
// every frame; treat it as black. Comparisons with NaN are false.
fn finite(c: vec3<f32>) -> vec3<f32> {
    return select(vec3<f32>(0.0), c, all(abs(c) < vec3<f32>(1e30)));
}

fn present_color(exposed: vec3<f32>, exposure: f32) -> vec3<f32> {
    if (taa.output.y > 0.5) {
        // "Exposed" by the scene's own pre-exposure (see fs_main), which is
        // to say not at all: the values the scene pass wrote (an edge's
        // with the black behind it taken out).
        return max(exposed, vec3<f32>(0.0)) / cover_here * taa.output.z;
    }
    let abs_nits = luma(max(exposed, vec3<f32>(0.0))) / max(exposure, 1e-12);
    var c = gt_tonemap(purkinje(exposed, abs_nits));
    if (taa.output.x > 0.5) {
        c = encode_srgb(c);
    }
    return c;
}

// Sharpening is the Mitchell lobe's job on the way in; here only a gentle
// unsharp against the neighbourhood mean, applied to the PRESENTED image and
// never to the history, so it can't compound.
fn present_pixel(color: vec3<f32>, low_pass: vec3<f32>, exposure: f32) -> vec3<f32> {
    let sharp = max(color + (color - low_pass) * taa.texel.z, vec3<f32>(0.0));
    return present_color(sharp, exposure);
}

struct FsOut {
    @location(0) history: vec4<f32>,
    @location(1) present: vec4<f32>,
};

// The most frames the history's alpha counts (see 5. above): past this the
// usual share is the smaller anyway.
const MOST_FRAMES: f32 = 16.0;

// How far the surface at `coord` (depth `depth`, at `uv`) moved by the
// camera's motion alone since last frame, in pixels, where it was less
// where it is; and the jitter's shift (see fs_main).
fn camera_motion(uv: vec2<f32>, coord: vec2<i32>, depth: f32) -> vec2<f32> {
    let jitter_shift = vec2<f32>(-taa.flags.z, taa.flags.w);
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let hp = taa.inv_view_rel * vec4<f32>(ndc, depth, 1.0);
    let wr = hp.xyz / hp.w;
    let pc = taa.prev_view_rel * vec4<f32>(wr + taa.origin_delta.xyz, 1.0);
    if (pc.w <= 1e-6) {
        return vec2<f32>(0.0);
    }
    let pn = pc.xy / pc.w;
    let own = vec2<f32>(pn.x * 0.5 + 0.5, 0.5 - pn.y * 0.5) / taa.texel.xy;
    return own - (vec2<f32>(coord) + vec2<f32>(0.5) - jitter_shift);
}

@fragment
fn fs_main(in: VsOut) -> FsOut {
    let coord = vec2<i32>(in.clip.xy);
    cover_here = cover_at(coord);
    let here_depth = textureLoad(depth_tex, coord, 0);
    // Writing scene-referred light, the exposure is whoever reads it's
    // business: the pre-exposure stands in, so nothing is rescaled.
    let scene_out = taa.output.y > 0.5;
    let exposure = select(max(expo[0], 1e-12), max(taa.texel.w, 1e-12), scene_out);
    // The scene is pre-exposed; history is stored EXPOSED, so a change of
    // exposure rescales the history by the ratio.
    let scale = exposure / max(taa.texel.w, 1e-12);
    let hist_scale = select(1.0, exposure / max(expo[1], 1e-12), expo[1] > 1e-12 && !scene_out);
    let current = finite(textureLoad(scene_tex, coord, 0).rgb * scale);
    // The scene's alpha goes out as it came in: with fog, it is the share of
    // what lies behind the picture (someone else's sky) that comes through.
    let through = textureLoad(scene_tex, coord, 0).a;

    var out: FsOut;
    if (taa.origin_delta.w > 0.5) {
        // Debug view: raw values, no exposure, no curve, no history.
        let raw = textureLoad(scene_tex, coord, 0).rgb;
        out.history = vec4<f32>(current, 1.0);
        out.present = vec4<f32>(select(raw, encode_srgb(raw), taa.output.x > 0.5), through);
        return out;
    }
    if (taa.flags.x < 0.5 || taa.flags.y < 0.5) {
        out.history = vec4<f32>(current, 1.0);
        out.present = vec4<f32>(present_color(current, exposure), through);
        return out;
    }

    let dims = vec2<i32>(textureDimensions(scene_tex));
    // The projection adds the jitter into the z column, so content lands
    // shifted by (-j.x, +j.y) pixels.
    let jitter_shift = vec2<f32>(-taa.flags.z, taa.flags.w);

    var m1 = vec3<f32>(0.0);
    var m2 = vec3<f32>(0.0);
    var box_min = vec3<f32>(1e9);
    var box_max = vec3<f32>(-1e9);
    var cross_min = vec3<f32>(1e9);
    var cross_max = vec3<f32>(-1e9);
    var rgb_min = vec3<f32>(1e9);
    var rgb_max = vec3<f32>(-1e9);
    var filtered = vec3<f32>(0.0);
    var fw_sum = 0.0;
    let rc = mix(0.35, 0.75, clamp(taa.texel.z, 0.0, 1.0));
    var near_depth = 0.0; // reversed-Z: closest surface = largest depth
    var near_off = vec2<i32>(0, 0);
    var slope = 1e9;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let o = vec2<i32>(dx, dy);
            let c = clamp(coord + o, vec2<i32>(0), dims - 1);
            let rgb = finite(textureLoad(scene_tex, c, 0).rgb * scale);
            let y = rgb_to_ycocg(rgb);
            m1 += y;
            m2 += y * y;
            box_min = min(box_min, y);
            box_max = max(box_max, y);
            if (dx == 0 || dy == 0) {
                cross_min = min(cross_min, y);
                cross_max = max(cross_max, y);
            }
            rgb_min = min(rgb_min, rgb);
            rgb_max = max(rgb_max, rgb);
            let dist = vec2<f32>(f32(dx), f32(dy)) - jitter_shift;
            let fw = mitchell(dist.x, rc) * mitchell(dist.y, rc);
            filtered += rgb * fw;
            fw_sum += fw;
            let d = textureLoad(depth_tex, c, 0);
            if (d > near_depth) { near_depth = d; near_off = o; }
            if (abs(dx) + abs(dy) == 1) { slope = min(slope, abs(d - here_depth)); }
        }
    }
    let current_f = clamp(filtered / max(fw_sum, 1e-4), rgb_min, rgb_max);
    let mean = m1 * (1.0 / 9.0);
    let mean_rgb = ycocg_to_rgb(mean);
    let sigma = max(sqrt(max(m2 * (1.0 / 9.0) - mean * mean, vec3<f32>(0.0))), vec3<f32>(2.0 / 255.0));

    // Motion from the NEAREST depth in the 3x3, so edges reproject with the
    // foreground rather than smearing background over them. The vectors
    // carry no jitter.
    let dcoord = clamp(coord + near_off, vec2<i32>(0), dims - 1);
    let motion_px = textureLoad(motion_tex, dcoord, 0).xy;
    let motion = motion_px * taa.texel.xy;
    let prev_uv = in.uv + motion;

    if (prev_uv.x < 0.0 || prev_uv.x > 1.0 || prev_uv.y < 0.0 || prev_uv.y > 1.0) {
        out.history = vec4<f32>(current_f, 1.0);
        out.present = vec4<f32>(present_pixel(current_f, mean_rgb, exposure), through);
        return out;
    }

    // Disocclusion: where this pixel's surface was last frame, did last
    // frame's depth buffer see the same depth? Tolerance grows with the
    // local depth slope so grazing surfaces don't false-reject. (By the
    // camera's motion alone: for what moved of itself, the motion test
    // below.)
    var stale = 0.0;
    var own_motion = 0.0;
    if (here_depth > 1e-7) {
        let ndc_h = vec2<f32>(in.uv.x * 2.0 - 1.0, 1.0 - in.uv.y * 2.0);
        let hp_h = taa.inv_view_rel * vec4<f32>(ndc_h, here_depth, 1.0);
        let wr = hp_h.xyz / hp_h.w;
        let pc_h = taa.prev_view_rel * vec4<f32>(wr + taa.origin_delta.xyz, 1.0);
        if (pc_h.w > 1e-6) {
            let expect = pc_h.z / pc_h.w;
            let camera_px = camera_motion(in.uv, coord, here_depth);
            let own = camera_px + vec2<f32>(coord) + vec2<f32>(0.5) - jitter_shift;
            // How far this pixel moved beyond the camera's motion.
            own_motion = length(textureLoad(motion_tex, coord, 0).xy - camera_px);
            let base = vec2<i32>(floor(own - 0.5));
            var best = 1e9;
            for (var j = 0; j < 4; j++) {
                let c = clamp(base + vec2<i32>(j & 1, j >> 1), vec2<i32>(0), dims - 1);
                let was = textureLoad(prev_depth_tex, c, 0);
                best = min(best, abs(was - expect) / max(max(was, expect), 1e-7));
            }
            let tol = 0.015 + 3.0 * (slope / max(here_depth, 1e-7));
            stale = smoothstep(tol, tol * 4.0, best);
        }
    }
    // A still pixel can't be disoccluded; one that moved of itself is
    // judged by its motion instead.
    stale *= smoothstep(0.1, 1.5, length(motion_px)) * (1.0 - smoothstep(0.25, 1.0, own_motion));
    // Where it came from, last frame's motion was this pixel's own, give or
    // take: if not, what is here now wasn't there then.
    let came_from = clamp(vec2<i32>(floor(prev_uv / taa.texel.xy)), vec2<i32>(0), dims - 1);
    let was_moving = textureLoad(prev_motion_tex, came_from, 0).xy;
    let uncovered = smoothstep(0.75, 3.0, length(was_moving - motion_px));

    let px_motion = length(motion_px);
    let gamma = mix(1.8, 1.0, smoothstep(0.35, 5.0, px_motion));
    let round_min = 0.5 * (box_min + cross_min);
    let round_max = 0.5 * (box_max + cross_max);
    let clip_min = max(round_min, mean - gamma * sigma);
    let clip_max = min(round_max, mean + gamma * sigma);

    let hist_rgb = finite(sample_history(prev_uv, hist_scale));
    let hist_y = rgb_to_ycocg(hist_rgb);
    let clipped_y = clip_aabb(clip_min, clip_max, hist_y);
    let clipped = ycocg_to_rgb(clipped_y);

    let contrast = length(sigma) + 1e-2;
    let disocclusion = clamp(length(hist_y - clipped_y) / contrast, 0.0, 1.0);
    let settle = mix(0.06, 0.13, smoothstep(0.15, 3.0, px_motion));
    let reject = max(max(disocclusion, stale), uncovered);
    // How many frames the history holds, less what is rejected of it.
    let had = clamp(textureSampleLevel(history_tex, samp, prev_uv, 0.0).a, 1.0, MOST_FRAMES) * (1.0 - reject);
    // What moves of itself keeps a little less of its history: its
    // neighbourhood changes from frame to frame more than the camera's
    // motion alone would change it.
    let cur_weight = max(max(mix(settle, 0.85, reject), 1.0 / (had + 1.0)), 0.22 * smoothstep(0.5, 4.0, own_motion));
    // Luma-weighted blend keeps fireflies from smearing.
    let wc = cur_weight / (1.0 + luma(current_f));
    let wh = (1.0 - cur_weight) / (1.0 + luma(clipped));
    let resolved = (current_f * wc + clipped * wh) / max(wc + wh, 1e-5);

    out.history = vec4<f32>(resolved, min(had + 1.0, MOST_FRAMES));
    out.present = vec4<f32>(present_pixel(resolved, mean_rgb, exposure), through);
    return out;
}

// The picture an upscaler made (bound as the scene, at the output's size),
// exposed and tone-mapped as the resolve's would be: nothing of TAA's own.
@fragment
fn fs_present(in: VsOut) -> @location(0) vec4<f32> {
    cover_here = cover_at(vec2<i32>(in.clip.xy));
    let scene_out = taa.output.y > 0.5;
    let exposure = select(max(expo[0], 1e-12), max(taa.texel.w, 1e-12), scene_out);
    let scale = exposure / max(taa.texel.w, 1e-12);
    // (Sampled: should the upscaler have made nothing, it is the frame as
    // drawn, smaller, that is stretched to fit.)
    let raw = textureSampleLevel(scene_tex, samp, in.uv, 0.0).rgb;
    var colour = finite(raw * scale);
    if (taa.origin_delta.w > 0.5) {
        return vec4<f32>(select(raw, encode_srgb(raw), taa.output.x > 0.5), 1.0);
    }
    // (Only where the upscaler made the picture: it is the output's size.)
    if (taa.texel.z > 0.0) {
        colour = rcas(vec2<i32>(in.clip.xy), vec2<i32>(textureDimensions(scene_tex)), colour, scale);
    }
    return vec4<f32>(present_color(colour, exposure), 1.0);
}

// Nearly Reinhard, and back: RCAS works on values between 0 and 1.
fn squash(c: vec3<f32>) -> vec3<f32> {
    return c / (1.0 + luma(max(c, vec3<f32>(0.0))));
}

fn unsquash(c: vec3<f32>) -> vec3<f32> {
    return c / max(1.0 - luma(c), 1e-3);
}

// AMD's robust contrast-adaptive sharpening (FSR 1's RCAS), on the
// upscaled picture: the most each pixel can be pushed from its four
// neighbours without going past them, times `texel.z`. DLSS's own
// sharpening is gone from its newer models.
fn rcas(coord: vec2<i32>, dims: vec2<i32>, centre: vec3<f32>, scale: f32) -> vec3<f32> {
    let e = squash(centre);
    let b = squash(finite(textureLoad(scene_tex, clamp(coord + vec2<i32>(0, -1), vec2<i32>(0), dims - 1), 0).rgb * scale));
    let d = squash(finite(textureLoad(scene_tex, clamp(coord + vec2<i32>(-1, 0), vec2<i32>(0), dims - 1), 0).rgb * scale));
    let f = squash(finite(textureLoad(scene_tex, clamp(coord + vec2<i32>(1, 0), vec2<i32>(0), dims - 1), 0).rgb * scale));
    let h = squash(finite(textureLoad(scene_tex, clamp(coord + vec2<i32>(0, 1), vec2<i32>(0), dims - 1), 0).rgb * scale));
    let lo = min(min(b, d), min(f, h));
    let hi = max(max(b, d), max(f, h));
    let hit_min = lo / max(4.0 * hi, vec3<f32>(1e-5));
    let hit_max = (vec3<f32>(1.0) - hi) / min(4.0 * lo - 4.0, vec3<f32>(-1e-5));
    let lobes = max(-hit_min, hit_max);
    // (AMD's limit, 0.25 - 1/16, keeps it from ringing.)
    let lobe = max(-0.1875, min(max(lobes.r, max(lobes.g, lobes.b)), 0.0)) * clamp(taa.texel.z, 0.0, 1.0);
    let sharp = (lobe * (b + d + f + h) + e) / (4.0 * lobe + 1.0);
    return max(unsquash(sharp), vec3<f32>(0.0));
}

// For FSR: how far each pixel is to go by this frame rather than the ones
// before (its reactive mask, at the render size), more the more the surface
// moved beyond the camera's motion: a swaying plant or a walking body, whose
// neighbourhood the history doesn't follow as well. (FSR takes what has no
// motion of its own as still, and what does with its history; where the
// history is wrong it trails.)
const REACTIVE_MOST: f32 = 0.3;

@fragment
fn fs_reactive(in: VsOut) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(in.clip.xy);
    let depth = textureLoad(depth_tex, coord, 0);
    if (depth <= 1e-7) {
        return vec4<f32>(0.0);
    }
    let own = length(textureLoad(motion_tex, coord, 0).xy - camera_motion(in.uv, coord, depth));
    return vec4<f32>(REACTIVE_MOST * smoothstep(0.5, 4.0, own));
}
