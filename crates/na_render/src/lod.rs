//! Levels of detail: which of a model's batches stand for which.
//!
//! A WMB lists its batches by level. `LOD0` is the model in full; `LOD1` to
//! `LOD3` are coarser stand-ins for the same meshes (not always for all of
//! them, and a model may skip a level). The game picks a level by distance,
//! for a whole prop or for each piece of a world tile, and swaps from one
//! frame to the next. [`Levels`] is what it takes to pick another: which mesh
//! and level each batch draws, and so which batches draw the same mesh at
//! some other level.

/// How the level drawn is chosen from the one the game chose.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Choice {
    /// The most detailed level drawn: 0 for a model's best. A mesh that has
    /// nothing so coarse is drawn at its coarsest.
    pub finest: u8,
    /// How many levels more detailed than the game's choice, where the mesh
    /// has them: each level is then drawn as far out as the game draws the
    /// next one.
    pub finer: u8,
    /// How many levels less detailed than the game's choice, where the mesh
    /// has them: each level is then drawn only as near as the game draws
    /// the one before it.
    pub coarser: u8,
}

/// Which mesh and level each batch of a model draws.
#[derive(Clone, Default, Debug)]
pub struct Levels {
    /// By batch. `None`: a batch that has no level (a `SHADOW` proxy).
    of: Vec<Option<(u32, u8)>>,
    /// (mesh, level, batch), sorted: the batches that may stand in for
    /// another level's.
    stand_ins: Vec<(u32, u8, u32)>,
    many: bool,
}

impl Levels {
    /// `batches`: for each batch, in the model's own numbering, the mesh it
    /// draws and at which level (`None`: it has none), and whether it may be
    /// drawn in place of another level's (a helper the game never shows may
    /// not).
    pub fn new(batches: Vec<(Option<(u32, u8)>, bool)>) -> Levels {
        let mut stand_ins: Vec<(u32, u8, u32)> = batches
            .iter()
            .enumerate()
            .filter_map(|(batch, &(drawn, may))| drawn.filter(|_| may).map(|(mesh, level)| (mesh, level, batch as u32)))
            .collect();
        stand_ins.sort_unstable();
        let mut levels: Vec<u8> = batches.iter().filter_map(|(drawn, _)| drawn.map(|(_, level)| level)).collect();
        levels.sort_unstable();
        levels.dedup();
        Levels { of: batches.into_iter().map(|(drawn, _)| drawn).collect(), stand_ins, many: levels.len() > 1 }
    }

    /// How many batches the model has.
    pub fn len(&self) -> usize {
        self.of.len()
    }

    pub fn is_empty(&self) -> bool {
        self.of.is_empty()
    }

    /// Whether the model has more than one level: whether there is anything
    /// to choose.
    pub fn many(&self) -> bool {
        self.many
    }

    /// The levels the model has, a bit each (bit 0 for LOD0), and bit 7 if
    /// a batch has none.
    pub fn mask(&self) -> u8 {
        self.of.iter().fold(0, |mask, drawn| mask | drawn.map_or(0x80, |(_, level)| 1 << level.min(6)))
    }

    /// The mesh `batch` draws, and at which level.
    pub fn of(&self, batch: u32) -> Option<(u32, u8)> {
        self.of.get(batch as usize).copied().flatten()
    }

