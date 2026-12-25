// Light probes, brought up to date each frame (ddgi.rs). Prepended: the
// ray-query enable, frame.wgsl, atmosphere.wgsl (the frame's bind group is
// group 0: its uniform, lamps and cube maps); appended: ddgi_common.wgsl.
//
// `trace`: every probe sends its rays (spread evenly over the sphere,
// turned another way each frame) into the ray world. A ray that meets
// nothing brings the sky's light from its way: the place's cube maps', as
// the game has them, or our sky's. What a ray meets is lit by the sun (if a
// second ray reaches it), by the lamps of the place, and by the probes'
// own light where it is (sky and bounces both: so light bounces again, and
// again, a frame at a time), and throws back its colour's share of that.
// `blend_irradiance` and `blend_distance` fold each probe's rays into its
// squares of the atlases, keeping most of what was there (a probe new to
// its place keeps the average of what it has had); `settle` notes which
// world cell each slot now holds, and for how many frames it has.
// `relocate`, between them, moves a probe new to its place out of what it
// stands in. Each pass goes over the nearest grid's slots and then one
// coarser grid's (`tracing.debug.z`: its first), the coarser in turn.

struct Trace {
    // Turns the evenly spread rays another way each frame.
    rotation: mat4x4<f32>,
    // The way to the sun (xyz), and whether there is one (w).
    sun: vec4<f32>,
    // The sun's light (rgb, the frame's units); w: the ray flags that leave
    // out what the sun's shadows leave out (shadow.rs's RAY_CULL).
    sun_light: vec4<f32>,
    // The grass map's corner (xy: world x and z), its cells' width (z) and
    // how many a side (w; 0: none).
    grass: vec4<f32>,
    // x: 1 to write `notes` for the report (ddgi.rs's `ask_report`); y: the
    // frame's number, for the dice; z: the first slot of the coarser grid
    // updated this frame.
    debug: vec4<f32>,
};

@group(1) @binding(0) var<uniform> grids: DdgiGrids;
@group(1) @binding(1) var<uniform> tracing: Trace;
@group(1) @binding(2) var ray_world: acceleration_structure;
@group(1) @binding(3) var ray_bent: acceleration_structure;
@group(1) @binding(4) var<storage, read> still_colours: array<vec4<f32>>;
@group(1) @binding(5) var<storage, read> bent_colours: array<vec4<f32>>;
@group(1) @binding(6) var<storage, read_write> rays: array<vec4<f32>>;
@group(1) @binding(7) var prev_irr: texture_2d<f32>;
@group(1) @binding(8) var prev_dist: texture_2d<f32>;
@group(1) @binding(9) var probe_sampler: sampler;
@group(1) @binding(10) var next_irr: texture_storage_2d<rgba16float, write>;
@group(1) @binding(11) var next_dist: texture_storage_2d<rgba16float, write>;
@group(1) @binding(12) var<storage, read_write> state: array<vec4<i32>>;
// Every triangle's own colour (four bytes, each the square root of a
// channel) and the way it faces in its model's space (four signed bytes; 0
// for unknown), two words a triangle; a still geometry's colour says where
// its triangles' begin.
@group(1) @binding(13) var<storage, read> tri_colours: array<u32>;

// Where the grass's patches stand (ddgi.rs): each cell's blades' colour
// (rgb) and the height the patch stands at (w, very low for none).
@group(1) @binding(14) var<storage, read> grass_map: array<vec4<f32>>;
// For the report, each ray of the near grid that met something lit: its
// colour (rgb) and the sun's share on it (w: its cosine where the sun
// reached it, 0 where something was in the way, -1 facing away; 10 more
// for a ray going down, 60 degrees or less off straight).
@group(1) @binding(15) var<storage, read_write> notes: array<vec4<f32>>;
// What each geometry of the still world is beside its colour (rt.rs
// `still_surfaces`): z, how much its colour is multiplied by to be the
// light it gives off (what glows).
@group(1) @binding(16) var<storage, read> hit_surfaces: array<vec4<u32>>;

