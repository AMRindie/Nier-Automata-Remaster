// Reflections from the screen (the reflection type "SSR"): what a surface
// mirrors, found by walking the mirrored way over the picture's depth (this
// frame's, as the depth pre-pass laid it down) and taking the colour where
// the walk goes behind a surface from the frame before's picture, where
// that place was then. Where the walk leaves the picture, or finds nothing,
// the surface mirrors what it did (the place's cube maps, or the sky).
// Stands in for rt_reflect.wgsl in the lit pass's pipelines of that kind;
// needs frame.wgsl and guides.wgsl beside it.

@group(3) @binding(0) var ssr_colour: texture_2d<f32>;
@group(3) @binding(1) var ssr_depth: texture_depth_2d;
@group(3) @binding(2) var ssr_sampler: sampler;

// How many steps a walk takes, and how far it reaches at most (m).
const SSR_STEPS: i32 = 32;
const SSR_REACH: f32 = 80.0;

// How far from the eye what the depth shows at pixel `c` is (m), and its
// place in the world; a very long way where it shows nothing.
fn ssr_at(c: vec2<i32>, size: vec2<f32>) -> vec4<f32> {
    let d = textureLoad(ssr_depth, c, 0);
    if d <= 0.0 {
        return vec4<f32>(0.0, 0.0, 0.0, 1e9);
    }
    let uv = (vec2<f32>(c) + 0.5) / size;
    let h = frame.inv_view_rot * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);
    let rel = h.xyz / h.w;
    return vec4<f32>(frame.camera_pos.xyz + rel, length(rel));
}

// Where `q` falls on the picture (uv, 0 to 1), and whether it is in front
// of the eye.
fn ssr_screen(q: vec3<f32>) -> vec3<f32> {
    let clip = frame.view_proj * vec4<f32>(q, 1.0);
    if clip.w <= 1e-4 {
        return vec3<f32>(-1.0, -1.0, 0.0);
    }
    let n = clip.xy / clip.w;
    return vec3<f32>(n.x * 0.5 + 0.5, 0.5 - n.y * 0.5, 1.0);
}

// What a surface at `p` mirrors along `way`, no further than `reach`
// metres: the light from what the walk meets (rgb) and how sure that is
// (w, 0 to 1: less near the picture's edges and the walk's end); w 0 where
// it met nothing on the picture. `seed`: where on its first step it starts.
fn traced_reflection(p: vec3<f32>, way: vec3<f32>, reach: f32, seed: u32) -> vec4<f32> {
    let size = frame.jitter.zw;
    let far = min(reach, SSR_REACH);
    let start = f32(seed & 0xffffu) / 65535.0;
    var before = 0.0;
    for (var i = 1; i <= SSR_STEPS; i++) {
        // Steps growing with the distance: finer near, where what is
        // mirrored is seen largest.
        let s = (f32(i) - 1.0 + start) / f32(SSR_STEPS);
        let t = far * s * s + 0.05;
        let q = p + way * t;
        let at = ssr_screen(q);
        if at.z < 0.5 || any(at.xy < vec2<f32>(0.0)) || any(at.xy > vec2<f32>(1.0)) {
            return vec4<f32>(0.0);
        }
        let c = vec2<i32>(at.xy * size);
        let there = ssr_at(c, size);
        let along = distance(q, frame.camera_pos.xyz);
        let behind = along - there.w;
        // Gone behind what the picture shows here, by less than the step
        // (more: it passed behind something in front, whose back is not
        // on the picture).
        if behind > 0.02 + 0.002 * along {
            if behind > max(0.4, (t - before) * 2.0) {
                return vec4<f32>(0.0);
            }
            // Closer to where it went behind, by halving.
            var lo = before;
            var hi = t;
            var hit = c;
            for (var k = 0; k < 5; k++) {
                let mid = (lo + hi) * 0.5;
                let m = p + way * mid;
                let on = ssr_screen(m);
                let mc = vec2<i32>(clamp(on.xy, vec2<f32>(0.0), vec2<f32>(0.9999)) * size);
                if distance(m, frame.camera_pos.xyz) > ssr_at(mc, size).w {
                    hi = mid;
                    hit = mc;
                } else {
                    lo = mid;
                }
            }
            // What is there, where it was in the frame before's picture.
            let place = ssr_at(hit, size).xyz;
            let was = frame.prev_view_proj * vec4<f32>(place, 1.0);
            if was.w <= 1e-4 {
                return vec4<f32>(0.0);
            }
            let uv = vec2<f32>(was.x / was.w * 0.5 + 0.5, 0.5 - was.y / was.w * 0.5);
            if any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) {
                return vec4<f32>(0.0);
            }
            let colour = textureSampleLevel(ssr_colour, ssr_sampler, uv, 0.0).rgb;
            // Surer away from the picture's edges and the walk's end.
            let edge = min(min(uv.x, 1.0 - uv.x), min(uv.y, 1.0 - uv.y));
            let sure = smoothstep(0.0, 0.08, edge) * (1.0 - smoothstep(0.75, 1.0, hi / far));
            guide_hit = hi;
            return vec4<f32>(select(vec3<f32>(0.0), colour, all(abs(colour) < vec3<f32>(1e30))), sure);
        }
        before = t;
    }
    return vec4<f32>(0.0);
}
