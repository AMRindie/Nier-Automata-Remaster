// Turning exposed light into a displayable image: the Purkinje shift, then Uchimura's "Gran Turismo"
// tone curve. Prepended to taa.wgsl.

const GT_MAX: f32 = 1.0;
const GT_CONTRAST: f32 = 1.0;
const GT_LINEAR_START: f32 = 0.22;
const GT_LINEAR_LEN: f32 = 0.4;
const GT_TOE: f32 = 1.33;
const GT_PEDESTAL: f32 = 0.0;

fn gt_tonemap_channel(x: f32) -> f32 {
    let m = GT_LINEAR_START;
    let a = GT_CONTRAST;
    let p = GT_MAX;
    let l0 = ((p - m) * GT_LINEAR_LEN) / a;
    let s0 = m + l0;
    let s1 = m + a * l0;
    let c2 = (a * p) / (p - s1);
    let toe = m * pow(max(x, 0.0) / m, GT_TOE) + GT_PEDESTAL;
    let lin = m + a * (x - m);
    let shoulder = p - (p - s1) * exp(-c2 * (x - s0) / p);
    let w0 = 1.0 - smoothstep(0.0, m, x);
    let w2 = step(s0, x);
    let w1 = 1.0 - w0 - w2;
    return toe * w0 + lin * w1 + shoulder * w2;
}

fn gt_tonemap(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    return vec3<f32>(gt_tonemap_channel(x.r), gt_tonemap_channel(x.g), gt_tonemap_channel(x.b));
}

// Rods take over below ~0.2 cd/m²: colour drains toward a blue-shifted grey.
const SCOTOPIC_WEIGHTS: vec3<f32> = vec3<f32>(0.09, 0.52, 0.39);
const NIGHT_TINT: vec3<f32> = vec3<f32>(0.74, 0.94, 1.35);

fn purkinje(color: vec3<f32>, abs_nits: f32) -> vec3<f32> {
    let rods = 1.0 - smoothstep(-2.4, 0.5, log2(max(abs_nits, 1e-6)));
    if (rods <= 0.001) {
        return color;
    }
    let scotopic = dot(max(color, vec3<f32>(0.0)), SCOTOPIC_WEIGHTS);
    return mix(color, NIGHT_TINT * scotopic, rods);
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn encode_srgb(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}