fn hit_emission(geometry: u32) -> f32 {
    if geometry >= arrayLength(&hit_surfaces) {
        return 0.0;
    }
    return bitcast<f32>(hit_surfaces[geometry].z);
}
// How far each slot's probe stands from its cell's corner (xyz), moved out
// of what it was in (`relocate`): after every slot's cell and age in
// `state`, as bits.
fn moved_of(slot: u32) -> vec3<f32> {
    return bitcast<vec4<f32>>(state[arrayLength(&state) / 2u + slot]).xyz;
}

fn set_moved(slot: u32, moved: vec3<f32>) {
    state[arrayLength(&state) / 2u + slot] = bitcast<vec4<i32>>(vec4<f32>(moved, 0.0));
}

// The slot the `i`th of this frame's updates is of: the nearest grid's, then
// the coarser grid's whose turn it is.
fn updated_slot(i: u32) -> u32 {
    let g = grids.all[0];
    let per = u32(g.counts.x * g.counts.y * g.counts.z);
    return select(i, i - per + u32(tracing.debug.z), i >= per);
}

// Where the slot's probe stands: its cell's corner, and as far as it has
// moved from there (none, for a probe new to its place).
fn probe_at(slot: u32) -> vec3<f32> {
    let grid = grid_of(slot);
    let corner = vec3<f32>(slot_cells(grid, slot)[1]) * grid.base.w;
    return corner + select(moved_of(slot), vec3<f32>(0.0), probe_age(slot) == 0);
}

// The colour of ground facing up at `p` that is `colour` bare: the grass's,
// mostly, where a patch of it stands there (the blades aren't in the ray
// world; from above they are most of what is seen).
fn under_grass(p: vec3<f32>, colour: vec3<f32>) -> vec3<f32> {
    let side = i32(tracing.grass.w);
    if side == 0 {
        return colour;
    }
    let c = vec2<i32>(floor((p.xz - tracing.grass.xy) / tracing.grass.z));
    if any(c < vec2<i32>(0)) || any(c >= vec2<i32>(side)) {
        return colour;
    }
    let cell = grass_map[c.y * side + c.x];
    if abs(p.y - cell.w) > 1.5 {
        return colour;
    }
    return mix(colour, cell.rgb, 0.85);
}

// The colour a ray takes on where it meets triangle `primitive` of a
// geometry whose colour is `c`, and whether the geometry is solid (its back
// its inside).
fn met_colour(c: vec4<f32>, primitive: u32) -> vec4<f32> {
    let bits = bitcast<u32>(c.w);
    let solid = f32(bits & 1u);
    let first = bits >> 1u;
    if first == 0u {
        return vec4<f32>(c.rgb, solid);
    }
    let packed = unpack4x8unorm(tri_colours[first - 1u + primitive * 2u]).rgb;
    return vec4<f32>(packed * packed, solid);
}

fn ddgi_hash(x: u32) -> u32 {
    var h = x * 747796405u + 2891336453u;
    h = ((h >> ((h >> 28u) + 4u)) ^ h) * 277803737u;
    return (h >> 22u) ^ h;
}

// Whether a ray (`seed`) is stopped by triangle `primitive` of a cut-out
// geometry whose colour is `c`, where on it `bary` says: by its mask
// (ray_cut.wgsl), or where it has none, by the dice, as likely as the
// triangle is leaf and not hole. (What isn't a cut-out never asks: it is
// opaque.)
// The lamps' light on what a ray met at `p` (facing `n`), the strongest of
// them shadowed by a ray towards each (`strongest_lights`): the game's lamps
// cast no shadows, and their light went through walls into the probes.
fn traced_lamp_light(p: vec3<f32>, n: vec3<f32>, seed: u32) -> vec3<f32> {
    let all = lamp_light(p, n);
    let lights = strongest_lights(p, n);
    if lights.all <= 0.0 {
        return all;
    }
    let origin = p + n * 0.05;
    var lost = vec3<f32>(0.0);
    for (var j = 0; j < LIGHT_RAYS; j++) {
        let k = lights.which[j];
        if k < 0 {
            continue;
        }
        let to = light_place(k) - origin;
        let far = length(to);
        let stop = light_ray_stop(far);
        if stop <= 0.05 {
            continue;
        }
        var query: ray_query;
        rayQueryInitialize(&query, ray_world, RayDesc(4u | u32(tracing.sun_light.w), RAY_CASTS, 0.0, stop, origin, to / far));
        while rayQueryProceed(&query) {
            let candidate = rayQueryGetCandidateIntersection(&query);
            if candidate.kind == RAY_QUERY_INTERSECTION_TRIANGLE && stopped_by(still_colours[candidate.instance_custom_data + candidate.geometry_index], candidate.primitive_index, candidate.barycentrics, seed ^ 0x85ebca6bu) {
                rayQueryConfirmIntersection(&query);
            }
        }
        if rayQueryGetCommittedIntersection(&query).kind != RAY_QUERY_INTERSECTION_NONE {
            lost += light_on(k, p, n);
        }
    }
    return max(all - lost, vec3<f32>(0.0));
}

