//! A memory scanner, to find the game's own numbers (its world's time, its
//! camera) as Cheat Engine would, from outside: lines in `scan.request` in
//! the dump folder are commands, answered in `scan.log` there, each answer
//! ending in a line `== <n> ==` (`tools/scan.ps1` writes one and waits).
//!
//! Commands (`<kind>` is `u8`, `u32`, `f32` or `vec`, three f32s):
//! * `scope image|all` — what `new` looks through: the exe's own writable
//!   sections (the default, its globals) or all writable memory.
//! * `new <kind> <value..> [tol]`, `new camera [tol]` — the places holding
//!   that now (`camera`: the camera's position, as the game's view says).
//! * `is <value..> [tol]`, `is camera [tol]` — keeps those holding it now.
//! * `changed`, `same`, `up`, `down` — keeps those that did so since the
//!   last command looked.
//! * `list [n]` — the places kept, with their values.
//! * `read <addr> <kind> [count]`, `write <addr> <kind> <value..>`.
//! * `hold <addr> <kind> <value..>` — written again every frame, until
//!   `free <addr>` or `free all`.
//! * `camera` — where the camera is and where it looks.
//! * `bodies` — the posed bodies of the last frame (characters, enemies),
//!   nearest the camera first; `new body <i> [tol]` looks for where one is.
//! * `watch <addr> [1|2|4|8] [w|rw]` — a hardware breakpoint on every game
//!   thread (watch.rs); `watched` says which code touched it, with the
//!   registers of its first touch; `unwatch` takes it off.
//!
//! Addresses are `0x…` or `exe+0x…`. Reads and writes go through
//! `ReadProcessMemory`/`WriteProcessMemory`, so a place gone is an answer,
//! not a crash.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, MEM_IMAGE, MEM_PRIVATE, PAGE_EXECUTE_READWRITE, PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE, PAGE_WRITECOPY};
use windows::Win32::System::Threading::GetCurrentProcess;

/// At most this many places are kept by a `new`.
const MOST: usize = 20_000_000;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    U8,
    U32,
    F32,
    Vec,
}

impl Kind {
    fn parse(word: &str) -> Option<Kind> {
        Some(match word {
            "u8" | "byte" => Kind::U8,
            "u32" | "int" => Kind::U32,
            "f32" | "float" => Kind::F32,
            "vec" | "vec3" => Kind::Vec,
            _ => return None,
        })
    }

    fn size(self) -> usize {
        match self {
            Kind::U8 => 1,
            Kind::U32 | Kind::F32 => 4,
            Kind::Vec => 12,
        }
    }

    /// The step `new` walks memory by.
    fn align(self) -> usize {
        if self == Kind::U8 { 1 } else { 4 }
    }

    fn values(self, bytes: &[u8]) -> [f64; 3] {
        let f = |i: usize| f32::from_le_bytes(bytes[i..i + 4].try_into().unwrap()) as f64;
        match self {
            Kind::U8 => [bytes[0] as f64, 0.0, 0.0],
            Kind::U32 => [u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as f64, 0.0, 0.0],
            Kind::F32 => [f(0), 0.0, 0.0],
            Kind::Vec => [f(0), f(4), f(8)],
        }
    }

    fn count(self) -> usize {
        if self == Kind::Vec { 3 } else { 1 }
    }

    fn bytes(self, values: &[f64]) -> Vec<u8> {
        match self {
            Kind::U8 => vec![values[0] as u8],
            Kind::U32 => (values[0] as u32).to_le_bytes().to_vec(),
            Kind::F32 => (values[0] as f32).to_le_bytes().to_vec(),
            Kind::Vec => values.iter().take(3).flat_map(|v| (*v as f32).to_le_bytes()).collect(),
        }
    }

    fn show(self, bytes: &[u8]) -> String {
        let v = self.values(bytes);
        match self {
            Kind::U8 | Kind::U32 => format!("{}", v[0]),
            Kind::F32 => format!("{:.6}", v[0]),
            Kind::Vec => format!("{:.4} {:.4} {:.4}", v[0], v[1], v[2]),
        }
    }
}

struct Hold {
    at: usize,
    bytes: Vec<u8>,
}

