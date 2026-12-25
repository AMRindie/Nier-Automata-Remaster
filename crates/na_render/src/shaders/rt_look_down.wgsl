// A grid of rays sent straight down into the scene: how far each goes
// before it hits something, or -1. See rt.rs: this is the check that
// acceleration structures built from our models can be traced into.

enable wgpu_ray_query;

struct View {
    // Where the first ray starts; a step across and a step along the grid;
    // the way the rays go (xyz) and how far they look (w).
    corner: vec4<f32>,
    across: vec4<f32>,
    along: vec4<f32>,
    down: vec4<f32>,
    size: vec4<u32>,
};
@group(0) @binding(0) var scene: acceleration_structure;
@group(0) @binding(1) var<uniform> view: View;
@group(0) @binding(2) var<storage, read_write> distances: array<f32>;

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= view.size.x || id.y >= view.size.y {
        return;
    }
    let origin = view.corner.xyz + view.across.xyz * (f32(id.x) + 0.5) + view.along.xyz * (f32(id.y) + 0.5);
    var query: ray_query;
    rayQueryInitialize(&query, scene, RayDesc(0u, 0xffu, 0.0, view.down.w, origin, view.down.xyz));
    while rayQueryProceed(&query) {}
    let hit = rayQueryGetCommittedIntersection(&query);
    distances[id.y * view.size.x + id.x] = select(-1.0, hit.t, hit.kind != RAY_QUERY_INTERSECTION_NONE);
}