fn stopped_by(c: vec4<f32>, primitive: u32, bary: vec2<f32>, seed: u32) -> bool {
    let said = cut_says(c, primitive, bary);
    if said >= 0 {
        return said == 1;
    }
    let first = bitcast<u32>(c.w) >> 1u;
    if first == 0u {
        return true;
    }
    let coverage = unpack4x8unorm(tri_colours[first - 1u + primitive * 2u]).w;
    return f32(ddgi_hash(seed ^ (primitive * 2654435761u)) & 0xffffu) / 65535.0 < coverage;
}

// The way triangle `primitive` of a geometry whose colour is `c` faces, in
// the world (`to_world`: its placement); 0 where that isn't known.
fn met_way(c: vec4<f32>, primitive: u32, to_world: mat4x3<f32>) -> vec3<f32> {
    let first = bitcast<u32>(c.w) >> 1u;
    if first == 0u {
        return vec3<f32>(0.0);
    }
    let packed = tri_colours[first - 1u + primitive * 2u + 1u];
    if packed == 0u {
        return vec3<f32>(0.0);
    }
    let way = (to_world * vec4<f32>(unpack4x8snorm(packed).xyz, 0.0)).xyz;
    return way * inverseSqrt(max(dot(way, way), 1e-12));
}

const MAX_RAYS: u32 = 192u;

// The sky's light coming from `way` (radiance): what the place's cube maps
// show that way, a little blurred, where the frame has them; otherwise the
// light the surroundings are measured or reckoned to give from that side.
// `find_cubes` first.
fn sky_radiance(way: vec3<f32>) -> vec3<f32> {
    if frame.ambient_on.z > 0.0 {
        return cube_light(way, 2.0) * frame.ambient_on.z / PI;
    }
    return ambient_light(way) / PI;
}

// The light, other than the sun's, on a surface at `p` facing `n`: the
// probes', where there are any yet and as far as they reach, and the
// frame's ambient light beyond.
fn hit_ambient(p: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let given = ambient_light(n);
    if grids.all[0].params.z < 0.5 {
        return given;
    }
    let probed = ddgi_light(grids, prev_irr, prev_dist, probe_sampler, p, n, n);
    return mix(given, probed.rgb, probed.w);
}

// The grid a slot is of.
fn grid_of(slot: u32) -> DdgiGrid {
    let g = grids.all[0];
    let per = u32(g.counts.x * g.counts.y * g.counts.z);
    return grids.all[min(slot / per, u32(ddgi_count(grids)) - 1u)];
}

// The slot's grid cell (from the grid's start) and world cell.
fn slot_cells(grid: DdgiGrid, slot: u32) -> array<vec3<i32>, 2> {
    let n = vec3<i32>(grid.counts.xyz);
    let own = i32(slot) - i32(grid.extra.x);
    let s = vec3<i32>(own % n.x, own / (n.x * n.z), (own / n.x) % n.z);
    let base = vec3<i32>(grid.base.xyz);
    let local = (((s - base) % n) + n) % n;
    return array<vec3<i32>, 2>(local, base + local);
}

