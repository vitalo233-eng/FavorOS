//! Signing in by a finger on the lock screen. The reader works in a thread of `favor-bio`; here
//! its word is turned into the look of the mark and into "let this person in".

use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use favor_bio::{BioError, Event, Hint, PasswordFirst, Session, Use};
use slint::ComponentHandle;

use crate::ui::{BioNote, BioState, LockBio as Look, LockScreenWindow};

/// The tick is seen before the screen opens.
const RIGHT_SHOWN: Duration = Duration::from_millis(240);

/// What the reader sees now, for the light around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FingerLook {
    #[default]
    Away,
    Reading,
    Wrong,
    Right,
}

type Wakeup = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
pub(crate) struct LockBio {
    /// This desktop is on the screen and may use the reader.
    on: bool,
    /// The screens are dark: nobody sees the mark, and nothing is drawn.
    dark: bool,
    /// Whose finger is waited for.
    who: Option<String>,
    session: Option<Session>,
    events: Option<mpsc::Receiver<Event>>,
    /// When the person is let in.
    right_at: Option<Duration>,
}

impl LockBio {
    /// Waits for a finger of `who`, and of nobody else. `None`: the reader is let go.
    pub fn follow(&mut self, ui: &LockScreenWindow, root: &Path, who: Option<String>, wakeup: Option<Wakeup>) {
        let who = who.filter(|_| self.on);
        if who == self.who {
            return;
        }
        // Dropping the session also drops whatever it has said about the person before.
        self.stop(ui);
        self.who = who;
        let Some(login) = self.who.as_deref() else { return };
        if !favor_bio::Policy::load(root).allows(login, Use::Unlock) {
            return;
        }
        let look = ui.global::<Look>();
        if favor_bio::tries::used_up(root, login) {
            look.set_note(BioNote::UsedUp);
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.events = Some(rx);
        self.session = Some(favor_bio::verify(root, login, move |e| {
            if tx.send(e).is_ok() {
                if let Some(w) = &wakeup {
                    w();
                }
            }
        }));
    }

    pub fn stop(&mut self, ui: &LockScreenWindow) {
        self.session = None;
        self.events = None;
        self.right_at = None;
        self.who = None;
        let look = ui.global::<Look>();
        look.set_state(BioState::Hidden);
        look.set_note(BioNote::None);
    }

    /// `true`: changed, [`Self::follow`] is due.
    pub fn set_on(&mut self, on: bool) -> bool {
        std::mem::replace(&mut self.on, on) != on
    }

    pub fn set_dark(&mut self, dark: bool) {
        self.dark = dark;
    }

    pub fn look(&self, ui: &LockScreenWindow) -> FingerLook {
        match ui.global::<Look>().get_state() {
            BioState::Reading => FingerLook::Reading,
            BioState::Wrong => FingerLook::Wrong,
            BioState::Right => FingerLook::Right,
            BioState::Hidden | BioState::Waiting => FingerLook::Away,
        }
    }

    /// The right finger was seen and its tick is on the screen.
    pub fn is_letting_in(&self) -> bool {
        self.right_at.is_some()
    }

    /// Returns (the look changed, let the person in).
    pub fn tick(&mut self, ui: &LockScreenWindow, now: Duration, animations: bool) -> (bool, bool) {
        let mut changed = false;
        while let Some(e) = self.events.as_ref().and_then(|rx| rx.try_recv().ok()) {
            changed = true;
            self.show(ui, &e);
            if e == Event::Right {
                self.events = None;
                self.session = None;
                self.right_at = Some(if animations && !self.dark { now + RIGHT_SHOWN } else { now });
            }
        }
        let let_in = self.right_at.is_some_and(|at| now >= at || self.dark);
        if let_in {
            self.right_at = None;
        }
        (changed, let_in)
    }

    fn show(&self, ui: &LockScreenWindow, e: &Event) {
        let look = ui.global::<Look>();
        let (state, note) = match e {
            // What was wrong stays on the line until the next touch.
            Event::Waiting => (BioState::Waiting, look.get_note()),
            Event::Reading => (BioState::Reading, BioNote::None),
            Event::Again(h) => (
                BioState::Waiting,
                match h {
                    Hint::Again => BioNote::Again,
                    Hint::Lift => BioNote::Lift,
                    Hint::Centre => BioNote::Centre,
                    Hint::TooShort => BioNote::Short,
                    Hint::TooFast => BioNote::Fast,
                },
            ),
            Event::Wrong => (BioState::Wrong, BioNote::Wrong),
            Event::Right => (BioState::Right, BioNote::None),
            Event::Ended(BioError::PasswordFirst(PasswordFirst::TriesUsedUp)) => (BioState::Hidden, BioNote::UsedUp),
            Event::Away | Event::Ended(_) => (BioState::Hidden, BioNote::None),
            Event::Stage { .. } | Event::Added => return,
        };
        look.set_state(state);
        look.set_note(note);
    }

    #[cfg(test)]
    pub fn pretend(&mut self) -> mpsc::Sender<Event> {
        let (tx, rx) = mpsc::channel();
        self.events = Some(rx);
        tx
    }
}
