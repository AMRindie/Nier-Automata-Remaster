//! `na_viewer` — look at NieR:Automata models and world tiles through na_render.
//!
//! ```text
//! na_viewer [options] <model or tile>...
//!
//!   <model>           bundle path, unique bare name, or glob: pl0000, em/em1000, wd1/g111*
//!   --radius N        also load world tiles within N grid steps of the listed ones
//!   --grid X,Z,S      tile grid: x per column, z per row, odd-column z shift
//!                     (default 150,173.2,-86.6: the measured hex grid)
//!   --no-props        skip the tiles' layout props
//!   --only a,b        keep only models whose path contains one of these
//!   --hide a,b        hide meshes whose names contain any of these
//!   --yaw D --pitch D --zoom F --focus H     framing (degrees; zoom scales distance;
//!                                            focus aims at a height fraction of the bounds)
//!   --target X,Y,Z --distance D              explicit camera instead of framing
//!   --sun AZ,EL       sun azimuth and elevation in degrees (default 48,53)
//!   --lamp X,Y,Z,REACH,R,G,B   a point lamp of the place (may be given more than once)
//!   --debug albedo|normal|mask|shadow|layers|sway|gi|baked|cascades|texels
//!   --grass F         grow the grass patches as blades, this share of their roots
//!   --grass-kind K    lush, dark, dry, windswept, original or varied;
//!                     --grass-tall F (how many, 0 to 2)
//!   --screenshot out.png [--size WxH]        render offscreen and exit
//!   --frames N --orbit D   with --screenshot: N frames first, the camera turning D
//!                     degrees each (ending at --yaw): what lags behind shows
//!   --tick S          with --frames: the clock goes on S seconds a frame (as
//!                     1/60 in the game), so that what sways moves between frames
//!   --settle S        with --screenshot: S seconds more of the last frame, for
//!                     the streamed textures to settle on what it reads
//!   --whole-textures  every streamed texture whole on the GPU (to compare)
//!   --bench N         with --screenshot: render N frames first and report the
//!                     average frame time (CPU submit to GPU done)
//!   --one-pass        with --screenshot: no depth pre-pass, everything drawn is
//!                     lit (for comparing what the pre-pass costs and saves)
//!   --hard-shadows    the maps' shadows unfiltered (the setting's "Shadow filtering" off)
//!   --no-taa          with --screenshot: no temporal anti-aliasing
//!   --smoothing S     with --screenshot: off, taa, dlss, dlaa, dlss-rr, dlaa-rr,
//!                     fsr or fsr-native
//!   --switch-to S     with --smoothing and --frames: S from half the frames on
//!                     (as a change made in the game's menu)
//!                     (DLSS and FSR upscale from their quality size; D3D12 only:
//!                     WGPU_BACKEND=dx12)
//!   --game-fog S,R    with --screenshot: the game's classic fog, none up to S metres,
//!                     then R more a metre (none over the sky)
//!   --reflections Q   with --screenshot: reflections by rays, low, medium or high
//!   --ssr             with --reflections: from the screen, not by rays
//!   --focus-mesh NAME frame the meshes whose names hold NAME (their first placement)
//!   --handover        with --screenshot: draw the frame as the bridge hands it to
//!                     the game (its depth, fog and sun beside the picture, no sky
//!                     of ours), and write beside the picture `<out>_game.png`: it
//!                     with the fog handed over laid on as the game lays it, put
//!                     over a flat stand-in for the game's sky where the depth
//!                     handed over says the pixel isn't ours
//!   --shadows Q       with --screenshot: the shadows' quality as in the game's
//!                     menu (low, medium, high or ultra)
//!   --rt-check out.png   build ray-tracing acceleration structures for what is
//!                     loaded, send a grid of rays down into them, and write what
//!                     they hit as a height map: the check that the ground for
//!                     ray tracing holds on this machine
//!   --data DIR        game data folder (default $NA_DATA, else the build-time value)
//!   --pack DIR        content pack whose replacement textures to use (the same
//!                     pack the in-game bridge reads)
//! ```
//!
//! Window controls: left drag orbits, right drag looks around, middle drag
//! pans, the wheel zooms. WASD flies, Q/E go down/up, and Shift goes faster.
//! F reframes, V cycles debug views, L puts the sun behind the camera, and
//! Esc quits.

mod scene;

use anyhow::{bail, Context, Result};
use glam::Vec3;
use na_archive::GameData;
use na_formats::replace::Replacements;
use na_formats::textures::{TextureIndex, TextureLibrary};
use na_render::{DebugView, FogSettings, FrameParams, Gpu, GrassSettings, OrbitCamera, Renderer, SkyState};
use scene::{Grid, Placements, Scene};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