// Ray `i` of `count`, spread evenly over the sphere and turned.
fn ray_way(i: u32, count: u32) -> vec3<f32> {
    let t = (f32(i) + 0.5) / f32(count);
    let z = 1.0 - 2.0 * t;
    let r = sqrt(max(1.0 - z * z, 0.0));
    let a = f32(i) * 2.3999632;
    return normalize((tracing.rotation * vec4<f32>(r * cos(a), r * sin(a), z, 0.0)).xyz);
}

// The light that comes back along a ray from `origin` going `way`, no
// further than `reach` (rgb, radiance), and how far it went (w; for what
// is met from inside, a fifth of that, negative: such a ray says nothing
// of the light, only that something is close that way). `seed`: the ray's own dice. `note`:
// where to note what it met for the report, or none (0xffffffff).
// `find_cubes` first.
fn shade_ray(origin: vec3<f32>, way: vec3<f32>, reach: f32, seed: u32, note: u32) -> vec4<f32> {
    var query: ray_query;
    rayQueryInitialize(&query, ray_world, RayDesc(0u, 0xffu, 0.02, reach, origin, way));
    while rayQueryProceed(&query) {
        let candidate = rayQueryGetCandidateIntersection(&query);
        if candidate.kind == RAY_QUERY_INTERSECTION_TRIANGLE && stopped_by(still_colours[candidate.instance_custom_data + candidate.geometry_index], candidate.primitive_index, candidate.barycentrics, seed) {
            rayQueryConfirmIntersection(&query);
        }
    }
    let hit = rayQueryGetCommittedIntersection(&query);
    var t = reach;
    var colour = vec3<f32>(0.0);
    // What its colour is times to be the light it gives off (what glows).
    var glow = 0.0;
    var met = false;
    // The game's models wind the other way from what the ray tracer calls
    // a front: a front face as it calls it is the game's back. A thin
    // surface has no inside.
    var inside = false;
    // The way what was met faces, where it is known.
    var facing = vec3<f32>(0.0);
    if hit.kind != RAY_QUERY_INTERSECTION_NONE {
        t = hit.t;
        let entry = still_colours[hit.instance_custom_data + hit.geometry_index];
        glow = hit_emission(hit.instance_custom_data + hit.geometry_index);
        let c = met_colour(entry, hit.primitive_index);
        facing = met_way(entry, hit.primitive_index, hit.object_to_world);
        colour = c.rgb;
        met = true;
        inside = hit.front_face && c.w > 0.5;
    }
    var other: ray_query;
    rayQueryInitialize(&other, ray_bent, RayDesc(0u, 0xffu, 0.02, t, origin, way));
    while rayQueryProceed(&other) {}
    let bent = rayQueryGetCommittedIntersection(&other);
    if bent.kind != RAY_QUERY_INTERSECTION_NONE {
        t = bent.t;
        let c = met_colour(bent_colours[bent.instance_custom_data + bent.geometry_index], bent.primitive_index);
        facing = vec3<f32>(0.0);
        colour = c.rgb;
        glow = 0.0;
        met = true;
        inside = bent.front_face && c.w > 0.5;
    }
    if !met {
        return vec4<f32>(sky_radiance(way), reach);
    }
    // The inside of something: taken to be close by (so that a probe in a
    // wall doesn't see through it), and no measure of the light (RTXGI
    // leaves such rays out of a probe's light too). Many of the game's
    // meshes aren't closed: a ruined wall with no back, met from behind,
    // isn't dark; and a pixel whose rays all started inside something (a
    // branch where it goes into a wall) came out black every frame.
    if inside {
        return vec4<f32>(0.0, 0.0, 0.0, -max(t * 0.2, 1e-3));
    }
    let p = origin + way * t;
    // Its surface facing as its triangle does, towards the ray's start (a
    // thin one is seen from either side); or, where that isn't known, taken
    // to face it.
    var n = -way;
    if dot(facing, facing) > 0.5 {
        n = select(-facing, facing, dot(facing, way) < 0.0);
    }
    if n.y > 0.4 {
        colour = under_grass(p, colour);
    }
    var light = traced_lamp_light(p, n, seed) + hit_ambient(p, n);
    var sun_share = -1.0;
    var blocker = -1.0;
    if tracing.sun.w > 0.5 {
        let to_sun = normalize(tracing.sun.xyz);
        let cos_sun = dot(n, to_sun);
        if cos_sun > 0.0 {
            sun_share = 0.0;
            var shadow: ray_query;
            rayQueryInitialize(&shadow, ray_world, RayDesc(4u | u32(tracing.sun_light.w), RAY_CASTS, 0.0, 2000.0, p + n * (0.02 + 0.002 * t) - way * 0.02, to_sun));
            while rayQueryProceed(&shadow) {
                let candidate = rayQueryGetCandidateIntersection(&shadow);
                if candidate.kind == RAY_QUERY_INTERSECTION_TRIANGLE && stopped_by(still_colours[candidate.instance_custom_data + candidate.geometry_index], candidate.primitive_index, candidate.barycentrics, seed ^ 0x9e3779b9u) {
                    rayQueryConfirmIntersection(&shadow);
                }
            }
            let blocked = rayQueryGetCommittedIntersection(&shadow);
            if blocked.kind != RAY_QUERY_INTERSECTION_NONE {
                blocker = blocked.t;
            }
            if blocked.kind == RAY_QUERY_INTERSECTION_NONE {
                sun_share = cos_sun;
                light += tracing.sun_light.rgb * cos_sun;
            }
        }
    }
    // Thrown back as strongly as asked; never all of it, or more, since
    // light that comes back to where it was would grow without end. The
    // colour keeps its hue: it is scaled no further than its strongest
    // channel can go.
    let strongest = max(colour.r, max(colour.g, colour.b));
    let thrown = colour * min(grids.all[0].params.y, 0.9 / max(strongest, 1e-4));
    if note != 0xffffffffu && tracing.debug.x > 0.5 && note < arrayLength(&notes) {
        notes[note] = vec4<f32>(colour.rg, blocker, sun_share + select(0.0, 10.0, way.y < -0.5));
    }
    // (And what glows gives its light off whole: a lamp's shade, a screen,
    // a machine's eyes light the probes about them, 2026-11-15.)
    return vec4<f32>(thrown / PI * light + colour * glow, t);
}

