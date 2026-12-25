// The finished picture's colours, graded (grade.rs): a mod's look, such as
// Photo Mode's. Reads a copy of the frame, writes the frame. The frame holds
// display (sRGB-encoded) values; light is worked in linear, the look in
// display values, as a colourist's tools do.

struct Grade {
    // brightness (stops), contrast, saturation, temperature
    a: vec4<f32>,
    // tint, fade, vignette, grain
    b: vec4<f32>,
    // sharpen, chromatic, letterbox (width over height; 0 none), strength
    c: vec4<f32>,
    // filter, time (s), width, height
    d: vec4<f32>,
}

@group(0) @binding(0) var frame: texture_2d<f32>;
@group(0) @binding(1) var<uniform> grade: Grade;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
}

fn at(p: vec2<i32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(frame));
    return textureLoad(frame, clamp(p, vec2<i32>(0), size - 1), 0).rgb;
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn to_display(c: vec3<f32>) -> vec3<f32> {
    let k = max(c, vec3<f32>(0.0));
    return select(1.055 * pow(k, vec3<f32>(1.0 / 2.4)) - 0.055, k * 12.92, k <= vec3<f32>(0.0031308));
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// A soft S: more contrast in the middle, ends kept.
fn s_curve(c: vec3<f32>, amount: f32) -> vec3<f32> {
    let s = c * c * (3.0 - 2.0 * c);
    return mix(c, s, amount);
}

fn hash(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(443.897, 441.423));
    let r = q + dot(q, q.yx + 19.19);
    return fract((r.x + r.y) * r.x);
}

// The filters, in display values (see FILTERS in na_script).
fn filtered(c: vec3<f32>, which: u32) -> vec3<f32> {
    let y = luma(c);
    switch which {
        // Black & white, a little of a red filter's look.
        case 1u: { return vec3<f32>(dot(c, vec3<f32>(0.35, 0.5, 0.15))); }
        // Sepia.
        case 2u: {
            return clamp(vec3<f32>(dot(c, vec3<f32>(0.393, 0.769, 0.189)), dot(c, vec3<f32>(0.349, 0.686, 0.168)), dot(c, vec3<f32>(0.272, 0.534, 0.131))), vec3<f32>(0.0), vec3<f32>(1.0));
        }
        // Cinematic: teal shadows, orange highlights, a firmer middle.
        case 3u: {
            let split = mix(vec3<f32>(-0.03, 0.02, 0.06), vec3<f32>(0.06, 0.02, -0.05), smoothstep(0.15, 0.8, y));
            return s_curve(clamp(c + split, vec3<f32>(0.0), vec3<f32>(1.0)), 0.35);
        }
        // Noir: hard black and white.
        case 4u: {
            let g = s_curve(vec3<f32>(dot(c, vec3<f32>(0.3, 0.59, 0.11))), 1.0);
            return clamp((g - 0.06) * 1.15, vec3<f32>(0.0), vec3<f32>(1.0));
        }
        // Faded film: lifted blacks, softer whites, washed colour, warm.
        case 5u: {
            let washed = mix(vec3<f32>(y), c, 0.65);
            return washed * vec3<f32>(0.86, 0.84, 0.8) + vec3<f32>(0.1, 0.09, 0.08);
        }
        // Vintage: yellowed and faded.
        case 6u: {
            let warm = mix(vec3<f32>(y), c, 0.55) * vec3<f32>(1.06, 1.0, 0.78);
            return s_curve(warm * 0.9 + vec3<f32>(0.06, 0.05, 0.03), 0.25);
        }
        // Cold.
        case 7u: { return clamp(c * vec3<f32>(0.9, 1.0, 1.12) + vec3<f32>(0.0, 0.01, 0.03), vec3<f32>(0.0), vec3<f32>(1.0)); }
        // Warm.
        case 8u: { return clamp(c * vec3<f32>(1.1, 1.02, 0.86) + vec3<f32>(0.02, 0.01, 0.0), vec3<f32>(0.0), vec3<f32>(1.0)); }
        // Bleach bypass: the black and white laid over the colour.
        case 9u: {
            let overlay = select(1.0 - 2.0 * (1.0 - vec3<f32>(y)) * (1.0 - c), 2.0 * vec3<f32>(y) * c, vec3<f32>(y) < vec3<f32>(0.5));
            return mix(c, overlay, 0.7);
        }
        // Cross process: reds and greens pushed, blues pulled in the
        // shadows.
        case 10u: {
            return clamp(vec3<f32>(s_curve(c, 0.6).r, pow(c.g, 0.9), c.b * 0.75 + 0.12), vec3<f32>(0.0), vec3<f32>(1.0));
        }
        // YoRHa: the game's own washed, warm grey.
        case 11u: {
            let grey = mix(vec3<f32>(y), c, 0.35) * vec3<f32>(1.02, 0.99, 0.9);
            return grey * 0.92 + vec3<f32>(0.045, 0.042, 0.035);
        }
        default: { return c; }
    }
}