struct Args {
    data: PathBuf,
    models: Vec<String>,
    radius: i32,
    grid: Grid,
    props: bool,
    only: Vec<String>,
    hide: Vec<String>,
    pack: Option<PathBuf>,
    /// A folder of replacement plants (`.flora`): models that have one there are drawn as it.
    flora: Option<PathBuf>,
    /// With `flora`: which level of detail of the replacements to show.
    level: u8,
    /// Patches of grass are grown on the GPU, this share of their blades.
    grass: Option<f32>,
    /// What kind of grass, and how many blades (as the settings file's
    /// `grass_type` and `grass_tall_density`).
    grass_kind: na_config::GrassKind,
    grass_tall: f32,
    /// Bounced sunlight: samples a pixel (0 none), and how strong.
    bounce: (u32, f32),
    /// Light probes: rays each sends a frame (0 none), and how strong.
    gi: (u32, f32),
    /// With `gi`: the light in the shade from rays sent from every pixel.
    gi_rays: bool,
    /// `--gi-path`: those rays traced as paths of so many bounces.
    gi_path: u32,
    /// Frames drawn before a screenshot is taken (what accumulates over
    /// frames settles): 24 unless asked.
    frames: u32,
    /// Degrees the camera turns each of those frames, ending where it would
    /// have stood (`--orbit`): for what lags behind a moving camera.
    orbit: f32,
    /// Seconds the clock goes on each of the `--frames` (`--tick`).
    tick: f32,
    /// How many seconds the wind has blown, in a screenshot.
    time: f32,
    /// Fog with the sun in it: how many steps each pixel's walk through the
    /// air takes (0: the plain distance fog), and how thick the air is, as a
    /// multiple of the renderer's own.
    fog: u32,
    haze: f32,
    /// How many taps each pixel asks the look-down map of the sky with, and
    /// how many steps its contact shadow's walk takes (0: neither).
    sky: u32,
    contact: u32,
    /// `--rt-sun` and `--rt-near`: how many rays a pixel sends towards the
    /// sun, and how many about itself (0: none).
    rays: (u32, u32),
    yaw: f32,
    pitch: f32,
    zoom: f32,
    focus: Option<f32>,
    target: Option<Vec3>,
    distance: Option<f32>,
    sun: Vec3,
    /// The place's point lamps (`--lamp`), as `na_render::Scene::lamps`.
    lamps: Vec<[f32; 8]>,
    debug: DebugView,
    screenshot: Option<PathBuf>,
    /// Seconds more of frames before a screenshot, for the streamed
    /// textures to settle (`--settle`), and whether they are all whole
    /// (`--whole-textures`).
    settle: f32,
    whole_textures: bool,
    bench: u32,
    one_pass: bool,
    no_taa: bool,
    hard_shadows: bool,
    /// How the picture is anti-aliased (`--smoothing`); TAA if not given.
    smoothing: Option<na_render::Smoothing>,
    /// What it becomes half-way through the frames (`--switch-to`).
    switch_to: Option<na_render::Smoothing>,
    /// `--handover`.
    handover: bool,
    /// `--focus-mesh`.
    focus_mesh: Option<String>,
    /// `--reflections`: up to how rough, and how far.
    reflections: Option<[f32; 2]>,
    /// `--ssr`: those reflections from the screen.
    ssr: bool,
    /// `--game-fog`: none up to this many metres, then thickening by the
    /// second a metre (the game's classic fog, which leaves the sky be).
    game_fog: Option<[f32; 2]>,
    /// The shadows' quality, 0 (low) to 3 (ultra), as the bridge's
    /// `shadows` setting; the renderer's own default if not given.
    shadows: Option<u8>,
    rt_check: Option<PathBuf>,
    size: (u32, u32),
}

fn floats<const N: usize>(text: &str) -> Result<[f32; N]> {
    let values: Vec<f32> = text.split(',').map(|v| v.trim().parse()).collect::<Result<_, _>>()?;
    values.try_into().map_err(|_| anyhow::anyhow!("expected {N} comma-separated numbers, got {text}"))
}

