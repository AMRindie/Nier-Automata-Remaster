// Forward shading for WMB materials.
//
// Approximates the game's PBS00 inputs as decoded from its G-buffer shader
// (docs/render-pipeline.md): albedo; mask R = metalness, G = glossiness,
// B = occlusion; tangent-space normal map.
//
// Lit in real photometric units, pre-exposed (sky.rs): the active light's
// illuminance with cascaded shadows, the sky's illuminance as ambient,
// and the atmosphere itself in reflections.
// Prepended: frame.wgsl, atmosphere.wgsl, shadow_common.wgsl.

struct Material {
    albedo_color: vec4<f32>, // rgb; w = 1 replaces the albedo map, w = 2 multiplies it
    pbr: vec4<f32>,          // glossiness, metallic, gloss override, metal override
    tile: vec4<f32>,         // uv scale (xy), intensity of an unlit material (z), a plant's thickness scale, 0 for what isn't one, negative for a replacement plant's leaves (w)
    flags: vec4<f32>,        // the alpha a cut-out is cut below (0: not one), use normal map, use occlusion map, unlit
    present: vec4<f32>,      // has albedo, has mask, has normal, is a decal
    layers: vec4<f32>,       // layer count, blend softness, PBS11 weighting, PBS11 no-height flag
    layer_tile: vec4<f32>,   // layer 2 tiling (xy), layer 3 tiling (zw), both over uv1
    layer_gloss: vec4<f32>,  // glossiness of layers 1-3
    layer_metal: vec4<f32>,  // metalness of layers 1-3; which faces of a cut-out show (w: see `culled`)
    detail: vec4<f32>,       // detail normal tiling over uv1 (xy), use detail, mask reads uv1
    // How the surface is lit: [0].x the kind (0 as the game's ps_fp_pbs,
    // 1 hair, 2 cloth: see `fabric`), the rest that kind's numbers.
    shading: array<vec4<f32>, 5>,
    // How fast its textures slide (layer 1 xy, layer 2 zw; then the detail
    // normals'), in the game's numbers: see `UV_ANIMATION`.
    animation: array<vec4<f32>, 2>,
    // Wet where the vertex colour's alpha says (see `wetness`): on, unused,
    // the colour's factor when wet, the glossiness when wet.
    wet: vec4<f32>,
    // The sea's waves this frame, as the game gives its draw them (see
    // `sea_wave`); `waves[4].w` 1 where there are any.
    waves: array<vec4<f32>, 5>,
};

// How far the sea rises at `world` along its vertex's normal, by the game's
// `vs_wtr02`: two rings of waves going out from two points (each a cosine of
// the distance, raised to a power, and halved up), the second weighted by
// the vertex colour's alpha; each scaled by a stepped number of the
// distance from the world's origin, as the game has it.
fn sea_wave(world: vec3<f32>, alpha: f32) -> f32 {
    let p1 = material.waves[0];
    let p2 = material.waves[2];
    let other = material.waves[4];
    let far = length(world);
    let c2 = pow((cos(p2.w - p2.y * distance(world, material.waves[3].xyz)) + 1.0) * 0.5, other.y);
    let c1 = pow((cos(p1.w - p1.y * distance(world, material.waves[1].xyz)) + 1.0) * 0.5, other.x);
    let second = (c2 + 1.0) * p2.x * (fract(far * p2.z) * 0.5 + 0.5) * alpha;
    let first = (c1 + 1.0) * p1.x * (fract(far * p1.z) * 0.5 + 0.5);
    return first + second;
}
@group(1) @binding(0) var<uniform> material: Material;

// A material's textures sliding over it (decoded from `ps_fp_pbs11`, as
// every `ps_fp_*` has it): each layer's uv, tiled, has `g_UvOffset` added
// (layer 1 xy, layer 2 zw; the detail normals `g_UvOffsetDN`), which the
// game's CPU moves on each frame by the material's `g_UvAnimation1`/`2`
// (`g_DN_Animation1`/`2`). This is how far a rate of 1 moves in a second,
// measured in the game (2026-10-21, standing in the desert: the sand's
// layer-2 offset in six frame traces, 120 to 4240 frames apart, moved
// 0.0004216 a frame in u and 0.0011243 in v, at 60 frames a second, from
// rates of 30 and 80). The desert's sand (`sand_*`, PBS11): layer 2, a flat
// sand whose alpha is wisps, drifts over the rippled sand. Its game time
// runs on through a stalled frame (a trace) by a few frames' worth: by
// time, not frames.
const UV_ANIMATION: f32 = 8.43e-4;

// Where the textures have slid to: layers (xy, zw), then detail normals.
// Water the game has slid this frame holds where to, as the game has it
// (`g_UvOffset`, `g_UvOffsetDN`: model.rs `slide_water`; flagged in
// `wet.w`; `wet.z` is the sea): its waterfalls pour faster than the sand's measure says.
fn slid(which: u32) -> vec4<f32> {
    if material.shading[0].x > 5.5 && material.wet.w > 0.5 {
        return material.animation[which];
    }
    return fract(frame.options.w * UV_ANIMATION * material.animation[which]);
}
@group(1) @binding(1) var albedo_map: texture_2d<f32>;
@group(1) @binding(2) var mask_map: texture_2d<f32>;
@group(1) @binding(3) var normal_map: texture_2d<f32>;
@group(1) @binding(4) var material_sampler: sampler;
@group(1) @binding(5) var albedo_map2: texture_2d<f32>;
@group(1) @binding(6) var albedo_map3: texture_2d<f32>;
@group(1) @binding(7) var normal_map2: texture_2d<f32>;
@group(1) @binding(8) var normal_map3: texture_2d<f32>;
@group(1) @binding(9) var light_map: texture_2d<f32>;
@group(1) @binding(10) var detail_map: texture_2d<f32>;

// The sun's visibility at every pixel, where the frame has worked it out
// beforehand (`frame.options.z`); a white texel otherwise.
@group(0) @binding(5) var sun_mask: texture_2d<f32>;

// How much of the sun reaches this fragment (1 = all of it).
fn sun_visibility(world: vec3<f32>, geometric_normal: vec3<f32>, frag: vec2<f32>) -> f32 {
    // A mesh the game keeps the sun's shadow off (`g_ShadowParam.x`).
    if material.layer_gloss.w > 0.5 {
        return 1.0;
    }
    // Hair: light goes some way into it (`hair_sun`, shadow_common.wgsl).
    if material.shading[0].x > 0.5 && material.shading[0].x < 1.5 {
        return hair_sun(world, geometric_normal, frag);
    }
    if frame.options.z > 0.5 {
        return textureLoad(sun_mask, vec2<i32>(frag), 0).r;
    }
    return sun_shadow(world, geometric_normal, frag);
}

// How much of the sky this fragment's place sees (1 = all of it), where the
// frame has worked it out; all of it otherwise.
fn sky_visibility(frag: vec2<f32>) -> f32 {
    if frame.options.z > 0.5 {
        return textureLoad(sun_mask, vec2<i32>(frag), 0).g;
    }
    return 1.0;
}

// How many levels down its texture's chain skin's colour is read for the
// sun's light on it (see `soft` in `fs_main`).
const SKIN_SOFTEN: f32 = 2.0;

// The least of the sky's light a place gets however little sky it sees:
// what the ground and the walls about it throw back.
const SKY_FLOOR: f32 = 0.5;

// How open the pixel's near surroundings are, where rays have found that
// out (the mask's third channel; 1 where they haven't).
fn near_open(frag: vec2<f32>) -> f32 {
    if frame.options.z > 0.5 {
        return textureLoad(sun_mask, vec2<i32>(frag), 0).b;
    }
    return 1.0;
}

// The game's light maps (renderer.rs `set_light_maps`), which it works out
// as it runs (Enlighten's) for what holds still: the light reaching a
// surface (rgb), and the way most of it comes from (xyz, 0 to 1 for -1 to
// 1), each an array of atlases.
@group(0) @binding(19) var light_irradiance: texture_2d_array<f32>;
@group(0) @binding(20) var light_way: texture_2d_array<f32>;

// Where a draw's light is in them (model.rs `LightRect`), one a placement:
// `place` takes a vertex's light-map coordinates into the atlas (xy times,
// zw on); `layer.x` is the atlas's layer, `layer.y` 1 if the placement has
// a place at all.
struct LightRect {
    place: vec4<f32>,
    layer: vec4<f32>,
};
@group(0) @binding(21) var<storage, read> light_rects: array<LightRect>;

// The ground wetted by feet out of the water (wet_ground.wgsl): its first
// two entries are where the map is (its first cell, x and z; a cell's size;
// how many cells to a side), then its cells (how wet, and at what height).
@group(0) @binding(22) var<storage, read> wet_ground: array<vec2<f32>>;

// How dark a wet surface is beside a dry one, and how glossy at the least,
// where the water left it wet (not the game's own wet surfaces, which say
// their own).
const WET_DARK: f32 = 0.6;
const WET_GLOSS: f32 = 0.8;

// How wet the ground is at `world`, between the map's cells: none where
// whoever wetted it stood well above or below.
fn ground_wet(world: vec3<f32>) -> f32 {
    let size = wet_ground[1].x;
    if size <= 0.0 {
        return 0.0;
    }
    let n = i32(wet_ground[1].y);
    let origin = vec2<i32>(wet_ground[0]);
    let p = world.xz / size - 0.5;
    let base = vec2<i32>(floor(p));
    let f = fract(p);
    var wet = 0.0;
    for (var i = 0; i < 4; i++) {
        let c = base + vec2<i32>(i & 1, i >> 1u);
        if any(c < origin) || any(c >= origin + vec2<i32>(n)) {
            continue;
        }
        let v = wet_ground[2 + (((c.y % n) + n) % n) * n + ((c.x % n) + n) % n];
        let w = select(1.0 - f.x, f.x, (i & 1) == 1) * select(1.0 - f.y, f.y, (i >> 1u) == 1);
        wet += w * v.x * (1.0 - smoothstep(0.15, 0.4, abs(world.y - v.y)));
    }
    return wet;
}

// How wet a thing bent by bones is at height `y`: below the line the water
// left on it, as its draw's own numbers say (`own.w`: the line's height in
// centimetres above 5000 metres down, and in its fraction how wet).
fn body_wet(own: vec4<f32>, y: f32) -> f32 {
    let amount = fract(own.w);
    if amount <= 0.0 {
        return 0.0;
    }
    let line = floor(own.w) / 100.0 - 5000.0;
    return amount * (1.0 - smoothstep(line - 0.06, line + 0.02, y));
}
// Where the draw's placements' rects begin in `light_rects` (model.rs
// `LightDraw`), or `LIGHT_NONE`.
struct LightDraw {
    first: u32,
    unused0: u32,
    unused1: u32,
    unused2: u32,
};
var<immediate> light_draw: LightDraw;
const LIGHT_NONE: u32 = 0xffffffffu;

// The game's lobe for light that comes mostly from one way (`ps_fp_pbs00`):
// of `c`, a cosine, and `k`, how much of the lobe there is.
fn light_lobe(c: f32, k: f32) -> f32 {
    let t = (c + 1.0) * 0.5;
    let q = t * t;
    return k * ((2.0 * q * t - q * q) * 3.333333 - 1.0) + 1.0;
}

// The light in the shade on a surface the game lights by its light maps
// (`ps_fp_pbs00_xxexx` and the other `e` shaders), in our units, as the game
// works it out: the map's light, turned to the surface's normal `n` by the
// way it mostly comes from, against the plain surface's `flat` (the map is
// made for that); where `n` turns away from `flat`, more of it is the
// surface's own `colour` bounced back. w: 1 where the draw has a place in
// the maps.
fn light_mapped(at_rect: u32, uv: vec2<f32>, n: vec3<f32>, flat: vec3<f32>, colour: vec3<f32>) -> vec4<f32> {
    if at_rect == LIGHT_NONE || frame.light_map.x <= 0.0 {
        return vec4<f32>(0.0);
    }
    let light_rect = light_rects[at_rect];
    if light_rect.layer.y < 0.5 {
        return vec4<f32>(0.0);
    }
    let at = uv * light_rect.place.xy + light_rect.place.zw;
    let layer = i32(light_rect.layer.x);
    let way = textureSampleLevel(light_way, ddgi_sampler, at, layer, 0.0).xyz * 2.0 - 1.0;
    let along = dot(flat, way);
    if along == 0.0 {
        return vec4<f32>(0.0);
    }
    let irradiance = textureSampleLevel(light_irradiance, ddgi_sampler, at, layer, 0.0).rgb;
    let turned = 0.5 - 0.5 * dot(flat, n);
    let mostly = normalize(2.0 * way - flat * along);
    let c = dot(flat, mostly);
    let k = 1.0 + min(c, 0.0);
    let share = light_lobe(dot(n, mostly), k) / light_lobe(c, k) * (1.0 - turned);
    return vec4<f32>(irradiance * (turned * colour + share) * frame.light_map.x, 1.0);
}

struct VsIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv0: vec2<f32>,
    @location(4) uv1: vec2<f32>,
    @location(5) color: vec4<f32>,
    // Per-instance world transform, by column.
    @location(6) m0: vec4<f32>,
    @location(7) m1: vec4<f32>,
    @location(8) m2: vec4<f32>,
    @location(9) m3: vec4<f32>,
    // Per-instance plant sway: the game's three `g_randSeed` vectors, three
    // numbers of each. All zero for whatever doesn't sway. `sway0.w` is 1
    // for a thing that moves about (see `ambient_light`), `sway1.w` is the
    // instances' mark for the debug view of levels of detail, and `sway2.w`
    // how far the instance is into a change of level (see `gives_way`).
    @location(10) sway0: vec4<f32>,
    @location(11) sway1: vec4<f32>,
    @location(12) sway2: vec4<f32>,
    // Per-instance lean in our own wind: see `bent`.
    @location(13) bend: vec4<f32>,
    // Where the vertex is in its light map (the game's third UV set).
    @location(18) uv2: vec2<f32>,
};

// Where an instance stood in the frame before, for its motion: its world
// transform by row (three rows of four, the translation in each `w`), and
// what of its wind changes from frame to frame (the game's two sway phases,
// `sway0.y` and `sway1.y`, then `bend.xy`).
struct Before {
    @location(14) r0: vec4<f32>,
    @location(15) r1: vec4<f32>,
    @location(16) r2: vec4<f32>,
    @location(17) wind: vec4<f32>,
};

// A skinned model's vertex: the same, with which bones move it. A draw's
// bones are rows of `bone_rows` from `first_row` on, three rows to a bone.
struct SkinIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv0: vec2<f32>,
    @location(4) uv1: vec2<f32>,
    @location(5) color: vec4<f32>,
    @location(6) slots: vec4<u32>,
    @location(7) weights: vec4<f32>,
    // Where the draw's bones start, and where they started in the frame
    // before (for its motion).
    @location(8) first_rows: vec2<u32>,
    // The draw's fade (x) and mark (y), as an instance's `sway2.w` and `sway1.w`.
    @location(9) detail: vec2<f32>,
    // The light of the draw's surroundings as the game measured it: see
    // `own_r` in atmosphere.wgsl. All zero for none.
    @location(10) light_r: vec4<f32>,
    @location(11) light_g: vec4<f32>,
    @location(12) light_b: vec4<f32>,
    // A colour for the draw's surface: times its own if `w` is 2, in place
    // of it if `w` is 1.
    @location(13) paint: vec4<f32>,
    // The game's glow over a pattern for the draw (see `glow` in
    // `fs_main`): colour and how far it has spread; where its band is.
    @location(14) glow0: vec4<f32>,
    @location(15) glow1: vec4<f32>,
};
// Bone-to-world matrices as the game holds them: three rows of four to a
// bone, the translation in each row's w.
@group(2) @binding(0) var<storage, read> bone_rows: array<vec4<f32>>;

