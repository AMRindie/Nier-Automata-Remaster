// Replaces the game's modelshadernewshadowreceiver.pso (63fb36373c54ba3a):
// the full-screen pass that turns the sun's shadow atlas into the
// screen-space mask every lit material multiplies its sunlight by.
// Output: 1 = lit, 0 = shadowed, in all four channels, like the original.
//
// The original blurs the atlas with the same 17 taps everywhere, so a shadow
// is equally soft at the foot of a wall and ten metres from it, and it
// pushes shadows 20 cm to 1 m off their casters to hide acne. This one is
// percentage-closer soft shadows on the same atlas, with shadows that start
// at their casters on anything facing the sun:
//
//   1. find the casters around this point's place in the atlas
//   2. their distance to the receiver sets the penumbra: tight at contact,
//      wider away from the caster, as a light with real size produces
//   3. filter the atlas over a grid of that size, comparing along the
//      receiver's own plane, which is what lets the bias be small. Where the
//      light only grazes the surface, the sample point is also lifted off it
//      along the normal, or the surface would shadow itself in speckles
//
// The game has no temporal anti-aliasing to hide sampling noise, so nothing
// here is random: the filter is a tent-weighted grid. Its spacing grows with
// the penumbra up to the point where its taps would stop overlapping, and
// past that the grid itself grows, from 3x3 to 7x7. That bounds how wide a
// penumbra can get, in atlas texels, so a larger atlas (the bridge can make
// it 2 to 4 times larger) gives sharper contact as well as finer detail.
//
// Most of the screen is plainly lit or plainly shadowed, and pays for the
// caster search plus at most a 3x3 filter. Only a real penumbra gets the
// larger grids.
//
// It runs in the game's draw call with the game's textures, samplers and
// constant buffers bound, so everything below is declared as the original
// declares it. The atlas holds up to four orthographic cascades in a 2x2
// grid; a cascade whose matrix is all zeros isn't in use.
//
// The game uses three, in order of fineness. The bridge may put a cascade of
// its own in the fourth place, between the game's first and second in size
// (crates/na_bridge/src/shadows.rs). It's recognised by being finer than the
// second, and then it's looked in straight after the first.

cbuffer SceneBuffer : register(b0)
{
    row_major float4x4 g_View;
    row_major float4x4 g_Proj;
    row_major float4x4 g_ViewProjection;
    row_major float4x4 g_ViewInverseMatrix;
};

cbuffer ShadowView_Buffer : register(b10)
{
    float4 g_ShadowFarInv;
    float4 g_DepthOffset;
    float4 g_BokeOffset;
    row_major float4x4 g_ShadowView;
    row_major float4x4 g_ShadowViewProj[4];
};

cbuffer CamParam_HPixel_Buffer : register(b13)
{
    float4 g_CameraParam; // near, far - near, tan(half fov x), tan(half fov y)
    float4 g_CameraVec;
};

SamplerState g_Z_TexSampler : register(s6);
SamplerComparisonState g_Shadow_TexSampler : register(s11); // 1 where the atlas is nearer the light
Texture2D<float4> g_Z_Tex : register(t6);                   // (view depth - near) / (far - near)
Texture2D<float4> g_Shadow_Tex : register(t11);

// Metres of penumbra per metre between caster and receiver. The real sun
// gives 0.009; games read better with it a few times larger.
static const float LIGHT_SIZE = 0.05;
// The filter is a square grid of bilinear comparisons, this many texels
// apart. Each comparison already blends 2x2 texels, so up to 2 apart they
// still overlap and the result has no gaps to band or shimmer.
static const float MIN_SPACING = 1.0;
static const float MAX_SPACING = 2.0;
// Taps each side of the centre: 1 is a 3x3 grid, 3 is 7x7.
static const int MIN_REACH = 1;
static const int MAX_REACH = 3;
// Casters are looked for on a SEARCH x SEARCH grid over the widest filter.
static const int SEARCH = 4;
// Where a cascade starts handing over to the next, as a fraction of its half-width.
static const float FADE_START = 0.88;
// The largest atlas texel, in metres, that still gets the fine-detail
// treatment in full: contact shadows, the receiver plane, the normal lift.
static const float FINE_TEXEL = 0.05;
// How far, in atlas texels, the sample point is lifted off a surface that
// the light only grazes.
static const float NORMAL_OFFSET = 2.0;
// A test aid: pixels left of this fraction of the screen's width ignore the
// bridge's own cascade, so one capture shows the scene with and without it.
// The game's camera never holds still, so two captures can't be compared.
// 0 in normal use.
static const float WITHOUT_OURS_LEFT_OF = 0.0;
// The fraction of the atlas texture in use, each way: 1. Only the bridge's
// `shadows.native` test switch changes that, by drawing the cascades at the
// game's own size into the corner of an enlarged atlas, and this has to be
// set to 1 / shadow_scale by hand while it's on.
static const float ATLAS_USED = 1.0;

