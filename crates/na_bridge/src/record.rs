//! Recordings of the player's input, and their replay: a walk the user
//! made, made again unattended for a diagnostics run ([`crate::diag`]).
//!
//! The game reads its keyboard and mouse once a frame (`GetDeviceState`,
//! which [`crate::input`] detours) and its pads with `XInputGetState`. A
//! recording is what each of those reads returned, in order; a replay hands
//! the game the recording's reads in its place, one for one, so what the
//! game does with them follows frame by frame however fast the frames come.
//! The keyboard's F keys are left out: they are the bridge's.
//!
//! * F8 starts and stops a recording (or `record.request` in the dump
//!   folder starts one and `record.stop` stops it). It goes to
//!   `<dump>/recordings/<time>.txt`, with where the camera was every tenth
//!   of a second and the frames F9 marked.
//! * `replay.request` in the dump folder replays the recording it names
//!   (a path, or a file name in `recordings/`; none: the newest), from the
//!   read numbered after it and up to the next number if given (a walk
//!   recorded from the title screen, replayed from a save loaded by a
//!   script: `walk_1.txt 2046`). With the word `sync` it waits, the game
//!   given no input, until the camera is where the recording had it at
//!   that read (the save's loading done), and starts there: the player
//!   then stands as long as the user's did before moving, and the camera,
//!   which drifts while the player stands, turns as it did. The real
//!   keyboard, mouse and pad are ignored meanwhile, the F9 marks are taken
//!   again where they were, and at the end the log says how far the camera
//!   strayed from the recorded path and `replay.done` is written.
//!
//! A replay starts from wherever the game is: load the save the recording
//! was made from first, and start it before anything moves. The world isn't
//! quite the same each time (what the enemies do, the camera's drift while
//! the player stands), so a long replay strays somewhat: the log says how
//! far.
//!
//! The file is text, a line a read:
//! `k <keys held, as hex scan codes>`, `m <the mouse's state, hex>`,
//! `p <packet> <buttons> <triggers> <sticks>` (pad 0; `p -` for none),
//! `c <keyboard reads so far> <x> <y> <z>`, `b <keyboard reads so far>`.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Mutex;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

const VERSION: &str = "na-input-recording 1";
const VK_F8: i32 = 0x77;

/// 0 neither, 1 recording, 2 replaying: what the input hooks look at.
static MODE: AtomicU8 = AtomicU8::new(0);
static STATE: Mutex<Option<State>> = Mutex::new(None);

enum State {
    Recording(Recording),
    Replaying(Replay),
}

struct Recording {
    path: PathBuf,
    out: BufWriter<File>,
    keyboard_reads: u32,
    frames: u32,
}

#[derive(Default)]
struct Replay {
    name: String,
    keys: Vec<Vec<u8>>,
    mice: Vec<Vec<u8>>,
    pads: Vec<Option<[i32; 8]>>,
    path: Vec<(u32, [f32; 3])>,
    marks: Vec<u32>,
    at: [usize; 3],
    /// How far the camera has been from the recorded path at the same read:
    /// the most, the sum and the count.
    strayed: (f32, f32, u32),
    /// Marks due and not yet taken.
    due: u32,
    /// Where the camera has to be for the replay to begin, and since when
    /// it has been waited for (`sync`).
    waiting: Option<([f32; 3], std::time::Instant)>,
}

/// How near the camera has to come to where the recording had it, metres,
/// and how long that is waited for before the replay starts anyway.
const SYNC_NEAR: f32 = 25.0;
const SYNC_MOST: std::time::Duration = std::time::Duration::from_secs(120);

fn lock() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Scan codes of F1-F10, F11 and F12: the bridge's keys, not the game's.
fn is_function_key(code: usize) -> bool {
    (0x3b..=0x44).contains(&code) || code == 0x57 || code == 0x58
}

