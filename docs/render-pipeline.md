# The original game's render pipeline

What NieR:Automata's renderer does. Two sources:

- **A trace of the running game.** The bridge records one frame on request:
  every pass, its render targets, the shaders used and what they read, the
  constant buffers, and an image of each target (`docs/bridge.md`). What
  follows is from traces of save slot 3 (Factory: Entrance) at 2560x1440.
- **The compiled shaders.** They ship as raw DXBC (SM 5.0) with reflection
  left in, in `data000.cpk`: `shader.dat`, `shader2.dat`, `shadereff.dat`,
  `autoshadereff.dat`, `shadereffcs.dat`. Every shader the game created in
  the trace matched one of these files by hash, so each pass is named.

```sh
na shader-hashes "$NA_DATA" pack/shader_hashes.txt      # names for the trace
na extract <data>/data000.cpk extracted/data000 shader
na dat extracted/data000/shader.dat extracted/shaders/shader
python -I tools/dxbc_info.py --vars extracted/shaders/shader/saomain.pso
python -I tools/disasm.py extracted/shaders/shader/modelshadernewshadowreceiver.pso
```

## The frame, as measured

**There is no G-buffer.** The game is a depth pre-pass followed by Forward+
shading. The `gbuffer*.pso` shaders exist in the data but nothing ran them in
these frames. About 50 passes and 1,400 draws:

| # | Pass | Shaders | Writes |
|---|---|---|---|
| 1 | Depth pre-pass, 315 draws | `zmap_*` | linear depth (R32F) and the hardware depth buffer (D24S8, no shader view) |
| 2 | Light culling, compute | `tilebasedfowardplus.cso`, 80x48 groups | per-tile light lists, from the linear depth |
| 3 | Probe selection, compute | `SelectCubeTex.cso` | presumably the per-pixel buffer the forward pass reads (3,686,400 x 32 bytes) |
| 4 | Sun shadow atlas, 609 draws | `shadowcast_*` | 2048x2048 D32F, plus an R32F copy |
| 5 | **Shadow mask**, 1 full-screen draw | `modelshadernewshadowreceiver` | RGBA8, 1 = lit |
| 6-8 | Volumetric light | `vle*`, `makehalfshadowmap` | half-size shadow map, light shafts |
| 9-15 | Skin subsurface scattering | `ps_fp_skinsssss`, `filtershadersssssblur*` | skin drawn alone, blurred twice |
| 16 | **Main forward pass**, 323 draws | `ps_fp_<material>_<flags>` | HDR scene colour (R11G11B10F) |
| 17-22 | Light shafts composited, lens flares, scene copy, transparents and effects | | into scene colour |
| 23-40 | Bloom chain and auto-exposure | `filterdownsample`, `filterbloom*`, `averagebrightness*.cso` | |
| 41 | Tone map | `filtershadertonemap` | LDR in an R11G11B10F target |
| 42-45 | SMAA, then CAS sharpening (compute) | `filtersmaa*`, `casshadersharpen.cso` | |
| 46-48 | UI | `uibaseshader` | drawn after tone mapping |
| 49 | Copy to the back buffer | | RGBA8 |

No ambient occlusion pass ran in these traces (the `sao*` shaders exist, so
the option may simply be off in this install), and no pass produces normals.
Anything that needs normals has to reconstruct them from depth.

### The camera

Every scene shader binds `SceneBuffer` at slot 0: `g_View`, `g_Proj`,
`g_ViewProjection` and `g_ViewInverseMatrix`, 64 bytes each, row-major, for
column vectors (translation in the fourth column). The view is right-handed,
looking down -z. Depth is conventional, not reversed: near 0.1, far 10,000.
The vertical field of view was 50 degrees.

`CamParam_HPixel_Buffer` (slot 13) has `g_CameraParam` = (near, far - near,
tan of half the horizontal fov, tan of half the vertical fov). The linear
depth target stores `(view depth - near) / (far - near)`.

