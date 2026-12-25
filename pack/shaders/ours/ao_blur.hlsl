// The third ambient occlusion pass: averages the 4x4 block of pixels around
// each one. The pass before varies its sampling in a pattern that repeats
// every 4x4 pixels, so this average is exactly what cancels the pattern.
// Pixels at a clearly different depth are left out, which keeps occlusion
// from bleeding across silhouettes.
//
// Input at t0: x = openness, y = view depth in metres, z = facing the sun.
// Output: x = openness, y = facing the sun.

Texture2D<float4> g_Raw : register(t0);

// Depths within this fraction of each other count as the same surface.
static const float SAME_SURFACE = 0.03;

float4 main(float4 position : SV_POSITION) : SV_Target
{
    uint width, height;
    g_Raw.GetDimensions(width, height);
    int2 pixel = int2(position.xy);
    int2 last = int2(width, height) - 1;
    float3 centre = g_Raw.Load(int3(pixel, 0)).xyz;

    float2 sum = 0.0;
    float total = 0.0;
    for (int y = -2; y <= 1; y++)
    {
        for (int x = -2; x <= 1; x++)
        {
            float3 tap = g_Raw.Load(int3(clamp(pixel + int2(x, y), 0, last), 0)).xyz;
            float weight = saturate(1.0 - abs(tap.y - centre.y) / (SAME_SURFACE * centre.y + 0.01));
            sum += tap.xz * weight;
            total += weight;
        }
    }
    // The centre always counts fully, so `total` is never zero.
    float2 result = total > 0.0 ? sum / total : centre.xz;
    return float4(result, 0.0, 1.0);
}
