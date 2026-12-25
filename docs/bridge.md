# The bridge: wgpu inside the running game

`na_bridge` is the transport for everything after the standalone viewer.
Inside NieR:Automata's process today:

- It runs a wgpu device beside the game's D3D11 one, and the two share
  textures in step with the game's own rendering.
- It reads the game's scene off its draw calls: which model stands where,
  which parts of it the game draws, and through which camera (below).
- It draws that scene with our own renderer (the world, its plants and its
  characters), keeps the game from drawing it, and puts our picture and its
  depth into the game's frame: the remake view (below).
- It has a settings menu of its own inside the game, opened with F1 (below).
- It replaces the game's textures as the game creates them. That part is
  described in [textures.md](textures.md).
- It replaces chosen pixel shaders of the game with ours, which is how our
  lighting code runs inside the game's frame (below).
- It makes the game's sun shadow atlas larger (below).
- It adds ambient occlusion, which the game doesn't render, as passes of its
  own inside the game's frame (below).
- It can record one frame of the game in full, on request (below). What that
  showed about the game's renderer is in
  [render-pipeline.md](render-pipeline.md).

## How it gets in

The game imports `DirectInput8Create` from `dinput8.dll`, and Windows looks
beside the executable before System32. Our DLL is installed there under that
name. It forwards the five DirectInput exports to the real DLL (`proxy.rs`),
so input works as before, and starts a thread that installs the hooks
(`hook.rs`).

Nothing on disk in the game is modified. Removing the one file removes the
bridge. Beside it sits `na_bridge.cfg`, one line telling the bridge where
the content pack is (`config.rs`).

## How it gets called

Every DXGI swap chain in a process shares one implementation. The bridge
creates a throwaway 64×64 swap chain, reads the addresses of `Present` and
`ResizeBuffers` out of its vtable (slots 8 and 13), and detours those two
functions in place with the `retour` crate.

**The detours must be inline, not vtable swaps.** The first version replaced
the vtable pointers and the real game crashed nine seconds in, with a stack
overflow inside `gameoverlayrenderer64.dll`. Steam's overlay had already
detoured the real `Present`. When the game created its swap chain, Steam saw
an unfamiliar function in the vtable (ours) and hooked that too, and from then
on each hook's "original" led to the other. Detouring the function itself
leaves the vtable as Steam expects, and the two hooks chain. The stand-in host
can't catch this class of bug, since it has no overlay.

`D3D11CreateDevice` is detoured before any of that, because it takes
milliseconds where the probe takes about half a second. When the game creates
its device, the device's texture methods are hooked before the call returns,
so no texture is created unseen. On startup the log says so, or says what was
missed.

## How the two devices share a frame

The game renders with D3D11. wgpu runs a D3D12 device on the same adapter
(matched by PCI vendor and device ID). They meet in one texture:

- D3D12 creates it with `D3D12_HEAP_FLAG_SHARED` and
  `ALLOW_RENDER_TARGET | ALLOW_SIMULTANEOUS_ACCESS`.
- D3D11 opens it with `ID3D11Device1::OpenSharedResource1`.
- wgpu wraps the same resource with `texture_from_raw` and
  `create_texture_from_hal`.

One fence, created by D3D12 as shared and opened by `ID3D11Device5`, orders
the work. At each `Present`, on the game's render thread:

```text
D3D11  copy back buffer -> shared texture          signal fence = n
D3D12  wait for n; wgpu draws on the shared texture    signal fence = n+1
D3D11  wait for n+1; copy shared texture -> back buffer
       ...then the game's real Present runs
```

The only D3D11 calls are two `CopyResource`s and the fence calls, so none of
the game's pipeline state is touched. Everything sized to the back buffer is
dropped in the `ResizeBuffers` hook (DXGI refuses to resize while anything
references the buffers) and rebuilt on the next frame.

Any error, or a panic inside a hook, disables the bridge for the session and
the game carries on presenting its own frames.

## Testing it without the game

`na_bridge_host` is a stand-in game: same API calls, a flat clear colour, and
pixel checks on its own back buffer, at two sizes across a `ResizeBuffers`
and while minimized. If the game's archives are on the machine it also checks
the remake view from end to end: it draws a real tree model through a depth
pass, a shadow pass and a colour pass as the game does, with a flat red for
lighting, and expects the tree's pixels to come from our picture instead.

The game's back buffer is `DXGI_FORMAT_R8G8B8A8_UNORM`, one sample.

## Tracing a frame

Creating `trace.request` in the dump folder records the next whole frame into
a `trace_<frame>` folder there (`trace.rs`). The game stalls for the ten
seconds or so it takes.

The draw and dispatch methods of the device context are detoured; outside a
trace each costs one atomic load. During one, a pass is a run of draws into
the same render targets, and for each pass the trace records:

- the targets and depth buffer, each given a name (`T1`, `T2`, ...) that
  follows the texture through the frame
- every vertex/pixel shader pair, how many draws used it, and which earlier
  targets it reads: that is what links the passes into a pipeline
- the constant buffers bound on each pair's first draw (`constants.txt`)
- every write to a constant buffer, in order, with how many draws came before
  it (`buffers.txt`): how to find where and when the game sets a matrix
- an image of every target as the pass left it. HDR colour is tone-mapped;
  depth and other single-channel data are stretched to their range, with the
  real range written beside the file name

Shaders are named, not numbered: each shader object is tagged with a hash of
its bytecode as the game creates it, and `na shader-hashes` builds the table
from hash to file name. Every shader in the traces so far was found.

## Reading the scene

To draw the game's world ourselves we have to know, every frame, what the
game is drawing and where. `scene.rs` reads that off the game's own draw
calls, in three steps.

**Which model a buffer holds.** The game uploads each vertex group of a model
as immutable vertex and index buffers holding the `.wmb`'s bytes unchanged.
`na geometry-hashes` hashes every vertex group of every model into
`pack/geometry_hashes.txt` (10,890 buffers of 1,849 models). The bridge
hashes each buffer the game creates and, when the hash is known, tags the
D3D11 buffer with its model and vertex group. Nothing tracks object
lifetimes: the tag lives and dies with the buffer.

**Where a model stands, or how it is bent.** That is in the constant buffer
bound at vertex-shader slot 11 (see [render-pipeline.md](render-pipeline.md)),
and what the buffer holds depends on the vertex shader. The bridge tells the
kinds apart as the game creates each vertex shader, by the constants its
bytecode names:

| The shader names | Slot 11 holds | The scene notes |
|---|---|---|
| neither of the two below | one world matrix, 64 bytes | a placement |
| `g_WorldInstancing` | a world matrix per instance, up to 128 a draw; the buffer has room for every plant of the patch (up to 189 seen, 12,096 bytes), and the ones in view are at its start | a placement for each instance drawn: grass, bushes, rubble |
| `g_WorldArray` | bone-to-world matrices, 48 bytes each, up to 128 | the draw, with its bones: characters, cloth, whatever bends |
| `g_randSeed` as well | (and three vectors at slot 2) | the placement's sway: plants in the wind |

A constant buffer can't be read back without stalling the GPU, so the bridge
notes what the game writes to any buffer that could be one of these (the
camera's 256 bytes, or up to 8,192 bytes in a multiple of 48 or 64) as it is
unmapped, and keeps the bytes on the buffer. That happens only while
something wants the scene. Matrices written before then are read back once,
eight a frame at most, when a draw first uses them.

**What is drawn of it.** At each indexed draw call the bridge takes the
bound vertex buffer's tag and the slot 11 buffer's contents, and notes the
draw's index range against that placement or pose: as seen, in the game's
lit pass, or as casting, in the sun's shadow pass. The lit pass is the one
to read: it has everything the depth pre-pass has, and what the game lays
over its scene by alpha besides (decals), which the pre-pass never sees.
Which pass a draw belongs to is read off the render targets when they
change (a linear-depth target with a depth buffer, the shadow atlas, or an
HDR colour target the size of the scene with the pre-pass's own depth
buffer). The frame's *first* linear-depth pass is the scene's: with a
character close by, the game lays down depth for skin in a second pass
just like it, with a depth buffer of its own, and taking that one for the
scene's left the lit pass unrecognised. (`passes.log` in the dump folder
has the next few frames' target changes logged with what each was taken
for, which is how that was found.) The camera comes from the `SceneBuffer` bound at the first such
draw, and the way to the sun from the game's shadow constants.

Which buffers are bound comes from the game's own calls: `IASetVertexBuffers`
and `VSSetConstantBuffers` are followed for the game's immediate context.
What they said is forgotten at every frame's end, at `ClearState` and at
`ExecuteCommandList`, and D3D11 is asked instead until the game binds again.

A buffer written while nothing listened is read back from the GPU the first
time a draw needs it, eight a frame at most. That matters for whatever
holds still: an item box's bones, a patch of grass's instances and a
building's world matrix are written once, when they are made, and never
again. (Before this, switching the view off and on left all of those to
the game for good.)

A draw is answered with its model in all three passes, which is how the
remake view knows what to keep the game from drawing. When the game's lit
pass is over the frame's notes become the scene: a list of placements, each
a model, a matrix, the parts the camera sees and the parts that cast
shadows, and a list of posed draws.

Costs, measured in the game with 1,700 to 1,900 draw calls a frame: 0.7 to
1.0 ms of CPU per frame for the draw calls, about half a microsecond each,
and 0.27 ms for the 600 buffer writes it keeps. (One draw in sixteen is
timed, so that the timing isn't what is measured.) It was 0.9 microseconds
a draw before three changes made together: the bind calls followed in place
of asking D3D11 at every draw, a cheaper hash for the frame's tables, and
the sparser timing. Most of what is left is the first draw of each pair of
buffers in a frame, which reads the tag and the kept bytes afresh.
While nothing wants the scene, a draw call, a bind call and a buffer write
each cost one more atomic load.

With dumps on, the log also names the models whose placements changed most
from frame to frame. That is how the game's sky sphere and the sword on the
character's back were found to be new placements every frame.

## The remake view

`remake.rs` puts the pieces together: what the game draws, drawn and lit by
our renderer (`na_render`, the same code as the viewer), inside the game's
own frame, **and not drawn by the game**. The sky, effects, anything
see-through, the image filters and the interface are the game's, and sit on
our picture as they would on the game's own.

### Who draws what

The game draws its scene three times: a depth pre-pass, the sun's shadow
maps, then the lit scene. Of a model that is ours, the game is kept from
drawing anything in the first and the third: the draw call is read, and
then not made. So D3D11 neither rasterises nor lights what our renderer
draws. What isn't ours (the sky sphere, a model still loading, geometry
the bridge doesn't know) the game draws as ever, depth and all.

A model is ours once it is loaded and the game draws it in a way we can
follow: every index range it draws must be whole batches of the model, and
a draw bent by bones must be of batches that have bones. One that isn't
goes back to the game, whole, with a line in the log saying which and why.
The list of what is ours changes only between frames, so the game's
pre-pass, its lit pass and our picture always agree on it.

### How the picture gets in

- The game's lit pass is over when the game stops drawing into the lit
  scene's targets and goes elsewhere. (It also binds them once before its
  depth pre-pass and draws nothing: that visit doesn't count.) By then its
  draw calls have said everything about the frame, and our renderer draws
  it: scene-referred light in the game's units, and its depth in the game's
  terms, into two textures both devices share.
- One draw on the game's device (`takeover.rs`, `remake_put.hlsl`) then
  writes our colour into the game's lit scene, our depth into its depth
  buffer, and its "linear depth" into the target its pre-pass writes, which
  its effects, its image filters and our ambient occlusion read. Depth is
  tested "this or nearer" against what the game itself drew, so a model the
  game still draws stays in front of ours where it is in front.
- From there the game goes on as if it had drawn our picture itself: its
  sky shows where we drew nothing, and what it draws next is tested against
  our depth and laid over our colour.
- With a split set, the game's own draws of what is ours are made after
  all, clipped to the left of the split (a scissor rectangle, on a twin of
  whatever rasterizer state the game has set), and our picture goes in
  right of it. Left of the line every pixel is the game's own, right of it
  ours.

Depth crosses between the devices in a 16-bit float texture, because a
texture D3D11 and D3D12 share can't be wider (a 32-bit float pair was
refused). Each value is stored as two half floats to be added, the nearest
half float and what that left out, which is good to 22 bits; and the value
stored is 1 minus the game's depth, a small number wherever it matters.

If the game ever goes on drawing what is ours after the picture is in
(a lit pass in two parts), those draws would have no depth to test against.
The bridge counts them, says so in the log (`TROUBLE`), and from the next
frame puts the picture in one visit later. It hasn't happened.

### What our renderer draws

- When first switched on it starts a thread that builds the renderer's
  pipelines (1 s), opens the game's archives, and then loads models on four
  threads as the scene names them. The game's render thread never waits for
  any of it; until a model has arrived the game draws it.
- Each frame, placements that draw the same parts of the same model become
  one instanced group. Our renderer draws the meshes the game's lit pass
  drew, no more: of a world tile only the pieces the game had in view. At
  which level of detail is the next section's business.
- A material with `g_Decal` (road damage, stains, posters) is laid over the
  rest by its albedo's alpha, after everything opaque, as the game does it.
  Before, these were the game's: lit by the game on top of our picture,
  which showed as patches and doubled surfaces.
- A cut-out is cut where the game cuts it: alpha below 0.8, in every one of
  the game's shaders that cuts.
- Plants are the next section's.
- A skinned model is drawn straight from the game's bones. Every skinned
  draw's bone rows go into one buffer for the frame, each draw says where
  its rows begin, and `vs_skinned` blends up to four bones a vertex as the
  game's shader does.
- An unlit material (`CNS`: screens, lamps) is its colour times the
  material's `g_Intensity`, as in the game's `ps_cns_*`.
- **Only the faces that look at the sun cast**. The game's shadow pass
  culls back faces, so a surface of one side turned away from the sun
  casts nothing in its picture. Our casters leave out the same faces
  (CASTER_CULL in shadow.rs, `back`). Rays towards the sun don't (RAY_CULL,
  ray flag 0x20, `away`): they pass by the faces they meet from behind, so
  that a ray that leaves its surface not quite far enough up doesn't meet
  that surface; the ray world has a roof's ceiling as well, which stops
  them. With the maps' rule a rooftop the game shows sunlit was in shade
  all over (2026-10-20). shadows.cull (`none`, `back`, `front`) and
  shadows.raycull (`none`, `facing`, `away`) in the dump folder switch
  them while they exist. Settled on 2026-10-20 in a ruined building of the desert's
  housing (`wd3/g31318`), whose shadow in the game comes from its `SHADOW`
  LOD alone, a closed box about it: the game's picture is dark inside and
  its nearest shadow map dark all over. Ours had the other faces
  (`front`), left out the box's top and kept its bottom, and lit the floor
  inside. `na sun-probe <data> <trace> <x,y,z> <dx,dy,dz> [pass]` showed
  it: what a trace's draws put between a point and the sun, and from
  which side the ray meets each (the box's top from the side its winding's
  normal points to, as a ray from above meets a floor). The other faces
  had been chosen on 2026-10-19 at a pillar a one-sided surface above it
  shaded in ours and not in the game's; no placement in the traces is
  mirrored, so if that comes back the surface is to be looked for with the
  probe. (Before finding that, two
  other suspects were ruled out there: the game's per-mesh g_ShadowParam.x,
  which keeps the sun's shadow off a mesh in ps_fp_pbs00 but was 0 on every
  one of 1,932 parts read, and casters the game puts only into its far maps.)