static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());
/// The camera, as the last frame's view had it: position, then forward.
static CAMERA: Mutex<Option<([f32; 3], [f32; 3])>> = Mutex::new(None);
/// The posed bodies of the last frame: model and where.
static BODIES: Mutex<Vec<(u32, [f32; 3])>> = Mutex::new(Vec::new());
static COMMANDS: OnceLock<Mutex<Sender<(String, PathBuf)>>> = OnceLock::new();

/// The camera of the frame being drawn, from its `inverse_view` (read as
/// remake.rs `frame_params` reads it).
pub fn seen_camera(inverse_view: &[f32; 16]) {
    let to_world = glam::Mat4::from_cols_array(inverse_view).transpose();
    let at = to_world.w_axis.truncate();
    let ahead = -to_world.z_axis.truncate().normalize_or_zero();
    if let Ok(mut camera) = CAMERA.try_lock() {
        *camera = Some((at.to_array(), ahead.to_array()));
    }
}

/// The posed bodies of the frame being drawn (remake.rs `bodies`).
pub fn seen_bodies(bodies: impl Iterator<Item = (u32, [f32; 3])>) {
    if let Ok(mut seen) = BODIES.try_lock() {
        seen.clear();
        seen.extend(bodies);
    }
}

/// The bodies, nearest the camera first.
fn bodies_by_distance() -> Vec<(u32, [f32; 3], f32)> {
    let eye = CAMERA.lock().unwrap().map(|c| glam::Vec3::from(c.0)).unwrap_or_default();
    let mut list: Vec<_> = BODIES.lock().unwrap().iter().map(|(model, at)| (*model, *at, glam::Vec3::from(*at).distance(eye))).collect();
    list.sort_by(|a, b| a.2.total_cmp(&b.2));
    list
}

/// Every frame, on the game's thread: what is held is written again.
pub fn each_frame() {
    let Ok(holds) = HOLDS.try_lock() else { return };
    for hold in holds.iter() {
        let _ = write_at(hold.at, &hold.bytes);
    }
}

/// From `serve_requests`: takes `scan.request` in `dir`, if there is one.
pub fn serve(dir: &Path) {
    let request = dir.join("scan.request");
    let Ok(text) = std::fs::read_to_string(&request) else { return };
    let _ = std::fs::remove_file(&request);
    let sender = COMMANDS.get_or_init(|| {
        let (send, take) = channel::<(String, PathBuf)>();
        let _ = std::thread::Builder::new().name("na-scan".into()).spawn(move || {
            let mut scanner = Scanner::default();
            while let Ok((text, log)) = take.recv() {
                let mut out = String::new();
                let mut label = String::new();
                for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
                    if let Some(rest) = line.strip_prefix("#") {
                        label = rest.trim().to_string();
                        continue;
                    }
                    let _ = writeln!(out, "> {line}");
                    let started = std::time::Instant::now();
                    match scanner.run(line) {
                        Ok(answer) => out.push_str(&answer),
                        Err(error) => {
                            let _ = writeln!(out, "error: {error}");
                        }
                    }
                    let _ = writeln!(out, "  ({} ms)", started.elapsed().as_millis());
                }
                let _ = writeln!(out, "== {label} ==");
                use std::io::Write as _;
                if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&log) {
                    let _ = file.write_all(out.as_bytes());
                }
            }
        });
        Mutex::new(send)
    });
    if let Ok(sender) = sender.lock() {
        let _ = sender.send((text, dir.join("scan.log")));
    }
}

/// For the watch's handler: reads without allocating.
pub fn read_into(at: usize, into: &mut [u8]) -> bool {
    read_at(at, into)
}

fn read_at(at: usize, into: &mut [u8]) -> bool {
    let mut got = 0usize;
    unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const _, into.as_mut_ptr() as *mut _, into.len(), Some(&mut got)).is_ok() && got == into.len() }
}

fn write_at(at: usize, bytes: &[u8]) -> bool {
    let mut put = 0usize;
    unsafe { WriteProcessMemory(GetCurrentProcess(), at as *const _, bytes.as_ptr() as *const _, bytes.len(), Some(&mut put)).is_ok() && put == bytes.len() }
}

