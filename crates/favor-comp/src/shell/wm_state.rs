//! ICCCM `WM_STATE` of X11 windows: what the window manager tells a program about its window.
//!
//! Smithay writes Normal when it maps a window and nothing when the program withdraws it, so the
//! window stayed "Normal" for programs while it was not on the screen.
//!
//! Written from one thread with its own connection: XWayland may itself be waiting for the
//! compositor, and one queue keeps the states in order.

use std::collections::HashSet;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{Atom, ConnectionExt, PropMode};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub(crate) const WITHDRAWN: u32 = 0;
pub(crate) const NORMAL: u32 = 1;
pub(crate) const ICONIC: u32 = 3;

struct Request {
    display: u32,
    window: u32,
    state: u32,
}

/// Windows withdrawn and not shown again since.
fn hidden() -> MutexGuard<'static, HashSet<u32>> {
    static HIDDEN: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();
    HIDDEN.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn set(display: u32, window: u32, state: u32) {
    static QUEUE: OnceLock<Sender<Request>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let (tx, rx) = channel();
        if let Err(err) = std::thread::Builder::new().name("favor-wm-state".into()).spawn(move || serve(rx)) {
            tracing::warn!(?err, "WM_STATE thread not started");
        }
        tx
    });
    let _ = queue.send(Request { display, window, state });
}

pub(crate) fn withdrawn(display: u32, window: u32) {
    hidden().insert(window);
    set(display, window, WITHDRAWN);
}

/// The window is being mapped: a Withdrawn still in the queue is out of date.
pub(crate) fn shown(window: u32) {
    hidden().remove(&window);
}

fn serve(requests: Receiver<Request>) {
    let mut server: Option<(u32, RustConnection, Atom)> = None;
    for request in requests {
        if server.as_ref().is_none_or(|(display, ..)| *display != request.display) {
            server = connect(request.display).map(|(conn, atom)| (request.display, conn, atom));
        }
        let Some((_, conn, atom)) = &server else { continue };
        if !write(conn, *atom, &request) {
            // XWayland was restarted under the same number.
            server = connect(request.display).map(|(conn, atom)| (request.display, conn, atom));
            if let Some((_, conn, atom)) = &server {
                write(conn, *atom, &request);
            }
        }
    }
}

fn connect(display: u32) -> Option<(RustConnection, Atom)> {
    let (conn, _) = RustConnection::connect(Some(&format!(":{display}"))).ok()?;
    let atom = conn.intern_atom(false, b"WM_STATE").ok()?.reply().ok()?.atom;
    Some((conn, atom))
}

/// False when the connection is gone. A window closed meanwhile is not an error.
fn write(conn: &RustConnection, atom: Atom, request: &Request) -> bool {
    let put = |state: u32| {
        conn.change_property32(PropMode::REPLACE, request.window, atom, atom, &[state, x11rb::NONE]).is_ok()
            && conn.sync().is_ok()
            && std::iter::from_fn(|| conn.poll_for_event().transpose()).all(|e| e.is_ok())
    };
    if request.state != WITHDRAWN {
        return put(request.state);
    }
    if !hidden().contains(&request.window) {
        return true;
    }
    if !put(WITHDRAWN) {
        return false;
    }
    // Shown while this was written: Normal has the last word.
    hidden().contains(&request.window) || put(NORMAL)
}
