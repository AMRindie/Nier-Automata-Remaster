// The light probes, as the lit pass reads them (ddgi.rs). Prepended:
// frame.wgsl, ddgi_common.wgsl.

@group(0) @binding(11) var<uniform> ddgi_grids: DdgiGrids;
@group(0) @binding(12) var ddgi_irr: texture_2d<f32>;
@group(0) @binding(13) var ddgi_dist: texture_2d<f32>;
@group(0) @binding(14) var ddgi_sampler: sampler;

// The light other than the sun's (the sky's and every bounce's) that the
// probes say reaches a surface at `p` facing `n`, seen from `v` (towards the
// eye), and how much of the surface's ambient light it is to replace (w: 0
// where there are no probes, or the grid doesn't reach).
fn ddgi_ambient(p: vec3<f32>, n: vec3<f32>, v: vec3<f32>) -> vec4<f32> {
    if ddgi_grids.all[0].params.z < 0.5 {
        return vec4<f32>(0.0);
    }
    return ddgi_light(ddgi_grids, ddgi_irr, ddgi_dist, ddgi_sampler, p, n, v);
}
