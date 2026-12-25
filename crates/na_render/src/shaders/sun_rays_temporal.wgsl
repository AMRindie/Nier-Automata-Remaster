// The rays towards the sun, added up over frames (appended to the sun mask's
// shader on a device that traces rays; see sun_mask.wgsl).
//
// A pixel sends one or two rays a frame (one pixel in four sends two, at
// `low`), each to another spot of the sun's disc. One frame's are noise: a
// grain in every soft edge. So each pixel keeps what its rays found over
// the frames before, at the same place in the world (found by the frame
// before's view), and adds this frame's to it, up to `RAYS_KEPT` rays'
// worth. Where the place was out of sight the frame before, it starts
// afresh.
//
// What is kept is held within what this frame's rays about the pixel say,
// give or take how much they vary: where a shadow has moved off, the rays
// about agree that the sun is there and what was kept goes; inside a soft
// edge they vary and it stays. Sharing the frame before's with the
// pixel's neighbours by depth (the bilinear four) tells a surface from what
// is behind it, so nothing is kept across an edge.
//
// Reads (group 1): the depth, `rays_in` (binding 7: fs_mask_rays's second
// picture, x what this frame's rays found and y how many were sent, in
// quarters) and `rays_before` (binding 8: this pass's picture of the frame
// before). Writes: x the share of the sun the rays find clear, y how many
// rays that is of, z how far the place is from the eye (for the next
// frame's check that it is the same place).

const RAYS_KEPT: f32 = 24.0;

struct KeptOut {
    @location(0) rays: vec4<f32>,
    // The lamps' light reaching the pixel, kept over frames likewise (rgb),
    // and how many frames that is of, in sixteenths (a).
    @location(1) lamps: vec4<f32>,
};

@fragment
fn fs_rays_temporal(@builtin(position) at: vec4<f32>) -> KeptOut {
    return KeptOut(rays_kept_at(at), lamps_kept_at(at));
}

// How many frames the lamps' rays are added up over.
const LAMP_FRAMES: f32 = 16.0;

// This frame's rays towards the lamps (`lamps_in`) added to the frames
// before's at the same place (`lamps_before`), held within what this
// frame's about the pixel say.
fn lamps_kept_at(at: vec4<f32>) -> vec4<f32> {
    let coord = vec2<i32>(at.xy);
    let own = textureLoad(lamps_in, coord, 0);
    let depth = textureLoad(scene_depth, coord, 0);
    if depth <= 0.0 || own.a < 0.5 || lamps.count.z < 0.5 {
        return vec4<f32>(own.rgb, select(0.0, 1.0 / LAMP_FRAMES, own.a > 0.5));
    }
    let last = vec2<i32>(textureDimensions(scene_depth)) - 1;
    let size = vec2<f32>(last + 1);
    let here = world_at(coord, depth, size);
    // What this frame's about the pixel, on its surface, allow.
    var low = vec3<f32>(1.0);
    var high = vec3<f32>(0.0);
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let c = clamp(coord + vec2<i32>(dx, dy), vec2<i32>(0), last);
            let d = textureLoad(scene_depth, c, 0);
            let there = textureLoad(lamps_in, c, 0);
            if there.a > 0.5 && abs(d - depth) < 0.03 * depth {
                low = min(low, there.rgb);
                high = max(high, there.rgb);
            }
        }
    }
    var kept = vec3<f32>(0.0);
    var frames = 0.0;
    if frame.prev_eye.w > 0.5 && frame.counter.y > 0.5 {
        let clip = frame.prev_view_rel * vec4<f32>(here - frame.prev_eye.xyz, 1.0);
        if clip.w > 0.0 {
            let uv = vec2<f32>(clip.x / clip.w * 0.5 + 0.5, 0.5 - clip.y / clip.w * 0.5);
            let was = distance(here, frame.prev_eye.xyz);
            let p = uv * size - 0.5;
            let base = vec2<i32>(floor(p));
            let f = fract(p);
            var weight = 0.0;
            for (var j = 0; j < 4; j++) {
                let o = vec2<i32>(j & 1, j >> 1);
                let c = base + o;
                if c.x < 0 || c.y < 0 || c.x > last.x || c.y > last.y {
                    continue;
                }
                // The same place, by the rays' record of how far it was.
                let t = textureLoad(rays_before, c, 0);
                let l = textureLoad(lamps_before, c, 0);
                let bilinear = select(1.0 - f.x, f.x, o.x == 1) * select(1.0 - f.y, f.y, o.y == 1);
                let w = bilinear * select(0.0, 1.0, abs(t.z - was) < 0.03 * was + 0.02 && l.a > 0.0);
                kept += w * l.rgb;
                frames += w * l.a * LAMP_FRAMES;
                weight += w;
            }
            if weight > 0.05 {
                kept /= weight;
                frames /= weight;
            } else {
                frames = 0.0;
            }
        }
    }
    if frames < 0.5 {
        return vec4<f32>(own.rgb, 1.0 / LAMP_FRAMES);
    }
    let give = 0.08 + 0.3 / sqrt(frames);
    let held = clamp(kept, low - give, high + give);
    let all = min(frames + 1.0, LAMP_FRAMES);
    return vec4<f32>(mix(held, own.rgb, 1.0 / all), all / LAMP_FRAMES);
}