@compute @workgroup_size(64)
fn trace(@builtin(global_invocation_id) id: vec3<u32>) {
    let ray = id.x;
    let slot = updated_slot(id.y);
    let grid = grid_of(slot);
    let count = u32(grid.counts.w);
    if ray >= count {
        return;
    }
    let probe = probe_at(slot);
    find_cubes(probe);
    let seed = ddgi_hash(slot * MAX_RAYS + ray + u32(tracing.debug.y) * 7919u);
    let at = slot * MAX_RAYS + ray;
    rays[at] = shade_ray(probe, ray_way(ray, count), grid.params.w, seed, at);
}

// ---- Ray-traced global illumination, a pixel at a time -------------------
//
// After Schied et al. 2017 (spatiotemporal variance-guided filtering), in
// little. `screen_trace`, at half the picture's size: each pixel (the
// top-left one of each 2x2 block of the picture's) rebuilds its place and
// the plane of its surface from the depth, sends one ray over the half of
// the world it faces (cosine-weighted, by a low-discrepancy sequence that
// goes on from frame to frame, started at another place for each pixel),
// and takes pi times the light that comes back as this frame's light. It
// keeps what the same place had the frame before, found by the frame
// before's view and read from the four pixels about it that hold the same
// surface; for how many frames it has kept it, up to 32, a new frame
// counting as one of them; and the mean light and mean squared light, for
// how much a pixel's light still varies. `screen_filter`, three times, a
// step of 1, 2 and 4 pixels: averages each pixel with the 5x5 about it
// that lie on the same surface (by distance and plane) and, as far as it
// still varies, whose light is like its own. The lit pass takes the last
// as its light in the shade.

