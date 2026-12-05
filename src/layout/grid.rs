//! The workspace grid: workspaces at fixed coordinates on an unbounded grid.
//!
//! Only workspaces with windows are stored, plus the current one (which may be empty).
//! Every other coordinate is an empty workspace that doesn't exist yet: one is made
//! when you go there or a window is put there, and dropped again once it's empty and
//! you've left. Workspaces never move on their own (only [`Grid::swap`] moves one), so
//! a gap stays a gap.
//!
//! You can go to any workspace with windows, and to the *border*: the empty
//! coordinates next to one (left, right, above or below, not diagonally). A move
//! steps to the next such coordinate in its direction, skipping wider gaps, so you
//! can't wander off into empty space.

use std::collections::BTreeMap;

use crate::input::binds::Dir;

/// A grid position: (x, y), x to the right and y down.
pub type Coord = (i32, i32);

const DIRS: [Dir; 4] = [Dir::Left, Dir::Right, Dir::Up, Dir::Down];

/// The coordinate next to `c` in `dir`.
pub fn step(c: Coord, dir: Dir) -> Coord {
    match dir {
        Dir::Left => (c.0 - 1, c.1),
        Dir::Right => (c.0 + 1, c.1),
        Dir::Up => (c.0, c.1 - 1),
        Dir::Down => (c.0, c.1 + 1),
    }
}

pub struct Grid<W> {
    /// Keyed (y, x), so iterating goes row by row, left to right.
    cells: BTreeMap<(i32, i32), W>,
    current: Coord,
}

fn key(c: Coord) -> (i32, i32) {
    (c.1, c.0)
}

fn coord(k: (i32, i32)) -> Coord {
    (k.1, k.0)
}

impl<W> Grid<W> {
    /// A grid with one (empty) workspace at (0, 0), current.
    pub fn new(ws: W) -> Self {
        Self { cells: BTreeMap::from([(key((0, 0)), ws)]), current: (0, 0) }
    }

    pub fn current(&self) -> Coord {
        self.current
    }

    pub fn current_ws(&self) -> &W {
        self.cells.get(&key(self.current)).expect("the current workspace always exists")
    }

    pub fn get(&self, c: Coord) -> Option<&W> {
        self.cells.get(&key(c))
    }

    pub fn get_mut(&mut self, c: Coord) -> Option<&mut W> {
        self.cells.get_mut(&key(c))
    }