fn parse_args() -> Result<Args> {
    let mut args = std::env::args().skip(1);
    // Runtime NA_DATA first, then the value .cargo/config.toml set at build time.
    let mut data = std::env::var_os("NA_DATA").map(PathBuf::from).or(option_env!("NA_DATA").map(PathBuf::from));
    let mut a = Args {
        data: PathBuf::new(),
        models: Vec::new(),
        radius: 0,
        grid: Grid::default(),
        props: true,
        only: Vec::new(),
        hide: Vec::new(),
        pack: None,
        flora: None,
        level: 0,
        grass: None,
        grass_kind: na_config::GrassKind::Lush,
        grass_tall: 1.0,
        bounce: (0, 1.0),
        gi: (0, 2.0),
        gi_rays: false,
        gi_path: 0,
        frames: TAA_CONVERGE_FRAMES,
        orbit: 0.0,
        tick: 0.0,
        time: 0.0,
        fog: 0,
        haze: 1.0,
        sky: 0,
        contact: 0,
        rays: (0, 0),
        yaw: 0.0,
        pitch: 8.0,
        zoom: 1.0,
        focus: None,
        target: None,
        distance: None,
        sun: sun_default(),
        lamps: Vec::new(),
        debug: DebugView::Lit,
        screenshot: None,
        settle: 0.0,
        whole_textures: false,
        bench: 0,
        one_pass: false,
        no_taa: false,
        hard_shadows: false,
        smoothing: None,
        switch_to: None,
        handover: false,
        focus_mesh: None,
        reflections: None,
        ssr: false,
        game_fog: None,
        shadows: None,
        rt_check: None,
        size: (1280, 720),
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--data" => data = Some(value()?.into()),
            "--radius" => a.radius = value()?.parse()?,
            "--grid" => {
                let [x, z, odd_shift] = floats(&value()?)?;
                a.grid = Grid { x, z, odd_shift };
            }
            "--no-props" => a.props = false,
            "--only" => a.only = value()?.split(',').map(str::to_ascii_lowercase).collect(),
            "--hide" => a.hide = value()?.split(',').map(str::to_owned).collect(),
            "--pack" => a.pack = Some(value()?.into()),
            "--flora" => a.flora = Some(value()?.into()),
            "--level" => a.level = value()?.parse()?,
            "--grass" => a.grass = Some(value()?.parse()?),
            "--grass-kind" => a.grass_kind = na_config::GrassKind::parse(&value()?).context("--grass-kind: lush, dark, dry, windswept, original or varied")?,
            "--grass-tall" => a.grass_tall = value()?.parse()?,
            "--bounce" => a.bounce = (value()?.parse()?, a.bounce.1),
            "--bounce-strength" => a.bounce.1 = value()?.parse()?,
            "--gi" => a.gi = (value()?.parse()?, a.gi.1),
            "--gi-strength" => a.gi.1 = value()?.parse()?,
            "--gi-rays" => a.gi_rays = true,
            "--gi-path" => {
                a.gi_rays = true;
                a.gi_path = value()?.parse()?;
            }
            "--frames" => a.frames = value()?.parse()?,
            "--orbit" => a.orbit = value()?.parse()?,
            "--tick" => a.tick = value()?.parse()?,
            "--time" => a.time = value()?.parse()?,
            "--fog" => a.fog = value()?.parse()?,
            "--haze" => a.haze = value()?.parse()?,
            "--sky" => a.sky = value()?.parse()?,
            "--contact" => a.contact = value()?.parse()?,
            "--rt-sun" => a.rays.0 = value()?.parse()?,
            "--rt-near" => a.rays.1 = value()?.parse()?,
            "--yaw" => a.yaw = value()?.parse()?,
            "--pitch" => a.pitch = value()?.parse()?,
            "--zoom" => a.zoom = value()?.parse()?,
            "--focus" => a.focus = Some(value()?.parse()?),
            "--target" => a.target = Some(Vec3::from(floats::<3>(&value()?)?)),
            "--distance" => a.distance = Some(value()?.parse()?),
            "--screenshot" => a.screenshot = Some(value()?.into()),
            "--bench" => a.bench = value()?.parse()?,
            "--settle" => a.settle = value()?.parse()?,
            "--whole-textures" => a.whole_textures = true,
            "--one-pass" => a.one_pass = true,
            "--no-taa" => a.no_taa = true,
            "--hard-shadows" => a.hard_shadows = true,
            "--handover" => a.handover = true,
            "--focus-mesh" => a.focus_mesh = Some(value()?),
            "--ssr" => a.ssr = true,
            "--reflections" => {
                a.reflections = Some(match value()?.as_str() {
                    "low" => [0.35, 60.0],
                    "medium" => [0.55, 150.0],
                    "high" => [0.8, 400.0],
                    // The pipelines and the world with them, but no surface sending rays:
                    // what they cost without the rays.
                    "none" => [0.0, 0.0],
                    // Up to how rough, and how far.
                    other => match other.split_once(',').map(|(r, d)| (r.parse::<f32>(), d.parse::<f32>())) {
                        Some((Ok(rough), Ok(reach))) => [rough, reach],
                        _ => bail!("--reflections wants low, medium, high or ROUGHNESS,REACH, got {other}"),
                    },
                })
            }
            "--game-fog" => {
                let v = value()?;
                let (start, rate) = v.split_once(',').context("--game-fog wants START,RATE")?;
                a.game_fog = Some([start.parse()?, rate.parse()?]);
            }
            "--smoothing" | "--switch-to" => {
                use na_render::{Scale, Smoothing};
                let switch = arg == "--switch-to";
                let v = value()?;
                let picked = Some(match v.as_str() {
                    "off" => Smoothing::Off,
                    "taa" => Smoothing::Taa,
                    "dlss" => Smoothing::Dlss(Scale::Quality),
                    "dlaa" => Smoothing::Dlss(Scale::Native),
                    "dlss-rr" => Smoothing::DlssRr(Scale::Quality),
                    "dlaa-rr" => Smoothing::DlssRr(Scale::Native),
                    "fsr" => Smoothing::Fsr(Scale::Quality),
                    "fsr-native" => Smoothing::Fsr(Scale::Native),
                    _ => anyhow::bail!("--smoothing wants off, taa, dlss, dlaa, dlss-rr, dlaa-rr, fsr or fsr-native, got {v}"),
                });
                if switch {
                    a.switch_to = picked;
                } else {
                    a.smoothing = picked;
                }
            }
            "--shadows" => {
                let v = value()?;
                a.shadows = Some(["low", "medium", "high", "ultra"].iter().position(|q| *q == v).with_context(|| format!("--shadows wants low, medium, high or ultra, got {v}"))? as u8);
            }
            "--rt-check" => a.rt_check = Some(value()?.into()),
            "--sun" => {
                let [az, el] = floats(&value()?)?;
                a.sun = sun_from(az, el);
            }
            "--lamp" => {
                let [x, y, z, reach, r, g, b] = floats(&value()?)?;
                a.lamps.push([x, y, z, reach, r, g, b, reach * 0.25]);
            }
            "--size" => {
                let v = value()?;
                let (w, h) = v.split_once('x').with_context(|| format!("--size wants WxH, got {v}"))?;
                a.size = (w.parse()?, h.parse()?);
            }
            "--debug" => {
                a.debug = match value()?.as_str() {
                    "albedo" => DebugView::Albedo,
                    "normal" => DebugView::Normal,
                    "mask" => DebugView::Mask,
                    "shadow" => DebugView::Shadow,
                    "layers" => DebugView::Layers,
                    "sway" => DebugView::Sway,
                    "gi" => DebugView::Gi,
                    "baked" => DebugView::Baked,
                    "direct" => DebugView::Direct,
                    "cascades" => DebugView::Cascades,
                    "texels" => DebugView::Texels,
                    "near" => DebugView::Near,
                    "reflect" => DebugView::Reflect,
                    "water" => DebugView::Water,
                    other => bail!("unknown debug view {other}"),
                }
            }
            flag if flag.starts_with("--") => bail!("unknown option {flag}"),
            name => a.models.push(name.to_owned()),
        }
    }
    a.data = data.context("no data folder: pass --data or set NA_DATA")?;
    anyhow::ensure!(!a.models.is_empty(), "usage: na_viewer [options] <model or tile>...");
    Ok(a)
}