struct Cascade
{
    float2 uv;         // where the point falls in the atlas
    float depth;       // its depth from the light, 0..1
    float edge;        // 0 at the cascade's centre, 1 at its border
    float2 tile;       // the cascade's corner of the atlas
    float3x3 to_atlas; // world offset -> (u, v, depth) offset
    float game_bias;   // the depth bias the original shader uses here
    bool valid;
};

Cascade project(int index, float3 world)
{
    Cascade c;
    float4 clip = mul(g_ShadowViewProj[index], float4(world, 1.0));
    float3 ndc = clip.xyz / clip.w;
    c.tile = float2(index & 1, index >> 1) * 0.5 * ATLAS_USED;
    c.uv = float2(ndc.x + 1.0, 1.0 - ndc.y) * 0.25 * ATLAS_USED + c.tile;
    c.depth = ndc.z;
    c.edge = max(abs(ndc.x), abs(ndc.y));
    // Orthographic, so offsets map through the matrix's upper 3x3.
    c.to_atlas = float3x3(
        g_ShadowViewProj[index][0].xyz * 0.25 * ATLAS_USED,
        g_ShadowViewProj[index][1].xyz * -0.25 * ATLAS_USED,
        g_ShadowViewProj[index][2].xyz);
    c.game_bias = g_ShadowFarInv[index] * g_DepthOffset[index] * 0.1;
    c.valid = clip.w != 0.0 && max(c.edge, abs(ndc.z)) <= 0.99;
    return c;
}

// How shadowed the point is in cascade `c`: 0 lit, 1 fully shadowed.
// `normal` is the surface's, facing the camera, or zero if it isn't known.
float shadow(Cascade c, float3 normal, float3 world_dx, float3 world_dy, float2 texel)
{
    float uv_per_metre = length(c.to_atlas[0]);
    float depth_per_metre = length(c.to_atlas[2]);
    float texel_metres = texel.x / uv_per_metre;
    // How far this cascade can be trusted with fine work: 1 where a texel is
    // FINE_TEXEL or smaller, 0 from twice that. Everything below that treats
    // the surface as locally flat (the lift, the plane, the tight bias)
    // fades out with it: with 20 cm texels the filter's footprint is wider
    // than a pillar, the surface isn't flat across it, and the result is
    // blotches where the original, with its large bias, is clean.
    float resolved = saturate((FINE_TEXEL * 2.0 - texel_metres) / FINE_TEXEL);

    // Where the light only grazes a surface, one texel of the atlas spans a
    // lot of depth along it, and the surface shadows itself in speckles. The
    // sample point is lifted off the surface along its normal, by more the
    // more grazing the light.
    float towards_light = dot(normal, -normalize(c.to_atlas[2]));
    float grazing = sqrt(saturate(1.0 - towards_light * towards_light));
    float3 lift = mul(c.to_atlas, normal * (NORMAL_OFFSET * texel_metres * grazing * resolved));
    c.uv += lift.xy;
    c.depth += lift.z;

    // The receiver's plane in atlas space: how its depth changes per unit of
    // u and v. Taps away from the centre compare against the plane, not
    // against the centre's depth, so a slope doesn't shadow itself.
    float3 dx = mul(c.to_atlas, world_dx);
    float3 dy = mul(c.to_atlas, world_dy);
    float det = dx.x * dy.y - dy.x * dx.y;
    float2 slope = float2(dx.z * dy.y - dy.z * dx.y, dy.z * dx.x - dx.z * dy.x) / det;
    // At a silhouette the screen-space differences span two surfaces and the
    // "plane" is nonsense: nothing steeper than about 84 degrees is believed.
    float steepest = 10.0 * depth_per_metre / uv_per_metre;
    float steepness = length(slope);
    if (!(abs(det) > 1e-24) || !(steepness < 1e30))
        slope = float2(0.0, 0.0);
    else if (steepness > steepest)
        slope *= steepest / steepness;
    slope *= resolved;

    // On a surface that faces the sun, what's left to hide is one texel of
    // the atlas's own resolution, and shadows can start at their casters.
    // On one the sun only skims or doesn't reach, the original's bias is
    // kept: it is large enough (20 cm to 1 m) that thin things don't shadow
    // their own far side, and the game's lighting, which applies this mask
    // to more than direct sunlight, was tuned around that.
    float tight = (0.03 + texel_metres) * depth_per_metre;
    float bias = lerp(c.game_bias, min(tight, c.game_bias), resolved * smoothstep(0.05, 0.35, towards_light));
    float2 low = c.tile + texel;
    float2 high = c.tile + 0.5 * ATLAS_USED - texel;

    // 1. The casters, sampled across the widest area the filter can cover.
    // Each sample weighs its four nearest texels bilinearly. Reading single
    // texels instead makes the estimate jump as the samples cross texel
    // boundaries, and the penumbra's width jumps with it, in visible blocks.
    // (Deciding from a cheaper look-around whether to search at all was
    // tried: it has the same flaw, and blocks came back.)
    float widest = MAX_SPACING * MAX_REACH;
    float blockers = 0.0;
    float blocker_depth = 0.0;
    for (int by = 0; by < SEARCH; by++)
    {
        for (int bx = 0; bx < SEARCH; bx++)
        {
            float2 offset = (float2(bx, by) / (SEARCH - 1) * 2.0 - 1.0) * widest * texel;
            float2 at = clamp(c.uv + offset, low, high);
            // Gather returns the texels at (0,1), (1,1), (1,0), (0,0) of the 2x2 around `at`.
            float4 stored = g_Shadow_Tex.Gather(g_Z_TexSampler, at);
            float2 f = frac(at / texel - 0.5);
            float4 weights = float4((1.0 - f.x) * f.y, f.x * f.y, f.x * (1.0 - f.y), (1.0 - f.x) * (1.0 - f.y));
            float4 blocking = weights * step(stored, c.depth + dot(offset, slope) - bias);
            blockers += dot(blocking, 1.0);
            blocker_depth += dot(blocking, stored);
        }
    }

    // Casters at every one of the search points: the inside of a shadow.
    // (Light through gaps narrower than the search spacing is lost here, but
    // only where every point misses every gap.)
    if (blockers > SEARCH * SEARCH - 0.001)
        return 1.0;

    // 2. The penumbra they cast here, as the size and spacing of the grid.
    // With no caster found the filter still runs, at its tightest: something
    // thinner than the search grid may be there.
    float separation = blockers > 0.001 ? max(c.depth - blocker_depth / blockers, 0.0) / depth_per_metre : 0.0;
    float half_width = 0.5 * LIGHT_SIZE * separation / texel_metres; // in texels
    int reach = clamp((int)ceil(half_width / MAX_SPACING), MIN_REACH, MAX_REACH);
    float spacing = clamp(half_width / reach, MIN_SPACING, MAX_SPACING);

    // 3. The filter: tent weights, so the penumbra has no visible steps.
    float shadowed = 0.0;
    float total = 0.0;
    for (int fy = -reach; fy <= reach; fy++)
    {
        for (int fx = -reach; fx <= reach; fx++)
        {
            float2 offset = float2(fx, fy) * spacing * texel;
            float weight = (reach + 1 - abs(fx)) * (reach + 1 - abs(fy));
            shadowed += weight * g_Shadow_Tex.SampleCmpLevelZero(g_Shadow_TexSampler, clamp(c.uv + offset, low, high), c.depth + dot(offset, slope) - bias);
            total += weight;
        }
    }
    return shadowed / total;
}

