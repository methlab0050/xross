//! The overview: the workspace rows zoomed out to 1/4, GNOME style.
//!
//! Everything is one transform driven by the overview progress `p` (0 = normal view,
//! 1 = overview): workspaces scale from 1 to `overview.scale` (1/4 by default) and the view centre
//! moves from the workspace camera to the overview's own centre. At `p = 0` this is
//! exactly the normal sliding view, so opening and closing is a continuous zoom and a
//! 4-finger swipe can scrub it.
//!
//! In the overview: click a workspace (or a window) to go there, arrows + Enter to
//! pick, Esc to leave, two-finger scroll to pan, and drag windows between workspaces.
//! Rows are centred on the workspace each one last had current. Dropping on an empty
//! slot at the end of a row, or above or below the rows, creates a workspace there.

use std::{collections::HashMap, time::Duration};

use smithay::{
    desktop::Window,
    reexports::calloop::timer::{TimeoutAction, Timer},
    utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER, Size},
};

use super::{
    camera::WORKSPACE_GAP,
    has_ssd, ssd,
    workspace::{WsId, workspace_of},
};
use crate::{
    anim::{
        spring::{Animation, SpringParams},
        swipe::{self, Axis, SwipeTracker},
    },
    input::binds::Dir,
    layout::{
        rows::{Coord, Pos},
        splay,
    },
    state::XrossState,
};

fn overview_spring() -> SpringParams {
    let a = &crate::config::current().animations;
    a.params(a.overview, 0.0005)
}
/// Spring for the view centre and for workspaces sliding into their new places.
fn pan_spring() -> SpringParams {
    let a = &crate::config::current().animations;
    a.params(a.pan, 0.0005)
}
/// Dragging a window this close to a screen edge (logical px) scrolls the overview that
/// way, one workspace after `EDGE_DWELL`, then another every `EDGE_REPEAT`.
const EDGE_ZONE: f64 = 40.0;
const EDGE_DWELL: Duration = Duration::from_millis(350);
const EDGE_REPEAT: Duration = Duration::from_millis(650);
/// Pointer travel before a press on a window becomes a drag.
const DRAG_THRESHOLD: f64 = 6.0;
/// An emulated (scroll-driven) overview swipe ends after this long without events.
const EMULATED_IDLE: Duration = Duration::from_millis(120);
/// A pan snaps after this long without scroll events (nested; see `overview_pan_idle`).
const PAN_IDLE: Duration = Duration::from_millis(120);
/// On the TTY, libinput reports the fingers lifting; this is only a fallback.
const PAN_IDLE_FALLBACK: Duration = Duration::from_millis(1000);
/// Pan travel (screen px) before it commits to horizontal or vertical.
const PAN_LOCK_PX: f64 = 8.0;
/// Shortest span the release velocity is measured over (one frame).
const PAN_MIN_DT: f64 = 0.016;
/// Fastest a released pan may coast (workspaces per second).
const PAN_MAX_SPEED: f64 = 6.0;
/// Pan velocity is measured over this much recent history.
const PAN_VELOCITY_WINDOW: Duration = Duration::from_millis(100);
/// How far ahead (seconds) a released pan coasts when picking where to snap.
const PAN_PROJECTION_S: f64 = 0.15;

/// A workspace as drawn this frame, output-local.
#[derive(Debug, Clone, Copy)]
pub struct WsView {
    pub id: Option<WsId>,
    pub coord: Coord,
    pub rect: Rectangle<f64, Logical>,
    pub scale: f64,
}

#[derive(Debug, Default)]
struct Pan {
    /// (time, position along the pan's axis) samples for the release velocity: a row's
    /// scroll for sideways pans, the centre's row for vertical ones.
    history: Vec<(Duration, f64)>,
    last_event: Duration,
    /// The axis this pan moves along, once it has travelled far enough to tell.
    axis: Option<Axis>,
    /// Travel before the axis was picked.
    pending: (f64, f64),
}

/// How far the overview has scrolled one row sideways, in display units (its tiles are
/// drawn that much further left).
#[derive(Debug, Clone, Copy)]
struct RowScroll {
    value: f64,
    anim: Option<Animation>,
}

impl RowScroll {
    fn at(&self, now: Duration) -> f64 {
        self.anim.map_or(self.value, |a| a.value(now))
    }
}

/// What's under the pointer in the overview.
struct OverviewHit {
    ws: WsId,
    /// The window there, with the view it's drawn in.
    window: Option<(Window, WsView)>,
}

#[derive(Debug)]
struct OverviewGesture {
    tracker: SwipeTracker,
    start: f64,
    emulated: bool,
    last_event: Duration,
}

#[derive(Debug)]
struct Press {
    pos: Point<f64, Logical>,
    ws: Option<WsId>,
    window: Option<Window>,
    /// Pointer offset from the window's content origin, in unscaled logical px.
    grab: Point<f64, Logical>,
    dragging: bool,
}

