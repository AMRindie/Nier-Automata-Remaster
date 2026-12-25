// MIN-DEPTH PYRAMID, level N → N+1. See shadow_pyramid_top.wgsl for the why.
//
// Source and destination are SINGLE-MIP, SINGLE-LAYER views of the same
// texture. That is not incidental: a texture cannot be bound as sampled and as
// write-storage over the SAME subresource, so the chain only validates because
// each step reads one mip and writes the next. Binding the whole pyramid as
// sampled here would conflict with the level being written.

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var dst: texture_storage_2d<r32float, write>;

struct Params {
    // x = source width, y = source height, zw unused.
    dims: vec4<u32>,
};
@group(0) @binding(2) var<uniform> p: Params;

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dw = max(p.dims.x >> 1u, 1u);
    let dh = max(p.dims.y >> 1u, 1u);
    if (gid.x >= dw || gid.y >= dh) {
        return;
    }
    let base = gid.xy * 2u;
    let last = vec2<u32>(p.dims.x - 1u, p.dims.y - 1u);
    var m = 1.0;
    for (var dy = 0u; dy < 2u; dy++) {
        for (var dx = 0u; dx < 2u; dx++) {
            let c = min(base + vec2<u32>(dx, dy), last);
            m = min(m, textureLoad(src, vec2<i32>(c), 0).r);
        }
    }
    textureStore(dst, vec2<i32>(gid.xy), vec4<f32>(m, 0.0, 0.0, 0.0));
}
