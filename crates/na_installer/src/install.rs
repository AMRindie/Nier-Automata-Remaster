//! Putting the files in place, and taking them out again.
//!
//! Every file written and every file moved aside is written down in
//! `na_pack/installed.txt` ([`Record`]); uninstalling takes out exactly
//! those and puts back what was moved. What else is in the game's folder is
//! left as it is, the player's settings file too unless they say otherwise.

use crate::game;
use crate::payload::{safe_path, Part, Payload};
use anyhow::{bail, Context, Result};
use na_config::Settings;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// The pack's folder, beside the game's exe: where the bridge looks for it
/// when nothing says otherwise.
pub const PACK: &str = "na_pack";
const RECORD: &str = "na_pack/installed.txt";
/// The uninstaller, beside the game's exe where it can be found.
pub const UNINSTALLER: &str = "NieRAutomata-Remaster-Uninstall.exe";
/// Where another mod's `dinput8.dll` goes: the bridge loads it from there.
const CHAINED: &str = "na_pack/chain/dinput8.dll";
/// Where a `na_bridge.cfg` naming another pack is kept, while ours is used.
const CONFIG: &str = "na_bridge.cfg";
const CONFIG_KEPT: &str = "na_pack/na_bridge.cfg.kept";
/// Windows' Apps list: the remaster's entry.
const APPS_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\NieRAutomataRemaster");

/// What an install put where.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    pub version: String,
    pub parts: Vec<Part>,
    /// Written, from the game's folder.
    pub files: Vec<String>,
    /// Moved aside, from where to where: put back on uninstalling.
    pub moved: Vec<(String, String)>,
}

impl Record {
    pub fn read(game: &Path) -> Option<Record> {
        let text = std::fs::read_to_string(game.join(RECORD)).ok()?;
        let mut record = Record::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim();
            match key.trim() {
                "version" => record.version = value.to_owned(),
                "parts" => record.parts = value.split_whitespace().filter_map(Part::parse).collect(),
                // Never anything outside the game's folder, whatever the
                // file says: these are deleted on uninstalling.
                "file" if safe_path(value) => record.files.push(value.to_owned()),
                "moved" => {
                    if let Some((from, to)) = value.split_once(" -> ").filter(|(from, to)| safe_path(from) && safe_path(to)) {
                        record.moved.push((from.to_owned(), to.to_owned()));
                    }
                }
                _ => {}
            }
        }
        Some(record)
    }

    fn write(&self, game: &Path) -> Result<()> {
        let mut text = format!("# What the NieR:Automata Remaster installer put here; its uninstaller takes out exactly this.\nversion = {}\nparts = {}\n", self.version, self.parts.iter().map(|part| part.name()).collect::<Vec<_>>().join(" "));
        for file in &self.files {
            text += &format!("file = {file}\n");
        }
        for (from, to) in &self.moved {
            text += &format!("moved = {from} -> {to}\n");
        }
        std::fs::write(game.join(RECORD), text).context("writing the install record")
    }
}

/// How far a job has got, for the window to show while it runs.
#[derive(Default)]
pub struct Progress {
    /// Thousandths.
    pub done: AtomicU32,
    pub doing: Mutex<String>,
}

impl Progress {
    fn say(&self, done: f64, doing: &str) {
        self.done.store((done.clamp(0.0, 1.0) * 1000.0) as u32, Ordering::Relaxed);
        *self.doing.lock().unwrap_or_else(|e| e.into_inner()) = doing.to_owned();
    }
}

fn local(path: &str) -> PathBuf {
    path.split('/').collect()
}

/// Whether `game` has the bridge in it with no record of an install: put
/// there by `tools/bridge.ps1`, or by hand.
pub fn unrecorded(game: &Path) -> bool {
    Record::read(game).is_none() && is_ours(&game.join("dinput8.dll"))
}

/// Whether the `dinput8.dll` at `path` is the bridge (its log messages are
/// in its binary; nothing else has them).
fn is_ours(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|bytes| bytes.windows(9).any(|w| w == b"na_bridge"))
}

/// Writes a file whole or not at all.
fn put(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    }
    let partial = path.with_extension("na_partial");
    std::fs::write(&partial, bytes).with_context(|| format!("writing {}", path.display()))?;
    std::fs::rename(&partial, path).with_context(|| format!("putting {} in place", path.display()))
}

/// The settings an install leaves: those already in `game`, or for a first
/// install the defaults (`na_config`'s).
pub fn settings_in(game: &Path) -> Settings {
    Settings::load(&game.join(na_config::FILE_NAME))
}