struct VsOut {
    // Invariant: the depth pre-pass and the lit pass must put a vertex in
    // the same place to the last bit, whatever else differs between them.
    @invariant @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv0: vec2<f32>,
    @location(4) uv1: vec2<f32>,
    @location(5) color: vec4<f32>,
    // The instance's fade (x) and mark (y).
    @location(6) @interpolate(flat) detail: vec2<f32>,
    // How far the wind has moved this vertex, in metres.
    @location(7) shift: f32,
    // Numbers of the draw's own, in one varying (the fragment stage has
    // sixteen and the front-facing flag takes one):
    // x, from 0 to 1, the placement's own, to tell one plant from the next by;
    // y, 1 for a thing bent by bones, or one that moves about: the game
    // lights those by a measure of where they are, not by the place's cube
    // maps (`ambient_light`), and that measure, where the draw has its own,
    // follows; z, where the band of its glow is (`glow`).
    @location(8) @interpolate(flat) own: vec4<f32>,
    // The draw's glow over a pattern: its colour and how far it has spread.
    @location(9) @interpolate(flat) glow: vec4<f32>,
    @location(10) @interpolate(flat) light_r: vec4<f32>,
    @location(11) @interpolate(flat) light_g: vec4<f32>,
    @location(12) @interpolate(flat) light_b: vec4<f32>,
    // A colour of the draw's own: times its surface's if `w` is 2 (the
    // game's mesh colour, which is how it dyes hair), in place of it if
    // `w` is 1.
    @location(13) @interpolate(flat) paint: vec4<f32>,
    // Where this point was in the frame before, through the frame before's
    // camera (un-jittered): see `motion_px`.
    @location(14) prev: vec4<f32>,
    // Where it is in its light map (`light_mapped`), and where its
    // placement's rect is in `light_rects` (`LIGHT_NONE` for none, and for
    // what bones bend).
    @location(15) uv2: vec2<f32>,
    @location(16) @interpolate(flat) light_at: u32,
};

// The game's plant sway, from its `vs_plant_*` vertex shaders: where a
// vertex of a plant stands in its model once the wind has moved it. How far
// it moves is the vertex colour's red; the green offsets its phase. With the
// seeds all zero it stands where it stood.
fn swayed(position: vec3<f32>, normal: vec3<f32>, color: vec4<f32>, world: vec3<f32>, s0: vec4<f32>, s1: vec4<f32>, s2: vec4<f32>) -> vec3<f32> {
    let a = s1.y - color.y * s1.z;
    let side = (vec2<f32>(sin(a), sin(a * 0.7)) + 1.0) * s2.xz * s1.x;
    let lift = max(0.2, s2.y) * (cos(a) + 1.0) * s1.x;
    let along = (cos(s0.y - s0.z * length(world)) + 1.0) * s0.x;
    return position + color.x * (normal * along + vec3<f32>(side.x, lift, side.y));
}

// A wind of our own on trees, which the game's stand stock still but for
// their leaves' flutter: `bend` is how far the top of the tree is pushed
// over (world x and z, metres) and how tall the tree is in its own space. A
// vertex goes with it by the square of how high up the tree it is, and
// further the further out from the trunk it hangs, so that the tips of the
// branches move most and the foot not at all. Nothing where the height is 0.
fn bent(position: vec3<f32>, bend: vec4<f32>) -> vec3<f32> {
    if bend.z <= 0.0 {
        return vec3<f32>(0.0);
    }
    let up = clamp(position.y / bend.z, 0.0, 1.0);
    let out = clamp(length(position.xz) / bend.z, 0.0, 1.0);
    let share = up * up + 0.6 * up * out;
    return vec3<f32>(bend.x, -0.15 * length(bend.xy) * share, bend.y) * share;
}

// A leaf of the game's second plant shader (`vs_plant01`) is stored as a
// point: every corner of it at the same place, and with each corner, where
// it lies from that point as whoever looks sees it (right, up, towards the
// eye). The shader spreads the leaf out, so that it always faces the
// viewer. Such a vertex carries those three numbers where others carry a
// tangent, and says so with a `tangent.w` beyond +-2. `right` and `up` are
// the viewer's, in the world; the answer is in the model's own space, to be
// placed by `model` like any other position.
fn card_corner(corner: vec3<f32>, right: vec3<f32>, up: vec3<f32>, model: mat4x4<f32>) -> vec3<f32> {
    let facing = right * corner.x + up * corner.y + cross(right, up) * corner.z;
    let turn = mat3x3<f32>(model[0].xyz, model[1].xyz, model[2].xyz);
    return (facing * turn) / length(model[0].xyz);
}

// A leaf card's corner spread out to face the viewer, in the model's own
// space (see `card_corner`); any other vertex where it is. And the tangent
// to go with it.
fn spread(v: VsIn, model: mat4x4<f32>, tangent: ptr<function, vec4<f32>>) -> vec3<f32> {
    var position = v.position;
    *tangent = v.tangent;
    if abs(v.tangent.w) > 2.0 {
        let right = normalize(frame.inv_view_rot[0].xyz);
        let up = normalize(frame.inv_view_rot[1].xyz);
        position += card_corner(v.tangent.xyz, right, up, model);
        // The leaf's own right is the viewer's.
        *tangent = vec4<f32>(right * mat3x3<f32>(model[0].xyz, model[1].xyz, model[2].xyz), sign(v.tangent.w));
    }
    return position;
}

// Where a vertex of a placed model is drawn, in the world: placed by
// `model`, and where the wind has it at `time` (seconds), by the game's
// sway seeds `s0` and `s1` (with the instance's third) and our lean `bend`.
// `position` is in the model's own space.
fn blown(v: VsIn, position: vec3<f32>, model: mat4x4<f32>, s0: vec4<f32>, s1: vec4<f32>, bend: vec4<f32>, time: f32) -> vec4<f32> {
    // Lit where it stands; drawn where the wind has it, as the game does.
    let world = model * vec4<f32>(position, 1.0);
    var moved = model * vec4<f32>(swayed(position, v.normal, v.color, world.xyz, s0, s1, v.sway2), 1.0) + vec4<f32>(bent(position, bend), 0.0);
    // A wind of our own for a replacement plant, which the game's knows
    // nothing of: by the vertex's wind weight, which is nothing on the trunk
    // and grows out along each limb, and its phases (`uv1`, see
    // na_formats::flora): a whole limb, with all that grows from it, sways
    // as one, in its own time and out of step with the next, more at its
    // tip than near the trunk; and each spray of leaves at the ends flutters
    // as one, faster, mostly along its normal. (With a phase that ran through
    // space instead, the two ends of a limb swung apart and the corners of a
    // spray each went their own way.) `bend.w` is how far the leaves
    // flutter, in metres, the limbs swinging some times that.
    if bend.w > 0.0 {
        let weight = v.color.r;
        let own = fract(sin(dot(model[3].xz, vec2<f32>(12.9898, 78.233))) * 43758.5453) * 6.2831853;
        let wind = vec3<f32>(0.7068, 0.0, 0.7075);
        let across = vec3<f32>(-wind.z, 0.0, wind.x);
        let gust = sin(dot(world.xz, wind.xz) * 0.35 - time * 0.9) * 0.5 + 0.5;
        let limb = time * 1.9 + v.uv1.x * 6.2831853 + own;
        let reach = weight * sqrt(weight) * 3.6 * bend.w * (0.6 + 0.4 * gust);
        let swing = (wind * sin(limb) + vec3<f32>(0.0, 0.35, 0.0) * sin(limb * 1.3 + 1.1) + across * (0.3 * sin(limb * 0.7 + 2.0))) * reach;
        let leaf = smoothstep(0.35, 1.0, weight);
        let at = time * 6.1 + v.uv1.y * 6.2831853 + own;
        let flutter = normalize((model * vec4<f32>(v.normal, 0.0)).xyz + vec3<f32>(0.0, 1e-4, 0.0)) * (sin(at) * 0.6 + sin(at * 1.37 + 0.7) * 0.4) * (leaf * leaf * bend.w * (0.7 + 0.3 * gust));
        moved = vec4<f32>(moved.xyz + swing + flutter, moved.w);
    }
    return moved;
}

// A placed model's vertex as this frame has it; `moved` is where it is
// drawn in the world. Its place in the frame before is left as where it is
// now (`vs_motion` works it out).
fn placed(v: VsIn, instance: u32, moved: ptr<function, vec4<f32>>) -> VsOut {
    let model = mat4x4<f32>(v.m0, v.m1, v.m2, v.m3);
    var tangent: vec4<f32>;
    let position = spread(v, model, &tangent);
    let world = model * vec4<f32>(position, 1.0);
    // `frame.options.w` is the time in seconds.
    *moved = blown(v, position, model, v.sway0, v.sway1, v.bend, frame.options.w);
    var o: VsOut;
    o.shift = length((*moved).xyz - world.xyz);
    o.own.x = fract(sin(dot(model[3].xz, vec2<f32>(12.9898, 78.233))) * 43758.5453);
    o.clip = frame.view_proj * *moved;
    o.prev = o.clip;
    o.world = world.xyz;
    // Placements use uniform scale, so the model matrix itself carries
    // directions; the fragment stage renormalizes.
    o.normal = (model * vec4<f32>(v.normal, 0.0)).xyz;
    o.tangent = vec4<f32>((model * vec4<f32>(tangent.xyz, 0.0)).xyz, tangent.w);
    o.uv0 = v.uv0;
    o.uv1 = v.uv1;
    o.uv2 = v.uv2;
    o.light_at = select(LIGHT_NONE, light_draw.first + instance, light_draw.first != LIGHT_NONE);
    o.color = v.color;
    o.detail = vec2<f32>(v.sway2.w, v.sway1.w);
    o.own.y = v.sway0.w;
    return o;
}

@vertex
fn vs_main(v: VsIn, @builtin(instance_index) instance: u32) -> VsOut {
    var moved: vec4<f32>;
    return placed(v, instance, &moved);
}

// As `vs_main`, and where the vertex was in the frame before: placed as the
// instance was then, in the wind as it blew then.
@vertex
fn vs_motion(v: VsIn, b: Before, @builtin(instance_index) instance: u32) -> VsOut {
    var moved: vec4<f32>;
    var o = placed(v, instance, &moved);
    let rows = transpose(mat4x4<f32>(v.m0, v.m1, v.m2, v.m3));
    let wind = vec4<f32>(v.sway0.y, v.sway1.y, v.bend.xy);
    // What holds still (most things) was where it is.
    if all(b.r0 == rows[0]) && all(b.r1 == rows[1]) && all(b.r2 == rows[2]) && all(b.wind == wind) && v.bend.w <= 0.0 {
        o.prev = frame.prev_view_proj * moved;
        return o;
    }
    let model = transpose(mat4x4<f32>(b.r0, b.r1, b.r2, vec4<f32>(0.0, 0.0, 0.0, 1.0)));
    var tangent: vec4<f32>;
    let position = spread(v, model, &tangent);
    let s0 = vec4<f32>(v.sway0.x, b.wind.x, v.sway0.zw);
    let s1 = vec4<f32>(v.sway1.x, b.wind.y, v.sway1.zw);
    let bend = vec4<f32>(b.wind.zw, v.bend.zw);
    o.prev = frame.prev_view_proj * blown(v, position, model, s0, s1, bend, frame.before.x);
    return o;
}

// Water's vertex: as `vs_motion`'s; the sea risen in its waves besides,
// along its vertex's own normal as the game's `vs_wtr02` does (and taken to
// have stood so the frame before: the waves move slowly).
@vertex
fn vs_water(v: VsIn, b: Before, @builtin(instance_index) instance: u32) -> VsOut {
    var moved: vec4<f32>;
    var o = placed(v, instance, &moved);
    let rows = transpose(mat4x4<f32>(v.m0, v.m1, v.m2, v.m3));
    let still = all(b.r0 == rows[0]) && all(b.r1 == rows[1]) && all(b.r2 == rows[2]);
    // Where it stands, unmoved by the wind: the game's water shaders know
    // nothing of it, but a placement holding plants sways all its vertices
    // by their colour's red (`swayed`), which on water is how its second map
    // blends, and the plane was drawn lifted where its shore fade had it
    // standing (hard edges at the stream).
    moved = vec4<f32>(o.world, 1.0);
    if material.waves[4].w > 0.5 {
        moved += vec4<f32>(v.normal * sea_wave(o.world, v.color.a), 0.0);
        o.world = moved.xyz;
    }
    o.clip = frame.view_proj * moved;
    o.prev = frame.prev_view_proj * moved;
    if !still {
        let before = transpose(mat4x4<f32>(b.r0, b.r1, b.r2, vec4<f32>(0.0, 0.0, 0.0, 1.0)));
        o.prev = frame.prev_view_proj * (before * vec4<f32>(v.position, 1.0));
    }
    return o;
}

// One row of a vertex's blended bone matrix, of the bones from `first` on.
fn bone_row(v: SkinIn, first: u32, row: u32) -> vec4<f32> {
    let at = vec4<u32>(first) + v.slots * 3u + vec4<u32>(row);
    return bone_rows[at.x] * v.weights.x + bone_rows[at.y] * v.weights.y + bone_rows[at.z] * v.weights.z + bone_rows[at.w] * v.weights.w;
}

fn skinned(v: SkinIn) -> VsOut {
    let r0 = bone_row(v, v.first_rows.x, 0u);
    let r1 = bone_row(v, v.first_rows.x, 1u);
    let r2 = bone_row(v, v.first_rows.x, 2u);
    let p = vec4<f32>(v.position, 1.0);
    let world = vec3<f32>(dot(p, r0), dot(p, r1), dot(p, r2));
    var o: VsOut;
    o.shift = 0.0;
    o.light_at = LIGHT_NONE;
    // (w: how wet it is and to what height, `body_wet`.)
    o.own = vec4<f32>(0.0, 1.0, v.glow1.x, v.glow1.y);
    o.light_r = v.light_r;
    o.light_g = v.light_g;
    o.light_b = v.light_b;
    o.paint = v.paint;
    o.glow = v.glow0;
    o.clip = frame.view_proj * vec4<f32>(world, 1.0);
    o.prev = frame.prev_view_proj * vec4<f32>(world, 1.0);
    o.world = world;
    o.normal = vec3<f32>(dot(v.normal, r0.xyz), dot(v.normal, r1.xyz), dot(v.normal, r2.xyz));
    o.tangent = vec4<f32>(dot(v.tangent.xyz, r0.xyz), dot(v.tangent.xyz, r1.xyz), dot(v.tangent.xyz, r2.xyz), v.tangent.w);
    o.uv0 = v.uv0;
    o.uv1 = v.uv1;
    o.color = v.color;
    o.detail = v.detail;
    return o;
}

@vertex
fn vs_skinned(v: SkinIn) -> VsOut {
    return skinned(v);
}

// As `vs_skinned`, and where the vertex was in the frame before: bent by
// the bones as they stood then.
@vertex
fn vs_skinned_motion(v: SkinIn) -> VsOut {
    var o = skinned(v);
    if v.first_rows.y != v.first_rows.x {
        let p = vec4<f32>(v.position, 1.0);
        let was = vec3<f32>(dot(p, bone_row(v, v.first_rows.y, 0u)), dot(p, bone_row(v, v.first_rows.y, 1u)), dot(p, bone_row(v, v.first_rows.y, 2u)));
        o.prev = frame.prev_view_proj * vec4<f32>(was, 1.0);
    }
    return o;
}

