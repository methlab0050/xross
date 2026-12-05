//! Workspaces in rows ([`crate::layout::rows`]).
//!
//! Every window stays in the one [`Space`] and is tagged with the id of its workspace;
//! windows on other workspaces are simply not drawn, hit-tested or sent frame
//! callbacks. Untagged windows (X11 override-redirect menus, tooltips) are visible on
//! every workspace.

use std::{cell::Cell, collections::HashMap, time::Duration};

use smithay::{
    backend::input::InputTime,
    desktop::{Space, Window},
    utils::SERIAL_COUNTER,
};

use crate::{
    input::binds::Dir,
    layout::{
        rows::{Coord, Pos, Target},
        snap::{Slot, Tiling},
    },
    state::XrossState,
};

pub type WsId = u64;

/// A minimap cell: (display coordinate, occupied, current).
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

pub(crate) fn has_windows(space: &Space<Window>, ws: WsId) -> bool {
    space.elements().any(|w| workspace_of(w) == Some(ws))
}

impl XrossState {
    pub fn current_ws(&self) -> WsId {
        self.workspaces.current_ws().id
    }

    /// Whether `window` is on the current workspace (or on all of them).
    pub fn is_visible(&self, window: &Window) -> bool {
        workspace_of(window).is_none_or(|ws| ws == self.current_ws())
    }

    /// Windows on the current workspace, bottom to top.
    pub fn visible_windows(&self) -> impl DoubleEndedIterator<Item = &Window> {
        let current = self.current_ws();
        self.space.elements().filter(move |w| workspace_of(w).is_none_or(|ws| ws == current))
    }

    /// A newly mapped window joins the current workspace.
    pub fn adopt_window(&mut self, window: &Window) {
        set_workspace(window, self.current_ws());
    }

    fn workspace(&self, ws: WsId) -> Option<&Workspace> {
        self.workspaces.iter().find(|(_, w)| w.id == ws).map(|(_, w)| w)
    }

    /// Where workspace `ws` is stored.
    pub fn ws_pos(&self, ws: WsId) -> Option<Pos> {
        self.workspaces.find(|w| w.id == ws)
    }

    /// Where workspace `ws` is drawn.
    pub fn ws_display(&self, ws: WsId) -> Option<Coord> {
        self.ws_pos(ws).map(|p| self.workspaces.display(p))
    }