float4 main(float4 position : SV_POSITION, float2 uv : TEXCOORD0, float4 ray : TEXCOORD1) : SV_Target
{
    // The world position under this pixel, from the depth pre-pass.
    float z = g_Z_Tex.SampleLevel(g_Z_TexSampler, uv, 0.0).x * g_CameraParam.y + g_CameraParam.x;
    float3 view = float3(z * ray.x * ray.z, z * ray.y * ray.w, -z);
    float3 world = mul(g_ViewInverseMatrix, float4(view, 1.0)).xyz;
    float3 world_dx = ddx(world);
    float3 world_dy = ddy(world);
    // The game renders no normals, so the surface's comes from its depth:
    // across the screen differences, and turned to face the camera.
    float3 camera = float3(g_ViewInverseMatrix[0][3], g_ViewInverseMatrix[1][3], g_ViewInverseMatrix[2][3]);
    float3 normal = cross(world_dx, world_dy);
    float normal_length = length(normal);
    normal = normal_length > 0.0 ? normal / normal_length : float3(0.0, 0.0, 0.0);
    if (dot(normal, camera - world) < 0.0)
        normal = -normal;

    uint width, height;
    g_Shadow_Tex.GetDimensions(width, height);
    float2 texel = 1.0 / float2(width, height);

    // The order to look through the cascades in: the game's, unless the
    // fourth is the bridge's own.
    bool ours = dot(g_ShadowViewProj[3][0].xyz, g_ShadowViewProj[3][0].xyz) > dot(g_ShadowViewProj[1][0].xyz, g_ShadowViewProj[1][0].xyz);
    int order[4] = { 0, 1, 2, 3 };
    int count = 4;
    if (ours && uv.x >= WITHOUT_OURS_LEFT_OF)
    {
        order[1] = 3;
        order[2] = 1;
        order[3] = 2;
    }
    else if (ours)
    {
        count = 3;
    }

    // The first cascade the point is inside. Near its border it cross-fades
    // to the next one, or to no shadow past the last, where the original cuts.
    float shadowed = 0.0;
    for (int at = 0; at < count; at++)
    {
        Cascade c = project(order[at], world);
        if (!c.valid)
            continue;
        shadowed = shadow(c, normal, world_dx, world_dy, texel);
        float fade = smoothstep(FADE_START, 0.99, c.edge);
        if (fade > 0.0)
        {
            float beyond = 0.0;
            for (int next = at + 1; next < count; next++)
            {
                Cascade n = project(order[next], world);
                if (n.valid)
                {
                    beyond = shadow(n, normal, world_dx, world_dy, texel);
                    break;
                }
            }
            shadowed = lerp(shadowed, beyond, fade);
        }
        break;
    }
    float lit = 1.0 - shadowed;
    return float4(lit, lit, lit, lit);
}
