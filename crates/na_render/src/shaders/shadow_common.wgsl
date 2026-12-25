// ---- sun shadows: the cascade ladder ---------------------------------------
//
//   * a LADDER of nested light-space boxes (one depth texture array), reaches
//     growing geometrically so screen-space texel density stays constant;
//   * a receiver-plane depth bias, so texels of a sloped surface don't
//     shadow the surface itself;
//   * selection by CONTAINMENT, and a cross-fade into the next cascade.
//
// The soft shadows are PCSS (see "soft shadows" below).
//
// Prepended to model.wgsl. The bindings live in group 0 next to the frame
// uniform.

struct Cascade {
    light_vp: mat4x4<f32>,
    // xyz: render-origin delta (always 0 here), w: reach.
    delta: vec4<f32>,
    // x: 1 / map size, y: the ortho box's depth in world units.
    params: vec4<f32>,
};
struct ShadowCascades {
    c: array<Cascade, 4>,
    // x: cascade count (0 = shadows off), y: tan(sun angular radius), z: taps,
    // w: frame counter for the kernel rotation (0 when TAA is off).
    info: vec4<f32>,
    // The map that looks straight down (the array's fifth layer): its
    // matrix, its reach in `delta.w`, and in `params` 1 / map size, the
    // box's depth, how many taps a pixel asks it with (0: off) and how wide
    // about a point, in metres.
    sky: Cascade,
    // x: a contact shadow's steps (0: none), y: its reach in metres. z: how
    // many rays go towards the sun, in quarters of a ray a pixel (2: two
    // from one pixel in four; 4: one from every pixel; 0: none), w: how
    // many about each of one pixel in four (sun_mask.wgsl, rt_rays.wgsl).
    more: vec4<f32>,
    // x: the ray flags that leave faces of one winding out of rays towards
    // the sun (0, 0x10 or 0x20), as the shadow maps leave them out. y: how
    // dark the rays about the surface make it. z: 1 if anything is in the
    // characters' maps (`shadow_chars`). w: 1 for hard shadows: a tap of
    // each map, as the sampler filters it, and no more (the setting's
    // "Shadow filtering" off).
    rays: vec4<f32>,
};
@group(0) @binding(1) var shadow_tex: texture_depth_2d_array;
@group(0) @binding(2) var shadow_samp: sampler_comparison;
@group(0) @binding(3) var<uniform> cascades: ShadowCascades;
// Min-depth pyramids over every map (the characters' maps' too, for the
// maps that have them); mip L holds the min over 4 * 2^L map texels. Must
// match shadow.rs's PYRAMID_LEVELS.
@group(0) @binding(4) var shadow_pyramid: texture_2d_array<f32>;
const PYRAMID_LEVELS: i32 = 4;
// What is posed by bones (characters), in the boxes of the nearest
// `CHAR_MAPS` maps, which leave it out (shadow.rs, `CHAR_MAPS`).
@group(0) @binding(16) var shadow_chars: texture_depth_2d_array;
// The nearest map's second layer: the first thing the sun meets under the
// first, a few centimetres down at least (shadow.rs, `peel`).
@group(0) @binding(17) var shadow_peel: texture_depth_2d;
// For reading the maps' depths four texels at a time (`textureGather`).
@group(0) @binding(18) var shadow_gather: sampler;
const CHAR_MAPS: i32 = 2;

// The lamps' maps (lamp_shadow.rs): six faces a lamp for the first four
// slots, one map a spot light for the next two; what holds still in them,
// and what is posed (drawn every frame into the faces that see the viewer).
struct LampMaps {
    faces: array<mat4x4<f32>, 24>,
    spots: array<mat4x4<f32>, 2>,
    // x: which light (the lamps', then the spots', numbers; -1 none), y:
    // the near plane, z: the reach, w: the faces whose moving maps hold
    // something, as bits.
    slots: array<vec4<f32>, 6>,
    // x: 1 / map size, y: slots, z: 1 while the maps are to be read.
    info: vec4<f32>,
};
@group(0) @binding(23) var<uniform> lamp_maps: LampMaps;
@group(0) @binding(24) var lamp_still: texture_depth_2d_array;
@group(0) @binding(26) var lamp_moving: texture_depth_2d_array;
// How much of the lamps' light reaches each pixel past what is in the way
// (rgb, a share each channel: sun_mask.wgsl `lamp_ratio`), while
// `lamps.count.z` says it is there.
@group(0) @binding(25) var lamp_mask: texture_2d<f32>;

