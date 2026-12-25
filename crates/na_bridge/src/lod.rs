//! Changes of level of detail, made gradual.
//!
//! The game swaps a thing's level of detail between one frame and the next:
//! a tree is its full self, then its coarser stand-in, and the eye catches
//! the jump. And where a thing comes within the distance the game draws it
//! at, it is suddenly there. Our renderer takes a moment over both: it draws
//! what is going and what is coming through the holes of a pattern that
//! closes over the one and opens on the other (`gives_way` in `na_render`'s
//! `model.wgsl`).
//!
//! For that, something has to remember what each placement was drawn as last
//! time: [`Lods`]. It knows placements by their model and where they stand,
//! so it knows what holds still; what is posed by bones has
//! [`crate::bodies`]. And it compares what we draw, not what the game asked
//! for: where the settings have us draw a coarser or a finer level than the
//! game's, a change of the game's that isn't one of ours is no change.
//!
//! **Levels.** Only a mesh drawn before and after, at two levels, is a
//! change of level. A mesh that comes or goes while the rest of its
//! placement stays (the game culls the pieces of a world tile one by one as
//! the camera turns) just comes or goes, as it does in the game.
//!
//! **Coming and going.** A whole placement that wasn't drawn last time
//! fades in, and one that is no longer drawn fades out, drawn from memory
//! for as long as that takes ([`Ghost`]), where that is the game's distance
//! at work and not something else:
//!
//! * it must be well inside the picture, a frame ago for what comes and now
//!   for what goes: what the camera turns towards, or away from, is not
//!   appearing or vanishing;
//! * its model must have been ours last time too: what the game drew until
//!   a moment ago and we draw now was there all along;
//! * nothing of the same model may have vanished, or appeared, within a
//!   couple of metres in the same frame: that is one thing that moved.

use crate::scene::QuickMap;
use glam::{Mat4, Vec3};
use std::collections::hash_map::Entry;
use std::sync::Arc;

/// How long a change takes, in seconds.
pub const SECONDS: f32 = 0.4;
/// How much of the picture, from its middle outwards, counts as well inside
/// it.
const INSIDE: f32 = 0.85;
/// Nearer than this, in metres, something that vanished and something of
/// the same model that appeared are one thing that moved.
const MOVED: f32 = 2.0;
/// How far apart, in metres, a vanished placement and an appeared one of the
/// same model may be to be asked whether the whole world moved by as much.
/// In the prologue's flight the game moves the world past the camera, not
/// the camera through it: every placement moved further than [`MOVED`] each
/// frame, and each was taken for one gone and another come, fading in from
/// nothing with a ghost of where it was fading out (2026-11-04).
const SHIFTED: f32 = 80.0;
/// A placement that came at most this many makings ago is young: one that
/// vanishes while young, with another of its model appearing within
/// [`SHIFTED`], is one thing moving. Whatever moves by itself is ever young
/// (where it stands is how we know it, so each frame it is a new one): in
/// the prologue's flight the units' weapons and the rigs rushing past moved
/// further than [`MOVED`] a frame, too few for the world's shift to be
/// worked out, and each frame faded in from nothing beside a ghost of
/// where it had been (2026-11-05).
const YOUNG: u64 = 2;
/// How near, as a share of the picture's half width, and how near in depth,
/// as a share of it, a vanished placement and an appeared one of the same
/// model may be on screen to be one thing that the camera carries along.
const SAME_SPOT: f32 = 0.03;
const SAME_DEPTH: f32 = 0.05;

/// A mesh of a placement, partway from one level to another.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Fade {
    pub mesh: u32,
    pub from: u8,
    pub to: u8,
    /// How far it has come: above 0, below 1.
    pub come: f32,
}

