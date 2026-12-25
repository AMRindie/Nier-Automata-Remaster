// Light probes (ddgi.rs): what the probing of the light and the lit pass
// share. Up to four grids of probes about the viewer (the finest nearest,
// each next one coarser and reaching further, their slots one after the
// other), each probe holding the light that reaches it from every way
// (irradiance, an octahedral map of 6x6 texels and a border; in alpha, how
// sure the probe is yet: a probe new to its place counts for little) and
// how far its rays went each way (mean distance and mean squared distance,
// 14x14 and a border), in two atlases.
//
// The grid scrolls with the viewer by whole cells: a probe's slot in the
// atlases is its world cell modulo the grid, so that a probe that stays in
// the grid keeps its slot and what it has learnt.
//
// A probe stands where it moved to out of what it was in (ddgi_update.wgsl,
// `relocate`): its corner's offset, in the first two texels of its
// distances' square (zw of the first, z of the second).

struct DdgiGrid {
    // The world cell the grid starts at (xyz), and how far apart probes
    // are (w, m).
    base: vec4<f32>,
    // How many probes each way (xyz), and how many rays each sends (w).
    counts: vec4<f32>,
    // x: how much of what a probe knew it keeps a frame (hysteresis), y:
    // how strongly what is lit throws light about, z: 1 once the probes have been
    // updated at least once, w: how far a ray goes (m).
    params: vec4<f32>,
    // x: the grid's first slot in the atlases, y: how many cells from the
    // eye it begins to fade out sideways, z: up or down; w (of the first
    // grid only): how many grids there are.
    extra: vec4<f32>,
    // Where the eye is (xyz): the grid fades by how far a place is from it.
    eye: vec4<f32>,
};

// The finest grid first, the coarsest last.
struct DdgiGrids {
    all: array<DdgiGrid, 4>,
};

// How many of `all` are in use.
fn ddgi_count(gs: DdgiGrids) -> i32 {
    return clamp(i32(gs.all[0].extra.w), 1, 4);
}

const DDGI_IRR: i32 = 6;
const DDGI_DIST: i32 = 14;

fn ddgi_sign(v: vec2<f32>) -> vec2<f32> {
    return select(vec2<f32>(-1.0), vec2<f32>(1.0), v >= vec2<f32>(0.0));
}

// A direction to a point of the octahedral square [-1, 1]^2, and back.
fn ddgi_oct(n: vec3<f32>) -> vec2<f32> {
    let p = n.xy / (abs(n.x) + abs(n.y) + abs(n.z));
    return select(p, (1.0 - abs(p.yx)) * ddgi_sign(p), n.z < 0.0);
}

fn ddgi_unoct(e: vec2<f32>) -> vec3<f32> {
    var v = vec3<f32>(e, 1.0 - abs(e.x) - abs(e.y));
    if v.z < 0.0 {
        v = vec3<f32>((1.0 - abs(v.yx)) * ddgi_sign(v.xy), v.z);
    }
    return normalize(v);
}

// The slot of the probe at grid cell `local` (0 to counts - 1 from the
// grid's start): its world cell modulo the grid.
fn ddgi_slot(g: DdgiGrid, local: vec3<i32>) -> i32 {
    let n = vec3<i32>(g.counts.xyz);
    let world = vec3<i32>(g.base.xyz) + local;
    let s = ((world % n) + n) % n;
    return i32(g.extra.x) + s.x + s.z * n.x + s.y * n.x * n.z;
}

// Where a slot's square of `side` texels (and a border) starts in an atlas.
fn ddgi_corner(g: DdgiGrid, slot: i32, side: i32) -> vec2<i32> {
    let across = i32(g.counts.x * g.counts.z);
    return vec2<i32>(slot % across, slot / across) * (side + 2);
}

// How far the slot's probe stands from its cell's corner, as the distances'
// atlas `dist` holds it.
fn ddgi_offset(g: DdgiGrid, dist: texture_2d<f32>, slot: i32) -> vec3<f32> {
    let corner = ddgi_corner(g, slot, DDGI_DIST);
    let a = textureLoad(dist, corner, 0);
    let b = textureLoad(dist, corner + vec2<i32>(1, 0), 0);
    return vec3<f32>(a.z, a.w, b.z);
}

// How much of the light grid `g` gives at `p` (by how far it is from the
// eye, in cells): 1 near, 0 short of its last probes. (By the grid's own
// corner, which jumps a cell at a time as the eye moves, the band where one
// grid's light goes over into the next jumped with it, and showed.)
fn ddgi_fade(g: DdgiGrid, p: vec3<f32>) -> f32 {
    let off = abs(p - g.eye.xyz) / g.base.w;
    let ends = g.counts.xyz * 0.5 - 1.5;
    return (1.0 - smoothstep(g.extra.y, ends.x, max(off.x, off.z))) * (1.0 - smoothstep(g.extra.z, ends.y, off.y));
}

