// Ambient occlusion from the depth pre-pass, for a game that renders none.
//
// Run by the bridge as an extra pass at half resolution, with the half-size
// depth from ao_depth.hlsl at t0 and three of the game's constant buffers
// still bound: the camera's (b0, b13) and the sun shadows' (b10). Output:
//   x = how open the point is (1 = fully open)
//   y = its view depth in metres, which later passes use to stay off silhouettes
//   z = how squarely the surface faces the sun (0 = edge-on or away)
//
// The method is horizon-based ("ground truth" AO, Jimenez et al. 2016): in a
// few directions around each pixel, march along the depth buffer to find how
// high the surrounding geometry rises above the surface, on both sides, and
// integrate the cosine-weighted arc that's left open. The game has no
// normals to give us, so the surface normal comes from depth as well.
//
// Each pixel uses different directions and step offsets, in a pattern that
// repeats every 4x4 pixels. The blur pass averages exactly that 4x4, so the
// pattern cancels without any temporal accumulation, which the game lacks.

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
    row_major float4x4 g_ShadowView; // its third row points at the sun
    row_major float4x4 g_ShadowViewProj[4];
};

cbuffer CamParam_HPixel_Buffer : register(b13)
{
    float4 g_CameraParam; // near, far - near, tan(half fov x), tan(half fov y)
    float4 g_CameraVec;
};

// The bridge's settings: x directions per pixel, y steps along each side of
// a direction (by the menu's quality: 2x4, 3x6, 4x8), z strength (apply).
cbuffer AoSettings : register(b7)
{
    float4 g_AoSettings;
};

Texture2D<float4> g_Depth : register(t0); // view depth in metres, half resolution

// How far around a point geometry counts as occluding it, in metres.
static const float RADIUS = 1.0;
// Occluders fade out over the outer part of the radius, not at a hard edge.
static const float FALLOFF = 0.6;
// The sine of the angle above its own plane below which nothing occludes a
// surface (about 2 degrees), and over which occlusion then fades in.
static const float LEVEL = 0.035;
// The march never covers more than this many (half-resolution) pixels,
// however close the camera is.
static const float MAX_PIXELS = 64.0;
// Occlusion is raised to this power: above 1 deepens it.
static const float POWER = 1.3;
// The effect fades out with distance, by how many (half-resolution) pixels
// the radius covers: all of it from FULL_PIXELS up, none at GONE_PIXELS.
// With few pixels to work from the result is noise, and on distant foliage,
// where every pixel is a leaf at a different depth, it's dark blotches.
static const float FULL_PIXELS = 30.0;
static const float GONE_PIXELS = 12.0;
// Past this view depth, in metres, nothing is computed at all.
static const float FADE_END = 150.0;

static const float PI = 3.14159265;
static const float HALF_PI = 1.57079633;

float view_depth(int2 pixel)
{
    return g_Depth.Load(int3(pixel, 0)).x;
}

// View space: x right, y up, the camera looking down -z.
float3 view_position(int2 pixel, float2 size)
{
    float2 ndc = (float2(pixel) + 0.5) / size * float2(2.0, -2.0) + float2(-1.0, 1.0);
    float z = view_depth(pixel);
    return float3(ndc * g_CameraParam.zw * z, -z);
}

// How high a sample rises above the view ray, as the cosine of its angle
// from it, fading to `lowest` (no occlusion) as it nears the radius.
float rise(float3 to_sample, float3 view, float3 normal, float lowest)
{
    float away = length(to_sample);
    float3 towards = to_sample / max(away, 1e-5);
    float counts = saturate((RADIUS - away) / (RADIUS * FALLOFF));
    // Only what clearly rises above the surface's own plane occludes it.
    // Samples land on whole pixels, a little off the slice they stand for,
    // so without this a bare surface seen at an angle occludes itself.
    counts *= saturate((dot(towards, normal) - LEVEL) / LEVEL);
    return lerp(lowest, dot(towards, view), counts);
}

