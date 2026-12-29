//! Which edge of a handheld device is up on its own screen: the one that is held up, unless the
//! program in front needs the screen to lie or to stand. Then it turns for the program, also when
//! it does not turn by itself, and goes back after it, as phones do.

use crate::state::{Backend, FavorState};

/// How a program in front needs the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Wants {
    #[default]
    Any,
    Wide,
    Tall,
}

#[derive(Debug, Default)]
pub struct Turn {
    wants: Wants,
    /// The edge from before a program turned the screen.
    before: Option<String>,
    /// The way the device was held when that was last looked at.
    seen: Option<String>,
}

/// What the choice is made from.
struct Held<'a> {
    /// The edge the sensor names, if the device has one.
    sensor: Option<&'a str>,
    auto: bool,
    now: &'a str,
    /// The panel itself is higher than wide.
    tall_panel: bool,
    /// The edges of a device that stands and that lies on its left side.
    upright: &'static str,
    left: &'static str,
}

impl Held<'_> {
    fn is_tall(&self, edge: &str) -> bool {
        self.tall_panel != matches!(edge, "90" | "270")
    }

    /// The edge to have up. `before` is kept while a program has its way.
    fn edge(&self, wants: Wants, before: &mut Option<String>) -> Option<String> {
        if wants == Wants::Any {
            let back = before.take();
            return self.sensor.filter(|_| self.auto).map(str::to_string).or(back);
        }
        let fits = |edge: &str| self.is_tall(edge) == (wants == Wants::Tall);
        let edge = self
            .sensor
            .filter(|s| fits(s))
            .or_else(|| fits(self.now).then_some(self.now))
            .unwrap_or(if fits(self.upright) { self.upright } else { self.left });
        if before.is_none() && edge != self.now {
            *before = Some(self.now.to_string());
        }
        Some(edge.to_string())
    }
}

