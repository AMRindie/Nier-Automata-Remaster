//! Where the bridge finds things.
//!
//! A game started through Steam doesn't inherit a shell's environment, so
//! every setting has two sources: an environment variable (handy for the
//! stand-in host) and `na_bridge.cfg` beside the executable, a file of
//! `key = value` lines that `tools/bridge.ps1 install` writes.
//!
//! | Setting | Environment | `na_bridge.cfg` | Default |
//! |---|---|---|---|
//! | the remake's content pack | `NA_BRIDGE_PACK` | `pack = <dir>` | `na_pack` beside the exe |
//! | frame and texture dumps | `NA_BRIDGE_DUMP` | `dump = <dir>` | `na_bridge_dump` beside the exe, if it exists |
//! | shadow atlas enlargement | `NA_BRIDGE_SHADOW_SCALE` | `shadow_scale = <1-4>` | 2 |
//! | our own shadow cascade | `NA_BRIDGE_SHADOW_MID` | `shadow_mid = <0, or 2-6>` | 3 |
//! | ambient occlusion | `NA_BRIDGE_AO` | `ao = <0 or 1>` | 1 |
//! | the game's `data` folder | `NA_BRIDGE_DATA` | `data = <dir>` | `data` beside the exe |
//! | the mods | `NA_BRIDGE_MODS` | `mods = <dir>` | `mods` beside the exe (made if missing) |
//!
//! Those are read once. What can change while the game runs is in a file
//! of its own, `na_bridge_settings.txt` beside the exe (`na_config`), which
//! the settings window writes and the bridge reads again whenever it
//! changes; `NA_BRIDGE_SETTINGS` names another file for it.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

pub fn exe_dir() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.to_owned())
}

fn file() -> &'static HashMap<String, String> {
    static FILE: OnceLock<HashMap<String, String>> = OnceLock::new();
    FILE.get_or_init(|| {
        let text = exe_dir().and_then(|d| std::fs::read_to_string(d.join("na_bridge.cfg")).ok()).unwrap_or_default();
        text.lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
            .collect()
    })
}

/// A folder named explicitly is taken as given; the default one counts only
/// if it's there.
fn setting(env: &str, key: &str, default_dir: &str) -> Option<PathBuf> {
    std::env::var_os(env)
        .map(PathBuf::from)
        .or_else(|| file().get(key).map(PathBuf::from))
        .or_else(|| exe_dir().map(|d| d.join(default_dir)).filter(|dir| dir.is_dir()))
}

/// A whole number from the environment or the settings file.
pub fn number(env: &str, key: &str) -> Option<u32> {
    std::env::var(env).ok().or_else(|| file().get(key).cloned())?.trim().parse().ok()
}

/// The remake's content pack: `texture_hashes.txt` and `textures/`.
pub fn pack_dir() -> Option<PathBuf> {
    setting("NA_BRIDGE_PACK", "pack", "na_pack")
}

/// The mods' folder (`na_mods`), made if it isn't there.
pub fn mods_dir() -> Option<PathBuf> {
    std::env::var_os("NA_BRIDGE_MODS").map(PathBuf::from).or_else(|| file().get("mods").map(PathBuf::from)).or_else(|| exe_dir().map(|d| d.join("mods")))
}

/// The live settings file (see `na_config`).
pub fn settings_path() -> Option<PathBuf> {
    std::env::var_os("NA_BRIDGE_SETTINGS").map(PathBuf::from).or_else(|| exe_dir().map(|dir| dir.join(na_config::FILE_NAME)))
}

/// The game's archives, which the remake view loads models from.
pub fn data_dir() -> Option<PathBuf> {
    setting("NA_BRIDGE_DATA", "data", "data")
}

/// Where to write frame dumps, captures and the texture census. `None`
/// (no such folder) turns all of that off.
pub fn dump_dir() -> Option<PathBuf> {
    setting("NA_BRIDGE_DUMP", "dump", "na_bridge_dump")
}
