//! # na_config — the remake's live settings
//!
//! One small text file beside the game's executable, [`FILE_NAME`], holds
//! everything that can be changed while the game runs. The bridge reads it
//! again whenever it changes (it looks a few times a second); the settings
//! menu writes it. It is `key = value` lines, so it can be edited by hand as
//! well:
//!
//! ```text
//! remake = on
//! split = 0
//! anti_aliasing = taa
//! upscaling = quality
//! gain = 10
//! ambient = 0.25
//! shadow_type = maps
//! shadows = high
//! contact_shadows = medium
//! gi_type = probes
//! gi = medium
//! gi_bounce = 2
//! occlusion = screen
//! occlusion_quality = medium
//! occlusion_intensity = 1
//! fog_type = volumetric
//! fog = medium
//! fog_density = 1
//! fog_distance = 1
//! light_shafts = 1
//! level_of_detail = medium
//! trees = generated
//! bushes = alternative
//! grass = medium
//! grass_type = lush
//! grass_tall_density = 1
//! grass_in_ray_tracing = on
//! water = new
//! water_effects_2d = on
//! water_effects_3d = on
//! ```
//!
//! A missing file, a missing key or a value that makes no sense all mean the
//! default, so an older file keeps working when settings are added. Files
//! written before the menu was tidied (2026-10-26) are read into the new
//! keys: `ray_shadows`, `ray_occlusion`, `ambient_occlusion`, `gi = off`,
//! `fog = off`, `vegetation = off` and `lod` each say what they used to. Keys since
//! taken out of the menu (`sky_occlusion`, `bounce`, `local_lights`,
//! `ambient_light`, `reflections`, `smoothing`, `leftovers`, `shadow_filter`,
//! `shadow_cascade`, `panel`) are passed over: what they did is fixed now, or
//! reached by the bridge's override files. (`path_tracing`,
//! `path_tracing_quality`, `reflection_type` and `reflection_quality`, out
//! of the menu on 2026-10-27, are back since 2026-11-03; `gi_type = path`
//! is read as path tracing on.)

use std::path::Path;

/// The file's name. It lives beside the game's executable.
pub const FILE_NAME: &str = "na_bridge_settings.txt";

/// How detailed the models our renderer draws are, against the game. The
/// game's models come at up to four levels of detail, `LOD0` (in full) to
/// `LOD3`, and the game picks one by distance; each step finer draws every
/// level as far out as the game draws the next, each step coarser only as
/// near as the game draws the one before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lod {
    /// One level coarser than the game picks.
    Low,
    /// The level the game picks.
    #[default]
    Medium,
    /// One level finer than the game picks.
    High,
    /// Two levels finer than the game picks.
    Ultra,
}

impl Lod {
    pub const ALL: [Lod; 4] = [Lod::Low, Lod::Medium, Lod::High, Lod::Ultra];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Lod::Low => "low",
            Lod::Medium => "medium",
            Lod::High => "high",
            Lod::Ultra => "ultra",
        }
    }

    pub fn parse(value: &str) -> Option<Lod> {
        Lod::ALL.into_iter().find(|lod| lod.name().eq_ignore_ascii_case(value.trim()))
    }

    /// What `lod` meant in files from before 2026-10-26, when high was the
    /// game's own and ultra one finer (low and medium capped the finest
    /// level at `LOD2` and `LOD1`: coarser, as low is now).
    fn from_before(value: &str) -> Option<Lod> {
        Some(match Lod::parse(value)? {
            Lod::Low | Lod::Medium => Lod::Low,
            Lod::High => Lod::Medium,
            Lod::Ultra => Lod::High,
        })
    }
}

/// How the grass is drawn: as blades grown on the GPU where the game has
/// its patches of grass, and how finely. Every level grows as many blades
/// (that is `grass_tall_density`); what differs is their shadows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Grass {
    /// The game's own patches of grass.
    Off,
    /// No shadows of their own.
    Low,
    /// Their shadows, from half the blades, in the nearer shadow maps.
    #[default]
    Medium,
    /// Their shadows, from every blade, as far as blades cast.
    High,
}

impl Grass {
    pub const ALL: [Grass; 4] = [Grass::Off, Grass::Low, Grass::Medium, Grass::High];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Grass::Off => "off",
            Grass::Low => "low",
            Grass::Medium => "medium",
            Grass::High => "high",
        }
    }

    pub fn parse(value: &str) -> Option<Grass> {
        Grass::ALL.into_iter().find(|grass| grass.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// How the picture is anti-aliased, and whether it is drawn smaller and
/// upscaled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AntiAliasing {
    /// None of ours (the game's own, after, is still there).
    #[default]
    Off,
    /// The renderer's own temporal anti-aliasing.
    Taa,
    /// NVIDIA's DLSS (DLAA at `Upscaling::Native`); with
    /// `Settings::ray_reconstruction`, its Ray Reconstruction.
    Dlss,
    /// AMD's FSR 3.1 (its native anti-aliasing at `Upscaling::Native`).
    Fsr,
}

impl AntiAliasing {
    pub const ALL: [AntiAliasing; 4] = [AntiAliasing::Off, AntiAliasing::Taa, AntiAliasing::Dlss, AntiAliasing::Fsr];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            AntiAliasing::Off => "off",
            AntiAliasing::Taa => "taa",
            AntiAliasing::Dlss => "dlss",
            AntiAliasing::Fsr => "fsr",
        }
    }

    pub fn parse(value: &str) -> Option<AntiAliasing> {
        AntiAliasing::ALL.into_iter().find(|aa| aa.name().eq_ignore_ascii_case(value.trim()))
    }

    /// Whether it draws the picture smaller and upscales it (by
    /// `Upscaling`).
    pub fn upscales(self) -> bool {
        matches!(self, AntiAliasing::Dlss | AntiAliasing::Fsr)
    }
}