#[derive(Debug, Default)]
pub struct Overview {
    open: bool,
    progress: Option<Animation>,
    gesture: Option<OverviewGesture>,
    center: (f64, f64),
    center_anim: (Option<Animation>, Option<Animation>),
    /// The selected workspace (the current one when the overview opens).
    pub selected: WsId,
    press: Option<Press>,
    /// Two/three-finger pan in progress.
    pan: Option<Pan>,
    /// Workspaces sliding to their new places (see [`XrossState::reflow`]), by id:
    /// offsets in display units, animating to 0.
    shifts: HashMap<WsId, (Animation, Animation)>,
    /// Rows scrolled sideways in the overview, by row index. Horizontal moves scroll only
    /// the selected row, and each row keeps its scroll until the overview closes or the
    /// layout changes (then it's folded into `shifts`, see `flatten_row_scrolls`).
    row_scroll: HashMap<usize, RowScroll>,
    /// While dragging a window: the screen edge the pointer rests at, and a counter so
    /// a stale edge timer can tell it's been replaced.
    edge: Option<Dir>,
    edge_gen: u64,
}

/// Per-frame transform parameters.
struct Frame {
    p: f64,
    scale: f64,
    spacing: (f64, f64),
    center: (f64, f64),
    out_size: Size<f64, Logical>,
}

impl XrossState {
    pub fn overview_progress(&self, now: Duration) -> f64 {
        let ov = &self.overview;
        if let Some(g) = &ov.gesture {
            let raw = g.start + if g.tracker.axis() == Some(Axis::Y) { g.tracker.offset() } else { 0.0 };
            return match raw {
                r if r > 1.0 => 1.0 + swipe::rubber_band(r - 1.0),
                r if r < 0.0 => swipe::rubber_band(r),
                r => r,
            };
        }
        ov.progress.map_or(if ov.open { 1.0 } else { 0.0 }, |a| a.value(now))
    }

    /// Whether the overview is on screen at all (open, opening, closing or being swiped).
    pub fn overview_active(&self) -> bool {
        self.overview.open || self.overview.gesture.is_some() || self.overview.progress.is_some()
    }

    /// Whether the overview owns input (fully open or opening).
    pub fn overview_open(&self) -> bool {
        self.overview.open
    }

    fn overview_center(&self, now: Duration) -> (f64, f64) {
        let ov = &self.overview;
        (ov.center_anim.0.map_or(ov.center.0, |a| a.value(now)), ov.center_anim.1.map_or(ov.center.1, |a| a.value(now)))
    }

    fn set_center_target(&mut self, to: (f64, f64)) {
        let now = self.start_time.elapsed();
        let cur = self.overview_center(now);
        let ov = &mut self.overview;
        ov.center_anim = (
            Some(
                ov.center_anim.0.map_or(Animation::new(cur.0, to.0, 0.0, pan_spring(), now), |a| a.retarget(to.0, now)),
            ),
            Some(
                ov.center_anim.1.map_or(Animation::new(cur.1, to.1, 0.0, pan_spring(), now), |a| a.retarget(to.1, now)),
            ),
        );
        ov.center = to;
    }

    fn frame(&self, now: Duration) -> Frame {
        let p = self.overview_progress(now);
        let pc = p.clamp(0.0, 1.0);
        let out = self.output_rect().size.to_f64();
        let scale = 1.0 - (1.0 - crate::config::current().overview.scale) * p;
        let gap = WORKSPACE_GAP as f64 * (1.0 - pc) + crate::config::current().overview.gap * pc;
        // Where the zoom ends up at p = 0: the camera, except while swiping the open
        // overview closed, which lands on the selected workspace.
        let home = if self.overview.open && self.overview.gesture.is_some() {
            self.drawn_at(self.selected_ws(), now).unwrap_or_else(|| self.camera_pos(now))
        } else {
            self.camera_pos(now)
        };
        let ovc = self.overview_center(now);
        let center = (home.0 + (ovc.0 - home.0) * pc, home.1 + (ovc.1 - home.1) * pc);
        Frame { p, scale, spacing: (out.w * scale + gap, out.h * scale + gap), center, out_size: out }
    }

    /// Where `window`'s content is drawn in its overview tile, in its workspace's own
    /// (unscaled, global) coordinates like [`Self::rendered_rect`] (`real` is that rect):
    /// splayed apart from the others as the overview opens. Also returns how much it
    /// is shrunk compared to `real`, for scaling its title bar to match.
    pub fn overview_window_rect(
        &self,
        window: &Window,
        real: Rectangle<f64, Logical>,
        now: Duration,
    ) -> (Rectangle<f64, Logical>, f64) {
        let p = self.overview_progress(now).clamp(0.0, 1.0);
        let Some(ws) = workspace_of(window).filter(|_| p > 0.0) else { return (real, 1.0) };
        let Some(target) = self.splayed(ws, now).into_iter().find(|(w, _)| w == window).map(|(_, r)| r) else {
            return (real, 1.0);
        };
        let rect = splay::lerp(real, target, p);
        (rect, rect.size.w / real.size.w.max(1.0))
    }

