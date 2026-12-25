// Stands in for rt_reflect.wgsl in the lit pass's pipelines that send no
// rays: nothing is met, and what a surface mirrors stays as it was.
fn traced_reflection(p: vec3<f32>, way: vec3<f32>, reach: f32, seed: u32) -> vec4<f32> {
    return vec4<f32>(0.0);
}