/// Where the game-wide texture index is cached (the repository's `cache/`).
const TEXTURE_INDEX_CACHE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../cache/texture_index.txt");

/// Everything loaded, still CPU-side.
struct Loaded {
    title: String,
    assets: Vec<(na_formats::model::ModelAsset, Vec<glam::Mat4>)>,
}

fn load(args: &Args) -> Result<Loaded> {
    let started = Instant::now();
    let game = GameData::open(&args.data)?;
    let index = TextureIndex::load_or_build(&game, Path::new(TEXTURE_INDEX_CACHE));
    log::info!("texture index: {} ids ({:.1}s)", index.len(), started.elapsed().as_secs_f32());
    let library = TextureLibrary::new(&game, index);
    let mut placements = Placements::build(&game, &args.models, args.radius, args.grid, args.props)?;
    if !args.only.is_empty() {
        placements.models.retain(|path, _| args.only.iter().any(|o| path.to_ascii_lowercase().contains(o.as_str())));
    }
    let replacements = args.pack.as_deref().map(Replacements::scan).unwrap_or_default();
    let (assets, replaced) = scene::load_assets(&game, &placements, &library, &replacements);
    if let Some(pack) = &args.pack {
        log::info!("pack {}: {} replacement textures, {replaced} used", pack.display(), replacements.len());
    }
    let missing: usize = assets.iter().map(|(a, _)| a.missing.len()).sum();
    log::info!(
        "{} models ({} tiles), {} instances, loaded in {:.1}s; {missing} texture references not found anywhere",
        assets.len(),
        placements.tiles.len(),
        placements.instance_count(),
        started.elapsed().as_secs_f32()
    );
    Ok(Loaded { title: args.models.join(" "), assets })
}

/// The grass as the arguments ask for it, `density` of each patch's roots.
fn grass_settings(args: &Args, density: f32) -> GrassSettings {
    GrassSettings { density, tall: args.grass_tall, kind: args.grass_kind.number(), ..Default::default() }
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,na_viewer=info,na_render=info")).init();
    let args = parse_args()?;
    let _ = LAMPS.set(args.lamps.clone());
    let loaded = load(&args)?;
    if let Some(path) = &args.rt_check {
        return rt_check(&args, &loaded, path);
    }
    if let Some(path) = &args.screenshot {
        return screenshot(&args, &loaded, path);
    }
    let event_loop = EventLoop::new()?;
    let mut app = App { args, loaded: Some(loaded), state: None, error: None };
    event_loop.run_app(&mut app)?;
    app.error.map_or(Ok(()), Err)
}

fn sun_default() -> Vec3 {
    FrameParams::default().sky.sun_dir
}

/// Direction toward the sun from azimuth (degrees from +Z toward +X) and
/// elevation (degrees above the horizon).
fn sun_from(azimuth: f32, elevation: f32) -> Vec3 {
    let (az, el) = (azimuth.to_radians(), elevation.to_radians());
    Vec3::new(az.sin() * el.cos(), el.sin(), az.cos() * el.cos())
}

