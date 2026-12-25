// Whether a ray stopped by a cut-out (a leaf, a fence's wire) met it or a
// hole in it, by the cut-out's mask (model.rs, `cut_mask`). Appended where
// rays are sent at cut-outs; the module declares `tri_colours` (the ray
// world's words: triangles' colours, uvs and masks).
//
// `entry`: the geometry's entry in the ray world's colour table (for a
// cut-out, x and y hold where its triangles' uvs and its mask begin, plus
// one, as bits); `primitive`, `bary`: the triangle met and where on it.
// 1: something was met; 0: a hole; -1: there is no mask to say.
//
// (Also here, for every shader that sends rays: the cull mask of rays
// towards the sun, which pass what the game keeps out of its shadows: rt.rs
// `CASTS`.)
const RAY_CASTS: u32 = 0x01u;

fn cut_says(entry: vec4<f32>, primitive: u32, bary: vec2<f32>) -> i32 {
    let uvs = bitcast<u32>(entry.x);
    let mask = bitcast<u32>(entry.y);
    if uvs == 0u || mask == 0u {
        return -1;
    }
    let at = uvs - 1u + primitive * 3u;
    let a = unpack2x16float(tri_colours[at]);
    let b = unpack2x16float(tri_colours[at + 1u]);
    let c = unpack2x16float(tri_colours[at + 2u]);
    let uv = a * (1.0 - bary.x - bary.y) + b * bary.x + c * bary.y;
    let header = tri_colours[mask - 1u];
    let size = vec2<u32>(header & 0xffffu, header >> 16u);
    if size.x == 0u || size.y == 0u {
        return -1;
    }
    let texel = min(vec2<u32>(fract(uv) * vec2<f32>(size)), size - 1u);
    let bit = texel.y * size.x + texel.x;
    return i32((tri_colours[mask + bit / 32u] >> (bit % 32u)) & 1u);
}
