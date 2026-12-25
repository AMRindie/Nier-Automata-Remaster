// Grass grown on the GPU, lit. Prepended: frame.wgsl, atmosphere.wgsl,
// shadow_common.wgsl, grass_blades.wgsl.
//
// Lit as the game's plants are in model.wgsl (the sun undivided by pi, the
// sky on both sides, and here undivided too), with what a blade of grass adds: it is darker at its
// foot, where the tuft shades itself; the sun shows through it from behind;
// and it has a little sheen.

// How much of the sun reaches a point of a blade, asked of the shadow maps
// once a vertex. (Not of the picture's sun mask, as everything else asks:
// that is worked out a pixel at a time from the depth buffer, and on a
// blade a pixel or two wide comes out as specks of light in the shade.) The
// first cascade that holds the point, four taps about it, each the map's
// own two-by-two average.
fn blade_sun(world: vec3<f32>) -> f32 {
    // With rays the nearest maps hold the grass's own shadows and the
    // leaves', and the next ones everything: a blade asks both.
    let first = whole_from();
    if first > 0 {
        return min(blade_sun_of(world, 0, first), blade_sun_of(world, first, 4));
    }
    return blade_sun_of(world, 0, 4);
}

// By the first of the maps `from` to `to` that holds the point.
fn blade_sun_of(world: vec3<f32>, from_map: i32, to: i32) -> f32 {
    let count = min(i32(clamp(cascades.info.x, 0.0, 4.0)), to);
    for (var i = from_map; i < 4; i++) {
        if i >= count {
            break;
        }
        let c = cascades.c[i];
        let lp = c.light_vp * vec4<f32>(world, 1.0);
        if lp.z <= 0.0 || lp.z >= 1.0 {
            continue;
        }
        let uv = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
        if max(abs(uv.x - 0.5), abs(uv.y - 0.5)) * 2.0 >= 0.96 {
            continue;
        }
        // Nearer the light by a few texels' worth: a blade mustn't shade
        // itself, and its neighbours' shadows are soft anyway.
        let z = lp.z - 3.0 * (2.0 * c.delta.w * c.params.x) / max(c.params.y, 1.0);
        let t = 1.6 * c.params.x;
        let scenery = 0.25
            * (textureSampleCompareLevel(shadow_tex, shadow_samp, uv + vec2<f32>(-t, -0.4 * t), i, z)
                + textureSampleCompareLevel(shadow_tex, shadow_samp, uv + vec2<f32>(0.4 * t, -t), i, z)
                + textureSampleCompareLevel(shadow_tex, shadow_samp, uv + vec2<f32>(t, 0.4 * t), i, z)
                + textureSampleCompareLevel(shadow_tex, shadow_samp, uv + vec2<f32>(-0.4 * t, t), i, z));
        // And who walks through it, from the characters' own map.
        if i >= CHAR_MAPS {
            return scenery;
        }
        return scenery
            * 0.5
            * (textureSampleCompareLevel(shadow_chars, shadow_samp, uv + vec2<f32>(-0.7 * t, -0.3 * t), i, z)
                + textureSampleCompareLevel(shadow_chars, shadow_samp, uv + vec2<f32>(0.7 * t, 0.3 * t), i, z));
    }
    return 1.0;
}

@group(0) @binding(5) var sun_mask: texture_2d<f32>;

struct VsOut {
    // The depth pre-pass and the lit pass must agree to the last bit.
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    // How far up the blade, how far across it, and the blade's own number.
    @location(2) shade: vec3<f32>,
    // How much of the sun reaches it.
    @location(3) sun: f32,
    // Its own colour (see `grass_colour`): a tint, and how dry.
    @location(4) tint: vec3<f32>,
    @location(5) dry: f32,
    // How much of the game's darker look.
    @location(6) dark: f32,
    // Where it was in the frame before (see `motion_px`).
    @location(7) prev: vec4<f32>,
};

// The depth pre-pass's: where each blade is.
@vertex
fn vs_main(v: PatchIn) -> VsOut {
    return lit_blade(v);
}

// The lit pass's: and where it was in the frame before, as seen from where
// the camera was then.
@vertex
fn vs_lit(v: PatchIn) -> VsOut {
    var o = lit_blade(v);
    o.prev = frame.prev_view_proj * vec4<f32>(blade_at(v, vec3<f32>(0.0), 0.0, growing.before.xyz, growing.before.w).position, 1.0);
    return o;
}

