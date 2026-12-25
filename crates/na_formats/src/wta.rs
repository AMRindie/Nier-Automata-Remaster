//! `.wta` texture index (magic `WTB\0`). Lists, per texture, its ID (what
//! materials reference), where its DDS sits inside the paired `.wtp`, and
//! its D3D11 description.
//!
//! ```text
//! 0x00 "WTB\0"   0x04 version   0x08 count
//! 0x0C offsets[] 0x10 sizes[]   0x14 flags[]   0x18 ids[]
//! 0x1C info[]    20 bytes each: DXGI format, resource dimension,
//!                misc flags (4 = cube), array size, misc flags 2
//! ```
//!
//! The info table's format is never an sRGB one. What makes the game create
//! a texture as sRGB is bit 26 of its flags word: measured against the
//! formats the running game passes to D3D11, the two agree on every model,
//! world and effect texture (`docs/bridge.md`).

use crate::bin::{bad, Bin};
use crate::dds::{Format, Texture};
use crate::Result;

/// Flags bit: the texture holds colours, and the game samples it as sRGB.
pub const FLAG_SRGB: u32 = 0x0400_0000;

#[derive(Debug, Clone)]
pub struct WtaEntry {
    pub id: u32,
    pub offset: usize,
    pub size: usize,
    pub flags: u32,
    /// The DXGI format, when the index has an info table.
    pub dxgi_format: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct Wta {
    pub entries: Vec<WtaEntry>,
}

impl Wta {
    pub fn parse(buf: &[u8]) -> Result<Wta> {
        let b = Bin::new(buf, "WTA");
        if b.bytes(0, 4)? != b"WTB\0" {
            return Err(bad("missing WTA magic"));
        }
        let count = b.usize(0x08)?;
        let (offsets, sizes, flags, ids, info) =
            (b.usize(0x0c)?, b.usize(0x10)?, b.usize(0x14)?, b.usize(0x18)?, b.usize(0x1c)?);
        let entries = (0..count)
            .map(|i| {
                Ok(WtaEntry {
                    id: b.u32(ids + 4 * i)?,
                    offset: b.usize(offsets + 4 * i)?,
                    size: b.usize(sizes + 4 * i)?,
                    flags: if flags == 0 { 0 } else { b.u32(flags + 4 * i)? },
                    dxgi_format: if info == 0 { None } else { Some(b.u32(info + 20 * i)?) },
                })
            })
            .collect::<Result<_>>()?;
        Ok(Wta { entries })
    }

    pub fn find(&self, id: u32) -> Option<&WtaEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Decodes `entry`'s DDS out of the `.wtp`. The index's DXGI format wins
    /// over the DDS header's, and its sRGB flag decides how the texture is
    /// meant to be read.
    pub fn texture(&self, wtp: &[u8], entry: &WtaEntry) -> Result<Texture> {
        let dds = wtp
            .get(entry.offset..entry.offset + entry.size)
            .ok_or_else(|| bad(format!("texture {:08x} lies past the end of the .wtp", entry.id)))?;
        let mut tex = Texture::parse_dds(dds)?;
        if let Some((format, srgb)) = entry.dxgi_format.and_then(Format::from_dxgi) {
            if format.block_bytes() == tex.format.block_bytes() && format.pixel_bytes() == tex.format.pixel_bytes() {
                tex.format = format;
                tex.srgb = srgb;
            }
        }
        tex.srgb |= entry.flags & FLAG_SRGB != 0;
        Ok(tex)
    }
}