@compute @workgroup_size(8, 8)
fn screen_trace(@builtin(global_invocation_id) id: vec3<u32>) {
    let half = textureDimensions(kept);
    if id.x >= half.x || id.y >= half.y {
        return;
    }
    let full = vec2<i32>(textureDimensions(screen_depth));
    let size = vec2<f32>(full);
    let number = u32(screen.params.x);
    let coord = screen_pixel(id.xy, full);
    let depth = textureLoad(screen_depth, coord, 0);
    if depth <= 0.0 {
        textureStore(keeping, id.xy, vec4<f32>(0.0, 0.0, 0.0, SCREEN_NONE));
        textureStore(keeping_moments, id.xy, vec4<f32>(0.0));
        textureStore(planes_out, id.xy, vec4<f32>(0.0));
        return;
    }
    let here = screen_world(coord, depth, size);
    let normal = screen_normal(coord, depth, here, size);
    let far = distance(here, frame.camera_pos.xyz);
    find_cubes(here);
    // The pixel's own place in an R2 sequence (Roberts 2018), going on a
    // step each frame: rays that over a few frames cover the half world
    // evenly, where dice clump.
    let seed = ddgi_hash(id.x * 1973u + id.y * 9277u);
    let start = vec2<f32>(f32(seed & 0xffffu), f32(ddgi_hash(seed) & 0xffffu)) / 65535.0;
    let other = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(1.0, 0.0, 0.0), abs(normal.y) > 0.9);
    let side_a = normalize(cross(other, normal));
    let side_b = cross(normal, side_a);
    let origin = here + normal * (0.02 + 0.002 * far);
    // The probes' light here: what a ray that met something from inside
    // takes instead (such a ray says nothing of the light), and what a
    // pixel with nothing kept starts from. (Leaving such a pixel as it was,
    // or empty for the lit pass to fill from the probes, made blocks that
    // flickered and light that trailed behind a turning camera, 2026-10-20.)
    let probed = ddgi_light(grids, prev_irr, prev_dist, probe_sampler, here, normal, normalize(frame.camera_pos.xyz - here));
    let prior = mix(ambient_light(normal), probed.rgb, probed.w);
    // The pixel's rays this frame (as many as the quality says), each the
    // next step of its sequence.
    let count = u32(clamp(screen.path.z, 1.0, 8.0));
    var light = vec3<f32>(0.0);
    for (var k = 0u; k < count; k++) {
        let step = (number % 4096u) * count + k;
        let u = fract(start + f32(step) * vec2<f32>(0.7548777, 0.5698403));
        let turn = u.x * 6.2831853;
        let out = sqrt(u.y);
        let way = normalize((side_a * cos(turn) + side_b * sin(turn)) * out + normal * sqrt(max(1.0 - u.y, 0.0)));
        let met = shade_ray(origin, way, grids.all[1].params.w, ddgi_hash(seed ^ (step * 0x5bd1e995u)), 0xffffffffu);
        // A ray that met the inside of something says nothing of the
        // light, but that something is close that way: dark where it is
        // within a couple of metres (the foot of a rock, where it sinks into
        // the ground), the probes' light further off.
        light += select(prior * clamp(-met.w * 5.0 / 2.0, 0.0, 1.0), met.rgb * PI, met.w >= 0.0);
    }
    keep_light(id.xy, here, normal, far, light / f32(count), prior);
}

// The interior texel (0 to side - 1) a texel of a square with its border
// (0 to side + 1) stands for: the border repeats the opposite edge, as the
// octahedral map folds.
fn interior(texel: vec2<i32>, side: i32) -> vec2<i32> {
    var c = texel;
    let last = side + 1;
    if (c.x == 0 || c.x == last) && (c.y == 0 || c.y == last) {
        c = vec2<i32>(select(1, side, c.x == 0), select(1, side, c.y == 0));
    } else if c.y == 0 {
        c = vec2<i32>(last - c.x, 1);
    } else if c.y == last {
        c = vec2<i32>(last - c.x, side);
    } else if c.x == 0 {
        c = vec2<i32>(1, last - c.y);
    } else if c.x == last {
        c = vec2<i32>(side, last - c.y);
    }
    return c - 1;
}

