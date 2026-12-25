//! The remake view: the game's scene, drawn by our renderer, in the game's
//! own frame.
//!
//! [`scene`](crate::scene) says, every frame, where the game's camera is,
//! where its sun is, and which models it drew where. This module loads those
//! models from the game's own archives, on background threads and through
//! the same code as the viewer, and draws them with `na_render`: our sun and
//! sky, our shadows.
//!
//! **Who draws what.** The game draws its scene three times: a depth
//! pre-pass, the sun's shadow maps, then the lit scene. Of a model that is
//! ours (loaded, and drawn in a way we can follow), the game is kept from
//! drawing anything in the first and the third ([`decide`]): its draw calls
//! are still made, and read, but they reach no pixel. What isn't ours the
//! game draws as ever, depth and all.
//!
//! **How the picture gets in.** When the game's lit pass is over
//! ([`leaving_scene`]: it stops drawing into the lit scene's targets and
//! goes elsewhere), its draw calls have said everything about the frame, and
//! that is when ours is drawn: the whole lit scene, as scene-referred light,
//! with its depth in the game's terms, into textures both devices share.
//! One draw on the game's device then writes both into the game's lit scene
//! and depth buffer, tested "this or nearer" against what the game itself
//! drew there ([`crate::takeover`]). From then on the game goes on as if it
//! had drawn our picture itself: its sky shows where we drew nothing, and
//! what it draws next (effects, whatever is see-through, bloom, exposure,
//! tone mapping, the interface) is tested against our depth and laid over
//! our colour.
//!
//! So a pixel is ours or the game's whole: there is nowhere for the two
//! renderers' pictures of one thing to disagree. And the game's lighting of
//! what is ours isn't run at all, nor its rasterising of it.
//!
//! Of each model it draws the parts the game's lit pass drew that frame, no
//! more: of a world tile, only the pieces in view. That includes what the
//! game lays over its
//! scene by alpha (`g_Decal` materials: road damage, stains), which its
//! depth pre-pass never sees. The shadow maps get what the game has lately
//! put in its own, held a little while after the game stops ([`Casters`]):
//! our cascades are cached, and casters that came and went with every small
//! move of the game's would have them drawn afresh every frame.
//!
//! **Levels of detail.** The game's models come at up to four (`LOD0`, the
//! model in full, to `LOD3`), and the game picks one by distance: for a prop
//! whole, for a world tile piece by piece. What it picked shows in what it
//! drew, and we draw that level, or by the settings ([`View::lod`]) a
//! coarser or a finer one of the same meshes ([`na_render::lod`]): nothing
//! finer than `LOD2` or than `LOD1`, or one level finer than the game's, so
//! that each level reaches as far as the game's next. The distances
//! themselves stay the game's: nothing is drawn that the game doesn't draw
//! at all. And where the game swaps levels between one frame and the next,
//! ours takes a moment over it, both levels drawn through each other; so
//! does something that comes within the distance the game draws it at, or
//! leaves it ([`crate::lod`]). What is posed by bones gets the same, with
//! the bones of one level made to do for another ([`crate::bodies`]).
//!
//! **Replacement plants.** Where the pack has a generated tree or bush for
//! one of the game's (`pack/flora`), it is loaded beside
//! the game's model and, by the settings ([`View::flora`]), drawn in its
//! place: whole, at the level of detail the game picked for its own.
//!
//! Besides the scenery, each as the game draws it:
//!
//! * what the game draws many of at once (grass) stands wherever each of
//!   the game's instances does;
//! * plants bend in the game's wind, by the seeds the game bends them with:
//!   their leaves and blades, that is, the batches the game draws with a
//!   plant's shader, and not the trunk they hang on; and each by the seeds
//!   of its own draw ([`Winds`]), a tree's two kinds of leaves and a tile's
//!   ivy having each their own. Trees also lean a little in a wind of ours
//!   ([`lean`]), which the game's don't;
//! * characters, and everything else with bones, take the game's bone
//!   matrices for the frame.
//!
//! None of those hold still, so they are drawn into our shadow maps afresh:
//! the nearest every frame, the farther ones every few.
//!
//! **What the game still draws** is the thing to keep an eye on, so it is
//! counted ([`Census`], in the log every ten seconds) and can be painted
//! over ([`Action::Marked`]: the menu's "Mark leftovers"). A model the game
//! draws in a way we can't follow goes back to the game whole, with a line
//! in the log saying which and why.
//!
//! The game's light shafts are left out while the view is on: they are
//! worked out from the game's own depth pre-pass, which no longer holds
//! what is ours. What the game gives its shaft pass for the place is read
//! as it draws (and its drawing left out), and ours follow it.
//!
//! It is switched on in the settings (`remake = on`; the menu's "New
//! renderer"), which also say how it is set up ([`View`]). For scripts,
//! files in the dump folder override them: `remake.on` (which may hold up
//! to five numbers in the order of [`View`]'s fields), `remake.off`,
//! `remake.who` (mark leftovers), `remake.debug` (holding the name of one
//! of our renderer's views of its own workings: albedo, normal, mask,
//! shadow, layers, lod or sway), `remake.lod` (a level of detail's name in place
//! of the settings', and after it, if wanted, how many seconds a change of
//! level is to take), `remake.flora` (holding `on` or `off`: the pack's
//! replacement plants or the game's own) and `remake.onepass` (no depth
//! pre-pass of ours).
//!
//! On the game's render thread this module runs [`decide`], [`leaving_scene`]
//! and [`Remake::render`]. The renderer's pipelines are built, and every
//! model is read and uploaded, on threads of our own; a model is ours from
//! the frame after it has arrived.

use crate::config;
use crate::bodies::{self, Tracker};
use crate::lod::{Lods, Placing, State};
use crate::scene::{self, Camera, Light, Part, Placed, Posed, QuickMap, Sway};
use glam::{Mat4, Vec3};
use na_archive::GameData;
use na_config::{AntiAliasing, Fog, FogType, GiType, Grass, GrassKind, Level, Lod, Occlusion, Plants, Reflections, Settings, ShadowType, Shadows, Trees, Upscaling};
use na_formats::model::ModelAsset;
use na_formats::replace::Replacements;
use na_formats::textures::{TextureIndex, TextureLibrary};
use na_render::lod::Choice;
use na_render::grass::STAMPS;
use na_render::ripples::{PRINTS, STIRS};
use na_render::{DebugView, Depths, FogSettings, FrameParams, Shafts, GpuModel, GrassKit, GrassSettings, GrassStamp, Instances, WaterStir, WetPrint, Lawn, PosedDraw, Poses, Present, Renderer, Scale, ShadowSettings, SkyState, Smoothing, Turf, TurfSource};
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11DepthStencilState, ID3D11DeviceContext, ID3D11RasterizerState, D3D11_COMPARISON_EQUAL, D3D11_CULL_BACK, D3D11_DEPTH_STENCIL_DESC, D3D11_FILL_SOLID,
    D3D11_RASTERIZER_DESC,
};

/// The game's near plane, in metres.
const NEAR: f32 = 0.1;
/// How far in front of the camera the shadow cascades centre: about where
/// the character stands.
const FOCUS_AHEAD: f32 = 6.0;
/// Threads reading and uploading models.
const LOADERS: usize = 4;
/// How the view is set up: what `remake.on` says.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct View {
    /// Where the split is, as a share of the width: left of it the game's
    /// own world, right of it ours. 0: ours everywhere.
    pub split: f32,
    /// From our renderer's light values to the game's.
    pub gain: f32,
    /// Our sky's light, as a share of what the physics gives it. The game's
    /// shade is darker against its sun than a real sky's would be.
    pub ambient: f32,
    /// How thick our fog is, as a multiple of the game's own for the place.
    pub haze: f32,
    /// How far off it lies, as a multiple of where the game's does.
    pub fog_distance: f32,
    /// How strong the sun's shafts in the air are (0: none).
    pub shafts: f32,
    /// Whether the shade is lit by the game's own light of the surroundings
    /// where the game gives one, and not by our sky alone.
    pub ambient_game: bool,
    /// Whether what a surface mirrors is the game's cube maps of the place
    /// (else our sky).
    pub mirror_game: bool,
    /// How many taps a pixel asks how much sky it sees with, and how many
    /// steps its contact shadow's walk takes; 0 for neither.
    pub sky_taps: u32,
    pub contact_steps: u32,
    /// How many rays a pixel sends towards the sun, and how many about
    /// itself, where the device traces rays (0: none).
    pub sun_rays: u32,
    pub near_rays: u32,
    /// How dark what the rays about a pixel find makes it: their openness
    /// is raised to this.
    pub near_strength: f32,
    /// How many of the game's lamps shine at once, nearest first; 0 for
    /// none.
    pub lamps: u32,
    /// Bounced sunlight: samples a pixel (0: none), and how strong.
    pub bounce: (u32, f32),
    /// Light probes: rays each sends a frame (0: none), and how strongly
    /// what is lit throws its light about.
    pub gi: (u32, f32),
    /// With `gi`: from rays sent from every pixel, not from the probes.
    pub gi_rays: bool,
    /// With `gi_rays`: those rays traced as paths of so many bounces (0:
    /// one bounce, the probes for the rest).
    pub gi_path: u32,
    /// How our picture is anti-aliased, and whether it is drawn smaller and
    /// upscaled.
    pub smoothing: Smoothing,
    /// Reflections by rays: up to how rough a surface sends one, and how
    /// far (m). `None`: the cube maps.
    pub reflections: Option<[f32; 2]>,
    /// With `reflections`: from the screen (SSR), not by rays.
    pub screen_reflections: bool,
    /// How detailed the models are, against the game's own choice.
    pub lod: Lod,
    /// Whether the pack's plants may be drawn at all (`remake.flora`): off,
    /// the game's bushes and grass whatever `bushes` and `grass` say.
    pub flora: bool,
    /// Whether bushes are the pack's generated ones.
    pub bushes: bool,
    /// What the trees are drawn as.
    pub trees: Trees,
    /// With `flora`: how the grass is grown.
    pub grass: Grass,
    /// What kind of grass, and how many blades against what `grass` grows.
    pub grass_kind: GrassKind,
    pub grass_tall: f32,
    /// Whether the grass near the eye is in the ray world.
    pub grass_rays: bool,
    /// How fine our sun shadows are.
    pub shadows: Shadows,
    /// Whether the maps' shadows are filtered (soft) or hard.
    pub shadow_filter: bool,
    /// Fog with the sun in it, and how finely it is worked out.
    pub fog: Fog,
    /// The game's own fog by distance, with the shafts over it; else the
    /// fog in the air the sun lights.
    pub fog_classic: bool,
    /// The generated trees' leaves: colour gain (rgb) and how much light the
    /// inside of a crown keeps (w). See `na_render::FrameParams::leaves`.
    pub leaves: [f32; 4],
}

impl Default for View {
    /// The settings file's defaults. The gain is measured: ours are scaled
    /// so that sun and sky together light a white surface to about 1 / pi,
    /// the game's sun alone is 8 units strong, and at 10 our sunlit ground
    /// meets the game's across a split with no seam; our shade then matches
    /// the game's with a quarter of a real sky's light.
    fn default() -> View {
        View::from(&Settings::default())
    }
}

impl From<&Settings> for View {
    /// What the settings leave out is fixed: the game's light of the
    /// surroundings and its cube maps under whatever global illumination
    /// adds, all of the game's lamps, no sky occlusion or bounced sunlight
    /// of their own, no path tracing and no reflections by rays (the
    /// override files still reach them: [`View::with_rays`]).
    fn from(settings: &Settings) -> View {
        View::with_rays(settings, None, None)
    }
}

impl View {
    /// As the settings say, with path tracing at `path`'s quality and
    /// reflections by rays at `reflections`' (both taken out of the menu on
    /// 2026-10-27; `remake.pathtrace` and `remake.rayreflect` reach them).
    pub fn with_rays(settings: &Settings, path: Option<Level>, reflections: Option<Level>) -> View {
        // Path tracing is the shadows (rays), the occlusion (the paths
        // themselves) and the reflections as well as the light in the shade,
        // all by its own quality; and is denoised by DLSS Ray Reconstruction.
        let path = path.or(settings.path_tracing.then_some(settings.path_tracing_quality));
        // Reflections by the settings, unless an override file says rays.
        let screen_reflections = reflections.is_none() && settings.reflections == Reflections::Screen && !path.is_some();
        let reflections = reflections.or((settings.reflections != Reflections::CubeMaps).then_some(settings.reflection_quality));
        let traced = path.unwrap_or(Level::Medium);
        let path = path.is_some();
        let rays = settings.shadow_type == ShadowType::Rays || path;
        let probes = settings.gi_type != GiType::Baked || path;
        // The classic fog walks the air for the shafts alone, as finely
        // whatever the quality, and not at all with no shafts to walk for.
        let fog = match settings.fog_type {
            FogType::Volumetric => settings.fog,
            FogType::Classic if settings.light_shafts > 0.0 => Fog::Medium,
            FogType::Classic => Fog::Off,
        };
        View {
            split: settings.split,
            gain: settings.gain,
            ambient: settings.ambient,
            haze: settings.haze,
            fog_distance: settings.fog_distance,
            shafts: settings.light_shafts,
            ambient_game: true,
            mirror_game: true,
            sky_taps: 0,
            contact_steps: if path { 0 } else { settings.contact_shadows.pick(6, 10, 16) },
            sun_rays: match (path, rays) {
                (true, _) => traced.pick(4, 8, 12),
                (false, true) => settings.shadows.sun_rays(),
                _ => 0,
            },
            near_rays: if settings.occlusion == Occlusion::Rays && !path { settings.occlusion_quality.pick(1, 2, 4) } else { 0 },
            near_strength: settings.occlusion_strength,
            lamps: Level::High.pick(8, 16, 32),
            bounce: (0, 1.0),
            gi: (if probes { (if path { traced } else { settings.gi }).pick(64, 128, 192) } else { 0 }, settings.gi_bounce),
            gi_rays: settings.gi_type == GiType::Rays || path,
            // At most so many bounces (Russian roulette stops most paths
            // sooner).
            gi_path: if path { traced.pick(3, 4, 6) } else { 0 },
            // Low: only what is quite smooth, out to 60 m; high: all but
            // the roughest, out to 400 m.
            // With path tracing, what is smooth enough for what it mirrors
            // to show (on what is rougher, a ray's few hundredths of
            // reflected light is lost beside the rest, and cost the most).
            // Path traced, every surface at high (a cutoff past any
            // roughness), the reflections going on as paths themselves.
            reflections: if path {
                Some(match traced {
                    Level::Low => [0.55, 150.0],
                    Level::High => [2.0, 400.0],
                    _ => [0.85, 250.0],
                })
            } else {
                reflections.map(|quality| match quality {
                    Level::Low => [0.35, 60.0],
                    Level::High => [0.8, 400.0],
                    _ => [0.55, 150.0],
                })
            },
            screen_reflections,
            smoothing: {
                let scale = match settings.upscaling {
                    Upscaling::Native => Scale::Native,
                    Upscaling::Quality => Scale::Quality,
                    Upscaling::Balanced => Scale::Balanced,
                    Upscaling::Performance => Scale::Performance,
                    Upscaling::UltraPerformance => Scale::UltraPerformance,
                };
                // (Path tracing no longer forces Ray Reconstruction on:
                // picking it in the menu switches it on, and it can be
                // switched off again.)
                match settings.anti_aliasing {
                    AntiAliasing::Off => Smoothing::Off,
                    AntiAliasing::Taa => Smoothing::Taa,
                    AntiAliasing::Dlss if settings.ray_reconstruction => Smoothing::DlssRr(scale),
                    AntiAliasing::Dlss => Smoothing::Dlss(scale),
                    AntiAliasing::Fsr => Smoothing::Fsr(scale),
                }
            },
            lod: settings.lod,
            flora: true,
            bushes: settings.bushes == Plants::Alternative,
            trees: settings.trees,
            grass: settings.grass,
            grass_kind: settings.grass_kind,
            grass_tall: settings.grass_tall,
            grass_rays: settings.grass_rays,
            shadows: settings.shadows,
            shadow_filter: settings.shadow_filtering,
            fog,
            fog_classic: settings.fog_type == FogType::Classic,
            leaves: na_render::renderer::LEAVES,
        }
    }

    /// From the text of `remake.on`: up to five numbers, in the order of
    /// the first five fields (smoothing: 1 for on). What is missing or
    /// senseless keeps its default.
    pub fn parse(text: &str) -> View {
        let mut numbers = text.split_whitespace().map(|n| n.parse::<f32>().ok().filter(|n| n.is_finite()));
        let default = View::default();
        View {
            split: numbers.next().flatten().unwrap_or(default.split).clamp(0.0, 1.0),
            gain: numbers.next().flatten().filter(|gain| *gain > 0.0).unwrap_or(default.gain),
            ambient: numbers.next().flatten().filter(|ambient| *ambient >= 0.0).unwrap_or(default.ambient),
            haze: numbers.next().flatten().filter(|haze| *haze >= 0.0).unwrap_or(default.haze),
            fog_distance: default.fog_distance,
            shafts: default.shafts,
            ambient_game: default.ambient_game,
            mirror_game: default.mirror_game,
            sky_taps: default.sky_taps,
            contact_steps: default.contact_steps,
            sun_rays: default.sun_rays,
            near_rays: default.near_rays,
            near_strength: default.near_strength,
            lamps: default.lamps,
            bounce: default.bounce,
            gi: default.gi,
            gi_rays: default.gi_rays,
            gi_path: default.gi_path,
            smoothing: numbers.next().flatten().map_or(default.smoothing, |smoothing| if smoothing >= 0.5 { Smoothing::Taa } else { Smoothing::Off }),
            reflections: default.reflections,
            screen_reflections: default.screen_reflections,
            lod: default.lod,
            flora: default.flora,
            bushes: default.bushes,
            trees: default.trees,
            grass: default.grass,
            grass_kind: default.grass_kind,
            grass_tall: default.grass_tall,
            grass_rays: default.grass_rays,
            shadows: default.shadows,
            shadow_filter: default.shadow_filter,
            fog: default.fog,
            fog_classic: default.fog_classic,
            leaves: default.leaves,
        }
    }
}

/// What the lists are made for: when any of it changes they are made over.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
struct Detail {
    lod: Lod,
    /// Every level's instances apart, for the debug view that colours by
    /// level ([`DEBUG_DETAIL`]).
    marked: bool,
    /// Bushes are the pack's replacements, where it has them.
    flora: bool,
    /// What the trees are drawn as.
    trees: Trees,
    /// The game's patches of grass are grown as blades instead.
    grass: bool,
}

/// Whether a model (`bg/bg2043:bg2043.wmb`) is one of the game's trees
/// ([`na_formats::flora::TREES`]). Those it builds into its world tiles are
/// trees too (their replacements in the pack name the meshes they replace).
fn is_tree_model(name: &str) -> bool {
    let bundle = name.split(':').next().unwrap_or(name);
    bundle.strip_prefix("bg/").is_some_and(|stem| na_formats::flora::TREES.contains(&stem))
}

/// What some models are drawn as instead of themselves: the pack's
/// generated plants, and the game's trees with upscaled textures.
#[derive(Clone, Copy)]
struct Swaps<'a> {
    flora: &'a BTreeMap<u32, Box<GpuModel>>,
    upscaled: &'a BTreeMap<u32, Box<GpuModel>>,
    /// Whether bushes are the pack's, and what the trees are.
    bushes: bool,
    trees: Trees,
}

impl<'a> Swaps<'a> {
    fn get(&self, model: u32) -> Option<&'a GpuModel> {
        let flora = self.flora.get(&model);
        let tree = is_tree_model(scene::model_name(model)) || flora.is_some_and(|flora| !flora.replaces.is_empty());
        let swap = match (tree, self.trees) {
            (true, Trees::Generated) => flora,
            (true, Trees::Upscaled) => self.upscaled.get(&model),
            (true, Trees::Original) => None,
            (false, _) => flora.filter(|_| self.bushes),
        };
        swap.map(|model| &**model)
    }
}

/// How hard a body pushes the grass away from where it stands and presses
/// it down, as shares of a blade's height, and how far that reaches, in
/// metres: a metre and a half for someone of 2B's size, more by how far
/// apart its feet are, up to five for the biggest machines. (Half
/// this hardly showed. Before, a body pushed twice over, itself and its
/// wake on the same spot: 1.2 and 0.6.)
const GRASS_PUSH: f32 = 1.3;
const GRASS_PRESS: f32 = 0.75;
const GRASS_REACH: (f32, f32) = (1.5, 5.0);
/// Faster than this over the ground (m/s), and a body sweeps the grass its
/// way as it goes (a dash, a dodge); a weapon swung faster than this past
/// whoever holds it sweeps the grass the way it is swung, if it is swung
/// within so many metres of the ground (two was too few).
const GRASS_DASH: f32 = 5.0;
const GRASS_SWING: f32 = 6.0;
const GRASS_SWUNG: f32 = 4.0;
/// Coming down faster than this (m/s) and then stopping, a body sends a ring
/// out through the grass; so does a weapon brought down this fast at the
/// ground. A ring spreads out over so many seconds.
const GRASS_LANDING: f32 = 5.0;
const GRASS_SLAM: f32 = 8.0;
const GRASS_RING: f32 = 0.45;
/// How hard a body in the water pushes it down (m/s, a second): always,
/// more for each metre a second it goes, by bobbing standing still, and
/// once as it comes down into it (for a fall of 10 m/s); and a weapon
/// swung through it, for each metre a second.
const WATER_STIR: f32 = 0.2;
const WATER_WAKE: f32 = 0.18;
const WATER_BOB: f32 = 0.3;
const WATER_SPLASH: f32 = 1.0;
const WATER_SWING: f32 = 0.14;
/// How hard a body in the water pushes the swell down (the water itself,
/// sloshing: see ripples.rs), for each metre a second it goes, the more the
/// bigger it is; once as it comes down into it (for a fall of 10 m/s); and a
/// weapon brought down into it, once, and swung through it, for each metre a
/// second. How far a body's push on the swell reaches, as a share of its
/// ripples'.
const SWELL_WADE: f32 = 0.2;
const SWELL_SPLASH: f32 = 0.6;
const SWELL_SLAM: f32 = 0.5;
const SWELL_SWING: f32 = 0.08;
const SWELL_REACH: f32 = 1.2;
/// How long a body out of the water takes to dry, in seconds; how wet its
/// feet leave the ground, and how far a footprint reaches.
const BODY_DRIES: f32 = 40.0;
const FOOT_WET: f32 = 0.9;
const FOOT_REACH: f32 = 0.16;

/// A body that can tread the grass, this frame: which model, where (the
/// middle of its bones over the ground, at its lowest bone), how far its
/// feet are from that middle, how high its highest bone is, and its soles:
/// the lowest bone and, if there is one, the lowest a foot's width from it
/// as low (the foot on the ground, or both).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Body {
    model: u32,
    at: Vec3,
    feet: f32,
    top: f32,
    soles: [Option<Vec3>; 2],
}

/// A weapon this frame: which model, which of that model's draws this frame
/// (the first, the second...), and where each of its bones is.
#[derive(Debug, Clone, PartialEq)]
struct Held {
    model: u32,
    nth: u32,
    bones: Vec<Vec3>,
}

/// The bodies and the weapons of this frame's posed draws. One body for
/// each (draws of one model within a stride of one another are one body's).
/// Scenery posed by bones is no body, and neither are effects and items.
fn bodies(posed: &[Posed]) -> (Vec<Body>, Vec<Held>) {
    let mut found: Vec<Body> = Vec::new();
    let mut held: Vec<Held> = Vec::new();
    for draw in posed {
        let name = scene::model_name(draw.model);
        if ["bg/", "wd", "et/", "effect/", "it/"].iter().any(|kind| name.starts_with(kind)) || draw.rows.len() < 3 {
            continue;
        }
        // A bone's place is the last number of each of its three rows.
        let bones: Vec<Vec3> = draw.rows.chunks_exact(3).map(|rows| Vec3::new(rows[0][3], rows[1][3], rows[2][3])).filter(|at| at.is_finite()).collect();
        if bones.is_empty() {
            continue;
        }
        if name.starts_with("wp/") {
            let nth = held.iter().filter(|other| other.model == draw.model).count() as u32;
            held.push(Held { model: draw.model, nth, bones });
            continue;
        }
        let low = bones.iter().map(|at| at.y).fold(f32::MAX, f32::min);
        let top = bones.iter().map(|at| at.y).fold(f32::MIN, f32::max);
        let middle = bones.iter().sum::<Vec3>() / bones.len() as f32;
        let at = Vec3::new(middle.x, low, middle.z);
        // Its feet: the bones within knee height of its lowest.
        let feet = bones.iter().filter(|bone| bone.y < low + 0.6).map(|bone| (bone.x - at.x).hypot(bone.z - at.z)).fold(0.0, f32::max);
        let first = bones.iter().copied().min_by(|a, b| a.y.total_cmp(&b.y));
        let second = first.and_then(|first| bones.iter().copied().filter(|bone| bone.y < low + 0.12 && (bone.x - first.x).hypot(bone.z - first.z) > 0.15).min_by(|a, b| a.y.total_cmp(&b.y)));
        let soles = [first, second];
        match found.iter_mut().find(|other| other.model == draw.model && (other.at.x - at.x).hypot(other.at.z - at.z) < 1.2) {
            Some(other) => {
                if at.y < other.at.y {
                    other.soles = soles;
                }
                other.at.y = other.at.y.min(at.y);
                other.feet = other.feet.max(feet);
                other.top = other.top.max(top);
            }
            None => found.push(Body { model: draw.model, at, feet, top, soles }),
        }
    }
    (found, held)
}

/// A ring spreading out through the grass from where something came down:
/// how far it gets, how hard it pushes, and how long since it began.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Ring {
    at: Vec3,
    reach: f32,
    strength: f32,
    age: f32,
}

/// What bends the grass, kept from frame to frame: each body of the frame
/// before and how fast it was coming down, each weapon's bones then (for how
/// fast they go), and the rings still spreading. The grass itself remembers
/// where it was trodden (the renderer's map): this is only what is needed
/// to tell what moves how.
#[derive(Debug, Default)]
struct Trampling {
    bodies: Vec<Kept>,
    held: Vec<Held>,
    rings: Vec<Ring>,
    /// The number the next body to come is known by (from 1).
    next: u32,
}

/// A body as kept from frame to frame: as it was, how fast it was coming
/// down, the number its stirs carry (`WaterStir::push`'s last), whether it
/// was in water when last told, how wet it is (1 just out of the water,
/// drying to 0), and how high above its feet the water came.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Kept {
    body: Body,
    falling: f32,
    id: u32,
    in_water: bool,
    wet: f32,
    line: f32,
}

/// What [`Trampling::stamps`] gives for a frame.
struct Trodden {
    grass: [GrassStamp; STAMPS],
    stirs: [WaterStir; STIRS],
    prints: [WetPrint; PRINTS],
}