float4 main(float4 position : SV_POSITION) : SV_Target
{
    float2 size;
    g_Depth.GetDimensions(size.x, size.y);
    int2 pixel = int2(position.xy);
    int2 last = int2(size) - 1;

    float3 p = view_position(pixel, size);
    float depth = -p.z;
    if (depth >= FADE_END)
        return float4(1.0, depth, 0.0, 0.0);

    // Towards the sun, in view space. With no sun in the scene these buffers
    // hold nothing useful, and the bridge doesn't bind the shadow mask
    // either, so whatever this comes to is multiplied by zero later.
    float3 to_sun = normalize(mul((float3x3)g_View, g_ShadowView[2].xyz) + 1e-6);

    // The normal, from whichever neighbour on each axis is nearer in depth:
    // across a silhouette the far one belongs to another surface.
    float3 left = view_position(max(pixel - int2(1, 0), 0), size);
    float3 right = view_position(min(pixel + int2(1, 0), last), size);
    float3 up = view_position(max(pixel - int2(0, 1), 0), size);
    float3 down = view_position(min(pixel + int2(0, 1), last), size);
    float3 dx = abs(right.z - p.z) < abs(p.z - left.z) ? right - p : p - left;
    float3 dy = abs(down.z - p.z) < abs(p.z - up.z) ? down - p : p - up;
    float3 normal = normalize(cross(dy, dx));
    float3 view = normalize(-p);
    if (dot(normal, view) < 0.0)
        normal = -normal;
    float facing_sun = saturate(dot(normal, to_sun));

    // One metre at this depth, in pixels.
    float pixels_per_metre = 0.5 * size.y / (g_CameraParam.w * depth);
    float covered = RADIUS * pixels_per_metre;
    float reach = min(covered, MAX_PIXELS);
    if (covered <= GONE_PIXELS)
        return float4(1.0, depth, facing_sun, 0.0);

    // The 4x4 pattern: a different rotation and step offset for each of 16 pixels.
    int cell = (pixel.x & 3) + ((pixel.y & 3) << 2);
    static const float ORDER[16] = { 0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5 };
    float turn = (ORDER[cell] + 0.5) / 16.0;
    float jitter = frac(turn * 4.0 + 0.5 * (cell & 1));

    // Directions per pixel, and steps along each side of a direction.
    int slices = clamp((int)g_AoSettings.x, 1, 8);
    int steps = clamp((int)g_AoSettings.y, 1, 16);

    float open = 0.0;
    float weight = 0.0;
    [loop]
    for (int slice = 0; slice < slices; slice++)
    {
        float angle = (slice + turn) * PI / slices;
        float2 across = float2(cos(angle), sin(angle)); // on screen, y down
        float3 direction = float3(across.x, -across.y, 0.0);

        // The normal, projected into the plane this slice cuts through the view ray.
        float3 ortho = direction - dot(direction, view) * view;
        float3 axis = normalize(cross(ortho, view));
        float3 projected = normal - axis * dot(normal, axis);
        float projected_length = max(length(projected), 1e-5);
        float cos_n = saturate(dot(projected, view) / projected_length);
        float n = (dot(ortho, projected) < 0.0 ? -1.0 : 1.0) * acos(cos_n);

        // The horizon on each side starts on the surface's own tangent plane.
        float2 lowest = float2(cos(n - HALF_PI), cos(n + HALF_PI)); // x: behind `across`, y: along it
        float2 horizon = lowest;
        [loop]
        for (int tap = 0; tap < steps; tap++)
        {
            // Steps bunch up near the pixel, where contact detail is.
            float along = (tap + jitter) / steps;
            float pixels = max(along * along * reach, 1.0 + tap);
            int2 offset = int2(round(across * pixels));
            horizon.x = max(horizon.x, rise(view_position(clamp(pixel - offset, 0, last), size) - p, view, normal, lowest.x));
            horizon.y = max(horizon.y, rise(view_position(clamp(pixel + offset, 0, last), size) - p, view, normal, lowest.y));
        }

        // The open arc between the two horizons, kept on the normal's side.
        float h0 = n + clamp(-acos(horizon.x) - n, -HALF_PI, HALF_PI);
        float h1 = n + clamp(acos(horizon.y) - n, -HALF_PI, HALF_PI);
        float sin_n = sin(n);
        float arc = (cos_n + 2.0 * h0 * sin_n - cos(2.0 * h0 - n)) + (cos_n + 2.0 * h1 * sin_n - cos(2.0 * h1 - n));
        // As a fraction of what the same slice gives with nothing in the
        // way, which is 4 (cos n + n sin n). Summed over every direction
        // that comes to the same thing as the textbook form, but with two
        // directions per pixel the textbook form doesn't quite reach 1 on a
        // bare flat surface seen at an angle, and darkens the screen's edges.
        open += projected_length * arc / (4.0 * (cos_n + n * sin_n));
        weight += projected_length;
    }
    open = pow(saturate(open / max(weight, 1e-5)), POWER);
    open = lerp(1.0, open, smoothstep(GONE_PIXELS, FULL_PIXELS, covered));
    return float4(open, depth, facing_sun, 0.0);
}