// For how many frames a slot's probe has been brought up to date where it
// is now: 0 if it is new to it (the slot held another world cell, or none).
fn probe_age(slot: u32) -> i32 {
    let held = state[slot];
    let cells = slot_cells(grid_of(slot), slot);
    return select(held.w, 0, held.w <= 0 || any(held.xyz != cells[1]));
}

// How much of what a probe knew it keeps this frame: the grid's share once
// it has been where it is a while; before that, as much as makes its light
// the plain average of the frames it has had (a probe that came into the
// grid as the viewer moved is right after a few frames, not after dozens,
// and never shows the light of the place its slot held before).
fn kept_share(grid: DdgiGrid, age: i32) -> f32 {
    return min(grid.params.x, f32(age) / f32(age + 1));
}

// How many frames a probe new to its place takes to count in full.
const SURE_FRAMES: f32 = 12.0;

// A probe's rays and their ways, read once by the workgroup that blends
// it (every texel of its squares goes over all of them).
var<workgroup> probe_rays: array<vec4<f32>, 192>;
var<workgroup> probe_ways: array<vec4<f32>, 192>;

// Every thread of the workgroup calls this, `threads` of them, `index`
// each: they share out the reading.
fn load_probe(slot: u32, index: u32, threads: u32) {
    let count = u32(grid_of(slot).counts.w);
    for (var i = index; i < count; i += threads) {
        probe_rays[i] = rays[slot * MAX_RAYS + i];
        probe_ways[i] = vec4<f32>(ray_way(i, count), 0.0);
    }
    workgroupBarrier();
}

fn blend(slot: u32, texel: vec2<i32>, side: i32, sharpness: f32, distance: bool) -> vec4<f32> {
    let t = interior(texel, side);
    let way = ddgi_unoct(((vec2<f32>(t) + 0.5) / f32(side)) * 2.0 - 1.0);
    let grid = grid_of(slot);
    let count = u32(grid.counts.w);
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var i = 0u; i < MAX_RAYS; i++) {
        if i >= count {
            break;
        }
        var w = dot(way, probe_ways[i].xyz);
        if w <= 0.0 {
            continue;
        }
        let r = probe_rays[i];
        if distance {
            w = pow(w, sharpness);
            let d = min(abs(r.w), grid.base.w * 1.5);
            sum += vec4<f32>(d, d * d, 0.0, 0.0) * w;
        } else {
            // What met something from inside brings no light: a probe in a
            // wall or under the ground is dark as far as it is in it, and
            // darkens what is about the foot of the wall. (Leaving such rays
            // out lit it from what it saw through the open side; leaving such
            // probes out, 2026-11-02, gave the foot of everything the light
            // of the open further off, and it glowed.)
            if r.w >= 0.0 {
                sum += vec4<f32>(r.rgb, 0.0) * w;
            }
        }
        total += w;
    }
    return sum / max(total, 1e-4);
}

@compute @workgroup_size(8, 8)
fn blend_irradiance(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_id) local: vec3<u32>, @builtin(local_invocation_index) index: u32) {
    let slot = updated_slot(group.x);
    load_probe(slot, index, 64u);
    let texel = vec2<i32>(local.xy);
    let grid = grid_of(slot);
    let at = ddgi_corner(grid, i32(slot), DDGI_IRR) + texel;
    // The rays' light weighted by how square it falls is the mean light
    // that way; the light falling on a surface (irradiance) is pi times it.
    var value = blend(slot, texel, DDGI_IRR, 1.0, false) * PI;
    let age = probe_age(slot);
    value = mix(value, textureLoad(prev_irr, at, 0), kept_share(grid, age));
    // (Alpha: how sure it is, for the lit pass to weigh it by.)
    textureStore(next_irr, at, vec4<f32>(value.rgb, min(f32(age + 1) / SURE_FRAMES, 1.0)));
}