fn initial_camera(args: &Args, bounds: (Vec3, Vec3)) -> OrbitCamera {
    let mut camera = OrbitCamera::default();
    camera.frame(bounds.0, bounds.1);
    camera.yaw = args.yaw.to_radians();
    camera.pitch = args.pitch.to_radians();
    camera.distance *= args.zoom;
    if let Some(h) = args.focus {
        camera.target.y = bounds.0.y + (bounds.1.y - bounds.0.y) * h;
    }
    if let Some(t) = args.target {
        camera.target = t;
    }
    if let Some(d) = args.distance {
        camera.distance = d;
        camera.near = (d * 0.0005).clamp(0.01, 1.0);
    }
    camera
}

fn frame_params(camera: &OrbitCamera, aspect: f32, debug: DebugView, sun: Vec3) -> FrameParams {
    FrameParams {
        view: camera.view(),
        projection: camera.projection(aspect),
        camera_pos: camera.eye(),
        shadow_focus: camera.target,
        sky: SkyState::studio(sun),
        debug,
        ..Default::default()
    }
}

/// One frame of a scene: its models, seen and casting, and its grass.
/// The place's lamps (`--lamp`), for every frame drawn.
static LAMPS: std::sync::OnceLock<Vec<[f32; 8]>> = std::sync::OnceLock::new();

fn draw(renderer: &mut Renderer, gpu: &Gpu, encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, size: (u32, u32), params: &FrameParams, scene: &Scene) {
    let (models, grass) = (scene.draw_list(), scene.grass_list());
    let lamps = LAMPS.get().map_or(&[][..], Vec::as_slice);
    renderer.render_scene(&gpu.device, &gpu.queue, encoder, view, size, params, &na_render::Scene { seen: &models, cast: &models, grass: &grass, lamps, ..Default::default() });
}

/// Builds acceleration structures for everything loaded, sends a grid of
/// rays straight down into them, and writes what they hit as a height map
/// (white: highest; black: nothing hit).
fn rt_check(args: &Args, loaded: &Loaded, path: &PathBuf) -> Result<()> {
    use na_render::rt;
    let gpu = Gpu::new(na_render::gpu::instance(), None)?;
    if !rt::supported(&gpu.device) {
        bail!("this adapter, or its driver, has no ray queries");
    }
    let renderer = Renderer::new(&gpu.device, &gpu.queue, wgpu::TextureFormat::Rgba8UnormSrgb);
    let scene = Scene::upload(&gpu.device, &gpu.queue, &renderer, &loaded.assets, &args.hide, args.flora.as_deref().map(|flora| (flora, args.level)), args.grass.is_some())?;
    let started = Instant::now();
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let traced = rt::Scene::build(&gpu.device, &mut encoder, &scene.draw_list()).context("nothing to build")?;
    gpu.queue.submit([encoder.finish()]);
    gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None })?;
    let built = started.elapsed();

    let (low, high) = scene.bounds;
    let size = (1024u32, ((1024.0 * (high.z - low.z) / (high.x - low.x).max(1e-3)).round() as u32).clamp(16, 4096));
    let started = Instant::now();
    let distances = rt::look_down(&gpu.device, &gpu.queue, &traced, scene.bounds, size)?;
    let hits = distances.iter().flatten().count();
    let reach = high.y - low.y + 1.0;
    let pixels: Vec<u8> = distances.iter().map(|d| d.map_or(0, |d| (255.0 - 235.0 * (d / reach).clamp(0.0, 1.0)) as u8)).collect();
    image::save_buffer(path, &pixels, size.0, size.1, image::ColorType::L8)?;
    log::info!(
        "ray tracing: {} placements, {} triangles built in {:.0} ms; {} of {} rays hit something, traced and read back in {:.0} ms; height map in {}",
        traced.instances,
        traced.triangles,
        built.as_secs_f64() * 1000.0,
        hits,
        distances.len(),
        started.elapsed().as_secs_f64() * 1000.0,
        path.display()
    );
    if hits == 0 {
        bail!("no ray hit anything");
    }
    Ok(())
}

/// Frames rendered before a screenshot is taken, so TAA's history settles.
const TAA_CONVERGE_FRAMES: u32 = 24;