/// With DLSS or FSR: how much smaller than the screen the picture is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Upscaling {
    /// At the screen's size: DLAA, or FSR's native anti-aliasing.
    Native,
    /// Each side 1.5 times smaller.
    #[default]
    Quality,
    /// 1.7 times.
    Balanced,
    /// Twice.
    Performance,
    /// Three times.
    UltraPerformance,
}

impl Upscaling {
    pub const ALL: [Upscaling; 5] = [Upscaling::Native, Upscaling::Quality, Upscaling::Balanced, Upscaling::Performance, Upscaling::UltraPerformance];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Upscaling::Native => "native",
            Upscaling::Quality => "quality",
            Upscaling::Balanced => "balanced",
            Upscaling::Performance => "performance",
            Upscaling::UltraPerformance => "ultra_performance",
        }
    }

    pub fn parse(value: &str) -> Option<Upscaling> {
        Upscaling::ALL.into_iter().find(|scale| scale.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// What the game's trees are drawn as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Trees {
    /// The remake's own trees, generated to the game's sizes and shapes
    /// (the menu's ALTERNATIVE).
    #[default]
    Generated,
    /// The game's trees, with upscaled textures where there are any (in the
    /// pack's `trees` folder; `na tree-textures` puts them there). Only by
    /// hand: the menu shows it as ORIGINAL.
    Upscaled,
    /// The game's trees as they are.
    Original,
}

impl Trees {
    pub const ALL: [Trees; 3] = [Trees::Generated, Trees::Upscaled, Trees::Original];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Trees::Generated => "generated",
            Trees::Upscaled => "upscaled",
            Trees::Original => "original",
        }
    }

    pub fn parse(value: &str) -> Option<Trees> {
        if value.trim().eq_ignore_ascii_case("alternative") {
            return Some(Trees::Generated);
        }
        Trees::ALL.into_iter().find(|trees| trees.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// What surfaces mirror besides the light about them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Reflections {
    /// The place's cube maps (the game's), or the sky.
    #[default]
    CubeMaps,
    /// What the picture shows, where it shows what is mirrored (SSR); the
    /// cube maps elsewhere.
    Screen,
    /// What rays sent the mirrored way meet.
    Rays,
}

impl Reflections {
    pub const ALL: [Reflections; 3] = [Reflections::CubeMaps, Reflections::Screen, Reflections::Rays];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Reflections::CubeMaps => "cube_maps",
            Reflections::Screen => "ssr",
            Reflections::Rays => "ray_traced",
        }
    }

    pub fn parse(value: &str) -> Option<Reflections> {
        Reflections::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// Frames shown between the game's own, which come at 60 a second whatever
/// the monitor: none, or as many as the monitor shows, put on screen by our
/// presenter. The ones between are blended from the game's last two frames
/// (smoothest, a frame more lag) or carried on from them (no more lag).
/// Set by a mod's script; not in the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InBetween {
    #[default]
    Off,
    Blend,
    Predict,
}

impl InBetween {
    pub const ALL: [InBetween; 3] = [InBetween::Off, InBetween::Blend, InBetween::Predict];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            InBetween::Off => "off",
            InBetween::Blend => "blend",
            InBetween::Predict => "predict",
        }
    }

    pub fn parse(value: &str) -> Option<InBetween> {
        InBetween::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// Whose water is drawn: the game's own, or ours (`fs_water` in na_render's
/// model.wgsl), which takes our light, shadows and reflections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Water {
    Original,
    #[default]
    New,
}

