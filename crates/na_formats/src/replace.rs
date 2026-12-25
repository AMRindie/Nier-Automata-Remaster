//! The remake's replacement textures.
//!
//! A pack holds `textures/<hash>.dds`, where `<hash>` is the
//! [`content_hash`](crate::identify::content_hash) of the ORIGINAL texture's
//! top mip, as 16 hex digits. The hash is the key, not the texture ID, for
//! two reasons: IDs aren't unique across the game (effect and UI packs reuse
//! small numbers), and about a third of the game's images exist under
//! several IDs, which one replacement should cover.
//!
//! A replacement may be any size and any format in [`Format`](crate::dds::Format).
//! Whether it's read as sRGB is decided by how the game uses the original,
//! never by the file.

use crate::dds::Texture;
use crate::identify::content_hash;
use crate::Result;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The file name of the replacement for the texture whose top mip hashes to
/// `hash`.
pub fn file_name(hash: u64) -> String {
    format!("{hash:016x}.dds")
}

#[derive(Debug, Clone, Default)]
pub struct Replacements {
    dir: PathBuf,
    hashes: HashSet<u64>,
}

impl Replacements {
    /// Lists `<pack>/textures`. A pack without that folder has none.
    pub fn scan(pack: &Path) -> Replacements {
        let dir = pack.join("textures");
        let hashes = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().into_string().ok()?;
                let stem = name.strip_suffix(".dds")?;
                (stem.len() == 16).then(|| u64::from_str_radix(stem, 16).ok())?
            })
            .collect();
        Replacements { dir, hashes }
    }

    pub fn len(&self) -> usize {
        self.hashes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    pub fn has(&self, hash: u64) -> bool {
        self.hashes.contains(&hash)
    }

    pub fn path(&self, hash: u64) -> PathBuf {
        self.dir.join(file_name(hash))
    }

    /// Reads the replacement for `hash`, if the pack has one.
    pub fn load(&self, hash: u64) -> Option<Result<Texture>> {
        self.has(hash).then(|| Texture::parse_dds(&std::fs::read(self.path(hash))?))
    }

    /// The replacement for `original`, read the way `original` is (sRGB or
    /// not). `None` if there is none, or it can't stand in for `original`.
    pub fn replacement_for(&self, original: &Texture) -> Option<Texture> {
        let hash = content_hash(original.level(0, 0));
        match self.load(hash)? {
            Ok(mut new) if new.layers == original.layers && new.cube == original.cube => {
                new.srgb = original.srgb;
                Some(new)
            }
            Ok(_) => {
                log::warn!("{}: layer count differs from the original, ignored", file_name(hash));
                None
            }
            Err(e) => {
                log::warn!("{}: {e}", file_name(hash));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dds::Format;

    #[test]
    fn a_pack_replaces_by_the_hash_of_the_original() {
        let texture = |width, fill: u8| Texture {
            width,
            height: width,
            mip_count: 1,
            layers: 1,
            cube: false,
            format: Format::Rgba8,
            srgb: false,
            data: vec![fill; (width * width * 4) as usize],
        };
        let (original, other, new) = (Texture { srgb: true, ..texture(4, 10) }, texture(4, 11), texture(8, 200));

        let pack = std::env::temp_dir().join(format!("na_pack_test_{}", std::process::id()));
        std::fs::create_dir_all(pack.join("textures")).unwrap();
        std::fs::write(pack.join("textures").join(file_name(content_hash(original.level(0, 0)))), new.to_dds()).unwrap();
        std::fs::write(pack.join("textures").join("notes.txt"), "ignored").unwrap();
        let replacements = Replacements::scan(&pack);
        let found = replacements.replacement_for(&original);
        let missing = replacements.replacement_for(&other);
        let _ = std::fs::remove_dir_all(&pack);

        assert_eq!(replacements.len(), 1);
        let found = found.unwrap();
        assert_eq!((found.width, found.data[0]), (8, 200));
        assert!(found.srgb, "read the way the original is");
        assert!(missing.is_none());
        assert!(Replacements::scan(Path::new("no/such/pack")).is_empty());
    }
}