/// Renders one frame offscreen and writes it as a PNG.
fn screenshot(args: &Args, loaded: &Loaded, path: &PathBuf) -> Result<()> {
    let gpu = Gpu::new(na_render::gpu::instance(), None)?;
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let mut renderer = Renderer::new(&gpu.device, &gpu.queue, format);
    if let Some(level) = args.shadows {
        renderer.set_shadows(&gpu.device, na_render::ShadowSettings::quality(level));
    }
    // (In the game these are made while DLSS stands in; one frame here
    // can't wait.)
    if matches!(args.smoothing, Some(na_render::Smoothing::DlssRr(_))) {
        renderer.wait_for_guides();
    }
    let mut scene = Scene::upload(&gpu.device, &gpu.queue, &renderer, &loaded.assets, &args.hide, args.flora.as_deref().map(|flora| (flora, args.level)), args.grass.is_some())?;
    na_render::texture::WHOLE.store(args.whole_textures, std::sync::atomic::Ordering::Relaxed);
    // `--focus-mesh`: the meshes' bounds, where their model is first placed.
    let framed = args
        .focus_mesh
        .as_deref()
        .and_then(|name| {
            scene.items.iter().find_map(|(model, instances)| {
                let (lo, hi) = model.bounds_of(name)?;
                let place = *instances.transforms().first()?;
                let (a, b) = (place.transform_point3(lo), place.transform_point3(hi));
                Some((a.min(b), a.max(b)))
            })
        })
        .unwrap_or(scene.bounds);
    log::info!("framed: from {} to {}", framed.0, framed.1);
    let mut camera = initial_camera(args, framed);
    // With `--orbit`, the camera turns that many degrees a frame, ending
    // where it would stand still: what lags behind a moving camera shows.
    camera.yaw -= (args.orbit * args.frames as f32).to_radians();

    let (w, h) = args.size;
    let target = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("screenshot"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    // As the bridge has it: what is handed to the game beside the picture.
    let handed = args.handover.then(|| {
        let texture = |label, format| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        };
        let depths = texture("handed-depths", na_render::DEPTH_OUTPUT_FORMAT);
        let fog = texture("handed-fog", wgpu::TextureFormat::Rgba16Float);
        renderer.depth_output = Some(depths.create_view(&Default::default()));
        renderer.fog_output = Some(fog.create_view(&Default::default()));
        renderer.sun_output = Some(texture("handed-sun", na_render::SUN_OUTPUT_FORMAT).create_view(&Default::default()));
        (depths, fog)
    });
    let params_at = |camera: &OrbitCamera, time: f32| FrameParams {
        present: if args.handover {
            // A game's projection of its own, near 0.1 m and far 10 km.
            let (near, far) = (0.1f32, 10000.0f32);
            na_render::Present::Scene {
                gain: 1.0,
                depths: na_render::Depths { near: frame_params(camera, w as f32 / h as f32, args.debug, args.sun).projection.w_axis.z.abs(), p22: far / (near - far), p23: near * far / (near - far), their_near: near, their_far: far },
            }
        } else {
            na_render::Present::Display
        },
        depth_first: !args.one_pass,
        shadow_filter: !args.hard_shadows,
        smoothing: args.smoothing.unwrap_or(if args.no_taa { na_render::Smoothing::Off } else { na_render::Smoothing::Taa }),
        reflections: args.reflections,
        screen_reflections: args.ssr,
        time,
        grass: grass_settings(args, args.grass.unwrap_or(0.0)),
        bounce: args.bounce,
        gi: args.gi,
        // (64, 128 or 192 rays a probe: low, medium or high.)
        gi_quality: (args.gi.0 / 64).saturating_sub(1).min(2) as u8,
        gi_rays: args.gi_rays,
        gi_path: args.gi_path,
        fog: match args.game_fog {
            Some([start, rate]) => FogSettings { steps: args.fog.max(8), classic: true, curve: Some([start, rate, 1.0]), ..Default::default() },
            None => FogSettings { steps: args.fog, density: FogSettings::default().density * args.haze, ..Default::default() },
        },
        occlusion: na_render::Occlusion { sky: args.sky, contact: args.contact, sun_rays: args.rays.0, near_rays: args.rays.1, near_strength: 1.0 },
        ..frame_params(camera, w as f32 / h as f32, args.debug, args.sun)
    };
    // TAA accumulates: give a still camera a few frames to converge first, as
    // it would have on screen. (A benchmark run warms it up anyway.)
    if args.bench == 0 {
        for frame in 0..args.frames {
            let mut params = params_at(&camera, args.time + args.tick * frame as f32);
            if let Some(to) = args.switch_to.filter(|_| frame >= args.frames / 2) {
                if frame == args.frames / 2 {
                    log::info!("smoothing: now {to:?}");
                }
                params.smoothing = to;
            }
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            draw(&mut renderer, &gpu, &mut encoder, &view, (w, h), &params, &scene);
            gpu.queue.submit([encoder.finish()]);
            camera.yaw += args.orbit.to_radians();
        }
    }
    let mut params = params_at(&camera, args.time + args.tick * args.frames as f32);
    if let Some(to) = args.switch_to {
        params.smoothing = to;
    }
    // `--settle`: the same frame again for a while, the streamed textures
    // taking the mips it reads, and the models binding them.
    if args.settle > 0.0 {
        let until = Instant::now() + std::time::Duration::from_secs_f32(args.settle);
        let mut bound = na_render::texture::changes();
        while Instant::now() < until {
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            draw(&mut renderer, &gpu, &mut encoder, &view, (w, h), &params, &scene);
            gpu.queue.submit([encoder.finish()]);
            gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None })?;
            if na_render::texture::changes() != bound {
                bound = na_render::texture::changes();
                for (model, _) in &mut scene.items {
                    model.rebind(&gpu.device, &renderer.materials);
                }
            }
        }
        if let Some((streamed, held, whole)) = na_render::texture::residency(&renderer.materials.textures) {
            log::info!("textures: {} MB on the GPU of {} MB whole ({streamed} streamed)", held >> 20, whole >> 20);
        }
    }
    if args.bench > 0 {
        let mut started = Instant::now();
        // Frame 0 warms up: pipeline creation and first-use uploads aren't
        // what a frame costs.
        for i in 0..=args.bench {
            if i == 1 {
                gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None })?;
                started = Instant::now();
            }
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            draw(&mut renderer, &gpu, &mut encoder, &view, (w, h), &params, &scene);
            gpu.queue.submit([encoder.finish()]);
        }
        gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None })?;
        let ms = started.elapsed().as_secs_f64() * 1000.0 / args.bench as f64;
        log::info!("bench: {} frames at {w}x{h}, {ms:.2} ms/frame ({:.0} fps)", args.bench, 1000.0 / ms);
    }
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    draw(&mut renderer, &gpu, &mut encoder, &view, (w, h), &params, &scene);

    let row = (w * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("screenshot-readback"),
        size: (row * h) as u64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: &target, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    // The depth handed over: eight bytes a pixel.
    let depth_row = (w * 8).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let depth_readback = handed.as_ref().map(|handed| {
        [&handed.0, &handed.1].map(|texture| {
            let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("handed-readback"),
                size: (depth_row * h) as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(depth_row), rows_per_image: Some(h) } },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            buffer
        })
    });
    gpu.queue.submit([encoder.finish()]);
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.expect("mapping the screenshot buffer"));
    for buffer in depth_readback.iter().flatten() {
        buffer.slice(..).map_async(wgpu::MapMode::Read, |r| r.expect("mapping the handed-over buffers"));
    }
    gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None })?;
    let mapped = slice.get_mapped_range();
    let pixels: Vec<u8> = (0..h as usize).flat_map(|y| &mapped[y * row as usize..][..w as usize * 4]).copied().collect();
    image::save_buffer(path, &pixels, w, h, image::ColorType::Rgba8)?;
    if let Some([depth_buffer, fog_buffer]) = &depth_readback {
        // Where the depth says the pixel is ours (its first half float more
        // than nothing), the picture with the fog laid on (picture times its
        // alpha plus its colour, as the game lays it); elsewhere a hazy
        // stand-in for the game's own sky.
        let depths = depth_buffer.slice(..).get_mapped_range();
        let fogs = fog_buffer.slice(..).get_mapped_range();
        let half = |bytes: &[u8], x: usize, y: usize, c: usize| half_float(u16::from_le_bytes([bytes[y * depth_row as usize + x * 8 + c * 2], bytes[y * depth_row as usize + x * 8 + c * 2 + 1]]));
        let linear = |v: u8| (v as f32 / 255.0).powf(2.2);
        let encode = |v: f32| (v.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8;
        let mut game = pixels.clone();
        let mut covered = 0usize;
        for y in 0..h as usize {
            for x in 0..w as usize {
                let at = (y * w as usize + x) * 4;
                if half(&depths, x, y, 0) > 0.0 {
                    covered += 1;
                    let through = half(&fogs, x, y, 3);
                    for c in 0..3 {
                        game[at + c] = encode(linear(pixels[at + c]) * through + half(&fogs, x, y, c));
                    }
                } else {
                    game[at..][..4].copy_from_slice(&[196, 186, 172, 255]);
                }
            }
        }
        let out = path.with_file_name(format!("{}_game.png", path.file_stem().map_or_else(Default::default, |stem| stem.to_string_lossy())));
        image::save_buffer(&out, &game, w, h, image::ColorType::Rgba8)?;
        log::info!("handed over: {covered} pixels ours; with a stand-in sky in {}", out.display());
    }
    for line in na_render::upscale::news() {
        log::info!("{line}");
    }
    log::info!("wrote {}", path.display());
    Ok(())
}

