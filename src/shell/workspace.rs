//! Workspaces on a grid ([`crate::layout::grid`]).
//!
//! Every window stays in the one [`Space`] and is tagged with the id of its workspace;
//! windows on other workspaces are simply not drawn, hit-tested or sent frame
//! callbacks. Untagged windows (X11 override-redirect menus, tooltips) are visible on
//! every workspace.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    time::Duration,
};

use smithay::{
    backend::input::InputTime,
    desktop::{Space, Window},
    utils::SERIAL_COUNTER,
};

use crate::{
    input::binds::Dir,
    layout::{
        grid::Coord,
        snap::{Slot, Tiling},
    },
    state::XrossState,
};

pub type WsId = u64;

/// A minimap cell: (grid coordinate, occupied, current).
pub type OsdCell = (Coord, bool, bool);
/// Minimap bounds: (min x, min y, max x, max y).
pub type OsdBounds = (i32, i32, i32, i32);

/// How long the workspace minimap stays up after a switch.
pub const OSD_DURATION: Duration = Duration::from_millis(900);

#[derive(Debug)]
pub struct Workspace {
    /// Stable while workspaces move around, so the overview can animate them.
    pub id: WsId,
    pub tiling: Tiling<Window>,
}

impl Workspace {
    pub fn new(id: WsId) -> Self {
        Self { id, tiling: Tiling::default() }
    }
}

#[derive(Default)]
struct WsTag(Cell<Option<WsId>>);

pub fn workspace_of(window: &Window) -> Option<WsId> {
    window.user_data().get::<WsTag>().and_then(|t| t.0.get())
}

fn set_workspace(window: &Window, ws: WsId) {
    window.user_data().insert_if_missing(WsTag::default);
    window.user_data().get::<WsTag>().unwrap().0.set(Some(ws));
}

/// The workspaces that have windows.
pub(crate) fn occupied_ids(space: &Space<Window>) -> HashSet<WsId> {
    space.elements().filter_map(workspace_of).collect()
}

impl XrossState {
    pub fn current_ws(&self) -> WsId {
        self.workspaces.current_ws().id
    }

    /// The workspaces that have windows (for the grid's `occupied` checks).
    pub fn occupied_ids(&self) -> HashSet<WsId> {
        occupied_ids(&self.space)
    }

    /// Whether `window` is on the current workspace (or on all of them).
    pub fn is_visible(&self, window: &Window) -> bool {
        workspace_of(window).is_none_or(|ws| ws == self.current_ws())
    }

    /// Windows shown on the current workspace (not minimized), bottom to top.
    pub fn visible_windows(&self) -> impl DoubleEndedIterator<Item = &Window> {
        let current = self.current_ws();
        self.space
            .elements()
            .filter(move |w| workspace_of(w).is_none_or(|ws| ws == current) && !super::snap::is_minimized(w))
    }

    /// A newly mapped window joins the current workspace.
    pub fn adopt_window(&mut self, window: &Window) {
        set_workspace(window, self.current_ws());
    }

    fn workspace(&self, ws: WsId) -> Option<&Workspace> {
        self.workspaces.iter().find(|(_, w)| w.id == ws).map(|(_, w)| w)
    }

    /// Where workspace `ws` is on the grid, if it still exists.
    pub fn ws_coord(&self, ws: WsId) -> Option<Coord> {
        self.workspaces.find(|w| w.id == ws)
    }

    /// The current workspace's coordinate (where the camera rests).
    pub fn current_display(&self) -> Coord {
        self.workspaces.current()
    }

    pub fn tiling(&self, ws: WsId) -> Option<&Tiling<Window>> {
        self.workspace(ws).map(|w| &w.tiling)
    }

    pub fn tiling_mut(&mut self, ws: WsId) -> Option<&mut Tiling<Window>> {
        self.workspaces.iter_mut().find(|(_, w)| w.id == ws).map(|(_, w)| &mut w.tiling)
    }

    /// The snap slot of a window, on whichever workspace it lives.
    pub fn slot_of(&self, window: &Window) -> Option<Slot> {
        self.tiling(workspace_of(window)?)?.slot_of(window)
    }

    pub(super) fn new_workspace(next_id: &mut WsId) -> Workspace {
        *next_id += 1;
        Workspace::new(*next_id)
    }

    /// Where a move in `dir` from the current workspace goes, if the rules allow it.
    pub fn switch_target(&self, dir: Dir) -> Option<Coord> {
        let occ = self.occupied_ids();
        self.workspaces.target(dir, |ws| occ.contains(&ws.id))
    }