A second 256-byte buffer of the same layout holds an identity view: the one
the game's 2D drawing uses. The 3D one is whichever is bound at slot 0 when a
model is drawn.

### How it draws its world

From the `draws.csv` of a trace (one frame at the Factory entrance: 2,284
draws, of which 353 in the depth pre-pass, 1,411 in the shadow pass and 387
in the forward pass draw models):

- **Geometry is uploaded as stored.** Every vertex and index buffer is
  created immutable, with its contents, and holds one vertex group's stream
  byte for byte as the `.wmb` has it. A hash of those bytes therefore names
  the model and the vertex group. Every one of the 2,151 model draws in that
  frame was recognised this way.
- **A draw call is a batch, or a run of them.** `DrawIndexed(index count,
  first index, 0)`, 32-bit indices, buffer offsets 0. The range is one WMB
  batch's, or several consecutive batches of one material merged into a
  single call. Every draw's range matched whole batches of its model.
- **A model's place is a 64-byte constant buffer** of its own, holding its
  world matrix (row-major, translation in the fourth column) and bound at
  vertex-shader slot 11 when it is drawn. They are rarely rewritten: the
  game had made 614 constant buffers of that size by then, and wrote to 9
  of them in that frame. Skinned draws bind their bone matrices in the same
  slot instead (N × 48 bytes), instanced draws N × 64.
- **Every constant is written before the first draw.** The frame's 1,450 or
  so constant-buffer writes, all by `Map`, come first; then the draws. So at
  any draw, what is bound is what the frame will use.
- **Which of the three a draw is shows in its vertex shader.** A skinned
  one names `g_WorldArray` among its constants, an instanced one
  `g_WorldInstancing`, and a plant's `g_randSeed`. The depth and shadow
  shaders carry the same in their names, as letters after `vs_`
  (`zmap_vs_xoxxx`): the second is `o` for skinned, the third for wind, the
  fourth for instanced.
- **A skinned vertex** is moved by `float4x3 g_WorldArray[128]`: three rows
  of four floats to a bone, bone to world. `BLENDINDICES * 3` is a bone's
  first row; the rows of up to four bones are blended by `BLENDWEIGHT`, and
  the world position is (`dot(p, row0)`, `dot(p, row1)`, `dot(p, row2)`) with
  `p` the position and 1.
- **Plants sway in the vertex shader** (`vs_plant_*`), by three vectors in a
  48-byte `ParamBuffer` at vertex-shader slot 2 (`g_randSeed`,
  `g_randSeed2`, `g_randSeed3`; `s0`, `s1`, `s2` below). The vertex colour's
  red says how far a vertex moves and its green offsets the phase:

  ```text
  a     = s1.y - color.g * s1.z
  side  = (vec2(sin a, sin(0.7 a)) + 1) * s2.xz * s1.x
  lift  = max(0.2, s2.y) * (cos a + 1) * s1.x
  along = (cos(s0.y - s0.z * length(world position)) + 1) * s0.x
  moved = position + color.r * (normal * along + vec3(side.x, lift, side.y))
  ```

  That is in the model's own space, before the world matrix. Lighting uses
  the position before it moved.
- **The lit pass draws what the pre-pass drew, and tests for it.** Its draws
  of opaque and cut-out materials match the pre-pass's one for one, with
  depth writes off and the depth test at EQUAL. The game binds the lit
  scene's targets once before the pre-pass too, and draws nothing there.
- **Decals are in the lit pass only.** A material with `g_Decal = 1` (road
  damage, stains, posters, some building overlays) is drawn after the
  opaque ones, blended by its albedo's alpha (SRC_ALPHA, INV_SRC_ALPHA),
  with depth written and tested LESS_EQUAL, and has no draw in the
  pre-pass: 34 of 376 lit draws in one frame.