// How much of the lamps' light reaches the fragment at `frag`, past what
// is in the way (`lamp_mask`); all of it where nothing says.
fn lamps_clear(frag: vec2<f32>) -> vec3<f32> {
    if lamps.count.z > 0.5 {
        return textureLoad(lamp_mask, vec2<i32>(frag), 0).rgb;
    }
    return vec3<f32>(1.0);
}

// How much of light `k`'s light (`light_on`'s numbering) reaches the
// surface at `world` facing `n`, by the lamps' maps: 1 where it has none.
fn lamp_map_shadow(k: i32, world: vec3<f32>, n: vec3<f32>, phase: vec2<f32>) -> f32 {
    if lamp_maps.info.z < 0.5 {
        return 1.0;
    }
    let slots = i32(lamp_maps.info.y);
    for (var s = 0; s < 6; s++) {
        if s >= slots {
            break;
        }
        let slot = lamp_maps.slots[s];
        if i32(slot.x) != k {
            continue;
        }
        let at = light_place(k);
        let d = world - at;
        var layer = 24 + s - 4;
        var vp = lamp_maps.spots[max(s - 4, 0)];
        if s < 4 {
            // The face the surface is seen through: by the longest axis.
            let a = abs(d);
            var face = 4 + i32(d.z < 0.0);
            if a.x >= a.y && a.x >= a.z {
                face = i32(d.x < 0.0);
            } else if a.y >= a.z {
                face = 2 + i32(d.y < 0.0);
            }
            layer = s * 6 + face;
            vp = lamp_maps.faces[layer];
        }
        let dist = length(d);
        // Off the surface by a texel's width at that distance, along its
        // normal, so that its own texels don't shade it.
        let texel = 2.2 * dist * lamp_maps.info.x;
        let clip = vp * vec4<f32>(world + n * texel * 1.5, 1.0);
        if clip.w <= 0.0 {
            return 1.0;
        }
        let ndc = clip.xyz / clip.w;
        if any(abs(ndc.xy) > vec2<f32>(1.0)) || ndc.z >= 1.0 || ndc.z <= 0.0 {
            return 1.0;
        }
        let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
        // A few centimetres nearer the light, in the map's depth (which
        // goes as the near plane over the distance).
        let z = ndc.z - 0.03 * slot.y / max(dist * dist, 1e-3);
        // Whether what is posed was drawn into this face this frame.
        let moving_here = (u32(slot.w) >> u32(select(0, layer - s * 6, s < 4))) & 1u;
        let hard = cascades.rays.w > 0.5;
        let taps = select(min(i32(cascades.info.z), 12), 1, hard);
        let radius = select(1.5, 0.0, hard) * lamp_maps.info.x;
        var sum = 0.0;
        for (var i = 0; i < 12; i++) {
            if i >= taps {
                break;
            }
            let o = vogel_disk(i, f32(taps), phase) * radius;
            var lit = textureSampleCompareLevel(lamp_still, shadow_samp, uv + o, layer, z);
            if moving_here == 1u {
                lit *= textureSampleCompareLevel(lamp_moving, shadow_samp, uv + o, layer, z);
            }
            sum += lit;
        }
        return sum / f32(taps);
    }
    return 1.0;
}

// Vogel (sunflower) disk: any tap count, near-uniform spacing. `turn` is how
// the kernel differs from pixel to pixel: x turns it, y (0 to 1) moves its
// rings in and out, so that neighbours' taps fall between each other's.
fn vogel_disk(i: i32, count: f32, turn: vec2<f32>) -> vec2<f32> {
    let r = sqrt((f32(i) + turn.y) / count);
    let a = f32(i) * 2.399963 + turn.x;
    return vec2<f32>(cos(a), sin(a)) * r;
}