/// Installs all of `payload` into `game`, over an earlier install if there
/// is one, and saves `settings`. Returns what the player should be told.
pub fn install(game: &Path, payload: &Payload, settings: &Settings, progress: &Progress) -> Result<Vec<String>> {
    if game::running() {
        bail!("NieR:Automata is running: close it, then install.");
    }
    let mut notes = Vec::new();
    let before = Record::read(game);
    let parts: Vec<Part> = Part::ALL.into_iter().filter(|part| *part == Part::Core || payload.entries.iter().any(|entry| entry.part == *part)).collect();
    let mut record = Record { version: payload.version.clone(), parts: parts.clone(), files: Vec::new(), moved: before.as_ref().map(|before| before.moved.clone()).unwrap_or_default() };
    std::fs::create_dir_all(game.join(PACK)).context("making the pack's folder")?;

    // Another mod's dinput8.dll (FAR, for one) is moved where the bridge
    // loads it from, so that both run.
    let dll = game.join("dinput8.dll");
    if dll.is_file() && !is_ours(&dll) {
        let chained = game.join(local(CHAINED));
        std::fs::create_dir_all(chained.parent().unwrap_or(game))?;
        std::fs::rename(&dll, &chained).context("moving the other mod's dinput8.dll aside")?;
        if !record.moved.iter().any(|(from, _)| from == "dinput8.dll") {
            record.moved.push(("dinput8.dll".to_owned(), CHAINED.to_owned()));
        }
        notes.push("Your other dinput8.dll mod was kept and still loads.".to_owned());
    }
    // A na_bridge.cfg naming a pack elsewhere would keep the bridge from
    // this one: it is kept aside, and put back on uninstalling.
    let config = game.join(CONFIG);
    if let Ok(text) = std::fs::read_to_string(&config) {
        let names_pack = |line: &&str| line.split_once('=').is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("pack"));
        if text.lines().any(|line| names_pack(&line)) {
            if !record.moved.iter().any(|(from, _)| from == CONFIG) {
                std::fs::copy(&config, game.join(local(CONFIG_KEPT))).context("keeping na_bridge.cfg")?;
                record.moved.push((CONFIG.to_owned(), CONFIG_KEPT.to_owned()));
            }
            let kept: Vec<&str> = text.lines().filter(|line| !names_pack(line)).collect();
            std::fs::write(&config, kept.join("\n") + "\n").context("rewriting na_bridge.cfg")?;
        }
    }

    let wanted: Vec<_> = payload.entries.iter().filter(|entry| entry.part.wanted(&parts)).collect();
    let total = wanted.iter().map(|entry| entry.size).sum::<u64>().max(1) as f64;
    let mut done = 0u64;
    for entry in wanted {
        progress.say(done as f64 / total, &entry.path);
        put(&game.join(local(&entry.path)), &payload.unpack(entry)?)?;
        record.files.push(entry.path.clone());
        done += entry.size;
    }
    // What an earlier install had that this one doesn't (a part left out).
    for file in before.iter().flat_map(|before| &before.files) {
        if !record.files.contains(file) && file != UNINSTALLER {
            let _ = std::fs::remove_file(game.join(local(file)));
        }
    }
    progress.say(1.0, "the uninstaller");
    put(&game.join(local(UNINSTALLER)), payload.bare_exe())?;
    record.files.push(UNINSTALLER.to_owned());

    settings.save(&game.join(na_config::FILE_NAME)).context("saving the settings")?;
    remove_empty(&game.join(PACK));
    record.write(game)?;
    // (Not from the tests, which mustn't touch this machine's Apps list.)
    if let Err(e) = if cfg!(test) { Ok(()) } else { list_in_apps(game, &record, payload.size_of(&parts)) } {
        notes.push(format!("Not added to the Windows Apps list ({e})."));
    }
    Ok(notes)
}

