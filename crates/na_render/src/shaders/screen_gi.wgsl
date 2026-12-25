// Ray-traced global illumination's pixels, beside the ray world they are
// traced in: what `screen_trace` (ddgi_update.wgsl) and `screen_path`
// (path.wgsl) share, and `screen_filter`. Needs frame.wgsl.

struct Screen {
    // The frame before's view and projection, and where its eye was.
    prev_view_proj: mat4x4<f32>,
    prev_camera: vec4<f32>,
    // x: the frame's number, y: the fewest frames a pixel's light is
    // made of (as a share: the most a new frame counts), z: 1 if there is
    // a frame before to keep from; w: how far a ray goes (path.wgsl).
    params: vec4<f32>,
    // Path tracing's (path.wgsl): how many bounces (x), and how strongly
    // a surface met gives back its colour (y). z: how many rays a pixel
    // sends a frame (`screen_trace`).
    path: vec4<f32>,
};
@group(2) @binding(0) var<uniform> screen: Screen;
@group(2) @binding(1) var screen_depth: texture_depth_2d;
// `screen_trace`: what the frame before kept (light and distance; mean
// light, mean squared light and frames), and where this one's goes; and
// each pixel's plane (xyz) for the filter.
@group(2) @binding(2) var kept: texture_2d<f32>;
@group(2) @binding(3) var keeping: texture_storage_2d<rgba16float, write>;
@group(2) @binding(6) var kept_moments: texture_2d<f32>;
@group(2) @binding(7) var keeping_moments: texture_storage_2d<rgba16float, write>;
@group(2) @binding(8) var planes_out: texture_storage_2d<rgba16float, write>;
// `screen_filter`: what it averages, where it writes, how far apart its
// taps are (x, in pixels), and the planes and moments `screen_trace` left.
@group(2) @binding(5) var gathered: texture_2d<f32>;
@group(2) @binding(4) var smoothed: texture_storage_2d<rgba16float, write>;
@group(2) @binding(9) var moments: texture_2d<f32>;
@group(2) @binding(10) var planes: texture_2d<f32>;
struct Step {
    size: vec4<f32>,
};
@group(2) @binding(11) var<uniform> step: Step;

// Where the pixel at `coord`, `depth` deep, is in the world.
fn screen_world(coord: vec2<i32>, depth: f32, size: vec2<f32>) -> vec3<f32> {
    let uv = (vec2<f32>(coord) + 0.5) / size;
    let h = frame.inv_view_rot * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0);
    return frame.camera_pos.xyz + h.xyz / h.w;
}

// The plane of the surface at `coord`, from the neighbour on each axis
// nearer in depth, turned towards the eye.
fn screen_normal(coord: vec2<i32>, depth: f32, here: vec3<f32>, size: vec2<f32>) -> vec3<f32> {
    let last = vec2<i32>(size) - 1;
    let left = clamp(coord - vec2<i32>(1, 0), vec2<i32>(0), last);
    let right = clamp(coord + vec2<i32>(1, 0), vec2<i32>(0), last);
    let up = clamp(coord - vec2<i32>(0, 1), vec2<i32>(0), last);
    let down = clamp(coord + vec2<i32>(0, 1), vec2<i32>(0), last);
    let d_left = textureLoad(screen_depth, left, 0);
    let d_right = textureLoad(screen_depth, right, 0);
    let d_up = textureLoad(screen_depth, up, 0);
    let d_down = textureLoad(screen_depth, down, 0);
    var across = screen_world(right, d_right, size) - here;
    if abs(d_left - depth) < abs(d_right - depth) {
        across = here - screen_world(left, d_left, size);
    }
    var along = screen_world(down, d_down, size) - here;
    if abs(d_up - depth) < abs(d_down - depth) {
        along = here - screen_world(up, d_up, size);
    }
    var normal = cross(along, across);
    let length2 = dot(normal, normal);
    let to_eye = frame.camera_pos.xyz - here;
    normal = select(normalize(to_eye), normal * inverseSqrt(max(length2, 1e-30)), length2 > 1e-30);
    return select(normal, -normal, dot(normal, to_eye) < 0.0);
}

// The picture's pixel that pixel `id` of the targets traces from: the
// top-left of its 2x2 block where they are half the picture's size, itself
// where they are the whole.
fn screen_pixel(id: vec2<u32>, full: vec2<i32>) -> vec2<i32> {
    let step = max(vec2<i32>(round(vec2<f32>(full) / vec2<f32>(textureDimensions(kept)))), vec2<i32>(1));
    return min(vec2<i32>(id) * step, full - 1);
}

// Nothing here (the sky): far off.
const SCREEN_NONE: f32 = 1.0e6;
const LUMA: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);

