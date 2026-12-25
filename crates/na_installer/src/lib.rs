//! # na_installer — the remaster's installer
//!
//! One exe that people download and open. It finds the game (Steam's
//! records, then the usual places, else it asks), shows a short settings
//! page, and installs the bridge (`dinput8.dll`) beside the game's exe and
//! the pack in `na_pack`, where the bridge looks by default.
//!
//! The files ride on the end of the installer's exe ([`payload`]);
//! `na_pack_installer` builds the download. What it installs is written
//! down in `na_pack/installed.txt` ([`install::Record`]), and a copy of the
//! installer without its files goes beside the game's exe as
//! `NieRAutomata-Remaster-Uninstall.exe` (also in Windows' Apps list), so
//! that it can be taken out exactly.
//!
//! It carries the renderer and its lighting: no textures and no models.

pub mod game;
pub mod install;
pub mod payload;
