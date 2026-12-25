//! Recognising geometry inside the running game.
//!
//! To the game's renderer a model is three kinds of D3D11 buffer per vertex
//! group: its vertices, a second "extra" vertex stream, and its indices. The
//! game uploads each exactly as it is stored in the `.wmb`, so a hash of a
//! buffer's bytes says which model and which vertex group it is.
//! [`GeometryIndex`] maps those hashes back, the way
//! [`identify::HashIndex`](crate::identify::HashIndex) does for textures.

use crate::bin::bad;
use crate::identify::content_hash;
use crate::textures::fingerprint;
use crate::wmb;
use crate::Result;
use na_archive::{dat, GameData};
use std::path::Path;
use std::sync::Mutex;

/// Which of a vertex group's buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stream {
    Vertices,
    Extra,
    Indices,
}

impl Stream {
    fn code(self) -> char {
        match self {
            Stream::Vertices => 'v',
            Stream::Extra => 'x',
            Stream::Indices => 'i',
        }
    }

    fn of(code: &str) -> Option<Stream> {
        Some(match code {
            "v" => Stream::Vertices,
            "x" => Stream::Extra,
            "i" => Stream::Indices,
            _ => return None,
        })
    }
}

/// One buffer the index can recognise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct KnownStream {
    pub hash: u64,
    /// Index into [`GeometryIndex::models`].
    pub model: u32,
    pub group: u16,
    pub stream: Stream,
    /// Bytes per vertex or per index.
    pub stride: u8,
    /// Vertices or indices in the buffer.
    pub count: u32,
}

#[derive(Debug, Clone, Default)]
pub struct GeometryIndex {
    /// `bundle path:file name`, e.g. `bg/bg0001:bg0001.wmb`.
    models: Vec<String>,
    /// Sorted by hash.
    entries: Vec<KnownStream>,
    /// Fingerprint of the archives the index was built from.
    fingerprint: u64,
}

/// What a [`GeometryIndex::build`] went through.
#[derive(Debug, Clone, Copy, Default)]
pub struct BuildStats {
    pub models: usize,
    pub streams: usize,
    pub bytes: u64,
    /// Models whose header couldn't be read.
    pub unreadable: usize,
}

const VERSION: &str = "na-geometry-hashes 1";
/// Top-level extensions whose files may be bundles holding models.
const BUNDLES: [&str; 2] = ["dtt", "dat"];

