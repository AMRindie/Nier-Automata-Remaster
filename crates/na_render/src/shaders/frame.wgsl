// The per-frame uniform every scene shader shares (group 0, binding 0).
// Concatenated first. Mirrors `FrameUniform` in renderer.rs.
//
// Light values are PRE-EXPOSED (see sky.rs): multiplied by `sky.w` so a fully
// lit surface lands near 1.0.

struct Frame {
    view_proj: mat4x4<f32>,
    // Inverse of projection × rotation-only view: NDC -> view ray, for the sky.
    inv_view_rot: mat4x4<f32>,
    camera_pos: vec4<f32>,
    // xyz: toward the sun (true direction), w: sun angular radius (radians).
    sun_dir: vec4<f32>,
    // xyz: toward the ACTIVE light (the sun by day, the moon at night).
    light_dir: vec4<f32>,
    // rgb: the active light's illuminance (lux, pre-exposed), w: the sky's illuminance.
    light: vec4<f32>,
    // x: sky luminance (cd/m², pre-exposed), y: sun illuminance (pre-exposed),
    // z: day factor, w: pre-exposure.
    sky: vec4<f32>,
    // x: debug view (0 lit, 1 albedo, 2 normal, 3 mask, 4 shadow, 5 layers),
    // y: fog density (1/m), z: 1 if the sun's visibility has been worked out
    // for every pixel already (`sun_mask`, sun_mask.wgsl).
    options: vec4<f32>,
    // The light of the surroundings as someone else measured it for this
    // place (the game, for its own shaders), if `ambient_on.x` is 1: for
    // each of red, green and blue, how much arrives from everywhere (x) and
    // how much more from one side than from the other (yzw). See
    // `ambient_light` in atmosphere.wgsl. Otherwise the sky lights the
    // shade by itself.
    ambient_r: vec4<f32>,
    ambient_g: vec4<f32>,
    ambient_b: vec4<f32>,
    // y: if more than nothing, what a surface mirrors is the place's cube
    // maps' (`cubes`), times this. z: likewise their light on a surface
    // from all round it, added to the above.
    ambient_on: vec4<f32>,
    // A replacement plant's leaves: their colour times this (rgb), and how
    // much light the inside of their crown keeps (w).
    leaves: vec4<f32>,
    // The frame before's projection times its turn, about its own eye, and
    // where that eye was (w: 1 if there was a frame before to look back on).
    prev_view_rel: mat4x4<f32>,
    prev_eye: vec4<f32>,
    // x: the frame's number (to 4096), for what turns another way each
    // frame and is kept over frames. w: what of the lit pass to leave out,
    // for timing (`skipping`).
    counter: vec4<f32>,
    // The frame before's projection times its view, un-jittered, as the
    // world is (not about its eye): where on the screen what stood
    // somewhere then was (`motion_px`).
    prev_view_proj: mat4x4<f32>,
    // xy: how far this frame's jitter moved the picture, in pixels (x
    // right, y down); zw: the picture's size in pixels.
    jitter: vec4<f32>,
    // x: the time of the frame before (as `options.w`); y: 1 if there was a
    // frame before; z: the mip bias textures are read with (below 0 when
    // the picture is drawn smaller than it is shown, and upscaled); w: 1 if
    // the sky is someone else's, and ours is drawn only for its motion.
    before: vec4<f32>,
    // Reflections by rays (rt_reflect.wgsl): x 1 if they are sent; y the
    // roughness up to which a surface sends one; z how far, in metres.
    reflect: vec4<f32>,
    // x: the game's light maps in our units for one of theirs (`light_mapped`
    // in model.wgsl); 0 where they aren't read. y: 1 where DLSS Ray
    // Reconstruction denoises the frame (`denoised_after`); z: 1 where it
    // takes the rays' light as it comes (`raw_light`); w: 1 where the light
    // in the shade is path traced (`paths`).
    light_map: vec4<f32>,
};
@group(0) @binding(0) var<uniform> frame: Frame;

// How far what is drawn at `frag` (this frame's position, jittered) has
// come since the frame before, when it stood at `prev` (the frame before's
// clip position, un-jittered): where it was less where it is, in pixels, x
// right and y down. The motion vectors TAA and the upscalers read.
fn motion_px(frag: vec4<f32>, prev: vec4<f32>) -> vec2<f32> {
    if prev.w <= 1e-6 || frame.before.y < 0.5 {
        return vec2<f32>(0.0);
    }
    let n = prev.xy / prev.w;
    let was = vec2<f32>(n.x * 0.5 + 0.5, 0.5 - n.y * 0.5) * frame.jitter.zw;
    return was - (frag.xy - frame.jitter.xy);
}

