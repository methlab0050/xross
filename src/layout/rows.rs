//! Workspaces in rows: navigation rules and tidying.
//!
//! - Workspaces sit in rows. Each row is a horizontal strip; rows stack vertically.
//! - A workspace is *occupied* when it has at least one window.
//! - Every row with an occupied workspace has an empty workspace at each end, and there
//!   is an empty row above the top row and below the bottom one (each a single empty
//!   workspace). These are where new work starts, and they stay put: a row can remember
//!   being on one of its ends ([`Rows::normalize`] keeps it that way).
//! - Left/right moves to the next occupied workspace in the row, or from an occupied
//!   workspace, to the empty one at the row's end.
//! - Up/down moves to the next row in that direction, landing on the workspace that
//!   row last had current (its `active`). From an occupied workspace that may be an
//!   empty one (an end, or an empty row); from an empty workspace, empty rows are
//!   skipped and the landing is the occupied workspace nearest to `active`.
//! - So from an empty workspace you can only move towards apps.
//! - A workspace that empties while you're elsewhere stays until the next
//!   [`Rows::normalize`] (run at the start of every move and after it), which drops it;
//!   the rest close up. The current workspace is never dropped.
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
/// new row at the top or bottom (only needed before [`Rows::normalize`] has added the
/// empty ends).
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

    pub fn row_len(&self, row: usize) -> usize {
        self.rows.get(row).map_or(0, |r| r.items.len())
    }

    /// The workspace row `row` remembers.
    pub fn active_of(&self, row: usize) -> Option<Pos> {
        self.rows.get(row).map(|r| Pos { row, col: r.active })
    }

    /// Where `p` is drawn; see the module docs.
    pub fn display(&self, p: Pos) -> Coord {
        let active = self.rows.get(p.row).map_or(0, |r| r.active);
        (p.col as i32 - active as i32, p.row as i32)
    }

    /// Where a move in `dir` from the current workspace goes, if it's allowed.
    pub fn target(&self, dir: Dir, occupied: impl Fn(&W) -> bool) -> Option<Target> {
        let cur = self.current();
        let from_occupied = occupied(self.current_ws());
        let row = &self.rows[cur.row];
        let n = row.items.len();
        // From an occupied workspace, the empty one at either end of the row is fine too.
        let ok = |c: usize| occupied(&row.items[c]) || (from_occupied && (c == 0 || c == n - 1));
        match dir {
            Dir::Left => match (0..cur.col).rev().find(|&c| ok(c)) {
                Some(col) => Some(Target::At(Pos { row: cur.row, col })),
                None => from_occupied.then_some(Target::NewCol { row: cur.row, end: End::Start }),
            },
            Dir::Right => match (cur.col + 1..n).find(|&c| ok(c)) {
                Some(col) => Some(Target::At(Pos { row: cur.row, col })),
                None => from_occupied.then_some(Target::NewCol { row: cur.row, end: End::End }),
            },
            Dir::Up | Dir::Down => {
                let rows: Vec<usize> = if dir == Dir::Up {
                    (0..cur.row).rev().collect()
                } else {
                    (cur.row + 1..self.rows.len()).collect()
                };
                for r in rows {
                    if self.rows[r].items.iter().any(&occupied) {
                        return self.landing(r, from_occupied, &occupied).map(Target::At);
                    }
                    if from_occupied {
                        // An empty row.
                        return Some(Target::At(Pos { row: r, col: self.rows[r].active }));
                    }
                }
                let end = if dir == Dir::Up { End::Start } else { End::End };
                from_occupied.then_some(Target::NewRow(end))
            }
        }
    }

    /// Where entering row `r` lands: its active workspace, or (unless `allow_empty`) the
    /// occupied one nearest to it, left first on a tie.
    fn landing(&self, r: usize, allow_empty: bool, occupied: &impl Fn(&W) -> bool) -> Option<Pos> {
        let row = &self.rows[r];
        if allow_empty {
            return Some(Pos { row: r, col: row.active });
        }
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

    /// Tidy up (see the module docs): drop empty workspaces other than the current one
    /// and the ends of rows; give every row with an occupied workspace an empty one at
    /// each end; keep a single empty row above and below (dropping other empty rows,
    /// except the current one). With nothing occupied at all, only the current
    /// workspace is left. Existing empty workspaces are reused, so they keep their
    /// identity. Each row's active workspace survives, or the one that took its place
    /// does. Returns the dropped workspaces.
    pub fn normalize(&mut self, occupied: impl Fn(&W) -> bool, mut make: impl FnMut() -> W) -> Vec<W> {
        let cur = self.current();
        let any = self.iter().any(|(_, w)| occupied(w));
        let mut dropped = Vec::new();

        // Each workspace with (is current, is its row's active).
        struct Item<W> {
            ws: W,
            current: bool,
            active: bool,
        }
        let mut rows: Vec<Vec<Item<W>>> = Vec::new();
        for (r, row) in std::mem::take(&mut self.rows).into_iter().enumerate() {
            let n = row.items.len();
            let has_apps = row.items.iter().any(&occupied);
            let mut kept: Vec<Item<W>> = Vec::new();
            let mut before_active = 0;
            for (c, ws) in row.items.into_iter().enumerate() {
                let current = r == cur.row && c == cur.col;
                let keep = current
                    || if has_apps {
                        occupied(&ws) || c == 0 || c == n - 1
                    } else {
                        // An empty row keeps one workspace: the current one, else its first.
                        let cur_here = r == cur.row;
                        !cur_here && kept.is_empty() && any
                    };
                if keep {
                    if c < row.active {
                        before_active += 1;
                    }
                    kept.push(Item { ws, current, active: c == row.active });
                } else {
                    dropped.push(ws);
                }
            }
            if !kept.is_empty() && !kept.iter().any(|i| i.active) {
                let i = before_active.min(kept.len() - 1);
                kept[i].active = true;
            }
            if has_apps {
                if kept.first().is_some_and(|i| occupied(&i.ws)) {
                    kept.insert(0, Item { ws: make(), current: false, active: false });
                }
                if kept.last().is_some_and(|i| occupied(&i.ws)) {
                    kept.push(Item { ws: make(), current: false, active: false });
                }
            }
            if !kept.is_empty() {
                rows.push(kept);
            }
        }

        let has_apps = |row: &Vec<Item<W>>| row.iter().any(|i| occupied(&i.ws));
        // Empty rows other than the current one go, except at the very top and bottom.
        let last = rows.len().saturating_sub(1);
        let mut i = 0;
        rows.retain(|row| {
            let keep = has_apps(row) || row.iter().any(|it| it.current) || (any && (i == 0 || i == last));
            i += 1;
            keep
        });
        if any {
            if rows.first().is_some_and(has_apps) {
                rows.insert(0, vec![Item { ws: make(), current: false, active: true }]);
            }
            if rows.last().is_some_and(has_apps) {
                rows.push(vec![Item { ws: make(), current: false, active: true }]);
            }
        }

        let mut current = 0;
        self.rows = rows
            .into_iter()
            .enumerate()
            .map(|(r, items)| {
                let at_current = items.iter().position(|i| i.current);
                if at_current.is_some() {
                    current = r;
                }
                let active = at_current.or_else(|| items.iter().position(|i| i.active)).unwrap_or(0);
                Row { active, items: items.into_iter().map(|i| i.ws).collect() }
            })
            .collect();
        self.current = current;
        dropped
    }

    /// From `from`, the next workspace along its row in `dir` (left or right).
    pub fn step_in_row(&self, from: Pos, dir: Dir) -> Option<Pos> {
        let row = self.rows.get(from.row)?;
        let col = match dir {
            Dir::Left => from.col.checked_sub(1)?,
            Dir::Right => from.col + 1,
            Dir::Up | Dir::Down => return None,
        };
        (col < row.items.len()).then_some(Pos { row: from.row, col })
    }

    /// The `n`th occupied workspace (1-based) of the current row, if there is one.
    pub fn nth_in_row(&self, n: usize, occupied: impl Fn(&W) -> bool) -> Option<Target> {
        let row = self.current;
        let col =
            (0..self.rows[row].items.len()).filter(|&c| occupied(&self.rows[row].items[c])).nth(n.checked_sub(1)?)?;
        Some(Target::At(Pos { row, col }))
    }

    /// Reorder: swap the current workspace with its occupied neighbour in the row
    /// (left/right), or the current row with the row above or below that has apps
    /// (up/down). The empty ends and rows stay where they are. The current workspace
    /// stays current. Returns whether anything moved.
    pub fn move_current(&mut self, dir: Dir, occupied: impl Fn(&W) -> bool) -> bool {
        let cur = self.current();
        match dir {
            Dir::Left | Dir::Right => {
                let row = &mut self.rows[cur.row];
                let to = if dir == Dir::Left { cur.col.checked_sub(1) } else { Some(cur.col + 1) };
                let Some(to) = to.filter(|&c| c < row.items.len() && occupied(&row.items[c])) else { return false };
                row.items.swap(cur.col, to);
                row.active = to;
            }
            Dir::Up | Dir::Down => {
                let to = if dir == Dir::Up { cur.row.checked_sub(1) } else { Some(cur.row + 1) };
                let Some(to) = to.filter(|&r| r < self.rows.len() && self.rows[r].items.iter().any(&occupied)) else {
                    return false;
                };
                self.rows.swap(cur.row, to);
                self.current = to;
            }
        }
        true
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

        fn normalize(&mut self) {
            let next = &mut self.next;
            self.rows.normalize(Self::occupied, || {
                *next += 1;
                (*next - 1, false)
            });
        }

        /// Open an app on the current workspace (the compositor tidies on the next move).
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

        /// A navigation, the way the compositor does it: tidy, move, tidy again.
        fn go(&mut self, dir: Dir) -> bool {
            self.normalize();
            let Some(t) = self.rows.target(dir, Self::occupied) else { return false };
            let next = &mut self.next;
            self.rows.switch_to(t, || {
                *next += 1;
                (*next - 1, false)
            });
            self.normalize();
            true
        }

        fn name(&self) -> u32 {
            self.rows.current_ws().0
        }

        fn on_empty(&self) -> bool {
            !self.rows.current_ws().1
        }

        /// Each row as `#` (occupied) and `_` (empty), the current one in brackets.
        fn shape(&self) -> Vec<String> {
            let cur = self.rows.current();
            (0..self.rows.row_count())
                .map(|r| {
                    (0..self.rows.row_len(r))
                        .map(|c| {
                            let p = Pos { row: r, col: c };
                            let m = if self.rows.get(p).unwrap().1 { "#" } else { "_" };
                            if p == cur { format!("[{m}]") } else { m.to_string() }
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        }
    }

    #[test]
    fn startup_cannot_move() {
        let mut w = World::new();
        for dir in [Dir::Left, Dir::Right, Dir::Up, Dir::Down] {
            assert!(!w.go(dir));
        }
        assert_eq!(w.shape(), ["[_]"]);
    }

    #[test]
    fn empty_ends_and_rows_appear_around_apps() {
        let mut w = World::new();
        w.open_app();
        w.normalize();
        assert_eq!(w.shape(), ["_", "_ [#] _", "_"]);
    }

    /// The example: apps at (0,0), (1,0), (2,0) and (0,1).
    #[test]
    fn example_grid() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app();
        assert!(w.go(Dir::Left));
        assert!(w.go(Dir::Left)); // back on the first
        assert!(w.go(Dir::Down));
        w.open_app();
        w.normalize();
        assert_eq!(w.shape(), ["_", "_ # # # _", "_ [#] _", "_"]);
    }

    /// Empty workspaces are remembered: (0,0) → (0,1) → (-1,1) → (0,0) → back to (-1,1).
    #[test]
    fn rows_remember_an_empty_end() {
        let mut w = World::new();
        w.open_app(); // (0,0)
        let first = w.name();
        assert!(w.go(Dir::Down));
        w.open_app(); // (0,1)
        assert!(w.go(Dir::Left)); // (-1,1), the row's empty end
        assert!(w.on_empty());
        let end = w.name();
        assert!(w.go(Dir::Up));
        assert_eq!(w.name(), first);
        assert!(w.go(Dir::Down));
        assert_eq!(w.name(), end, "the row remembered its empty end");
        assert_eq!(w.rows.current().col, 0);
    }

    #[test]
    fn rows_remember_their_position() {
        let mut w = World::new();
        w.open_app(); // A
        assert!(w.go(Dir::Up));
        w.open_app(); // B, above
        let b = w.name();
        assert!(w.go(Dir::Down));
        assert!(w.go(Dir::Right));
        w.open_app(); // C, right of A
        let c = w.name();
        assert!(w.go(Dir::Up));
        assert_eq!(w.name(), b);
        assert!(w.go(Dir::Right));
        w.open_app(); // D, right of B
        assert!(w.go(Dir::Down));
        assert_eq!(w.name(), c);
    }

    #[test]
    fn swipe_skips_and_removes_emptied_workspaces() {
        let mut w = World::new();
        w.open_app();
        for _ in 0..3 {
            assert!(w.go(Dir::Right));
            w.open_app();
        }
        w.normalize();
        assert_eq!(w.shape(), ["_", "_ # # # [#] _", "_"]);
        assert!(w.go(Dir::Left));
        assert!(w.go(Dir::Left)); // on the second
        let p = w.rows.current();
        // The apps on the second (current) and third (in the background) close.
        w.set(p, false);
        w.set(Pos { row: p.row, col: p.col + 1 }, false);
        assert!(w.go(Dir::Right));
        assert_eq!(w.shape(), ["_", "_ # [#] _", "_"]);
    }

    #[test]
    fn empty_workspace_only_moves_towards_apps() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Dir::Right)); // the empty end
        assert!(w.on_empty());
        assert!(!w.go(Dir::Right));
        assert!(!w.go(Dir::Up), "the empty rows don't count from an empty workspace");
        assert!(!w.go(Dir::Down));
        assert!(w.go(Dir::Left));
        assert_eq!(w.shape(), ["_", "_ [#] _", "_"], "the end stays");
    }

    #[test]
    fn from_an_empty_workspace_vertical_moves_land_on_apps() {
        let mut w = World::new();
        w.open_app(); // A
        assert!(w.go(Dir::Down));
        w.open_app(); // B below
        assert!(w.go(Dir::Right)); // B's row now remembers its right end
        assert!(w.go(Dir::Up));
        assert!(w.go(Dir::Left)); // A's left end
        assert!(w.on_empty());
        assert!(w.go(Dir::Down));
        assert!(!w.on_empty(), "lands on B, not on the remembered empty end");
    }

    #[test]
    fn vertical_moves_skip_emptied_rows() {
        let mut w = World::new();
        w.open_app(); // A
        assert!(w.go(Dir::Up));
        w.open_app(); // B
        assert!(w.go(Dir::Up));
        w.open_app(); // C, top
        w.normalize();
        assert_eq!(w.rows.row_count(), 5);
        // B's app closes while we're on C.
        let b_row = w.rows.current().row + 1;
        w.set(Pos { row: b_row, col: 1 }, false);
        assert!(w.go(Dir::Down));
        assert_eq!(w.shape(), ["_", "_ # _", "_ [#] _", "_"]);
    }

    #[test]
    fn display_centres_rows_on_their_active_workspace() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app(); // row: _ # [#] _
        assert!(w.go(Dir::Down)); // the empty row below
        let r = &w.rows;
        assert_eq!(r.display(r.current()), (0, 2));
        let above = r.current().row - 1;
        assert_eq!(r.display(Pos { row: above, col: 2 }), (0, 1), "lined up on its active");
        assert_eq!(r.display(Pos { row: above, col: 0 }), (-2, 1));
    }

    #[test]
    fn open_keeps_current_and_active() {
        let mut r: Rows<Ws> = Rows::new((0, true));
        let p = r.open(Target::NewCol { row: 0, end: End::Start }, || (1, false));
        assert_eq!(p, Pos { row: 0, col: 0 });
        assert_eq!(r.current_ws().0, 0);
        let p = r.open(Target::NewRow(End::Start), || (2, false));
        assert_eq!(p, Pos { row: 0, col: 0 });
        assert_eq!(r.current(), Pos { row: 1, col: 1 });
    }

    #[test]
    fn nth_in_row_counts_occupied_workspaces() {
        let mut w = World::new();
        w.open_app();
        assert!(w.go(Dir::Right));
        w.open_app();
        w.normalize(); // _ # [#] _
        let occ = World::occupied;
        assert_eq!(w.rows.nth_in_row(1, occ), Some(Target::At(Pos { row: 1, col: 1 })));
        assert_eq!(w.rows.nth_in_row(2, occ), Some(Target::At(Pos { row: 1, col: 2 })));
        assert_eq!(w.rows.nth_in_row(0, occ), None);
        assert_eq!(w.rows.nth_in_row(3, occ), None);
    }

    #[test]
    fn move_current_stays_between_the_empty_ends() {
        let mut w = World::new();
        w.open_app();
        let a = w.name();
        assert!(w.go(Dir::Right));
        w.open_app();
        let b = w.name();
        w.normalize(); // _ A [B] _
        let occ = World::occupied;
        assert!(!w.rows.move_current(Dir::Right, occ), "not past the empty end");
        assert!(w.rows.move_current(Dir::Left, occ));
        let names: Vec<u32> = (0..4).map(|c| w.rows.get(Pos { row: 1, col: c }).unwrap().0).collect();
        assert_eq!(&names[1..3], &[b, a]);
        assert_eq!(w.name(), b);
        assert!(!w.rows.move_current(Dir::Up, occ), "not into the empty row");
    }

    /// Random walks keep the layout tidy after every move.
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
            for _ in 0..50 {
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
                        check(&w);
                    }
                }
            }
        }

        fn check(w: &World) {
            let r = &w.rows;
            let cur = r.current();
            let shape = w.shape();
            let any = r.iter().any(|(_, ws)| ws.1);
            let n = r.row_count();
            if !any {
                assert_eq!(n, 1, "{shape:?}");
                assert_eq!(r.row_len(0), 1, "{shape:?}");
                return;
            }
            for row in 0..n {
                let len = r.row_len(row);
                let occ = |c: usize| r.get(Pos { row, col: c }).unwrap().1;
                assert!(r.active_of(row).unwrap().col < len, "{shape:?}");
                if (0..len).any(occ) {
                    assert!(!occ(0) && !occ(len - 1), "row {row} lacks empty ends: {shape:?}");
                    for c in 1..len - 1 {
                        assert!(occ(c) || Pos { row, col: c } == cur, "stray empty at {row},{c}: {shape:?}");
                    }
                } else {
                    assert_eq!(len, 1, "empty row {row} has {len}: {shape:?}");
                    assert!(row == 0 || row == n - 1 || row == cur.row, "stray empty row {row}: {shape:?}");
                }
            }
            let empty_row = |row: usize| (0..r.row_len(row)).all(|c| !r.get(Pos { row, col: c }).unwrap().1);
            assert!(empty_row(0) && empty_row(n - 1), "no empty row at the top or bottom: {shape:?}");
        }
    }
}