fn lit_blade(v: PatchIn) -> VsOut {
    let b = blade(v, vec3<f32>(0.0), 0.0);
    var o: VsOut;
    o.world = b.position;
    o.normal = b.normal;
    o.shade = vec3<f32>(b.along, b.across, b.tone);
    o.tint = b.tint;
    o.dry = b.dry;
    o.dark = b.dark;
    o.sun = 1.0;
    if !b.gone {
        o.sun = blade_sun(b.position);
    }
    o.clip = frame.view_proj * vec4<f32>(b.position, 1.0);
    o.prev = frame.prev_view_proj * vec4<f32>(b.position, 1.0);
    if b.gone {
        // Outside of everything: the blade's triangles are no triangles.
        o.clip = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return o;
}

// What the lit pass writes: the colour, and the blade's motion.
struct Lit {
    @location(0) colour: vec4<f32>,
    @location(1) motion: vec2<f32>,
};

@fragment
fn fs_main(in: VsOut) -> Lit {
    return Lit(shade(in), motion_px(in.clip, in.prev));
}

// The same, with what DLSS Ray Reconstruction is told of the blade
// (guides.wgsl).
@fragment
fn fs_guided(in: VsOut) -> Guided {
    return guided(shade(in), motion_px(in.clip, in.prev));
}

fn shade(in: VsOut) -> vec4<f32> {
    let t = clamp(in.shade.x, 0.0, 1.0);
    // From the colour of the game's grass at its foot (not quite: the game
    // paints that nearly black) to a little past its colour at the tip.
    let dark = in.dark;
    var base = mix(mix(turf.foot.rgb, turf.tip.rgb, 0.4), turf.tip.rgb * 1.2, smoothstep(0.0, 0.9, t));
    if dark > 0.0 {
        // Nearer the game's own, measured beside ours in the overgrown city
        // (2026-10-19): two thirds as bright at the middle, bluer (blue a
        // half of green, not two fifths), one blade much darker or lighter
        // than the next (the brightest tenth seven times the darkest, not
        // five), and the foot near black.
        let own = in.shade.z;
        let game = mix(turf.foot.rgb * 0.7, turf.tip.rgb * 1.05, smoothstep(0.0, 1.0, t)) * vec3<f32>(0.92, 1.0, 1.3) * (0.55 + 0.85 * own * sqrt(own));
        base = mix(base, game, dark);
    }
    // Each blade's own colour, from where it stands and from itself; dry
    // ones straw from the tip down.
    base *= in.tint;
    let straw = vec3<f32>(dot(base, vec3<f32>(0.2126, 0.7152, 0.0722))) * vec3<f32>(1.55, 1.12, 0.42);
    base = mix(base, straw, clamp(in.dry, 0.0, 1.0) * smoothstep(0.1, 0.8, t));
    // And something of a leaf's surface, so that a blade isn't one flat
    // tone: a paler line up the middle, fine veins along it, edges a little
    // darker, and mottling up its length that no two blades share.
    let across = in.shade.y;
    base *= 1.0 + 0.12 * (1.0 - abs(across));
    base *= 1.0 + 0.09 * sin(across * 10.5 + in.shade.z * 31.0);
    base *= mix(0.8, 1.0, 1.0 - abs(across) * abs(across) * abs(across));
    base *= 1.0 + 0.24 * (grass_noise(vec2<f32>(t * 9.0, in.shade.z * 97.0)) - 0.5);

    let v = normalize(frame.camera_pos.xyz - in.world);
    var face = normalize(in.normal);
    if dot(face, v) < 0.0 {
        face = -face;
    }
    // A lawn far off is lit as a soft mass more than as so many flat
    // blades; near, each blade as itself.
    let mass = mix(0.3, 0.6, smoothstep(4.0, 40.0, distance(in.world, frame.camera_pos.xyz)));
    let n = normalize(mix(face, vec3<f32>(0.0, 1.0, 0.0), mass));

    guide_normal = n;
    guide_rough = 0.45;
    guide_diffuse = base;
    guide_specular = specular_albedo(vec3<f32>(0.05), 0.45 * 0.45, dot(n, v));
    let debug = u32(frame.options.x);
    if debug == 1u {
        return vec4<f32>(base, 1.0);
    }
    if debug == 2u {
        return vec4<f32>(n * 0.5 + 0.5, 1.0);
    }

    let l = normalize(frame.light_dir.xyz);
    let light = frame.light.rgb * clamp(in.sun, 0.0, 1.0);
    if debug == 4u {
        return vec4<f32>(light / max(frame.light.r, 1e-6) * 0.9 + 0.1 * vec3<f32>(0.2, 0.4, 1.0), 1.0);
    }
    // Deep in the tuft less of anything arrives (in the game's darker look,
    // far less).
    let depth = mix(mix(0.5, 0.3, dark), 1.0, t);
    // Wrapped: a blade is thin, and the light that enters one side leaves
    // by the other a little way round.
    let wrap = 0.45;
    let diffuse = clamp((dot(n, l) + wrap) / ((1.0 + wrap) * (1.0 + wrap)), 0.0, 1.0);
    var colour = base * light * (diffuse * depth);
    // The sun through the blade, seen looking towards it: yellower than the
    // blade's own green, as what a leaf lets through is.
    let through = pow(clamp(dot(-v, l), 0.0, 1.0), 3.0) * (0.35 + 0.65 * clamp(dot(-face, l), 0.0, 1.0));
    colour += base * vec3<f32>(1.1, 1.22, 0.7) * light * (0.4 * through * t * depth);
    // A blade's waxy skin gives back a glint (GGX, as a leaf's: Fresnel
    // from 0.05, roughness 0.45), off its own face, more up the blade.
    let h = normalize(v + l);
    let n_l = max(dot(face, l), 0.0);
    let n_v = max(dot(face, v), 1e-3);
    let a2 = 0.45 * 0.45 * 0.45 * 0.45;
    let d = max(dot(face, h), 0.0) * max(dot(face, h), 0.0) * (a2 - 1.0) + 1.0;
    let k = 0.45 * 0.45 * 0.5;
    let glint = a2 / (PI * d * d) * 0.25 / ((n_v * (1.0 - k) + k) * (n_l * (1.0 - k) + k));
    let fresnel = 0.05 + 0.95 * pow(1.0 - max(dot(v, h), 0.0), 5.0);
    colour += light * (glint * fresnel * n_l * mix(0.4, 1.0, t));
    // The sky, on both sides, undivided by pi as the sun is (the game's
    // plants are lit that way, and grass divided went black in the shade,
    // where the sky is all there is). A lawn in the shade is lit as much by
    // the lawn and the ground around it as by the sky, so only some of the
    // sky's blue is kept.
    find_cubes(in.world);
    var sky = mix(ambient_light(n), ambient_light(-n), 0.35);
    if !ambient_given() {
        sky = mix(sky, vec3<f32>(dot(sky, vec3<f32>(0.2126, 0.7152, 0.0722))), 0.6);
        // And only as much of it as the place sees of the sky.
        if frame.options.z > 0.5 {
            sky *= mix(0.5, 1.0, textureLoad(sun_mask, vec2<i32>(in.clip.xy), 0).g);
        }
    }
    // With global illumination, the light probes' light instead.
    // (The probes, once, for the lawn as a whole: up. Not the rays from
    // the pixel, even with them on: a blade isn't in the ray world, its
    // plane rebuilt from the depth means nothing, and the lawn came out
    // blotchy and too bright with them.)
    var gi = ddgi_ambient(in.world, vec3<f32>(0.0, 1.0, 0.0), v);
    // Path traced, what the paths from the blade's pixel found (the blades
    // are in the ray world themselves where asked: grass.rs `GrassRays`).
    if paths() {
        let traced = screen_light(in.clip.xy, distance(in.world, frame.camera_pos.xyz));
        gi = vec4<f32>(mix(gi.rgb, traced.rgb, traced.w), max(gi.w, traced.w));
    }
    sky = mix(sky, gi.rgb, gi.w);
    colour += base * sky * depth;
    // And the lamps of the place.
    colour += base / PI * (lamp_light(in.world, n) + 0.5 * lamp_light(in.world, -n)) * lamps_clear(in.clip.xy) * depth;
    // And the sunlight bounced off what is round about.
    if frame.ambient_on.w < 0.5 {
        colour += base / PI * bounced(in.clip.xy, distance(in.world, frame.camera_pos.xyz)) * depth;
    }
    return vec4<f32>(apply_fog(colour, in.world), 1.0);
}