// Whether the piece of the lit pass `bit` names is left out, for timing:
// 1 the cube maps' grid (all weighed), 2 the lamps, 4 a leaf's far side, 8 bounced
// light, 16 a grown leaf's sun, 32 the surroundings' light, 64 global
// illumination.
fn skipping(bit: u32) -> bool {
    return (u32(frame.counter.w) & bit) != 0u;
}

fn mip_bias() -> f32 {
    return frame.before.z;
}
// Bounced sunlight at half the picture's size (bounce.rs): rgb irradiance,
// and in alpha how far the pixel is from the eye. Black where there is none.
@group(0) @binding(10) var bounce_light: texture_2d<f32>;

// The bounced sunlight reaching a surface at pixel `frag`, `far` metres from
// the eye: of the four half-size pixels round it, those about as far away.
fn bounced(frag: vec2<f32>, far: f32) -> vec3<f32> {
    let dims = vec2<i32>(textureDimensions(bounce_light));
    if dims.x < 2 {
        return vec3<f32>(0.0);
    }
    let at = light_texel(frag, dims);
    let base = vec2<i32>(floor(at));
    let f = fract(at);
    var sum = vec3<f32>(0.0);
    var weight = 0.0;
    for (var j = 0; j < 4; j++) {
        let o = vec2<i32>(j & 1, j >> 1);
        let t = textureLoad(bounce_light, clamp(base + o, vec2<i32>(0), dims - 1), 0);
        let bilinear = select(1.0 - f.x, f.x, o.x == 1) * select(1.0 - f.y, f.y, o.y == 1);
        let w = (bilinear + 1e-3) * select(0.0, 1.0, abs(t.a - far) < 0.05 * far + 0.1);
        sum += t.rgb * w;
        weight += w;
    }
    return select(vec3<f32>(0.0), sum / weight, weight > 0.0);
}

// With ray-traced global illumination (`frame.ambient_on.w`), the light in
// the shade the rays found for the surface at pixel `frag`, `far` metres
// from the eye (rgb), and how sure that is (w: 0 where none was found).
fn screen_light(frag: vec2<f32>, far: f32) -> vec4<f32> {
    if frame.ambient_on.w < 0.5 {
        return vec4<f32>(0.0);
    }
    let dims = vec2<i32>(textureDimensions(bounce_light));
    if dims.x < 2 {
        return vec4<f32>(0.0);
    }
    let at = light_texel(frag, dims);
    let base = vec2<i32>(floor(at));
    let f = fract(at);
    var sum = vec3<f32>(0.0);
    var weight = 0.0;
    for (var j = 0; j < 4; j++) {
        let o = vec2<i32>(j & 1, j >> 1);
        let t = textureLoad(bounce_light, clamp(base + o, vec2<i32>(0), dims - 1), 0);
        let bilinear = select(1.0 - f.x, f.x, o.x == 1) * select(1.0 - f.y, f.y, o.y == 1);
        let w = (bilinear + 1e-3) * select(0.0, 1.0, abs(t.a - far) < 0.05 * far + 0.1);
        sum += t.rgb * w;
        weight += w;
    }
    if weight > 0.0 {
        return vec4<f32>(sum / weight, 1.0);
    }
    // At an edge none of the four may hold this surface (each half-size
    // pixel is one of its four's): the nearest in depth of the nine about
    // it, if near enough. (Falling back to the probes there drew a bright
    // line round everything, 2026-11-02.)
    var best = vec4<f32>(0.0, 0.0, 0.0, 1e30);
    for (var j = 0; j < 9; j++) {
        let t = textureLoad(bounce_light, clamp(base + vec2<i32>(j % 3 - 1, j / 3 - 1), vec2<i32>(0), dims - 1), 0);
        let off = abs(t.a - far);
        if off < best.w {
            best = vec4<f32>(t.rgb, off);
        }
    }
    return select(vec4<f32>(0.0), vec4<f32>(best.rgb, 1.0), best.w < 0.15 * far + 0.3);
}

const PI: f32 = 3.14159265;

