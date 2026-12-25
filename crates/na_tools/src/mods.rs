//! `na mod-check`: which of a mod's textures the game has.
//!
//! A mod's textures are named by hash ([`na_formats::replace`]'s 16-digit
//! XXH3, or Special K's 8-digit CRC32C). This hashes every texture in the
//! game both ways and reports, for each file in the mod, the texture it
//! stands in for, or that it stands in for none.

use na_archive::Result;
use na_formats::identify::for_each_texture;
use na_formats::special_k;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// What one game texture is: its ID, size and format.
#[derive(Clone)]
struct Original {
    id: u32,
    size: (u32, u32),
    format: String,
}

pub fn mod_check(dir: &str, folder: &str) -> Result<()> {
    let mut files = Vec::new();
    collect(Path::new(folder), &mut files);
    files.sort();
    let game = na_archive::GameData::open(dir)?;
    let started = std::time::Instant::now();
    let by_top: Mutex<HashMap<u32, Original>> = Mutex::default();
    let by_all: Mutex<HashMap<u32, Original>> = Mutex::default();
    let by_xxh: Mutex<HashMap<u64, Original>> = Mutex::default();
    for_each_texture(&game, &|seen| {
        let Ok((header, _)) = na_formats::dds::header(seen.dds) else { return };
        let original = Original { id: seen.known.id, size: (header.width, header.height), format: format!("{:?}", header.format) };
        by_xxh.lock().unwrap().insert(seen.known.hash, original.clone());
        if let Some((top, all)) = special_k::dds_hash(seen.dds) {
            by_top.lock().unwrap().insert(top, original.clone());
            by_all.lock().unwrap().insert(all, original);
        }
    });
    let (by_top, by_all, by_xxh) = (by_top.into_inner().unwrap(), by_all.into_inner().unwrap(), by_xxh.into_inner().unwrap());
    println!("game textures hashed in {:.1} s", started.elapsed().as_secs_f32());

    let (mut found, mut missed) = (0, Vec::new());
    for file in &files {
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let original = if let Some((top, all)) = special_k::parse_file_name(name) {
            match all {
                Some(all) => by_all.get(&all).filter(|_| by_top.contains_key(&top)),
                None => by_top.get(&top),
            }
        } else {
            name.strip_suffix(".dds").filter(|s| s.len() == 16).and_then(|s| u64::from_str_radix(s, 16).ok()).and_then(|h| by_xxh.get(&h))
        };
        let shown = file.strip_prefix(folder).unwrap_or(file).display();
        match original {
            Some(o) => {
                found += 1;
                let new = std::fs::read(file).ok().and_then(|bytes| na_formats::dds::header(&bytes).ok().map(|(t, _)| format!("{}x{} {:?}", t.width, t.height, t.format)));
                println!("{shown}: texture {:08x}, {}x{} {} -> {}", o.id, o.size.0, o.size.1, o.format, new.unwrap_or_else(|| "unreadable".into()));
            }
            None => missed.push(shown.to_string()),
        }
    }
    for shown in &missed {
        println!("{shown}: matches no texture in the game");
    }
    println!("{} files: {found} replace a game texture, {} match none", files.len(), missed.len());
    Ok(())
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dds")) {
            out.push(path);
        }
    }
}