// Interleaved gradient noise on the pixel (decorrelates neighbours at any
// distance), advanced per frame so TAA integrates taps x frames. The step is
// the plastic number's reciprocal, NOT the golden angle: the Vogel disk is
// already spaced by the golden angle, so rotating by it would only revisit
// the same angles.
fn shadow_phase(frag: vec2<f32>) -> vec2<f32> {
    let n = fract(52.9829189 * fract(dot(frag, vec2<f32>(0.06711056, 0.00583715))));
    let step = fract(cascades.info.w * 0.754877666);
    return vec2<f32>((n + step) * 6.2831853, 0.5);
}

// The same for a picture that will be averaged over 4x4 pixels afterwards:
// sixteen kernels, each pixel of a 4x4 block its own, so that the block's
// average is one kernel of sixteen times the taps and no pattern is left.
fn shadow_phase_ordered(frag: vec2<f32>) -> vec2<f32> {
    let cell = vec2<u32>(frag) & vec2<u32>(3u);
    // Two orders in which neighbours come far apart.
    var order = array<f32, 16>(0.0, 8.0, 2.0, 10.0, 12.0, 4.0, 14.0, 6.0, 3.0, 11.0, 1.0, 9.0, 15.0, 7.0, 13.0, 5.0);
    let at = cell.y * 4u + cell.x;
    let step = fract(cascades.info.w * 0.754877666);
    return vec2<f32>((order[at] / 16.0 + step) * 6.2831853, (order[15u - at] + 0.5) / 16.0);
}

// ---- receiver-plane bias ----------------------------------------------------

const RECEIVER_MAX_SLOPE: f32 = 4.0;

// d(light depth) / d(light uv) for the tangent plane with normal `nrm`, via
// the light matrix's adjugate (the determinant divides out).
fn receiver_plane_grad(light_vp: mat4x4<f32>, nrm: vec3<f32>) -> vec2<f32> {
    let c0 = light_vp[0].xyz;
    let c1 = light_vp[1].xyz;
    let c2 = light_vp[2].xyz;
    let n_l = nrm.x * cross(c1, c2) + nrm.y * cross(c2, c0) + nrm.z * cross(c0, c1);
    let s = select(1.0, -1.0, n_l.z < 0.0);
    return -n_l.xy / (s * max(abs(n_l.z), 1e-6));
}

fn plane_bias_limit(radius_texels: f32, texel_world: f32, depth_range: f32) -> f32 {
    return RECEIVER_MAX_SLOPE * radius_texels * texel_world / max(depth_range, 1e-4);
}

fn plane_bias(grad: vec2<f32>, o: vec2<f32>, limit: f32) -> f32 {
    return clamp(dot(grad, o * vec2<f32>(2.0, -2.0)), -limit, limit);
}

// ---- soft shadows: PCSS ---------------------------------------------------------
//
// The textbook way (Fernando 2005): how high, on average, what stands over
// the point is (the blocker search), how wide that makes the shadow's soft
// edge, and the share of the sampler's comparisons about the point, that
// wide, that find the sun. Each comparison is the sampler's own two by two,
// blended, so an edge is never a staircase of texels, and nothing between
// two texels is ever let through.
//
// A soft edge wider than `PCF_CAP` of a map's texels is asked of the next map
// out, whose texels are wider, blended across `PCF_CAP` so that nothing
// jumps. The kernel turns from pixel to pixel (`shadow_phase_ordered`) and
// sun_mask.wgsl averages each 4x4 block.
//
// (It replaces, on 2026-11-02, a PCSS with a min-pyramid search, a split of
// near and far blockers and a second depth layer, and then a filter that
// worked out what of the sun's disc each texel hid. Both showed steps,
// white texel outlines and other things' outlines through shadows.)

// The highest thing over a point whose soft edge the search sees whole, in
// metres. Higher things still shade; their edge is held to this width.
const SEARCH_HEIGHT: f32 = 40.0;
// The widest kernel in a map's own texels; wider is asked of the next map.
const PCF_CAP: f32 = 10.0;

// A point as one map sees it.
struct Receiver {
    lp: vec4<f32>,
    uv: vec2<f32>,
    grad: vec2<f32>,
    ok: bool,
};

