//! # na_formats — NieR:Automata's asset formats
//!
//! * [`wmb`] — WMB3 models: vertex groups, batches, LODs, bones, materials
//! * [`wta`] — the texture index (`.wta`, in the `.dat`) that locates DDS
//!   images inside the texture pack (`.wtp`, in the `.dtt`)
//! * [`dds`] — the DDS images themselves
//! * [`flora`] — the remake's replacement plants (`.flora` files in the pack)
//! * [`lay`] — world-tile layouts: which props sit where
//! * [`model`] — loads a model and the textures it references, by name, from
//!   [`na_archive::GameData`]
//! * [`world`] — the open-world tile grid (`wd1/gXXXZZ`) and its layouts
//! * [`textures`] — any texture by ID, from wherever in the game it lives
//! * [`identify`] — the reverse: which ID a texture's pixels belong to
//! * [`replace`] — the remake's replacement textures, keyed by those pixels
//! * [`special_k`] — Special K's texture hash, which mods made for it use
//! * [`geometry`] — which model a vertex or index buffer's bytes belong to
//!
//! Parsing only: no GPU types. Errors reuse [`na_archive::Error`].

pub mod dds;
pub mod flora;
pub mod geometry;
pub mod identify;
pub mod lay;
pub mod model;
pub mod replace;
pub mod special_k;
pub mod textures;
pub mod wmb;
pub mod world;
pub mod wta;

mod bin;

pub use na_archive::{Error, Result};
