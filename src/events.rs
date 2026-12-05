//! An event stream for bars and widgets (quickshell, eww, waybar custom modules, ...):
//! connect to the stream socket at `$XROSS_EVENTS_SOCKET` (or run `xross events`) and
//! read one JSON object per line.
//!
//! - `{"event":"workspaces", ...}`: the whole workspace layout. Sent when you connect,
//!   then whenever it changes (switches, reordering, windows opening, closing or
//!   moving between workspaces):
//!   ```json
//!   {"event":"workspaces","current":{"row":0,"col":1,"id":3},
//!    "rows":[{"active":1,"workspaces":[
//!      {"id":1,"x":-1,"windows":2,"current":false},
//!      {"id":3,"x":0,"windows":1,"current":true}]}]}
//!   ```
//!   Rows are top to bottom, workspaces left to right. Empty workspaces are included
//!   (`"windows":0`): one at each end of every row with windows, plus an empty row at
//!   the top and bottom. `active` is the workspace the row remembers (where moving
//!   into it lands), and `x` is the column relative to it, which is how the overview
//!   and the built-in minimap line rows up.
//! - `{"event":"workspace-osd"}`: a moment to show a workspace indicator, where the
//!   built-in minimap would appear: after a switch, a refused move, or a reorder.
//!
//! Commands go the other way through `xross msg` (e.g. `xross msg workspace 2`).

use std::{
    io::{ErrorKind, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
};

use smithay::reexports::calloop::{Interest, Mode, PostAction, generic::Generic};

use crate::{shell::workspace::workspace_of, state::XrossState};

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
        let cur = self.workspaces.current();
        let cur_id = self.current_ws();
        let mut rows: Vec<(i64, Vec<String>)> = Vec::new();
        for (p, ws) in self.workspaces.iter() {
            let x = self.workspaces.display(p).0;
            if rows.len() <= p.row {
                rows.push((p.col as i64 - x as i64, Vec::new()));
            }
            let windows = self.space.elements().filter(|w| workspace_of(w) == Some(ws.id)).count();
            rows[p.row].1.push(format!(
                r#"{{"id":{},"x":{x},"windows":{windows},"current":{}}}"#,
                ws.id,
                ws.id == cur_id
            ));
        }
        let rows: Vec<String> = rows
            .into_iter()
            .map(|(active, wss)| format!(r#"{{"active":{active},"workspaces":[{}]}}"#, wss.join(",")))
            .collect();
        format!(
            r#"{{"event":"workspaces","current":{{"row":{},"col":{},"id":{cur_id}}},"rows":[{}]}}"#,
            cur.row,
            cur.col,
            rows.join(",")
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