/// A half float's value.
fn half_float(bits: u16) -> f32 {
    let (sign, exponent, fraction) = ((bits >> 15) as i32, ((bits >> 10) & 0x1f) as i32, (bits & 0x3ff) as f32);
    let magnitude = match exponent {
        0 => fraction * 2f32.powi(-24),
        31 => f32::INFINITY,
        _ => (1.0 + fraction / 1024.0) * 2f32.powi(exponent - 15),
    };
    if sign == 1 { -magnitude } else { magnitude }
}

struct App {
    args: Args,
    loaded: Option<Loaded>,
    state: Option<State>,
    error: Option<anyhow::Error>,
}

struct State {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    gpu: Gpu,
    renderer: Renderer,
    scene: Scene,
    camera: OrbitCamera,
    debug: DebugView,
    sun: Vec3,
    drag: Option<MouseButton>,
    cursor: Option<(f64, f64)>,
    held: HashSet<String>,
    last_frame: Instant,
    /// When the window opened: what the wind's time is counted from.
    started: Instant,
    /// How the grass is grown.
    grass: GrassSettings,
    fog: FogSettings,
}

impl App {
    fn init(&mut self, event_loop: &ActiveEventLoop) -> Result<State> {
        let loaded = self.loaded.take().context("scene already consumed")?;
        let window = Arc::new(event_loop.create_window(
            Window::default_attributes()
                .with_title(format!("na_viewer: {}", loaded.title))
                .with_inner_size(winit::dpi::PhysicalSize::new(self.args.size.0, self.args.size.1)),
        )?);
        let instance = na_render::gpu::instance();
        let surface = instance.create_surface(Arc::clone(&window))?;
        let gpu = Gpu::new(instance, Some(&surface))?;

        let caps = surface.get_capabilities(&gpu.adapter);
        let format = caps.formats.iter().copied().find(|f| f.is_srgb()).unwrap_or(caps.formats[0]);
        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&gpu.device, &config);