impl Trampling {
    /// This frame's stamps, `dt` seconds on from the last, the nearest to
    /// `eye` first: where each body stands (and the way it sweeps the grass
    /// if it dashes), each weapon swung low and fast, and the rings. And
    /// what stirs the water, if it is in water: each body (harder as it goes
    /// faster, and hard once as it comes down), each weapon swung through.
    /// `found` is what the renderer last gave back of the water's height
    /// where each body's stir was (`Renderer::water_found`): who was in it
    /// is wet after, and their wet feet leave prints on the ground.
    fn stamps(&mut self, bodies: Vec<Body>, held: Vec<Held>, dt: f32, eye: Vec3, found: &[(u32, f32)]) -> Trodden {
        let dt = dt.max(1e-3);
        let mut stamps: Vec<GrassStamp> = Vec::new();
        let mut stirs: Vec<WaterStir> = Vec::new();
        let mut prints: Vec<WetPrint> = Vec::new();
        let mut was = std::mem::take(&mut self.bodies);
        let mut moving: Vec<(Body, Vec3)> = Vec::new();
        for body in bodies {
            // Itself the frame before: the nearest of its model within a
            // stride.
            let before = (0..was.len()).filter(|&i| was[i].body.model == body.model && was[i].body.at.distance(body.at) < 3.0).min_by(|&a, &b| was[a].body.at.distance_squared(body.at).total_cmp(&was[b].body.at.distance_squared(body.at)));
            let then = before.map(|i| was.swap_remove(i));
            let velocity = then.map_or(Vec3::ZERO, |then| (body.at - then.body.at) / dt);
            let falling = then.map_or(0.0, |then| then.falling);
            let mut kept = then.unwrap_or_else(|| {
                self.next += 1;
                Kept { body, falling: 0.0, id: self.next, in_water: false, wet: 0.0, line: 0.0 }
            });
            // In the water, as the renderer last said: wet up to where it
            // came; out of it, drying, and wet feet leave their prints.
            if let Some(&(_, level)) = found.iter().find(|(id, _)| *id == kept.id) {
                kept.in_water = body.at.y < level - 0.03 && body.top > level;
                if kept.in_water {
                    kept.wet = 1.0;
                    kept.line = kept.line.max(level - body.at.y);
                }
            }
            if !kept.in_water {
                kept.wet = (kept.wet - dt / BODY_DRIES).max(0.0);
                if kept.wet <= 0.0 {
                    kept.line = 0.0;
                }
                if kept.wet > 0.02 {
                    for sole in body.soles.into_iter().flatten() {
                        prints.push(WetPrint { at: [sole.x, sole.y, sole.z, FOOT_REACH], wet: [FOOT_WET * kept.wet.sqrt(), 0.0, 0.0, 0.0] });
                    }
                }
            }
            let reach = (1.2 + body.feet).clamp(GRASS_REACH.0, GRASS_REACH.1);
            let landed = falling < -GRASS_LANDING && velocity.y > -1.0;
            if landed {
                self.ring(body.at, 2.5 * reach, ((-falling - GRASS_LANDING) / 10.0 + 0.25).min(0.8));
            }
            let flat = Vec3::new(velocity.x, 0.0, velocity.z);
            let speed = flat.length();
            // In the water: a gentle bob standing, a wake going, a splash
            // coming down (one frame's push, by how fast it fell).
            let splash = if landed { WATER_SPLASH * (-falling / 10.0).min(1.5) / dt } else { 0.0 };
            // (2B's about a third of a metre; her swell's half a metre,
            // and as far again where it rises about her. Three times as far
            // moved a big chunk.)
            let ripples = (0.3 + 0.35 * body.feet).clamp(0.3, 1.8);
            let swell = if landed { SWELL_SPLASH * (-falling / 10.0).min(1.5) / dt } else { 0.0 };
            stirs.push(WaterStir {
                at: [body.at.x, body.at.y, body.at.z, ripples],
                push: [WATER_STIR + WATER_WAKE * speed.min(12.0) + splash, body.top.max(body.at.y + 0.3), WATER_BOB, kept.id as f32],
                swell: [SWELL_WADE * speed.min(12.0) * (1.0 + body.feet) + swell, (SWELL_REACH * ripples).min(3.0), 0.0, 0.0],
            });
            let (sweep, wider) = if speed > GRASS_DASH { (flat / speed * ((speed - GRASS_DASH) / 8.0).min(0.8), 1.5) } else { (Vec3::ZERO, 1.0) };
            stamps.push(GrassStamp { at: [body.at.x, body.at.y, body.at.z, reach * wider], push: [sweep.x, sweep.z, GRASS_PUSH, GRASS_PRESS], ring: [0.0; 4] });
            self.bodies.push(Kept { body, falling: velocity.y, ..kept });
            moving.push((body, velocity));
        }
        let was_held = std::mem::replace(&mut self.held, held);
        let (mut swung, mut slammed): (Vec<Vec3>, Vec<Vec3>) = (Vec::new(), Vec::new());
        for weapon in &self.held {
            let Some(then) = was_held.iter().find(|then| then.model == weapon.model && then.nth == weapon.nth && then.bones.len() == weapon.bones.len()) else {
                continue;
            };
            // Whoever holds it: the nearest body.
            let first = weapon.bones[0];
            let holder = moving.iter().filter(|(body, _)| (body.at.x - first.x).hypot(body.at.z - first.z) < 4.0).min_by(|a, b| a.0.at.distance_squared(first).total_cmp(&b.0.at.distance_squared(first)));
            let Some((holder, carried)) = holder else {
                continue;
            };
            // Its fastest bone, as it moves past its holder (a weapon on
            // someone's back goes as fast as they do, and sweeps nothing).
            // (A bone further in a frame than any swing is another weapon's
            // of the same model.)
            let fastest = weapon.bones.iter().zip(&then.bones).filter(|(now, then)| now.distance(**then) < 1.5).map(|(now, then)| (*now, (*now - *then) / dt - *carried)).max_by(|a, b| a.1.length_squared().total_cmp(&b.1.length_squared()));
            let Some((at, swing)) = fastest else {
                continue;
            };
            let above = at.y - holder.at.y;
            if above > GRASS_SWUNG {
                continue;
            }
            let ground = Vec3::new(at.x, holder.at.y, at.z);
            let flat = Vec3::new(swing.x, 0.0, swing.z);
            let speed = flat.length();
            // (A weapon drawn more than once in a frame sweeps once.)
            if speed > GRASS_SWING && !swung.iter().any(|other| other.distance(ground) < 0.3) {
                swung.push(ground);
                let low = 1.0 - 0.5 * (above / GRASS_SWUNG).clamp(0.0, 1.0);
                let sweep = flat / speed * (((speed - GRASS_SWING) / 10.0).min(0.8) * low);
                stamps.push(GrassStamp { at: [ground.x, ground.y, ground.z, (2.0 + 0.1 * speed).min(4.5)], push: [sweep.x, sweep.z, 0.3 * low, 0.2 * low], ring: [0.0; 4] });
            }
            if swing.y < -GRASS_SLAM && above < 0.6 {
                slammed.push(ground);
            }
            // Through the water (if that is where it is).
            let fast = swing.length();
            if fast > 3.0 {
                // Brought down into it hard, it heaves the water once.
                let heave = if swing.y < -GRASS_SLAM { SWELL_SLAM / dt } else { 0.0 };
                stirs.push(WaterStir { at: [at.x, at.y - 0.5, at.z, 0.6], push: [WATER_SWING * fast.min(20.0), at.y + 0.5, 0.0, 0.0], swell: [SWELL_SWING * fast.min(20.0) + heave, 1.5, 0.0, 0.0] });
            }
        }
        for ground in slammed {
            self.ring(ground, 3.5, 0.6);
        }
        for ring in &mut self.rings {
            ring.age += dt;
        }
        self.rings.retain(|ring| ring.age < GRASS_RING);
        for ring in &self.rings {
            // Out fast, then slower, and fading as it goes.
            let t = ring.age / GRASS_RING;
            let out = 0.5 + (ring.reach - 0.5) * (1.0 - (1.0 - t) * (1.0 - t));
            let left = ring.strength * (1.0 - t);
            stamps.push(GrassStamp { at: [ring.at.x, ring.at.y, ring.at.z, out], push: [0.0, 0.0, left, 0.3 * left], ring: [0.9, 0.0, 0.0, 0.0] });
        }
        // The map reaches 32 metres from the camera.
        stamps.retain(|stamp| Vec3::new(stamp.at[0], stamp.at[1], stamp.at[2]).distance(eye) < 40.0);
        stamps.sort_by(|a, b| Vec3::from_slice(&a.at[..3]).distance_squared(eye).total_cmp(&Vec3::from_slice(&b.at[..3]).distance_squared(eye)));
        let mut out = [GrassStamp::NONE; STAMPS];
        for (slot, stamp) in out.iter_mut().zip(stamps) {
            *slot = stamp;
        }
        // The ripples reach 25 metres from the camera.
        stirs.retain(|stir| Vec3::from_slice(&stir.at[..3]).distance(eye) < 30.0);
        stirs.sort_by(|a, b| Vec3::from_slice(&a.at[..3]).distance_squared(eye).total_cmp(&Vec3::from_slice(&b.at[..3]).distance_squared(eye)));
        let mut water = [WaterStir::NONE; STIRS];
        for (slot, stir) in water.iter_mut().zip(stirs) {
            *slot = stir;
        }
        // The wet ground's map reaches 16 metres from the camera.
        prints.retain(|print| Vec3::from_slice(&print.at[..3]).distance(eye) < 20.0);
        let mut wet = [WetPrint::NONE; PRINTS];
        for (slot, print) in wet.iter_mut().zip(prints) {
            *slot = print;
        }
        Trodden { grass: out, stirs: water, prints: wet }
    }

    /// How wet a draw of `model` whose bones are about `at` is, as its draw
    /// hands it to the shader (`body_wet` in model.wgsl: the height of the
    /// line the water left, in centimetres above 5000 metres down, and how
    /// wet in its fraction); 0 for dry. By the body of that model nearest it
    /// as last seen. The line sinks as it dries.
    fn wet_of(&self, model: u32, at: Vec3) -> f32 {
        let away = |kept: &Kept| (kept.body.at.x - at.x).hypot(kept.body.at.z - at.z);
        let near = self.bodies.iter().filter(|kept| kept.body.model == model && kept.wet > 0.01 && away(kept) < 1.5);
        let Some(kept) = near.min_by(|a, b| away(a).total_cmp(&away(b))) else {
            return 0.0;
        };
        let line = kept.body.at.y + kept.line * (0.35 + 0.65 * kept.wet);
        ((line + 5000.0) * 100.0).floor() + kept.wet.min(0.97)
    }

    /// A ring from `at`, unless one began there just now.
    fn ring(&mut self, at: Vec3, reach: f32, strength: f32) {
        if !self.rings.iter().any(|ring| ring.age < 0.3 && ring.at.distance(at) < 1.0) {
            self.rings.push(Ring { at, reach, strength, age: 0.0 });
        }
    }
}

/// What a metre of sunlit air adds to the game's picture where its light
/// shafts are worked out (`vledirectional.pso`): its `LightColor` for the
/// first stretch, 0.021, 0.0189, 0.0168 a step of three metres, in the City
/// Ruins by day. Only for when the game's shaft pass is drawn but what it
/// is given can't be read: other places differ (the Factory's is 0.009 a
/// metre and yellower), and are read as they come ([`game_shafts`]).
const GAME_SHAFT: [f32; 3] = [0.007, 0.0063, 0.0056];

/// What the game's fog cube was measured to hold at the Factory entrance, by
/// day: the game multiplies `g_FogColor` (white, there) by a cube map looked
/// up by direction. Measured on 2026-10-13 from what
/// the game's fog added to a shaded wall 50 m off, beside ours.
const FOG_CUBE: [f32; 3] = [0.47, 0.35, 0.27];

/// The game's own fog, for ours to be: its curve (none up to a distance,
/// then rising by so much a metre, to a power) and its colour in our
/// renderer's light units, which are the game's over `gain`. Where the game
/// has no fog (a rate of nothing: indoors its light buffer is mostly
/// zeroes) the curve says none anywhere, as the game's shaders work it
/// out; ours mustn't add a fog of its own there. `None` only where the
/// numbers aren't numbers.
fn game_fog(light: &Light, gain: f32) -> Option<([f32; 3], [f32; 3])> {
    let ([start, rate, power], colour) = light.fog();
    if ![start, rate, power].iter().chain(colour.iter()).all(|v| v.is_finite()) {
        return None;
    }
    let (rate, power) = if rate > 0.0 && power > 0.0 { (rate, power.clamp(0.2, 8.0)) } else { (0.0, 1.0) };
    Some(([start.max(0.0), rate, power], std::array::from_fn(|c| colour[c].max(0.0) * FOG_CUBE[c] / gain.max(1e-3))))
}

/// No light shafts at all.
const NO_SHAFTS: Shafts = Shafts { stretches: [([0.0; 2], [0.0; 3]); 4], count: 0, lobe: [1.0, 1.0, 0.0], air: None };

/// The game's light shafts as its shaft pass is given them, as our
/// renderer takes them: each stretch's light a metre of depth (a step's
/// over the step's length) in our units, the lobe turned to the way to the
/// sun, and how much air there is by depth. `None` where the numbers make
/// no sense.
fn game_shafts(game: &scene::GameShafts, gain: f32) -> Option<Shafts> {
    let n = &game.numbers;
    let count = (n[19].max(0.0) as u32).min(4);
    let mut stretches = [([0.0; 2], [0.0; 3]); 4];
    for (i, stretch) in stretches.iter_mut().enumerate().take(count as usize) {
        let ([near, far, steps], light) = ([n[i * 4], n[i * 4 + 1], n[i * 4 + 2]], [n[16 + i * 4], n[17 + i * 4], n[18 + i * 4]]);
        if far > near && steps > 0.0 {
            let per_metre = steps / (far - near) / gain.max(1e-3);
            *stretch = ([near.max(0.0), far.min(2000.0)], light.map(|c| c.max(0.0) * per_metre));
        }
    }
    // The game's lobe is x / |y + z cos|^1.5 with cos against the way the
    // light goes; ours takes the cosine against the way to the sun.
    let lobe = [n[36], n[37], n[38]];
    if !(lobe[0] > 0.0 && (lobe[1] - lobe[2].abs()).abs() > 1e-4) {
        return None;
    }
    let scale = n[35];
    let air = if game.simple {
        // As much air everywhere: in the light.
        for stretch in &mut stretches {
            stretch.1 = stretch.1.map(|c| c * n[40].max(0.0));
        }
        None
    } else {
        game.air.filter(|_| scale > 0.0).map(|air| (air, scale))
    };
    Some(Shafts { stretches, count, lobe, air })
}

/// What the grass settings have the renderer grow. As many blades at every
/// level (how many is the density setting's): the level is their
/// shadows. Low casts none; medium half the blades, into cascades forty
/// metres wide or less; high all of them, as far as blades cast at all.
/// (Measured in a field at slot 3's save, 2026-10-14, 341 placements in
/// view, with every blade then grown: all of them casting into every
/// cascade up to sixty-four metres was 16.4 ms of GPU a frame, half of
/// them up to forty 11.3 to 12.1; side by side the grass looked the same
/// but for its shadows' grain. Half the blades cast fully was 10.0.)
fn growth(grass: Grass, kind: GrassKind, tall: f32) -> GrassSettings {
    let (density, shadows) = match grass {
        Grass::Off => (0.0, false),
        Grass::Low => (0.5, false),
        Grass::Medium | Grass::High => (0.5, true),
    };
    let mut settings = GrassSettings { density, shadows, tall: tall.clamp(0.0, 2.0), kind: kind.number(), ..Default::default() };
    if grass == Grass::Medium {
        (settings.shadow_reach, settings.shadow_share) = (40.0, 0.5);
    }
    if let Some([reach, share]) = *GRASS_SHADOW.lock().unwrap_or_else(|e| e.into_inner()) {
        (settings.shadow_reach, settings.shadow_share) = (reach, share);
    }
    settings
}

/// See `casters.near` in `place`: 0 for off.
static NEAR_CASTERS: AtomicU8 = AtomicU8::new(0);

pub fn set_near_casters(mask: u8) {
    NEAR_CASTERS.store(mask, Ordering::Relaxed);
}

/// Set by `casters.log`: the next frame's casters near the camera, and
/// which of the game's shadow maps each was drawn into, into the log.
static SAY_CASTERS: AtomicBool = AtomicBool::new(false);

pub fn say_casters() {
    SAY_CASTERS.store(true, Ordering::Relaxed);
}

/// For trying out what the grass's shadows cost: the widest cascade it
/// casts into and the share of its blades there, from `grass.shadow` in the
/// dump folder (two numbers), while it exists.
static GRASS_SHADOW: Mutex<Option<[f32; 2]>> = Mutex::new(None);

pub fn set_grass_shadow(tried: Option<[f32; 2]>) {
    *GRASS_SHADOW.lock().unwrap_or_else(|e| e.into_inner()) = tried;
}

/// How far a replacement plant's leaves flutter, in metres: the game's wind
/// doesn't know them, so ours moves them (`model.wgsl`).
const FLUTTER: f32 = 0.011;

/// What a level-of-detail setting has the renderer pick: steps from the
/// game's own choice, one coarser, none, one or two finer.
fn choice(lod: Lod) -> Choice {
    match lod {
        Lod::Low => Choice { coarser: 1, ..Choice::default() },
        Lod::Medium => Choice::default(),
        Lod::High => Choice { finer: 1, ..Choice::default() },
        Lod::Ultra => Choice { finer: 2, ..Choice::default() },
    }
}

/// The setting a [`Choice`] is made for, by name.
fn choice_name(made: Choice) -> &'static str {
    [Lod::Low, Lod::Medium, Lod::High, Lod::Ultra].into_iter().find(|lod| choice(*lod) == made).map_or("?", |lod| lod.name())
}

/// How long a change of level of detail takes, in milliseconds, where
/// `remake.lod` says: `u32::MAX` for [`crate::lod::SECONDS`].
static FADE_MS: AtomicU32 = AtomicU32::new(u32::MAX);

/// Takes what `remake.lod` in the dump folder holds, if the file is there:
/// the name of a level of detail (low, medium, high or ultra) to draw at in
/// place of the settings', which is returned, and a number of seconds for a
/// change of level to take, for looking at one half-way. Either, both, or
/// neither.
pub fn scripted_lod(text: Option<&str>) -> Option<Lod> {
    let words = || text.unwrap_or_default().split_whitespace();
    let seconds = words().find_map(|word| word.parse::<f32>().ok()).filter(|seconds| seconds.is_finite() && *seconds >= 0.0);
    FADE_MS.store(seconds.map_or(u32::MAX, |seconds| (seconds.min(3600.0) * 1000.0) as u32), Ordering::Relaxed);
    words().find_map(Lod::parse)
}

fn fade_seconds() -> f32 {
    match FADE_MS.load(Ordering::Relaxed) {
        u32::MAX => crate::lod::SECONDS,
        ms => ms as f32 / 1000.0,
    }
}
/// Set while `remake.onepass` is in the dump folder: our renderer lights
/// everything it draws, with no depth pre-pass. For measuring what the
/// pre-pass is worth.
static ONE_PASS: AtomicBool = AtomicBool::new(false);

pub fn set_one_pass(one_pass: bool) {
    ONE_PASS.store(one_pass, Ordering::Relaxed);
}

/// Which of the renderer's views of its own workings is drawn in place of
/// the lit picture, as `remake.debug` in the dump folder names it: 0 for
/// none, the lit picture.
static DEBUG: AtomicU8 = AtomicU8::new(0);

/// The view that colours everything by its level of detail: the lists are
/// made for it, each level's instances apart.
const DEBUG_DETAIL: u8 = 6;

/// `name`: what `remake.debug` holds (albedo, normal, mask, shadow, layers,
/// lod, sway, cascades, gi, baked, direct, texels, near, reflect or water), if the file is there.
pub fn set_debug(name: Option<&str>) {
    let view = match name.map(str::trim) {
        Some("albedo") => 1,
        Some("normal") => 2,
        Some("mask") => 3,
        Some("shadow") => 4,
        Some("layers") => 5,
        Some("lod") => DEBUG_DETAIL,
        Some("sway") => 7,
        Some("cascades") => 8,
        Some("gi") => 9,
        Some("baked") => 10,
        Some("direct") => 11,
        Some("texels") => 12,
        Some("near") => 13,
        Some("reflect") => 14,
        Some("water") => 15,
        Some("maskread") => 16,
        _ => 0,
    };
    DEBUG.store(view, Ordering::Relaxed);
}

/// Whether one of the debug views is drawn in place of the lit picture.
pub fn debugging() -> bool {
    DEBUG.load(Ordering::Relaxed) != 0
}

/// Frames still to have their sway seeds logged: `sway.log` in the dump
/// folder asks for a few.
static SWAY_LOG: AtomicU32 = AtomicU32::new(0);

/// Has the seeds of the first few swaying placements logged for the next
/// `frames` frames: do they go on smoothly from one frame to the next?
pub fn say_sways(frames: u32) {
    SWAY_LOG.store(frames, Ordering::Relaxed);
}

/// The format our picture is drawn in: scene-referred, like the game's own
/// scene colour.
pub const PICTURE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Where the sun is taken to be until the game has said.
const DEFAULT_SUN: Vec3 = Vec3::new(0.4, 0.8, 0.45);
/// The game's sun (`g_lightColor`) where our light was matched to the
/// game's: a clear day at the Factory entrance. Ours is as much stronger or
/// weaker, and as differently coloured, as the game's is from this.
const MATCHED_SUN: Vec3 = Vec3::new(8.0, 7.2, 6.4);
/// How much of the sky's light is left where the game has no sun at all:
/// indoors, where the game lights by lamps and light probes we don't have,
/// and a sky's worth of light would be far too much.
const SUNLESS_SKY: f32 = 0.12;
/// How many changes of scene a part stays a shadow caster for after the
/// game last drew it into its own shadow maps (about as many frames, while
/// anything is moving).
const CASTERS_KEPT: u64 = 30;
/// Likewise for what casts from the shadow map that is drawn afresh every
/// frame. A plant that sways, or one of a row drawn together, holds its
/// place and is kept as scenery is, a shorter while. What moves about, or
/// is bent by bones, is kept by its model: a part of it the game cast
/// lately is cast now, wherever the model is now. (The game draws these
/// into its own shadow maps in some frames and not in others. Taken as
/// they came, a tree's whole shadow was there one frame and gone the next.)
const FLEETING_KEPT: u64 = 12;
/// Changes of scene what the game has drawn of a placement ([`Looked`]) is
/// remembered without a look at it.
const HIDDEN_KEPT: u64 = 3600;
const ROAMING_KEPT: u64 = 8;
/// One frame in this many has its GPU time measured.
const TIMED_EVERY: u32 = 8;

/// `EffectShaderOcclusion.pso`: the game's test of whether a lens flare's
/// light is hidden. It reads the depth buffer, so ours must be in by then.
const OCCLUSION_TEST: u64 = 0xb312_a6a0_29d5_20f9;
/// `vleupsampling.pso`: the draw that adds the game's light shafts to the
/// lit scene. They are worked out from the game's depth pre-pass, which
/// with the view on holds none of what is ours, so they come out wrong;
/// they are left out until we draw shafts of our own.
const LIGHT_SHAFTS: u64 = 0x4dcd_619a_f595_b5bb;
/// The game's shaft pass itself: `vleparticletexture.pso` draws how much
/// shaft air there is by distance into a texture, `vledirectional.pso` (or
/// `vledirectionalsimple.pso`) walks the air with it. Ours does their work,
/// so they are left out too, after what they are given has been read
/// ([`scene::shafts_drawn`]).
const SHAFT_AIR: u64 = 0xc6a3_dd4d_b076_6b5b;
const SHAFT_WALK: u64 = 0x1319_d6eb_4b48_f971;
const SHAFT_WALK_SIMPLE: u64 = 0xdf9c_9079_c81b_2d84;

/// Which models are ours to draw this frame, a bit each: the ones the game
/// is kept from drawing. Set once a frame, when the picture of the frame
/// before has been drawn, so that the game's depth pre-pass, its lit pass
/// and our picture all go by the same list.
static OURS: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
/// 0: off. 1: what is ours is ours everywhere. 2: only right of the split.
static MODE: AtomicU8 = AtomicU8::new(0);
/// The split, as a share of the width (an `f32`'s bits).
static SPLIT: AtomicU32 = AtomicU32::new(0);
/// Whether the game's draws that are left to it are painted over, so that
/// they can't be missed (`remake.who` in the dump folder).
static WHO: AtomicBool = AtomicBool::new(false);

// The frame being drawn.
/// The game's draws left out so far, in its depth pre-pass and lit pass.
static TAKEN: AtomicU32 = AtomicU32::new(0);
/// Whether our picture has been put into the frame.
static PUT: AtomicBool = AtomicBool::new(false);
/// How many times the game has stopped drawing into the lit scene's
/// targets and gone elsewhere, having drawn something there.
static LEFT: AtomicU32 = AtomicU32::new(0);
/// The game's indexed draws into the lit scene's targets since it last
/// bound them. It binds them once before its depth pre-pass too, and draws
/// nothing: that isn't its lit pass ending.
static DRAWN_THERE: AtomicU32 = AtomicU32::new(0);
/// Draws of ours that came after the picture was in and counted on depth
/// the game was kept from drawing: holes.
static LATE: AtomicU32 = AtomicU32::new(0);
/// At which leaving of the lit scene's targets the picture is put in: the
/// first, unless that has turned out to be too early.
static PUT_AT: AtomicU32 = AtomicU32::new(1);
/// Since the last report: draws left out, frames in which some came too
/// late, and frames whose picture was never put in.
static TAKEN_TOTAL: AtomicU64 = AtomicU64::new(0);
static TROUBLE: (AtomicU32, AtomicU32) = (AtomicU32::new(0), AtomicU32::new(0));

/// One frame's count of who drew the lit scene: how many of the game's
/// draws were in our picture instead, and what it still drew itself.
#[derive(Default, Clone)]
struct Census {
    ours: u32,
    /// The game's own draws of models the scene knows, by model.
    theirs: BTreeMap<u32, u32>,
    /// Its draws of what the scene doesn't know, by vertex and pixel shader,
    /// and by why it doesn't ([`scene::last_why`]).
    unknown: BTreeMap<(String, String), u32>,
    why: [u32; scene::WHYS],
}

/// One frame in this many is counted; in a diagnostics run, one in
/// [`CENSUS_EVERY_IN_A_RUN`].
const CENSUS_EVERY: u32 = 120;
const CENSUS_EVERY_IN_A_RUN: u32 = 30;
/// Set for the whole of a frame that is being counted.
static COUNTING: AtomicBool = AtomicBool::new(false);
static FRAMES: AtomicU32 = AtomicU32::new(0);
/// Counts finished so far.
static CENSUSES: AtomicU32 = AtomicU32::new(0);
/// The count in progress, and the last one finished.
static CENSUS: Mutex<(Census, Option<Census>)> = Mutex::new((Census { ours: 0, theirs: BTreeMap::new(), unknown: BTreeMap::new(), why: [0; scene::WHYS] }, None));

fn census() -> std::sync::MutexGuard<'static, (Census, Option<Census>)> {
    CENSUS.lock().unwrap_or_else(|e| e.into_inner())
}

/// How one of the game's draw calls is to be made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// As the game asked.
    Game,
    /// Not at all: the model is in our picture.
    Skip,
    /// As the game asked, but only left of the split: right of it the
    /// model is in our picture.
    Left,
    /// As the game asked, but in a colour nobody can miss: something the
    /// game still draws that we should.
    Marked,
}

/// Switches the view: `None` is off, otherwise where the split is, as a
/// share of the width (0: none, what is ours is ours everywhere).
pub fn set_mode(split: Option<f32>) {
    let mode = match split {
        None => 0,
        Some(split) if split <= 0.0 => 1,
        Some(_) => 2,
    };
    SPLIT.store(split.unwrap_or(0.0).clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    if MODE.swap(mode, Ordering::Relaxed) != mode && mode == 0 {
        publish(std::iter::empty());
    }
}

pub fn set_who(on: bool) {
    WHO.store(on, Ordering::Relaxed);
}

#[inline]
pub fn on() -> bool {
    MODE.load(Ordering::Relaxed) != 0
}

/// The split's place in a picture `width` pixels wide; 0 without one.
pub fn split_at(width: u32) -> u32 {
    if MODE.load(Ordering::Relaxed) != 2 {
        return 0;
    }
    ((f32::from_bits(SPLIT.load(Ordering::Relaxed)) * width as f32).round() as u32).min(width)
}

/// Says which models are ours from the next frame on.
fn publish(models: impl Iterator<Item = u32>) {
    let mut bits = [0u64; 64];
    for model in models {
        if let Some(word) = bits.get_mut(model as usize / 64) {
            *word |= 1 << (model % 64);
        }
    }
    for (word, bits) in OURS.iter().zip(bits) {
        word.store(bits, Ordering::Relaxed);
    }
}

fn is_ours(model: u32) -> bool {
    OURS.get(model as usize / 64).is_some_and(|word| word.load(Ordering::Relaxed) & (1 << (model % 64)) != 0)
}

/// The models of ours that have water, and each one's water parts (first
/// index and count): the game draws its water after its lit pass, after
/// our picture is in, and those draws are kept from it, ours being in the
/// picture (`fs_water` in na_render's model.wgsl).
static WATERY: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
static WATER_PARTS: Mutex<BTreeMap<u32, Vec<(u32, u32, u32)>>> = Mutex::new(BTreeMap::new());
/// Whether a draw of the game's water has been kept from it yet (for the
/// log's once).
static WATER_TAKEN: AtomicBool = AtomicBool::new(false);
/// How many draws of a model with water, after the picture was in, weren't
/// taken for water (for the log's first few).
static WATER_MISSED: AtomicU32 = AtomicU32::new(0);

/// The water parts (first index, count) the game drew of each of our models
/// this frame, gathered as it draws them (after our picture is in): what
/// ours draws of each the next frame.
static WATER_DRAWN: Mutex<BTreeMap<u32, Vec<(u32, u32, u32)>>> = Mutex::new(BTreeMap::new());

/// Where the game had slid the textures of each water part it drew this
/// frame (vertex group, first index, then `g_UvOffset` and `g_UvOffsetDN`):
/// ours slides its own the same. (Taken from the materials' rates, measured
/// on the desert's sand, the waterfalls hardly moved where the game's pour,
/// 2026-11-03.)
static WATER_SLIDES: Mutex<BTreeMap<u32, Vec<(u32, u32, [f32; 8])>>> = Mutex::new(BTreeMap::new());

/// The sea's waves the game gave each water part it drew this frame (vertex
/// group, first index, then `vs_wtr02`'s five numbers): ours rises in the
/// same (`GpuModel::wave_water`, which leaves be what isn't the sea).
static WATER_WAVES: Mutex<BTreeMap<u32, Vec<(u32, u32, [f32; 20])>>> = Mutex::new(BTreeMap::new());
/// The models of ours that have sea, the frame before: only their water
/// draws are asked for waves.
static WAVY: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Says which of our models have water, and where in their indices.
fn publish_water(models: impl Iterator<Item = (u32, Vec<(u32, u32, u32)>)>) {
    let mut bits = [0u64; 64];
    let mut parts = WATER_PARTS.lock().unwrap_or_else(|e| e.into_inner());
    parts.clear();
    for (model, water) in models.filter(|(_, water)| !water.is_empty()) {
        if let Some(word) = bits.get_mut(model as usize / 64) {
            *word |= 1 << (model % 64);
        }
        parts.insert(model, water);
    }
    for (word, bits) in WATERY.iter().zip(bits) {
        word.store(bits, Ordering::Relaxed);
    }
}

/// Whether `count` indices from `start` of `model`'s vertex group `group`
/// are its water: all of them in its water parts. (The game draws
/// neighbouring parts of one material as one range, or a part's piece: as
/// often as not none of the model's own parts exactly, 2026-10-27.)
fn is_water(model: u32, group: u32, start: u32, count: u32) -> bool {
    WATERY.get(model as usize / 64).is_some_and(|word| word.load(Ordering::Relaxed) & (1 << (model % 64)) != 0)
        && count > 0
        && WATER_PARTS.lock().unwrap_or_else(|e| e.into_inner()).get(&model).is_some_and(|parts| {
            let end = start + count;
            parts.iter().filter(|part| part.0 == group).map(|&(_, s, c)| end.min(s + c).saturating_sub(start.max(s))).sum::<u32>() == count
        })
}

/// Called for a draw call of the game's that draws `model` (`count`
/// indices from `start`) somewhere the scene knows, in its depth pre-pass,
/// its shadow pass or its lit scene. Says how to make the draw.
pub unsafe fn decide(context: *mut c_void, model: u32, start: u32, count: u32) -> Action {
    use crate::shadows::Pass;
    let mode = MODE.load(Ordering::Relaxed);
    let pass = crate::shadows::pass();
    // Its water, which the game draws after the picture is in, in a pass
    // of its own: ours is in the picture already, and draws what the game
    // drew of it here (`WATER_DRAWN`). Asked before anything else.
    if mode != 0 && WATERY.get(model as usize / 64).is_some_and(|word| word.load(Ordering::Relaxed) & (1 << (model % 64)) != 0) {
        let group = crate::scene::last_group().unwrap_or(u32::MAX);
        if is_water(model, group, start, count) {
            WATER_DRAWN.lock().unwrap_or_else(|e| e.into_inner()).entry(model).or_default().push((group, start, count));
            if !WATER_TAKEN.swap(true, Ordering::Relaxed) {
                log!("remake view: the game's water is left out, ours being in the picture (first: {}, in a {pass:?} pass)", scene::model_name(model));
            }
            return if mode == 2 { Action::Left } else { Action::Skip };
        }
        // (What else of such a model the game draws after the picture is
        // in, the first few: water that wasn't known for water, as like
        // as not.)
        if PUT.load(Ordering::Relaxed) && WATER_MISSED.fetch_add(1, Ordering::Relaxed) < 6 {
            let parts = WATER_PARTS.lock().unwrap_or_else(|e| e.into_inner()).get(&model).cloned().unwrap_or_default();
            log!("remake view: {} drawn after the picture is in, not taken for water: vertex group {group}, indices {start} + {count}, a {pass:?} pass; its water parts (group, first, count): {parts:?}", scene::model_name(model));
        }
    }
    if mode == 0 || !matches!(pass, Pass::Depth | Pass::Colour) {
        return Action::Game;
    }
    if pass == Pass::Colour {
        DRAWN_THERE.fetch_add(1, Ordering::Relaxed);
    }
    let counting = pass == Pass::Colour && COUNTING.load(Ordering::Relaxed) && !PUT.load(Ordering::Relaxed);
    if !is_ours(model) {
        if counting {
            *census().0.theirs.entry(model).or_default() += 1;
        }
        // The sky and the like are the game's by choice: nothing to mark.
        return if WHO.load(Ordering::Relaxed) && pass == Pass::Colour && we_draw(scene::model_name(model)) { Action::Marked } else { Action::Game };
    }
    if PUT.load(Ordering::Relaxed) {
        // Too late for the picture. A blended draw over it is what the game
        // means; one that tests for depth of its own that the game was kept
        // from drawing is a hole.
        if pass == Pass::Colour && tests_equal(context) {
            LATE.fetch_add(1, Ordering::Relaxed);
        }
        return Action::Game;
    }
    TAKEN.fetch_add(1, Ordering::Relaxed);
    if counting {
        census().0.ours += 1;
    }
    if mode == 2 { Action::Left } else { Action::Skip }
}

/// Called for a draw call in the lit scene that the scene doesn't know.
pub unsafe fn unknown(context: *mut c_void) -> Action {
    if crate::shadows::pass() == crate::shadows::Pass::Colour {
        DRAWN_THERE.fetch_add(1, Ordering::Relaxed);
        // An effect's geometry is the game's to draw, and no leftover.
        let watching = WHO.load(Ordering::Relaxed) || COUNTING.load(Ordering::Relaxed);
        if watching && !crate::trace::bound_pixel_shades_scenery(context) {
            return Action::Game;
        }
        if COUNTING.load(Ordering::Relaxed) && !PUT.load(Ordering::Relaxed) {
            let shaders = crate::trace::bound_shaders(context);
            let mut census = census();
            *census.0.unknown.entry(shaders).or_default() += 1;
            census.0.why[scene::last_why()] += 1;
        }
    }
    if WHO.load(Ordering::Relaxed) && MODE.load(Ordering::Relaxed) != 0 && !PUT.load(Ordering::Relaxed) && crate::shadows::pass() == crate::shadows::Pass::Colour {
        Action::Marked
    } else {
        Action::Game
    }
}

/// Whether the depth test now set passes only what is already there: a
/// draw that follows a depth pre-pass.
unsafe fn tests_equal(context: *mut c_void) -> bool {
    let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&context) else { return false };
    let mut state: Option<ID3D11DepthStencilState> = None;
    context.OMGetDepthStencilState(Some(&mut state), None);
    state.is_some_and(|state| {
        let mut desc = D3D11_DEPTH_STENCIL_DESC::default();
        state.GetDesc(&mut desc);
        desc.DepthEnable.as_bool() && desc.DepthFunc == D3D11_COMPARISON_EQUAL
    })
}

