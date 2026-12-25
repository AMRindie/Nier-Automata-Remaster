// Fog with the sun in it: haze that thickens with distance, and the shafts
// of light the sun makes where something stands between it and the haze.
// Prepended: frame.wgsl, atmosphere.wgsl, shadow_common.wgsl.
//
// Two passes. `fs_march` walks from the eye to whatever each pixel shows (or
// out to the sky), at half the picture's size, and at every step asks the
// shadow maps whether the sun reaches the air there: lit air scatters the
// sun towards the eye, air in a shadow only the sky. What comes out is the
// light the air adds along the way and how much of what lies behind still
// comes through. `fs_blend` lays that over the picture, each pixel taking
// the answers of the half-size pixels around it that are about as far away.
//
// The air's own colour is what the distance fog had before it (the sky along
// the same ray, held just above the horizon: fog is the sky seen edge-on),
// so that where no shadow falls the far fog meets the sky as it did.

struct Fog {
    // x: how much of the light a metre of air at the eye's height takes
    // (1/m), y: the height over which the air thins to 37% (m), z: steps,
    // w: how many times as strong the sun's shafts are as `shaft` says.
    air: vec4<f32>,
    // x: how far the walk goes (m), y: the share of the air's light left in
    // a shadow, z: how much the sun scatters forwards (Henyey-Greenstein's
    // g), w: how far below the eye the ground is taken to be (m).
    more: vec4<f32>,
    // The air's own colour where the sun reaches it (rgb), if w is 1; the
    // sky's along the ray otherwise.
    tint: vec4<f32>,
    // If w is 1, how much of a surface is fog by its distance alone, as the
    // game has it: none up to x metres, then rising by y a metre, to the
    // power z. Otherwise the air takes `air.x` of the light a metre.
    curve: vec4<f32>,
    // For a fog that is handed on instead of laid over our own picture: x
    // is what its light is multiplied by (the units of whoever takes it),
    // and left of pixel y there is none (their picture is their own there).
    // z: how many times thicker the fog is than its curve or `air.x` says.
    // w: 1 if the fog's colour and amount are multiplied by `fog_cube`'s
    // along each ray.
    out: vec4<f32>,
    // The sun's shafts: what a metre of sunlit air adds to the picture seen
    // across the light (rgb), if w is 1; a share of the sun's own light
    // otherwise. Unless the game's own are given (`game.y`).
    shaft: vec4<f32>,
    // x: 1 for the classic fog (by distance alone, at full size, in
    // `fs_blend`; the walk only for the shafts). y: how many of the game's
    // shaft stretches there are (0: none given, `shaft` instead). z: what
    // depth is multiplied by to look up the amount of shaft air, if w is 1
    // (`amounts`); as much everywhere otherwise.
    game: vec4<f32>,
    // The game's lean of the shafts towards the sun: x / |y - z cos|^1.5.
    lobe: vec4<f32>,
    // xyz: the way the camera looks (depth is distance along it). w: where
    // the game's last shaft stretch ends, by depth.
    forward: vec4<f32>,
    // The game's shaft stretches: from depth x to depth y...
    stretch: array<vec4<f32>, 4>,
    // ...what a metre of depth of sunlit air adds there (rgb)...
    stretch_light: array<vec4<f32>, 4>,
    // ...and how much shaft air there is by depth: sixteen amounts, the
    // k-th at (k / 15)^2 of the way to where `game.z` puts 1.
    amounts: array<vec4<f32>, 4>,
};
@group(1) @binding(0) var<uniform> fog: Fog;
@group(1) @binding(1) var scene_depth: texture_depth_2d;
@group(1) @binding(2) var fog_light: texture_2d<f32>;
@group(1) @binding(3) var fog_far: texture_2d<f32>;
// The fog's colour by the way one looks (rgb), and how much of the fog there
// is that way (a): the game's own, where it has been read.
@group(1) @binding(4) var fog_cube: texture_cube<f32>;
@group(1) @binding(5) var fog_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