/// Takes out what the record says was installed, and puts back what was
/// moved aside. The settings file goes too unless `keep_settings`.
pub fn uninstall(game: &Path, keep_settings: bool, progress: &Progress) -> Result<()> {
    if game::running() {
        bail!("NieR:Automata is running: close it, then uninstall.");
    }
    // With no record, what the bridge's own script puts there.
    let record = Record::read(game)
        .or_else(|| unrecorded(game).then(|| Record { files: vec!["dinput8.dll".to_owned(), CONFIG.to_owned()], ..Record::default() }))
        .context("the remaster isn't installed here")?;
    let running_from = std::env::current_exe().ok().and_then(|exe| exe.canonicalize().ok());
    let uninstaller = game.join(local(UNINSTALLER)).canonicalize().ok();
    let count = record.files.len().max(1) as f64;
    for (i, file) in record.files.iter().enumerate() {
        progress.say(i as f64 / count, file);
        if file == UNINSTALLER && running_from.is_some() && running_from == uninstaller {
            continue;
        }
        match std::fs::remove_file(game.join(local(file))) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e).with_context(|| format!("removing {file}")),
            _ => {}
        }
    }
    for (from, to) in record.moved.iter().rev() {
        let (from, to) = (game.join(local(from)), game.join(local(to)));
        if to.is_file() {
            std::fs::rename(&to, &from).with_context(|| format!("putting {} back", from.display()))?;
        }
    }
    let _ = std::fs::remove_file(game.join(local(RECORD)));
    let _ = std::fs::remove_file(game.join("na_bridge.log"));
    if !keep_settings {
        let _ = std::fs::remove_file(game.join(na_config::FILE_NAME));
    }
    remove_empty(&game.join(PACK));
    // The folders of mods earlier installs shipped; the player's mods, and
    // their order, stay.
    for example in ["Example Mod", "High Frame Rate"] {
        remove_empty(&game.join("mods").join(example));
    }
    // The Apps entry only if it is this install's: another copy of the game
    // may have been installed to since.
    let listed = game::registry(HKEY_CURRENT_USER, APPS_KEY, w!("InstallLocation"));
    if !cfg!(test) && listed.is_some_and(|listed| Path::new(&listed) == game) {
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, APPS_KEY);
        }
    }
    // The uninstaller can't delete itself while it runs: it goes once it
    // has closed (`remove_self_later`).
    if running_from.is_some() && running_from == uninstaller {
        *SELF_REMOVAL.lock().unwrap_or_else(|e| e.into_inner()) = uninstaller;
    }
    progress.say(1.0, "");
    Ok(())
}

/// The uninstaller that has just uninstalled: to go when it closes.
static SELF_REMOVAL: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Called as the program ends: if it was the uninstaller and has
/// uninstalled, a moment later it is deleted.
pub fn remove_self_later() {
    if let Some(exe) = SELF_REMOVAL.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let line = format!("/c ping 127.0.0.1 -n 3 >nul & del /f /q \"{}\"", exe.display());
        let _ = std::process::Command::new("cmd").raw_arg(line).creation_flags(CREATE_NO_WINDOW).spawn();
    }
}

/// So that no console flashes up.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Removes the empty folders under `dir`, and `dir` if it ends up empty.
fn remove_empty(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                remove_empty(&entry.path());
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// Lists the remaster in Windows' Apps (for this user, which needs no
/// administrator rights), its uninstaller taking it out.
fn list_in_apps(game: &Path, record: &Record, bytes: u64) -> Result<()> {
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyExW(HKEY_CURRENT_USER, APPS_KEY, None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None) != ERROR_SUCCESS {
            bail!("no key");
        }
        let text = |name: PCWSTR, value: &str| {
            let wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
            RegSetValueExW(key, name, None, REG_SZ, Some(std::slice::from_raw_parts(wide.as_ptr().cast(), wide.len() * 2)))
        };
        let number = |name: PCWSTR, value: u32| RegSetValueExW(key, name, None, REG_DWORD, Some(&value.to_le_bytes()));
        let uninstaller = game.join(local(UNINSTALLER));
        let results = [
            text(w!("DisplayName"), "NieR:Automata Remaster"),
            text(w!("DisplayVersion"), &record.version),
            text(w!("Publisher"), "NieR:Automata Remaster"),
            text(w!("InstallLocation"), &game.display().to_string()),
            text(w!("DisplayIcon"), &game.join(game::EXE).display().to_string()),
            text(w!("UninstallString"), &format!("\"{}\" --uninstall", uninstaller.display())),
            number(w!("NoModify"), 1),
            number(w!("NoRepair"), 1),
            number(w!("EstimatedSize"), (bytes / 1024) as u32),
        ];
        let _ = RegCloseKey(key);
        if results.iter().any(|result| *result != ERROR_SUCCESS) {
            bail!("a value couldn't be written");
        }
    }
    Ok(())
}

/// Runs this program again with administrator rights and `args`; Windows
/// asks the player first. Err if they say no.
pub fn run_as_administrator(args: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    let done = unsafe { ShellExecuteW(None, w!("runas"), &HSTRING::from(exe.as_os_str()), &HSTRING::from(args), PCWSTR::null(), SW_SHOWNORMAL) };
    // Anything above 32 means it started.
    if done.0 as usize <= 32 {
        bail!("administrator rights weren't given");
    }
    Ok(())
}

