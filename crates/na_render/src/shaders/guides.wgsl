
// What DLSS Ray Reconstruction is told of each pixel's surface besides its
// colour (the lit pass's guided pipelines, `fs_guided`): the colour it
// takes light in (diffuse albedo), what it gives back of light mirrored
// (specular albedo), its normal in the world and its roughness, and how far
// the ray for what it mirrors went. The shading sets them as it goes; what
// sets none is taken for the open sky (NVIDIA's advice: no diffuse, half
// of everything mirrored).
var<private> guide_diffuse: vec3<f32> = vec3<f32>(0.0);
var<private> guide_specular: vec3<f32> = vec3<f32>(0.5);
var<private> guide_normal: vec3<f32> = vec3<f32>(0.0, 1.0, 0.0);
var<private> guide_rough: f32 = 1.0;
var<private> guide_hit: f32 = 0.0;

// The lit pass's outputs with the guides: the colour and motion as always,
// then the guides. The albedos carry the colour's alpha, for what is laid
// over a surface by it.
struct Guided {
    @location(0) colour: vec4<f32>,
    @location(1) motion: vec2<f32>,
    @location(2) diffuse: vec4<f32>,
    @location(3) specular: vec4<f32>,
    @location(4) normal: vec4<f32>,
    @location(5) hit: f32,
};

fn guided(colour: vec4<f32>, motion: vec2<f32>) -> Guided {
    return Guided(
        colour,
        motion,
        vec4<f32>(clamp(guide_diffuse, vec3<f32>(0.0), vec3<f32>(1.0)), colour.a),
        vec4<f32>(clamp(guide_specular, vec3<f32>(0.0), vec3<f32>(1.0)), colour.a),
        vec4<f32>(guide_normal, guide_rough),
        guide_hit,
    );
}

// What a surface gives back of the light round it, seen at `n_v`, for its
// Fresnel at normal incidence `f0` and `alpha` (its roughness squared):
// NVIDIA's `EnvBRDFApprox2` (Ray Tracing Gems, chapter 32), as the DLSS-RR
// guide has it.
fn specular_albedo(f0: vec3<f32>, alpha: f32, n_v: f32) -> vec3<f32> {
    let c = abs(n_v);
    let x = vec4<f32>(1.0, c, c * c, c * c * c);
    let y = vec4<f32>(1.0, alpha, alpha * alpha, alpha * alpha * alpha);
    let m1 = vec2<f32>(0.99044 - 1.28514 * x.y, 1.29678 - 0.755907 * x.y);
    let m2 = vec3<f32>(dot(vec3<f32>(1.0, 2.92338, 59.4188), x.xyw), dot(vec3<f32>(20.3225, -27.0302, 222.592), x.xyw), dot(vec3<f32>(121.563, 626.13, 316.627), x.xyw));
    let m3 = vec2<f32>(0.0365463 + 3.32707 * x.y, 9.0632 - 9.04756 * x.y);
    let m4 = vec3<f32>(dot(vec3<f32>(1.0, 3.59685, -1.36772), x.xzw), dot(vec3<f32>(9.04401, -16.3174, 9.22949), x.xzw), dot(vec3<f32>(5.56589, 19.7886, -20.2123), x.xzw));
    let bias = dot(m1, y.xy) / dot(m2, y.xyw) * clamp(f0.g * 50.0, 0.0, 1.0);
    let scale = dot(m3, y.xy) / dot(m4, y.xyw);
    return f0 * max(scale, 0.0) + max(bias, 0.0);
}
