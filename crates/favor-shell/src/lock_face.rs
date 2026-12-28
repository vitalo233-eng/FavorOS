//! Signing in by a face on the lock screen. One look takes a few seconds and starts only when the
//! screen lights up or is touched; with the screen dark the camera is always off.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use favor_bio::face::{self, FaceError, FaceEvent, FaceHint, FaceSession};
use favor_bio::PasswordFirst;
use slint::ComponentHandle;

use crate::ui::{FaceNote, FaceState, LockFace as Look, LockScreenWindow};

/// The tick is seen before the screen opens.
const RIGHT_SHOWN: Duration = Duration::from_millis(240);
/// A touch this soon after a look does not start another one.
const PAUSE: Duration = Duration::from_millis(1200);

type Wakeup = Arc<dyn Fn() + Send + Sync>;

pub(crate) struct LockFace {
    /// This desktop is on the screen and may use the camera.
    on: bool,
    /// The screens are lit; the clock of a resting screen does not count.
    lit: bool,
    who: Option<(PathBuf, String)>,
    session: Option<FaceSession>,
    events: Option<mpsc::Receiver<FaceEvent>>,
    ended: Option<Duration>,
    right_at: Option<Duration>,
}

impl Default for LockFace {
    fn default() -> Self {
        Self { on: false, lit: true, who: None, session: None, events: None, ended: None, right_at: None }
    }
}

impl LockFace {
    pub fn set_on(&mut self, on: bool) {
        self.on = on;
    }

    /// Only this person is looked for. Does not turn the camera on.
    pub fn follow(&mut self, ui: &LockScreenWindow, root: &Path, who: Option<String>) {
        let who = who.filter(|_| self.on).map(|w| (root.to_path_buf(), w));
        if who != self.who {
            self.stop(ui);
            self.who = who;
            self.rest(ui, FaceNote::None);
        }
    }

    pub fn stop(&mut self, ui: &LockScreenWindow) {
        self.end();
        (self.who, self.ended, self.right_at) = (None, None, None);
        let look = ui.global::<Look>();
        look.set_state(FaceState::Hidden);
        look.set_note(FaceNote::None);
    }

    /// The camera goes off with the session.
    fn end(&mut self) {
        self.session = None;
        self.events = None;
    }

    /// The camera is off: what may be done next.
    fn rest(&mut self, ui: &LockScreenWindow, note: FaceNote) {
        let look = ui.global::<Look>();
        let Some((root, login)) = self.who.as_ref().filter(|(r, l)| face::is_on(r, l)) else {
            look.set_state(FaceState::Hidden);
            look.set_note(FaceNote::None);
            return;
        };
        let first = favor_bio::tries::password_first(root, login);
        look.set_state(if face::ready(root, login) { FaceState::Rest } else { FaceState::Hidden });
        look.set_note(match first {
            Some(PasswordFirst::AfterStart) => FaceNote::AfterStart,
            Some(PasswordFirst::TriesUsedUp) => FaceNote::UsedUp,
            None => note,
        });
    }

    pub fn set_lit(&mut self, ui: &LockScreenWindow, lit: bool, wanted: bool, now: Duration, wakeup: Option<Wakeup>) {
        if std::mem::replace(&mut self.lit, lit) == lit {
            return;
        }
        if lit {
            self.ended = None;
            if wanted {
                self.look(ui, now, wakeup);
            }
        } else {
            self.end();
            self.right_at = None;
            self.rest(ui, FaceNote::None);
        }
    }

    /// Somebody is about to sign in: one look, unless one is going on.
    pub fn look(&mut self, ui: &LockScreenWindow, now: Duration, wakeup: Option<Wakeup>) {
        let soon = self.ended.is_some_and(|e| now.saturating_sub(e) < PAUSE);
        if !self.lit || soon || self.session.is_some() || self.right_at.is_some() {
            return;
        }
        let Some((root, login)) = self.who.as_ref().filter(|(r, l)| face::ready(r, l)) else { return };
        let (tx, rx) = mpsc::channel();
        self.events = Some(rx);
        let sink = move |e| {
            if tx.send(e).is_ok() {
                if let Some(w) = &wakeup {
                    w();
                }
            }
        };
        #[cfg(not(test))]
        let session = face::look(root, login, sink);
        #[cfg(test)]
        let session = {
            // Says that the camera is on and waits.
            let mut c = std::process::Command::new("/bin/sh");
            c.args(["-c", "echo open; exec cat", "sh"]);
            face::look_with(c, root, login, sink)
        };
        self.session = Some(session);
        ui.global::<Look>().set_note(FaceNote::None);
    }

    /// The right face was seen and its tick is on the screen.
    pub fn is_letting_in(&self) -> bool {
        self.right_at.is_some()
    }

    /// Returns (the look changed, let the person in, no more tries are left).
    pub fn tick(&mut self, ui: &LockScreenWindow, now: Duration, animations: bool) -> (bool, bool, bool) {
        let (mut changed, mut used_up) = (false, false);
        while let Some(e) = self.events.as_ref().and_then(|rx| rx.try_recv().ok()) {
            changed = true;
            let look = ui.global::<Look>();
            if e.is_last() {
                self.end();
                self.ended = Some(now);
            }
            match e {
                FaceEvent::Open | FaceEvent::Nobody => {
                    look.set_state(FaceState::Looking);
                    look.set_note(FaceNote::None);
                }
                FaceEvent::Seen(h) => {
                    look.set_state(FaceState::Seen);
                    look.set_note(match h {
                        None => FaceNote::None,
                        Some(FaceHint::Closer) => FaceNote::Closer,
                        Some(FaceHint::Back) => FaceNote::Back,
                        Some(FaceHint::Straight) => FaceNote::Straight,
                        Some(FaceHint::Dark) => FaceNote::Dark,
                        Some(FaceHint::Unclear) => FaceNote::Unclear,
                        Some(FaceHint::Eyes) => FaceNote::Eyes,
                    });
                }
                FaceEvent::Right => {
                    look.set_state(FaceState::Right);
                    look.set_note(FaceNote::None);
                    self.right_at = Some(if animations { now + RIGHT_SHOWN } else { now });
                }
                FaceEvent::Wrong => {
                    look.set_state(FaceState::Wrong);
                    look.set_note(FaceNote::Wrong);
                }
                FaceEvent::Picture => self.rest(ui, FaceNote::Unsure),
                FaceEvent::Ended(FaceError::PasswordFirst(_)) => {
                    self.rest(ui, FaceNote::None);
                    used_up = true;
                }
                // Another program has the camera, or there is none: the password is there.
                FaceEvent::Ended(FaceError::NoCamera | FaceError::Off | FaceError::Failed) => {
                    look.set_state(FaceState::Hidden);
                    look.set_note(FaceNote::None);
                }
                FaceEvent::Nothing | FaceEvent::Ended(_) => self.rest(ui, FaceNote::None),
                FaceEvent::Round(_) | FaceEvent::Another | FaceEvent::View(_) | FaceEvent::Added => {}
            }
        }
        let let_in = self.right_at.is_some_and(|at| now >= at);
        if let_in {
            self.right_at = None;
        }
        (changed, let_in, used_up)
    }

    #[cfg(test)]
    pub fn is_looking(&self) -> bool {
        self.session.is_some()
    }

    #[cfg(test)]
    pub fn pretend(&mut self) -> mpsc::Sender<FaceEvent> {
        let (tx, rx) = mpsc::channel();
        self.events = Some(rx);
        tx
    }
}
