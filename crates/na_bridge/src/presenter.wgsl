// The presenter: one of the game's frames over the whole of its window
// (presenter.rs). Pixel for pixel when the sizes match; nearest otherwise.

@group(0) @binding(0) var frame: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let size = vec2<f32>(textureDimensions(frame));
    // The window's size is the frame's but for a moment after a resize.
    let texel = min(vec2<i32>(at.xy), vec2<i32>(size) - 1);
    return vec4<f32>(textureLoad(frame, texel, 0).rgb, 1.0);
}
