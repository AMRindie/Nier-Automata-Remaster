//! The whole `data/` folder as one virtual file system.
//!
//! Opens every `.cpk` and indexes their files by `dir/name`. When the same
//! path appears in more than one archive, the archive whose file name sorts
//! later wins. Treating later archives as patches is an assumption until the
//! loader's real order is known; [`GameData::shadowed`] counts how often it
//! matters.

use crate::cpk::{Cpk, Entry};
use crate::{Error, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub struct GameData {
    root: PathBuf,
    cpks: Vec<Cpk>,
    /// Lower-case `dir/name` -> (archive, entry).
    by_path: HashMap<String, (usize, usize)>,
    /// Lower-case bare file name -> every path with that name.
    by_name: HashMap<String, Vec<String>>,
    shadowed: usize,
}

impl GameData {
    /// Opens every `.cpk` directly inside `data_dir`.
    pub fn open(data_dir: impl AsRef<Path>) -> Result<GameData> {
        let root = data_dir.as_ref().to_path_buf();
        let mut paths: Vec<PathBuf> = std::fs::read_dir(&root)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("cpk")))
            .collect();
        paths.sort();
        if paths.is_empty() {
            return Err(Error::format(format!("no .cpk files in {}", root.display())));
        }

        let cpks = paths.iter().map(Cpk::open).collect::<Result<Vec<_>>>()?;
        let mut by_path = HashMap::new();
        let mut shadowed = 0;
        for (a, cpk) in cpks.iter().enumerate() {
            for (e, entry) in cpk.entries.iter().enumerate() {
                if by_path.insert(entry.path().to_ascii_lowercase(), (a, e)).is_some() {
                    shadowed += 1;
                }
            }
        }
        let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
        for path in by_path.keys() {
            let name = path.rsplit('/').next().unwrap_or(path);
            by_name.entry(name.to_owned()).or_default().push(path.clone());
        }
        for paths in by_name.values_mut() {
            paths.sort();
        }
        Ok(GameData { root, cpks, by_path, by_name, shadowed })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn file_count(&self) -> usize {
        self.by_path.len()
    }

    /// How many paths exist in more than one archive.
    pub fn shadowed(&self) -> usize {
        self.shadowed
    }

    /// Looks a file up by `dir/name`, or by bare name when only one file has it.
    pub fn find(&self, path: &str) -> Option<(&Cpk, &Entry)> {
        let key = path.replace('\\', "/").to_ascii_lowercase();
        let (a, e) = match self.by_path.get(&key) {
            Some(&hit) => hit,
            None => match self.by_name.get(&key).map(Vec::as_slice) {
                Some([only]) => self.by_path[only],
                _ => return None,
            },
        };
        Some((&self.cpks[a], &self.cpks[a].entries[e]))
    }

    /// Every full path whose bare file name is `name`.
    pub fn paths_named(&self, name: &str) -> &[String] {
        self.by_name.get(&name.to_ascii_lowercase()).map(Vec::as_slice).unwrap_or(&[])
    }

    /// All indexed paths (lower-case), in no particular order.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.by_path.keys().map(String::as_str)
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>> {
        let (cpk, entry) = self
            .find(path)
            .ok_or_else(|| Error::format(format!("{path}: not found (or ambiguous) in game data")))?;
        cpk.read(entry)
    }
}