// Keeps `light` (this frame's light on the surface at `here`, facing
// `normal`, `far` from the eye) at half-size pixel `pixel`, with what the same
// place had the frame before; `prior` (the probes' light there) stands
// for it while a pixel has kept little.
fn keep_light(pixel: vec2<u32>, here: vec3<f32>, normal: vec3<f32>, far: f32, light: vec3<f32>, prior: vec3<f32>) {
    let half = textureDimensions(kept);
    let luma = dot(light, LUMA);
    // What the same place had the frame before: from the four pixels
    // about where it was then, those that held the same surface (about as
    // far from that frame's eye, facing about the same way), each by how
    // near.
    var before = vec3<f32>(0.0);
    var before_moments = vec3<f32>(0.0);
    var found = 0.0;
    if screen.params.z > 0.5 {
        let clip = screen.prev_view_proj * vec4<f32>(here, 1.0);
        if clip.w > 0.0 {
            let uv = vec2<f32>(clip.x / clip.w * 0.5 + 0.5, 0.5 - clip.y / clip.w * 0.5);
            let at = uv * vec2<f32>(half) - 0.5;
            let base = vec2<i32>(floor(at));
            let f = fract(at);
            let expected = distance(here, screen.prev_camera.xyz);
            for (var j = 0; j < 4; j++) {
                let o = vec2<i32>(j & 1, j >> 1);
                let c = base + o;
                if any(c < vec2<i32>(0)) || any(c >= vec2<i32>(half)) {
                    continue;
                }
                let t = textureLoad(kept, c, 0);
                if abs(t.a - expected) > 0.03 * expected + 0.05 {
                    continue;
                }
                let w = select(1.0 - f.x, f.x, o.x == 1) * select(1.0 - f.y, f.y, o.y == 1) + 1e-3;
                before += t.rgb * w;
                before_moments += textureLoad(kept_moments, c, 0).xyz * w;
                found += w;
            }
        }
    }
    // With nothing kept (just come into view), this frame's ray alone: the
    // filter weighs such a pixel by how little it has kept, so that what
    // is about it stands for it. (The probes' light stood in for it before,
    // which under a roof is far brighter than what the rays find: every
    // edge the drifting camera uncovered glowed, 2026-11-02.)
    var kept_light = light;
    var kept_moments_now = vec3<f32>(luma, luma * luma, 1.0);
    if found > 0.0 && !raw_light() {
        let had = before_moments / found;
        let frames = min(had.z + 1.0, select(32.0, 6.0, denoised_after()));
        let new_share = max(1.0 / frames, screen.params.y);
        kept_light = mix(before / found, light, new_share);
        kept_moments_now = vec3<f32>(mix(had.xy, vec2<f32>(luma, luma * luma), new_share), frames);
    }
    textureStore(keeping, pixel, vec4<f32>(kept_light, far));
    textureStore(keeping_moments, pixel, vec4<f32>(kept_moments_now, 0.0));
    textureStore(planes_out, pixel, vec4<f32>(normal, far));
}

@compute @workgroup_size(8, 8)
fn screen_filter(@builtin(global_invocation_id) id: vec3<u32>) {
    let half = vec2<i32>(textureDimensions(gathered));
    let coord = vec2<i32>(id.xy);
    if coord.x >= half.x || coord.y >= half.y {
        return;
    }
    let middle = textureLoad(gathered, coord, 0);
    if middle.a >= SCREEN_NONE || raw_light() {
        textureStore(smoothed, coord, middle);
        return;
    }
    let plane = textureLoad(planes, coord, 0);
    let m = textureLoad(moments, coord, 0);
    // How much the pixel's light still varies: from its own frames where
    // it has a few, else taken to vary a great deal.
    let variance = select(1.0, max(m.y - m.x * m.x, 0.0), m.z >= 4.0);
    let luma = dot(middle.rgb, LUMA);
    let spread = 4.0 * sqrt(variance) + 1e-3;
    let gap = i32(step.size.x);
    var sum = vec3<f32>(0.0);
    var weight = 0.0;
    let kernel = array<f32, 3>(0.375, 0.25, 0.0625);
    for (var dy = -2; dy <= 2; dy++) {
        for (var dx = -2; dx <= 2; dx++) {
            let c = coord + vec2<i32>(dx, dy) * gap;
            if any(c < vec2<i32>(0)) || any(c >= half) {
                continue;
            }
            let t = textureLoad(gathered, c, 0);
            let q = textureLoad(planes, c, 0);
            // The same surface: about as far away, facing about the same way.
            let same = select(0.0, 1.0, abs(t.a - middle.a) < 0.02 * middle.a + 0.03) * pow(max(dot(q.xyz, plane.xyz), 0.0), 32.0);
            let alike = exp(-abs(dot(t.rgb, LUMA) - luma) / spread);
            // What has kept few frames (just come into view) counts for
            // little beside what has kept many: it stands on the probes'
            // light, which isn't the rays', and made a bright rim round
            // whatever the drifting camera uncovered, 2026-11-02.
            let kept_for = clamp(textureLoad(moments, c, 0).z / 8.0, 0.05, 1.0);
            let w = kernel[abs(dx)] * kernel[abs(dy)] * same * alike * kept_for;
            sum += t.rgb * w;
            weight += w;
        }
    }
    textureStore(smoothed, coord, vec4<f32>(select(middle.rgb, sum / weight, weight > 1e-6), middle.a));
}
