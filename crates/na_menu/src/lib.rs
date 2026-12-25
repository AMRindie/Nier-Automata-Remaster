//! # na_menu — the remake's settings menu
//!
//! One menu, in the style of the game's own ([`style`]), for the settings in
//! `na_config`. It is worked the way the game's menus are: up and down to
//! choose an entry, left and right to change it, accept to flip a switch.
//! A pointer works too, where there is one.
//!
//! Two programs draw it. The bridge draws it inside the game, over the
//! game's picture, and works it from the keyboard and the pad
//! ([`Held`], [`Keys`]). `na_settings` draws it in a window of its own.
//! Neither knows what the entries are: [`Menu::ui`] is all of it.

pub mod mods;
pub mod panel;
pub mod style;

use na_config::{AntiAliasing, Fog, FogType, GiType, Grass, GrassKind, Level, Lod, Occlusion, Plants, Reflections, Settings, ShadowType, Shadows, Trees, Upscaling, Water};

/// The width the menu is laid out for, in points, margins included, and
/// about how tall it comes out.
pub const SIZE: (f32, f32) = (640.0, 1022.0);
const MARGIN: (i8, i8) = (28, 18);

/// What is held, on the keyboard or a pad, of the things that work the menu.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Held {
    /// The key that opens and closes the menu.
    pub open: bool,
    /// The key that opens and closes the mods' menu ([`mods`]).
    pub mods: bool,
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub accept: bool,
    pub back: bool,
    /// Move what is chosen up or down a list (the mods' order).
    pub raise: bool,
    pub lower: bool,
}

/// What the menu is to do this frame.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Steps {
    pub open: bool,
    pub mods: bool,
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub accept: bool,
    pub back: bool,
    pub raise: bool,
    pub lower: bool,
}

/// How long a direction is held before it starts repeating, and how often
/// it then does, in seconds.
const REPEAT_AFTER: f32 = 0.38;
const REPEAT_EVERY: f32 = 0.06;

/// Turns what is held into steps: one when a key goes down, and for the
/// four directions more for as long as it stays down.
#[derive(Default)]
pub struct Keys {
    before: Held,
    /// For up, down, left, right: how long until the next repeat.
    until_repeat: [f32; 4],
}

impl Keys {
    /// `dt` is the time since the last call, in seconds.
    pub fn steps(&mut self, held: Held, dt: f32) -> Steps {
        let before = std::mem::replace(&mut self.before, held);
        let mut directions = [false; 4];
        for (i, (now, was)) in [(held.up, before.up), (held.down, before.down), (held.left, before.left), (held.right, before.right)].into_iter().enumerate() {
            if now && !was {
                directions[i] = true;
                self.until_repeat[i] = REPEAT_AFTER;
            } else if now {
                self.until_repeat[i] -= dt;
                if self.until_repeat[i] <= 0.0 {
                    directions[i] = true;
                    self.until_repeat[i] = REPEAT_EVERY;
                }
            }
        }
        Steps {
            open: held.open && !before.open,
            mods: held.mods && !before.mods,
            up: directions[0],
            down: directions[1],
            left: directions[2],
            right: directions[3],
            accept: held.accept && !before.accept,
            back: held.back && !before.back,
            raise: held.raise && !before.raise,
            lower: held.lower && !before.lower,
        }
    }
}

#[derive(Clone, Copy)]
enum Switch {
    Remake,
    PathTracing,
    GrassRays,
    WaterRipples,
    WaterWaves,
    RayReconstruction,
    ShadowFiltering,
}

#[derive(Clone, Copy)]
enum Amount {
    Split,
    Gain,
    Ambient,
    GiBounce,
    OcclusionStrength,
    Haze,
    FogDistance,
    Shafts,
    TallGrass,
}

/// A setting that is one of a few things.
#[derive(Clone, Copy)]
enum Choice {
    AntiAliasing,
    Upscaling,
    ShadowType,
    Shadows,
    ContactShadows,
    GiType,
    Gi,
    Occlusion,
    OcclusionQuality,
    FogType,
    Fog,
    Lod,
    Trees,
    Bushes,
    Grass,
    GrassKind,
    Water,
    Reflections,
    ReflectionQuality,
    PathQuality,
}

#[derive(Clone, Copy)]
enum Control {
    Switch(Switch),
    Amount(Amount),
    Choice(Choice),
    /// Puts the changes made in the menu into force (with [`Menu::ui`]'s
    /// `applied`), or takes them back.
    Apply,
    Undo,
    Defaults,
    Close,
}

struct Entry {
    /// The section heading printed above this entry, if it starts one.
    section: Option<&'static str>,
    label: &'static str,
    control: Control,
}

