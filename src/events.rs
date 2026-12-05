//! An event stream for bars and widgets (quickshell, eww, waybar custom modules, ...):
//! connect to the stream socket at `$XROSS_EVENTS_SOCKET` (or run `xross events`) and
//! read one JSON object per line.
//!
//! - `{"event":"workspaces", ...}`: the whole workspace layout. Sent when you connect,
//!   then whenever it changes (switches, reordering, windows opening, closing or
//!   moving between workspaces):
//!   ```json
//!   {"event":"workspaces","current":{"x":1,"y":0,"id":3},
//!    "workspaces":[
//!      {"id":1,"x":0,"y":0,"windows":2,"current":false},
//!      {"id":3,"x":1,"y":0,"windows":1,"current":true}]}
//!   ```
//!   Workspaces sit on a grid (x to the right, y down) and are listed row by row.
//!   Coordinates never change on their own, so they can be negative and have gaps.
//!   Only workspaces with windows are listed, plus the current one even when it's
//!   empty (`"windows":0`). The empty tiles the overview shows around them are every
//!   unlisted coordinate directly left, right, above or below a workspace with windows.
//! - `{"event":"workspace-osd"}`: a moment to show a workspace indicator, where the
//!   built-in minimap would appear: after a switch, a refused move, or a reorder.
//!
//! Commands go the other way through `xross msg` (e.g. `xross msg workspace 2`).

use std::{
    collections::HashMap,
    io::{ErrorKind, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
};

use smithay::reexports::calloop::{Interest, Mode, PostAction, generic::Generic};

use crate::{
    shell::workspace::{WsId, workspace_of},
    state::XrossState,
};

pub const EVENTS_ENV: &str = "XROSS_EVENTS_SOCKET";

#[derive(Default)]
pub struct Events {
    clients: Vec<UnixStream>,
    /// The last workspace layout sent, to send only changes.
    last: String,
    /// A `workspace-osd` event is due.
    pub osd_pending: bool,
}

/// Bind the socket and export its path; returns the path so it can be removed on exit.
pub fn init(state: &mut XrossState) -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")?;
    let path = Path::new(&dir).join(format!("xross-{}.events.sock", state.socket_name.to_string_lossy()));
    let _ = std::fs::remove_file(&path);
    let listener = match UnixListener::bind(&path).and_then(|l| l.set_nonblocking(true).map(|_| l)) {
        Ok(l) => l,
        Err(err) => {
            tracing::warn!(?path, %err, "failed to bind the event socket");
            return None;
        }
    };
    let res = state.loop_handle.insert_source(Generic::new(listener, Interest::READ, Mode::Level), |_, l, state| {
        loop {
            match l.accept() {
                Ok((mut stream, _)) => {
                    let line = state.workspaces_event();
                    if stream.set_nonblocking(true).is_ok() && send(&mut stream, &line) {
                        state.events.clients.push(stream);
                        state.events.last = line;
                    }
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) => {
                    tracing::warn!(%err, "event socket error");
                    break;
                }
            }
        }
        Ok(PostAction::Continue)
    });
    if let Err(err) = res {
        tracing::warn!(%err, "failed to watch the event socket");
        return None;
    }
    unsafe { std::env::set_var(EVENTS_ENV, &path) };
    tracing::info!(?path, "event socket ready");
    Some(path)
}

/// Write one line; false if the client is gone or too slow to keep up (a line that
/// doesn't fit in the socket buffer would be cut, so such a client is dropped).
fn send(stream: &mut UnixStream, line: &str) -> bool {
    stream.write_all(line.as_bytes()).and_then(|_| stream.write_all(b"\n")).is_ok()
}

impl XrossState {
    /// The workspace layout as a `workspaces` event line (see the module docs).
    pub fn workspaces_event(&self) -> String {
        let (cx, cy) = self.workspaces.current();
        let cur_id = self.current_ws();
        let mut windows: HashMap<WsId, usize> = HashMap::new();
        for ws in self.space.elements().filter_map(workspace_of) {
            *windows.entry(ws).or_default() += 1;
        }
        let workspaces: Vec<String> = self
            .workspaces
            .iter()
            .filter_map(|((x, y), ws)| {
                let n = windows.get(&ws.id).copied().unwrap_or(0);
                let current = ws.id == cur_id;
                // Empty ones not yet pruned are left out, so they don't cause churn.
                (n > 0 || current)
                    .then(|| format!(r#"{{"id":{},"x":{x},"y":{y},"windows":{n},"current":{current}}}"#, ws.id))
            })
            .collect();
        format!(
            r#"{{"event":"workspaces","current":{{"x":{cx},"y":{cy},"id":{cur_id}}},"workspaces":[{}]}}"#,
            workspaces.join(",")
        )
    }

    /// Send what changed since last time (run after every event loop dispatch).
    pub fn publish_events(&mut self) {
        if self.events.clients.is_empty() {
            self.events.osd_pending = false;
            return;
        }
        let mut lines = Vec::new();
        let layout = self.workspaces_event();
        if layout != self.events.last {
            lines.push(layout.clone());
            self.events.last = layout;
        }
        if std::mem::take(&mut self.events.osd_pending) {
            lines.push(r#"{"event":"workspace-osd"}"#.to_string());
        }
        if !lines.is_empty() {
            self.events.clients.retain_mut(|c| lines.iter().all(|l| send(c, l)));
        }
    }
}

/// Client side of `xross events`: print the stream until xross goes away.
pub fn follow() -> Result<(), String> {
    let path =
        std::env::var_os(EVENTS_ENV).ok_or_else(|| format!("${EVENTS_ENV} is not set (run this inside xross)"))?;
    let mut stream = UnixStream::connect(&path).map_err(|e| format!("{}: {e}", Path::new(&path).display()))?;
    let mut out = std::io::stdout().lock();
    std::io::copy(&mut stream, &mut out).map_err(|e| e.to_string())?;
    Ok(())
}
