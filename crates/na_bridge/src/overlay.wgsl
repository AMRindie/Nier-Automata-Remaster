// The phase-1 proof: a small panel drawn by wgpu over the game's frame, with
// a bar that sweeps across it so a live frame is distinguishable from a
// stale one. Everything outside the panel is discarded, leaving the game's
// pixels as they were.

struct Overlay {
    size: vec2<f32>,
    time: f32,
};
@group(0) @binding(0) var<uniform> u: Overlay;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

// The panel's rectangle, in fractions of the frame.
const PANEL_MIN: vec2<f32> = vec2<f32>(0.015, 0.03);
const PANEL_MAX: vec2<f32> = vec2<f32>(0.30, 0.10);

@fragment
fn fs_main(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let uv = p.xy / u.size;
    if any(uv < PANEL_MIN) || any(uv > PANEL_MAX) {
        discard;
    }
    let q = (uv - PANEL_MIN) / (PANEL_MAX - PANEL_MIN);
    let sweep = fract(u.time * 0.25);
    let bar = 1.0 - smoothstep(0.0, 0.03, abs(q.x - sweep));
    let border = max(max(step(q.x, 0.012), step(0.988, q.x)), max(step(q.y, 0.07), step(0.93, q.y)));
    let color = mix(vec3<f32>(0.04, 0.05, 0.07), vec3<f32>(0.95, 0.75, 0.25), clamp(bar + border, 0.0, 1.0));
    return vec4<f32>(color, 0.9);
}
