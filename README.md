# NieR:Automata Remaster

A rendering mod for the PC version of NieR:Automata. The game runs as it
always has, and a new renderer, written in Rust on wgpu, draws its world,
characters and lighting inside the game's own frame.

It is an unofficial fan project, not affiliated with or endorsed by Square
Enix or PlatinumGames. It needs your own copy of the game, and contains none
of the game's textures, models or sound.

Some scenes run slower than with the game's own renderer: the settings menu
(F1) has a quality level for each effect.

## What it does

- Sun shadows with soft edges, contact shadows, and shadows from lamps
- Global illumination from light probes, or the game's own baked light
- Ambient occlusion, volumetric fog and light shafts
- Ray-traced shadows, occlusion and global illumination, and path tracing,
  on graphics cards that can
- DLSS (with Ray Reconstruction), FSR and TAA
- Grass grown blade by blade, that bends away from whoever walks through it
- Water that ripples
- Level-of-detail settings, with gradual changes in place of pops
- Mods: textures (Special K packs work as they are), Lua scripts and native
  plugins, turned on and off while the game runs
- A Photo Mode, which is one of those mods

## Installing

You need the Steam version of the game (the build since the June 2021 update),
64-bit Windows, and a graphics card with DirectX 12.

1. Download `NieRAutomata-Remaster-Setup` from this page's Releases.
2. Close the game and run it. It finds the game, or asks where it is.
3. Start the game.

The installer isn't signed, so Windows may warn about it. If another mod
already uses `dinput8.dll` (FAR, for one), it is kept and still loads.

| Key | |
|---|---|
| F1 | settings |
| F2 | mods |
| F3 | Photo Mode |

To take it out, use Windows' Apps list or `NieRAutomata-Remaster-Uninstall.exe`
in the game's folder. No file of the game's is changed.

To make mods, read [mods/MODDING.md](mods/MODDING.md).

## Building

You need Rust, and Windows with the MSVC build tools. Tell the tools where the
game's `data` folder is with `NA_DATA`, if it isn't in Steam's usual place
(`.cargo/config.toml`), and where the game is with `NA_GAME`.

```sh
# The game's shaders by content hash: made from your copy of the game, not in this repository
cargo run --release -p na_tools -- shader-hashes "$NA_DATA" pack/shader_hashes.txt

# The bridge: build, test against a stand-in game, install into the real one
cargo build --release -p na_bridge -p na_bridge_host
target/release/na_bridge_host.exe
powershell -File tools/bridge.ps1 install                 # status | install | uninstall

# The installer. Needs the DLSS SDK, the FidelityFX SDK and the Vulkan SDK (for
# dxcompiler.dll): set DLSS_SDK, FFX_SDK and VULKAN_SDK to their folders.
powershell -File tools/release.ps1

# Tests; the ignored ones read the real game's data
cargo test --workspace
cargo test -p na_formats -- --ignored --nocapture
```

Without `DLSS_SDK` the bridge is built without DLSS.

## Crates

| Crate | What it is |
|---|---|
| `na_archive` | CPK archives, @UTF tables, CRILAYLA compression, DAT bundles, and `GameData` (every CPK behind one path lookup) |
| `na_formats` | WMB3 models, WTA/DDS textures, LAY layouts, the world tile grid, and telling textures and geometry by content hash |
| `na_render` | the renderer (wgpu 29) |
| `na_bridge` | the in-game bridge: a `dinput8.dll` that runs a wgpu D3D12 device beside the game's D3D11 one, reads the game's scene from its draw calls, and draws it with `na_render` |
| `na_bridge_host` | a stand-in game that tests the bridge without launching NieR |
| `na_menu`, `na_settings`, `na_config` | the settings menu, the same menu in a window of its own, and the settings file |
| `na_mods`, `na_script` | the players' mods, and their Lua |
| `na_example_plugin` | a native plugin that `na_bridge_host` tests with |
| `na_installer` | the installer; `na_pack_installer` packs the files onto it |
| `na_tools` | `na`, a command-line inspector and extractor, and the texture export and packing tools |
| `na_viewer` | window or offscreen-screenshot viewer for models and world areas |