/// Carries a thing's changes of level on by `step`, and begins those that
/// what it is drawn at `now` shows against what it `was` (each the level of
/// every mesh, sorted by mesh). Returns how many began.
pub fn carry(fades: &mut Vec<Fade>, was: &[(u32, u8)], now: &[(u32, u8)], step: f32) -> u32 {
    let mut begun = 0;
    if was != now {
        for &(mesh, level) in now {
            let Ok(at) = was.binary_search_by_key(&mesh, |&(mesh, _)| mesh) else { continue };
            let before = was[at].1;
            if before == level {
                continue;
            }
            begun += 1;
            match fades.iter_mut().find(|fade| fade.mesh == mesh) {
                // Back the way it came: from as far as it had got.
                Some(fade) if fade.from == level && fade.to == before => *fade = Fade { mesh, from: before, to: level, come: 1.0 - fade.come },
                Some(fade) => *fade = Fade { mesh, from: before, to: level, come: 0.0 },
                None => fades.push(Fade { mesh, from: before, to: level, come: 0.0 }),
            }
        }
    }
    for fade in fades.iter_mut() {
        fade.come += step;
    }
    // Done, or of a mesh that is no longer drawn as the change has it.
    fades.retain(|fade| fade.come < 1.0 && now.binary_search(&(fade.mesh, fade.to)).is_ok());
    begun
}

/// Whether `point` is well inside the picture `view_proj` makes.
fn inside(view_proj: &Mat4, point: Vec3) -> bool {
    let clip = *view_proj * point.extend(1.0);
    clip.w > 0.5 && clip.x.abs() < INSIDE * clip.w && clip.y.abs() < INSIDE * clip.w
}

/// Whether `from` in the picture `before` makes and `to` in the one `now`
/// makes are at about the same spot and depth: what the camera carries
/// along with it (or what the world turns past it slowly).
fn same_spot(before: &Mat4, now: &Mat4, from: Vec3, to: Vec3) -> bool {
    let (a, b) = (*before * from.extend(1.0), *now * to.extend(1.0));
    a.w > 0.5 && b.w > 0.5 && (a.truncate().truncate() / a.w - b.truncate().truncate() / b.w).abs().max_element() < SAME_SPOT && (a.w - b.w).abs() < SAME_DEPTH * a.w
}

/// How far off `to` is from where the vanished `was` would have gone, if it
/// is near enough for the two to be one thing that moved: `shift` is the
/// whole world's move this making (or nothing), `dt` the seconds since the
/// last, `cameras` the picture then and now, `young` whether `was` had only
/// just come.
fn moved_to(was: &Shown, to: Vec3, shift: Vec3, dt: f32, cameras: (Option<Mat4>, Mat4), young: bool) -> Option<f32> {
    let mut best: Option<f32> = None;
    let mut take = |off: f32, within: f32| {
        if off < within && best.is_none_or(|best| off < best) {
            best = Some(off);
        }
    };
    let off = was.centre.distance(to);
    take(off, MOVED);
    if shift != Vec3::ZERO {
        take((was.centre + shift).distance(to), MOVED);
    }
    if was.velocity != Vec3::ZERO {
        let step = was.velocity * dt;
        take((was.centre + step).distance(to), MOVED + 0.5 * step.length());
    }
    if cameras.0.is_some_and(|before| same_spot(&before, &cameras.1, was.centre, to)) {
        take(MOVED, f32::INFINITY);
    }
    if young {
        take(off, SHIFTED);
    }
    best
}

type Key = (u32, [u32; 16]);

/// A placement about to be drawn.
pub struct Placing<'a> {
    pub model: u32,
    pub transform: &'a Mat4,
    /// The middle of its model, in the world.
    pub centre: Vec3,
    /// The level each of its meshes is drawn at, sorted by mesh: empty for
    /// a model that has only the one.
    pub levels: &'a Arc<[(u32, u8)]>,
    /// The batches it draws while nothing about it is changing.
    pub batches: &'a Arc<[u32]>,
}

/// How a placement is to be drawn.
#[derive(Debug, PartialEq)]
pub enum State<'a> {
    /// Whole.
    Steady,
    /// These of its meshes at both the levels they are between; the rest
    /// whole.
    Changing(&'a [Fade]),
    /// All of it this far in.
    Coming(f32),
    /// It wasn't drawn last time: [`Lods::settle`] says, at this place in
    /// its answers, whether it is appearing.
    New(usize),
}

/// A placement the game has stopped drawing, on its way out.
#[derive(Clone, Debug, PartialEq)]
pub struct Ghost {
    pub model: u32,
    pub transform: Mat4,
    pub batches: Arc<[u32]>,
    /// How far gone: above 0, below 1.
    pub gone: f32,
    /// Where its middle is, how fast it goes on moving (metres a second: as
    /// it moved before it went), and the making it went at.
    centre: Vec3,
    velocity: Vec3,
    made: u64,
}

