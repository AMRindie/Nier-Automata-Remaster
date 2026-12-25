//! Recognising a texture from its pixels.
//!
//! Inside the running game a texture is only bytes handed to D3D11; the ID
//! that materials use is gone by then. The top mip's bytes still identify it,
//! so [`HashIndex`] maps a hash of every texture's top mip back to its ID.
//!
//! Every copy in every container is hashed, not one per ID: the game loads
//! whichever copy belongs to the bundle it's reading, and a few IDs have
//! copies that differ.
//!
//! Textures come in three kinds of container, all covered:
//! * a `.wta` index with its `.wtp` pack: split across a `.dat`/`.dtt` pair
//!   (models, world tiles), or loose side by side (effects)
//! * a `.wtb`, which is both in one file (UI, small effect sets)
//! * any of those inside a bundle inside a bundle

use crate::bin::bad;
use crate::dds::{self, Texture};
use crate::textures::fingerprint;
use crate::wta::{Wta, WtaEntry};
use crate::Result;
use na_archive::{dat, GameData};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Mutex;
use xxhash_rust::xxh3::{xxh3_64, Xxh3};

/// The identifying hash of a texture: XXH3-64 of mip 0 of layer 0, rows
/// packed tight.
pub fn content_hash(top_mip: &[u8]) -> u64 {
    xxh3_64(top_mip)
}

/// [`content_hash`] over bytes that arrive in pieces (rows with padding
/// between them, say). Gives the same value as hashing them joined.
#[derive(Default)]
pub struct ContentHasher(Xxh3);

impl ContentHasher {
    pub fn update(&mut self, bytes: &[u8]) {
        self.0.update(bytes);
    }

    pub fn finish(&self) -> u64 {
        self.0.digest()
    }

    /// The hash of `bytes` all at once.
    pub fn of(bytes: &[u8]) -> u64 {
        xxh3_64(bytes)
    }
}

/// One texture the index can recognise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Known {
    pub hash: u64,
    pub id: u32,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone, Default)]
pub struct HashIndex {
    /// Sorted by hash, then ID.
    entries: Vec<Known>,
    /// Fingerprint of the archives the index was built from.
    fingerprint: u64,
}

/// What a walk over the game's textures went through.
#[derive(Debug, Clone, Copy, Default)]
pub struct BuildStats {
    /// `.wta`/`.wtp` pairs and `.wtb` files that held textures.
    pub packs: usize,
    pub textures: usize,
    pub bytes: u64,
    /// Textures whose DDS couldn't be read (unsupported layout).
    pub unreadable: usize,
    /// `.wta` indexes with no `.wtp` beside them.
    pub unpaired: usize,
}

/// Top-level extensions that are, or may hold, texture containers.
const CONTAINERS: [&str; 7] = ["dat", "dtt", "eff", "evn", "wta", "wtp", "wtb"];

const VERSION: &str = "na-texture-hashes 1";

impl HashIndex {
    /// Hashes every texture in the game, on all cores. Reads nearly all of
    /// the game's data: seconds to a few minutes, depending on the disk.
    pub fn build(game: &GameData) -> (HashIndex, BuildStats) {
        let entries = Mutex::new(Vec::new());
        let stats = for_each_texture(game, &|seen| entries.lock().unwrap().push(seen.known));
        let mut entries = entries.into_inner().unwrap();
        entries.sort();
        entries.dedup();
        (HashIndex { entries, fingerprint: fingerprint(game) }, stats)
    }