/// After the game's keyboard read (`state`, `bytes` long): written down, or
/// replaced by the recording's.
pub unsafe fn keyboard(state: *mut u8, bytes: u32) {
    if MODE.load(Ordering::Relaxed) == 0 || state.is_null() {
        return;
    }
    let data = std::slice::from_raw_parts_mut(state, bytes as usize);
    let mut held = lock();
    match held.as_mut() {
        Some(State::Recording(r)) => {
            let keys: Vec<String> = data.iter().enumerate().filter(|&(code, &b)| b & 0x80 != 0 && !is_function_key(code)).map(|(code, _)| format!("{code:x}")).collect();
            let _ = writeln!(r.out, "k {}", keys.join(" "));
            r.keyboard_reads += 1;
        }
        Some(State::Replaying(p)) => {
            data.fill(0);
            if p.waiting.is_some() {
                return;
            }
            if let Some(keys) = p.keys.get(p.at[0]) {
                for &code in keys {
                    if let Some(b) = data.get_mut(code as usize) {
                        *b = 0x80;
                    }
                }
            }
            p.at[0] += 1;
            if p.marks.contains(&(p.at[0] as u32)) {
                p.due += 1;
            }
        }
        None => {}
    }
}

/// After the game's mouse read: likewise.
pub unsafe fn mouse(state: *mut u8, bytes: u32) {
    if MODE.load(Ordering::Relaxed) == 0 || state.is_null() {
        return;
    }
    let data = std::slice::from_raw_parts_mut(state, bytes as usize);
    let mut held = lock();
    match held.as_mut() {
        Some(State::Recording(r)) => {
            let hex: String = data.iter().map(|b| format!("{b:02x}")).collect();
            let _ = writeln!(r.out, "m {hex}");
        }
        Some(State::Replaying(p)) => {
            data.fill(0);
            if p.waiting.is_some() {
                return;
            }
            if let Some(mouse) = p.mice.get(p.at[1]) {
                let n = mouse.len().min(data.len());
                data[..n].copy_from_slice(&mouse[..n]);
            }
            p.at[1] += 1;
        }
        None => {}
    }
}

/// After the game's read of pad `user` (`XINPUT_STATE` at `state`, the
/// call having returned `result`): what it is to return instead, if
/// anything. Only the first pad is recorded; while replaying the others
/// are unplugged.
pub unsafe fn pad(user: u32, result: u32, state: *mut [u8; 16]) -> Option<u32> {
    const NOT_CONNECTED: u32 = 1167;
    if MODE.load(Ordering::Relaxed) == 0 || state.is_null() {
        return None;
    }
    let mut held = lock();
    match held.as_mut() {
        Some(State::Recording(r)) if user == 0 => {
            if result == 0 {
                let s = &*state;
                let word = |i: usize| u32::from_le_bytes([s[i], s[i + 1], s[i + 2], s[i + 3]]);
                let half = |i: usize| i16::from_le_bytes([s[i], s[i + 1]]);
                let _ = writeln!(r.out, "p {} {} {} {} {} {} {} {}", word(0), u16::from_le_bytes([s[4], s[5]]), s[6], s[7], half(8), half(10), half(12), half(14));
            } else {
                let _ = writeln!(r.out, "p -");
            }
            None
        }
        Some(State::Replaying(p)) => {
            if user != 0 || p.waiting.is_some() {
                return Some(NOT_CONNECTED);
            }
            let recorded = p.pads.get(p.at[2]).copied().flatten();
            p.at[2] += 1;
            let Some(v) = recorded else { return Some(NOT_CONNECTED) };
            let s = &mut *state;
            s[0..4].copy_from_slice(&(v[0] as u32).to_le_bytes());
            s[4..6].copy_from_slice(&(v[1] as u16).to_le_bytes());
            s[6] = v[2] as u8;
            s[7] = v[3] as u8;
            for (k, at) in [8, 10, 12, 14].into_iter().enumerate() {
                s[at..at + 2].copy_from_slice(&(v[4 + k] as i16).to_le_bytes());
            }
            Some(0)
        }
        _ => None,
    }
}

fn start_recording(dump: &Path) {
    let dir = dump.join("recordings");
    let _ = std::fs::create_dir_all(&dir);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let path = dir.join(format!("walk_{stamp}.txt"));
    match File::create(&path) {
        Ok(file) => {
            let mut out = BufWriter::new(file);
            let _ = writeln!(out, "{VERSION}");
            log!("record: recording the input to {}", path.display());
            *lock() = Some(State::Recording(Recording { path, out, keyboard_reads: 0, frames: 0 }));
            MODE.store(1, Ordering::Relaxed);
        }
        Err(e) => log!("record: can't write {}: {e}", path.display()),
    }
}