- **A cut-out is cut at alpha 0.8**, in the pre-pass (`zmap_ps_o*`), the
  shadow pass (`shadowcast_ps_o*`) and the lit shaders' `b` variants alike.
  `g_1BitMask` says which materials: a plant without it (grass blades are
  modelled, not cut out of cards) is drawn whole.
- **Linear depth** (the pre-pass's colour target) is
  (view depth - near) / (far - near), with near and far - near from
  `g_CameraParam`. The Forward+ light tiles, the shadow mask, the light
  shafts, soft particles and the image filters all read it.
- **Unlit materials** (`ps_cns_*`) are the albedo (or `g_AlbedoColor`), times
  `g_Intensity`, times the mesh's colour and the ambient occlusion texture,
  then fogged. Their technique names their blending: `Multiplication` ones
  (a character's eye shadow) are drawn later, with the effects.
- **A character's skin gets a depth pass of its own.** With a character near
  the camera the game binds a second linear-depth target and depth buffer,
  the size of the scene's, after the scene's pre-pass, for the skin's
  subsurface passes. Only the first pair of a frame is the scene's.
- **The scene's light is in `PSParamBuffer1`**, 128 bytes at pixel-shader
  slot 2 of every lit draw: `g_lightColor` (the sun: 8, 7.2, 6.4 on a clear
  day at the Factory entrance; a few ten-millionths inside the Factory),
  `g_lightVec` (the way to it), `g_FogParam` and, at 112, `g_FogColor`.
- **Light shafts** are a screen pass, not geometry: `vleparticletexture`,
  `makehalfshadowmap` and `vledirectional` march the shadow atlas against
  the linear depth before the lit pass, and `vlegaussianblur*` and
  `vleupsampling` add the result to the lit scene after it. Most of the
  bright haze of an outdoor scene is this.
- **It draws parts of models, not models.** Level of detail is chosen per
  placement (of six trees, some were drawn at LOD0 and some at LOD1), and of
  a world tile only the batches in view: 191 of 536 for the tile the camera
  stood in, 1 of 156 for a far one. The shadow pass chooses again for
  itself: lower levels of detail, and what falls inside each cascade.
  Models have up to four levels (`LOD0` to `LOD3`, 401 of 1,849 models more
  than one); a world tile's pieces each go by their own, and the swap from
  one level to the next happens between two frames, with no blend. What the
  remake view does with that is in `docs/bridge.md`, "Levels of detail".
- **Plants have shaders of their own, in every pass.** `vs_plant_*` and
  `ps_fp_plant_*` in the lit pass, and variants of `zmap_vs_*` and
  `shadowcast_vs_*` (an `o` in the third place) that sway the same way, so
  a plant's depth and its shadow move with it. Each draw has its own
  `ParamBuffer` (VS slot 2) of three `g_randSeed` vectors: (power, phase,
  cycle, 0), a push (zero in everything traced), and the wind's direction.
  Power and cycle are the material's `g_SwingPower` and
  `g_SwingHeightCycle`; the phase runs on at the material's
  `g_SwingSpeed`, and is in the hundreds of thousands, so a float holds it
  to a sixteenth of a radian at best. `Plt01` materials (`vs_plant01`, and
  an `o` in the fifth place of the depth and shadow shaders) are leaves
  stored as points and spread out towards the viewer by the vertex shader,
  from three floats in the vertex's second stream (layout 0xc, `TEXCOORD5`).
  The pixel shader lights both sides of a leaf (a table, `g_LUT`, by which
  side the sun is on and how thick the leaf is), doesn't divide diffuse
  sunlight by pi, and takes its ambient from light probes or, with
  `g_CubeBlendRate` (0, 1), from the scene's cube map alone.
- **Coarse copies of the world overlap the detailed ones.** `wd2` and `wd4`
  tiles carry the same ground as the `wd1` tiles in few, large, low
  resolution pieces, and the game draws only a few batches of them. Drawn
  whole they bury the scene: that is what the first attempt at drawing
  the game's scene with our renderer looked like.
- **The sky is a model.** `bg/bga000` is a sphere with cloud layers on an
  unlit material, moved to the camera every frame, and drawn in the depth
  pre-pass, the shadow pass and the forward pass like any prop.

### Sun shadows

The atlas holds up to four orthographic cascades in a 2x2 grid, 1024x1024
each. Three are in use: one 41 m across around the camera, one 414 m across,
and a third whose size and place change with the area (570 m in one trace,
157 m in another). So it is **4 cm per texel in the first cascade, then
40 cm**, a tenfold drop about 20 m from the camera.

The matrices live in `ShadowView_Buffer`, the only 368-byte constant buffer
the game creates. It is written once a frame with `Map`, before anything is
drawn, and bound for the whole frame. Each cascade's shift is kept to a whole
number of its texels, which is what stops shadows crawling as the camera
moves. The casters take their cascade's matrix from a separate 128-byte
buffer at vertex-shader slot 5 (`tmp_ShadowViewProj`, `tmp_ShadowView`), and
each cascade is drawn into its tile through a 1024x1024 viewport. The game
writes every constant buffer with `Map`; `UpdateSubresource` is never used.

`modelshadernewshadowreceiver.pso` turns the atlas into the mask. It rebuilds
the world position from the linear depth, picks the first cascade the point is
inside, and sums 17 fixed comparison taps: the same kernel, about two texels
across, everywhere. Its depth bias is `g_ShadowFarInv * g_DepthOffset * 0.1`,
which works out to 20 cm in the first cascade and nearly 1 m in the others.

Every `ps_fp_*` shader samples the mask at its own pixel (`t11`) and
multiplies sunlight by it.

## Replacing the lighting

- The final colour comes from the per-material forward pass. Skin, hair,
  cloth, wetness, detail maps, emissive and fog all happen there. There is no
  deferred resolve to take over.
- Three ways in, from least to most invasive:
  1. **Better inputs**: replace what the forward pass samples, or add to what
     it produces. The shadow mask and ambient occlusion are done this way
     (below).
  2. **Replace the forward shaders**: about 150 `ps_fp_*` permutations with
     a fixed naming pattern. The bridge can swap any pixel shader by hash.
  3. **Scene takeover**: draw everything ourselves (the remake view, in
     `docs/bridge.md`).

### What's replaced

Both changes are to sun shadows, and both run inside the game's own frame.

**A larger atlas** (`shadows.rs` in the bridge). The atlas's three render
textures are created 2 times larger each way (4096x4096; `shadow_scale`, 1
to 4), and the viewports and scissor rectangles the game sets while drawing
into them are scaled to match. Everything that reads the atlas samples it by
UV, so nothing else has to know. Texels go from 4 cm to 2 cm in the first
cascade and from 40 cm to 20 cm in the second.

**Our filter in place of the game's.** The bridge swaps pixel shaders for
ones in the pack (`pack/shaders/<hash>_<name>.hlsl`). A replacement runs in
the game's draw call with the game's textures, samplers and constant buffers
bound, so nothing is copied between devices and nothing is read back.
`63fb36373c54ba3a_shadow_receiver.hlsl` replaces the shadow mask pass with
percentage-closer soft shadows on the same atlas:

- The penumbra widens with distance from the caster, where the original's is
  the same everywhere.
- On surfaces that face the sun, in a cascade fine enough to draw it, the
  bias is a few centimetres, so shadows start at their casters. The original
  pushes them 20 cm to 1 m away.
- Cascades cross-fade, and shadows fade out past the last one.
- It uses no noise. The game has no temporal anti-aliasing to average noise
  away, and a first version with rotated samples was visibly grainy.

Three things that had to be learned the hard way, each of which first showed
up as blotches on distant pillars that the original draws cleanly:

- The game applies the shadow mask to more than direct sunlight, and its
  large bias is what keeps thin objects from darkening their own far side.
  So the original's bias is kept wherever the sun only skims a surface or
  doesn't reach it.
- Anything that treats the surface as flat across the filter's footprint
  (comparing along the receiver's plane, lifting the sample along the
  normal, the tight bias) is only valid where texels are small. With 20 cm
  texels the footprint is wider than a pillar. All of it fades out in the
  coarse cascades, which then behave like the original with a better kernel.
- The search for casters has to weigh texels bilinearly. Reading single
  texels makes the penumbra's width jump in screen-space blocks.

Cost at 2560x1440 on an RTX 3070 (`docs/bridge.md` says how these are
measured): the shadow mask pass takes 0.24 ms of GPU time with the game's
shader and 0.5 to 0.7 ms with ours, more where more of the screen is
penumbra. What the larger atlas costs isn't known. The only measure of it is
a bracket around the game's 600 caster draws, which has read anywhere from
0.03 to 0.4 ms in different sessions; read back to back in one session it was
0.21 ms at the game's size and 0.28 ms at the larger.

The visible gain is modest: contact shadows in the first cascade, softer
edges far from their casters, and finer shadows at mid distance.

**A cascade of our own** (`shadows.rs`). The fourth tile of the atlas and the
fourth matrix in the buffer are free, so a cascade is added between the
game's first and second: the second's box shrunk three times (138 m across,
`shadow_mid`), placed around the first's and snapped to whole texels like the
game's own. With the larger atlas that is 7 cm a texel from 20 m to 70 m,
where the game has 40.

- Its matrix is written into the game's buffer as the game unmaps it.
- Its contents come from making every draw of the game's second cascade a
  second time, into the fourth tile, with the casters' matrix buffer swapped
  for ours. The game has already culled those draws for the larger box.
- Our receiver looks in it straight after the first cascade. The game's own
  shaders that read the cascades go through them in order and only reach it
  where the others have nothing.
- Its depth bias is a third of the second cascade's, as its texels are.

It costs about 500 more draws a frame in the test scene: 0.17 ms of CPU time
on the render thread, and GPU time that isn't known (the only bracket around
the shadow pass doesn't measure work; see `docs/bridge.md`).

How much it shows depends on the scene. Where the casters 20 to 70 m away are
thick girders, as in the test scene, the difference is small: the dappled
shadows of foliage on mid-distance pillars are a little crisper. The join
with the cascades around it can't be seen, which was the first thing to get
right. The receiver shader has a split-screen switch
(`WITHOUT_OURS_LEFT_OF`) for comparing in one capture, since the game's
camera never holds still long enough for two.

### Ambient occlusion

Every `ps_fp_*` shader samples `t17 g_AO_Texture` at its own pixel, adds
`g_ShadowParam.z` and saturates, and multiplies the surface colour by the
result. In every frame traced `g_ShadowParam.z` was 1 for every mesh, which
makes the result 1 whatever the texture holds, and no pass rendered into the
texture. The game shows no ambient occlusion in this install.

So ours is added to the lit scene: four half-resolution and full-screen
passes of the bridge's, run just before the game copies the lit opaque scene
aside (`docs/bridge.md`). It is horizon-based occlusion over a one-metre
radius, computed from the depth pre-pass alone, and mostly held back where
the sun reaches, since it stands for blocked sky light, not blocked sunlight.

Cost at 2560x1440: 0.3 ms of GPU time (0.03 downsampling depth, 0.12
occlusion, 0.03 blur, 0.10 to 0.12 applying it) and 0.11 ms of CPU time on
the render thread.

What it gets wrong, by construction:

- It darkens the lit result, so it also dims a surface's own glow and
  whatever fog lies in front of it. The fade with distance keeps the second
  small.
- It knows only what's on screen: something just off the edge of the frame,
  or hidden behind what's in front, occludes nothing.

## From the shaders alone

Shader code tells us what a pass computes, where the trace only shows that it
ran:

- **Forward+ shading inputs** (`ps_fp_*`): material textures `t0`-`t4`; the
  shadow mask at `t11`; the skin SSS result at `t8`; `t17 g_AO_Texture`;
  `t18 g_CubeTexArray` reflection probes plus `SH` ambient
  (`g_R/G/B_Coeffs`); point lights at `t20` (48 bytes each), spot lights at
  `t22` (80 bytes), and the per-tile index list at `t21`; sun
  `g_lightColor` / `g_lightVec`; fog `g_FogParam` / `g_FogColor`.
- **A spot light** (`g_SpotLightAryBuffer`, from `ps_fp_pbs00_xxxxx`): `worldPos.xyz` is where it is and
  `worldPos.w` the cosine of its cone's edge; `viewPos.w` a mesh category
  it is for alone (negative: for all); `lightCol.rgb` its colour and
  `lightCol.w` how fast it comes up inside the edge; `worldVec.xyz` the
  way to it; `sporParam.xy` one over its reach and a scale. For a point
  `d` from it, the way `L` to it: `c = max(dot(L, worldVec), 0)`; nothing
  unless `c > worldPos.w`; else its colour times
  `saturate(lightCol.w * saturate(c - worldPos.w))^2` times
  `saturate(sporParam.y * (1 - saturate(sporParam.x * d)))^2`, on a
  surface lit from `worldVec` (not from `L`: the whole cone is lit from
  one direction). The lights loop over all of them, not by tile. Up to
  four cast shadows (`g_spotShadowNo` says which; their maps are in the
  sixteen-layer arrays at `t10` and `t15`).
- **Post**: DoF (`hexagonalblur*`), motion blur (`*velocity*`), MLAA and DLAA
  alternatives to SMAA, and HDR/PQ output variants of the tone map exist but
  didn't run in the traced frames.
- **The unused G-buffer shaders** (`gbuffer{pbs,pbs00,skin,...}.pso`) write
  four targets: pre-lit IBL colour, albedo + mask, normal.xy, and
  roughness/metalness/normal.z. Enlighten has its own albedo and bake passes
  (`enlighten*`). When either runs, if ever, isn't known: a frame traced
  in the forest (2026-10-13) had neither, though the game's cube maps were
  changing by the second then (see the bridge's notes on them).

## Layered ground materials (PBS10 / PBS11)

Decoded from `ps_fp_pbs10_xxxxx.pso`, `ps_fp_pbs11_xxxxx.pso` and
`vs_pbs10_xxxxx.vso`. These are height-blended layers driven by **vertex
colour**:

| | PBS10 (3 layers) | PBS11 (2 layers) |
|---|---|---|
| Layer 1 | `g_AlbedoMap1` / `g_NormalMap1` at `uv0 × g_MaterialTile1` | same |
| Layer 2 | `…Map2` at `uv1 × g_MaterialTile2` | `…Map2` at `uv1 × MaterialTile.zw` |
| Layer 3 | `…Map3` at `uv1 × g_MaterialTile3` | — |
| Weight 2 | `saturate((color.r − albedo1.a) / softness)` | the same × `albedo2.a` (`g_DisableBlendAlpha` drops the `albedo1.a` term) |
| Weight 3 | `saturate((color.g − albedo2.a) / softness)` | — |
| Softness | `g_InterpolationRate` (EnvBoolParam.w) | same |
| Gloss/metal | layer 1 from the mask map (or `g_Glossiness1`/`g_Metallic1` overrides); layers 2-3 constant `g_Glossiness2/3`, `g_Metallic2/3` | same, 2 layers |

Each layer's albedo alpha is a height map, so a layer breaks through the one
below it along that height map rather than with a linear fade.
`g_LightMap` (baked occlusion) is sampled at `uv1`. In `na_render` this is
`model.wgsl`'s layered path; `--debug layers` shows the weights.