fn image_base() -> usize {
    unsafe { GetModuleHandleW(None).map(|module| module.0 as usize).unwrap_or(0) }
}

/// Our own DLL's image, never looked through.
fn our_base() -> usize {
    let mut info = MEMORY_BASIC_INFORMATION::default();
    unsafe { VirtualQuery(Some(our_base as *const _), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) };
    info.AllocationBase as usize
}

/// The writable, committed regions to look through.
fn regions(all: bool) -> Vec<(usize, usize)> {
    let (exe, ours) = (image_base(), our_base());
    let writable = PAGE_READWRITE.0 | PAGE_WRITECOPY.0 | PAGE_EXECUTE_READWRITE.0;
    let mut found = Vec::new();
    let mut at = if all { 0x10000usize } else { exe };
    while at < 0x7FFF_FFFF_0000 {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        if unsafe { VirtualQuery(Some(at as *const _), &mut info, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) } == 0 {
            break;
        }
        let (start, size, base) = (info.BaseAddress as usize, info.RegionSize, info.AllocationBase as usize);
        if !all && base != exe {
            break;
        }
        let usable = info.State == MEM_COMMIT && info.Protect.0 & writable != 0 && info.Protect.0 & (PAGE_GUARD.0 | PAGE_NOACCESS.0) == 0;
        let whose = if info.Type == MEM_IMAGE { base == exe } else { info.Type == MEM_PRIVATE };
        if usable && whose && base != ours {
            found.push((start, size));
        }
        at = start + size.max(0x1000);
    }
    found
}

fn address(word: &str) -> Result<usize, String> {
    let hex = |s: &str| usize::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16).map_err(|_| format!("not an address: {word}"));
    match word.strip_prefix("exe+") {
        Some(rest) => Ok(image_base() + hex(rest)?),
        None => hex(word),
    }
}

fn name(at: usize) -> String {
    let exe = image_base();
    if at >= exe && at - exe < 0x1000_0000 {
        format!("exe+0x{:X}", at - exe)
    } else {
        format!("0x{at:X}")
    }
}

#[derive(Default)]
struct Scanner {
    all: bool,
    kind: Option<Kind>,
    places: Vec<usize>,
    last: Vec<u8>,
}