impl GeometryIndex {
    /// Hashes every vertex group of every model in the game, on all cores.
    pub fn build(game: &GameData) -> (GeometryIndex, BuildStats) {
        let mut paths: Vec<&str> = game.paths().filter(|p| p.rsplit_once('.').is_some_and(|(_, ext)| BUNDLES.contains(&ext))).collect();
        paths.sort_unstable();
        let work = Mutex::new(paths);
        let found = Mutex::new((Vec::<(String, Vec<KnownStream>)>::new(), BuildStats::default()));
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| loop {
                    let Some(path) = work.lock().unwrap().pop() else { break };
                    let Ok(bundle) = game.read(path) else { continue };
                    if !dat::is_dat(&bundle) {
                        continue;
                    }
                    let Ok(index) = dat::Index::parse(&bundle) else { continue };
                    for entry in index.entries.iter().filter(|e| e.extension.eq_ignore_ascii_case("wmb")) {
                        let Ok(file) = index.bytes(&bundle, entry) else { continue };
                        let name = format!("{}:{}", path.rsplit_once('.').map_or(path, |(base, _)| base), entry.name.to_ascii_lowercase());
                        let hashed = hash_model(file);
                        let mut found = found.lock().unwrap();
                        match hashed {
                            Ok(streams) => {
                                found.1.models += 1;
                                found.1.streams += streams.len();
                                found.1.bytes += file.len() as u64;
                                found.0.push((name, streams));
                            }
                            Err(_) => found.1.unreadable += 1,
                        }
                    }
                });
            }
        });
        let (mut models, stats) = found.into_inner().unwrap();
        models.sort();
        let mut entries = Vec::new();
        for (index, (_, streams)) in models.iter().enumerate() {
            entries.extend(streams.iter().map(|s| KnownStream { model: index as u32, ..*s }));
        }
        entries.sort();
        (GeometryIndex { models: models.into_iter().map(|(name, _)| name).collect(), entries, fingerprint: fingerprint(game) }, stats)
    }

    pub fn read(path: &Path) -> Result<GeometryIndex> {
        let text = std::fs::read_to_string(path)?;
        let broken = || bad(format!("{}: damaged geometry index", path.display()));
        let mut lines = text.lines();
        if lines.next() != Some(VERSION) {
            return Err(bad(format!("{}: not a geometry index", path.display())));
        }
        let fingerprint = lines.next().and_then(|l| l.parse().ok()).ok_or_else(broken)?;
        let model_count: usize = lines.next().and_then(|l| l.parse().ok()).ok_or_else(broken)?;
        let models: Vec<String> = lines.by_ref().take(model_count).map(str::to_owned).collect();
        if models.len() != model_count {
            return Err(broken());
        }
        let mut entries = Vec::new();
        for line in lines {
            let mut parts = line.split(' ');
            let mut next = || parts.next().ok_or_else(broken);
            entries.push(KnownStream {
                hash: u64::from_str_radix(next()?, 16).map_err(|_| broken())?,
                model: next()?.parse().map_err(|_| broken())?,
                group: next()?.parse().map_err(|_| broken())?,
                stream: Stream::of(next()?).ok_or_else(broken)?,
                stride: next()?.parse().map_err(|_| broken())?,
                count: next()?.parse().map_err(|_| broken())?,
            });
        }
        if entries.iter().any(|e| e.model as usize >= models.len()) {
            return Err(broken());
        }
        entries.sort();
        Ok(GeometryIndex { models, entries, fingerprint })
    }

    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        let mut text = format!("{VERSION}\n{}\n{}\n", self.fingerprint, self.models.len());
        for model in &self.models {
            text.push_str(model);
            text.push('\n');
        }
        for e in &self.entries {
            text.push_str(&format!("{:016x} {} {} {} {} {}\n", e.hash, e.model, e.group, e.stream.code(), e.stride, e.count));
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

    /// Every buffer with this hash: usually one, several where models share
    /// geometry byte for byte.
    pub fn lookup(&self, hash: u64) -> &[KnownStream] {
        let start = self.entries.partition_point(|e| e.hash < hash);
        let end = start + self.entries[start..].partition_point(|e| e.hash == hash);
        &self.entries[start..end]
    }

    /// The model a [`KnownStream::model`] refers to, as `bundle path:file name`.
    pub fn model(&self, index: u32) -> &str {
        &self.models[index as usize]
    }

    pub fn models(&self) -> &[String] {
        &self.models
    }

    pub fn entries(&self) -> &[KnownStream] {
        &self.entries
    }
}

/// Hashes the streams of every vertex group in the `.wmb` file `file`.
fn hash_model(file: &[u8]) -> Result<Vec<KnownStream>> {
    let mut streams = Vec::new();
    for (group, g) in wmb::group_streams(file)?.into_iter().enumerate() {
        let slice = |range: &std::ops::Range<usize>| file.get(range.clone()).ok_or_else(|| bad("vertex group past the end of its file"));
        let mut push = |stream, range: &std::ops::Range<usize>, stride: usize, count: usize| -> Result<()> {
            if !range.is_empty() {
                streams.push(KnownStream { hash: content_hash(slice(range)?), model: 0, group: group as u16, stream, stride: stride as u8, count: count as u32 });
            }
            Ok(())
        };
        push(Stream::Vertices, &g.vertices, g.vertex_stride, g.vertex_count)?;
        push(Stream::Extra, &g.extra, g.extra_stride, g.vertex_count)?;
        push(Stream::Indices, &g.indices, g.index_size, g.index_count)?;
    }
    Ok(streams)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_survives_a_round_trip_through_its_file() {
        let stream = |hash, model, stream| KnownStream { hash, model, group: 3, stream, stride: 28, count: 1000 };
        let index = GeometryIndex {
            models: vec!["bg/bg0001:bg0001.wmb".into(), "pl/pl0100:pl0100.wmb".into()],
            entries: vec![stream(5, 1, Stream::Vertices), stream(9, 0, Stream::Extra), stream(9, 1, Stream::Indices)],
            fingerprint: 42,
        };
        let path = std::env::temp_dir().join(format!("na_geometry_index_test_{}.txt", std::process::id()));
        index.write(&path).unwrap();
        let back = GeometryIndex::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(back.entries, index.entries);
        assert_eq!(back.models, index.models);
        assert_eq!(back.lookup(9).len(), 2);
        assert_eq!(back.model(back.lookup(5)[0].model), "pl/pl0100:pl0100.wmb");
        assert!(back.lookup(6).is_empty());
    }
}
