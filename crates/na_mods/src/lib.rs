//! # na_mods â€” the remaster's mods
//!
//! A mod is a folder in `mods/` beside the game's exe, with a `mod.json`
//! that says what it is and where its files are ([`Info`]). Which mods are
//! on, and in what order, is the player's (F2 in the game) and is kept in
//! `mods/load_order.txt` ([`Order`]), not in the mods.
//!
//! The order is a priority list, settled texture by texture: for each of the
//! game's textures, the first mod that is on and has one stands in for it
//! ([`Resolver`]). A mod further down fills in only what the ones above it
//! leave out.
//!
//! A folder without a `mod.json` that holds something known (a Special K
//! texture pack, or textures named by hash) is given one, written into the
//! folder ([`Mod::read`]). Folders whose names start with `_` or `.` aren't
//! mods: the manager keeps its texture dumps in `_dumped textures`, and what
//! the player chose for each mod in `_settings` ([`SETTINGS_FOLDER`]).
//!
//! Besides textures, a mod can have a Lua script (`na_script`) and a native
//! plugin, a DLL. A plugin runs only once the player has allowed it, for
//! that mod and that very file ([`Allowed`]): a changed DLL is asked about
//! again.

use na_formats::dds::{Format, Texture};
use na_formats::special_k;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

pub const INFO_FILE: &str = "mod.json";
pub const ORDER_FILE: &str = "load_order.txt";
/// Where the manager writes the textures the game creates, when asked to.
pub const DUMP_FOLDER: &str = "_dumped textures";
/// What the player chose for each mod: its options, and which mods' native
/// code they allowed.
pub const SETTINGS_FOLDER: &str = "_settings";
/// In [`SETTINGS_FOLDER`]: the native plugins the player allowed.
pub const ALLOWED_FILE: &str = "native_allowed.txt";
/// The `mod.json` format this reads and writes. Format 2 added `script`,
/// `native` and `native_optional`.
pub const FORMAT: u32 = 2;

/// A mod's `mod.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Info {
    #[serde(default = "first_format")]
    pub format: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Folders in the mod, searched with everything under them, for `.dds`
    /// files named by the hash of the texture each replaces.
    #[serde(default = "texture_folders")]
    pub textures: Vec<String>,
    /// Whether the mod starts on when it is first found. A mod with a
    /// native plugin starts off whatever this says: the player is asked
    /// first.
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub on_by_default: bool,
    /// The mod's Lua script, in its folder (`na_script`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub script: String,
    /// The mod's native plugin, a DLL in its folder.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub native: String,
    /// Whether the rest of the mod works without its plugin, if the player
    /// doesn't allow it. If not, nothing of the mod is used until they do.
    #[serde(default, skip_serializing_if = "is_no")]
    pub native_optional: bool,
}

const KEYS: [&str; 11] = ["format", "name", "version", "author", "description", "url", "textures", "on_by_default", "script", "native", "native_optional"];

fn first_format() -> u32 {
    FORMAT
}
fn texture_folders() -> Vec<String> {
    vec!["textures".to_owned()]
}
fn yes() -> bool {
    true
}
fn is_yes(value: &bool) -> bool {
    *value
}
fn is_no(value: &bool) -> bool {
    !*value
}

impl Info {
    /// Reads a `mod.json`. Keys it doesn't know are no error, but are
    /// returned, since they are usually misspellings.
    pub fn parse(text: &str) -> Result<(Info, Vec<String>), String> {
        let value: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let unknown = match value.as_object() {
            Some(object) => object.keys().filter(|key| !KEYS.contains(&key.as_str())).map(|key| format!("unknown key \"{key}\" (ignored)")).collect(),
            None => return Err("it should be an object: { \"name\": ... }".to_owned()),
        };
        let info: Info = serde_json::from_value(value).map_err(|e| e.to_string())?;
        if info.name.trim().is_empty() {
            return Err("\"name\" is empty".to_owned());
        }
        Ok((info, unknown))
    }

    /// A mod of this name with nothing else said of it.
    pub fn named(name: &str) -> Info {
        Info {
            format: FORMAT,
            name: name.to_owned(),
            version: String::new(),
            author: String::new(),
            description: String::new(),
            url: String::new(),
            textures: texture_folders(),
            on_by_default: true,
            script: String::new(),
            native: String::new(),
            native_optional: false,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default() + "\n"
    }
}

/// One file standing in for a game texture, as it was when its folder was
/// read: a file changed since then is another file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Source {
    pub path: PathBuf,
    pub modified: Option<SystemTime>,
    pub size: u64,
}