struct Shown {
    levels: Arc<[(u32, u8)]>,
    batches: Arc<[u32]>,
    centre: Vec3,
    fades: Vec<Fade>,
    /// How far in, while it is appearing; 0 once it is there.
    coming: f32,
    /// The making it was first drawn where it is at.
    born: u64,
    /// How fast it moved to get there, in metres a second: nothing for what
    /// stands still.
    velocity: Vec3,
}

/// What every placement was last drawn as.
pub struct Lods {
    /// By model and the bits of where it stands.
    shown: QuickMap<Key, Shown>,
    /// The same, of the lists being made.
    next: QuickMap<Key, Shown>,
    ghosts: QuickMap<Key, Ghost>,
    /// The placements of this making that weren't in the last.
    new: Vec<(Key, Vec3)>,
    /// The models that were ours at the last making, sorted.
    ours: Vec<u32>,
    /// The camera a frame ago, and now.
    cameras: (Option<Mat4>, Mat4),
    /// How far a change comes between one making of the lists and the next,
    /// and how many seconds are between them.
    step: f32,
    dt: f32,
    /// How many makings there have been.
    making: u64,
    /// Nothing is remembered: whatever is placed is a first sight.
    fresh: bool,
    fading: bool,
    /// Changes of level begun, placements that began to appear, and that
    /// began to vanish, since [`Lods::begun`] was last asked.
    begun: [u32; 3],
}

impl Default for Lods {
    fn default() -> Lods {
        Lods {
            shown: Default::default(),
            next: Default::default(),
            ghosts: Default::default(),
            new: Vec::new(),
            ours: Vec::new(),
            cameras: (None, Mat4::IDENTITY),
            step: 1.0,
            dt: 0.0,
            making: 0,
            fresh: true,
            fading: false,
            begun: [0; 3],
        }
    }
}

impl Lods {
    /// Starts a making of the lists, `dt` seconds after the last, with
    /// changes taking `seconds`. `before` and `now` are the camera a frame
    /// ago and this frame (world to clip). Every placement drawn is then to
    /// be [`Lods::place`]d, then [`Lods::settle`] and [`Lods::end`] called.
    pub fn begin(&mut self, dt: f32, seconds: f32, before: Option<Mat4>, now: Mat4) {
        self.next.clear();
        self.new.clear();
        self.step = if seconds > 0.0 { (dt / seconds).clamp(1e-4, 1.0) } else { 1.0 };
        self.dt = dt.max(0.0);
        self.making += 1;
        self.cameras = (before, now);
        self.fading = false;
        let step = self.step;
        self.ghosts.retain(|_, ghost| {
            ghost.gone += step;
            // What was moving goes on as it went while it fades.
            let on = ghost.velocity * dt;
            ghost.centre += on;
            ghost.transform.w_axis += on.extend(0.0);
            ghost.gone < 1.0
        });
    }

