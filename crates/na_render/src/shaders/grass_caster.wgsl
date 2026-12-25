// Grass grown on the GPU, into a shadow cascade. Prepended:
// grass_blades.wgsl.
//
// The same blades the camera sees, in the same wind, turned to face the
// light and no narrower than the map can hold: a blade thinner than a texel
// would cast a shadow of sparkle.

struct Caster {
    light_vp: mat4x4<f32>,
};
@group(0) @binding(0) var<uniform> caster: Caster;

@vertex
fn vs_main(v: PatchIn) -> @builtin(position) vec4<f32> {
    // The light's box is as wide as two over its matrix's first row is
    // long; the light looks along its third.
    let wide = 2.0 / length(vec3<f32>(caster.light_vp[0][0], caster.light_vp[1][0], caster.light_vp[2][0]));
    let along = normalize(vec3<f32>(caster.light_vp[0][2], caster.light_vp[1][2], caster.light_vp[2][2]));
    let b = blade(v, along, 1.5 * wide / growing.screen.y);
    if b.gone {
        return vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return caster.light_vp * vec4<f32>(b.position, 1.0);
}