// Where the picture's pixel `coord` is from the eye, `depth` deep: the way
// there (xyz) and how far (w); a sky pixel is as far as anything gets.
const SKY_FAR: f32 = 1e9;
// How far from the eye the sun's shafts are worked out, in metres (the
// game's own: two stretches, to 30 m and to 300 m).
const SHAFT_REACH: f32 = 300.0;
// Without anyone's measure of the shafts: the share of the sun's light a
// metre of lit air sends on, seen across the light.
const SHAFT_OF_SUN: f32 = 0.0004;
fn ray_at(coord: vec2<i32>, depth: f32, size: vec2<f32>) -> vec4<f32> {
    let uv = (vec2<f32>(coord) + 0.5) / size;
    let h = frame.inv_view_rot * vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, max(depth, 1e-6), 1.0);
    let to = h.xyz / h.w;
    let far = length(to);
    return vec4<f32>(to / max(far, 1e-6), select(far, SKY_FAR, depth <= 0.0));
}

// Whether the sun reaches a point of the air: the first cascade that holds
// it, one tap (the map's own two-by-two average). Lit beyond the last.
fn air_sun(world: vec3<f32>) -> f32 {
    let count = i32(clamp(cascades.info.x, 0.0, 4.0));
    for (var i = whole_from(); i < 4; i++) {
        if i >= count {
            break;
        }
        let lp = cascades.c[i].light_vp * vec4<f32>(world, 1.0);
        if lp.z <= 0.0 || lp.z >= 1.0 {
            continue;
        }
        let uv = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
        if max(abs(uv.x - 0.5), abs(uv.y - 0.5)) * 2.0 >= 0.97 {
            continue;
        }
        return textureSampleCompareLevel(shadow_tex, shadow_samp, uv, i, lp.z);
    }
    return 1.0;
}

// The fog's own colour along `way` (rgb) and how much of the fog there is
// that way (a), where the sun reaches it.
fn fog_glow(way: vec3<f32>) -> vec4<f32> {
    // The sky along the ray, held above the horizon; or the game's colour.
    var glow = atmosphere(normalize(vec3<f32>(way.x, max(way.y, 0.02), way.z)), normalize(frame.sun_dir.xyz));
    if fog.tint.w > 0.5 {
        glow = fog.tint.rgb;
    }
    // The game's fog is of another colour each way, and less of it some
    // ways (upwards) than others: its cube map says.
    var much = 1.0;
    if fog.out.w > 0.5 {
        let by_way = textureSampleLevel(fog_cube, fog_sampler, way, 0.0);
        glow *= by_way.rgb;
        much = by_way.a;
    }
    return vec4<f32>(glow, much);
}

// How much of a surface `far` metres away is fog, by its distance alone:
// the game's curve where it is given, else the air's own density.
fn fog_by_distance(far: f32, much: f32) -> f32 {
    var amount = 0.0;
    if fog.curve.w > 0.5 {
        amount = much * pow(clamp((far - fog.curve.x) * fog.curve.y, 0.0, 1.0), fog.curve.z);
    } else {
        amount = 1.0 - exp(-fog.air.x * far);
    }
    return 1.0 - pow(clamp(1.0 - amount, 0.0, 1.0), fog.out.z);
}

// The game's sunlit shaft air at `depth`: what a metre of depth of it adds,
// seen across the light, summed over the stretches that hold that depth,
// times how much of it there is there.
fn game_shaft_air(depth: f32) -> vec3<f32> {
    let count = i32(fog.game.y);
    var light = vec3<f32>(0.0);
    for (var i = 0; i < 4; i++) {
        if i >= count {
            break;
        }
        if depth >= fog.stretch[i].x && depth < fog.stretch[i].y {
            light += fog.stretch_light[i].rgb;
        }
    }
    if fog.game.w > 0.5 {
        let x = sqrt(clamp(depth * fog.game.z, 0.0, 1.0)) * 15.0;
        let k = u32(min(floor(x), 14.0));
        let next = k + 1u;
        light *= max(mix(fog.amounts[k / 4u][k % 4u], fog.amounts[next / 4u][next % 4u], x - f32(k)), 0.0);
    }
    return light;
}