/// Starts the game through Steam.
pub fn launch_game() {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(format!("steam://rungameid/{}", game::APP_ID)), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload;

    fn installer(files: &[(Part, &str, &[u8])]) -> Payload {
        let mut exe = b"MZ installer".to_vec();
        let files: Vec<(Part, String, Vec<u8>)> = files.iter().map(|(part, path, bytes)| (*part, path.to_string(), bytes.to_vec())).collect();
        payload::write(&mut exe, "0.1.0", &files).unwrap();
        Payload::read(exe).unwrap().unwrap()
    }

    #[test]
    fn an_install_is_taken_out_exactly() {
        let game = std::env::temp_dir().join(format!("na_installer_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&game);
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("NieRAutomata.exe"), b"game").unwrap();
        std::fs::write(game.join("dinput8.dll"), b"another mod").unwrap();
        std::fs::write(game.join("na_bridge.cfg"), "pack = D:\\elsewhere\nao = 1\n").unwrap();
        let payload = installer(&[
            (Part::Core, "dinput8.dll", b"na_bridge"),
            (Part::Core, "na_pack/geometry_hashes.txt", b"hashes"),
            (Part::Trees, "na_pack/flora/bg_bg2043.flora", b"tree"),
            (Part::Bushes, "na_pack/flora/bg_bg2016.flora", b"bush"),
            (Part::Plants, "na_pack/flora/oak_bark.dds", b"bark"),
        ]);
        let progress = Progress::default();
        let settings = settings_in(&game);
        assert_eq!(settings, Settings::default(), "a first install: the defaults");
        install(&game, &payload, &Settings { lod: na_config::Lod::Ultra, ..settings }, &progress).unwrap();
        assert_eq!(std::fs::read(game.join("dinput8.dll")).unwrap(), b"na_bridge");
        assert_eq!(std::fs::read(game.join("na_pack/chain/dinput8.dll")).unwrap(), b"another mod", "the other mod is kept, to be loaded");
        assert!(game.join("na_pack/flora/bg_bg2043.flora").is_file() && game.join("na_pack/flora/bg_bg2016.flora").is_file());
        assert!(!std::fs::read_to_string(game.join("na_bridge.cfg")).unwrap().contains("pack"), "our pack is the one used");
        assert_eq!(settings_in(&game).lod, na_config::Lod::Ultra, "the settings chosen are saved");

        // Again over it: what was moved aside is written down once.
        install(&game, &payload, &settings_in(&game), &progress).unwrap();
        assert_eq!(Record::read(&game).unwrap().moved.len(), 2);

        uninstall(&game, false, &progress).unwrap();
        assert_eq!(std::fs::read(game.join("dinput8.dll")).unwrap(), b"another mod", "the other mod is back where it was");
        assert_eq!(std::fs::read_to_string(game.join("na_bridge.cfg")).unwrap(), "pack = D:\\elsewhere\nao = 1\n");
        assert!(!game.join("na_pack").exists() && !game.join(na_config::FILE_NAME).exists() && !game.join(UNINSTALLER).exists());
        assert!(game.join("NieRAutomata.exe").is_file(), "the game is left alone");
        let _ = std::fs::remove_dir_all(&game);
    }

    #[test]
    fn an_install_without_a_record_is_found_and_taken_out() {
        let game = std::env::temp_dir().join(format!("na_installer_bare_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&game);
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("dinput8.dll"), b"..na_bridge..").unwrap();
        std::fs::write(game.join("na_bridge.cfg"), "pack = D:\\repo\\pack\n").unwrap();
        std::fs::write(game.join(na_config::FILE_NAME), "remake = on\n").unwrap();
        assert!(unrecorded(&game));
        uninstall(&game, true, &Progress::default()).unwrap();
        assert!(!game.join("dinput8.dll").exists() && !game.join("na_bridge.cfg").exists());
        assert!(game.join(na_config::FILE_NAME).exists(), "settings kept when asked");
        assert!(!unrecorded(&game));
        let _ = std::fs::remove_dir_all(&game);
    }

    #[test]
    fn a_record_never_reaches_outside_the_game_s_folder() {
        let game = std::env::temp_dir().join(format!("na_installer_record_{}", std::process::id()));
        std::fs::create_dir_all(game.join("na_pack")).unwrap();
        std::fs::write(game.join(local(RECORD)), "version = 1\nfile = ../../Windows/x.dll\nfile = C:\\x\nfile = na_pack/a\nmoved = a -> ../b\n").unwrap();
        let record = Record::read(&game).unwrap();
        assert_eq!(record.files, ["na_pack/a"]);
        assert!(record.moved.is_empty());
        let _ = std::fs::remove_dir_all(&game);
    }
}