impl Water {
    pub const ALL: [Water; 2] = [Water::Original, Water::New];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Water::Original => "original",
            Water::New => "new",
        }
    }

    pub fn parse(value: &str) -> Option<Water> {
        Water::ALL.into_iter().find(|water| water.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// Whether a kind of plant is the game's own or the remake's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Plants {
    /// The game's own models.
    Original,
    /// The remake's, generated to the size and shape of the game's (where
    /// the pack has one).
    #[default]
    Alternative,
}

impl Plants {
    pub const ALL: [Plants; 2] = [Plants::Original, Plants::Alternative];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Plants::Original => "original",
            Plants::Alternative => "alternative",
        }
    }

    pub fn parse(value: &str) -> Option<Plants> {
        Plants::ALL.into_iter().find(|plants| plants.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// What kind of grass is grown. In this order the renderer numbers them
/// (`GrassSettings::kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GrassKind {
    /// Our blades in fresh greens.
    #[default]
    Lush,
    /// Our blades in the game's own colours: darker, bluer, more unlike
    /// from blade to blade, near black at the foot.
    Dark,
    /// Dry: straw and tan, green only low down, stiffer.
    Dry,
    /// Windswept: long, thin, all combed the way the wind blows.
    Windswept,
    /// Original: the game's own grass, colour and shape: a few broad
    /// blades arching over.
    Original,
    /// Varied: each stretch of the world, some sixty metres across, one of
    /// the others (not the dark one), going over softly into the next.
    Varied,
}

impl GrassKind {
    pub const ALL: [GrassKind; 6] = [GrassKind::Lush, GrassKind::Dark, GrassKind::Dry, GrassKind::Windswept, GrassKind::Original, GrassKind::Varied];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            GrassKind::Lush => "lush",
            GrassKind::Dark => "dark",
            GrassKind::Dry => "dry",
            GrassKind::Windswept => "windswept",
            GrassKind::Original => "original",
            GrassKind::Varied => "varied",
        }
    }

    /// Its number for the renderer.
    pub fn number(self) -> u32 {
        GrassKind::ALL.iter().position(|kind| *kind == self).unwrap_or(0) as u32
    }

    pub fn parse(value: &str) -> Option<GrassKind> {
        // The names they had before.
        match value.trim().to_ascii_lowercase().as_str() {
            "tall" => return Some(GrassKind::Lush),
            "tall_dark" => return Some(GrassKind::Dark),
            _ => {}
        }
        GrassKind::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// How finely the air is walked for the volumetric fog: 16, 32 or 48 steps
/// to a pixel. Off: the fog as the game draws it, by distance, and no
/// shafts (left for the override files; the settings take the classic fog
/// for that).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Fog {
    Off,
    Low,
    #[default]
    Medium,
    High,
}

impl Fog {
    pub const ALL: [Fog; 4] = [Fog::Off, Fog::Low, Fog::Medium, Fog::High];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Fog::Off => "off",
            Fog::Low => "low",
            Fog::Medium => "medium",
            Fog::High => "high",
        }
    }

    pub fn parse(value: &str) -> Option<Fog> {
        Fog::ALL.into_iter().find(|fog| fog.name().eq_ignore_ascii_case(value.trim()))
    }

    /// How many steps a pixel's walk through the air takes.
    pub fn steps(self) -> u32 {
        match self {
            Fog::Off => 0,
            Fog::Low => 16,
            Fog::Medium => 32,
            Fog::High => 48,
        }
    }
}

/// What kind of fog the remake draws. Both follow the game's own for each
/// place: how far off it begins, how thick it gets, its colour, and its
/// light shafts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FogType {
    /// The fog in the air the sun lights: darker where a shadow falls on
    /// the air, with the shafts in it. As fine as [`Fog`] says.
    #[default]
    Volumetric,
    /// The game's own fog, by each surface's distance, worked out for every
    /// pixel; the game's shafts over it, always walked as finely.
    Classic,
}

impl FogType {
    pub const ALL: [FogType; 2] = [FogType::Volumetric, FogType::Classic];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            FogType::Volumetric => "volumetric",
            FogType::Classic => "classic",
        }
    }

    pub fn parse(value: &str) -> Option<FogType> {
        FogType::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// What casts the sun's shadows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShadowType {
    /// Shadow maps alone.
    #[default]
    Maps,
    /// Rays past everything solid, on a graphics card that traces them; the
    /// maps still shadow leaves, wire and grass.
    Rays,
}

impl ShadowType {
    pub const ALL: [ShadowType; 2] = [ShadowType::Maps, ShadowType::Rays];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            ShadowType::Maps => "maps",
            ShadowType::Rays => "rays",
        }
    }

    pub fn parse(value: &str) -> Option<ShadowType> {
        ShadowType::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// Where the light in the shade comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GiType {
    /// The game's own, baked for each place: its light of the surroundings
    /// and its reflection cube maps.
    Baked,
    /// Light probes about the viewer, each tracing rays (DDGI).
    #[default]
    Probes,
    /// Rays sent from every pixel's surface, the probes carrying the light
    /// bounced more than once.
    Rays,
}

impl GiType {
    pub const ALL: [GiType; 3] = [GiType::Baked, GiType::Probes, GiType::Rays];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            GiType::Baked => "baked",
            GiType::Probes => "probes",
            GiType::Rays => "rays",
        }
    }

    pub fn parse(value: &str) -> Option<GiType> {
        GiType::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// How corners and crevices are darkened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Occlusion {
    Off,
    /// From the picture's depth, laid over the lit scene (the bridge's own,
    /// which works under the game's renderer too).
    #[default]
    Screen,
    /// By rays sent about each spot, on a graphics card that traces them.
    Rays,
}

impl Occlusion {
    pub const ALL: [Occlusion; 3] = [Occlusion::Off, Occlusion::Screen, Occlusion::Rays];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Occlusion::Off => "off",
            Occlusion::Screen => "screen",
            Occlusion::Rays => "rays",
        }
    }

    pub fn parse(value: &str) -> Option<Occlusion> {
        Occlusion::ALL.into_iter().find(|kind| kind.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// How much is spent on an effect that can be had cheaper, or not at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Level {
    Off,
    Low,
    #[default]
    Medium,
    High,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::Off, Level::Low, Level::Medium, Level::High];
    /// The levels of an effect that is switched on and off elsewhere.
    pub const ON: [Level; 3] = [Level::Low, Level::Medium, Level::High];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Level::Off => "off",
            Level::Low => "low",
            Level::Medium => "medium",
            Level::High => "high",
        }
    }

    pub fn parse(value: &str) -> Option<Level> {
        Level::ALL.into_iter().find(|level| level.name().eq_ignore_ascii_case(value.trim()))
    }

    /// One of three numbers by the level, and 0 for off.
    pub fn pick(self, low: u32, medium: u32, high: u32) -> u32 {
        match self {
            Level::Off => 0,
            Level::Low => low,
            Level::Medium => medium,
            Level::High => high,
        }
    }
}

