//! Workspaces in rows: navigation rules and pruning.
//!
//! - Workspaces sit in rows. Each row is a horizontal strip; rows stack vertically.
//! - A workspace is *occupied* when it has at least one window.
//! - Left/right moves to the next occupied workspace in the row, skipping empty ones.
//!   Past the last one, a new empty workspace opens at that end of the row.
//! - Up/down moves to the next row (in that direction) with an occupied workspace,
//!   landing on the workspace that row last had current (its `active`). Past the last
//!   row, a new row opens holding one empty workspace.
//! - New workspaces and rows only open from an occupied workspace, so there is never
//!   more than one empty workspace you can reach.
//! - [`Rows::prune`] drops empty workspaces (except the current one) and empty rows;
//!   the rest close up.
//!
//! [`Rows::display`] places workspaces on screen: rows top to bottom, each one shifted
//! so its active workspace is in column 0. Moving up or down always lands directly
//! above or below, and the overview shows rows centred on their remembered workspace.

use crate::input::binds::Dir;

/// A display position: (column relative to the row's active workspace, row).
pub type Coord = (i32, i32);

/// Where a workspace is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Pos {
    pub row: usize,
    pub col: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Start,
    End,
}

/// Where a move goes: an existing workspace, or a new one at the end of a row, or in a
/// new row at the top or bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    At(Pos),
    NewCol { row: usize, end: End },
    NewRow(End),
}

#[derive(Debug)]
struct Row<W> {
    items: Vec<W>,
    /// The workspace this row last had current; always a valid index.
    active: usize,
}

#[derive(Debug)]
pub struct Rows<W> {
    rows: Vec<Row<W>>,
    /// The current row; its `active` is the current workspace.
    current: usize,
}

impl<W> Rows<W> {
    /// Just `first`, in a row of its own.
    pub fn new(first: W) -> Self {
        Self { rows: vec![Row { items: vec![first], active: 0 }], current: 0 }
    }

    pub fn current(&self) -> Pos {
        Pos { row: self.current, col: self.rows[self.current].active }
    }

    pub fn current_ws(&self) -> &W {
        let p = self.current();
        &self.rows[p.row].items[p.col]
    }

    pub fn get(&self, p: Pos) -> Option<&W> {
        self.rows.get(p.row)?.items.get(p.col)
    }