fn d_ggx(n_h: f32, a: f32) -> f32 {
    let a2 = a * a;
    let d = n_h * n_h * (a2 - 1.0) + 1.0;
    return a2 / (PI * d * d);
}

// Height-uncorrelated Smith-GGX visibility (Schlick approximation).
fn v_smith(n_v: f32, n_l: f32, a: f32) -> f32 {
    let k = a * 0.5;
    return 0.25 / ((n_v * (1.0 - k) + k) * (n_l * (1.0 - k) + k));
}

fn f_schlick(f0: vec3<f32>, v_h: f32) -> vec3<f32> {
    return f0 + (1.0 - f0) * pow(1.0 - v_h, 5.0);
}

// ---- the game's hair and cloth ------------------------------------------
//
// Decoded from `ps_fp_hair01_xxxxx` and `ps_fp_cloth_xxxxx` (2026-10-20).
// Both light a strand or a thread as the game's plain surfaces do (a GGX
// highlight, Burley's diffuse), with three things more:
//
//   * the highlight can be stretched along the strands, as the material's
//     second mask says where (red): by an anisotropic GGX
//     (`g_AnisoLightMode`, `g_Anisotropic`) or by Ashikhmin and Shirley's
//     lobe (`g_AnisoLightMode2`, exponents `g_Anisotropic_X/Y` across and
//     along), about frame directions taken square to the normal;
//   * a sheen at the rim, `pow(1 - n.v, g_FuzzExponent)` times
//     `g_HilIghtIntensity`, of the surface's own hue at half brightness,
//     where the second mask (green) lets it, which brightens the colour
//     and then darkens it by the same rim;
//   * for hair, a second highlight: its normal shifted along the strand
//     (`g_SecondarySpecShift`, as the first by `g_SpecShift`), rougher
//     (`g_SecondaryGlossiness` of the first's gloss) and tinted by the
//     hair's colour (`g_SecondaryMetalic`): the light that has been
//     through a strand and back.
//
// Hair's mask is laid out otherwise than a plain surface's: red is gloss,
// green metal, and blue darkens everything (the roots); and a grain on its
// normal comes from the mask's red over the second uvs (`g_NoiseTile`).

// A colour of the hue and saturation of `c` at half brightness: what the
// game's fabric shaders tint a sheen with (by way of HSV and back).
fn half_hue(c: vec3<f32>) -> vec3<f32> {
    let top = max(c.r, max(c.g, c.b));
    if top - min(c.r, min(c.g, c.b)) <= 0.0 {
        return vec3<f32>(0.0);
    }
    return 0.5 * c / top;
}

// The highlight's shape, by `mode` (2 Ashikhmin-Shirley, 1 anisotropic GGX,
// 0 GGX), as the game's fabric shaders have it. `a2` is the square of their
// alpha (the roughness squared); `across` and `along` are the frame's
// directions about the (shifted) normal (the game's `cross(binormal, n)`
// and `cross(tangent, n)`); `n` is the surface's own normal. Mode 2 carries
// its own visibility (divided by `v.h` and the larger of `n.v`, `n.l`).
fn fabric_lobe(mode: f32, n: vec3<f32>, h: vec3<f32>, v: vec3<f32>, l: vec3<f32>, across: vec3<f32>, along: vec3<f32>, a2: f32) -> f32 {
    let n_h_raw = dot(n, h);
    let n_h = clamp(n_h_raw, 0.0, 1.0);
    let ha = dot(h, across);
    let hb = dot(h, along);
    if mode > 1.0 {
        let e = material.shading[3].xy / a2;
        let exponent = (e.x * ha * ha + e.y * hb * hb) / max(1.0 - n_h_raw * n_h_raw, 1e-5);
        return pow(max(n_h, 1e-6), exponent) / max(dot(v, h) * max(dot(n, v), dot(n, l)), 1e-4);
    }
    if mode > 0.0 {
        let aspect = sqrt(max(1.0 - 0.9 * material.shading[2].y, 1e-4));
        let ax = max(a2 / aspect, 0.001);
        let ay = max(a2 * aspect, 0.001);
        let d = (ha / ax) * (ha / ax) + (hb / ay) * (hb / ay) + n_h * n_h;
        return 1.0 / max(PI * ax * ay * d * d, 1e-6);
    }
    let d = n_h * n_h * (a2 - 1.0) + 1.0;
    return a2 / (PI * d * d);
}

// The game's visibility term for its fabric's highlights: Smith's GGX with
// alpha remapped as ((alpha + 1) / 2)^2, the 1 / (4 n.l n.v) in it.
fn fabric_visibility(n_l: f32, n_v: f32, alpha: f32) -> f32 {
    let a = (alpha * 0.5 + 0.5) * (alpha * 0.5 + 0.5);
    let a2 = a * a;
    let gl = n_l + sqrt(a2 + n_l * n_l - a2 * n_l * n_l);
    let gv = n_v + sqrt(a2 + n_v * n_v - a2 * n_v * n_v);
    return 1.0 / max(gl * gv, 1e-6);
}

// A fabric's highlight from a light the way `l`: the shape at roughness
// `rough` about the normal `shifted` (whose frame `t`, `b` stretch it, by
// `mode`), times the Fresnel from `f0` and the visibility.
fn fabric_highlight(mode: f32, n: vec3<f32>, shifted: vec3<f32>, t: vec3<f32>, b: vec3<f32>, v: vec3<f32>, l: vec3<f32>, rough: f32, f0: vec3<f32>) -> vec3<f32> {
    let h = normalize(v + l);
    let alpha = max(rough * rough, 0.001);
    let across = cross(b, shifted);
    let along = cross(t, shifted);
    let shape = fabric_lobe(mode, n, h, v, l, across, along, alpha * alpha);
    let l_h = clamp(dot(l, h), 0.0, 1.0);
    let fresnel = f0 + (1.0 - f0) * pow(1.0 - l_h, 5.0);
    return fresnel * (shape * fabric_visibility(clamp(dot(n, l), 0.0, 1.0), clamp(dot(n, v), 0.0, 1.0), alpha));
}

// Burley's diffuse, as the game's shaders have it (alpha, not roughness,
// in the retro-reflection), over pi.
fn burley(n_l: f32, n_v: f32, l_h: f32, alpha: f32) -> f32 {
    let f90 = 2.0 * l_h * l_h * alpha - 0.5;
    return (1.0 + f90 * pow(1.0 - n_l, 5.0)) * (1.0 + f90 * pow(1.0 - n_v, 5.0)) / PI;
}

// A normal in the tangent space a fabric's highlight is shifted in: the
// surface's mapped normal `ts` (in the game's terms: x along the tangent, y
// along the binormal, z out) shifted by `shift` on every axis, as the game
// does, and put in the world by `t`, `b`, `n`.
fn fabric_shifted(ts: vec3<f32>, shift: f32, t: vec3<f32>, b: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let s = normalize(normalize(ts) - vec3<f32>(shift));
    return normalize(t * s.x + b * s.y + n * s.z);
}

// The colour a fabric is lit as, from its own (`base`): the rim's sheen
// added (the game's `col''`). `n_v` the mapped normal's, `sheen_mask` the
// second mask's green, `sun` how much of the sun reaches it (cloth's sheen
// keeps `g_FuzzShadowLowerLimit` of itself in shadow).
fn fabric_colour(base: vec3<f32>, n_v: f32, sheen_mask: f32, sun: f32) -> vec3<f32> {
    let p = material.shading[1];
    let rim = pow(clamp(1.0 - n_v, 0.0, 1.0), p.y);
    var amount = rim * p.x * mix(sheen_mask, 1.0, clamp(rim / p.z, 0.0, 1.0));
    var coloured = base;
    if material.shading[0].x > 1.5 {
        // Cloth: turned about, coloured, held in shadow, and multiplied or added.
        let c = material.shading[0];
        if c.w > 0.5 {
            amount = 1.0 - amount;
        }
        let sheen = half_hue(base) * amount * material.shading[4].rgb * mix(c.y, 1.0, sun);
        coloured = select(base + sheen, base * sheen, c.z > 0.5);
    } else {
        coloured = base + half_hue(base) * amount;
    }
    return coloured * (1.0 + rim * (p.x - 1.0));
}

// How the stretched highlight is drawn here, by the second mask's red: 0
// GGX, 1 anisotropic GGX, 2 Ashikhmin-Shirley.
fn fabric_mode(stretch_mask: f32) -> f32 {
    var mode = 0.0;
    let on = select(0.0, 1.0, stretch_mask > 0.0);
    if material.shading[2].x > 0.0 {
        mode = on;
    }
    if material.shading[2].z > 0.0 {
        mode = 2.0 * on;
    }
    return mode;
}

// ---- the game's skin ------------------------------------------------------
//
// Decoded from `ps_fp_skinsssss_xxxxx` and `ps_fp_skin_xxxxx` (2026-10-20).
// The game lights skin in a picture of its own, blurs it across the screen
// twice, and adds it to the scene with the light of the surroundings. Ours
// is one forward pass, so the scattering under the skin is read from a
// table worked out beforehand by the skin's curvature (`crate::skin`),
// which the game's own curvature map gives. The rest is the game's:
//
//   * the highlight is Kelemen and Szirmay-Kalos's (Beckmann's
//     distribution, Fresnel from 0.028, over the length of l + v squared),
//     times `g_rho_s`;
//   * light from behind comes through where the skin is thin (ears, the
//     nose), by the curvature's fourth power times `g_TransMissionColor`;
//   * in its creases (the mask's blue) everything is tinted towards
//     `g_OcclusionColor`, a dark red.

// Beckmann's distribution as the highlight reads it from the game's table
// (`pow(2 * table, 10)`): without the 1 / pi.
fn beckmann(n_h: f32, m: f32) -> f32 {
    let c2 = max(n_h * n_h, 1e-4);
    let m2 = max(m * m, 1e-4);
    return exp((c2 - 1.0) / (m2 * c2)) / (m2 * c2 * c2);
}

// The sun's light on skin: scattered under it, its highlight, and what
// comes through from behind. `sun` is how much of the sun's disc the place
// sees; `curvature` the curvature map's (0 to 1).
fn skin_light(base: vec3<f32>, metallic: f32, gloss: f32, n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, curvature: f32, sun: f32) -> vec3<f32> {
    let p = material.shading[0];
    let n_l = dot(n, l);
    let n_v = clamp(dot(n, v), 0.0, 1.0);
    let h = normalize(v + l);
    let colour = base * (1.0 - metallic);
    // Under the skin: the table's row for how curved it is here.
    let c = clamp(curvature * p.z, 0.0, 1.0) * select(0.0, 1.0, p.w > 0.5);
    let at = vec2<f32>(n_l * 0.5 + 0.5, c) * (63.0 / 64.0) + 0.5 / 64.0;
    let scattered = textureSampleLevel(normal_map3, material_sampler, at, 0.0).rgb;
    // The shadow maps put the skin just past its terminator in its own
    // shadow, which is where the scattered light shows: there the skin's
    // shadow gives way. (The game's blur carries light into the shade.)
    let shade = mix(1.0, sun, smoothstep(-0.05, 0.25, n_l));
    var light = colour / PI * scattered * shade;
    // The highlight.
    let m = max(1.0 - gloss, 0.05);
    let v_h = clamp(dot(v, h), 0.0, 1.0);
    let fresnel = 0.028 + (1.0 - 0.028) * pow(1.0 - v_h, 5.0);
    let lh = v + l;
    light += vec3<f32>(beckmann(clamp(dot(n, h), 0.0, 1.0), m) * fresnel / max(dot(lh, lh), 1e-4) * max(n_l, 0.0) * p.y * sun);
    // From behind, through thin skin.
    let back = clamp(-n_l, 0.0, 1.0);
    let alpha = max((1.0 - gloss) * (1.0 - gloss), 0.001);
    let c4 = curvature * curvature * curvature * curvature;
    light += colour * burley(back, n_v, clamp(dot(l, h), 0.0, 1.0), alpha) * back * clamp(c4 * material.shading[2].rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    return light * frame.light.rgb;
}

// How much of the sun a plant's leaf throws back, where 1 / pi is a matt
// wall's share: see `lambert` in `fs_main`.
const PLANT_SUN: f32 = 0.6;

// An unlit material's colour is in the game's light units; ours (pre-exposed) are a
// tenth of those (the gain the two renderers were matched by).
const UNLIT_SCALE: f32 = 0.1;

// Whether a fragment of something that is changing its level of detail
// gives way. For a moment both levels are drawn, each through the holes of
// the other: `fade` says how far the change has come, positive on the level
// coming in (which shows where the screen's pattern ranks below it) and
// negative on the one going out (which shows everywhere else). The pattern
// is an 8 x 8 ordered dither in whole numbers, so that the depth pre-pass
// and the lit pass agree on every pixel.
fn gives_way(fade: f32, frag: vec2<f32>) -> bool {
    if fade == 0.0 {
        return false;
    }
    let p = vec2<u32>(frag);
    let x = p.x ^ p.y;
    let rank = ((x & 1u) << 5u) | ((p.y & 1u) << 4u) | ((x & 2u) << 2u) | ((p.y & 2u) << 1u) | ((x & 4u) >> 1u) | ((p.y & 4u) >> 2u);
    return (rank < u32(abs(fade) * 64.0)) != (fade > 0.0);
}

// Whether this face of a cut-out is one the game culls: `layer_metal.w` is
// 1 where it keeps front faces alone, 2 where back faces alone, 0 where
// both show (`Faces` in model.rs). Its leaves are built for culling: cards
// back to back, closed clumps; drawn from both sides they showed twice.
fn culled(front: bool) -> bool {
    let keep = material.layer_metal.w;
    return select(keep > 1.5, keep > 0.5 && keep < 1.5, !front);
}

// The depth pre-pass of a cut-out material: only whether anything is here.
// It must cut exactly where `fs_main` does.
@fragment
fn fs_cutout(in: VsOut, @builtin(front_facing) front: bool) {
    let alpha = textureSampleBias(albedo_map, material_sampler, in.uv0 * material.tile.xy, mip_bias()).a;
    // A layered material's alpha is its layers' height, not a cut-out.
    if material.layers.x < 1.5 && alpha < material.flags.x {
        discard;
    }
    if culled(front) {
        discard;
    }
    if gives_way(in.detail.x, in.clip.xy) {
        discard;
    }
}

// The depth pre-pass of an opaque material on something that is changing
// its level of detail: only the holes of the change.
@fragment
fn fs_dissolve(in: VsOut) {
    if gives_way(in.detail.x, in.clip.xy) {
        discard;
    }
}

fn reflect_hash(x: u32) -> u32 {
    var h = x * 747796405u + 2891336453u;
    h = ((h >> ((h >> 28u) + 4u)) ^ h) * 277803737u;
    return (h >> 22u) ^ h;
}

// A way to mirror the eye's (`v`) about a surface facing `n` as rough as
// `roughness`: about a half-way drawn from GGX's spread of them by `seed`.
fn lobe_way(n: vec3<f32>, v: vec3<f32>, roughness: f32, seed: u32) -> vec3<f32> {
    let u = vec2<f32>(f32(seed & 0xffffu), f32(seed >> 16u)) / 65535.0;
    let a = roughness * roughness;
    let phi = 6.2831853 * u.x;
    let cos_t = sqrt((1.0 - u.y) / (1.0 + (a * a - 1.0) * u.y));
    let sin_t = sqrt(max(1.0 - cos_t * cos_t, 0.0));
    let up = select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(1.0, 0.0, 0.0), abs(n.z) > 0.9);
    let across = normalize(cross(up, n));
    let along = cross(n, across);
    let h = normalize(across * (sin_t * cos(phi)) + along * (sin_t * sin(phi)) + n * cos_t);
    return reflect(-v, h);
}

