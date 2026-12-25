// Sky radiance and sunlight colour, shared by the sky pass and by surfaces
// that reflect the sky. The level comes from the photometry: the
// sky's luminance and the sun's illuminance arrive pre-exposed in `frame.sky`.
// Needs frame.wgsl.

fn hg(mu: f32, g: f32) -> f32 {
    let g2 = g * g;
    return (1.0 - g2) / (4.0 * PI * pow(max(1.0 + g2 - 2.0 * g * mu, 1e-4), 1.5));
}

// In-scattered sky radiance along `ray` (unit), pre-exposed.
fn atmosphere(ray: vec3<f32>, sun: vec3<f32>) -> vec3<f32> {
    let mu = dot(ray, sun);
    let sun_e = sun.y;
    let vy = max(ray.y, 0.0);

    // Air mass along the view ray and along the sunlight.
    let view_air = 1.0 / (vy + 0.12);
    let sun_air = 1.0 / (max(sun_e, 0.0) + 0.10);

    // Rayleigh extinction reddens the transmitted sunlight.
    let beta_r = vec3<f32>(0.24, 0.55, 1.30);
    let sun_transmit = exp(-beta_r * sun_air * 0.30);
    let rayleigh_phase = 0.75 * (1.0 + mu * mu);
    // Aerosols as two lobes: a narrow aureole and a broad, weak brightening.
    let mie_phase = hg(mu, 0.93) * 0.010 + hg(mu, 0.55) * 0.030;

    let rayleigh = beta_r * rayleigh_phase * (1.0 - exp(-view_air * 0.16));
    let mie = vec3<f32>(1.0) * mie_phase * (1.0 - exp(-view_air * 0.5));
    var sky = (rayleigh + mie) * sun_transmit * 4.6;

    // Sunset warmth.
    let warm = 1.0 - smoothstep(-0.06, 0.22, sun_e);
    sky.g = sky.g * (1.0 - 0.42 * warm);
    sky.r = sky.r * (1.0 + 0.18 * warm);

    // Night: airglow and starlight hue; its level is in the sky luminance.
    let night_shape = mix(vec3<f32>(0.62, 0.86, 1.35), vec3<f32>(0.86, 1.00, 1.22), pow(1.0 - vy, 2.0));
    sky = mix(night_shape, sky, frame.sky.z);
    return sky * frame.sky.x;
}

// ---- the sun itself --------------------------------------------------------

const SUN_RAYLEIGH_TAU: vec3<f32> = vec3<f32>(0.0722, 0.1247, 0.2880);
const SUN_AEROSOL_TAU: vec3<f32> = vec3<f32>(0.086, 0.100, 0.120);
// Limb darkening per channel: the disc's edge is dimmer and redder.
const SUN_LIMB_U: vec3<f32> = vec3<f32>(0.52, 0.61, 0.74);
const AUREOLE_REF: f32 = 0.087;
const AUREOLE_GAIN: f32 = 2.0;
const AUREOLE_END: f32 = 0.35;

// Kasten-Young air mass, matching photometry.rs.
fn sun_air_mass(sin_elev: f32) -> f32 {
    let s = clamp(sin_elev, -1.0, 1.0);
    let deg = max(degrees(asin(s)), -2.0);
    let denom = max(s, 0.0) + 0.50572 * pow(max(deg + 6.07995, 0.05), -1.6364);
    return min(1.0 / max(denom, 1e-3), 40.0);
}

// The sun's colour after the air, normalised to luminance 1.
fn sun_hue(sin_elev: f32) -> vec3<f32> {
    let t = exp(-(SUN_RAYLEIGH_TAU + SUN_AEROSOL_TAU) * sun_air_mass(sin_elev));
    return t / max(dot(t, vec3<f32>(0.2126, 0.7152, 0.0722)), 1e-6);
}

// The disc (limb-darkened, its luminance = illuminance / solid angle) plus
// the aureole around it, pre-exposed.
fn sun_body(ray: vec3<f32>, sun: vec3<f32>) -> vec3<f32> {
    let sun_r = frame.sun_dir.w;
    let nits = frame.sky.y / (PI * max(sun_r * sun_r, 1e-10));
    let cd = dot(ray, sun);
    let ang = length(ray - sun * cd);
    let front = select(0.0, 1.0, cd > 0.0);
    let hue = sun_hue(sun.y);
    let w = max(fwidth(ang), 1e-6);
    let edge = 1.0 - smoothstep(sun_r - 0.5 * w, sun_r + 0.5 * w, ang);
    let rho = clamp(ang / sun_r, 0.0, 1.0);
    let mu = sqrt(max(1.0 - rho * rho, 0.0));
    let limb = (vec3<f32>(1.0) - SUN_LIMB_U * (1.0 - mu)) / (vec3<f32>(1.0) - SUN_LIMB_U / 3.0);
    let disc = hue * limb * (nits * edge * front);

    let theta = max(ang, sun_r);
    let fade = 1.0 - smoothstep(0.5 * AUREOLE_END, AUREOLE_END, ang);
    let haze = clamp(1.0 + 0.12 * (sun_air_mass(sun.y) - 1.0), 1.0, 3.0);
    let lit = smoothstep(-0.035, 0.010, sun.y);
    let r = AUREOLE_REF / theta;
    let aureole = hue * (frame.sky.x * AUREOLE_GAIN * r * r * fade * haze * lit * front);
    return disc + aureole;
}

