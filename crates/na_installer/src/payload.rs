//! The files an installer carries, packed onto the end of its exe.
//!
//! ```text
//! [the exe as built] [payload] [payload length: u64] [MAGIC: 8 bytes]
//! payload: version (u32 length + UTF-8), file count (u32), then for each
//!          file its part (u8), path (u16 length + UTF-8, `/` between
//!          folders, from the game's folder), size and packed size (u64s);
//!          then every file's deflated bytes, in that order
//! ```
//!
//! Numbers are little-endian. An exe with nothing on its end is the bare
//! installer (what `cargo build` makes, and the uninstaller copy).

use anyhow::{bail, ensure, Context, Result};
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use std::io::{Read, Write};

/// What ends an exe that carries files.
pub const MAGIC: &[u8; 8] = b"NARMSTR1";
const FOOTER: usize = 16;

/// What a file belongs to, which decides whether it is installed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum Part {
    /// The bridge, its tables and shaders: the renderer and its lighting.
    Core,
    /// Replacement trees, in installers that carry any.
    Trees,
    /// Replacement bushes, likewise.
    Bushes,
    /// What trees and bushes share (their textures): with either.
    Plants,
}

impl Part {
    pub const ALL: [Part; 4] = [Part::Core, Part::Trees, Part::Bushes, Part::Plants];

    pub fn name(self) -> &'static str {
        match self {
            Part::Core => "core",
            Part::Trees => "trees",
            Part::Bushes => "bushes",
            Part::Plants => "plants",
        }
    }

    pub fn parse(name: &str) -> Option<Part> {
        Part::ALL.into_iter().find(|part| part.name() == name.trim())
    }

    fn number(self) -> u8 {
        Part::ALL.iter().position(|part| *part == self).unwrap_or(0) as u8
    }

    /// Whether a file of this part is installed when `chosen` are.
    pub fn wanted(self, chosen: &[Part]) -> bool {
        match self {
            Part::Core => true,
            Part::Plants => chosen.contains(&Part::Trees) || chosen.contains(&Part::Bushes),
            part => chosen.contains(&part),
        }
    }
}

/// One file the installer carries.
pub struct Entry {
    pub part: Part,
    /// From the game's folder, `/` between folders.
    pub path: String,
    pub size: u64,
    /// Where its packed bytes are in the exe, and how many.
    at: usize,
    packed: usize,
}

/// The exe and what is packed onto it.
pub struct Payload {
    pub version: String,
    pub entries: Vec<Entry>,
    exe: Vec<u8>,
    /// Where the payload begins: the bare installer is what is before it.
    start: usize,
}

/// Where the payload on `exe` begins, if it has one.
pub fn start(exe: &[u8]) -> Option<usize> {
    let end = exe.len().checked_sub(FOOTER)?;
    if &exe[end + 8..] != MAGIC {
        return None;
    }
    let length = u64::from_le_bytes(exe[end..end + 8].try_into().ok()?) as usize;
    end.checked_sub(length)
}

/// Reads numbers and strings off the front of a slice.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        ensure!(self.0.len() >= n, "the installer's files are cut short");
        let (taken, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(taken)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
    fn text(&mut self, length: usize) -> Result<String> {
        Ok(String::from_utf8(self.take(length)?.to_vec())?)
    }
}

impl Payload {
    /// The payload on `exe` (an exe's bytes), if there is one.
    pub fn read(exe: Vec<u8>) -> Result<Option<Payload>> {
        let Some(start) = start(&exe) else { return Ok(None) };
        let mut reader = Reader(&exe[start..exe.len() - FOOTER]);
        let length = reader.u32()? as usize;
        let version = reader.text(length)?;
        let count = reader.u32()? as usize;
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let part = Part::ALL.get(reader.u8()? as usize).copied().context("a file of no known part")?;
            let length = reader.u16()? as usize;
            let path = reader.text(length)?;
            ensure!(safe_path(&path), "a file outside the game's folder: {path}");
            let (size, packed) = (reader.u64()?, reader.u64()? as usize);
            entries.push(Entry { part, path, size, at: 0, packed });
        }
        let mut at = exe.len() - FOOTER - reader.0.len();
        for entry in &mut entries {
            entry.at = at;
            at += entry.packed;
        }
        ensure!(at == exe.len() - FOOTER, "the installer's files don't add up");
        Ok(Some(Payload { version, entries, exe, start }))
    }

    /// A file's bytes.
    pub fn unpack(&self, entry: &Entry) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(entry.size as usize);
        DeflateDecoder::new(&self.exe[entry.at..entry.at + entry.packed]).read_to_end(&mut bytes).with_context(|| format!("unpacking {}", entry.path))?;
        ensure!(bytes.len() as u64 == entry.size, "{} came out the wrong size", entry.path);
        Ok(bytes)
    }

    /// The installer without its files: what is kept as the uninstaller.
    pub fn bare_exe(&self) -> &[u8] {
        &self.exe[..self.start]
    }

    /// How many bytes the files of `chosen` parts come to.
    pub fn size_of(&self, chosen: &[Part]) -> u64 {
        self.entries.iter().filter(|entry| entry.part.wanted(chosen)).map(|entry| entry.size).sum()
    }
}

