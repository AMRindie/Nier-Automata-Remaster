# Texture replacement

The game's textures, replaced with others while it runs. The
bridge swaps each texture as the game creates it; the same pack is read by
the standalone viewer, so a replacement looks the same in both.

## What the game does (measured)

The bridge records every `CreateTexture2D` call when dumps are on
(`na_bridge_dump/textures.csv`; `tools/census.py` summarises it). Loading
save slot 3 (Factory: Entrance) from a cold start:

- 3,338 textures created, 3,113 of them with pixel data.
- All but two of those (images made at run time) are **immutable, created
  with all their mips in one call**, bound as a shader resource and nothing
  else. No streaming of mips, no later updates.
- Formats: BC1 and BC3 (each as sRGB or not), BGRA8 for UI, A8 for fonts.
- The game creates every view with an **explicit format and mip count**
  that match the texture it thinks it made.
- 3,101 of the 3,103 hashable textures are found in the game's archives by
  the hash of their top mip. The two misses are images made at run time.

So one hook on one call sees the whole of a texture, and can substitute it.

Two findings about the data itself:

- **sRGB is bit 26 of a texture's flags** in its `.wta` index
  (`0x04000000`). The index's own format field never says sRGB. Checked
  against the formats the game passed to D3D11: they agree for every model,
  world and effect texture (the UI system forces sRGB on 30 of its images).
- **Texture IDs aren't unique.** The game stores about 25,000 textures under
  21,617 IDs, but they are only 15,362 distinct images. 3,344 images exist
  under several IDs, and 556 IDs name more than one image (effect and UI
  packs reuse small numbers).

Textures live in three kinds of container, and the tools read all of them:
a `.wta` index with its `.wtp` pack, either split across a `.dat`/`.dtt`
pair or loose side by side; a `.wtb`, which is both in one file; and any of
those nested inside another bundle.

## The pack

```text
pack/
  texture_hashes.txt        hash -> ID, for every texture in the game (derived)
  textures/<hash>.dds       one replacement per original image
```

`<hash>` is the XXH3-64 of the **original** texture's top mip, as 16 hex
digits. The hash is the key because IDs aren't unique, and because one
replacement then covers every ID that shares the image.

A replacement can be any size, with any number of mips, in BC1, BC2, BC3,
BC7, RGBA8 or BGRA8. Whether it's read as sRGB is decided by how the game
uses the original, never by the file. Cube maps and texture arrays aren't
replaced.

## Making replacements

```sh
# One texture, by ID (model and world textures). Prints the file name its
# replacement must have.
na texture-export "$NA_DATA" 000a5b07 a2_body.png
na texture-pack a2_body_new.png pack/textures/1913148b917c50af.dds          # BC7, with mips
na texture-pack normal_new.png pack/textures/<hash>.dds --data              # normal and mask maps

# Many at once. The list has one hash per line; export sorts them into
# colour/ and data/ by the sRGB flag, since the two are packed differently.
na texture-export-set "$NA_DATA" hashes.txt work/
#   ... upscale or repaint work/colour/*.png and work/data/*.png ...
na texture-pack-dir work/colour pack/textures
na texture-pack-dir work/data pack/textures --data

# The world's most-used textures, for working on by hand: ranked by the area
# they cover in the open world (wd1-wd5 tiles, and props once per placement;
# batches wider than 450 m, the sky's dome, the sea and far hills, left out),
# the top 40 exported with their normal maps and masks, one folder each, with
# INDEX.txt (what each is, where used) and usage.tsv (every colour texture).
na texture-top "$NA_DATA" exports/textures [count]
# Packs whatever in there differs from the game's into pack/textures; what it
# packed before from a file that is the game's again is taken back (its list
# is exports/textures/packed.txt: nothing else in pack/textures is touched).
# Besides painted-over game files, a folder may hold a texture set as a
# library names it (Poly Haven, ambientCG: diff, nor_gl/nor_dx, arm, ao,
# rough, metal, disp; PNG, JPEG, TGA, EXR), told apart by the last words of
# each name and put into the game's form (crates/na_tools/src/sets.rs): ao,
# roughness and metal become the mask, an OpenGL normal is turned over (by
# its name, or measured: a normal map read the wrong way up has curl), a
# colour without alpha keeps the game's, a height map becomes a layered
# ground's colour alpha (only where the game's alpha is a height, not flat:
# grass's is all 255, which keeps every other layer off it; and stretched to
# the game's spread, rank kept: Material-461-A's dry grass height spans 0.47
# to 0.58 against the game's 0.08 to 0.90, and the layers blend against the
# game's spread). In the meadows' material gravel is layer 1, dry grass 2,
# grass 3: gravel's alpha decides where dry grass covers it, dry grass's
# where grass does. Each folder's texture.txt says which game textures
# it stands for; a normal map or mask shared with more than 8 other colour
# textures (the flat 32x32 mask 4e9c16f4 has 429) is not replaced.
na texture-repack "$NA_DATA" exports/textures pack

na texture-list "$NA_DATA" cache/textures.tsv        # every texture: hash, ID, size, format, flags
na texture-hashes "$NA_DATA" pack/texture_hashes.txt # rebuild the index (about 25 s)
```