    /// Workspace-mod+arrow: go to the neighbouring workspace, if the rules allow it.
    pub fn switch_workspace(&mut self, dir: Dir) {
        if self.camera.gesture.is_some() {
            return;
        }
        self.prune_workspaces();
        let Some(to) = self.switch_target(dir) else {
            tracing::debug!(?dir, grid = %self.grid_map(), "workspace move not allowed");
            self.show_workspace_osd();
            self.bump(dir);
            return;
        };
        self.enter_workspace(to);
        self.animate_switch();
    }

    /// Go to the `n`th (1-based) workspace with windows in the current row, if there is one.
    pub fn switch_to_nth_workspace(&mut self, n: usize) {
        if self.camera.gesture.is_some() {
            return;
        }
        self.prune_workspaces();
        let occ = self.occupied_ids();
        match self.workspaces.nth_in_row(n, |ws| occ.contains(&ws.id)) {
            Some(c) if c == self.workspaces.current() => self.show_workspace_osd(),
            Some(c) => {
                self.enter_workspace(c);
                self.animate_switch();
            }
            None => {
                tracing::debug!(n, grid = %self.grid_map(), "no such workspace in this row");
                self.show_workspace_osd();
            }
        }
    }

    /// Move the current workspace one step in `dir`, swapping with the workspace
    /// there. The view stays on it; the other one slides out of the way.
    pub fn reorder_workspace(&mut self, dir: Dir) {
        if self.camera.gesture.is_some() {
            return;
        }
        self.prune_workspaces();
        let occ = self.occupied_ids();
        if self.reflow(|s| s.workspaces.swap(dir, |ws| occ.contains(&ws.id))) {
            if self.overview_open() {
                self.overview.selected = self.workspaces.current();
            }
            tracing::debug!(?dir, grid = %self.grid_map(), "moved workspace");
        } else {
            self.bump(dir);
        }
        self.show_workspace_osd();
    }

    /// Take the focused window along to the neighbouring workspace. Its snap slot comes
    /// with it (displacing windows there by the usual rules).
    pub fn move_window_to_workspace(&mut self, dir: Dir) {
        if self.camera.gesture.is_some() {
            return;
        }
        let Some(window) = self.focused_window().filter(|w| workspace_of(w).is_some()) else {
            return;
        };
        self.prune_workspaces();
        let Some(to) = self.switch_target(dir) else { return };
        self.pin_camera();
        let to_ws = self.open_workspace(to);
        self.transfer_window(&window, to_ws);
        self.enter_workspace(to);
        self.focus_window(Some(&window), SERIAL_COUNTER.next_serial());
        self.animate_switch();
    }

    /// Make the workspace at `c` exist (without switching to it). Returns its id.
    pub fn open_workspace(&mut self, c: Coord) -> WsId {
        let next_id = &mut self.next_ws_id;
        self.workspaces.open(c, || Self::new_workspace(next_id)).id
    }

    /// Move a window to another workspace, keeping its position and snap slot (which
    /// displaces windows there by the usual rules).
    pub fn transfer_window(&mut self, window: &Window, to_ws: WsId) {
        let Some(from) = workspace_of(window) else { return };
        if from == to_ws {
            return;
        }
        let slot = self.slot_of(window);
        set_workspace(window, to_ws);
        if slot.is_some() {
            let before = self.tiling(to_ws).cloned().unwrap_or_default();
            if let Some(t) = self.tiling_mut(to_ws) {
                t.assign(window, slot);
            }
            // Its restore rect is still the one from when it was floating.
            self.apply_tiling_change(to_ws, &before, Some(window), true);
            let before = self.tiling(from).cloned().unwrap_or_default();
            if let Some(t) = self.tiling_mut(from) {
                t.remove(window);
            }
            self.apply_tiling_change(from, &before, None, false);
        }
    }

    /// The logical part of a switch: make `to` current (creating its workspace if
    /// needed), move keyboard and pointer focus there, show the OSD. The camera
    /// animates separately.
    pub fn enter_workspace(&mut self, to: Coord) {
        self.pin_camera();
        self.snap_combo.cancel();
        self.snap_snapshot = None;
        let next_id = &mut self.next_ws_id;
        self.workspaces.switch_to(to, || Self::new_workspace(next_id));
        tracing::debug!(?to, grid = %self.grid_map(), "switched workspace");
        self.focus_top_window();
        self.refresh_pointer_focus();
        self.show_workspace_osd();
    }