// Where direction `n` falls in a slot's square, in the atlas's texture
// coordinates.
fn ddgi_uv(g: DdgiGrid, slot: i32, side: i32, n: vec3<f32>, size: vec2<f32>) -> vec2<f32> {
    let corner = vec2<f32>(ddgi_corner(g, slot, side));
    return (corner + 1.0 + (ddgi_oct(n) * 0.5 + 0.5) * f32(side)) / size;
}

// The light (irradiance, rgb) reaching a surface at `p` facing `n`, and how
// far the grid holds it (w: 1 inside, falling to 0 at its edge), from the
// eight probes about it, each weighted by how near it is, whether the surface
// faces it, and whether it can see the surface (Chebyshev, from its
// distances). `to_eye` moves the point a little off the surface.
fn ddgi_irradiance(g: DdgiGrid, irr: texture_2d<f32>, dist: texture_2d<f32>, samp: sampler, p: vec3<f32>, n: vec3<f32>, to_eye: vec3<f32>) -> vec4<f32> {
    let spacing = g.base.w;
    let start = g.base.xyz * spacing;
    let counts = vec3<i32>(g.counts.xyz);
    let biased = p + (n * 0.2 + to_eye * 0.8) * (0.3 * spacing);
    let local = (biased - start) / spacing;
    let fade = ddgi_fade(g, biased);
    if fade <= 0.0 {
        return vec4<f32>(0.0);
    }
    let base = vec3<i32>(floor(local));
    let alpha = clamp(local - vec3<f32>(base), vec3<f32>(0.0), vec3<f32>(1.0));
    let irr_size = vec2<f32>(textureDimensions(irr));
    let dist_size = vec2<f32>(textureDimensions(dist));
    var sum = vec3<f32>(0.0);
    var weight = 0.0;
    // The same, but not counting how sure each probe is: what the sure
    // ones make of it is how far the grid holds the light here.
    var whole = 0.0;
    for (var i = 0; i < 8; i++) {
        let offset = vec3<i32>(i & 1, (i >> 1) & 1, (i >> 2) & 1);
        let cell = base + offset;
        if any(cell < vec3<i32>(0)) || any(cell >= counts) {
            continue;
        }
        let slot = ddgi_slot(g, cell);
        let probe = start + vec3<f32>(cell) * spacing + ddgi_offset(g, dist, slot);
        let to_probe = probe - p;
        let way = normalize(to_probe);
        let tri = select(1.0 - alpha, alpha, offset == vec3<i32>(1));
        // Facing: a probe behind the surface counts for little.
        let facing = (dot(way, n) + 1.0) * 0.5;
        var w = facing * facing + 0.2;
        // Visibility: can the probe see as far as the point?
        let from_probe = biased - probe;
        let r = length(from_probe);
        let m = textureSampleLevel(dist, samp, ddgi_uv(g, slot, DDGI_DIST, from_probe / max(r, 1e-4), dist_size), 0.0).xy;
        if r > m.x {
            let variance = abs(m.y - m.x * m.x);
            let d = r - m.x;
            let chebyshev = variance / (variance + d * d);
            w *= max(chebyshev * chebyshev * chebyshev, 0.05);
        }
        // A probe that is both behind the surface and can hardly see it is
        // as good as none (RTXGI's crush): weighed by the square root of its
        // weight, such a probe on the far side of a ceiling, in the sun on
        // the roof, lit the ceiling from below as if the roof were glass
        // (a leak seen 2026-10-20). The probes' nearness comes last.
        w = max(w, 1e-6);
        let crush = 0.2;
        if w < crush {
            w *= w * w / (crush * crush);
        }
        w *= tri.x * tri.y * tri.z;
        let light = textureSampleLevel(irr, samp, ddgi_uv(g, slot, DDGI_IRR, n, irr_size), 0.0);
        whole += w;
        w *= light.a;
        sum += w * light.rgb;
        weight += w;
    }
    if weight <= 1e-8 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(sum / weight, fade * clamp(weight / max(whole, 1e-8), 0.0, 1.0));
}

// The light the probes say reaches a surface at `p` facing `n`: the finest
// grid's where it reaches and is sure, going over into each coarser one's,
// and how much of the surface's light it is to be (w: 0 beyond them all).
fn ddgi_light(gs: DdgiGrids, irr: texture_2d<f32>, dist: texture_2d<f32>, samp: sampler, p: vec3<f32>, n: vec3<f32>, to_eye: vec3<f32>) -> vec4<f32> {
    var sum = vec3<f32>(0.0);
    // How much of the light is still to be had from coarser grids.
    var left = 1.0;
    let count = ddgi_count(gs);
    for (var i = 0; i < 4; i++) {
        // (What is left once the finer grids hold 95% of it is the
        // coarser grids' to give: a lookup in each was most of the cost.)
        if i >= count || left <= 0.05 {
            break;
        }
        let here = ddgi_irradiance(gs.all[i], irr, dist, samp, p, n, to_eye);
        sum += here.rgb * here.w * left;
        left *= 1.0 - here.w;
    }
    let w = 1.0 - left;
    if w <= 0.0 {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(sum / w, w);
}
