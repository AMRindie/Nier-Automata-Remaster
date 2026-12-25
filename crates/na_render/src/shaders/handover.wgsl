// The depth of a frame handed to another renderer, in that renderer's own
// terms, so that it can go on drawing over ours as if it had drawn it:
//
//   r + g: 1 minus its depth buffer's value (which is 0 at its near plane
//          and 1 at its far one): 0 where we drew nothing
//   b + a: its "linear depth", (distance - near) / (far - near)
//
// Each is two half floats, because a texture two devices share can't be
// anything wider: the first is the value as near as a half float comes, the
// second what that left out. Together they are good to 22 bits of whatever
// the value is, and 1 minus the depth is a small number wherever it matters.

//
// And with `fs_with_sun`, in a second picture, how much of the sun reaches
// each pixel (the sun mask's first channel, sun_mask.wgsl; 1 where it holds
// nothing this frame, or we drew nothing): the reader puts it into its own
// shadow mask, which what it draws over ours (footprints, dust) reads.
//
// The pictures handed over are the size the reader shows; ours may have
// been drawn smaller and upscaled (`read`), and on a jittered grid, which
// each read here takes out. With anti-aliasing, which of the reader's
// pixels are ours goes by the coverage settled over frames (settle.wgsl),
// not by this frame's depth: read as it was, the edge where the reader's
// sky shows moved a pixel this way and that every frame. A pixel that is
// ours (settle.wgsl decides) that we drew nothing in this frame takes the
// depth of the nearest thing beside it.

struct Handover {
    // Our near plane (our depth is near / distance); then its projection's
    // two depth terms: its clip z is p22 * z + p23 for a view-space z, which
    // is minus the distance. And 1 if the sun mask holds this frame's sun.
    ours: vec4<f32>,   // near, p22, p23, sun mask
    // Its near plane, and 1 / (far - near).
    theirs: vec4<f32>,
    // Our pixels to one of the reader's (x, y: below 1 where ours were
    // drawn smaller), and 1 if which pixels are ours goes by the settled
    // coverage.
    read: vec4<f32>,
    // How far this frame's jitter moved our picture, in our pixels.
    shift: vec4<f32>,
};
@group(0) @binding(0) var<uniform> handover: Handover;
@group(0) @binding(1) var depth_tex: texture_depth_2d;
@group(0) @binding(2) var sun_mask: texture_2d<f32>;
// How much of each of the reader's pixels is ours (settle.wgsl).
@group(0) @binding(3) var cover_tex: texture_2d<f32>;
// Our depth as it was before our water: what the reader's effects fade by
// (its water writes no depth). The same as `depth_tex` where no water is.
@group(0) @binding(4) var under_tex: texture_depth_2d;

// Which of our pixels the reader's pixel `at` is, the jitter taken out.
fn ours_at(at: vec4<f32>) -> vec2<i32> {
    let dims = vec2<i32>(textureDimensions(depth_tex));
    return clamp(vec2<i32>(floor(at.xy * handover.read.xy + handover.shift.xy)), vec2<i32>(0), dims - 1);
}

// Our depth where the reader's pixel `at` is, the jitter taken out: the
// four of our pixels round it weighed by nearness where they are of one
// surface (our depth, near / distance, goes evenly across a flat one, so
// that is its very depth there), the nearest of them where not. Taken as
// the nearest pixel's alone, the line where the reader's water meets our
// ground moved with the jitter every frame, and with an upscaler went in
// steps of our pixels, not the reader's.
fn smooth_depth(at: vec4<f32>) -> f32 {
    let dims = vec2<i32>(textureDimensions(depth_tex));
    let corner = at.xy * handover.read.xy + handover.shift.xy - 0.5;
    let base = vec2<i32>(floor(corner));
    let f = corner - floor(corner);
    let d00 = textureLoad(depth_tex, clamp(base, vec2<i32>(0), dims - 1), 0);
    let d10 = textureLoad(depth_tex, clamp(base + vec2<i32>(1, 0), vec2<i32>(0), dims - 1), 0);
    let d01 = textureLoad(depth_tex, clamp(base + vec2<i32>(0, 1), vec2<i32>(0), dims - 1), 0);
    let d11 = textureLoad(depth_tex, clamp(base + vec2<i32>(1, 1), vec2<i32>(0), dims - 1), 0);
    let lo = min(min(d00, d10), min(d01, d11));
    let hi = max(max(d00, d10), max(d01, d11));
    if lo <= 0.0 || hi - lo > 0.02 * hi {
        return textureLoad(depth_tex, ours_at(at), 0);
    }
    return mix(mix(d00, d10, f.x), mix(d01, d11, f.x), f.y);
}