// The colour the debug view of levels of detail gives a mark: the level
// plus one, or 0 for something that has no levels to speak of.
fn detail_colour(mark: f32) -> vec3<f32> {
    let level = i32(mark + 0.5) - 1;
    if level < 0 {
        return vec3<f32>(0.25, 0.25, 0.3);
    }
    if level == 0 {
        return vec3<f32>(0.1, 0.8, 0.2);
    }
    if level == 1 {
        return vec3<f32>(0.9, 0.8, 0.1);
    }
    if level == 2 {
        return vec3<f32>(1.0, 0.4, 0.05);
    }
    return vec3<f32>(0.9, 0.05, 0.1);
}

// What the lit pass writes: the colour, and how far what is drawn here has
// come since the frame before (`motion_px`).
struct Lit {
    @location(0) colour: vec4<f32>,
    @location(1) motion: vec2<f32>,
};

@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front: bool) -> Lit {
    return Lit(shade(in, front), motion_px(in.clip, in.prev));
}

// The same, with what DLSS Ray Reconstruction is told of the surface
// (guides.wgsl).
@fragment
fn fs_guided(in: VsOut, @builtin(front_facing) front: bool) -> Guided {
    return guided(shade(in, front), motion_px(in.clip, in.prev));
}

fn shade(in: VsOut, front: bool) -> vec4<f32> {
    // Every sample and derivative first, while control flow is uniform.
    let slide = slid(0u);
    let uv = in.uv0 * material.tile.xy + slide.xy;
    var albedo_tex = textureSampleBias(albedo_map, material_sampler, uv, mip_bias());
    // For the debug view of texel density: how many of the albedo map's
    // texels one pixel spans.
    let texel_span = fwidth(uv * vec2<f32>(textureDimensions(albedo_map)));
    // The game's forward shader (ps_fp_pbs00): the mask reads uv1 when
    // g_UV2Use; the occlusion map and the detail normal always read uv1.
    var mask = textureSampleBias(mask_map, material_sampler, select(uv, in.uv1, material.detail.w > 0.5), mip_bias());
    var nmap = textureSampleBias(normal_map, material_sampler, uv, mip_bias());
    let baked = textureSampleBias(light_map, material_sampler, in.uv1, mip_bias());
    var detail = textureSampleBias(detail_map, material_sampler, in.uv1 * material.detail.xy + slid(1u).xy, mip_bias());
    // Hair and cloth (`fabric`): their second mask, and hair's grain.
    let fabric = material.shading[0].x > 0.5 && material.shading[0].x < 2.5;
    let hair = fabric && material.shading[0].x < 1.5;
    var mask2 = vec4<f32>(1.0);
    var grain = 0.0;
    if fabric {
        mask2 = textureSampleBias(albedo_map3, material_sampler, uv, mip_bias());
        if hair {
            grain = textureSampleBias(mask_map, material_sampler, in.uv1 * material.shading[3].zw, mip_bias()).r;
        }
    }
    // Skin, and its curvature map.
    let skin = material.shading[0].x > 2.5 && material.shading[0].x < 3.5;
    var curvature = 0.0;
    // And its colour as the sun lights it: softened, as the game's blur of
    // the sun's light on skin softens it (a Gaussian about 1.5 mm wide on
    // the face whatever the distance, colour and all: `filtershadersssssblur`
    // with its constants as traced, 2026-10-20). Two levels down the
    // texture's chain is about that on a face's 512 texels.
    var soft = vec3<f32>(0.0);
    if skin {
        curvature = textureSampleBias(normal_map2, material_sampler, uv, mip_bias()).r;
        soft = textureSampleBias(albedo_map, material_sampler, uv, SKIN_SOFTEN).rgb;
    }
    // `ps_fp_pbs20`'s pattern, for its glow.
    var pattern = vec4<f32>(0.0);
    if material.shading[0].x < 0.5 && material.shading[1].w > 0.5 {
        pattern = textureSampleBias(albedo_map2, material_sampler, uv, mip_bias());
    }
    // The eye (`ps_fp_eye`, decoded 2026-10-20): what the line of sight
    // meets through the cornea, found by a walk down the parallax map's
    // green (8 to 50 steps, fewer the more squarely it is seen), as the
    // game's own; the iris is read there, and how deep that is says how
    // much of it is iris (`iris`). The cornea keeps the normal of where it
    // is drawn; the iris's is the map's there, turned inside out.
    let eye = material.shading[0].x > 3.5 && material.shading[0].x < 4.5;
    var iris = 0.0;
    var iris_nmap = nmap;
    if eye {
        let d_x = dpdx(uv);
        let d_y = dpdy(uv);
        let n0 = normalize(in.normal);
        var t0 = in.tangent.xyz - n0 * dot(n0, in.tangent.xyz);
        t0 = t0 * inverseSqrt(max(dot(t0, t0), 1e-12));
        let to_eye = frame.camera_pos.xyz - in.world;
        let seen = vec3<f32>(dot(to_eye, t0), dot(to_eye, cross(n0, t0)), dot(to_eye, n0));
        let shift = seen.xy / max(seen.z, 0.05 * length(to_eye)) * material.shading[1].x;
        let steps = clamp(round(50.0 - 42.0 * dot(normalize(to_eye), n0)), 8.0, 50.0);
        let step = 1.0 / steps;
        var at = uv;
        var layer = 1.0;
        var depth_before = 1.0;
        var hit = vec4<f32>(0.0);
        for (var i = 0; i < 50; i++) {
            if f32(i) >= steps {
                break;
            }
            at -= step * shift;
            let depth = 1.0 - textureSampleGrad(normal_map2, material_sampler, at, d_x, d_y).g;
            let next = layer - step;
            if next < depth {
                hit = vec4<f32>(next, depth, layer, depth_before);
                break;
            }
            depth_before = depth;
            layer = next;
        }
        // Between the last step above the surface and the first below it.
        let below = hit.x - hit.y;
        let above = hit.z - hit.w;
        let met = select(0.0, (hit.x * above - below * hit.z) / (above - below), above - below != 0.0);
        iris = 1.0 - met;
        let iris_uv = uv - shift * iris;
        albedo_tex = textureSampleGrad(albedo_map, material_sampler, iris_uv, d_x, d_y);
        mask = textureSampleGrad(mask_map, material_sampler, iris_uv, d_x, d_y);
        iris_nmap = textureSampleGrad(normal_map, material_sampler, iris_uv, d_x, d_y);
    }

    // Layered materials (the game's PBS10 / PBS11, decoded from their forward
    // shaders): extra layers tile over uv1 and height-blend by vertex colour.
    // The branch is on a uniform, so sampling inside it is still legal.
    var w2 = 0.0;
    var w3 = 0.0;
    let layer_count = u32(material.layers.x + 0.5);
    if layer_count > 1u {
        let soft = material.layers.y;
        let uv2 = in.uv1 * material.layer_tile.xy + slide.zw;
        let a2 = textureSampleBias(albedo_map2, material_sampler, uv2, mip_bias());
        let n2 = textureSampleBias(normal_map2, material_sampler, uv2, mip_bias());
        if material.layers.z > 0.5 {
            // PBS11: one blend, scaled by layer 2's own alpha.
            let h1 = select(albedo_tex.a, 0.0, material.layers.w > 0.5);
            w2 = clamp((in.color.r - h1) / soft, 0.0, 1.0) * a2.a;
        } else {
            w2 = clamp((in.color.r - albedo_tex.a) / soft, 0.0, 1.0);
        }
        var blended = mix(albedo_tex.rgb, a2.rgb, w2);
        var n = mix(nmap.xyz, n2.xyz, w2);
        if layer_count > 2u {
            let a3 = textureSampleBias(albedo_map3, material_sampler, in.uv1 * material.layer_tile.zw, mip_bias());
            let n3 = textureSampleBias(normal_map3, material_sampler, in.uv1 * material.layer_tile.zw, mip_bias());
            w3 = clamp((in.color.g - a2.a) / soft, 0.0, 1.0);
            blended = mix(blended, a3.rgb, w3);
            n = mix(n, n3.xyz, w3);
        }
        albedo_tex = vec4<f32>(blended, 1.0);
        nmap = vec4<f32>(n, 1.0);
    }
    // Wet (decoded from the game's `ps_fp_pbs00/10/11_*w*`, the variants a
    // material with `g_UseEnvWet` is drawn by): as wet as the vertex
    // colour's alpha, which the game's artists paint. The colour goes to
    // `g_WetMagAlbedo` times itself and the gloss to
    // `g_WetConvergenceGlossiness` with it, and over half of it the relief
    // of the normal maps fades out (`saturate(2 (a - 0.5))`). The desert's
    // sand is painted so on one side of its dunes, which are smooth and
    // matte there and rippled on the other. (The plain shader's other way,
    // levels the game fills in at run time, `g_wetLv1/2` when
    // `g_UseObjWet`, isn't read: those materials stay dry.)
    let wetness = select(0.0, clamp(in.color.a, 0.0, 1.0), material.wet.x > 0.5);
    // And wet where the water left it (ripples.rs): a body below the line
    // it waded to, the ground where wet feet stepped (what faces up).
    let up = in.normal.y * inverseSqrt(max(dot(in.normal, in.normal), 1e-20));
    let soaked = select(ground_wet(in.world) * smoothstep(0.5, 0.8, up), body_wet(in.own, in.world.y), in.own.y > 0.5);
    let smoothed = max(clamp(2.0 * wetness - 1.0, 0.0, 1.0), 0.5 * soaked);
    nmap = vec4<f32>(mix(nmap.xy, vec2<f32>(0.5), smoothed), nmap.zw);
    detail = vec4<f32>(mix(detail.xy, vec2<f32>(0.5), smoothed), detail.zw);
    // The alpha test; TAA's jitter antialiases the cut edge over frames.
    // The return matters: a discarded fragment's shader runs on otherwise,
    // and most of a leaf card is hole.
    if albedo_tex.a < material.flags.x || culled(front) {
        discard;
        return vec4<f32>(0.0);
    }
    if gives_way(in.detail.x, in.clip.xy) {
        discard;
        return vec4<f32>(0.0);
    }
    // A decal is as much there as its albedo's alpha says; its pipeline
    // blends by it. Nothing else's alpha is read.
    let alpha = select(1.0, albedo_tex.a, material.present.w > 0.5);

    var base = albedo_tex.rgb;
    if material.albedo_color.w > 1.5 {
        base *= material.albedo_color.rgb;
    } else if material.albedo_color.w > 0.5 {
        base = material.albedo_color.rgb;
    }
    if in.paint.w > 1.5 {
        base *= in.paint.rgb;
    } else if in.paint.w > 0.5 {
        base = in.paint.rgb;
    }
    base *= mix(1.0, material.wet.z, wetness) * mix(1.0, WET_DARK, soaked);
    if material.albedo_color.w > 1.5 {
        soft *= material.albedo_color.rgb;
    } else if material.albedo_color.w > 0.5 {
        soft = material.albedo_color.rgb;
    }
    if in.paint.w > 1.5 {
        soft *= in.paint.rgb;
    } else if in.paint.w > 0.5 {
        soft = in.paint.rgb;
    }
    // No two plants are quite the same green: each placement's own number
    // warms or cools it a little, and lightens or darkens it.
    if material.tile.w != 0.0 {
        let turn = in.own.x - 0.5;
        base *= vec3<f32>(1.0 + 0.16 * turn, 1.0 + 0.04 * turn, 1.0 - 0.2 * turn) * (1.0 + 0.2 * (fract(in.own.x * 7.0) - 0.5));
    }
    var metallic = material.pbr.y;
    var gloss = material.pbr.x;
    var occlusion = 1.0;
    // A plant's mask keeps the leaf's thickness in blue, not occlusion
    // (`ps_fp_plant`): read as occlusion it turned grass in shade black.
    let plant = material.tile.w != 0.0;
    // How far out on the plant this is: the vertex colour's red is 0 at a
    // blade's foot and where a leaf joins its branch, 1 at the tips (it is
    // what the wind moves them by). Less of the sky reaches the foot of a
    // tuft and the inside of a bush than their tips.
    // (On a replacement plant, whose every leaf is at the end of a twig,
    // the colour's blue says how far out from the middle of the crown.)
    let tip = select(1.0, clamp(select(in.color.r, in.color.b * in.color.b, material.tile.w < 0.0), 0.0, 1.0), plant);
    var thickness = 0.0;
    // Hair's blue darkens everything, not the light of its surroundings
    // alone.
    var hair_dark = 1.0;
    var crease = vec3<f32>(1.0);
    if material.present.y > 0.5 {
        metallic = select(mask.r, material.pbr.y, material.pbr.w > 0.5);
        gloss = select(mask.g, material.pbr.x, material.pbr.z > 0.5);
        occlusion = select(mask.b, 1.0, plant);
        thickness = select(0.0, clamp(mask.b * abs(material.tile.w), 0.0, 1.0), plant);
        if eye {
            // The eye's blue darkens everything.
            occlusion = 1.0;
            hair_dark = mask.b;
        }
        if skin {
            // Skin's creases tint everything towards a dark red.
            occlusion = 1.0;
            crease = mix(material.shading[1].rgb, vec3<f32>(1.0), mask.b);
        }
        if hair {
            // Hair's mask: red gloss, green metal (the other way about).
            metallic = select(mask.g, material.pbr.y, material.pbr.w > 0.5);
            gloss = select(mask.r, material.pbr.x, material.pbr.z > 0.5);
            occlusion = 1.0;
            hair_dark = mask.b;
        }
    }
    // (A replacement tree's leaves hang along its branches too, deep in
    // the crown, where a box's middle is a poor measure of how hidden a
    // leaf is: they are darkened less. At 0.4 a traced tree's crown came out
    // a fifth as bright as the game's, 2026-10-19.)
    occlusion *= mix(select(0.4, frame.leaves.w, material.tile.w < 0.0), 1.0, sqrt(tip));
    if material.flags.z > 0.5 {
        occlusion *= baked.g;
    }
    if layer_count > 1u {
        // Layers 2 and 3 carry constant gloss/metal; layer 1 keeps its mask.
        gloss = mix(mix(gloss, material.layer_gloss.y, w2), material.layer_gloss.z, w3);
        metallic = mix(mix(metallic, material.layer_metal.y, w2), material.layer_metal.z, w3);
    }
    gloss = mix(gloss, material.wet.w, wetness);
    gloss = mix(gloss, max(gloss, WET_GLOSS), soaked);
    let roughness = clamp(1.0 - gloss, 0.045, 1.0);

    // Some foliage vertices carry zero normals or tangents; normalizing those
    // gives NaN, and TAA would spread one NaN pixel into a growing black blot.
    let nl = dot(in.normal, in.normal);
    var n = select(vec3<f32>(0.0, 1.0, 0.0), in.normal * inverseSqrt(max(nl, 1e-20)), nl > 1e-12);
    // The back of a surface faces the other way; but a replacement plant's
    // leaves carry their crown's normals on both sides of a card. And hair
    // and cloth keep theirs as the game's shaders do (they are drawn both
    // sides, and know no back from front): the back of a card of hair turned
    // from the eye is all rim to its sheen, which is the light round the
    // edges of the game's hair (2026-10-20).
    if !front && material.tile.w >= 0.0 && !fabric {
        n = -n;
    }
    let geometric_normal = n;
    // A replacement plant's leaves. Their normals are their crown's, so a
    // crown has a top and an underside: warmer above, cooler below.
    let grown = material.tile.w < 0.0;
    if grown {
        base *= mix(vec3<f32>(0.9, 0.93, 0.99), vec3<f32>(1.04, 1.02, 0.95), clamp(n.y * 0.5 + 0.5, 0.0, 1.0)) * frame.leaves.rgb;
    }
    // A plant is lit as a soft mass more than as so many flat cards: its
    // normals lean towards the sky.
    if plant {
        n = normalize(mix(n, vec3<f32>(0.0, 1.0, 0.0), 0.2));
    }
    let tl = in.tangent.xyz - n * dot(n, in.tangent.xyz);
    // The tangent frame and the normal in it, as the normal map leaves
    // them: what a fabric's highlight is stretched and shifted in.
    var frame_t = vec3<f32>(0.0);
    var frame_b = vec3<f32>(0.0);
    var ts_used = vec3<f32>(0.0, 0.1 * grain, 1.0);
    if dot(tl, tl) > 1e-8 {
        frame_t = tl * inverseSqrt(dot(tl, tl));
        frame_b = cross(n, frame_t) * select(1.0, -1.0, in.tangent.w < 0.0);
    }
    if material.present.z > 0.5 && material.flags.y > 0.5 && dot(tl, tl) > 1e-8 {
        // Measured on the game's meshes (na_formats/tests/game_data.rs): the
        // tangent runs along +u and cross(N, T) * w along +v. The maps are
        // DirectX-style: green points along +v, down the texture. The
        // game's lit shaders add green along cross(N, T) * w, read off
        // `vs_pbs` and `ps_fp_pbs00` (the tangent comes in times its own
        // w, the binormal is cross(T, N), and green is negated onto it), and
        // `ps_fp_hair01` the same. (Until 2026-10-20 ours subtracted it: every
        // relief's slope up and down the texture was the wrong way round.)
        let t = tl * inverseSqrt(dot(tl, tl));
        let sign = select(1.0, -1.0, in.tangent.w < 0.0);
        let b = cross(n, t) * sign;
        var ts = nmap.xyz * 2.0 - 1.0;
        if material.detail.z > 0.5 {
            // Added to the base normal's xy, weighted by the mask's alpha.
            // (The game adds a +-1 detail to a +-0.5 base, hence the 2.)
            ts = vec3<f32>(ts.xy + (detail.xy * 2.0 - 1.0) * (2.0 * mask.a), ts.z);
        }
        // Hair's grain: the game adds a twentieth of its noise to the
        // normal map's green (a tenth in these units).
        ts.y += 0.1 * grain;
        ts_used = ts;
        let mapped = t * ts.x + b * ts.y + n * ts.z;
        n = select(n, mapped * inverseSqrt(max(dot(mapped, mapped), 1e-20)), dot(mapped, mapped) > 1e-8);
    }

    let debug = u32(frame.options.x);
    if debug == 1u {
        return vec4<f32>(base, alpha);
    }
    if debug == 2u {
        return vec4<f32>(n * 0.5 + 0.5, alpha);
    }
    if debug == 3u {
        return vec4<f32>(metallic, gloss, occlusion, alpha);
    }
    if debug == 13u {
        // How open the near surroundings are, as the rays about each pixel
        // found them (white: open; the floor of the light in the shade at
        // the most closed-in): what dims the light in the shade.
        return vec4<f32>(vec3<f32>(near_open(in.clip.xy)), alpha);
    }
    if debug == 12u {
        // The albedo map's size: red for 256 texels or fewer, then orange
        // (512), yellow (1024), green (2048) and blue; striped dark where
        // one texel covers more than two pixels, a map too coarse for how
        // close it is seen.
        let dims = textureDimensions(albedo_map);
        let size = max(dims.x, dims.y);
        var tint = vec3<f32>(0.2, 0.4, 1.0);
        if size <= 256u {
            tint = vec3<f32>(0.95, 0.1, 0.1);
        } else if size <= 512u {
            tint = vec3<f32>(1.0, 0.5, 0.05);
        } else if size <= 1024u {
            tint = vec3<f32>(0.95, 0.9, 0.1);
        } else if size <= 2048u {
            tint = vec3<f32>(0.15, 0.85, 0.2);
        }
        let shade = 0.45 + 0.55 * dot(base, vec3<f32>(0.3, 0.6, 0.1));
        let coarse = max(texel_span.x, texel_span.y) < 0.5;
        let stripe = fract((in.clip.x + in.clip.y) / 12.0) < 0.5;
        return vec4<f32>(tint * shade * select(1.0, 0.3, coarse && stripe), alpha);
    }
    if debug == 10u {
        // The game's baked light map (`g_LightMap`, at uv1) as it is, and
        // dark blue where the material has none (its slot holds white).
        return vec4<f32>(select(vec3<f32>(0.0, 0.0, 0.3), baked.rgb, material.flags.z > 0.5 || any(baked.rgb < vec3<f32>(0.999))), alpha);
    }
    if debug == 5u {
        return vec4<f32>(select(vec3<f32>(0.0, 0.0, 0.15), vec3<f32>(w2, w3, 0.0), layer_count > 1u), alpha);
    }
    if debug == 6u {
        // Shaded a little by the albedo, so that shapes can be told.
        return vec4<f32>(detail_colour(in.detail.y) * (0.35 + 0.65 * dot(base, vec3<f32>(0.3, 0.6, 0.1))), alpha);
    }
    if debug == 7u {
        // What the wind moves, and how far: grey for what stands still,
        // then blue through green and yellow to red at 20 cm.
        let shade = 0.35 + 0.65 * dot(base, vec3<f32>(0.3, 0.6, 0.1));
        if in.shift < 1e-5 {
            return vec4<f32>(vec3<f32>(0.25, 0.25, 0.3) * shade, alpha);
        }
        let t = clamp(in.shift / 0.2, 0.0, 1.0);
        let heat = mix(mix(vec3<f32>(0.1, 0.3, 1.0), vec3<f32>(0.1, 0.9, 0.2), clamp(t * 3.0, 0.0, 1.0)), mix(vec3<f32>(1.0, 0.9, 0.1), vec3<f32>(1.0, 0.1, 0.05), clamp(t * 3.0 - 2.0, 0.0, 1.0)), clamp(t * 3.0 - 1.0, 0.0, 1.0));
        return vec4<f32>(heat * (0.5 + 0.5 * shade), alpha);
    }
    if debug == 8u {
        // Which shadow map a surface takes its shadow from, as the sun's
        // lookups pick it: the first that holds the place well inside it.
        var tint = vec3<f32>(0.4, 0.4, 0.4);
        let colours = array<vec3<f32>, 4>(vec3<f32>(1.0, 0.2, 0.15), vec3<f32>(1.0, 0.9, 0.1), vec3<f32>(0.2, 0.9, 0.25), vec3<f32>(0.2, 0.4, 1.0));
        let count = i32(clamp(cascades.info.x, 0.0, 4.0));
        for (var i = 0; i < 4; i++) {
            if i >= count {
                break;
            }
            let lp = cascade_project(i, in.world, normalize(in.normal));
            if lp.z <= 0.0 || lp.z >= 1.0 {
                continue;
            }
            if cascade_edge(vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5)) >= 1.0 - CASCADE_BORDER {
                continue;
            }
            tint = colours[i];
            break;
        }
        return vec4<f32>(tint * (0.45 + 0.55 * dot(base, vec3<f32>(0.3, 0.6, 0.1))), alpha);
    }
    // (What is unlit, or only tints, mirrors nothing.)
    guide_normal = n;
    guide_rough = roughness;
    guide_diffuse = base;
    guide_specular = vec3<f32>(0.0);
    if material.shading[0].x > 4.5 {
        // A colour multiplied into what is behind it (the blend does it).
        return vec4<f32>(base, 1.0);
    }
    if material.flags.w > 0.5 {
        // `ps_cns_*`: the colour times the material's intensity, and no light.
        return vec4<f32>(apply_fog(base * (material.tile.z * UNLIT_SCALE), in.world), alpha);
    }

    let v = normalize(frame.camera_pos.xyz - in.world);
    let l = normalize(frame.light_dir.xyz);
    let h = normalize(v + l);
    let n_l = max(dot(n, l), 0.0);
    let n_v = max(dot(n, v), 1e-4);
    let n_h = max(dot(n, h), 0.0);
    let v_h = max(dot(v, h), 0.0);
    let a = roughness * roughness;

    let f0 = mix(vec3<f32>(0.04), base, metallic);
    var diffuse_color = base * (1.0 - metallic);
    let f = f_schlick(f0, v_h);
    let specular = d_ggx(n_h, a) * v_smith(n_v, n_l, a) * f;
    if debug == 16u {
        // What the lit pass reads of the sun mask here (red), whether the
        // frame says to read it (green), whether the material keeps the
        // sun's shadow off (blue): for telling which way the sun went.
        let read = textureLoad(sun_mask, vec2<i32>(in.clip.xy), 0).r;
        return vec4<f32>(read, select(0.0, 1.0, frame.options.z > 0.5), select(0.0, 1.0, material.layer_gloss.w > 0.5), alpha);
    }
    if debug == 4u {
        let vis = sun_visibility(in.world, geometric_normal, in.clip.xy);
        let lit = select(0.0, 1.0, dot(geometric_normal, l) > 0.0);
        return vec4<f32>(vec3<f32>(vis * lit) * 0.9 + 0.1 * vec3<f32>(0.2, 0.4, 1.0), alpha);
    }
    // The active light's illuminance (lux, pre-exposed), through the cascades.
    var light = frame.light.rgb;
    if n_l > 0.0 {
        // `in.clip` holds the pixel position in the fragment stage.
        light *= sun_visibility(in.world, geometric_normal, in.clip.xy);
    }
    // The game's plant shader doesn't divide its diffuse light by pi as its
    // others do: a leaf in the sun is brighter than a wall of the same
    // colour. Not by all of pi, though: measured beside the game's own
    // picture (the same bush in the same sun, 2026-10-12), ours at 1 was
    // 1.7 times the game's, and washed out to white where the game's is a
    // saturated green; which is most of what made our plants look flat.
    let lambert = select(1.0 / PI, PLANT_SUN, plant);
    // The sun, too, reaches the inside of a plant less than its tips.
    var direct = (diffuse_color * lambert * (1.0 - f) + specular) * light * n_l * mix(0.7, 1.0, tip);
    // What the surroundings' mirrored light is weighed by, and how rough
    // the surface is to them.
    var f_env = f0;
    var env_roughness = roughness;
    // What is neither a plant nor one of the kinds below: as the game's
    // plain shader lights it (`ps_fp_pbs00`, and its layered kin; decoded
    // 2026-10-20): Burley's diffuse, the GGX highlight of the game's other
    // shaders (alpha the roughness squared, Smith's visibility with alpha
    // remapped, Fresnel from 0.08), Fresnel from 0.03 for what it mirrors;
    // its light map's colour on the sun where the material says
    // (`g_UseLightMap`); and its occlusion over everything, the sun too.
    let plain = !plant && material.shading[0].x < 0.5;
    // The colour the game's light of the surroundings falls on, where that
    // light is its measure of the place (`SH`, what moves about: see
    // `measured`): the whole colour, metal or not. Its shaders weigh only
    // the cube maps' light by what isn't metal (`g_CubeBlendRate` picks one
    // or the other per draw), which is why a sword or a strand of hair takes
    // the meadow's green in the game's picture.
    var shade_colour = base;
    if plain {
        var sun_light = light;
        if material.shading[0].y > 0.5 {
            sun_light *= baked.rgb;
        }
        let alpha = max(roughness * roughness, 0.001);
        let lit = diffuse_color * burley(n_l, clamp(dot(n, v), 0.0, 1.0), clamp(dot(l, h), 0.0, 1.0), alpha)
            + fabric_highlight(0.0, n, n, frame_t, frame_b, v, l, roughness, mix(vec3<f32>(0.08), base, metallic));
        direct = lit * sun_light * n_l * occlusion;
        f_env = mix(vec3<f32>(0.03), base, metallic);
    }
    if fabric {
        // Hair and cloth, as the game's shaders light them (see `fabric`).
        let sun = sun_visibility(in.world, geometric_normal, in.clip.xy);
        let col = fabric_colour(base, dot(n, v), mask2.g, sun);
        let rough = 1.0 - gloss;
        let alpha = max(rough * rough, 0.001);
        diffuse_color = col * (1.0 - metallic);
        shade_colour = col;
        // Without a tangent frame, nothing to stretch the highlight along.
        let framed = dot(frame_t, frame_t) > 0.5;
        let mode = select(0.0, fabric_mode(mask2.r), framed);
        let g = ts_used;
        var shifted = n;
        if hair && framed {
            shifted = fabric_shifted(g, material.shading[2].w, frame_t, frame_b, geometric_normal);
        }
        let n_v_lit = clamp(dot(n, v), 0.0, 1.0);
        var lit = diffuse_color * burley(n_l, n_v_lit, clamp(dot(l, h), 0.0, 1.0), alpha)
            + fabric_highlight(mode, n, shifted, frame_t, frame_b, v, l, rough, mix(vec3<f32>(0.08), col, metallic));
        if hair {
            // The second highlight: shifted along the strand, rougher, tinted.
            let shifted2 = select(n, fabric_shifted(g, material.shading[0].w, frame_t, frame_b, geometric_normal), framed);
            lit += fabric_highlight(mode, n, shifted2, frame_t, frame_b, v, l, 1.0 - gloss * material.shading[0].z, mix(vec3<f32>(0.08), col, material.shading[0].y));
        }
        direct = max(lit * n_l, vec3<f32>(0.0)) * frame.light.rgb * select(0.0, sun, n_l > 0.0);
        // The surroundings' mirrored light: from the game's 0.03, and with
        // hair as rough to it as `g_EnvRoughnessHosei` says, which weighs it
        // down head on.
        let to_env = rough * material.shading[1].w;
        env_roughness = clamp(to_env, 0.045, 1.0);
        f_env = mix(vec3<f32>(0.03), col, metallic) * min(pow(max(dot(n, v), 0.0) + 1.0, 1.0 - to_env), 1.0);
    }
    // The eye's catchlight: what its cornea mirrors, again, by its own
    // cube map in the game (`g_EnvMapSp` times `g_AddEnvCubeIntensity`,
    // where the mask's alpha says).
    var catchlight = 0.0;
    if eye {
        let sun = sun_visibility(in.world, geometric_normal, in.clip.xy);
        let ts_i = iris_nmap.xyz * 2.0 - 1.0;
        var n_iris = n;
        if dot(frame_t, frame_t) > 0.5 {
            n_iris = normalize(frame_t * (-ts_i.x) + frame_b * (-ts_i.y) + geometric_normal * ts_i.z);
        }
        let rough = 1.0 - gloss;
        let alpha_c = max(rough * rough, 0.001);
        let nl_i = clamp(dot(n_iris, l), 0.0, 1.0);
        let weight = iris * material.shading[0].w;
        var lit = diffuse_color * burley(nl_i, clamp(dot(n_iris, v), 0.0, 1.0), clamp(dot(l, h), 0.0, 1.0), alpha_c) * nl_i;
        // The iris's highlight (its roughness is its alpha, not alpha's
        // root, in the game's shader: broader) and the cornea's.
        lit += fabric_highlight(0.0, n_iris, n_iris, frame_t, frame_b, v, l, sqrt(max(1.0 - material.shading[0].y, 0.0)), mix(vec3<f32>(0.08), base, material.shading[0].z)) * (nl_i * weight);
        lit += fabric_highlight(0.0, n, n, frame_t, frame_b, v, l, rough, mix(vec3<f32>(0.08), base, metallic)) * (n_l * (1.0 - weight));
        direct = lit * frame.light.rgb * sun;
        f_env = mix(vec3<f32>(0.03), base, mix(metallic, material.shading[0].z, iris));
        catchlight = material.shading[1].y * mask.a;
    }
    if skin {
        let sun = sun_visibility(in.world, geometric_normal, in.clip.xy);
        direct = skin_light(soft, metallic, gloss, n, v, l, curvature, sun);
        let to_env = (1.0 - gloss) * material.shading[1].w;
        env_roughness = clamp(to_env, 0.045, 1.0);
        f_env = mix(vec3<f32>(0.03), base, metallic) * min(pow(max(dot(n, v), 0.0) + 1.0, 1.0 - to_env), 1.0);
    }
    // A plant is lit from behind as well, as the game lights it: by how
    // squarely the sun meets the far side, times a colour from the
    // material's own table (`g_LUT`: across, which side the sun is on; down,
    // how thick the leaf is here), dimmed by the thickness again. The
    // picture's sun mask only knows the side that faces the camera, so the
    // far side asks the shadow maps for itself.
    let behind = max(-dot(n, l), 0.0);
    if grown {
        // A leaf is thin: the light that enters its lit face comes out of
        // the shaded one a little way round, further the thinner it is
        // there (wrapped diffuse); and with the sun behind it, seen looking
        // towards the sun, it glows, yellower than its own green, since
        // that is what a leaf lets through. A twig lets nothing through.
        let thin = 1.0 - thickness;
        let wrap = 0.25 + 0.55 * thin;
        let wrapped = clamp((dot(n, l) + wrap) / ((1.0 + wrap) * (1.0 + wrap)), 0.0, 1.0);
        var leaf_sun = 1.0;
        if !skipping(16u) {
            leaf_sun = sun_visibility(in.world, geometric_normal, in.clip.xy);
        }
        let lit = frame.light.rgb * leaf_sun * mix(min(frame.leaves.w + 0.2, 1.0), 1.0, tip);
        let through = pow(clamp(dot(-v, l), 0.0, 1.0), 3.0) * (0.35 + 0.65 * behind) * thin;
        direct = (diffuse_color * (1.0 - f) * (wrapped * 1.15 * PLANT_SUN) + specular * n_l + diffuse_color * vec3<f32>(1.15, 1.3, 0.55) * (0.6 * through)) * lit;
    } else if plant && behind > 0.0 && !skipping(4u) {
        let at = vec2<f32>(clamp(0.5 - 0.5 * behind, 0.004, 0.996), clamp(thickness, 0.004, 0.996));
        let through = textureSampleLevel(albedo_map2, material_sampler, at, 0.0).rgb;
        direct += diffuse_color * frame.light.rgb * through * (behind * (1.0 - thickness) * sun_shadow_rough(in.world, -geometric_normal, in.clip.xy));
    }

    // The lamps of the place, on whichever side of a leaf they are.
    let lamp = (lamp_light(in.world, n) + select(vec3<f32>(0.0), 0.5 * lamp_light(in.world, -n), plant)) * lamps_clear(in.clip.xy);
    direct += diffuse_color / PI * lamp;
    // The sunlight bounced off what is round about.
    if frame.ambient_on.w < 0.5 && !skipping(8u) {
        direct += diffuse_color / PI * bounced(in.clip.xy, distance(in.world, frame.camera_pos.xyz));
    }

    // Sky light. Diffuse: the sky's irradiance on this surface (radiance =
    // albedo / pi x irradiance). Specular: the atmosphere along the reflection,
    // blurred toward the sky's average as roughness grows; below the horizon,
    // light bounced off the ground (albedo ~0.15).
    // A leaf's two sides share the sky's light too.
    find_cubes(in.world);
    measured = in.own.y > 0.5;
    own_r = in.light_r;
    own_g = in.light_g;
    own_b = in.light_b;
    var irradiance = sky_ambient(n.y * 0.5 + 0.5);
    if !skipping(32u) {
        irradiance = mix(ambient_light(n), ambient_light(-n), select(0.0, 0.5, plant));
        // What the game lights by its light maps takes their light, as the
        // game's own shader does: not the cube maps' (which it only
        // mirrors), and not a measure of the place.
        // (A leaf's normal is no plain surface's: it takes the map's light
        // as it is, which turned by it came out bright.)
        if !measured {
            let mapped = light_mapped(in.light_at, in.uv2, select(n, geometric_normal, plant), geometric_normal, diffuse_color);
            if mapped.w > 0.0 {
                irradiance = mapped.rgb;
            }
        }
    }
    // Our own sky lights a place by how much of it the place sees. (The
    // surroundings' light, where the frame has it, is measured in the place
    // and has that in it.)
    let overhead = mix(SKY_FLOOR, 1.0, sky_visibility(in.clip.xy));
    if !ambient_given() {
        irradiance *= overhead;
    }
    // A plant in the shade is lit by the plants and the ground about it as
    // much as by the sky: of the sky's blue it keeps half. (Measured beside
    // the game's picture, 2026-10-13: leaves in the shade came out pale and
    // blue where the game's are green.)
    // (Under our own sky only: the surroundings' light, where the frame has
    // it, is the colour of the place already.)
    if plant && !ambient_given() {
        irradiance = mix(irradiance, vec3<f32>(dot(irradiance, vec3<f32>(0.2126, 0.7152, 0.0722))), 0.5);
    }
    // With global illumination, the light in the shade is the sky's as far
    // as it is seen, and every bounce: from rays sent from the pixel, where
    // they found the surface, else from the light probes. (A leaf's two
    // sides take the one side's: a second look at the probes cost more
    // than it showed.) How much darker that is than the ambient light says
    // dims what the surface mirrors too.
    let given = irradiance;
    // (Not on a plant: a leaf's plane rebuilt from the depth means little,
    // and its rays came out blotchy; it takes the probes'.)
    // (Path traced, a plant too: from every pixel, or denoised by RR,
    // what a leaf's rays find is as good as the probes' guess.)
    var traced = vec4<f32>(0.0);
    if (!plant || paths()) && !skipping(64u) {
        traced = screen_light(in.clip.xy, distance(in.world, frame.camera_pos.xyz));
    }
    var gi = traced;
    if traced.w < 0.999 && !skipping(64u) {
        let probed = ddgi_ambient(in.world, n, v);
        gi = vec4<f32>(mix(probed.rgb, traced.rgb, traced.w), max(probed.w, traced.w));
    }
    irradiance = mix(irradiance, gi.rgb, gi.w);
    let weigh_light = vec3<f32>(0.2126, 0.7152, 0.0722);
    let gi_darker = mix(1.0, clamp(dot(irradiance, weigh_light) / max(dot(given, weigh_light), 1e-6), 0.0, 1.0), gi.w);
    if debug == 9u {
        // The light in the shade alone, as on a mid-grey surface.
        return vec4<f32>(irradiance * (0.18 / PI), alpha);
    }
    let r = reflect(-v, n);
    let sun = normalize(frame.sun_dir.xyz);
    let ground = vec3<f32>(0.15) * (frame.light.rgb * max(l.y, 0.0) + vec3<f32>(frame.light.w)) / PI;
    let sharp = mix(ground, atmosphere(normalize(vec3<f32>(r.x, max(r.y, 0.0), r.z)), sun), smoothstep(-0.1, 0.05, r.y));
    // What a surface mirrors is the sky only as far as the sky is what is
    // round it: where the surroundings' light says the place is darker than
    // the open (under a roof, indoors), the mirrored sky is dimmed as much.
    var open = overhead;
    if ambient_given() {
        let weigh = vec3<f32>(0.2126, 0.7152, 0.0722);
        open = min(open, clamp(dot(ambient_light(r), weigh) / max(dot(sky_ambient(r.y * 0.5 + 0.5), weigh), 1e-6), 0.0, 1.0));
    }
    var env = mix(sharp * open, ambient_light(r) / PI, env_roughness);
    // Or what the place's cube maps show that way, the blurrier the rougher
    // the surface: as the game's shader picks the level, for the middle of
    // the highlight.
    if frame.ambient_on.y > 0.0 {
        let a = env_roughness * env_roughness;
        let level = select(clamp(4.5 + 0.5 * log2(12.566 * a * a * max(n_v, 0.05)), 0.0, 4.0), 0.0, env_roughness < 0.01);
        env = cube_light(r, level) * frame.ambient_on.y;
    }
    env *= gi_darker;
    // Or, with reflections by rays, what a ray from here meets that way
    // (rt_reflect.wgsl), on what is smooth enough for it to show: the
    // rougher the surface, the more it gives way to the above, which such a
    // surface blurs as much. One ray a pixel; with the frames added up
    // (temporal anti-aliasing, DLSS, FSR), spread over the roughness's lobe
    // and turned each frame.
    if frame.reflect.x > 0.5 && !plant && env_roughness < frame.reflect.y {
        let seed = reflect_hash(bitcast<u32>(vec2<i32>(in.clip.xy).x) * 1973u ^ bitcast<u32>(vec2<i32>(in.clip.xy).y) * 9277u ^ u32(frame.counter.x) * 26699u);
        let way = select(r, lobe_way(n, v, env_roughness, seed), frame.counter.z > 0.5);
        if dot(way, geometric_normal) > 0.0 {
            let met = traced_reflection(in.world + geometric_normal * 0.03, way, frame.reflect.z, seed);
            // (As sure as what was met is: the screen's reflections fade at
            // its edges.)
            if met.w > 0.0 {
                env = mix(env, met.rgb, smoothstep(frame.reflect.y, frame.reflect.y * 0.5, env_roughness) * met.w);
            }
        }
    }
    if debug == 14u {
        return vec4<f32>(env, alpha);
    }
    // How much of that a surface gives back: what it gives back seen
    // straight on, at every angle, which is the game's own measure
    // (`ps_fp_pbs00` multiplies its cube maps by nothing else). The rise
    // towards a glancing angle that a smooth surface really has put a pale
    // sheen of sky on roads, walls and roofs seen along their length,
    // which the game's picture doesn't have.
    let f_amb = f_env;
    // Nor does a leaf mirror the sky as a wet road does: most leaves see
    // other leaves, and under a roof no sky at all.
    let ambient_colour = select(diffuse_color, shade_colour, measured);
    let ambient = (ambient_colour / PI * irradiance + (f_amb + base * catchlight) * env * select(1.0, 0.15, plant)) * occlusion * near_open(in.clip.xy);
    if debug == 11u {
        return vec4<f32>(direct * hair_dark * crease, alpha);
    }

    var lit = (direct + ambient) * hair_dark * crease;
    guide_diffuse = diffuse_color;
    guide_specular = specular_albedo(f_amb, env_roughness * env_roughness, n_v) * select(1.0, 0.15, plant);
    guide_rough = env_roughness;
    // A glow over a pattern (`ps_fp_pbs20`, decoded 2026-10-20: A2's when
    // she rages). The game spreads it by the vertex colour's red as far as
    // the draw's `g_PatternHilightParam.w` has come, fading in over
    // `g_PatternBlendFallOff`, with a brighter band about
    // `g_AnimationParam.x` of `g_PatternHilightRange`'s width in the
    // colour `g_PatternHilightParam.rgb`; then lays the pattern over the
    // lit surface by its alpha, as the material says.
    if material.shading[0].x < 0.5 && material.shading[1].w > 0.5 {
        let p = material.shading[1];
        let c = in.color.r;
        let come = in.glow.w;
        let reached = select(0.0, 1.0, come >= c) * clamp((come - c) / p.x, 0.0, 1.0);
        let band = clamp(1.0 - abs(in.own.z - c) / p.y, 0.0, 1.0);
        let glow = (band * in.glow.rgb + 1.0) * reached * pattern.rgb * UNLIT_SCALE;
        if p.z > 2.5 {
            lit *= mix(vec3<f32>(1.0), glow / UNLIT_SCALE, pattern.a);
        } else if p.z > 1.5 {
            lit -= glow * pattern.a;
        } else if p.z > 0.5 {
            lit += glow * pattern.a;
        } else {
            lit = mix(lit, glow, pattern.a);
        }
    }
    return vec4<f32>(apply_fog(lit, in.world), alpha);
}