/// The game's rasterizer states, each with a twin that also clips to the
/// scissor rectangle. Keyed by the state's address, and holding the state
/// so that the address stays its own.
static CLIPPED: Mutex<Vec<(usize, Option<ID3D11RasterizerState>, ID3D11RasterizerState)>> = Mutex::new(Vec::new());

/// Makes one of the game's draw calls left of the split only.
pub unsafe fn left_of_split(context: *mut c_void, draw: &dyn Fn()) {
    let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&context) else { return draw() };
    let (width, height) = crate::shadows::scene_size();
    let state = context.RSGetState().ok();
    let key = state.as_ref().map_or(0, |state| state.as_raw() as usize);
    let clipped = {
        let mut twins = CLIPPED.lock().unwrap_or_else(|e| e.into_inner());
        match twins.iter().find(|(of, ..)| *of == key) {
            Some((.., twin)) => Some(twin.clone()),
            None => {
                // No state set is D3D11's default one.
                let mut desc = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_BACK, DepthClipEnable: true.into(), ..Default::default() };
                if let Some(state) = &state {
                    state.GetDesc(&mut desc);
                }
                desc.ScissorEnable = true.into();
                let mut twin = None;
                let made = context.GetDevice().and_then(|device| device.CreateRasterizerState(&desc, Some(&mut twin)));
                match (made, twin) {
                    (Ok(()), Some(twin)) => {
                        twins.push((key, state.clone(), twin.clone()));
                        Some(twin)
                    }
                    _ => None,
                }
            }
        }
    };
    let Some(clipped) = clipped else { return draw() };
    let mut rects = [RECT::default(); 16];
    let mut count = rects.len() as u32;
    context.RSGetScissorRects(&mut count, Some(rects.as_mut_ptr()));
    context.RSSetState(&clipped);
    context.RSSetScissorRects(Some(&[RECT { left: 0, top: 0, right: split_at(width) as i32, bottom: height as i32 }]));
    draw();
    context.RSSetState(state.as_ref());
    context.RSSetScissorRects(Some(&rects[..(count as usize).min(rects.len())]));
}

/// Makes one of the game's draw calls in the colour that marks what the
/// game still draws.
pub unsafe fn marked(context: *mut c_void, draw: &dyn Fn()) {
    let Some(marker) = crate::bridge::marker() else { return draw() };
    let Some(context) = ID3D11DeviceContext::from_raw_borrowed(&context) else { return draw() };
    let mut game = None;
    context.PSGetShader(&mut game, None, None);
    crate::shaders::bind_unnoticed(context.as_raw(), marker);
    draw();
    crate::shaders::bind_unnoticed(context.as_raw(), game.as_ref().map_or(std::ptr::null_mut(), |shader| shader.as_raw()));
}

/// Draws our picture of the frame and puts it into the game's, if any of
/// the game's draws were left out for it and it isn't in yet.
unsafe fn put(context: *mut c_void) {
    if MODE.load(Ordering::Relaxed) == 0 || PUT.swap(true, Ordering::Relaxed) {
        return;
    }
    crate::bridge::render_in_place(context);
}

/// Called when the game is about to stop drawing into the lit scene's
/// targets: its lit pass is over, as a rule, and what follows (effects,
/// whatever is see-through, the image filters) belongs on top of ours.
pub unsafe fn leaving_scene(context: *mut c_void) {
    if MODE.load(Ordering::Relaxed) == 0 || PUT.load(Ordering::Relaxed) || DRAWN_THERE.swap(0, Ordering::Relaxed) == 0 {
        return;
    }
    if LEFT.fetch_add(1, Ordering::Relaxed) + 1 >= PUT_AT.load(Ordering::Relaxed) {
        put(context);
    }
}

/// True if the bridge wants to know when the game binds the shader with
/// this hash.
pub fn watches(hash: u64) -> bool {
    matches!(hash, OCCLUSION_TEST | LIGHT_SHAFTS | SHAFT_AIR | SHAFT_WALK | SHAFT_WALK_SIMPLE) || water_shader(hash)
}

/// The game's water pixel shaders (`ps_fp_wtr00`, `ps_fp_wtr01`,
/// `ps_fp_wtr02` and its other build): watched so that their draws are
/// looked at in whatever pass they come. (Once our picture is in, the
/// game's water pass passes for none the scene knows, and its water went
/// on being drawn over ours, 2026-10-27.)
const WATER_SHADERS: [u64; 4] = [0x111a_93aa_4809_885b, 0x2815_4db4_203f_020a, 0x38f4_8a1c_26e6_0b50, 0xf287_c2c9_bd03_a853];

/// Called for a draw made with one of the game's water shaders: whether to
/// leave it out (ours has the water), by the model and vertex group its
/// vertex buffer was recognised as. `None`: not water of ours.
pub unsafe fn water(context: *mut c_void, start: u32, count: u32) -> Option<Action> {
    let mode = MODE.load(Ordering::Relaxed);
    if mode == 0 {
        return None;
    }
    let context = windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext::from_raw_borrowed(&context)?;
    let mut bound: [Option<windows::Win32::Graphics::Direct3D11::ID3D11Buffer>; 1] = Default::default();
    context.IAGetVertexBuffers(0, 1, Some(bound.as_mut_ptr()), None, None);
    let tag = crate::scene::tag_of(bound[0].as_ref()?)?;
    let (model, group) = (tag.model, tag.group as u32);
    if !is_water(model, group, start, count) {
        if WATER_MISSED.fetch_add(1, Ordering::Relaxed) < 6 {
            let parts = WATER_PARTS.lock().unwrap_or_else(|e| e.into_inner()).get(&model).cloned();
            log!("remake view: a draw of the game's water not taken for ours: {} vertex group {group}, indices {start} + {count}; our water parts there (group, first, count): {parts:?}", scene::model_name(model));
        }
        return None;
    }
    WATER_DRAWN.lock().unwrap_or_else(|e| e.into_inner()).entry(model).or_default().push((group, start, count));
    if let Some(slides) = crate::scene::mesh_slides(context.as_raw()) {
        WATER_SLIDES.lock().unwrap_or_else(|e| e.into_inner()).entry(model).or_default().push((group, start, slides));
    }
    // (Only the sea's materials take them: read for any water, they are
    // some other buffer's numbers for the rest.)
    if WAVY.lock().unwrap_or_else(|e| e.into_inner()).contains(&model) {
        if let Some(waves) = crate::scene::sea_waves(context.as_raw()) {
            WATER_WAVES.lock().unwrap_or_else(|e| e.into_inner()).entry(model).or_default().push((group, start, waves));
        }
    }
    if !WATER_TAKEN.swap(true, Ordering::Relaxed) {
        log!("remake view: the game's water is left out, ours being in the picture (first: {})", scene::model_name(model));
    }
    Some(if mode == 2 { Action::Left } else { Action::Skip })
}

/// Whether ours draws the water (`fs_water` in na_render's model.wgsl) and
/// the game's is left out; else the game draws its own. Off since 2026-10-27: the game's tiles lay water planes over each
/// other and over dry banks, which its own shading hides and ours, with
/// reflections, showed stacked and cut. `remake.water` in the dump folder
/// turns ours on, for working on it.
static OUR_WATER: AtomicBool = AtomicBool::new(false);

pub fn ours_water() -> bool {
    OUR_WATER.load(Ordering::Relaxed)
}

/// Whether our water ripples (and caustics, and who waded is wet after),
/// and whether its surface rises and sinks with its waves: "Water effects
/// 2D" and "3D".
static WATER_RIPPLES: AtomicBool = AtomicBool::new(true);
static WATER_RISES: AtomicBool = AtomicBool::new(true);

pub fn set_water_effects(ripples: bool, waves: bool) {
    WATER_RIPPLES.store(ripples, Ordering::Relaxed);
    WATER_RISES.store(waves, Ordering::Relaxed);
}

pub fn set_ours_water(on: bool) {
    OUR_WATER.store(on, Ordering::Relaxed);
}

/// Whether `hash` is one of the game's water shaders.
pub fn water_shader(hash: u64) -> bool {
    WATER_SHADERS.contains(&hash)
}

/// Called before a draw made with one of the shaders [`watches`] names.
/// True if the draw is to be left out.
pub unsafe fn watched(context: *mut c_void, hash: u64) -> bool {
    if MODE.load(Ordering::Relaxed) == 0 {
        return false;
    }
    match hash {
        OCCLUSION_TEST => {
            if crate::shadows::pass() == crate::shadows::Pass::Colour {
                put(context);
            }
            false
        }
        // With a split the game's own half would lose its shafts too; they
        // are an addition to the whole picture, and go either way.
        LIGHT_SHAFTS => true,
        SHAFT_AIR => {
            scene::shaft_air_drawn(context);
            true
        }
        SHAFT_WALK | SHAFT_WALK_SIMPLE => {
            scene::shafts_drawn(context, hash == SHAFT_WALK_SIMPLE);
            true
        }
        _ => false,
    }
}

/// Called at every `Present`.
pub fn frame_ended() {
    let taken = TAKEN.swap(0, Ordering::Relaxed);
    let put = PUT.swap(false, Ordering::Relaxed);
    let late = LATE.swap(0, Ordering::Relaxed);
    LEFT.store(0, Ordering::Relaxed);
    DRAWN_THERE.store(0, Ordering::Relaxed);
    scene::shafts_frame_ended();
    if COUNTING.load(Ordering::Relaxed) {
        let mut census = census();
        census.1 = Some(std::mem::take(&mut census.0));
        CENSUSES.fetch_add(1, Ordering::Relaxed);
    }
    let every = if crate::diag::on() { CENSUS_EVERY_IN_A_RUN } else { CENSUS_EVERY };
    COUNTING.store(FRAMES.fetch_add(1, Ordering::Relaxed) % every == every - 1 && MODE.load(Ordering::Relaxed) != 0, Ordering::Relaxed);
    TAKEN_TOTAL.fetch_add(taken as u64, Ordering::Relaxed);
    if late > 0 {
        // The lit pass went on after we thought it over: wait longer.
        TROUBLE.0.fetch_add(1, Ordering::Relaxed);
        PUT_AT.fetch_add(1, Ordering::Relaxed);
    } else if taken > 0 && !put {
        // It never ended where we were waiting for it to.
        TROUBLE.1.fetch_add(1, Ordering::Relaxed);
        PUT_AT.store(1, Ordering::Relaxed);
    }
}

/// Whether the remake view draws `model` (`bundle path:file name`), or
/// leaves it to the game. It draws whatever the game draws lit, but for two
/// families. `bg/bga*`: `bga000` is the game's sky, a
/// sphere that follows the camera, and the sky is the game's still; the
/// rest are markers for gameplay areas. And `effect/*`, which are lit like
/// nothing else.
fn we_draw(model: &str) -> bool {
    !model.starts_with("bg/bga") && !model.starts_with("effect/") && !LEFT_AS_SEA.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|sea| sea == model)
}

/// Background models that carry the sea (`bg/` with `ps_fp_wtr02`), found
/// as they arrive: the game's, by choice, as its sky and its far sea
/// (`bg/bga002`) are. The prologue's `bg4410` holds its near sea, the
/// sea's wave layer and the cloud ceiling; after several tries at ours
/// (lit, seen through, reflecting) the game's is used
/// (2026-11-05). World tiles' water (`wd*`) stays ours.
static LEFT_AS_SEA: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A model is let go only when the graphics card's memory is short, and
/// then only one that hasn't been in the scene for this long (the longest
/// out first): or much less long when the memory is all but gone.
const UNLOADED_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
const UNLOADED_AFTER_AT_NEED: std::time::Duration = std::time::Duration::from_secs(5);
/// The shares of what the process may hold of the card's memory at which
/// models begin to be let go, and at which they are let go in haste.
const MEMORY_SHORT: f64 = 0.72;
const MEMORY_GONE: f64 = 0.88;

/// Whether `model` is scenery, which holds still: the world's tiles
/// (`wd1/g11021`) and what stands on them (`bg/bg0055`). Our shadow maps are
/// cached on the strength of it.
fn holds_still(model: &str) -> bool {
    model.starts_with("wd") || model.starts_with("bg/")
}

enum Slot {
    Loading,
    /// Read and uploaded, but the frame being drawn began without it: it is
    /// ours from the next.
    Arrived(Box<GpuModel>),
    Loaded(Box<GpuModel>),
    /// Couldn't be loaded.
    Broken,
    /// Not something the remake view draws: by choice ([`we_draw`]), or
    /// because the game draws it in a way we can't follow.
    LeftToTheGame,
}

/// Placements of one model that draw the same parts of it.
#[derive(Clone, PartialEq, Debug)]
struct Group {
    model: u32,
    parts: Vec<Part>,
    transforms: Vec<Mat4>,
    /// Which of the scene's placements these are, in the order of
    /// `transforms` (empty where nobody needs to know).
    sources: Vec<u32>,
    /// Batches the game hides on purpose, left out where the whole of the
    /// model casts (sorted; see [`Hidden`]); and the level the camera last
    /// drew each mesh at, by mesh, for it to cast at ([`GpuModel::whole_of`]).
    hidden: Vec<u32>,
    levels: Vec<(u32, u8)>,
    /// Batches the game casts into its far maps only: cast into ours alike
    /// (sorted; see [`Looked`]).
    far: Vec<u32>,
}

/// What the camera has made of each placement that stands still, by the
/// model and the bits of its row-major matrix: see [`Looked`].
type Hidden = HashMap<(u32, [u32; 16]), Looked>;

/// Of one placement: every batch the game has drawn of it so far, in either
/// pass (sorted); what it is never to cast, nor rays to meet, by that
/// ([`GpuModel::unknown_batches`]); the level the camera last drew each of
/// its meshes at (sorted by mesh); and the change of scene it was last
/// looked at in.
#[derive(Default, Clone, Debug)]
struct Looked {
    known: Vec<u32>,
    /// Of `known`, what the camera drew or the game cast into its near
    /// maps; and so what it casts into its far maps only (`far`).
    near: Vec<u32>,
    far: Vec<u32>,
    hidden: Vec<u32>,
    levels: Vec<(u32, u8)>,
    at: u64,
}

impl Looked {
    /// Works out `hidden` and `far` from what is known. Hidden besides: of
    /// a coarse tile, its stand-ins for the tiles the game draws as
    /// themselves now (`fine`, ascending). The game drew them when the
    /// fine tile was far off, so they were known; kept, they cast and met
    /// rays a hand's breadth from the fine tile's own surfaces: rooftops
    /// dark but for the tiles that stood above the stand-in's roof, a
    /// facade's ground floor shaded, and the near occlusion's angular
    /// patches on towers and cliffs (the fifth walk's bookmarks, every one
    /// of them, 2026-10-26).
    fn hide(&mut self, loaded: &GpuModel, fine: &[u32]) {
        let mut hidden = loaded.unknown_batches(&self.known);
        hidden.extend(loaded.stand_ins_for(|tile| fine.binary_search(&tile).is_ok()));
        hidden.sort_unstable();
        hidden.dedup();
        // Known, but not near: what isn't hidden by `known`, and is by `near`.
        let not_near = loaded.unknown_batches(&self.near);
        self.far = not_near.into_iter().filter(|batch| hidden.binary_search(batch).is_err()).collect();
        self.hidden = hidden;
    }
}

/// Placements gathered into groups by which parts of them are wanted:
/// those the camera sees, or (`cast`) those that cast shadows. Each comes
/// with its place in the scene's list. Sorted, so that two frames that drew
/// the same things give the same groups.
fn groups(placed: &[(u32, &Placed)], cast: bool) -> Vec<Group> {
    let mut groups: BTreeMap<(u32, &[Part]), (Vec<Mat4>, Vec<u32>)> = BTreeMap::new();
    for (index, placed) in placed {
        let parts = if cast { &placed.cast } else { &placed.seen };
        if !parts.is_empty() {
            let group = groups.entry((placed.model, parts)).or_default();
            // The game's matrices are row-major, glam's column-major.
            group.0.push(Mat4::from_cols_array(&placed.matrix).transpose());
            group.1.push(*index);
        }
    }
    groups.into_iter().map(|((model, parts), (transforms, sources))| Group { model, parts: parts.to_vec(), transforms, sources, hidden: Vec::new(), levels: Vec::new(), far: Vec::new() }).collect()
}

/// How a tree standing at `transform`, `height` tall in its own space, leans
/// in our wind `time` seconds in: how far its top is pushed over along the
/// world's x and z, in metres, and its height, for [`Instances::bend`]. The
/// game's trees don't move but for their leaves' flutter; ours lean a
/// little with a wind that blows the way the game's own blows its grass,
/// and sway about that lean, each in its own time, more in the gusts that
/// pass over them. About one part in a hundred and fifty of the tree's
/// height at most: a hand's breadth at the top of a tall one.
fn lean(transform: &Mat4, height: f32, time: f32) -> [f32; 4] {
    let at = transform.w_axis;
    let scale = transform.x_axis.truncate().length();
    // Trees a few metres apart are in the same gust, not in step.
    let own = at.x * 0.131 + at.z * 0.173;
    let gust = 0.5 + 0.5 * (time * 0.23 + own * 0.21).sin();
    let sway = 0.7 * (time * 1.07 + own).sin() + 0.3 * (time * 2.31 + own * 1.7).sin();
    let reach = height * scale * 0.0065 * (0.3 + 0.7 * gust) * (0.55 + 0.45 * sway);
    [WIND.x * reach, WIND.y * reach, height, 0.0]
}

/// The way our wind blows, along the world's x and z: the way the game's
/// own bends its grass (`g_randSeed3`).
const WIND: glam::Vec2 = glam::Vec2::new(0.7068, 0.7075);

/// What casts shadows: every part the game has lately drawn into its own
/// shadow maps, where it drew it.
///
/// "Lately", because the game's set isn't steady from frame to frame (its
/// cascades follow its camera, and each takes only what falls inside it),
/// while ours need the casters of a wider, slower-moving volume. A part
/// that moves leaves its old self behind for [`CASTERS_KEPT`] changes of
/// scene: a brief shadow where a door was, which a still world never shows.
#[derive(Default)]
struct Casters {
    /// (model, the bits of its row-major matrix) -> each part and the
    /// change of scene it was last cast in.
    lately: BTreeMap<(u32, [u32; 16]), BTreeMap<Part, u64>>,
    changes: u64,
}

impl Casters {
    /// Takes one frame's scenery, and gives the groups that cast now: what
    /// was cast within the last `kept` changes of scene. `sourced`: each
    /// group says which of the frame's placements its own are
    /// ([`Group::sources`]; [`NO_SOURCE`] for one the frame doesn't have).
    #[cfg(test)]
    fn note(&mut self, placed: &[(u32, &Placed)], kept: u64, sourced: bool) -> Vec<Group> {
        self.note_hiding(placed, kept, sourced, &Hidden::new())
    }

    /// [`Casters::note`], with what the game hides of each placement.
    fn note_hiding(&mut self, placed: &[(u32, &Placed)], kept: u64, sourced: bool, hidden: &Hidden) -> Vec<Group> {
        self.changes += 1;
        let now = self.changes;
        for (_, placed) in placed.iter().filter(|(_, placed)| !placed.cast.is_empty()) {
            let parts = self.lately.entry((placed.model, placed.matrix.map(f32::to_bits))).or_default();
            for &part in &placed.cast {
                parts.insert(part, now);
            }
        }
        self.lately.retain(|_, parts| {
            parts.retain(|_, last| now - *last <= kept);
            !parts.is_empty()
        });
        let here: HashMap<(u32, [u32; 16]), u32> =
            if sourced { placed.iter().map(|(index, placed)| ((placed.model, placed.matrix.map(f32::to_bits)), *index)).collect() } else { HashMap::new() };
        #[allow(clippy::type_complexity)]
        let mut groups: BTreeMap<(u32, Vec<Part>, Vec<u32>, Vec<(u32, u8)>, Vec<u32>), (Vec<Mat4>, Vec<u32>)> = BTreeMap::new();
        for (place, parts) in &self.lately {
            let transform = Mat4::from_cols_array(&place.1.map(f32::from_bits)).transpose();
            let looked = hidden.get(place).cloned().unwrap_or_default();
            let group = groups.entry((place.0, parts.keys().copied().collect(), looked.hidden, looked.levels, looked.far)).or_default();
            group.0.push(transform);
            if sourced {
                group.1.push(here.get(place).copied().unwrap_or(NO_SOURCE));
            }
        }
        groups.into_iter().map(|((model, parts, hidden, levels, far), (transforms, sources))| Group { model, parts, transforms, sources, hidden, levels, far }).collect()
    }
}

/// The GPU time of our frame: a timestamp written before it, one after, and
/// seven by the renderer between its parts, read back a few frames later.
/// Our commands run on a queue of their own while the game's wait for them,
/// so the time between the first and the last is ours.
struct GpuTimer {
    queries: wgpu::QuerySet,
    resolved: wgpu::Buffer,
    read: wgpu::Buffer,
    /// Nanoseconds per tick.
    period: f32,
    state: Timing,
    /// Frames until the next one is measured.
    wait: u32,
    // Since the last report: all of it, and its parts (the shadow maps, the
    // scene pass, the resolve, and what the bridge adds after).
    total_ms: f64,
    parts_ms: [f64; MARKS as usize - 1],
    samples: u32,
    /// The diagnostics run's number for the frame being measured.
    measuring: u64,
}

/// Timestamps per measured frame.
const MARKS: u32 = 12;
const MARK_BYTES: u64 = MARKS as u64 * 8;

enum Timing {
    Idle,
    /// The timestamps are in the frame's commands, not yet submitted.
    Written,
    /// Being read back; the flag is set when the buffer is mapped.
    Reading(Arc<AtomicBool>),
}

impl GpuTimer {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<GpuTimer> {
        let needed = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;
        if !device.features().contains(needed) {
            return None;
        }
        let buffer = |label, usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: MARK_BYTES, usage, mapped_at_creation: false });
        Some(GpuTimer {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor { label: Some("remake-timer"), ty: wgpu::QueryType::Timestamp, count: MARKS }),
            resolved: buffer("remake-timer", wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            read: buffer("remake-timer-read", wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
            period: queue.get_timestamp_period(),
            state: Timing::Idle,
            wait: 0,
            total_ms: 0.0,
            parts_ms: Default::default(),
            samples: 0,
            measuring: 0,
        })
    }

    /// Call before the frame's commands. True if this frame is measured,
    /// and [`GpuTimer::end`] should follow them.
    fn begin(&mut self, encoder: &mut wgpu::CommandEncoder) -> bool {
        if let Timing::Reading(mapped) = &self.state {
            if !mapped.load(Ordering::Acquire) {
                return false;
            }
            {
                let view = self.read.slice(..).get_mapped_range();
                let ticks: &[u64] = bytemuck::cast_slice(&view);
                if ticks.windows(2).all(|pair| pair[1] >= pair[0]) && ticks[MARKS as usize - 1] > ticks[0] {
                    let ms = |from: usize, to: usize| (ticks[to] - ticks[from]) as f64 * self.period as f64 / 1e6;
                    self.total_ms += ms(0, MARKS as usize - 1);
                    for (at, part) in self.parts_ms.iter_mut().enumerate() {
                        *part += ms(at, at + 1);
                    }
                    self.samples += 1;
                    let parts: Vec<f64> = (0..MARKS as usize - 1).map(|at| ms(at, at + 1)).collect();
                    crate::diag::gpu(self.measuring, ms(0, MARKS as usize - 1), &parts);
                }
            }
            self.read.unmap();
            self.state = Timing::Idle;
        }
        if !matches!(self.state, Timing::Idle) {
            return false;
        }
        if self.wait > 0 {
            self.wait -= 1;
            return false;
        }
        encoder.write_timestamp(&self.queries, 0);
        self.measuring = crate::diag::frame();
        true
    }

    fn end(&mut self, encoder: &mut wgpu::CommandEncoder) {
        encoder.write_timestamp(&self.queries, MARKS - 1);
        encoder.resolve_query_set(&self.queries, 0..MARKS, &self.resolved, 0);
        encoder.copy_buffer_to_buffer(&self.resolved, 0, &self.read, 0, MARK_BYTES);
        // A diagnostics run measures every frame it can.
        (self.state, self.wait) = (Timing::Written, if crate::diag::on() { 0 } else { TIMED_EVERY - 1 });
    }

    /// Call once the frame's commands have been submitted.
    fn submitted(&mut self) {
        if matches!(self.state, Timing::Written) {
            let mapped = Arc::new(AtomicBool::new(false));
            let flag = mapped.clone();
            self.read.slice(..).map_async(wgpu::MapMode::Read, move |result| flag.store(result.is_ok(), Ordering::Release));
            self.state = Timing::Reading(mapped);
        }
    }
}

/// One of the lists the renderer is given: what the camera sees, the
/// scenery that casts shadows, or the rest that does.
#[derive(Default)]
struct Drawn {
    /// What the game drew, as last heard.
    wanted: Vec<Group>,
    /// One per group whose model is loaded: the first `used` of these. The
    /// rest are spares, kept so that a change costs no new GPU buffers.
    built: Vec<Built>,
    used: usize,
    /// Parts that matched nothing in their model, at the last build, and
    /// the first such part of each model.
    unmatched: usize,
    misfits: Vec<(u32, Part)>,
    /// Builds since the last report.
    builds: u32,
    /// Builds in all; and the light maps' rects and the build the
    /// placements were last given theirs from ([`Drawn::light`]).
    built_ever: u64,
    light_given: (usize, u64),
    /// At the last build, of the meshes placed whose models have levels of
    /// detail: how many the game asked for at each level, and how many were
    /// drawn at each.
    asked: [u32; 4],
    drawn: [u32; 4],
    /// How many placements the last build drew: a placement drawn in two
    /// lots (its leaves apart from its trunk, or at two levels) is still
    /// one.
    placed: u32,
    /// The patches of grass that are grown as blades, by their model: where
    /// each stands.
    lawns: BTreeMap<u32, Lawn>,
    /// For the scenery's shadows (`Some` for that list): each placement the
    /// last build drew, by what it drew and where, with the world box it
    /// fills; and the boxes of those that came or went at the last build,
    /// for knowing which shadow maps to draw again.
    content: Option<HashMap<u64, (Vec3, Vec3)>>,
    changed: Vec<(Vec3, Vec3)>,
    /// While a build adds a group's lots: what the game hides of those
    /// placements, for the rays to leave out too; and whether the lot is of
    /// what the game casts into its far maps only.
    leaving: Vec<u32>,
    far_lot: bool,
}

struct Built {
    model: u32,
    /// These are instances of the model's replacement from the pack
    /// ([`Remake::flora`]), not of the game's own.
    flora: bool,
    instances: Instances,
    /// For what sways: which of the scene's placements these are, in
    /// order, and the material of the model they sway by ([`Winds`]).
    /// Empty, and [`NO_MATERIAL`], for what doesn't.
    sources: Vec<u32>,
    material: u32,
}

/// In place of a material, for instances that don't sway.
const NO_MATERIAL: u32 = u32::MAX;

/// This frame's wind: the seeds the game gave each draw of a plant, by which
/// placement it drew (its place in the scene's list) and which material of
/// the model; and by model and material alone, for a placement the game
/// draws without wind where we draw leaves (its stand-in for far away isn't
/// a plant; ours, at a finer level, is), which then sways as another does.
#[derive(Default)]
struct Winds {
    of_place: QuickMap<(u32, u32), [f32; 12]>,
    of_material: QuickMap<(u32, u32), [f32; 12]>,
}

/// In place of a place in the scene's list, for a placement that has none.
const NO_SOURCE: u32 = u32::MAX;

/// Placements that are changing (between two levels of detail, or coming
/// into view, or leaving it), by their model and what they draw meanwhile:
/// where they stand, how far each has come ([`Instances::fade`]), and which
/// of the scene's placements they are ([`NO_SOURCE`] for one that is none).
type Between = BTreeMap<(u32, Vec<u32>), (Vec<Mat4>, Vec<f32>, Vec<u32>)>;

impl Drawn {
    /// Takes the scene's groups. Returns whether they differ from the last.
    fn want(&mut self, wanted: Vec<Group>) -> bool {
        let changed = self.wanted != wanted;
        self.wanted = wanted;
        changed
    }