/// Where a kind of light comes from, for the bridge's override files
/// (`remake.ambient`, `remake.reflections`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Ambient {
    /// From our own sky alone.
    Sky,
    /// The game's own for each place.
    #[default]
    Game,
}

impl Ambient {
    pub const ALL: [Ambient; 2] = [Ambient::Sky, Ambient::Game];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Ambient::Sky => "sky",
            Ambient::Game => "game",
        }
    }

    pub fn parse(value: &str) -> Option<Ambient> {
        Ambient::ALL.into_iter().find(|ambient| ambient.name().eq_ignore_ascii_case(value.trim()))
    }
}

/// How fine our renderer's sun shadows are: the size of its shadow maps
/// (1024, 2048 or 4096 pixels a side, four of them) and how many taps soften
/// a shadow's edge; with [`ShadowType::Rays`], how many rays a pixel sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shadows {
    Low,
    Medium,
    #[default]
    High,
    /// As `High`, with more taps and the nearest map drawn tighter about
    /// the viewer.
    Ultra,
}

impl Shadows {
    pub const ALL: [Shadows; 4] = [Shadows::Low, Shadows::Medium, Shadows::High, Shadows::Ultra];

    /// As the settings file has it.
    pub fn name(self) -> &'static str {
        match self {
            Shadows::Low => "low",
            Shadows::Medium => "medium",
            Shadows::High => "high",
            Shadows::Ultra => "ultra",
        }
    }

    pub fn parse(value: &str) -> Option<Shadows> {
        Shadows::ALL.into_iter().find(|shadows| shadows.name().eq_ignore_ascii_case(value.trim()))
    }

    /// Rays towards the sun, in quarters of a ray a pixel (`na_render`'s
    /// `Occlusion::sun_rays`): two from one pixel in four, one from every
    /// pixel, two, three.
    pub fn sun_rays(self) -> u32 {
        match self {
            Shadows::Low => 2,
            Shadows::Medium => 4,
            Shadows::High => 8,
            Shadows::Ultra => 12,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Whether the world is drawn by our renderer.
    pub remake: bool,
    /// With `remake`: where the picture is split, as a share of the width.
    /// Left of it the game lights its world itself, right of it the world
    /// is ours. 0: ours everywhere.
    pub split: f32,
    /// With `remake`: how our picture is anti-aliased.
    pub anti_aliasing: AntiAliasing,
    /// With DLSS or FSR: how much smaller it is drawn.
    pub upscaling: Upscaling,
    /// With DLSS: its Ray Reconstruction (NVIDIA's denoiser for what rays
    /// light) in place of its own upscaling.
    pub ray_reconstruction: bool,
    /// From our renderer's light values to the game's: how bright our world
    /// is beside the game's characters.
    pub gain: f32,
    /// Our sky's light, as a share of what a real sky gives: how bright our
    /// shade is against our sun where the game gives no light of its own.
    pub ambient: f32,
    /// With `remake`: what casts the sun's shadows.
    pub shadow_type: ShadowType,
    /// With `remake`: how fine our sun shadows are, maps and rays alike.
    pub shadows: Shadows,
    /// With `remake`: whether the maps' shadows are filtered (soft edges
    /// that widen with the distance to what casts them) or hard.
    pub shadow_filtering: bool,
    /// With `remake`: the small shadows of what touches (a blade of grass,
    /// a foot), found in the picture's own depth, and how many steps each
    /// pixel's search takes.
    pub contact_shadows: Level,
    /// With `remake`: where the light in the shade comes from.
    pub gi_type: GiType,
    /// With probes or rays: how many rays each probe sends a frame (64, 128
    /// or 192).
    pub gi: Level,
    /// With probes or rays: how strongly what is lit throws its light
    /// about, as a multiple of what its colour says (1 is as in the real
    /// world, which beside the game's strong sun is hard to see).
    pub gi_bounce: f32,
    /// How corners and crevices are darkened.
    pub occlusion: Occlusion,
    /// How finely: more directions and steps on screen (2x4, 3x6, 4x8),
    /// more rays a pixel (1, 2, 4).
    pub occlusion_quality: Level,
    /// How dark: the openness found is raised to this (0 none, 1 as found).
    pub occlusion_strength: f32,
    /// With `remake`: volumetric fog or the game's classic one.
    pub fog_type: FogType,
    /// With the volumetric fog: how finely it and its shafts are worked
    /// out. `haze` is how thick it is.
    pub fog: Fog,
    /// How thick our fog is, as a multiple of the game's own for the place
    /// (or of the renderer's, where the game gives none): 2 hides twice as
    /// much by each distance, and doubles the sun's shafts in it.
    pub haze: f32,
    /// How far off our fog lies, as a multiple of where the game's does: 2
    /// puts off every bit of it to twice the distance.
    pub fog_distance: f32,
    /// How strong the sun's shafts in the air are, as a multiple of the
    /// game's own: 0 none. Apart from the fog's thickness, since the shafts
    /// are in air that hides nothing.
    pub light_shafts: f32,
    /// With `remake`: how detailed the models are.
    pub lod: Lod,
    /// With `remake`: what the trees are drawn as.
    pub trees: Trees,
    /// With `remake`: the game's bushes or the pack's generated ones.
    pub bushes: Plants,
    /// With `remake`: how the grass is grown.
    pub grass: Grass,
    /// With `grass`: what kind of grass.
    pub grass_kind: GrassKind,
    /// With `grass`: how many blades, as a multiple of what `grass` grows
    /// (0 none, 2 twice as many).
    pub grass_tall: f32,
    /// With `grass`: whether the blades near the eye are in the ray world
    /// (what the light in the shade, paths and reflections by rays meet), at
    /// some cost. "Grass in ray tracing".
    pub grass_rays: bool,
    /// With `remake`: the game's water or ours.
    pub water: Water,
    /// With our water: what stands and moves in it ripples it, light
    /// through it throws caustics on the bottom, and who waded is wet after
    /// ("Water effects 2D"); and its surface rises and sinks with its waves
    /// and sloshes ("Water effects 3D").
    pub water_ripples: bool,
    pub water_waves: bool,
    /// What surfaces mirror, and how finely (how rough a surface still
    /// mirrors by them, and how far).
    pub reflections: Reflections,
    pub reflection_quality: Level,
    /// Path tracing: the light in the shade, the sun's shadows, the
    /// occlusion and the reflections all by paths of light, at its own
    /// quality (in place of the settings for each of those).
    pub path_tracing: bool,
    pub path_tracing_quality: Level,
    /// Frames between the game's: our presenter shows frames at the
    /// monitor's rate.
    pub in_between: InBetween,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            remake: true,
            split: 0.0,
            anti_aliasing: AntiAliasing::Off,
            upscaling: Upscaling::Quality,
            ray_reconstruction: false,
            gain: 10.0,
            ambient: 0.25,
            shadow_type: ShadowType::Maps,
            shadows: Shadows::High,
            shadow_filtering: true,
            contact_shadows: Level::Medium,
            // DDGI is the base GI; the game's
            // baked light is the option, and what a card without rays gets.
            gi_type: GiType::Probes,
            gi: Level::Medium,
            gi_bounce: 2.0,
            occlusion: Occlusion::Screen,
            occlusion_quality: Level::Medium,
            occlusion_strength: 1.0,
            fog_type: FogType::Classic,
            fog: Fog::Medium,
            haze: 1.0,
            fog_distance: 1.0,
            light_shafts: 1.0,
            lod: Lod::Medium,
            trees: Trees::Original,
            bushes: Plants::Original,
            grass: Grass::Medium,
            grass_kind: GrassKind::Original,
            grass_tall: 1.0,
            grass_rays: true,
            water: Water::New,
            water_ripples: true,
            water_waves: true,
            reflections: Reflections::CubeMaps,
            reflection_quality: Level::Medium,
            path_tracing: false,
            path_tracing_quality: Level::Medium,
            in_between: InBetween::Off,
        }
    }
}

