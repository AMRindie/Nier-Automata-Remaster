// Where a skinned draw's vertices stand this frame, written out so that an
// acceleration structure can be built of them (rt.rs, `World`): what
// `vs_skinned` in model.wgsl does to a position, for the vertices of the
// draw's vertex group that the draw's indices name. (A group is a whole
// body and a draw one part of it: bending all of the group for each of its
// draws was a million or two vertices a frame for two hundred thousand
// triangles.)

struct Job {
    // Where the draw's bones start in `bone_rows`, how many vertices, and
    // from which.
    first_row: u32,
    count: u32,
    first: u32,
    pad1: u32,
};

// A vertex is fifteen floats, its position the first three; a skin is the
// four bones' slots, a byte each, then their weights, a byte each.
@group(0) @binding(0) var<storage, read> vertices: array<f32>;
@group(0) @binding(1) var<storage, read> skins: array<u32>;
@group(0) @binding(2) var<storage, read> bone_rows: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read_write> bent: array<vec4<f32>>;
@group(0) @binding(4) var<uniform> job: Job;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= job.count {
        return;
    }
    let i = job.first + id.x;
    let p = vec4<f32>(vertices[i * 16u], vertices[i * 16u + 1u], vertices[i * 16u + 2u], 1.0);
    let slots = skins[i * 2u];
    let weights = skins[i * 2u + 1u];
    var r0 = vec4<f32>(0.0);
    var r1 = vec4<f32>(0.0);
    var r2 = vec4<f32>(0.0);
    for (var k = 0u; k < 4u; k++) {
        let at = job.first_row + ((slots >> (8u * k)) & 0xffu) * 3u;
        let weight = f32((weights >> (8u * k)) & 0xffu) / 255.0;
        r0 += bone_rows[at] * weight;
        r1 += bone_rows[at + 1u] * weight;
        r2 += bone_rows[at + 2u] * weight;
    }
    bent[i] = vec4<f32>(dot(p, r0), dot(p, r1), dot(p, r2), 1.0);
}
