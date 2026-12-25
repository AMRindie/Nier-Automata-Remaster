// Paints one of the game's own draws in a colour nobody can miss: with
// `remake.who` in the dump folder, whatever the game still draws of the
// scene that the remake view should be drawing shows like this.

float4 main() : SV_Target
{
    return float4(6.0, 0.0, 6.0, 1.0);
}
