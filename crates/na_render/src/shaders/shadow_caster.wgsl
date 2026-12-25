// Depth-only draw of the scene into one shadow cascade. Alpha-tested
// materials discard on albedo alpha so foliage casts leaf shadows, not
// card-shaped ones.

struct Caster {
    light_vp: mat4x4<f32>,
};
@group(0) @binding(0) var<uniform> caster: Caster;

struct Material {
    albedo_color: vec4<f32>,
    pbr: vec4<f32>,
    tile: vec4<f32>,
    flags: vec4<f32>,
    present: vec4<f32>,
};
@group(1) @binding(0) var<uniform> material: Material;
@group(1) @binding(1) var albedo_map: texture_2d<f32>;
@group(1) @binding(4) var material_sampler: sampler;

struct VsIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv0: vec2<f32>,
    @location(5) color: vec4<f32>,
    @location(6) m0: vec4<f32>,
    @location(7) m1: vec4<f32>,
    @location(8) m2: vec4<f32>,
    @location(9) m3: vec4<f32>,
    // The instance's plant sway, as in model.wgsl: all zero for what
    // doesn't sway.
    @location(10) sway0: vec4<f32>,
    @location(11) sway1: vec4<f32>,
    @location(12) sway2: vec4<f32>,
    @location(13) bend: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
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

// A plant's shadow moves with the plant, as the game's does (its
// `shadowcast_vs_*` shaders have their plant variants too): a leaf that
// swayed in and out of a shadow that stood still would flicker.
fn caster_out(v: VsIn, sink: f32) -> VsOut {
    let model = mat4x4<f32>(v.m0, v.m1, v.m2, v.m3);
    var position = v.position;
    // The light is the one looking: its right and up are the first two
    // rows of its (orthographic) matrix, and the way to it their cross.
    let right = normalize(vec3<f32>(caster.light_vp[0][0], caster.light_vp[1][0], caster.light_vp[2][0]));
    let up = normalize(vec3<f32>(caster.light_vp[0][1], caster.light_vp[1][1], caster.light_vp[2][1]));
    if abs(v.tangent.w) > 2.0 {
        // Spread out to face the light, as the game's shadow pass has them.
        position += card_corner(v.tangent.xyz, right, up, model);
    }
    let world = model * vec4<f32>(position, 1.0);
    var o: VsOut;
    let placed = model * vec4<f32>(swayed(position, v.normal, v.color, world.xyz, v.sway0, v.sway1, v.sway2), 1.0) + vec4<f32>(bent(position, v.bend), 0.0);
    o.clip = caster.light_vp * (placed - vec4<f32>(cross(right, up) * sink, 0.0));
    o.uv = v.uv0;
    return o;
}

@vertex
fn vs_main(v: VsIn) -> VsOut {
    return caster_out(v, 0.0);
}

// How far the game's `SHADOW` proxies are sunk away from the sun, in
// metres (`PROXY_SINK` in shadow.rs): a rough hull about a model's own
// surfaces, which cast for themselves, shades none of them; a lid an artist
// laid metres over a place shades it as the game's does.
const PROXY_SINK: f32 = 1.5;

@vertex
fn vs_sunk(v: VsIn) -> VsOut {
    return caster_out(v, PROXY_SINK);
}

// Skinned casters: see `vs_skinned` in model.wgsl.
struct SkinIn {
    @location(0) position: vec3<f32>,
    @location(3) uv0: vec2<f32>,
    @location(6) slots: vec4<u32>,
    @location(7) weights: vec4<f32>,
    // Where the draw's bones start (and where they did in the frame before).
    @location(8) first_rows: vec2<u32>,
};
@group(2) @binding(0) var<storage, read> bone_rows: array<vec4<f32>>;

fn bone_row(v: SkinIn, row: u32) -> vec4<f32> {
    let at = vec4<u32>(v.first_rows.x) + v.slots * 3u + vec4<u32>(row);
    return bone_rows[at.x] * v.weights.x + bone_rows[at.y] * v.weights.y + bone_rows[at.z] * v.weights.z + bone_rows[at.w] * v.weights.w;
}

@vertex
fn vs_skinned(v: SkinIn) -> VsOut {
    let p = vec4<f32>(v.position, 1.0);
    let world = vec3<f32>(dot(p, bone_row(v, 0u)), dot(p, bone_row(v, 1u)), dot(p, bone_row(v, 2u)));
    var o: VsOut;
    o.clip = caster.light_vp * vec4<f32>(world, 1.0);
    o.uv = v.uv0;
    return o;
}

@fragment
fn fs_alpha_test(in: VsOut) {
    // Where the material is cut: `flags.x`, as in model.wgsl.
    if textureSample(albedo_map, material_sampler, in.uv * material.tile.xy).a < material.flags.x {
        discard;
    }
}

// The nearest map's second layer (shadow.rs, `peel`): what lies under the
// first thing the sun meets, a few centimetres below it at least. The first
// layer is read where this fragment falls (the two are as wide), and what is
// no further from the sun than it is left out.
@group(3) @binding(0) var peel_first: texture_depth_2d;
// How far below the first layer, in the map's depth: about seven
// centimetres in the nearest map's box (some 1660 m deep), more than its
// depth bias and a surface's own slope across a texel.
const PEEL_GAP: f32 = 4e-5;

fn under_first(at: vec4<f32>) -> bool {
    return at.z > textureLoad(peel_first, vec2<i32>(at.xy), 0) + PEEL_GAP;
}

@fragment
fn fs_peel(in: VsOut) {
    if !under_first(in.clip) {
        discard;
    }
}

@fragment
fn fs_peel_alpha(in: VsOut) {
    if !under_first(in.clip) || textureSample(albedo_map, material_sampler, in.uv * material.tile.xy).a < material.flags.x {
        discard;
    }
}