    /// The current workspace's display position (where the camera rests).
    pub fn current_display(&self) -> Coord {
        self.workspaces.display(self.workspaces.current())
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
    pub fn switch_target(&self, dir: Dir) -> Option<Target> {
        let space = &self.space;
        self.workspaces.target(dir, |ws| has_windows(space, ws.id))
    }

    /// Workspace-mod+arrow: go to the neighbouring workspace, if the rules allow it.
    pub fn switch_workspace(&mut self, dir: Dir) {
        if self.camera.gesture.is_some() {
            return;
        }
        self.prune_workspaces();
        let Some(to) = self.switch_target(dir) else {
            tracing::debug!(?dir, rows = %self.rows_map(), "workspace move not allowed");
            self.show_workspace_osd();
            self.bump(dir);
            return;
        };
        self.enter_workspace(to);
        self.animate_switch();
    }

    /// Go to the `n`th workspace (1-based) of the current row, if there is one.
    pub fn switch_to_nth_workspace(&mut self, n: usize) {
        if self.camera.gesture.is_some() {
            return;
        }
        self.prune_workspaces();
        let space = &self.space;
        match self.workspaces.nth_in_row(n, |ws| has_windows(space, ws.id)) {
            Some(Target::At(p)) if p == self.workspaces.current() => self.show_workspace_osd(),
            Some(to) => {
                self.enter_workspace(to);
                self.animate_switch();
            }
            None => {
                tracing::debug!(n, rows = %self.rows_map(), "no such workspace in this row");
                self.show_workspace_osd();
            }
        }
    }

    /// Move the current workspace along its row (left/right), or its whole row up or
    /// down. Everything else slides out of the way; the view stays on it.
    pub fn reorder_workspace(&mut self, dir: Dir) {
        if self.camera.gesture.is_some() {
            return;
        }
        self.prune_workspaces();
        if self.reflow(|s| {
            let space = &s.space;
            s.workspaces.move_current(dir, |ws| has_windows(space, ws.id))
        }) {
            tracing::debug!(?dir, rows = %self.rows_map(), "moved workspace");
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
        // The window is on the current workspace, so it's occupied and may open new ones.
        let Some(to) = self.switch_target(dir) else { return };
        self.pin_camera();
        let to = self.open_workspace(to);
        let Some(to_ws) = self.workspaces.get(to).map(|w| w.id) else { return };
        self.transfer_window(&window, to_ws);
        self.enter_workspace(Target::At(to));
        self.focus_window(Some(&window), SERIAL_COUNTER.next_serial());
        self.animate_switch();
    }

    /// Create the target's workspace if needed (without switching), keeping the view
    /// still. Returns where it is.
    pub fn open_workspace(&mut self, to: Target) -> Pos {
        self.reflow(|s| {
            let next_id = &mut s.next_ws_id;
            s.workspaces.open(to, || Self::new_workspace(next_id))
        })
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

    /// The logical part of a switch: make `to` current (creating it if needed), move
    /// keyboard and pointer focus there, show the OSD. The camera animates separately.
    pub fn enter_workspace(&mut self, to: Target) {
        self.pin_camera();
        self.snap_combo.cancel();
        self.snap_snapshot = None;
        self.reflow(|s| {
            let next_id = &mut s.next_ws_id;
            s.workspaces.switch_to(to, || Self::new_workspace(next_id));
        });
        tracing::debug!(?to, rows = %self.rows_map(), "switched workspace");
        self.focus_top_window();
        self.refresh_pointer_focus();
        self.show_workspace_osd();
    }

    /// Go to the workspace with id `ws`, if it still exists.
    pub fn enter_workspace_id(&mut self, ws: WsId) -> bool {
        match self.ws_pos(ws) {
            Some(p) => {
                self.enter_workspace(Target::At(p));
                true
            }
            None => false,
        }
    }

    /// Tidy the rows (see [`crate::layout::rows::Rows::normalize`]): drop workspaces
    /// that emptied while you were elsewhere, keep an empty workspace at each end of
    /// every row with apps and an empty row above and below. The rest slide together.
    pub fn prune_workspaces(&mut self) {
        let before = self.workspaces.iter().count();
        let dropped = self.reflow(|s| {
            let space = &s.space;
            let next_id = &mut s.next_ws_id;
            s.workspaces.normalize(|ws| has_windows(space, ws.id), || Self::new_workspace(next_id))
        });
        if !dropped.is_empty() || self.workspaces.iter().count() != before {
            tracing::debug!(rows = %self.rows_map(), "tidied workspaces");
        }
    }

    /// Change the workspace layout without anything jumping on screen: the view moves
    /// with the current workspace (from before the change), and every other workspace
    /// slides from where it was drawn to its new place.
    pub fn reflow<R>(&mut self, change: impl FnOnce(&mut Self) -> R) -> R {
        // Rows scrolled sideways in the overview are indexed by position, which may change.
        self.flatten_row_scrolls();
        let snapshot = |s: &Self| -> HashMap<WsId, Coord> {
            s.workspaces.iter().map(|(p, ws)| (ws.id, s.workspaces.display(p))).collect()
        };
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

    /// The rows as text for debug logs: `#` occupied, `.` empty, `[ ]` current.
    pub fn rows_map(&self) -> String {
        let space = &self.space;
        let current = self.workspaces.current();
        let mut out = String::new();
        let mut row = usize::MAX;
        for (p, ws) in self.workspaces.iter() {
            if p.row != row {
                row = p.row;
                out.push('\n');
            }
            let mark = if has_windows(space, ws.id) { '#' } else { '.' };
            if p == current {
                out.push_str(&format!("[{mark}]"));
            } else {
                out.push_str(&format!(" {mark} "));
            }
        }
        out
    }

    /// Minimap cells for the OSD, laid out like the overview, plus their bounds.
    pub fn osd_cells(&self) -> (Vec<OsdCell>, OsdBounds) {
        let space = &self.space;
        let current = self.workspaces.current();
        let cells: Vec<_> = self
            .workspaces
            .iter()
            .map(|(p, w)| (self.workspaces.display(p), has_windows(space, w.id), p == current))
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