fn receiver_in(layer: i32, at: vec3<f32>, nrm: vec3<f32>) -> Receiver {
    let c = cascades.c[layer];
    var r: Receiver;
    r.lp = c.light_vp * vec4<f32>(at + c.delta.xyz, 1.0);
    r.uv = vec2<f32>(r.lp.x * 0.5 + 0.5, 0.5 - r.lp.y * 0.5);
    r.grad = receiver_plane_grad(c.light_vp, nrm);
    r.ok = r.lp.z > 0.0 && r.lp.z < 1.0 && cascade_edge(r.uv) < 1.0 - CASCADE_BORDER;
    return r;
}

// How high, on average, what stands over the point within `radius` (uv)
// is, in metres (x), and whether anything does (y: the share of the depths
// read that are something). Four gathers close about the point (so that a
// thin thing near it isn't missed) and sixteen over the whole radius, the
// characters' map's too where the map has one.
fn blocker_height(layer: i32, r: Receiver, radius: f32, phase: vec2<f32>) -> vec2<f32> {
    let c = cascades.c[layer];
    let texel = c.params.x;
    let range = c.params.y;
    let texel_world = max(2.0 * c.delta.w * texel, 1e-4);
    let limit = plane_bias_limit(radius / texel, texel_world, range);
    // What lies within a texel and a half of the point's plane is the
    // surface itself.
    let own = 1.5 * texel_world / max(range, 1e-4);
    let chars = layer < CHAR_MAPS && cascades.rays.z > 0.5;
    var sum = 0.0;
    var found = 0.0;
    for (var i = 0; i < 20; i++) {
        var o: vec2<f32>;
        if (i < 4) {
            o = vogel_disk(i, 4.0, phase) * texel * 3.0;
        } else {
            o = vogel_disk(i - 4, 16.0, phase) * radius;
        }
        var z = textureGather(shadow_tex, shadow_gather, r.uv + o, layer);
        if (chars) {
            z = min(z, textureGather(shadow_chars, shadow_gather, r.uv + o, layer));
        }
        let surface = r.lp.z + plane_bias(r.grad, o, limit) - own;
        let over = z < vec4<f32>(surface);
        let height = max(vec4<f32>(surface + own) - z, vec4<f32>(0.0)) * range;
        // (Added up by hand: `dot` with a vector of ones came out of the
        // game's D3D12 compiler as an instruction that doesn't exist, and
        // the pass wasn't made at all, 2026-11-02.)
        let h = select(vec4<f32>(0.0), height, over);
        let n = select(vec4<f32>(0.0), vec4<f32>(1.0), over);
        sum += h.x + h.y + h.z + h.w;
        found += n.x + n.y + n.z + n.w;
    }
    return vec2<f32>(sum / max(found, 1.0), found / 80.0);
}

// The share of `taps` comparisons within `radius` (uv) of the point that
// find the sun, the characters' map's too where the map has one.
fn pcf(layer: i32, r: Receiver, radius: f32, taps: i32, phase: vec2<f32>) -> f32 {
    let c = cascades.c[layer];
    let texel_world = max(2.0 * c.delta.w * c.params.x, 1e-4);
    let limit = plane_bias_limit(radius / c.params.x, texel_world, c.params.y);
    let chars = layer < CHAR_MAPS && cascades.rays.z > 0.5;
    var sum = 0.0;
    for (var i = 0; i < 32; i++) {
        if (i >= taps) { break; }
        let o = vogel_disk(i, f32(taps), phase) * radius;
        let z = r.lp.z + plane_bias(r.grad, o, limit);
        var sun = textureSampleCompareLevel(shadow_tex, shadow_samp, r.uv + o, layer, z);
        if (chars) {
            sun *= textureSampleCompareLevel(shadow_chars, shadow_samp, r.uv + o, layer, z);
        }
        sum += sun;
    }
    return sum / f32(taps);
}

