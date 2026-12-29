//! The button of a pen that tells of it over Bluetooth (Lenovo Tab Pen Plus): not down and up, but
//! how often it was pressed, also far from the screen. The rule 71-favoros-pen-button.rules makes
//! keys of it that no keyboard here has.
//!
//! At the screen the presses are the buttons of a pen, as chosen in Settings. Away from it the pen
//! is a remote control, as with Lenovo: for slides, the camera and the player.

use smithay::backend::input::KeyState;
use smithay::wayland::tablet_manager::TabletSeatTrait;

use crate::input_handler::{BTN_STYLUS, BTN_STYLUS2, BTN_STYLUS3};
use crate::state::{Backend, FavorState};

/// KEY_MACRO27
const FIRST_KEY: u32 = 0x2aa;

const KEY_SPACE: u32 = 57;
const KEY_TAB: u32 = 15;
const KEY_RIGHT: u32 = 106;
const KEY_PAGEUP: u32 = 104;
const KEY_PAGEDOWN: u32 = 109;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PenPress {
    Once,
    Twice,
    Thrice,
    Held,
}

impl PenPress {
    /// From the evdev code of a key.
    pub fn of_key(code: u32) -> Option<Self> {
        [Self::Once, Self::Twice, Self::Thrice, Self::Held].get(code.checked_sub(FIRST_KEY)? as usize).copied()
    }

    /// The button of a pen it stands for.
    fn button(self) -> Option<u32> {
        match self {
            Self::Once => Some(BTN_STYLUS),
            Self::Twice => Some(BTN_STYLUS2),
            Self::Held => Some(BTN_STYLUS3),
            Self::Thrice => None,
        }
    }
}

/// What the pen does from afar.
#[derive(Debug, PartialEq, Eq)]
enum Remote {
    Key(u32),
    Player(&'static str),
}

/// `app`: the window in use, and whether it fills the screen.
fn remote(press: PenPress, app: Option<(&str, bool)>, player: bool) -> Option<Remote> {
    let app = app.map(|(id, full)| (id.to_ascii_lowercase(), full));
    let slides = app.as_ref().is_some_and(|(id, full)| *full && ["libreoffice", "soffice", "onlyoffice", "wpp", "powerpnt"].iter().any(|p| id.starts_with(p)));
    if slides {
        return match press {
            PenPress::Once => Some(Remote::Key(KEY_PAGEDOWN)),
            PenPress::Twice => Some(Remote::Key(KEY_PAGEUP)),
            _ => None,
        };
    }
    // The keys of our own camera: shutter, next mode, the other camera.
    if app.is_some_and(|(id, _)| id == "favor-camera") {
        return match press {
            PenPress::Once => Some(Remote::Key(KEY_SPACE)),
            PenPress::Twice => Some(Remote::Key(KEY_RIGHT)),
            PenPress::Held => Some(Remote::Key(KEY_TAB)),
            PenPress::Thrice => None,
        };
    }
    match press {
        _ if !player => None,
        PenPress::Once => Some(Remote::Player("toggle")),
        PenPress::Twice => Some(Remote::Player("next")),
        PenPress::Thrice => Some(Remote::Player("previous")),
        PenPress::Held => None,
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// `true`: the key was the button of a pen.
    pub(crate) fn pen_button_key(&mut self, code: u32, state: KeyState, time: u32) -> bool {
        let Some(press) = PenPress::of_key(code) else { return false };
        // Its release comes at once and means nothing.
        if state == KeyState::Pressed {
            self.pen_pressed(press, time);
        }
        true
    }

    pub fn pen_pressed(&mut self, press: PenPress, time: u32) {
        if self.is_calibrating_pen() {
            return;
        }
        if let Some((dev_id, tool)) = self.tablet_rt.tool_near.clone() {
            let Some(button) = press.button() else { return };
            let tool = self.seat.tablet_seat().get_tool(&tool);
            for pressed in [true, false] {
                self.pen_button(&dev_id, tool.clone(), button, pressed, time);
            }
            return;
        }
        let locked = self.is_session_locked();
        let app = self.wm.active_window().filter(|_| !locked).map(|w| (w.window.app_id_and_title().0, w.fullscreen_on.is_some()));
        let player = self.builtin_shell.player.as_ref().map(|p| p.name.clone());
        match remote(press, app.as_ref().map(|(id, full)| (id.as_str(), *full)), player.is_some()) {
            Some(Remote::Key(code)) => self.inject_chord(code, &[]),
            Some(Remote::Player(what)) => self.player_command(&player.unwrap_or_default(), what),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keys_of_the_rule() {
        assert_eq!(PenPress::of_key(0x2aa), Some(PenPress::Once));
        assert_eq!(PenPress::of_key(0x2ad), Some(PenPress::Held));
        assert_eq!(PenPress::of_key(0x2ae), None);
        assert_eq!(PenPress::of_key(30), None);
    }

    #[test]
    fn from_afar_it_controls_what_is_in_use() {
        use PenPress::*;
        let slides = Some(("libreoffice-impress", true));
        assert_eq!(remote(Once, slides, true), Some(Remote::Key(KEY_PAGEDOWN)), "slides go before the music");
        assert_eq!(remote(Twice, slides, true), Some(Remote::Key(KEY_PAGEUP)));
        assert_eq!(remote(Once, Some(("libreoffice-impress", false)), true), Some(Remote::Player("toggle")), "still being written");
        assert_eq!(remote(Held, Some(("favor-camera", false)), false), Some(Remote::Key(KEY_TAB)));
        assert_eq!(remote(Thrice, None, true), Some(Remote::Player("previous")));
        assert_eq!(remote(Once, Some(("firefox", false)), false), None, "nothing plays: nothing happens");
    }
}