- The scenery's shadow casters are the parts the game has put in its own
  shadow maps over the last 30 changes of scene; ours are cached. Whatever
  doesn't hold still (characters, plants, everything instanced) is drawn
  into our shadow maps afresh: the nearest every frame, the second every
  other, the third every fourth, the last every eighth. These too are kept
  a while after the game last cast them, because the game puts a thing in
  its own shadow maps in some frames and not in others (its list of
  casters was another in half of all frames on a walk, 2026-10-13): a
  plant that sways or stands in a row for 12 changes of scene where it
  stands (`FLEETING_KEPT`), a part of a model that moves about or is bent
  by bones for 8 frames wherever the model is now (`ROAMING_KEPT`). Taken
  as they came, a swaying tree's whole shadow was there one frame and gone
  the next, with ray tracing or without.
- Our renderer lays depth down first and lights only what shows. The sun's
  visibility is then worked out once a pixel in a pass of its own, with one
  of sixteen filter kernels by where the pixel is in its 4x4 block, and
  averaged over each pixel's 4x4 neighbours on the same surface. That is
  what took the dot pattern out of our shadows: without temporal
  anti-aliasing to hide it, one kernel a pixel showed as a screen of dots
  over every penumbra.
- Our light is matched to the game's by two numbers, both measured across a
  split: a gain of 10 from our values to the game's, and a quarter of a
  real sky's light for the game's shade.
- Our sun is as strong, and of the colour, the game's own is where the
  camera stands: `g_lightColor`, from the constants the game's lit shaders
  are given (`PSParamBuffer1`, pixel-shader slot 2). It is (8, 7.2, 6.4) on
  the clear day ours was matched to, and nothing indoors, where ours then
  casts no shadows either and the sky's light is cut to an eighth. Before
  this our sun shone at full strength inside the Factory.
- The game's light shafts (`vle*`) are left out while the view is on. They
  are worked out from the game's depth pre-pass, which no longer holds what
  is ours.

### Plants

The game draws plants with shaders of their own (`vs_plant*`,
`ps_fp_plant*`), and four things about them have to be done as it does them
or they look wrong.

- **Wind.** A plant's vertex shader moves each vertex along its normal by
  `(cos(phase - cycle * |world position|) + 1) * power * red`, where red is
  the vertex colour's (0 at a blade's foot, 1 at its tip) and power, phase
  and cycle are the first of three `g_randSeed` vectors the game writes for
  every draw (the other two carry a push, zero when nothing pushes, and the
  wind's direction). Ours does the same (`swayed` in `model.wgsl`), with
  the seeds read **per draw** and kept by placement and material
  (`Winds` in `remake.rs`): a tree's two kinds of leaves and a tile's ivy
  and its weeds have their own power and speed. Kept per placement, as
  they first were, bushes swayed twice as far as the game's and ivy not at
  all (a tile's first draw isn't a plant's). Only batches whose material is
  a plant's are moved: a trunk's vertex colours mean something else, and
  the same seeds made trunks swell. Shadows are cast by the plant as it
  stands in the wind, as the game's shadow pass has them (its
  `shadowcast_vs_*` have plant variants), so what sways is drawn into the
  shadow maps afresh.
- **Leaves stored as points.** The game's second plant shader (`Plt01`
  materials, `vs_plant01`, vertex layout 0xc) stores every leaf as a point,
  each corner carrying where it lies from that point as the camera sees it,
  and spreads the leaf out in the vertex shader, towards whoever looks (in
  the shadow pass, the light). Drawn without that, those trees (`bg2043`,
  an elm with 30,000 leaf triangles) stood bare. `card_corner` in
  `model.wgsl` does it; `na cards <data folder> <model>` shows which
  batches are such.
- **Light.** The plant shader doesn't divide diffuse sunlight by pi as the
  others do, lights the far side of a leaf by a colour from the material's
  table (`g_LUT`: across, which side the sun is on; down, how thick the
  leaf is, from the mask's blue), and takes no occlusion from the mask:
  blue is thickness there. Read as occlusion it turned grass in shade
  black.
- **Ours, beyond the game's.** Trees lean a little in a wind of our own and
  sway about that lean, from the tips of their branches down, each in its
  own time (`lean` in `remake.rs`, `bent` in the shaders: at most one part
  in 150 of the tree's height); the game's stand still but for their
  leaves. And plants are shaded as plants: darker towards a tuft's foot and
  a bush's inside (the vertex colour's red again), their normals leaning
  towards the sky so that a bush reads as a mass and not as so many cards,
  and no two placements quite the same green.

Measured against the game's own picture, eight consecutive frames each
(`burst.request`), where the character stands in two bushes with ivy
beside: the share of 12-pixel blocks that move a pixel or more from one
frame to the next is 7.0% in our bushes and 6.2% in the game's, and 10.4%
in our ivy and 11.0% in the game's. Before, 10.4% against 4.9%, and 0%
against 15%.

`remake.debug` holding `sway` colours everything by how far the wind has
it from where it stands (grey: not at all; blue through green and yellow to
red at 20 cm). `sway.log` in the dump folder has the seeds of each kind of
swaying draw logged for six frames.

### New vegetation

The game's grass is grown blade by blade ("Grass" in the menu; `off` is the
game's own). Flowers, ferns, reeds and ivy are the game's either way.

**Trees and bushes** are the game's. A pack may hold replacements for them,
`flora/<model>.flora` (`na_formats::flora`: meshes at as many levels of
detail as the game's model has, each vertex with how far the wind may move
it) with their textures beside them, and the menu then has "Trees" and
"Bushes" rows; none come with this repository. The bridge loads a model's
`.flora` with the model, and draws it wherever the game places that model,
at the level the game picked there. The great twisted trees grown over the
buildings are never replaced, whatever a pack holds.

**Grass** is `na_render::grass`. The game's grass is three models
(`bg/bgd000`, `bgd001`, `bgd010`), each a patch a few metres across. From
each, once, are read where its blades stand and how tall (every blade or
card becomes roots along its foot, 6,144 to a patch, shuffled), and the
colour of its texture at the foot and at the tip. A patch is then one
instance, and every vertex of every blade is worked out in the vertex
shader from its number: which root, how tall, which way it leans, where the
wind has it. So the grass stands exactly where the game's stood, in its
colours, and nothing of it is stored but the roots.

Fewer blades are drawn further off, each a little wider: a patch's roots
are in an order that makes any first few an even scattering, the shader
keeps the first so many (all of them to 10 m, 14% by 85 m), and a blade
about to go shrinks into the ground first, so nothing pops. Patches are
sorted by distance into four bands each frame, and a band draws only as
many blades as its nearest patch keeps. Blades cast shadows into the two
nearest shadow cascades (which are redrawn often enough for what moves), in
the same wind, turned to face the light and never narrower than a texel.

The `grass` setting is how much of this is done: `off` (the game's
patches), `low` (a quarter of the blades, no shadows of their own),
`medium` (half, with shadows), `high` (all, with shadows).

**Kinds of grass** (`grass_type`, "Grass type" in the menu, a "◀ name ▶"
selector; 2026-10-19), each a set of numbers in `grass_kind` in
`grass_blades.wgsl`: `lush` (the blades above, in our fresh greens; `tall`
in older files), `dark` (our blades in the game's own colours, measured
below; `tall_dark` in older files), `dry` (straw and tan, green low down,
stiffer), `windswept` (a third taller, thinner, leaning nearly twice as
far, all combed the wind's way, twice the sway), `original` (the game's
own grass in colour and shape: drawn beside the game's patch model in the
viewer, that is some 350 long blades to a patch where ours grows 6144,
twice as broad, a third taller, arching over and crossing, one near black
beside the next bright; only that 6% of the blades is drawn, so it is the
cheapest) and `varied` (each stretch of the world some sixty metres across
one of lush, dry, original or windswept, by noise over the ground, going
over softly into the next). Meadow flowers, seed heads, weeds' broad
leaves and a tussock kind were tried and taken out.

A short grass was tried the same day and taken out again. Grown about the
game's patches it was sparse tall grass (the game paints most
of its short grass on the ground, so a field has few patches); grown on a
grid wherever a map of the ground from above found grass-coloured ground,
the map was drawn (16 to 77 placements) but no grass
showed, first under the structure that hangs over the City Ruins' fields
and then with the map's ceiling 15 m above the camera too.

**Colour and surface.** No two blades alike: each is tinted by two scales of noise
over the ground (about 5 and 17 m), which run from deep blue-green through
our green to olive and yellow, and by its own number; a few blades (more
where the grass is yellower) go to straw from the tip down, and others
brown at the tips. `tall_dark` was set by measuring the game's grass beside
ours in the overgrown city (2026-10-19, same view, linear light): the
game's middle brightness was 0.055 against our 0.085, its brightest tenth
seven times its darkest (ours five), and its blue half its green (ours two
fifths). `tall_dark` is two thirds as bright, a third bluer, with each
blade's brightness spread from 0.55 to 1.4, and its foot near black.

**Light on a blade** (2026-10-20). A blade is drawn turned most of the way
to face the camera (one seen edge on would be nothing), and it used to be
lit so too, its normal pulled halfway up towards the sky: every blade took
the same light and a lawn read as one soft tone, fur more than grass,
beside the game's, whose blades catch the sun or stand edge on to it. A
blade is now lit as it grows (`grass_blades.wgsl`), the pull up is a third
near and grows to the old 0.6 forty metres off, and its waxy skin gives
back a GGX glint (Fresnel from 0.05, roughness 0.45) in place of a faint
sheen. In the meadow by the A2 save the middle brightness came to 0.409
against the game's 0.417 (0.388 before), and the change from one pixel to
the next across the lawn to 0.12 (0.094 before; the game's sparser blades,
with the ground between them, 0.079).

**What it costs.** Measured in the game at 2560x1440 on 2026-10-12 (save
slot 3, 52 patches of grass in view): up to `medium` the grown grass costs
no more GPU time than the patches it replaces, and `high` about 0.4 ms
more. That place has one kind of grass; a meadow will cost more.

**In the shade** the game paints its grass nearly black (measured beside
ours in the same frame: about a sixth of the brightness of the concrete it
grows from). The grown grass doesn't follow it there: it takes the sky's
light undivided by pi, as the game's plant shader takes the sun's, with
less of the sky's blue, and its foot is lighter than the game's.

