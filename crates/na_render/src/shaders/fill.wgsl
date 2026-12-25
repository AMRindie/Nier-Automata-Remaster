// Before a frame handed to another renderer is smoothed (TAA, DLSS, FSR):
// the pixels where we drew nothing, next to ones where we did, take the
// colour and motion of those. The reader's sky goes behind ours later, so
// what is there now only matters where the smoothing blends it into an
// edge: black there made every edge against the reader's sky darker, by
// however much more of the black the upscaler took in than the settled
// coverage said (a black outline round everything, 2026-11-05). With the
// surface's own colour behind it, an edge blends the surface with itself.
//
// Each pixel looks out in eight directions, one ring at a time, up to
// `RINGS` pixels away, and takes the average of the surface pixels on the
// nearest ring that has any. Further from any surface it stays as it was.

@group(0) @binding(0) var scene_tex: texture_2d<f32>;
@group(0) @binding(1) var depth_tex: texture_depth_2d;
@group(0) @binding(2) var motion_tex: texture_2d<f32>;

const RINGS: i32 = 3;

struct Filled {
    @location(0) colour: vec4<f32>,
    @location(1) motion: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) at: vec4<f32>) -> Filled {
    let dims = vec2<i32>(textureDimensions(depth_tex));
    let here = vec2<i32>(at.xy);
    let own = textureLoad(scene_tex, here, 0);
    var out: Filled;
    out.colour = own;
    out.motion = textureLoad(motion_tex, here, 0);
    if textureLoad(depth_tex, here, 0) > 0.0 {
        return out;
    }
    for (var ring = 1; ring <= RINGS; ring++) {
        var colour = vec3<f32>(0.0);
        var motion = vec2<f32>(0.0);
        var count = 0.0;
        for (var j = 0; j < 8; j++) {
            let way = vec2<i32>(select(select(0, 1, j == 1 || j == 2 || j == 3), -1, j == 5 || j == 6 || j == 7), select(select(0, 1, j == 3 || j == 4 || j == 5), -1, j == 7 || j == 0 || j == 1));
            let c = here + way * ring;
            if any(c < vec2<i32>(0)) || any(c >= dims) {
                continue;
            }
            if textureLoad(depth_tex, c, 0) > 0.0 {
                colour += textureLoad(scene_tex, c, 0).rgb;
                motion += textureLoad(motion_tex, c, 0).xy;
                count += 1.0;
            }
        }
        if count > 0.0 {
            // (Alpha as it was: the sky's.)
            out.colour = vec4<f32>(colour / count, own.a);
            out.motion = vec4<f32>(motion / count, 0.0, 0.0);
            return out;
        }
    }
    return out;
}
