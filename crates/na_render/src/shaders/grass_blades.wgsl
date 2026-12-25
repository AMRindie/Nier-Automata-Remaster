// Grass grown on the GPU: the blade itself, shared by the pass that lights
// it (grass.wgsl) and the one that casts its shadow (grass_caster.wgsl).
//
// Nothing of a blade is stored but where it stands: a patch of grass is one
// instance (where the game put its own patch), and every vertex of every
// blade is worked out here from the vertex's number alone. Seven vertices to
// a blade (three pairs up its length and a tip), blade after blade; the
// blade's number picks its root from the patch's list, and everything else
// about it (how tall, which way it faces, how it leans, how it takes the
// wind) is drawn from a hash of that number and of where the patch is.
//
// A patch can grow more blades than it has roots: a root's second blade
// stands a little way off from its first.

struct Turf {
    // The grass's colour at a blade's foot (rgb) and how wide a blade is
    // there, in metres.
    foot: vec4<f32>,
    // Its colour at the tip, and how far the blades lean (a share of their
    // height).
    tip: vec4<f32>,
    // How many roots the list holds.
    count: vec4<f32>,
};

struct Growing {
    // Where the camera is, and the time in seconds.
    eye: vec4<f32>,
    // Thinning with distance: where it begins and where it is complete (m),
    // the share of the blades left by then, and the share drawn up close.
    thin: vec4<f32>,
    // The wind: its direction (x, z), how far it pushes a blade's tip (a
    // share of the blade's height), and how fast it comes.
    wind: vec4<f32>,
    // How wide a pixel is one metre from the camera, and how many texels
    // across a shadow map is.
    screen: vec4<f32>,
    // The map of what has bent the grass (grass_press.wgsl): its first
    // cell (x, y: over x and z), a cell's size in metres (0: no map), and
    // how many cells to a side.
    press: vec4<f32>,
    // x: how many blades grow, as a multiple of the share `thin.w` of the
    // roots (up to 2); y: which kind of grass (see `grass_kind`).
    look: vec4<f32>,
    // Where the camera was in the frame before, and that frame's time: a
    // blade then (`blade_at`), for its motion.
    before: vec4<f32>,
};

@group(1) @binding(0) var<uniform> turf: Turf;
@group(1) @binding(1) var<storage, read> roots: array<vec4<f32>>;
@group(1) @binding(2) var<uniform> growing: Growing;
// The map now, then as it was the frame before.
@group(1) @binding(3) var<storage, read> pressed_grass: array<vec4<f32>>;

struct PatchIn {
    @builtin(vertex_index) vertex: u32,
    // The patch's place in the world, by column.
    @location(0) m0: vec4<f32>,
    @location(1) m1: vec4<f32>,
    @location(2) m2: vec4<f32>,
    @location(3) m3: vec4<f32>,
};

struct Blade {
    position: vec3<f32>,
    normal: vec3<f32>,
    // 0 at the foot, 1 at the tip.
    along: f32,
    // -1 and 1 at the edges.
    across: f32,
    // The blade's own number between 0 and 1, to tell it from the next by.
    tone: f32,
    // What its colour is multiplied by: the grass differs from one stretch
    // of ground to the next, and from one blade to the next.
    tint: vec3<f32>,
    // How dry it is (straw-coloured) from the tip down, 0 to 1.
    dry: f32,
    // How much of the darker look of the game's own grass it has.
    dark: f32,
    // Thinned out: every vertex of it is put where nothing is drawn.
    gone: bool,
};

fn grass_hash(n: u32) -> u32 {
    var x = n * 747796405u + 2891336453u;
    x = ((x >> ((x >> 28u) + 4u)) ^ x) * 277803737u;
    return (x >> 22u) ^ x;
}

fn grass_unit(n: u32) -> f32 {
    return f32(grass_hash(n) >> 8u) / 16777216.0;
}

