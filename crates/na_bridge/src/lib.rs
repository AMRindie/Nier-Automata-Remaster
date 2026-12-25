//! # na_bridge — wgpu inside NieR:Automata
//!
//! Built as a DLL and installed beside the game's executable as
//! `dinput8.dll`. The game loads it at startup (see [`proxy`]); a background
//! thread then installs the hooks ([`hook`]). From then on:
//!
//! * [`mods`] keeps the mods in `mods/` beside the exe, in the order the
//!   player put them (F2), and [`textures`] binds their textures in place of
//!   the game's, the first mod that has one winning it. [`scripts`] runs
//!   their Lua scripts and, where the player allowed it, their native
//!   plugins ([`plugins`]).
//! * [`shaders`] replaces chosen pixel shaders of the game with the pack's:
//!   this is how our lighting code runs inside the game's own frame.
//! * [`shadows`] makes the game's sun shadow atlas larger, and adds a
//!   cascade of our own between the game's first two.
//! * [`ao`] adds ambient occlusion, which the game doesn't render, as passes
//!   of our own inside the game's frame.
//! * [`scene`] recognises the game's geometry: which model each vertex and
//!   index buffer holds, and so, frame by frame, which model stands where.
//! * [`remake`] draws that scene with our own renderer (`na_render`) and
//!   keeps the game from drawing it; [`takeover`] puts our picture, with its
//!   depth, into the game's frame: the remake view.
//! * [`lod`] remembers what each placement was last drawn as, so that a
//!   change of level of detail, and a coming into view or a going out of
//!   it, can be made gradual; [`bodies`] does as much for what is posed by
//!   bones, and poses one level by another's bones.
//! * [`trace`] records one frame of the game on request: its passes, render
//!   targets, shaders and constants, with an image of every target.
//! * [`menu`] is the settings menu, drawn in the game: F1 opens it. While it
//!   is open, [`input`] keeps the game from the keyboard, mouse and pad,
//!   and [`pace`]'s frames a second and latency are in its top right corner.
//! * [`presenter`], with in-between frames asked for, takes the game's
//!   finished frames over to wgpu and shows frames at the monitor's rate,
//!   from a thread and a window of its own over the game's picture.
//! * [`bridge`] runs a wgpu (D3D12) device next to the game's D3D11 one and
//!   shares textures between the two, in step. The remake view's picture
//!   goes through it; so does the frame itself at `Present`, when a capture
//!   is asked for or the corner panel is switched on.
//!
//! What can change while the game runs (the remake view, its lighting and
//! detail, the ambient occlusion) is in `na_bridge_settings.txt` beside the
//! exe (`na_config`), which the menu writes, as does the `na_settings`
//! window.
//!
//! Settings read once, at startup ([`config`]):
//! * `NA_BRIDGE_DISABLE=1` — load, forward dinput8, do nothing else
//! * `NA_BRIDGE_LOG=<file>` — log path (default `na_bridge.log` by the exe)
//! * `NA_BRIDGE_PACK=<dir>` — the content pack (or `pack = <dir>` in
//!   `na_bridge.cfg` beside the exe)
//! * `NA_BRIDGE_SHADOW_SCALE=<1-4>` — how many times larger the sun shadow
//!   atlas is made each way (or `shadow_scale = <n>` in `na_bridge.cfg`;
//!   default 2, and 1 leaves it as the game makes it)
//! * `NA_BRIDGE_SHADOW_MID=<0, or 2-6>` — how many times finer than the
//!   game's second shadow cascade ours is (or `shadow_mid = <n>`; default 3,
//!   0 for none)
//! * `NA_BRIDGE_AO=0` — no ambient occlusion (or `ao = 0` in `na_bridge.cfg`)
//! * `NA_BRIDGE_DATA=<dir>` — the game's `data` folder, for the remake view
//!   (or `data = <dir>`; default: `data` beside the exe)
//! * `NA_BRIDGE_DUMP=<dir>` — write a PNG of the bridge's output there once per
//!   swap-chain size (a `na_bridge_dump` folder beside the exe does the same).
//!   While running, creating `capture.request` in that folder makes the bridge
//!   write `capture.png` (the current frame at half size) and `textures.csv`
//!   (every texture the game has created). Creating `trace.request` makes it
//!   trace the next frame into a `trace_<frame>` folder there. While a file
//!   named `shaders.off` exists there, replacement shaders are switched off,
//!   and likewise `ao.off` for ambient occlusion and `shadows.nomid` for our
//!   shadow cascade. While a file named `remake.on` exists there, the remake
//!   view is on whatever the settings say (the file may hold its split,
//!   gain, sky light, haze and smoothing, in that order); `remake.off`
//!   switches it off likewise. `remake.who` paints what the game still
//!   draws of the scene, `remake.debug` (holding albedo, normal, mask,
//!   shadow, layers, lod or sway) shows one of our renderer's views of its own
//!   workings, `remake.lod` names the level of detail to draw at (and may
//!   say how many seconds a change of level takes), and `remake.onepass`
//!   has it light everything it draws, without its depth pre-pass. Creating `passes.log` has the next 240
//!   changes of render targets logged with the pass each was taken for.
//!
//! `tools/bridge.ps1` installs and removes it. By hand: delete `dinput8.dll`,
//! `na_bridge.cfg`, `na_bridge.log` and `na_bridge_dump` from the game folder.
//! How it works is in `docs/bridge.md` and
//! `docs/textures.md`.

#[macro_use]
mod log;
mod ao;
mod bodies;
mod bridge;
mod camera;
mod clock;
mod config;
mod diag;
mod grade;
mod hook;
mod hud;
mod input;
mod lod;
mod menu;
mod mods;
mod pace;
mod pause;
mod pointer;
mod plugins;
mod presenter;
mod proxy;
mod readback;
mod record;
mod remake;
mod scan;
mod scene;
mod scripts;
mod shaders;
mod shadows;
mod takeover;
mod textures;
mod timing;
mod trace;
mod watch;
mod watchdog;

use std::ffi::c_void;
use windows::core::BOOL;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;

#[no_mangle]
pub unsafe extern "system" fn DllMain(module: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        let _ = DisableThreadLibraryCalls(module);
        // Nothing heavy under the loader lock. The thread starts once the
        // lock is released and does the real work there.
        std::thread::spawn(|| {
            log::init();
            log::catch_crashes();
            log::forward_crates();
            log!("na_bridge {} loaded into {:?}", env!("CARGO_PKG_VERSION"), std::env::current_exe().unwrap_or_default());
            if std::env::var_os("NA_BRIDGE_DISABLE").is_some() {
                log!("NA_BRIDGE_DISABLE is set: proxying dinput8 only");
                return;
            }
            match hook::install() {
                Ok(()) => log!("swap chain hooks installed"),
                Err(e) => log!("couldn't install the hooks: {e:#}"),
            }
            mods::start();
        });
    }
    BOOL(1)
}