// The sun at a place, by map `layer` (and the next out for a wide edge): 1
// all of it, 0 none.
fn soft_sun(layer: i32, world: vec3<f32>, nrm: vec3<f32>, phase: vec2<f32>) -> f32 {
    let count = i32(clamp(cascades.info.x, 0.0, 4.0));
    let taps = i32(clamp(cascades.info.z, 8.0, 32.0));
    let c = cascades.c[layer];
    let texel_world = max(2.0 * c.delta.w * c.params.x, 1e-4);
    // Lifted off its surface by this map's texel, for every map asked: the
    // next map's comparisons are of the same point.
    let at = world + nrm * (select(1.0, 1.25, layer == 0) * texel_world);
    let r = receiver_in(layer, at, nrm);
    if (!r.ok) {
        return 1.0;
    }
    let tan_theta = cascades.info.y;
    // The far maps' texels are a hand or a foot wide: an edge there is a
    // soft line and not a staircase.
    let least = select(1.0, 1.6, layer >= CUT_MAPS);
    let search = min(SEARCH_HEIGHT * tan_theta / (2.0 * c.delta.w), 0.1);
    let blocker = blocker_height(layer, r, max(search, 3.0 * c.params.x), phase);
    if (blocker.y <= 0.0) {
        // Nothing over it that the search saw: the sampler's own two by two
        // and a little, so that what is too thin to be seen isn't lost.
        return pcf(layer, r, least * c.params.x, 8, phase);
    }
    // The soft edge's half width, in this map's texels.
    let wide = max(blocker.x * tan_theta / texel_world, least);
    // With rays, the nearest maps hold only what no ray can be sent
    // against; the next map holds everything, and isn't asked for it.
    let next_ok = layer + 1 < count && !(cascades.more.z != 0.0 && layer + 1 >= CUT_MAPS);
    var next = 0.0;
    if (next_ok) {
        next = smoothstep(0.75 * PCF_CAP, PCF_CAP, wide);
    }
    var here = 1.0;
    if (next < 1.0) {
        here = pcf(layer, r, min(wide, PCF_CAP) * c.params.x, taps, phase);
    }
    if (next <= 0.0) {
        return here;
    }
    let n = cascades.c[layer + 1];
    let rn = receiver_in(layer + 1, at, nrm);
    if (!rn.ok) {
        return here;
    }
    let n_texel_world = max(2.0 * n.delta.w * n.params.x, 1e-4);
    let n_wide = clamp(blocker.x * tan_theta / n_texel_world, 1.0, PCF_CAP);
    return mix(here, pcf(layer + 1, rn, n_wide * n.params.x, taps, phase), next);
}

// ---- the sky overhead -----------------------------------------------------------

// How much of the sky a point sees, 0 to 1: of a few places about it, how
// many have nothing above them, by the map that looks straight down. Under
// a roof none; beside a wall about half. 1 where the map doesn't reach.
fn sky_open(world: vec3<f32>, nrm: vec3<f32>, phase: vec2<f32>) -> f32 {
    let c = cascades.sky;
    let taps = i32(c.params.z);
    if taps <= 0 {
        return 1.0;
    }
    let texel_world = 2.0 * c.delta.w * c.params.x;
    // From a little off the surface, and above it: a floor mustn't hide
    // itself from the sky, nor a wall the ground at its foot.
    let at = world + nrm * (2.0 * texel_world) + vec3<f32>(0.0, 3.0 * texel_world, 0.0);
    let lp = c.light_vp * vec4<f32>(at, 1.0);
    let uv = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
    let edge = max(abs(uv.x - 0.5), abs(uv.y - 0.5)) * 2.0;
    if edge >= 0.98 || lp.z <= 0.0 || lp.z >= 1.0 {
        return 1.0;
    }
    let radius = c.params.w / (2.0 * c.delta.w);
    var sum = 0.0;
    for (var i = 0; i < 16; i++) {
        if i >= taps {
            break;
        }
        sum += textureSampleCompareLevel(shadow_tex, shadow_samp, uv + vogel_disk(i, f32(taps), phase) * radius, 4, lp.z);
    }
    return mix(sum / f32(taps), 1.0, smoothstep(0.85, 0.98, edge));
}

// ---- the ladder ---------------------------------------------------------------

const CASCADE_BORDER: f32 = 0.03;
const CASCADE_FADE: f32 = 0.80;
// The maps that hold only what no ray can be sent against, with rays.
const CUT_MAPS: i32 = 2;