/// A mod's replacement textures.
#[derive(Debug, Default)]
pub struct Textures {
    /// By Special K's hash of the original (8 hex digits).
    pub by_crc: HashMap<u32, Arc<Source>>,
    /// By the remaster's own (16 hex digits).
    pub by_xxh: HashMap<u64, Arc<Source>>,
    /// `.dds` files that aren't used: not named by a hash, or a second file
    /// for a texture already had. Paths from the mod's folder.
    pub skipped: Vec<String>,
}

impl Textures {
    pub fn len(&self) -> usize {
        self.by_crc.len() + self.by_xxh.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The file for the texture with these hashes, if there is one.
    pub fn find(&self, crc: Option<u32>, xxh: u64) -> Option<&Arc<Source>> {
        crc.and_then(|crc| self.by_crc.get(&crc)).or_else(|| self.by_xxh.get(&xxh))
    }

    /// The textures in `folders` of the mod at `root`. With `quiet`, a
    /// missing `textures` folder (the default) is no problem: the mod has a
    /// script or a plugin instead.
    fn read(root: &Path, folders: &[String], quiet: bool, problems: &mut Vec<String>) -> Textures {
        let mut textures = Textures::default();
        for folder in folders {
            let dir = root.join(folder);
            if !inside(folder) {
                problems.push(format!("\"{folder}\" is outside the mod's folder"));
            } else if !dir.is_dir() {
                if !(quiet && folder == "textures") {
                    problems.push(format!("there is no folder \"{folder}\""));
                }
            } else {
                let mut files = Vec::new();
                dds_files(&dir, &mut files);
                files.sort();
                for file in files {
                    textures.add(root, file);
                }
            }
        }
        textures
    }

    fn add(&mut self, root: &Path, path: PathBuf) {
        let shown = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let source = || {
            let meta = std::fs::metadata(&path).ok();
            Arc::new(Source { path: path.clone(), modified: meta.as_ref().and_then(|m| m.modified().ok()), size: meta.map_or(0, |m| m.len()) })
        };
        let added = match file_hash(name) {
            Some(Named::Crc(crc)) => !self.by_crc.contains_key(&crc) && self.by_crc.insert(crc, source()).is_none(),
            Some(Named::Xxh(xxh)) => !self.by_xxh.contains_key(&xxh) && self.by_xxh.insert(xxh, source()).is_none(),
            None => false,
        };
        if !added {
            self.skipped.push(shown);
        }
    }
}

/// Whether `path`, from a mod's folder, stays in it.
fn inside(path: &str) -> bool {
    Path::new(path).components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// What a replacement's file name says it replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Named {
    /// Special K's: `<top>.dds` or `<top>_<all>.dds`, 8 hex digits each
    /// (only `top` is used).
    Crc(u32),
    /// The remaster's: 16 hex digits.
    Xxh(u64),
}

/// The hash a `.dds` file's name gives, if it gives one. Spaces around the
/// name are forgiven.
pub fn file_hash(name: &str) -> Option<Named> {
    let (stem, extension) = name.rsplit_once('.')?;
    if !extension.eq_ignore_ascii_case("dds") {
        return None;
    }
    let stem = stem.trim();
    if stem.len() == 16 {
        return u64::from_str_radix(stem, 16).ok().map(Named::Xxh);
    }
    special_k::parse_file_name(&format!("{stem}.dds")).map(|(top, _)| Named::Crc(top))
}

fn dds_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            dds_files(&path, out);
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dds")) {
            out.push(path);
        }
    }
}

/// One folder in `mods/`.
#[derive(Debug)]
pub struct Mod {
    /// The folder's name: what the load order knows it by.
    pub folder: String,
    pub info: Info,
    pub textures: Arc<Textures>,
    /// Its script and its plugin, if it has them and they are there.
    pub script: Option<PathBuf>,
    pub native: Option<PathBuf>,
    /// What is wrong with it. It is listed anyway, and whatever of it can
    /// be used is.
    pub problems: Vec<String>,
    /// The manager wrote its `mod.json` this time.
    pub made_info: bool,
}