    /// The fully splayed content rects of workspace `ws`'s windows (see [`splay`]):
    /// laid out by their frames (title bars included), inside the screen with a margin.
    fn splayed(&self, ws: WsId, now: Duration) -> Vec<(Window, Rectangle<f64, Logical>)> {
        let title = |w: &Window| if has_ssd(w) { ssd::TITLE_HEIGHT as f64 } else { 0.0 };
        let windows: Vec<(Window, Rectangle<f64, Logical>)> = self
            .space
            .elements()
            .filter(|w| workspace_of(w) == Some(ws))
            .filter_map(|w| self.rendered_rect(w, now).map(|r| (w.clone(), r)))
            .collect();
        let frames: Vec<_> = windows
            .iter()
            .map(|(w, r)| Rectangle::new(r.loc - Point::from((0.0, title(w))), r.size + Size::from((0.0, title(w)))))
            .collect();
        let screen = self.output_rect().to_f64();
        let config = crate::config::current();
        let margin = config.overview.window_margin.min(screen.size.w.min(screen.size.h) / 4.0);
        let area = Rectangle::new(
            screen.loc + Point::from((margin, margin)),
            screen.size - Size::from((2.0 * margin, 2.0 * margin)),
        );
        let placed = splay::splay(&frames, area, config.overview.window_gap);
        windows
            .into_iter()
            .zip(frames.iter().zip(placed))
            .map(|((w, _), (frame, to))| {
                // Back from the frame to the content below its (equally shrunk) title bar.
                let k = to.size.w / frame.size.w.max(1.0);
                let t = title(&w) * k;
                (w, Rectangle::new(to.loc + Point::from((0.0, t)), to.size - Size::from((0.0, t))))
            })
            .collect()
    }

    /// Corner radius of the overview tiles this frame (logical px): `overview.corner_radius`
    /// once open, easing to square as the overview closes onto a full-size workspace.
    pub fn overview_tile_radius(&self, now: Duration) -> f64 {
        crate::config::current().overview.corner_radius * self.overview_progress(now).clamp(0.0, 1.0)
    }

    fn shift_of(&self, id: WsId, now: Duration) -> (f64, f64) {
        self.overview.shifts.get(&id).map_or((0.0, 0.0), |(x, y)| (x.value(now), y.value(now)))
    }

    /// The display coords moved by `d` (see [`Self::reflow`]): keep the overview centre
    /// over the same workspaces.
    pub(super) fn shift_overview(&mut self, d: (f64, f64)) {
        let now = self.start_time.elapsed();
        let ov = &mut self.overview;
        ov.center = (ov.center.0 + d.0, ov.center.1 + d.1);
        let shift = |a: Option<Animation>, by: f64| {
            a.map(|a| Animation::new(a.value(now) + by, a.to() + by, a.velocity(now), pan_spring(), now))
        };
        ov.center_anim = (shift(ov.center_anim.0, d.0), shift(ov.center_anim.1, d.1));
    }

    /// Workspaces moved to new display coords, each `d` away from where it's drawn now:
    /// slide them over instead of jumping (see [`Self::reflow`]).
    pub(super) fn slide_workspaces(&mut self, slides: &[(WsId, (f64, f64))]) {
        let now = self.start_time.elapsed();
        for &(id, d) in slides {
            let (sx, sy) = self.shift_of(id, now);
            let (dx, dy) = (d.0 + sx, d.1 + sy);
            self.overview.shifts.insert(
                id,
                (Animation::new(dx, 0.0, 0.0, pan_spring(), now), Animation::new(dy, 0.0, 0.0, pan_spring(), now)),
            );
        }
    }

    fn tile_rect(f: &Frame, coord: (f64, f64)) -> Rectangle<f64, Logical> {
        let size = Size::from((f.out_size.w * f.scale, f.out_size.h * f.scale));
        let cx = f.out_size.w / 2.0 + (coord.0 - f.center.0) * f.spacing.0;
        let cy = f.out_size.h / 2.0 + (coord.1 - f.center.1) * f.spacing.1;
        Rectangle::new((cx - size.w / 2.0, cy - size.h / 2.0).into(), size)
    }

    /// How far row `row` is scrolled sideways in the overview right now.
    fn row_scroll_at(&self, row: usize, now: Duration) -> f64 {
        self.overview.row_scroll.get(&row).map_or(0.0, |s| s.at(now))
    }

    /// Where a workspace is drawn this frame, in display units: its display position,
    /// plus any slide, minus its row's sideways scroll.
    fn drawn(&self, p: Pos, id: WsId, now: Duration) -> (f64, f64) {
        let (x, y) = self.workspaces.display(p);
        let (sx, sy) = self.shift_of(id, now);
        (x as f64 + sx - self.row_scroll_at(p.row, now), y as f64 + sy)
    }

