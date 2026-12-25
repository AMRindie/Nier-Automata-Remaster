//! Levels of detail for what is posed by bones: characters and enemies.
//!
//! A posed model reaches us as draws, each a batch with the bones that bend
//! it this frame ([`crate::scene::Posed`]). Nothing says which draws are one
//! enemy's, and the game sends bones only for the level of detail it draws.
//! Two things get round that:
//!
//! * **Bodies.** The batches of one body share bones (the hand's batch and
//!   the arm's both hang on the forearm), and the game copies a bone's
//!   matrix into every batch's set unchanged. So draws of a model that
//!   agree on a bone they share are one body ([`relevel`] gathers them),
//!   and between them they say where each of that body's bones is.
//! * **Standing in for a bone.** A batch of another level may hang on bones
//!   none of the drawn batches use (a finer level has fingers, a coarser
//!   one only the hand). Such a bone takes the matrix of its nearest
//!   ancestor that is known: it goes rigidly with its parent, which at the
//!   distances levels change at is what the eye would have it do.
//!
//! With both, any level of a body can be drawn from the bones of any other:
//! the level the settings ask for ([`na_render::lod::Choice`]), and, for a
//! moment after the game swaps levels, the old and the new together
//! ([`crate::lod`]). Bodies are known from one frame to the next by where
//! they are ([`Tracker`]).
//!
//! Shadows are left as the game casts them: only what the camera sees is
//! given another level.

use crate::lod::{carry, Fade};
use glam::Vec3;
use na_render::lod::{Choice, Levels};
use na_render::{GpuModel, PosedDraw};

/// Further than this from where any body of its model was a frame ago, in
/// metres, a body is a new one.
const REACH: f32 = 2.5;
/// No bone's row.
const UNKNOWN: u32 = u32::MAX;

/// What [`relevel`] needs to know of a model.
pub trait Rig {
    fn levels(&self) -> &Levels;
    /// The bones a batch is bent by, in the order its draw's rows come in:
    /// each a place in the skeleton. Empty for a batch without bones.
    fn bones(&self, batch: u32) -> &[u16];
    /// Each bone's parent, and where the bone stands in the model at rest.
    fn skeleton(&self) -> &[(Option<u16>, Vec3)];
}

impl Rig for GpuModel {
    fn levels(&self) -> &Levels {
        &self.levels
    }

    fn bones(&self, batch: u32) -> &[u16] {
        GpuModel::bones(self, batch)
    }

    fn skeleton(&self) -> &[(Option<u16>, Vec3)] {
        GpuModel::skeleton(self)
    }
}

/// The bodies of one model, as they were drawn a frame ago.
#[derive(Default)]
pub struct Tracker {
    bodies: Vec<Tracked>,
    frame: u64,
}

struct Tracked {
    at: Vec3,
    /// The level each mesh was drawn at, sorted by mesh.
    levels: Vec<(u32, u8)>,
    fades: Vec<Fade>,
    frame: u64,
}

impl Tracker {
    /// The body nearest `at` that no body of this frame has been taken for
    /// yet, if any is within reach; a new one otherwise, drawn at `levels`.
    fn find(&mut self, at: Vec3, levels: &[(u32, u8)]) -> &mut Tracked {
        let frame = self.frame;
        let nearest = self
            .bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| body.frame != frame)
            .map(|(index, body)| (index, body.at.distance_squared(at)))
            .filter(|(_, distance)| *distance < REACH * REACH)
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let index = match nearest {
            Some((index, _)) => index,
            None => {
                self.bodies.push(Tracked { at, levels: levels.to_vec(), fades: Vec::new(), frame });
                self.bodies.len() - 1
            }
        };
        let body = &mut self.bodies[index];
        (body.at, body.frame) = (at, frame);
        body
    }

    /// Whether any body is between two levels.
    #[cfg(test)]
    fn fading(&self) -> bool {
        self.bodies.iter().any(|body| !body.fades.is_empty())
    }
}