impl Mod {
    /// Reads the mod in `dir`. A folder with no `mod.json` is given one if
    /// what it holds is recognised; otherwise it is a mod with nothing in
    /// it and a problem saying why.
    pub fn read(dir: &Path) -> Mod {
        let folder = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut problems = Vec::new();
        let mut made_info = false;
        let info_path = dir.join(INFO_FILE);
        let info = match std::fs::read_to_string(&info_path) {
            Ok(text) => match Info::parse(&text) {
                Ok((info, unknown)) => {
                    problems.extend(unknown);
                    if info.format > FORMAT {
                        problems.push(format!("made for a newer remaster (mod.json format {})", info.format));
                    }
                    Some(info)
                }
                Err(e) => {
                    problems.push(format!("mod.json: {e}"));
                    None
                }
            },
            Err(_) => match guess(dir, &folder) {
                Some(info) => {
                    made_info = true;
                    if let Err(e) = std::fs::write(&info_path, info.to_json()) {
                        problems.push(format!("couldn't write its mod.json ({e})"));
                    }
                    Some(info)
                }
                None => {
                    problems.push("no mod.json, and nothing in it the manager knows".to_owned());
                    None
                }
            },
        };
        let textures = match &info {
            Some(info) => Textures::read(dir, &info.textures, !info.script.is_empty() || !info.native.is_empty(), &mut problems),
            None => Textures::default(),
        };
        let info = info.unwrap_or_else(|| Info { textures: Vec::new(), on_by_default: false, ..Info::named(&folder) });
        let mut file = |name: &str, what: &str| {
            if name.is_empty() {
                None
            } else if !inside(name) {
                problems.push(format!("its {what} \"{name}\" is outside the mod's folder"));
                None
            } else if !dir.join(name).is_file() {
                problems.push(format!("there is no {what} \"{name}\""));
                None
            } else {
                Some(dir.join(name))
            }
        };
        let (script, native) = (file(&info.script, "script"), file(&info.native, "native plugin"));
        Mod { folder, info, textures: Arc::new(textures), script, native, problems, made_info }
    }
}

/// Every mod in `dir` (the `mods` folder), by folder name.
pub fn scan(dir: &Path) -> Vec<Mod> {
    let mut folders: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with(['_', '.']))
        .map(|entry| entry.path())
        .collect();
    folders.sort();
    folders.iter().map(|dir| Mod::read(dir)).collect()
}

/// A number that changes whenever anything in `dir` does: a file or folder
/// added, removed, renamed, written to. (The dumps' folder aside.)
pub fn stamp(dir: &Path) -> u64 {
    fn walk(dir: &Path, hasher: &mut std::collections::hash_map::DefaultHasher, top: bool) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            if top && name.to_string_lossy().starts_with(['_', '.']) {
                continue;
            }
            name.hash(hasher);
            // Folders by their names and what is in them: NTFS updates the
            // times a listing gives late. Files by their own, asked of each.
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                walk(&entry.path(), hasher, false);
            } else if let Ok(meta) = std::fs::metadata(entry.path()) {
                meta.len().hash(hasher);
                meta.modified().ok().hash(hasher);
            }
        }
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    walk(dir, &mut hasher, true);
    hasher.finish()
}

/// What a folder without a `mod.json` is, if it is anything known: a
/// Special K texture pack, or textures named by hash. Named from the folder
/// (as Nexus Mods names a download: name, mod number, version, time).
fn guess(dir: &Path, folder: &str) -> Option<Info> {
    const SPECIAL_K: &str = "SK_Res/inject/textures";
    let named = |dir: &Path| {
        let mut files = Vec::new();
        dds_files(dir, &mut files);
        files.iter().any(|file| file.file_name().and_then(|n| n.to_str()).and_then(file_hash).is_some())
    };
    let textures = if dir.join(SPECIAL_K).is_dir() {
        SPECIAL_K
    } else if dir.join("textures").is_dir() && named(&dir.join("textures")) {
        "textures"
    } else if named(dir) {
        "."
    } else {
        return None;
    };
    let nexus = nexus_name(folder);
    let mut info = Info {
        version: nexus.as_ref().map(|n| n.2.clone()).unwrap_or_default(),
        url: nexus.as_ref().map(|n| format!("https://www.nexusmods.com/nierautomata/mods/{}", n.1)).unwrap_or_default(),
        textures: vec![textures.to_owned()],
        ..Info::named(nexus.as_ref().map_or(folder, |n| n.0.as_str()).trim())
    };
    if let Some(known) = nexus.and_then(|n| KNOWN.iter().find(|known| known.nexus == n.1)) {
        info.name = known.name.to_owned();
        info.author = known.author.to_owned();
        info.description = known.description.to_owned();
    }
    Some(info)
}