    pub fn iter(&self) -> impl Iterator<Item = (Pos, &W)> {
        self.rows
            .iter()
            .enumerate()
            .flat_map(|(row, r)| r.items.iter().enumerate().map(move |(col, w)| (Pos { row, col }, w)))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (Pos, &mut W)> {
        self.rows
            .iter_mut()
            .enumerate()
            .flat_map(|(row, r)| r.items.iter_mut().enumerate().map(move |(col, w)| (Pos { row, col }, w)))
    }

    pub fn find(&self, pred: impl Fn(&W) -> bool) -> Option<Pos> {
        self.iter().find(|(_, w)| pred(w)).map(|(p, _)| p)
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Where `p` is drawn; see the module docs.
    pub fn display(&self, p: Pos) -> Coord {
        let active = self.rows.get(p.row).map_or(0, |r| r.active);
        (p.col as i32 - active as i32, p.row as i32)
    }

    /// Where a move in `dir` from the current workspace goes, if it's allowed.
    pub fn target(&self, dir: Dir, occupied: impl Fn(&W) -> bool) -> Option<Target> {
        let cur = self.current();
        let can_open = occupied(self.current_ws());
        let row = &self.rows[cur.row];
        match dir {
            Dir::Left => match (0..cur.col).rev().find(|&c| occupied(&row.items[c])) {
                Some(col) => Some(Target::At(Pos { row: cur.row, col })),
                None => can_open.then_some(Target::NewCol { row: cur.row, end: End::Start }),
            },
            Dir::Right => match (cur.col + 1..row.items.len()).find(|&c| occupied(&row.items[c])) {
                Some(col) => Some(Target::At(Pos { row: cur.row, col })),
                None => can_open.then_some(Target::NewCol { row: cur.row, end: End::End }),
            },
            Dir::Up | Dir::Down => {
                let found = if dir == Dir::Up {
                    (0..cur.row).rev().find_map(|r| self.landing(r, &occupied))
                } else {
                    (cur.row + 1..self.rows.len()).find_map(|r| self.landing(r, &occupied))
                };
                let end = if dir == Dir::Up { End::Start } else { End::End };
                match found {
                    Some(p) => Some(Target::At(p)),
                    None => can_open.then_some(Target::NewRow(end)),
                }
            }
        }
    }

    /// Where entering row `r` lands: its active workspace, or the occupied one nearest
    /// to it (left first on a tie). `None` if nothing in the row is occupied.
    fn landing(&self, r: usize, occupied: &impl Fn(&W) -> bool) -> Option<Pos> {
        let row = &self.rows[r];
        (0..row.items.len())
            .filter(|&c| occupied(&row.items[c]))
            .min_by_key(|&c| (c.abs_diff(row.active), c > row.active))
            .map(|col| Pos { row: r, col })
    }

    /// Make the target current, creating its workspace (and row) if needed.
    pub fn switch_to(&mut self, to: Target, make: impl FnOnce() -> W) -> Pos {
        match to {
            Target::At(p) => {
                self.current = p.row;
                self.rows[p.row].active = p.col;
            }
            Target::NewCol { row, end } => {
                let r = &mut self.rows[row];
                match end {
                    End::Start => {
                        r.items.insert(0, make());
                        r.active = 0;
                    }
                    End::End => {
                        r.items.push(make());
                        r.active = r.items.len() - 1;
                    }
                }
                self.current = row;
            }
            Target::NewRow(end) => {
                let r = Row { items: vec![make()], active: 0 };
                match end {
                    End::Start => {
                        self.rows.insert(0, r);
                        self.current = 0;
                    }
                    End::End => {
                        self.rows.push(r);
                        self.current = self.rows.len() - 1;
                    }
                }
            }
        }
        self.current()
    }

    /// Create the target's workspace (and row) if needed, without switching to it.
    /// Returns where it is now.
    pub fn open(&mut self, to: Target, make: impl FnOnce() -> W) -> Pos {
        match to {
            Target::At(p) => p,
            Target::NewCol { row, end } => {
                let r = &mut self.rows[row];
                match end {
                    End::Start => {
                        r.items.insert(0, make());
                        r.active += 1;
                        Pos { row, col: 0 }
                    }
                    End::End => {
                        r.items.push(make());
                        Pos { row, col: r.items.len() - 1 }
                    }
                }
            }
            Target::NewRow(end) => {
                let r = Row { items: vec![make()], active: 0 };
                match end {
                    End::Start => {
                        self.rows.insert(0, r);
                        self.current += 1;
                        Pos { row: 0, col: 0 }
                    }
                    End::End => {
                        self.rows.push(r);
                        Pos { row: self.rows.len() - 1, col: 0 }
                    }
                }
            }
        }
    }

    /// Drop empty workspaces other than the current one, then empty rows. Each row's
    /// active workspace survives, or the one that took its place does. Returns the
    /// dropped workspaces.
    pub fn prune(&mut self, occupied: impl Fn(&W) -> bool) -> Vec<W> {
        let cur = self.current();
        let mut dropped = Vec::new();
        for (r, row) in self.rows.iter_mut().enumerate() {
            let old = std::mem::take(&mut row.items);
            let old_active = row.active;
            let mut before_active = 0;
            for (c, w) in old.into_iter().enumerate() {
                let keep = (r == cur.row && c == cur.col) || occupied(&w);
                if keep {
                    if c < old_active {
                        before_active += 1;
                    }
                    row.items.push(w);
                } else {
                    dropped.push(w);
                }
            }
            row.active = before_active.min(row.items.len().saturating_sub(1));
        }
        let before_current = self.rows[..self.current].iter().filter(|r| r.items.is_empty()).count();
        self.current -= before_current;
        self.rows.retain(|r| !r.items.is_empty());
        dropped
    }

    /// From `from`, the nearest workspace in `dir` that `shown` accepts: along the row
    /// for left/right; for up/down, the next row with one, at the nearest display column.
    pub fn step(&self, from: Pos, dir: Dir, shown: impl Fn(Pos, &W) -> bool) -> Option<Pos> {
        let row = self.rows.get(from.row)?;
        let ok = |p: Pos| self.get(p).is_some_and(|w| shown(p, w));
        match dir {
            Dir::Left => (0..from.col).rev().map(|col| Pos { row: from.row, col }).find(|p| ok(*p)),
            Dir::Right => (from.col + 1..row.items.len()).map(|col| Pos { row: from.row, col }).find(|p| ok(*p)),
            Dir::Up | Dir::Down => {
                let x = self.display(from).0;
                let rows: Vec<usize> = if dir == Dir::Up {
                    (0..from.row).rev().collect()
                } else {
                    (from.row + 1..self.rows.len()).collect()
                };
                rows.into_iter().find_map(|r| {
                    (0..self.rows[r].items.len())
                        .map(|col| Pos { row: r, col })
                        .filter(|p| ok(*p))
                        .min_by_key(|p| ((self.display(*p).0 - x).abs(), self.display(*p).0 > x))
                })
            }
        }
    }

    /// The `n`th workspace (1-based) of the current row, if there is one.
    pub fn nth_in_row(&self, n: usize) -> Option<Target> {
        let row = self.current;
        (n >= 1 && n <= self.rows[row].items.len()).then(|| Target::At(Pos { row, col: n - 1 }))
    }

    /// Reorder: swap the current workspace with its neighbour in the row (left/right),
    /// or the current row with the row above or below (up/down). The current workspace
    /// stays current. Returns whether anything moved.
    pub fn move_current(&mut self, dir: Dir) -> bool {
        let cur = self.current();
        match dir {
            Dir::Left | Dir::Right => {
                let row = &mut self.rows[cur.row];
                let to = if dir == Dir::Left { cur.col.checked_sub(1) } else { Some(cur.col + 1) };
                let Some(to) = to.filter(|&c| c < row.items.len()) else { return false };
                row.items.swap(cur.col, to);
                row.active = to;
            }
            Dir::Up | Dir::Down => {
                let to = if dir == Dir::Up { cur.row.checked_sub(1) } else { Some(cur.row + 1) };
                let Some(to) = to.filter(|&r| r < self.rows.len()) else { return false };
                self.rows.swap(cur.row, to);
                self.current = to;
            }
        }
        true
    }

    /// Display positions where a new workspace could be dropped: both ends of every row,
    /// and a new row above and below.
    pub fn slots(&self) -> Vec<(Target, Coord)> {
        let mut out =
            vec![(Target::NewRow(End::Start), (0, -1)), (Target::NewRow(End::End), (0, self.rows.len() as i32))];
        for (r, row) in self.rows.iter().enumerate() {
            let a = row.active as i32;
            out.push((Target::NewCol { row: r, end: End::Start }, (-a - 1, r as i32)));
            out.push((Target::NewCol { row: r, end: End::End }, (row.items.len() as i32 - a, r as i32)));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test workspace: (name, occupied).
    type Ws = (u32, bool);

    struct World {
        rows: Rows<Ws>,
        next: u32,
    }

    impl World {
        fn new() -> Self {
            Self { rows: Rows::new((0, false)), next: 1 }
        }

        fn occupied(w: &Ws) -> bool {
            w.1
        }

        /// Open an app on the current workspace.
        fn open_app(&mut self) {
            let cur = self.rows.current();
            self.set(cur, true);
        }

        fn set(&mut self, p: Pos, occupied: bool) {
            for (q, w) in self.rows.iter_mut() {
                if q == p {
                    w.1 = occupied;
                }
            }
        }

        /// A navigation, the way the compositor does it: prune, move, prune again.
        fn go(&mut self, dir: Dir) -> bool {
            self.rows.prune(Self::occupied);
            let Some(t) = self.rows.target(dir, Self::occupied) else { return false };
            let next = &mut self.next;
            self.rows.switch_to(t, || {
                *next += 1;
                (*next - 1, false)
            });
            self.rows.prune(Self::occupied);
            true
        }

        fn name(&self) -> u32 {
            self.rows.current_ws().0
        }

        /// Each row's workspace names, top to bottom.
        fn layout(&self) -> Vec<Vec<u32>> {
            self.rows.rows.iter().map(|r| r.items.iter().map(|w| w.0).collect()).collect()
        }
    }

    #[test]
    fn startup_cannot_move() {
        let mut w = World::new();
        for dir in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
            assert!(!w.go(dir));
        }
    }

    #[test]
    fn row_grows_at_both_ends() {
        let mut w = World::new();
        w.open_app(); // ws 0
        assert!(w.go(Dir::Right));
        w.open_app(); // ws 1, right of 0
        assert!(w.go(Dir::Left));
        assert_eq!(w.name(), 0);
        assert!(w.go(Dir::Left));
        w.open_app(); // ws 2, left of 0
        assert_eq!(w.layout(), vec![vec![2, 0, 1]]);
    }

    #[test]
    fn rows_remember_their_position() {
        let mut w = World::new();
        w.open_app(); // A = ws 0 at (0,0)
        assert!(w.go(Dir::Up));
        w.open_app(); // B = ws 1 at (0,1)
        let b = w.name();
        assert!(w.go(Dir::Down));
        assert_eq!(w.name(), 0);
        assert!(w.go(Dir::Right));
        w.open_app(); // C at (1,0)
        let c = w.name();
        assert!(w.go(Dir::Up));
        assert_eq!(w.name(), b, "up from (1,0) lands on (0,1), the row's remembered workspace");
        assert!(w.go(Dir::Right));
        w.open_app(); // D at (1,1)
        assert!(w.go(Dir::Down));
        assert_eq!(w.name(), c, "down from (1,1) lands on (1,0)");
    }

    #[test]
    fn swipe_skips_and_removes_emptied_workspaces() {
        let mut w = World::new();
        w.open_app();
        for _ in 0..3 {
            assert!(w.go(Dir::Right));
            w.open_app();
        }
        assert_eq!(w.layout(), vec![vec![0, 1, 2, 3]]);
        assert!(w.go(Dir::Left));
        assert!(w.go(Dir::Left));
        assert_eq!(w.name(), 1);
        // The apps on 1 (current) and 2 (in the background) close.
        w.set(Pos { row: 0, col: 1 }, false);
        w.set(Pos { row: 0, col: 2 }, false);
        assert!(w.go(Dir::Right));
        assert_eq!(w.name(), 3);
        assert_eq!(w.layout(), vec![vec![0, 3]]);
        assert_eq!(w.rows.current(), Pos { row: 0, col: 1 });
    }

    #[test]
    fn empty_workspace_only_moves_towards_apps() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Dir::Right)); // a new, empty workspace
        assert!(!w.go(Dir::Right));
        assert!(!w.go(Dir::Up));
        assert!(!w.go(Dir::Down));
        assert!(w.go(Dir::Left));
        assert_eq!(w.layout(), vec![vec![0]], "the empty one is gone once left");
    }