// Offset along the normal by the cascade's own texel size.
fn cascade_project(layer: i32, world: vec3<f32>, nrm: vec3<f32>) -> vec4<f32> {
    let c = cascades.c[layer];
    let texel_world = 2.0 * c.delta.w * c.params.x;
    let off = select(1.0, 1.25, layer == 0) * texel_world;
    return c.light_vp * vec4<f32>(world + c.delta.xyz + nrm * off, 1.0);
}

fn cascade_edge(uv: vec2<f32>) -> f32 {
    return max(abs(uv.x - 0.5), abs(uv.y - 0.5)) * 2.0;
}

fn cascade_filter(layer: i32, lp: vec4<f32>, world: vec3<f32>, nrm: vec3<f32>, phase: vec2<f32>) -> f32 {
    if (cascades.rays.w < 0.5) {
        return soft_sun(layer, world, nrm, phase);
    }
    // Hard shadows: one tap, the sampler's own two by two (and one of the
    // characters' map, where the map has one beside it).
    let at = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
    var sun = textureSampleCompareLevel(shadow_tex, shadow_samp, at, layer, lp.z);
    if (layer < CHAR_MAPS && cascades.rays.z > 0.5) {
        sun *= textureSampleCompareLevel(shadow_chars, shadow_samp, at, layer, lp.z);
    }
    return sun;
}

// Direct-sun visibility at `world` (1 = lit), for what is drawn without the
// sun mask (sun_mask.wgsl): water's foam, and the renderer without its depth
// pre-pass. `nrm` is the geometric normal. A plain filter, eight taps a
// texel and a half about the point in the first map that holds it, and the
// characters' map beside it: the soft one (`soft_sun`) is for the mask's one
// pass. (Taken into every pipeline that draws a surface, it made the driver
// take minutes over some of them, 2026-11-02.)
fn sun_shadow(world: vec3<f32>, nrm: vec3<f32>, frag: vec2<f32>) -> f32 {
    let count = i32(clamp(cascades.info.x, 0.0, 4.0));
    let phase = shadow_phase(frag);
    for (var i = whole_from(); i < 4; i++) {
        if (i >= count) { break; }
        let lp = cascade_project(i, world, nrm);
        if (lp.z <= 0.0 || lp.z >= 1.0) { continue; }
        let uv = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
        if (cascade_edge(uv) >= 1.0 - CASCADE_BORDER) { continue; }
        let c = cascades.c[i];
        let grad = receiver_plane_grad(c.light_vp, nrm);
        let limit = plane_bias_limit(1.5, max(2.0 * c.delta.w * c.params.x, 1e-4), c.params.y);
        let chars = i < CHAR_MAPS && cascades.rays.z > 0.5;
        var sum = 0.0;
        for (var t = 0; t < 8; t++) {
            let o = vogel_disk(t, 8.0, phase) * c.params.x * 1.5;
            let z = lp.z + plane_bias(grad, o, limit);
            var sun = textureSampleCompareLevel(shadow_tex, shadow_samp, uv + o, i, z);
            if (chars) {
                sun *= textureSampleCompareLevel(shadow_chars, shadow_samp, uv + o, i, z);
            }
            sum += sun;
        }
        return sum / 8.0;
    }
    return 1.0;
}

// How much of the sun gets into hair at `world`: hair is cards over cards,
// and light goes some way in. The nearest map holds the outermost of them
// over each texel, so how far below that the point lies is how much hair
// the light has come through: it fades by `HAIR_PATH` a metre of that
// (deep opacity). What lies more than `HAIR_DEPTH` above isn't hair (a
// head, a hat, a roof): there the point is in its shadow. With rays, the
// nearest maps hold the hair and no solid thing; the maps further out say
// what solid is in the way.
//
// (Asked like any other surface, each card was in the shadow of the one
// above it, the outermost too: a head of hair dark through and through in
// the sun, 2026-10-20. Asked from past its own cards, every card was lit,
// the inner ones too, and black hair came out grey: the game's outer cards
// catch the light and the ones under them don't.)
const HAIR_PATH: f32 = 0.006;
const HAIR_DEPTH: f32 = 0.05;

