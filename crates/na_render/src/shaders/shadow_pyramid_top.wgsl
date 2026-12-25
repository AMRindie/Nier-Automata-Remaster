// MIN-DEPTH PYRAMID, level 0: reduce one shadow map's depth 4× into the
// pyramid's top level.
//
// The soft shadows (shadow_common.wgsl, "soft shadows") go over the texels
// about a point and work out what of the sun's disc each one hides. Where
// nothing about stands high enough over the point to hide any of it (most of
// a sunlit field), that is a waste of a few dozen reads; the pyramid says so
// in four: the highest thing within a square is the min over it, which is
// what a level of a min-reduction holds. It is only ever a bound, never an
// answer: what hides what is worked out from the map's own texels.
//
// For the maps that have a map of what is posed beside them (the
// characters', which those maps leave out), that is taken in too: a figure
// is something high about the point.
//
// Starts at 4× because the filter never skips by less than its own reach of
// a few texels. R32Float and not a depth format because depth textures can't
// be bound as storage.

@group(0) @binding(0) var src: texture_depth_2d_array;
@group(0) @binding(1) var dst: texture_storage_2d<r32float, write>;

struct Params {
    // x = source width, y = source height, z = cascade layer, w = 1 to take
    // in the characters' map of that layer.
    dims: vec4<u32>,
};
@group(0) @binding(2) var<uniform> p: Params;
@group(0) @binding(3) var chars: texture_depth_2d_array;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dw = max(p.dims.x >> 2u, 1u);
    let dh = max(p.dims.y >> 2u, 1u);
    if (gid.x >= dw || gid.y >= dh) {
        return;
    }
    let base = gid.xy * 4u;
    let last = vec2<u32>(p.dims.x - 1u, p.dims.y - 1u);
    let layer = i32(p.dims.z);
    var m = 1.0;
    for (var dy = 0u; dy < 4u; dy++) {
        for (var dx = 0u; dx < 4u; dx++) {
            let c = min(base + vec2<u32>(dx, dy), last);
            m = min(m, textureLoad(src, vec2<i32>(c), layer, 0));
        }
    }
    if (p.dims.w == 1u) {
        // The same square of the characters' map, whatever its size.
        let size = textureDimensions(chars).xy;
        let from_c = base * size / p.dims.xy;
        let to_c = min(((base + 4u) * size + p.dims.xy - 1u) / p.dims.xy, size);
        for (var y = from_c.y; y < to_c.y; y++) {
            for (var x = from_c.x; x < to_c.x; x++) {
                m = min(m, textureLoad(chars, vec2<i32>(vec2<u32>(x, y)), layer, 0));
            }
        }
    }
    textureStore(dst, vec2<i32>(gid.xy), vec4<f32>(m, 0.0, 0.0, 0.0));
}
