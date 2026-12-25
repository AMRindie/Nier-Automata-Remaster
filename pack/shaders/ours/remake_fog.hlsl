// Lays our fog over the game's lit scene: the haze, and the sun's shafts in
// it. Drawn at the game's copy of the lit opaque scene (where the bridge's
// ambient occlusion goes in, and after it: a crease's shade is the wall's,
// not the air's in front of the wall), with blending: the scene's colour
// times this picture's alpha, plus this picture's colour.
//
// t0: our fog for the frame, at the scene's size. Its colour is the light
//     the air adds on the way to each pixel, in the game's units; its alpha
//     the share of what lies behind that still comes through. Where there is
//     no fog those are black and 1, and the scene is left as it is.

Texture2D<float4> fog : register(t0);

float4 main(float4 position : SV_Position) : SV_Target0
{
    return fog.Load(int3(position.xy, 0));
}