    /// Every stored workspace (the ones with windows, the current one, and any that
    /// emptied but haven't been pruned yet), row by row.
    pub fn iter(&self) -> impl Iterator<Item = (Coord, &W)> {
        self.cells.iter().map(|(k, w)| (coord(*k), w))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (Coord, &mut W)> {
        self.cells.iter_mut().map(|(k, w)| (coord(*k), w))
    }

    pub fn find(&self, pred: impl Fn(&W) -> bool) -> Option<Coord> {
        self.iter().find(|(_, w)| pred(w)).map(|(c, _)| c)
    }

    fn occupied_at(&self, c: Coord, occupied: &impl Fn(&W) -> bool) -> bool {
        self.get(c).is_some_and(occupied)
    }

    /// An empty coordinate next to a workspace with windows.
    pub fn is_border(&self, c: Coord, occupied: impl Fn(&W) -> bool) -> bool {
        !self.occupied_at(c, &occupied) && DIRS.iter().any(|&d| self.occupied_at(step(c, d), &occupied))
    }

    /// Whether a move may land on `c`: it has windows, or it's on the border.
    pub fn reachable(&self, c: Coord, occupied: impl Fn(&W) -> bool) -> bool {
        self.occupied_at(c, &occupied) || self.is_border(c, &occupied)
    }

    /// Whether `c` is shown in the overview and minimap: reachable, or current.
    pub fn visible(&self, c: Coord, occupied: impl Fn(&W) -> bool) -> bool {
        c == self.current || self.reachable(c, occupied)
    }

    /// The border coordinates, row by row.
    pub fn border(&self, occupied: impl Fn(&W) -> bool) -> Vec<Coord> {
        let mut out: Vec<Coord> = self
            .iter()
            .filter(|(_, w)| occupied(w))
            .flat_map(|(c, _)| DIRS.map(|d| step(c, d)))
            .filter(|&c| !self.occupied_at(c, &occupied))
            .collect();
        out.sort_by_key(|&c| key(c));
        out.dedup();
        out
    }

    /// What the overview shows, row by row: every visible coordinate, with its
    /// workspace if one exists there. With `border` false, only stored workspaces
    /// (the normal view draws nothing for the rest).
    pub fn tiles(&self, occupied: impl Fn(&W) -> bool, border: bool) -> Vec<(Coord, Option<&W>)> {
        let mut out: Vec<(Coord, Option<&W>)> =
            self.iter().filter(|(c, _)| self.visible(*c, &occupied)).map(|(c, w)| (c, Some(w))).collect();
        if border {
            out.extend(self.border(&occupied).into_iter().filter(|&c| self.get(c).is_none()).map(|c| (c, None)));
            out.sort_by_key(|(c, _)| key(*c));
        }
        out
    }

    /// The first coordinate after `from` in `dir` that `ok` accepts, looking no further
    /// than one past the workspaces with windows (and the current one).
    pub fn step_to(
        &self,
        from: Coord,
        dir: Dir,
        occupied: impl Fn(&W) -> bool,
        ok: impl Fn(Coord) -> bool,
    ) -> Option<Coord> {
        let mut lo = self.current;
        let mut hi = self.current;
        for (c, _) in self.iter().filter(|(_, w)| occupied(w)) {
            lo = (lo.0.min(c.0), lo.1.min(c.1));
            hi = (hi.0.max(c.0), hi.1.max(c.1));
        }
        let inside = |c: Coord| c.0 >= lo.0 - 1 && c.0 <= hi.0 + 1 && c.1 >= lo.1 - 1 && c.1 <= hi.1 + 1;
        let mut c = step(from, dir);
        while inside(c) {
            if ok(c) {
                return Some(c);
            }
            c = step(c, dir);
        }
        None
    }

    /// Where a move in `dir` from the current workspace lands, if anywhere.
    pub fn target(&self, dir: Dir, occupied: impl Fn(&W) -> bool) -> Option<Coord> {
        self.step_to(self.current, dir, &occupied, |c| self.reachable(c, &occupied))
    }

    /// Make the workspace at `c` exist (with `make` if there's none), without
    /// switching to it.
    pub fn open(&mut self, c: Coord, make: impl FnOnce() -> W) -> &W {
        self.cells.entry(key(c)).or_insert_with(make)
    }

    /// Make `c` current, creating its workspace with `make` if there's none.
    pub fn switch_to(&mut self, c: Coord, make: impl FnOnce() -> W) {
        self.open(c, make);
        self.current = c;
    }

    /// Drop every empty workspace except the current one. Nothing else moves.
    pub fn prune(&mut self, occupied: impl Fn(&W) -> bool) -> Vec<W> {
        let current = key(self.current);
        let gone: Vec<_> = self.cells.iter().filter(|(k, w)| **k != current && !occupied(w)).map(|(k, _)| *k).collect();
        gone.into_iter().filter_map(|k| self.cells.remove(&k)).collect()
    }

    /// Move the current workspace one step in `dir`, swapping places with the
    /// workspace there (if any); it stays current. Only a workspace with windows can
    /// move. Returns whether it moved.
    pub fn swap(&mut self, dir: Dir, occupied: impl Fn(&W) -> bool) -> bool {
        if !self.occupied_at(self.current, &occupied) {
            return false;
        }
        let to = step(self.current, dir);
        let moving = self.cells.remove(&key(self.current)).expect("the current workspace always exists");
        if let Some(other) = self.cells.remove(&key(to)) {
            self.cells.insert(key(self.current), other);
        }
        self.cells.insert(key(to), moving);
        self.current = to;
        true
    }

    /// The `n`th (1-based) workspace with windows in the current row, left to right.
    pub fn nth_in_row(&self, n: usize, occupied: impl Fn(&W) -> bool) -> Option<Coord> {
        let row = self.current.1;
        self.iter().filter(|(c, w)| c.1 == row && occupied(w)).nth(n.checked_sub(1)?).map(|(c, _)| c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    struct Ws {
        id: u32,
        apps: u32,
    }

    fn occ(w: &Ws) -> bool {
        w.apps > 0
    }

    /// A grid plus a workspace factory, like the compositor uses it.
    struct World {
        g: Grid<Ws>,
        next: u32,
    }

    impl World {
        fn new() -> Self {
            Self { g: Grid::new(Ws { id: 0, apps: 0 }), next: 0 }
        }

        fn make(next: &mut u32) -> Ws {
            *next += 1;
            Ws { id: *next, apps: 0 }
        }

        fn go(&mut self, dir: Dir) -> bool {
            self.g.prune(occ);
            match self.g.target(dir, occ) {
                Some(c) => {
                    let next = &mut self.next;
                    self.g.switch_to(c, || Self::make(next));
                    true
                }
                None => false,
            }
        }

        fn open_app(&mut self) {
            let c = self.g.current();
            self.g.get_mut(c).unwrap().apps += 1;
        }

        fn close_app(&mut self, c: Coord) {
            self.g.get_mut(c).unwrap().apps -= 1;
        }

        /// Move one app from the current workspace in `dir`, following it.
        fn move_app(&mut self, dir: Dir) -> bool {
            self.g.prune(occ);
            let Some(to) = self.g.target(dir, occ) else { return false };
            let from = self.g.current();
            let next = &mut self.next;
            self.g.open(to, || Self::make(next));
            self.g.get_mut(to).unwrap().apps += 1;
            self.g.get_mut(from).unwrap().apps -= 1;
            self.g.switch_to(to, || unreachable!());
            self.g.prune(occ);
            true
        }

        fn stored(&self) -> Vec<Coord> {
            self.g.iter().map(|(c, _)| c).collect()
        }

        fn horizontal_border(&self) -> Vec<Coord> {
            let row = self.g.current().1;
            self.g.border(occ).into_iter().filter(|c| c.1 == row).collect()
        }
    }

    use Dir::*;

    #[test]
    fn startup_cannot_move() {
        let mut w = World::new();
        for d in DIRS {
            assert!(!w.go(d));
        }
        assert_eq!(w.stored(), vec![(0, 0)]);
    }

    #[test]
    fn border_is_the_four_neighbours() {
        let mut w = World::new();
        w.open_app();
        assert_eq!(w.g.border(occ), vec![(0, -1), (-1, 0), (1, 0), (0, 1)]);
        assert!(!w.g.is_border((1, 1), occ), "no diagonals");
    }

    #[test]
    fn moves_stop_at_the_border() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Right));
        assert_eq!(w.g.current(), (1, 0));
        assert!(!w.go(Right), "past the border");
        assert!(!w.go(Up), "diagonal from the app");
        assert!(!w.go(Down));
        assert!(w.go(Left));
        assert_eq!(w.g.current(), (0, 0));
        w.g.prune(occ);
        assert_eq!(w.stored(), vec![(0, 0)], "the empty one is dropped once left");
    }