/// Whether `path` (as a payload or an install record has it) stays inside
/// the game's folder: relative, and no `..`.
pub fn safe_path(path: &str) -> bool {
    !path.is_empty() && !path.starts_with(['/', '\\']) && !path.contains(':') && path.split(['/', '\\']).all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Writes `files` as a payload (footer included) onto `out`, which should
/// already hold the bare installer. Returns the payload's length.
pub fn write(out: &mut impl Write, version: &str, files: &[(Part, String, Vec<u8>)]) -> Result<u64> {
    let mut packed = Vec::with_capacity(files.len());
    for (_, path, bytes) in files {
        if !safe_path(path) {
            bail!("{path} isn't a path inside the game's folder");
        }
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(bytes)?;
        packed.push(encoder.finish()?);
    }
    let mut head = Vec::new();
    head.extend((version.len() as u32).to_le_bytes());
    head.extend(version.as_bytes());
    head.extend((files.len() as u32).to_le_bytes());
    for ((part, path, bytes), packed) in files.iter().zip(&packed) {
        head.push(part.number());
        head.extend((path.len() as u16).to_le_bytes());
        head.extend(path.as_bytes());
        head.extend((bytes.len() as u64).to_le_bytes());
        head.extend((packed.len() as u64).to_le_bytes());
    }
    out.write_all(&head)?;
    for packed in &packed {
        out.write_all(packed)?;
    }
    let length = head.len() as u64 + packed.iter().map(|p| p.len() as u64).sum::<u64>();
    out.write_all(&length.to_le_bytes())?;
    out.write_all(MAGIC)?;
    Ok(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_packed_is_what_comes_out() {
        let mut exe = b"MZ pretend installer".to_vec();
        let files = vec![
            (Part::Core, "dinput8.dll".to_owned(), vec![7u8; 5000]),
            (Part::Trees, "na_pack/flora/bg_bg2043.flora".to_owned(), b"a tree".to_vec()),
            (Part::Plants, "na_pack/flora/oak_bark.dds".to_owned(), Vec::new()),
        ];
        write(&mut exe, "0.1.0", &files).unwrap();
        let payload = Payload::read(exe).unwrap().unwrap();
        assert_eq!(payload.version, "0.1.0");
        assert_eq!(payload.bare_exe(), b"MZ pretend installer");
        for (entry, (part, path, bytes)) in payload.entries.iter().zip(&files) {
            assert_eq!((entry.part, &entry.path), (*part, path));
            assert_eq!(&payload.unpack(entry).unwrap(), bytes);
        }
        assert_eq!(payload.size_of(&[Part::Core]), 5000, "no plants without trees or bushes");
        assert_eq!(payload.size_of(&[Part::Core, Part::Bushes]), 5000, "the shared textures come with bushes");
        assert!(Payload::read(b"MZ bare".to_vec()).unwrap().is_none());
    }

    #[test]
    fn nothing_is_written_outside_the_game_s_folder() {
        assert!(safe_path("na_pack/flora/a.flora") && safe_path("dinput8.dll"));
        for bad in ["", "/etc", "\\x", "C:\\Windows\\x.dll", "na_pack/../../x", "na_pack//x", "./x"] {
            assert!(!safe_path(bad), "{bad}");
        }
        assert!(write(&mut Vec::new(), "1", &[(Part::Core, "../x".to_owned(), Vec::new())]).is_err());
    }
}