const ENTRIES: &[Entry] = &[
    Entry {
        section: Some("WORLD"),
        label: "New renderer",
        control: Control::Switch(Switch::Remake),
    },
    Entry {
        section: None,
        label: "Compare",
        control: Control::Amount(Amount::Split),
    },
    Entry {
        section: None,
        label: "Brightness",
        control: Control::Amount(Amount::Gain),
    },
    Entry {
        section: None,
        label: "Shade",
        control: Control::Amount(Amount::Ambient),
    },
    Entry {
        section: Some("IMAGE"),
        label: "Anti-aliasing",
        control: Control::Choice(Choice::AntiAliasing),
    },
    Entry {
        section: None,
        label: "Upscaling",
        control: Control::Choice(Choice::Upscaling),
    },
    Entry {
        section: None,
        label: "Ray reconstruction",
        control: Control::Switch(Switch::RayReconstruction),
    },
    Entry {
        section: Some("LIGHTING"),
        label: "Shadows",
        control: Control::Choice(Choice::ShadowType),
    },
    Entry {
        section: None,
        label: "Shadow quality",
        control: Control::Choice(Choice::Shadows),
    },
    Entry {
        section: None,
        label: "Shadow filtering",
        control: Control::Switch(Switch::ShadowFiltering),
    },
    Entry {
        section: None,
        label: "Contact shadows",
        control: Control::Choice(Choice::ContactShadows),
    },
    Entry {
        section: None,
        label: "Global illumination",
        control: Control::Choice(Choice::GiType),
    },
    Entry {
        section: None,
        label: "GI quality",
        control: Control::Choice(Choice::Gi),
    },
    Entry {
        section: None,
        label: "GI bounce strength",
        control: Control::Amount(Amount::GiBounce),
    },
    Entry {
        section: None,
        label: "Ambient occlusion",
        control: Control::Choice(Choice::Occlusion),
    },
    Entry {
        section: None,
        label: "Occlusion quality",
        control: Control::Choice(Choice::OcclusionQuality),
    },
    Entry {
        section: None,
        label: "Occlusion intensity",
        control: Control::Amount(Amount::OcclusionStrength),
    },
    Entry {
        section: None,
        label: "Reflections",
        control: Control::Choice(Choice::Reflections),
    },
    Entry {
        section: None,
        label: "Reflection quality",
        control: Control::Choice(Choice::ReflectionQuality),
    },
    Entry {
        section: None,
        label: "Path tracing",
        control: Control::Switch(Switch::PathTracing),
    },
    Entry {
        section: None,
        label: "Path tracing quality",
        control: Control::Choice(Choice::PathQuality),
    },
    Entry {
        section: Some("FOG"),
        label: "Fog",
        control: Control::Choice(Choice::FogType),
    },
    Entry {
        section: None,
        label: "Fog quality",
        control: Control::Choice(Choice::Fog),
    },
    Entry {
        section: None,
        label: "Fog density",
        control: Control::Amount(Amount::Haze),
    },
    Entry {
        section: None,
        label: "Fog distance",
        control: Control::Amount(Amount::FogDistance),
    },
    Entry {
        section: None,
        label: "Light shafts",
        control: Control::Amount(Amount::Shafts),
    },
    Entry {
        section: Some("DETAIL"),
        label: "Level of detail",
        control: Control::Choice(Choice::Lod),
    },
    Entry {
        section: None,
        label: "Trees",
        control: Control::Choice(Choice::Trees),
    },
    Entry {
        section: None,
        label: "Bushes",
        control: Control::Choice(Choice::Bushes),
    },
    Entry {
        section: None,
        label: "Grass",
        control: Control::Choice(Choice::Grass),
    },
    Entry {
        section: None,
        label: "Grass type",
        control: Control::Choice(Choice::GrassKind),
    },
    Entry {
        section: None,
        label: "Grass density",
        control: Control::Amount(Amount::TallGrass),
    },
    Entry {
        section: None,
        label: "Grass in ray tracing",
        control: Control::Switch(Switch::GrassRays),
    },
    Entry {
        section: None,
        label: "Water",
        control: Control::Choice(Choice::Water),
    },
    Entry {
        section: None,
        label: "Water effects 2D",
        control: Control::Switch(Switch::WaterRipples),
    },
    Entry {
        section: None,
        label: "Water effects 3D",
        control: Control::Switch(Switch::WaterWaves),
    },
    Entry { section: Some("SYSTEM"), label: "Apply changes", control: Control::Apply },
    Entry { section: None, label: "Undo changes", control: Control::Undo },
    Entry { section: None, label: "Restore defaults", control: Control::Defaults },
    Entry { section: None, label: "Close", control: Control::Close },
];

fn switch(settings: &mut Settings, which: Switch) -> &mut bool {
    match which {
        Switch::Remake => &mut settings.remake,
        Switch::RayReconstruction => &mut settings.ray_reconstruction,
        Switch::GrassRays => &mut settings.grass_rays,
        Switch::WaterRipples => &mut settings.water_ripples,
        Switch::WaterWaves => &mut settings.water_waves,
        Switch::PathTracing => &mut settings.path_tracing,
        Switch::ShadowFiltering => &mut settings.shadow_filtering,
    }
}