    fn drawn_at(&self, id: WsId, now: Duration) -> Option<(f64, f64)> {
        self.ws_pos(id).map(|p| self.drawn(p, id, now))
    }

    /// The selected workspace, or the current one if it's gone.
    fn selected_ws(&self) -> WsId {
        let s = self.overview.selected;
        if self.ws_pos(s).is_some() { s } else { self.current_ws() }
    }

    fn display_f(c: Coord) -> (f64, f64) {
        (c.0 as f64, c.1 as f64)
    }

    /// Workspaces on screen this frame (output-local rects), the empty ones included.
    pub fn workspace_views(&self, now: Duration) -> Vec<WsView> {
        let f = self.frame(now);
        let screen = Rectangle::from_size(f.out_size);
        self.workspaces
            .iter()
            .filter_map(|(p, ws)| {
                let rect = Self::tile_rect(&f, self.drawn(p, ws.id, now));
                rect.overlaps(screen).then_some(WsView {
                    id: Some(ws.id),
                    coord: self.workspaces.display(p),
                    rect,
                    scale: f.scale,
                })
            })
            .collect()
    }

    /// The selection ring's rect, when the overview shows.
    pub fn selection_rect(&self, now: Duration) -> Option<Rectangle<f64, Logical>> {
        let f = self.frame(now);
        if f.p <= 0.0 {
            return None;
        }
        Some(Self::tile_rect(&f, self.drawn_at(self.selected_ws(), now)?))
    }

    /// Fold every row's sideways scroll into its workspaces' slides and clear it, so the
    /// layout can change (or the overview close) without anything jumping: they slide
    /// from where they're drawn to their display positions.
    pub(super) fn flatten_row_scrolls(&mut self) {
        let now = self.start_time.elapsed();
        let scrolls: Vec<(usize, f64)> = self.overview.row_scroll.drain().map(|(row, s)| (row, s.at(now))).collect();
        let mut slides = Vec::new();
        for (row, s) in scrolls {
            if s.abs() < 1e-6 {
                continue;
            }
            for (p, ws) in self.workspaces.iter() {
                if p.row == row {
                    slides.push((ws.id, (-s, 0.0)));
                }
            }
        }
        self.slide_workspaces(&slides);
    }

    /// Scroll row `row` so the column at display x `to` sits in the middle.
    fn scroll_row_to(&mut self, row: usize, to: f64, velocity: f64) {
        let now = self.start_time.elapsed();
        let from = self.row_scroll_at(row, now);
        if (from - to).abs() < 1e-6 && velocity == 0.0 {
            return;
        }
        let anim = Animation::new(from, to, velocity, pan_spring(), now);
        self.overview.row_scroll.insert(row, RowScroll { value: to, anim: Some(anim) });
    }

    /// The workspace in row `row` drawn nearest to x `at` (display units, scroll
    /// included); the middle of the screen is x 0.
    fn nearest_in_row(&self, row: usize, at: f64) -> Option<WsId> {
        let now = self.start_time.elapsed();
        let scroll = self.row_scroll_at(row, now);
        (0..self.workspaces.row_len(row))
            .map(|col| Pos { row, col })
            .min_by(|a, b| {
                let d = |p: &Pos| (self.workspaces.display(*p).0 as f64 - scroll - at).abs();
                d(a).total_cmp(&d(b))
            })
            .and_then(|p| self.workspaces.get(p))
            .map(|ws| ws.id)
    }

    /// Toggling it closed goes to the selected workspace (Esc is the way to back out).
    pub fn toggle_overview(&mut self) {
        if self.overview.open { self.close_overview(Some(self.overview.selected)) } else { self.open_overview() }
    }

    pub fn open_overview(&mut self) {
        let now = self.start_time.elapsed();
        self.switcher_cancel();
        let p = self.overview_progress(now);
        if !self.overview_active() {
            // Workspaces emptied in the background go now, before the overview shows them.
            self.prune_workspaces();
            // Start from wherever the camera is, then glide to centre the current one.
            let cam = self.camera_pos(now);
            self.overview.center = cam;
            self.overview.center_anim = (None, None);
        }
        self.overview.selected = self.current_ws();
        self.overview.open = true;
        self.overview.progress = Some(Animation::new(p, 1.0, 0.0, overview_spring(), now));
        self.set_center_target(Self::display_f(self.current_display()));
        self.refresh_pointer_focus();
        tracing::debug!("overview open");
    }

    /// Leave the overview, optionally going to workspace `target`.
    pub fn close_overview(&mut self, target: Option<WsId>) {
        let now = self.start_time.elapsed();
        let p = self.overview_progress(now);
        // Rows scrolled sideways slide back as it closes.
        self.flatten_row_scrolls();
        if let Some(to) = target
            && to != self.current_ws()
        {
            self.enter_workspace_id(to);
        }
        // The normal view should land exactly on the current workspace.
        self.settle_camera();
        self.set_center_target(Self::display_f(self.current_display()));
        self.overview.open = false;
        self.overview.press = None;
        self.overview.edge = None;
        self.overview.progress = Some(Animation::new(p, 0.0, 0.0, overview_spring(), now));
        self.refresh_pointer_focus();
        tracing::debug!(?target, "overview close");
    }