The viewer shows it: `na_viewer bg/bgd000 --grass 0.5` grows a model's grass
(`--grass-kind` and a kind's name, `--grass-tall n`).

### Shadow quality

"Shadow quality" in the menu (`shadows`) is the size of our four shadow
maps and how many taps soften an edge: `low` 1024 pixels a side and 12
taps, `medium` 2048 and 16, `high` 4096 and 24, `ultra` 4096 and 32 with
the nearest map drawn tighter about the viewer. Changing it makes the maps,
their pyramids and the casters' pipelines over, which takes a moment.
Measured by the fence at 2560x1440 with grass at `high`: the maps cost 0.6
ms of GPU time a frame at `medium` and 1.1 at `high`.

Three things were wrong with the shadows' filter and are changed. A
penumbra could be asked wider than its taps could carry, which is noise;
it is capped lower. The far cascades, whose texels are a hand or a foot
wide, had six taps over 1.4 texels, which showed the texels as a
staircase; they have twelve or more over 2.3. And the pass that averages
the sun's visibility over each pixel's own surface found no neighbours on
something thin (a blade, a wire), so one kernel's noise came through as
lit specks in the shade that shimmered as the thing moved; where fewer than
six of sixteen neighbours are its own, the others now make up the number.
Grass asks the shadow maps itself, once a vertex.

**A near thing's shadow across a far thing's** (2026-10-13). The filter
takes a shadow's width from the highest thing about the place, which it
finds in a pyramid of the map's least depths. Where a wire fence's shadow
crossed the soft shadow of a girder ten metres up, the fence's was
smeared as wide as the girder's. So a
shadow wider than two and a half texels is now asked in two parts
(`pcss_cascade`): what is more than four tenths of the way up to the
highest thing shades softly, by the map compared a little above the
surface's own depth; what is nearer shades sharply, by a small kernel.
The first try of that multiplied the two as if a tap that the high thing
stops said "nothing near is in the way". A map holds only the highest
thing over each texel, so it says no such thing, and a figure standing
behind the fence had the fence's mesh in light across its shadow. The near
part is now the share, of the taps the high thing doesn't stop, that
nothing stops at all.

The sun's disc is taken two and a half times as wide as it is
(`SUN_WIDER` in `shadow.rs`), for the maps and the rays alike: at its real
width a shadow's edge two metres from what casts it is a centimetre, a
line of single pixels, and with nothing to smooth the picture over time
that is a staircase.

**Ray-traced shadows of cut-outs, and kept over frames** (2026-10-20). With
rays, the nearest maps had held what no ray could be sent against: leaves,
wire, grass. Rays now stop at a cut-out by its mask (see "Light in the
shade", what the rays see), so the nearest maps no longer draw the
cut-outs that hold still and have triangles (`GpuMaterial::traced_cut`).
What sways (the `fleeting` list: the ray world has it still), leaves stored
as points, what bones bend, and grass stay the maps'. And the sun's
visibility is kept from frame to frame: the frame before's sun mask is
copied aside, and the pass that averages each pixel over its own surface
takes three quarters of what the same place had then (found by the frame
before's view, `prev_view_rel` and `prev_eye` in the frame's uniform), as
far as that lies within what this frame's pixels about it vary by (so a
moving shadow, or what comes into view, doesn't trail). The rays towards
the sun are turned another way each frame (by the golden ratio, `counter`
in the frame's uniform), with or without our smoothing, so that the few a
pixel sends add up over frames; the maps' kernels still turn only with
smoothing on. In the viewer, still, leaf shadows came out smooth where a
single frame's were grainy, changing by 0.04 of 255 a frame. What it costs
grows with the leaves: in the meadow by the A2 save at 2560x1440 the sun's
visibility took 2.9 ms without rays and 5.8 with them at `high`.

What was wrong at `low` next (2026-10-20), and why. *White outlines*
along the foot of walls and round rocks, and *lit grains* on bushes and on
the character: at `low` one pixel in four sends rays and the rest take the
senders' answers from their own surface; where fewer than three senders lie
on it (an edge, a leaf, a blade) a pixel took all sixteen alike, and a
surface turned from the sun, which sends none, answered "nothing in the
way". It now answers "in the way", and a pixel short of its own senders
weighs each by how like its own surface's depth the sender's is. *Swaying
cut-outs shadowed twice*: the ray world has what sways (`fleeting`) still,
so its cut-outs keep no mask there and the rays pass them; their shadow is
the maps', which sway. *Rooms behind windows lit*: in both modes, with
`ambient_light = sky`, which lights a room as it lights the open (with the
game's ambient light, or global illumination by rays, they are dark as in
the game's picture); the sun itself reaches few of them. The maps hold of
the apartment block only the parts the game drew into its own maps (each
placement's `cast`); scenery the game draws but never casts at all now
casts ours by what the camera has seen of it (none at the A2 save: its
block is cast in part). And the game casts into its maps only the parts
each of them needs (culled to its boxes), which left holes in ours: the sun
fell through the apartment block onto the planes behind its windows and,
in its shadow, onto whole leaf cards of a bush ("light on the bush ... it's
just shadowing the entire vertex"). What holds still now casts whole: at
the level the game drew it at, everything of it that casts and shows, or
its `SHADOW` proxies as the game cast them where it has those
(`GpuModel::whole_of`); the rays had the block whole already.

**Shadows, second pass** (2026-10-20). Tried in the viewer at four views of the City Ruins
(numbers: how much the shadow view changes from one frame to the next,
of 255) and in the game at the A2 save's meadow.

- *Lit specks in shadow* (maps, and the cut-out maps with rays). The
  filter's search for what stands in the sun's way allows for the
  surface's own plane falling away within the search; for a surface lying
  along the sun's rays (a wall with the sun high, the side of a limb, a
  blade, or any pixel whose plane the depth gives wrongly) that allowance
  had no end, nothing was ever found, and the pixel was lit outright in
  the middle of a shadow. It is now held as the filter's own bias is
  (`blocker_min`). In the viewer, scattered specks in every building's
  shadow (most on leaves) are gone.
- *Soft edges the same in every map.* The nearest map's taps reach six
  centimetres at most at `ultra`, so a building's shadow there was sharp
  and beyond it soft, and sharpened as one walked up to it. Where what is
  in the way stands high enough for its shadow to be wider than that, the
  wide part of the shadow is now asked of the second map, and only what
  stands near above the surface of the first (`pcss_cascade`). Modelled
  first (a building's edge at 20 m now matches its true soft edge; a wire
  or a figure under a girder keeps its sharp shadow), then seen in the
  viewer.
- *The average over each pixel's surface* is by the surface's plane, not
  by depth alone: a wall's pixels by the corner of a floor no longer give
  the floor the wall's shadow, and a surface seen along its length finds
  its own pixels. Where a pixel has fewer than four of its plane about it
  (a blade, a wire), those of about its depth make up the number; the
  earlier fallback took in everything round about and gave thin things
  the shadow of what was behind them.
- *Rays added up over frames.* One frame's rays are noise in every soft
  edge. Each pixel now keeps what its own rays found over the frames
  before (up to 24 rays' worth), at the same place (the frame before's
  view, checked by distance), and adds this frame's; what is kept is held
  within what this frame's rays five by five about it found, give or take
  how much they vary and how few they are, so a shadow that moves leaves
  no trail. Each pixel's rays follow a four-dimensional low-discrepancy
  sequence (where on the disc, where in the pixel), started from a hash of
  the pixel: with direction and spot on one step, or seeded by a smooth
  pattern, soft edges came out doubled or crossed by fine lines. `low` no
  longer shares a sender's rays eight pixels square (the blocks and stripes
  on a figure's legs): one pixel of each two by two sends, another each
  frame. Frame to frame change in the viewer: `low` 0.15 to 0.08, `medium`
  0.21-0.23 to 0.05, `high` 0.13-0.15 to 0.06; and with the maps, where the
  rays end, a pixel's sun is now `free + gated * rays` worked out after the
  rays are added up (the band where the rays fade out had the two
  multiplied twice).
- *Cheaper*: the two-part filter asks its wide kernel a second time only
  where the small one knows too little (same picture, fewer taps), and the
  light through a leaf from behind asks the maps eight taps (it was a whole
  soft-shadow filter per leaf per pixel).
- *Found on the way*: with ray shadows or global illumination on, the ray
  world's table of triangles' colours doubled past the 128 MB a shader may
  see of one buffer after a long walk, and every pass reading it failed
  from then on: our picture stood still while the game went on. It is held to the
  device's limit (`rt::World`); a model that doesn't fit takes its
  materials' colours, and the log's rays line counts those.

Measured in the game at the meadow, 2560x1440, `shadows = ultra`, global
illumination off: the sun's visibility 1.5 ms with maps alone, 2.15 with
rays at `low`, 2.9 at `medium`, 3.3 at `high`. The log's GPU time now
gives the bounced light (or global illumination's rays, 1.55 ms there at
`low`) apart from the sun's visibility; they were one figure.

Still as it was: with rays, a blade of grass takes the shadow of what is
solid from the third map (its texels a hand wide there, and what moves
drawn into it every fourth frame), since grass isn't in the ray world and
a ray from every blade's every point would cost more than the grass.

### Light in the shade

Three things decide what a surface looks like where the sun doesn't reach
it, each with a setting of its own.

**The game's own ambient light** (`ambient_light = game`, "Ambient light"
in the menu). Every lit draw of the game's is handed the light of its
surroundings in a constant buffer, `SH`, at pixel-shader slot 6: for each
of red, green and blue, how much arrives from everywhere and how much more
from one side than the other (`g_R_Coeffs` and the like), and a rate
(`g_CubeBlendRate`). Our shaders work it out for a surface's normal
exactly as the game's do (`surroundings` in `atmosphere.wgsl`, from
`ps_fp_pbs00`). So the shade is as bright, and the colour, the game's
artists made it for the place, and dark indoors; with `sky`, it is lit by
our own sky alone, the same everywhere, by the "Sky light" amount. What a
surface mirrors of the sky is dimmed where the game's ambient says the
place is darker than the open.

**The buffer is each draw's own, and says which of two lights the draw
has.** In a frame traced in the forest (2026-10-13) every draw of scenery
(walls, ground, plants, water) had all three colours zero and a rate of
(0, 1, 0, 1): no measure, the cube maps in full. Every draw of the player
(skin, hair, clothes) had numbers like 0.21 / 0.17 / 0.05 and a rate of
(1, 0, 0, 1): a measure of where she stands, and no cube maps. So the
bridge takes it by kind (`note_ambient`, `make_ambient` in `scene.rs`):
every lit draw of a thing bent by bones is asked and keeps its measure
for itself (`Posed::ambient`, `PosedDraw::light`), those measures are
averaged for the frame, and draws of scenery are asked until one lit by
the cube maps has said what share of them it has. Our shaders light a
thing bent by bones by its own measure (`own_r` in `atmosphere.wgsl`),
whatever else moves about (a model that isn't scenery: a weapon, a crate;
`Instances::measured`) by the frame's average, and everything else by the
cube maps (with only one of the two, everything by that one). Until then
one reading, at the frame's first lit
draw, served the whole scene, and the first draw isn't the same thing
every frame: standing still, the whole picture went between three levels
of brightness from frame to frame (115, 100 and 96 of 255 over a burst of
sixteen frames), lit as a wall in one and as a character in the next.
Gives up: a thing that moves about without bones has the average of the
characters' measures, not its own.

**At the Factory entrance that buffer holds nothing** (2026-10-13: every
colour zero and `g_CubeBlendRate` (0, 1, 0, 1) at the frame's first lit
draw: a draw of scenery, as it turned out), and ours falls back to the sky
there, which the log says
("surroundings: ... ours is the sky's"). The rate's first number is what
the game multiplies this light by, and its second what it multiplies the
light of its reflection cubes by (`g_CubeTexArray`, `t18`: 128 cubes of 16
texels a side, picked a pixel at a time by a compute pass): out of doors
the game's light in the shade is those cubes' lowest mips, not this buffer.

**The game's cube maps** are read, and are what lights the shade when
`ambient_light` is `game`. How the game uses them, from its shaders
(`SelectCubeTex.cso`, `ps_fp_pbs00`):

- Each cube map stands for a box of the world. A compute pass before the
  lit pass is given the list of them (`g_CubeInput`, compute slot `t1`:
  ninety-six bytes a cube, its place, a matrix from where the camera sees
  a thing to the box's own axes, and half the box's width along each) and
  writes, for every pixel, the two boxes the pixel is in or nearest and a
  weight for each (the squared distance outside the box plus one, each
  weight the other's share of the two): `g_CubePixelBuffer`, thirty-two
  bytes a pixel, 118 MB at 2560x1440.
- A lit shader adds to a surface's colour the two maps' lowest level (one
  texel a side) looked up along the surface's normal, by those weights,
  times `g_CubeBlendRate.y`; and for what the surface mirrors, the two
  maps along the mirrored ray at a level that rises with its roughness.

Ours does the same with its own depth: the bridge keeps the list as the
game makes it (an immutable buffer made anew every frame, and more than
one a frame, so the last few are kept by their addresses and the one bound
when the compute pass is dispatched is taken), puts the boxes in the
world, and hands them all to the renderer (`Scene::cubes`, up to 128).

A pixel weighs only the boxes that can be its nearest two. Weighing all of
them in every lit fragment, as the game's compute pass does once a pixel,
cost 9 ms a frame at 1440p where there were 60 (the City Ruins, 2026-10-27:
19.9 ms of GPU against 11.4, the same picture). A grid about the eye, 8 m
cells, 1 km across and 256 m up (`CubeGrid` in renderer.rs,
cube_grid.wgsl), lists for each cell the boxes that can be nearest
anywhere in it, at most eight; it is built again when the eye has gone
64 m or the boxes changed. Outside it, or where more than eight can be,
a pixel weighs them all. `remake.skip` in the dump folder holds a number
whose bits leave pieces of the lit pass out, for timing (`skipping` in
frame.wgsl); 1 weighs every box again.

Putting them in the world takes no camera. The list gives each box's
middle in the world; the camera's own turn is in every one of its
matrices, and is what most of them share, since nearly all the boxes stand
square to the world's axes (`cube_boxes` in `scene.rs`). A camera read
from the pass could be a frame behind the list, and then every box shifted
as the camera turned.

**The game changes its cube maps all the time** (hundreds of changed
readings a minute by the fence, 2026-10-13). They are Enlighten's: the
game ships `data/Enlighten` (364 files) and shaders named
`enlightencubealbedo*`, and no pass of a traced frame draws into `t18`,
though it could be drawn into. How often they change goes with the
player: none in twenty seconds of standing, up to thirteen changed
readings a second on a walk through the forest. The list of boxes is
steady meanwhile (the same 47 numbers at the same places in nine lists
over five minutes). So they are read all the time: four are copied on
the GPU into a texture the CPU can read, which is looked at two frames
later without waiting for it, and then the next four: the cube nearest
the camera every time, two of the eight next nearest in turn, one of the
rest in turn, and any that has never been read before all of those
(`cubes_in_turn`). With one of all the others in turn, a map two boxes
away was a second and a half behind the game's and came up to it in one
step. A reading isn't always taken (`judge` in `scene.rs`): on a walk
between two places, forty-four readings in ten seconds differed from the
one before by more than a quarter of the map's brightness, some by all of
it. So a reading within a quarter of the map held is taken as it comes;
one further off, or the first of a map never read, is kept and taken only
if the next reading (two frames later) says the same to a tenth; and one
that is wholly black is a map the game hasn't made yet, and is never
used. The log says with each report how many readings were taken as a
change and by how much, how many were held back, and the first dozen
large ones one by one. A box counts for the lighting once the map the
renderer holds under
its number is that cube's own. (An earlier build read them every ten
seconds once they looked settled, and a place's light then changed late
and at a stroke.) The renderer's lit shaders find the two boxes for each
pixel themselves (`find_cubes` in `frame.wgsl`). The log says how many
there are and how often one changed ("cubes: the game has 24 cube maps
near here; ours has 24 of them ...; the game has redrawn one 946 times").

Measured by the fence (2026-10-13, linear, of full white): a stone slab in
the shade was 0.056 / 0.052 / 0.070 in the game's picture, 0.038 / 0.037 /
0.057 under our sky alone and 0.062 / 0.057 / 0.078 with the game's cube
maps: the game's colour to the hundredth, a tenth brighter (ours still
mirrors its sky on top). It costs nothing that the timings show. The
undersides of the road's deck and its beams stay a quarter darker than the
game's whichever lights the shade: that isn't the ambient light, and isn't
explained.

**Ray-traced shadows and occlusion** (`ray_shadows`, `ray_occlusion`; off
by default; on a graphics card that traces rays). The renderer keeps the
frame's shadow casters as one structure rays can be sent into
(`rt::World`; what bones bend is bent for it by a compute pass, the
vertices each draw's indices name and no others: 91,600 for the 26 draws
at slot 3's start, where bending each draw's whole vertex group was
679,165): a bottom level for each model, built once, of what each
placement casts into the shadow maps (the batches the game drew there, so
no hidden helper or unshown variant), without cut-outs and decals; and one
more bottom level, built anew every frame, of every posed draw as its
bones bend it (a compute pass writes the bent vertices, `rt_bend.wgsl`).
The pass that works out each pixel's light before the lit pass
(`sun_mask.wgsl`) then sends rays to spots of the sun's disc: at `low`
two from one pixel of each two by two (another one each frame), at
`medium` one from every pixel, at `high` two from every pixel, each from
another spot within its pixel; and from one pixel in four 1, 2 or 4 about
the surface (2.5 m, weighed by the root of how far each gets, never
darker than 30%). The rays towards the sun are added up over frames, a
pixel at a time (`sun_rays_temporal.wgsl`, see "Shadows, second pass"
below); those about the surface are shared among the pixels round about
on the same surface, eight pixels square, which holds each of the ways
their rays go once.

**With rays, the rays are the shadows of everything solid.** The nearest
two shadow maps are then drawn with only what no ray can be sent against
(leaves, wire, grass: cut-outs, or no triangles at all), and a pixel's sun
is what gets past both, worked out pixel by pixel before the blur. The
maps that reach further hold everything as before, and take over where
the near ones end; so do the fog's shafts, the grass's own shadows and the
light through a leaf, which ask the maps and not the rays. The first
build took the lesser of the rays and maps that held everything: one
thing was then shadowed twice, softly by the map and sharply by the ray,
and the soft one showed as a halo round the other. What the
rays found about a surface dims the light of its surroundings.

Measured by the fence at 2560x1440 (2026-10-13): two sun rays +0.6 ms of
GPU time, two more about the surface +1.9 ms, and 0.6 ms of CPU for the
38 to 55 posed draws; 60 frames a second kept. The first try sent rays
from every pixel (+9 ms for the occlusion alone) and built the structure
of every mesh a model holds, which shadowed the ground with things that
aren't shown.

**The graphics card's memory** is shared by the game's own device and
ours, and on an 8 GB card there is none to spare: once the game's process
is over what Windows lets it have (6.7 to 7.25 GB there), the card pages
and every frame takes 40 to 160 ms whatever is drawn, until the game is
started again. Three things did that on 2026-10-13, and are mended:

- A ray-tracing bottom level for every different set of parts the game
  drew of a model (it culls a tile's parts for each of its shadow maps,
  frame by frame): 7.7 GB after minutes of walking. Then one a model, made
  over whenever a new part turned up: 50 ms a frame of building for most
  of a minute. Now one a model, built once from the model's own list of
  casters, 300,000 triangles' worth a frame at most (`rt::World`).
- Nothing the bridge had loaded was ever let go, and every model had its
  own copy of every texture, though the game's models share them by the
  hundred. Two minutes of walking took our renderer from 1.6 GB to 3.9 GB.
  Textures are now shared (`texture::upload_shared`), and a model is let go
  12 s after it was last in the scene and loaded again if it comes back
  (`Remake::let_go`); the game draws it itself meanwhile. Over six minutes
  of play afterwards the process stayed at 4.4 to 4.8 GB, ours at 1.3 to
  2.2 GB, with 31 to 69 models loaded and 311 let go.
- wgpu was asked for memory in large blocks, and had a gigabyte set aside
  that it didn't use; it is asked for small ones now.

The log has a `memory:` line with every report (what the process holds of
the card's memory and may, and what of that is ours), and a `memory.log`
file in the dump folder lists once what ours is in, the largest first.

Textures, 2026-11-04 (with 4K replacements): measured at one spot of
save slot 3, our models' textures went from 563 MB to about 450 MB, and to a
seventh of their size in far views, with the picture the same:

- A texture goes to the GPU only once a material slot of ours names it
  (`GpuModel::upload`): a model's archive holds others we never read.
- Textures are shared by what they hold (`texture::content_key`), not by
  the game's number: 3344 of the game's 15362 images are stored under two
  numbers or more.
- Textures of 1024 or more a side are streamed (`texture::Streamed`,
  `na_render::stream`): the GPU holds only the mips that what is drawn
  reads, the rest waiting in system memory (so the game's process holds
  about half a gigabyte more of that). Every 4 frames each placement's
  batches say which mip their textures are read at from where the eye is:
  the densest triangle of the batch, the nearest point of its bounds, the
  screen's corner and the mip bias, then 1.5 mips sharper (an anisotropic
  sampler can read a mip sharper than the footprint's short axis). More
  is uploaded at once on a thread of its own; less is let go after 3 s.
  Characters (posed), plants' light tables and cut-outs' albedo (which the
  shadow maps read from the sun) stay whole. Checked in the viewer
  (`--settle 6`, against `--whole-textures`, TAA off): a close view is the
  same to the bit with 75 of 172 MB, a far one has 13 pixels of 3.7 million
  off by 4 or less with 23 MB.
- `textures.full` in the dump folder, while it is there, has every streamed
  texture whole (for comparing). The `memory:` line says what the models'
  textures hold of what they would whole, and how many changes were made.

**Anti-aliasing and upscaling** (`anti_aliasing`, `upscaling`; "Anti-aliasing"
and "Upscaling" in the menu, 2026-10-27). OFF, TAA (`na_render::taa`, at the
screen's size), DLSS or FSR (`na_render::upscale`), the last two drawing the
picture smaller by `upscaling` (NATIVE is DLAA, or FSR's native
anti-aliasing) and making the screen-size picture from it with the vendors'
own libraries. Both run on wgpu's own D3D12 device: wgpu doesn't hand out its
command lists, so the frame is submitted up to the upscaler, the library
records into a command list of ours on wgpu's queue, and the rest of the
frame follows in a fresh encoder. DLSS is NGX's D3D12 calls (linked where the
DLSS SDK is, `DLSS_SDK`) and wants `nvngx_dlss.dll` beside the game; FSR is
AMD's FidelityFX SDK 2.3 API (3.1.5 on this card), loaded at run time from
`amd_fidelityfx_loader_dx12.dll` and `amd_fidelityfx_upscaler_dx12.dll` beside
the game (`tools/bridge.ps1 install` copies them from the SDKs). Where
DLSS can't be had it falls back to FSR, and FSR to TAA; the log says which
ran, at what sizes, and why not.

Tuning (2026-10-27):
- DLSS uses preset K at every scale on cards older than the RTX 40s (the log
  names the card). NVIDIA's defaults are L at ultra performance and M at
  performance, which on a 3070 at 1440p cost 4.0 and 3.0 ms against K's 1.5
  (DLSS programming guide, Dec 2025), and twice the memory.
- DLSS and FSR find the exposure themselves (auto exposure). They were told
  1, but the picture they get is ours before the gain and the game's tone
  curve, and NVIDIA lists a wrong exposure as a cause of ghosting, blur and
  banding.
- Textures are sampled with the vendors' mip bias, log2(drawn / shown) - 1,
  and -0.5 for our TAA.
- DLSS's picture gets RCAS (0.4) on the way out (`fs_present`), since its
  newer models have no sharpening of their own. FSR keeps its own RCAS,
  raised from 0.3 to 0.4.
- FSR gets a reactive mask (`fs_reactive`): up to 0.3 where a surface moves
  beyond the camera's motion (plants in the wind, bodies), and
  `fAccumulationAddedPerFrame` 0.25 and `fMinDisocclusionAccumulation` 0.
- TAA's history counts its frames in alpha, so what was just uncovered
  averages its first frames evenly instead of holding its first noisy one.
- The depth and sun mask handed to the game (`handover.wgsl`) are read with
  the jitter taken out, smoothly across one surface: the game's water used
  to meet our ground on a line that moved every frame, in steps of our
  pixels (three of the game's at ultra performance).

**DLSS Ray Reconstruction** (2026-11-03: while it denoises, ours keep only a
few frames of the rays' light, `denoised_after` in frame.wgsl: the GI's 6
frames, not 32, and the sun's rays 8, not 24, so that two long histories
don't trail behind what moves. Handing it the rays' light raw was tried the
same day and was worse: the GI's rays are sent from one pixel in four and
the shadows' rays shared over 4x4, and that blocky noise stayed on
everything as blotches. RR wants each pixel's
noise its own; full-size rays would cost about four times as much. It costs
about 10 ms over DLSS on a 3070 at 1440p.) It was "DLSS RR" on the same row, `anti_aliasing =
dlss_rr`, 2026-10-27; it is DLSS with NVIDIA's denoiser: it takes the noisy
light (the reflection rays, spread over the roughness's lobe; the shadow
kernels turned each frame) and denoises it as it upscales. Beside the
colour it is told of every pixel's surface (`shaders/guides.wgsl`): the
diffuse albedo, the specular albedo (NVIDIA's `EnvBRDFApprox2` of the Fresnel
the surface mirrors with), the normal with the roughness in its alpha, and
how far the reflection's ray went, with the camera's view and projection.
The lit pass writes these from its "guided" pipelines (`fs_guided`,
`fs_water_guided`, the grass's and the sky's own): six targets, so a
second set of the lit pass's pipelines, made on a thread of their own the
first time RR is picked (plain DLSS stands in for the second or so that
takes). It wants `nvngx_dlssd.dll` beside the game (`bridge.ps1` copies it);
without it, or on a card without RR, it falls back to DLSS. Measured in the
viewer (RTX 3070, 2560x1440, the city with reflections high): DLSS quality
5.4 ms a frame, RR quality 13.1 ms, DLAA 8.4 ms, DLAA with RR 26.4 ms; still
frame to still frame, RR changed a quarter as much as DLSS (0.05 against
0.23 mean, no pixel against 20 by more than 12).

All of them read the scene's **motion vectors**, written by the lit pass
beside the colour (`motion_px` in frame.wgsl): where each pixel's surface was
in the frame before, from last frame's camera, each placement's transform as
it was (`Instances` keep what they held before the frame's first change),
characters' bones as they were (`pose` appends last frame's rows and points
each draw at them), the game's sway phases and our lean as they were, and
the grass's wind at last frame's time. Without them TAA smeared whatever
moved by itself, which is why `smoothing` was off. TAA also throws history
away where a pixel's motion isn't what last frame's motion was where it came
from (what a moving body uncovers), besides its depth test.

With any of them on, what is behind our picture is black, and what is handed
to the game beside it is settled over frames as the picture is (`settle.wgsl`):
how much of each pixel is ours, and the fog. The picture is divided by that
coverage on the way out (an edge's colour is its own, not blended with black),
and a pixel is handed over as ours above 30% coverage and stops being ours
below 10% (kept from frame to frame), so thin blades of grass aren't lost
against the game's sky and the edge doesn't flicker. Depth, the sun and the
fog are handed over at the screen's size, read from ours with the jitter taken
out. (First tried, 2026-10-27, and taken out the same day: our own sky drawn
behind the picture, which gave everything a blue outline against the game's
sky, and the fog and depth read from the jittered frame, which made the fog
and the sky's edge jitter. With a still camera the sky's edge then changed by
332 pixels from one frame to the next under TAA; now 8, and 36 with DLSS or
FSR. `na_viewer --handover` draws a frame as it is handed over and puts it over
a stand-in sky.)

**Reflections by rays** (out of the menu and the settings since 2026-10-27:
`remake.rayreflect` in the dump folder holds low, medium or high;
before, `reflection_type = ray_traced`, `reflection_quality`;
"Reflections" and "Reflection quality" in the menu, 2026-10-27). A surface
smooth enough (roughness up to 0.35 / 0.55 / 0.8 by quality) sends one ray a
pixel the way it mirrors, spread over its roughness's lobe and turned each
frame for the anti-aliasing to add up, out to 60 / 150 / 400 m, into the ray
world the shadows and global illumination use (`rt_reflect.wgsl`, from the lit
pass itself, so normal maps and gloss are the material's own). What the ray
meets is lit as the light probes' rays light what they meet: the sun where a
second ray reaches it, the lamps, the probes' light (or the frame's ambient
light). A ray that meets nothing leaves what the surface mirrors as it was
(the sky or the place's cube maps), as does a surface too rough for it.
Separate lit pipelines carry the rays; with the setting off, the old ones run.

**Textures at ray hits** (the same day). Every triangle rays can meet now has
its uvs in the ray world's words, and every albedo map of what is placed has a
slot in one array of 4096 (`rt::World::hit_bind`, slots given up ten seconds
after nothing placed has them). A hit takes the triangle's colour (which
already blends layers, vertex colour and tints) times the map's pattern there
(the map at the hit over the map's mean). Reflections use it; the light
probes and GI rays keep the triangles' colours, since what they gather is
averaged over many hits anyway. `remake.debug reflect` shows what each surface
mirrors. Water mirrors by rays too, where it is smooth enough (still water
is; the sea, at the game's gloss of 0.2, isn't). Reflections cost +2.3 ms at
1440p on high in a city view, next to nothing on medium; an array of the maps
themselves, bound as one, had cost 4 ms whatever the quality, which is why
each map is copied small into a layer of one array texture instead.

**Reflections** (`reflections`, "Reflections" in the menu). `sky`: a
surface mirrors our sky, dimmed where the game's light says the place is
darker than the open, and blurred toward that light as it gets rougher.
`game`: it mirrors the game's cube maps of the place instead, as the
game's own shaders do. Those are 16 texels a side, so nothing is sharp in
them; and ours mirrors more at a glancing angle than the game's shader
does, so wet-looking ground picks up the colour of what is above it
(rust-red under the road by the fence) more than in the game's picture.

**Sky occlusion** (`sky_occlusion`). One more depth map beside the sun's
four, drawn looking straight down on the scenery 96 m each way from the
viewer, and drawn again only when the viewer has walked 12 m or what is
placed changed (not oftener than twice a second). Everything placed is in
it, what sways too: a building with ivy on it is drawn with what moves, and
is still a roof. The pass that works out the sun's visibility a pixel at a time
asks it too, 3, 5 or 8 times about each pixel within 3 m of it: how many of
those places have nothing above them is how much of the sky the pixel
sees. Our sky's light is dimmed by that (to half under a roof: what the
ground and walls throw back), and so is the sky a surface mirrors, whichever
the ambient light is. Measured under the elevated road by the fence
(2026-10-13): the shaded ground went from 0.051 to 0.039 of full white
(linear, with the floor then at 30%), where the game's own is 0.048 and
warmer.

**Contact shadows** (`contact_shadows`). From each sunlit pixel, 6, 10 or
16 steps towards the sun through the picture's own depth, 30 cm in all
close by and more further off: if the picture has something in front of a
step by less than a hand's breadth or so, the pixel is in its shadow. The
shadow maps' texels are 1 to 6 cm at best; this is for what is smaller, or
closer to what it shades, than they can hold.

**Local lights** (`local_lights`). The game's point lights for the place
are a structured buffer at pixel-shader slot `t20`, forty-eight bytes a
light: where it is and how far it reaches, where it is as the camera sees
it and which meshes it is for, its colour and the distance within which it
is at full strength. The buffer is immutable and exactly as long as there
are lights, so the game makes a new one whenever they change; the bridge
keeps what each is made with (`constants_created` in `scene.rs`) and reads
the one bound at the frame's first lit draw. Ours lights the nearest 8, 16
or 32 to the camera, each falling off as the game's does (full at its inner
distance, nothing at its reach, by the square of what is left of the way),
on every material and on the grass, without shadows of their own and
without a highlight. At the fence the game had 10 (2026-10-13). Its spot
lights (`t22`) had only a blank entry there and aren't read.

**Bounced light** (`bounce`, "Bounced light"). The sunlight that sunlit
ground and walls throw onto what is round them, one bounce, from a
reflective shadow map (`bounce.rs`): the scenery 40 m about the viewer drawn
from the sun into a map holding each texel's colour, facing and depth; a
half-size pass gathers, for each pixel, 8, 16 or 32 of the map's texels
about it as small lamps, and a second smooths it along the surface. It
doesn't know what stands between a lit texel and the pixel, and it gives way
to global illumination when that is on.

**Global illumination** (`gi`, "Global illumination", `gi_type`, "GI type",
and `gi_bounce`, "GI bounce strength"; a card that traces rays). With it on,
it is the light in the shade, in place of the ambient light above (which
stays the setting's alternative, and what the picture fades back to beyond
it). Two kinds, the second built on the first.

*Probes* (`gi_type = probes`; `ddgi.rs`, after Majercik et al. 2019). Four
grids of 16 by 12 by 16 probes about the viewer, 2.5, 8, 24 and 64 m apart,
at every quality (2026-11-03; before, low and medium had two and three).
Each scrolls with the viewer a whole cell at a time, a probe keeping what it
has learnt in its slot while it stays in its grid. Every frame every probe
of the nearest grid sends 64, 128 or 160 rays (low, medium, high), and the
probes of one of the other three, in turn, 32, 48 or 64, turned another way
each frame, into the same ray world the ray-traced shadows use (the coarser
grids keep 94% an update where the nearest keeps 97%). A ray that meets nothing brings the
sky's light from its way: what the place's cube maps show that way (the
game's), or our sky's. What a ray meets takes on the light of the sun (if
a second ray reaches the sun from it, leaving out the faces the shadow maps
leave out), of the lamps of the place, and of the probes themselves where
it is (sky and bounces), so that light bounces again and again, a frame at
a time; and throws back that light times the colour of the triangle it met
and the bounce strength (1 is as in the real world, 2 by default; scaled no
further than its strongest channel reaching 90%, so that the colour keeps
its hue and light going round can't grow). Each probe folds its rays into a
6 by 6 octahedral map of the light from every way and a 14 by 14 one of how
far its rays got, keeping 97% of what it had (a workgroup a probe, its rays
read into shared memory once). The lit pass (models and grass) reads the
eight probes about each pixel in the nearest grid, going over into each
coarser one and from the farthest into the ambient light, each probe
weighted by how near it is, whether the surface faces it, and whether it can
see the surface (from its distances); it takes that as its light in the
shade, and dims what the surface mirrors as much as that is darker than the
ambient light. A grid gives way by how far a place is from the eye (whole
within 3.5 cells sideways and 1.5 up or down, gone 1.5 cells short of its
last probes: the nearest is gone at 16 m, the farthest at 420 m). It used to
fade by how near the grid's own edge a place was, and the edge jumps a cell
whenever the eye crosses one, so the band where the probes' light went over
into the coarser grid's, or into the baked light, jumped with it as the player
walked.

A probe new to its place moves out of what it stands in over its first 16
updates (`relocate`, after RTXGI): a quarter of its rays meeting insides
(the backs of solid surfaces) puts it inside something, and it goes out past
the nearest such face; one within a fifth of a cell of a surface goes the
way its rays went furthest; never more than 0.45 of a cell. Where it stands
is kept after the slots' cells and ages in the state buffer, and written in
two corner texels of its distances' square for the lit pass. A probe in a
wall had been dark and darkened what was about it, or, left out, let the
light of probes beyond the wall through it.

The ray world holds more than the shadows' casters (2026-11-03; before,
grass and the game's vegetation were left out of the GI and leaked light): the solid surfaces and plants the game keeps out of
its shadows (`g_OffShadowCast`: the leaves of many of its trees), with the
instance mask `LIGHT_ONLY`, which rays towards the sun leave out (their cull
mask is `CASTS`) and the light in the shade and reflections meet; and the
leaves of `Plt01` (`bg2043`'s elm), stored as points, spread out once for
rays, each card turned its own way. And a placement of still scenery (not what sways or moves: a sword kept so left a fan of its shadows) stays in it for 3600
changes of the world after the game last cast it, while within 300 m of the
eye: the lists it is made of are what the game lately cast into its shadow
maps, which follow the camera, so what was behind the camera left the world
and the light in the shade changed as one turned or walked. Grass blades are
still not in it (the probes see the grass map's colour on the ground under a
patch).

*Rays from every pixel* (`gi_type = rays`; `screen_trace` and
`screen_filter` in `ddgi_update.wgsl`, after Schied et al. 2017,
spatiotemporal variance-guided filtering, in little). At half the
picture's size, each pixel (the top-left one of each 2x2 block) rebuilds
its place and the plane of its surface from the depth, sends one ray over
the half of the world it faces (cosine-weighted, by an R2 low-discrepancy
sequence that goes on from frame to frame, started at its own place for
each pixel), shades what it meets just as a probe's ray is shaded (the
probes carrying the light bounced more than once), and takes pi times the
light that comes back. It keeps what the same place had the frame before:
from the four pixels about where it was then that held the same surface
(the distance from that frame's eye agrees), each by how near; and how many
frames that is made of, up to 32, a new frame counting as one of them (so
a place newly seen settles in a few frames, and one long seen keeps a
thirty-second of each); and the mean and mean square of its brightness. A
filter then runs three times, taps 1, 2 and 4 pixels apart: each pixel
averaged with the 5x5 about it that lie on the same surface (distance and
plane) and, as far as its brightness still varies, whose brightness is like
its own. The result goes into the bounced-light target and the lit pass
takes it as its light in the shade, the probes standing in where it has
nothing. The first version (one random ray a frame from a pixel of the 2x2
moving about, 8% of a frame kept whatever the history, one 7x7 average)
jittered and made blobs (2026-10-20): the few rays that met
a sunlit surface, twenty times brighter than the rest, flickered, and the
one wide average made blobs of them; and it had leant on its first frame.
In the viewer, still, a settled picture now changes by 0.4 of 255 a frame
on the whole. It has what the probes, 2.5 m apart,
can't: corners and the foot of a wall, the dark under a table, the shade
between pillars. Grass and plants take the probes' light even so: a blade
isn't in the ray world and a leaf's plane rebuilt from the depth means
little, and with the rays the lawn came out blotchy and too bright (seen in
the game, 2026-10-20).

*Path tracing* ("Path tracing" and "Path tracing quality", `path_tracing`
and `path_tracing_quality`, 2026-11-03: its own rows, no longer a GI type;
`gi_type = path` from the day it was one is read as on; `remake.pathtrace`
holds low, medium or high). While on, the shadow, GI, occlusion and
reflection rows are faded: it stands for them all. Switching it on
switches DLSS and Ray Reconstruction on where they can be had.

*Reflections* ("Reflections" CUBE MAPS / SSR / RAY TRACED and "Reflection
quality", `reflection_type = cube_maps|ssr|ray_traced`, `reflection_quality`;
back in the menu 2026-11-03; `remake.rayreflect` still forces rays). SSR
(`ssr_reflect.wgsl`, a third set of lit pipelines, group 3 the frame
before's picture and this frame's depth, copied after the depth pre-pass
and at the end of the frame) walks the mirrored way over the depth in 32
steps growing with distance, out to 80 m, takes the colour where it goes
behind a surface from where that place was in the frame before's picture,
and is the surer the further from the picture's edges; where it finds
nothing the cube maps or the sky stay. It needs no ray tracing.

(Of what follows, the first paragraph is from when path tracing was the GI
type "PATH TRACED".) Since 2026-11-03 the paths are unbiased: surfaces
give back their own colour (no bounce strength), up to 3, 4 or 6 bounces with
Russian roulette after the first, and nothing stands in for what lies beyond
(the probes did). Then it was made full:
at medium and high a path from every pixel (the light targets at the picture's
size, `full_light`), handed to Ray Reconstruction raw where it denoises
(`raw_light`: per-pixel noise is what it wants; low stays one path a 2x2 and
our filter); plants and grass take the traced light (`paths()`); what a
reflection ray meets is lit by one more bounce instead of the probes
(`hit_bounce`), and at high every surface reflects by rays (cutoff 2.0); the
game's unlit `CNS` surfaces give off their light to paths and reflections
(`GpuMaterial::emission`, beside each geometry's surface in z); and grass
blades within 20 m are in the ray world when "Grass in ray tracing" is on
(`grass_in_ray_tracing`, default on; `grass::GrassRays`: up to 768 blades a
patch, 65536 in all, one widened triangle each, a bottom level rebuilt each
frame beside what bends, instance mask `LIGHT_ONLY`). Viewer, 1440p with RR:
low 21.7 ms, medium 28.7, high 35.1. Picking it in the menu switches DLSS and Ray Reconstruction
on where they can be had; it no longer forces them, and they can be switched
off again (then our own filter denoises).
It is the whole of the light by rays, not the light in the shade alone: the
sun's shadows are rays whatever the shadow type (`sun_rays` by the shadow
quality); contact shadows, our occlusion (screen or rays) and the bridge's
own screen occlusion are off, the paths being what darkens corners; every
surface but a plant mirrors what a ray meets (roughness cutoff 2, so all of
them, spread over its roughness's lobe), out to 150, 250 or 400 m by GI
quality; and the light in the shade is `screen_path` (`path.wgsl`): the
rays GI's pixels, kept and filtered the same way (`screen_gi.wgsl`), each
ray followed on as a path, from what it meets another going out
(cosine-weighted, by dice), for 2, 3 or 4 bounces by GI quality. Every
surface met is lit by the sun where a ray towards it gets out and by the
lamps of the place; it gives back its own colour with its albedo map's
pattern in it (the maps reflections see, rt.rs), never all of the light and
as strongly as the GI bounce setting says; the probes stand in only beyond
the last bounce. The menu fades the rows it replaces (shadow type, contact
shadows, occlusion, reflections). Grass isn't in the ray world, so a path
sees bare ground under it. In the viewer (the city, 2560x1440): ray shadows
and rays GI 9.5 ms a frame, path tracing 14.2 ms; the light in the shade
alone as paths costs 0.7 to 1.2 ms of that. Beside rays GI with ray shadows
the picture changes little (5% of pixels by more than 15 of 765): the shade
a little deeper, what is rough a little glossier.

*What the rays are sent against* is what the models show, never a
`SHADOW` LOD's proxies, though the shadow maps take those as the game's do:
a proxy is a closed box about a building with its top where the roof is,
and a ray leaving the roof started inside it and met it from within. The
rays of the light in the shade came back black all over a rooftop that
way, and light probes stood in boxes as big as houses (2026-10-20).

*A ray that meets something from inside* (a solid's back) tells how near
something is that way, for a probe's distances, and nothing of the light:
a probe leaves it out of its light, as RTXGI does, and a pixel's ray of the
light in the shade takes the probes' light there in its stead. Counted as
black, such rays made pitch-black
patches (many of the game's meshes aren't closed: a ruined wall with no
back, a branch going into a wall), 16.6% of a close view of the desert
housing's tile under a tenth of the light, against 0.6% after
(2026-10-20). The log's light-probe line says what share of rays met an
inside. (First such a pixel kept what it had, or was left for the lit
pass to fill from the probes: where many rays met insides, light trailed
behind a turning camera and blocks of probe and ray light flickered.) A
pixel with nothing kept, just come into view, starts from the probes'
light, worth three frames, not from one ray: one ray alone is speckle,
which the filter made into blocks. `na_viewer --frames N --orbit D` turns
the camera D degrees a frame for N frames, to the view it would have
stood at: a turning camera's picture beside a still one.

*What the rays see.* Each triangle's colour, and the way it faces, are
worked out once, when its model is loaded, at its middle: a layered
material's layers blended by the vertex colour as the game's
`ps_fp_pbs10/11` blend them (the City Ruins' grassy ground came to
0.15/0.165/0.056 where its first layer's average was 0.18/0.16/0.11),
anything else by its albedo map at a mip of about 32 texels there; a
plant's 1.9 times brighter (the lit pass lights plants by 0.6, not 1/pi);
the way as its vertices' normals on the whole. They go into one buffer
beside the ray world, two words a triangle, and a geometry's entry in its
colour table says where its triangles' begin; the way is turned into the
world by the placement's matrix (the ray query gives it). Without the true
way, a sun ray from the meeting point went back through the surface itself:
at the meadow by the A2 save (2026-10-20) 40% of them stopped within 30 cm,
now under 1%. Cut-outs (leaves, wire) are in the ray world as not opaque, with
what a ray needs to tell leaf from hole: each cut-out material's mask (its
albedo's alpha at a mip of at most 128 texels, a bit a texel), and each of
its triangles' uv0s (three words, each corner's two halves, the triangle
moved by whole tiles to lie near the origin), in the same buffer. A ray
that meets one works out the uv from where on the triangle it is (the ray
query's barycentrics) and asks the mask (`ray_cut.wgsl`); without a mask it
throws dice, as likely as the triangle's middle is leaf. Leaves stored
as points that the vertex shader spreads into cards have no triangles and
aren't in. The grass's blades aren't in either, and from above they are
most of what grassy ground looks like: a map of where its patches stand,
128 m about the viewer in metre cells, makes up-facing ground there mostly
the blades' colour (as bright as the lit pass makes them).

The ray tracer calls the game's front faces back faces (the game winds the
other way): a ray that meets the back of something solid has met its
inside, and brings no light and a short distance, so that a probe in a wall
doesn't light what is outside it; a thin surface has no inside.

What it costs, in the viewer at the City Ruins at 1920x1080 on the RTX 3070
(2026-10-20), against 6.0 ms with it off: probes +2.2 ms at `high`; rays
+1.5 ms (the lit pass then reads the probes only where the rays have
nothing). Reading the probes three times a pixel (both sides of a leaf,
and the way a surface mirrors) had cost twice that. With it on, bounced
light (`bounce`) is off. A capture request logs what the near grid's rays
met (`ask_gi_report`): how many reached the sky, met an inside, met
something lit, how much of that the sun reached, and how far off what
stood in the sun's way was.

How it came to be this (2026-10-20): the first version added the probes'
bounce on top of the game's ambient light, and nothing showed: the
game's ambient, measured in the place, has its bounce in it already. Then,
in place of it, it showed but not the bounce: one colour a material
(the ground's dirt layer), no grass, and the sun ray problem above. Bounce
shows where sunlit surfaces are near (the sunlit rocks south of the A2
save: shaded faces turn warm); in the meadow by the save the building
shades everything about, and the bounce there is truly small.

### Characters' materials

Decoded from the game's own forward shaders (2026-10-20: `ps_fp_hair01`,
`ps_fp_cloth`, `ps_fp_skinsssss` and `ps_fp_skin`, `ps_fp_eye`, with the
skin's blur `filtershadersssssblur*`), and drawn by ours the same way as
far as one forward pass can. Each material carries its kind and its
numbers in `shading` (`model::Shading`); model.wgsl has the rest.

- *Hair* (`Hair01`): two highlights, the second shifted along the strand
  (`g_SecondarySpecShift`), rougher (`g_SecondaryGlossiness`) and tinted
  by the hair (`g_SecondaryMetalic`); both stretched along the strands
  where the second mask's red says, by an anisotropic GGX
  (`g_AnisoLightMode`) or Ashikhmin and Shirley's lobe
  (`g_AnisoLightMode2`, exponents `g_Anisotropic_X/Y` over alpha squared);
  a sheen of the hair's own hue at half brightness at the rim
  (`g_HilIghtIntensity`, `g_FuzzExponent`); Burley's diffuse; and a grain
  on the normal from the mask's red over the second uvs (`g_NoiseTile`).
  Hair's mask is laid out otherwise: red gloss, green metal, blue darkens
  everything. The game binds a material's textures in the order its list
  names them (A2's body: albedo, light map, mask...), which is how the
  slots were matched to names.
- *Hair and the sun*: light goes some way into hair. Asked like any other
  surface, each card was in the shadow of the one above it and a head of
  hair was dark in the sun; asked from past its own cards, every card was
  lit and black hair came out grey. Now the sun fades by how far below the
  outermost card the point is (deep opacity, `hair_sun` in
  shadow_common.wgsl: 6 mm of hair takes it to 37%; what is more than 5 cm
  above is solid). A frame trace at the meadow gave the numbers it was
  checked against: the player's hair is drawn with its albedo overridden at
  run time (0.515, 0.474, 0.429) and dyed by a mesh colour of 0.039, sheen
  0.8 / 4 / 1, Ashikhmin-Shirley 0.1 / 70.
- *Cloth* (`CLT00`): one highlight, stretched or not, and the sheen, which
  can be reversed, multiplied rather than added (`g_FuzzMul`), coloured
  (`g_FuzzColorCorrection`), and keeps `g_FuzzShadowLowerLimit` of itself
  in shadow.
- *Skin* (`SKN00`): the game draws skin's light into a picture of its own
  and blurs it across the screen twice (a seven-tap Gaussian whose width,
  with the constants traced, is about 1.5 mm on the face at any distance,
  the same for every colour), colour and all. Ours scatters by a table
  worked out beforehand from skin's measured diffusion profile, for each
  curvature (`crate::skin`, read by the game's own curvature map), reads
  the colour two levels softer for the sun's light (the blur's softening),
  and lets the skin's own shadow give way just past its terminator. The
  highlight is the game's (Kelemen and Szirmay-Kalos: Beckmann, Fresnel
  from 0.028, `g_rho_s`); light comes through thin skin from behind by the
  curvature's fourth power times `g_TransMissionColor`; creases (the mask's
  blue) are tinted towards `g_OcclusionColor`.
- *Eyes* (`Eye00`): a walk of 8 to 50 steps down the parallax map's green
  (`g_ParallaxStrength`) finds the iris under the cornea, as the game's
  does; the iris gets its own inverted normal and broader highlight
  (`g_GlossinessIris`, `g_MetallicIris`, `g_LightIrisIntensity`), the
  cornea a sharp one, and a catchlight (`g_AddEnvCubeIntensity`, from our
  reflections rather than the eye's own cube map).
- *Multiplied overlays*: an unlit material with `g_UseMultiplicationBlend`
  (technique "Multiplication": a character's eyeshadow and lashes) is a
  colour the game multiplies into what is behind it. We drew it opaque,
  which hid every character's eyes behind white ovals. It is drawn among
  the decals now, multiplied, writing no depth.
- *A2's glow* (`PBS20`, `ps_fp_pbs20`): her body's plain material with a
  pattern (`g_SpreadPatternMap`) laid over the lit surface by its alpha
  when she rages. The game spreads it by the vertex colour's red as far as
  the draw's `g_PatternHilightParam.w` has come (fading in over
  `g_PatternBlendFallOff`), with a brighter band, in
  `g_PatternHilightParam`'s colour, `g_PatternHilightRange` wide about
  `g_AnimationParam.x`; added (`g_AddBlend`, A2's), taken away, multiplied
  or laid in place. Those two vectors are the draw's own (pixel-shader
  slot 5, `IndividualBuffer`, 32 bytes): the bridge reads them as it reads
  the mesh colour and hands them to the posed draw. Nothing shows at rest.
- *Hair's rim*: the game draws hair and cloth with no culling and doesn't
  turn a back face's normal round; ours turned it, which lit the far side
  of every card as if it faced the camera, and the rim's sheen (which
  rises as the normal turns away) never showed. The normal is left as it
  is for both now.
- *The light of the surroundings on a character*: the game lights what
  moves about by its measure of the place (`SH`) and the scenery by the
  cube maps, one or the other per draw (`g_CubeBlendRate` (1, 0) or
  (0, 1)), and only the cube maps' light is weighed by what isn't metal.
  So a character's metal (a sword, the sleeves' embroidery) and the rim's
  sheen take the measured light at their whole colour. Ours does the same
  for whatever it lights by that measure (`shade_colour` in model.wgsl);
  the shorts and the sheen came out the game's colour with it. The swords'
  yellow-green in the game's meadow is what they mirror of the place's
  cube maps: ours shows it with `reflections = game`, not with `sky`.
- *Normal maps' green*: the game adds a normal map's green along
  `cross(n, t) * w`; ours took it the other way, which lit every bump from
  the wrong side across its height. Seen right on the meadow's rocks
  beside the game's picture since.

The debug view `direct` (`remake.debug`, `na_viewer --debug direct`) shows
the sun's light alone on each surface, as its material lights it.

### Fog and light shafts

The game fogs each surface by its distance in its lit shaders, and adds
light shafts with a screen pass of its own (`vle*`) that walks its shadow
atlas. With the view on, neither reaches our picture: the lit shaders don't
run for what is ours, and the shaft pass is left out (it reads the game's
depth pre-pass, which holds none of what is ours). `na_render::fog` stands
in for both at once ("Fog quality" in the menu, `fog` in the settings), in
one of two kinds ("Fog type", `fog_type`):

- **`volumetric`** (the default): the fog is in the walk described below,
  and darker where a shadow falls on the air.
- **`classic`**: the game's own fog, worked out for every pixel at the
  picture's full size from its distance alone, exactly as the game's lit
  shaders do it (curve, colour and fog cube below); the walk is only for
  the sun's shafts, which go over the fog as the game's go over its own.

With `fog = off` either kind is the classic fog without shafts. Both follow
the game's numbers for the place, which change as one goes (2026-10-19:
"sometimes the fog distance would be low, high, or the density").

For every pixel, at half the picture's size, it walks from the eye to what
the pixel shows (or 900 m towards the sky) in 16, 32 or 48 steps, shorter
near the eye, and at each step asks the shadow maps whether the sun reaches
the air there. Two things are added up along the way:

- **The fog itself**, as the game has it: the game's lit shaders take
  `g_FogParam` and `g_FogColor` from the same buffer the sun's colour is
  read from, and fog a surface by `saturate((d - start) * rate) ^ power`
  (decoded from `ps_fp_pbs00`). Ours hides exactly that much by each
  distance, in the game's fog colour, but only 42% as bright where the air
  is in a shadow. (At the Factory entrance: none up to 3 m, full at 345 m,
  power 2.2, on 2026-10-13; none up to 0 m, full at 520 m, power 1.47, on
  2026-10-19.) The walk ends at 900 m, where the shadow maps do; beyond it
  the game's curve goes on to the surface in sunlit air (before
  2026-10-19 it stopped there, and everything further off had too little
  fog). Where the game's numbers say no fog (a rate of nothing, as in its
  zeroed buffer indoors) ours has none; only where the game's light buffer
  isn't read at all (the viewer) does ours thin evenly and with height, in
  the colour of the sky along the ray.
- **The sun in the air**: thin air of its own that hides nothing and
  scatters the sun towards the eye, mostly forwards, wherever the sun
  reaches it. This is the shafts: under a roof with a gap in it, the lit
  air under the gap is bright and the air beside it isn't. It is there
  right in front of the eye, where the game's fog is still none. Its
  measure is the game's own, from its shaft shader (`vledirectional.pso`,
  decoded 2026-10-13): lit air out to 300 m, each metre of it adding
  0.007 / 0.0063 / 0.0056 to the game's picture seen across the light, and
  towards the light that times (1 - g)^2 / (1 + g^2 - 2 g cos)^1.5 with g
  0.57 (2.3 times as much looking straight into the sun, a twentieth
  looking away). Those were the City Ruins'. **The game gives its shaft
  pass other numbers in other places**, read now as it draws: its `CB` at
  pixel slot 8, 288 bytes (`Near_Far_Stepnum[4]`: up to four stretches by
  view depth and how many steps each is walked in; `LightColor[4]`: what
  a step of sunlit air adds, the first's w how many stretches are used;
  `LightDirView_Range15`; `ScatterParam_Range7`: the lobe
  x / |y + z cos|^1.5), and from `vleparticletexture` (80 bytes, the same
  slot) sixteen amounts of shaft air by depth, the k-th at (k / 15)^2 of
  the way to 1 / `Range15.w`, straight between; `vledirectionalsimple`
  takes one amount for everywhere (`ParticleParam.x`) instead. From frame
  traces:

  | place | per metre | out to | lean g | air by depth |
  |---|---|---|---|---|
  | Factory | 0.009, 0.0077, 0.0054 | 160 m | 0.64 | even |
  | (trace 23180) | 0.003, 0.0029, 0.0027 | 200 m | 0.40 | even |
  | City Ruins | 0.007, 0.0063, 0.0056 | 300 m | 0.57 | none from about 65 m to 110 m |

  Ours walks by distance and takes each metre's share of depth (the cosine
  to the way the camera looks), so a stretch adds what the game's steps
  add. The game's shaft passes are left out after they are read (they
  only fed `vleupsampling`, which already was). Where the game draws no
  shaft pass for 30 frames, ours has no shafts; where it draws one whose
  numbers can't be read, the City Ruins' stand in, and the log says so
  ("light shafts:" every ten seconds, with the numbers).

Sixteen neighbouring pixels start their steps at sixteen different depths,
and the pass that lays the result over the picture averages the half-size
pixels around each pixel that are about as far away as it is, so the steps
don't show and the fog doesn't bleed round the edges of things.

In the game the fog isn't laid over our picture by our renderer. It is
written to a texture of its own, shared with the game's device like the
picture (`Renderer::fog_output`: the light the air adds in its colour, the
share of the scene that comes through in its alpha), and laid over the
game's lit scene by one more draw on the game's device (`remake_fog.hlsl`)
at the game's copy of the lit opaque scene: the point where the bridge's
ambient occlusion goes in, and after it (`ao::set_veil`). Laid over the
picture first, as it was to begin with, the fog was darkened by the
occlusion multiplied into the picture afterwards: a crease's shade showed
through the haze in front of it. Measured with the haze at 3: switching
the occlusion off and on now changes the picture by 0.15 of a level in 255
on average. A frame without that scene copy gets no fog.

What the game draws after that copy (whatever is see-through, and its
effects) is drawn over the fog, by the game's own shaders with the game's
own distance fog: it has none of the sun's shafts in front of it, and no
more fog than the game gives it when `haze` is above 1. And where we drew
nothing (the game's sky, and anything of the scene the game still draws
itself) only the shafts are added: the game's sky has no distance fog, and
what the game draws comes fogged already.

Three amounts in the menu set it against the game's own: "Fog density"
(`fog_density`: 2 hides by each distance what two such fogs would), "Fog
distance" (`fog_distance`: 2 puts every bit of the fog off to twice as
far) and "Light shafts" (`light_shafts`: 1 is the game's, 0 none). `haze`,
in settings files from before there were two, is read as the density.

**The fog's colour is the game's.** The game multiplies `g_FogColor` (plain
white where looked at) by a cube map looked up along the way one looks,
whose alpha is how much of the fog there is that way: `g_FogLUT` at `t12`,
faded from `g_BeforeFogLUT` at `t19` by `g_SpParam.w` when the place or the
weather changes. Each is 32 texels a side, six faces, never written after
it is made. The bridge reads one back when it first sees it bound (a
moment's stall, once a texture), fades the two as far as the game has, and
hands the result to the renderer, whose fog looks it up along each pixel's
ray. Where a cube can't be read, a colour measured at the Factory entrance
by day stands in (about 0.47, 0.35, 0.27), and the log says so.

**Cost**, at 2560x1440 by the fence (2026-10-13, three sessions, each
flipping the override file): between 0.3 and 0.9 ms of GPU time at
`medium`, and 0.5 to 1.0 at `high`; the sessions stood in different places.
The game held 60 frames a second throughout, at 4.6 to 5.3 ms of GPU time a
frame for everything of ours together.

**Looked at in the game** beside the game's own picture at the same spot:
the fog's amount follows the game's, and with `haze` at 3 the shafts under
the gaps in the elevated road are plain to see. Looking towards the sun at
`haze` 1 the shafts came out stronger than the game's; they were taken down
by a third after that look.

That wasn't enough, and there was a pale, washed-out
sheen over the whole picture: measured by the fence (2026-10-13), the
shade under the road was 1.96 times as bright as in the game's picture
with our fog and 0.97 times without. The shafts were four to five times
the game's, a guess at a share of the sun's light, and the density slider
(theirs at 1.2) multiplied them. They are now the game's own formula and
numbers (above), with a setting of their own. Beside the game's picture
afterwards, looking into the sun under the road and along it: the haze is
the game's in the first, and somewhat less than the game's in the second
(the game blurs its shafts widely; ours keeps their edges).

### Levels of detail

The game's models come at up to four levels: `LOD0`, the model in full, to
`LOD3`. Of its 1,849 models 401 have more than one (`na lods <data folder>`
counts them); most draw the same meshes at each, some drop meshes as the
level coarsens, a few skip a level. The game picks by distance, for a prop
whole and for a world tile piece by piece, and what it picked shows in what
its lit pass drew.

**Which level is drawn** is the `level_of_detail` setting ("Level of
detail" in the menu), read against the game's own pick mesh by mesh
(`na_render::lod`), in steps from it (since 2026-10-26; `lod` in older
files is read as what it meant then: its `high` is `medium` now, its
`ultra` `high`):

| `level_of_detail` | |
|---|---|
| `low` | one level coarser than the game's pick: `LOD1` is drawn only as near as the game draws `LOD0`, and so on; a mesh with nothing coarser stays at its coarsest |
| `medium` | the game's pick |
| `high` | one level finer: `LOD0` is drawn as far out as the game draws `LOD1`, `LOD1` as far as its `LOD2`, `LOD2` as far as its `LOD3` |
| `ultra` | two levels finer: `LOD0` as far out as the game draws `LOD2`, and so on; a mesh with nothing finer stays at its finest |

The distances stay the game's in every case. Where the game switches, we
switch (or don't, where both sides of the switch come to the same level
under the setting), and nothing is drawn that the game has stopped drawing
altogether: the draw distance itself isn't lengthened. Shadows are cast by
the levels that are drawn.

**A change of level takes 0.4 s**, in place of the game's one frame. For
that long both levels are drawn, each through the holes of an 8 x 8 ordered
dither that opens on the new one and closes over the old (`gives_way` in
`model.wgsl`; it works in whole numbers, so that the depth pre-pass and the
lit pass cut the same pixels). The bridge remembers what each placement was
last drawn as, by its model and where it stands (`na_bridge/src/lod.rs`),
and compares what *we* draw, so a setting that hides a switch of the game's
hides the change too. A change taken back half-way goes back from where it
had got to. Changing the setting fades the same way.

**Seeing it.** `remake.debug` holding `lod` colours everything by the level
it is drawn at: green `LOD0`, yellow `LOD1`, orange `LOD2`, red `LOD3`, grey
for what has only the one level. The log's "levels of detail" line counts
the meshes in view by level, as drawn and as the game asked, and the
changes begun. `remake.lod` in the dump folder overrides the setting, and
with a number after the name (`high 8`) how many seconds a change takes,
for looking at one half-way.

**Coming and going.** A placement that comes within the distance the game
draws it at fades in the same way, and one that leaves it fades out, drawn
from memory for as long as that takes. Only where that is the game's
distance at work: the thing must be well inside the picture (a frame ago,
for what comes; now, for what goes), its model must already have been
ours, and nothing of the same model may have vanished or appeared within
two metres in the same frame, which is one thing that moved
(`na_bridge/src/lod.rs`).

**What is posed by bones** (characters, enemies: the `em*` models have all
four levels) gets both, the setting and the gradual change, by other means
(`na_bridge/src/bodies.rs`). The game sends bones only for the batches it
draws, and each batch's own set of them. Draws of a model that agree on a
bone they share are one body, and between them say where that body's
bones are; a batch of another level is posed from those, a bone nobody
sent standing in its nearest known ancestor's place (it goes rigidly with
its parent). Bodies are known from frame to frame by where they are. The
log's "posed models with levels of detail" line counts bodies, batches
posed on other levels' bones, bones that stood in, and meshes left at the
game's level for want of bones. Shadows of posed models stay the game's.

Not covered:

- What moves without bones keeps the game's switches: it is known by where
  it stands.
- The pieces of a world tile come and go as the game has them, without a
  fade: mostly that is the camera turning.
- `ultra` draws finer levels further out, but nothing the game doesn't
  draw at all.

### Seeing what the game still draws

- The log says every ten seconds who drew the last counted frame's lit
  scene: how many of the game's draws were in our picture, and what the
  game still drew itself, by model and by why (left to it by choice, not
  loaded yet, can't be followed, or geometry the bridge doesn't know, with
  the shaders it was drawn with).
- Under it, when there was any, why geometry wasn't known, for the same
  counted frame: no model for the vertex buffer (the table in
  `pack/geometry_hashes.txt` lacks the 41 effect models nested in
  `core/coreeff.dtt`, and 19 models of versions the reader doesn't read);
  a placement buffer too large to follow; one still to be read back; one
  that places nothing; or a draw nothing made before the lit pass.
- **A placement buffer is whatever buffer the game had free that was large
  enough**, which is what most leftovers came from until 2026-10-13. The
  bridge followed constant buffers whose size is a whole number of world
  matrices or of bones, up to 8192 bytes. But a patch of plants has a
  buffer with room for every plant of the patch (12,096 bytes seen), and
  the game was seen to draw one bone from 64 bytes, two from 112, thirty-
  one from 1504, and nineteen bushes from 1328: such draws stayed the
  game's (its old grass among ours, bushes that changed renderer as the
  camera turned, skinned props, and more of all of them after a save was
  loaded again, when other buffers were free). Now buffers up to 16,384
  bytes are followed, and a constant buffer of any size from 48 bytes up
  that a recognised model is drawn with is read back once and followed
  from then on (`may_place`); of a buffer of bones the whole bones are
  taken (`whole_bones`). A frame trace shows it draw by draw:
  `world_bytes` and `who` in `draws.csv`.
- `remake.who` in the dump folder (once "Mark leftovers" in the menu) paints bright pink whatever the game still draws of
  the scene that isn't its by choice.
- `remake.debug` in the dump folder, holding `albedo`, `normal`, `mask`,
  `shadow`, `layers`, `lod`, `sway`, `cascades`, `gi`, `baked`, `direct` or
  `texels`, shows one of our renderer's views of its own workings in place
  of the lit picture (`gi`: the light in the shade alone, as on a white
  surface, so that the colour bounced about shows; `texels`: see
  [Diagnostics runs](#diagnostics-runs)).
- A diagnostics run ([below](#diagnostics-runs)) writes down every count of
  who drew the scene, with where the camera was, and logs a `LEFTOVER` line
  (and takes pictures) when the game goes on drawing something it shouldn't.
- A frame trace's `draws.csv` says for every draw how it blends and tests
  depth, and who made it.

At the Factory entrance and inside the Factory, after all of the above, the
count is: 140 to 400 of the game's draws a frame in our picture, and 3
still the game's, all of them its sky sphere.

### Moving textures, wetness and water

- **UV animation and painted wetness** are the game's (2026-10-21, from
  the desert's sand; `UV_ANIMATION` and `wetness` in model.wgsl). A
  layer's textures slide by `fract(t × 8.43e-4 × rate)`, the rate being
  `g_UvAnimation1/2` (the detail normals' `g_DN_Animation1/2`) with the
  game's `_Y` moving u and its `_X` v: measured from the sand's
  `g_UvOffset` (PS slot 3, byte 16) in six frame traces 120 to 4240 frames
  apart, 0.0004216 a frame in u and 0.0011243 in v from (80, 30). The
  game's `*w*` shader variants, which a material with `g_UseEnvWet` is
  drawn by, make it as wet as its vertex colour's alpha: colour times
  `mix(1, g_WetMagAlbedo, a)`, gloss towards `g_WetConvergenceGlossiness`,
  and the normal maps' relief fading out over `saturate(2 (a - 0.5))`. The
  desert's sand (PBS11, `sand_*`) is both: rippled sand under wisps of
  smoother sand (layer 2, whose alpha is the wisps) drifting across at
  (80, 30), and painted smooth and matte on one side of its dunes. A mesh
  without vertex colours is dry.
- Our water (`fs_water` in model.wgsl): `WTR00`
  still water, `WTR02` the sea and `WTR01` waterfalls, foam and blown sand,
  drawn after our lit pass over copies of the picture and its depth,
  writing its depth and motion. The game's numbers (`Shading::water`:
  three sliding normal maps, refraction strength and blend, the two water
  fogs, soft shore, its see-through curve) put together physically: what it
  mirrors by Fresnel (cube maps or sky, or rays where reflections by rays are
  on and it is smooth enough), what is seen through it tinted by depth, the
  sun's highlight. The game's water draws of a model of ours are left out
  (`remake::is_water`, by index range), even after the picture is in. Its
  textures slide where the game's are this frame (2026-11-03): each water
  draw's `g_UvOffset` and `g_UvOffsetDN` (`MeshBuffer1`, PS slot 3, floats
  4-7 and 20-23, `scene::mesh_slides`) go into the material's uniform
  (`GpuModel::slide_water`, flagged in `wet.z`), which `ps_fp_wtr01` adds to
  its uvs as ours does. From the materials' rates and the sand's measure the
  waterfalls hardly moved. The sea rises in the game's waves (`vs_water`, `sea_wave`: two
  rings of cosines about two points, `vs_wtr02`'s VS slot 1, read per draw by
  `scene::sea_waves` into `MaterialUniform::waves`). Ours is the water by
  default again (2026-11-03, menu "Water" ORIGINAL/NEW, `water = new`;
  `remake.water`/`remake.gamewater` force either). Every plane the game draws
  is drawn, over what is behind it, as the game draws them; what is shallow
  mirrors nothing (`deep_enough`). The "stacked planes" at the City Ruins
  stream were the wind: a placement holding plants sways all its vertices by
  their colour's red, the water's too, so the planes were drawn lifted while
  their shore fade was worked out where they stood (`vs_water` now leaves
  water unmoved). The workarounds tried before that was found (a pass
  picking one plane a pixel, nearest or farthest, and coarse tiles' water
  tested a metre further off) are gone again.
- Whatever else is see-through is still the game's, drawn by its own shaders
  over our picture once it is in, and lit by its own sun, shadow maps and
  fog: glass (`GLS00`) and the see-through skin of `em5401` (`SKN01`). Of the material shaders the game's models use (17 kinds over
  1849 models, `na check-models <data> --who <prefix>...` names who uses
  which), every other one is ours. `hair02`, `skin10`, `skin11` and `wtr10`
  are compiled but no model uses them.

### What it costs

Measured in the game at 2560x1440 on an RTX 3070, at the Factory entrance,
60 fps held throughout.

| | |
|---|---|
| Our frame, GPU | 1.2 to 2.7 ms (0.15 to 0.8 the shadow maps, 0.75 to 1.9 the scene, 0.2 handing it over) |
| Drawing the picture and putting it in, CPU | 2.1 to 2.9 ms on the game's render thread, about half of it wgpu's submit |
| Reading the scene, CPU | 0.6 to 1.0 ms |
| The game's draws left out | 430 to 540 a frame, pre-pass and lit pass together |

GPU load by `nvidia-smi`, eight samples a state, twice over:

| | |
|---|---|
| The game alone | 39% |
| Ours everywhere | 44 to 45% |
| Ours everywhere, lit in one pass | 53% |
| Split down the middle | 47 to 48% |

Before the game was kept from drawing what is ours, the same view cost 50
to 51%; before our depth pre-pass, 63 to 66%.

The load goes with the view. Where save slot 3 puts the camera it is 49%
with ours everywhere, and under the elevated road beside it (steel trusses
overhead, fences, grass close by) 53%, the game alone being 39% at both.
That last view, by level of detail:

| `lod` | GPU load | Meshes with levels, drawn at LOD0 / 1 / 2 / 3 |
|---|---|---|
| `low` | 51 to 52% | 0 / 80 / 110 / 5 |
| `medium` | 51% | 0 / 129 / 61 / 5 |
| `high` | 53% | 52 / 77 / 61 / 5 |
| `ultra` | 54 to 55% | 129 / 60 / 5 / 0 |

Keeping track of each placement's level costs 0.07 ms of CPU a frame
(making the lists: 0.27 ms against 0.20). The bridge as it was before
levels of detail and as it is now, at the same view in two runs of the
game: 49.0% and 49.4%, which is the noise between runs.

## Settings

**F1 opens the settings menu, in the game** (on a pad: Back held and the
left stick clicked). It is drawn over the game's picture in the style of the
game's own menus and worked the same way: up and down choose an entry (arrow
keys, W and S, or the pad), left and right change an amount, Enter or A
flips a switch, Escape, B or F1 closes it. The game carries on behind it, so
a change shows as it is made. For the first 25 seconds of a session a line
in the corner says which key it is.

While the menu is open the game gets no input, so that what moves the menu
doesn't also move the character. The game reads its keyboard and mouse
through DirectInput (`GetDeviceState`, once a frame each) and its pads
through XInput; the bridge is the game's `dinput8.dll`, so `input.rs`
detours the devices' `GetDeviceState` and `GetDeviceData`,
`XInputGetState`, and the raw input calls (which the game turned out not to
use), and hands back "nothing held" while the menu is open. The
menu itself reads the keys with `GetAsyncKeyState` and the pad with the
real `XInputGetState`, and only while the game's window is in front.
The menu is worked with the keyboard or a pad, not the mouse.

The menu is the crate `na_menu` (egui, painted by hand in the game's
colours); the bridge draws it on the frame it shares with wgpu at `Present`.
`na_settings` shows the same menu in a window of its own, for changing
things from outside the game:

```sh
cargo run --release -p na_settings            # or target/release/na_settings.exe [game folder]
```

Both write `na_bridge_settings.txt` beside the game's executable
(`na_config`): `key = value` lines, read again by the bridge within a third
of a second of being written, so it can be edited by hand as well.

| Key | Default | |
|---|---|---|
| `remake` | `on` | the scene drawn by our renderer |
| `split` | `0` | with `remake`: the game's own picture left of this share of the width, ours right of it |
| `gain` | `10` | from our light values to the game's |
| `ambient` | `0.25` | our sky's light, as a share of a real sky's, where the game gives none of its own |
| `shadow_type` | `maps` | with `remake`: `maps` (the menu's NORMAL) or `rays` (on a card that traces rays: the sun's shadows by rays past everything solid; leaves, wire and grass stay on the maps) |
| `shadows` | `high` | with `remake`: `low`, `medium`, `high` or `ultra`; how fine the sun shadows are (see "Shadow quality"); with `rays`, also 2, 4, 8 or 12 quarter-rays a pixel |
| `contact_shadows` | `medium` | with `remake`: `off`, `low`, `medium` or `high`; the small shadows where things touch |
| `gi_type` | `baked` | with `remake`: `baked` (the game's own light of the surroundings and its cube maps), `probes` (DDGI), `rays` (from every pixel) or `path` (the same, traced as paths: experimental); see "Light in the shade" |
| `gi` | `medium` | with `probes` or `rays`: `low`, `medium` or `high`; 64, 128 or 192 rays a probe a frame |
| `gi_bounce` | `2` | with `probes` or `rays`: how strongly lit surfaces throw their light and colour about (0 to 4; 1 as in the real world) |
| `occlusion` | `screen` | `off`, `screen` (the bridge's own from the picture's depth, under the game's renderer too; the menu's NORMAL) or `rays` (with `remake`, on a card that traces rays) |
| `occlusion_quality` | `medium` | `low`, `medium` or `high`: 2x4, 3x6 or 4x8 directions and steps on screen; 1, 2 or 4 rays a pixel |
| `occlusion_intensity` | `1` | how dark: the openness found raised to this (0 to 2) |
| `fog_type` | `classic` | with `remake`: `volumetric` or `classic`; the fog in the sunlit air, or the game's own by distance at full size with its shafts over it |
| `fog` | `medium` | with `volumetric`: `low`, `medium` or `high`; how finely the fog and its light shafts are walked (see "Fog and light shafts"). The classic fog always walks for its shafts at `medium`, and not at all with `light_shafts = 0` |
| `fog_density` | `1` | how thick our fog is, as a multiple of the game's own for the place (`haze` in older files) |
| `fog_distance` | `1` | how far off it lies, as a multiple of where the game's does |
| `light_shafts` | `1` | how strong the sun's shafts in the air are, as a multiple of the game's own |
| `level_of_detail` | `medium` | with `remake`: `low` (one level coarser than the game picks), `medium` (the game's), `high` (one finer) or `ultra` (two finer); see "Levels of detail" |
| `trees` | `original` | with `remake`: `generated` (ours; the menu's ALTERNATIVE, which the file also takes), `original` (the game's), or by hand `upscaled` (the game's with upscaled textures, shown as ORIGINAL in the menu); see "Tree variants" |
| `bushes` | `original` | with `remake`: `original` (the game's) or `alternative` (ours, see "New vegetation") |
| `grass` | `medium` | with `remake`: `off` (the game's), `low`, `medium` or `high`; grass grown blade by blade, and how much of it |
| `grass_type` | `original` | with `grass`: `lush`, `dark`, `dry`, `windswept`, `original` or `varied` (see "Kinds of grass") |
| `grass_tall_density` | `1` | with `grass`: how many blades, as a multiple of what `grass` grows (0 to 2) |

The menu fades what the others leave meaningless (GI quality and bounce
with BAKED, occlusion quality and intensity with it off, fog quality with
CLASSIC, grass type and density with no grass); faded entries can be
chosen, for their explanation, but not changed.

Files written before 2026-10-26 are read into these keys: `ray_shadows`
other than `off` is `shadow_type = rays`; `ray_occlusion` other than `off`
is `occlusion = rays` at its level, else `ambient_occlusion` is `screen` or
`off`; `gi = off` is `gi_type = baked`; `fog = off` is `fog_type = classic`;
`vegetation = off` is the game's bushes and grass. What has left the
settings is fixed, or reached by the files in the dump folder: our renderer
always takes the game's light of the surroundings and its cube maps under
whatever GI adds (`remake.ambient`, `remake.reflections`), all of the game's
lamps (`remake.lights`), no sky occlusion (`remake.sky`), no bounced sunlight
(`remake.bounce`) and no smoothing (`remake.on`'s fifth number); leftovers
are marked with `remake.who`; our filter for the game's own sun shadows,
its extra cascade and the corner panel are off unless `shaders.on`,
`shadows.mid` or `panel.on` is there.

With the panel off (the default), the menu closed and no capture asked for,
the bridge doesn't share the frame with wgpu at `Present` at all.

For scripts, files in the dump folder override the settings while they
exist: `remake.on` (which may hold split, gain, ambient, haze and smoothing,
in that order), `remake.off`, `remake.who` (mark leftovers), `remake.debug`
(one of our renderer's debug views, by name), `remake.lod` (a level of
detail by name, and optionally how many seconds a change of level takes),
`remake.flora` (`off`: the game's bushes and grass whatever the settings say), `remake.trees`
(`generated`, `upscaled` or `original`), `remake.grass`
(`off`, `low`, `medium` or `high`), `remake.grasstype` (a kind of grass,
optionally followed by the density), `remake.shadows` (`low` to `ultra`),
`remake.fog` (`off`, `low`, `medium` or `high`), `remake.fogtype`
(`volumetric` or `classic`), `remake.ambient` and
`remake.reflections` (`sky` or `game`), `remake.sky`, `remake.contact`,
`remake.lights`, `remake.rayshadows` and `remake.rayocclusion` (`off` to
`high`), `remake.bounce` and `remake.gi` (`off` to `high`, optionally
followed by how strong: for `gi`, the bounce strength), `remake.gitype`
(`probes` or `rays`), `remake.leaves` (the leaf colour
gains),
`remake.onepass` (our renderer without its depth pre-pass), `shaders.off`,
`ao.off`, `shadows.nomid`.
`passes.log` is a request, not a switch: the next 240 changes of render
targets are logged with the pass each was taken for. So are
`burst.request` (holding a number: that many consecutive frames, sixteen at
most, are written as `burst_00.png` and so on at half size, for seeing what
moves from one frame to the next) and `sway.log` (the wind's seeds for each
kind of swaying draw, for six frames, into the log). Test
scripts use these and leave the settings file alone: it is its owner's.

## Replacing a shader

`pack/shaders/<hash>_<any name>.hlsl` replaces the game's pixel shader with
that bytecode hash (`shaders.rs`). It's compiled as `main`, `ps_5_0`, when
the game creates the original, and bound in its place by a detour on
`PSSetShader`. It runs in the game's own draw call with the game's textures,
samplers and constant buffers bound, so it declares the registers the
original does. Nothing is copied between devices and nothing is read back,
which makes this the cheapest way for our code to affect the game's lighting.

```sh
python -I tools/check_shaders.py "pack/shaders/*.hlsl"    # compile as the bridge will
```

Two files in the dump folder help while writing one, with the game running:

- `shaders.reload`: recompile every replacement from its file
- `shaders.off`: while it exists, the game's own shaders run

## Measuring what something costs

With dumps on, `timing.rs` brackets work with GPU timestamp queries one frame
in sixteen and logs the averages with every capture: a full-screen draw made
with a replaced shader (ours, or the game's own when replacements are off),
each ambient occlusion pass, and the sun shadow pass. It also clocks the CPU
time of the ambient occlusion injection. Creating `timing.reset` zeroes the
averages, so a figure can be taken for one scene; an average that spans menus
and loading screens says little.

**A pair of timestamps measures elapsed time on the GPU, not work.** If the
commands between the two stamps reach the GPU in two batches, the pair also
counts the wait for the second batch. This cost a day of confusion: the
ambient occlusion blur, sixteen texture reads a pixel at half resolution,
read as 4 to 5 ms. Three things showed it was a wait:

- making the blur four times heavier didn't change the figure
- adding 0.7 ms of work to the pass before it shortened the figure by 0.7 ms
- a full-resolution pass doing more work measured 0.09 ms

So in measured frames each ambient occlusion pass is followed by a `Flush`,
which hands its commands to the GPU at once. The blur then reads 0.03 ms.

Two things that don't work as a cross-check on this machine:

- **The GPU's load** (`nvidia-smi`): it stays near 39% whether a feature is on
  or off, most likely because the driver scales the GPU's clock with demand.
  It didn't register passes known to cost 0.3 ms.
- **The frame rate**: the game is capped at 60, and nothing here comes near
  using up a frame.

The bracket around the sun shadow pass spans 600 draws and several batches,
so it is a loose figure: it has read anywhere from 0.03 to 0.4 ms across
sessions. Only back-to-back readings in one session mean anything.

## Diagnostics runs

For a walk through the game that is to find out what stutters, what looks
wrong and what costs most, `diag.rs` writes down every frame. A run goes on
while `diag.on` is in the dump folder (`tools/diag.ps1 start -Name rt-on`,
`stop`, `status`); the file's text names the run. Each run gets
`na_bridge_dump/diag/<name>_<time>/`:

| File | What is in it |
|---|---|
| `frames.csv` | A row per frame. Its time since the last is split three ways: the game's render thread (ours in its colour pass given apart, with its parts: lists, posing, recording, submit, signal, wait), the bridge at `Present`, and how long the game's own `Present` held the thread. Then what went on: models arriving and loading, lists made over, shadow maps redrawn, ray structures built, cube maps handed over, the scene reader's cost, what was in view, memory, the camera, and `cfg`, the settings in force. `flags` names any tool at work in the frame (a capture, a bookmark, the menu, the view off): such frames are no measure. |
| `gpu.csv` | Our GPU time by part for every frame the timer keeps up with (one in two or three), by frame number. |
| `events.log` | The whole bridge log while the run lasts, with the run's own `diag:` lines: `config N` (the settings spelled out), hitches with their frame's account, `place` (every 10 s once the camera has gone 30 m: what stands about), models arriving and how long they took, `LEFTOVER` and `SLOW LOAD`, textures smaller than the game's, the game leaving or coming back to a world, camera jumps, bookmarks. |
| `leftovers.csv` | Who drew the lit scene, counted one frame in thirty (one in 120 outside a run): the game's own draws by model and why it still made them, geometry the scene doesn't know by its shaders and why, and how many of the game's draws were in our picture. |
| `lod.csv` | Every model in the camera's lists, per level-of-detail setting: the levels it has, the levels the game asked for and ours drew (meshes times placements), and where the setting couldn't apply: one level only, nothing coarser, meshes with one level in a model with more, batches with no level, the pack's trees in a tile (drawn at the game's level), grass, posed models kept at the game's level for want of bones. Written over every 10 s. |
| `textures.csv` | Every texture of every model loaded: the slots that use it, where ours came from (the model's own pack, a shared bundle, the pack's replacement, nowhere), its size and mips, the largest size the game itself made of that ID (from the texture hook's hashes and `texture_hashes.txt`), the largest copy in the game's data, and a verdict. About 300 IDs ship in copies of different sizes, and ours takes the first bundle by name, so "smaller than the game's" is a real possibility. |
| `marks/` | Bookmarks: F9 in the game (or `mark.request`, whose text names it) takes `info.txt` (the last frames' timings, the settings, every model in view with its state and levels, the last count of who drew the scene), then pictures one frame apart: `ours`, `leftovers` (the game's draws pink), `lod`, `texels`, `shadow`, `gi`, `albedo` and `game` (the view off), then, once the view has settled again, a frame trace and a burst of eight. A leftover found by the count takes a small bookmark by itself (ours and the leftovers marked), at most one in 20 s. |

`texels` is a debug view of its own (`remake.debug` = `texels`): each
surface coloured by its albedo map's size (red 256 or less, orange 512,
yellow 1024, green 2048, blue larger), striped where a texel covers more
than two pixels, a map too coarse for how close it is seen.

`tools/diag_report.py` (or `tools/diag.ps1 report -Last 2`) reads a run and
writes `report.txt` beside it: frame times per config (fps, 1% low, the
render thread's time and ours, our GPU by part), hitches with what grew in
them against each part's own recent median, memory, the 50 m squares that
cost most, leftovers apart from slow loads, the models the LOD setting
didn't reach and why, textures smaller than the game's, the bookmarks, and
what else the log complained of. Two runs, or two configs in one run, are
compared side by side.

While a run is on the remake view's GPU timer measures every frame it can,
and the census counts four times as often; nothing else changes.

## Ambient occlusion

The game's material shaders can multiply a surface by an occlusion texture
(`t17`), but in every frame traced each mesh's constants also saturate that
term to 1, and no pass renders into the texture. So occlusion is added to
the lit scene instead (`ao.rs`).

The injection point is the game's own full-screen draw that copies the lit
opaque scene aside (`filter09_Sub2.pso`): the scene is lit, nothing
transparent has been drawn, and the game has the scene colour, the linear
depth, the sun shadow mask and the camera's constants bound. The bridge
watches for that shader and, before letting the draw through, makes the same
draw four times with shaders, inputs and targets of its own
(`pack/shaders/ours/`):

1. `ao_depth.hlsl`: the depth at half resolution, in metres
2. `ao.hlsl`: horizon-based occlusion from that depth, with normals
   reconstructed from it too, since the game has none to give
3. `ao_blur.hlsl`: a 4x4 average that cancels pass 2's sampling pattern
   exactly. No noise is left over, which matters in a game with no temporal
   anti-aliasing
4. `ao_apply.hlsl`: upsampled along depth edges and multiplied into the
   scene colour, held back where the sun reaches

Then the render targets, viewport, blend state, pixel shader and the four
texture slots it used are put back. A frame missing any input is left alone,
and the log says when occlusion starts or stops running.

The effect fades out with distance, by how many pixels its one-metre radius
covers. Without that, distant foliage (every pixel a leaf at a different
depth) came out as dark blotches.

`ao.off` in the dump folder switches it off while the file exists;
`ao = 0` in `na_bridge.cfg` switches it off for good.

One assumption to keep an eye on: the scene copy has been in every frame
traced, but nothing says the game always makes one.

## The shadow atlas

The game creates its sun shadow atlas as three 2048x2048 render textures.
`shadows.rs` creates them `shadow_scale` times larger each way (2 by default;
`shadow_scale = <1-4>` in `na_bridge.cfg`, or `tools\bridge.ps1 install
-ShadowScale <n>`) and tags them. Detours on `OMSetRenderTargets`,
`RSSetViewports` and `RSSetScissorRects` then scale the viewport and scissor
rectangle whenever a tagged texture is the render target. The game may set
its viewport before or after binding the target, so what it last asked for is
remembered and applied again, at the right scale, each time the target
changes.

A cascade of the bridge's own goes in the atlas's free fourth tile, between
the game's first two in size (`shadow_mid = <0, or 2-6>`, default 3; what it
is and why is in [render-pipeline.md](render-pipeline.md)). Three more hooks
serve it:

- `CreateBuffer`: the game's 368-byte shadow constant buffer is noted as it's
  created, and pinned.
- `Map` and `Unmap`: when that buffer is unmapped, our matrix is worked out
  from what the game just wrote and put in the fourth place.
- The draw calls: while the atlas is bound with the second tile's viewport,
  each draw is made a second time into the fourth tile, with our buffer in
  vertex-shader slot 5, and the game's buffer, viewport and scissor rectangle
  put back.

The matrix is only handed to the shaders once a frame has really drawn the
cascade, so a scene whose shadow pass isn't laid out this way is left alone.
`shadows.nomid` in the dump folder switches the cascade off while it exists.

`shadows.native` in the dump folder is a test switch: while it exists the
viewports aren't scaled, so the cascades are drawn at the game's own size into
the corner of the enlarged textures. With `ATLAS_USED` set to match in our
receiver shader, that compares the two resolutions on the very same frame.
The whole shadow pass is timed like the replaced draws are.

## Running it

```sh
cargo build --release -p na_bridge -p na_bridge_host
target/release/na_bridge_host.exe          # exit code 0 = all checks passed
```

```powershell
powershell -File tools\bridge.ps1 install -Dump    # status | install | uninstall; -Pack <dir> to choose a pack
```

The log is `na_bridge.log` beside the game's exe. With a `na_bridge_dump`
folder there (`-Dump` creates it), the bridge writes one full-size PNG per
swap-chain size. Whenever a file named `capture.request` appears in that
folder it writes `capture.png` (half size, or full size if the file contains
the word `full`), the texture census (`textures.csv`), the buffer census
(`buffers.csv`), and lines on video memory, frame times and shader timings.
That is how a script sees what the game is doing:

```powershell
powershell -File tools\load_save.ps1 -Slot 3 -Out shots\bridge\now.png   # start the game, load a save, capture
powershell -File tools\send_keys.ps1 enter           # keys go only to a foreground game
powershell -File tools\game_window.ps1 minimize      # info | minimize | restore
powershell -File tools\close_game.ps1                # close the game, unless someone is playing
python tools/census.py shots/bridge/textures.csv pack/texture_hashes.txt
```

`load_save.ps1` only navigates menus; it never opens a save menu.
`close_game.ps1` refuses if a controller, the keyboard or the mouse has just
been used: test runs leave the game open, and its owner sometimes starts
playing in it. `tools\game_helpers.ps1`, dot-sourced, has the capture, trace
and walk-to-the-test-spot helpers the test sessions use.

`tools\tour.ps1` is the way to look at the remake view somewhere: it loads a
save and, at each stop of a walk given on the command line, captures the
same view three times (ours, the game's own, and ours with the leftovers
marked), with frame traces and our renderer's debug views on request.
`tools/trace_who.py` reads a trace's draw list and says who made the lit
pass's draws and which have no draw in the depth pre-pass.

```powershell
powershell -File tools\tour.ps1 -Slot 3 -Name look -Stops "stay;fence;look:900,0;w:3000;debug:shadow;trace"
```

Environment variables: `NA_BRIDGE_DISABLE=1` (forward dinput8 and do nothing
else), `NA_BRIDGE_LOG=<file>`, `NA_BRIDGE_DUMP=<dir>`, `NA_BRIDGE_PACK=<dir>`,
`NA_BRIDGE_DATA=<dir>` (the game's `data` folder, if it isn't beside the exe).
A game launched through Steam doesn't inherit a shell's environment, which is
why `na_bridge.cfg` and the dump folder exist as alternatives.