    #[test]
    fn moving_the_only_app_keeps_one_empty_each_side() {
        // The reported bug: an app at (0,0), moved to (1,0), left 2 or 3 empties.
        let mut w = World::new();
        w.open_app();
        assert!(w.move_app(Right));
        assert_eq!(w.g.current(), (1, 0));
        assert_eq!(w.stored(), vec![(1, 0)]);
        assert_eq!(w.horizontal_border(), vec![(0, 0), (2, 0)]);
        assert!(w.move_app(Right));
        assert_eq!(w.horizontal_border(), vec![(1, 0), (3, 0)]);
    }

    #[test]
    fn gaps_stay_and_are_landed_on() {
        let mut w = World::new();
        w.open_app();
        w.go(Right);
        w.open_app();
        w.go(Right);
        w.open_app();
        // Close the middle one while elsewhere: nothing moves.
        w.close_app((1, 0));
        assert!(w.go(Left));
        assert_eq!(w.g.current(), (1, 0), "lands on the gap");
        assert!(w.go(Left));
        assert_eq!(w.g.current(), (0, 0));
        w.g.prune(occ);
        assert_eq!(w.stored(), vec![(0, 0), (2, 0)]);
    }

    #[test]
    fn wide_gaps_are_skipped() {
        let mut w = World::new();
        w.open_app();
        for _ in 0..4 {
            w.go(Right);
            w.open_app();
        }
        for x in 1..=3 {
            w.close_app((x, 0));
        }
        w.go(Left);
        assert_eq!(w.g.current(), (3, 0));
        // (2, 0) touches nothing with windows; the next stop is (1, 0).
        assert!(w.go(Left));
        assert_eq!(w.g.current(), (1, 0));
        assert!(w.go(Left));
        assert_eq!(w.g.current(), (0, 0));
    }