/// One body: where each of its bones' rows are, and which draws are its.
struct Body {
    /// By bone: where its three rows start, or [`UNKNOWN`].
    rows_of: Vec<u32>,
    draws: Vec<usize>,
}

impl Body {
    /// Whether a draw with `bones`, whose rows start at `first`, is this
    /// body's: by the first bone both know. `None`: they share none.
    fn agrees(&self, bones: &[u16], first: u32, rows: &[[f32; 4]]) -> Option<bool> {
        bones.iter().enumerate().find_map(|(slot, &bone)| {
            let known = *self.rows_of.get(bone as usize).filter(|known| **known != UNKNOWN)? as usize;
            let here = first as usize + 3 * slot;
            Some(rows[known..known + 3] == rows[here..here + 3])
        })
    }

    fn take(&mut self, draw: usize, bones: &[u16], first: u32) {
        self.draws.push(draw);
        for (slot, &bone) in bones.iter().enumerate() {
            if let Some(known) = self.rows_of.get_mut(bone as usize).filter(|known| **known == UNKNOWN) {
                *known = first + 3 * slot as u32;
            }
        }
    }

    /// Where the rows of `bone`, or of its nearest ancestor that is known,
    /// start.
    fn rows_for(&self, mut bone: u16, skeleton: &[(Option<u16>, Vec3)]) -> Option<u32> {
        // A skeleton is a tree; the count is against one that isn't.
        for _ in 0..skeleton.len() {
            match self.rows_of.get(bone as usize) {
                Some(&known) if known != UNKNOWN => return Some(known),
                _ => bone = skeleton.get(bone as usize)?.0?,
            }
        }
        None
    }

    /// Whether `batch` can be posed from what this body knows.
    fn poses(&self, batch: u32, rig: &impl Rig) -> bool {
        let bones = rig.bones(batch);
        !bones.is_empty() && bones.iter().all(|&bone| self.rows_for(bone, rig.skeleton()).is_some())
    }

    /// Where this body is: where the bone of its that is nearest the root
    /// (the lowest numbered: parents come first) stands now.
    fn at(&self, skeleton: &[(Option<u16>, Vec3)], rows: &[[f32; 4]]) -> Vec3 {
        let Some(bone) = self.rows_of.iter().position(|known| *known != UNKNOWN) else { return Vec3::ZERO };
        let (first, rest) = (self.rows_of[bone] as usize, skeleton[bone].1.extend(1.0));
        Vec3::new(glam::Vec4::from(rows[first]).dot(rest), glam::Vec4::from(rows[first + 1]).dot(rest), glam::Vec4::from(rows[first + 2]).dot(rest))
    }
}

/// What [`relevel`] did, for the log.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Account {
    /// Changes of level begun.
    pub begun: u32,
    /// Bodies the draws were gathered into.
    pub bodies: u32,
    /// Batches drawn that the game didn't draw, and of their bones, how
    /// many stood in their nearest known ancestor's place.
    pub posed: u32,
    pub stood_in: u32,
    /// Meshes kept at the game's level because another couldn't be posed.
    pub kept: u32,
}

impl std::ops::AddAssign for Account {
    fn add_assign(&mut self, other: Account) {
        self.begun += other.begun;
        self.bodies += other.bodies;
        self.posed += other.posed;
        self.stood_in += other.stood_in;
        self.kept += other.kept;
    }
}