// Water: what the game draws after its lit pass, see-through, with
// `ps_fp_wtr00` (still water), `ps_fp_wtr02` (the sea) and `ps_fp_wtr01`
// (waterfalls, foam, blown sand); drawn here after our own lit pass, over a
// copy of the picture (what is seen through it) and of the depth (how deep
// it is there). Its numbers are the game's (`Shading::water` in model.rs),
// and so is how they are put together (`water`). A first port put them
// together physically (a Fresnel mirror, what is seen through it tinted by
// depth); beside the game's own picture it was a dark mirror where the
// game's is a stream bed seen through, a little darker (2026-10-27).
@group(2) @binding(1) var water_scene: texture_2d<f32>;
@group(2) @binding(2) var water_depth: texture_depth_2d;
@group(2) @binding(3) var water_sampler: sampler;

// The ripples (ripples.wgsl): the level grid the water notes itself in as it
// is shaded, the ripples' state, and where the grid is (its first cell, x
// and z; a cell's size in metres; how many cells to a side).
struct Ripples {
    origin: vec4<f32>,
    // x: how bright the caustics are (0: none); y: 1 where the ripples
    // show (their tilt), z: 1 where the surface rises and sinks (`waved`).
    look: vec4<f32>,
};

// How far the ripples tilt the water, as a share of their slope, and how far
// they bend what is seen through it (of the screen, a unit of slope).
const RIPPLE_TILT: f32 = 3.5;
const RIPPLE_REFRACT: f32 = 0.12;
@group(2) @binding(4) var<storage, read_write> ripple_level: array<atomic<u32>>;
@group(2) @binding(5) var<storage, read> ripple_state: array<vec4<f32>>;
@group(2) @binding(6) var<uniform> ripples: Ripples;

