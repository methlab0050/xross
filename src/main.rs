#![allow(irrefutable_let_patterns)]

mod anim;
mod backend;
mod capture;
mod config;
mod cursor;
mod events;
mod focus;
mod grabs;
mod handlers;
mod input;
mod ipc;
mod layout;
mod render;
mod screenshot;
mod shaders;
mod shell;
mod signals;
mod state;
mod ui;

use input::binds::Profile;
use smithay::reexports::{calloop::EventLoop, wayland_server::Display};
use state::XrossState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Backend {
    Winit,
    Udev,
}

struct Args {
    backend: Backend,
    binds: Option<Profile>,
    command: Option<String>,
    scale: Option<f64>,
    config: Option<std::path::PathBuf>,
    log: Option<std::path::PathBuf>,
    /// Started as a login session (from a display manager).
    session: bool,
}

const USAGE: &str = "usage: xross [--session] [--backend winit|udev] [--binds dev|prod] [--scale FACTOR] [--config PATH] [--log PATH] [-c|--command CMD]\n       xross msg ACTION...   (run an action in the running xross, e.g. `xross msg workspace right`)\n       xross events          (follow workspace changes as JSON lines, for bars and widgets)";

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        backend: Backend::Winit,
        binds: None,
        command: None,
        scale: None,
        config: None,
        log: None,
        session: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{flag} needs a value\n{USAGE}"));
        match flag.as_str() {
            "--backend" => {
                args.backend = match value()?.as_str() {
                    "winit" => Backend::Winit,
                    "udev" => Backend::Udev,
                    other => return Err(format!("unknown backend '{other}'\n{USAGE}")),
                }
            }
            // A login session (the display manager's session entry): DRM/KMS, and the
            // session's environment is shared with systemd and D-Bus activated services.
            "--session" => {
                args.session = true;
                args.backend = Backend::Udev;
            }
            "--binds" => args.binds = Some(value()?.parse()?),
            "-c" | "--command" => args.command = Some(value()?),
            "--config" => args.config = Some(value()?.into()),
            "--log" => args.log = Some(value()?.into()),
            "--scale" => {
                let v = value()?;
                args.scale = Some(v.parse().map_err(|_| format!("invalid scale '{v}'"))?);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument '{other}'\n{USAGE}")),
        }
    }
    Ok(args)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Client mode: `xross msg snap left`.
    let argv: Vec<String> = std::env::args().skip(1).collect();
    // `xross events`: follow the event stream (for bars and widgets).
    if argv.first().map(String::as_str) == Some("events") {
        if let Err(err) = events::follow() {
            eprintln!("xross events: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("msg") {
        if let Err(err) = ipc::send(&argv[1..].join(" ")) {
            eprintln!("xross msg: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let args = parse_args()?;
    let log_path = init_logging(args.log.clone());

    // Nested runs inside GNOME, which grabs Super, so it defaults to the Alt-based dev
    // binds. The config can choose, and --binds overrides both.
    let profile = args.binds.unwrap_or(match args.backend {
        Backend::Winit => Profile::Dev,
        Backend::Udev => Profile::Prod,
    });

    let mut event_loop: EventLoop<XrossState> = EventLoop::try_new()?;
    let display: Display<XrossState> = Display::new()?;
    let mut state = XrossState::new(&mut event_loop, display, profile);
    // Termination signals take the same clean way out as the quit bind.
    if let Err(err) = signals::init(&state.loop_handle, state.loop_signal.clone()) {
        tracing::warn!(%err, "can't handle termination signals");
    }
    // Before the backend, so outputs come up with the configured scale.
    state.binds_override = args.binds;
    state.scale_override = args.scale;
    state.init_config(args.config.or_else(config::default_path));

    match args.backend {
        Backend::Winit => backend::winit::init_winit(&mut event_loop, &mut state)?,
        Backend::Udev => backend::udev::init_udev(&mut event_loop, &mut state)?,
    }

    tracing::info!(socket = ?state.socket_name, profile = ?state.bind_profile, log = ?log_path, "xross started");
    // Children (and anything spawned by binds) connect to us, not the host compositor,
    // and see xross as their desktop (also when nested, or started from a TTY, where the
    // inherited values describe something else).
    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", &state.socket_name);
        std::env::set_var("XDG_CURRENT_DESKTOP", "xross");
        std::env::set_var("XDG_SESSION_TYPE", "wayland");
    }

    // As a session, tell systemd and D-Bus where our display is, so portals and
    // D-Bus activated apps connect to us. Not for a run from a TTY next to another
    // session: that would point the shared user manager away from it.
    if args.session {
        state.pending_startup_commands.insert(
            0,
            // Then start xross-session.target, which brings up graphical-session.target
            // and the user services waiting for it (xdg-desktop-portal-gnome, ...).
            "dbus-update-activation-environment --systemd WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP \
             XDG_SESSION_TYPE XDG_SESSION_DESKTOP XCURSOR_THEME \
             && systemctl --user start xross-session.target"
                .into(),
        );
    }
    // Startup commands run once Xwayland is ready (or failed), so they inherit DISPLAY.
    state.pending_startup_commands.extend(args.command);
    let ipc_path = ipc::init(&mut state);
    let events_path = events::init(&mut state);
    state.start_xwayland();

    let res = event_loop.run(None, &mut state, |state| state.publish_events());
    tracing::info!("xross exiting");
    state.release_sockets();
    for path in [ipc_path, events_path].into_iter().flatten() {
        let _ = std::fs::remove_file(path);
    }
    if args.session {
        forget_session_environment();
    }
    res?;
    Ok(())
}

/// As a session we started xross-session.target and told the systemd user manager where
/// our display is; undo both, so graphical-session services stop and nothing started
/// after we're gone tries to connect to a dead socket. Bounded,
/// so a stuck user manager can't hold up the exit.
fn forget_session_environment() {
    // Stopping the target stops graphical-session.target and the services bound to it.
    run_bounded(&["--user", "stop", "xross-session.target"]);
    run_bounded(&[
        "--user",
        "unset-environment",
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_TYPE",
    ]);
}

/// `systemctl ARGS`, given up to a second.
fn run_bounded(args: &[&str]) {
    let child = std::process::Command::new("systemctl").args(args).stdin(std::process::Stdio::null()).spawn();
    let Ok(mut child) = child else { return };
    for _ in 0..20 {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Log to stdout and to a file (`--log PATH`, else `/xross/xross.log`).
/// The previous run's log is kept as `xross.log.old`. Returns the file's path.
fn init_logging(path: Option<std::path::PathBuf>) -> Option<std::path::PathBuf> {
    use tracing_subscriber::{EnvFilter, fmt, prelude::*};

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("xross=info,smithay=warn"));
    let file = path.or_else(default_log_path).and_then(|p| match open_log(&p) {
        Ok(f) => Some((p, f)),
        Err(err) => {
            eprintln!("xross: can't open log file {}: {err}", p.display());
            None
        }
    });
    let (log_path, file_layer) = match file {
        Some((p, f)) => (Some(p), Some(fmt::layer().with_ansi(false).with_writer(std::sync::Mutex::new(f)))),
        None => (None, None),
    };
    tracing_subscriber::registry().with(filter).with(fmt::layer()).with(file_layer).init();

    // A crash on the TTY would otherwise leave no trace once the screen is gone.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}\n{}", std::backtrace::Backtrace::force_capture());
        default_hook(info);
    }));
    log_path
}

fn default_log_path() -> Option<std::path::PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/state")))?;
    Some(state.join("xross").join("xross.log"))
}

/// Create the log file, keeping the previous one as `<name>.old`.
fn open_log(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if path.exists() {
        let _ = std::fs::rename(path, path.with_extension("log.old"));
    }
    std::fs::File::create(path)
}