/// Programs of Android say it with the smallest size of their window (`windows.cpp`, «turn»); a
/// game that takes the whole screen is made for one that lies, unless its window says otherwise.
fn wants_of(app: &str, min: (i32, i32), game: bool, fullscreen: bool) -> Wants {
    let android = app.starts_with("favordroid-");
    match min.0.cmp(&min.1) {
        _ if !android => {
            if game && fullscreen {
                Wants::Wide
            } else {
                Wants::Any
            }
        }
        std::cmp::Ordering::Greater => Wants::Wide,
        std::cmp::Ordering::Less => Wants::Tall,
        std::cmp::Ordering::Equal => Wants::Any,
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Turns the built-in screen the way the device is held or the program in front needs it.
    pub fn follow_orientation(&mut self) {
        let panel = self
            .display_state
            .outputs
            .iter()
            .find(|o| o.enabled && (o.name.starts_with("DSI-") || o.name.starts_with("eDP-")))
            .and_then(|o| Some((o.name.clone(), o.transform.clone(), o.current.as_ref()?.height > o.current.as_ref()?.width)));
        let Some((name, now, tall_panel)) = panel else { return };
        let named = |raw| crate::rotation_transition::map_sensor_orientation(raw, favor_config::board::is_tb323fu()).unwrap_or("normal");
        let sensor = self.last_orientation.clone();
        let held = Held {
            sensor: sensor.as_deref(),
            auto: self.auto_rotates(),
            now: &now,
            tall_panel,
            upright: named("normal"),
            left: named("left-up"),
        };
        // It does not turn by itself: a button offers it, once each time the device is held anew.
        let fits = |edge: &str| self.turn.wants == Wants::Any || held.is_tall(edge) == (self.turn.wants == Wants::Tall);
        let offered = sensor.as_deref().filter(|s| !held.auto && *s != now.as_str() && fits(s)).map(|s| {
            let turns = |e: &str| match e {
                "90" => 1,
                "180" => 2,
                "270" => 3,
                _ => 0,
            };
            // The lower left corner of the device itself, as Android has it.
            let at = [("normal", (false, true)), ("right-up", (true, true)), ("bottom-up", (true, false)), ("left-up", (false, false))];
            let corner = at.iter().find(|(raw, _)| named(raw) == now.as_str()).map_or((false, true), |(_, c)| *c);
            ((turns(s) + 4 - turns(&now)) % 4 != 3, corner)
        });
        let anew = self.turn.seen != sensor;
        self.turn.seen = sensor.clone();
        let edge = held.edge(self.turn.wants, &mut self.turn.before);
        match offered {
            Some((left, (right, bottom))) if anew => {
                if self.tablet_mode.is_on() && !self.is_session_locked() && !self.idle.is_screen_off() {
                    self.offer_turn(left, right, bottom);
                }
            }
            Some(_) => {}
            None => self.withdraw_turn(),
        }
        if let Some(to) = edge.filter(|to| *to != now) {
            tracing::info!(output = %name, from = %now, to = %to, wants = ?self.turn.wants, "Turning the built-in screen");
            self.request_rotation_transition(&name, to);
        }
    }

    /// The button was touched: the picture turns the way the device is held, and stays so.
    pub(crate) fn turn_as_held(&mut self) {
        let panel = self.display_state.outputs.iter().find(|o| o.enabled && (o.name.starts_with("DSI-") || o.name.starts_with("eDP-")));
        let (Some(name), Some(to)) = (panel.map(|o| o.name.clone()), self.last_orientation.clone()) else { return };
        self.turn.before = None;
        self.request_rotation_transition(&name, to);
    }

    /// Looks who is in front. On the way between programs nothing turns.
    pub(crate) fn tick_turn(&mut self) {
        if self.tablet_nav.is_active() || self.builtin_shell.is_overview_open() || self.rotation_transition.is_active() {
            return;
        }
        let wants = self.front_wants();
        if wants != self.turn.wants {
            self.turn.wants = wants;
            self.handle.insert_idle(|state| state.follow_orientation());
        }
    }

    fn front_wants(&self) -> Wants {
        if !self.tablet_mode.is_on() || self.is_session_locked() {
            return Wants::Any;
        }
        let Some(w) = self.wm.active_window().filter(|w| !w.minimized) else { return Wants::Any };
        let (app, _) = w.window.app_id_and_title();
        let min = w.window.size_limits().0;
        wants_of(&app, (min.w, min.h), self.is_game_window(w), w.fullscreen_on.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phone<'a>(sensor: Option<&'a str>, auto: bool, now: &'a str) -> Held<'a> {
        Held { sensor, auto, now, tall_panel: true, upright: "normal", left: "90" }
    }

    #[test]
    fn a_program_turns_the_screen_and_gives_it_back() {
        let mut before = None;
        // Held upright and not turning by itself.
        assert_eq!(phone(Some("normal"), false, "normal").edge(Wants::Wide, &mut before).as_deref(), Some("90"));
        assert_eq!(before.as_deref(), Some("normal"));
        // Taken the other way round: the program follows.
        assert_eq!(phone(Some("270"), false, "90").edge(Wants::Wide, &mut before).as_deref(), Some("270"));
        assert_eq!(before.as_deref(), Some("normal"), "the first one counts");
        assert_eq!(phone(Some("270"), false, "270").edge(Wants::Any, &mut before).as_deref(), Some("normal"));
        assert_eq!(phone(Some("270"), false, "normal").edge(Wants::Any, &mut before), None, "a locked screen stays");
    }

    #[test]
    fn a_program_that_stands_does_not_lie_down() {
        let mut before = None;
        assert_eq!(phone(Some("90"), true, "normal").edge(Wants::Tall, &mut before).as_deref(), Some("normal"));
        assert_eq!(before, None, "nothing was turned");
        // Back to a program of any shape: the way it is held.
        assert_eq!(phone(Some("90"), true, "normal").edge(Wants::Any, &mut before).as_deref(), Some("90"));
    }

    #[test]
    fn a_wide_panel_without_a_sensor() {
        let held = |now| Held { sensor: None, auto: true, now, tall_panel: false, upright: "normal", left: "90" };
        let mut before = None;
        assert_eq!(held("normal").edge(Wants::Wide, &mut before).as_deref(), Some("normal"));
        assert_eq!(held("normal").edge(Wants::Tall, &mut before).as_deref(), Some("90"));
        assert_eq!(held("90").edge(Wants::Any, &mut before).as_deref(), Some("normal"));
        assert_eq!(held("normal").edge(Wants::Any, &mut before), None);
    }

    #[test]
    fn what_programs_want() {
        assert_eq!(wants_of("favordroid-a.game", (214, 160), true, true), Wants::Wide);
        assert_eq!(wants_of("favordroid-a.chat", (160, 214), false, false), Wants::Tall);
        assert_eq!(wants_of("favordroid-a.film", (160, 160), true, true), Wants::Any, "it has said nothing");
        assert_eq!(wants_of("steam_app_730", (0, 0), true, true), Wants::Wide);
        assert_eq!(wants_of("org.mines", (300, 200), true, false), Wants::Any, "a game in a window");
        assert_eq!(wants_of("firefox", (450, 120), false, true), Wants::Any);
    }
}