// Whether DLSS Ray Reconstruction denoises the picture after ours: ours
// then keep only a few frames of the rays' light, and RR the rest (two long
// histories one after the other trail behind what moves). Ours still
// filter: what they are given is in blocks (the GI's rays are sent from one
// pixel in four, the shadows' rays shared over 4x4), and handed to RR as it
// came it stayed as blotches on everything (2026-11-03). RR wants noise of every pixel its own.
fn denoised_after() -> bool {
    return frame.light_map.y > 0.5;
}

// Whether the rays' light goes to Ray Reconstruction as it comes, neither
// added up over frames nor filtered by ours: where a path is traced from
// every pixel, so that its noise is each pixel's own, which is what RR
// wants.
fn raw_light() -> bool {
    return frame.light_map.z > 0.5;
}

// Whether the light in the shade is path traced: plants and grass take it
// too, and what reflections meet is lit by a bounce more (rt_reflect.wgsl).
fn paths() -> bool {
    return frame.light_map.w > 0.5;
}

// Where in the bounced-light target (half the picture's size, or for paths
// at medium and high its own) the picture's pixel `frag` falls, in its
// texels.
fn light_texel(frag: vec2<f32>, dims: vec2<i32>) -> vec2<f32> {
    return frag * (vec2<f32>(dims) / max(frame.jitter.zw, vec2<f32>(1.0))) - 0.5;
}

// The lamps of the place: lights that shine from a point, each to a
// distance and no further. `at` is where (xyz) and how far it reaches (w);
// `colour` its light at no distance (rgb, illuminance in the frame's units)
// and the distance within which it is at its full strength (w).
struct Lamp {
    at: vec4<f32>,
    colour: vec4<f32>,
};
// A spot light of the place: `at` where it is (xyz) and how far it
// reaches (w); `way` the way to it from what it lights (xyz) and the cosine
// of its cone's edge (w); `colour` its light at no distance (rgb) and how
// fast it comes up inside the edge (w); `fall` one over its reach and a
// scale (xy) for how it falls off with distance.
struct Spot {
    at: vec4<f32>,
    way: vec4<f32>,
    colour: vec4<f32>,
    fall: vec4<f32>,
};
struct Lamps {
    // x: how many of `all` are lit, y: how many of `spots`.
    count: vec4<f32>,
    all: array<Lamp, 32>,
    spots: array<Spot, 16>,
};
@group(0) @binding(6) var<uniform> lamps: Lamps;

// The cube maps of the place: pictures of what is round a spot, each
// standing for a box of the world about it. A surface is lit, and mirrors,
// by the two whose boxes it is nearest (the game's own way: its
// `SelectCubeTex` compute pass and `g_CubeTexArray`).
struct Cube {
    // The rows of the matrix that takes a place in the world to the box's
    // own axes, its middle at the origin.
    x: vec4<f32>,
    y: vec4<f32>,
    z: vec4<f32>,
    // xyz: half the box's width along each. w: which of `cube_maps` is its.
    half: vec4<f32>,
};
struct Cubes {
    // x: how many of `all` there are.
    count: vec4<f32>,
    // The grid of which can be nearest where (cube_grid.wgsl): xyz its
    // lowest corner in the world, w a cell's width (0: no grid).
    grid: vec4<f32>,
    all: array<Cube, 128>,
};
@group(0) @binding(7) var<uniform> cubes: Cubes;
@group(0) @binding(15) var<storage, read> cube_grid: array<vec2<u32>>;
@group(0) @binding(8) var cube_maps: texture_cube_array<f32>;
@group(0) @binding(9) var cube_sampler: sampler;

// The two cube maps for the pixel being shaded (xy: which) and how much of
// each (zw): set by `find_cubes`, read by `cube_light`.
var<private> cube_place: vec4<f32>;

// Weighs the `i`th cube map's box for a surface at `here`: into `near` and
// `which` if it is one of the two nearest so far.
fn weigh_cube(i: i32, here: vec4<f32>, near: ptr<function, vec2<f32>>, which: ptr<function, vec2<f32>>) {
    let cube = cubes.all[i];
    let p = vec3<f32>(dot(cube.x, here), dot(cube.y, here), dot(cube.z, here));
    let outside = p - clamp(p, -cube.half.xyz, cube.half.xyz);
    let far = dot(outside, outside) + 1.0;
    if far < (*near).x {
        *near = vec2<f32>(far, (*near).x);
        *which = vec2<f32>(cube.half.w, (*which).x);
    } else if far < (*near).y {
        (*near).y = far;
        (*which).y = cube.half.w;
    }
}