    /// Per-frame: retire finished animations.
    pub fn tick_overview(&mut self) {
        self.tick_prewarm();
        let now = self.start_time.elapsed();
        let ov = &mut self.overview;
        if ov.progress.is_some_and(|a| a.is_done(now)) {
            ov.progress = None;
        }
        if ov.center_anim.0.is_some_and(|a| a.is_done(now)) {
            ov.center_anim.0 = None;
        }
        if ov.center_anim.1.is_some_and(|a| a.is_done(now)) {
            ov.center_anim.1 = None;
        }
        ov.shifts.retain(|_, (x, y)| !(x.is_done(now) && y.is_done(now)));
        for s in ov.row_scroll.values_mut() {
            if s.anim.is_some_and(|a| a.is_done(now)) {
                s.anim = None;
            }
        }
    }

    /// Select workspace `id`: scroll its row so it's in the middle, and glide the view
    /// to its row.
    fn select(&mut self, id: WsId) {
        self.overview.selected = id;
        let Some(p) = self.ws_pos(id) else { return };
        let (x, y) = self.workspaces.display(p);
        self.scroll_row_to(p.row, x as f64, 0.0);
        self.set_center_target((0.0, y as f64));
    }

    /// The workspace next to the selected one in `dir`: along its row, or for up and
    /// down, the one drawn in the middle of the next row (each row keeps its scroll).
    fn overview_neighbour(&self, dir: Dir) -> Option<WsId> {
        let from = self.ws_pos(self.selected_ws())?;
        match dir {
            Dir::Left | Dir::Right => {
                let to = self.workspaces.step_in_row(from, dir)?;
                self.workspaces.get(to).map(|ws| ws.id)
            }
            Dir::Up => self.nearest_in_row(from.row.checked_sub(1)?, 0.0),
            Dir::Down => {
                let row = from.row + 1;
                (row < self.workspaces.row_count()).then(|| self.nearest_in_row(row, 0.0)).flatten()
            }
        }
    }

    // --- Keyboard ---