fn hair_sun(world: vec3<f32>, nrm: vec3<f32>, frag: vec2<f32>) -> f32 {
    let count = i32(clamp(cascades.info.x, 0.0, 4.0));
    let phase = shadow_phase(frag);
    var through = 1.0;
    for (var i = 0; i < 2; i++) {
        if (i >= count) { break; }
        let c = cascades.c[i];
        let lp = c.light_vp * vec4<f32>(world, 1.0);
        if (lp.z <= 0.0 || lp.z >= 1.0) { continue; }
        let uv = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
        if (cascade_edge(uv) >= 1.0 - CASCADE_BORDER) { continue; }
        // The hair is in the characters' map (and so is the head, the hat);
        // what stands over the figure (a roof) is in the map itself.
        let dims = vec2<i32>(textureDimensions(shadow_chars).xy);
        var sum = 0.0;
        var open = 0.0;
        for (var t = 0; t < 8; t++) {
            let o = vogel_disk(t, 8.0, phase) * 1.5;
            let at = vec2<i32>(uv * vec2<f32>(dims) + o);
            let first = textureLoad(shadow_chars, clamp(at, vec2<i32>(0), dims - 1), i, 0);
            let below = (lp.z - first) * c.params.y;
            sum += select(exp(-max(below, 0.0) / HAIR_PATH), 0.0, below > HAIR_DEPTH);
            open += textureSampleCompareLevel(shadow_tex, shadow_samp, uv + o * c.params.x, i, lp.z);
        }
        through = (sum / 8.0) * (open / 8.0);
        break;
    }
    if (cascades.more.z != 0.0) {
        through *= sun_shadow_rough(world, nrm, frag);
    }
    return through;
}

// The same, roughly: eight taps a texel and a half about the point in the
// first map that holds it, and no search for how soft. For the far side of
// a leaf, whose light through it is a glow that shows no edge: asked
// properly, as it was, it was a whole soft-shadow filter for every leaf a
// pixel has behind it, for something a pixel's worth of noise can't be told
// in.
fn sun_shadow_rough(world: vec3<f32>, nrm: vec3<f32>, frag: vec2<f32>) -> f32 {
    let count = i32(clamp(cascades.info.x, 0.0, 4.0));
    let phase = shadow_phase(frag);
    for (var i = whole_from(); i < 4; i++) {
        if (i >= count) { break; }
        let lp = cascade_project(i, world, nrm);
        if (lp.z <= 0.0 || lp.z >= 1.0) { continue; }
        let uv = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
        if (cascade_edge(uv) >= 1.0 - CASCADE_BORDER) { continue; }
        let c = cascades.c[i];
        let texel_world = max(2.0 * c.delta.w * c.params.x, 1e-4);
        let grad = receiver_plane_grad(c.light_vp, nrm);
        let limit = plane_bias_limit(1.5, texel_world, c.params.y);
        var sum = 0.0;
        for (var t = 0; t < 8; t++) {
            let o = vogel_disk(t, 8.0, phase) * c.params.x * 1.5;
            sum += textureSampleCompareLevel(shadow_tex, shadow_samp, uv + o, i, lp.z + plane_bias(grad, o, limit));
        }
        return sum / 8.0;
    }
    return 1.0;
}

// How far a ray towards the sun looks (rt_rays.wgsl), in metres. What
// stands further off towards the sun the maps that hold everything say
// ([`sun_shadow_beyond`]). A ray that met nothing went 2 km through every
// tile's box before it could say so: in open places the rays towards the
// sun took 23 to 30 ms a frame where they otherwise took 12 (2026-10-26).
const SUN_RAY_REACH: f32 = 150.0;