    pub fn read(path: &Path) -> Result<HashIndex> {
        let text = std::fs::read_to_string(path)?;
        let mut lines = text.lines();
        if lines.next() != Some(VERSION) {
            return Err(bad(format!("{}: not a texture hash index", path.display())));
        }
        let broken = || bad(format!("{}: damaged texture hash index", path.display()));
        let fingerprint = lines.next().and_then(|l| l.parse().ok()).ok_or_else(broken)?;
        let mut entries = Vec::new();
        for line in lines {
            let mut parts = line.split(' ');
            let mut next = || parts.next().ok_or_else(broken);
            entries.push(Known {
                hash: u64::from_str_radix(next()?, 16).map_err(|_| broken())?,
                id: u32::from_str_radix(next()?, 16).map_err(|_| broken())?,
                width: next()?.parse().map_err(|_| broken())?,
                height: next()?.parse().map_err(|_| broken())?,
            });
        }
        entries.sort();
        Ok(HashIndex { entries, fingerprint })
    }

    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        let mut text = format!("{VERSION}\n{}\n", self.fingerprint);
        for e in &self.entries {
            text.push_str(&format!("{:016x} {:08x} {} {}\n", e.hash, e.id, e.width, e.height));
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)
    }

    /// True if the index was built from `game`'s archives as they are now.
    pub fn matches(&self, game: &GameData) -> bool {
        self.fingerprint == fingerprint(game)
    }

    /// Every texture with this hash: usually one, several where the game
    /// ships the same image under more than one ID.
    pub fn lookup(&self, hash: u64) -> &[Known] {
        let start = self.entries.partition_point(|e| e.hash < hash);
        let end = start + self.entries[start..].partition_point(|e| e.hash == hash);
        &self.entries[start..end]
    }

    pub fn entries(&self) -> &[Known] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// One texture met while walking the game's containers.
pub struct Seen<'a> {
    pub known: Known,
    /// The texture's `.dds` file, as stored in its pack.
    pub dds: &'a [u8],
    /// The index's per-texture flags word.
    pub flags: u32,
    /// The DXGI format the index records, where it records one.
    pub index_format: Option<u32>,
    index: &'a Wta,
    entry: &'a WtaEntry,
    pack: &'a [u8],
}

impl Seen<'_> {
    /// The whole texture, read the way its index says (sRGB or not).
    pub fn texture(&self) -> Result<Texture> {
        self.index.texture(self.pack, self.entry)
    }
}

/// Calls `visit` for every readable texture in the game, in every container
/// it's stored in. `visit` runs on all cores at once.
pub fn for_each_texture(game: &GameData, visit: &(dyn Fn(&Seen) + Sync)) -> BuildStats {
    // Files that share a path up to the extension belong together.
    let groups: BTreeSet<&str> =
        game.paths().filter_map(|p| p.rsplit_once('.')).filter(|(_, ext)| CONTAINERS.contains(ext)).map(|(base, _)| base).collect();
    let work = Mutex::new(groups.into_iter().collect::<Vec<_>>());
    let total = Mutex::new(BuildStats::default());
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let Some(group) = work.lock().unwrap().pop() else { break };
                let mut stats = BuildStats::default();
                walk_group(game, group, visit, &mut stats);
                let mut total = total.lock().unwrap();
                total.packs += stats.packs;
                total.textures += stats.textures;
                total.bytes += stats.bytes;
                total.unreadable += stats.unreadable;
                total.unpaired += stats.unpaired;
            });
        }
    });
    total.into_inner().unwrap()
}