How it works:
- [docs/bridge.md](docs/bridge.md): the bridge, the renderer and every setting
  (working notes, long)
- [docs/render-pipeline.md](docs/render-pipeline.md): how the game renders
- [docs/textures.md](docs/textures.md): replacing textures

## Looking at the game's data

```sh
cargo run --release -p na_tools -- inventory "$NA_DATA" --deep
cargo run --release -p na_tools -- model "$NA_DATA" pl0000       # NA_VERBOSE=1 for material params
cargo run --release -p na_tools -- lay "$NA_DATA" wd1/g11119     # a world tile's prop layout
cargo run --release -p na_tools -- texture "$NA_DATA" 4e9c16f4   # where a texture ID lives, and what it is

# A character; and the City Ruins, a tile plus its neighbours
cargo run --release -p na_viewer -- --hide Armor,Broken,serious pl0000
cargo run --release -p na_viewer -- --radius 1 --sun 40,35 wd1/g11119
```

Viewer controls: left drag orbits, right drag looks around, middle drag pans,
the wheel zooms; WASD flies, Q/E go down and up, Shift goes faster; F reframes,
V cycles debug views, L puts the sun behind the camera.

## What the data turned out to be

- **The open world (`wd1`…`wd5`) is a hex grid of tiles** named `gXXXZZ`.
  - Tiles are flat-top hexagons of circumradius 100 m.
  - Columns (XXX) are 150 m apart in +x and rows (ZZ) are 173.2 m apart in +z.
  - Odd columns sit half a row (−86.6 m) lower.
  - Each tile is a tile-local WMB plus a `.lay` of props (`bg/*`) in the same
    space.
  - Nothing in the files stores tile positions. The grid was measured from
    border vertices that neighbouring tiles share (`world_tile_grid_seams`).
- **Textures are referenced by 32-bit ID.** About 18,800 exist, and shared
  ones live mostly in `misctex/`.
- **Normal maps are DirectX-style** (green toward −v). This was measured from
  the meshes (`tangent_frame_convention`).
- **Models carry a `SHADOW` LOD (level −1).** These are low-poly
  shadow-caster proxies on placeholder materials. They're drawn only into the
  shadow cascades, never seen.
- **`bg/bga*` props in tile layouts are editor markers** for gameplay areas
  (flat-colour cubes and planes), which the viewer leaves out. One of the
  family is not a marker: `bg/bga000` is the game's sky sphere, which it
  moves to the camera and draws every frame.
- **The game uploads geometry as stored, and draws parts of models.** A hash
  of a vertex buffer's bytes names its model, a draw call's index range is a
  batch or a run of batches, and the game picks which to draw per frame
  (level of detail, and only the pieces of a tile in view). See
  [docs/render-pipeline.md](docs/render-pipeline.md).
- **The original renderer is a depth pre-pass + Forward+, with no G-buffer.**
  Measured by tracing frames of the running game, which corrected an earlier
  reading of the shader files. See
  [docs/render-pipeline.md](docs/render-pipeline.md).
- **Texture IDs aren't unique, and sRGB is a flag bit.** About 25,000 stored
  textures are 15,362 distinct images, so replacements are keyed by a hash of
  the original's pixels. Bit 26 of a texture's index flags is what makes the
  game sample it as sRGB. See [docs/textures.md](docs/textures.md).

## Licence

[MIT](LICENSE).

## Third-party software

The installer carries NVIDIA DLSS and AMD FidelityFX Super Resolution
libraries under their own licences (installed in `na_pack/licenses`), and
Microsoft's DirectX shader compiler. None of them are in this repository.
This software contains NVIDIA DLSS. NVIDIA and DLSS are trademarks of NVIDIA
Corporation.

NieR:Automata is a trademark of Square Enix. All rights to the game belong to
its owners.