/// Whether an entry is in the menu at all: with no replacement plants in the
/// pack there is nothing to choose between.
fn listed(offered: Offered, control: Control) -> bool {
    match control {
        Control::Choice(Choice::Trees) => offered.trees,
        Control::Choice(Choice::Bushes) => offered.bushes,
        _ => true,
    }
}

/// Whether an entry means anything as the other settings stand. One that
/// doesn't is drawn faded, can't be changed, and the keys pass it by.
fn enabled(settings: &Settings, offered: Offered, control: Control) -> bool {
    match control {
        Control::Switch(Switch::RayReconstruction) => settings.anti_aliasing == AntiAliasing::Dlss && offered.ray_reconstruction,
        Control::Choice(Choice::Upscaling) => settings.anti_aliasing.upscales(),
        Control::Choice(Choice::Trees) => offered.trees,
        Control::Choice(Choice::Bushes) => offered.bushes,
        // Path tracing is the light in the shade, the shadows, the
        // occlusion and the reflections, at its own quality.
        Control::Choice(Choice::GiType | Choice::ShadowType | Choice::Shadows | Choice::ContactShadows | Choice::Occlusion | Choice::Reflections) => !settings.path_tracing,
        Control::Choice(Choice::Gi) | Control::Amount(Amount::GiBounce) => settings.gi_type != GiType::Baked && !settings.path_tracing,
        Control::Choice(Choice::OcclusionQuality) | Control::Amount(Amount::OcclusionStrength) => settings.occlusion != Occlusion::Off && !settings.path_tracing,
        Control::Choice(Choice::ReflectionQuality) => settings.reflections != Reflections::CubeMaps && !settings.path_tracing,
        Control::Switch(Switch::PathTracing) => offered.rays,
        Control::Choice(Choice::PathQuality) => settings.path_tracing,
        Control::Choice(Choice::Fog) => settings.fog_type == FogType::Volumetric,
        Control::Choice(Choice::GrassKind) | Control::Amount(Amount::TallGrass) => settings.grass != Grass::Off,
        Control::Switch(Switch::GrassRays) => settings.grass != Grass::Off && offered.rays,
        Control::Switch(Switch::WaterRipples | Switch::WaterWaves) => settings.water == Water::New,
        _ => true,
    }
}

/// An amount's place in the settings, its range, and how it reads.
fn amount(settings: &mut Settings, which: Amount) -> (&mut f32, (f32, f32), String) {
    match which {
        Amount::Split => {
            let shown = if settings.split <= 0.0 { "OFF".to_owned() } else { format!("{:.0}%", settings.split * 100.0) };
            (&mut settings.split, na_config::SPLIT, shown)
        }
        Amount::Gain => {
            let shown = format!("{:.1}", settings.gain);
            (&mut settings.gain, na_config::GAIN, shown)
        }
        Amount::Ambient => {
            let shown = format!("{:.2}", settings.ambient);
            (&mut settings.ambient, na_config::AMBIENT, shown)
        }
        Amount::GiBounce => {
            let shown = format!("{:.2}", settings.gi_bounce);
            (&mut settings.gi_bounce, na_config::GI_BOUNCE, shown)
        }
        Amount::OcclusionStrength => {
            let shown = format!("{:.2}", settings.occlusion_strength);
            (&mut settings.occlusion_strength, na_config::OCCLUSION_STRENGTH, shown)
        }
        Amount::Haze => {
            let shown = format!("{:.1}", settings.haze);
            (&mut settings.haze, na_config::HAZE, shown)
        }
        Amount::FogDistance => {
            let shown = format!("{:.2}", settings.fog_distance);
            (&mut settings.fog_distance, na_config::FOG_DISTANCE, shown)
        }
        Amount::Shafts => {
            let shown = format!("{:.2}", settings.light_shafts);
            (&mut settings.light_shafts, na_config::LIGHT_SHAFTS, shown)
        }
        Amount::TallGrass => {
            let shown = format!("{:.2}", settings.grass_tall);
            (&mut settings.grass_tall, na_config::GRASS_DENSITY, shown)
        }
    }
}

/// The volumetric fog's levels, as the menu offers them (no walk at all is
/// the classic fog).
const FOG_LEVELS: [Fog; 3] = [Fog::Low, Fog::Medium, Fog::High];

/// Where `value` is in `all`, or the first if it isn't.
fn at<T: PartialEq>(all: &[T], value: T) -> usize {
    all.iter().position(|one| *one == value).unwrap_or(0)
}

