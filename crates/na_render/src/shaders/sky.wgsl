// The sky: one fullscreen triangle at infinity, drawn after the scene in the
// same MSAA pass. Reversed-Z puts infinity at depth 0; GreaterEqual against a
// buffer cleared to 0 passes only where nothing was drawn. Needs frame.wgsl
// and atmosphere.wgsl.

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    var p = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    var out: VsOut;
    out.clip = vec4<f32>(p[vi], 0.0, 1.0);
    out.ndc = p[vi];
    return out;
}

struct Lit {
    @location(0) colour: vec4<f32>,
    // How far the sky here has come since the frame before: by the camera's
    // turn alone, since it is at infinity.
    @location(1) motion: vec2<f32>,
};

@fragment
fn fs_main(in: VsOut) -> Lit {
    return sky(in);
}

// The same, with the open sky's guides for DLSS Ray Reconstruction
// (guides.wgsl), facing the eye.
@fragment
fn fs_guided(in: VsOut) -> Guided {
    let lit = sky(in);
    return guided(lit.colour, lit.motion);
}

fn sky(in: VsOut) -> Lit {
    // Reversed-Z: NDC z = 1 is the near plane, so this point lies along the ray.
    let wp = frame.inv_view_rot * vec4<f32>(in.ndc, 1.0, 1.0);
    let ray = normalize(wp.xyz / wp.w);
    guide_normal = -ray;
    let motion = motion_px(in.clip, frame.prev_view_rel * vec4<f32>(ray, 0.0));
    // A frame handed to someone with a sky of their own: theirs goes
    // behind ours later, and here only the motion is wanted (the colour
    // stays black, which an edge's coverage takes back out: settle.wgsl).
    if frame.before.w > 0.5 {
        return Lit(vec4<f32>(0.0), motion);
    }
    return Lit(vec4<f32>(sky_colour(ray), 1.0), motion);
}

fn sky_colour(ray: vec3<f32>) -> vec3<f32> {
    let sun = normalize(frame.sun_dir.xyz);
    var col = atmosphere(ray, sun);
    // Below the horizon: the sky's own colour, a little darker, so the
    // world's edge reads as distant haze rather than a void.
    col = mix(col, atmosphere(normalize(vec3<f32>(ray.x, 0.02, ray.z)), sun) * 0.6, smoothstep(0.0, -0.05, ray.y));
    col += sun_body(ray, sun);
    if u32(frame.options.x) != 0u {
        // Debug views show raw values; keep the sky out of the way.
        col = vec3<f32>(0.03);
    }
    return col;
}