    /// Makes the instances for what is wanted, of the models that are
    /// loaded: each group's parts as its model's batches, at the levels of
    /// detail `choice` has. With `lods` (the camera's list), what is
    /// changing is drawn apart from what is steady: a placement whose level
    /// has just changed at both for a while, one that has just come into
    /// the game's distance through a pattern that fills, one that has just
    /// left it, from memory, through one that empties. `marked`: every
    /// level's instances apart, each marked with its level, for the debug
    /// view that colours by it.
    ///
    /// A model that has a replacement in `flora` is drawn as that: whole, at
    /// the level the game picked for it, whichever of its own parts the game
    /// drew. A model that has a turf in `turfs` isn't drawn as a model at
    /// all: where it stands is kept for the grass ([`Drawn::lawns`]).
    #[allow(clippy::too_many_arguments)]
    fn build(
        &mut self,
        device: &wgpu::Device,
        models: &BTreeMap<u32, Slot>,
        swaps: Swaps,
        turfs: Option<&BTreeMap<u32, Turf>>,
        choice: Choice,
        mut lods: Option<&mut Lods>,
        marked: bool,
        whole: bool,
    ) {
        (self.used, self.unmatched) = (0, 0);
        self.misfits.clear();
        self.builds += 1;
        self.built_ever += 1;
        (self.asked, self.drawn, self.placed) = Default::default();
        let before = self.content.as_mut().map(std::mem::take);
        let wanted = std::mem::take(&mut self.wanted);
        let mut between = Between::new();
        // Placements that weren't drawn last time: which of the tracker's
        // answers each waits for, and what it draws.
        let mut new: Vec<(usize, u32, Arc<[u32]>, Mat4, u32)> = Vec::new();
        let no_levels: Arc<[(u32, u8)]> = Arc::new([]);
        let mut patches: BTreeMap<u32, Vec<Mat4>> = BTreeMap::new();
        // A diagnostics run keeps an account of the camera's list by model:
        // what levels each has and was drawn at.
        let setting = (crate::diag::on() && lods.is_some()).then(|| choice_name(choice));
        for group in &wanted {
            let Some(Slot::Loaded(loaded)) = models.get(&group.model) else { continue };
            let places = group.transforms.len() as u64;
            // (`listed`: this is the group's own entry, not an addition to it.)
            let account = |kind: &'static str, listed: bool, with: &dyn Fn(&mut crate::diag::LodRow)| {
                if let Some(setting) = setting {
                    crate::diag::lod(group.model, setting, |row| {
                        if row.kind.is_empty() || kind != "scenery" {
                            row.kind = kind;
                        }
                        row.lists += listed as u32;
                        row.most_places = row.most_places.max(places as u32);
                        with(row);
                    });
                }
            };
            if turfs.is_some_and(|turfs| turfs.contains_key(&group.model)) {
                self.placed += group.transforms.len() as u32;
                patches.entry(group.model).or_default().extend_from_slice(&group.transforms);
                account("grass", true, &|_| {});
                continue;
            }
            let parts: Vec<(u32, u32, u32)> = group.parts.iter().map(|&(group, start, count)| (group as u32, start, count)).collect();
            let (picked, unmatched) = loaded.pick(&parts);
            // (For our shadows of what holds still: the whole model, not
            // only what the game cast of it, which has holes for ours: the
            // A2 save's apartment block let the sun into its rooms and onto
            // leaf cards in its shadow, 2026-10-20.)
            let picked = if whole { loaded.whole_of(&picked, &group.hidden, &group.levels) } else { picked };
            // The rays leave out what is hidden, and what is the far maps'.
            self.leaving = if whole {
                let mut leaving: Vec<u32> = group.hidden.iter().chain(&group.far).copied().collect();
                leaving.sort_unstable();
                leaving.dedup();
                leaving
            } else {
                Vec::new()
            };
            self.unmatched += unmatched;
            if unmatched > 0 && self.misfits.last().is_none_or(|(model, _)| *model != group.model) {
                let part = group.parts.iter().find(|&&(group, start, count)| loaded.pick(&[(group as u32, start, count)]).1 > 0);
                self.misfits.extend(part.map(|part| (group.model, *part)));
            }
            self.placed += group.transforms.len() as u32;
            let mut replacement = swaps.get(group.model);
            let mut picked = picked;
            // A replacement of some of the model's meshes (a tile's trees):
            // those of them the game drew are left out, and the trees drawn
            // in their place at the level the game had them at; the rest of
            // the model goes on as ever.
            if let Some(new) = replacement.filter(|new| !new.replaces.is_empty()) {
                let (theirs, kept): (Vec<u32>, Vec<u32>) = picked.iter().partition(|batch| new.replaces.binary_search(batch).is_ok());
                if !theirs.is_empty() {
                    // Drawn at the level the game had them at, whatever the setting.
                    account("scenery", picked.len() == theirs.len(), &|row| row.at_games_level += places);
                }
                if let Some(level) = loaded.levels.drawn(&theirs).iter().map(|(_, level)| *level).min() {
                    self.add_by_level(device, new, (group.model, true), new.levels.whole(level), &group.transforms, &[], &[], marked);
                } else if !theirs.is_empty() {
                    self.add_by_level(device, new, (group.model, true), new.levels.whole(u8::MAX), &group.transforms, &[], &[], marked);
                }
                picked = kept;
                replacement = None;
                if picked.is_empty() {
                    continue;
                }
            }
            let (loaded, picked, replaced) = match replacement {
                Some(new) => {
                    let level = loaded.levels.drawn(&picked).iter().map(|(_, level)| *level).min().unwrap_or(0);
                    (new, new.levels.whole(level), true)
                }
                None => (&**loaded, picked, false),
            };
            let levels = &loaded.levels;
            let mut drawn = no_levels.clone();
            let kind = if replaced { "replacement" } else { "scenery" };
            let chosen = if levels.many() {
                let chosen = levels.choose(&picked, choice);
                let at = levels.drawn(&chosen);
                let places = group.transforms.len() as u32;
                for &(_, level) in at.iter().filter(|(mesh, _)| levels.several(*mesh)) {
                    self.drawn[(level as usize).min(3)] += places;
                }
                for (_, level) in levels.drawn(&picked).into_iter().filter(|(mesh, _)| levels.several(*mesh)) {
                    self.asked[(level as usize).min(3)] += places;
                }
                account(kind, true, &|row| {
                    let places = places as u64;
                    row.levels |= levels.mask();
                    for &(mesh, level) in &at {
                        if !levels.several(mesh) {
                            row.single_meshes += places;
                            continue;
                        }
                        row.drawn[(level as usize).min(3)] += places;
                        if level < choice.finest {
                            row.nothing_coarser += places;
                        }
                    }
                    for (_, level) in levels.drawn(&picked).into_iter().filter(|(mesh, _)| levels.several(*mesh)) {
                        row.asked[(level as usize).min(3)] += places;
                    }
                    row.levelless += chosen.iter().filter(|batch| levels.of(**batch).is_none()).count() as u64 * places;
                });
                drawn = at.into();
                chosen
            } else {
                account(kind, true, &|row| {
                    row.levels |= levels.mask();
                    row.one_level += places;
                });
                picked
            };
            let Some(lods) = lods.as_deref_mut() else {
                // What the game casts far off only, in lots of its own that
                // only the far maps draw.
                let (far, near): (Vec<u32>, Vec<u32>) = chosen.iter().partition(|batch| group.far.binary_search(batch).is_ok());
                if !near.is_empty() {
                    self.add_by_level(device, loaded, (group.model, replaced), near, &group.transforms, &[], &group.sources, marked);
                }
                if !far.is_empty() {
                    self.far_lot = true;
                    self.add_by_level(device, loaded, (group.model, replaced), far, &group.transforms, &[], &group.sources, marked);
                    self.far_lot = false;
                }
                continue;
            };
            let batches: Arc<[u32]> = chosen.as_slice().into();
            let middle = (loaded.bounds.0 + loaded.bounds.1) * 0.5;
            let (mut steady, mut steady_sources) = (Vec::new(), Vec::new());
            for (i, transform) in group.transforms.iter().enumerate() {
                let source = group.sources.get(i).copied().unwrap_or(NO_SOURCE);
                let mut put = |batches: Vec<u32>, fade: f32| {
                    if !batches.is_empty() {
                        let (transforms, fades, sources) = between.entry((group.model, batches)).or_default();
                        transforms.push(*transform);
                        fades.push(fade);
                        sources.push(source);
                    }
                };
                match lods.place(Placing { model: group.model, transform, centre: transform.transform_point3(middle), levels: &drawn, batches: &batches }) {
                    State::Steady => {
                        steady.push(*transform);
                        steady_sources.push(source);
                    }
                    State::Coming(come) => put(chosen.clone(), come),
                    State::New(at) => new.push((at, group.model, batches.clone(), *transform, source)),
                    State::Changing(fades) => {
                        // What isn't changing, whole; each mesh that is, at
                        // both its levels.
                        let changing = |batch: &u32| levels.of(*batch).is_some_and(|(mesh, _)| fades.iter().any(|fade| fade.mesh == mesh));
                        put(chosen.iter().copied().filter(|batch| !changing(batch)).collect(), 0.0);
                        for fade in fades {
                            put(levels.at(fade.mesh, fade.to).collect(), fade.come);
                            put(levels.at(fade.mesh, fade.from).collect(), -fade.come);
                        }
                    }
                }
            }
            if !steady.is_empty() {
                self.add_by_level(device, loaded, (group.model, replaced), chosen, &steady, &[], &steady_sources, marked);
            }
        }
        self.leaving.clear();
        if let Some(lods) = lods {
            let (answers, ghosts) = lods.settle(|model| matches!(models.get(&model), Some(Slot::Loaded(_))));
            for (at, model, batches, transform, source) in new {
                let (transforms, fades, sources) = between.entry((model, batches.to_vec())).or_default();
                transforms.push(transform);
                fades.push(answers[at]);
                sources.push(source);
            }
            for ghost in ghosts {
                let (transforms, fades, sources) = between.entry((ghost.model, ghost.batches.to_vec())).or_default();
                transforms.push(ghost.transform);
                fades.push(-ghost.gone);
                sources.push(NO_SOURCE);
            }
        }
        for ((model, batches), (transforms, fades, sources)) in between {
            // What a placement of this model draws is its replacement's, if
            // it has one: the batches are numbered as that model's.
            match (swaps.get(model), models.get(&model)) {
                (Some(new), _) => self.add_by_level(device, new, (model, true), batches, &transforms, &fades, &sources, marked),
                (None, Some(Slot::Loaded(loaded))) => self.add_by_level(device, loaded, (model, false), batches, &transforms, &fades, &sources, marked),
                _ => {}
            }
        }
        if let (Some(before), Some(after)) = (before, &self.content) {
            self.changed = after.iter().filter(|(key, _)| !before.contains_key(key)).chain(before.iter().filter(|(key, _)| !after.contains_key(key))).map(|(_, bounds)| *bounds).collect();
        }
        // A model the game draws in two lots (two of its levels, say) has
        // its patches in both: each stands once.
        for lawn in self.lawns.values_mut() {
            lawn.set(device, &[]);
        }
        for (model, mut patches) in patches {
            patches.sort_by(|a, b| a.to_cols_array().partial_cmp(&b.to_cols_array()).unwrap_or(std::cmp::Ordering::Equal));
            patches.dedup();
            match self.lawns.get_mut(&model) {
                Some(lawn) => lawn.set(device, &patches),
                None => drop(self.lawns.insert(model, Lawn::new(device, &patches))),
            }
        }
        self.wanted = wanted;
    }

    /// The grass: each turf with where its patches are.
    fn grass<'a>(&'a self, turfs: &'a BTreeMap<u32, Turf>) -> Vec<(&'a Turf, &'a Lawn)> {
        self.lawns.iter().filter(|(_, lawn)| !lawn.is_empty()).filter_map(|(model, lawn)| turfs.get(model).map(|turf| (turf, lawn))).collect()
    }

    /// One lot of instances, or several: of `batches`, those of each plant
    /// material sway together, by that material's seeds ([`Drawn::sway`]);
    /// the rest, which the game draws with shaders that know no wind,
    /// stand still.
    #[allow(clippy::too_many_arguments)]
    fn add(&mut self, device: &wgpu::Device, loaded: &GpuModel, model: (u32, bool), batches: Vec<u32>, transforms: &[Mat4], fades: &[f32], sources: &[u32], mark: f32) {
        // A replacement plant isn't the game's wind's to move: see [`FLUTTER`].
        if sources.is_empty() || model.1 {
            return self.add_lot(device, model, batches, transforms, fades, &[], NO_MATERIAL, mark);
        }
        let (mut plants, mut rest): (Vec<(u32, Vec<u32>)>, Vec<u32>) = Default::default();
        for batch in batches {
            match (loaded.sway_material(batch), plants.last_mut()) {
                (Some(material), Some((last, of_last))) if *last == material => of_last.push(batch),
                (Some(material), _) => match plants.iter_mut().find(|(of, _)| *of == material) {
                    Some((_, of_material)) => of_material.push(batch),
                    None => plants.push((material, vec![batch])),
                },
                (None, _) => rest.push(batch),
            }
        }
        for (material, batches) in plants {
            self.add_lot(device, model, batches, transforms, fades, sources, material, mark);
        }
        if !rest.is_empty() {
            self.add_lot(device, model, rest, transforms, fades, &[], NO_MATERIAL, mark);
        }
    }

    /// One more lot of instances: `batches` of `model` at `transforms`.
    #[allow(clippy::too_many_arguments)]
    fn add_lot(&mut self, device: &wgpu::Device, (model, flora): (u32, bool), batches: Vec<u32>, transforms: &[Mat4], fades: &[f32], sources: &[u32], material: u32, mark: f32) {
        if self.used == self.built.len() {
            self.built.push(Built { model, flora, instances: Instances::new(device, transforms), sources: sources.to_vec(), material });
        } else {
            let built = &mut self.built[self.used];
            let same = (built.model, built.flora, built.material) == (model, flora, material);
            (built.model, built.flora, built.material) = (model, flora, material);
            built.instances.set(device, transforms);
            // A list that held another lot: what it held is no guide to
            // where these were.
            if !same {
                built.instances.unmoved();
            }
            built.sources.clear();
            built.sources.extend_from_slice(sources);
        }
        let instances = &mut self.built[self.used].instances;
        instances.pick(Some(batches));
        instances.leave_out(self.leaving.clone());
        instances.far_only(self.far_lot);
        instances.fade(fades);
        instances.mark(mark);
        // What isn't scenery moves about, and is lit as the game lights
        // such things.
        instances.measured(!flora && !holds_still(scene::model_name(model)));
        self.used += 1;
    }

    /// [`Drawn::add`]; with `marked`, one lot for each level of detail among
    /// `batches`, marked with it: what has only the one level isn't at any
    /// to speak of.
    #[allow(clippy::too_many_arguments)]
    fn add_by_level(&mut self, device: &wgpu::Device, loaded: &GpuModel, model: (u32, bool), batches: Vec<u32>, transforms: &[Mat4], fades: &[f32], sources: &[u32], marked: bool) {
        if let Some(content) = &mut self.content {
            use std::hash::{Hash, Hasher};
            let mut drawn = std::collections::hash_map::DefaultHasher::new();
            (model, &batches).hash(&mut drawn);
            for transform in transforms {
                let mut key = drawn.clone();
                transform.to_cols_array().map(f32::to_bits).hash(&mut key);
                let (centre, extent) = na_render::culling::transform_aabb(transform, loaded.bounds.0, loaded.bounds.1);
                content.insert(key.finish(), (centre - extent, centre + extent));
            }
        }
        if !marked {
            return self.add(device, loaded, model, batches, transforms, fades, sources, 0.0);
        }
        let levels = &loaded.levels;
        let mark_of = |batch: u32| levels.of(batch).filter(|(mesh, _)| levels.several(*mesh)).map_or(0, |(_, level)| level.min(3) + 1);
        for mark in 0..=4u8 {
            let of_level: Vec<u32> = batches.iter().copied().filter(|&batch| mark_of(batch) == mark).collect();
            if !of_level.is_empty() {
                self.add(device, loaded, model, of_level, transforms, fades, sources, mark as f32);
            }
        }
    }

    /// Gives each placement's batches their places in the game's light
    /// maps, from `rects` ([`scene::Snapshot::light_rects`]), when they or
    /// the placements have changed. The game draws a run of batches that
    /// share a material as one draw, its rect noted at the run's first
    /// index: a batch takes the rect of the draw that covers it. A batch at
    /// a level of detail the game didn't draw there takes the place of the
    /// same mesh's batches in the same material at a level it did, if those
    /// are all lit from one place. (A mesh's batches each have a place of
    /// their own. Until 2026-11-04 a batch the game drew in a run with the
    /// one before took any batch's of its mesh: a road in the shade was lit
    /// by the asphalt's place beside it, dark, with every crack in its
    /// normal map lit up.)
    fn light(&mut self, rects: &Arc<HashMap<scene::LightKey, scene::LightPlace>>, models: &BTreeMap<u32, Slot>) {
        let stamp = (Arc::as_ptr(rects) as usize, self.built_ever);
        if self.light_given == stamp {
            return;
        }
        self.light_given = stamp;
        // The draws' rects by model, vertex group and place, by first index.
        let mut runs: HashMap<(u32, u16, [i32; 3]), Vec<(u32, u32, [f32; 5])>> = HashMap::new();
        for (&(model, group, start, spot), &(rect, count)) in rects.iter() {
            runs.entry((model, group, spot)).or_default().push((start, count, rect));
        }
        for run in runs.values_mut() {
            run.sort_unstable_by_key(|&(start, ..)| start);
        }
        for built in &mut self.built[..self.used] {
            let loaded = match models.get(&built.model) {
                Some(Slot::Loaded(loaded)) if !built.flora => loaded,
                _ => continue,
            };
            let Some(picked) = built.instances.picked() else { continue };
            let levels = &loaded.levels;
            let light: Vec<Vec<(u32, na_render::model::LightRect)>> = built
                .instances
                .transforms()
                .iter()
                .map(|transform| {
                    let spot = transform.w_axis.truncate().to_array().map(|v| (v * 100.0).round() as i32);
                    let of = |batch: u32| {
                        let (group, start, count, _) = loaded.batch_part(batch)?;
                        let run = runs.get(&(built.model, group, spot))?;
                        let &(from, drew, rect) = run[..run.partition_point(|&(first, ..)| first <= start)].last()?;
                        (start + count <= from + drew).then_some(rect)
                    };
                    let mut found: Vec<(u32, na_render::model::LightRect)> = picked
                        .iter()
                        .filter_map(|&batch| {
                            let rect = of(batch).or_else(|| {
                                let (mesh, level) = levels.of(batch)?;
                                let material = loaded.batch_part(batch)?.3;
                                let mut lit = (0..4u8)
                                    .filter(|&other| other != level)
                                    .flat_map(|other| levels.at(mesh, other))
                                    .filter(|&sibling| loaded.batch_part(sibling).is_some_and(|part| part.3 == material))
                                    .filter_map(of);
                                let first = lit.next()?;
                                lit.all(|rect| rect == first).then_some(first)
                            })?;
                            Some((batch, na_render::model::LightRect { scale: [rect[0], rect[1]], offset: [rect[2], rect[3]], layer: rect[4], on: 1.0, unused: [0.0; 2] }))
                        })
                        .collect();
                    found.sort_unstable_by_key(|(batch, _)| *batch);
                    found
                })
                .collect();
            if light.iter().all(Vec::is_empty) {
                if !built.instances.light().is_empty() {
                    built.instances.set_light(Vec::new());
                }
                continue;
            }
            built.instances.set_light(light);
        }
    }

    /// Gives everything that sways its seeds for this frame.
    fn sway(&mut self, winds: &Winds) {
        for built in &mut self.built[..self.used] {
            if built.material == NO_MATERIAL {
                continue;
            }
            let other = winds.of_material.get(&(built.model, built.material));
            let seeds: Vec<[f32; 12]> = built.sources.iter().map(|source| winds.of_place.get(&(*source, built.material)).or(other).copied().unwrap_or_default()).collect();
            built.instances.sway(&seeds);
        }
    }

    /// Leans every tree in our own wind, `time` seconds in: see [`lean`].
    /// `tall` says how tall a model (or its replacement) stands, if it is a
    /// tree. A replacement's leaves flutter besides, tree or bush.
    fn bend(&mut self, time: f32, tall: impl Fn(u32, bool) -> Option<f32>) {
        for built in &mut self.built[..self.used] {
            let flutter = if built.flora { FLUTTER } else { 0.0 };
            let bends: Vec<[f32; 4]> = match tall(built.model, built.flora) {
                Some(height) => built.instances.transforms().iter().map(|transform| [lean(transform, height, time), [flutter; 4]]).map(|[lean, flutter]| [lean[0], lean[1], lean[2], flutter[3]]).collect(),
                None if built.flora => vec![[0.0, 0.0, 0.0, flutter]; built.instances.transforms().len()],
                None => continue,
            };
            built.instances.bend(&bends);
        }
    }

    fn list<'a>(&'a self, models: &'a BTreeMap<u32, Slot>, swaps: Swaps<'a>) -> Vec<(&'a GpuModel, &'a Instances)> {
        self.built[..self.used]
            .iter()
            .filter_map(|built| match (built.flora, models.get(&built.model)) {
                (true, _) => swaps.get(built.model).map(|new| (new, &built.instances)),
                (false, Some(Slot::Loaded(loaded))) => Some((&**loaded, &built.instances)),
                _ => None,
            })
            .collect()
    }

    fn models(&self) -> impl Iterator<Item = u32> + '_ {
        self.built[..self.used].iter().map(|built| built.model)
    }

    fn places(&self) -> u32 {
        self.placed
    }
}

/// What [`Remake::render`] draws a frame from, taken on the game's thread
/// as its lit pass ends ([`FrameInput::take`]): the render itself may run
/// on another thread while the game goes on to its next frame, when the
/// live values have moved on.
pub struct FrameInput {
    snapshot: Option<scene::Snapshot>,
    shafts: Result<Option<scene::GameShafts>, ()>,
    /// Of each model's water, what the game drew of it the frame before,
    /// how it slid its textures, and its waves.
    water_drawn: BTreeMap<u32, Vec<(u32, u32, u32)>>,
    water_slides: BTreeMap<u32, Vec<(u32, u32, [f32; 8])>>,
    water_waves: BTreeMap<u32, Vec<(u32, u32, [f32; 20])>>,
}

impl FrameInput {
    pub fn take() -> FrameInput {
        FrameInput {
            snapshot: scene::snapshot(),
            shafts: scene::game_shafts(),
            water_drawn: std::mem::take(&mut *WATER_DRAWN.lock().unwrap_or_else(|e| e.into_inner())),
            water_slides: std::mem::take(&mut *WATER_SLIDES.lock().unwrap_or_else(|e| e.into_inner())),
            water_waves: std::mem::take(&mut *WATER_WAVES.lock().unwrap_or_else(|e| e.into_inner())),
        }
    }

    /// Whether the game is drawing a world at all.
    pub fn has_world(&self) -> bool {
        self.snapshot.is_some()
    }
}

pub struct Remake {
    /// Arrives from the loader thread once its pipelines are built.
    renderer: Option<Renderer>,
    /// The game's light maps as shared with the bridge's device, until the
    /// renderer has them ([`Remake::set_light_maps`]); and whether it has.
    light_maps: Option<[wgpu::Texture; 2]>,
    light_maps_in: bool,
    renderer_arriving: Receiver<Renderer>,
    requests: Sender<u32>,
    results: Receiver<(u32, anyhow::Result<Arrival>)>,
    /// By the geometry index's model number.
    models: BTreeMap<u32, Slot>,
    generation: Option<u64>,
    seen: Drawn,
    cast: Drawn,
    /// The casters that don't hold still.
    fleeting: Drawn,
    casters: Casters,
    /// What the game hides of each still placement on purpose.
    hidden: Hidden,
    /// Of each fine world tile, by its number: the change of scene the game
    /// last drew it as itself in, and the one it last drew a coarse tile's
    /// stand-in for it in ([`GpuModel::stands_in`]). And the tiles it draws
    /// as themselves now (ascending), whose stand-ins neither cast nor meet
    /// rays ([`Looked::hide`]).
    tiles: HashMap<u32, (u64, u64)>,
    fine_tiles: Vec<u32>,
    /// What casts of the plants that sway or stand in rows; and of what
    /// moves about and of what bones bend, each part of a model with the
    /// frame the game last cast it in, and that count of frames.
    fleeting_casters: Casters,
    /// The scenery the game draws but doesn't cast, which casts ours by
    /// what the camera sees of it: its names, for the report.
    unshadowed: Vec<String>,
    roaming_cast: HashMap<(u32, Part), u64>,
    posed_cast: HashMap<(u32, Part), u64>,
    /// The last colour the game multiplied each part of a posed model by
    /// (its mesh colour, which dyes hair), for the frames it isn't known in.
    tints: HashMap<(u32, Part), [f32; 3]>,
    cast_frame: u64,
    posed_frame: u64,
    /// Every skinned model's bone rows as they were last posed, and when:
    /// where its vertices were in the frame before, for their motion.
    posed_before: BTreeMap<u32, Vec<[f32; 4]>>,
    posed_before_at: Option<Instant>,
    /// What each placement was last drawn as.
    lods: Lods,
    /// This frame's wind, and which material each swaying part of a model
    /// is (`None`: not whole batches of one plant material).
    winds: Winds,
    sway_materials: HashMap<(u32, Part), Option<u32>>,
    /// The same for what is posed by bones, by model.
    trackers: HashMap<u32, Tracker>,
    /// What was done about posed models' levels: changes begun since the
    /// last report, and the last frame's account.
    posed_changes: u32,
    posed_account: bodies::Account,
    /// The game's camera a frame ago, world to clip.
    last_camera: Option<Mat4>,
    /// What the lists were last made for.
    detail: Detail,
    /// The pack's replacement plants, by the game's model they stand in
    /// for: loaded with it.
    flora: BTreeMap<u32, Box<GpuModel>>,
    /// The game's trees with the pack's upscaled textures (its `trees`
    /// folder), where it has any for them.
    upscaled: BTreeMap<u32, Box<GpuModel>>,
    /// What the mods made of each loaded model's textures, and the mods'
    /// [`crate::mods::generation`] that was last looked at.
    chosen: HashMap<u32, Chosen>,
    mods_generation: u64,
    /// [`na_render::texture::changes`] as last bound.
    texture_changes: u64,
    /// The game's patches of grass, as roots to grow blades from: by the
    /// model, loaded with it.
    turfs: BTreeMap<u32, Turf>,
    /// Every skinned model in this frame's pose, and which of the draws
    /// are which model's.
    poses: Option<Poses>,
    posed: Vec<(u32, std::ops::Range<u32>)>,
    /// Which batches of a model each skinned draw's part is (`None`: not
    /// whole batches with bones).
    posed_batches: HashMap<(u32, Part), Option<Vec<u32>>>,
    /// When each model was last in the scene, the frame's own time, and
    /// when it was last looked for models to let go.
    used: HashMap<u32, std::time::Instant>,
    now: std::time::Instant,
    let_go_at: std::time::Instant,
    /// For the log: how many models have been let go.
    let_go: u32,
    /// What the game's process holds of the graphics card's memory and
    /// what it may, in megabytes, as the bridge last asked (0: not known).
    pub memory: (u64, u64),
    timer: Option<GpuTimer>,
    /// Set when the models that are ours have changed: the lists are made
    /// over.
    promoted: bool,
    last_frame: Option<Instant>,
    /// How long our own wind has been blowing, in seconds.
    wind_time: f32,
    /// The last frame's grass: how many patches, and how many blades they
    /// would have if every one were up close.
    grown: (u32, u64),
    /// The game's fog as last read (start, rate and power; colour), and what
    /// ours was made of it: how thick, and its colour in our units.
    fog_said: Option<(([f32; 3], [f32; 3]), bool, Option<[f32; 3]>)>,
    /// Which fog cubes, at which point of the fade between them, the
    /// renderer was last given; and whether the last frame's fog used them.
    fog_cube: Option<(usize, usize, u32)>,
    fog_cube_said: bool,
    /// The game's light shafts as last read.
    shafts_said: Result<Option<scene::GameShafts>, ()>,
    /// The game's light of the surroundings as last read, and whether ours
    /// took it.
    ambient_said: Option<[f32; scene::AMBIENT_FLOATS]>,
    ambient_used: bool,
    /// How many lamps the game had last frame (`None`: they couldn't be
    /// read), and how many of them ours lit.
    lamps_said: (Option<usize>, usize),
    /// How many of the scene's meshes without the sun's shadow have been
    /// given to the models, and those meshes by model.
    sunless_seen: usize,
    sunless_parts: HashMap<u32, Vec<Part>>,
    spots_said: (Option<usize>, usize),
    /// Which reading of the game's cube maps the renderer has, and for the
    /// log: how many cubes the game has here, how many of them ours uses,
    /// and whether for the light in the shade and for what is mirrored.
    cubes_given: std::collections::HashMap<u32, ([i32; 3], u64)>,
    cubes_said: (Option<usize>, usize, [bool; 2]),
    /// For the log: how many rays a pixel was to send towards the sun and
    /// about itself last frame.
    rays_said: (u32, u32),
    /// What has moved how over the grass lately.
    trampling: Trampling,
    logged_camera: bool,
    // Since the last report.
    frames: u32,
    cpu: Duration,
    /// Of that: making the lists, posing, and recording the frame.
    spent: [Duration; 3],
    /// For the diagnostics run: when each model still loading was asked
    /// for; which lists this frame made over (as [`crate::diag::Notes`]
    /// has them); the models let go as last told; the last count of who drew
    /// the scene that was written down, and how many counts in a row each
    /// model (or geometry the scene doesn't know, by its shaders) has been
    /// the game's; when a leftover was last pictured; and where and when the
    /// place was last told.
    asked_at: HashMap<u32, Instant>,
    rebuilt: u8,
    let_go_told: u32,
    census_told: u32,
    leftover_streaks: HashMap<u32, u32>,
    unknown_streaks: HashMap<String, u32>,
    leftover_pictured: Option<Instant>,
    place_told: Option<(Instant, Vec3)>,
}

/// What the loader sends back of a model: the model itself, its replacement
/// from the pack if it is a plant that has one, and its blades' roots if it
/// is a patch of grass.
struct Arrival {
    model: GpuModel,
    flora: Option<GpuModel>,
    upscaled: Option<GpuModel>,
    turf: Option<Turf>,
    chosen: Chosen,
    /// How long the loading took, and the bytes of texture it uploaded.
    work: Duration,
    texture_bytes: u64,
}

/// What the mods made of a model's textures: each texture's hashes
/// (`na_mods::keys`), with the file that stood in for it.
type Chosen = Vec<((Option<u32>, u64), Option<Arc<na_mods::Source>>)>;

