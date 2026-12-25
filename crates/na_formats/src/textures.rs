//! Textures by ID from anywhere in the game.
//!
//! Materials reference textures by 32-bit ID. A model's own pack holds most
//! of them, but shared ones (City Ruins building sets, engine defaults) live
//! in other bundles, mostly `misctex/`. [`TextureIndex`] maps every ID in
//! every `.wta` to its bundle. [`TextureLibrary`] loads them on demand,
//! keeping each bundle's index and pack in memory once read.
//!
//! The index takes a full scan of the data to build, so it's cached as a
//! small text file and rebuilt when the archives change size.

use crate::bin::bad;
use crate::dds::Texture;
use crate::wta::Wta;
use crate::Result;
use na_archive::{dat, GameData};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default)]
pub struct TextureIndex {
    /// ID -> bundle path without extension (e.g. `misctex/xxx`).
    by_id: HashMap<u32, String>,
    /// Fingerprint of the archives the index was built from.
    fingerprint: u64,
}

const CACHE_VERSION: &str = "na-texture-index 1";

pub(crate) fn fingerprint(game: &GameData) -> u64 {
    // Total file count plus total size of the CPKs: cheap, and changes with
    // any patch.
    let mut sum = game.file_count() as u64;
    if let Ok(dir) = std::fs::read_dir(game.root()) {
        for e in dir.flatten() {
            if e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("cpk")) {
                sum = sum.wrapping_mul(31).wrapping_add(e.metadata().map(|m| m.len()).unwrap_or(0));
            }
        }
    }
    sum
}

/// The `.wta` inside a `.dat` bundle, if any.
pub(crate) fn bundle_wta(game: &GameData, bundle: &str) -> Result<Option<Wta>> {
    let bytes = game.read(&format!("{bundle}.dat"))?;
    let index = dat::Index::parse(&bytes)?;
    match index.entries.iter().find(|e| e.extension.eq_ignore_ascii_case("wta")) {
        Some(e) => Wta::parse(index.bytes(&bytes, e)?).map(Some),
        None => Ok(None),
    }
}

impl TextureIndex {
    /// Scans every `.dat` that has a `.dtt` partner, on all cores.
    pub fn build(game: &GameData) -> TextureIndex {
        let bundles: Vec<String> = game
            .paths()
            .filter_map(|p| p.strip_suffix(".dat"))
            .filter(|b| game.find(&format!("{b}.dtt")).is_some())
            .map(str::to_owned)
            .collect();
        let work = Mutex::new(bundles);
        let found = Mutex::new(Vec::new());
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| loop {
                    let Some(bundle) = work.lock().unwrap().pop() else { break };
                    if let Ok(Some(wta)) = bundle_wta(game, &bundle) {
                        let ids: Vec<u32> = wta.entries.iter().map(|e| e.id).collect();
                        found.lock().unwrap().push((bundle, ids));
                    }
                });
            }
        });
        let mut found = found.into_inner().unwrap();
        // Deterministic winner when an ID appears in several bundles.
        found.sort();
        let mut by_id = HashMap::new();
        for (bundle, ids) in found {
            for id in ids {
                by_id.entry(id).or_insert_with(|| bundle.clone());
            }
        }
        TextureIndex { by_id, fingerprint: fingerprint(game) }
    }

    /// Loads the cached index at `path` if it matches `game`, else builds and
    /// saves a fresh one.
    pub fn load_or_build(game: &GameData, path: &Path) -> TextureIndex {
        let want = fingerprint(game);
        if let Some(index) = Self::read(path).filter(|i| i.fingerprint == want) {
            return index;
        }
        let index = Self::build(game);
        if let Err(e) = index.write(path) {
            log::warn!("couldn't cache texture index at {}: {e}", path.display());
        }
        index
    }

    fn read(path: &Path) -> Option<TextureIndex> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut lines = text.lines();
        if lines.next()? != CACHE_VERSION {
            return None;
        }
        let fingerprint = lines.next()?.parse().ok()?;
        let mut by_id = HashMap::new();
        for line in lines {
            let (id, bundle) = line.split_once(' ')?;
            by_id.insert(u32::from_str_radix(id, 16).ok()?, bundle.to_owned());
        }
        Some(TextureIndex { by_id, fingerprint })
    }

    fn write(&self, path: &Path) -> std::io::Result<()> {
        let mut rows: Vec<_> = self.by_id.iter().collect();
        rows.sort();
        let mut text = format!("{CACHE_VERSION}\n{}\n", self.fingerprint);
        for (id, bundle) in rows {
            text.push_str(&format!("{id:08x} {bundle}\n"));
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    pub fn bundle(&self, id: u32) -> Option<&str> {
        self.by_id.get(&id).map(String::as_str)
    }
}

struct Pack {
    wta: Wta,
    wtp: Vec<u8>,
}

/// Loads textures by ID through a [`TextureIndex`], reading each bundle at
/// most once. Safe to share between loader threads.
pub struct TextureLibrary<'g> {
    game: &'g GameData,
    index: TextureIndex,
    packs: Mutex<HashMap<String, Option<Arc<Pack>>>>,
}

impl<'g> TextureLibrary<'g> {
    pub fn new(game: &'g GameData, index: TextureIndex) -> Self {
        TextureLibrary { game, index, packs: Mutex::new(HashMap::new()) }
    }

    pub fn index(&self) -> &TextureIndex {
        &self.index
    }

    fn pack(&self, bundle: &str) -> Option<Arc<Pack>> {
        if let Some(p) = self.packs.lock().unwrap().get(bundle) {
            return p.clone();
        }
        // Read outside the lock; two threads racing on one bundle just both read it.
        let pack = (|| -> Result<Pack> {
            let wta = bundle_wta(self.game, bundle)?.ok_or_else(|| bad("no .wta"))?;
            let dtt = self.game.read(&format!("{bundle}.dtt"))?;
            let index = dat::Index::parse(&dtt)?;
            let entry = index
                .entries
                .iter()
                .find(|e| e.extension.eq_ignore_ascii_case("wtp"))
                .ok_or_else(|| bad("no .wtp"))?;
            Ok(Pack { wta, wtp: index.bytes(&dtt, entry)?.to_vec() })
        })();
        let pack = match pack {
            Ok(p) => Some(Arc::new(p)),
            Err(e) => {
                log::warn!("texture pack {bundle}: {e}");
                None
            }
        };
        self.packs.lock().unwrap().insert(bundle.to_owned(), pack.clone());
        pack
    }

    pub fn load(&self, id: u32) -> Option<Texture> {
        let bundle = self.index.bundle(id)?;
        let pack = self.pack(bundle)?;
        let entry = pack.wta.find(id)?;
        pack.wta.texture(&pack.wtp, entry).map_err(|e| log::warn!("texture {id:08x} in {bundle}: {e}")).ok()
    }
}