// The ripple grid's slot of a cell, or -1 outside it.
fn ripple_slot(c: vec2<i32>) -> i32 {
    let n = i32(ripples.origin.w);
    let origin = vec2<i32>(ripples.origin.xy);
    if n <= 0 || any(c < origin) || any(c >= origin + vec2<i32>(n)) {
        return -1;
    }
    return (((c.y % n) + n) % n) * n + ((c.x % n) + n) % n;
}

// Notes that there is water at `world`: the highest seen in its cell, in
// 1/256 metre above 2000 metres down (0 is none).
fn ripple_note(world: vec3<f32>) {
    let slot = ripple_slot(vec2<i32>(floor(world.xz / ripples.origin.z)));
    if slot >= 0 {
        atomicMax(&ripple_level[slot], u32(clamp((world.y + 2000.0) * 256.0, 1.0, 4.0e9)));
    }
}

// How far the ripples (x) and the swell (y) have the water up at `xz`,
// between cells.
fn ripple_pair(xz: vec2<f32>) -> vec2<f32> {
    let p = xz / ripples.origin.z - 0.5;
    let base = vec2<i32>(floor(p));
    let f = fract(p);
    var h: array<vec2<f32>, 4>;
    for (var i = 0; i < 4; i++) {
        let slot = ripple_slot(base + vec2<i32>(i & 1, i >> 1u));
        h[i] = select(vec2<f32>(0.0), ripple_state[max(slot, 0)].xz, slot >= 0);
    }
    return mix(mix(h[0], h[1], f.x), mix(h[2], h[3], f.x), f.y);
}