    /// A key while the overview is open. Returns whether it was used.
    pub fn overview_key(&mut self, sym: smithay::input::keyboard::Keysym) -> bool {
        use smithay::input::keyboard::Keysym;
        let dir = match sym {
            Keysym::Left => Some(Dir::Left),
            Keysym::Right => Some(Dir::Right),
            Keysym::Up => Some(Dir::Up),
            Keysym::Down => Some(Dir::Down),
            _ => None,
        };
        if let Some(dir) = dir {
            if let Some(to) = self.overview_neighbour(dir) {
                self.select(to);
            }
            return true;
        }
        match sym {
            Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                self.overview_close_pending = Some(Some(self.overview.selected));
                true
            }
            Keysym::Escape => {
                self.overview_close_pending = Some(None);
                true
            }
            _ => false,
        }
    }

    // --- Pointer ---

    /// What's under a global position: the workspace, and the window there.
    fn overview_hit(&self, pos: Point<f64, Logical>) -> Option<OverviewHit> {
        let now = self.start_time.elapsed();
        let local = pos - self.output_rect().loc.to_f64();
        for view in self.workspace_views(now) {
            if !view.rect.contains(local) {
                continue;
            }
            let id = view.id?;
            // Back into the workspace's own (unscaled, global) coordinates.
            let inner = (local - view.rect.loc).downscale(view.scale) + self.output_rect().loc.to_f64();
            let window = self
                .space
                .elements()
                .rev()
                .filter(|w| workspace_of(w) == Some(id))
                .find(|w| {
                    self.rendered_rect(w, now).is_some_and(|real| {
                        let (mut r, k) = self.overview_window_rect(w, real, now);
                        if has_ssd(w) {
                            r.loc.y -= ssd::TITLE_HEIGHT as f64 * k;
                            r.size.h += ssd::TITLE_HEIGHT as f64 * k;
                        }
                        r.contains(inner)
                    })
                })
                .cloned();
            return Some(OverviewHit { ws: id, window: window.map(|w| (w, view)) });
        }
        None
    }

    pub fn overview_button(&mut self, pressed: bool, pos: Point<f64, Logical>) {
        let now = self.start_time.elapsed();
        if pressed {
            let hit = self.overview_hit(pos);
            let (ws, window) = match hit {
                Some(OverviewHit { ws, window }) => (Some(ws), window),
                None => (None, None),
            };
            let grab = match &window {
                Some((w, view)) => {
                    let local = pos - self.output_rect().loc.to_f64();
                    let inner = (local - view.rect.loc).downscale(view.scale) + self.output_rect().loc.to_f64();
                    self.rendered_rect(w, now)
                        .map_or(Point::default(), |real| inner - self.overview_window_rect(w, real, now).0.loc)
                }
                None => Point::default(),
            };
            self.overview.press = Some(Press { pos, ws, window: window.map(|(w, _)| w), grab, dragging: false });
            return;
        }

        let target = self.overview_hit(pos).map(|h| h.ws);
        let Some(press) = self.overview.press.take() else { return };
        self.overview.edge = None;
        if press.dragging {
            if let (Some(window), Some(to)) = (press.window, target) {
                self.drop_window(&window, to);
            }
        } else if let Some(id) = target
            && target == press.ws
        {
            // A click: go there (focusing the clicked window, if any).
            self.overview_close_pending = Some(Some(id));
            self.overview_focus_pending = press.window;
        } else if press.ws.is_none() && target.is_none() {
            // Clicking the background leaves, to the selected workspace.
            self.overview_close_pending = Some(Some(self.overview.selected));
        }
    }

    pub fn overview_motion(&mut self, pos: Point<f64, Logical>) {
        if let Some(press) = self.overview.press.as_mut()
            && press.window.is_some()
            && !press.dragging
        {
            let d = pos - press.pos;
            press.dragging = d.x.hypot(d.y) > DRAG_THRESHOLD;
        }
        let dragging = self.overview.press.as_ref().is_some_and(|p| p.dragging);
        let edge = if dragging { self.edge_at(pos) } else { None };
        if edge != self.overview.edge {
            self.overview.edge = edge;
            self.overview.edge_gen += 1;
            if let Some(dir) = edge {
                self.arm_edge_scroll(dir);
            }
        }
    }

    /// The screen edge `pos` is next to, if any (left and right win over top and bottom).
    fn edge_at(&self, pos: Point<f64, Logical>) -> Option<Dir> {
        let screen = self.output_rect().to_f64();
        let p = pos - screen.loc;
        if p.x < EDGE_ZONE {
            Some(Dir::Left)
        } else if p.x > screen.size.w - EDGE_ZONE {
            Some(Dir::Right)
        } else if p.y < EDGE_ZONE {
            Some(Dir::Up)
        } else if p.y > screen.size.h - EDGE_ZONE {
            Some(Dir::Down)
        } else {
            None
        }
    }

    /// Scroll one workspace towards `dir` after a moment, and keep going while the
    /// dragged window stays at that edge.
    fn arm_edge_scroll(&mut self, dir: Dir) {
        let generation = self.overview.edge_gen;
        let res = self.loop_handle.insert_source(Timer::from_duration(EDGE_DWELL), move |_, _, state| {
            let ov = &state.overview;
            let still =
                ov.edge == Some(dir) && ov.edge_gen == generation && ov.press.as_ref().is_some_and(|p| p.dragging);
            if !still || !state.overview.open {
                return TimeoutAction::Drop;
            }
            if let Some(to) = state.overview_neighbour(dir) {
                tracing::debug!(?dir, "overview edge scroll");
                state.select(to);
            }
            TimeoutAction::ToDuration(EDGE_REPEAT)
        });
        if let Err(err) = res {
            tracing::warn!(%err, "failed to arm the overview edge scroll");
        }
    }

    /// The window being dragged and where its content goes (output-local), if any.
    pub fn dragged_window(&self, now: Duration) -> Option<(Window, Rectangle<f64, Logical>, f64)> {
        let press = self.overview.press.as_ref().filter(|p| p.dragging)?;
        let window = press.window.clone()?;
        let f = self.frame(now);
        let real = self.rendered_rect(&window, now)?;
        let (rect, k) = self.overview_window_rect(&window, real, now);
        let pointer = self.seat.get_pointer()?.current_location() - self.output_rect().loc.to_f64();
        let loc = pointer - press.grab.upscale(f.scale);
        Some((window, Rectangle::new(loc, rect.size.upscale(f.scale)), f.scale * k))
    }

    pub fn is_dragged(&self, window: &Window) -> bool {
        self.overview.press.as_ref().is_some_and(|p| p.dragging && p.window.as_ref() == Some(window))
    }

    /// Move a window to a workspace (an empty one at a row's end, or in the empty row
    /// above or below, starts new work there), then tidy up: a workspace it leaves empty
    /// goes, and a new empty end or row appears where needed.
    fn drop_window(&mut self, window: &Window, to: WsId) {
        if !window.alive() || workspace_of(window) == Some(to) {
            return;
        }
        tracing::debug!(to, "overview drop");
        self.transfer_window(window, to);
        self.overview.selected = to;
        self.prune_workspaces();
    }

    /// Pan the map by `dx, dy` of finger travel (touchpad units or scroll pixels; see
    /// `gestures.overview_swipe_px_per_workspace`). Content follows the fingers. A pan sticks
    /// to one axis, picked once it has moved [`PAN_LOCK_PX`].
    /// The selection follows the workspace nearest the centre; on release,
    /// [`Self::overview_pan_end`] snaps onto one. With `idle`, it also snaps after that
    /// long without movement (for sources that may never say the fingers lifted).
    pub fn overview_pan(&mut self, dx: f64, dy: f64, idle: Option<Duration>) {
        let now = self.start_time.elapsed();
        let starting = self.overview.pan.is_none();
        let pan = self.overview.pan.get_or_insert_with(Pan::default);
        pan.last_event = now;
        let (dx, dy) = match pan.axis {
            Some(Axis::X) => (dx, 0.0),
            Some(Axis::Y) => (0.0, dy),
            None => {
                pan.pending = (pan.pending.0 + dx, pan.pending.1 + dy);
                let (ax, ay) = (pan.pending.0.abs(), pan.pending.1.abs());
                if ax.max(ay) < PAN_LOCK_PX {
                    (0.0, 0.0)
                } else if ax >= ay {
                    pan.axis = Some(Axis::X);
                    (pan.pending.0, 0.0)
                } else {
                    pan.axis = Some(Axis::Y);
                    (0.0, pan.pending.1)
                }
            }
        };
        let axis = pan.axis;

        // `gestures.overview_swipe_px_per_workspace` of travel moves one workspace.
        let per = crate::config::current().gestures.overview_swipe_px_per_workspace.max(1.0);
        let sample = match axis {
            // Sideways: only the selected workspace's row scrolls.
            Some(Axis::X) => self.ws_pos(self.selected_ws()).map(|p| {
                let to = self.row_scroll_at(p.row, now) + dx / per;
                self.overview.row_scroll.insert(p.row, RowScroll { value: to, anim: None });
                if let Some(id) = self.nearest_in_row(p.row, 0.0) {
                    self.overview.selected = id;
                }
                to
            }),
            // Up and down: between rows, each drawn with its own scroll.
            Some(Axis::Y) => {
                let cur = self.overview_center(now);
                let to = (cur.0, cur.1 + dy / per);
                self.overview.center_anim = (None, None);
                self.overview.center = to;
                let row = self.nearest_row(to.1);
                if let Some(id) = row.and_then(|r| self.nearest_in_row(r, 0.0)) {
                    self.overview.selected = id;
                }
                Some(to.1)
            }
            None => None,
        };
        if let (Some(pan), Some(v)) = (self.overview.pan.as_mut(), sample) {
            pan.history.push((now, v));
            pan.history.retain(|(t, _)| now.saturating_sub(*t) <= PAN_VELOCITY_WINDOW);
        }
        if let Some(limit) = idle.filter(|_| starting) {
            let res = self.loop_handle.insert_source(Timer::from_duration(limit), move |_, _, state| {
                match &state.overview.pan {
                    Some(p) => {
                        let idle = state.start_time.elapsed().saturating_sub(p.last_event);
                        if idle >= limit {
                            state.overview_pan_end();
                            TimeoutAction::Drop
                        } else {
                            TimeoutAction::ToDuration(limit - idle)
                        }
                    }
                    None => TimeoutAction::Drop,
                }
            });
            if let Err(err) = res {
                tracing::warn!(%err, "failed to arm the overview pan timer");
            }
        }
    }

    /// How long a scroll pan may pause before it snaps: libinput sends a scroll-stop
    /// when the fingers lift, so the TTY only needs a fallback; nested may get no stop.
    pub fn overview_pan_idle(&self) -> Duration {
        if self.udev.is_some() { PAN_IDLE_FALLBACK } else { PAN_IDLE }
    }

    /// Fingers lifted: coast by the release velocity and settle on the nearest workspace.
    pub fn overview_pan_end(&mut self) {
        let Some(pan) = self.overview.pan.take() else { return };
        let Some(axis) = pan.axis else { return };
        let now = self.start_time.elapsed();
        let velocity = match (pan.history.first(), pan.history.last()) {
            (Some((t0, a)), Some((t1, b))) if t1 > t0 => {
                // At least a frame, so a burst of events can't fake a huge flick.
                let dt = (*t1 - *t0).as_secs_f64().max(PAN_MIN_DT);
                ((b - a) / dt).clamp(-PAN_MAX_SPEED, PAN_MAX_SPEED)
            }
            _ => 0.0,
        };
        match axis {
            Axis::X => {
                // Settle the row on the workspace it would coast to.
                let Some(p) = self.ws_pos(self.selected_ws()) else { return };
                let projected = velocity * PAN_PROJECTION_S;
                let Some(target) = self.nearest_in_row(p.row, projected) else { return };
                let Some(tp) = self.ws_pos(target) else { return };
                tracing::debug!(velocity, target, "overview pan snap (row)");
                self.overview.selected = target;
                self.scroll_row_to(p.row, self.workspaces.display(tp).0 as f64, velocity);
            }
            Axis::Y => {
                let cur = self.overview_center(now);
                let Some(row) = self.nearest_row(cur.1 + velocity * PAN_PROJECTION_S) else { return };
                let Some(target) = self.nearest_in_row(row, 0.0) else { return };
                tracing::debug!(velocity, target, "overview pan snap");
                self.overview.selected = target;
                self.overview.center = (0.0, row as f64);
                self.overview.center_anim = (
                    Some(Animation::new(cur.0, 0.0, 0.0, pan_spring(), now)),
                    Some(Animation::new(cur.1, row as f64, velocity, pan_spring(), now)),
                );
            }
        }
    }

    /// A mouse wheel notch: one workspace that way.
    pub fn overview_wheel_step(&mut self, dir: Dir) {
        if let Some(to) = self.overview_neighbour(dir) {
            self.select(to);
        }
    }

    /// The row nearest to y `at` (display units).
    fn nearest_row(&self, at: f64) -> Option<usize> {
        let n = self.workspaces.row_count();
        (n > 0).then(|| (at.round().max(0.0) as usize).min(n - 1))
    }

    // --- 4-finger swipe ---

    pub fn overview_gesture_begin(&mut self, emulated: bool) {
        let now = self.start_time.elapsed();
        let start = self.overview_progress(now).clamp(0.0, 1.0);
        if !self.overview_active() {
            self.prune_workspaces();
            let cam = self.camera_pos(now);
            self.overview.center = cam;
            self.overview.center_anim = (None, None);
            self.overview.selected = self.current_ws();
            self.set_center_target(Self::display_f(self.current_display()));
            self.switcher_cancel();
        }
        self.overview.progress = None;
        self.overview.gesture =
            Some(OverviewGesture { tracker: SwipeTracker::default(), start, emulated, last_event: now });
        if emulated {
            let res = self.loop_handle.insert_source(Timer::from_duration(EMULATED_IDLE), |_, _, state| {
                match &state.overview.gesture {
                    Some(g) if g.emulated => {
                        let idle = state.start_time.elapsed().saturating_sub(g.last_event);
                        if idle >= EMULATED_IDLE {
                            state.overview_gesture_end(false);
                            TimeoutAction::Drop
                        } else {
                            TimeoutAction::ToDuration(EMULATED_IDLE - idle)
                        }
                    }
                    _ => TimeoutAction::Drop,
                }
            });
            if let Err(err) = res {
                tracing::warn!(%err, "failed to arm the emulated overview swipe timer");
            }
        }
    }

    pub fn overview_gesture_update(&mut self, dx: f64, dy: f64) {
        let now = self.start_time.elapsed();
        if let Some(g) = self.overview.gesture.as_mut() {
            g.last_event = now;
            g.tracker.update(dx, dy, now);
        }
    }

    pub fn overview_gesture_end(&mut self, cancelled: bool) {
        let now = self.start_time.elapsed();
        let p = self.overview_progress(now);
        let Some(g) = self.overview.gesture.take() else { return };
        let velocity = if g.tracker.axis() == Some(Axis::Y) { g.tracker.velocity() } else { 0.0 };
        let open = if cancelled { g.start >= 0.5 } else { p.clamp(0.0, 1.0) + velocity * 0.15 > 0.5 };
        tracing::debug!(p, velocity, open, "overview swipe released");
        if open {
            self.overview.open = true;
            self.overview.progress = Some(Animation::new(p, 1.0, velocity, overview_spring(), now));
            self.refresh_pointer_focus();
        } else {
            self.overview.open = true; // so close_overview runs its full path
            // Land on the selected workspace (the current one, if it was opening).
            self.close_overview(Some(self.overview.selected));
            self.overview.progress = Some(Animation::new(p, 0.0, velocity, overview_spring(), now));
        }
    }

    pub fn overview_gesture_active(&self) -> bool {
        self.overview.gesture.is_some()
    }

    pub fn overview_gesture_emulated(&self) -> bool {
        self.overview.gesture.as_ref().is_some_and(|g| g.emulated)
    }

    /// Run deferred overview actions (they change keyboard focus, so they can't run
    /// inside the keyboard filter or mid-button-handling).
    pub fn run_overview_pending(&mut self) {
        if self.is_locked() {
            self.launch_typing = None;
            self.overview_toggle_pending = false;
            self.overview_close_pending = None;
            self.overview_focus_pending = None;
            return;
        }
        if std::mem::take(&mut self.overview_toggle_pending) {
            self.toggle_overview();
        }
        if let Some(target) = self.overview_close_pending.take() {
            if self.overview.open {
                self.close_overview(target);
            }
            if let Some(w) = self.overview_focus_pending.take()
                && w.alive()
                && self.is_visible(&w)
            {
                self.focus_window(Some(&w), SERIAL_COUNTER.next_serial());
            }
        }
        // Type-to-launch: the overview has closed; start the launcher.
        self.arm_launch_typing();
    }
}
