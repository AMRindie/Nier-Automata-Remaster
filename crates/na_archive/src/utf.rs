//! CRI `@UTF` tables: the big-endian, column-oriented format that every
//! index inside a CPK (header, TOC, ITOC, ETOC, GTOC) is stored in.
//!
//! ```text
//! 0x00 "@UTF"              0x10 data-area offset
//! 0x04 table size          0x14 table-name string offset
//! 0x08 version (u16)       0x18 column count (u16)
//! 0x0A rows offset (u16)   0x1A row length (u16)
//! 0x0C strings offset      0x1C row count (u32)
//! 0x20 column schema …
//! ```
//!
//! Offsets are relative to byte 8 (just past the magic and size). Each schema
//! entry is a flag byte (high nibble: storage, low nibble: type), an optional
//! name, and an optional default value. A column either has one value for the
//! whole table or one per row. Some tables are XOR-obfuscated, and
//! [`Table::parse`] undoes that transparently.

use crate::{Error, Result};
use std::borrow::Cow;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    U8(u8),
    I8(i8),
    U16(u16),
    I16(i16),
    U32(u32),
    I32(i32),
    U64(u64),
    I64(i64),
    F32(f32),
    F64(f64),
    Str(String),
    Data(Vec<u8>),
    /// The column exists but stores nothing.
    None,
}

impl Value {
    /// Any non-negative integer value, widened.
    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Value::U8(v) => Some(v.into()),
            Value::U16(v) => Some(v.into()),
            Value::U32(v) => Some(v.into()),
            Value::U64(v) => Some(v),
            Value::I8(v) => u64::try_from(v).ok(),
            Value::I16(v) => u64::try_from(v).ok(),
            Value::I32(v) => u64::try_from(v).ok(),
            Value::I64(v) => u64::try_from(v).ok(),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_data(&self) -> Option<&[u8]> {
        match self {
            Value::Data(d) => Some(d),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Table {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
}

const FLAG_NAME: u8 = 0x10;
const FLAG_DEFAULT: u8 = 0x20;
const FLAG_ROW: u8 = 0x40;

impl Table {
    pub fn parse(raw: &[u8]) -> Result<Table> {
        let buf: Cow<[u8]> = if raw.starts_with(b"@UTF") {
            Cow::Borrowed(raw)
        } else {
            let plain = decrypt(raw);
            if !plain.starts_with(b"@UTF") {
                return Err(Error::format("not an @UTF table"));
            }
            Cow::Owned(plain)
        };
        let r = Reader { buf: &buf };

        let rows_at = 8 + r.u16(0x0a)? as usize;
        let ctx = Ctx {
            r,
            strings_at: 8 + r.u32(0x0c)? as usize,
            data_at: 8 + r.u32(0x10)? as usize,
        };
        let name = ctx.string(r.u32(0x14)? as usize)?;
        let column_count = r.u16(0x18)? as usize;
        let row_len = r.u16(0x1a)? as usize;
        let row_count = r.u32(0x1c)? as usize;

        struct Column {
            name: String,
            ty: u8,
            default: Value,
            per_row: bool,
        }
        let mut columns = Vec::with_capacity(column_count);
        let mut pos = 0x20;
        for _ in 0..column_count {
            let flags = r.u8(pos)?;
            pos += 1;
            let name = if flags & FLAG_NAME != 0 {
                let at = r.u32(pos)? as usize;
                pos += 4;
                ctx.string(at)?
            } else {
                String::new()
            };
            let ty = flags & 0x0f;
            let default = if flags & FLAG_DEFAULT != 0 {
                ctx.value(ty, &mut pos)?
            } else {
                Value::None
            };
            columns.push(Column { name, ty, default, per_row: flags & FLAG_ROW != 0 });
        }

        let mut rows = Vec::with_capacity(row_count);
        for i in 0..row_count {
            let mut pos = rows_at + i * row_len;
            let row = columns
                .iter()
                .map(|c| if c.per_row { ctx.value(c.ty, &mut pos) } else { Ok(c.default.clone()) })
                .collect::<Result<Vec<_>>>()?;
            rows.push(row);
        }

        Ok(Table { name, columns: columns.into_iter().map(|c| c.name).collect(), rows })
    }

    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == name)
    }

    pub fn get(&self, row: usize, column: &str) -> Option<&Value> {
        self.rows.get(row)?.get(self.column(column)?)
    }

    pub fn u64(&self, row: usize, column: &str) -> Option<u64> {
        self.get(row, column)?.as_u64()
    }

    pub fn str(&self, row: usize, column: &str) -> Option<&str> {
        self.get(row, column)?.as_str()
    }
}

/// Undo CRI's table obfuscation: XOR with a multiplicative byte stream.
fn decrypt(src: &[u8]) -> Vec<u8> {
    let mut m: u32 = 0x655f;
    src.iter()
        .map(|&b| {
            let out = b ^ m as u8;
            m = m.wrapping_mul(0x4115);
            out
        })
        .collect()
}

#[derive(Clone, Copy)]
struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    fn bytes(&self, at: usize, n: usize) -> Result<&'a [u8]> {
        self.buf
            .get(at..at + n)
            .ok_or_else(|| Error::format(format!("@UTF read past end at {at:#x}")))
    }
    fn u8(&self, at: usize) -> Result<u8> {
        Ok(self.bytes(at, 1)?[0])
    }
    fn u16(&self, at: usize) -> Result<u16> {
        Ok(u16::from_be_bytes(self.bytes(at, 2)?.try_into().unwrap()))
    }
    fn u32(&self, at: usize) -> Result<u32> {
        Ok(u32::from_be_bytes(self.bytes(at, 4)?.try_into().unwrap()))
    }
    fn u64(&self, at: usize) -> Result<u64> {
        Ok(u64::from_be_bytes(self.bytes(at, 8)?.try_into().unwrap()))
    }
}