/// The ranges the numbers are kept to.
pub const SPLIT: (f32, f32) = (0.0, 1.0);
pub const GAIN: (f32, f32) = (0.5, 40.0);
pub const AMBIENT: (f32, f32) = (0.0, 2.0);
pub const HAZE: (f32, f32) = (0.0, 4.0);
pub const FOG_DISTANCE: (f32, f32) = (0.25, 4.0);
pub const LIGHT_SHAFTS: (f32, f32) = (0.0, 2.0);
pub const GRASS_DENSITY: (f32, f32) = (0.0, 2.0);
pub const GI_BOUNCE: (f32, f32) = (0.0, 4.0);
pub const OCCLUSION_STRENGTH: (f32, f32) = (0.0, 2.0);

fn switch(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Some(true),
        "off" | "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

fn number(value: &str, (low, high): (f32, f32)) -> Option<f32> {
    value.parse::<f32>().ok().filter(|n| n.is_finite()).map(|n| n.clamp(low, high))
}

/// What a file written before the menu was tidied says in its old keys,
/// worked into the new ones once the whole file is read, and only where it
/// has no new key for the same thing.
#[derive(Default)]
struct Older {
    ray_shadows: Option<Level>,
    ray_occlusion: Option<Level>,
    ambient_occlusion: Option<bool>,
    vegetation: Option<bool>,
    gi_off: bool,
    lod: Option<Lod>,
    level_of_detail: bool,
    fog_off: bool,
    shadow_type: bool,
    occlusion: bool,
    bushes: bool,
    /// Ray Reconstruction was once an anti-aliasing of its own.
    dlss_rr: bool,
}

impl Settings {
    /// Reads the file's text. Lines that aren't `key = value`, keys that
    /// aren't known and values that make no sense are passed over.
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        let mut older = Older::default();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default();
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
            let on = |into: &mut bool| {
                if let Some(v) = switch(value) {
                    *into = v;
                }
            };
            let amount = |into: &mut f32, range| {
                if let Some(v) = number(value, range) {
                    *into = v;
                }
            };
            // A level for an effect switched on and off elsewhere.
            let quality = |into: &mut Level| *into = Level::parse(value).filter(|level| *level != Level::Off).unwrap_or(*into);
            match key.as_str() {
                "remake" => on(&mut s.remake),
                "split" => amount(&mut s.split, SPLIT),
                "anti_aliasing" if value.eq_ignore_ascii_case("dlss_rr") => (s.anti_aliasing, older.dlss_rr) = (AntiAliasing::Dlss, true),
                "anti_aliasing" => s.anti_aliasing = AntiAliasing::parse(value).unwrap_or(s.anti_aliasing),
                "ray_reconstruction" => on(&mut s.ray_reconstruction),
                "upscaling" => s.upscaling = Upscaling::parse(value).unwrap_or(s.upscaling),
                "gain" => amount(&mut s.gain, GAIN),
                "ambient" => amount(&mut s.ambient, AMBIENT),
                "shadow_type" => {
                    older.shadow_type = true;
                    s.shadow_type = ShadowType::parse(value).unwrap_or(s.shadow_type);
                }
                "shadows" => s.shadows = Shadows::parse(value).unwrap_or(s.shadows),
                "shadow_filtering" => on(&mut s.shadow_filtering),
                "contact_shadows" => s.contact_shadows = Level::parse(value).unwrap_or(s.contact_shadows),
                // Path tracing was a kind of GI for a day.
                "gi_type" if value.trim().eq_ignore_ascii_case("path") => {
                    s.gi_type = GiType::Rays;
                    s.path_tracing = true;
                }
                "gi_type" => s.gi_type = GiType::parse(value).unwrap_or(s.gi_type),
                "gi" => {
                    older.gi_off |= Level::parse(value) == Some(Level::Off);
                    quality(&mut s.gi);
                }
                "gi_bounce" => amount(&mut s.gi_bounce, GI_BOUNCE),
                "occlusion" => {
                    older.occlusion = true;
                    s.occlusion = Occlusion::parse(value).unwrap_or(s.occlusion);
                }
                "occlusion_quality" => quality(&mut s.occlusion_quality),
                "occlusion_intensity" => amount(&mut s.occlusion_strength, OCCLUSION_STRENGTH),
                "fog_type" => s.fog_type = FogType::parse(value).unwrap_or(s.fog_type),
                "fog" => {
                    older.fog_off |= Fog::parse(value) == Some(Fog::Off);
                    s.fog = Fog::parse(value).filter(|fog| *fog != Fog::Off).unwrap_or(s.fog);
                }
                "haze" | "fog_density" => amount(&mut s.haze, HAZE),
                "fog_distance" => amount(&mut s.fog_distance, FOG_DISTANCE),
                "light_shafts" => amount(&mut s.light_shafts, LIGHT_SHAFTS),
                "level_of_detail" => {
                    older.level_of_detail = true;
                    s.lod = Lod::parse(value).unwrap_or(s.lod);
                }
                "trees" => s.trees = Trees::parse(value).unwrap_or(s.trees),
                "bushes" => {
                    older.bushes = true;
                    s.bushes = Plants::parse(value).unwrap_or(s.bushes);
                }
                "grass" => s.grass = Grass::parse(value).unwrap_or(s.grass),
                "grass_type" => s.grass_kind = GrassKind::parse(value).unwrap_or(s.grass_kind),
                "grass_tall_density" => amount(&mut s.grass_tall, GRASS_DENSITY),
                "grass_in_ray_tracing" => on(&mut s.grass_rays),
                "water" => s.water = Water::parse(value).unwrap_or(s.water),
                "in_between_frames" => s.in_between = InBetween::parse(value).unwrap_or(s.in_between),
                "water_effects_2d" => on(&mut s.water_ripples),
                "water_effects_3d" => on(&mut s.water_waves),
                "reflection_type" => s.reflections = Reflections::parse(value).unwrap_or(s.reflections),
                "reflection_quality" => s.reflection_quality = Level::parse(value).filter(|level| *level != Level::Off).unwrap_or(s.reflection_quality),
                "path_tracing" => on(&mut s.path_tracing),
                "path_tracing_quality" => s.path_tracing_quality = Level::parse(value).filter(|level| *level != Level::Off).unwrap_or(s.path_tracing_quality),
                // The keys of before.
                "ray_shadows" => older.ray_shadows = Level::parse(value),
                "ray_occlusion" => older.ray_occlusion = Level::parse(value),
                "ambient_occlusion" => older.ambient_occlusion = switch(value),
                "vegetation" => older.vegetation = switch(value),
                "lod" => older.lod = Lod::from_before(value),
                _ => {}
            }
        }
        if !older.shadow_type {
            if let Some(level) = older.ray_shadows {
                s.shadow_type = if level == Level::Off { ShadowType::Maps } else { ShadowType::Rays };
            }
        }
        if !older.occlusion {
            match (older.ray_occlusion, older.ambient_occlusion) {
                (Some(level), _) if level != Level::Off => (s.occlusion, s.occlusion_quality) = (Occlusion::Rays, level),
                (_, Some(on)) => s.occlusion = if on { Occlusion::Screen } else { Occlusion::Off },
                _ => {}
            }
        }
        if let Some(lod) = older.lod.filter(|_| !older.level_of_detail) {
            s.lod = lod;
        }
        if older.gi_off {
            s.gi_type = GiType::Baked;
        }
        s.ray_reconstruction |= older.dlss_rr;
        if older.fog_off {
            // The game's fog by distance: the classic fog is that.
            s.fog_type = FogType::Classic;
        }
        match (older.bushes, older.vegetation) {
            // It took the game's bushes and the game's grass.
            (false, Some(false)) => (s.bushes, s.grass) = (Plants::Original, Grass::Off),
            // And on, the remaster's bushes.
            (false, Some(true)) => s.bushes = Plants::Alternative,
            _ => {}
        }
        s
    }

    /// The file's text for these settings.
    pub fn to_text(&self) -> String {
        let on = |b: bool| if b { "on" } else { "off" };
        format!(
            "# NieR:Automata Remaster: settings the bridge reads while the game runs.\n\
             # Written by the in-game menu (F1); edit by hand if you like.\n\
             remake = {}\n\
             split = {}\n\
             anti_aliasing = {}\n\
             upscaling = {}\n\
             ray_reconstruction = {}\n\
             gain = {}\n\
             ambient = {}\n\
             shadow_type = {}\n\
             shadows = {}\n\
             shadow_filtering = {}\n\
             contact_shadows = {}\n\
             gi_type = {}\n\
             gi = {}\n\
             gi_bounce = {}\n\
             occlusion = {}\n\
             occlusion_quality = {}\n\
             occlusion_intensity = {}\n\
             fog_type = {}\n\
             fog = {}\n\
             fog_density = {}\n\
             fog_distance = {}\n\
             light_shafts = {}\n\
             level_of_detail = {}\n\
             trees = {}\n\
             bushes = {}\n\
             grass = {}\n\
             grass_type = {}\n\
             grass_tall_density = {}\n\
             grass_in_ray_tracing = {}\n\
             water = {}\n\
             water_effects_2d = {}\n\
             water_effects_3d = {}\n\
             reflection_type = {}\n\
             reflection_quality = {}\n\
             path_tracing = {}\n\
             path_tracing_quality = {}\n\
             in_between_frames = {}\n",
            on(self.remake),
            self.split,
            self.anti_aliasing.name(),
            self.upscaling.name(),
            on(self.ray_reconstruction),
            self.gain,
            self.ambient,
            self.shadow_type.name(),
            self.shadows.name(),
            on(self.shadow_filtering),
            self.contact_shadows.name(),
            self.gi_type.name(),
            self.gi.name(),
            self.gi_bounce,
            self.occlusion.name(),
            self.occlusion_quality.name(),
            self.occlusion_strength,
            self.fog_type.name(),
            self.fog.name(),
            self.haze,
            self.fog_distance,
            self.light_shafts,
            self.lod.name(),
            self.trees.name(),
            self.bushes.name(),
            self.grass.name(),
            self.grass_kind.name(),
            self.grass_tall,
            on(self.grass_rays),
            self.water.name(),
            on(self.water_ripples),
            on(self.water_waves),
            self.reflections.name(),
            self.reflection_quality.name(),
            on(self.path_tracing),
            self.path_tracing_quality.name(),
            self.in_between.name(),
        )
    }

    /// The settings in the file at `path`; the defaults if there is none.
    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path).map(|text| Settings::parse(&text)).unwrap_or_default()
    }

    /// Writes the file at `path`, whole or not at all: a reader never sees
    /// half of it.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let partial = path.with_extension("partial");
        std::fs::write(&partial, self.to_text())?;
        std::fs::rename(&partial, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_what_is_read() {
        let settings = Settings {
            remake: true,
            split: 0.5,
            anti_aliasing: AntiAliasing::Dlss,
            upscaling: Upscaling::UltraPerformance,
            ray_reconstruction: true,
            gain: 6.5,
            ambient: 0.4,
            shadow_type: ShadowType::Rays,
            shadows: Shadows::Low,
            shadow_filtering: false,
            contact_shadows: Level::Off,
            gi_type: GiType::Rays,
            gi: Level::High,
            gi_bounce: 3.5,
            occlusion: Occlusion::Rays,
            occlusion_quality: Level::Low,
            occlusion_strength: 1.5,
            fog_type: FogType::Classic,
            fog: Fog::High,
            haze: 2.0,
            fog_distance: 0.5,
            light_shafts: 1.25,
            lod: Lod::Ultra,
            trees: Trees::Upscaled,
            bushes: Plants::Original,
            grass: Grass::High,
            grass_kind: GrassKind::Original,
            grass_tall: 0.75,
            grass_rays: false,
            water: Water::Original,
            water_ripples: false,
            water_waves: true,
            reflections: Reflections::Screen,
            reflection_quality: Level::High,
            path_tracing: true,
            path_tracing_quality: Level::Low,
            in_between: InBetween::Predict,
        };
        assert_eq!(Settings::parse(&settings.to_text()), settings);
        assert_eq!(Settings::parse(&Settings::default().to_text()), Settings::default());
    }

    #[test]
    fn anything_missing_or_senseless_is_the_default() {
        assert_eq!(Settings::parse(""), Settings::default());
        let odd = Settings::parse("remake = maybe\nsplit = left\ngain = -3\nambient = 99\nwhatever = 4\nnot a setting\n# remake = on\ngi_type = PROBES  # shouted\n");
        let default = Settings::default();
        assert!(odd.remake, "neither on nor off, and a commented-out line: the default");
        assert_eq!(odd.split, default.split);
        assert_eq!(odd.gain, GAIN.0, "kept within its range");
        assert_eq!(odd.ambient, AMBIENT.1);
        assert_eq!(odd.gi_type, GiType::Probes);
        assert_eq!(Settings::parse("level_of_detail = LOW").lod, Lod::Low);
        assert_eq!(Settings::parse("level_of_detail = high\nlevel_of_detail = finest").lod, Lod::High, "not a level: what was there stays");
        assert_eq!(default.lod, Lod::Medium, "the game's own choice of level, unless asked");
        assert_eq!(Settings::parse("occlusion_quality = off").occlusion_quality, Level::Medium, "a quality is never off");
    }

    #[test]
    fn a_file_from_before_the_menu_was_tidied_says_what_it_did() {
        // A file as it was on 2026-10-26.
        let before = "remake = on\nambient_light = sky\nreflections = sky\nsky_occlusion = off\ncontact_shadows = off\nray_shadows = medium\nray_occlusion = high\n\
                      local_lights = high\nbounce = off\ngi = low\ngi_bounce = 4\ngi_type = rays\nvegetation = on\ntrees = original\nshadows = ultra\nfog = low\n\
                      fog_type = classic\nsmoothing = off\nleftovers = on\nambient_occlusion = off\nshadow_filter = off\npanel = off\n";
        let s = Settings::parse(before);
        assert_eq!((s.shadow_type, s.shadows), (ShadowType::Rays, Shadows::Ultra));
        assert_eq!((s.gi_type, s.gi, s.gi_bounce), (GiType::Rays, Level::Low, 4.0));
        assert_eq!((s.occlusion, s.occlusion_quality), (Occlusion::Rays, Level::High));
        assert_eq!((s.fog_type, s.fog), (FogType::Classic, Fog::Low));
        assert_eq!((s.trees, s.bushes, s.grass), (Trees::Original, Plants::Alternative, Grass::Medium));
        assert_eq!(Settings::parse("lod = ultra").lod, Lod::High, "one finer than the game's, as before");
        assert_eq!(Settings::parse("lod = high").lod, Lod::Medium, "the game's own");
        assert_eq!(Settings::parse("lod = ultra\nlevel_of_detail = low").lod, Lod::Low, "a new key wins");

        let s = Settings::parse("gi = off\ngi_type = probes\nambient_occlusion = on\nray_occlusion = off\nfog = off\nvegetation = off\ngrass = high\n");
        assert_eq!((s.gi_type, s.gi), (GiType::Baked, Level::Medium), "no GI was the game's light");
        assert_eq!(s.occlusion, Occlusion::Screen);
        assert_eq!((s.fog_type, s.fog), (FogType::Classic, Fog::Medium));
        assert_eq!((s.bushes, s.grass), (Plants::Original, Grass::Off), "no new vegetation was the game's bushes and grass");
        assert_eq!(Settings::parse("ray_shadows = high\nshadow_type = maps\n").shadow_type, ShadowType::Maps, "a new key wins");
    }

    #[test]
    fn path_tracing_and_reflections_are_read_again() {
        let s = Settings::parse("path_tracing = on\npath_tracing_quality = high\nreflection_type = ray_traced\nreflection_quality = high\n");
        assert_eq!((s.path_tracing, s.path_tracing_quality, s.reflections, s.reflection_quality), (true, Level::High, Reflections::Rays, Level::High));
        let s = Settings::parse("gi_type = path\n");
        assert_eq!((s.gi_type, s.path_tracing), (GiType::Rays, true), "a day's path-traced GI type is path tracing");
    }

    #[test]
    fn grass_kinds_are_numbered_as_the_renderer_has_them() {
        assert_eq!(GrassKind::Lush.number(), 0);
        assert_eq!(GrassKind::Dark.number(), 1);
        assert_eq!(GrassKind::Original.number(), 4, "grass.rs's ORIGINAL");
        assert_eq!(GrassKind::parse("tall_dark"), Some(GrassKind::Dark), "the old names still read");
        assert_eq!(GrassKind::Varied.number(), 5, "the shader's VARIED");
        for kind in GrassKind::ALL {
            assert_eq!(GrassKind::parse(kind.name()), Some(kind));
        }
        assert_eq!(Settings::parse("grass_type = tussock").grass_kind, GrassKind::Original, "a kind since taken out: the default");
    }

    #[test]
    fn a_file_is_saved_whole() {
        let path = std::env::temp_dir().join(format!("na_config_test_{}.txt", std::process::id()));
        let settings = Settings { remake: true, gain: 12.0, ..Settings::default() };
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);
        assert!(!path.with_extension("partial").exists());
        let _ = std::fs::remove_file(&path);
        assert_eq!(Settings::load(&path), Settings::default(), "no file: the defaults");
    }
}