// Whether what stands more than `reach` metres towards the sun from the
// point lets the sun through, as the first map that holds everything and
// holds the point says: four taps a texel and a half about it, from a depth
// pulled `reach` towards the sun, so that nothing nearer counts (that is the
// rays' to say, sharply; counted by a map too it would have its soft edge
// round theirs).
fn sun_shadow_beyond(world: vec3<f32>, nrm: vec3<f32>, reach: f32, phase: vec2<f32>) -> f32 {
    let count = i32(clamp(cascades.info.x, 0.0, 4.0));
    for (var i = whole_from(); i < 4; i++) {
        if (i >= count) { break; }
        let lp = cascade_project(i, world, nrm);
        if (lp.z <= 0.0 || lp.z >= 1.0) { continue; }
        let uv = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
        if (cascade_edge(uv) >= 1.0 - CASCADE_BORDER) { continue; }
        let c = cascades.c[i];
        let pulled = lp.z - reach / max(c.params.y, 1e-3);
        // The map's box ends nearer the sun than that: nothing it holds.
        if (pulled <= 0.0) { return 1.0; }
        var sum = 0.0;
        for (var t = 0; t < 4; t++) {
            let o = vogel_disk(t, 4.0, phase) * c.params.x * 1.5;
            sum += textureSampleCompareLevel(shadow_tex, shadow_samp, uv + o, i, pulled);
        }
        return sum / 4.0;
    }
    return 1.0;
}

// The first of the maps that holds everything that casts a shadow. With
// rays towards the sun (`cascades.more.z` isn't 0) the nearest two hold
// only what no ray can be sent against (leaves, wire, grass): the rays say
// the rest there, to the pass that works out the sun for each pixel
// (sun_mask.wgsl). Whoever else asks the maps asks from this one on.
fn whole_from() -> i32 {
    return select(0, CUT_MAPS, cascades.more.z != 0.0);
}

// With rays: what the nearest two maps say (x), and how far the place is
// within them (y: 1 well inside, 0 outside).
fn sun_shadow_cut(world: vec3<f32>, nrm: vec3<f32>, phase: vec2<f32>) -> vec2<f32> {
    let count = min(i32(clamp(cascades.info.x, 0.0, 4.0)), CUT_MAPS);
    for (var i = 0; i < CUT_MAPS; i++) {
        if (i >= count) { break; }
        let lp = cascade_project(i, world, nrm);
        if (lp.z <= 0.0 || lp.z >= 1.0) { continue; }
        let uv = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
        let edge = cascade_edge(uv);
        if (edge >= 1.0 - CASCADE_BORDER) { continue; }
        let vis = cascade_filter(i, lp, world, nrm, phase);
        let t = smoothstep(CASCADE_FADE, 1.0 - CASCADE_BORDER, edge);
        if (t <= 0.0) { return vec2<f32>(vis, 1.0); }
        if (i + 1 < count) {
            let lpn = cascade_project(i + 1, world, nrm);
            if (lpn.z > 0.0 && lpn.z < 1.0) {
                return vec2<f32>(mix(vis, cascade_filter(i + 1, lpn, world, nrm, phase), t), 1.0);
            }
            return vec2<f32>(vis, 1.0);
        }
        return vec2<f32>(vis, 1.0 - t);
    }
    return vec2<f32>(1.0, 0.0);
}

// The same, with the kernel turned as `phase` says.
fn sun_shadow_turned(world: vec3<f32>, nrm: vec3<f32>, phase: vec2<f32>) -> f32 {
    let count = i32(clamp(cascades.info.x, 0.0, 4.0));
    for (var i = whole_from(); i < 4; i++) {
        if (i >= count) { break; }
        let lp = cascade_project(i, world, nrm);
        if (lp.z <= 0.0 || lp.z >= 1.0) { continue; }
        let uv = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
        let edge = cascade_edge(uv);
        if (edge >= 1.0 - CASCADE_BORDER) { continue; }

        let vis = cascade_filter(i, lp, world, nrm, phase);
        let t = smoothstep(CASCADE_FADE, 1.0 - CASCADE_BORDER, edge);
        if (t <= 0.0) { return vis; }
        if (i + 1 < count) {
            let lpn = cascade_project(i + 1, world, nrm);
            if (lpn.z > 0.0 && lpn.z < 1.0) {
                return mix(vis, cascade_filter(i + 1, lpn, world, nrm, phase), t);
            }
            return vis;
        }
        // Past the last cascade: fade to lit instead of a hard stop.
        return mix(vis, 1.0, t);
    }
    return 1.0;
}