/// Puts the mods' textures in place of the model's, where they have any
/// ([`crate::mods::resolver`]: the first mod that is on and has one).
fn apply_mods(asset: &mut ModelAsset, bundle: &str) -> Chosen {
    let resolver = crate::mods::resolver();
    asset
        .textures
        .values_mut()
        .map(|texture| {
            let keys = na_mods::keys(texture);
            let source = resolver.find(keys.0, keys.1).cloned();
            if let Some(source) = &source {
                match na_mods::load(source, texture) {
                    Ok(new) => *texture = new,
                    Err(e) => log!("remake view: {bundle}: {}: {e}", source.path.display()),
                }
            }
            (keys, source)
        })
        .collect()
}

/// Whether the mods would now settle `chosen` otherwise.
fn mods_changed(chosen: &Chosen, resolver: &na_mods::Resolver) -> bool {
    chosen.iter().any(|((crc, xxh), was)| resolver.find(*crc, *xxh) != was.as_ref())
}

/// Reads one model from the game's archives and puts it on the GPU.
#[allow(clippy::too_many_arguments)]
fn load(
    game: &GameData,
    library: &TextureLibrary,
    upscaled: &Replacements,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    materials: &na_render::Materials,
    kit: &GrassKit,
    model: u32,
) -> anyhow::Result<Arrival> {
    let started = Instant::now();
    let name = scene::model_name(model);
    let bundle = name.split(':').next().unwrap_or(name);
    let mut asset = ModelAsset::load(game, bundle)?;
    let own: Vec<u32> = asset.textures.keys().copied().collect();
    asset.resolve_missing(library);
    // Which texture is which before the mods' textures, for the
    // diagnostics run: a replaced one is another allocation.
    let before: BTreeMap<u32, usize> = asset.textures.iter().map(|(id, texture)| (*id, texture.data.as_ptr() as usize)).collect();
    let chosen = apply_mods(&mut asset, bundle);
    if crate::diag::on() {
        crate::diag::textures(bundle, &texture_rows(&asset, &own, &before, library));
    }
    let texture_bytes = asset.textures.values().map(|texture| texture.data.len() as u64).sum();
    let loaded = GpuModel::upload(device, queue, materials, &asset)?;
    // A tree of the game's once more, with its upscaled textures, if any of
    // them has been upscaled.
    let upscaled = if is_tree_model(name) && !upscaled.is_empty() {
        let mut retextured = ModelAsset::load(game, bundle)?;
        retextured.resolve_missing(library);
        match retextured.apply_replacements(upscaled) {
            0 => None,
            n => {
                log!("remake view: {bundle}: {n} textures upscaled");
                Some(GpuModel::upload(device, queue, materials, &retextured)?)
            }
        }
    } else {
        None
    };
    // A plant's replacement from the pack, if it has one there.
    let flora = config::pack_dir().map(|pack| pack.join("flora")).map(|folder| (folder.join(na_formats::flora::file_name(name)), folder)).filter(|(file, _)| file.exists());
    let flora = flora.and_then(|(file, folder)| {
        let made = std::fs::read(&file)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| na_formats::flora::Flora::parse(&bytes).map_err(anyhow::Error::from))
            .and_then(|flora| {
                // The game's great trees are its own design, whatever a file
                // in the pack says.
                anyhow::ensure!(!flora.replaces.iter().any(|mesh| mesh.to_ascii_lowercase().contains("bigtree")), "it would replace the game's great trees");
                let mut made = GpuModel::from_flora(device, queue, materials, &flora, &folder, bundle)?;
                made.replaces = loaded.batches_of(&flora.replaces);
                // Names that match nothing would have it replace the whole
                // model, which a tile's trees must never do.
                anyhow::ensure!(flora.replaces.is_empty() || !made.replaces.is_empty(), "it names {} meshes of the model, and none is there", flora.replaces.len());
                Ok(made)
            });
        made.map_err(|e| log!("remake view: {}'s replacement in {} can't be used: {e:#}", bundle, file.display())).ok()
    });
    // The colours a patch of grass is grown in are the game's own
    // textures', not the pack's: those decode on the CPU.
    let turf = na_render::grass::is_grass(name).then(|| ModelAsset::load(game, bundle).ok()).flatten().and_then(|mut plain| {
        plain.resolve_missing(library);
        TurfSource::from_model(&plain)
    });
    let turf = turf.map(|source| Turf::new(device, kit, &source));
    Ok(Arrival { model: loaded, flora, upscaled, turf, chosen, work: started.elapsed(), texture_bytes })
}

/// For the diagnostics run: every texture `asset`'s materials name, with
/// the slots it is in, where ours came from (`own` were in the model's own
/// pack) and what it is now; `before` holds where each one's pixels were
/// before the pack's replacements.
fn texture_rows(asset: &ModelAsset, own: &[u32], before: &BTreeMap<u32, usize>, library: &TextureLibrary) -> Vec<crate::diag::TexRow> {
    let mut slots: BTreeMap<u32, Vec<&str>> = BTreeMap::new();
    for material in &asset.wmb.materials {
        for (slot, id) in &material.textures {
            let named = slots.entry(*id).or_default();
            if !named.contains(&slot.as_str()) {
                named.push(slot);
            }
        }
    }
    slots
        .into_iter()
        .map(|(id, slots)| {
            let texture = asset.textures.get(&id);
            let source = match texture {
                None => "missing".to_owned(),
                Some(_) if own.contains(&id) => "own".to_owned(),
                Some(_) => library.index().bundle(id).unwrap_or("shared").to_owned(),
            };
            crate::diag::TexRow {
                id,
                slots: slots.join("|"),
                source,
                replaced: texture.is_some_and(|texture| before.get(&id).is_some_and(|was| *was != texture.data.as_ptr() as usize)),
                size: texture.map_or((0, 0), |texture| (texture.width, texture.height)),
                mips: texture.map_or(0, |texture| texture.mip_count),
                format: texture.map_or(String::new(), |texture| format!("{:?}", texture.format)),
            }
        })
        .collect()
}

/// The thread behind the remake view: builds the renderer, opens the game's
/// archives, then serves model requests until the view is dropped.
fn loader(
    device: wgpu::Device,
    queue: wgpu::Queue,
    format: wgpu::TextureFormat,
    renderer_ready: Sender<Renderer>,
    requests: Receiver<u32>,
    results: Sender<(u32, anyhow::Result<Arrival>)>,
) {
    let started = Instant::now();
    let renderer = Renderer::new(&device, &queue, format);
    let materials = renderer.materials.clone();
    let kit = renderer.grass.kit();
    log!("remake view: renderer built in {:.1} s", started.elapsed().as_secs_f32());
    if renderer_ready.send(renderer).is_err() {
        return;
    }

    let started = Instant::now();
    let Some(data) = config::data_dir() else { return log!("remake view: no game data folder found, so no models can be loaded") };
    let game = match GameData::open(&data) {
        Ok(game) => game,
        Err(e) => return log!("remake view: can't open the game data in {}: {e}", data.display()),
    };
    // The index of which archive holds which shared texture takes a while to
    // build, so it's kept beside the pack.
    let cache = config::pack_dir().unwrap_or_else(|| data.clone()).join("texture_index.txt");
    let library = TextureLibrary::new(&game, TextureIndex::load_or_build(&game, &cache));
    // The game's trees' upscaled textures: in the pack's `trees` folder, so
    // that they are drawn only when the trees are asked to be upscaled. (The
    // pack's other replacements come with the mods': `crate::mods`.)
    let upscaled = config::pack_dir().map(|pack| Replacements::scan(&pack.join("trees"))).unwrap_or_default();
    log!("remake view: {} upscaled tree textures", upscaled.len());
    log!(
        "remake view: game data open ({} files, {} shared textures indexed) in {:.1} s",
        game.file_count(),
        library.index().len(),
        started.elapsed().as_secs_f32()
    );

    let requests = Mutex::new(requests);
    std::thread::scope(|scope| {
        for _ in 0..LOADERS {
            scope.spawn(|| loop {
                // Below the game's own threads: on six cores, loading a
                // place newly come to slowed the game's frame as much as
                // ours (its own part went from 12 ms to 30 in the frames
                // that hitched, 2026-11-03). What loads waits for a free core.
                unsafe {
                    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                let Ok(model) = requests.lock().unwrap_or_else(|e| e.into_inner()).recv() else { break };
                let loaded = catch_unwind(AssertUnwindSafe(|| load(&game, &library, &upscaled, &device, &queue, &materials, &kit, model)))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("the loader panicked")));
                if results.send((model, loaded)).is_err() {
                    break;
                }
            });
        }
    });
}

impl Remake {
    /// `format` is what the picture is drawn in ([`PICTURE_FORMAT`]).
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> anyhow::Result<Remake> {
        publish(std::iter::empty());
        anyhow::ensure!(
            device.features().contains(wgpu::Features::TEXTURE_COMPRESSION_BC),
            "the device can't read BC-compressed textures, which every game texture is"
        );
        let (renderer_ready, renderer_arriving) = channel();
        let (requests, requests_in) = channel();
        let (results_out, results) = channel();
        let (thread_device, thread_queue) = (device.clone(), queue.clone());
        std::thread::Builder::new()
            .name("na-remake-loader".into())
            .spawn(move || loader(thread_device, thread_queue, format, renderer_ready, requests_in, results_out))?;

        Ok(Remake {
            renderer: None,
            light_maps: None,
            light_maps_in: false,
            renderer_arriving,
            requests,
            results,
            models: BTreeMap::new(),
            generation: None,
            seen: Drawn::default(),
            cast: Drawn { content: Some(HashMap::new()), ..Default::default() },
            fleeting: Drawn::default(),
            casters: Casters::default(),
            hidden: Hidden::new(),
            tiles: HashMap::new(),
            fine_tiles: Vec::new(),
            fleeting_casters: Casters::default(),
            unshadowed: Vec::new(),
            roaming_cast: HashMap::new(),
            posed_cast: HashMap::new(),
            tints: HashMap::new(),
            cast_frame: 0,
            posed_frame: 0,
            posed_before: BTreeMap::new(),
            posed_before_at: None,
            lods: Lods::default(),
            winds: Winds::default(),
            sway_materials: HashMap::new(),
            trackers: HashMap::new(),
            posed_changes: 0,
            posed_account: Default::default(),
            last_camera: None,
            detail: Detail::default(),
            flora: BTreeMap::new(),
            upscaled: BTreeMap::new(),
            chosen: HashMap::new(),
            mods_generation: crate::mods::generation(),
            texture_changes: 0,
            turfs: BTreeMap::new(),
            poses: None,
            posed: Vec::new(),
            posed_batches: HashMap::new(),
            used: HashMap::new(),
            now: std::time::Instant::now(),
            let_go_at: std::time::Instant::now(),
            let_go: 0,
            memory: (0, 0),
            timer: config::dump_dir().and_then(|_| GpuTimer::new(device, queue)),
            promoted: false,
            last_frame: None,
            wind_time: 0.0,
            grown: (0, 0),
            fog_said: None,
            fog_cube: None,
            fog_cube_said: false,
            shafts_said: Ok(None),
            ambient_said: None,
            ambient_used: false,
            lamps_said: (None, 0),
            sunless_seen: 0,
            sunless_parts: HashMap::new(),
            spots_said: (None, 0),
            cubes_given: Default::default(),
            cubes_said: (None, 0, [false; 2]),
            rays_said: (0, 0),
            trampling: Trampling::default(),
            logged_camera: false,
            frames: 0,
            cpu: Duration::ZERO,
            spent: Default::default(),
            asked_at: HashMap::new(),
            rebuilt: 0,
            let_go_told: 0,
            census_told: 0,
            leftover_streaks: HashMap::new(),
            unknown_streaks: HashMap::new(),
            leftover_pictured: None,
            place_told: None,
        })
    }

    /// Lets go of models that haven't been in the scene for a while, when
    /// the graphics card's memory is short ([`Remake::memory`]): their
    /// geometry and textures are that memory, and a walk through the city
    /// would otherwise end with all of the city in it. The longest out go
    /// first, a few a second. A model that comes back is loaded again, and
    /// the game draws it itself meanwhile, which shows: so nothing is let
    /// go while there is room. (Letting everything go twelve seconds after
    /// it left the scene was tried first: plants were then seen to change
    /// between the game's and ours, and things drawn by the game, wherever
    /// they turned back to.) `drawing`: the game is drawing a scene at all
    /// (in a menu or between scenes nothing is let go).
    fn let_go(&mut self, drawing: bool) {
        if !drawing || self.now.duration_since(self.let_go_at) < std::time::Duration::from_secs(1) {
            return;
        }
        self.let_go_at = self.now;
        let (held, may) = self.memory;
        let full = if may > 0 { held as f64 / may as f64 } else { 0.0 };
        if full < MEMORY_SHORT {
            return;
        }
        let (out_for, most) = if full >= MEMORY_GONE { (UNLOADED_AFTER_AT_NEED, 12) } else { (UNLOADED_AFTER, 3) };
        let mut gone: Vec<(std::time::Duration, u32)> = self
            .models
            .iter()
            .filter(|(_, slot)| matches!(slot, Slot::Loaded(_)))
            .map(|(model, _)| (self.used.get(model).map_or(std::time::Duration::MAX, |used| self.now.duration_since(*used)), *model))
            .filter(|(out, _)| *out > out_for)
            .collect();
        gone.sort_by(|a, b| b.0.cmp(&a.0));
        let gone: Vec<u32> = gone.into_iter().take(most).map(|(_, model)| model).collect();
        for model in &gone {
            self.models.remove(model);
            self.flora.remove(model);
            self.upscaled.remove(model);
            self.chosen.remove(model);
            self.turfs.remove(model);
            self.used.remove(model);
            self.posed_batches.retain(|(of, _), _| of != model);
        }
        if !gone.is_empty() {
            self.let_go += gone.len() as u32;
            self.promoted = true;
        }
    }

    /// Asks again for the models whose textures the mods now settle
    /// otherwise (one turned on or off or moved, or a file of one changed).
    /// Each is drawn as it was until it arrives. Those on their way are
    /// looked at as they arrive.
    fn retexture(&mut self) {
        let resolver = crate::mods::resolver();
        let stale: Vec<u32> = self
            .chosen
            .iter()
            .filter(|(model, chosen)| matches!(self.models.get(model), Some(Slot::Loaded(_))) && !self.asked_at.contains_key(model) && mods_changed(chosen, &resolver))
            .map(|(model, _)| *model)
            .collect();
        for model in &stale {
            if self.requests.send(*model).is_ok() {
                self.asked_at.insert(*model, Instant::now());
            }
        }
        if !stale.is_empty() {
            log!("remake view: {} models loaded again for the mods' textures", stale.len());
        }
    }

    /// Makes sure `model` has been asked for, if it is ours to draw.
    fn want_model(&mut self, model: u32) {
        self.used.insert(model, self.now);
        if self.models.contains_key(&model) {
            return;
        }
        let slot = if !we_draw(scene::model_name(model)) {
            Slot::LeftToTheGame
        } else if self.requests.send(model).is_ok() {
            self.asked_at.insert(model, Instant::now());
            Slot::Loading
        } else {
            Slot::Broken
        };
        self.models.insert(model, slot);
    }

    /// Takes the scene as the game last drew it: asks for the models not
    /// seen before, and makes the lists over again where they changed (or
    /// `arrived`: a model has finished loading; or `detail` is another
    /// than last time's; or a change of level of detail is under way, `dt`
    /// seconds further on than at the last frame). `placed` is sorted by
    /// model, and `sways` says which of it sway; `cameras` are the game's a
    /// frame ago and now, world to clip.
    #[allow(clippy::too_many_arguments)]
    fn place(&mut self, device: &wgpu::Device, placed: &[Placed], sways: &[Sway], arrived: bool, dt: f32, detail: Detail, cameras: (Option<Mat4>, Mat4)) {
        let rechosen = std::mem::replace(&mut self.detail, detail) != detail;
        let (choice, marked) = (choice(detail.lod), detail.marked);
        self.now = std::time::Instant::now();
        for of_one_model in placed.chunk_by(|a, b| a.model == b.model) {
            self.want_model(of_one_model[0].model);
        }
        self.let_go(!placed.is_empty());
        // Only what is ours to draw: what is left to the game mustn't make
        // the lists look changed either (its sky moves every frame).
        let ours = |placed: &Placed| matches!(self.models.get(&placed.model), Some(Slot::Loaded(_) | Slot::Arrived(_) | Slot::Loading));
        let ours: Vec<(u32, &Placed)> = placed.iter().enumerate().filter(|(_, placed)| ours(placed)).map(|(index, placed)| (index as u32, placed)).collect();
        if self.seen.want(groups(&ours, false)) || arrived || rechosen || self.lods.fading() {
            self.rebuilt |= 1;
            self.lods.begin(dt, fade_seconds(), cameras.0, cameras.1);
            let swaps = Swaps { flora: &self.flora, upscaled: &self.upscaled, bushes: detail.flora, trees: detail.trees };
            self.seen.build(device, &self.models, swaps, detail.grass.then_some(&self.turfs), choice, Some(&mut self.lods), marked, false);
            self.lods.end(self.models.iter().filter(|(_, slot)| matches!(slot, Slot::Loaded(_))).map(|(model, _)| *model).collect());
            // The game is kept from drawing whatever is ours, so a part of a
            // model we can't draw would be drawn by nobody: such a model
            // goes back to the game, whole.
            for (model, (group, start, count)) in std::mem::take(&mut self.seen.misfits) {
                log!(
                    "remake view: {} is left to the game: it draws {count} indices from {start} of vertex group {group}, which isn't a batch of the model's or a run of them",
                    scene::model_name(model)
                );
                self.models.insert(model, Slot::LeftToTheGame);
                self.promoted = true;
            }
        }
        // Scenery casts from the cached cascades; the rest from the one
        // that is drawn afresh every frame, and so does what sways: its
        // shadow sways with it.
        let mut swaying = vec![false; placed.len()];
        for at in sways.iter().flat_map(|sway| sway.placed.iter()) {
            if let Some(sways) = swaying.get_mut(*at as usize) {
                *sways = true;
            }
        }
        let sways = |index: &u32| swaying.get(*index as usize).copied().unwrap_or(false);
        // What the game has drawn of each placement, in either pass, so far;
        // from that, what it never draws (left out where the whole of a model
        // casts, and of the rays' world); and the level each mesh was last
        // drawn at for the camera, for it to cast at.
        let frame = self.cast_frame + 1;
        #[allow(clippy::type_complexity)]
        let drew: Vec<(&Placed, &GpuModel, Vec<u32>, Vec<u32>, Vec<u32>)> = ours
            .iter()
            .filter(|(_, placed)| !placed.instanced)
            .filter_map(|(_, placed)| {
                let Some(Slot::Loaded(loaded)) = self.models.get(&placed.model) else { return None };
                let batches = |parts: &[Part]| loaded.pick(&parts.iter().map(|&(group, start, count)| (group as u32, start, count)).collect::<Vec<_>>()).0;
                let (seen, cast, near) = (batches(&placed.seen), batches(&placed.cast), batches(&placed.near));
                (!seen.is_empty() || !cast.is_empty()).then_some((*placed, &**loaded, seen, cast, near))
            })
            .collect();
        // Which fine tiles the game draws as themselves, and which far off
        // through a coarse tile's stand-ins: never both of one in a frame,
        // so whichever it did last says. (Both in one frame: the fine.)
        for (_, loaded, seen, cast, _) in &drew {
            let own = loaded.tile();
            for &batch in seen.iter().chain(cast) {
                match (loaded.stands_in(batch), own) {
                    (Some(tile), _) => self.tiles.entry(tile).or_default().1 = frame,
                    (None, Some(tile)) => self.tiles.entry(tile).or_default().0 = frame,
                    (None, None) => break,
                }
            }
        }
        let mut fine: Vec<u32> = self.tiles.iter().filter(|(_, (itself, stand_in))| itself >= stand_in).map(|(tile, _)| *tile).collect();
        fine.sort_unstable();
        let tiles_changed = fine != self.fine_tiles;
        if tiles_changed {
            let came: Vec<u32> = fine.iter().copied().filter(|tile| self.fine_tiles.binary_search(tile).is_err()).collect();
            let went: Vec<u32> = self.fine_tiles.iter().copied().filter(|tile| fine.binary_search(tile).is_err()).collect();
            log!("remake view: tiles the game draws as themselves, their stand-ins left out of shadows and rays: {} (came {came:?}, went {went:?})", fine.len());
            self.fine_tiles = fine;
        }
        for (placed, loaded, seen, cast, near) in &drew {
            let looked = self.hidden.entry((placed.model, placed.matrix.map(f32::to_bits))).or_default();
            let before = (looked.known.len(), looked.near.len());
            looked.known.extend(seen.iter().chain(cast));
            looked.known.sort_unstable();
            looked.known.dedup();
            looked.near.extend(seen.iter().chain(near));
            looked.near.sort_unstable();
            looked.near.dedup();
            if (looked.known.len(), looked.near.len()) != before {
                looked.hide(loaded, &self.fine_tiles);
            }
            if loaded.levels.many() {
                for (mesh, level) in loaded.levels.drawn(seen) {
                    match looked.levels.binary_search_by_key(&mesh, |(m, _)| *m) {
                        Ok(at) => looked.levels[at].1 = level,
                        Err(at) => looked.levels.insert(at, (mesh, level)),
                    }
                }
            }
            looked.at = frame;
        }
        if tiles_changed {
            for ((model, _), looked) in self.hidden.iter_mut() {
                if let Some(Slot::Loaded(loaded)) = self.models.get(model) {
                    if loaded.has_stand_ins() {
                        looked.hide(loaded, &self.fine_tiles);
                    }
                }
            }
        }
        self.hidden.retain(|_, looked| frame - looked.at <= HIDDEN_KEPT);
        let (mut still, moving): (Vec<(u32, &Placed)>, Vec<(u32, &Placed)>) =
            ours.iter().partition(|(index, placed)| !placed.instanced && !sways(index) && holds_still(scene::model_name(placed.model)));
        // For trying out: scenery the game cast only into shadow maps other
        // than those `casters.near` names (a bit for each of the game's four)
        // casts nothing of ours.
        let near = NEAR_CASTERS.load(Ordering::Relaxed);
        if near != 0 {
            still.retain(|(_, placed)| placed.cast.is_empty() || placed.cast_in & (near | 0x80) != 0);
        }
        // Shadows are cast by the levels that are drawn. (Not by both of
        // two that are changing places: what was lately cast is kept a
        // while anyway.)
        // What the game cast lately casts now ([`FLEETING_KEPT`]): a plant
        // where it stands, anything else wherever it is now.
        let (rooted, roaming): (Vec<(u32, &Placed)>, Vec<(u32, &Placed)>) = moving.into_iter().partition(|(_, placed)| holds_still(scene::model_name(placed.model)));
        let mut fleeting = self.fleeting_casters.note_hiding(&rooted, FLEETING_KEPT, true, &self.hidden);
        self.cast_frame += 1;
        let frame = self.cast_frame;
        for (_, placed) in &roaming {
            for part in &placed.cast {
                self.roaming_cast.insert((placed.model, *part), frame);
            }
        }
        self.roaming_cast.retain(|_, last| frame - *last <= ROAMING_KEPT);
        let roaming: Vec<(u32, Placed)> = roaming
            .iter()
            .map(|(index, placed)| {
                let mut cast: Vec<Part> = self.roaming_cast.keys().filter(|(model, _)| *model == placed.model).map(|(_, part)| *part).collect();
                cast.sort_unstable();
                (*index, Placed { model: placed.model, matrix: placed.matrix, seen: Vec::new(), cast: cast.clone(), cast_in: placed.cast_in, near: cast, instanced: placed.instanced })
            })
            .collect();
        let roaming: Vec<(u32, &Placed)> = roaming.iter().map(|(index, placed)| (*index, placed)).collect();
        fleeting.extend(groups(&roaming, true));
        if self.fleeting.want(fleeting) || arrived || rechosen {
            self.rebuilt |= 2;
            let swaps = Swaps { flora: &self.flora, upscaled: &self.upscaled, bushes: detail.flora, trees: detail.trees };
            // The whole of each model as the scenery's: a tile whose ivy
            // sways is here, and cast through the game's proxies it showed
            // their hulls on its rocks as black polygons (2026-10-26).
            self.fleeting.build(device, &self.models, swaps, detail.grass.then_some(&self.turfs), choice, None, false, true);
        }
        // Scenery the game draws but never into its shadow maps casts ours
        // all the same, by what the camera has seen of it (and kept a while,
        // as everything cast is). The game's own picture has it shadowed by
        // other means: the rooms of the A2 save's apartment block were dark
        // in the game's and sunlit in ours, its tile in none of the game's
        // casters (2026-10-20).
        let unshadowed: Vec<(u32, Placed)> = still
            .iter()
            .filter(|(_, placed)| placed.cast.is_empty() && !placed.seen.is_empty())
            .map(|(index, placed)| (*index, Placed { model: placed.model, matrix: placed.matrix, seen: Vec::new(), cast: placed.seen.clone(), cast_in: placed.cast_in, near: placed.seen.clone(), instanced: placed.instanced }))
            .collect();
        still.extend(unshadowed.iter().map(|(index, placed)| (*index, placed)));
        self.unshadowed = unshadowed.iter().map(|(_, placed)| scene::model_name(placed.model).to_string()).collect();
        self.unshadowed.sort_unstable();
        self.unshadowed.dedup();
        if self.cast.want(self.casters.note_hiding(&still, CASTERS_KEPT, false, &self.hidden)) || arrived || rechosen {
            self.rebuilt |= 4;
            let swaps = Swaps { flora: &self.flora, upscaled: &self.upscaled, bushes: detail.flora, trees: detail.trees };
            self.cast.build(device, &self.models, swaps, detail.grass.then_some(&self.turfs), choice, None, false, true);
            // The shadow maps are cached on the understanding that the
            // world holds still: those that hold what came or went are
            // drawn again. (Another set of the game's parts often comes to
            // the same casters, the whole of each model: then none.)
            if let Some(renderer) = &mut self.renderer {
                renderer.shadows.invalidate_within(&self.cast.changed);
            }
        }
    }

    /// Takes this frame's wind from the scene: each draw's seeds, by the
    /// placements it drew and the material its part of the model is.
    fn blow(&mut self, snapshot: &scene::Snapshot) {
        self.winds.of_place.clear();
        self.winds.of_material.clear();
        for sway in snapshot.sways.iter() {
            let Some(model) = sway.placed.first().and_then(|at| snapshot.placed.get(*at as usize)).map(|placed| placed.model) else { continue };
            let Some(Slot::Loaded(loaded)) = self.models.get(&model) else { continue };
            let material = *self.sway_materials.entry((model, sway.part)).or_insert_with(|| {
                let (group, start, count) = sway.part;
                let (batches, unmatched) = loaded.pick(&[(group as u32, start, count)]);
                let material = batches.first().and_then(|batch| loaded.sway_material(*batch));
                material.filter(|material| unmatched == 0 && batches.iter().all(|batch| loaded.sway_material(*batch) == Some(*material)))
            });
            let Some(material) = material else { continue };
            for at in sway.placed.iter() {
                self.winds.of_place.insert((*at, material), sway.seeds);
            }
            self.winds.of_material.entry((model, material)).or_insert(sway.seeds);
        }
    }