struct March {
    // The light the air adds (rgb) and the share of what lies behind that
    // comes through (a).
    @location(0) light: vec4<f32>,
    // How far away what the pixel shows is.
    @location(1) far: vec4<f32>,
};

@fragment
fn fs_march(@builtin(position) at: vec4<f32>) -> March {
    let size = vec2<f32>(textureDimensions(scene_depth));
    let coord = min(vec2<i32>(at.xy) * 2, vec2<i32>(size) - 1);
    let ray = ray_at(coord, textureLoad(scene_depth, coord, 0), size);
    var out: March;
    out.far = vec4<f32>(ray.w, 0.0, 0.0, 1.0);
    let steps = i32(clamp(fog.air.z, 0.0, 64.0));
    if steps == 0 {
        // No walk: the classic fog alone, in `fs_blend`.
        out.light = vec4<f32>(0.0, 0.0, 0.0, 1.0);
        return out;
    }
    let classic = fog.game.x > 0.5;
    let from_game = fog.game.y > 0.5;
    // Depth (along the way the camera looks) for each metre along the ray:
    // the game's shafts are laid out by depth.
    let along = max(dot(ray.xyz, normalize(fog.forward.xyz)), 0.05);
    // How far the shafts go along this ray.
    let shaft_end = select(SHAFT_REACH, fog.forward.w / along, from_game);
    // The classic fog walks for the shafts alone, so only as far as they go.
    var reach = min(ray.w, fog.more.x);
    if classic {
        reach = min(ray.w, shaft_end);
    }
    let eye = frame.camera_pos.xyz;
    let sun = normalize(frame.light_dir.xyz);

    // Each pixel of a four-by-four block starts its steps a different way
    // in: the blend averages the block, and its sixteen walks are one walk
    // of sixteen times the steps.
    let cell = vec2<u32>(at.xy) & vec2<u32>(3u);
    var order = array<f32, 16>(0.0, 8.0, 2.0, 10.0, 12.0, 4.0, 14.0, 6.0, 3.0, 11.0, 1.0, 9.0, 15.0, 7.0, 13.0, 5.0);
    let start = (order[cell.y * 4u + cell.x] + 0.5) / 16.0;

    let looked = fog_glow(ray.xyz);
    let glow = looked.rgb;
    let much = looked.a;
    // The sun's, scattered towards the eye: mostly forwards. The game's own
    // lean for the place where it is given (`vledirectional`); else a
    // Henyey-Greenstein lobe that is 1 across the light for no leaning at
    // all, 1 / (1 - g) looking into it.
    let toward = dot(ray.xyz, sun);
    var phase = 0.0;
    var shaft = vec3<f32>(0.0);
    if from_game {
        phase = fog.lobe.x / pow(max(abs(fog.lobe.y - fog.lobe.z * toward), 1e-4), 1.5);
    } else {
        let g = fog.more.z;
        phase = (1.0 - g) * (1.0 - g) / pow(max(1.0 + g * g - 2.0 * g * toward, 1e-4), 1.5);
        shaft = frame.light.rgb * SHAFT_OF_SUN;
        if fog.shaft.w > 0.5 {
            shaft = fog.shaft.rgb;
        }
    }

    // The sun's own scattering is in thin air that hides nothing: it is
    // there right in front of the eye, where the fog itself is still none,
    // and out to where the game's stops and no further.
    let thin = fog.air.w;
    // The sky: the game's fog is of surfaces by their distance, and its sky
    // has none of it (what the game itself draws, sky and all, comes with
    // the game's own fog already). The sun's shafts are in front of it all
    // the same.
    let open = ray.w >= SKY_FAR * 0.5;
    var light = vec3<f32>(0.0);
    var through = 1.0;
    var begun = 0.0;
    var high = 1.0;
    for (var i = 0; i < 64; i++) {
        if i >= steps {
            break;
        }
        // Shorter steps near the eye, where a shaft's edge is seen sharp.
        let part = (f32(i) + 1.0) / f32(steps);
        let to = reach * part * sqrt(part);
        let at_step = mix(begun, to, start);
        let here = eye + ray.xyz * at_step;
        let lit = air_sun(here);
        var kept = 1.0;
        // The air the shafts are in thins with height like any other.
        high = exp(-max(here.y - (eye.y - fog.more.w), 0.0) / fog.air.y);
        if classic || (fog.curve.w > 0.5 && open) {
            kept = 1.0;
        } else if fog.curve.w > 0.5 {
            // As much fog by here as the game has by here.
            let was = much * pow(clamp((begun - fog.curve.x) * fog.curve.y, 0.0, 1.0), fog.curve.z);
            let now = much * pow(clamp((to - fog.curve.x) * fog.curve.y, 0.0, 1.0), fog.curve.z);
            kept = pow(clamp((1.0 - now) / max(1.0 - was, 1e-4), 0.0, 1.0), fog.out.z);
        } else {
            // Thinner higher up; under the ground's level as thick as on it.
            kept = pow(exp(-fog.air.x * high * (to - begun)), fog.out.z);
        }
        var air = vec3<f32>(0.0);
        if from_game {
            air = game_shaft_air(at_step * along) * along;
        } else {
            air = shaft * (1.0 - smoothstep(0.8 * SHAFT_REACH, SHAFT_REACH, 0.5 * (begun + to)));
        }
        light += through * ((1.0 - kept) * glow * mix(fog.more.y, 1.0, lit) + air * (phase * lit * thin * (to - begun)));
        through *= kept;
        begun = to;
    }
    // Past the walk's end (the shadow maps end there too) the fog goes on
    // in the sun as far as the surface: as the game has it, or as thick as
    // the air was at the end.
    if !classic && !open && ray.w > reach {
        var kept = 1.0;
        if fog.curve.w > 0.5 {
            let was = much * pow(clamp((reach - fog.curve.x) * fog.curve.y, 0.0, 1.0), fog.curve.z);
            let now = much * pow(clamp((ray.w - fog.curve.x) * fog.curve.y, 0.0, 1.0), fog.curve.z);
            kept = pow(clamp((1.0 - now) / max(1.0 - was, 1e-4), 0.0, 1.0), fog.out.z);
        } else {
            kept = pow(exp(-fog.air.x * high * (ray.w - reach)), fog.out.z);
        }
        light += through * (1.0 - kept) * glow;
        through *= kept;
    }
    out.light = vec4<f32>(light, through);
    return out;
}