impl Scanner {
    fn run(&mut self, line: &str) -> Result<String, String> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let number = |word: &str| word.parse::<f64>().map_err(|_| format!("not a number: {word}"));
        let mut out = String::new();
        match words[0] {
            "scope" => {
                self.all = words.get(1) == Some(&"all");
                let regions = regions(self.all);
                let bytes: usize = regions.iter().map(|r| r.1).sum();
                let _ = writeln!(out, "  {} regions, {} MB", regions.len(), bytes >> 20);
            }
            "camera" => match *CAMERA.lock().unwrap() {
                Some((at, ahead)) => {
                    let _ = writeln!(out, "  at {:.4} {:.4} {:.4}  ahead {:.4} {:.4} {:.4}", at[0], at[1], at[2], ahead[0], ahead[1], ahead[2]);
                }
                None => out.push_str("  no camera seen yet\n"),
            },
            "bodies" => {
                for (i, (model, at, distance)) in bodies_by_distance().iter().enumerate() {
                    let _ = writeln!(out, "  {i}: {}  root at {:.4} {:.4} {:.4}  ({distance:.1} m)", crate::scene::model_name(*model), at[0], at[1], at[2]);
                }
            }
            "watch" => {
                let at = address(words.get(1).ok_or("watch <addr> [1|2|4|8] [w|rw]")?)?;
                let len = words.get(2).and_then(|w| w.parse().ok()).unwrap_or(4usize);
                let writes = words.get(3) != Some(&"rw");
                let threads = crate::watch::set(at, len, writes)?;
                let _ = writeln!(out, "  watching {} ({len} bytes, {}) on {threads} threads", name(at), if writes { "writes" } else { "reads and writes" });
            }
            "unwatch" => {
                let threads = crate::watch::set(0, 1, true)?;
                let _ = writeln!(out, "  off on {threads} threads");
            }
            "watched" => {
                let (hits, missed) = crate::watch::hits();
                let _ = writeln!(out, "  watching {}; {} places{}", name(crate::watch::watched()), hits.len(), if missed > 0 { format!(", {missed} hits with no room") } else { String::new() });
                for (rip, count, regs, frames) in hits {
                    let _ = writeln!(out, "  after {}  x{count}", name(rip as usize));
                    let mut line = String::from("   ");
                    for (r, v) in regs.iter().enumerate() {
                        if r < 16 {
                            let _ = write!(line, " {}={:X}", crate::watch::REG_NAMES[r], v);
                        } else {
                            let _ = write!(line, " {}={:.5}", crate::watch::REG_NAMES[r], f32::from_bits(*v as u32));
                        }
                        if r == 7 || r == 15 {
                            let _ = writeln!(out, "{line}");
                            line = String::from("   ");
                        }
                    }
                    let _ = writeln!(out, "{line}");
                    let callers: Vec<String> = frames.iter().take_while(|f| **f != 0).map(|f| name(*f as usize)).collect();
                    let _ = writeln!(out, "    called from {}", callers.join(" < "));
                }
            }
            "new" => {
                let (kind, want, tol) = self.wanted(&words[1..], true)?;
                self.fresh(kind, &want, tol);
                let _ = writeln!(out, "  {} places", self.places.len());
                if self.places.len() >= MOST {
                    out.push_str("  (cut short)\n");
                }
            }
            "is" => {
                let kind = self.kind.ok_or("no scan yet")?;
                let (_, want, tol) = self.wanted(&words[1..], false)?;
                self.keep(|now, _| close(kind, now, &want, tol));
                let _ = writeln!(out, "  {} places", self.places.len());
            }
            "changed" | "same" | "up" | "down" => {
                let kind = self.kind.ok_or("no scan yet")?;
                let how = words[0];
                self.keep(|now, then| {
                    let (a, b) = (kind.values(now), kind.values(then));
                    match how {
                        "changed" => now != then,
                        "same" => now == then,
                        "up" => a[0] > b[0],
                        _ => a[0] < b[0],
                    }
                });
                let _ = writeln!(out, "  {} places", self.places.len());
            }
            "list" => {
                let kind = self.kind.ok_or("no scan yet")?;
                let most = words.get(1).and_then(|w| w.parse().ok()).unwrap_or(40usize);
                let size = kind.size();
                for &at in self.places.iter().take(most) {
                    let mut now = vec![0u8; size];
                    let shown = if read_at(at, &mut now) { kind.show(&now) } else { "gone".into() };
                    let _ = writeln!(out, "  {}  {}", name(at), shown);
                }
                if self.places.len() > most {
                    let _ = writeln!(out, "  … {} more", self.places.len() - most);
                }
            }
            "read" => {
                let at = address(words.get(1).ok_or("read <addr> <kind> [count]")?)?;
                let kind = Kind::parse(words.get(2).copied().unwrap_or("f32")).ok_or("kind: u8, u32, f32 or vec")?;
                let count = words.get(3).and_then(|w| w.parse().ok()).unwrap_or(1usize).min(256);
                for i in 0..count {
                    let place = at + i * kind.size();
                    let mut now = vec![0u8; kind.size()];
                    let shown = if read_at(place, &mut now) { kind.show(&now) } else { "gone".into() };
                    let _ = writeln!(out, "  {}  {}", name(place), shown);
                }
            }
            "write" | "hold" => {
                let at = address(words.get(1).ok_or("write <addr> <kind> <value..>")?)?;
                let kind = Kind::parse(words.get(2).copied().unwrap_or("")).ok_or("kind: u8, u32, f32 or vec")?;
                let values = words.get(3..3 + kind.count()).ok_or("too few values")?.iter().map(|w| number(w)).collect::<Result<Vec<_>, _>>()?;
                let bytes = kind.bytes(&values);
                if !write_at(at, &bytes) {
                    return Err(format!("could not write {}", name(at)));
                }
                if words[0] == "hold" {
                    let mut holds = HOLDS.lock().unwrap();
                    holds.retain(|hold| hold.at != at);
                    holds.push(Hold { at, bytes });
                }
                let _ = writeln!(out, "  {} {}", if words[0] == "hold" { "holding" } else { "wrote" }, name(at));
            }
            "free" => {
                let mut holds = HOLDS.lock().unwrap();
                match words.get(1) {
                    Some(&"all") | None => holds.clear(),
                    Some(word) => {
                        let at = address(word)?;
                        holds.retain(|hold| hold.at != at);
                    }
                }
                let _ = writeln!(out, "  {} held", holds.len());
            }
            "reset" => {
                *self = Scanner { all: self.all, ..Scanner::default() };
            }
            other => return Err(format!("unknown command {other}")),
        }
        Ok(out)
    }

    /// The kind and values a `new` or `is` asks for, and the tolerance.
    fn wanted(&self, words: &[&str], new: bool) -> Result<(Kind, Vec<f64>, f64), String> {
        let number = |word: &str| word.parse::<f64>().map_err(|_| format!("not a number: {word}"));
        if words.first() == Some(&"body") {
            let i: usize = words.get(1).and_then(|w| w.parse().ok()).ok_or("body <i> [tol]")?;
            let (_, at, _) = *bodies_by_distance().get(i).ok_or("no such body")?;
            let tol = words.get(2).map(|w| number(w)).transpose()?.unwrap_or(0.05);
            return Ok((Kind::Vec, at.iter().map(|v| *v as f64).collect(), tol));
        }
        if words.first() == Some(&"camera") {
            let (at, _) = CAMERA.lock().unwrap().ok_or("no camera seen yet")?;
            let tol = words.get(1).map(|w| number(w)).transpose()?.unwrap_or(0.01);
            return Ok((Kind::Vec, at.iter().map(|v| *v as f64).collect(), tol));
        }
        let (kind, rest) = if new {
            (Kind::parse(words.first().copied().unwrap_or("")).ok_or("new <kind> <value..> [tol]")?, &words[1..])
        } else {
            (self.kind.ok_or("no scan yet")?, words)
        };
        let n = kind.count();
        let want = rest.get(..n).ok_or("too few values")?.iter().map(|w| number(w)).collect::<Result<Vec<_>, _>>()?;
        let tol = rest.get(n).map(|w| number(w)).transpose()?.unwrap_or(if matches!(kind, Kind::F32 | Kind::Vec) { 1e-4 } else { 0.0 });
        Ok((kind, want, tol))
    }

    fn fresh(&mut self, kind: Kind, want: &[f64], tol: f64) {
        self.kind = Some(kind);
        self.places.clear();
        self.last.clear();
        let (size, step) = (kind.size(), kind.align());
        let mut chunk = vec![0u8; 1 << 20];
        'regions: for (start, length) in regions(self.all) {
            let mut at = start;
            while at < start + length {
                let n = (start + length - at).min(chunk.len());
                if read_at(at, &mut chunk[..n]) {
                    let mut i = 0;
                    while i + size <= n {
                        let bytes = &chunk[i..i + size];
                        if close(kind, bytes, want, tol) {
                            self.places.push(at + i);
                            self.last.extend_from_slice(bytes);
                            if self.places.len() >= MOST {
                                break 'regions;
                            }
                        }
                        i += step;
                    }
                }
                // (A value across two chunks is missed: rare enough.)
                at += n;
            }
        }
    }

    /// Keeps the places for which `keep(now, then)` holds, and notes their
    /// values now.
    fn keep(&mut self, keep: impl Fn(&[u8], &[u8]) -> bool) {
        let Some(kind) = self.kind else { return };
        let size = kind.size();
        let mut now = vec![0u8; size];
        let (mut places, mut last) = (Vec::new(), Vec::new());
        for (i, &at) in self.places.iter().enumerate() {
            if read_at(at, &mut now) && keep(&now, &self.last[i * size..(i + 1) * size]) {
                places.push(at);
                last.extend_from_slice(&now);
            }
        }
        (self.places, self.last) = (places, last);
    }
}

fn close(kind: Kind, bytes: &[u8], want: &[f64], tol: f64) -> bool {
    let v = kind.values(bytes);
    (0..kind.count()).all(|i| v[i].is_finite() && (v[i] - want[i]).abs() <= tol)
}