@fragment
fn fs(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(position.xy);
    let size = vec2<f32>(grade.d.z, grade.d.w);
    let uv = position.xy / size;
    // Letterbox: black bars, top and bottom, for a wider picture.
    if grade.c.z > 0.0 {
        let tall = size.x / grade.c.z;
        if tall < size.y {
            let bar = 0.5 * (size.y - tall);
            if position.y < bar || position.y > size.y - bar {
                return vec4<f32>(0.0, 0.0, 0.0, 1.0);
            }
        }
    }
    // Colour fringes: red out from the middle, blue in.
    let from_middle = (uv - 0.5) * size;
    let shift = vec2<i32>(from_middle * grade.c.y * 0.006);
    var c = vec3<f32>(at(p + shift).r, at(p).g, at(p - shift).b);
    // Sharpen: away from the neighbours' average.
    if grade.c.x > 0.0 {
        let around = (at(p + vec2<i32>(1, 0)) + at(p - vec2<i32>(1, 0)) + at(p + vec2<i32>(0, 1)) + at(p - vec2<i32>(0, 1))) * 0.25;
        c = c + (c - around) * grade.c.x * 1.5;
    }
    // Light: brightness and white balance, in linear.
    var light = to_linear(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0))) * exp2(grade.a.x);
    let t = grade.a.w;
    let tint = grade.b.x;
    light = light * vec3<f32>(1.0 + 0.3 * t, 1.0 - 0.25 * tint, 1.0 - 0.3 * t) * vec3<f32>(1.0 + 0.1 * tint, 1.0, 1.0 + 0.1 * tint);
    // The look, in display values.
    var look = to_display(light);
    look = (look - 0.5) * grade.a.y + 0.5;
    look = mix(vec3<f32>(luma(look)), look, grade.a.z);
    look = clamp(look, vec3<f32>(0.0), vec3<f32>(1.0));
    look = mix(look, filtered(look, u32(grade.d.x)), grade.c.w);
    // Fade: blacks lifted, whites softened.
    look = look * (1.0 - 0.2 * grade.b.y) + vec3<f32>(0.12 * grade.b.y);
    // Vignette.
    let r = length((uv - 0.5) * vec2<f32>(size.x / size.y, 1.0)) / 0.9;
    look = look * (1.0 - grade.b.z * smoothstep(0.35, 1.1, r));
    // Grain, new each frame, strongest in the middle tones.
    let noise = hash(position.xy + vec2<f32>(fract(grade.d.y * 7.31) * 911.0, fract(grade.d.y * 3.17) * 613.0)) - 0.5;
    let middle = 1.0 - abs(luma(look) * 2.0 - 1.0);
    look = look + vec3<f32>(noise * grade.b.w * 0.18 * (0.4 + 0.6 * middle));
    return vec4<f32>(clamp(look, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
