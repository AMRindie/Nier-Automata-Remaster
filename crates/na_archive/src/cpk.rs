//! CRI `.cpk` archives, the containers all of NieR:Automata's `data/` ships in.
//!
//! A CPK starts with a 16-byte packet header (`"CPK "`, flags, little-endian
//! packet size) followed by a one-row [`Table`] that says where the file index
//! (TOC) and the content area are. The TOC is another packet (`"TOC "`) with
//! one row per file. A row's `FileOffset` is relative to whichever of the TOC
//! and the content area comes first. When a file's stored `FileSize` differs
//! from its `ExtractSize`, the file is [`crilayla`]-compressed.
//!
//! Reads are positional (no shared cursor), so one [`Cpk`] can serve many
//! threads.

use crate::{crilayla, utf::Table, Error, Result};
use std::fs::File;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Entry {
    pub dir: String,
    pub name: String,
    pub id: u32,
    /// Absolute offset of the stored bytes within the `.cpk`.
    pub offset: u64,
    /// Size on disk (compressed if [`Entry::is_compressed`]).
    pub stored_size: u64,
    /// Size after decompression.
    pub size: u64,
}

impl Entry {
    /// `dir/name`, or just `name` for root files.
    pub fn path(&self) -> String {
        if self.dir.is_empty() {
            self.name.clone()
        } else {
            format!("{}/{}", self.dir, self.name)
        }
    }

    pub fn is_compressed(&self) -> bool {
        self.stored_size != self.size
    }

    /// Lower-case extension without the dot, or `""`.
    pub fn extension(&self) -> String {
        match self.name.rsplit_once('.') {
            Some((_, ext)) => ext.to_ascii_lowercase(),
            None => String::new(),
        }
    }
}

pub struct Cpk {
    path: PathBuf,
    file: File,
    pub header: Table,
    pub entries: Vec<Entry>,
}

impl Cpk {
    pub fn open(path: impl AsRef<Path>) -> Result<Cpk> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path)?;
        let header = read_packet(&file, 0, b"CPK ")?;

        let toc_at = header.u64(0, "TocOffset").unwrap_or(0);
        let content_at = header.u64(0, "ContentOffset").unwrap_or(0);
        if toc_at == 0 {
            return Err(Error::format(format!(
                "{}: CPKs indexed only by ID (no TOC) aren't supported",
                path.display()
            )));
        }
        let toc = read_packet(&file, toc_at, b"TOC ")?;
        let base = if content_at == 0 { toc_at } else { toc_at.min(content_at) };

        let mut entries = Vec::with_capacity(toc.rows.len());
        for row in 0..toc.rows.len() {
            let field = |column: &str| {
                toc.u64(row, column)
                    .ok_or_else(|| Error::format(format!("TOC row {row} has no {column}")))
            };
            entries.push(Entry {
                dir: toc.str(row, "DirName").unwrap_or_default().to_owned(),
                name: toc.str(row, "FileName").unwrap_or_default().to_owned(),
                id: toc.u64(row, "ID").unwrap_or(row as u64) as u32,
                offset: base + field("FileOffset")?,
                stored_size: field("FileSize")?,
                size: field("ExtractSize")?,
            });
        }
        Ok(Cpk { path, file, header, entries })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Case-insensitive lookup by `dir/name`.
    pub fn find(&self, path: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.path().eq_ignore_ascii_case(path))
    }

    /// Reads a whole file, decompressing it if needed.
    pub fn read(&self, entry: &Entry) -> Result<Vec<u8>> {
        let mut stored = vec![0u8; entry.stored_size as usize];
        read_at(&self.file, &mut stored, entry.offset)?;
        if !entry.is_compressed() {
            return Ok(stored);
        }
        let out = crilayla::decompress(&stored)?;
        if out.len() as u64 != entry.size {
            return Err(Error::format(format!(
                "{}: decompressed to {} bytes, TOC says {}",
                entry.path(),
                out.len(),
                entry.size
            )));
        }
        Ok(out)
    }

    /// Reads `len` bytes starting `start` bytes into an uncompressed file,
    /// without loading the rest. Useful for peeking at headers.
    pub fn read_range(&self, entry: &Entry, start: u64, len: usize) -> Result<Vec<u8>> {
        if entry.is_compressed() {
            return Err(Error::format(format!("{}: can't range-read a compressed file", entry.path())));
        }
        if start + len as u64 > entry.size {
            return Err(Error::format(format!("{}: range past end of file", entry.path())));
        }
        let mut buf = vec![0u8; len];
        read_at(&self.file, &mut buf, entry.offset + start)?;
        Ok(buf)
    }
}

/// Reads a `magic` packet header at `at` and parses the @UTF table after it.
fn read_packet(file: &File, at: u64, magic: &[u8; 4]) -> Result<Table> {
    let mut head = [0u8; 16];
    read_at(file, &mut head, at)?;
    if &head[..4] != magic {
        return Err(Error::format(format!(
            "expected {:?} packet at {at:#x}",
            String::from_utf8_lossy(magic)
        )));
    }
    let size = u64::from_le_bytes(head[8..16].try_into().unwrap());
    if size > 1 << 30 {
        return Err(Error::format(format!("implausible packet size {size:#x} at {at:#x}")));
    }
    let mut body = vec![0u8; size as usize];
    read_at(file, &mut body, at + 16)?;
    Table::parse(&body)
}

fn read_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> Result<()> {
    #[cfg(windows)]
    use std::os::windows::fs::FileExt;
    #[cfg(unix)]
    use std::os::unix::fs::FileExt;

    while !buf.is_empty() {
        #[cfg(windows)]
        let n = file.seek_read(buf, offset)?;
        #[cfg(unix)]
        let n = file.read_at(buf, offset)?;
        if n == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}