/// Mods on Nexus Mods whose details are worth more than their folder's name.
struct Known {
    nexus: u32,
    name: &'static str,
    author: &'static str,
    description: &'static str,
}

const KNOWN: &[Known] = &[Known {
    nexus: 5,
    name: "GPUnity's Texture Pack",
    author: "GPUnity",
    description: "Hand-drawn and some AI-upscaled textures for 2B, A2, the machines and the places, with new fonts and UI by Triforceguard. Made for Special K; used here as it is.",
}];

/// A folder named the way Nexus Mods names a download, `<name>-<mod
/// number>-<version, dashes for dots>-<time>`: (name, mod number, version).
fn nexus_name(folder: &str) -> Option<(String, u32, String)> {
    let parts: Vec<&str> = folder.split('-').collect();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (time, rest) = parts.split_last()?;
    if !(digits(time) && time.len() >= 9) {
        return None;
    }
    // The name is what comes before the first run of numbers that lasts to
    // the end; the first number is the mod's, the rest its version.
    let at = (1..rest.len()).find(|&i| rest[i..].iter().all(|part| digits(part)))?;
    let number = rest[at].parse().ok()?;
    Some((rest[..at].join("-").trim().to_owned(), number, rest[at + 1..].join(".")))
}

/// Which mods are on, in priority order: the first wins.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Order(pub Vec<(String, bool)>);

impl Order {
    /// Reads `load_order.txt`: a line per mod, `on` or `off` and then the
    /// mod's folder. Lines it can't read are skipped.
    pub fn read(path: &Path) -> Order {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let entries = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .filter_map(|line| {
                let (state, folder) = line.split_once(char::is_whitespace)?;
                let on = match state.to_ascii_lowercase().as_str() {
                    "on" => true,
                    "off" => false,
                    _ => return None,
                };
                Some((folder.trim().to_owned(), on))
            })
            .collect();
        Order(entries)
    }

    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        let mut text = String::from(
            "# The remaster's mods, in priority order (F2 in the game changes this).\n\
             # For each texture, the first mod here that is on and has one is used.\n",
        );
        for (folder, on) in &self.0 {
            text.push_str(&format!("{:<4}{folder}\n", if *on { "on" } else { "off" }));
        }
        std::fs::write(path, text)
    }

    /// `mods` in this order, each with whether it is on. Mods the order
    /// doesn't name yet go first (so a new mod shows at once), on or off as
    /// their `mod.json` says; names whose folder is gone are left out.
    pub fn arrange(&self, mods: Vec<Mod>) -> Vec<(Mod, bool)> {
        let mut known: Vec<(usize, Mod, bool)> = Vec::new();
        let mut new = Vec::new();
        for m in mods {
            match self.0.iter().position(|(folder, _)| *folder == m.folder) {
                Some(at) => known.push((at, m, self.0[at].1)),
                None => {
                    let on = m.info.on_by_default && m.info.native.is_empty() && m.problems.iter().all(|p| !p.starts_with("no mod.json"));
                    new.push((m, on));
                }
            }
        }
        known.sort_by_key(|(at, _, _)| *at);
        new.into_iter().chain(known.into_iter().map(|(_, m, on)| (m, on))).collect()
    }

    /// The order `list` is in.
    pub fn of(list: &[(Mod, bool)]) -> Order {
        Order(list.iter().map(|(m, on)| (m.folder.clone(), *on)).collect())
    }
}

/// The native plugins the player allowed: for each mod's folder, the hash
/// of the plugin file they allowed. A file that has changed since is no
/// longer allowed. Kept in `_settings/native_allowed.txt`, a line a mod:
/// the hash (16 hex digits), then the folder.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Allowed(pub HashMap<String, u64>);