    /// Gives every skinned model this frame's pose, at the levels of
    /// detail `detail` asks for; `dt` seconds on from the last frame's.
    /// `lit`: the gain, if each draw is to be lit by the measure of its
    /// surroundings the game handed it.
    fn pose(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, posed: &[Posed], detail: Detail, dt: f32, lit: Option<f32>) {
        let mut by_model: BTreeMap<u32, (Vec<[f32; 4]>, Vec<PosedDraw>)> = BTreeMap::new();
        let mut misfits = Vec::new();
        // A draw the game cast lately casts now ([`ROAMING_KEPT`]).
        self.posed_frame += 1;
        let frame = self.posed_frame;
        for posed in posed.iter().filter(|posed| posed.cast) {
            self.posed_cast.insert((posed.model, posed.part), frame);
        }
        self.posed_cast.retain(|_, last| frame - *last <= ROAMING_KEPT);
        for posed in posed {
            self.want_model(posed.model);
            let Some(Slot::Loaded(model)) = self.models.get(&posed.model) else { continue };
            let (group, start, count) = posed.part;
            // Whole batches with bones: one, or a run the game draws in one
            // call, which then share the call's bones.
            let batches = self.posed_batches.entry((posed.model, posed.part)).or_insert_with(|| {
                let (batches, unmatched) = model.pick(&[(group as u32, start, count)]);
                (unmatched == 0 && !batches.is_empty() && batches.iter().all(|batch| model.skinned(*batch))).then_some(batches)
            });
            let Some(batches) = batches else {
                misfits.push((posed.model, posed.part));
                continue;
            };
            let (rows, draws) = by_model.entry(posed.model).or_default();
            let cast = posed.cast || self.posed_cast.contains_key(&(posed.model, posed.part));
            let light = lit.and_then(|gain| game_surroundings(posed.ambient.as_ref()?, gain)).unwrap_or_default();
            // Hair the game paints over (the player dyed it): its material's
            // numbers as the game hands them to the draw say so, where the
            // model's file doesn't (`ps_fp_hair01`: `g_BoolParam.y` and
            // `g_AlbedoColor`).
            // And every lit shader of the game's multiplies the surface's
            // colour by the model's mesh colour, which is how it dyes hair
            // (`g_MeshColor` times the instance's colour).
            // The last colour known for the part, while this frame's is
            // on its way back from the card.
            let known = match posed.tint {
                Some(tint) => *self.tints.entry((posed.model, posed.part)).insert_entry(tint).get(),
                None => match self.tints.get(&(posed.model, posed.part)) {
                    Some(tint) => *tint,
                    None => [1.0; 3],
                },
            };
            let tinted = posed.tint.is_some() || self.tints.contains_key(&(posed.model, posed.part));
            let tint = known;
            let paint = |batch: u32| match &posed.surface {
                Some(surface) if model.hair(batch) && surface[1] != 0.0 && surface[12..15].iter().all(|v| v.is_finite()) => [surface[12] * tint[0], surface[13] * tint[1], surface[14] * tint[2], 1.0],
                _ if tinted => [tint[0], tint[1], tint[2], 2.0],
                _ => [0.0; 4],
            };
            // A2's glow when she rages, where the draw has one (`ps_fp_pbs20`).
            let mut glow = posed.glow.map_or([[0.0; 4]; 2], |g| [[g[0], g[1], g[2], g[3]], [g[4], g[5], g[6], g[7]]]);
            // And how wet it is (`Trampling::wet_of`), by where its bones are.
            let count = posed.rows.len() / 3;
            if count > 0 && WATER_RIPPLES.load(Ordering::Relaxed) {
                let middle = posed.rows.chunks_exact(3).map(|rows| Vec3::new(rows[0][3], rows[1][3], rows[2][3])).sum::<Vec3>() / count as f32;
                glow[1][1] = self.trampling.wet_of(posed.model, middle);
            }
            draws.extend(batches.iter().map(|&batch| PosedDraw { batch, first_row: rows.len() as u32, prev_first_row: rows.len() as u32, seen: posed.seen, cast, fade: 0.0, mark: 0.0, light, paint: paint(batch), glow }));
            rows.extend_from_slice(&posed.rows);
        }
        for (model, (group, start, count)) in misfits {
            if matches!(self.models.get(&model), Some(Slot::Loaded(_))) {
                log!(
                    "remake view: {} is left to the game: it bends {count} indices from {start} of vertex group {group} by bones, which isn't a batch of the model's with bones or a run of them",
                    scene::model_name(model)
                );
                self.models.insert(model, Slot::LeftToTheGame);
                self.promoted = true;
            }
        }
        by_model.retain(|model, _| matches!(self.models.get(model), Some(Slot::Loaded(_))));
        // Models with levels of detail: each body at the level asked for,
        // and between two for a moment where the game has just swapped.
        let step = match fade_seconds() {
            seconds if seconds > 0.0 => (dt / seconds).clamp(1e-4, 1.0),
            _ => 1.0,
        };
        self.trackers.retain(|model, _| by_model.contains_key(model));
        self.posed_account = Default::default();
        for (model, (rows, draws)) in &mut by_model {
            let Some(Slot::Loaded(loaded)) = self.models.get(model) else { continue };
            let mut kept = 0;
            if loaded.levels.many() {
                let tracker = self.trackers.entry(*model).or_default();
                let (made, account) = bodies::relevel(&**loaded, rows, draws, choice(detail.lod), detail.marked, tracker, step);
                *draws = made;
                self.posed_changes += account.begun;
                kept = account.kept;
                self.posed_account += account;
            }
            crate::diag::lod(*model, detail.lod.name(), |row| {
                row.kind = "posed";
                row.levels |= loaded.levels.mask();
                row.posed_frames += 1;
                row.posed_kept += kept as u64;
                row.one_level += !loaded.levels.many() as u64;
            });
        }
        let Some(renderer) = &self.renderer else { return };
        // One buffer for all of them, written once: this frame's rows, then
        // those of the frame before of each model that had as many then
        // (where its vertices were, for their motion; one that had other
        // rows, or none, or so long ago that it isn't the frame before,
        // moves with the camera alone this frame).
        let (mut all_rows, mut all_draws) = (Vec::new(), Vec::new());
        self.posed.clear();
        let mut blocks = Vec::new();
        for (model, (rows, draws)) in by_model {
            let (first_row, first_draw) = (all_rows.len() as u32, all_draws.len() as u32);
            all_draws.extend(draws.into_iter().map(|draw| PosedDraw { first_row: draw.first_row + first_row, prev_first_row: draw.first_row + first_row, ..draw }));
            all_rows.extend_from_slice(&rows);
            self.posed.push((model, first_draw..all_draws.len() as u32));
            blocks.push((model, first_row, first_draw as usize..all_draws.len(), rows));
        }
        let recent = self.posed_before_at.is_some_and(|at| at.elapsed() < Duration::from_millis(250));
        let mut kept = BTreeMap::new();
        for (model, first_row, draws, rows) in blocks {
            if let Some(before) = self.posed_before.get(&model).filter(|before| recent && before.len() == rows.len()) {
                let further = all_rows.len() as u32 - first_row;
                all_rows.extend_from_slice(before);
                for draw in &mut all_draws[draws] {
                    draw.prev_first_row = draw.first_row + further;
                }
            }
            kept.insert(model, rows);
        }
        self.posed_before = kept;
        self.posed_before_at = Some(Instant::now());
        self.poses.get_or_insert_with(|| Poses::new(device, &renderer.materials)).set(device, queue, &all_rows, all_draws);
    }

