// The scenery from the sun, for bounced sunlight (bounce.rs): each texel's
// colour (albedo, linear), its surface's facing, and its depth.
//
// The colour is the material's as model.wgsl works it out, layers and
// all, but no lighting: the sun's light is multiplied in when it is
// gathered, so a change of the sun's colour needs no new map.

struct Caster {
    light_vp: mat4x4<f32>,
};
@group(0) @binding(0) var<uniform> caster: Caster;

// As `Material` in model.wgsl.
struct Material {
    albedo_color: vec4<f32>,
    pbr: vec4<f32>,
    tile: vec4<f32>,
    flags: vec4<f32>,
    present: vec4<f32>,
    layers: vec4<f32>,
    layer_tile: vec4<f32>,
    layer_gloss: vec4<f32>,
    layer_metal: vec4<f32>,
    detail: vec4<f32>,
};
@group(1) @binding(0) var<uniform> material: Material;
@group(1) @binding(1) var albedo_map: texture_2d<f32>;
@group(1) @binding(4) var material_sampler: sampler;
@group(1) @binding(5) var albedo_map2: texture_2d<f32>;
@group(1) @binding(6) var albedo_map3: texture_2d<f32>;

struct VsIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv0: vec2<f32>,
    @location(4) uv1: vec2<f32>,
    @location(5) color: vec4<f32>,
    @location(6) m0: vec4<f32>,
    @location(7) m1: vec4<f32>,
    @location(8) m2: vec4<f32>,
    @location(9) m3: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv0: vec2<f32>,
    @location(1) uv1: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) normal: vec3<f32>,
    // The way to the sun (the map's uniform is the vertex stage's alone).
    @location(4) to_sun: vec3<f32>,
};

@vertex
fn vs_main(v: VsIn) -> VsOut {
    let model = mat4x4<f32>(v.m0, v.m1, v.m2, v.m3);
    var position = v.position;
    // A leaf stored as a point (`Plt01`): spread to face the sun, roughly.
    if abs(v.tangent.w) > 2.0 {
        position += v.tangent.xyz * vec3<f32>(1.0, 1.0, 0.0) / max(length(model[0].xyz), 1e-4);
    }
    var o: VsOut;
    o.clip = caster.light_vp * (model * vec4<f32>(position, 1.0));
    o.uv0 = v.uv0;
    o.uv1 = v.uv1;
    o.color = v.color;
    o.normal = (model * vec4<f32>(v.normal, 0.0)).xyz;
    o.to_sun = -normalize(vec3<f32>(caster.light_vp[0][2], caster.light_vp[1][2], caster.light_vp[2][2]));
    return o;
}

struct MapOut {
    @location(0) albedo: vec4<f32>,
    @location(1) normal: vec4<f32>,
};

@fragment
fn fs_main(in: VsOut, @builtin(front_facing) front: bool) -> MapOut {
    var albedo = textureSample(albedo_map, material_sampler, in.uv0 * material.tile.xy);
    let layer_count = u32(material.layers.x + 0.5);
    if layer_count < 2u && albedo.a < material.flags.x {
        discard;
    }
    if layer_count > 1u {
        let soft = material.layers.y;
        let a2 = textureSample(albedo_map2, material_sampler, in.uv1 * material.layer_tile.xy);
        var w2 = 0.0;
        if material.layers.z > 0.5 {
            let h1 = select(albedo.a, 0.0, material.layers.w > 0.5);
            w2 = clamp((in.color.r - h1) / soft, 0.0, 1.0) * a2.a;
        } else {
            w2 = clamp((in.color.r - albedo.a) / soft, 0.0, 1.0);
        }
        var blended = mix(albedo.rgb, a2.rgb, w2);
        if layer_count > 2u {
            let a3 = textureSample(albedo_map3, material_sampler, in.uv1 * material.layer_tile.zw);
            let w3 = clamp((in.color.g - a2.a) / soft, 0.0, 1.0);
            blended = mix(blended, a3.rgb, w3);
        }
        albedo = vec4<f32>(blended, 1.0);
    }
    var base = albedo.rgb;
    if material.albedo_color.w > 1.5 {
        base *= material.albedo_color.rgb;
    } else if material.albedo_color.w > 0.5 {
        base = material.albedo_color.rgb;
    }
    // Its facing towards the sun: the side the sun meets.
    var n = normalize(in.normal);
    if dot(n, in.to_sun) < 0.0 {
        n = -n;
    }
    // A plant's leaves let much of the light through rather than throw it
    // back: less of it bounces.
    let plant = material.tile.w != 0.0;
    var out: MapOut;
    out.albedo = vec4<f32>(base * select(1.0, 0.6, plant), 1.0);
    out.normal = vec4<f32>(n, 1.0);
    return out;
}