fn rays_kept_at(at: vec4<f32>) -> vec4<f32> {
    let coord = vec2<i32>(at.xy);
    let depth = textureLoad(scene_depth, coord, 0);
    if depth <= 0.0 {
        return vec4<f32>(1.0, 0.0, 0.0, 0.0);
    }
    let last = vec2<i32>(textureDimensions(scene_depth)) - 1;
    let size = vec2<f32>(last + 1);
    let here = world_at(coord, depth, size);
    let far = distance(here, frame.camera_pos.xyz);
    let own = textureLoad(rays_in, coord, 0);
    let sent = own.y * 4.0;
    // This frame's rays about the pixel, five by five, on its surface (by
    // depth): how much they let through and how much that varies. (Three by
    // three was tried where every pixel sends: too few to clear what was
    // kept, and deep shade stayed a hundredth lit, more one frame than the
    // next.)
    var sum = 0.0;
    var squares = 0.0;
    var count = 0.0;
    // And of every pixel about that sent, the likest by depth counting most:
    // for a pixel none is alike to (a leaf, a twig, a blade).
    var likest = 0.0;
    var likeness = 0.0;
    for (var dy = -2; dy <= 2; dy++) {
        for (var dx = -2; dx <= 2; dx++) {
            let c = clamp(coord + vec2<i32>(dx, dy), vec2<i32>(0), last);
            let there = textureLoad(rays_in, c, 0);
            let d = textureLoad(scene_depth, c, 0);
            let k = select(0.0, 1.0, there.y > 0.01 && abs(d - depth) < 0.03 * depth);
            sum += k * there.x;
            squares += k * there.x * there.x;
            count += k;
            let off = abs(d - depth) / (0.03 * depth);
            let alike = select(0.0, exp(-off * off) + 1e-4, there.y > 0.01 && d > 0.0);
            likest += alike * there.x;
            likeness += alike;
        }
    }
    let mean = sum / max(count, 1.0);
    let spread = sqrt(max(squares / max(count, 1.0) - mean * mean, 0.0));

    // The frame before's, at the same place.
    var kept = 0.0;
    var kept_rays = 0.0;
    if frame.prev_eye.w > 0.5 && frame.counter.y > 0.5 {
        let clip = frame.prev_view_rel * vec4<f32>(here - frame.prev_eye.xyz, 1.0);
        if clip.w > 0.0 {
            let uv = vec2<f32>(clip.x / clip.w * 0.5 + 0.5, 0.5 - clip.y / clip.w * 0.5);
            let was = distance(here, frame.prev_eye.xyz);
            let p = uv * size - 0.5;
            let base = vec2<i32>(floor(p));
            let f = fract(p);
            var weight = 0.0;
            for (var j = 0; j < 4; j++) {
                let o = vec2<i32>(j & 1, j >> 1);
                let c = base + o;
                if c.x < 0 || c.y < 0 || c.x > last.x || c.y > last.y {
                    continue;
                }
                let t = textureLoad(rays_before, c, 0);
                let bilinear = select(1.0 - f.x, f.x, o.x == 1) * select(1.0 - f.y, f.y, o.y == 1);
                let w = bilinear * select(0.0, 1.0, abs(t.z - was) < 0.03 * was + 0.02);
                kept += w * t.x;
                kept_rays += w * t.y;
                weight += w;
            }
            if weight > 0.05 {
                kept /= weight;
                kept_rays /= weight;
            } else {
                kept_rays = 0.0;
            }
        }
    }
    if kept_rays > 0.0 && count > 0.0 {
        // Held within this frame's about it, give or take how sure their
        // mean is (at `low` a few pixels about send, other ones each frame,
        // and held to so few the kept value jumped about from frame to
        // frame); trusted the less the further it had to be moved.
        let give = 1.25 * spread + 0.03 + 0.3 * inverseSqrt(count);
        let held = clamp(kept, mean - give, mean + give);
        if abs(held - kept) > 0.15 {
            kept_rays = min(kept_rays, 4.0);
        }
        kept = held;
    }
    if sent > 0.0 {
        // (Fewer where Ray Reconstruction adds them up after.)
        let all = min(kept_rays + sent, select(RAYS_KEPT, RAYS_KEPT / 3.0, denoised_after()));
        return vec4<f32>(mix(kept, own.x, sent / (kept_rays + sent)), all, far, 0.0);
    }
    if kept_rays > 0.0 {
        return vec4<f32>(kept, kept_rays, far, 0.0);
    }
    // Neither sent nor kept anything (at `low`, where the place has just
    // come into view, and every frame on what sways, whose place is never
    // the same): what the rays about it on its surface found this frame;
    // none on it, those of the likest depth about; the sun only if none
    // was sent anywhere about. (The sun whenever none on its surface had
    // sent: leaves, twigs and grass in the shade glittered with specks of
    // sunlight at `low`, 2026-10-26.)
    if count > 0.0 {
        return vec4<f32>(mean, 0.0, far, 0.0);
    }
    return vec4<f32>(select(1.0, likest / max(likeness, 1e-6), likeness > 0.0), 0.0, far, 0.0);
}