impl Allowed {
    pub fn read(mods: &Path) -> Allowed {
        let text = std::fs::read_to_string(mods.join(SETTINGS_FOLDER).join(ALLOWED_FILE)).unwrap_or_default();
        let entries = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| {
                let (hash, folder) = line.split_once(char::is_whitespace)?;
                Some((folder.trim().to_owned(), u64::from_str_radix(hash, 16).ok()?))
            })
            .collect();
        Allowed(entries)
    }

    pub fn write(&self, mods: &Path) -> std::io::Result<()> {
        let dir = mods.join(SETTINGS_FOLDER);
        std::fs::create_dir_all(&dir)?;
        let mut text = String::from("# Mods whose native code the player allowed (F2 in the game), and the file allowed.\n");
        let mut entries: Vec<_> = self.0.iter().collect();
        entries.sort();
        for (folder, hash) in entries {
            text.push_str(&format!("{hash:016x} {folder}\n"));
        }
        std::fs::write(dir.join(ALLOWED_FILE), text)
    }

    /// Whether `m`'s plugin, as it is now, is allowed: `None` if it has
    /// none.
    pub fn allows(&self, m: &Mod) -> Option<Permission> {
        let native = m.native.as_ref()?;
        Some(match (self.0.get(&m.folder), native_hash(native)) {
            (Some(allowed), Some(now)) if *allowed == now => Permission::Allowed,
            (Some(_), _) => Permission::Changed,
            (None, _) => Permission::NotAllowed,
        })
    }
}

/// Whether a mod's plugin may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Allowed,
    NotAllowed,
    /// Allowed once, but the file has changed since.
    Changed,
}

/// The hash a plugin is allowed by: of the whole file.
pub fn native_hash(path: &Path) -> Option<u64> {
    std::fs::read(path).ok().map(|bytes| xxhash_rust::xxh3::xxh3_64(&bytes))
}

/// The options the player set for the mod in `folder`, as `id = value`
/// lines in `_settings/<folder>.txt`.
pub fn option_values(mods: &Path, folder: &str) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(mods.join(SETTINGS_FOLDER).join(format!("{folder}.txt"))).unwrap_or_default();
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(id, value)| (id.trim().to_owned(), value.trim().to_owned()))
        .collect()
}

pub fn save_option_values(mods: &Path, folder: &str, values: &[(String, String)]) -> std::io::Result<()> {
    let dir = mods.join(SETTINGS_FOLDER);
    std::fs::create_dir_all(&dir)?;
    let mut text = String::from("# This mod's options, as set in the game (F2).\n");
    for (id, value) in values {
        text.push_str(&format!("{id} = {value}\n"));
    }
    std::fs::write(dir.join(format!("{folder}.txt")), text)
}

/// For each of the game's textures, which file stands in for it: the first
/// of the layers that has one. Layers are the mods that are on, in order.
#[derive(Debug, Clone, Default)]
pub struct Resolver {
    layers: Vec<Arc<Textures>>,
}

impl Resolver {
    pub fn new(layers: Vec<Arc<Textures>>) -> Resolver {
        Resolver { layers: layers.into_iter().filter(|layer| !layer.is_empty()).collect() }
    }

    /// The mods that are on in `list`, in its order, then `after` (the
    /// remaster's own textures, which any mod wins over).
    pub fn of(list: &[(Mod, bool)], after: Option<Arc<Textures>>) -> Resolver {
        Resolver::new(list.iter().filter(|(_, on)| *on).map(|(m, _)| m.textures.clone()).chain(after).collect())
    }

    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    /// The file for the texture whose top mip has these hashes (Special K's,
    /// where it has one, and the remaster's).
    pub fn find(&self, crc: Option<u32>, xxh: u64) -> Option<&Arc<Source>> {
        self.layers.iter().find_map(|layer| layer.find(crc, xxh))
    }
}

/// The hashes a texture is found by: (Special K's, the remaster's).
pub fn keys(texture: &Texture) -> (Option<u32>, u64) {
    (special_k::top_hash(texture), na_formats::identify::content_hash(texture.level(0, 0)))
}

/// Reads `source` to stand in for `original`, read the way `original` is
/// (sRGB or not), or says why it can't.
pub fn load(source: &Source, original: &Texture) -> Result<Texture, String> {
    let bytes = std::fs::read(&source.path).map_err(|e| e.to_string())?;
    let mut new = Texture::parse_dds(&bytes).map_err(|e| e.to_string())?;
    if let Some(reason) = unusable(&new) {
        return Err(reason);
    }
    if new.layers != original.layers || new.cube != original.cube {
        return Err("the original is a cube map or an array, which can't be replaced".to_owned());
    }
    new.srgb = original.srgb;
    Ok(new)
}