/// Makes one model's posed draws of a frame over for the level of detail
/// asked for. `draws` are as the game made them, a batch each, their bones
/// in `rows` (three to a bone, from each draw's `first_row`); `rows` grows
/// by the bones of whatever is drawn that the game didn't draw. `step`: how
/// far a change of level comes in a frame. `marked`: every draw is marked
/// with its level, for the debug view that colours by it. Returns the draws
/// to make, and what was done.
pub fn relevel(rig: &impl Rig, rows: &mut Vec<[f32; 4]>, draws: &[PosedDraw], choice: Choice, marked: bool, tracker: &mut Tracker, step: f32) -> (Vec<PosedDraw>, Account) {
    let (levels, skeleton) = (rig.levels(), rig.skeleton());
    let mark = |batch: u32| match levels.of(batch).filter(|(mesh, _)| marked && levels.several(*mesh)) {
        Some((_, level)) => level.min(3) as f32 + 1.0,
        None => 0.0,
    };
    let mut made = Vec::with_capacity(draws.len());
    let mut bodies: Vec<Body> = Vec::new();
    for (index, draw) in draws.iter().enumerate() {
        let bones = rig.bones(draw.batch);
        let whole = !bones.is_empty() && rows.len() >= draw.first_row as usize + 3 * bones.len() && bones.iter().all(|&bone| (bone as usize) < skeleton.len());
        if !whole {
            // Not something to gather bones from: drawn as it came.
            made.push(PosedDraw { mark: mark(draw.batch), ..*draw });
            continue;
        }
        // The body of the draw before is the likeliest.
        let body = bodies.iter().rposition(|body| body.agrees(bones, draw.first_row, rows) == Some(true));
        let body = body.unwrap_or_else(|| {
            bodies.push(Body { rows_of: vec![UNKNOWN; skeleton.len()], draws: Vec::new() });
            bodies.len() - 1
        });
        bodies[body].take(index, bones, draw.first_row);
    }

    tracker.frame += 1;
    let mut account = Account { bodies: bodies.len() as u32, ..Default::default() };
    for body in &bodies {
        let mut seen: Vec<u32> = body.draws.iter().map(|&draw| &draws[draw]).filter(|draw| draw.seen).map(|draw| draw.batch).collect();
        seen.sort_unstable();
        seen.dedup();
        let drawn = |batch: u32| body.draws.iter().any(|&draw| draws[draw].batch == batch);
        // What to draw of it: the levels asked for, mesh by mesh, where
        // they can be posed; the game's own where they can't.
        let mut chosen = levels.choose(&seen, choice);
        let mut failed: Vec<u32> = chosen.iter().filter(|&&batch| !drawn(batch) && !body.poses(batch, rig)).filter_map(|&batch| levels.of(batch)).map(|(mesh, _)| mesh).collect();
        if !failed.is_empty() {
            failed.sort_unstable();
            failed.dedup();
            account.kept += failed.len() as u32;
            let of_failed = |batch: &u32| levels.of(*batch).is_some_and(|(mesh, _)| failed.contains(&mesh));
            chosen.retain(|batch| !of_failed(batch));
            chosen.extend(seen.iter().copied().filter(of_failed));
            chosen.sort_unstable();
        }
        let now = levels.drawn(&chosen);
        let tracked = tracker.find(body.at(skeleton, rows), &now);
        account.begun += carry(&mut tracked.fades, &tracked.levels, &now, step);
        tracked.levels = now;
        // A level on its way out has to be posable too.
        tracked.fades.retain(|fade| levels.at(fade.mesh, fade.from).all(|batch| drawn(batch) || body.poses(batch, rig)));
        let fades = &tracked.fades;

        // Each batch to draw for the camera, and how far through a change.
        let mut wanted: Vec<(u32, f32)> = Vec::with_capacity(chosen.len() + 2 * fades.len());
        let changing = |batch: &u32| levels.of(*batch).is_some_and(|(mesh, _)| fades.iter().any(|fade| fade.mesh == mesh));
        wanted.extend(chosen.iter().filter(|batch| !changing(batch)).map(|&batch| (batch, 0.0)));
        for fade in fades {
            wanted.extend(levels.at(fade.mesh, fade.to).map(|batch| (batch, fade.come)));
            wanted.extend(levels.at(fade.mesh, fade.from).map(|batch| (batch, -fade.come)));
        }
        // The game's own draws first: theirs are the bones as they came.
        for &index in &body.draws {
            let draw = &draws[index];
            match wanted.iter().position(|(batch, _)| *batch == draw.batch) {
                Some(at) => {
                    let (_, fade) = wanted.swap_remove(at);
                    made.push(PosedDraw { seen: true, fade, mark: mark(draw.batch), ..*draw });
                }
                // Not for the camera any more; its shadow is still the game's.
                None if draw.cast => made.push(PosedDraw { seen: false, ..*draw }),
                None => {}
            }
        }
        // Then what the game didn't draw, with bones gathered for it.
        for (batch, fade) in wanted {
            let first_row = rows.len() as u32;
            let posed: Option<Vec<u32>> = rig.bones(batch).iter().map(|&bone| body.rows_for(bone, skeleton)).collect();
            let Some(posed) = posed.filter(|posed| !posed.is_empty()) else { continue };
            account.posed += 1;
            account.stood_in += rig.bones(batch).iter().filter(|&&bone| body.rows_of.get(bone as usize).is_none_or(|known| *known == UNKNOWN)).count() as u32;
            for known in posed {
                rows.extend_from_within(known as usize..known as usize + 3);
            }
            // Lit as the rest of its body is; and painted as the level of
            // the same mesh that the game drew.
            let light = body.draws.first().map_or([[0.0; 4]; 3], |&draw| draws[draw].light);
            let mesh = levels.of(batch).map(|(mesh, _)| mesh);
            let paint = body.draws.iter().map(|&draw| &draws[draw]).find(|draw| mesh.is_some() && levels.of(draw.batch).map(|(mesh, _)| mesh) == mesh).map_or([0.0; 4], |draw| draw.paint);
            let glow = body.draws.first().map_or([[0.0; 4]; 2], |&draw| draws[draw].glow);
            made.push(PosedDraw { batch, first_row, prev_first_row: first_row, seen: true, cast: false, fade, mark: mark(batch), light, paint, glow });
        }
    }
    tracker.bodies.retain(|body| body.frame == tracker.frame);
    (made, account)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A model of a body (mesh 0: batch 0 in full on bones 0 to 3, batch 1
    /// its coarser stand-in on bones 0 and 1) and a head (mesh 1: batch 2,
    /// one level only, on bones 1 and 2). Bone 0 is the root, 1 hangs on
    /// it, 2 and 3 on 1.
    struct Doll {
        levels: Levels,
        skeleton: Vec<(Option<u16>, Vec3)>,
    }

    impl Doll {
        fn new() -> Doll {
            Doll {
                levels: Levels::new(vec![(Some((0, 0)), true), (Some((0, 1)), true), (Some((1, 0)), true), (Some((2, 1)), true), (Some((2, 0)), true)]),
                skeleton: vec![(None, Vec3::ZERO), (Some(0), Vec3::Y), (Some(1), Vec3::new(0.0, 2.0, 0.0)), (Some(1), Vec3::new(1.0, 1.0, 0.0))],
            }
        }
    }

    impl Rig for Doll {
        fn levels(&self) -> &Levels {
            &self.levels
        }

        fn bones(&self, batch: u32) -> &[u16] {
            // Batches 3 and 4 (mesh 2) hang on a bone nobody else has, and
            // on no bone at all.
            [&[0u16, 1, 2, 3][..], &[0, 1], &[1, 2], &[9], &[]][batch as usize]
        }

        fn skeleton(&self) -> &[(Option<u16>, Vec3)] {
            &self.skeleton
        }
    }

    /// The rows of bone `bone` of a body standing at `x`: a matrix that
    /// moves by `x` along x and says which bone it is in its second row.
    fn bone(bone: u16, x: f32) -> [[f32; 4]; 3] {
        [[1.0, 0.0, 0.0, x], [0.0, 1.0, 0.0, bone as f32], [0.0, 0.0, 1.0, 0.0]]
    }

    /// A draw of `batch` as the game makes it, for a body at `x`.
    fn game(doll: &Doll, rows: &mut Vec<[f32; 4]>, batch: u32, x: f32) -> PosedDraw {
        let first_row = rows.len() as u32;
        for &b in doll.bones(batch) {
            rows.extend(bone(b, x));
        }
        PosedDraw { batch, first_row, prev_first_row: first_row, seen: true, cast: false, fade: 0.0, mark: 0.0, light: [[0.0; 4]; 3], paint: [0.0; 4], glow: [[0.0; 4]; 2] }
    }

    /// Which bone each slot of a made draw is bent by, and where its body is.
    fn bent_by(rows: &[[f32; 4]], draw: &PosedDraw, slots: usize) -> Vec<(u16, f32)> {
        (0..slots).map(|slot| (rows[draw.first_row as usize + 3 * slot + 1][3] as u16, rows[draw.first_row as usize + 3 * slot][3])).collect()
    }

    const HIGH: Choice = Choice { finest: 0, finer: 0, coarser: 0 };
    const LOW: Choice = Choice { finest: 1, finer: 0, coarser: 0 };
    const ULTRA: Choice = Choice { finest: 0, finer: 1, coarser: 0 };

    #[test]
    fn the_game_s_own_level_is_drawn_as_it_came() {
        let (doll, mut rows, mut tracker) = (Doll::new(), Vec::new(), Tracker::default());
        let draws = [game(&doll, &mut rows, 0, 5.0), game(&doll, &mut rows, 2, 5.0)];
        let before = rows.len();
        let (made, begun) = relevel(&doll, &mut rows, &draws, HIGH, false, &mut tracker, 0.25);
        assert_eq!((made.as_slice(), begun.begun, rows.len()), (&draws[..], 0, before));
        // Marked: the body's mesh has two levels, the head's only one.
        let (made, _) = relevel(&doll, &mut rows, &draws, HIGH, true, &mut tracker, 0.25);
        assert_eq!(made.iter().map(|draw| draw.mark).collect::<Vec<_>>(), [1.0, 0.0]);
    }

    #[test]
    fn a_coarser_level_is_posed_by_the_bones_the_game_sent() {
        let (doll, mut rows, mut tracker) = (Doll::new(), Vec::new(), Tracker::default());
        // Two bodies, their draws in turn.
        let draws = [game(&doll, &mut rows, 0, 5.0), game(&doll, &mut rows, 0, 40.0), game(&doll, &mut rows, 2, 5.0), game(&doll, &mut rows, 2, 40.0)];
        let (made, _) = relevel(&doll, &mut rows, &draws, LOW, false, &mut tracker, 0.25);
        // Of each body: its head as it came, and the coarse body in place
        // of the full one, on that body's own bones 0 and 1.
        assert_eq!(made.iter().map(|draw| draw.batch).collect::<Vec<_>>(), [2, 1, 2, 1]);
        assert_eq!(made[0], draws[2]);
        assert_eq!(bent_by(&rows, &made[1], 2), [(0, 5.0), (1, 5.0)]);
        assert_eq!(bent_by(&rows, &made[3], 2), [(0, 40.0), (1, 40.0)]);
        assert!(made.iter().all(|draw| draw.seen && draw.fade == 0.0));
    }

    #[test]
    fn a_finer_level_s_extra_bones_go_with_their_parents() {
        let (doll, mut rows, mut tracker) = (Doll::new(), Vec::new(), Tracker::default());
        let draws = [game(&doll, &mut rows, 1, 5.0), game(&doll, &mut rows, 2, 5.0)];
        let (made, account) = relevel(&doll, &mut rows, &draws, ULTRA, false, &mut tracker, 0.25);
        assert_eq!(account, Account { begun: 0, bodies: 1, posed: 1, stood_in: 1, kept: 0 });
        assert_eq!(made.iter().map(|draw| draw.batch).collect::<Vec<_>>(), [2, 0]);
        // Bones 0 and 1 from the coarse body's draw, 2 from the head's, and
        // 3, which nobody sent, stands in its parent's place.
        assert_eq!(bent_by(&rows, &made[1], 4), [(0, 5.0), (1, 5.0), (2, 5.0), (1, 5.0)]);
    }

    #[test]
    fn a_change_of_the_game_s_takes_a_while_with_both_levels_posed() {
        fn frame(tracker: &mut Tracker, batch: u32, x: f32) -> (Vec<(u32, f32)>, u32) {
            let (doll, mut rows) = (Doll::new(), Vec::new());
            let draws = [game(&doll, &mut rows, batch, x), game(&doll, &mut rows, 2, x)];
            let (made, begun) = relevel(&doll, &mut rows, &draws, HIGH, false, tracker, 0.25);
            (made.iter().map(|draw| (draw.batch, draw.fade)).collect(), begun.begun)
        }
        let tracker = &mut Tracker::default();
        assert_eq!(frame(tracker, 0, 5.0), (vec![(0, 0.0), (2, 0.0)], 0));
        // The game swaps to the coarse body, as the body walks on: the
        // coarse one comes in, the full one, which the game no longer
        // sends bones for, goes out on the coarse one's.
        assert_eq!(frame(tracker, 1, 5.5), (vec![(1, 0.25), (2, 0.0), (0, -0.25)], 1));
        assert!(tracker.fading());
        assert_eq!(frame(tracker, 1, 6.0), (vec![(1, 0.5), (2, 0.0), (0, -0.5)], 0));
        assert_eq!(frame(tracker, 1, 6.5).0, [(1, 0.75), (2, 0.0), (0, -0.75)]);
        assert_eq!(frame(tracker, 1, 7.0).0, [(1, 0.0), (2, 0.0)]);
        assert!(!tracker.fading());
        // Another body, far off, is nobody's change.
        assert_eq!(frame(tracker, 0, 90.0), (vec![(0, 0.0), (2, 0.0)], 0));
    }

    #[test]
    fn what_cannot_be_posed_stays_as_the_game_drew_it() {
        let (doll, mut rows, mut tracker) = (Doll::new(), Vec::new(), Tracker::default());
        // Mesh 2's full level hangs on no bone, and its coarse one on a
        // bone that isn't in the skeleton: the game's draw of the coarse
        // one is passed through, and nothing finer can stand in for it.
        let coarse = PosedDraw { batch: 3, first_row: 0, prev_first_row: 0, seen: true, cast: true, fade: 0.0, mark: 0.0, light: [[0.0; 4]; 3], paint: [0.0; 4], glow: [[0.0; 4]; 2] };
        rows.extend(bone(9, 5.0));
        let draws = [coarse, game(&doll, &mut rows, 1, 5.0)];
        let (made, _) = relevel(&doll, &mut rows, &draws, ULTRA, false, &mut tracker, 0.25);
        assert_eq!(made.iter().map(|draw| draw.batch).collect::<Vec<_>>(), [3, 0]);
        assert_eq!(made[0], coarse);
        // A draw only the shadows wanted keeps casting, whatever is drawn
        // for the camera in its place.
        let mut rows = Vec::new();
        let shadow = PosedDraw { seen: false, cast: true, ..game(&doll, &mut rows, 1, 5.0) };
        let draws = [game(&doll, &mut rows, 0, 5.0), shadow];
        let (made, _) = relevel(&doll, &mut rows, &draws, HIGH, false, &mut tracker, 0.25);
        assert_eq!(made, draws);
        let (made, _) = relevel(&doll, &mut rows, &draws, LOW, false, &mut Tracker::default(), 0.25);
        assert_eq!(made, [PosedDraw { seen: true, ..shadow }], "the coarse level's bones came with its shadow");
    }
}
