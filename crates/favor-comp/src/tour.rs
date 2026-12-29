//! The gestures of tablet mode are taught once: a card shows one after another and waits until the
//! person has made it on the real screen. Nothing is locked meanwhile, "Skip" ends it.

use std::time::Duration;

pub use favor_shell::tour::TourStep;
use tracing::warn;

use crate::state::{Backend, FavorState};

/// The change to tablet mode is seen first.
const BEFORE: Duration = Duration::from_millis(1600);
/// The tick stays, then the text goes, then the next one comes.
const RIGHT: Duration = Duration::from_millis(850);
const TURN: Duration = Duration::from_millis(170);
const LEAVE: Duration = Duration::from_millis(230);

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    /// Waits for the person.
    Asks,
    Right,
    Turns,
    Leaves,
}

#[derive(Debug)]
struct Lesson {
    steps: Vec<TourStep>,
    at: usize,
    phase: Phase,
    /// What is left of the phase.
    left: Duration,
}

/// What the card shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TourView {
    pub step: TourStep,
    pub index: i32,
    pub count: i32,
    pub right: bool,
    pub turning: bool,
    pub leaving: bool,
}

#[derive(Debug, Default)]
pub struct Tour {
    /// Until it begins.
    wait: Option<Duration>,
    /// The wait stands still (the lock screen, the change into tablet mode) and asks for no frames;
    /// what comes after it draws, and so wakes it.
    paused: bool,
    lesson: Option<Lesson>,
    last_tick: Option<Duration>,
}

impl Tour {
    /// Time goes on. While the person is asked, only the picture on the card moves.
    pub fn is_active(&self) -> bool {
        (self.wait.is_some() && !self.paused) || self.lesson.as_ref().is_some_and(|l| l.phase != Phase::Asks)
    }

    /// The gesture that is asked for now.
    pub fn asks(&self) -> Option<TourStep> {
        let l = self.lesson.as_ref().filter(|l| l.phase == Phase::Asks)?;
        l.steps.get(l.at).copied()
    }

    fn view(&self) -> Option<TourView> {
        let l = self.lesson.as_ref()?;
        Some(TourView {
            step: *l.steps.get(l.at)?,
            index: l.at as i32,
            count: l.steps.len() as i32 - 1,
            right: l.phase == Phase::Right,
            turning: l.phase == Phase::Turns,
            leaving: l.phase == Phase::Leaves,
        })
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Tablet mode was turned on or off.
    pub(crate) fn tour_mode_changed(&mut self, on: bool) {
        if on {
            if !self.wm.settings.desktop.gestures_shown {
                self.tour.wait = Some(BEFORE);
            }
        } else {
            self.tour.wait = None;
            self.tour_leaves();
        }
    }

    /// Settings ask for it.
    pub fn show_tour(&mut self) -> Result<(), String> {
        if !self.tablet_mode.is_on() {
            return Err("tablet mode is off".into());
        }
        self.tour.lesson = None;
        self.tour.wait = Some(Duration::ZERO);
        self.mark_dirty();
        Ok(())
    }

    fn tour_begins(&mut self) {
        let mut steps = Vec::new();
        if self.nav_has_cards() {
            steps.push(TourStep::Recents);
        }
        steps.push(TourStep::Back);
        if self.nav_pages() > 1 {
            steps.push(TourStep::Switch);
        }
        steps.extend([TourStep::Home, TourStep::Menu, TourStep::Shade, TourStep::Hold, TourStep::Done]);
        self.tour.lesson = Some(Lesson { steps, at: 0, phase: Phase::Asks, left: Duration::ZERO });
        self.tour_shows();
    }

    fn tour_shows(&mut self) {
        self.builtin_shell.tour_view = self.tour.view();
        self.mark_dirty();
    }

    /// A gesture was made.
    pub(crate) fn tour_saw(&mut self, step: TourStep) {
        if self.tour.asks() != Some(step) {
            return;
        }
        if let Some(l) = self.tour.lesson.as_mut() {
            (l.phase, l.left) = (Phase::Right, RIGHT);
        }
        self.tour_shows();
    }

    /// "Skip" or "Done".
    pub(crate) fn tour_pressed(&mut self) {
        if self.tour.lesson.as_ref().is_none_or(|l| l.phase == Phase::Leaves) {
            return;
        }
        if !self.wm.settings.desktop.gestures_shown {
            self.wm.settings.desktop.gestures_shown = true;
            if let Err(err) = self.wm.save_settings() {
                warn!(%err, "Failed to save that the gestures were shown");
            }
        }
        self.tour_leaves();
    }

    /// Another card takes the place of the lessons.
    pub(crate) fn tour_makes_room(&mut self) {
        (self.tour.wait, self.tour.lesson) = (None, None);
    }

    fn tour_leaves(&mut self) {
        if let Some(l) = self.tour.lesson.as_mut() {
            (l.phase, l.left) = (Phase::Leaves, LEAVE);
            self.tour_shows();
        }
    }

    pub(crate) fn tick_tour(&mut self, now: Duration) {
        // The menu of a dock icon also opens by the right button.
        if self.tour.asks() == Some(TourStep::Hold) && self.builtin_shell.is_context_menu_open() {
            self.tour_saw(TourStep::Hold);
        }
        // Behind the lock screen nobody learns.
        self.tour.paused = self.tour.wait.is_some() && (self.is_session_locked() || self.tablet_mode.is_active());
        if !self.tour.is_active() {
            self.tour.last_tick = None;
            return;
        }
        let dt = self.tour.last_tick.map_or(Duration::ZERO, |t| now.saturating_sub(t)).min(Duration::from_millis(50));
        self.tour.last_tick = Some(now);
        self.mark_dirty();
        if let Some(wait) = self.tour.wait {
            self.tour.wait = Some(wait.saturating_sub(dt)).filter(|w| !w.is_zero());
            if self.tour.wait.is_none() {
                self.tour_begins();
            }
            return;
        }
        let Some(l) = self.tour.lesson.as_mut() else { return };
        l.left = l.left.saturating_sub(dt);
        if !l.left.is_zero() {
            return;
        }
        match l.phase {
            Phase::Asks => {}
            Phase::Right => (l.phase, l.left) = (Phase::Turns, TURN),
            Phase::Turns => self.tour_next(),
            Phase::Leaves => self.tour.lesson = None,
        }
        self.tour_shows();
    }

    fn tour_next(&mut self) {
        let front = self.nav_pages();
        let Some(l) = self.tour.lesson.as_mut() else { return };
        l.at += 1;
        // The other program was closed meanwhile, or none is in front.
        if l.steps.get(l.at) == Some(&TourStep::Switch) && front < 2 {
            l.steps.remove(l.at);
        }
        if l.steps.get(l.at) == Some(&TourStep::Home) && front < 1 {
            l.steps.remove(l.at);
        }
        l.phase = Phase::Asks;
        // What the gesture before opened makes room, except where "back" shall close it.
        if l.steps.get(l.at) != Some(&TourStep::Back) {
            self.close_context_menu();
            self.close_control_center();
            self.close_calendar_popover();
            if self.builtin_shell.is_overview_open() {
                self.close_overview(false);
            }
        }
    }
}
