// The last ambient occlusion pass: multiplies the lit scene by it.
//
// The bridge draws this over the game's HDR scene colour with a blend state
// that multiplies what's there by what this returns, after the opaque scene
// is lit and before transparent effects and post-processing are drawn.
//
// The game's own design multiplies each surface's colour by occlusion inside
// its material shaders, but with its AO setting off it also tells every
// material to ignore the occlusion texture, so that route is closed.
//
// Two things happen here besides the multiply:
//
// * Occlusion was computed at half resolution. Each pixel takes it from the
//   four half-resolution pixels around it, weighted by how close their
//   depth is to its own, so occlusion keeps to the surface it belongs to.
// * Ambient occlusion is about light from all around, not light from the
//   sun, so it's mostly held back where the sun reaches: where the surface
//   faces it and the shadow mask says nothing is in the way.
//
// Inputs: t0 = openness and sun-facing (half resolution), t1 = view depth in
// metres (half resolution), t2 = the game's linear depth, t3 = the game's sun
// shadow mask (1 = lit), or nothing bound when the scene has no sun.

cbuffer CamParam_HPixel_Buffer : register(b13)
{
    float4 g_CameraParam; // near, far - near, tan(half fov x), tan(half fov y)
    float4 g_CameraVec;
};

// The bridge's settings: z is how strong the occlusion is, the openness
// raised to it (0 none, 1 as found, 2 deeper).
cbuffer AoSettings : register(b7)
{
    float4 g_AoSettings;
};

Texture2D<float4> g_Open : register(t0);
Texture2D<float4> g_HalfDepth : register(t1);
Texture2D<float4> g_Depth : register(t2);
Texture2D<float4> g_SunMask : register(t3);

// How much of it is held back in full sunlight: 0 none, 1 all of it.
static const float SUN_KEEPS = 0.75;
// Depths within about this fraction of each other count as the same surface.
static const float SAME_SURFACE = 0.02;

float4 main(float4 position : SV_POSITION) : SV_Target
{
    uint width, height;
    g_Open.GetDimensions(width, height);
    int2 last = int2(width, height) - 1;
    int2 pixel = int2(position.xy);
    float depth = g_Depth.Load(int3(pixel, 0)).x * g_CameraParam.y + g_CameraParam.x;

    // The four half-resolution pixels around this one, and how far between them it sits.
    float2 at = position.xy * 0.5 - 0.5;
    int2 corner = int2(floor(at));
    float2 f = at - floor(at);
    float2 sum = 0.0;
    float total = 0.0;
    for (int y = 0; y <= 1; y++)
    {
        for (int x = 0; x <= 1; x++)
        {
            int2 tap = clamp(corner + int2(x, y), 0, last);
            float away = abs(g_HalfDepth.Load(int3(tap, 0)).x - depth) / (SAME_SURFACE * depth + 0.02);
            float weight = (x == 0 ? 1.0 - f.x : f.x) * (y == 0 ? 1.0 - f.y : f.y) / (0.01 + away * away);
            sum += g_Open.Load(int3(tap, 0)).xy * weight;
            total += weight;
        }
    }
    float2 open_and_facing = sum / max(total, 1e-6);

    float in_sun = open_and_facing.y * g_SunMask.Load(int3(pixel, 0)).x;
    float open = lerp(open_and_facing.x, 1.0, in_sun * SUN_KEEPS);
    open = pow(saturate(open), max(g_AoSettings.z, 0.0));
    return float4(open, open, open, 1.0);
}