        let renderer = Renderer::new(&gpu.device, &gpu.queue, format);
        let scene = Scene::upload(&gpu.device, &gpu.queue, &renderer, &loaded.assets, &self.args.hide, self.args.flora.as_deref().map(|flora| (flora, self.args.level)), self.args.grass.is_some())?;
        let camera = initial_camera(&self.args, scene.bounds);
        Ok(State {
            window,
            surface,
            config,
            gpu,
            renderer,
            scene,
            camera,
            debug: self.args.debug,
            sun: self.args.sun,
            drag: None,
            cursor: None,
            held: HashSet::new(),
            last_frame: Instant::now(),
            started: Instant::now(),
            grass: grass_settings(&self.args, self.args.grass.unwrap_or(0.0)),
            fog: FogSettings { steps: self.args.fog, density: FogSettings::default().density * self.args.haze, ..Default::default() },
        })
    }
}

impl State {
    fn redraw(&mut self) {
        let dt = self.last_frame.elapsed().as_secs_f32().min(0.1);
        self.last_frame = Instant::now();
        self.fly(dt);

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                self.surface.configure(&self.gpu.device, &self.config);
                return;
            }
            _ => return,
        };
        let view = frame.texture.create_view(&Default::default());
        let size = (self.config.width, self.config.height);
        let mut params = frame_params(&self.camera, size.0 as f32 / size.1 as f32, self.debug, self.sun);
        params.dt = dt;
        params.time = self.started.elapsed().as_secs_f32();
        params.grass = self.grass;
        params.fog = self.fog;
        let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
        draw(&mut self.renderer, &self.gpu, &mut encoder, &view, size, &params, &self.scene);
        self.gpu.queue.submit([encoder.finish()]);
        frame.present();
    }

    /// WASD/QE movement, scaled to how far out the camera is so it works
    /// both on a character and over a whole area.
    fn fly(&mut self, dt: f32) {
        let held = |k: &str| self.held.contains(k) as i32 as f32;
        let (right, up, forward) = (held("d") - held("a"), held("e") - held("q"), held("w") - held("s"));
        if right == 0.0 && up == 0.0 && forward == 0.0 {
            return;
        }
        let boost = if self.held.contains("shift") { 4.0 } else { 1.0 };
        let speed = self.camera.distance.clamp(2.0, 400.0) * 0.8 * boost * dt;
        self.camera.fly(right * speed, up * speed, forward * speed);
    }

    fn key(&mut self, key: &str) {
        match key {
            "f" => self.camera.frame(self.scene.bounds.0, self.scene.bounds.1),
            "v" => {
                self.debug = self.debug.next();
                log::info!("debug view: {:?}", self.debug);
            }
            "l" => self.sun = (self.camera.eye() - self.camera.target).normalize() + Vec3::Y * 0.3,
            _ => {}
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_some() || self.error.is_some() {
            return;
        }
        match self.init(event_loop) {
            Ok(state) => self.state = Some(state),
            Err(e) => {
                self.error = Some(e);
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(s) = self.state.as_mut() else { return };
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                s.config.width = size.width.max(1);
                s.config.height = size.height.max(1);
                s.surface.configure(&s.gpu.device, &s.config);
            }
            WindowEvent::RedrawRequested => s.redraw(),
            WindowEvent::MouseInput { state, button, .. } => {
                s.drag = (state == ElementState::Pressed).then_some(button);
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let (Some(button), Some((x, y))) = (s.drag, s.cursor) {
                    let (dx, dy) = ((position.x - x) as f32, (position.y - y) as f32);
                    match button {
                        MouseButton::Left => s.camera.orbit(-dx * 0.008, dy * 0.008),
                        MouseButton::Right => s.camera.look(-dx * 0.004, -dy * 0.004),
                        _ => {
                            let scale = 2.0 * (s.camera.fov_y * 0.5).tan() / s.config.height as f32;
                            s.camera.pan(dx * scale, dy * scale);
                        }
                    }
                }
                s.cursor = Some((position.x, position.y));
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 60.0,
                };
                s.camera.zoom(0.88f32.powf(lines));
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let name = match &event.logical_key {
                    Key::Named(NamedKey::Shift) => Some("shift".to_owned()),
                    Key::Character(c) => Some(c.to_ascii_lowercase()),
                    _ => None,
                };
                match (event.state, name) {
                    (ElementState::Pressed, _) if event.logical_key == Key::Named(NamedKey::Escape) => event_loop.exit(),
                    (ElementState::Pressed, Some(k)) => {
                        if !event.repeat {
                            s.key(&k);
                        }
                        s.held.insert(k);
                    }
                    (ElementState::Released, Some(k)) => {
                        s.held.remove(&k);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(s) = &self.state {
            s.window.request_redraw();
        }
    }
}