    /// Go to the workspace with id `ws`, if it still exists.
    pub fn enter_workspace_id(&mut self, ws: WsId) -> bool {
        match self.ws_coord(ws) {
            Some(c) => {
                self.enter_workspace(c);
                true
            }
            None => false,
        }
    }

    /// Drop empty workspaces other than the current one. Nothing moves: an empty
    /// coordinate looks the same whether or not a workspace is stored there.
    pub fn prune_workspaces(&mut self) {
        let occ = self.occupied_ids();
        if !self.workspaces.prune(|ws| occ.contains(&ws.id)).is_empty() {
            tracing::debug!(grid = %self.grid_map(), "pruned workspaces");
        }
    }

    /// Move workspaces around without anything jumping on screen: the view moves with
    /// the current workspace (from before the change), and every other workspace
    /// slides from where it was drawn to its new place.
    pub fn reflow<R>(&mut self, change: impl FnOnce(&mut Self) -> R) -> R {
        let snapshot = |s: &Self| -> HashMap<WsId, Coord> { s.workspaces.iter().map(|(c, ws)| (ws.id, c)).collect() };
        let before = snapshot(self);
        let anchor = self.current_ws();
        let out = change(self);
        let after = snapshot(self);
        let moved = match (before.get(&anchor), after.get(&anchor)) {
            (Some(b), Some(a)) => (a.0 - b.0, a.1 - b.1),
            _ => (0, 0),
        };
        let slides: Vec<(WsId, (f64, f64))> = after
            .iter()
            .filter_map(|(id, a)| {
                let b = before.get(id)?;
                let d = (b.0 - a.0 + moved.0, b.1 - a.1 + moved.1);
                (d != (0, 0)).then_some((*id, (d.0 as f64, d.1 as f64)))
            })
            .collect();
        if moved != (0, 0) {
            let d = (moved.0 as f64, moved.1 as f64);
            self.shift_camera(d);
            self.shift_overview(d);
        }
        self.slide_workspaces(&slides);
        out
    }

    fn show_workspace_osd(&mut self) {
        self.ws_osd_until = Some(self.start_time.elapsed() + OSD_DURATION);
        self.events.osd_pending = true;
    }

    /// Re-send pointer focus after what's under the pointer changed without it moving.
    pub fn refresh_pointer_focus(&mut self) {
        let pos = self.seat.get_pointer().unwrap().current_location();
        self.on_pointer_motion(pos, InputTime::now());
    }

    /// The grid as text for debug logs: `#` has windows, `.` empty, `+` border,
    /// `[ ]` current.
    pub fn grid_map(&self) -> String {
        let (cells, (x0, y0, x1, y1)) = self.osd_cells();
        let mut out = String::new();
        for y in y0..=y1 {
            out.push('\n');
            for x in x0..=x1 {
                let Some(&(c, occupied, current)) = cells.iter().find(|(c, ..)| *c == (x, y)) else {
                    out.push_str("   ");
                    continue;
                };
                let mark = match (occupied, self.workspaces.get(c).is_some()) {
                    (true, _) => '#',
                    (false, true) => '.',
                    (false, false) => '+',
                };
                out.push_str(&if current { format!("[{mark}]") } else { format!(" {mark} ") });
            }
        }
        out
    }

    /// Minimap cells for the OSD, laid out like the overview (the border included),
    /// plus their bounds.
    pub fn osd_cells(&self) -> (Vec<OsdCell>, OsdBounds) {
        let occ = self.occupied_ids();
        let current = self.workspaces.current();
        let cells: Vec<_> = self
            .workspaces
            .tiles(|ws| occ.contains(&ws.id), true)
            .into_iter()
            .map(|(c, w)| (c, w.is_some_and(|w| occ.contains(&w.id)), c == current))
            .collect();
        let (x0, x1) = minmax(cells.iter().map(|(c, ..)| c.0));
        let (y0, y1) = minmax(cells.iter().map(|(c, ..)| c.1));
        (cells, (x0, y0, x1, y1))
    }

    pub fn workspace_osd_visible(&self) -> bool {
        self.ws_osd_until.is_some_and(|t| self.start_time.elapsed() < t)
    }
}

fn minmax(it: impl Iterator<Item = i32>) -> (i32, i32) {
    it.fold((i32::MAX, i32::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)))
}
