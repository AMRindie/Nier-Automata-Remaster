// What rt_rays.wgsl gives, on a device that traces no rays: nothing is in
// the way of anything.

fn ray_sun(here: vec3<f32>, normal: vec3<f32>, phase: vec2<f32>, rays: i32) -> f32 {
    return 1.0;
}

fn ray_near(here: vec3<f32>, normal: vec3<f32>, phase: vec2<f32>, rays: i32) -> f32 {
    return 1.0;
}

fn rays_clear_at(c: vec2<i32>) -> f32 {
    return 1.0;
}

fn ray_lamp(k: i32, s: Surface, start: vec4<f32>, j: i32) -> f32 {
    return 1.0;
}