// Finds the cube maps for a surface at `world`: the two whose boxes it is
// in or nearest, each weighed by how much nearer it is than the other.
// Within the grid about the eye, of the few its cell says can be (weighing
// all sixty-odd for every pixel cost 9 ms a frame at 1440p, 2026-10-27);
// elsewhere of all.
fn find_cubes(world: vec3<f32>) {
    var near = vec2<f32>(10000.0);
    var which = vec2<f32>(-1.0);
    let count = i32(cubes.count.x);
    let here = vec4<f32>(world, 1.0);
    var weighed = false;
    let cell = vec3<i32>(floor((world - cubes.grid.xyz) / max(cubes.grid.w, 1e-3)));
    if cubes.grid.w > 0.0 && !skipping(1u) && all(cell >= vec3<i32>(0)) && all(cell < vec3<i32>(CUBE_GRID)) {
        let packed = cube_grid[u32(cell.x) + CUBE_GRID.x * (u32(cell.y) + CUBE_GRID.y * u32(cell.z))];
        if (packed.x & 0xffu) != CUBE_GRID_FULL {
            weighed = true;
            for (var k = 0u; k < 8u; k++) {
                let i = (select(packed.y, packed.x, k < 4u) >> ((k % 4u) * 8u)) & 0xffu;
                if i == 0xffu {
                    break;
                }
                weigh_cube(i32(i), here, &near, &which);
            }
        }
    }
    if !weighed {
        for (var i = 0; i < 128; i++) {
            if i >= count {
                break;
            }
            weigh_cube(i, here, &near, &which);
        }
    }
    var place = vec4<f32>(max(which.x, 0.0), 0.0, 1.0, 0.0);
    if which.y >= 0.0 {
        let both = max(near.x + near.y, 0.01);
        place = vec4<f32>(which.x, which.y, 1.0 - near.x / both, 1.0 - near.y / both);
    }
    cube_place = place;
}

// The grid's size in cells (renderer.rs `CUBE_GRID`), and the first byte of
// a cell where too many can be nearest to list.
const CUBE_GRID: vec3<u32> = vec3<u32>(128u, 32u, 128u);
const CUBE_GRID_FULL: u32 = 254u;

// What the place's cube maps show towards `way`, as blurred as `level`
// says (0 sharp, 4 the whole of a side as one colour). `find_cubes` first.
fn cube_light(way: vec3<f32>, level: f32) -> vec3<f32> {
    let first = textureSampleLevel(cube_maps, cube_sampler, way, i32(cube_place.x), level).rgb;
    let second = textureSampleLevel(cube_maps, cube_sampler, way, i32(cube_place.y), level).rgb;
    return first * cube_place.z + second * cube_place.w;
}

// Whether the light of the surroundings is someone's measure of the place
// (the game's), not our sky's.
fn ambient_given() -> bool {
    return frame.ambient_on.x > 0.5 || frame.ambient_on.z > 0.0;
}

// The lamps' light on a surface at `world` facing `n`: each lamp's by how
// squarely it meets the surface, falling off from its full strength at its
// inner distance to nothing at its reach, as the game's own shaders have it
// (`ps_fp_pbs00`: the square of what is left of the way out); and the spot
// lights' (`spot_on`).
fn lamp_light(world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    if skipping(2u) {
        return sum;
    }
    let lit = i32(lamps.count.x);
    for (var i = 0; i < 32; i++) {
        if i >= lit {
            break;
        }
        sum += lamp_on(i, world, n);
    }
    return sum + spot_light(world, n);
}

// One lamp's light on a surface at `world` facing `n` (see `lamp_light`).
fn lamp_on(i: i32, world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let lamp = lamps.all[i];
    let to = lamp.at.xyz - world;
    let far = length(to);
    if far >= lamp.at.w {
        return vec3<f32>(0.0);
    }
    let left = 1.0 - clamp((far - lamp.colour.w) / max(lamp.at.w - lamp.colour.w, 1e-3), 0.0, 1.0);
    return lamp.colour.rgb * (left * left * max(dot(n, to / max(far, 1e-4)), 0.0));
}

