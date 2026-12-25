//! The diagnostics run: what every frame of a walk cost and what went on in
//! it, written down as it happens, for finding out afterwards what made the
//! walk stutter, look wrong or cost what it did.
//!
//! On while `diag.on` is in the dump folder; the file may hold a name for
//! the run (`rt-on`, say). Each run writes into `<dump>/diag/<name>_<time>/`:
//!
//! * `frames.csv`: one row per frame presented. The time since the frame
//!   before is split three ways: the game's work on its render thread (with
//!   ours in its colour pass, which is also given apart), the bridge's at
//!   `Present`, and how long the game's own `Present` held the thread (the
//!   GPU or the screen keeping it waiting). Then what went on in the frame:
//!   models arriving, the lists made over, shadow maps redrawn, ray
//!   structures built, how much was in view, the card's memory, where the
//!   camera was, and which of the settings in force it was drawn with
//!   (`cfg`: `events.log` spells each out).
//! * `gpu.csv`: our GPU time by part, for each frame measured (as many as
//!   the timer keeps up with, about one in three).
//! * `events.log`: everything the bridge logs while the run lasts, with the
//!   run's own lines among it (`diag:`): hitches with their frame's account,
//!   changes of place and of settings, models loaded, leftovers found,
//!   textures smaller than the game's.
//! * `leftovers.csv`: what the game still drew of the lit scene itself in
//!   each frame counted (one in thirty), and where the camera was.
//! * `lod.csv`: every model the camera's list drew, by the levels of detail
//!   it has, those the game asked for and those ours drew, and why the
//!   setting didn't apply where it didn't. Written over every ten seconds.
//! * `textures.csv`: every texture of every model loaded: where ours came
//!   from, its size, and the size the game made it at.
//! * `marks/`: what F9 (or `mark.request` in the dump folder) takes of a
//!   moment, one folder each: see [`MARK_STEPS`].
//!
//! Nothing here costs anything while no run is on but a relaxed load.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static ON: AtomicBool = AtomicBool::new(false);
/// The frame being gathered, counted from the run's start.
static FRAME: AtomicU64 = AtomicU64::new(0);
static RUN: Mutex<Option<Run>> = Mutex::new(None);
/// The run's `events.log`. Apart from [`RUN`]: every log line comes here,
/// and the run logs while it holds its own lock.
static EVENTS: Mutex<Option<File>> = Mutex::new(None);
static NOTES: Mutex<Option<Notes>> = Mutex::new(None);
/// By model and the level-of-detail setting.
static LODS: Mutex<Option<HashMap<(u32, &'static str), LodRow>>> = Mutex::new(None);

/// Frames of the median a hitch is measured against.
const RECENT: usize = 120;
/// How often `lod.csv` is written over, and the file buffers flushed.
const LOD_EVERY: Duration = Duration::from_secs(10);
const FLUSH_EVERY: Duration = Duration::from_secs(1);
/// A frame is a hitch if it took this long and more than this many times
/// the recent median, and this much more than it.
const HITCH_MS: f64 = 25.0;
const HITCH_TIMES: f64 = 1.8;
const HITCH_OVER_MS: f64 = 10.0;

/// What a bookmark (F9) takes, in order: a name for the picture, how the
/// frame is to be drawn for it, and how many frames to let pass first.
/// After them the view is put back as it was, and once it has settled a
/// trace of a frame and a burst of eight are taken.
pub const MARK_STEPS: [(&str, Look, u32); 11] = [
    ("ours", Look::Ours, 0),
    ("leftovers", Look::Who, 2),
    ("lod", Look::Debug("lod"), 2),
    ("texels", Look::Debug("texels"), 2),
    ("shadow", Look::Debug("shadow"), 2),
    ("direct", Look::Debug("direct"), 2),
    ("near", Look::Debug("near"), 2),
    ("gi", Look::Debug("gi"), 2),
    ("mask", Look::Debug("mask"), 2),
    ("albedo", Look::Debug("albedo"), 2),
    ("game", Look::Game, 10),
];
/// What a quick bookmark takes, for a scene that moves too fast for the
/// eleven above (the prologue's flight, 2026-11-04): ours, what the game
/// still draws, and the game's own, within eight frames. Taken by F9 and,
/// while `marks.auto` is in the dump folder, every few seconds by itself.
/// A thorough one also traces the frame after the game's own picture, the
/// game still drawing it all (`game/trace_*`): what the game gives the
/// draws ours takes over, beside ours (the prologue's clouds, 2026-11-04).
pub const QUICK_STEPS: [(&str, Look, u32); 4] = [("ours", Look::Ours, 0), ("leftovers", Look::Who, 1), ("game", Look::Game, 6), ("game_traced", Look::Game, 1)];
/// What a bookmark taken by itself, for a leftover found, takes.
pub const LEFTOVER_STEPS: [(&str, Look, u32); 2] = [("ours", Look::Ours, 0), ("leftovers", Look::Who, 2)];

/// How a bookmark's picture is drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Look {
    /// As it is.
    Ours,
    /// With what the game still draws painted pink.
    Who,
    /// One of the renderer's debug views (`remake.debug`'s names).
    Debug(&'static str),
    /// The game's own picture: the remake view off.
    Game,
}

/// What went on in one frame, as the parts of the bridge say.
#[derive(Default, Clone)]
pub struct Notes {
    /// Our picture was drawn.
    pub drawn: bool,
    /// The game was drawing a world (there was a scene to take).
    pub world: bool,
    pub camera: Option<[f32; 3]>,
    /// CPU time, in milliseconds: drawing our picture in the game's colour
    /// pass and handing it over, all of it; of that making the lists,
    /// posing, recording; then wgpu's submit, the fence's signal, and the
    /// game's device taking up the wait.
    pub ours: f32,
    pub lists: f32,
    pub pose: f32,
    pub record: f32,
    pub submit: f32,
    pub signal: f32,
    pub wait: f32,
    /// Models that finished loading, and how many are still loading.
    pub arrived: u32,
    pub in_flight: u32,
    /// Which lists were made over: 1 the camera's, 2 what moves's shadows,
    /// 4 the scenery's shadows (which drops the cached shadow maps).
    pub rebuilt: u8,
    pub cascades: u32,
    pub shadow_instances: u32,
    pub camera_instances: u32,
    pub placed: u32,
    pub posed: u32,
    pub grass: u32,
    /// A change of level of detail is under way.
    pub fading: bool,
    pub let_go: u32,
    /// Ray structures built so far: bottom levels, and top levels.
    pub blas: Option<u64>,
    pub tlas: Option<u64>,
    /// Cube maps (and the fog's cube) handed to the renderer.
    pub uploads: u32,
    /// The scene reader: the game's draws it looked at, its time in their
    /// hooks, and buffers it read back.
    pub scene_draws: u32,
    pub scene_ms: f32,
    pub read_backs: u32,
    /// The process's share of the card's memory and its budget, and ours.
    pub memory: Option<(u64, u64)>,
    pub ours_mb: Option<u64>,
    /// Anything that makes the frame's time no measure of the game's.
    pub flags: Vec<&'static str>,
}

/// One model's levels of detail, over the camera's lists it was in.
#[derive(Default, Clone)]
pub struct LodRow {
    /// `scenery`, `replacement`, `posed`, `grass`.
    pub kind: &'static str,
    pub lists: u32,
    pub most_places: u32,
    /// The levels the model has, a bit each; bit 7 for batches with none.
    pub levels: u8,
    /// Meshes times placements at each level, as the game asked and as
    /// ours drew.
    pub asked: [u64; 4],
    pub drawn: [u64; 4],
    /// Placements of a model with one level only.
    pub one_level: u64,
    /// Meshes times placements that have one level, in a model with more.
    pub single_meshes: u64,
    /// Meshes times placements drawn finer than the setting allows, for
    /// want of a coarser level.
    pub nothing_coarser: u64,
    /// Batches times placements that have no level at all.
    pub levelless: u64,
    /// Placements drawn at the game's level whatever the setting.
    pub at_games_level: u64,
    /// Posed: frames it was posed in, and meshes kept at the game's level
    /// for want of bones.
    pub posed_frames: u64,
    pub posed_kept: u64,
}

/// One texture of a model as ours has it.
pub struct TexRow {
    pub id: u32,
    pub slots: String,
    /// `own` (the model's pack), a shared bundle's name, or `missing`.
    pub source: String,
    pub replaced: bool,
    pub size: (u32, u32),
    pub mips: u32,
    pub format: String,
}

/// One line of a count of who drew the lit scene.
pub struct LeftoverRow {
    /// `model`, `unknown` (geometry the scene doesn't know: `name` is its
    /// shaders) or `why` (why it doesn't, in `state`).
    pub kind: &'static str,
    pub name: String,
    pub draws: u32,
    pub state: String,
}

struct Run {
    dir: PathBuf,
    name: String,
    started: Instant,
    frames: BufWriter<File>,
    gpu: BufWriter<File>,
    leftovers: BufWriter<File>,
    textures: BufWriter<File>,
    last_return: Option<Instant>,
    recent: VecDeque<f64>,
    /// The last rows, for a bookmark's account of the moment.
    tail: VecDeque<(f64, f64, f64, f64)>,
    world: bool,
    camera: Option<[f32; 3]>,
    blas: Option<u64>,
    tlas: Option<u64>,
    config: (u32, String),
    marks: u32,
    hitches: u32,
    frames_written: u64,
    flushed: Instant,
    lod_written: Instant,
}

fn lock<T>(mutex: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// The frame being gathered.
pub fn frame() -> u64 {
    FRAME.load(Ordering::Relaxed)
}

/// Starts a run, ends one, or leaves things as they are: `wanted` is what
/// `diag.on` in `dump` holds (`None`: there is no such file).
pub fn serve(dump: &Path, wanted: Option<&str>) {
    let wanted = wanted.map(|text| {
        let name: String = text.trim().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).take(40).collect();
        if name.is_empty() { "run".to_owned() } else { name }
    });
    let running = lock(&RUN).as_ref().map(|run| run.name.clone());
    if running == wanted {
        return;
    }
    if running.is_some() {
        stop();
    }
    if let Some(name) = wanted {
        match start(dump, &name) {
            Ok(dir) => log!("diag: run '{name}' started, writing to {}", dir.display()),
            Err(e) => log!("diag: couldn't start a run: {e:#}"),
        }
    }
}

fn start(dump: &Path, name: &str) -> anyhow::Result<PathBuf> {
    let stamp = chrono_like_stamp();
    let dir = dump.join("diag").join(format!("{name}_{stamp}"));
    std::fs::create_dir_all(dir.join("marks"))?;
    let file = |name: &str, header: &str| -> anyhow::Result<BufWriter<File>> {
        let mut file = BufWriter::new(File::create(dir.join(name))?);
        writeln!(file, "{header}")?;
        Ok(file)
    };
    let run = Run {
        frames: file(
            "frames.csv",
            "frame,t,interval_ms,game_ms,ours_ms,lists_ms,pose_ms,record_ms,submit_ms,signal_ms,wait_ms,bridge_ms,held_ms,drawn,world,arrived,in_flight,rebuilt,cascades,shadow_instances,camera_instances,placed,posed,grass,fading,let_go,blas,tlas,uploads,scene_draws,scene_ms,read_backs,memory_mb,budget_mb,ours_mb,x,y,z,cfg,flags",
        )?,
        gpu: file("gpu.csv", "frame,total_ms,ray_world,probes,shadow_maps,bounce_map,depth,sun,bounce_gi,lit,fog,resolve,after")?,
        leftovers: file("leftovers.csv", "t,frame,x,y,z,kind,name,draws,state")?,
        textures: file("textures.csv", "t,model,id,slots,source,replaced,width,height,mips,format,game_width,game_height,largest_width,largest_height,verdict")?,
        dir: dir.clone(),
        name: name.to_owned(),
        started: Instant::now(),
        last_return: None,
        recent: VecDeque::with_capacity(RECENT),
        tail: VecDeque::with_capacity(240),
        world: false,
        camera: None,
        blas: None,
        tlas: None,
        config: (0, String::new()),
        marks: 0,
        hitches: 0,
        frames_written: 0,
        flushed: Instant::now(),
        lod_written: Instant::now(),
    };
    *lock(&EVENTS) = Some(File::create(dir.join("events.log"))?);
    *lock(&LODS) = Some(HashMap::new());
    *lock(&NOTES) = None;
    FRAME.store(0, Ordering::Relaxed);
    *lock(&RUN) = Some(run);
    ON.store(true, Ordering::Relaxed);
    Ok(dir)
}

fn stop() {
    ON.store(false, Ordering::Relaxed);
    let Some(mut run) = lock(&RUN).take() else { return };
    write_lods(&run.dir);
    for file in [&mut run.frames, &mut run.gpu, &mut run.leftovers, &mut run.textures] {
        let _ = file.flush();
    }
    log!(
        "diag: run '{}' ended after {:.0} s and {} frames, {} hitches; written to {}",
        run.name,
        run.started.elapsed().as_secs_f64(),
        run.frames_written,
        run.hitches,
        run.dir.display()
    );
    *lock(&EVENTS) = None;
    *lock(&LODS) = None;
}

/// The local time as `yyyymmdd-hhmmss`, for the run's folder.
fn chrono_like_stamp() -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe { GetLocalTime() };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Every line the bridge logs, while a run is on, goes into its
/// `events.log` too.
pub fn mirror(line: &str) {
    if !on() {
        return;
    }
    if let Some(file) = lock(&EVENTS).as_mut() {
        let _ = writeln!(file, "{line}");
    }
}

/// Adds to what is known of the frame being gathered.
pub fn note(with: impl FnOnce(&mut Notes)) {
    if on() {
        with(lock(&NOTES).get_or_insert_with(Default::default));
    }
}

/// Marks the frame being gathered as no measure of the game's (a capture
/// was taken in it, say).
pub fn flag(what: &'static str) {
    note(|notes| notes.flags.push(what));
}

/// Names the settings in force: a new name, logged in full, whenever they
/// are other than the last.
pub fn config(text: String) {
    if !on() {
        return;
    }
    let mut guard = lock(&RUN);
    let Some(run) = guard.as_mut() else { return };
    if run.config.1 != text {
        run.config = (run.config.0 + 1, text);
        let (id, text) = run.config.clone();
        drop(guard);
        log!("diag: config {id}: {text}");
    }
}

/// Called when the game's `Present` returns: `entered` is when the hook was
/// entered, `handed` when the bridge's work there was done and the game's
/// own `Present` called. Writes the frame's row.
pub fn presented(entered: Instant, handed: Instant) {
    if !on() {
        return;
    }
    let returned = Instant::now();
    let notes = lock(&NOTES).take().unwrap_or_default();
    let mut said = Vec::new();
    if let Some(run) = lock(&RUN).as_mut() {
        run.frame(entered, handed, returned, notes, &mut said);
    }
    for line in said {
        log!("diag: {line}");
    }
}

impl Run {
    fn frame(&mut self, entered: Instant, handed: Instant, returned: Instant, n: Notes, said: &mut Vec<String>) {
        let frame = FRAME.fetch_add(1, Ordering::Relaxed);
        let Some(last) = self.last_return.replace(returned) else { return };
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let (interval, game, bridge, held) = (ms(returned - last), ms(entered.saturating_duration_since(last)), ms(handed - entered), ms(returned - handed));
        let t = self.started.elapsed().as_secs_f64();
        let delta = |now: Option<u64>, then: &mut Option<u64>| -> String {
            let d = match (now, *then) {
                (Some(now), Some(before)) => (now.saturating_sub(before)).to_string(),
                _ => String::new(),
            };
            if now.is_some() {
                *then = now;
            }
            d
        };
        let (blas, tlas) = (delta(n.blas, &mut self.blas), delta(n.tlas, &mut self.tlas));
        let camera = n.camera.unwrap_or([f32::NAN; 3]);
        let (memory, budget) = n.memory.map_or((String::new(), String::new()), |(m, b)| (m.to_string(), b.to_string()));
        let flags = n.flags.join("|");
        let _ = writeln!(
            self.frames,
            "{frame},{t:.3},{interval:.2},{game:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{bridge:.2},{held:.2},{},{},{},{},{},{},{},{},{},{},{},{},{},{blas},{tlas},{},{},{:.2},{},{memory},{budget},{},{:.1},{:.1},{:.1},{},{flags}",
            n.ours,
            n.lists,
            n.pose,
            n.record,
            n.submit,
            n.signal,
            n.wait,
            n.drawn as u8,
            n.world as u8,
            n.arrived,
            n.in_flight,
            n.rebuilt,
            n.cascades,
            n.shadow_instances,
            n.camera_instances,
            n.placed,
            n.posed,
            n.grass,
            n.fading as u8,
            n.let_go,
            n.uploads,
            n.scene_draws,
            n.scene_ms,
            n.read_backs,
            n.ours_mb.map_or(String::new(), |mb| mb.to_string()),
            camera[0],
            camera[1],
            camera[2],
            self.config.0,
        );
        self.frames_written += 1;
        if self.tail.len() == 240 {
            self.tail.pop_front();
        }
        self.tail.push_back((interval, game, n.ours as f64, held));

        // A hitch: against the median of the frames before it that were
        // a measure of the game's.
        let mut sorted: Vec<f64> = self.recent.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let median = sorted.get(sorted.len() / 2).copied().unwrap_or(interval);
        if sorted.len() >= 30 && interval > HITCH_MS && interval > median * HITCH_TIMES && interval > median + HITCH_OVER_MS {
            self.hitches += 1;
            let why = if n.flags.is_empty() { String::new() } else { format!(" (while {})", flags.replace('|', ", ")) };
            said.push(format!(
                "HITCH at frame {frame}: {interval:.1} ms against a median of {median:.1}{why}: {game:.1} ms the game's thread worked (of it ours {:.2}: lists {:.2}, posing {:.2}, recording {:.2}, submit {:.2}, signal {:.2}, wait {:.2}), {bridge:.2} the bridge at Present, {held:.1} held in the game's Present; {}; at ({:.1}, {:.1}, {:.1})",
                n.ours,
                n.lists,
                n.pose,
                n.record,
                n.submit,
                n.signal,
                n.wait,
                account(&n, &blas, &tlas),
                camera[0],
                camera[1],
                camera[2]
            ));
        }
        if n.flags.is_empty() && n.world {
            if self.recent.len() == RECENT {
                self.recent.pop_front();
            }
            self.recent.push_back(interval);
        }

        // Where the game is. (Not known while the view is off: our scene
        // reader isn't listening then.)
        let view_off = n.flags.contains(&"view off");
        if !view_off && n.world != self.world {
            self.world = n.world;
            said.push(if n.world { "the game is drawing a world again".to_owned() } else { "the game stopped drawing a world (a menu, a loading screen, a film, or the window minimized)".to_owned() });
            if !n.world {
                self.recent.clear();
            }
        }
        if let (false, Some(now)) = (view_off, n.camera) {
            if let Some(before) = self.camera {
                let far = ((now[0] - before[0]).powi(2) + (now[1] - before[1]).powi(2) + (now[2] - before[2]).powi(2)).sqrt();
                if far > 40.0 {
                    said.push(format!("the camera jumped {far:.0} m in a frame, to ({:.1}, {:.1}, {:.1}): a load or a cut", now[0], now[1], now[2]));
                    self.recent.clear();
                }
            }
            self.camera = Some(now);
        }

        if self.flushed.elapsed() >= FLUSH_EVERY {
            self.flushed = Instant::now();
            for file in [&mut self.frames, &mut self.gpu, &mut self.leftovers, &mut self.textures] {
                let _ = file.flush();
            }
        }
        if self.lod_written.elapsed() >= LOD_EVERY {
            self.lod_written = Instant::now();
            write_lods(&self.dir);
        }
    }
}

/// What happened in a frame, in words, for a hitch's line.
fn account(n: &Notes, blas: &str, tlas: &str) -> String {
    let mut parts = Vec::new();
    if n.arrived > 0 {
        parts.push(format!("{} models arrived ({} still loading)", n.arrived, n.in_flight));
    } else if n.in_flight > 0 {
        parts.push(format!("{} models loading", n.in_flight));
    }
    let lists: Vec<&str> = [(1, "the camera's"), (2, "what moves's shadows'"), (4, "the scenery's shadows' (the cached shadow maps dropped)")]
        .iter()
        .filter(|(bit, _)| n.rebuilt & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if !lists.is_empty() {
        parts.push(format!("lists made over: {}", lists.join(", ")));
    }
    if n.cascades > 0 {
        parts.push(format!("{} shadow maps redrawn ({} casters)", n.cascades, n.shadow_instances));
    }
    if n.fading {
        parts.push("a change of level of detail under way".to_owned());
    }
    if n.let_go > 0 {
        parts.push(format!("{} models let go", n.let_go));
    }
    for (built, what) in [(blas, "ray bottom levels"), (tlas, "ray top levels")] {
        if !built.is_empty() && built != "0" {
            parts.push(format!("{built} {what} built"));
        }
    }
    if n.uploads > 0 {
        parts.push(format!("{} cube maps handed over", n.uploads));
    }
    parts.push(format!("scene reading {:.2} ms for {} draws, {} buffers read back", n.scene_ms, n.scene_draws, n.read_backs));
    parts.push(format!("{} placements in view, {} instances after culling, {} posed, {} grass patches", n.placed, n.camera_instances, n.posed, n.grass));
    if let Some((memory, budget)) = n.memory {
        parts.push(format!("memory {memory} of {budget} MB"));
    }
    if !n.drawn {
        parts.push("our picture wasn't drawn".to_owned());
    }
    parts.join("; ")
}

/// One measurement of our GPU time: the frame it was of, all of it, and its
/// parts (the world rays are traced in, the light probes, the shadow maps,
/// the map of what bounces the sun, the depth pre-pass, the sun's
/// visibility, the bounced light or global illumination's rays, the lit
/// pass, the fog, the resolve, and what the bridge adds after).
pub fn gpu(frame: u64, total: f64, parts: &[f64]) {
    if !on() {
        return;
    }
    if let Some(run) = lock(&RUN).as_mut() {
        let parts: Vec<String> = parts.iter().map(|ms| format!("{ms:.3}")).collect();
        let _ = writeln!(run.gpu, "{frame},{total:.3},{}", parts.join(","));
    }
}

/// One count of who drew the lit scene, from where the camera was.
pub fn leftovers(rows: &[LeftoverRow]) {
    if !on() || rows.is_empty() {
        return;
    }
    if let Some(run) = lock(&RUN).as_mut() {
        let t = run.started.elapsed().as_secs_f64();
        let at = run.camera.unwrap_or([f32::NAN; 3]);
        let frame = frame();
        for row in rows {
            let _ = writeln!(run.leftovers, "{t:.3},{frame},{:.1},{:.1},{:.1},{},{},{},{}", at[0], at[1], at[2], row.kind, csv(&row.name), row.draws, csv(&row.state));
        }
    }
}

/// Whether the game was drawing a world when last heard of (not a menu, a
/// loading screen or a film).
pub fn world() -> bool {
    lock(&RUN).as_ref().is_some_and(|run| run.world)
}

/// Where the camera was when last heard of.
pub fn camera() -> Option<[f32; 3]> {
    lock(&RUN).as_ref().and_then(|run| run.camera)
}

/// Adds to a model's account of its levels of detail.
pub fn lod(model: u32, setting: &'static str, with: impl FnOnce(&mut LodRow)) {
    if on() {
        if let Some(rows) = lock(&LODS).as_mut() {
            with(rows.entry((model, setting)).or_default());
        }
    }
}

fn write_lods(dir: &Path) {
    let rows: Vec<((u32, &'static str), LodRow)> = match lock(&LODS).as_ref() {
        Some(rows) => rows.iter().map(|(key, row)| (*key, row.clone())).collect(),
        None => return,
    };
    let mut text = String::from(
        "model,setting,kind,lists,most_places,levels,asked0,asked1,asked2,asked3,drawn0,drawn1,drawn2,drawn3,one_level,single_meshes,nothing_coarser,levelless,at_games_level,posed_frames,posed_kept\n",
    );
    let mut rows = rows;
    rows.sort_by(|a, b| crate::scene::model_name(a.0 .0).cmp(crate::scene::model_name(b.0 .0)).then(a.0 .1.cmp(b.0 .1)));
    for ((model, setting), r) in rows {
        let levels: Vec<String> = (0..7).filter(|bit| r.levels & (1 << bit) != 0).map(|bit| bit.to_string()).chain((r.levels & 0x80 != 0).then(|| "none".to_owned())).collect();
        text.push_str(&format!(
            "{},{setting},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
            csv(crate::scene::model_name(model)),
            r.kind,
            r.lists,
            r.most_places,
            levels.join(" "),
            r.asked[0],
            r.asked[1],
            r.asked[2],
            r.asked[3],
            r.drawn[0],
            r.drawn[1],
            r.drawn[2],
            r.drawn[3],
            r.one_level,
            r.single_meshes,
            r.nothing_coarser,
            r.levelless,
            r.at_games_level,
            r.posed_frames,
            r.posed_kept
        ));
    }
    // Off the game's render thread.
    let path = dir.join("lod.csv");
    std::thread::spawn(move || std::fs::write(path, text));
}

/// A model's textures as loaded, each beside the size the game made it at
/// and the largest copy of it in the game's data; logs what looks wrong.
pub fn textures(model: &str, rows: &[TexRow]) {
    if !on() {
        return;
    }
    let mut smaller = Vec::new();
    let mut missing = 0;
    let mut lines = Vec::new();
    for row in rows {
        let game = crate::textures::game_made(row.id);
        let largest = crate::textures::largest_copy(row.id);
        let area = |(w, h): (u32, u32)| w as u64 * h as u64;
        let verdict = if row.source == "missing" {
            missing += 1;
            "missing"
        } else if row.replaced {
            "replaced"
        } else {
            match game {
                Some(game) if area(game) > area(row.size) => {
                    smaller.push(format!("{:08x} ({}) {}x{} where the game's is {}x{}", row.id, row.slots, row.size.0, row.size.1, game.0, game.1));
                    "smaller than the game's"
                }
                Some(game) if area(game) < area(row.size) => "larger than the game's",
                Some(_) => "ok",
                None if largest.is_some_and(|largest| area(largest) > area(row.size)) => "smaller than another copy (the game hasn't made it)",
                None => "the game hasn't made it",
            }
        };
        let size = |s: Option<(u32, u32)>| s.map_or((String::new(), String::new()), |(w, h)| (w.to_string(), h.to_string()));
        let ((gw, gh), (lw, lh)) = (size(game), size(largest));
        lines.push(format!(
            "{},{:08x},{},{},{},{},{},{},{},{gw},{gh},{lw},{lh},{verdict}",
            csv(model),
            row.id,
            csv(&row.slots),
            csv(&row.source),
            row.replaced as u8,
            row.size.0,
            row.size.1,
            row.mips,
            row.format
        ));
    }
    if let Some(run) = lock(&RUN).as_mut() {
        let t = run.started.elapsed().as_secs_f64();
        for line in &lines {
            let _ = writeln!(run.textures, "{t:.3},{line}");
        }
    }
    if !smaller.is_empty() {
        log!("diag: textures: {model} has {} smaller than the game's: {}", smaller.len(), smaller.join(", "));
    }
    if missing > 0 {
        log!("diag: textures: {model} has {missing} textures found nowhere (drawn with a stand-in)");
    }
}

/// Makes the folder for a bookmark, numbered, and logs it.
pub fn mark_dir(label: &str) -> Option<PathBuf> {
    let (dir, number, t) = {
        let mut guard = lock(&RUN);
        let run = guard.as_mut()?;
        run.marks += 1;
        (run.dir.join("marks").join(format!("{:03}_{label}", run.marks)), run.marks, run.started.elapsed().as_secs_f64())
    };
    std::fs::create_dir_all(&dir).ok()?;
    let at = camera().unwrap_or([f32::NAN; 3]);
    log!("diag: MARK {number} ({label}) at {t:.1} s, the camera at ({:.1}, {:.1}, {:.1}): {}", at[0], at[1], at[2], dir.display());
    Some(dir)
}

/// The last few seconds of frames, in words, for a bookmark.
pub fn recent() -> String {
    let guard = lock(&RUN);
    let Some(run) = guard.as_ref() else { return String::new() };
    let n = run.tail.len().max(1) as f64;
    let sum = run.tail.iter().fold((0.0, 0.0, 0.0, 0.0), |a, r| (a.0 + r.0, a.1 + r.1, a.2 + r.2, a.3 + r.3));
    let worst = run.tail.iter().map(|r| r.0).fold(0.0, f64::max);
    format!(
        "the last {} frames: {:.2} ms apart on average ({:.0} a second), the slowest {worst:.1} ms; the game's thread {:.2} ms a frame, of it ours {:.2}; held in Present {:.2}; config {}",
        run.tail.len(),
        sum.0 / n,
        1000.0 * n / sum.0.max(1e-3),
        sum.1 / n,
        sum.2 / n,
        sum.3 / n,
        run.config.0
    )
}

/// A field for a CSV line: quoted if it needs to be.
fn csv(text: &str) -> String {
    if text.contains([',', '"', '\n']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}
