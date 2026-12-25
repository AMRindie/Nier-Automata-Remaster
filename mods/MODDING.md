# Making mods for NieR:Automata Remaster

A mod is a folder in this `mods` folder. It holds a `mod.json` that says what
the mod is, and the files it adds. A mod can:

- replace **textures**
- run a **Lua script**: options on its own page in F2, settings changed while
  it is on, hotkeys, notices ([Scripts](#scripts))
- run **native code**, a DLL, once the player allows it ([Native
  plugins](#native-plugins))

Players turn mods on and off and put them in order with **F2** in the game.
Everything happens live: no restart, not even for a new mod.

The examples below are whole mods: copy one into a folder of its own here
and it works.

---

## Your first mod in five steps

**1. Find the texture.** Start the game, press **F2**, turn on **Dump
textures**, and go where the thing you want to change is. Every texture the
game loads from then on is saved to `mods/_dumped textures`. Turn it off again
when you have what you need.

**2. Pick it out.** Open `mods/_dumped textures`. The files are DDS images.
These programs open them:

- [Paint.NET](https://www.getpaint.net) (free, reads and writes DDS)
- GIMP 2.10 or newer (free)
- Photoshop with [Intel Texture Works](https://github.com/GameTechDev/Intel-Texture-Works-Plugin)

The file's name is the name your replacement must have, for example
`A006408A.dds`. Don't rename it.

**3. Edit it.** Paint over it, recolour it, or make it larger. Save it as DDS
**with mipmaps** (see [Texture rules](#texture-rules)).

**4. Make the mod's folder.**

```text
mods/
  My Mod/
    mod.json
    textures/
      A006408A.dds
```

`mod.json` needs only a name:

```json
{
  "name": "My Mod"
}
```

**5. Look at it.** Press **F2**. Your mod is at the top of the list, and on.
While you work, just save the DDS again: the game picks up the change within
two seconds.

---

## mod.json

| Key | Needed | What it is | If left out |
|---|---|---|---|
| `name` | yes | Shown in the F2 menu. | |
| `version` | no | Shown under the name. | nothing shown |
| `author` | no | Shown under the name. | nothing shown |
| `description` | no | One or two sentences, shown in F2. | nothing shown |
| `url` | no | Where the mod comes from. | |
| `textures` | no | Folders in your mod that hold textures. Everything under each is searched. | `["textures"]` |
| `on_by_default` | no | Whether the mod starts on when a player first adds it. A mod with native code always starts off. | `true` |
| `script` | no | The mod's Lua script, in its folder. | no script |
| `native` | no | The mod's native plugin, a DLL in its folder. | no plugin |
| `native_optional` | no | Whether the rest of the mod works without its plugin, if the player doesn't allow it. | `false`: nothing of the mod is used until they do |
| `format` | no | The `mod.json` version: 2 for `script` and `native`. | `1` |

A key the manager doesn't know is listed in red in F2 (it is most likely a
typo, like `"texture"` for `"textures"`). A mistake in the JSON itself is
shown there too, with its line number.

### A full mod.json

```json
{
  "format": 2,
  "name": "Desert Overhaul",
  "version": "2.1",
  "author": "you",
  "description": "Sharper sand, rocks and ruins for the Desert Zone.",
  "url": "https://www.nexusmods.com/nierautomata/mods/0000",
  "textures": ["textures"],
  "on_by_default": true
}
```

### Textures in more than one folder

Sort your files however you like. List each top folder:

```json
{
  "name": "Machines HD",
  "textures": ["small stubbies", "medium bipeds", "bosses"]
}
```

### A mod that starts off

For optional parts, alternative versions, or a joke mod:

```json
{
  "name": "Machines HD: neon eyes",
  "on_by_default": false
}
```

### A Special K texture pack

Special K packs work as they are. Put the whole downloaded folder in `mods`.
The game writes a `mod.json` for it as soon as it finds the folder. To write
one yourself, point `textures` at the pack's folder:

```json
{
  "name": "Some Special K Pack",
  "textures": ["SK_Res/inject/textures"]
}
```

---

## Texture rules

**Names.** A replacement is named after the texture it replaces. Two kinds of
names work:

| Kind | Example | Where it comes from |
|---|---|---|
| 8 hex digits | `A006408A.dds` | Dump textures (F2), or Special K's dumps |
| 16 hex digits | `1913148b917c50af.dds` | The remaster's own tools |

Use the 8-digit names: those are what the dump gives you, and they also work
with Special K. Upper or lower case doesn't matter. A file whose name isn't a
hash (`A006408A old.dds`, `rock.dds`) is ignored, and F2 counts it as "not
used".

**Size.** Any size. It doesn't have to match the original. Use powers of two
(1024, 2048, 4096). Compressed formats need sizes that divide by 4.

**Format.** Save the DDS in one of these:

| Format | Use it for |
|---|---|
| **BC7** | Colour textures. Best quality for the size. |
| BC3 (DXT5) | Colour with smooth alpha. |
| BC1 (DXT1) | Colour with no alpha or hard on/off alpha. Smallest. |
| RGBA8 / BGRA8 | Small textures, UI. Uncompressed, so large. |

BC4, BC5 and BC6H don't work: the game's shaders read four channels.

**Mipmaps.** Always save with a full mipmap chain. Without them the texture
shimmers in the distance and costs more to draw.

**Colour or data.** Most textures are colours. Some are data: **normal maps**
(mostly blue-purple) and **masks** (odd mixes of red, green and blue). Edit
data textures as numbers: don't colour-correct them, and don't run them
through AI upscalers or filters made for photos. You don't have to set sRGB:
the game decides how each texture is read.

**Alpha.** Keep the original's alpha channel unless you mean to change it.
Leaves, hair and fences use it to cut out their shape.

**Not supported:** cube maps and texture arrays (reflections, the sky).
Their dumps aren't written.

---

## The order of mods

F2 lists mods from 1 down. **For each texture, the first mod in the list
that is on and has it wins.** A mod lower down only fills in what the mods
above it don't have.

An example. Two mods are on:

```text
1  Everything HD      replaces everything except A2
2  Character Pack     replaces 2B, 9S and A2
```

The game uses Everything HD for everything, including 2B and 9S, and
Character Pack only for A2. To have Character Pack's 2B and 9S instead, move
it above Everything HD.

In F2, under each mod, it says how many of its textures are in use right
now.

Keys in F2:

| Do | Keyboard | Controller |
|---|---|---|
| Choose | Up / Down | D-pad |
| Turn on or off | Enter | A |
| Open the mod's page | Right | D-pad right |
| Move up / down | Shift + Up / Down | LB / RB |
| Close | F2 or Escape | B |

The order is saved in `mods/load_order.txt`. You can edit it by hand, even
while the game runs:

```text
on  Character Pack
on  Everything HD
off My Mod
```

---

## Scripts

A script is Lua, the Luau kind that Roblox uses. Point `script` at it:

```json
{
  "format": 2,
  "name": "Thick Fog",
  "script": "main.lua"
}
```

```lua
remaster.set_setting("fog_density", 2.5)
remaster.log("fog is thick now")
```

The script runs when the mod is turned on, and again whenever you save any
`.lua` file in the mod while the game runs. What it set goes away when the
mod is turned off.

### What a script can do

| Call | What it does |
|---|---|
| `remaster.option{...}` | Declares an option for the mod's page in F2, and returns its value. Only while the script starts. See [Options](#options). |
| `remaster.get(id)` | An option's value now. |
| `remaster.on(event, function)` | Calls the function on an event: `"frame"` (every frame, with the seconds since the last), `"option"` (the player changed one: id, value), `"stop"` (the mod is turned off or read again). |
| `remaster.setting(name)` | A remaster setting's value, as text. Names are the ones in `na_bridge_settings.txt`, such as `fog_density`, `light_shafts`, `level_of_detail`. |
| `remaster.set_setting(name, value)` | Puts a value over that setting while the mod is on. The player's own settings file isn't touched. Returns `false` if there's no such setting. |
| `remaster.clear_setting(name)` | Gives the setting back to the player. |
| `remaster.notice(text, seconds)` | A notice at the top left of the screen (4 seconds if left out). |
| `remaster.key_down(name)` | Whether a key is held: `"A"` to `"Z"`, `"0"` to `"9"`, `"F1"` to `"F24"`, `"NUM0"` to `"NUM9"`, `"SHIFT"`, `"CTRL"`, `"ALT"`, `"SPACE"`, `"ENTER"`, `"ESCAPE"`, `"TAB"`, `"BACKSPACE"`, `"UP"`, `"DOWN"`, `"LEFT"`, `"RIGHT"`, `"INSERT"`, `"DELETE"`, `"HOME"`, `"END"`, `"PAGEUP"`, `"PAGEDOWN"`, `"MOUSE1"` to `"MOUSE5"`. Always `false` while the game isn't in front or a remaster menu is open. |
| `remaster.time()`, `remaster.frame()` | Seconds and frames since the game started. |
| `remaster.pause(on)` | Stops the game's world (`true`, or nothing) or lets it go (`false`). The game keeps drawing it, so the camera can still move: for a photo mode. It stays paused while any mod asks; turning your mod off lets it go. See [Pausing the world](#pausing-the-world). |
| `remaster.paused()` | Whether the world stands still now, for any reason (F1 and F2 pause it too). |
| `remaster.can_pause()` | Whether this version of the game can be paused. |
| `remaster.set_game_speed(speed)` | How fast the world goes: `1` is normal, `0.25` a quarter, up to `4`. `nil` gives it back to the game. |
| `remaster.game_speed()` | The world's speed now. |
| `remaster.step(frames)` | While paused, moves the world on by that many of the game's frames (1 if left out). |
| `remaster.panel{...}` | Shows a panel of your own, or replaces the one with the same `id`. See [Panels](#panels). |
| `remaster.close_panel(id)` | Takes a panel off the screen. |
| `remaster.focus(id)` | Which of your panels the arrow keys work (`nil`: none). |
| `remaster.capture_input(on)` | Keeps the game from the keyboard, mouse and pad (`true`, or nothing) while your mod uses them, the way F1 does; `false` gives them back. Your keys and `remaster.mouse()` keep working. |
| `remaster.mouse()` | The mouse while you have the input: `x`, `y` (the pointer, in panel points), `dx`, `dy` (moved since the last frame), `wheel` (notches), `left`, `right`, `middle`, and `on_panel`: the pointer is on a panel, so the mouse is the panel's (the wheel then reads 0). |
| `remaster.camera()` | The game's camera as last drawn: `x`, `y`, `z` (metres), `yaw` (degrees, 0 looks along +z, 90 along +x), `pitch` (up from level), `roll`, `fov` (top to bottom). `nil` before the first frame. |
| `remaster.set_camera{...}` | Puts the camera there, every frame until released: any of `x`, `y`, `z`, `yaw`, `pitch`, `roll`, `fov` (the rest stay). Works best with the world paused: running, the game pulls its camera back. |
| `remaster.release_camera()` | Gives the camera back to the game. |
| `remaster.hide_hud(on)` | Hides the game's HUD while your mod asks. |
| `remaster.set_grade{...}` | Grades the finished picture's colours while your mod asks (our menus and panels aren't graded). Any of: `brightness` (stops, -4 to 4), `contrast` and `saturation` (1 is as they are), `temperature` and `tint` (-1 to 1: warm, magenta), `fade`, `vignette`, `grain`, `sharpen`, `chromatic` (colour fringes; 0 to 1), `letterbox` (the picture's width over its height, such as `2.39`; 0 none), `filter` (`"None"`, `"Black & White"`, `"Sepia"`, `"Cinematic"`, `"Noir"`, `"Faded Film"`, `"Vintage"`, `"Cold"`, `"Warm"`, `"Bleach Bypass"`, `"Cross Process"`, `"YoRHa"`) and its `strength` (0 to 1). What you leave out stays as it was. If two mods grade, the one higher in the list wins. |
| `remaster.clear_grade()` | Takes the grade off. |
| `remaster.take_photo()` | Saves the next frame, full size, without any panels, in `photos` beside the game. |
| `remaster.fps()`, `remaster.latency()` | The frame rate, and the latency in milliseconds, as F1 shows them (`nil` until known). |
| `remaster.log(...)`, `print(...)` | A line in `na_bridge.log`, under the mod's name. |
| `remaster.mod` | The mod's `name`, `folder` and `version`. |
| `remaster.api` | The version of all this: 2. |

Key names for `remaster.key_down` also include `"."` (or `">"`), `","` (`"<"`),
`"-"`, `"="`, `"/"`, `";"`, `"'"`, `"["`, `"]"` and `` "`" ``.
| `require("name")` | Runs `name.lua` from the mod's folder (`"lib.util"` is `lib/util.lua`) and returns what it returns. |

When two mods set the same setting, the one higher in the list wins.

### Panels

A panel is a box on the screen in the menus' style. Pin it to a corner, an
edge or the centre with `anchor`, and move it in from there with `x` and `y`
(points on a screen 900 points tall, towards the middle of the screen). It is
`width` points wide and as tall as what is in it.

```lua
remaster.panel{
  id = "settings", anchor = "bottom_left", x = 24, y = 24, width = 460,
  title = "MY TOOL",          -- optional, large
  dark = false,               -- true: a dark strip, for a bar of key hints
  items = {
    { heading = "CAMERA" },
    { slider = "fov", label = "FIELD OF VIEW", min = 10, max = 120, step = 1, value = 50, unit = "°" },
    { toggle = "hud", label = "HIDE HUD", value = true },
    { choice = "look", label = "LOOK", choices = { "Natural", "Film" }, value = "Film" },
    { button = "photo", label = "TAKE PHOTO", enabled = true },
    { text = "Any text, wrapped to the panel.", size = 15, alert = false },
    { keys = { { "W A S D", "MOVE" }, { "P", "PHOTO" } } },
    { space = 12 },
  },
}
remaster.on("ui", function(panel, id, value)
  -- value: true/false (toggle), a number (slider), the choice's text,
  -- or true (button)
end)
```

Anchors: `top_left`, `top`, `top_right`, `left`, `center`, `right`,
`bottom_left`, `bottom`, `bottom_right`. A mod may show 16 panels.

A changed item keeps its new value on the panel; calling `remaster.panel`
again with the same `id` replaces it all. The arrow keys, Enter and
Backspace work the focused panel while your mod has the input
(`remaster.capture_input`), and a pointer that the mouse moves works every
panel. The panels are hidden while F1 or F2 is open.

### Pausing the world

Paused, everything in the game's world stops: 2B, enemies, animals, physics,
the plants' wind and the water's ripples. The camera, the HUD and the menus
don't, and the picture is still drawn every frame. A photo mode's toggle:

```lua
remaster.on("frame", function(dt)
  if remaster.key_down("F6") and not held then
    remaster.pause(not paused)
    paused = not paused
  end
  held = remaster.key_down("F6")
end)
remaster.on("stop", function() remaster.pause(false) end)
```

If two mods set a speed, the one higher in the list wins.

### Options

```lua
-- On or off: a default of true or false.
local loud = remaster.option{ id = "loud", label = "Say hello", default = true }

-- One of a few: choices.
local fog = remaster.option{
    id = "fog", label = "Fog",
    help = "Shown under the list when the option is chosen.",
    choices = { "As set", "None", "Thick" }, default = "As set",
}

-- A number: min and max, and step if you like (a twentieth of the range if left out).
local speed = remaster.option{ id = "speed", label = "Speed", min = 0, max = 2, step = 0.25, default = 1 }

remaster.on("option", function(id, value)
    if id == "fog" then
        -- ...
    end
end)
```

The player's choices are kept in `mods/_settings/<folder>.txt`, and given
back to the script the next time it starts. Keep each `id` the same between
versions of your mod, or players lose what they chose.

### Limits

Scripts run in a sandbox, so a player can trust a script mod as they would a
texture mod:

- No files, no programs: `io`, `os.execute` and `loadfile` aren't there.
  `require` only loads scripts from the mod's own folder.
- A call into the script may take 100 ms at most (its start: 1 second); the
  frame waits for it. Do little per frame.
- 64 MB of memory.

A script that breaks one of these, or hits an error, stops. F2 says why, in
red, under the mod; the line and file are in the message. Fix it and save:
it starts again.

---

## Native plugins

For what a script can't do. A plugin is a 64-bit DLL in your mod's folder:

```json
{
  "format": 2,
  "name": "My Plugin",
  "native": "my_plugin.dll"
}
```

**The player has to allow it.** A mod with native code shows `(native code)`
in F2 and starts off. Turning it on, or **Allow native code** on its page,
asks the player first, with a warning that native code can do anything on
their PC. They allow it for your mod and that exact file: when you ship a new
DLL, players are asked again. They can take it back on the mod's page at any
time.

Unless `native_optional` is `true`, nothing of the mod (textures, script) is
used until the plugin is allowed. Set it if your mod still works without its
DLL, and the question offers **Turn on without it**.

**What it exports.** `na_plugin.h`, next to this file, has the details:

```c
#include "na_plugin.h"

static const NaHost* host;

__declspec(dllexport) int na_plugin_start(const NaHost* h) {
    host = h;
    host->notice(host->host, "MY PLUGIN IS RUNNING", 4.0);
    return 0; /* anything else: it didn't start, and is unloaded */
}

__declspec(dllexport) void na_plugin_frame(double dt) { /* every frame */ }

__declspec(dllexport) void na_plugin_stop(void) { /* before it's unloaded */ }
```

`NaHost` offers what a script has: log, notices, reading and setting
settings, the time and the frame, and (API 2) pausing, slowing and stepping
the world. Check `host->size` before using the API 2 calls. For a plugin in Rust, start from
`crates/na_example_plugin` in the remaster's code.

A plugin runs inside the game. If it crashes, the game crashes; if it hangs,
the game hangs. Turning the mod off calls `na_plugin_stop` and unloads the
DLL, so stop any threads you started before returning from it.

---

## Sharing your mod

Zip your mod's folder, with `mod.json` inside it. Players unzip it into
`mods`, so the zip should look like this:

```text
My Mod.zip
  My Mod/
    mod.json
    textures/...
```

The folder's name is what the load order knows the mod by. Keep it the same
between versions, so updates keep their place in a player's list.

---

## When something doesn't work

| What you see | Why, and what to do |
|---|---|
| The mod isn't in F2 | Its folder must be directly in `mods`, not one level deeper. Folders whose names start with `_` or `.` are skipped. |
| Red text under the mod | It says what is wrong: a JSON mistake (with its line), an unknown key, or a `textures` folder that doesn't exist. |
| "No mod.json, and nothing in it the manager knows" | Add a `mod.json`. |
| "N files not used" | Those `.dds` files aren't named by a hash, or two files are named for the same texture. |
| The texture doesn't change | Is the mod on? Is a mod above it replacing the same texture? Is the name exactly the dump's? Did the file save as a format from the table above? |
| The original shows for a moment first | Normal. A mod's texture is read the first time the game draws with it, which takes a few frames. |
| "Its script stopped: ..." | The message has the file, line and error. Fix it and save the file: the script starts again. |
| "took too long" | A script call ran past 100 ms: a loop that doesn't end, or too much work in `"frame"`. |
| "Its native code isn't allowed" | Open the mod's page (Right) and allow it, if you trust the mod. |
| "native code: couldn't load it" | The DLL is 32-bit, or needs another DLL that isn't there. Put the DLLs it needs next to it. |
| The game gets slow after many mods | Large textures fill video memory: a 4096x4096 BC7 texture with mipmaps is about 22 MB. Use 2048 where 4096 doesn't show. |

The game's log, `na_bridge.log` next to the game's exe, has a line for every
mod it reads and every texture it can't use, with the reason.
