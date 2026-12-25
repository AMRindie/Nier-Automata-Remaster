//! # na_archive — readers for NieR:Automata's container formats
//!
//! * [`cpk`] — CRI `.cpk` archives, the files in the game's `data/` folder
//! * [`utf`] — CRI `@UTF` tables, the index format inside every CPK
//! * [`crilayla`] — CRI's per-file compression inside CPKs
//! * [`dat`] — PlatinumGames `DAT\0` bundles (`.dat`, `.dtt`, …) inside CPKs
//! * [`game`] — every CPK in `data/` behind one path lookup
//!
//! Everything here only reads. Nothing writes back into the game install.

pub mod cpk;
pub mod crilayla;
pub mod dat;
pub mod game;
pub mod utf;

pub use game::GameData;

use std::fmt;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    /// The bytes don't match the format we expected.
    Format(String),
}

impl Error {
    pub(crate) fn format(msg: impl Into<String>) -> Self {
        Error::Format(msg.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "I/O error: {e}"),
            Error::Format(msg) => write!(f, "format error: {msg}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            Error::Format(_) => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Little-endian u32 at `at`, bounds-checked.
pub(crate) fn le_u32(buf: &[u8], at: usize) -> Result<u32> {
    buf.get(at..at + 4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .ok_or_else(|| Error::format(format!("read past end at {at:#x} (len {:#x})", buf.len())))
}