struct Ctx<'a> {
    r: Reader<'a>,
    strings_at: usize,
    data_at: usize,
}

impl Ctx<'_> {
    fn string(&self, offset: usize) -> Result<String> {
        let tail = self
            .r
            .buf
            .get(self.strings_at + offset..)
            .ok_or_else(|| Error::format(format!("@UTF string offset {offset:#x} out of range")))?;
        let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
        Ok(String::from_utf8_lossy(&tail[..end]).into_owned())
    }

    /// Reads one value of type `ty` at `*pos` and advances past it.
    fn value(&self, ty: u8, pos: &mut usize) -> Result<Value> {
        let (r, p) = (self.r, *pos);
        let (value, len) = match ty {
            0x0 => (Value::U8(r.u8(p)?), 1),
            0x1 => (Value::I8(r.u8(p)? as i8), 1),
            0x2 => (Value::U16(r.u16(p)?), 2),
            0x3 => (Value::I16(r.u16(p)? as i16), 2),
            0x4 => (Value::U32(r.u32(p)?), 4),
            0x5 => (Value::I32(r.u32(p)? as i32), 4),
            0x6 => (Value::U64(r.u64(p)?), 8),
            0x7 => (Value::I64(r.u64(p)? as i64), 8),
            0x8 => (Value::F32(f32::from_bits(r.u32(p)?)), 4),
            0x9 => (Value::F64(f64::from_bits(r.u64(p)?)), 8),
            0xa => (Value::Str(self.string(r.u32(p)? as usize)?), 4),
            0xb => {
                let at = self.data_at + r.u32(p)? as usize;
                let n = r.u32(p + 4)? as usize;
                (Value::Data(r.bytes(at, n)?.to_vec()), 8)
            }
            // 128-bit values (GUIDs) — kept as raw bytes.
            0xc => (Value::Data(r.bytes(p, 16)?.to_vec()), 16),
            t => return Err(Error::format(format!("unknown @UTF column type {t:#x}"))),
        };
        *pos += len;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a table with a constant u32 column and per-row string + u64
    /// columns, then checks it parses (both plain and obfuscated).
    fn sample() -> Vec<u8> {
        let strings = b"<NULL>\0T\0Align\0Name\0Offset\0a.dat\0b.dtt\0";
        let off = |s: &[u8]| strings.windows(s.len()).position(|w| w == s).unwrap() as u32;

        let mut schema = Vec::new();
        schema.push(FLAG_NAME | FLAG_DEFAULT | 0x4);
        schema.extend(off(b"Align\0").to_be_bytes());
        schema.extend(2048u32.to_be_bytes());
        schema.push(FLAG_NAME | FLAG_ROW | 0xa);
        schema.extend(off(b"Name\0").to_be_bytes());
        schema.push(FLAG_NAME | FLAG_ROW | 0x6);
        schema.extend(off(b"Offset\0").to_be_bytes());

        let mut rows = Vec::new();
        for (name, offset) in [(b"a.dat\0".as_slice(), 0x800u64), (b"b.dtt\0".as_slice(), 0x1000)] {
            rows.extend(off(name).to_be_bytes());
            rows.extend(offset.to_be_bytes());
        }

        let rows_at = 0x20 + schema.len();
        let strings_at = rows_at + rows.len();
        let data_at = strings_at + strings.len();
        let mut t = b"@UTF".to_vec();
        t.extend(((data_at - 8) as u32).to_be_bytes());
        t.extend(1u16.to_be_bytes());
        t.extend(((rows_at - 8) as u16).to_be_bytes());
        t.extend(((strings_at - 8) as u32).to_be_bytes());
        t.extend(((data_at - 8) as u32).to_be_bytes());
        t.extend(off(b"T\0").to_be_bytes());
        t.extend(3u16.to_be_bytes());
        t.extend(12u16.to_be_bytes());
        t.extend(2u32.to_be_bytes());
        t.extend(schema);
        t.extend(rows);
        t.extend(strings);
        t
    }

    fn check(t: &Table) {
        assert_eq!(t.name, "T");
        assert_eq!(t.columns, ["Align", "Name", "Offset"]);
        assert_eq!(t.u64(0, "Align"), Some(2048));
        assert_eq!(t.u64(1, "Align"), Some(2048));
        assert_eq!(t.str(0, "Name"), Some("a.dat"));
        assert_eq!(t.str(1, "Name"), Some("b.dtt"));
        assert_eq!(t.u64(1, "Offset"), Some(0x1000));
    }

    #[test]
    fn parses_plain_table() {
        check(&Table::parse(&sample()).unwrap());
    }

    #[test]
    fn parses_obfuscated_table() {
        // The cipher is a plain XOR stream, so applying it twice round-trips.
        check(&Table::parse(&decrypt(&sample())).unwrap());
    }
}