// Smooth noise over the ground, 0 to 1: one number at each whole metre of
// `p`, eased between.
fn grass_noise(p: vec2<f32>) -> f32 {
    let i = vec2<i32>(floor(p));
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = grass_cell(i);
    let b = grass_cell(i + vec2<i32>(1, 0));
    let c = grass_cell(i + vec2<i32>(0, 1));
    let d = grass_cell(i + vec2<i32>(1, 1));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

fn grass_cell(at: vec2<i32>) -> f32 {
    return grass_unit((bitcast<u32>(at.x) * 73856093u) ^ (bitcast<u32>(at.y) * 19349663u));
}

// What a kind of grass is like: its palette, and what multiplies the plain
// grass's height, lean, wind and width.
struct Look {
    // The darker look of the game's own grass, and how dry (negative:
    // lusher).
    dark: f32,
    dry: f32,
    // How tall, how far they lean, how much the wind moves them, how wide.
    height: f32,
    lean: f32,
    wind: f32,
    width: f32,
    // How much they all lean the way the wind blows.
    align: f32,
    // The share of the blades that grow (the game's own patch has a few
    // broad blades where ours has many narrow ones), and how much more one
    // blade's brightness differs from the next's.
    count: f32,
    spread: f32,
};

// The kinds, as `GrassKind` in na_config numbers them.
fn grass_kind(kind: u32) -> Look {
    var l = Look(0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0, 0.0);
    switch kind {
        // Dark: the game's own colours on our blades.
        case 1u: {
            l.dark = 1.0;
        }
        // Dry: straw and tan, green only low down; stiffer.
        case 2u: {
            l.dry = 1.0;
            l.height = 0.9;
            l.wind = 0.8;
        }
        // Windswept: long and thin, all combed the wind's way.
        case 3u: {
            l.height = 1.35;
            l.width = 0.75;
            l.lean = 1.8;
            l.wind = 1.9;
            l.align = 0.8;
        }
        // Original: the game's own grass, colour and shape, measured from
        // its patch model drawn beside ours (2026-10-19): a few long,
        // broad blades (some 350 to a patch where ours has 6144), arching
        // over and crossing, some near black and some bright beside them. `ORIGINAL_SHARE`
        // in grass.rs is `count`.
        case 4u: {
            l.dark = 1.0;
            l.count = 0.06;
            l.width = 2.0;
            l.lean = 1.5;
            l.height = 1.3;
            l.wind = 0.9;
            l.spread = 1.0;
        }
        default: {}
    }
    return l;
}

fn mix_look(a: Look, b: Look, t: f32) -> Look {
    return Look(
        mix(a.dark, b.dark, t), mix(a.dry, b.dry, t), mix(a.height, b.height, t), mix(a.lean, b.lean, t),
        mix(a.wind, b.wind, t), mix(a.width, b.width, t), mix(a.align, b.align, t), mix(a.count, b.count, t), mix(a.spread, b.spread, t),
    );
}

// The kind of grass at `foot`: the one asked for, or with `VARIED` one of
// the others by stretches of the world some sixty metres across, each
// going over softly into the next.
const VARIED: u32 = 5u;
fn look_at(foot: vec3<f32>) -> Look {
    let kind = u32(growing.look.y + 0.5);
    if kind != VARIED {
        return grass_kind(kind);
    }
    var order = array<u32, 4>(0u, 2u, 4u, 3u);
    let n = clamp(grass_noise(foot.xz / 60.0 + vec2<f32>(-17.1, 5.3)) * 1.25 - 0.125, 0.0, 0.9999) * 4.0;
    let at = u32(n);
    let next = min(at + 1u, 3u);
    return mix_look(grass_kind(order[at]), grass_kind(order[next]), smoothstep(0.65, 1.0, fract(n)));
}

// The colour a blade standing at `foot` is given (its tint, and how dry),
// from the lie of the ground and from its own numbers.
fn grass_colour(foot: vec3<f32>, seed: u32, look: Look, out: ptr<function, Blade>) {
    // A stretch of a few metres is all of a kind, and a wider one leans
    // the same way: deep blue-green, lush, or olive going over to yellow.
    let near = grass_noise(foot.xz / 5.0);
    let wide = grass_noise(foot.xz / 17.0 + vec2<f32>(31.7, -12.3));
    let hue = clamp(0.2 + 0.7 * wide + 0.4 * (near - 0.5) + 0.45 * (grass_unit(seed + 6u) - 0.5) + 0.6 * look.dry, 0.0, 1.0);
    let deep = vec3<f32>(0.74, 0.9, 1.08);
    let olive = vec3<f32>(1.32, 1.1, 0.6);
    var tint = select(mix(vec3<f32>(1.0), olive, hue * 2.0 - 1.0), mix(deep, vec3<f32>(1.0), hue * 2.0), hue < 0.5);
    // Lighter and darker patches, and no two blades the same: in brightness,
    // and a little in hue of their own.
    tint *= 0.78 + 0.34 * near + 0.5 * (grass_unit(seed + 7u) - 0.5);
    tint *= vec3<f32>(1.0 + 0.16 * (grass_unit(seed + 16u) - 0.5), 1.0, 1.0 + 0.24 * (grass_unit(seed + 17u) - 0.5));
    // Some kinds (the game's own) far more: one blade near black, the next
    // bright.
    let lit = grass_unit(seed + 18u);
    tint *= mix(1.0, 0.4 + 1.25 * lit * sqrt(lit), look.spread);
    // A few blades gone to straw, more where the grass is yellower; and
    // the tips of others browning.
    var dry = 0.0;
    let parched = max(look.dry, 0.0);
    if grass_unit(seed + 8u) < 0.04 + 0.12 * smoothstep(0.5, 1.0, hue) + 0.35 * parched {
        dry = 0.55 + 0.45 * grass_unit(seed + 9u);
    } else {
        dry = (0.35 * smoothstep(0.55, 0.95, hue) + 0.5 * parched) * grass_unit(seed + 9u);
    }
    // A dry kind is straw-coloured all over, a little.
    tint *= mix(vec3<f32>(1.0), vec3<f32>(1.15, 1.0, 0.62), parched);
    (*out).tint = tint;
    (*out).dry = dry;
}

// How far the wind has a blade's tip over at `seconds`, as a share of its
// height: a wave that travels along it, a faster one on top that no two
// blades take alike, and a quiver across it.
fn blown(foot: vec3<f32>, own: f32, blow: f32, seconds: f32) -> vec3<f32> {
    let time = seconds * growing.wind.w;
    let wind = vec3<f32>(growing.wind.x, 0.0, growing.wind.y);
    let phase = dot(foot.xz, growing.wind.xy) * 0.35 - time;
    let gust = sin(phase) + 0.4 * sin(2.3 * phase + own * 6.2831853);
    let quiver = sin(time * 4.3 + own * 43.0);
    return wind * (blow * (0.55 + 0.6 * gust)) + vec3<f32>(-wind.z, 0.0, wind.x) * (blow * 0.3 * quiver);
}

fn press_wrap(a: i32, n: i32) -> i32 {
    return ((a % n) + n) % n;
}

// How a blade at `foot` is bent (see grass_press.wgsl): which way it leans
// (x, y: over x and z) and how far it is pressed down (z), as now or as it
// was the frame `before`; between the map's cells, and nothing where what
// bent it was well above or below the blade.
fn pressed_at(foot: vec3<f32>, before: bool) -> vec3<f32> {
    let size = growing.press.z;
    if size <= 0.0 {
        return vec3<f32>(0.0);
    }
    let n = i32(growing.press.w);
    let origin = vec2<i32>(i32(growing.press.x), i32(growing.press.y));
    let p = foot.xz / size - 0.5;
    let base = floor(p);
    let f = p - base;
    var sum = vec3<f32>(0.0);
    var heights = 0.0;
    var strength = 0.0;
    for (var corner = 0; corner < 4; corner++) {
        let c = vec2<i32>(base) + vec2<i32>(corner & 1, corner >> 1u);
        if any(c < origin) || any(c >= origin + vec2<i32>(n)) {
            continue;
        }
        let w = select(1.0 - f.x, f.x, (corner & 1) == 1) * select(1.0 - f.y, f.y, (corner >> 1u) == 1);
        let v = pressed_grass[u32(press_wrap(c.y, n) * n + press_wrap(c.x, n) + select(0, n * n, before))];
        sum += v.xyz * w;
        let a = max(length(v.xy), v.z) * w;
        heights += v.w * a;
        strength += a;
    }
    if strength <= 1e-4 {
        return vec3<f32>(0.0);
    }
    return sum * (1.0 - smoothstep(0.5, 1.5, abs(foot.y - heights / strength)));
}

// One vertex of one blade. `toward` is where whoever looks stands (the
// camera, or the light): a blade is turned part of the way to face them,
// since one seen edge-on would be no wider than nothing. `least` is the
// narrowest a blade may be drawn (a pixel, or a shadow map's texel), in
// metres at the blade; 0 leaves it to the camera's distance.
fn blade(v: PatchIn, light: vec3<f32>, least: f32) -> Blade {
    return blade_at(v, light, least, growing.eye.xyz, growing.eye.w);
}

// A blade as seen from `eye` at `seconds`: as it is now (`blade`), or as it
// was in the frame before. A blade turns to face whoever looks and thins out
// with their distance, so it moves with the camera as well as in the wind,
// and with what bends it.
fn blade_at(v: PatchIn, light: vec3<f32>, least: f32, eye: vec3<f32>, seconds: f32) -> Blade {
    var out: Blade;
    let index = v.vertex / 7u;
    let corner = v.vertex % 7u;
    let row = min(corner / 2u, 3u);
    let side = select(-1.0, 1.0, (corner & 1u) == 1u);
    let model = mat4x4<f32>(v.m0, v.m1, v.m2, v.m3);
    let scale = length(model[1].xyz);
    let seed = (index * 2654435761u) ^ (bitcast<u32>(model[3].x) * 40503u) ^ (bitcast<u32>(model[3].z) * 2246822519u);
    let count = max(u32(turf.count.x), 1u);
    let root = roots[index % count];
    // A root's further blades stand off from its first.
    var at = root.xyz;
    if index >= count {
        let turn = 6.2831853 * grass_unit(seed + 11u);
        at += vec3<f32>(cos(turn), 0.0, sin(turn)) * (0.16 * sqrt(grass_unit(seed + 12u)));
    }
    let foot = (model * vec4<f32>(at, 1.0)).xyz;
    let look = look_at(foot);
    out.dark = look.dark;

    // Fewer blades further off, each a little wider: the blades are in an
    // order that makes any first few of them an even scattering of the
    // patch, so the ones kept are the first so many. One about to go
    // shrinks into the ground first.
    let away = distance(foot, eye);
    let keep = mix(1.0, growing.thin.z, smoothstep(growing.thin.x, growing.thin.y, away));
    let rank = (f32(index) + 0.5) / max(turf.count.x * growing.thin.w * growing.look.x * look.count, 1.0);
    let grown = 1.0 - smoothstep(keep * 0.8, keep, rank);
    out.tone = grass_unit(seed + 5u);
    grass_colour(foot, seed, look, &out);
    if grown <= 0.0 {
        out.gone = true;
        out.position = foot;
        out.normal = vec3<f32>(0.0, 1.0, 0.0);
        return out;
    }
    out.gone = false;
    let widen = min(inverseSqrt(max(keep * growing.thin.w, 0.04)), 3.4);

    // Whoever walks through the grass, what is swung over it, what comes
    // down on it: the map (the frame before's, for the blade then).
    let bent = pressed_at(foot, seconds < growing.eye.w);
    var shove = vec3<f32>(bent.x, 0.0, bent.y);
    var press = bent.z;
    // And the camera: blades it comes down among bow out of its way.
    let from_eye = foot - eye;
    let by = length(from_eye.xz);
    let aside = (1.0 - smoothstep(0.3, 1.2, by)) * (1.0 - smoothstep(0.5, 1.2, abs(eye.y - foot.y - 0.3)));
    if aside > 0.0 {
        shove += vec3<f32>(from_eye.x, 0.0, from_eye.z) / max(by, 0.2) * (0.9 * aside);
        press = max(press, 0.5 * aside);
    }
    let height = root.w * scale * (0.78 + 0.47 * grass_unit(seed)) * look.height * grown * (1.0 - 0.4 * press);
    let turn = 6.2831853 * grass_unit(seed + 1u);
    let wind_way = vec3<f32>(growing.wind.x, 0.0, growing.wind.y);
    let lean_to = normalize(mix(vec3<f32>(cos(turn), 0.0, sin(turn)), wind_way, look.align) + vec3<f32>(1e-4, 0.0, 0.0));
    let lean = turf.tip.w * (0.15 + 0.85 * grass_unit(seed + 2u)) * look.lean;
    let own = grass_unit(seed + 3u);

    // The wind (see `blown`).
    let blow = growing.wind.z * look.wind;
    let tipward = lean_to * lean + blown(foot, own, blow, seconds) + shove * 0.75;

    // The blade's spine: up, and over by the square of how far up.
    var rows = array<f32, 4>(0.0, 0.4, 0.75, 1.0);
    var widths = array<f32, 4>(1.0, 0.84, 0.55, 0.0);
    let t = rows[row];
    let over = min(dot(tipward, tipward), 1.0);
    let spine = foot + height * (vec3<f32>(0.0, t * (1.0 - 0.3 * over * t), 0.0) + tipward * (t * t));
    let run = normalize(vec3<f32>(0.0, 1.0 - 0.6 * over * t, 0.0) + tipward * (2.0 * t));

    // Its width: across its lean, turned most of the way to face whoever
    // looks.
    var across = vec3<f32>(-lean_to.z, 0.0, lean_to.x);
    let facing = cross(run, select(normalize(eye - foot), light, least > 0.0));
    if dot(facing, facing) > 1e-6 {
        let faced = normalize(facing);
        across = normalize(mix(across, faced * select(-1.0, 1.0, dot(across, faced) >= 0.0), 0.65));
    }
    // A taller blade is a broader one.
    var width = turf.foot.w * scale * widen * (0.75 + 0.5 * grass_unit(seed + 4u)) * clamp(height / (0.45 * look.height), 0.8, 2.2) * look.width;
    width = max(width, select(away * growing.screen.x, least, least > 0.0));
    out.position = spine + across * (0.5 * side * width * widths[row]);
    // Lit as it grows, not as it is turned to be seen: a blade turned to
    // face the camera and lit so, as it was, took the same light as every
    // other, and a lawn came out one flat tone (beside the game's, whose
    // blades catch the sun or stand edge on to it, 2026-10-20).
    let grows = vec3<f32>(-lean_to.z, 0.0, lean_to.x);
    var face = cross(grows, run);
    if face.y < 0.0 {
        face = -face;
    }
    // Rounded a little from edge to edge.
    out.normal = normalize(face + grows * (side * 0.4 * select(1.0, 0.0, row == 3u)));
    out.along = t;
    out.across = select(side, 0.0, row == 3u);
    return out;
}