    /// Draws the scene as the game has drawn it this frame: scene-referred
    /// light in the game's units into `output`, and into `depths` its depth
    /// in the game's terms (`na_render::DEPTH_OUTPUT_FORMAT`). Returns
    /// false, having drawn nothing, while the game isn't drawing a world,
    /// before the renderer is ready, or while nothing in view is ours yet.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        output: &wgpu::TextureView,
        depths: &wgpu::TextureView,
        fog: &wgpu::TextureView,
        sun: Option<&wgpu::TextureView>,
        size: (u32, u32),
        view: View,
        input: FrameInput,
    ) -> bool {
        let started = Instant::now();
        let FrameInput { snapshot, shafts, water_drawn, water_slides, water_waves } = input;
        if self.renderer.is_none() {
            self.renderer = self.renderer_arriving.try_recv().ok();
        }
        // What this frame is drawn with was settled at the end of the last
        // one: the game was told then what to leave out.
        let arrived = std::mem::take(&mut self.promoted);
        let diagnosing = crate::diag::on();
        self.rebuilt = 0;
        let mut arrivals = 0;
        while let Ok((model, result)) = self.results.try_recv() {
            arrivals += 1;
            let asked = self.asked_at.remove(&model);
            if let (true, Ok(arrival)) = (diagnosing, &result) {
                log!(
                    "diag: model {} arrived {} after it was asked for: {:.0} ms of loading, {:.1} MB of textures",
                    scene::model_name(model),
                    asked.map_or("?".to_owned(), |asked| format!("{:.0} ms", asked.elapsed().as_secs_f64() * 1000.0)),
                    arrival.work.as_secs_f64() * 1000.0,
                    arrival.texture_bytes as f64 / 1048576.0
                );
            }
            let slot = match result {
                Ok(arrival) => {
                    if let Some(flora) = arrival.flora {
                        self.flora.insert(model, Box::new(flora));
                    }
                    if let Some(upscaled) = arrival.upscaled {
                        self.upscaled.insert(model, Box::new(upscaled));
                    }
                    if let Some(turf) = arrival.turf {
                        self.turfs.insert(model, turf);
                    }
                    // Loaded while the mods were changing: once more.
                    if mods_changed(&arrival.chosen, &crate::mods::resolver()) && self.requests.send(model).is_ok() {
                        self.asked_at.insert(model, Instant::now());
                    }
                    self.chosen.insert(model, arrival.chosen);
                    // Loaded again for the mods' textures: it takes the old
                    // one's place at once, so that it is never left undrawn.
                    if let Some(Slot::Loaded(loaded)) = self.models.get_mut(&model) {
                        let mut new = Box::new(arrival.model);
                        for part in self.sunless_parts.get(&model).into_iter().flatten() {
                            let (batches, _) = new.pick(&[(part.0 as u32, part.1, part.2)]);
                            new.set_sunless(&batches);
                        }
                        *loaded = new;
                        self.promoted = true;
                        continue;
                    }
                    let name = scene::model_name(model);
                    if name.starts_with("bg/") && arrival.model.has_sea() {
                        log!("remake view: {name} carries the sea: left to the game, as its sky and far sea are");
                        LEFT_AS_SEA.lock().unwrap_or_else(|e| e.into_inner()).push(name.to_owned());
                        self.promoted = true;
                        Slot::LeftToTheGame
                    } else {
                        Slot::Arrived(Box::new(arrival.model))
                    }
                }
                Err(e) if matches!(self.models.get(&model), Some(Slot::Loaded(_))) => {
                    log!("remake view: {} couldn't be loaded again; it stays as it was: {e:#}", scene::model_name(model));
                    continue;
                }
                Err(e) => {
                    log!("remake view: {} can't be drawn: {e:#}", scene::model_name(model));
                    Slot::Broken
                }
            };
            self.models.insert(model, slot);
        }
        let generation = crate::mods::generation();
        if generation != self.mods_generation {
            self.mods_generation = generation;
            self.retexture();
        }
        let now = Instant::now();
        let since = self.last_frame.replace(now).map(|last| (now - last).as_secs_f32());
        // After a gap (the view was off, the game was loading) nothing is
        // where it was left: what is drawn next is drawn as it comes.
        if since.is_none_or(|since| since > 0.5) {
            self.lods.forget();
            self.trackers.clear();
            self.last_camera = None;
            self.trampling = Trampling::default();
        }
        let dt = since.map_or(1.0 / 60.0, |since| since.clamp(0.001, 0.25));
        // What moves with the game's world (our wind, grass, ripples, wet
        // bodies) goes at its speed: still while it is paused (pause.rs).
        // Fades of detail and the eye's exposure go on in real time.
        let world_dt = dt * crate::pause::world_rate();
        let Some(snapshot) = snapshot else {
            crate::diag::note(|notes| (notes.arrived, notes.in_flight) = (arrivals, self.asked_at.len() as u32));
            return false;
        };
        let eye = {
            let c = &snapshot.camera.inverse_view;
            Vec3::new(c[3], c[7], c[11])
        };
        if diagnosing {
            self.tell_place(&snapshot, eye);
            let in_flight = self.asked_at.len() as u32;
            crate::diag::note(|notes| (notes.world, notes.camera, notes.arrived, notes.in_flight) = (true, Some(eye.to_array()), arrivals, in_flight));
        }
        let placing = Instant::now();
        if diagnosing && (placing - started).as_secs_f32() > 0.008 {
            log!("diag: slow: {:.1} ms before the lists ({arrivals} models arrived)", (placing - started).as_secs_f32() * 1000.0);
        }
        // Grass is new vegetation too: the switch that brings back the
        // game's trees brings back its grass.
        let detail = Detail { lod: view.lod, marked: DEBUG.load(Ordering::Relaxed) == DEBUG_DETAIL, flora: view.flora && view.bushes, trees: view.trees, grass: view.flora && view.grass != Grass::Off };
        let camera = Mat4::from_cols_array(&snapshot.camera.projection).transpose() * Mat4::from_cols_array(&snapshot.camera.view).transpose();
        let cameras = (self.last_camera.replace(camera), camera);
        if self.generation != Some(snapshot.generation) || arrived || detail != self.detail || self.lods.fading() {
            self.generation = Some(snapshot.generation);
            na_render::gpu::at("making the lists");
            self.place(device, &snapshot.placed, &snapshot.sways, arrived, dt, detail, cameras);
        }
        na_render::gpu::at("after the lists: sunless parts, wind, grass, bending");
        // Meshes the game keeps the sun's shadow off: to the models that
        // have them, now and whenever they are loaded again.
        if snapshot.sunless.len() < self.sunless_seen {
            (self.sunless_seen, self.sunless_parts) = (0, HashMap::new());
        }
        if snapshot.sunless.len() > self.sunless_seen {
            for (model, part) in &snapshot.sunless[self.sunless_seen..] {
                self.sunless_parts.entry(*model).or_default().push(*part);
                if let Some(Slot::Loaded(loaded)) = self.models.get_mut(model) {
                    let (batches, _) = loaded.pick(&[(part.0 as u32, part.1, part.2)]);
                    loaded.set_sunless(&batches);
                }
            }
            self.sunless_seen = snapshot.sunless.len();
        }
        if SAY_CASTERS.swap(false, Ordering::Relaxed) {
            let c = &snapshot.camera.inverse_view;
            let eye = Vec3::new(c[3], c[7], c[11]);
            let mut near: Vec<(f32, &Placed)> = snapshot
                .placed
                .iter()
                .filter(|placed| !placed.cast.is_empty())
                .map(|placed| (Vec3::new(placed.matrix[3], placed.matrix[7], placed.matrix[11]).distance(eye), placed))
                .filter(|(far, _)| *far < 120.0)
                .collect();
            near.sort_by(|a, b| a.0.total_cmp(&b.0));
            log!("casters: {} placements within 120 m of the camera cast shadows; the game's maps each was drawn into (0 its nearest; 7 not told):", near.len());
            for (far, placed) in near.iter().take(60) {
                let maps: Vec<String> = (0..8).filter(|bit| placed.cast_in & (1 << bit) != 0).map(|bit| bit.to_string()).collect();
                log!("casters:   {} {far:.0} m off, its middle at ({:.1}, {:.1}, {:.1}): {} parts, into maps {}", scene::model_name(placed.model), placed.matrix[3], placed.matrix[7], placed.matrix[11], placed.cast.len(), maps.join(" "));
            }
            if let Some(renderer) = &self.renderer {
                log!("casters: ours drew {} of the game's proxies, sunk, into the {} maps redrawn last frame", renderer.shadows.sunk_last_frame, renderer.shadows.baked_last_frame);
                // Our maps as they stand, as `shadows_<n>.png` in the dump
                // folder: nearer the sun darker, each stretched to its own
                // depths; and where the camera falls in each.
                let step = (renderer.shadows.settings.map_size / 1024).max(1);
                for (i, (light_vp, side, map)) in renderer.shadows.read_back(device, queue, step).into_iter().enumerate() {
                    let (lo, hi) = map.iter().filter(|d| **d < 1.0).fold((1.0f32, 0.0f32), |(lo, hi), d| (lo.min(*d), hi.max(*d)));
                    let pixels: Vec<u8> = map.iter().map(|d| if *d >= 1.0 { 255 } else { (((d - lo) / (hi - lo).max(1e-6)) * 250.0) as u8 }).collect();
                    let at = light_vp * eye.extend(1.0);
                    log!("casters: our map {i}: depths {lo:.4} to {hi:.4}; the camera at ({:.3}, {:.3}) of it, depth {:.4}", at.x * 0.5 + 0.5, 0.5 - at.y * 0.5, at.z);
                    if let Some(dir) = crate::config::dump_dir() {
                        let _ = image::save_buffer_with_format(dir.join(format!("shadows_{i}.png")), &pixels, side, side, image::ColorType::L8, image::ImageFormat::Png);
                    }
                    // The soft shadows' pyramid there, at its coarsest
                    // level (3: the least depth over 32 texels).
                    if i < 2 {
                        if let Some((pside, texels)) = renderer.shadows.read_pyramid(device, queue, 3).into_iter().nth(i) {
                            let (u, v) = (at.x * 0.5 + 0.5, 0.5 - at.y * 0.5);
                            let (px, py) = (((u * pside as f32) as u32).min(pside - 1), ((v * pside as f32) as u32).min(pside - 1));
                            let near: Vec<String> = [(0i32, 0i32), (-1, 0), (1, 0), (0, -1), (0, 1)]
                                .iter()
                                .map(|(dx, dy)| texels[((py as i32 + dy).clamp(0, pside as i32 - 1) as u32 * pside + (px as i32 + dx).clamp(0, pside as i32 - 1) as u32) as usize])
                                .map(|d| format!("{d:.4}"))
                                .collect();
                            log!("casters: its pyramid at level 3 ({pside} a side) about the camera: {}", near.join(" "));
                        }
                    }
                }
                for (raw, name) in [(true, "sun_raw"), (false, "sun_mask")] {
                    if let (Some((w, h, red)), Some(dir)) = (renderer.read_sun_mask(device, queue, raw), crate::config::dump_dir()) {
                        let _ = image::save_buffer_with_format(dir.join(format!("{name}.png")), &red, w, h, image::ColorType::L8, image::ImageFormat::Png);
                    }
                }
            }
            // And what ours casts of them: each lot of the shadows' lists,
            // its batches and how many are the game's proxies.
            for (list, drawn) in [("still", &self.cast), ("moving", &self.fleeting)] {
                for built in &drawn.built[..drawn.used] {
                    let Some(Slot::Loaded(loaded)) = self.models.get(&built.model) else { continue };
                    let near = built.instances.transforms().iter().map(|m| m.w_axis.truncate().distance(eye)).fold(f32::MAX, f32::min);
                    if near >= 120.0 {
                        continue;
                    }
                    let picked = built.instances.picked().unwrap_or(&[]);
                    log!(
                        "casters:   ours, {list}: {} {near:.0} m off, {} places, {} batches of which {} proxies{}{}",
                        scene::model_name(built.model),
                        built.instances.transforms().len(),
                        picked.len(),
                        picked.iter().filter(|&&batch| loaded.is_proxy(batch)).count(),
                        if built.instances.is_far_only() { ", far maps only" } else { "" },
                        if built.flora { ", a replacement" } else { "" }
                    );
                }
            }
        }
        let listing = placing.elapsed();
        self.spent[0] += listing;
        if !self.logged_camera && self.renderer.is_some() {
            self.logged_camera = true;
            let p = &snapshot.camera.projection;
            log!(
                "remake view: the game's camera is {:.1} degrees tall, {:.3} wide to tall, off centre by ({}, {}); sun toward {:?}",
                (2.0 * (1.0 / p[5]).atan()).to_degrees(),
                p[5] / p[0],
                p[2],
                p[6],
                snapshot.to_sun
            );
        }

        let posing = Instant::now();
        if SWAY_LOG.load(Ordering::Relaxed) > 0 {
            let left = SWAY_LOG.fetch_sub(1, Ordering::Relaxed);
            let mut said: Vec<(u32, Part)> = Vec::new();
            for sway in snapshot.sways.iter() {
                let Some(placed) = sway.placed.first().and_then(|at| snapshot.placed.get(*at as usize)) else { continue };
                if said.contains(&(placed.model, sway.part)) || said.len() >= 14 {
                    continue;
                }
                said.push((placed.model, sway.part));
                log!(
                    "sway, {left} frames to go: {} part {:?} in {} places, the first at ({:.1}, {:.1}, {:.1}): {:?} / {:?} / {:?}",
                    scene::model_name(placed.model).split(':').next().unwrap_or_default(),
                    sway.part,
                    sway.placed.len(),
                    placed.matrix[3],
                    placed.matrix[7],
                    placed.matrix[11],
                    &sway.seeds[..4],
                    &sway.seeds[4..8],
                    &sway.seeds[8..]
                );
            }
        }
        self.blow(&snapshot);
        self.seen.light(&snapshot.light_rects, &self.models);
        self.seen.sway(&self.winds);
        self.fleeting.sway(&self.winds);
        // Our own wind, on the game's trees (not on a world tile for the
        // ivy that hangs on it).
        self.wind_time = (self.wind_time + world_dt) % 3600.0;
        let swaps = Swaps { flora: &self.flora, upscaled: &self.upscaled, bushes: detail.flora, trees: detail.trees };
        let tall = |model: u32, replaced: bool| match (replaced, self.models.get(&model)) {
            (true, _) => swaps.get(model).and_then(|new| new.tree_height()),
            (false, Some(Slot::Loaded(loaded))) if scene::model_name(model).starts_with("bg/") => loaded.tree_height(),
            _ => None,
        };
        self.seen.bend(self.wind_time, tall);
        na_render::gpu::at("bending what moves");
        self.fleeting.bend(self.wind_time, tall);
        na_render::gpu::at("posing");
        self.pose(device, queue, &snapshot.posed, detail, dt, view.ambient_game.then_some(view.gain));
        let posing = posing.elapsed();
        self.spent[1] += posing;
        let recording = Instant::now();
        na_render::gpu::at("promoting models");
        self.promote();
        na_render::gpu::at("rebinding textures");
        self.rebind_textures(device);
        na_render::gpu::at("recording the frame");
        let Some(renderer) = &mut self.renderer else { return false };
        let posed: Vec<(&GpuModel, std::ops::Range<u32>)> = self
            .posed
            .iter()
            .filter_map(|(model, span)| match self.models.get(model) {
                Some(Slot::Loaded(loaded)) => Some((&**loaded, span.clone())),
                _ => None,
            })
            .collect();
        let swaps = Swaps { flora: &self.flora, upscaled: &self.upscaled, bushes: self.detail.flora, trees: self.detail.trees };
        let (seen, cast, fleeting) = (self.seen.list(&self.models, swaps), self.cast.list(&self.models, swaps), self.fleeting.list(&self.models, swaps));
        let grass = self.seen.grass(&self.turfs);
        if seen.is_empty() && posed.is_empty() && grass.is_empty() {
            self.cpu += started.elapsed();
            let ms = |spent: Duration| spent.as_secs_f32() * 1000.0;
            crate::diag::note(|notes| (notes.lists, notes.pose) = (ms(listing), ms(posing)));
            return false;
        }
        self.shafts_said = shafts;
        crate::scan::seen_camera(&snapshot.camera.inverse_view);
        crate::camera::seen(&snapshot.camera.inverse_view, &snapshot.camera.projection);
        let mut params = frame_params(&snapshot.camera, snapshot.to_sun, snapshot.light, snapshot.ambient, shafts, dt, view);
        let mut uploads = 0;
        // The fog's colour by direction: the game's two cubes, as far faded
        // from the one to the other as the game has them, handed to the
        // renderer when either changes or the fade moves on.
        let fade = snapshot.light.map_or(1.0, |light| light.fog_fade());
        match (&snapshot.fog_cubes, params.fog.curve.is_some()) {
            (Some([to, before]), true) => {
                let key = (Arc::as_ptr(to) as usize, Arc::as_ptr(before) as usize, (fade * 255.0) as u32);
                if self.fog_cube != Some(key) {
                    uploads += 1;
                    let faded: Vec<u8> = to.iter().zip(before.iter()).map(|(to, before)| (*before as f32 + (*to as f32 - *before as f32) * fade + 0.5) as u8).collect();
                    renderer.set_fog_cube(queue, &faded);
                    self.fog_cube = Some(key);
                }
                // The cube has the colour; the game's fog colour is what it
                // is multiplied by, and no stand-in for the cube is wanted.
                params.fog.cube = true;
                params.fog.colour = snapshot.light.map(|light| light.fog().1.map(|c| c / view.gain.max(1e-3)));
            }
            _ => params.fog.cube = false,
        }
        self.fog_said = snapshot.light.map(|light| (light.fog(), params.fog.curve.is_some(), params.fog.colour));
        self.fog_cube_said = params.fog.cube;
        (self.ambient_said, self.ambient_used) = (snapshot.ambient, params.surroundings.is_some());
        // The game's lamps, the nearest to the camera first, in our units
        // (the game's over the gain).
        let mut lamps: Vec<[f32; 8]> = snapshot.lamps.as_deref().filter(|_| view.lamps > 0).cloned().unwrap_or_default();
        let eye = params.camera_pos;
        lamps.sort_by(|a, b| Vec3::new(a[0], a[1], a[2]).distance_squared(eye).total_cmp(&Vec3::new(b[0], b[1], b[2]).distance_squared(eye)));
        lamps.truncate(view.lamps.min(na_render::MAX_LAMPS as u32) as usize);
        for lamp in &mut lamps {
            for colour in &mut lamp[4..7] {
                *colour /= view.gain.max(1e-3);
            }
        }
        self.lamps_said = (snapshot.lamps.as_ref().map(|lamps| lamps.len()), lamps.len());
        // Its spot lights likewise.
        let mut spots: Vec<[f32; 16]> = snapshot.spots.as_deref().filter(|_| view.lamps > 0).cloned().unwrap_or_default();
        spots.sort_by(|a, b| Vec3::new(a[0], a[1], a[2]).distance_squared(eye).total_cmp(&Vec3::new(b[0], b[1], b[2]).distance_squared(eye)));
        spots.truncate(na_render::MAX_SPOTS);
        for spot in &mut spots {
            for colour in &mut spot[8..11] {
                *colour /= view.gain.max(1e-3);
            }
        }
        self.spots_said = (snapshot.spots.as_ref().map(|spots| spots.len()), spots.len());
        // The game's cube maps of the place: the renderer is given the maps
        // when a new reading of them arrives, and every frame the boxes of
        // those it has, each with where its map is.
        let mut cubes: Vec<[f32; 16]> = Vec::new();
        if let (true, Some(boxes), Some(maps)) = (view.ambient_game || view.mirror_game, &snapshot.cubes, &snapshot.cube_maps) {
            let room = renderer.cube_room();
            for (index, at, texels, stamp) in &maps.cubes {
                if *index < room && self.cubes_given.get(index).is_none_or(|given| given.1 != *stamp) {
                    uploads += 1;
                    renderer.set_cube(queue, *index, texels);
                    self.cubes_given.insert(*index, (*at, *stamp));
                }
            }
            // A box counts once the map the renderer has under its number
            // is that cube's own.
            cubes = boxes
                .iter()
                .filter(|cube| self.cubes_given.get(&cube.index).is_some_and(|given| given.0 == cube.at))
                .map(|cube| {
                    let mut given = [0.0; 16];
                    given[..12].copy_from_slice(&cube.rows);
                    given[12..15].copy_from_slice(&cube.half);
                    given[15] = cube.index as f32;
                    given
                })
                .collect();
        }
        // The game adds the maps' light times `g_CubeBlendRate.y` to a
        // surface's colour as it stands; ours has light fall on a surface,
        // of which it gives back its colour over pi.
        let rate = snapshot.ambient.map_or(1.0, |ambient| ambient[13]).clamp(0.0, 4.0);
        let lit = [view.ambient_game && !cubes.is_empty() && rate > 0.0, view.mirror_game && !cubes.is_empty()];
        params.cube_light = [if lit[0] { std::f32::consts::PI * rate / view.gain.max(1e-3) } else { 0.0 }, if lit[1] { 1.0 / view.gain.max(1e-3) } else { 0.0 }];
        // The game's light maps, for what its `e` shaders light by them:
        // added to a surface's colour as it stands, as the cube maps are.
        if let Some(maps) = self.light_maps.take() {
            renderer.set_light_maps(device, Some((&maps[0], &maps[1])));
            self.light_maps_in = true;
        }
        params.light_map = if view.ambient_game && self.light_maps_in { std::f32::consts::PI / view.gain.max(1e-3) } else { 0.0 };
        self.cubes_said = (snapshot.cubes.as_ref().map(|cubes| cubes.len()), cubes.len(), lit);
        self.rays_said = (params.occlusion.sun_rays, params.occlusion.near_rays);
        params.time = self.wind_time;
        params.grass = growth(if detail.grass { view.grass } else { Grass::Off }, view.grass_kind, view.grass_tall);
        params.grass.rays = view.grass_rays;
        let (walking, held) = bodies(&snapshot.posed);
        // (For the memory scanner: each posed draw's first bone, its root.)
        crate::scan::seen_bodies(snapshot.posed.iter().filter(|draw| draw.rows.len() >= 3 && !["bg/", "wd", "et/", "effect/", "it/"].iter().any(|kind| scene::model_name(draw.model).starts_with(kind))).map(|draw| (draw.model, [draw.rows[0][3], draw.rows[1][3], draw.rows[2][3]])));
        let trodden = self.trampling.stamps(walking, held, world_dt, params.camera_pos, renderer.water_found());
        let (ripples, waves) = (WATER_RIPPLES.load(Ordering::Relaxed), WATER_RISES.load(Ordering::Relaxed));
        params.grass.stamps = trodden.grass;
        (params.water.ripples, params.water.waves) = (ripples, waves);
        // (Nothing stirs water with neither; no wet feet without the 2D.)
        if ripples || waves {
            params.water.stirs = trodden.stirs;
        }
        if ripples {
            params.water.prints = trodden.prints;
        }
        params.grass.dt = world_dt;
        renderer.set_shadows(device, ShadowSettings::quality(Shadows::ALL.iter().position(|quality| *quality == view.shadows).unwrap_or(2) as u8));
        self.grown = (grass.iter().map(|(_, lawn)| lawn.len() as u32).sum(), grass.iter().map(|(turf, lawn)| (turf.blades() as f32 * params.grass.density) as u64 * lawn.len() as u64).sum());
        let timed = self.timer.as_mut().is_some_and(|timer| timer.begin(encoder));
        renderer.marks = self.timer.as_ref().filter(|_| timed).map(|timer| (timer.queries.clone(), 1));
        renderer.depth_output = Some(depths.clone());
        // The fog apart from the picture: the bridge lays it over the scene
        // once the ambient occlusion has gone in. None of it left of a
        // split, where the picture is the game's own.
        renderer.fog_output = Some(fog.clone());
        // The sun at each pixel, for the game's own shadow mask: what it
        // draws over ours reads it (`Takeover::put`).
        renderer.sun_output = sun.cloned();
        params.fog.left = split_at(size.0) as f32;
        // Of each model's water, what the game drew of it the frame before
        // (`water_drawn`, `water_slides`, `water_waves`, taken with the input).
        let mut wavy = Vec::new();
        for (model, slot) in &self.models {
            if let Slot::Loaded(loaded) = slot {
                if loaded.has_water() {
                    for &(group, start, slide) in water_slides.get(model).map_or(&[][..], Vec::as_slice) {
                        loaded.slide_water(queue, group, start, slide);
                    }
                    for &(group, start, wave) in water_waves.get(model).map_or(&[][..], Vec::as_slice) {
                        loaded.wave_water(queue, group, start, wave);
                    }
                    if loaded.has_sea() {
                        wavy.push(*model);
                    }
                    *loaded.water_shown.borrow_mut() = Some(water_drawn.get(model).cloned().unwrap_or_default());
                    // A coarse tile's water standing in for a fine tile the
                    // game draws as itself lies over that tile's own (the
                    // game's shading hid that; ours, mirroring, showed the
                    // planes stacked, 2026-10-27).
                    *loaded.water_hidden.borrow_mut() = loaded.water_stand_ins_for(|tile| self.fine_tiles.binary_search(&tile).is_ok());
                }
            }
        }
        *WAVY.lock().unwrap_or_else(|e| e.into_inner()) = wavy;
        renderer.render_scene(device, queue, encoder, output, size, &params, &na_render::Scene { seen: &seen, cast: &cast, fleeting: &fleeting, posed: &posed, poses: self.poses.as_ref(), grass: &grass, lamps: &lamps, spots: &spots, cubes: &cubes });
        // What came of DLSS and FSR: which started, at what sizes, what failed.
        for line in na_render::upscale::news() {
            log!("{line}");
        }

        if let (true, Some(timer)) = (timed, &mut self.timer) {
            timer.end(encoder);
        }
        let recording = recording.elapsed();
        self.spent[2] += recording;
        self.frames += 1;
        self.cpu += started.elapsed();
        let untimed = started.elapsed().saturating_sub(listing + posing + recording);
        if diagnosing && untimed.as_secs_f32() > 0.008 {
            log!("diag: slow: {:.1} ms of the picture outside the lists, posing and recording", untimed.as_secs_f32() * 1000.0);
        }
        if diagnosing {
            let stats = &renderer.stats;
            let ms = |spent: Duration| spent.as_secs_f32() * 1000.0;
            let (blas, tlas) = (renderer.rays.built, renderer.rays.still_builds + renderer.rays.bent_builds);
            let (placed, posed, fading, let_go) = (self.seen.places(), self.posed.len() as u32, self.lods.fading(), self.let_go - self.let_go_told);
            self.let_go_told = self.let_go;
            crate::diag::note(|notes| {
                notes.drawn = true;
                (notes.lists, notes.pose, notes.record) = (ms(listing), ms(posing), ms(recording));
                notes.rebuilt = self.rebuilt;
                (notes.cascades, notes.shadow_instances, notes.camera_instances, notes.grass) = (stats.cascades_baked, stats.shadow_instances, stats.camera_instances, stats.grass_patches);
                (notes.placed, notes.posed, notes.fading, notes.let_go) = (placed, posed, fading, let_go);
                (notes.blas, notes.tlas, notes.uploads) = (Some(blas), Some(tlas), uploads);
            });
        }
        true
    }

    /// For the diagnostics run: where the camera is and what stands about
    /// it, every ten seconds once it has gone thirty metres or more from
    /// where this was last told.
    fn tell_place(&mut self, snapshot: &scene::Snapshot, eye: Vec3) {
        if self.place_told.is_some_and(|(at, there)| at.elapsed() < Duration::from_secs(10) || there.distance(eye) < 30.0) {
            return;
        }
        self.place_told = Some((Instant::now(), eye));
        let mut by_bundle: BTreeMap<&str, u32> = BTreeMap::new();
        for placed in snapshot.placed.iter() {
            let name = scene::model_name(placed.model);
            *by_bundle.entry(name.split(':').next().unwrap_or(name)).or_default() += 1;
        }
        let mut most: Vec<(&str, u32)> = by_bundle.into_iter().collect();
        most.sort_by_key(|(name, count)| (std::cmp::Reverse(*count), *name));
        let most: Vec<String> = most.iter().take(12).map(|(name, count)| format!("{name} x{count}")).collect();
        log!(
            "diag: place: the camera at ({:.1}, {:.1}, {:.1}), the sun toward {:?}; {} placements, the most of {}",
            eye.x,
            eye.y,
            eye.z,
            snapshot.to_sun,
            snapshot.placed.len(),
            most.join(", ")
        );
    }

    /// Of the models' textures: how many are streamed, and the bytes the
    /// GPU holds of them all and would if all were whole.
    pub fn texture_residency(&self) -> Option<(usize, u64, u64)> {
        self.renderer.as_ref().and_then(|renderer| na_render::texture::residency(&renderer.materials.textures))
    }

    /// Binds anew the materials of every model whose streamed textures have
    /// changed what the GPU holds of them ([`na_render::texture::Streamed`]):
    /// until then a material holds the texture as it was.
    fn rebind_textures(&mut self, device: &wgpu::Device) {
        let changes = na_render::texture::changes();
        let Some(renderer) = &self.renderer else { return };
        // (A model just made ours may have been made before a change.)
        if changes == self.texture_changes && !self.promoted {
            return;
        }
        self.texture_changes = changes;
        let materials = &renderer.materials;
        for slot in self.models.values_mut() {
            if let Slot::Loaded(model) | Slot::Arrived(model) = slot {
                model.rebind(device, materials);
            }
        }
        for model in self.flora.values_mut().chain(self.upscaled.values_mut()) {
            model.rebind(device, materials);
        }
    }

    /// Makes the models that have arrived ours, and tells the game's draw
    /// calls which those are, for the frame that follows this one: every
    /// model that is loaded and that we can draw the way the game draws it.
    fn promote(&mut self) {
        for (id, slot) in self.models.iter_mut() {
            if matches!(slot, Slot::Arrived(_)) {
                let Slot::Arrived(mut model) = std::mem::replace(slot, Slot::Loading) else { unreachable!() };
                for part in self.sunless_parts.get(id).into_iter().flatten() {
                    let (batches, _) = model.pick(&[(part.0 as u32, part.1, part.2)]);
                    model.set_sunless(&batches);
                }
                *slot = Slot::Loaded(model);
                self.promoted = true;
            }
        }
        if self.renderer.is_some() {
            publish(self.models.iter().filter(|(_, slot)| matches!(slot, Slot::Loaded(_))).map(|(model, _)| *model));
            publish_water(self.models.iter().filter_map(|(model, slot)| match slot {
                // With the game's water, ours has the surfaces of
                // `ps_fp_wtr01` all the same (fallen leaves on a forest's
                // paths, foam, blown sand): drawn by the game over our
                // picture they were lit by its own shadows, and a forest's
                // leaves lay in the sun where the ground about them was in
                // our shade (2026-10-30).
                Slot::Loaded(loaded) => Some((*model, loaded.water_parts(!ours_water()))),
                _ => None,
            }));
        }
    }

    /// Call when the commands [`Remake::render`] recorded have been submitted.
    /// Hands over the game's light maps (the light, and the way it mostly
    /// comes from: arrays of atlases the bridge keeps copied from the
    /// game's), for the next frame.
    pub fn set_light_maps(&mut self, maps: [wgpu::Texture; 2]) {
        self.light_maps = Some(maps);
    }

    pub fn submitted(&mut self) {
        if let Some(timer) = &mut self.timer {
            timer.submitted();
        }
    }

    /// For the diagnostics run, at every `Present`: writes down the last
    /// count of who drew the lit scene, if it hasn't been, and logs what the
    /// game has gone on drawing that it shouldn't: a model we can't draw at
    /// once, geometry the scene doesn't know after two counts in a row (a
    /// second), and one still loading after four (two seconds; not while
    /// the renderer is still being built, which nothing can load before).
    /// Returns a name for a bookmark to picture it by, now and then, for
    /// all but the slow loads.
    pub fn note_census(&mut self) -> Option<String> {
        let done = CENSUSES.load(Ordering::Relaxed);
        if done == self.census_told {
            return None;
        }
        self.census_told = done;
        let census = census().1.clone()?;
        let mut rows = vec![crate::diag::LeftoverRow { kind: "ours", name: String::new(), draws: census.ours, state: String::new() }];
        let (mut found, mut slow) = (Vec::new(), Vec::new());
        let mut streaks = HashMap::new();
        for (model, draws) in &census.theirs {
            let name = scene::model_name(*model);
            let state = match self.models.get(model) {
                _ if !we_draw(name) => "by choice",
                None | Some(Slot::Loading) => "loading",
                Some(Slot::Arrived(_) | Slot::Loaded(_)) => "loaded, not ours yet",
                Some(Slot::Broken) => "unreadable",
                Some(Slot::LeftToTheGame) => "drawn a way we can't follow",
            };
            rows.push(crate::diag::LeftoverRow { kind: "model", name: name.to_owned(), draws: *draws, state: state.to_owned() });
            let loading = matches!(state, "loading" | "loaded, not ours yet");
            if state == "by choice" || (loading && self.renderer.is_none()) {
                continue;
            }
            let streak = self.leftover_streaks.get(model).copied().unwrap_or(0) + 1;
            streaks.insert(*model, streak);
            let said = format!("{} ({state}, {draws} draws)", name.split(':').next().unwrap_or(name));
            match (loading, streak) {
                (true, 4) => slow.push(said),
                (false, 1) => found.push(said),
                _ => {}
            }
        }
        self.leftover_streaks = streaks;
        let mut streaks = HashMap::new();
        for ((vertex, pixel), draws) in &census.unknown {
            let shaders = format!("{vertex} + {pixel}");
            let streak = self.unknown_streaks.get(&shaders).copied().unwrap_or(0) + 1;
            if streak == 2 {
                found.push(format!("geometry the bridge doesn't know, drawn with {shaders} ({draws} draws)"));
            }
            rows.push(crate::diag::LeftoverRow { kind: "unknown", name: shaders.clone(), draws: *draws, state: String::new() });
            streaks.insert(shaders, streak);
        }
        self.unknown_streaks = streaks;
        const WHY: [&str; 5] = ["no model for its vertex buffer", "a placement buffer too large to follow", "its placements still to be read back", "a placement buffer that places nothing", "nothing drew before the lit pass"];
        for (why, draws) in census.why.iter().enumerate().filter(|(_, draws)| **draws > 0) {
            rows.push(crate::diag::LeftoverRow { kind: "why", name: WHY.get(why).copied().unwrap_or("?").to_owned(), draws: *draws, state: String::new() });
        }
        crate::diag::leftovers(&rows);
        let at = crate::diag::camera().unwrap_or([f32::NAN; 3]);
        if !slow.is_empty() {
            log!(
                "diag: SLOW LOAD: the game has drawn these itself for two seconds while ours load ({} still loading): {} (the camera at ({:.1}, {:.1}, {:.1}))",
                self.asked_at.len(),
                slow.join("; "),
                at[0],
                at[1],
                at[2]
            );
        }
        if found.is_empty() {
            return None;
        }
        log!("diag: LEFTOVER: the game still draws {} (the camera at ({:.1}, {:.1}, {:.1}))", found.join("; "), at[0], at[1], at[2]);
        if self.leftover_pictured.is_some_and(|at| at.elapsed() < Duration::from_secs(20)) {
            return None;
        }
        self.leftover_pictured = Some(Instant::now());
        Some("leftover".to_owned())
    }

    /// For a bookmark: the scene as the remake view has it now, in words.
    pub fn describe(&self) -> String {
        let mut out = String::new();
        let Some(snapshot) = scene::snapshot() else { return "the game isn't drawing a world\n".to_owned() };
        let c = &snapshot.camera.inverse_view;
        out += &format!("camera at ({:.2}, {:.2}, {:.2}); sun toward {:?}, the game's own {:?} strong\n", c[3], c[7], c[11], snapshot.to_sun, snapshot.light.map(|light| light.sun()));
        out += &format!("level of detail {}; {} placements in view, {} casting; {} posed models\n", self.detail.lod.name(), self.seen.places(), self.cast.places(), self.posed.len());
        out += &format!(
            "lamps: the game's {:?}, ours {}; spots: the game's {:?}, ours {}; cube maps: the game's {:?}, ours {}\n",
            self.lamps_said.0, self.lamps_said.1, self.spots_said.0, self.spots_said.1, self.cubes_said.0, self.cubes_said.1
        );
        out += "\nmodels in the camera's list (name, placements, state, levels it has):\n";
        let mut places: BTreeMap<u32, usize> = BTreeMap::new();
        for group in &self.seen.wanted {
            *places.entry(group.model).or_default() += group.transforms.len();
        }
        for (model, count) in &places {
            let (state, levels) = match self.models.get(model) {
                Some(Slot::Loaded(loaded)) => ("ours", loaded.levels.mask()),
                Some(Slot::Loading | Slot::Arrived(_)) | None => ("loading", 0),
                Some(Slot::Broken) => ("unreadable", 0),
                Some(Slot::LeftToTheGame) => ("the game's", 0),
            };
            let levels: Vec<String> = (0..7).filter(|bit| levels & (1 << bit) != 0).map(|bit| bit.to_string()).chain((levels & 0x80 != 0).then(|| "none".to_owned())).collect();
            let swapped = if self.flora.contains_key(model) || self.upscaled.contains_key(model) { " (the pack's replacement)" } else { "" };
            out += &format!("  {} x{count}, {state}{swapped}, levels {}\n", scene::model_name(*model), levels.join(" "));
        }
        out += "\nposed models:\n";
        for (model, _) in &self.posed {
            out += &format!("  {}\n", scene::model_name(*model));
        }
        if let Some(census) = census().1.clone() {
            out += &format!("\nthe last count of who drew the lit scene: {} of the game's draws were in our picture; the game drew itself:\n", census.ours);
            for (model, draws) in &census.theirs {
                out += &format!("  {} x{draws}{}\n", scene::model_name(*model), if we_draw(scene::model_name(*model)) { "" } else { " (by choice)" });
            }
            for ((vertex, pixel), draws) in &census.unknown {
                out += &format!("  geometry it doesn't know, {vertex} + {pixel} x{draws}\n");
            }
        }
        out
    }

    /// Logs what the view is drawing and what it costs, since the last call.
    pub fn report(&mut self) {
        let (mut loading, mut broken, mut left, mut loaded) = (0, 0, 0, 0);
        for slot in self.models.values() {
            match slot {
                Slot::Loading => loading += 1,
                Slot::Broken => broken += 1,
                Slot::LeftToTheGame => left += 1,
                Slot::Loaded(_) | Slot::Arrived(_) => loaded += 1,
            }
        }
        let models = |drawn: &Drawn| drawn.models().collect::<std::collections::BTreeSet<u32>>().len();
        // The scene's GPU time by its parts, when it was measured.
        let mut scene_parts: Option<[f64; 5]> = None;
        let ours = match (&self.renderer, self.frames) {
            (None, _) => "the renderer isn't built yet".to_owned(),
            (_, 0) => "nothing drawn (the game isn't drawing a world)".to_owned(),
            (Some(renderer), frames) => {
                let gpu = match &mut self.timer {
                    Some(timer) if timer.samples > 0 => {
                        let ms = |total: f64| total / timer.samples as f64;
                        let part = |at: usize| ms(timer.parts_ms[at]);
                        let text = format!(
                            " and {:.2} ms of GPU ({:.2} before the scene: {:.2} the world rays are traced in, {:.2} the light probes, {:.2} the shadow maps, {:.2} the map of what bounces the sun; {:.2} the scene, {:.2} resolving it, {:.2} after; {} frames measured)",
                            ms(timer.total_ms),
                            part(0) + part(1) + part(2) + part(3),
                            part(0),
                            part(1),
                            part(2),
                            part(3),
                            part(4) + part(5) + part(6) + part(7) + part(8),
                            part(9),
                            part(10),
                            timer.samples
                        );
                        scene_parts = Some([part(4), part(5), part(6), part(7), part(8)]);
                        (timer.total_ms, timer.parts_ms, timer.samples) = (0.0, Default::default(), 0);
                        text
                    }
                    _ => String::new(),
                };
                let ms = |spent: Duration| spent.as_secs_f64() * 1000.0 / frames as f64;
                format!(
                    "{:.2} ms of CPU ({:.2} making the lists, {:.2} posing, {:.2} recording the frame){gpu} per frame over {frames} frames, in which the camera's list was made over {} times and the shadows' {}; {} placements in view, {} shadow maps redrawn last frame",
                    self.cpu.as_secs_f64() * 1000.0 / frames as f64,
                    ms(self.spent[0]),
                    ms(self.spent[1]),
                    ms(self.spent[2]),
                    self.seen.builds,
                    self.cast.builds,
                    renderer.stats.camera_instances,
                    renderer.stats.cascades_baked
                )
            }
        };
        (self.seen.builds, self.cast.builds) = (0, 0);
        if !self.unshadowed.is_empty() {
            log!("remake view: scenery the game doesn't cast, cast by what the camera sees of it: {}", self.unshadowed.join(", "));
        }
        log!(
            "remake view: {} models in {} places for the camera, {} in {} for shadows ({loaded} loaded, {loading} loading, {broken} unreadable, {left} left to the game); {ours}",
            models(&self.seen),
            self.seen.places(),
            models(&self.cast),
            self.cast.places()
        );
        if let Some([depth, sun, bounce, lit, fog]) = scene_parts {
            log!("remake view: the scene's GPU time: {depth:.2} ms the depth pre-pass, {sun:.2} the sun's visibility (and its rays), {bounce:.2} the bounced light (or global illumination's rays), {lit:.2} the lit pass with the grass, {fog:.2} the fog");
        }
        let posed = self.posed.len();
        log!(
            "remake view: besides the scenery, {} models in {} places cast shadows that don't hold still, and {posed} models are posed by their bones",
            models(&self.fleeting),
            self.fleeting.places()
        );
        if let Some(snapshot) = scene::snapshot() {
            let c = &snapshot.camera.inverse_view;
            log!(
                "remake view: the camera is at ({:.1}, {:.1}, {:.1}); the sun is toward {:?}, and the game's own is {:?} strong (8, 7.2, 6.4 is what ours was matched to)",
                c[3],
                c[7],
                c[11],
                snapshot.to_sun,
                snapshot.light.map(|light| light.sun())
            );
        }
        let levels = |counts: [u32; 4]| counts.map(|count| count.to_string()).join(" / ");
        let [changes, came, went] = self.lods.begun();
        log!(
            "remake view: levels of detail ({}): of the meshes in view that have more than one, {} are drawn at LOD0 / LOD1 / LOD2 / LOD3, where the game asked for {}; since the last report {changes} changes of level begun on what stands still and {} on what is posed, {came} placements faded in and {went} out, each taking {:.2} s; {} placements kept track of",
            self.detail.lod.name(),
            levels(self.seen.drawn),
            levels(self.seen.asked),
            std::mem::take(&mut self.posed_changes),
            fade_seconds(),
            self.lods.known()
        );
        match self.ambient_said {
            Some(a) => log!(
                "remake view: surroundings: the game's light there is red {:.3?}, green {:.3?}, blue {:.3?} (from everywhere, then the side more comes from), blend rate {:.3?}; {}",
                &a[0..4],
                &a[4..8],
                &a[8..12],
                &a[12..16],
                if self.ambient_used { "ours takes it" } else { "ours is the sky's" }
            ),
            None => log!("remake view: surroundings: the game's light of them couldn't be read; ours is the sky's"),
        }
        match self.lamps_said {
            (Some(theirs), ours) => log!("remake view: lamps: the game has {theirs} point lights here; ours lights {ours} of them"),
            (None, _) => log!("remake view: lamps: the game's point lights couldn't be read (their buffer was made before the view was on)"),
        }
        log!("remake view: the sun's shadow: the game keeps it off {} parts of models met so far, and so does ours", self.sunless_seen);
        if let (Some(theirs), ours) = self.spots_said {
            log!("remake view: spots: the game has {theirs} spot lights for every mesh here; ours lights {ours} of them");
        }
        log!(
            "remake view: models: {} let go so far (only when the card's memory is past {:.0}% of what the process may hold, which is at {:.0}% now)",
            self.let_go,
            MEMORY_SHORT * 100.0,
            if self.memory.1 > 0 { self.memory.0 as f64 / self.memory.1 as f64 * 100.0 } else { 0.0 }
        );
        match self.cubes_said {
            (Some(theirs), ours, [shade, mirrored]) => log!(
                "remake view: cubes: the game has {theirs} cube maps near here; ours has {ours} of them, {} and {}; the game has redrawn one {} times since the view was on; {}",
                if shade { "which light the shade" } else { "not for the light in the shade" },
                if mirrored { "are what surfaces mirror" } else { "not for what surfaces mirror" },
                scene::cube_map_changes(),
                match scene::cube_readings() {
                    said if said.changed + said.held_back > 0 => format!(
                        "of {} readings since the last report {} were taken as a change, by {:.1}% of the map's brightness on average and {:.0}% at most ({} by more than a quarter; one side of a map by {:.0}% at most), and {} were held back until a second reading says the same",
                        said.read,
                        said.changed,
                        said.sum / said.changed.max(1) as f32 * 100.0,
                        said.most * 100.0,
                        said.much,
                        said.side_most * 100.0,
                        said.held_back
                    ),
                    said => format!("none of {} readings since the last report found a map changed", said.read),
                }
            ),
            (None, ..) => log!("remake view: cubes: the game's cube maps couldn't be read; the shade is lit by the game's measure of the place, or by the sky"),
        }
        if let Some(((game, colour), followed, ours)) = self.fog_said {
            log!(
                "remake view: fog: the game's begins at {:.1} m, rises by {:.5} a metre to the power {:.2}, and is coloured {:.3?}; ours {}, coloured {}{}",
                game[0],
                game[1],
                game[2],
                colour,
                if followed { "follows that" } else { "is its own (the game gives none here)" },
                ours.map_or("as the sky".to_owned(), |c| format!("{c:.4?}")),
                if self.fog_cube_said { " times the game's fog cube by direction" } else { " (the game's fog cube couldn't be read: a colour measured at the Factory entrance stands in)" }
            );
        }
        match self.shafts_said {
            Ok(Some(game)) => {
                let n = &game.numbers;
                let count = (n[19].max(0.0) as usize).min(4);
                let stretches: Vec<String> = (0..count).map(|i| format!("{:.0}-{:.0} m by depth, {:.4?} a step of {:.1} m", n[i * 4], n[i * 4 + 1], [n[16 + i * 4], n[17 + i * 4], n[18 + i * 4]], (n[i * 4 + 1] - n[i * 4]) / n[i * 4 + 2].max(1e-3))).collect();
                let lean = n[38] / 2.0;
                log!(
                    "remake view: light shafts: the game's {} pass has {}; lean {:.2}; air by distance {}{}",
                    if game.simple { "simple" } else { "full" },
                    stretches.join(", "),
                    lean,
                    match game.air {
                        Some(air) => format!("{air:.2?} out to {:.0} m", 1.0 / n[35].max(1e-6)),
                        None if game.simple => format!("{:.2} everywhere", n[40]),
                        None => "even (not read)".to_owned(),
                    },
                    if game_shafts(&game, 1.0).is_none() { "; that makes no sense, so ours has none" } else { "" }
                );
            }
            Ok(None) => log!("remake view: light shafts: the game has no shaft pass here, so ours has none"),
            Err(()) => log!("remake view: light shafts: the game's shaft pass couldn't be read; ours are the City Ruins' measure"),
        }
        if self.rays_said != (0, 0) {
            match self.renderer.as_ref().map(|renderer| (renderer.stats.traced, renderer.rays.triangles, renderer.rays.moving, renderer.rays.kept(), renderer.rays.built, &renderer.rays)) {
                Some((placements, triangles, moving, kept, built, rays)) if placements > 0 => log!(
                    "remake view: rays: {} quarter-rays a pixel towards the sun and {} about one pixel in four, into {placements} placements ({triangles} triangles); {kept} models have bottom levels, {built} built since the view was on; what bones bend: {moving} draws of {} triangles, {} vertices bent for them; the still world's top level built {} times and the bent one {} since the view was on; models whose triangles' colours didn't fit: {}",
                    self.rays_said.0,
                    self.rays_said.1,
                    rays.bent_triangles,
                    rays.bent_vertices,
                    rays.still_builds,
                    rays.bent_builds,
                    rays.tri_left_out
                ),
                _ => log!("remake view: rays: asked for, but none are sent (this graphics card or its driver traces none, or nothing that stands still is placed)"),
            }
        }
        if let Some(renderer) = self.renderer.as_mut() {
            match renderer.stats.gi {
                0 => {}
                1 => log!("remake view: global illumination: asked for, but this device traces no rays"),
                2 => log!("remake view: global illumination: asked for, but there is no sun or no ray world this frame"),
                gi => {
                    if gi == 4 {
                        log!("remake view: global illumination: path traced ({} bounces a path), with shadows and reflections by rays", renderer.stats.path_bounces);
                    }
                    log!("remake view: global illumination: the light probes are brought up to date every frame");
                    if let Some(report) = renderer.take_gi_report() {
                        log!("remake view: global illumination: {report}");
                    }
                    renderer.ask_gi_report();
                }
            }
        }
        if self.detail.grass {
            log!(
                "remake view: grass: {} patches of {} kinds grown as blades, {} blades if all were up close; {} patches in view last frame",
                self.grown.0,
                self.turfs.len(),
                self.grown.1,
                self.renderer.as_ref().map_or(0, |renderer| renderer.stats.grass_patches)
            );
        }
        let posed = self.posed_account;
        log!(
            "remake view: posed models with levels of detail: {} models, {} bodies last frame; {} batches drawn that the game didn't draw, on other levels' bones, {} of those bones in an ancestor's place; {} meshes kept at the game's level for want of bones",
            self.trackers.len(),
            posed.bodies,
            posed.posed,
            posed.stood_in,
            posed.kept
        );
        let unmatched = self.seen.unmatched + self.cast.unmatched + self.fleeting.unmatched + self.posed_batches.values().filter(|batch| batch.is_none()).count();
        if unmatched > 0 {
            log!("remake view: {unmatched} of the game's draw calls matched no part of their model");
        }
        if let Some(cost) = scene::cost() {
            log!(
                "remake view: reading the scene takes {:.3} ms per frame for {:.0} draw calls ({:.0} of them asking D3D11 what is bound) and {:.3} ms for {:.0} buffer writes ({} world matrices read back from the GPU so far; {} looks since the last report had to wait a frame for theirs, and the game drew those itself meanwhile)",
                cost.draws_ms,
                cost.draws,
                cost.asked,
                cost.writes_ms,
                cost.writes,
                cost.read_back,
                cost.waited
            );
            for event in scene::cube_events() {
                log!("remake view: cubes: {event}");
            }
        }
        let taken = TAKEN_TOTAL.swap(0, Ordering::Relaxed);
        if self.frames > 0 {
            log!(
                "remake view: {:.0} of the game's draw calls a frame are left out (its depth pre-pass and its lit pass together): our picture has what they drew",
                taken as f64 / self.frames as f64
            );
        }
        if let Some(census) = census().1.clone() {
            // Who drew the lit scene, in the last frame that was counted.
            let (mut by_choice, mut waiting, mut cannot) = (Vec::new(), Vec::new(), Vec::new());
            for (model, draws) in &census.theirs {
                let name = scene::model_name(*model);
                let entry = format!("{} x{draws}", name.split(':').next().unwrap_or(name));
                match self.models.get(model) {
                    _ if !we_draw(name) => by_choice.push(entry),
                    Some(Slot::Loading | Slot::Arrived(_) | Slot::Loaded(_)) | None => waiting.push(entry),
                    Some(Slot::Broken) => cannot.push(format!("{entry} (unreadable)")),
                    Some(Slot::LeftToTheGame) => cannot.push(format!("{entry} (drawn a way we can't follow)")),
                }
            }
            let unknown: u32 = census.unknown.values().sum();
            let theirs: u32 = census.theirs.values().sum();
            let list = |names: &[String]| if names.is_empty() { "none".to_owned() } else { names.join(", ") };
            log!(
                "remake view: who draws the lit scene: {} of the game's draws are in our picture; the game still makes {}: by choice {}; of models not ours yet {}; of models we can't draw {}; {unknown} of geometry the bridge doesn't know",
                census.ours,
                theirs + unknown,
                list(&by_choice),
                list(&waiting),
                list(&cannot)
            );
            if unknown > 0 {
                let mut shaders: Vec<_> = census.unknown.iter().collect();
                shaders.sort_by_key(|(_, draws)| std::cmp::Reverse(**draws));
                let shaders: Vec<String> = shaders.iter().take(12).map(|((vertex, pixel), draws)| format!("{vertex} + {pixel} x{draws}")).collect();
                log!("remake view: the geometry it doesn't know is drawn with {}", shaders.join(", "));
            }
            let (why, most) = (census.why, scene::unfollowed_most());
            if unknown > 0 || most > 0 {
                log!(
                    "remake view: why it doesn't know them: {} have no model for their vertex buffer, {} a placement buffer too large to follow (the largest since the last report {most} bytes), {} one still to be read back, {} one that places nothing, and {} nothing drew before the lit pass",
                    why[0],
                    why[1],
                    why[2],
                    why[3],
                    why[4]
                );
            }
        }
        let tints = scene::TINTS.each_ref().map(|count| count.swap(0, Ordering::Relaxed));
        if tints.iter().any(|count| *count > 0) {
            log!(
                "remake view: posed draws' mesh colours (how hair is dyed): {} known, {} read back from the card now, {} still on their way back, {} not to be had this frame; {} parts' last colours kept",
                tints[0],
                tints[1],
                tints[2],
                tints[3],
                self.tints.len()
            );
        }
        let (late, never) = (TROUBLE.0.swap(0, Ordering::Relaxed), TROUBLE.1.swap(0, Ordering::Relaxed));
        if late + never > 0 {
            log!(
                "remake view: TROUBLE: in {late} frames the game went on drawing what is ours after our picture was in, and in {never} the picture was never put in; the picture now goes in at the game's {}th leaving of the lit scene",
                PUT_AT.load(Ordering::Relaxed)
            );
        }
        let (differ, agree) = (scene::SUNS.0.swap(0, Ordering::Relaxed), scene::SUNS.1.swap(0, Ordering::Relaxed));
        if differ > 0 {
            log!("remake view: the sun: in {differ} frames the game's shadow constants pointed elsewhere than the sun it lights by (taken), in {agree} they agreed");
        }
        let restless = scene::restless();
        if !restless.is_empty() {
            log!("remake view: between frames, {}", restless.join("; "));
        }
        self.frames = 0;
        self.cpu = Duration::ZERO;
        self.spent = Default::default();
    }
}

/// Our renderer's frame, from the game's camera, for the game's pipeline.
/// The game's light of the surroundings, as our renderer takes it: the
/// three colours' numbers as illuminance in our units. The game multiplies a
/// surface's colour by what its numbers work out to (and by
/// `g_CubeBlendRate.x`); ours divides illuminance by pi, and our units are
/// the game's over `gain`. `None` where the numbers say nothing (all zero,
/// as on a loading screen).
fn game_surroundings(ambient: &[f32; scene::AMBIENT_FLOATS], gain: f32) -> Option<[[f32; 4]; 3]> {
    let everywhere = [ambient[0], ambient[4], ambient[8]];
    if !everywhere.iter().all(|c| c.is_finite() && *c >= 0.0) || everywhere.iter().sum::<f32>() <= 1e-6 {
        return None;
    }
    let rate = if ambient[12].is_finite() && ambient[12] > 0.01 { ambient[12].min(4.0) } else { 1.0 };
    let by = std::f32::consts::PI * rate / gain.max(1e-3);
    Some(std::array::from_fn(|colour| std::array::from_fn(|i| ambient[colour * 4 + i] * by)))
}