fn stop(dump: &Path) {
    MODE.store(0, Ordering::Relaxed);
    match lock().take() {
        Some(State::Recording(mut r)) => {
            let _ = r.out.flush();
            log!("record: {} frames of input ({:.0} s) recorded in {}", r.keyboard_reads, r.keyboard_reads as f32 / 60.0, r.path.display());
        }
        Some(State::Replaying(p)) => {
            let mean = if p.strayed.2 > 0 { p.strayed.1 / p.strayed.2 as f32 } else { f32::NAN };
            log!(
                "record: replay of {} done: {} of {} reads, the camera {mean:.1} m from the recorded path on average and {:.1} m at most",
                p.name,
                p.at[0],
                p.keys.len(),
                p.strayed.0
            );
            let _ = std::fs::write(dump.join("replay.done"), format!("{}\n{} {}\n{mean:.2} {:.2}\n", p.name, p.at[0], p.keys.len(), p.strayed.0));
        }
        None => {}
    }
}

fn load(path: &Path) -> anyhow::Result<Replay> {
    let file = BufReader::new(File::open(path)?);
    let mut lines = file.lines();
    anyhow::ensure!(lines.next().transpose()?.as_deref() == Some(VERSION), "not a recording");
    let mut replay = Replay { name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), ..Default::default() };
    for line in lines {
        let line = line?;
        let (kind, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        match kind {
            "k" => replay.keys.push(rest.split_whitespace().filter_map(|c| u8::from_str_radix(c, 16).ok()).collect()),
            "m" => replay.mice.push((0..rest.len() / 2).filter_map(|i| u8::from_str_radix(&rest[i * 2..i * 2 + 2], 16).ok()).collect()),
            "p" => replay.pads.push(if rest == "-" {
                None
            } else {
                let v: Vec<i32> = rest.split_whitespace().filter_map(|n| n.parse().ok()).collect();
                <[i32; 8]>::try_from(v).ok()
            }),
            "c" => {
                let v: Vec<f32> = rest.split_whitespace().filter_map(|n| n.parse().ok()).collect();
                if let [read, x, y, z] = v[..] {
                    replay.path.push((read as u32, [x, y, z]));
                }
            }
            "b" => replay.marks.extend(rest.trim().parse::<u32>().ok()),
            _ => {}
        }
    }
    Ok(replay)
}

