// What is handed to another renderer beside our anti-aliased picture, made
// as steady as the picture: how much of each of its pixels is ours, and our
// fog. Drawn at the reader's size, after the frame.
//
// The frame is drawn on a jittered grid, and its depth and fog with it: read
// as they are, the edge where the reader's sky shows through and the fog's
// edges moved by a fraction of a pixel every frame, and the reader drew them
// a whole pixel this way or that. So each is added up over frames as the
// picture is: last frame's, reprojected by the motion vectors, kept within
// what this frame's neighbourhood allows, a share of this frame's mixed in.
//
// Coverage: 1 where the pixel is all ours, 0 where we drew nothing. The
// picture behind ours is black, so an edge pixel's colour is ours times its
// coverage, and the picture is divided by it on the way out (taa.wgsl).
// Beside it, whether the pixel is handed over as ours: decided with some
// give either way, and kept from frame to frame, since the settled coverage
// still wavers a little with the jitter's cycle, and a pixel near the line
// went from ours to the reader's sky and back.

struct Settle {
    // Our pixels to one of the reader's (xy), and how far this frame's
    // jitter moved our picture, in our pixels (zw).
    read: vec4<f32>,
    // x: 1 if the frame before's are there to keep; y: 1 if there is fog
    // to hand over.
    flags: vec4<f32>,
};
@group(0) @binding(0) var<uniform> settle: Settle;
@group(0) @binding(1) var depth_tex: texture_depth_2d;
@group(0) @binding(2) var motion_tex: texture_2d<f32>;
@group(0) @binding(3) var fog_tex: texture_2d<f32>;
@group(0) @binding(4) var fog_history: texture_2d<f32>;
@group(0) @binding(5) var cover_history: texture_2d<f32>;
@group(0) @binding(6) var samp: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

struct Settled {
    @location(0) fog: vec4<f32>,
    @location(1) fog_kept: vec4<f32>,
    @location(2) cover: vec4<f32>,
};

// How much of a frame's share goes in each frame.
const COVER_SHARE: f32 = 0.1;
const FOG_SHARE: f32 = 0.2;
// A pixel becomes ours above the first coverage, and stops being ours below
// the second; one with no history is ours above the third. Low, so that a
// blade of grass thinner than a pixel isn't lost against the reader's sky
// (it is drawn a pixel wide instead, its colour its own).
const COVER_ON: f32 = 0.3;
const COVER_OFF: f32 = 0.1;
const COVER_FIRST: f32 = 0.2;

@fragment
fn fs_main(@builtin(position) at: vec4<f32>) -> Settled {
    let dims = vec2<i32>(textureDimensions(depth_tex));
    let out_dims = vec2<f32>(textureDimensions(cover_history));
    // Where the reader's pixel is in our jittered picture.
    let here = at.xy * settle.read.xy + settle.read.zw;
    let corner = here - 0.5;
    let base = vec2<i32>(floor(corner));
    let f = corner - floor(corner);
    // This frame's coverage there, as near as its pixels say; and its fog,
    // of our surfaces alone and of the sky alone. (Our fog leaves the sky
    // be, which has the reader's own: a mix of the two over an edge that is
    // ours lays half the fog on our surface, and in thick fog a far tower
    // got a dark outline.)
    var cover = 0.0;
    var fog_ours = vec4<f32>(0.0);
    var fog_sky = vec4<f32>(0.0);
    var sky_weight = 0.0;
    for (var j = 0; j < 4; j++) {
        let o = vec2<i32>(j & 1, j >> 1);
        let c = clamp(base + o, vec2<i32>(0), dims - 1);
        let ours = select(0.0, 1.0, textureLoad(depth_tex, c, 0) > 0.0);
        let w = select(1.0 - f.x, f.x, o.x == 1) * select(1.0 - f.y, f.y, o.y == 1);
        let g = textureLoad(fog_tex, c, 0);
        cover += ours * w;
        fog_ours += g * (ours * w);
        fog_sky += g * ((1.0 - ours) * w);
        sky_weight += (1.0 - ours) * w;
    }
    // What the neighbourhood allows, of ours and of the sky, and the
    // nearest surface's motion.
    let centre = vec2<i32>(floor(here));
    var cover_low = 1.0;
    var cover_high = 0.0;
    var ours_low = vec4<f32>(1e9);
    var ours_high = vec4<f32>(-1e9);
    var sky_low = vec4<f32>(1e9);
    var sky_high = vec4<f32>(-1e9);
    var nearest = 0.0;
    var nearest_at = clamp(centre, vec2<i32>(0), dims - 1);
    var open_at = nearest_at;
    for (var j = 0; j < 9; j++) {
        let c = clamp(centre + vec2<i32>(j % 3 - 1, j / 3 - 1), vec2<i32>(0), dims - 1);
        let d = textureLoad(depth_tex, c, 0);
        let g = textureLoad(fog_tex, c, 0);
        if d > 0.0 {
            cover_high = 1.0;
            ours_low = min(ours_low, g);
            ours_high = max(ours_high, g);
        } else {
            cover_low = 0.0;
            sky_low = min(sky_low, g);
            sky_high = max(sky_high, g);
            open_at = c;
        }
        if d > nearest {
            nearest = d;
            nearest_at = c;
        }
    }
    let fog_of_ours = select(textureLoad(fog_tex, nearest_at, 0), fog_ours / max(cover, 1e-6), cover > 1e-3);
    let fog_of_sky = select(textureLoad(fog_tex, open_at, 0), fog_sky / max(sky_weight, 1e-6), sky_weight > 1e-3);
    // Whether the pixel is handed over as ours (see `COVER_ON`).
    var settled = cover;
    var ours = cover > COVER_FIRST;
    // In the reader's pixels.
    let motion = textureLoad(motion_tex, nearest_at, 0).xy / settle.read.xy;
    let was = (at.xy + motion) / out_dims;
    let keep = settle.flags.x > 0.5 && all(was >= vec2<f32>(0.0)) && all(was <= vec2<f32>(1.0));
    if keep {
        let kept = textureSampleLevel(cover_history, samp, was, 0.0);
        settled = mix(clamp(kept.r, cover_low, cover_high), cover, COVER_SHARE);
        ours = settled > select(COVER_ON, COVER_OFF, kept.g > 0.5);
    }
    // The fog of what the pixel is handed over as.
    let had_ours = cover_high > 0.5;
    let had_sky = cover_low < 0.5;
    var fog = fog_of_sky;
    var fog_low = select(ours_low, sky_low, had_sky);
    var fog_high = select(ours_high, sky_high, had_sky);
    if ours && had_ours {
        fog = fog_of_ours;
        fog_low = ours_low;
        fog_high = ours_high;
    } else if ours {
        fog = fog_of_ours;
    }
    var out: Settled;
    out.cover = vec4<f32>(settled, select(0.0, 1.0, ours), 0.0, 1.0);
    out.fog = fog;
    if keep {
        out.fog = mix(clamp(textureSampleLevel(fog_history, samp, was, 0.0), fog_low, fog_high), fog, FOG_SHARE);
    }
    out.fog_kept = out.fog;
    if settle.flags.y < 0.5 {
        // No fog: nothing added, everything through.
        out.fog = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    return out;
}
