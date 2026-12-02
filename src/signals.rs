//! SIGTERM, SIGINT and SIGHUP stop the event loop, so xross shuts down the same way as
//! the quit bind: sockets and lock files are removed, the DRM device and the seat are
//! released properly, and the log says why it exited.
//!
//! A classic self-pipe: the handler only writes the signal number to a pipe, which the
//! event loop reads. Unlike blocking the signals and reading a signalfd, this doesn't
//! leak a blocked signal mask into Xwayland and every app xross starts (exec keeps the
//! mask, but resets handlers). Handlers are one-shot (`SA_RESETHAND`): if shutdown ever
//! hangs, a second signal kills xross the usual way.

use std::{
    fs::File,
    io::{ErrorKind, Read},
    os::fd::{FromRawFd, RawFd},
    sync::atomic::{AtomicI32, Ordering},
};

use smithay::reexports::calloop::{Interest, LoopHandle, LoopSignal, Mode, PostAction, generic::Generic};

const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// Write end of the pipe, for the handler.
static PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(sig: libc::c_int) {
    let fd = PIPE_WRITE.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = sig as u8;
        // SAFETY: write(2) is async-signal-safe; a full pipe just drops the byte (one
        // is enough to stop the loop).
        unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
    }
}

fn name(sig: u8) -> &'static str {
    match sig as libc::c_int {
        libc::SIGTERM => "SIGTERM",
        libc::SIGINT => "SIGINT",
        libc::SIGHUP => "SIGHUP",
        _ => "signal",
    }
}

/// Install the handlers and watch the pipe from the event loop.
pub fn init<D: 'static>(handle: &LoopHandle<'static, D>, stop: LoopSignal) -> std::io::Result<()> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: plain syscall into a local array.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: pipe2 just returned this fd, and nothing else owns it.
    let read = unsafe { File::from_raw_fd(fds[0]) };
    PIPE_WRITE.store(fds[1], Ordering::Relaxed);

    handle
        .insert_source(Generic::new(read, Interest::READ, Mode::Level), move |_, read, _| {
            let mut buf = [0u8; 16];
            // SAFETY: only reading from our own pipe.
            match unsafe { read.get_mut() }.read(&mut buf) {
                Ok(n) if n > 0 => {
                    tracing::info!(signal = name(buf[0]), "shutting down");
                    stop.stop();
                    stop.wakeup();
                }
                Ok(_) => {}
                Err(err) if err.kind() == ErrorKind::WouldBlock => {}
                Err(err) => tracing::warn!(%err, "signal pipe error"),
            }
            Ok(PostAction::Continue)
        })
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    for sig in SIGNALS {
        // SAFETY: a zeroed sigaction is valid; the handler only touches an atomic and
        // calls write(2).
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as *const () as libc::sighandler_t;
            action.sa_flags = libc::SA_RESTART | libc::SA_RESETHAND;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok(())
}