Colour textures get their mips averaged in linear light, weighted by alpha so
the junk colour under transparent texels doesn't fringe cut-out shapes. Data
textures are averaged as stored. Compression is Intel's ISPC compressor.

`na_viewer --pack pack <model or tile>` renders with the pack applied.

## Mods

Players' texture mods live in `mods/` beside the game's exe, one folder each
with a `mod.json` (`crates/na_mods`; the guide for mod makers is
`mods/MODDING.md`, shipped with every install). F2 in
the game lists them in priority order, on or off; the order is kept in
`mods/load_order.txt`. **For each texture, the first mod that is on and has
one wins it**; the pack's own `textures/` come after every mod.

A mod's files are named by Special K's hash (8 hex digits) or ours (16).
Special K's is CRC32C (Castagnoli) of the top mip as the game hands it over
(`na_formats::special_k`); against GPUnity's texture pack (Nexus mod 5, made
for Special K) 296 of its 302 files match a game texture, and the other six
are misnamed (`937E19F2old.dds`, a 9-digit name) or for images made at run
time, which Special K wouldn't load either. A Special K pack dropped into
`mods/` is given a `mod.json` as it is found. `na mod-check <data> <folder>`
says which game texture each file of a folder replaces.

## In the game

`crates/na_bridge/src/textures.rs` and `mods.rs`. The game's textures are
immutable, so swapping them as they are created (how this worked until
2026-10-27) can't be undone when a mod is turned off. They are swapped where
they are bound instead:

1. **`CreateTexture2D`**: the game's texture is created as asked. Its top
   mip is hashed both ways and the hashes stored on the D3D11 object as
   private data. With "Dump textures" on (F2), it is also written to
   `mods/_dumped textures/<crc>.dds`.
2. **`CreateShaderResourceView`**: a view of all of a hashed texture is
   remembered by its address, until `ID3DDestructionNotifier` says it is
   destroyed.
3. **`PSSetShaderResources`, `VSSetShaderResources`,
   `CSSetShaderResources`**: each remembered view is looked up in the mods
   (once per change of them, then remembered); where one has a file, a view
   of that file's texture is bound instead. The file is read and its
   texture made on a thread of the bridge's the first time it is wanted (the
   original is bound meanwhile, a few frames), and let go when no view
   settles on it or nothing has bound it for a minute.

Only what the game actually draws with is ever made: a model our renderer
draws never has its D3D11 textures bound. Our renderer
(`crates/na_bridge/src/remake.rs`) puts the mods' textures in as it loads a
model, and loads a model again when the mods now settle one of its textures
otherwise; the old one is drawn until the new one arrives.

The mods folder is looked at every two seconds; anything changed in it (a mod
added or taken out, a file of one saved again, `load_order.txt` edited) is in
force at the next bind. With no mod on, a bind costs one atomic load.

`na_bridge_host` checks it end to end: two mods replacing the same texture
(the first's is bound), one the pack replaces, one nobody does, then the
first mod and both turned off by rewriting `load_order.txt`; and F2, Enter
and F2 again in the menu.

`D3D11CreateDevice` is detoured first of all, before the slower swap-chain
probe, so these hooks are in place when the game's device comes into being.
The log confirms it on every run ("hooked from the start").

## Results (the earlier swap at creation)

`na_bridge_host` creates two textures the way the game does and checks what
D3D11 actually holds: the one with a replacement comes out at the new size,
format and mip count with a working view of all of it, and the other is
exactly as asked.

In the real game, with a test pack made by `tools/demo_pack.py` (every colour
texture of 512 px or more that the scene loads, enlarged 2x and stamped with
a grid; 460 files, 1.4 GB of BC7), against a run with an empty pack, both
loading slot 3 at 2560x1440 on an RTX 3070:

| | No replacements | Test pack |
|---|---|---|
| Textures replaced | 0 | 527 (all 460 files used) |
| Failed creations, refused views | 0 | 0 |
| Frame rate in play | 59.7 fps | 59.9 fps |
| Video memory | 1.9 GB | 2.9 to 3.2 GB |
| Time spent on replacements | none | 2.9 s, spread over the loads |

The test pack proves the path and its cost. It adds no detail: enlarging with
a plain filter can't. Real replacements go through the same commands with a
real upscaler or an artist in the middle.