// Our depth at the reader's pixel `at`: see `read`.
fn depth_at(at: vec4<f32>) -> f32 {
    let here = ours_at(at);
    var depth = smooth_depth(at);
    if handover.read.z > 0.5 {
        if textureLoad(cover_tex, vec2<i32>(at.xy), 0).g < 0.5 {
            return 0.0;
        }
        if depth <= 0.0 {
            let dims = vec2<i32>(textureDimensions(depth_tex));
            for (var j = 0; j < 9; j++) {
                let o = vec2<i32>(j % 3 - 1, j / 3 - 1);
                depth = max(depth, textureLoad(depth_tex, clamp(here + o, vec2<i32>(0), dims - 1), 0));
            }
        }
    }
    return depth;
}

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    return depths_at(at);
}

fn depths_at(at: vec4<f32>) -> vec4<f32> {
    let depth = depth_at(at);
    if depth <= 0.0 {
        return vec4<f32>(0.0, 0.0, 1.0, 0.0);
    }
    let distance = handover.ours.x / depth;
    // 1 - (-p22 + p23 / distance), kept away from the far plane itself.
    let short = max(1.0 + handover.ours.y - handover.ours.z / distance, 1e-7);
    var linear = (distance - handover.theirs.x) * handover.theirs.y;
    // Where our water is, the linear depth is what is under it, or the far
    // plane where nothing is (the prologue's sea, 2026-11-04): the reader's
    // effects fade by it, as by its own, which has no water in it. Which
    // pixels are ours, and the depth buffer, still go by the water: taken
    // from under it, the sea with nothing below was left out of the picture.
    let here = ours_at(at);
    let under = textureLoad(under_tex, here, 0);
    if abs(under - textureLoad(depth_tex, here, 0)) > 1e-9 {
        linear = select(1.0, min((handover.ours.x / under - handover.theirs.x) * handover.theirs.y, 1.0), under > 0.0);
    }
    let halves = quantizeToF16(vec2<f32>(short, linear));
    return vec4<f32>(halves.x, short - halves.x, halves.y, linear - halves.y);
}

struct WithSun {
    @location(0) depths: vec4<f32>,
    @location(1) sun: vec4<f32>,
};

@fragment
fn fs_with_sun(@builtin(position) at: vec4<f32>) -> WithSun {
    var out: WithSun;
    out.depths = depths_at(at);
    var sun = 1.0;
    if handover.ours.w > 0.5 && depth_at(at) > 0.0 {
        // Weighed by nearness too, the jitter taken out (see
        // `smooth_depth`): the reader's water and dust lie in it.
        let dims = vec2<i32>(textureDimensions(sun_mask));
        let corner = at.xy * handover.read.xy + handover.shift.xy - 0.5;
        let base = vec2<i32>(floor(corner));
        let f = corner - floor(corner);
        let s = vec4<f32>(
            textureLoad(sun_mask, clamp(base, vec2<i32>(0), dims - 1), 0).r,
            textureLoad(sun_mask, clamp(base + vec2<i32>(1, 0), vec2<i32>(0), dims - 1), 0).r,
            textureLoad(sun_mask, clamp(base + vec2<i32>(0, 1), vec2<i32>(0), dims - 1), 0).r,
            textureLoad(sun_mask, clamp(base + vec2<i32>(1, 1), vec2<i32>(0), dims - 1), 0).r,
        );
        sun = mix(mix(s.x, s.y, f.x), mix(s.z, s.w, f.x), f.y);
    }
    out.sun = vec4<f32>(sun, 0.0, 0.0, 1.0);
    return out;
}

// The depth as an upscaler is given it: in a colour target, at our size.
@fragment
fn fs_depth(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(textureLoad(depth_tex, vec2<i32>(at.xy), 0), 0.0, 0.0, 0.0);
}