@compute @workgroup_size(16, 16)
fn blend_distance(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_id) local: vec3<u32>, @builtin(local_invocation_index) index: u32) {
    let slot = updated_slot(group.x);
    load_probe(slot, index, 256u);
    let texel = vec2<i32>(local.xy);
    let grid = grid_of(slot);
    let at = ddgi_corner(grid, i32(slot), DDGI_DIST) + texel;
    var value = blend(slot, texel, DDGI_DIST, 50.0, true);
    value = mix(value, textureLoad(prev_dist, at, 0), kept_share(grid, probe_age(slot)));
    // Where the probe stands, for the lit pass (`ddgi_offset` in
    // ddgi_common.wgsl), in two corner texels' spare channels.
    let moved = moved_of(slot);
    var spare = vec2<f32>(0.0, 1.0);
    if texel.x == 0 && texel.y == 0 {
        spare = moved.xy;
    } else if texel.x == 1 && texel.y == 0 {
        spare = vec2<f32>(moved.z, 1.0);
    }
    textureStore(next_dist, at, vec4<f32>(value.xy, spare));
}

// For how many updates a probe new to its place may still move: after that
// it stays, since what it has learnt is of where it stands (and its rays,
// turned another way each frame, would have it wander).
const RELOCATE_FRAMES: i32 = 16;

// Moves a probe new to its place out of what it stands in, after RTXGI
// (Majercik et al. 2021): a probe a quarter of whose rays met the inside of
// something is inside it, and goes out past the nearest such face; one too
// near a surface goes the way its rays went furthest, if that is away from
// the surface; one far from everything goes back towards its corner. Never
// further than 0.45 of a cell from it on any axis.
@compute @workgroup_size(64)
fn relocate(@builtin(global_invocation_id) id: vec3<u32>) {
    let g = grids.all[0];
    if id.x >= u32(g.counts.x * g.counts.y * g.counts.z) * 2u {
        return;
    }
    let slot = updated_slot(id.x);
    let grid = grid_of(slot);
    let age = probe_age(slot);
    var offset = select(moved_of(slot), vec3<f32>(0.0), age == 0);
    if age >= RELOCATE_FRAMES {
        return;
    }
    let count = u32(grid.counts.w);
    let spacing = grid.base.w;
    var inside = 0u;
    var back = vec4<f32>(0.0, 0.0, 0.0, 1e30);
    var front = vec4<f32>(0.0, 0.0, 0.0, 1e30);
    var furthest = vec4<f32>(0.0);
    for (var i = 0u; i < MAX_RAYS; i++) {
        if i >= count {
            break;
        }
        let r = rays[slot * MAX_RAYS + i];
        let way = ray_way(i, count);
        if r.w < 0.0 {
            inside += 1u;
            // (Stored a fifth as far: see `shade_ray`.)
            let d = -r.w * 5.0;
            if d < back.w {
                back = vec4<f32>(way, d);
            }
        } else {
            if r.w < front.w {
                front = vec4<f32>(way, r.w);
            }
            if r.w > furthest.w {
                furthest = vec4<f32>(way, r.w);
            }
        }
    }
    let nearest = spacing * 0.2;
    var moved = offset;
    if f32(inside) > 0.25 * f32(count) {
        moved = offset + back.xyz * (back.w + nearest * 0.5);
    } else if front.w < nearest {
        if dot(front.xyz, furthest.xyz) <= 0.0 {
            moved = offset + furthest.xyz * min(furthest.w, nearest);
        }
    } else if front.w > nearest + length(offset) && dot(offset, offset) > 0.0 {
        moved = offset - normalize(offset) * min(front.w - nearest, length(offset));
    }
    if all(abs(moved) <= vec3<f32>(spacing * 0.45)) {
        offset = moved;
    }
    set_moved(slot, offset);
}

@compute @workgroup_size(64)
fn settle(@builtin(global_invocation_id) id: vec3<u32>) {
    let g = grids.all[0];
    let n = u32(g.counts.x * g.counts.y * g.counts.z) * 2u;
    if id.x >= n {
        return;
    }
    let slot = updated_slot(id.x);
    state[slot] = vec4<i32>(slot_cells(grid_of(slot), slot)[1], min(probe_age(slot) + 1, 1000000));
}