// Laid over the picture as `picture * a + rgb`.
@fragment
fn fs_blend(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    let coord = vec2<i32>(at.xy);
    if at.x < fog.out.y {
        return vec4<f32>(0.0, 0.0, 0.0, 1.0);
    }
    let size = vec2<f32>(textureDimensions(scene_depth));
    let here = ray_at(coord, textureLoad(scene_depth, coord, 0), size).w;
    let last = vec2<i32>(textureDimensions(fog_light)) - 1;
    let half = coord / 2;
    var sum = vec4<f32>(0.0);
    var weight = 0.0;
    for (var dy = -2; dy < 2; dy++) {
        for (var dx = -2; dx < 2; dx++) {
            let c = clamp(half + vec2<i32>(dx, dy), vec2<i32>(0), last);
            let far = textureLoad(fog_far, c, 0).r;
            // About as far away: the air in front of a wall isn't the air
            // in front of the hill behind it.
            let w = 1.0 / (0.03 + abs(min(far, 4000.0) - min(here, 4000.0)) / max(min(here, 4000.0), 1.0));
            sum += w * textureLoad(fog_light, c, 0);
            weight += w;
        }
    }
    var fogged = sum / max(weight, 1e-6);
    // The classic fog (or the fog with no walk at all): by this pixel's
    // distance alone, as the game's shaders work it out, under the shafts.
    if (fog.game.x > 0.5 || fog.air.z < 0.5) && here < SKY_FAR * 0.5 {
        let way = ray_at(coord, textureLoad(scene_depth, coord, 0), size).xyz;
        let looked = fog_glow(way);
        let amount = fog_by_distance(here, looked.a);
        fogged = vec4<f32>(looked.rgb * amount + fogged.rgb, (1.0 - amount) * fogged.a);
    }
    return vec4<f32>(fogged.rgb * fog.out.x, fogged.a);
}
