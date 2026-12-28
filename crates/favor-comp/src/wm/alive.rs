//! "The program is not responding", as Mutter does it (`core/display.c`, `core/delete.c`): a
//! window that is clicked, typed into or closed is pinged (`xdg_wm_base.ping`, `_NET_WM_PING`).
//! No answer in five seconds: it is dimmed and a small window over it (`favor-notresponding`)
//! offers to wait or to end the program. An answer takes both away again.

use std::{
    collections::HashMap,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use smithay::{
    reexports::calloop::{
        timer::{TimeoutAction, Timer},
        RegistrationToken,
    },
    utils::{IsAlive, SERIAL_COUNTER as SCOUNTER},
};
use tracing::{debug, info, warn};

use crate::{
    shell::WindowElement,
    state::{Backend, FavorState},
};

/// How long a program may be silent (Mutter's `check-alive-timeout`).
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// The compositor itself may have been held up: answers already waiting are read first.
const ANSWER_GRACE: Duration = Duration::from_millis(250);
/// After "Wait" the question does not come back sooner than this.
const ASK_AGAIN: Duration = Duration::from_secs(10);
/// Clicks and keys ping a window at most this often.
const CHECK_EVERY: Duration = Duration::from_secs(1);

#[derive(Debug)]
struct Check {
    timer: Option<RegistrationToken>,
    /// The person tried to close it: ask even over a fullscreen game.
    closing: bool,
    hung: bool,
    dialog: Option<Child>,
    ask_after: Option<Instant>,
}

/// Windows that were pinged and have not answered yet.
#[derive(Debug)]
pub struct AliveState {
    checks: HashMap<u64, Check>,
    last_check: Option<(u64, Instant)>,
    /// Answer timeout and the dialog program (tests use their own).
    pub timeout: Duration,
    pub dialog_program: String,
}

impl Default for AliveState {
    fn default() -> Self {
        Self {
            checks: HashMap::new(),
            last_check: None,
            timeout: ANSWER_TIMEOUT,
            dialog_program: "favor-notresponding".into(),
        }
    }
}

impl AliveState {
    /// The window's program stopped answering (the window is drawn dimmed).
    pub fn is_hung(&self, id: u64) -> bool {
        self.checks.get(&id).is_some_and(|c| c.hung)
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Checks that the program of window `id` still answers. `closing`: the person asked the
    /// window to close (otherwise they clicked it or typed into it).
    pub fn wm_check_alive(&mut self, id: u64, closing: bool) {
        if self.is_installer_mode() || self.is_session_locked() {
            return;
        }
        let Some(entry) = self.wm.window_by_id(id) else { return };
        if entry.attached_to.is_some() || !entry.window.alive() {
            return;
        }
        let window = entry.window.clone();
        // A game that is loading does not answer for long: only closing it asks.
        if !closing && self.space.outputs().any(|o| self.active_fullscreen_on_output(o).as_ref() == Some(&window)) {
            return;
        }
        if let Some(check) = self.wm.alive.checks.get_mut(&id) {
            check.closing |= closing;
            let again = check.ask_after.is_none_or(|t| Instant::now() >= t);
            if check.hung && check.dialog.is_none() && (again || closing) {
                self.wm_ask_about_hung(id);
            }
            return;
        }
        let now = Instant::now();
        if !closing && self.wm.alive.last_check.is_some_and(|(w, t)| w == id && now - t < CHECK_EVERY) {
            return;
        }
        self.wm.alive.last_check = Some((id, now));
        if !self.ping_window(&window) {
            return;
        }
        let mut grace = false;
        let timer = Timer::from_duration(self.wm.alive.timeout);
        let timer = self
            .handle
            .insert_source(timer, move |_, _, state| {
                if !grace {
                    grace = true;
                    return TimeoutAction::ToDuration(ANSWER_GRACE);
                }
                state.wm_window_is_hung(id);
                TimeoutAction::Drop
            })
            .ok();
        self.wm.alive.checks.insert(
            id,
            Check { timer, closing, hung: false, dialog: None, ask_after: None },
        );
    }

    /// Sends the ping; false if the program cannot be asked.
    fn ping_window(&self, window: &WindowElement) -> bool {
        use smithay::wayland::shell::PingError;
        if let Some(toplevel) = window.0.toplevel() {
            // One ping per program: an unanswered one for another of its windows counts for this
            // one too.
            return match toplevel.client().send_ping(SCOUNTER.next_serial()) {
                Ok(()) | Err(PingError::PingAlreadyPending(_)) => true,
                Err(PingError::DeadSurface) => false,
            };
        }
        window.0.x11_surface().is_some_and(|xs| {
            let ms = Duration::from(self.clock.now()).as_millis() as u32;
            xs.send_ping(ms.max(1)).unwrap_or(false)
        })
    }

    /// These windows answered the ping.
    pub fn wm_window_answered(&mut self, ids: &[u64]) {
        for id in ids {
            let Some(check) = self.wm.alive.checks.remove(id) else { continue };
            if check.hung {
                info!(window_id = id, "Program answers again");
            }
            self.drop_check(check);
        }
    }

    /// Drops the checks of windows that are gone.
    pub(crate) fn wm_forget_alive_checks(&mut self) {
        let gone: Vec<u64> = self
            .wm
            .alive
            .checks
            .keys()
            .copied()
            .filter(|id| !self.wm.window_by_id(*id).is_some_and(|w| w.window.alive()))
            .collect();
        self.wm_window_answered(&gone);
    }

    fn drop_check(&mut self, mut check: Check) {
        if let Some(timer) = check.timer.take() {
            self.handle.remove(timer);
        }
        if let Some(mut dialog) = check.dialog.take() {
            let _ = dialog.kill();
            self.track_child(dialog);
        }
        self.mark_dirty();
    }

    fn wm_window_is_hung(&mut self, id: u64) {
        let Some(check) = self.wm.alive.checks.get_mut(&id) else { return };
        check.timer = None;
        check.hung = true;
        let closing = check.closing;
        let Some(window) = self.wm.window_by_id(id).map(|w| w.window.clone()) else { return };
        info!(window_id = id, app = %window.app_id_and_title().0, "Program is not responding");
        self.mark_dirty();
        let fullscreen = self
            .space
            .outputs()
            .any(|o| self.active_fullscreen_on_output(o).as_ref() == Some(&window));
        if closing || !fullscreen {
            self.wm_ask_about_hung(id);
        }
    }

    /// Opens "not responding: wait or end it" over the window.
    fn wm_ask_about_hung(&mut self, id: u64) {
        let Some(window) = self.wm.window_by_id(id).map(|w| w.window.clone()) else { return };
        let (app_id, title) = window.app_id_and_title();
        let child = Command::new(&self.wm.alive.dialog_program)
            .arg(&app_id)
            .arg(&title)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn();
        let Some(check) = self.wm.alive.checks.get_mut(&id) else { return };
        check.ask_after = Some(Instant::now() + ASK_AGAIN);
        match child {
            Ok(child) => check.dialog = Some(child),
            Err(err) => {
                warn!(%err, "Cannot ask about the program that is not responding");
                return;
            }
        }
        let poll = Duration::from_millis(100);
        let _ = self.handle.insert_source(Timer::from_duration(poll), move |_, _, state| {
            let Some(check) = state.wm.alive.checks.get_mut(&id) else {
                return TimeoutAction::Drop;
            };
            let Some(status) = check.dialog.as_mut().map(Child::try_wait) else {
                return TimeoutAction::Drop;
            };
            match status {
                Ok(None) => return TimeoutAction::ToDuration(poll),
                Ok(Some(status)) => {
                    check.dialog = None;
                    check.closing = false;
                    check.ask_after = Some(Instant::now() + ASK_AGAIN);
                    if status.success() {
                        state.wm_force_quit(id);
                    }
                }
                Err(_) => check.dialog = None,
            }
            TimeoutAction::Drop
        });
    }

    /// The window the new `window` (the compositor's own dialog) is about.
    pub(crate) fn wm_dialog_target(&self, window: &WindowElement) -> Option<u64> {
        if self.wm.alive.checks.values().all(|c| c.dialog.is_none()) {
            return None;
        }
        let pid = u32::try_from(self.wm_window_pid(window)?).ok()?;
        self.wm
            .alive
            .checks
            .iter()
            .find(|(_, c)| c.dialog.as_ref().is_some_and(|d| d.id() == pid))
            .map(|(id, _)| *id)
    }

    /// Ends the program of window `id` at once (Mutter's `meta_window_kill`).
    pub fn wm_force_quit(&mut self, id: u64) {
        let Some(window) = self.wm.window_by_id(id).map(|w| w.window.clone()) else { return };
        let x11 = window.0.x11_surface().cloned();
        // For X11 only what the X server knows about the connection: `_NET_WM_PID` comes from the
        // program and inside a sandbox names some unrelated process here.
        let pid = match &x11 {
            Some(xs) => xs.get_client_pid().ok().and_then(|p| i32::try_from(p).ok()),
            None => self.wm_window_pid(&window),
        };
        let own = std::process::id() as i32;
        if let Some(pid) = pid.filter(|p| *p > 1 && *p != own) {
            info!(window_id = id, pid, "Ending the program that is not responding");
            // SAFETY: kill(2) on the process that owns the window, at the person's request.
            if unsafe { libc::kill(pid, libc::SIGKILL) } == 0 {
                return;
            }
            debug!(pid, err = %std::io::Error::last_os_error(), "kill failed");
        }
        if let Some(xs) = x11 {
            if let Err(err) = xs.kill_client() {
                warn!(%err, "Cannot disconnect the X11 program");
            }
        }
    }
}