fn ripple_at(xz: vec2<f32>) -> f32 {
    let p = ripple_pair(xz);
    return p.x + p.y;
}

// How far the surface itself rises at `xz`: a share of the ripples (their
// tilt shows them; risen as far, the water about someone standing in it
// sank into a pit), and the swell.
const RIPPLE_LIFT: f32 = 0.75;
fn water_lift(xz: vec2<f32>) -> f32 {
    let p = ripple_pair(xz);
    return clamp(p.x * RIPPLE_LIFT, -0.15, 0.15) + p.y;
}

// Where the eye's ray through the flat water at `flat` meets the water as
// its waves have it: marched through the band the waves can reach, and
// the crossing found between the steps. The flat point where there are no
// waves, beyond the grid, or looking along or up at the water.
const WAVES_REACH: f32 = 0.5;
fn waved(flat: vec3<f32>) -> vec3<f32> {
    let eye = frame.camera_pos.xyz;
    let half = 0.5 * ripples.origin.z * ripples.origin.w;
    let middle = (ripples.origin.xy + 0.5 * ripples.origin.w) * ripples.origin.z;
    // (Not the sea: see the ripples in `water`.)
    if ripples.look.z < 0.5 || ripples.origin.z <= 0.0 || material.wet.z > 0.5 || any(abs(flat.xz - middle) > vec2<f32>(half - 1.0)) {
        return flat;
    }
    let d = normalize(flat - eye);
    if d.y > -0.03 {
        return flat;
    }
    let t0 = distance(flat, eye);
    let across = WAVES_REACH / -d.y;
    let first = max(t0 - min(across, 4.0), 0.05);
    let last = t0 + min(across, 4.0);
    // How far above the water a point of the ray is.
    var t_was = first;
    var f_was = (eye.y + d.y * first) - (flat.y + water_lift((eye + d * first).xz));
    if f_was <= 0.0 {
        return eye + d * first;
    }
    for (var i = 1; i <= 8; i++) {
        let t = mix(first, last, f32(i) / 8.0);
        let p = eye + d * t;
        let f = p.y - (flat.y + water_lift(p.xz));
        if f <= 0.0 {
            let cross = t_was + (t - t_was) * f_was / max(f_was - f, 1e-6);
            return eye + d * cross;
        }
        t_was = t;
        f_was = f;
    }
    // (Not met in the band: as it lies flat, rather than nowhere.)
    return flat;
}

// The depth of a point of the water as the depth test takes it.
fn water_depth_of(at: vec3<f32>) -> f32 {
    let c = frame.view_proj * vec4<f32>(at, 1.0);
    return c.z / c.w;
}

// The depth the sea is tested and written at: its own, a hair nearer the
// eye (a centimetre and a hundred-thousandth of the way). Its model lays a
// wave layer (`sea_wave1`, PBS11) in the sea's own plane, which the game
// waves with the same numbers as the sea and draws the sea over with
// less-or-equal; ours keeps the layer flat, and two meshes of one plane
// passed a greater-or-equal test by turns, so the prologue's sea was mostly
// the layer's mottle (2026-11-04). Too little to hide foam on the water.
// How much of its environment map the sea gives back (`ps_fp_wtr02`'s
// specular colour, with no metal: 0.03).
const SEA_ENV_SPECULAR: f32 = 0.03;

// How rough what the sea mirrors is, at most (`mirror_rough` in `water`).
const SEA_MIRROR_ROUGH: f32 = 0.12;

fn sea_depth_of(at: vec3<f32>) -> f32 {
    let to_eye = frame.camera_pos.xyz - at;
    let d = length(to_eye);
    return water_depth_of(at + to_eye / max(d, 1e-4) * min(0.01 + 1e-5 * d, 0.5 * d));
}

// The depth water at `at` is tested and written at: the sea's is a hair
// nearer (`sea_depth_of`).
fn water_surface_depth(at: vec3<f32>) -> f32 {
    if material.wet.z > 0.5 {
        return sea_depth_of(at);
    }
    return water_depth_of(at);
}

// The water's depth as `water` (or `water_alpha`) found its surface.
var<private> water_depth_out: f32;

// The ripples' slope at `xz` (their rise over x and over z).
fn ripple_slope(xz: vec2<f32>) -> vec2<f32> {
    let d = ripples.origin.z;
    if d <= 0.0 {
        return vec2<f32>(0.0);
    }
    let x = ripple_at(xz + vec2<f32>(d, 0.0)) - ripple_at(xz - vec2<f32>(d, 0.0));
    let z = ripple_at(xz + vec2<f32>(0.0, d)) - ripple_at(xz - vec2<f32>(0.0, d));
    return vec2<f32>(x, z) / (2.0 * d);
}

// Where what lies behind the water is, at screen place `uv`, from the eye;
// w 0 where nothing is.
fn behind_water_at(uv: vec2<f32>) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(water_depth));
    let c = clamp(vec2<i32>(uv * vec2<f32>(size)), vec2<i32>(0), size - 1);
    let d = textureLoad(water_depth, c, 0);
    if d <= 0.0 {
        return vec4<f32>(0.0);
    }
    let p = frame.inv_view_rot * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);
    return vec4<f32>(p.xyz / p.w, 1.0);
}

// Which way the camera looks: the middle of the picture, through its
// inverse (`inv_view_rot` takes the screen to the eye's surroundings).
fn camera_ahead() -> vec3<f32> {
    let p = frame.inv_view_rot * vec4<f32>(0.0, 0.0, 0.5, 1.0);
    return normalize(p.xyz / p.w);
}

fn caustic_hash(p: vec2<f32>) -> vec2<f32> {
    let q = vec2<f32>(dot(p, vec2<f32>(127.1, 311.7)), dot(p, vec2<f32>(269.5, 183.3)));
    return fract(sin(q) * 43758.5453);
}

// How far `p` (in cells) is from the nearest edge between the cells of a
// pattern whose points wander with time `t`: 0 on an edge.
fn caustic_edge(p: vec2<f32>, t: f32) -> f32 {
    let i = floor(p);
    let f = p - i;
    var first = 8.0;
    var second = 8.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let g = vec2<f32>(f32(x), f32(y));
            let o = 0.5 + 0.42 * sin(t * vec2<f32>(0.83, 1.17) + 6.2831853 * caustic_hash(i + g));
            let d = length(g + o - f);
            if d < first {
                second = first;
                first = d;
            } else if d < second {
                second = d;
            }
        }
    }
    return second - first;
}

// The bright net that sunlight through moving water throws on the bottom,
// at `p` (metres over the ground) and time `t`: two nets drifting their own
// ways, brightest where their lines cross. 0 to about 1.
fn caustics(p: vec2<f32>, t: f32) -> f32 {
    let a = 1.0 - smoothstep(0.0, 0.16, caustic_edge(p * 1.4, t));
    let b = 1.0 - smoothstep(0.0, 0.16, caustic_edge(p * 1.9 + vec2<f32>(3.7, 1.3), t * 1.3 + 2.0));
    return a * b + 0.25 * (a + b);
}

// How far off what lies behind the water is, at screen place `uv` (0 to 1):
// as far as anything gets where nothing is.
fn behind_water(uv: vec2<f32>) -> f32 {
    let size = vec2<i32>(textureDimensions(water_depth));
    let c = clamp(vec2<i32>(uv * vec2<f32>(size)), vec2<i32>(0), size - 1);
    let d = textureLoad(water_depth, c, 0);
    if d <= 0.0 {
        return 1e6;
    }
    let p = frame.inv_view_rot * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);
    return length(p.xyz / p.w);
}

// How opaque the game makes a water surface facing `n` (from the eye's
// sideways and upward turn of it, `g_FresnelExpU/V`), of a texture alpha
// `a` and vertex colour blue `b`: `ps_fp_wtr00/01`'s curve.
fn water_opacity(n: vec3<f32>, a: f32, b: f32) -> f32 {
    let p = material.shading[4];
    let right = normalize(frame.inv_view_rot[0].xyz);
    let up = normalize(frame.inv_view_rot[1].xyz);
    let across = pow(max(1.0 - abs(dot(n, right)), 0.001), p.x) * pow(max(1.0 - abs(dot(n, up)), 0.001), p.y) * a * b;
    let t = p.z * (across - 0.5) + 0.5;
    return max(2.0 / (1.0 + exp(-p.w * t)) - 1.0, 0.0);
}

// A tangent-space normal `ts` in the world, as the lit pass turns its own.
fn water_normal(in: VsOut, n: vec3<f32>, ts: vec3<f32>) -> vec3<f32> {
    let tl = in.tangent.xyz - n * dot(n, in.tangent.xyz);
    if dot(tl, tl) <= 1e-8 {
        return n;
    }
    let t = tl * inverseSqrt(dot(tl, tl));
    let b = cross(n, t) * select(1.0, -1.0, in.tangent.w < 0.0);
    let mapped = t * ts.x + b * ts.y + n * ts.z;
    return select(n, mapped * inverseSqrt(max(dot(mapped, mapped), 1e-20)), dot(mapped, mapped) > 1e-8);
}

// Whether every channel of `c` is a number, and a finite one: one that
// isn't, kept over frames (TAA, DLSS), grows into a black blot.
fn finite3(c: vec3<f32>) -> bool {
    let bits = bitcast<vec3<u32>>(c) & vec3<u32>(0x7f800000u);
    return all(bits != vec3<u32>(0x7f800000u));
}

// What the water pass writes: as the lit pass, and its depth.
struct WaterLit {
    @location(0) colour: vec4<f32>,
    @location(1) motion: vec2<f32>,
    @builtin(frag_depth) depth: f32,
};

struct WaterGuided {
    @location(0) colour: vec4<f32>,
    @location(1) motion: vec2<f32>,
    @location(2) diffuse: vec4<f32>,
    @location(3) specular: vec4<f32>,
    @location(4) normal: vec4<f32>,
    @location(5) hit: f32,
    @builtin(frag_depth) depth: f32,
};

// The depth water is tested and written at: its own, but a coarse world
// tile's (`wd2` and up) as if it were a metre further off. A coarse tile
// lays its water a little above a fine tile's (or above the bank beside a
// stream), which the game's shading hid; so the fine tile's water is the
// one seen, and a coarse plane over dry ground goes under it. Where the
// coarse tile's water is all there is (far off), it still shows.
// (Where its waves have it: `waved`.)
fn water_depth_at(in: VsOut) -> f32 {
    return water_depth_out;
}

@fragment
fn fs_water(in: VsOut, @builtin(front_facing) front: bool) -> WaterLit {
    water_depth_out = in.clip.z;
    let colour = water(in, front);
    return WaterLit(colour, motion_px(in.clip, in.prev), water_depth_at(in));
}

@fragment
fn fs_water_guided(in: VsOut, @builtin(front_facing) front: bool) -> WaterGuided {
    water_depth_out = in.clip.z;
    let g = guided(water(in, front), motion_px(in.clip, in.prev));
    return WaterGuided(g.colour, g.motion, g.diffuse, g.specular, g.normal, g.hit, water_depth_at(in));
}

// How much of the water there is at a fragment: as `water` works it out
// (how see-through the game makes it, and its shore), alone.
fn water_alpha(in: VsOut, front: bool) -> f32 {
    let first = textureSampleBias(albedo_map, material_sampler, in.uv0 * material.tile.xy + slid(0u).xy, mip_bias());
    let nl = dot(in.normal, in.normal);
    var n0 = select(vec3<f32>(0.0, 1.0, 0.0), in.normal * inverseSqrt(max(nl, 1e-20)), nl > 1e-12);
    if !front {
        n0 = -n0;
    }
    var at = in.world;
    water_depth_out = in.clip.z;
    if material.shading[0].x <= 6.5 {
        at = waved(in.world);
        water_depth_out = water_surface_depth(at);
    }
    let surface = distance(at, frame.camera_pos.xyz);
    let shore = clamp((behind_water(in.clip.xy / frame.jitter.zw) - surface) / material.shading[0].w, 0.0, 1.0);
    return water_opacity(n0, select(first.a, 1.0, material.wet.z > 0.5), in.color.b) * shore;
}

// The water's depth alone, before it is shaded: only the nearest of the
// still water and sea at each pixel is then shaded. (The game's tiles lay
// their water planes over each other, a near tile's and the far tiles'
// stand-ins a little apart, which its shading hides; ours, mirroring,
// showed them stacked and cut off, 2026-10-27.) Foam lies over water and
// stays out of it.
@fragment
fn fs_water_depth(in: VsOut, @builtin(front_facing) front: bool) -> WaterLit {
    if material.shading[0].x > 6.5 || water_alpha(in, front) <= 0.05 {
        discard;
    }
    return WaterLit(vec4<f32>(0.0), vec2<f32>(0.0), water_depth_at(in));
}

@fragment
fn fs_water_depth_guided(in: VsOut, @builtin(front_facing) front: bool) -> WaterGuided {
    if material.shading[0].x > 6.5 || water_alpha(in, front) <= 0.05 {
        discard;
    }
    return WaterGuided(vec4<f32>(0.0), vec2<f32>(0.0), vec4<f32>(0.0), vec4<f32>(0.0), vec4<f32>(0.0), 0.0, water_depth_at(in));
}

