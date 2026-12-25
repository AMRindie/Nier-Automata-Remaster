//! Finding the game, and telling whether a folder is it.

use std::path::{Path, PathBuf};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

/// NieR:Automata on Steam.
pub const APP_ID: &str = "524220";
pub const EXE: &str = "NieRAutomata.exe";
/// The size of the game's exe the remaster is made against: Steam's, since
/// the update of June 2021. Another means another build, whose shaders and
/// models the bridge's tables may not know.
const BUILT_FOR_SIZE: u64 = 17_837_952;

/// What is wrong with a folder as the game's, and what is doubtful.
#[derive(Default, Debug)]
pub struct Check {
    /// Reasons not to install there.
    pub problems: Vec<String>,
    /// Reasons it may not work, which needn't stop anyone.
    pub warnings: Vec<String>,
}

impl Check {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

pub fn check(dir: &Path) -> Check {
    let mut check = Check::default();
    let exe = dir.join(EXE);
    if !exe.is_file() {
        check.problems.push(format!("{EXE} isn't in this folder."));
        return check;
    }
    let lower = dir.to_string_lossy().to_ascii_lowercase();
    if lower.contains("windowsapps") || lower.contains("xboxgames") {
        check.problems.push("Only the Steam version is supported.".to_owned());
    }
    if !dir.join("data").is_dir() {
        check.problems.push("The game's data folder is missing.".to_owned());
    }
    if std::fs::metadata(&exe).map(|m| m.len()).ok() != Some(BUILT_FOR_SIZE) {
        check.warnings.push("Unknown game version. It may not work.".to_owned());
    }
    check
}

/// The game's folder in or under `picked`: the folder itself, or its Steam
/// library's `steamapps\common\NieRAutomata` if a library was picked.
pub fn resolve(picked: &Path) -> PathBuf {
    [picked.to_owned(), picked.join("steamapps").join("common").join("NieRAutomata"), picked.join("common").join("NieRAutomata"), picked.join("NieRAutomata")]
        .into_iter()
        .find(|dir| dir.join(EXE).is_file())
        .unwrap_or_else(|| picked.to_owned())
}

/// A string value from the registry.
pub(crate) fn registry(root: HKEY, key: PCWSTR, value: PCWSTR) -> Option<String> {
    unsafe {
        let mut bytes = 0u32;
        if RegGetValueW(root, key, value, RRF_RT_REG_SZ, None, None, Some(&mut bytes)) != ERROR_SUCCESS {
            return None;
        }
        let mut text = vec![0u16; (bytes as usize).div_ceil(2)];
        if RegGetValueW(root, key, value, RRF_RT_REG_SZ, None, Some(text.as_mut_ptr().cast()), Some(&mut bytes)) != ERROR_SUCCESS {
            return None;
        }
        let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
        Some(String::from_utf16_lossy(&text[..end]))
    }
}

/// Where Steam is, by what it wrote in the registry.
fn steam_dirs() -> Vec<PathBuf> {
    [
        registry(HKEY_CURRENT_USER, w!("Software\\Valve\\Steam"), w!("SteamPath")),
        registry(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\WOW6432Node\\Valve\\Steam"), w!("InstallPath")),
        registry(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\Valve\\Steam"), w!("InstallPath")),
    ]
    .into_iter()
    .flatten()
    .map(|path| PathBuf::from(path.replace('/', "\\")))
    .collect()
}

/// The quoted strings on a line of one of Steam's `.vdf` or `.acf` files,
/// unescaped.
fn quoted(line: &str) -> Vec<String> {
    line.split('"').skip(1).step_by(2).map(|text| text.replace("\\\\", "\\")).collect()
}

/// Steam's libraries: Steam's own folder and those its
/// `libraryfolders.vdf` lists.
fn libraries(steam: &Path) -> Vec<PathBuf> {
    let mut found = vec![steam.to_owned()];
    let listed = std::fs::read_to_string(steam.join("steamapps").join("libraryfolders.vdf")).unwrap_or_default();
    for line in listed.lines() {
        if let [key, value] = quoted(line).as_slice() {
            if key.eq_ignore_ascii_case("path") {
                found.push(PathBuf::from(value));
            }
        }
    }
    found
}

/// Where the game is in a Steam library, by its manifest there (which names
/// its folder), if it is installed in that library.
fn in_library(library: &Path) -> Option<PathBuf> {
    let apps = library.join("steamapps");
    let manifest = std::fs::read_to_string(apps.join(format!("appmanifest_{APP_ID}.acf"))).ok()?;
    let folder = manifest.lines().map(quoted).find_map(|words| match words.as_slice() {
        [key, value] if key.eq_ignore_ascii_case("installdir") => Some(value.clone()),
        _ => None,
    })?;
    Some(apps.join("common").join(folder))
}

/// The game's folder, if it can be found: by Steam's records, then beside
/// this program, then in the usual places on each drive.
pub fn find() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = steam_dirs().iter().flat_map(|steam| libraries(steam)).filter_map(|library| in_library(&library)).collect();
    if let Some(here) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_owned)) {
        candidates.extend(here.parent().map(Path::to_owned));
        candidates.push(here);
    }
    for drive in b'C'..=b'Z' {
        let root = PathBuf::from(format!("{}:\\", drive as char));
        if !root.exists() {
            continue;
        }
        for under in ["SteamLibrary", "Program Files (x86)\\Steam", "Program Files\\Steam", "Steam", "Games\\Steam", "Games\\SteamLibrary"] {
            candidates.push(root.join(under).join("steamapps").join("common").join("NieRAutomata"));
        }
    }
    candidates.into_iter().find(|dir| dir.join(EXE).is_file())
}

/// Whether the game is running.
pub fn running() -> bool {
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more && !found {
            let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            found = String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case(EXE);
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        found
    }
}

/// Whether this program may write in `dir` as it is running (a game under
/// Program Files wants administrator rights).
pub fn writable(dir: &Path) -> bool {
    let probe = dir.join(".na_installer_probe");
    let wrote = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    wrote
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_s_files_are_read() {
        assert_eq!(quoted("\t\t\"path\"\t\t\"D:\\\\SteamLibrary\""), ["path", "D:\\SteamLibrary"]);
        assert_eq!(quoted("\t\"installdir\"\t\t\"NieRAutomata\""), ["installdir", "NieRAutomata"]);
        assert!(quoted("{").is_empty());
    }

    #[test]
    fn a_folder_without_the_game_is_refused() {
        let check = check(&std::env::temp_dir().join("no game here"));
        assert!(!check.ok());
    }
}
