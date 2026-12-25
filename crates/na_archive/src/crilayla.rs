//! CRILAYLA, CRI's LZ-style compression for individual CPK entries.
//!
//! ```text
//! 0x00 "CRILAYLA"
//! 0x08 u32 LE  decompressed size (excluding the 0x100-byte prefix)
//! 0x0C u32 LE  offset of the raw prefix, relative to 0x10
//! 0x10 …       compressed body
//!      …       0x100 raw bytes: the first 0x100 bytes of the output
//! ```
//!
//! The body is decoded backwards. Bits are read MSB-first from the last body
//! byte toward the first, and output is written from the end of the buffer
//! toward the start. A `0` bit is followed by an 8-bit literal. A `1` bit is a
//! back-reference: a 13-bit distance (+3) and a length built from 2/3/5/8-bit
//! fields, each continuing only if the previous one was all ones, then 8-bit
//! fields while they read 0xFF.

use crate::{le_u32, Error, Result};

const PREFIX: usize = 0x100;
const LENGTH_FIELDS: [u32; 4] = [2, 3, 5, 8];

pub fn is_crilayla(src: &[u8]) -> bool {
    src.starts_with(b"CRILAYLA")
}

pub fn decompress(src: &[u8]) -> Result<Vec<u8>> {
    if !is_crilayla(src) {
        return Err(Error::format("missing CRILAYLA magic"));
    }
    let size = le_u32(src, 0x08)? as usize;
    let prefix_at = le_u32(src, 0x0c)? as usize + 0x10;
    let prefix = src
        .get(prefix_at..prefix_at + PREFIX)
        .ok_or_else(|| Error::format("CRILAYLA raw prefix out of range"))?;

    let mut out = vec![0u8; PREFIX + size];
    out[..PREFIX].copy_from_slice(prefix);

    let mut bits = BackwardBits { src: &src[..prefix_at], pos: prefix_at, pool: 0, left: 0 };
    let last = PREFIX + size - 1;
    let mut written = 0;
    while written < size {
        if bits.take(1)? == 0 {
            out[last - written] = bits.take(8)? as u8;
            written += 1;
            continue;
        }

        let mut from = last - written + bits.take(13)? as usize + 3;
        let mut len = 3;
        let mut field = 0;
        while field < LENGTH_FIELDS.len() {
            let width = LENGTH_FIELDS[field];
            let v = bits.take(width)?;
            len += v as usize;
            if v != (1 << width) - 1 {
                break;
            }
            field += 1;
        }
        if field == LENGTH_FIELDS.len() {
            loop {
                let v = bits.take(8)?;
                len += v as usize;
                if v != 0xff {
                    break;
                }
            }
        }

        if len > size - written || from + 1 > out.len() {
            return Err(Error::format("CRILAYLA back-reference out of range"));
        }
        for _ in 0..len {
            out[last - written] = out[from];
            from -= 1;
            written += 1;
        }
    }
    Ok(out)
}

/// MSB-first bit reader that walks its input from the end toward the start.
struct BackwardBits<'a> {
    src: &'a [u8],
    /// One past the next byte to load.
    pos: usize,
    pool: u8,
    left: u32,
}

impl BackwardBits<'_> {
    fn take(&mut self, count: u32) -> Result<u32> {
        let mut out = 0u32;
        let mut produced = 0;
        while produced < count {
            if self.left == 0 {
                if self.pos <= 0x10 {
                    return Err(Error::format("CRILAYLA stream ended early"));
                }
                self.pos -= 1;
                self.pool = self.src[self.pos];
                self.left = 8;
            }
            let n = self.left.min(count - produced);
            out = (out << n) | ((self.pool as u32 >> (self.left - n)) & ((1 << n) - 1));
            self.left -= n;
            produced += n;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test-only encoder: collects bits MSB-first, then lays the packed bytes
    /// out in reverse so the decoder meets them in emission order.
    #[derive(Default)]
    struct Bits(Vec<bool>);

    impl Bits {
        fn put(&mut self, value: u32, width: u32) {
            for i in (0..width).rev() {
                self.0.push(value >> i & 1 == 1);
            }
        }
        fn literal(&mut self, b: u8) {
            self.put(0, 1);
            self.put(b.into(), 8);
        }
        /// Back-reference of `len` (3..=19) bytes, `distance` (>= 3) back.
        fn copy(&mut self, distance: u32, len: u32) {
            self.put(1, 1);
            self.put(distance - 3, 13);
            let mut rest = len - 3;
            for width in LENGTH_FIELDS {
                let max = (1 << width) - 1;
                let v = rest.min(max);
                self.put(v, width);
                rest -= v;
                if v != max {
                    return;
                }
            }
            unreachable!("test encoder only covers short lengths");
        }
        fn finish(self, prefix: &[u8; PREFIX], size: usize) -> Vec<u8> {
            let mut packed: Vec<u8> = self
                .0
                .chunks(8)
                .map(|c| c.iter().enumerate().fold(0u8, |b, (i, &on)| b | (on as u8) << (7 - i)))
                .collect();
            packed.reverse();
            let mut f = b"CRILAYLA".to_vec();
            f.extend((size as u32).to_le_bytes());
            f.extend((packed.len() as u32).to_le_bytes());
            f.extend(packed);
            f.extend(prefix);
            f
        }
    }

    #[test]
    fn decodes_literals_and_back_references() {
        let prefix: [u8; PREFIX] = std::array::from_fn(|i| i as u8);
        // Output (after the prefix) is "xyabcabcabcabc". Decoding runs from the
        // end: three literals "c","b","a", then copy 9 bytes from 3 back, then
        // literals "y","x".
        let mut bits = Bits::default();
        for b in *b"cba" {
            bits.literal(b);
        }
        bits.copy(3, 9);
        bits.literal(b'y');
        bits.literal(b'x');
        let packed = bits.finish(&prefix, 14);

        let out = decompress(&packed).unwrap();
        assert_eq!(&out[..PREFIX], &prefix);
        assert_eq!(&out[PREFIX..], b"xyabcabcabcabc");
    }

    #[test]
    fn rejects_truncated_stream() {
        let prefix = [0u8; PREFIX];
        let mut bits = Bits::default();
        bits.literal(1);
        let packed = bits.finish(&prefix, 4);
        assert!(decompress(&packed).is_err());
    }
}