// ---- aerial perspective -------------------------------------------------------

// Distance fog: a Gaussian falloff, so
// 1/density is where 63% of a surface's colour is replaced. The fog colour is
// the sky along the same view ray, held just above the horizon: fog IS the
// sky seen edge-on, so distant buildings fade into the horizon behind them.
fn apply_fog(color: vec3<f32>, world: vec3<f32>) -> vec3<f32> {
    let to = world - frame.camera_pos.xyz;
    let dist = length(to);
    let d = frame.options.y * dist;
    let fog = clamp(1.0 - exp2(-d * d * 1.442695), 0.0, 1.0);
    if fog <= 0.0 {
        return color;
    }
    let ray = to / max(dist, 1e-4);
    let fog_color = atmosphere(normalize(vec3<f32>(ray.x, max(ray.y, 0.02), ray.z)), normalize(frame.sun_dir.xyz));
    return mix(color, fog_color, fog);
}

// ---- sky light on surfaces ---------------------------------------------------

// The sky's colour normalised to luminance 1.
const SKY_AMBIENT_TINT: vec3<f32> = vec3<f32>(0.92, 1.00, 1.19);

// Sky irradiance on a surface. `hemi` = 0.5 + 0.5·n.y; centred on 1 so the
// scene average is the physical value.
fn sky_ambient(hemi: f32) -> vec3<f32> {
    return SKY_AMBIENT_TINT * ((0.58 + 0.84 * clamp(hemi, 0.0, 1.0)) * frame.light.w);
}

// One colour of the surroundings' light on a surface facing `n`, from the
// four numbers the game keeps of it (`c.x` from everywhere, `c.yzw` the side
// more of it comes from): the game's own way of working it out, as its lit
// shaders do (`ps_fp_pbs00`, the `SH` buffer). Never less than nothing.
fn surroundings(c: vec4<f32>, n: vec3<f32>) -> f32 {
    let side2 = dot(c.yzw, c.yzw);
    let side = sqrt(side2);
    let t = (dot(n, c.yzw * inverseSqrt(max(side2, 1e-12))) + 1.0) * 0.5;
    let q = t * t;
    let swing = 2.0 * side / max(side + c.x, 1e-6) * c.x;
    return max(swing * ((2.0 * q * t - q * q) * 3.333333 - 1.0) + c.x, 0.0);
}

// Set by a shader for a thing the game lights by a measure of where the
// thing is (what moves about: a character), not by the place's cube maps
// (the scenery).
var<private> measured: bool = false;
// And that measure where the thing has one of its own (the game hands every
// character its own): the four numbers `surroundings` takes, for each of
// red, green and blue. All zero for none.
var<private> own_r: vec4<f32>;
var<private> own_g: vec4<f32>;
var<private> own_b: vec4<f32>;

// The light that reaches a surface facing `n` without coming straight from
// the sun: the surroundings' as the frame was given it, or else our sky's.
// The game lights its scenery by the place's cube maps and what moves about
// by a measure of where it is, and so does this, as far as the frame has
// both (`measured` says which the surface is); with one of them only,
// everything is lit by that one. Where there are cube maps, `find_cubes`
// has to have been called.
fn ambient_light(n: vec3<f32>) -> vec3<f32> {
    if measured && own_r.x + own_g.x + own_b.x > 0.0 {
        return vec3<f32>(surroundings(own_r, n), surroundings(own_g, n), surroundings(own_b, n));
    }
    if !ambient_given() {
        return sky_ambient(n.y * 0.5 + 0.5);
    }
    let measure = frame.ambient_on.x > 0.5;
    let cubes = frame.ambient_on.z > 0.0;
    if measure && (measured || !cubes) {
        return vec3<f32>(surroundings(frame.ambient_r, n), surroundings(frame.ambient_g, n), surroundings(frame.ambient_b, n));
    }
    return cube_light(n, 4.0) * frame.ambient_on.z;
}
