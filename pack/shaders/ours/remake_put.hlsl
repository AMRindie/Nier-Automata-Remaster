// Puts our picture of the scene into the game's frame, once the game's lit
// pass is over: the colour into the lit scene, the depth into the game's
// depth buffer (tested "this or nearer" against what the game itself drew),
// and the game's linear depth into the target its depth pre-pass writes,
// which its effects and image filters read afterwards.
//
// t100: our picture, scene-referred light in the game's units.
// t101: its depth in the game's terms, each value as two half floats to be
//       added (a texture two devices share can't be wider): x + y is 1 minus
//       the depth buffer's value, z + w the linear depth. Where we drew
//       nothing the first is 0, and there the game's own picture stays.

// t102: how much of the sun reaches each pixel, for the game's shadow mask
//       (bound as the third target when the game has one).

Texture2D<float4> picture : register(t100);
Texture2D<float4> depths : register(t101);
Texture2D<float> sun : register(t102);

struct Put
{
    float4 colour : SV_Target0;
    float4 linear_depth : SV_Target1;
    float4 sun : SV_Target2;
    float depth : SV_Depth;
};

Put main(float4 position : SV_Position)
{
    int3 at = int3(position.xy, 0);
    float4 depth = depths.Load(at);
    float short_of_far = depth.x + depth.y;
    clip(short_of_far - 1e-8);
    Put put;
    put.colour = float4(picture.Load(at).rgb, 1.0);
    put.linear_depth = float4(depth.z + depth.w, 0.0, 0.0, 0.0);
    put.sun = float4(sun.Load(at), 0.0, 0.0, 0.0);
    put.depth = 1.0 - short_of_far;
    return put;
}