    #[test]
    fn vertical_moves_work_the_same() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Down));
        w.open_app();
        assert!(w.go(Down));
        assert_eq!(w.g.current(), (0, 2));
        assert!(!w.go(Down));
        assert!(w.go(Up));
        assert!(w.go(Right));
        assert_eq!(w.g.current(), (1, 1));
        assert!(w.go(Up), "(1, 0) is next to (0, 0)");
        assert_eq!(w.g.current(), (1, 0));
    }

    #[test]
    fn tiles_include_the_border_once() {
        let mut w = World::new();
        w.open_app();
        w.go(Right);
        w.open_app();
        let tiles: Vec<Coord> = w.g.tiles(occ, true).into_iter().map(|(c, _)| c).collect();
        assert_eq!(tiles, vec![(0, -1), (1, -1), (-1, 0), (0, 0), (1, 0), (2, 0), (0, 1), (1, 1)]);
        let stored: Vec<Coord> = w.g.tiles(occ, false).into_iter().map(|(c, _)| c).collect();
        assert_eq!(stored, vec![(0, 0), (1, 0)]);
    }

    #[test]
    fn empty_current_is_visible_but_stale_empties_are_not() {
        let mut w = World::new();
        w.open_app();
        w.go(Right);
        w.go(Left);
        // Not pruned yet, (1, 0) is stored but empty. With no windows anywhere it's on
        // no border, so it isn't shown.
        w.close_app((0, 0));
        let tiles: Vec<Coord> = w.g.tiles(occ, true).into_iter().map(|(c, _)| c).collect();
        assert_eq!(tiles, vec![(0, 0)], "only the current one is left to show");
    }

    #[test]
    fn swap_moves_the_current_workspace() {
        let mut w = World::new();
        w.open_app();
        w.go(Right);
        w.open_app();
        let a = w.g.get((0, 0)).unwrap().id;
        let b = w.g.get((1, 0)).unwrap().id;
        assert!(w.g.swap(Left, occ));
        assert_eq!(w.g.current(), (0, 0));
        assert_eq!(w.g.get((0, 0)).unwrap().id, b);
        assert_eq!(w.g.get((1, 0)).unwrap().id, a);
        // Into empty space: it just moves.
        assert!(w.g.swap(Up, occ));
        assert_eq!(w.g.current(), (0, -1));
        assert_eq!(w.g.get((0, -1)).unwrap().id, b);
        assert!(w.g.get((0, 0)).is_none());
    }

    #[test]
    fn empty_workspaces_cannot_be_swapped() {
        let mut w = World::new();
        assert!(!w.g.swap(Right, occ));
        w.open_app();
        w.go(Right);
        assert!(!w.g.swap(Left, occ));
    }

    #[test]
    fn nth_in_row_counts_workspaces_with_windows() {
        let mut w = World::new();
        assert_eq!(w.g.nth_in_row(1, occ), None);
        assert_eq!(w.g.nth_in_row(0, occ), None);
        w.open_app();
        w.go(Right);
        w.go(Right);
        // (2, 0) isn't reachable from the empty (1, 0).
        assert_eq!(w.g.current(), (1, 0));
        w.open_app();
        w.go(Right);
        w.open_app();
        assert_eq!(w.g.nth_in_row(1, occ), Some((0, 0)));
        assert_eq!(w.g.nth_in_row(3, occ), Some((2, 0)));
        assert_eq!(w.g.nth_in_row(4, occ), None);
    }

    #[test]
    fn random_walks_keep_invariants() {
        // A tiny deterministic PRNG, so failures reproduce.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rand = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _ in 0..200 {
            let mut w = World::new();
            for _ in 0..60 {
                let d = DIRS[rand(4) as usize];
                match rand(5) {
                    0 => w.open_app(),
                    1 => {
                        let full: Vec<Coord> = w.g.iter().filter(|(_, ws)| occ(ws)).map(|(c, _)| c).collect();
                        if !full.is_empty() {
                            w.close_app(full[rand(full.len() as u64) as usize]);
                        }
                    }
                    2 => {
                        if occ(w.g.current_ws()) {
                            w.move_app(d);
                        }
                    }
                    _ => {
                        let before = w.g.current();
                        if w.go(d) {
                            let to = w.g.current();
                            assert_ne!(before, to);
                            assert!(w.g.reachable(to, occ), "landed off the border at {to:?}");
                        }
                    }
                }
                w.g.prune(occ);
                for (c, ws) in w.g.iter() {
                    assert!(occ(ws) || c == w.g.current(), "stray empty workspace at {c:?}");
                }
                assert!(w.g.get(w.g.current()).is_some());
            }
        }
    }
}