/// The texture files found under one group of top-level files.
#[derive(Default)]
struct Containers<'a> {
    /// (name without extension, contents)
    indexes: Vec<(String, &'a [u8])>,
    packs: Vec<(String, &'a [u8])>,
    combined: Vec<&'a [u8]>,
}

impl<'a> Containers<'a> {
    /// Files `name` under what it is; bundles are opened and their entries
    /// filed in turn.
    fn file(&mut self, name: &str, bytes: &'a [u8]) {
        let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
        match extension.to_ascii_lowercase().as_str() {
            "wta" => self.indexes.push((stem.to_ascii_lowercase(), bytes)),
            "wtp" => self.packs.push((stem.to_ascii_lowercase(), bytes)),
            "wtb" => self.combined.push(bytes),
            _ if dat::is_dat(bytes) => {
                let Ok(index) = dat::Index::parse(bytes) else { return };
                for entry in &index.entries {
                    if let Ok(inner) = index.bytes(bytes, entry) {
                        self.file(&entry.name, inner);
                    }
                }
            }
            _ => {}
        }
    }
}

fn walk_group(game: &GameData, group: &str, visit: &(dyn Fn(&Seen) + Sync), stats: &mut BuildStats) {
    let files: Vec<(String, Vec<u8>)> = CONTAINERS
        .iter()
        .map(|ext| format!("{group}.{ext}"))
        .filter(|path| game.find(path).is_some())
        .filter_map(|path| game.read(&path).ok().map(|bytes| (path, bytes)))
        .collect();
    let mut found = Containers::default();
    for (path, bytes) in &files {
        stats.bytes += bytes.len() as u64;
        found.file(path.rsplit('/').next().unwrap_or(path), bytes);
    }
    for (stem, index) in &found.indexes {
        // By name; a lone pack is the index's even if it's named differently.
        let pack = found.packs.iter().find(|(s, _)| s == stem).or(match found.packs.as_slice() {
            [only] => Some(only),
            _ => None,
        });
        match pack {
            Some((_, pack)) => walk_pack(index, pack, visit, stats),
            None => stats.unpaired += 1,
        }
    }
    for combined in &found.combined {
        walk_pack(combined, combined, visit, stats);
    }
}

/// Visits the textures `index` lists, whose DDS files sit in `pack`.
fn walk_pack(index: &[u8], pack: &[u8], visit: &(dyn Fn(&Seen) + Sync), stats: &mut BuildStats) {
    let Ok(wta) = Wta::parse(index) else { return };
    let before = stats.textures;
    for entry in &wta.entries {
        let dds = pack.get(entry.offset..entry.offset + entry.size);
        let top = dds.ok_or_else(|| bad("texture past the end of its pack")).and_then(dds::top_mip);
        match (dds, top) {
            (Some(dds), Ok((width, height, _, bytes))) if width <= u16::MAX as u32 && height <= u16::MAX as u32 => {
                let known = Known { hash: content_hash(bytes), id: entry.id, width: width as u16, height: height as u16 };
                visit(&Seen { known, dds, flags: entry.flags, index_format: entry.dxgi_format, index: &wta, entry, pack });
                stats.textures += 1;
            }
            _ => stats.unreadable += 1,
        }
    }
    stats.packs += (stats.textures > before) as usize;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashing_in_pieces_matches_hashing_whole() {
        let bytes: Vec<u8> = (0..5000u32).map(|i| (i * 7 + i / 13) as u8).collect();
        let mut pieces = ContentHasher::default();
        for chunk in bytes.chunks(333) {
            pieces.update(chunk);
        }
        assert_eq!(pieces.finish(), content_hash(&bytes));
    }

    #[test]
    fn lookup_returns_every_id_sharing_a_hash() {
        let known = |hash, id| Known { hash, id, width: 4, height: 4 };
        let index = HashIndex { entries: vec![known(5, 1), known(9, 2), known(9, 7), known(12, 3)], fingerprint: 0 };
        assert_eq!(index.lookup(9).iter().map(|k| k.id).collect::<Vec<_>>(), [2, 7]);
        assert_eq!(index.lookup(5).len(), 1);
        assert!(index.lookup(6).is_empty());
        assert!(index.lookup(13).is_empty());
    }

    #[test]
    fn index_survives_a_round_trip_through_its_file() {
        let index = HashIndex {
            entries: vec![Known { hash: 0xfeed_0000_0000_0001, id: 0x4e9c16f4, width: 2048, height: 1024 }],
            fingerprint: 42,
        };
        let path = std::env::temp_dir().join(format!("na_hash_index_test_{}.txt", std::process::id()));
        index.write(&path).unwrap();
        let back = HashIndex::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(back.entries, index.entries);
        assert_eq!(back.fingerprint, 42);
    }
}