// The spot lights' light on a surface at `world` facing `n`.
fn spot_light(world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    let lit = i32(lamps.count.y);
    for (var i = 0; i < 16; i++) {
        if i >= lit {
            break;
        }
        sum += spot_on(i, world, n);
    }
    return sum;
}

// One spot light's, as the game's own shaders have it (`ps_fp_pbs00`):
// nothing outside its cone; inside, rising to full strength away from the
// cone's edge and falling off with distance, each the square of a clamped
// line; and the surface lit as if from the way the light points, not from
// the light itself.
fn spot_on(i: i32, world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let spot = lamps.spots[i];
    let to = spot.at.xyz - world;
    let far = length(to);
    let inside = max(dot(to / max(far, 1e-4), spot.way.xyz), 0.0);
    if inside <= spot.way.w {
        return vec3<f32>(0.0);
    }
    let edge = clamp(spot.colour.w * clamp(inside - spot.way.w, 0.0, 1.0), 0.0, 1.0);
    let reach = clamp(spot.fall.y * (1.0 - clamp(spot.fall.x * far, 0.0, 1.0)), 0.0, 1.0);
    return spot.colour.rgb * (edge * edge * reach * reach * max(dot(n, spot.way.xyz), 0.0));
}

// Lamps and spots as one list (the lamps first): how many, where the k-th
// is, and its light on a surface at `world` facing `n`.
fn light_count() -> i32 {
    return min(i32(lamps.count.x), 32) + min(i32(lamps.count.y), 16);
}

fn light_place(k: i32) -> vec3<f32> {
    let lit = min(i32(lamps.count.x), 32);
    if k < lit {
        return lamps.all[k].at.xyz;
    }
    return lamps.spots[k - lit].at.xyz;
}

fn light_on(k: i32, world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let lit = min(i32(lamps.count.x), 32);
    if k < lit {
        return lamp_on(k, world, n);
    }
    return spot_on(k - lit, world, n);
}

// How many lights rays are sent towards from a surface: the strongest
// there (`strongest_lights`); the rest count as unshadowed.
const LIGHT_RAYS: i32 = 4;
// A spot light that reaches further than this, in metres, is a fill the
// designers hung in the air to brighten a place, not a lamp anyone sees:
// it casts no shadow, as it casts none in the game. (A shadow of 2B from
// an 81-degree spot of 30 m reach seven metres over a walkway with nothing
// there, 2026-11-15; the fixtures over the next walkway were 72-degree
// spots of 6 m reach, so the cone's width tells them apart no better than
// nothing.)
const FILL_REACH: f32 = 15.0;

// Whether light `k` (`light_on`'s numbering) casts shadows.
fn light_casts(k: i32) -> bool {
    let lit = min(i32(lamps.count.x), 32);
    return k < lit || lamps.spots[k - lit].at.w < FILL_REACH;
}

// The strongest `LIGHT_RAYS` lights on a surface at `world` facing `n`:
// their numbers in `light_on`'s list (-1: none) and how strong each is
// (by its brightness), and how strong all of them are together (w of the
// second).
struct Strongest {
    which: vec4<i32>,
    strength: vec4<f32>,
    all: f32,
};

fn strongest_lights(world: vec3<f32>, n: vec3<f32>) -> Strongest {
    var out = Strongest(vec4<i32>(-1), vec4<f32>(0.0), 0.0);
    let count = light_count();
    for (var k = 0; k < 48; k++) {
        if k >= count {
            break;
        }
        let w = dot(light_on(k, world, n), vec3<f32>(0.2126, 0.7152, 0.0722));
        if w <= 0.0 || !light_casts(k) {
            continue;
        }
        out.all += w;
        // In the place of the weakest of the four so far, if stronger.
        var low = 0;
        for (var j = 1; j < 4; j++) {
            if out.strength[j] < out.strength[low] {
                low = j;
            }
        }
        if w > out.strength[low] {
            out.strength[low] = w;
            out.which[low] = k;
        }
    }
    return out;
}

// Where a ray towards a light stops short of it: lamps hang inside their
// fittings, which would otherwise shade everything they light.
fn light_ray_stop(far: f32) -> f32 {
    return far - max(0.3, 0.05 * far);
}

// How wide a lamp is taken to be, in metres, for the soft edge of its
// shadow: the rays towards it are spread over a disc that wide.
const LAMP_RADIUS: f32 = 0.12;
