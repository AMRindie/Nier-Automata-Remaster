// The grass as rays meet it (grass.rs, `GrassRays`): the blades about the
// eye, grown as they are drawn (grass_blades.wgsl, prepended, group 1 the
// turf's), each one triangle, foot to tip, written out for a bottom level of
// the ray world built anew each frame. Fewer blades than are drawn, each as
// much wider as makes up for those left out.

struct RayJob {
    // The first of this turf's patches in `ray_patches`, how many, and how
    // many blades of each.
    first: u32,
    patches: u32,
    blades: u32,
    // The first blade of this job's in `ray_blades` (three vertices each),
    // and how many there is room for in all (`clear_for_rays`).
    out: u32,
    total: u32,
    // How much wider each blade is made.
    widen: f32,
    unused0: u32,
    unused1: u32,
};

@group(0) @binding(0) var<storage, read> ray_patches: array<mat4x4<f32>>;
@group(0) @binding(1) var<storage, read_write> ray_blades: array<vec4<f32>>;
@group(0) @binding(2) var<uniform> job: RayJob;

@compute @workgroup_size(64)
fn grow_for_rays(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= job.patches * job.blades {
        return;
    }
    let m = ray_patches[job.first + i / job.blades];
    let base = (i % job.blades) * 7u;
    let up = vec3<f32>(0.0, 1.0, 0.0);
    // A blade's foot (its first two vertices) and its tip (its seventh).
    let left = blade(PatchIn(base, m[0], m[1], m[2], m[3]), up, 0.0);
    let right = blade(PatchIn(base + 1u, m[0], m[1], m[2], m[3]), up, 0.0);
    let tip = blade(PatchIn(base + 6u, m[0], m[1], m[2], m[3]), up, 0.0);
    let at = (job.out + i) * 3u;
    if left.gone {
        // Thinned out: nothing a ray can meet.
        ray_blades[at] = vec4<f32>(left.position, 1.0);
        ray_blades[at + 1u] = vec4<f32>(left.position, 1.0);
        ray_blades[at + 2u] = vec4<f32>(left.position, 1.0);
        return;
    }
    let middle = (left.position + right.position) * 0.5;
    ray_blades[at] = vec4<f32>(middle + (left.position - middle) * job.widen, 1.0);
    ray_blades[at + 1u] = vec4<f32>(middle + (right.position - middle) * job.widen, 1.0);
    ray_blades[at + 2u] = vec4<f32>(tip.position, 1.0);
}

// What is left of the room after this frame's blades: nothing (triangles of
// no size, which no ray meets).
@compute @workgroup_size(64)
fn clear_for_rays(@builtin(global_invocation_id) id: vec3<u32>) {
    let blade = job.out + id.x;
    if blade >= job.total {
        return;
    }
    for (var k = 0u; k < 3u; k++) {
        ray_blades[blade * 3u + k] = vec4<f32>(0.0, -1.0e6, 0.0, 1.0);
    }
}