    #[test]
    fn vertical_moves_skip_emptied_rows() {
        let mut w = World::new();
        w.open_app(); // row 0
        assert!(w.go(Dir::Up));
        w.open_app(); // row above
        assert!(w.go(Dir::Up));
        w.open_app(); // top row
        let top = w.name();
        assert_eq!(w.rows.row_count(), 3);
        // The middle row's app closes while we're on the top row.
        w.set(Pos { row: 1, col: 0 }, false);
        assert!(w.go(Dir::Down));
        assert_eq!(w.name(), 0);
        assert_eq!(w.rows.row_count(), 2);
        assert!(w.go(Dir::Up));
        assert_eq!(w.name(), top);
    }

    #[test]
    fn landing_moves_to_nearest_occupied() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Dir::Up));
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app(); // top row [1, 2, 3], on 3
        assert!(w.go(Dir::Down));
        // 3 empties while we're away; up lands on its neighbour 2.
        w.set(Pos { row: 0, col: 2 }, false);
        assert!(w.go(Dir::Up));
        assert_eq!(w.layout()[0], vec![1, 2]);
        assert_eq!(w.name(), 2);
    }

    #[test]
    fn display_centres_rows_on_their_active_workspace() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app(); // row 0: [0, 1], on 1
        assert!(w.go(Dir::Up));
        w.open_app(); // row 0 is now [x], row 1: [0, 1] active 1
        let r = &w.rows;
        assert_eq!(r.display(r.current()), (0, 0));
        assert_eq!(r.display(Pos { row: 1, col: 1 }), (0, 1), "the row below lines up on its active");
        assert_eq!(r.display(Pos { row: 1, col: 0 }), (-1, 1));
    }

    #[test]
    fn open_keeps_current_and_active() {
        let mut r: Rows<Ws> = Rows::new((0, true));
        let p = r.open(Target::NewCol { row: 0, end: End::Start }, || (1, false));
        assert_eq!(p, Pos { row: 0, col: 0 });
        assert_eq!(r.current_ws().0, 0);
        let p = r.open(Target::NewRow(End::Start), || (2, false));
        assert_eq!(p, Pos { row: 0, col: 0 });
        assert_eq!(r.current_ws().0, 0);
        assert_eq!(r.current(), Pos { row: 1, col: 1 });
    }

    #[test]
    fn step_goes_straight_up_on_screen() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app(); // [0, 1, 2], on 2
        assert!(w.go(Dir::Up));
        w.open_app(); // one workspace above, lined up with 2
        let r = &w.rows;
        let shown = |_: Pos, w: &Ws| w.1;
        let from = Pos { row: 1, col: 0 }; // ws 0, display (-2, 1)
        assert_eq!(r.step(from, Dir::Up, shown), Some(Pos { row: 0, col: 0 }), "nearest column wins");
        assert_eq!(r.step(Pos { row: 0, col: 0 }, Dir::Down, shown), Some(Pos { row: 1, col: 2 }));
        assert_eq!(r.step(from, Dir::Right, shown), Some(Pos { row: 1, col: 1 }));
        assert_eq!(r.step(from, Dir::Left, shown), None);
    }

    #[test]
    fn nth_in_row_is_one_based_and_bounded() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app(); // [0, 1]
        assert_eq!(w.rows.nth_in_row(1), Some(Target::At(Pos { row: 0, col: 0 })));
        assert_eq!(w.rows.nth_in_row(2), Some(Target::At(Pos { row: 0, col: 1 })));
        assert_eq!(w.rows.nth_in_row(0), None);
        assert_eq!(w.rows.nth_in_row(3), None);
    }

    #[test]
    fn move_current_reorders_and_keeps_it_current() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app(); // [0, 1, 2], on 2
        assert!(!w.rows.move_current(Dir::Right), "already at the end");
        assert!(w.rows.move_current(Dir::Left));
        assert_eq!(w.layout(), vec![vec![0, 2, 1]]);
        assert_eq!(w.name(), 2);
        assert!(w.rows.move_current(Dir::Left));
        assert_eq!(w.layout(), vec![vec![2, 0, 1]]);
        assert!(!w.rows.move_current(Dir::Left));

        assert!(w.go(Dir::Up));
        w.open_app(); // a row above: [[3], [2, 0, 1]]
        assert!(!w.rows.move_current(Dir::Up));
        assert!(w.rows.move_current(Dir::Down));
        assert_eq!(w.layout(), vec![vec![2, 0, 1], vec![3]]);
        assert_eq!(w.name(), 3);
        assert_eq!(w.rows.current(), Pos { row: 1, col: 0 });
    }

    /// Random walks: after each navigation, nothing empty is left except the current
    /// workspace, every row is non-empty, and `active` indices are valid.
    #[test]
    fn random_walks_keep_invariants() {
        let mut seed = 0x2545_f491_u64;
        let mut rand = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for _ in 0..300 {
            let mut w = World::new();
            for _ in 0..40 {
                match rand(4) {
                    0 => w.open_app(),
                    1 => {
                        let all: Vec<Pos> = w.rows.iter().map(|(p, _)| p).collect();
                        let p = all[rand(all.len() as u64) as usize];
                        w.set(p, false);
                    }
                    _ => {
                        let dir = [Dir::Left, Dir::Right, Dir::Up, Dir::Down][rand(4) as usize];
                        w.go(dir);
                        let cur = w.rows.current();
                        for (p, ws) in w.rows.iter() {
                            assert!(ws.1 || p == cur, "stray empty workspace at {p:?}: {:?}", w.layout());
                        }
                        for row in &w.rows.rows {
                            assert!(!row.items.is_empty() && row.active < row.items.len());
                        }
                    }
                }
            }
        }
    }
}