/// `shafts`: the game's light shafts as [`scene::game_shafts`] says.
fn frame_params(camera: &Camera, to_sun: Option<[f32; 3]>, light: Option<Light>, ambient: Option<[f32; scene::AMBIENT_FLOATS]>, shafts: Result<Option<scene::GameShafts>, ()>, dt: f32, settings: View) -> FrameParams {
    let view = Mat4::from_cols_array(&camera.view).transpose();
    let to_world = Mat4::from_cols_array(&camera.inverse_view).transpose();
    let camera_pos = to_world.w_axis.truncate();
    // The camera looks down its own -z.
    let forward = -to_world.z_axis.truncate().normalize_or_zero();
    // The game's projection gives the field of view; the depth range is
    // ours (reversed, with no far plane).
    let p = &camera.projection;
    let projection = Mat4::perspective_infinite_reverse_rh(2.0 * (1.0 / p[5]).atan(), p[5] / p[0], NEAR);
    // The game's own depth, for what it draws over ours: its clip z is
    // p[10] * z + p[11], which puts its near plane at p[11] / p[10] and its
    // far one at p[11] / (p[10] + 1).
    let depths = Depths { near: NEAR, p22: p[10], p23: p[11], their_near: p[11] / p[10], their_far: p[11] / (p[10] + 1.0) };
    let mut sky = SkyState::studio(to_sun.map_or(DEFAULT_SUN, Vec3::from));
    // The game's own sun for the place: dimmer under cloud, another colour
    // at dusk, and none at all indoors, where ours mustn't shine either.
    let sun = light.map_or(Vec3::ONE, |light| Vec3::from(light.sun()) / MATCHED_SUN);
    let level = sun.max_element().clamp(0.0, 1.0);
    let sky_level = SUNLESS_SKY + (1.0 - SUNLESS_SKY) * level;
    sky.light_color *= sun;
    sky.sun_illuminance *= level;
    sky.sky_luminance *= sky_level;
    sky.ambient *= settings.ambient * sky_level;
    // Indoors the game's sun isn't quite nothing (a few ten-millionths),
    // but nothing that casts a shadow.
    if level < 1e-3 {
        sky.shadow_strength = 0.0;
    }
    FrameParams {
        fog_density: FrameParams::default().fog_density * settings.haze / settings.fog_distance.max(0.05),
        surroundings: ambient.filter(|_| settings.ambient_game).and_then(|ambient| game_surroundings(&ambient, settings.gain)),
        occlusion: na_render::Occlusion { sky: settings.sky_taps, contact: settings.contact_steps, sun_rays: settings.sun_rays, near_rays: settings.near_rays, near_strength: settings.near_strength },
        // The walked fog is the game's own where the game says what its fog
        // is: its colour, as thick, as far off. The two fog settings
        // multiply that.
        fog: {
            let own = light.as_ref().and_then(|light| game_fog(light, settings.gain));
            // The game's shafts for the place, as its shaft pass is given
            // them; none where it has none (no pass) or no sun.
            let game_shafts = match shafts {
                Ok(Some(game)) if level >= 1e-3 => Some(game_shafts(&game, settings.gain).unwrap_or(NO_SHAFTS)),
                Ok(_) => Some(NO_SHAFTS),
                Err(()) => None,
            };
            FogSettings {
                classic: settings.fog_classic,
                game_shafts,
                steps: settings.fog.steps(),
                density: FogSettings::default().density / settings.fog_distance.max(0.05),
                curve: own.map(|([start, rate, power], _)| [start * settings.fog_distance, rate / settings.fog_distance.max(0.05), power]),
                thick: settings.haze,
                colour: own.map(|(_, colour)| colour),
                shafts: settings.shafts,
                // The game's own shafts (`vledirectional`, its `LightColor`
                // over the length of a step: the same in every frame traced
                // by day in the City Ruins), in our units, as strong and as
                // coloured as the game's sun here is against the sun they
                // were measured under; and none where the game has no sun.
                // (They were the same everywhere at first: in the room
                // inside the Factory, where no shadow map keeps them out
                // from under the roof, the whole room was lit air.)
                // Where the game's own couldn't be read, or there are none.
                shaft_light: Some(if level < 1e-3 || game_shafts.is_some() { [0.0; 3] } else { std::array::from_fn(|c| GAME_SHAFT[c] * sun[c] / settings.gain.max(1e-3)) }),
                ..Default::default()
            }
        },
        smoothing: settings.smoothing,
        reflections: settings.reflections,
        screen_reflections: settings.screen_reflections,
        leaves: settings.leaves,
        bounce: settings.bounce,
        gi: settings.gi,
        // (64, 128 or 192 rays a probe: low, medium or high.)
        gi_quality: (settings.gi.0 / 64).saturating_sub(1).min(2) as u8,
        gi_rays: settings.gi_rays,
        gi_path: settings.gi_path,
        view,
        projection,
        camera_pos,
        shadow_filter: settings.shadow_filter,
        shadow_focus: camera_pos + forward * FOCUS_AHEAD,
        sky,
        dt,
        present: Present::Scene { gain: settings.gain, depths },
        depth_first: !ONE_PASS.load(Ordering::Relaxed),
        debug: match DEBUG.load(Ordering::Relaxed) {
            1 => DebugView::Albedo,
            2 => DebugView::Normal,
            3 => DebugView::Mask,
            4 => DebugView::Shadow,
            5 => DebugView::Layers,
            DEBUG_DETAIL => DebugView::Detail,
            7 => DebugView::Sway,
            8 => DebugView::Cascades,
            9 => DebugView::Gi,
            10 => DebugView::Baked,
            11 => DebugView::Direct,
            12 => DebugView::Texels,
            13 => DebugView::Near,
            14 => DebugView::Reflect,
            15 => DebugView::Water,
            _ => DebugView::Lit,
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A row-major matrix, as the game stores them.
    fn rows(m: Mat4) -> [f32; 16] {
        m.transpose().to_cols_array()
    }

    #[test]
    fn our_camera_stands_where_the_game_s_does() {
        let eye = Vec3::new(120.0, 4.0, -35.0);
        let view = Mat4::look_at_rh(eye, eye + Vec3::new(1.0, -0.2, 0.3), Vec3::Y);
        // The game's own projection: 50 degrees tall, 16:9, a far plane.
        let game_projection = Mat4::perspective_rh(50f32.to_radians(), 16.0 / 9.0, 0.1, 10000.0);
        let camera = Camera { view: rows(view), projection: rows(game_projection), inverse_view: rows(view.inverse()) };
        let params = frame_params(&camera, Some([0.0, 1.0, 0.0]), None, None, Ok(None), 1.0 / 60.0, View { split: 0.0, gain: 2.0, ambient: 0.5, haze: 3.0, fog_distance: 1.0, shafts: 1.0, ambient_game: true, mirror_game: false, sky_taps: 5, contact_steps: 10, sun_rays: 0, near_rays: 0, near_strength: 1.0, lamps: 32, bounce: (0, 1.0), gi: (0, 1.0), gi_rays: false, gi_path: 0, smoothing: Smoothing::Off, reflections: None, screen_reflections: false, lod: Lod::Medium, flora: true, bushes: true, trees: Trees::Generated, grass: Grass::Medium, grass_kind: GrassKind::Lush, grass_tall: 1.0, grass_rays: true, shadows: Shadows::High, shadow_filter: true, fog: Fog::Medium, fog_classic: false, leaves: na_render::renderer::LEAVES });
        assert_eq!(params.smoothing, Smoothing::Off);
        // Ours is handed over with its depth in the game's terms: the planes
        // of the game's own projection.
        let Present::Scene { gain, depths } = params.present else { panic!("the frame is for the game's pipeline") };
        assert_eq!(gain, 2.0);
        assert!((depths.their_near - 0.1).abs() < 1e-4 && (depths.their_far - 10000.0).abs() < 20.0, "{depths:?}");
        // A point 25 m in front of the camera, through the game's projection.
        let clip = game_projection * glam::Vec4::new(0.0, 0.0, -25.0, 1.0);
        assert!((-depths.p22 + depths.p23 / 25.0 - clip.z / clip.w).abs() < 1e-6);
        assert_eq!(params.sky.ambient, SkyState::studio(Vec3::Y).ambient * 0.5);
        assert_eq!(params.fog_density, FrameParams::default().fog_density * 3.0);

        // Where the game has no sun (indoors), neither have we, and little sky.
        let mut dark = [0f32; 32];
        dark[4..7].copy_from_slice(&[0.0, 1.0, 0.0]);
        let indoors = frame_params(&camera, Some([0.0, 1.0, 0.0]), Some(Light(dark)), None, Ok(None), 1.0 / 60.0, View::default());
        assert_eq!(indoors.sky.light_color, Vec3::ZERO);
        assert_eq!(indoors.sky.shadow_strength, 0.0);
        assert!(indoors.sky.ambient < 0.2 * frame_params(&camera, Some([0.0, 1.0, 0.0]), None, None, Ok(None), 1.0 / 60.0, View::default()).sky.ambient);
        // And where its sun is what ours was matched to, ours is as it was.
        let mut clear = dark;
        clear[..3].copy_from_slice(&[8.0, 7.2, 6.4]);
        let outdoors = frame_params(&camera, Some([0.0, 1.0, 0.0]), Some(Light(clear)), None, Ok(None), 1.0 / 60.0, View::default());
        assert!(outdoors.sky.light_color.abs_diff_eq(SkyState::studio(Vec3::Y).light_color, 1e-4));

        assert!(params.view.abs_diff_eq(view, 1e-5));
        assert!(params.camera_pos.abs_diff_eq(eye, 1e-3));
        let ahead = (params.shadow_focus - eye).normalize();
        assert!(ahead.abs_diff_eq(Vec3::new(1.0, -0.2, 0.3).normalize(), 1e-3), "{ahead}");
        // A point lands on the same pixel through either projection.
        let point = eye + Vec3::new(30.0, 2.0, 11.0);
        let through = |projection: Mat4| {
            let clip = projection * view * point.extend(1.0);
            (clip.x / clip.w, clip.y / clip.w)
        };
        let (ours, theirs) = (through(params.projection), through(game_projection));
        assert!((ours.0 - theirs.0).abs() < 1e-4 && (ours.1 - theirs.1).abs() < 1e-4, "{ours:?} {theirs:?}");
        assert_eq!(params.sky.sun_dir, Vec3::Y);
    }

    /// The game's shaft pass numbers at the Factory entrance and in the City
    /// Ruins, as frame traces (2026-10) recorded them.
    fn shaft_numbers(city: bool) -> [f32; scene::SHAFT_FLOATS] {
        let mut n = [0f32; scene::SHAFT_FLOATS];
        let rows: [[f32; 4]; 10] = if city {
            [[0.1, 30.0, 9.966666, 1.0], [30.0, 300.0, 45.0, 1.0], [300.0, 300.0, 0.0, 1.0], [300.0, 300.0, 0.0, 1.0], [0.021, 0.0189, 0.0168, 2.0], [0.042, 0.0378, 0.0336, 2.0], [0.090999, 0.081899, 0.072799, 2.0], [0.090999, 0.081899, 0.072799, 2.0], [0.182455, -0.872423, 0.453418, 0.003333], [0.1849, 1.3249, 1.14, 0.006667]]
        } else {
            [[0.1, 30.0, 5.98, 1.0], [30.0, 160.0, 13.0, 1.0], [160.0, 200.0, 2.666667, 1.0], [200.0, 400.0, 13.333333, 1.0], [0.045, 0.03825, 0.027, 2.0], [0.09, 0.0765, 0.054, 2.0], [0.135, 0.11475, 0.081, 2.0], [0.135, 0.11475, 0.081, 2.0], [-0.031157, -0.934871, -0.353618, 0.006667], [0.1296, 1.4096, 1.28, 0.013333]]
        };
        for (i, row) in rows.iter().enumerate() {
            n[i * 4..i * 4 + 4].copy_from_slice(row);
        }
        n
    }

    #[test]
    fn our_shafts_are_the_games_for_the_place() {
        let gain = 6.0;
        let factory = game_shafts(&scene::GameShafts { numbers: shaft_numbers(false), simple: false, air: None }, gain).unwrap();
        // Two stretches are walked of the four given (`LightColor[0].w`).
        assert_eq!(factory.count, 2);
        // A stretch adds a step's light for each of its steps, so ours,
        // a metre of depth at a time, adds as much over the stretch.
        let [near, far] = factory.stretches[0].0;
        assert!(((far - near) * factory.stretches[0].1[0] * gain - 0.045 * 5.98).abs() < 1e-5);
        assert_eq!(factory.stretches[1].0, [30.0, 160.0]);
        // About 0.009 a metre in the Factory, yellower than the City Ruins'
        // 0.007; the forward lean is the game's own (g 0.64 there, 0.57).
        let per_metre = |shafts: &Shafts, i: usize| shafts.stretches[i].1.map(|c| c * gain);
        assert!((per_metre(&factory, 1)[0] - 0.009).abs() < 1e-4, "{:?}", per_metre(&factory, 1));
        let city = game_shafts(&scene::GameShafts { numbers: shaft_numbers(true), simple: false, air: Some([1.0, 1.0, 1.0, 0.9, 0.8, 0.8, 0.4, 0.0, 0.0, 0.0, 0.1, 0.1, 0.4, 1.0, 1.0, 1.0]) }, gain).unwrap();
        assert!((per_metre(&city, 0)[0] - 0.021 / 3.0).abs() < 2e-4, "{:?}", per_metre(&city, 0));
        let lean = |shafts: &Shafts| shafts.lobe[2] / 2.0;
        assert!((lean(&factory) - 0.64).abs() < 1e-3 && (lean(&city) - 0.57).abs() < 1e-3);
        // Looking into the sun the lobe is 1 / (1 - g), as the game has it.
        let into = |shafts: &Shafts| shafts.lobe[0] / (shafts.lobe[1] - shafts.lobe[2]).abs().powf(1.5);
        assert!((into(&factory) - 1.0 / 0.36).abs() < 1e-2, "{}", into(&factory));
        // The City Ruins' air comes and goes with distance, out to 300 m.
        let (air, scale) = city.air.unwrap();
        assert_eq!(air[7], 0.0);
        assert!((1.0 / scale - 300.0).abs() < 0.1);
        // The simple pass has as much air everywhere: in the light.
        let mut simple = shaft_numbers(false);
        simple[40] = 0.5;
        let simple = game_shafts(&scene::GameShafts { numbers: simple, simple: true, air: None }, gain).unwrap();
        assert!(simple.air.is_none() && (simple.stretches[0].1[0] - factory.stretches[0].1[0] * 0.5).abs() < 1e-7);
        // Numbers that make no sense make no shafts.
        assert!(game_shafts(&scene::GameShafts { numbers: [0.0; scene::SHAFT_FLOATS], simple: false, air: None }, gain).is_none());
    }

    #[test]
    fn where_the_game_has_no_fog_neither_have_we() {
        let mut light = [0f32; 32];
        // The game's fog at the Factory entrance, 2026-10-19.
        light[8..11].copy_from_slice(&[0.0, 0.00192, 1.47]);
        light[28..31].copy_from_slice(&[5.753; 3]);
        let ([start, rate, power], colour) = game_fog(&Light(light), 6.425).unwrap();
        assert_eq!((start, rate, power), (0.0, 0.00192, 1.47));
        assert!((colour[0] - 5.753 * FOG_CUBE[0] / 6.425).abs() < 1e-6);
        // Indoors the buffer is zeroes: the game's shaders fog nothing, and
        // ours mustn't put a fog of its own there.
        let ([_, rate, _], _) = game_fog(&Light([0.0; 32]), 6.425).unwrap();
        assert_eq!(rate, 0.0);
        let camera = Camera { view: [0.0; 16], projection: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, -1.0, -0.1, 0.0, 0.0, -1.0, 0.0], inverse_view: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0] };
        let indoors = frame_params(&camera, Some([0.0, 1.0, 0.0]), Some(Light([0.0; 32])), None, Ok(None), 1.0 / 60.0, View::default());
        assert_eq!(indoors.fog.curve.map(|c| c[1]), Some(0.0));
        assert!(indoors.fog.drawn(), "the game's curve is followed, not the renderer's own fog");
        // No shaft pass: no shafts. One that can't be read: the measured ones.
        assert_eq!(indoors.fog.game_shafts.map(|s| s.count), Some(0));
        let unread = frame_params(&camera, Some([0.0, 1.0, 0.0]), Some(Light(light)), None, Err(()), 1.0 / 60.0, View::default());
        assert!(unread.fog.game_shafts.is_none() && unread.fog.shaft_light.is_some_and(|c| c[0] == 0.0), "no sun in this light buffer: no shafts either way");
    }

    #[test]
    fn trees_are_the_games_tree_models() {
        assert!(is_tree_model("bg/bg0055:bg0055.wmb") && is_tree_model("bg/bgd082") && is_tree_model("bg/bg2043:bg2043.wmb"));
        // Not its bushes, its grass, or anything else of `bg/`.
        assert!(!is_tree_model("bg/bgd004:bgd004.wmb") && !is_tree_model("bg/bgd000") && !is_tree_model("wd1/g11021:g11021.wmb") && !is_tree_model("bg/bg0055x"));
    }

    fn placed(model: u32, x: f32, seen: &[Part], cast: &[Part]) -> Placed {
        let matrix = [1.0, 0.0, 0.0, x, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        Placed { model, matrix, seen: seen.to_vec(), cast: cast.to_vec(), cast_in: 0, near: cast.to_vec(), instanced: false }
    }

    /// Each with its place in the list, as the scene has them.
    fn numbered(placed: &[Placed]) -> Vec<(u32, &Placed)> {
        placed.iter().enumerate().map(|(index, placed)| (index as u32, placed)).collect()
    }

    #[test]
    fn placements_drawing_the_same_parts_are_drawn_together() {
        let (near, far): (&[Part], &[Part]) = (&[(0, 0, 300)], &[(1, 0, 90)]);
        let scene = [placed(4, 10.0, near, &[]), placed(4, 20.0, far, &[]), placed(4, 30.0, near, &[]), placed(9, 0.0, &[], near)];
        let seen = groups(&numbered(&scene), false);
        assert_eq!(seen.len(), 2, "two levels of detail of model 4; model 9 isn't in view");
        assert_eq!((seen[0].model, seen[0].parts.as_slice(), seen[0].transforms.len()), (4, near, 2));
        assert_eq!((seen[1].model, seen[1].parts.as_slice(), seen[1].transforms.len()), (4, far, 1));
        assert_eq!(seen[0].transforms[1].w_axis.x, 30.0);
        // Each knows which of the scene's placements it holds, for their sway.
        assert_eq!((seen[0].sources.as_slice(), seen[1].sources.as_slice()), (&[0, 2][..], &[1][..]));
        let cast = groups(&numbered(&scene), true);
        assert_eq!((cast.len(), cast[0].model, cast[0].sources.as_slice()), (1, 9, &[3][..]));
    }

    #[test]
    fn shadow_casters_outlast_the_frames_the_game_skips_them_in() {
        let (a, b): (Part, Part) = ((0, 0, 300), (0, 300, 60));
        let mut casters = Casters::default();
        // The game's cascades take turns: one part one frame, the other the next.
        let first = casters.note(&numbered(&[placed(4, 10.0, &[], &[a])]), CASTERS_KEPT, false);
        let both = casters.note(&numbered(&[placed(4, 10.0, &[], &[b])]), CASTERS_KEPT, false);
        assert_eq!(first[0].parts, [a]);
        assert_eq!(both[0].parts, [a, b]);
        for turn in 0..40 {
            let cast = [if turn % 2 == 0 { a } else { b }];
            let now = casters.note(&numbered(&[placed(4, 10.0, &[], &cast)]), CASTERS_KEPT, false);
            assert_eq!(now, both, "steady while both keep coming back");
        }
        // The model moves: where it was stops casting, after a while.
        let mut moved = Vec::new();
        for _ in 0..=CASTERS_KEPT {
            moved = casters.note(&numbered(&[placed(4, 11.0, &[], &[a])]), CASTERS_KEPT, false);
        }
        assert_eq!(moved.len(), 1);
        assert_eq!((moved[0].parts.as_slice(), moved[0].transforms[0].w_axis.x), (&[a][..], 11.0));
    }

    #[test]
    fn what_the_game_hides_of_a_placement_goes_with_its_casters() {
        let a: Part = (0, 0, 300);
        let mut casters = Casters::default();
        let tile = placed(4, 10.0, &[], &[a]);
        let mut hidden = Hidden::new();
        hidden.insert((4, tile.matrix.map(f32::to_bits)), Looked { known: Vec::new(), near: Vec::new(), far: Vec::new(), hidden: vec![3, 7], levels: Vec::new(), at: 1 });
        // Two placements of one model, one with pieces hidden: two groups.
        let groups = casters.note_hiding(&numbered(&[tile.clone(), placed(4, 20.0, &[], &[a])]), CASTERS_KEPT, false, &hidden);
        assert_eq!(groups.len(), 2);
        let hiding = groups.iter().find(|group| group.transforms[0].w_axis.x == 10.0).unwrap();
        assert_eq!(hiding.hidden, [3, 7]);
        assert!(groups.iter().find(|group| group.transforms[0].w_axis.x == 20.0).unwrap().hidden.is_empty());
    }

    #[test]
    fn a_swaying_plant_casts_through_the_frames_the_game_skips_it_in() {
        let a: Part = (0, 0, 300);
        let mut casters = Casters::default();
        // A tree the game casts every other frame, and a bush beside it that
        // it casts every frame; the bush is first in the frame's list in one
        // frame and second in the next.
        let with = casters.note(&numbered(&[placed(4, 10.0, &[a], &[a]), placed(7, 0.0, &[a], &[a])]), FLEETING_KEPT, true);
        assert_eq!((with.len(), with[0].model, with[0].sources.as_slice(), with[1].sources.as_slice()), (2, 4, &[0][..], &[1][..]));
        for turn in 0..40 {
            let tree = placed(4, 10.0, &[a], &[a][..turn % 2]);
            let now = casters.note(&numbered(&[tree, placed(7, 0.0, &[a], &[a])]), FLEETING_KEPT, true);
            assert_eq!(now, with, "the tree's shadow stays");
        }
        // The tree leaves the scene: its shadow knows no place in the
        // frame's list, and goes after a while.
        let left = casters.note(&numbered(&[placed(7, 0.0, &[a], &[a])]), FLEETING_KEPT, true);
        assert_eq!((left.len(), left[0].sources.as_slice(), left[1].sources.as_slice()), (2, &[NO_SOURCE][..], &[0][..]));
        let mut later = Vec::new();
        for _ in 0..FLEETING_KEPT {
            later = casters.note(&numbered(&[placed(7, 0.0, &[a], &[a])]), FLEETING_KEPT, true);
        }
        assert_eq!((later.len(), later[0].model), (1, 7));
    }

    #[test]
    fn the_game_is_kept_from_drawing_only_the_models_that_are_ours() {
        publish([3, 64, 1848].into_iter());
        assert!(is_ours(3) && is_ours(64) && is_ours(1848));
        assert!(!is_ours(4) && !is_ours(0) && !is_ours(65));
        assert!(!is_ours(1_000_000), "a model number past the table");
        publish(std::iter::empty());
        assert!(!is_ours(3) && !is_ours(1848));
    }

    fn someone(at: Vec3) -> Body {
        Body { model: 1, at, feet: 0.2, top: at.y + 1.6, soles: [Some(at), None] }
    }

    fn stamps_of(out: &[GrassStamp]) -> Vec<GrassStamp> {
        out.iter().filter(|stamp| stamp.at[3] > 0.0).copied().collect()
    }

    #[test]
    fn grass_is_pressed_where_a_runner_is_and_swept_by_a_dash() {
        // Standing: pressed where they stand, a metre and a half about.
        let (dt, mut trampling) = (1.0 / 60.0, Trampling::default());
        let still = stamps_of(&trampling.stamps(vec![someone(Vec3::ZERO)], Vec::new(), dt, Vec3::ZERO, &[]).grass);
        assert_eq!(still.len(), 1);
        assert_eq!(still[0].at, [0.0, 0.0, 0.0, 1.5]);
        assert_eq!(still[0].push, [0.0, 0.0, GRASS_PUSH, GRASS_PRESS]);
        // Running at 4 m a second: no sweep; dashing at 12: swept its way.
        let walked = stamps_of(&trampling.stamps(vec![someone(Vec3::new(4.0 * dt, 0.0, 0.0))], Vec::new(), dt, Vec3::ZERO, &[]).grass);
        assert_eq!(walked[0].push[0], 0.0);
        let dashed = stamps_of(&trampling.stamps(vec![someone(Vec3::new(16.0 * dt, 0.0, 0.0))], Vec::new(), dt, Vec3::ZERO, &[]).grass);
        assert!(dashed[0].push[0] > 0.2 && dashed[0].push[1].abs() < 1e-6, "{:?}", dashed[0]);
    }

    #[test]
    fn a_landing_sends_a_ring_out_that_dies_away() {
        let (dt, mut trampling) = (1.0 / 60.0, Trampling::default());
        for frame in 0..10 {
            trampling.stamps(vec![someone(Vec3::new(0.0, 5.0 - frame as f32 * 10.0 * dt, 0.0))], Vec::new(), dt, Vec3::ZERO, &[]);
        }
        let landed = stamps_of(&trampling.stamps(vec![someone(Vec3::new(0.0, 5.0 - 9.0 * 10.0 * dt, 0.0))], Vec::new(), dt, Vec3::ZERO, &[]).grass);
        assert_eq!(landed.iter().filter(|stamp| stamp.ring[0] > 0.0).count(), 1);
        let mut reach = 0.0;
        for _ in 0..30 {
            let rings: Vec<_> = stamps_of(&trampling.stamps(Vec::new(), Vec::new(), dt, Vec3::ZERO, &[]).grass).into_iter().filter(|stamp| stamp.ring[0] > 0.0).collect();
            if let Some(ring) = rings.first() {
                assert!(ring.at[3] > reach, "the ring spreads out");
                reach = ring.at[3];
            }
        }
        assert!(stamps_of(&trampling.stamps(Vec::new(), Vec::new(), dt, Vec3::ZERO, &[]).grass).is_empty(), "and is gone");
    }

    #[test]
    fn who_waded_is_wet_to_the_water_line_and_leaves_wet_prints() {
        let (dt, mut trampling) = (1.0 / 60.0, Trampling::default());
        // Standing in water 40 cm deep: no prints, wet to the line.
        let wading = trampling.stamps(vec![someone(Vec3::ZERO)], Vec::new(), dt, Vec3::ZERO, &[]);
        let id = wading.stirs[0].push[3] as u32;
        assert!(id > 0);
        let wading = trampling.stamps(vec![someone(Vec3::ZERO)], Vec::new(), dt, Vec3::ZERO, &[(id, 0.4)]);
        assert!(wading.prints.iter().all(|print| print.at[3] == 0.0));
        let packed = trampling.wet_of(1, Vec3::new(0.0, 0.8, 0.0));
        assert!((((packed.floor() / 100.0) - 5000.0) - 0.4).abs() < 0.02 && packed.fract() > 0.9, "{packed}");
        // Out on the bank: prints where the feet are, drying with time.
        let out = trampling.stamps(vec![someone(Vec3::new(2.0, 0.5, 0.0))], Vec::new(), dt, Vec3::ZERO, &[(id, 0.4)]);
        assert_eq!(out.prints[0].at, [2.0, 0.5, 0.0, FOOT_REACH]);
        for _ in 0..(BODY_DRIES / 0.25) as usize + 1 {
            trampling.stamps(vec![someone(Vec3::new(2.0, 0.5, 0.0))], Vec::new(), 0.25, Vec3::ZERO, &[]);
        }
        assert_eq!(trampling.wet_of(1, Vec3::new(2.0, 1.3, 0.0)), 0.0, "dry");
    }

    #[test]
    fn a_sword_swung_low_sweeps_the_grass_and_one_carried_does_not() {
        let (dt, mut trampling) = (1.0 / 60.0, Trampling::default());
        let sword = |at: Vec3| Held { model: 9, nth: 0, bones: vec![at] };
        // Carried on the back of someone running at 8 m a second.
        for frame in 0..3 {
            let x = frame as f32 * 8.0 * dt;
            let out = stamps_of(&trampling.stamps(vec![someone(Vec3::new(x, 0.0, 0.0))], vec![sword(Vec3::new(x - 0.2, 1.2, 0.0))], dt, Vec3::ZERO, &[]).grass);
            assert_eq!(out.len(), 1, "frame {frame}: only the runner");
        }
        // Swung across in front of someone standing, at 15 m a second.
        let mut trampling = Trampling::default();
        let mut out = Vec::new();
        for frame in 0..3 {
            out = stamps_of(&trampling.stamps(vec![someone(Vec3::ZERO)], vec![sword(Vec3::new(0.8, 0.6, -0.5 + frame as f32 * 15.0 * dt))], dt, Vec3::ZERO, &[]).grass);
        }
        let swept = out.iter().find(|stamp| stamp.push[1] > 0.0).expect("a sweep");
        assert!(swept.push[1] > 0.4 && swept.at[1] == 0.0, "{swept:?}");
    }

    #[test]
    fn the_view_s_settings_come_from_a_line_of_numbers() {
        assert_eq!(View::parse(""), View::default());
        assert_eq!(View::parse("0.5"), View { split: 0.5, ..View::default() });
        assert_eq!(View::parse("0 6 0.4\n"), View { split: 0.0, gain: 6.0, ambient: 0.4, ..View::default() });
        assert_eq!(View::parse("0.25 6 0.4 2 1"), View { split: 0.25, gain: 6.0, ambient: 0.4, haze: 2.0, fog_distance: 1.0, shafts: 1.0, ambient_game: true, mirror_game: true, sky_taps: 0, contact_steps: 10, sun_rays: 0, near_rays: 0, near_strength: 1.0, lamps: 32, bounce: (0, 1.0), gi: (128, 2.0), gi_rays: false, gi_path: 0, smoothing: Smoothing::Taa, reflections: None, screen_reflections: false, lod: Lod::Medium, flora: true, bushes: false, trees: Trees::Original, grass: Grass::Medium, grass_kind: GrassKind::Original, grass_tall: 1.0, grass_rays: true, shadows: Shadows::High, shadow_filter: true, fog: Fog::Medium, fog_classic: true, leaves: na_render::renderer::LEAVES });
        assert_eq!((View::default().gain, View::default().ambient), (10.0, 0.25), "the measured match with the game");
        assert_eq!(View::parse("2 -1 x"), View { split: 1.0, ..View::default() }, "out of range, senseless, not a number");
    }

    #[test]
    fn the_level_of_detail_asked_for_is_what_the_renderer_is_told() {
        assert_eq!(choice(Lod::Medium), Choice::default(), "the game's own choice");
        assert_eq!((choice(Lod::Low).coarser, choice(Lod::High).coarser, choice(Lod::Ultra).coarser), (1, 0, 0));
        assert_eq!((choice(Lod::Low).finer, choice(Lod::High).finer, choice(Lod::Ultra).finer), (0, 1, 2));
        assert_eq!(View::from(&Settings { lod: Lod::Low, ..Settings::default() }).lod, Lod::Low);
        // A script's word for it, and for how long a change takes.
        assert_eq!(scripted_lod(Some("ultra 6\n")), Some(Lod::Ultra));
        assert_eq!(fade_seconds(), 6.0);
        assert_eq!(scripted_lod(Some("2.5")), None);
        assert_eq!(fade_seconds(), 2.5);
        assert_eq!(scripted_lod(Some("medium")), Some(Lod::Medium));
        assert_eq!(fade_seconds(), crate::lod::SECONDS);
        assert_eq!(scripted_lod(None), None);
    }

    #[test]
    fn all_but_the_sky_and_the_effects_is_ours_to_draw() {
        for ours in ["wd1/g11021:g11021.wmb", "bg/bg0055:bg0055.wmb", "pl/pl0100:pl0100.wmb", "wp/wp0260:wp0260.wmb"] {
            assert!(we_draw(ours), "{ours}");
        }
        assert!(!we_draw("bg/bga000:bga000.wmb"), "the game's sky");
        assert!(!we_draw("effect/model/0320:ef0320.wmb"));
        // Only the scenery holds still.
        assert!(holds_still("wd1/g11021:g11021.wmb") && holds_still("bg/bg0055:bg0055.wmb"));
        assert!(!holds_still("pl/pl0100:pl0100.wmb") && !holds_still("wp/wp0260:wp0260.wmb"));
    }
}