/// What a choice is between, as the menu words it, and which is in force.
fn choice(settings: &Settings, which: Choice) -> (&'static [&'static str], usize) {
    const LEVELS: &[&str] = &["OFF", "LOW", "MEDIUM", "HIGH"];
    const QUALITIES: &[&str] = &["LOW", "MEDIUM", "HIGH"];
    const PLANTS: &[&str] = &["ORIGINAL", "ALTERNATIVE"];
    match which {
        Choice::AntiAliasing => (&["OFF", "TAA", "DLSS", "FSR"], at(&AntiAliasing::ALL, settings.anti_aliasing)),
        // At the screen's own size each has its own name.
        Choice::Upscaling => (
            match settings.anti_aliasing {
                AntiAliasing::Fsr => &["NATIVE AA", "QUALITY", "BALANCED", "PERFORMANCE", "ULTRA PERF"],
                _ => &["DLAA", "QUALITY", "BALANCED", "PERFORMANCE", "ULTRA PERF"],
            },
            at(&Upscaling::ALL, settings.upscaling),
        ),
        Choice::ShadowType => (&["NORMAL", "RAY TRACED"], at(&ShadowType::ALL, settings.shadow_type)),
        Choice::Shadows => (&["LOW", "MEDIUM", "HIGH", "ULTRA"], at(&Shadows::ALL, settings.shadows)),
        Choice::ContactShadows => (LEVELS, at(&Level::ALL, settings.contact_shadows)),
        Choice::GiType => (&["BAKED", "DDGI", "RAY TRACED"], at(&GiType::ALL, settings.gi_type)),
        Choice::Reflections => (&["CUBE MAPS", "SSR", "RAY TRACED"], at(&Reflections::ALL, settings.reflections)),
        Choice::ReflectionQuality => (QUALITIES, at(&Level::ON, settings.reflection_quality)),
        Choice::PathQuality => (QUALITIES, at(&Level::ON, settings.path_tracing_quality)),
        Choice::Gi => (QUALITIES, at(&Level::ON, settings.gi)),
        Choice::Occlusion => (&["OFF", "NORMAL", "RAY TRACED"], at(&Occlusion::ALL, settings.occlusion)),
        Choice::OcclusionQuality => (QUALITIES, at(&Level::ON, settings.occlusion_quality)),
        Choice::FogType => (&["VOLUMETRIC", "CLASSIC"], at(&FogType::ALL, settings.fog_type)),
        Choice::Fog => (QUALITIES, at(&FOG_LEVELS, settings.fog)),
        Choice::Lod => (&["LOW", "MEDIUM", "HIGH", "ULTRA"], at(&Lod::ALL, settings.lod)),
        // The game's trees with upscaled textures (only by hand) are the
        // game's trees.
        Choice::Trees => (PLANTS, (settings.trees == Trees::Generated) as usize),
        Choice::Bushes => (PLANTS, at(&Plants::ALL, settings.bushes)),
        Choice::Water => (&["ORIGINAL", "NEW"], at(&Water::ALL, settings.water)),
        Choice::Grass => (LEVELS, at(&Grass::ALL, settings.grass)),
        Choice::GrassKind => (&["LUSH", "DARK", "DRY", "WINDSWEPT", "ORIGINAL", "VARIED"], at(&GrassKind::ALL, settings.grass_kind)),
    }
}

/// Whether the `at`th of what `which` is between can be had here (the card
/// traces rays, DLSS's and FSR's libraries are there): one that can't is
/// drawn faint and passed by.
fn allowed(offered: Offered, which: Choice, at: usize) -> bool {
    match which {
        Choice::AntiAliasing => match AntiAliasing::ALL.get(at) {
            Some(AntiAliasing::Dlss) => offered.dlss,
            Some(AntiAliasing::Fsr) => offered.fsr,
            _ => true,
        },
        Choice::ShadowType => ShadowType::ALL.get(at) != Some(&ShadowType::Rays) || offered.rays,
        // The light probes trace rays too.
        Choice::GiType => GiType::ALL.get(at) == Some(&GiType::Baked) || offered.rays,
        Choice::Occlusion => Occlusion::ALL.get(at) != Some(&Occlusion::Rays) || offered.rays,
        Choice::Reflections => Reflections::ALL.get(at) != Some(&Reflections::Rays) || offered.rays,
        _ => true,
    }
}

fn choose(settings: &mut Settings, which: Choice, at: usize) {
    fn pick<T: Copy>(all: &[T], at: usize) -> T {
        all[at.min(all.len() - 1)]
    }
    match which {
        Choice::AntiAliasing => settings.anti_aliasing = pick(&AntiAliasing::ALL, at),
        Choice::Upscaling => settings.upscaling = pick(&Upscaling::ALL, at),
        Choice::ShadowType => settings.shadow_type = pick(&ShadowType::ALL, at),
        Choice::Shadows => settings.shadows = pick(&Shadows::ALL, at),
        Choice::ContactShadows => settings.contact_shadows = pick(&Level::ALL, at),
        Choice::GiType => settings.gi_type = pick(&GiType::ALL, at),
        Choice::Gi => settings.gi = pick(&Level::ON, at),
        Choice::Occlusion => settings.occlusion = pick(&Occlusion::ALL, at),
        Choice::OcclusionQuality => settings.occlusion_quality = pick(&Level::ON, at),
        Choice::FogType => settings.fog_type = pick(&FogType::ALL, at),
        Choice::Fog => settings.fog = pick(&FOG_LEVELS, at),
        Choice::Lod => settings.lod = pick(&Lod::ALL, at),
        Choice::Trees => settings.trees = pick(&[Trees::Original, Trees::Generated], at),
        Choice::Bushes => settings.bushes = pick(&Plants::ALL, at),
        Choice::Water => settings.water = pick(&Water::ALL, at),
        Choice::Reflections => settings.reflections = pick(&Reflections::ALL, at),
        Choice::ReflectionQuality => settings.reflection_quality = pick(&Level::ON, at),
        Choice::PathQuality => settings.path_tracing_quality = pick(&Level::ON, at),
        Choice::Grass => settings.grass = pick(&Grass::ALL, at),
        Choice::GrassKind => settings.grass_kind = pick(&GrassKind::ALL, at),
    }
}

