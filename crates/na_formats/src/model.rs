//! Loading a model by name: `<name>.dtt` holds the `.wmb` and the `.wtp`,
//! and `<name>.dat` holds the `.wta` that indexes the `.wtp`.

use crate::bin::bad;
use crate::dds::Texture;
use crate::wmb::Wmb;
use crate::wta::Wta;
use crate::Result;
use na_archive::{dat, GameData};
use std::collections::BTreeMap;

pub struct ModelAsset {
    /// The bundle path the model came from, e.g. `pl/pl0000`.
    pub path: String,
    pub wmb: Wmb,
    /// Every texture the materials reference that the model's own pack holds,
    /// by texture ID.
    pub textures: BTreeMap<u32, Texture>,
    /// Referenced IDs that aren't in the model's own pack. They live in shared
    /// packs, still to be located.
    pub missing: Vec<u32>,
}

impl ModelAsset {
    /// `name` is a bundle path without extension (`pl/pl0000`) or a bare
    /// name (`pl0000`) when that name is unique.
    pub fn load(game: &GameData, name: &str) -> Result<ModelAsset> {
        let (dtt_path, dtt) = read_bundle(game, name, "dtt")?;
        let path = dtt_path.trim_end_matches(".dtt").to_owned();
        let stem = path.rsplit('/').next().unwrap_or(&path).to_owned();
        let dtt_index = dat::Index::parse(&dtt)?;

        let wmb_entry = pick(&dtt_index, &stem, "wmb").ok_or_else(|| bad(format!("{dtt_path} holds no .wmb")))?;
        let wmb = Wmb::parse(dtt_index.bytes(&dtt, wmb_entry)?).map_err(|e| bad(format!("{}: {e}", wmb_entry.name)))?;

        let mut referenced: Vec<u32> = wmb.materials.iter().flat_map(|m| m.textures.iter().map(|&(_, id)| id)).collect();
        referenced.sort_unstable();
        referenced.dedup();

        let mut textures = BTreeMap::new();
        let wtp = pick(&dtt_index, &stem, "wtp").map(|e| dtt_index.bytes(&dtt, e)).transpose()?;
        let wta = match read_bundle(game, &path, "dat") {
            Ok((_, bytes)) => {
                let index = dat::Index::parse(&bytes)?;
                pick(&index, &stem, "wta").map(|e| Wta::parse(index.bytes(&bytes, e)?)).transpose()?
            }
            Err(_) => None,
        };
        if let (Some(wta), Some(wtp)) = (&wta, wtp) {
            for &id in &referenced {
                if let Some(entry) = wta.find(id) {
                    let tex = wta.texture(wtp, entry).map_err(|e| bad(format!("texture {id:08x}: {e}")))?;
                    textures.insert(id, tex);
                }
            }
        }
        let missing = referenced.into_iter().filter(|id| !textures.contains_key(id)).collect();
        Ok(ModelAsset { path, wmb, textures, missing })
    }
}

impl ModelAsset {
    /// Fills in [`ModelAsset::missing`] textures from shared packs.
    pub fn resolve_missing(&mut self, library: &crate::textures::TextureLibrary) {
        self.missing.retain(|&id| match library.load(id) {
            Some(tex) => {
                self.textures.insert(id, tex);
                false
            }
            None => true,
        });
    }
}

impl ModelAsset {
    /// Swaps in the pack's replacement for every texture that has one.
    /// Returns how many were replaced.
    pub fn apply_replacements(&mut self, replacements: &crate::replace::Replacements) -> usize {
        if replacements.is_empty() {
            return 0;
        }
        let mut replaced = 0;
        for texture in self.textures.values_mut() {
            if let Some(new) = replacements.replacement_for(texture) {
                *texture = new;
                replaced += 1;
            }
        }
        replaced
    }
}

fn read_bundle(game: &GameData, name: &str, ext: &str) -> Result<(String, Vec<u8>)> {
    let file = format!("{name}.{ext}");
    let (cpk, entry) = game.find(&file).ok_or_else(|| match game.paths_named(&file) {
        [] => bad(format!("no {file} in the game data")),
        many => bad(format!("{file} is ambiguous: {}", many.join(", "))),
    })?;
    Ok((entry.path(), cpk.read(entry)?))
}

/// The entry named `<stem>.<ext>`, else the first with that extension.
fn pick<'a>(index: &'a dat::Index, stem: &str, ext: &str) -> Option<&'a dat::DatEntry> {
    let exact = format!("{stem}.{ext}");
    index
        .entries
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(&exact))
        .or_else(|| index.entries.iter().find(|e| e.extension.eq_ignore_ascii_case(ext)))
}