fn water(in: VsOut, front: bool) -> vec4<f32> {
    let foam = material.shading[0].x > 6.5;
    // (Every plane of water the game lays over another is drawn, each over
    // what is behind it, as the game draws them.)
    let slide = slid(0u);
    let uv0 = in.uv0 * material.tile.xy + slide.xy;
    let uv2 = in.uv1 * material.wet.xy + slide.zw;
    let first = textureSampleBias(albedo_map, material_sampler, uv0, mip_bias());
    let second = textureSampleBias(albedo_map2, material_sampler, uv2, mip_bias());
    // Its relief, every sample first while control flow is uniform: still
    // water and the sea add three maps (the first with the albedo, two
    // more sliding their own ways); foam blends its two by the albedo's
    // blend and adds its detail normals.
    let slide_n = slid(1u);
    let normal_a = textureSampleBias(normal_map, material_sampler, uv0, mip_bias()).xyz;
    let normal_b = textureSampleBias(normal_map2, material_sampler, select(in.uv1 * material.layer_tile.xy + slide_n.xy, uv2, foam), mip_bias()).xyz;
    let normal_c = textureSampleBias(normal_map3, material_sampler, in.uv1 * material.layer_tile.zw + slide_n.zw, mip_bias()).xy;
    let detail_a = textureSampleBias(detail_map, material_sampler, in.uv1 * material.layer_tile.xy + slide_n.xy, mip_bias()).xy;
    let detail_b = textureSampleBias(detail_map, material_sampler, in.uv1 * material.layer_tile.zw + slide_n.zw, mip_bias()).xy;
    // (A vertex with no normal faces up.)
    let nl = dot(in.normal, in.normal);
    var n0 = select(vec3<f32>(0.0, 1.0, 0.0), in.normal * inverseSqrt(max(nl, 1e-20)), nl > 1e-12);
    if !front {
        n0 = -n0;
    }
    // Where the eye meets it as its waves have it (still water and the
    // sea): what is lit, mirrors and is tested for depth.
    var at = in.world;
    if !foam {
        at = waved(in.world);
        water_depth_out = water_surface_depth(at);
    }
    let v = normalize(frame.camera_pos.xyz - at);
    // Its second albedo map, over the first as far as the vertex colour's
    // red outruns the first's alpha (`g_InterpolationRate`).
    let blend = clamp((in.color.r - first.a) / material.shading[3].z, 0.0, 1.0) * second.a;
    var base = mix(first.rgb, second.rgb, blend);
    if material.albedo_color.w > 0.5 {
        base = material.albedo_color.rgb;
    }
    // (The sea's has no albedo map in it: `ps_fp_wtr02` takes the facing
    // and the vertex colour's blue alone. Ours took the alpha of whatever
    // filled the empty albedo slot.)
    let opacity = water_opacity(n0, select(first.a, 1.0, material.wet.z > 0.5), in.color.b);
    var ts: vec3<f32>;
    if foam {
        ts = mix(normal_a, normal_b, blend) * 2.0 - 1.0;
        if material.detail.z > 0.5 {
            ts = vec3<f32>(ts.xy + mix(detail_a, detail_b, blend) * 2.0 - 1.0, ts.z);
        }
    } else {
        // Less where the vertex colour's alpha says.
        ts = vec3<f32>((normal_a.xy + normal_b.xy + normal_c - 1.5) * (1.0 - in.color.a), normal_a.z - 0.5);
    }
    var n = water_normal(in, n0, ts);
    let screen = in.clip.xy / frame.jitter.zw;
    let surface = distance(at, frame.camera_pos.xyz);
    let behind_here = behind_water(screen);
    // The ripples of what stands and moves in it (ripples.wgsl), where it
    // is seen (what is in front of it hides it from the grid as from the
    // eye), on still water and the sea; tilting it by their slope.
    // (Not on the sea: the game's has none, and in the prologue's flight the
    // sea slides past under the ripples' grid with the world, the flight
    // units' wakes left behind on it, 2026-11-04.)
    var ripple = vec2<f32>(0.0);
    if !foam && material.wet.z < 0.5 {
        // (The flat water is what the grid notes: its waves are of that.)
        if behind_here > distance(in.world, frame.camera_pos.xyz) - 0.05 {
            ripple_note(in.world);
        }
        // (Tilted as far as they go, with the surface's rise alone; as far
        // again for ripples, which show by it.)
        ripple = ripple_slope(at.xz) * select(ripples.look.z, RIPPLE_TILT, ripples.look.y > 0.5);
        n = normalize(n + vec3<f32>(-ripple.x, 0.0, -ripple.y));
    }
    // Its edge fades in over the first metres of depth behind it (still
    // water and the sea), so that a shore meets it softly.
    var alpha = opacity;
    if !foam {
        alpha *= clamp((behind_here - surface) / material.shading[0].w, 0.0, 1.0);
    }
    if alpha <= 0.0 {
        discard;
    }

    let debug = u32(frame.options.x);
    if debug == 1u {
        return vec4<f32>(base, alpha);
    }
    if debug == 2u {
        return vec4<f32>(n * 0.5 + 0.5, alpha);
    }
    find_cubes(at);
    // As the game's shaders light it (`ps_fp_wtr00/01/02`, decoded
    // 2026-10-27): Burley's diffuse and the GGX highlight of its other
    // shaders (alpha the roughness squared, Smith's visibility with alpha
    // remapped, Fresnel from 0.08), the light in the shade, and what the
    // surroundings mirror at a flat 0.03 (no Fresnel: a glancing look at
    // the game's water is no mirror).
    let l = normalize(frame.light_dir.xyz);
    let h = normalize(v + l + vec3<f32>(0.0, 1e-5, 0.0));
    let n_l = clamp(dot(n, l), 0.0, 1.0);
    let n_v = clamp(dot(n, v), 0.0, 1.0);
    let n_h = clamp(dot(n, h), 0.0, 1.0);
    let l_h = clamp(dot(l, h), 0.0, 1.0);
    let roughness = clamp(1.0 - material.pbr.x, 0.0, 1.0);
    let metal = clamp(material.pbr.y, 0.0, 1.0);
    let rough_alpha = max(roughness * roughness, 0.001);
    // What the sea mirrors is as sharp as water is: its roughness is in its
    // three wave maps, not its glossiness (0.2 in the prologue's, which put
    // it past what reflections from the screen or by rays take: switching
    // between them changed nothing).
    let mirror_rough = select(roughness, min(roughness, SEA_MIRROR_ROUGH), material.wet.z > 0.5);
    let probed = ddgi_ambient(at, n, v);
    let irradiance = mix(ambient_light(n), probed.rgb, probed.w);

    // What the surroundings give it to mirror: the place's cube maps, or the
    // sky; or what a ray meets (rt_reflect.wgsl). Mirrored about a calmer
    // normal than its relief's: the game's three normal maps, made to bend
    // what is seen through it, made a mirror of churning water (2026-10-27).
    let calm = normalize(mix(n0, n, 0.2) + vec3<f32>(-ripple.x, 0.0, -ripple.y));
    let r = reflect(-v, calm);
    let mirror_alpha = max(mirror_rough * mirror_rough, 0.001);
    // What the rays (or the screen) met, for the sea: laid over the game's
    // own look by Fresnel, as water mirrors (below).
    var traced = vec4<f32>(0.0);
    var env = mix(atmosphere(normalize(vec3<f32>(r.x, max(r.y, 0.0), r.z)), normalize(frame.sun_dir.xyz)), ambient_light(r) / PI, mirror_rough);
    if frame.ambient_on.y > 0.0 {
        let level = select(clamp(4.5 + 0.5 * log2(12.566 * mirror_alpha * mirror_alpha * max(n_v, 0.05)), 0.0, 4.0), 0.0, mirror_rough < 0.01);
        env = cube_light(r, level) * frame.ambient_on.y;
    }
    if frame.reflect.x > 0.5 && mirror_rough < frame.reflect.y {
        let seed = reflect_hash(bitcast<u32>(vec2<i32>(in.clip.xy).x) * 1973u ^ bitcast<u32>(vec2<i32>(in.clip.xy).y) * 9277u ^ u32(frame.counter.x) * 26699u);
        let way = select(r, lobe_way(calm, v, mirror_rough, seed), frame.counter.z > 0.5);
        if dot(way, n0) > 0.0 {
            let met = traced_reflection(at + n0 * 0.05, way, frame.reflect.z, seed);
            if met.w > 0.0 {
                env = mix(env, met.rgb, met.w);
                traced = met;
            }
        }
    }
    if debug == 14u {
        return vec4<f32>(env, alpha);
    }

    if foam {
        // `ps_fp_wtr01`: a lit surface (in the sun's shadows), laid over
        // what is behind it by how see-through it is. (The game takes the
        // sun's share from a ramp texture by the angle, which we don't
        // read; this is the plain angle.)
        let sun = select(sun_shadow(in.world, n0, in.clip.xy), 1.0, material.layer_gloss.w > 0.5);
        let diffuse = base * (1.0 - metal);
        let f0 = mix(vec3<f32>(0.08), base, metal);
        let highlight = d_ggx(n_h, rough_alpha) * fabric_visibility(n_l, n_v, rough_alpha) * (f0 + (1.0 - f0) * pow(1.0 - l_h, 5.0));
        let direct = (diffuse * burley(n_l, n_v, l_h, rough_alpha) + highlight) * frame.light.rgb * (n_l * sun);
        let lit = direct + diffuse / PI * (irradiance + lamp_light(in.world, n)) + env * mix(vec3<f32>(0.03), base, metal);
        guide_normal = n;
        guide_rough = roughness;
        guide_diffuse = diffuse;
        guide_specular = specular_albedo(mix(vec3<f32>(0.03), base, metal), rough_alpha, n_v);
        return vec4<f32>(select(vec3<f32>(0.0), apply_fog(lit, in.world), finite3(lit)), alpha);
    }

    // `ps_fp_wtr00` (still water) and `ps_fp_wtr02` (the sea, decoded
    // 2026-11-04; what differs is said where it does). Its colour is
    // the picture behind it, bent by its relief (`g_RefractStregth` of the
    // screen per unit of the normals' tilt; not where what is then seen is
    // in front of the water), over its own albedo by `g_RefractBlend`;
    // fogged by the water between it and the bottom, then by the air
    // between the eye and it. That colour is then lit as a surface's,
    // unshadowed, and the lit colour mixed back with the unlit one by
    // `g_RefractBlend` again. It is all worked out in the game's own light
    // units (ours are a tenth: `UNLIT_SCALE`), as the game mixes an albedo
    // with a picture's light.
    let pr = material.shading[0];
    let to_game = 1.0 / UNLIT_SCALE;
    let right = normalize(frame.inv_view_rot[0].xyz);
    let look = camera_ahead();
    let ahead = normalize(vec3<f32>(look.x, 0.0, look.z) + vec3<f32>(1e-5, 0.0, 0.0));
    let rippled = vec3<f32>(ripple.x, 0.0, ripple.y);
    let shift = vec2<f32>(ts.x * select(1.0, -1.0, in.tangent.w < 0.0), -ts.y) * pr.y + vec2<f32>(dot(rippled, right), dot(rippled, ahead)) * RIPPLE_REFRACT;
    // (Nor onto what holds nothing of ours, where straight behind does:
    // the sky, or what the game draws itself. Its waves moved the bent look
    // on and off such places, flashing the deep water's dark colour.)
    var uv = screen + shift;
    var behind = behind_water(uv);
    if behind < surface || (behind >= 1e6 && behind_here < 1e6) {
        uv = screen;
        behind = behind_here;
    }
    // Its colours bent apart a little, as the game's are: red further and
    // blue less far than green, by up to a tenth, more away from the
    // middle of the picture (`ps_fp_wtr00`: one of `g_Opacity_Tex` a
    // channel; the sin squared of the angle off the camera's axis).
    let off_axis = dot(normalize(at - frame.camera_pos.xyz), look);
    let split = min(1.0 - off_axis * off_axis, 0.1);
    let bend = uv - screen;
    var seen = vec3<f32>(
        textureSampleLevel(water_scene, water_sampler, screen + bend * (1.0 + split), 0.0).r,
        textureSampleLevel(water_scene, water_sampler, uv, 0.0).g,
        textureSampleLevel(water_scene, water_sampler, screen + bend * (1.0 - split), 0.0).b,
    ) * to_game;
    // Sunlight through the moving surface, on the bottom seen through it:
    // where the bottom is in the sun, fading as the water deepens, the net
    // swayed by the ripples above it.
    // (Most of the bottom is seen past the water, through what it lets
    // by: `sunk` is laid over that too, at the end.)
    let bottom = behind_water_at(uv);
    var sunk = 0.0;
    if bottom.w > 0.0 && ripples.look.x > 0.0 {
        let bed = frame.camera_pos.xyz + bottom.xyz;
        let under = at.y - bed.y;
        let sun = clamp(frame.light_dir.y, 0.0, 1.0) * sun_shadow(bed, vec3<f32>(0.0, 1.0, 0.0), in.clip.xy);
        if under > 0.01 && sun > 0.0 {
            let net = caustics(bed.xz + ripple * (4.0 * under), frame.options.w * 0.9);
            sunk = ripples.look.x * net * sun * smoothstep(0.01, 0.15, under) * exp(-0.35 * under);
            seen *= 1.0 + sunk;
        }
    }
    let blend_back = clamp(pr.z, 0.0, 1.0);
    var colour = mix(base, seen, blend_back);
    let deep = material.shading[2];
    let far = material.shading[3];
    colour = mix(deep.rgb, colour, clamp((far.y - (behind - surface)) / max(far.y - deep.w, 1e-3), 0.0, 1.0));
    let near = material.shading[1];
    colour = mix(near.rgb, colour, clamp((far.x - surface) / max(far.x - near.w, 1e-3), 0.0, 1.0));
    let diffuse = colour * (1.0 - metal);
    let f0 = mix(vec3<f32>(0.08), colour, metal);
    let highlight = d_ggx(n_h, rough_alpha) * fabric_visibility(n_l, n_v, rough_alpha) * (f0 + (1.0 - f0) * pow(1.0 - l_h, 5.0));
    let direct = ((diffuse * burley(n_l, n_v, l_h, rough_alpha) + highlight) * frame.light.rgb * n_l + diffuse / PI * lamp_light(at, n)) * to_game;
    var lit = mix(direct, colour, blend_back);
    lit += diffuse / PI * irradiance * to_game;
    lit *= UNLIT_SCALE;
    // What it mirrors: by Fresnel, as water does (from 0.02 head on to all
    // of it at a glancing look), not the game's flat 0.03, which left the
    // game's streams mirroring nothing.
    // With reflections by rays, what a ray meets.
    let fresnel = 0.02 + 0.98 * pow(1.0 - clamp(dot(calm, v), 0.0, 1.0), 5.0);
    // Mirroring only where there is water under it to speak of: the game's
    // planes laid a few centimetres over dry banks mirror nothing (as the
    // game's own shading showed them, darker ground), the depth seen along
    // the way through it.
    let deep_enough = smoothstep(0.05, 0.6, behind - surface);
    if material.wet.z > 0.5 {
        // The sea adds the place's cube map whole, at the level its own
        // roughness says (`ps_fp_wtr02`: log2(rough) * 2 + 6, the cube's
        // dimmest and blurriest at the prologue's 0.8): over what is seen
        // through it, its wave layer 10 m down. (Lit as a surface of its own
        // before, ours looked nothing like the game's; then mirroring the
        // cube's sharpest level whole, it was a bright grey mirror, the
        // user, 2026-11-04.) What the rays or the screen meet goes on top
        // by Fresnel, as water mirrors: all but nothing looking down, the
        // rigs and the skyline across it towards the horizon.
        // (What ours has to mirror here is the sea's own environment map,
        // `g_EnvMap`: `ps_fp_wtr02` gives it back at a specular colour of
        // 0.03, not whole; whole, its light grey-green made the sea a light
        // teal.)
        var game_env = mix(atmosphere(normalize(vec3<f32>(r.x, max(r.y, 0.0), r.z)), normalize(frame.sun_dir.xyz)), ambient_light(r) / PI, roughness);
        if frame.ambient_on.y > 0.0 {
            game_env = cube_light(r, clamp(4.5 + 0.5 * log2(12.566 * rough_alpha * rough_alpha * max(n_v, 0.05)), 0.0, 4.0)) * frame.ambient_on.y;
        }
        lit += game_env * SEA_ENV_SPECULAR;
        lit = mix(lit, traced.rgb, fresnel * traced.w);
    } else {
        lit = mix(lit, env, fresnel * (1.0 - roughness) * deep_enough);
    }
    if debug == 15u {
        let clear = clamp((far.y - (behind - surface)) / max(far.y - deep.w, 1e-3), 0.0, 1.0);
        // (Blue: the world tile level it is of, a quarter for each.)
        return vec4<f32>(select(vec3<f32>(alpha, clear, far.w * 0.25), vec3<f32>(1.0, 0.0, 1.0), behind_here >= 1e6), 1.0);
    }
    // The caustics on the bottom as it is seen past the water: what is
    // laid over it here lets (1 - alpha) of it by, so as much again of it
    // as the caustics add, over alpha, brightens it so.
    if sunk > 0.0 {
        let past = textureSampleLevel(water_scene, water_sampler, screen, 0.0).rgb;
        lit += past * sunk * (1.0 - alpha) / max(alpha, 0.15);
    }
    guide_normal = n;
    guide_rough = roughness;
    guide_diffuse = diffuse * UNLIT_SCALE;
    guide_specular = specular_albedo(vec3<f32>(0.02), rough_alpha, n_v);
    return vec4<f32>(select(vec3<f32>(0.0), apply_fog(lit, at), finite3(lit)), alpha);
}