/// How many presses of left or right cross an amount's range.
const STEPS_ACROSS: f32 = 40.0;

/// What came of a frame of the menu.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Outcome {
    /// A setting was changed.
    pub changed: bool,
    /// With changes staged (`applied` given to [`Menu::ui`]): Apply or Undo
    /// was chosen.
    pub apply: bool,
    pub undo: bool,
    /// The menu was asked to close.
    pub close: bool,
}

/// The menu: which entry is chosen, and which is the first drawn (there are
/// more entries than fit a screen, so the list moves to keep the chosen one
/// in sight).
/// What can be had here of what the settings choose between: the
/// pack may hold no replacement trees or bushes, and the card may not trace rays or run DLSS.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Offered {
    pub trees: bool,
    pub bushes: bool,
    /// The card traces rays: ray-traced shadows, occlusion and global
    /// illumination (the light probes too).
    pub rays: bool,
    /// An NVIDIA RTX card, with DLSS's library beside the game.
    pub dlss: bool,
    /// And Ray Reconstruction's.
    pub ray_reconstruction: bool,
    /// FSR's libraries are beside the game.
    pub fsr: bool,
}

impl Default for Offered {
    fn default() -> Offered {
        Offered { trees: true, bushes: true, rays: true, dlss: true, ray_reconstruction: true, fsr: true }
    }
}

impl Offered {
    /// On switching path tracing on: DLSS Ray Reconstruction, its denoiser, on
    /// where it can be had (and DLSS with it, which it is part of). Only
    /// then: it can be switched off again (2026-11-03).
    pub fn denoise_paths(self, settings: &mut Settings) {
        if self.dlss && self.ray_reconstruction {
            settings.anti_aliasing = AntiAliasing::Dlss;
            settings.ray_reconstruction = true;
        }
    }

    /// Puts what can't be had here in `settings` to what is nearest that
    /// can: DLSS to FSR (else TAA), FSR to TAA, rays to the normal kind.
    pub fn fit(self, settings: &mut Settings) {
        if settings.anti_aliasing == AntiAliasing::Dlss && !self.dlss {
            settings.anti_aliasing = if self.fsr { AntiAliasing::Fsr } else { AntiAliasing::Taa };
        }
        if settings.anti_aliasing == AntiAliasing::Fsr && !self.fsr {
            settings.anti_aliasing = AntiAliasing::Taa;
        }
        if !self.ray_reconstruction {
            settings.ray_reconstruction = false;
        }
        if !self.rays {
            if settings.shadow_type == ShadowType::Rays {
                settings.shadow_type = ShadowType::Maps;
            }
            if settings.gi_type != GiType::Baked {
                settings.gi_type = GiType::Baked;
            }
            if settings.occlusion == Occlusion::Rays {
                settings.occlusion = Occlusion::Screen;
            }
            if settings.reflections == Reflections::Rays {
                settings.reflections = Reflections::Screen;
            }
            settings.path_tracing = false;
        }
    }
}

#[derive(Default)]
pub struct Menu {
    chosen: usize,
    first: usize,
    /// How far the wheel has been turned since it last scrolled the list.
    wheel: f32,
    /// Whether the list was scrolled with the wheel since the keys last
    /// moved the choice: it then stays where it was put, the choice in
    /// sight or not.
    scrolled: bool,
    offered: Offered,
}

/// How far the wheel is turned to scroll the list by one entry.
pub const WHEEL_NOTCH: f32 = 40.0;

/// How tall an entry is drawn, with its section's heading if it starts one.
fn tall(entry: &Entry) -> f32 {
    style::ROW_STEP + if entry.section.is_some() { style::HEADING } else { 0.0 }
}

impl Menu {
    pub fn new() -> Menu {
        Menu::default()
    }

    /// Says what is installed to choose between; everything, unless told.
    pub fn offer(&mut self, offered: Offered) {
        self.offered = offered;
    }

