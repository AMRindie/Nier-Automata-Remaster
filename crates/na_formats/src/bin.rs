//! Bounds-checked little-endian reads at absolute offsets: the access pattern
//! every PlatinumGames format uses (a header of offset/count pairs).

use na_archive::{Error, Result};

pub(crate) fn bad(msg: impl Into<String>) -> Error {
    Error::Format(msg.into())
}

#[derive(Clone, Copy)]
pub(crate) struct Bin<'a> {
    pub buf: &'a [u8],
    what: &'static str,
}

impl<'a> Bin<'a> {
    pub fn new(buf: &'a [u8], what: &'static str) -> Self {
        Bin { buf, what }
    }

    pub fn bytes(&self, at: usize, n: usize) -> Result<&'a [u8]> {
        at.checked_add(n)
            .and_then(|end| self.buf.get(at..end))
            .ok_or_else(|| bad(format!("{}: read of {n} bytes at {at:#x} past end ({:#x})", self.what, self.buf.len())))
    }

    pub fn u16(&self, at: usize) -> Result<u16> {
        Ok(u16::from_le_bytes(self.bytes(at, 2)?.try_into().unwrap()))
    }

    pub fn u32(&self, at: usize) -> Result<u32> {
        Ok(u32::from_le_bytes(self.bytes(at, 4)?.try_into().unwrap()))
    }

    /// A u32 used as an offset or count.
    pub fn usize(&self, at: usize) -> Result<usize> {
        self.u32(at).map(|v| v as usize)
    }

    pub fn i32(&self, at: usize) -> Result<i32> {
        self.u32(at).map(|v| v as i32)
    }

    pub fn f32(&self, at: usize) -> Result<f32> {
        self.u32(at).map(f32::from_bits)
    }

    pub fn f16(&self, at: usize) -> Result<f32> {
        self.u16(at).map(f16_to_f32)
    }

    pub fn vec3(&self, at: usize) -> Result<[f32; 3]> {
        Ok([self.f32(at)?, self.f32(at + 4)?, self.f32(at + 8)?])
    }

    pub fn floats<const N: usize>(&self, at: usize) -> Result<[f32; N]> {
        let mut out = [0.0; N];
        for (i, v) in out.iter_mut().enumerate() {
            *v = self.f32(at + 4 * i)?;
        }
        Ok(out)
    }

    pub fn u16s(&self, at: usize, n: usize) -> Result<Vec<u16>> {
        let raw = self.bytes(at, n * 2)?;
        Ok(raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
    }

    /// NUL-terminated string at `at`.
    pub fn c_str(&self, at: usize) -> Result<String> {
        let tail = self
            .buf
            .get(at..)
            .ok_or_else(|| bad(format!("{}: string offset {at:#x} past end", self.what)))?;
        let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
        Ok(String::from_utf8_lossy(&tail[..end]).into_owned())
    }
}

/// IEEE half -> single, including subnormals, infinities and NaN.
pub(crate) fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) as u32) << 31;
    let exp = ((h >> 10) & 0x1f) as u32;
    let mant = (h & 0x3ff) as u32;
    let bits = match exp {
        0 if mant == 0 => sign,
        0 => {
            // Subnormal: shift the mantissa up until its implicit bit appears.
            let (mut e, mut m) = (127 - 15 + 1, mant);
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3ff) << 13)
        }
        0x1f => sign | 0x7f80_0000 | (mant << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (mant << 13),
    };
    f32::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert_eq!(f16_to_f32(0x3555), 0.333_251_95);
        assert_eq!(f16_to_f32(0x7bff), 65504.0);
        assert_eq!(f16_to_f32(0x0001), 2f32.powi(-24));
        assert_eq!(f16_to_f32(0x03ff), 1023.0 * 2f32.powi(-24));
        assert!(f16_to_f32(0x7c00).is_infinite());
        assert!(f16_to_f32(0x7e00).is_nan());
    }
}
