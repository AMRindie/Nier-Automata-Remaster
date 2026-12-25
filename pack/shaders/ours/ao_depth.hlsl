// The first ambient occlusion pass: the depth pre-pass at half resolution,
// in metres.
//
// Occlusion is computed at half resolution: a quarter of the pixels, for an
// effect that is soft anyway, and a depth buffer a quarter the size to march
// through.
//
// Each output pixel takes the nearest of its four input pixels, so thin
// things in front (grass, railings) aren't averaged away.
//
// Input at t0: the game's linear depth, (view depth - near) / (far - near).

cbuffer CamParam_HPixel_Buffer : register(b13)
{
    float4 g_CameraParam; // near, far - near, tan(half fov x), tan(half fov y)
    float4 g_CameraVec;
};

Texture2D<float4> g_Depth : register(t0);

float4 main(float4 position : SV_POSITION) : SV_Target
{
    uint width, height;
    g_Depth.GetDimensions(width, height);
    int2 last = int2(width, height) - 1;
    int2 pixel = int2(position.xy) * 2;
    float nearest = min(
        min(g_Depth.Load(int3(pixel, 0)).x, g_Depth.Load(int3(min(pixel + int2(1, 0), last), 0)).x),
        min(g_Depth.Load(int3(min(pixel + int2(0, 1), last), 0)).x, g_Depth.Load(int3(min(pixel + int2(1, 1), last), 0)).x));
    float metres = nearest * g_CameraParam.y + g_CameraParam.x;
    return float4(metres, 0.0, 0.0, 0.0);
}