    /// The batches that draw `mesh` at `level`, ascending.
    pub fn at(&self, mesh: u32, level: u8) -> impl Iterator<Item = u32> + '_ {
        let from = self.stand_ins.partition_point(|&(m, l, _)| (m, l) < (mesh, level));
        self.stand_ins[from..].iter().take_while(move |&&(m, l, _)| (m, l) == (mesh, level)).map(|&(_, _, batch)| batch)
    }

    /// The levels `mesh` can be drawn at, ascending (each once per batch).
    fn levels(&self, mesh: u32) -> impl Iterator<Item = u8> + Clone + '_ {
        let from = self.stand_ins.partition_point(|&(m, _, _)| m < mesh);
        self.stand_ins[from..].iter().take_while(move |&&(m, _, _)| m == mesh).map(|&(_, level, _)| level)
    }

    /// Whether `mesh` can be drawn at more than one level.
    pub fn several(&self, mesh: u32) -> bool {
        let mut levels = self.levels(mesh);
        levels.next().is_some_and(|first| levels.any(|level| level != first))
    }

    /// The level to draw `mesh` at where the game draws it at `level`.
    fn wanted(&self, mesh: u32, level: u8, choice: Choice) -> u8 {
        let levels = self.levels(mesh);
        let mut wanted = level;
        for _ in 0..choice.finer {
            match levels.clone().filter(|l| *l < wanted).max() {
                Some(finer) => wanted = finer,
                None => break,
            }
        }
        for _ in 0..choice.coarser {
            match levels.clone().filter(|l| *l > wanted).min() {
                Some(coarser) => wanted = coarser,
                None => break,
            }
        }
        if wanted < choice.finest {
            let coarse_enough = levels.clone().filter(|l| *l >= choice.finest).min();
            wanted = coarse_enough.or(levels.max()).map_or(wanted, |l| l.max(wanted));
        }
        wanted
    }

    /// What to draw in place of `batches` (what the game drew) under
    /// `choice`: each mesh's batches at the level chosen for it, and every
    /// batch without a level as it is. Ascending, each once.
    pub fn choose(&self, batches: &[u32], choice: Choice) -> Vec<u32> {
        if !self.many || choice == Choice::default() {
            return batches.to_vec();
        }
        let mut chosen = Vec::with_capacity(batches.len());
        for &batch in batches {
            match self.of(batch) {
                Some((mesh, level)) => match self.wanted(mesh, level, choice) {
                    wanted if wanted == level => chosen.push(batch),
                    wanted => chosen.extend(self.at(mesh, wanted)),
                },
                None => chosen.push(batch),
            }
        }
        chosen.sort_unstable();
        chosen.dedup();
        chosen
    }

    /// Every batch of `level`, or of the model's coarsest level if it has
    /// none so coarse: the model whole, at one level. Ascending.
    pub fn whole(&self, level: u8) -> Vec<u32> {
        let coarsest = self.of.iter().flatten().map(|(_, level)| *level).max().unwrap_or(0);
        let level = level.min(coarsest);
        (0..self.of.len() as u32).filter(|batch| self.of(*batch).is_some_and(|(_, of)| of == level)).collect()
    }

    /// Every batch with a level, each mesh at one: the level `wanted` (sorted
    /// by mesh) has for it, else `base`; where the mesh has no such level,
    /// the nearest coarser, else the nearest finer. The model whole, each
    /// piece as the camera last drew it. Ascending.
    pub fn per_mesh(&self, wanted: &[(u32, u8)], base: u8) -> Vec<u32> {
        let mut has: std::collections::HashMap<u32, u8> = Default::default();
        for (mesh, level) in self.of.iter().flatten() {
            *has.entry(*mesh).or_default() |= 1 << level.min(&7);
        }
        let chosen = |mesh: u32| -> u8 {
            let want = wanted.binary_search_by_key(&mesh, |(m, _)| *m).map_or(base, |at| wanted[at].1).min(7);
            let mask = has.get(&mesh).copied().unwrap_or(0);
            (want..8).find(|level| mask & (1 << level) != 0).or_else(|| (0..want).rev().find(|level| mask & (1 << level) != 0)).unwrap_or(want)
        };
        let mut levels: std::collections::HashMap<u32, u8> = Default::default();
        (0..self.of.len() as u32)
            .filter(|&batch| self.of(batch).is_some_and(|(mesh, level)| *levels.entry(mesh).or_insert_with(|| chosen(mesh)) == level))
            .collect()
    }

    /// The level each mesh among `batches` is drawn at, sorted by mesh. (A
    /// mesh drawn at two levels at once counts at the finer.)
    pub fn drawn(&self, batches: &[u32]) -> Vec<(u32, u8)> {
        let mut drawn: Vec<(u32, u8)> = batches.iter().filter_map(|&batch| self.of(batch)).collect();
        drawn.sort_unstable();
        drawn.dedup_by_key(|(mesh, _)| *mesh);
        drawn
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOW: Choice = Choice { finest: 2, finer: 0, coarser: 0 };
    const MEDIUM: Choice = Choice { finest: 1, finer: 0, coarser: 0 };
    const HIGH: Choice = Choice { finest: 0, finer: 0, coarser: 0 };
    const ULTRA: Choice = Choice { finest: 0, finer: 1, coarser: 0 };

    /// A tree: a trunk (mesh 0) and leaves (mesh 1, two batches in full) at
    /// three levels, then a shadow proxy.
    ///
    /// batch: 0 trunk L0, 1 leaves L0, 2 leaves L0, 3 trunk L1, 4 leaves L1,
    /// 5 trunk L2, 6 leaves L2, 7 proxy.
    fn tree() -> Levels {
        let level = |mesh, level| (Some((mesh, level)), true);
        Levels::new(vec![level(0, 0), level(1, 0), level(1, 0), level(0, 1), level(1, 1), level(0, 2), level(1, 2), (None, true)])
    }

    #[test]
    fn each_mesh_is_taken_at_its_own_level() {
        let tree = tree();
        assert_eq!(tree.per_mesh(&[], 0), [0, 1, 2], "all at the base level");
        assert_eq!(tree.per_mesh(&[(1, 2)], 0), [0, 6], "the leaves where the camera had them");
        assert_eq!(tree.per_mesh(&[(0, 5)], 1), [4, 5], "nothing so coarse: the coarsest there is");
        assert_eq!(tree.per_mesh(&[], u8::MAX), [5, 6], "no level known: the coarsest");
    }

    #[test]
    fn the_game_s_own_choice_is_kept_at_high() {
        let tree = tree();
        assert!(tree.many());
        for drawn in [vec![0, 1, 2], vec![3, 4], vec![5, 6, 7]] {
            assert_eq!(tree.choose(&drawn, HIGH), drawn);
        }
    }

    #[test]
    fn low_and_medium_draw_nothing_finer_than_their_level() {
        let tree = tree();
        assert_eq!(tree.choose(&[0, 1, 2], LOW), [5, 6]);
        assert_eq!(tree.choose(&[3, 4], LOW), [5, 6]);
        assert_eq!(tree.choose(&[5, 6], LOW), [5, 6]);
        assert_eq!(tree.choose(&[0, 1, 2], MEDIUM), [3, 4]);
        assert_eq!(tree.choose(&[3, 4], MEDIUM), [3, 4]);
        assert_eq!(tree.choose(&[5, 6], MEDIUM), [5, 6], "the game's distances still hold");
    }

    #[test]
    fn ultra_draws_each_level_as_far_as_the_game_draws_the_next() {
        let tree = tree();
        assert_eq!(tree.choose(&[0, 1, 2], ULTRA), [0, 1, 2]);
        assert_eq!(tree.choose(&[3, 4], ULTRA), [0, 1, 2]);
        assert_eq!(tree.choose(&[5, 6], ULTRA), [3, 4]);
    }

    #[test]
    fn coarser_and_finer_step_from_the_game_s_choice() {
        let tree = tree();
        let coarser = Choice { coarser: 1, ..Choice::default() };
        assert_eq!(tree.choose(&[0, 1, 2], coarser), [3, 4]);
        assert_eq!(tree.choose(&[3, 4], coarser), [5, 6]);
        assert_eq!(tree.choose(&[5, 6], coarser), [5, 6], "nothing coarser: the coarsest");
        let two_finer = Choice { finer: 2, ..Choice::default() };
        assert_eq!(tree.choose(&[5, 6], two_finer), [0, 1, 2]);
        assert_eq!(tree.choose(&[3, 4], two_finer), [0, 1, 2], "nothing finer: the finest");
    }

    #[test]
    fn what_has_no_level_is_drawn_as_it_is() {
        let tree = tree();
        assert_eq!(tree.choose(&[0, 7], LOW), [5, 7], "a shadow proxy stays");
        assert_eq!((tree.whole(0), tree.whole(1), tree.whole(9)), (vec![0, 1, 2], vec![3, 4], vec![5, 6]));
        // Only part of the model drawn: only that part is stood in for.
        assert_eq!(tree.choose(&[1], LOW), [6]);
    }

    #[test]
    fn each_mesh_goes_by_the_levels_it_has() {
        let level = |mesh, level| (Some((mesh, level)), true);
        // A tile: mesh 0 at levels 0 and 1, mesh 1 only in full, mesh 2 at
        // levels 0 and 3, mesh 3 at 0 with a helper nobody is shown at 1.
        let tile = Levels::new(vec![level(0, 0), level(1, 0), level(2, 0), level(3, 0), level(0, 1), level(2, 3), (Some((3, 1)), false)]);
        assert_eq!(tile.choose(&[0, 1, 2, 3], LOW), [1, 3, 4, 5], "its coarsest where it has nothing as coarse as asked");
        assert_eq!(tile.choose(&[0, 1, 2, 3], MEDIUM), [1, 3, 4, 5], "a level skipped: the next coarser");
        assert_eq!(tile.choose(&[1, 3, 4, 5], ULTRA), [0, 1, 2, 3], "a level skipped: the next finer");
        assert_eq!(tile.drawn(&[1, 3, 4, 5]), [(0, 1), (1, 0), (2, 3), (3, 0)]);
        assert_eq!(tile.at(0, 1).collect::<Vec<_>>(), [4]);
        assert_eq!(tile.at(3, 1).count(), 0);
        assert!(tile.several(0) && tile.several(2));
        assert!(!tile.several(1) && !tile.several(3) && !tile.several(9), "one level, one that can be shown, none");
    }

    #[test]
    fn a_model_of_one_level_has_nothing_to_choose() {
        let plain = Levels::new(vec![(Some((0, 0)), true), (Some((1, 0)), true), (None, true)]);
        assert!(!plain.many());
        assert_eq!(plain.choose(&[0, 1, 2], LOW), [0, 1, 2]);
    }
}
