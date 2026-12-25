//! Hiding the game's HUD, while a mod asks (Photo Mode does while open).
//!
//! The game draws its interface (the HUD, its text, the interface's own
//! effects) after the scene is tone-mapped, with its `ui*` and `font*`
//! pixel shaders, each in a plain and an `_hdr` build (seen in the frame
//! traces, 2026-11-15: `uipowshader`/`uibaseshader` after
//! `filtershadertonemap`). The bridge watches those shaders
//! ([`crate::shaders`]) and, while the HUD is hidden, leaves out every draw
//! made with one bound. Nothing of the scene is drawn with them.

use std::sync::atomic::{AtomicBool, Ordering};

/// The interface's pixel shaders, by their bytecode's hash
/// (`pack/shader_hashes.txt`).
const SHADERS: [u64; 23] = [
    0x3fc7f2180ebc1960, // fontdistancefield
    0x029a21625c5c9dbc, // fontrender
    0x5dc85be1059e3634, // fontrender_hdr
    0xe578b0b7567d52e2, // uibaseshader
    0x54a728acc2bb6156, // uibaseshader_hdr
    0xfa2abc64d9f413c6, // uiblackalphashader
    0x675c10fdbc357c48, // uiblackalphashader_hdr
    0xfb3dd01de24f11a3, // uichromatshader
    0x33bfa69c1e21d3ae, // uichromatshader_hdr
    0x1662b38a138bfc19, // uicolornoise
    0x0661b4155485ccf0, // uicolornoise_hdr
    0x340b4a6bcc0e2e4b, // uigaussshader
    0x1af43bd5ca21f54e, // uigaussshader_hdr
    0xffddc337a4c92950, // uinostalgic
    0x5d8aaea3ead2419f, // uinostalgic_hdr
    0x8eb7832dc4610e88, // uipowshader
    0xdda2d57878db9883, // uipowshader_hdr
    0x171675cd2e7c6542, // uipunchthrough
    0xca44f31ab04aa765, // uipunchthrough_hdr
    0x4909af69d1fbcd87, // uipunchthrough2
    0x3185e924efa4d015, // uipunchthrough2_hdr
    0x34c9aa7a85320877, // uiradialchromatic
    0x7092c70623acea30, // uiradialchromatic_hdr
];

static HIDDEN: AtomicBool = AtomicBool::new(false);

/// Whether the bridge watches for `hash`: one of the interface's shaders.
pub fn watches(hash: u64) -> bool {
    hash != 0 && SHADERS.contains(&hash)
}

/// Hides the HUD, or shows it again.
pub fn set_hidden(hidden: bool) {
    if HIDDEN.swap(hidden, Ordering::Relaxed) != hidden {
        log!("hud: {}", if hidden { "hidden" } else { "shown" });
    }
}

/// Whether a draw with the pixel shader `watched` ([`crate::shaders::watched`])
/// bound is left out.
#[inline]
pub fn leaves_out(watched: u64) -> bool {
    watched != 0 && HIDDEN.load(Ordering::Relaxed) && watches(watched)
}
