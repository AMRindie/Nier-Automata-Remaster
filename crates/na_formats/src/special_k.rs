//! Special K's texture hash, so packs made for Special K's texture injection
//! work unchanged.
//!
//! Special K names a replacement `<top>.dds` or `<top>_<all>.dds` (8 hex
//! digits each): CRC32C (Castagnoli) of the texture's pixels as the game
//! hands them to `CreateTexture2D`, `top` over mip 0 only, `all` carried on
//! over every mip. Its quirks are kept, since the names depend on them: a
//! block-compressed mip is read as `height / 4 + height % 4` rows of blocks
//! (two rows of a 2-pixel-high mip, so it runs into the next mip), and
//! padding past a row's own bytes is skipped.

use crate::dds::Format;

/// One mip as the game passes it: its bytes from the first row on (they may
/// run past the mip itself, into what follows it in memory), and the pitch
/// between rows.
#[derive(Clone, Copy)]
pub struct Level<'a> {
    pub bytes: &'a [u8],
    pub pitch: usize,
}

/// Special K's two hashes of a texture: (mip 0, all mips). `None` for
/// layouts it doesn't hash.
pub fn texture_hash(format: Format, width: u32, height: u32, levels: &[Level]) -> Option<(u32, u32)> {
    let (mut width, mut height) = (width as usize, height as usize);
    let mut checksum = 0u32;
    let mut top = None;
    for level in levels {
        match format.block_bytes() {
            Some(block) => {
                let stride = width.div_ceil(4).max(1) * block;
                if stride == level.pitch {
                    let size = stride * (height / 4 + height % 4);
                    checksum = crc32c(checksum, &level.bytes[..size.min(level.bytes.len())]);
                } else {
                    for row in (0..height).step_by(4) {
                        let at = row / 4 * level.pitch;
                        checksum = crc32c(checksum, level.bytes.get(at..at + stride)?);
                    }
                }
            }
            None => {
                let line = width * format.pixel_bytes()?;
                if line == level.pitch {
                    checksum = crc32c(checksum, level.bytes.get(..line * height)?);
                } else {
                    for row in 0..height {
                        let at = row * level.pitch;
                        checksum = crc32c(checksum, level.bytes.get(at..at + line)?);
                    }
                }
            }
        }
        top.get_or_insert(checksum);
        width = (width >> 1).max(1);
        height = (height >> 1).max(1);
    }
    Some((top?, checksum))
}

/// Special K's hash of `texture`'s top mip (the one its file names use).
/// `None` for cube maps and arrays, which it doesn't hash.
pub fn top_hash(texture: &crate::dds::Texture) -> Option<u32> {
    if texture.layers != 1 {
        return None;
    }
    let level = Level { bytes: texture.level(0, 0), pitch: texture.row_pitch(0) };
    texture_hash(texture.format, texture.width, texture.height, &[level]).map(|(top, _)| top)
}

/// [`texture_hash`] of a texture stored as a `.dds` file, as the game would
/// hand it over: every mip, back to back. Cube maps and arrays aren't
/// hashed (Special K leaves them out too).
pub fn dds_hash(dds: &[u8]) -> Option<(u32, u32)> {
    let (texture, mut at) = crate::dds::header(dds).ok()?;
    if texture.layers != 1 {
        return None;
    }
    let mut levels = Vec::new();
    for mip in 0..texture.mip_count {
        let (width, height) = texture.mip_extent(mip);
        levels.push(Level { bytes: dds.get(at..)?, pitch: texture.row_pitch(mip) });
        at += texture.format.image_size(width, height);
    }
    texture_hash(texture.format, texture.width, texture.height, &levels)
}

/// CRC32C of `bytes`, carried on from `crc` (0 to start), as the standard
/// defines it (inverted in and out), so that chained calls give the CRC of
/// everything joined.
pub fn crc32c(crc: u32, bytes: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("sse4.2") {
        // SAFETY: the CPU has the instruction, as just checked.
        return !unsafe { crc32c_sse42(!crc, bytes) };
    }
    !crc32c_table(!crc, bytes)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
unsafe fn crc32c_sse42(mut crc: u32, bytes: &[u8]) -> u32 {
    use std::arch::x86_64::{_mm_crc32_u64, _mm_crc32_u8};
    let mut words = bytes.chunks_exact(8);
    let mut wide = crc as u64;
    for word in &mut words {
        wide = _mm_crc32_u64(wide, u64::from_le_bytes(word.try_into().unwrap()));
    }
    crc = wide as u32;
    for &byte in words.remainder() {
        crc = _mm_crc32_u8(crc, byte);
    }
    crc
}

fn crc32c_table(mut crc: u32, bytes: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (i, entry) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0x82f6_3b78 ^ (c >> 1) } else { c >> 1 };
            }
            *entry = c;
        }
        table
    });
    for &byte in bytes {
        crc = table[((crc ^ byte as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    crc
}

/// The two hashes a Special K file name holds: `(top, all)`, `all` absent in
/// the short form. `None` if `name` isn't one.
pub fn parse_file_name(name: &str) -> Option<(u32, Option<u32>)> {
    let stem = name.strip_suffix(".dds").or_else(|| name.strip_suffix(".DDS"))?;
    let hex = |s: &str| (s.len() == 8).then(|| u32::from_str_radix(s, 16).ok()).flatten();
    match stem.split_once('_') {
        Some((top, all)) => Some((hex(top)?, Some(hex(all)?))),
        None => Some((hex(stem)?, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32c_matches_the_standard_check_value() {
        assert_eq!(crc32c(0, b"123456789"), 0xe306_9283);
        assert_eq!(crc32c_table(!0, b"123456789"), !0xe306_9283);
        let bytes: Vec<u8> = (0..1000u32).map(|i| (i * 31 + 7) as u8).collect();
        assert_eq!(crc32c(crc32c(0, &bytes[..333]), &bytes[333..]), crc32c(0, &bytes));
    }

    #[test]
    fn padded_rows_hash_like_tight_ones() {
        let tight: Vec<u8> = (0..64u8).collect();
        let mut padded = Vec::new();
        for row in tight.chunks(16) {
            padded.extend_from_slice(row);
            padded.extend_from_slice(&[0xee; 8]);
        }
        let a = texture_hash(Format::Rgba8, 4, 4, &[Level { bytes: &tight, pitch: 16 }]);
        let b = texture_hash(Format::Rgba8, 4, 4, &[Level { bytes: &padded, pitch: 24 }]);
        assert_eq!(a, b);
    }

    #[test]
    fn file_names_in_both_forms() {
        assert_eq!(parse_file_name("87F0B90C.dds"), Some((0x87f0b90c, None)));
        assert_eq!(parse_file_name("87F0B90C_0000ABCD.dds"), Some((0x87f0b90c, Some(0xabcd))));
        assert_eq!(parse_file_name("readme.txt"), None);
        assert_eq!(parse_file_name("87F0B90.dds"), None);
    }
}