/// Why `new` can't stand in for any of the game's textures, if it can't.
pub fn unusable(new: &Texture) -> Option<String> {
    if new.layers != 1 || new.cube {
        return Some("cube maps and arrays can't replace textures".to_owned());
    }
    // The game's shaders read four channels; these are the formats with four.
    if !matches!(new.format, Format::Bc1 | Format::Bc2 | Format::Bc3 | Format::Bc7 | Format::Rgba8 | Format::Bgra8) {
        return Some(format!("{:?} isn't a format with four channels (use BC7, BC3, BC1 or RGBA8)", new.format));
    }
    if new.format.block_bytes().is_some() && (new.width % 4 != 0 || new.height % 4 != 0) {
        return Some(format!("{}x{} isn't a multiple of 4, which compressed textures must be", new.width, new.height));
    }
    None
}

/// The remaster's own replacements, `<pack>/textures/<16 hex digits>.dds`,
/// as a layer below every mod.
pub fn pack_textures(pack: &Path) -> Textures {
    let mut textures = Textures::default();
    for entry in std::fs::read_dir(pack.join("textures")).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dds")) {
            textures.add(pack, path);
        }
    }
    textures
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("na_mods_test_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn file_names_give_hashes() {
        assert_eq!(file_hash("A006408A.dds"), Some(Named::Crc(0xa006408a)));
        assert_eq!(file_hash("a006408a_12345678.DDS"), Some(Named::Crc(0xa006408a)));
        assert_eq!(file_hash("2E4CB26E .dds"), Some(Named::Crc(0x2e4cb26e)), "a stray space is forgiven");
        assert_eq!(file_hash("1913148b917c50af.dds"), Some(Named::Xxh(0x1913148b917c50af)));
        assert_eq!(file_hash("937E19F2old.dds"), None);
        assert_eq!(file_hash("A006408A.png"), None);
    }

    #[test]
    fn nexus_download_names() {
        assert_eq!(nexus_name("NieR Automata - Texture Pack V1.03-5-1-03-1627339412"), Some(("NieR Automata - Texture Pack V1.03".into(), 5, "1.03".into())));
        assert_eq!(nexus_name("Some Mod-123-2-0-1700000000"), Some(("Some Mod".into(), 123, "2.0".into())));
        assert_eq!(nexus_name("Example Mod"), None);
        assert_eq!(nexus_name("Mod-12"), None);
    }

    #[test]
    fn mod_json_reads_with_defaults_and_warns_of_unknown_keys() {
        let (info, unknown) = Info::parse(r#"{ "name": "Red 2B", "texture": ["x"] }"#).unwrap();
        assert_eq!(info.textures, ["textures"]);
        assert!(info.on_by_default);
        assert_eq!(unknown, ["unknown key \"texture\" (ignored)"]);
        assert!(Info::parse(r#"{ "name": "" }"#).is_err());
        assert!(Info::parse("[1, 2]").is_err());
        let error = Info::parse("{ \"name\": \"x\",\n }").unwrap_err();
        assert!(error.contains("line 2"), "{error}");
        let (back, _) = Info::parse(&info.to_json()).unwrap();
        assert_eq!(back, info);
    }

    #[test]
    fn a_special_k_pack_is_given_a_mod_json() {
        let mods = folder("sk");
        let pack = mods.join("NieR Automata - Texture Pack V1.03-5-1-03-1627339412");
        put(&pack.join("SK_Res/inject/textures/NieRAutomata.exe/Pack/2B/A006408A.dds"), b"x");
        put(&pack.join("SK_Res/inject/textures/NieRAutomata.exe/Pack/2B/937E19F2old.dds"), b"x");
        put(&mods.join("Loose/readme.txt"), b"x");
        put(&mods.join(DUMP_FOLDER).join("12345678.dds"), b"x");
        let found = scan(&mods);
        assert_eq!(found.iter().map(|m| m.folder.as_str()).collect::<Vec<_>>(), ["Loose", "NieR Automata - Texture Pack V1.03-5-1-03-1627339412"]);
        let sk = &found[1];
        assert!(sk.made_info && sk.problems.is_empty(), "{:?}", sk.problems);
        assert_eq!((sk.info.name.as_str(), sk.info.author.as_str(), sk.info.version.as_str()), ("GPUnity's Texture Pack", "GPUnity", "1.03"));
        assert_eq!(sk.textures.len(), 1);
        assert_eq!(sk.textures.skipped.len(), 1);
        assert!(pack.join(INFO_FILE).is_file());
        assert!(!found[0].problems.is_empty() && found[0].textures.is_empty());
        // Read again, it is the file it wrote.
        let again = Mod::read(&pack);
        assert!(!again.made_info && again.info == sk.info);
        let _ = std::fs::remove_dir_all(&mods);
    }

    #[test]
    fn the_first_mod_that_has_a_texture_wins_it() {
        let mods = folder("order");
        // "Top" covers everything but 2B; "Below" covers 2B and the rest.
        put(&mods.join("Top/mod.json"), br#"{ "name": "Top" }"#);
        put(&mods.join("Top/textures/11111111.dds"), b"top");
        put(&mods.join("Below/mod.json"), br#"{ "name": "Below" }"#);
        put(&mods.join("Below/textures/11111111.dds"), b"below");
        put(&mods.join("Below/textures/2B000000.dds"), b"below");
        put(&mods.join("Off/mod.json"), br#"{ "name": "Off", "on_by_default": false }"#);
        put(&mods.join("Off/textures/33333333.dds"), b"off");
        let order = Order(vec![("Top".into(), true), ("Below".into(), true), ("Gone".into(), true)]);
        let list = order.arrange(scan(&mods));
        let names: Vec<(&str, bool)> = list.iter().map(|(m, on)| (m.folder.as_str(), *on)).collect();
        assert_eq!(names, [("Off", false), ("Top", true), ("Below", true)], "new mods first, gone ones dropped");
        let resolver = Resolver::of(&list, None);
        let from = |crc| resolver.find(Some(crc), 0).map(|s| s.path.parent().unwrap().parent().unwrap().file_name().unwrap().to_string_lossy().into_owned());
        assert_eq!(from(0x11111111).as_deref(), Some("Top"));
        assert_eq!(from(0x2b000000).as_deref(), Some("Below"));
        assert_eq!(from(0x33333333), None, "off");

        let path = mods.join(ORDER_FILE);
        Order::of(&list).write(&path).unwrap();
        assert_eq!(Order::read(&path), Order::of(&list));
        let _ = std::fs::remove_dir_all(&mods);
    }

    #[test]
    fn a_plugin_is_allowed_for_that_file_only() {
        let mods = folder("native");
        put(&mods.join("Code/mod.json"), br#"{ "name": "Code", "native": "plugin.dll", "script": "main.lua" }"#);
        put(&mods.join("Code/plugin.dll"), b"one");
        put(&mods.join("Code/main.lua"), b"remaster.log('hi')");
        put(&mods.join("Missing/mod.json"), br#"{ "name": "Missing", "native": "../x.dll", "script": "gone.lua" }"#);
        let found = scan(&mods);
        let code = &found[0];
        assert!(code.problems.is_empty(), "no textures folder is fine for a mod with code: {:?}", code.problems);
        assert!(code.native.is_some() && code.script.is_some());
        assert_eq!(found[1].problems.len(), 2, "{:?}", found[1].problems);
        let list = Order::default().arrange(scan(&mods));
        assert!(list.iter().all(|(_, on)| !on), "a mod with a plugin starts off");

        let mut allowed = Allowed::read(&mods);
        assert_eq!(allowed.allows(code), Some(Permission::NotAllowed));
        allowed.0.insert("Code".into(), native_hash(code.native.as_ref().unwrap()).unwrap());
        allowed.write(&mods).unwrap();
        let allowed = Allowed::read(&mods);
        assert_eq!(allowed.allows(code), Some(Permission::Allowed));
        put(&mods.join("Code/plugin.dll"), b"two");
        assert_eq!(allowed.allows(code), Some(Permission::Changed));
        assert_eq!(allowed.allows(&found[1]), None);

        save_option_values(&mods, "Code", &[("fog".into(), "thick".into())]).unwrap();
        assert_eq!(option_values(&mods, "Code"), [("fog".to_owned(), "thick".to_owned())]);
        let _ = std::fs::remove_dir_all(&mods);
    }

    #[test]
    fn a_change_anywhere_changes_the_stamp() {
        let mods = folder("stamp");
        put(&mods.join("A/textures/11111111.dds"), b"one");
        let first = stamp(&mods);
        assert_eq!(stamp(&mods), first);
        put(&mods.join("A/textures/22222222.dds"), b"two");
        let second = stamp(&mods);
        assert_ne!(second, first);
        put(&mods.join(DUMP_FOLDER).join("33333333.dds"), b"dump");
        assert_eq!(stamp(&mods), second, "dumps aren't mods");
        let _ = std::fs::remove_dir_all(&mods);
    }
}