    /// Draws the menu, filling `ui` (which should be [`SIZE`] wide), and
    /// does what `steps` and the pointer ask of `settings`. `closes` says
    /// whether there is anything to close (in a window of its own there
    /// isn't), and `notes` are lines for the bottom of the menu, each with
    /// whether it is a warning.
    ///
    /// With `applied` (the settings in force), `settings` is a draft: what
    /// is changed in it stays there until Apply is chosen ([`Outcome::apply`];
    /// the caller then puts the draft in force), and Undo takes it back to
    /// `applied` ([`Outcome::undo`]). Without, every change is in force as
    /// it is made, and there is no Apply.
    pub fn ui(&mut self, ui: &mut egui::Ui, settings: &mut Settings, steps: Steps, closes: bool, notes: &[(String, bool)], applied: Option<&Settings>) -> Outcome {
        let before = *settings;
        self.offered.fit(settings);
        let mut outcome = Outcome { close: closes && (steps.back || steps.open), ..Default::default() };
        let staged = applied.is_some();
        let entries: Vec<&Entry> = ENTRIES
            .iter()
            .filter(|entry| closes || !matches!(entry.control, Control::Close))
            .filter(|entry| staged || !matches!(entry.control, Control::Apply | Control::Undo))
            .filter(|entry| listed(self.offered, entry.control))
            .collect();
        let count = entries.len();
        let offered = self.offered;
        let pending = applied.is_some_and(|applied| applied != settings);
        let mut notes = notes.to_vec();
        if pending {
            notes.push(("NOT APPLIED YET        APPLY CHANGES OR UNDO CHANGES".to_owned(), true));
        }
        let notes = &notes[..];
        let usable = |settings: &Settings, control: Control| match control {
            Control::Apply | Control::Undo => pending,
            control => enabled(settings, offered, control),
        };
        let open = |i: usize| usable(settings, entries[i].control);
        // The next entry that means anything, `by` one way or the other,
        // round the ends or (`round` false) stopping at them.
        let next = |from: usize, by: isize, round: bool| {
            let mut at = from;
            for _ in 0..count {
                let to = at as isize + by;
                at = match (to, round) {
                    (to, true) => to.rem_euclid(count as isize) as usize,
                    (to, false) if to < 0 || to >= count as isize => return from,
                    (to, false) => to as usize,
                };
                if open(at) {
                    return at;
                }
            }
            from
        };
        self.chosen = self.chosen.min(count - 1);
        if steps.down {
            self.chosen = next(self.chosen, 1, true);
        }
        if steps.up {
            self.chosen = next(self.chosen, -1, true);
        }
        if steps.down || steps.up {
            self.scrolled = false;
        }
        // The wheel scrolls the list, an entry a notch; the choice stays.
        self.wheel += ui.input(|input| input.smooth_scroll_delta.y);
        while self.wheel >= WHEEL_NOTCH {
            self.wheel -= WHEEL_NOTCH;
            self.first = self.first.saturating_sub(1);
            self.scrolled = true;
        }
        while self.wheel <= -WHEEL_NOTCH {
            self.wheel += WHEEL_NOTCH;
            self.first += 1;
            self.scrolled = true;
        }
        // One that has just stopped meaning anything isn't left chosen.
        if !open(self.chosen) {
            self.chosen = next(self.chosen, 1, true);
        }

        style::paper(ui.painter(), ui.max_rect());
        egui::Frame::NONE.inner_margin(egui::Margin::symmetric(MARGIN.0, MARGIN.1)).show(ui, |ui| {
            ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
            style::title(ui, "REMASTER");
            // As many entries as there is room for above the notes, from the
            // first that keeps the chosen one among them.
            let room = ui.available_height() - style::notes_height(notes.len()) - 12.0;
            if !self.scrolled {
                self.first = self.first.min(self.chosen);
                while self.first < self.chosen && entries[self.first..=self.chosen].iter().map(|entry| tall(entry)).sum::<f32>() > room {
                    self.first += 1;
                }
            }
            // No further than the last entries filling the room.
            self.first = self.first.min(count - 1);
            while self.first > 0 && entries[self.first - 1..].iter().map(|entry| tall(entry)).sum::<f32>() <= room {
                self.first -= 1;
            }
            let (top, right) = (ui.cursor().top(), ui.max_rect().right());
            let mut used = 0.0;
            let mut shown_to = self.first;
            for (i, entry) in entries.iter().enumerate().skip(self.first) {
                used += tall(entry);
                if used > room && (self.scrolled || i > self.chosen) {
                    break;
                }
                shown_to = i + 1;
                if let Some(section) = entry.section {
                    style::heading(ui, section);
                }
                let chosen = i == self.chosen;
                let enabled = usable(settings, entry.control);
                let acts = chosen && enabled;
                let direction = if acts { steps.right as i32 - steps.left as i32 } else { 0 };
                let steps = Steps { accept: steps.accept && enabled, ..steps };
                let response = match entry.control {
                    Control::Switch(which) => {
                        let on = switch(settings, which);
                        let response = style::toggle(ui, entry.label, *on, chosen, enabled);
                        if response.clicked() || (chosen && (steps.accept || direction != 0)) {
                            *on = !*on;
                            // Path tracing switched on brings its denoiser.
                            if matches!(which, Switch::PathTracing) && settings.path_tracing {
                                offered.denoise_paths(settings);
                            }
                        }
                        response
                    }
                    Control::Amount(which) => {
                        let (value, (low, high), shown) = amount(settings, which);
                        let (response, pointed) = style::slider(ui, entry.label, (*value - low) / (high - low), &shown, chosen, enabled);
                        if let Some(share) = pointed {
                            *value = low + share * (high - low);
                        } else if direction != 0 {
                            // Whole steps from the low end, so that the
                            // defaults can be landed on again.
                            let step = (high - low) / STEPS_ACROSS;
                            *value = (low + (((*value - low) / step).round() + direction as f32) * step).clamp(low, high);
                        }
                        response
                    }
                    Control::Choice(which) => {
                        let (options, at) = choice(settings, which);
                        let can: Vec<bool> = (0..options.len()).map(|i| allowed(offered, which, i)).collect();
                        let (response, pointed) = style::choice(ui, entry.label, options, &can, at, chosen, enabled);
                        // The next that can be had, `by` one way or the
                        // other: left and right stop at the ends; accepting,
                        // or a click beside the options, goes round.
                        let step = |by: i32, round: bool| {
                            let len = options.len() as i32;
                            let mut to = at as i32;
                            for _ in 0..len {
                                to += by;
                                if round {
                                    to = to.rem_euclid(len);
                                } else if to < 0 || to >= len {
                                    return at;
                                }
                                if can[to as usize] {
                                    return to as usize;
                                }
                            }
                            at
                        };
                        let next = match pointed {
                            Some(pointed) if can[pointed] => pointed,
                            Some(_) => at,
                            None if response.clicked() || (chosen && steps.accept) => step(1, true),
                            None if direction != 0 => step(direction, false),
                            None => at,
                        };
                        if next != at {
                            choose(settings, which, next);
                        }
                        response
                    }
                    Control::Defaults => {
                        let response = style::action(ui, entry.label, chosen);
                        if response.clicked() || (chosen && steps.accept) {
                            *settings = Settings::default();
                        }
                        response
                    }
                    Control::Close => {
                        let response = style::action(ui, entry.label, chosen);
                        outcome.close |= response.clicked() || (chosen && steps.accept);
                        response
                    }
                    Control::Apply | Control::Undo => {
                        let response = style::action(ui, entry.label, chosen);
                        let asked = enabled && (response.clicked() || (chosen && steps.accept));
                        match entry.control {
                            Control::Apply => outcome.apply |= asked,
                            _ => outcome.undo |= asked,
                        }
                        response
                    }
                };
                // Where there is a pointer, what it is on is what is chosen.
                if response.hovered() && ui.input(|input| input.pointer.is_moving()) {
                    self.chosen = i;
                }
            }
            // Where there is more than is shown, a bar beside the list says
            // which part of it this is.
            if self.first > 0 || shown_to < entries.len() {
                let beside = egui::Rect::from_min_max(egui::pos2(right + 8.0, top + 4.0), egui::pos2(right + 12.0, ui.cursor().top() - 4.0));
                style::scroll_bar(ui.painter(), beside, self.first as f32 / entries.len() as f32, shown_to as f32 / entries.len() as f32);
            }

            if !notes.is_empty() {
                ui.add_space((ui.available_height() - style::notes_height(notes.len())).max(12.0));
                style::notes(ui, notes);
            }
        });
        outcome.changed = *settings != before;
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_steps_once_when_pressed_and_directions_repeat_while_held() {
        let mut keys = Keys::default();
        let down = Held { down: true, accept: true, ..Default::default() };
        let first = keys.steps(down, 1.0 / 60.0);
        assert!(first.down && first.accept);
        // Held: nothing more for a while, then steps at a steady rate.
        let mut repeats = 0;
        let mut accepts = 0;
        for frame in 0..60 {
            let steps = keys.steps(down, 1.0 / 60.0);
            repeats += steps.down as u32;
            accepts += steps.accept as u32;
            if frame < 20 {
                assert!(!steps.down, "too soon to repeat (frame {frame})");
            }
        }
        assert!((8..=12).contains(&repeats), "{repeats} repeats in a second");
        assert_eq!(accepts, 0, "accepting doesn't repeat");
        // Let go, press again: a step at once.
        assert_eq!(keys.steps(Held::default(), 1.0 / 60.0), Steps::default());
        assert!(keys.steps(down, 1.0 / 60.0).down);
    }

    #[test]
    fn every_setting_has_an_entry() {
        let switches = ENTRIES.iter().filter(|entry| matches!(entry.control, Control::Switch(_))).count();
        let amounts = ENTRIES.iter().filter(|entry| matches!(entry.control, Control::Amount(_))).count();
        let choices = ENTRIES.iter().filter(|entry| matches!(entry.control, Control::Choice(_))).count();
        // A setting added to na_config wants an entry here: this is the
        // reminder, when the count below no longer matches the struct.
        let Settings {
            remake: _,
            split: _,
            anti_aliasing: _,
            upscaling: _,
            ray_reconstruction: _,
            gain: _,
            ambient: _,
            shadow_type: _,
            shadows: _,
            shadow_filtering: _,
            contact_shadows: _,
            gi_type: _,
            gi: _,
            gi_bounce: _,
            occlusion: _,
            occlusion_quality: _,
            occlusion_strength: _,
            fog_type: _,
            fog: _,
            haze: _,
            fog_distance: _,
            light_shafts: _,
            lod: _,
            trees: _,
            bushes: _,
            grass: _,
            grass_kind: _,
            grass_tall: _,
            grass_rays: _,
            water: _,
            water_ripples: _,
            water_waves: _,
            reflections: _,
            reflection_quality: _,
            path_tracing: _,
            path_tracing_quality: _,
            // Set by mods' scripts, not by the menu.
            in_between: _,
        } = Settings::default();
        assert_eq!((switches, amounts, choices), (7, 9, 20));
    }

    #[test]
    fn what_a_setting_leaves_meaningless_is_faded() {
        let baked = Settings { gi_type: GiType::Baked, occlusion: Occlusion::Off, fog_type: FogType::Classic, grass: Grass::Off, ..Settings::default() };
        let faded: Vec<&str> = ENTRIES.iter().filter(|entry| !enabled(&baked, Offered::default(), entry.control)).map(|entry| entry.label).collect();
        assert_eq!(
            faded,
            ["Upscaling", "Ray reconstruction", "GI quality", "GI bounce strength", "Occlusion quality", "Occlusion intensity", "Reflection quality", "Path tracing quality", "Fog quality", "Grass type", "Grass density", "Grass in ray tracing"]
        );
        let all_on = Settings { anti_aliasing: AntiAliasing::Dlss, gi_type: GiType::Probes, fog_type: FogType::Volumetric, reflections: Reflections::Screen, ..Settings::default() };
        let faded: Vec<&str> = ENTRIES.iter().filter(|entry| !enabled(&all_on, Offered::default(), entry.control)).map(|entry| entry.label).collect();
        assert_eq!(faded, ["Path tracing quality"]);
        // Path tracing stands for the light in the shade, the shadows, the
        // occlusion and the reflections.
        let traced = Settings { path_tracing: true, ..all_on };
        let faded: Vec<&str> = ENTRIES.iter().filter(|entry| !enabled(&traced, Offered::default(), entry.control)).map(|entry| entry.label).collect();
        assert_eq!(
            faded,
            ["Shadows", "Shadow quality", "Contact shadows", "Global illumination", "GI quality", "GI bounce strength", "Ambient occlusion", "Occlusion quality", "Occlusion intensity", "Reflections", "Reflection quality"]
        );
        let missing = Offered { trees: false, bushes: true, ..Offered::default() };
        assert!(!enabled(&Settings::default(), missing, Control::Choice(Choice::Trees)), "no replacement trees in the pack");
        let rows = |offered| ENTRIES.iter().filter(|entry| listed(offered, entry.control)).count();
        assert_eq!((rows(Offered::default()), rows(missing)), (ENTRIES.len(), ENTRIES.len() - 1), "and no row for them");
    }

    #[test]
    fn what_the_card_cant_do_isnt_offered() {
        let plain = Offered { rays: false, dlss: false, ray_reconstruction: false, ..Offered::default() };
        assert!(!allowed(plain, Choice::AntiAliasing, 2), "no DLSS");
        assert!(allowed(plain, Choice::AntiAliasing, 3), "FSR still");
        assert!(!allowed(plain, Choice::ShadowType, 1));
        assert!(!allowed(plain, Choice::GiType, 1) && !allowed(plain, Choice::GiType, 2) && allowed(plain, Choice::GiType, 0));
        assert!(!allowed(plain, Choice::Occlusion, 2) && allowed(plain, Choice::Occlusion, 1));
        let mut asked = Settings { anti_aliasing: AntiAliasing::Dlss, ray_reconstruction: true, shadow_type: ShadowType::Rays, gi_type: GiType::Rays, occlusion: Occlusion::Rays, ..Settings::default() };
        plain.fit(&mut asked);
        assert_eq!((asked.anti_aliasing, asked.ray_reconstruction), (AntiAliasing::Fsr, false));
        assert_eq!((asked.shadow_type, asked.gi_type, asked.occlusion), (ShadowType::Maps, GiType::Baked, Occlusion::Screen));
        assert!(!enabled(&Settings { anti_aliasing: AntiAliasing::Dlss, ..Settings::default() }, plain, Control::Switch(Switch::RayReconstruction)));
        let mut kept = asked;
        Offered::default().fit(&mut kept);
        assert_eq!(kept, asked, "everything can be had: nothing changes");
    }

    #[test]
    fn every_choice_reads_back_what_it_chose() {
        for entry in ENTRIES {
            let Control::Choice(which) = entry.control else { continue };
            let mut settings = Settings::default();
            for i in 0..choice(&settings, which).0.len() {
                choose(&mut settings, which, i);
                assert_eq!(choice(&settings, which).1, i, "{}", entry.label);
            }
        }
    }
}