fn start_replay(dump: &Path, asked: &str) {
    let numbers: Vec<usize> = asked.split_whitespace().filter_map(|word| word.parse().ok()).collect();
    let sync = asked.split_whitespace().any(|word| word.eq_ignore_ascii_case("sync"));
    let name = asked.split_whitespace().find(|word| word.parse::<usize>().is_err() && !word.eq_ignore_ascii_case("sync")).unwrap_or("");
    let asked = name.trim();
    let path = if asked.is_empty() {
        std::fs::read_dir(dump.join("recordings"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "txt"))
            .max_by_key(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
    } else if Path::new(asked).is_absolute() {
        Some(PathBuf::from(asked))
    } else {
        Some(dump.join("recordings").join(asked))
    };
    let Some(path) = path else {
        log!("record: no recording to replay");
        return;
    };
    match load(&path) {
        Ok(mut replay) => {
            let _ = std::fs::remove_file(dump.join("replay.done"));
            // From read `first`, up to read `last`.
            if let Some(&last) = numbers.get(1) {
                for reads in [&mut replay.keys, &mut replay.mice] {
                    reads.truncate(last);
                }
                replay.pads.truncate(last);
            }
            let first = numbers.first().copied().unwrap_or(0).min(replay.keys.len());
            replay.at = [first, first.min(replay.mice.len()), first.min(replay.pads.len())];
            if sync {
                replay.waiting = replay.path.iter().find(|&&(read, _)| read as usize >= first).map(|&(_, at)| (at, std::time::Instant::now()));
                if let Some((at, _)) = replay.waiting {
                    log!("record: the replay waits for the camera near ({:.1}, {:.1}, {:.1})", at[0], at[1], at[2]);
                }
            }
            log!(
                "record: replaying {} from read {first} ({} frames, {:.0} s, {} marks)",
                path.display(),
                replay.keys.len() - first,
                (replay.keys.len() - first) as f32 / 60.0,
                replay.marks.iter().filter(|&&mark| mark as usize > first).count()
            );
            *lock() = Some(State::Replaying(replay));
            MODE.store(2, Ordering::Relaxed);
        }
        Err(e) => log!("record: can't replay {}: {e:#}", path.display()),
    }
}

/// Once a frame, at `Present`: F8 and the request files, the camera's path,
/// and the end of a replay. `marked`: F9 was pressed this frame. Returns
/// whether a mark of the replay is due now.
pub fn frame(dump: Option<&Path>, focused: bool, marked: bool) -> bool {
    static F8: AtomicBool = AtomicBool::new(false);
    let Some(dump) = dump else { return false };
    let down = focused && unsafe { GetAsyncKeyState(VK_F8) } as u16 & 0x8000 != 0;
    let pressed = down && !F8.swap(down, Ordering::Relaxed);
    if !down {
        F8.store(false, Ordering::Relaxed);
    }
    let take = |name: &str| {
        let file = dump.join(name);
        let text = std::fs::read_to_string(&file).ok();
        if text.is_some() {
            let _ = std::fs::remove_file(&file);
        }
        text
    };
    let mode = MODE.load(Ordering::Relaxed);
    if mode == 0 {
        if pressed || take("record.request").is_some() {
            start_recording(dump);
        } else if let Some(asked) = take("replay.request") {
            start_replay(dump, &asked);
        }
        return false;
    }
    if mode == 1 && (pressed || take("record.stop").is_some()) {
        stop(dump);
        return false;
    }
    let camera = crate::diag::camera();
    let mut held = lock();
    let mut ended = false;
    let mut due = false;
    match held.as_mut() {
        Some(State::Recording(r)) => {
            r.frames += 1;
            if marked {
                let _ = writeln!(r.out, "b {}", r.keyboard_reads);
            }
            if let (Some([x, y, z]), true) = (camera, r.frames % 6 == 0) {
                let _ = writeln!(r.out, "c {} {x:.2} {y:.2} {z:.2}", r.keyboard_reads);
            }
            if r.frames % 60 == 0 {
                let _ = r.out.flush();
            }
        }
        Some(State::Replaying(p)) if p.waiting.is_some() => {
            let (at, since) = p.waiting.expect("matched");
            let near = camera.map(|now| ((now[0] - at[0]).powi(2) + (now[1] - at[1]).powi(2) + (now[2] - at[2]).powi(2)).sqrt()).filter(|d| d.is_finite());
            if near.is_some_and(|d| d < SYNC_NEAR) || since.elapsed() > SYNC_MOST {
                log!("record: the replay starts, the camera {} from where the recording had it, after {:.1} s", near.map_or("nowhere known".to_owned(), |d| format!("{d:.1} m")), since.elapsed().as_secs_f32());
                p.waiting = None;
            }
        }
        Some(State::Replaying(p)) => {
            // The recorded camera at the read the replay is at.
            let read = p.at[0] as u32;
            if let (Some(now), Ok(i)) = (camera, p.path.binary_search_by_key(&read, |&(r, _)| r)) {
                let was = p.path[i].1;
                let d = ((now[0] - was[0]).powi(2) + (now[1] - was[1]).powi(2) + (now[2] - was[2]).powi(2)).sqrt();
                if d.is_finite() {
                    p.strayed = (p.strayed.0.max(d), p.strayed.1 + d, p.strayed.2 + 1);
                }
            }
            if p.due > 0 {
                p.due -= 1;
                due = true;
            }
            ended = p.at[0] >= p.keys.len() || take("replay.stop").is_some();
        }
        None => {}
    }
    drop(held);
    if ended {
        stop(dump);
    }
    due
}
