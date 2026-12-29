//! One program stays in view until it is unpinned (screen pinning of Android 17:
//! `LockTaskController`, `ScreenPinningRequest`, `ScreenPinnedInputConsumer`; Copyright The Android
//! Open Source Project, Apache License 2.0). Home, the open programs, the panels and other
//! programs are closed meanwhile; a swipe up from the edge that is held ends it.

use std::time::Duration;

use favor_config::tr;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

use crate::{
    feel::Feel,
    state::{Backend, FavorState},
    tour::{TourStep, TourView},
};

/// `SHOW_TOAST_MINIMUM_INTERVAL`
const BETWEEN: Duration = Duration::from_secs(1);
const LEAVE: Duration = Duration::from_millis(230);

#[derive(Debug, Default)]
pub struct Pinned {
    /// The person is asked about this window.
    asks: Option<u64>,
    window: Option<u64>,
    /// When it was last said how to leave.
    said: Option<Duration>,
    turn: u64,
}

impl Pinned {
    pub fn asks(&self) -> Option<u64> {
        self.asks
    }

    pub fn window(&self) -> Option<u64> {
        self.window
    }

    pub fn is_on(&self) -> bool {
        self.window.is_some()
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// The menu of a card may offer it.
    pub(crate) fn pin_allowed(&self, id: u64) -> bool {
        self.wm.settings.desktop.app_pinning
            && self.tablet_mode.holds(id)
            && !self.pinned.is_on()
            && self.tablet_mode.split.is_none_or(|s| s.partner(id).is_none())
    }

    /// Shows the program and what it means to pin it.
    pub(crate) fn pin_ask(&mut self, id: u64) {
        if !self.pin_allowed(id) {
            return;
        }
        self.close_overview(false);
        let _ = self.wm_focus_window(id);
        self.pinned.asks = Some(id);
        self.pinned.turn += 1;
        self.tour_makes_room();
        self.pin_card(false);
    }

    fn pin_card(&mut self, leaving: bool) {
        self.builtin_shell.tour_view = Some(TourView { step: TourStep::Pin, index: 0, count: 0, right: false, turning: false, leaving });
        self.mark_dirty();
    }

    /// "Got it" or "No thanks".
    pub(crate) fn pin_answered(&mut self, yes: bool) {
        let Some(id) = self.pinned.asks.take() else { return };
        self.pin_card(true);
        let turn = self.pinned.turn;
        let _ = self.handle.insert_source(Timer::from_duration(LEAVE), move |_, _, state| {
            if state.pinned.turn == turn && state.builtin_shell.tour_view.is_some_and(|v| v.step == TourStep::Pin) {
                state.builtin_shell.tour_view = None;
                state.mark_dirty();
            }
            TimeoutAction::Drop
        });
        if yes && self.wm.window_by_id(id).is_some_and(|w| !w.minimized) {
            self.pin_begins(id);
        }
    }

    fn pin_begins(&mut self, id: u64) {
        self.close_context_menu();
        self.close_control_center_force();
        self.close_calendar_popover();
        self.nav_dock_away();
        self.put_banners_away(false);
        let _ = self.wm_focus_window(id);
        self.pinned.window = Some(id);
        self.pinned.said = None;
        self.hint_words(tr!("Приложение закреплено", "App pinned", "Додаток закріплено"));
    }

    /// The gesture, the program is closed, or the mode is turned off.
    pub(crate) fn pin_ends(&mut self) {
        if self.pinned.window.take().is_none() {
            return;
        }
        self.hint_words(tr!("Приложение откреплено", "App unpinned", "Додаток відкріплено"));
        if self.wm.settings.desktop.pin_locks {
            self.lock_builtin_session();
        }
        self.mark_dirty();
    }

    /// The finger went up from the edge and was held.
    pub(crate) fn pin_let_go(&mut self) {
        self.feel(Feel::Hold);
        self.pin_ends();
    }

    /// The window in front is another one now.
    pub(crate) fn pin_follows(&mut self, active: Option<u64>) {
        if self.pinned.asks.is_some_and(|id| active != Some(id)) {
            self.pin_answered(false);
        }
        if self.pinned.window.is_some_and(|id| self.wm.window_by_id(id).is_none()) {
            self.pin_ends();
        }
    }

    /// True while a program is pinned: what was asked for does not happen, and the way out is said.
    pub(crate) fn pin_refuses(&mut self) -> bool {
        // It went away without a word.
        if self.pinned.window.is_some_and(|id| self.wm.window_by_id(id).is_none_or(|w| !smithay::utils::IsAlive::alive(&w.window))) {
            self.pin_ends();
        }
        if !self.pinned.is_on() {
            return false;
        }
        let now: Duration = self.clock.now().into();
        if self.pinned.said.is_none_or(|t| now.saturating_sub(t) >= BETWEEN) {
            self.pinned.said = Some(now);
            self.hint_words(tr!(
                "Чтобы открепить приложение, проведите по экрану вверх и удерживайте",
                "To unpin this app, swipe up & hold",
                "Щоб відкріпити цей додаток, проведіть пальцем вгору й утримуйте його на екрані"
            ));
        }
        true
    }

    /// The window belongs to the pinned program: its dialogs and its other windows may be used.
    pub(crate) fn pin_lets(&self, id: u64) -> bool {
        let Some(pinned) = self.pinned.window else { return true };
        if id == pinned || self.wm.owners_of(id).contains(&pinned) {
            return true;
        }
        let (Some(a), Some(b)) = (self.wm.window_by_id(pinned), self.wm.window_by_id(id)) else { return self.wm.window_by_id(pinned).is_none() };
        // One process may show several programs (those of Android do): the name decides, and a window
        // that has none yet waits until it is placed.
        let (one, two) = (a.window.app_id_and_title().0, b.window.app_id_and_title().0);
        if one.is_empty() && two.is_empty() {
            let pid = self.wm_window_pid(&a.window);
            return b.placed && pid.is_some() && pid == self.wm_window_pid(&b.window);
        }
        one == two
    }

    /// A new window has its place, and by now its name: one of the pinned program comes to the front.
    pub(crate) fn pin_meets(&mut self, id: u64) {
        if !self.pinned.is_on() || self.wm.active_window_id == Some(id) {
            return;
        }
        if self.pin_lets(id) {
            let _ = self.wm_focus_window(id);
        } else {
            self.pin_refuses();
        }
    }
}