    /// Takes a placement that is about to be drawn, and says how.
    pub fn place(&mut self, placing: Placing) -> State<'_> {
        let key = (placing.model, placing.transform.to_cols_array().map(f32::to_bits));
        let mut shown =
            Shown { levels: placing.levels.clone(), batches: placing.batches.clone(), centre: placing.centre, fades: Vec::new(), coming: 0.0, born: self.making, velocity: Vec3::ZERO };
        let mut new = None;
        match self.shown.remove(&key) {
            Some(was) if was.coming > 0.0 => {
                shown.born = was.born;
                shown.coming = Some(was.coming + self.step).filter(|coming| *coming < 1.0).unwrap_or(0.0);
            }
            Some(was) => {
                shown.born = was.born;
                shown.fades = was.fades;
                let same = Arc::ptr_eq(&was.levels, placing.levels) || was.levels == *placing.levels;
                if !same || !shown.fades.is_empty() {
                    self.begun[0] += carry(&mut shown.fades, &was.levels, placing.levels, self.step);
                }
            }
            // Back before it was gone: in again from as far as it had gone
            // (a step less than it says: this making carried it one on).
            None => match self.ghosts.remove(&key) {
                Some(ghost) => shown.coming = Some(1.0 - ghost.gone + 2.0 * self.step).filter(|coming| *coming < 1.0).unwrap_or(0.0),
                None if self.fresh => {}
                None => {
                    new = Some(self.new.len());
                    self.new.push((key, placing.centre));
                }
            },
        }
        self.fading |= !shown.fades.is_empty() || shown.coming > 0.0;
        let shown = match self.next.entry(key) {
            Entry::Occupied(mut entry) => {
                entry.insert(shown);
                entry.into_mut()
            }
            Entry::Vacant(entry) => entry.insert(shown),
        };
        match new {
            Some(at) => State::New(at),
            None if shown.coming > 0.0 => State::Coming(shown.coming),
            None if !shown.fades.is_empty() => State::Changing(&shown.fades),
            None => State::Steady,
        }
    }

    /// Call when everything drawn has been placed. Says, for each placement
    /// that was [`State::New`], how far in it is to be drawn (0: whole,
    /// there is nothing to make of its coming), and gives what is on its
    /// way out, to be drawn too. `ours`: whether a model is ours now.
    pub fn settle(&mut self, ours: impl Fn(u32) -> bool) -> (Vec<f32>, impl Iterator<Item = &Ghost>) {
        let mut answers = vec![0.0; self.new.len()];
        if !self.fresh {
            // What is left of the last making is what vanished.
            let mut vanished: Vec<(&Key, &Shown, bool)> = self.shown.iter().map(|(key, shown)| (key, shown, false)).collect();
            let (before, now) = self.cameras;
            // How far the world moved as a whole since the last making, if
            // it did: the middle of the offsets from each new placement's
            // nearest vanished one of its model. Nothing where it stands
            // still (most of the new then have none near, or offsets of every
            // way, whose middle is about nothing).
            let shift = {
                let mut offsets: Vec<Vec3> = Vec::new();
                for (key, centre) in &self.new {
                    let nearest = vanished
                        .iter()
                        .filter(|(gone, ..)| gone.0 == key.0)
                        .map(|(_, shown, _)| *centre - shown.centre)
                        .filter(|offset| offset.length_squared() < SHIFTED * SHIFTED)
                        .min_by(|a, b| a.length_squared().total_cmp(&b.length_squared()));
                    offsets.extend(nearest);
                }
                if offsets.len() >= 3 && offsets.len() * 2 >= self.new.len() {
                    let middle = |axis: fn(&Vec3) -> f32| {
                        let mut values: Vec<f32> = offsets.iter().map(axis).collect();
                        values.sort_by(f32::total_cmp);
                        values[values.len() / 2]
                    };
                    Vec3::new(middle(|v| v.x), middle(|v| v.y), middle(|v| v.z))
                } else {
                    Vec3::ZERO
                }
            };
            let (dt, making) = (self.dt, self.making);
            // The ghosts of things that were only taken for gone: one that
            // started moving fast is, the first frame, a new one and a ghost
            // of the old; the frame after it is young, and known for what it
            // is (its model, the making it came at, where it came).
            let mut mistaken: Vec<(u32, u64, Vec3)> = Vec::new();
            // Which vanished one each new one is, if it is one: the pairs
            // that may be one thing, nearest first, each taken once.
            let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
            for (at, (key, centre)) in self.new.iter().enumerate() {
                for (was_at, (gone, shown, _)) in vanished.iter().enumerate() {
                    if gone.0 == key.0 {
                        let young = making.saturating_sub(shown.born) <= YOUNG;
                        pairs.extend(moved_to(shown, *centre, shift, dt, (before, now), young).map(|off| (off, at, was_at)));
                    }
                }
            }
            pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut was_of: Vec<Option<usize>> = vec![None; self.new.len()];
            for (_, at, was_at) in pairs {
                if was_of[at].is_none() && !vanished[was_at].2 {
                    was_of[at] = Some(was_at);
                    vanished[was_at].2 = true;
                }
            }
            for (at, (key, centre)) in self.new.iter().enumerate() {
                let likeliest = was_of[at].map(|was_at| vanished[was_at].1);
                let moved = likeliest.is_some();
                if let Some(was) = likeliest {
                    // Taken for new and fading in, it was the mistake.
                    if making.saturating_sub(was.born) <= YOUNG && was.coming > 0.0 {
                        mistaken.push((key.0, was.born, was.centre));
                    }
                    if let Some(shown) = self.next.get_mut(key) {
                        shown.velocity = if dt > 0.0 { (*centre - was.centre) / dt } else { Vec3::ZERO };
                    }
                }
                let appearing = !moved && self.ours.binary_search(&key.0).is_ok() && before.is_some_and(|before| inside(&before, *centre));
                if appearing {
                    answers[at] = self.step;
                    if let Some(shown) = self.next.get_mut(key) {
                        shown.coming = self.step;
                    }
                    self.begun[1] += 1;
                }
            }
            let mut ghosts = Vec::new();
            for (key, shown, moved) in vanished {
                if moved || shown.batches.is_empty() || !ours(key.0) || !inside(&now, shown.centre) {
                    continue;
                }
                // Out from as far as it had come in.
                let gone = if shown.coming > 0.0 { 1.0 - shown.coming } else { 0.0 } + self.step;
                if gone < 1.0 {
                    let transform = Mat4::from_cols_array(&key.1.map(f32::from_bits));
                    // It goes on as it moved, or as the world does.
                    let velocity = match shown.velocity {
                        Vec3::ZERO if dt > 0.0 => shift / dt,
                        velocity => velocity,
                    };
                    ghosts.push((*key, Ghost { model: key.0, transform, batches: shown.batches.clone(), gone, centre: shown.centre, velocity, made: making }));
                }
            }
            self.begun[2] += ghosts.len() as u32;
            self.ghosts.extend(ghosts);
            // And no ghost is left of what only moved.
            for (model, made, at) in mistaken {
                let nearest = self
                    .ghosts
                    .iter()
                    .filter(|(_, ghost)| ghost.model == model && ghost.made == made)
                    .map(|(key, ghost)| (*key, ghost.centre.distance_squared(at)))
                    .filter(|(_, off)| *off < SHIFTED * SHIFTED)
                    .min_by(|a, b| a.1.total_cmp(&b.1));
                if let Some((key, _)) = nearest {
                    self.ghosts.remove(&key);
                }
            }
        }
        self.ghosts.retain(|key, _| ours(key.0));
        self.fading |= answers.iter().any(|coming| *coming > 0.0) || !self.ghosts.is_empty();
        (answers, self.ghosts.values())
    }

    /// Ends a making of the lists. `ours`: the models that are ours now,
    /// sorted.
    pub fn end(&mut self, ours: Vec<u32>) {
        std::mem::swap(&mut self.shown, &mut self.next);
        self.next.clear();
        self.new.clear();
        self.ours = ours;
        self.fresh = false;
    }

    /// Whether anything is partway through a change: the lists then want
    /// making again next frame, changed or not.
    pub fn fading(&self) -> bool {
        self.fading
    }

    /// Forgets everything: what is drawn next is drawn as it comes.
    pub fn forget(&mut self) {
        self.shown.clear();
        self.ghosts.clear();
        self.fresh = true;
        self.fading = false;
    }

    /// How many placements are remembered.
    pub fn known(&self) -> usize {
        self.shown.len()
    }

    /// How many changes of level have begun since this was last asked, how
    /// many placements began to appear, and how many to vanish.
    pub fn begun(&mut self) -> [u32; 3] {
        std::mem::take(&mut self.begun)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels(of: &[(u32, u8)]) -> Arc<[(u32, u8)]> {
        of.into()
    }

    /// A camera at the origin looking down -z, a right angle wide.
    fn camera() -> Mat4 {
        Mat4::perspective_rh(std::f32::consts::FRAC_PI_2, 1.0, 0.1, 1000.0)
    }

    /// One making of the lists, a quarter of a change after the last, with
    /// model 7 placed at each of `places` (x, and z in front of the
    /// camera). Returns how each was to be drawn (a change's meshes aside),
    /// and the ghosts.
    fn frame(lods: &mut Lods, places: &[(f32, f32)], drawn: &Arc<[(u32, u8)]>) -> (Vec<String>, Vec<(f32, f32)>) {
        frame_seen(lods, places, drawn, camera(), camera())
    }

    /// [`frame`], the camera `before` a making ago and `now`.
    fn frame_seen(lods: &mut Lods, places: &[(f32, f32)], drawn: &Arc<[(u32, u8)]>, before: Mat4, now: Mat4) -> (Vec<String>, Vec<(f32, f32)>) {
        let batches: Arc<[u32]> = Arc::new([1, 2]);
        lods.begin(0.25, 1.0, Some(before), now);
        let mut states = Vec::new();
        for &(x, z) in places {
            let at = Vec3::new(x, 0.0, -z);
            let state = lods.place(Placing { model: 7, transform: &Mat4::from_translation(at), centre: at, levels: drawn, batches: &batches });
            states.push(match state {
                State::Steady => "steady".to_owned(),
                State::Changing(fades) => format!("changing {:?}", fades.iter().map(|fade| (fade.mesh, fade.from, fade.to, fade.come)).collect::<Vec<_>>()),
                State::Coming(come) => format!("coming {come}"),
                State::New(at) => format!("new {at}"),
            });
        }
        let (answers, ghosts) = lods.settle(|_| true);
        let ghosts: Vec<(f32, f32)> = ghosts.map(|ghost| (ghost.transform.w_axis.x, ghost.gone)).collect();
        for state in &mut states {
            if let Some(at) = state.strip_prefix("new ") {
                *state = format!("new {}", answers[at.parse::<usize>().unwrap()]);
            }
        }
        lods.end(vec![7]);
        (states, ghosts)
    }

    fn one(lods: &mut Lods, drawn: &Arc<[(u32, u8)]>) -> String {
        frame(lods, &[(0.0, 10.0)], drawn).0.remove(0)
    }

    #[test]
    fn a_change_of_level_takes_a_while_and_then_is_over() {
        let mut lods = Lods::default();
        let (full, coarse) = (levels(&[(0, 0), (1, 0)]), levels(&[(0, 1), (1, 1)]));
        assert_eq!(one(&mut lods, &full), "steady", "first seen: drawn as it comes");
        assert_eq!(one(&mut lods, &full), "steady");
        assert!(!lods.fading());
        assert_eq!(one(&mut lods, &coarse), "changing [(0, 0, 1, 0.25), (1, 0, 1, 0.25)]");
        assert!(lods.fading());
        assert_eq!(lods.begun(), [2, 0, 0]);
        assert_eq!(one(&mut lods, &coarse), "changing [(0, 0, 1, 0.5), (1, 0, 1, 0.5)]");
        assert_eq!(one(&mut lods, &coarse), "changing [(0, 0, 1, 0.75), (1, 0, 1, 0.75)]");
        assert_eq!(one(&mut lods, &coarse), "steady", "its time is up: done");
        assert!(!lods.fading());
        assert_eq!(lods.begun(), [0, 0, 0]);
    }

    #[test]
    fn a_change_taken_back_goes_back_from_where_it_had_got_to() {
        let mut lods = Lods::default();
        let (full, coarse) = (levels(&[(0, 0)]), levels(&[(0, 1)]));
        one(&mut lods, &full);
        for come in [0.25, 0.5, 0.75] {
            assert_eq!(one(&mut lods, &coarse), format!("changing [(0, 0, 1, {come})]"));
        }
        // The game thinks better of it: three quarters of the coarse one
        // showed and a quarter of the full one, which now gains a step.
        assert_eq!(one(&mut lods, &full), "changing [(0, 1, 0, 0.5)]");
        assert_eq!(one(&mut lods, &full), "changing [(0, 1, 0, 0.75)]");
        assert_eq!(one(&mut lods, &full), "steady");
        // A third level in the middle of a change: from the start.
        assert_eq!(one(&mut lods, &coarse), "changing [(0, 0, 1, 0.25)]");
        assert_eq!(one(&mut lods, &levels(&[(0, 2)])), "changing [(0, 1, 2, 0.25)]");
    }

    #[test]
    fn a_mesh_that_comes_or_goes_is_no_change_of_level() {
        let mut lods = Lods::default();
        one(&mut lods, &levels(&[(0, 0), (1, 0)]));
        // A piece of a tile leaves the view, another enters it.
        assert_eq!(one(&mut lods, &levels(&[(1, 0), (2, 1)])), "steady");
        // One changes level and, mid-change, leaves the view: no more of it.
        assert_eq!(one(&mut lods, &levels(&[(1, 1), (2, 1)])), "changing [(1, 0, 1, 0.25)]");
        assert_eq!(one(&mut lods, &levels(&[(2, 1)])), "steady");
    }

    #[test]
    fn what_comes_into_the_game_s_distance_fades_in_and_what_leaves_it_fades_out() {
        let mut lods = Lods::default();
        let plain = levels(&[]);
        let near = (0.0, 10.0);
        let far = (5.0, 60.0);
        assert_eq!(frame(&mut lods, &[near], &plain), (vec!["steady".to_owned()], vec![]));
        // The far one comes within the game's distance, in the middle of
        // the picture: in over four makings.
        assert_eq!(frame(&mut lods, &[near, far], &plain).0, ["steady", "new 0.25"]);
        assert!(lods.fading());
        assert_eq!(frame(&mut lods, &[near, far], &plain).0, ["steady", "coming 0.5"]);
        assert_eq!(frame(&mut lods, &[near, far], &plain).0, ["steady", "coming 0.75"]);
        assert_eq!(frame(&mut lods, &[near, far], &plain), (vec!["steady".to_owned(), "steady".to_owned()], vec![]));
        assert!(!lods.fading());
        // And goes again: drawn from memory, a quarter less each time.
        assert_eq!(frame(&mut lods, &[near], &plain), (vec!["steady".to_owned()], vec![(5.0, 0.25)]));
        assert_eq!(frame(&mut lods, &[near], &plain).1, [(5.0, 0.5)]);
        assert!(lods.fading());
        // Back while half gone: in again from half.
        assert_eq!(frame(&mut lods, &[near, far], &plain), (vec!["steady".to_owned(), "coming 0.75".to_owned()], vec![]));
        // Gone while three quarters in: out from a quarter gone, a step on.
        assert_eq!(frame(&mut lods, &[near], &plain).1, [(5.0, 0.5)]);
        assert_eq!(frame(&mut lods, &[near], &plain).1, [(5.0, 0.75)]);
        assert_eq!(frame(&mut lods, &[near], &plain).1, []);
        assert!(!lods.fading());
        assert_eq!(lods.begun(), [0, 1, 2]);
    }

    #[test]
    fn what_the_camera_turns_to_or_what_only_moved_is_not_appearing() {
        let mut lods = Lods::default();
        let plain = levels(&[]);
        frame(&mut lods, &[(0.0, 10.0)], &plain);
        // At the picture's edge (the camera sees as far to the side as
        // ahead): it came in from outside, and goes out the same way.
        assert_eq!(frame(&mut lods, &[(0.0, 10.0), (19.0, 20.0)], &plain).0, ["steady", "new 0"]);
        assert_eq!(frame(&mut lods, &[(0.0, 10.0)], &plain).1, []);
        // Behind the camera.
        assert_eq!(frame(&mut lods, &[(0.0, 10.0), (0.0, -20.0)], &plain).0, ["steady", "new 0"]);
        // One thing that moved a little: neither a coming nor a going.
        assert_eq!(frame(&mut lods, &[(0.5, 10.0)], &plain), (vec!["new 0".to_owned()], vec![]));
        assert!(!lods.fading());
        // After everything was forgotten, what is there is just there.
        lods.forget();
        assert_eq!(frame(&mut lods, &[(0.5, 10.0), (3.0, 30.0)], &plain), (vec!["steady".to_owned(), "steady".to_owned()], vec![]));
        assert_eq!(lods.known(), 2);
        assert_eq!(lods.begun(), [0, 0, 0]);
    }

    #[test]
    fn a_world_moved_past_the_camera_is_neither_coming_nor_going() {
        let mut lods = Lods::default();
        let plain = levels(&[]);
        let row = |z: f32| [(-6.0, z), (-2.0, z), (2.0, z), (6.0, z)];
        frame(&mut lods, &row(40.0), &plain);
        // All of it 6 m nearer at once (the prologue's flight): further than
        // one thing moving, but the world moving.
        let (states, ghosts) = frame(&mut lods, &row(34.0), &plain);
        assert_eq!(states, ["new 0", "new 0", "new 0", "new 0"]);
        assert_eq!(ghosts, []);
        assert!(!lods.fading());
    }

    #[test]
    fn what_moves_fast_by_itself_neither_fades_in_nor_leaves_ghosts() {
        let mut lods = Lods::default();
        let plain = levels(&[]);
        // Two of a model (too few for the world's shift), long still.
        let pair = |x: f32| [(x - 1.5, 40.0), (x + 1.5, 40.0)];
        for _ in 0..5 {
            frame(&mut lods, &pair(-20.0), &plain);
        }
        // Then off, 6 m a making: the first, they are taken for new ones
        // with ghosts of the old.
        let (states, ghosts) = frame(&mut lods, &pair(-14.0), &plain);
        assert_eq!((states.len(), ghosts.len()), (2, 2));
        // From the next on they are known to move, and the ghosts are gone.
        for x in [-8.0, -2.0, 4.0, 10.0] {
            let (states, ghosts) = frame(&mut lods, &pair(x), &plain);
            assert_eq!(states, ["new 0", "new 0"], "at {x}");
            assert_eq!(ghosts, [], "at {x}");
        }
        assert!(!lods.fading());
    }

    #[test]
    fn what_the_camera_carries_along_is_neither_coming_nor_going() {
        let mut lods = Lods::default();
        let plain = levels(&[]);
        let seen_from = |x: f32| camera() * Mat4::from_translation(Vec3::new(-x, 0.0, 0.0));
        for _ in 0..5 {
            frame(&mut lods, &[(0.0, 10.0)], &plain);
        }
        // The camera and the thing before it go 6 m along at once: the
        // first making already knows it for one thing.
        let mut x = 0.0;
        for _ in 0..4 {
            let (states, ghosts) = frame_seen(&mut lods, &[(x + 6.0, 10.0)], &plain, seen_from(x), seen_from(x + 6.0));
            assert_eq!((states, ghosts), (vec!["new 0".to_owned()], vec![]));
            x += 6.0;
        }
    }

    #[test]
    fn a_ghost_of_something_moving_goes_on_moving() {
        let mut lods = Lods::default();
        let plain = levels(&[]);
        // Two of a model coming nearer side by side, 2 m apart, 6 m a making.
        let at = |x: f32| [(x, 40.0), (x + 2.0, 40.0)];
        for x in [-30.0, -24.0, -18.0, -12.0] {
            frame(&mut lods, &at(x), &plain);
        }
        // One stops being drawn: it fades out, going on as it went.
        let (_, ghosts) = frame(&mut lods, &[(-6.0, 40.0)], &plain);
        assert_eq!(ghosts, [(-10.0, 0.25)]);
        let (_, ghosts) = frame(&mut lods, &[(0.0, 40.0)], &plain);
        assert_eq!(ghosts.len(), 1);
        assert!((ghosts[0].0 - -4.0).abs() < 1e-3 && ghosts[0].1 == 0.5, "{ghosts:?}");
    }

    #[test]
    fn a_model_that_has_only_just_become_ours_was_there_all_along() {
        let mut lods = Lods::default();
        let (plain, batches): (Arc<[(u32, u8)]>, Arc<[u32]>) = (levels(&[]), Arc::new([1]));
        let at = Vec3::new(1.0, 0.0, -30.0);
        let transform = Mat4::from_translation(at);
        let nine = || Placing { model: 9, transform: &transform, centre: at, levels: &plain, batches: &batches };
        // Something of another model is ours, so that nothing is fresh.
        lods.begin(0.25, 1.0, Some(camera()), camera());
        lods.place(Placing { model: 7, ..nine() });
        let _ = lods.settle(|_| true);
        lods.end(vec![7]);
        // Model 9 was the game's to draw until now.
        lods.begin(0.25, 1.0, Some(camera()), camera());
        lods.place(Placing { model: 7, ..nine() });
        assert_eq!(lods.place(nine()), State::New(0));
        assert_eq!(lods.settle(|_| true).0, [0.0]);
        lods.end(vec![7, 9]);
        // And when it is ours no more, nothing of it lingers.
        lods.begin(0.25, 1.0, Some(camera()), camera());
        lods.place(Placing { model: 7, ..nine() });
        assert_eq!(lods.settle(|model| model != 9).1.count(), 0);
    }

    #[test]
    fn with_no_time_given_a_change_is_at_once() {
        let mut lods = Lods::default();
        let (full, coarse, batches): (_, _, Arc<[u32]>) = (levels(&[(0, 0)]), levels(&[(0, 1)]), Arc::new([1]));
        for drawn in [&full, &coarse] {
            lods.begin(0.016, 0.0, None, camera());
            let state = lods.place(Placing { model: 7, transform: &Mat4::IDENTITY, centre: Vec3::ZERO, levels: drawn, batches: &batches });
            assert_eq!(state, State::Steady);
            let _ = lods.settle(|_| true);
            lods.end(vec![7]);
        }
    }
}
