//! PlatinumGames `DAT\0` bundles: the `.dat` / `.dtt` files inside the CPKs,
//! each holding the many small files that make up one character, enemy,
//! area, UI screen, etc.
//!
//! ```text
//! 0x00 "DAT\0"
//! 0x04 u32 file count
//! 0x08 u32 offset of the file-offset table   (u32 per file)
//! 0x0C u32 offset of the extension table     (4 bytes per file, "wmb\0")
//! 0x10 u32 offset of the name table          (u32 stride, then stride bytes per file)
//! 0x14 u32 offset of the size table          (u32 per file)
//! 0x18 u32 offset of the name hash map
//! ```
//!
//! All little-endian. [`Index`] parses only the tables, so it can be built
//! from a prefix of a large bundle; [`Index::bytes`] slices file contents out
//! of the full bundle.

use crate::{le_u32, Error, Result};

pub const MAGIC: &[u8; 4] = b"DAT\0";
pub const HEADER_LEN: usize = 0x20;

pub fn is_dat(buf: &[u8]) -> bool {
    buf.starts_with(MAGIC)
}

#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub count: usize,
    pub offsets_at: usize,
    pub extensions_at: usize,
    pub names_at: usize,
    pub sizes_at: usize,
}

impl Header {
    pub fn parse(buf: &[u8]) -> Result<Header> {
        if !is_dat(buf) {
            return Err(Error::format("missing DAT magic"));
        }
        let field = |at| le_u32(buf, at).map(|v| v as usize);
        Ok(Header {
            count: field(0x04)?,
            offsets_at: field(0x08)?,
            extensions_at: field(0x0c)?,
            names_at: field(0x10)?,
            sizes_at: field(0x14)?,
        })
    }

    /// Bytes needed from the start of the bundle to cover every table, given
    /// the name-table stride (the u32 stored at `names_at`).
    pub fn index_len(&self, name_stride: usize) -> usize {
        let n = self.count;
        [
            self.offsets_at + 4 * n,
            self.extensions_at + 4 * n,
            self.names_at + 4 + name_stride * n,
            self.sizes_at + 4 * n,
            HEADER_LEN,
        ]
        .into_iter()
        .max()
        .unwrap()
    }
}

#[derive(Debug, Clone)]
pub struct DatEntry {
    pub name: String,
    pub extension: String,
    pub offset: usize,
    pub size: usize,
}

#[derive(Debug, Clone)]
pub struct Index {
    pub entries: Vec<DatEntry>,
}

impl Index {
    /// Parses the tables from `buf`, which may be the whole bundle or just
    /// its first [`Header::index_len`] bytes.
    pub fn parse(buf: &[u8]) -> Result<Index> {
        let h = Header::parse(buf)?;
        let stride = le_u32(buf, h.names_at)? as usize;
        let mut entries = Vec::with_capacity(h.count);
        for i in 0..h.count {
            let name_at = h.names_at + 4 + i * stride;
            let name = buf
                .get(name_at..name_at + stride)
                .ok_or_else(|| Error::format("DAT name table past end"))?;
            let ext_at = h.extensions_at + 4 * i;
            let ext = buf
                .get(ext_at..ext_at + 4)
                .ok_or_else(|| Error::format("DAT extension table past end"))?;
            entries.push(DatEntry {
                name: c_str(name),
                extension: c_str(ext),
                offset: le_u32(buf, h.offsets_at + 4 * i)? as usize,
                size: le_u32(buf, h.sizes_at + 4 * i)? as usize,
            });
        }
        Ok(Index { entries })
    }

    /// The contents of `entry`, sliced from the full bundle.
    pub fn bytes<'a>(&self, bundle: &'a [u8], entry: &DatEntry) -> Result<&'a [u8]> {
        bundle
            .get(entry.offset..entry.offset + entry.size)
            .ok_or_else(|| Error::format(format!("DAT entry {} past end of bundle", entry.name)))
    }
}

fn c_str(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bundle_and_slices_files() {
        let files: [(&str, &str, &[u8]); 2] = [("pl0000.wmb", "wmb", b"WMB3data"), ("pl0000.wtp", "wtp", b"DDS ")];
        let stride = 12;
        let tables_at = HEADER_LEN;
        let offsets_at = tables_at;
        let extensions_at = offsets_at + 8;
        let names_at = extensions_at + 8;
        let sizes_at = names_at + 4 + stride * 2;
        let data_at = sizes_at + 8;

        let mut b = vec![0u8; data_at];
        b[..4].copy_from_slice(MAGIC);
        for (at, v) in [(4, 2), (8, offsets_at), (12, extensions_at), (16, names_at), (20, sizes_at)] {
            b[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
        }
        b[names_at..names_at + 4].copy_from_slice(&(stride as u32).to_le_bytes());
        let mut cursor = data_at;
        for (i, (name, ext, data)) in files.iter().enumerate() {
            b[offsets_at + 4 * i..][..4].copy_from_slice(&(cursor as u32).to_le_bytes());
            b[extensions_at + 4 * i..][..ext.len()].copy_from_slice(ext.as_bytes());
            b[names_at + 4 + stride * i..][..name.len()].copy_from_slice(name.as_bytes());
            b[sizes_at + 4 * i..][..4].copy_from_slice(&(data.len() as u32).to_le_bytes());
            cursor += data.len();
        }
        for (_, _, data) in files {
            b.extend_from_slice(data);
        }

        let h = Header::parse(&b).unwrap();
        assert_eq!(h.index_len(stride), data_at);
        // The index parses from the table prefix alone.
        let index = Index::parse(&b[..data_at]).unwrap();
        assert_eq!(index.entries.len(), 2);
        assert_eq!(index.entries[0].name, "pl0000.wmb");
        assert_eq!(index.entries[1].extension, "wtp");
        assert_eq!(index.bytes(&b, &index.entries[0]).unwrap(), b"WMB3data");
        assert_eq!(index.bytes(&b, &index.entries[1]).unwrap(), b"DDS ");
    }
}
