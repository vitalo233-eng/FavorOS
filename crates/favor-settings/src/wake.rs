//! Settings → Power: the screen by touch and hand.

use favor_config::{board, wake::DesktopTap, Hush, Settings};
use slint::ComponentHandle;

use crate::{SettingsWindow, WakeUi};

pub fn load_config(ui: &SettingsWindow, s: &Settings) {
    let (p, w) = (ui.global::<WakeUi>(), &s.wake);
    p.set_on_lift(w.on_lift);
    p.set_on_tap(w.on_tap);
    p.set_desktop_tap(DesktopTap::ALL.iter().position(|t| *t == w.desktop_tap).unwrap_or(0) as i32);
    p.set_hush(Hush::ALL.iter().position(|h| *h == s.audio.hush).unwrap_or(0) as i32);
}

pub fn store_config(ui: &SettingsWindow, s: &mut Settings) {
    let p = ui.global::<WakeUi>();
    s.audio.hush = Hush::ALL[p.get_hush().clamp(0, 2) as usize];
    let w = &mut s.wake;
    w.on_lift = p.get_on_lift();
    w.on_tap = p.get_on_tap();
    w.desktop_tap = DesktopTap::ALL[p.get_desktop_tap().clamp(0, 2) as usize];
}

pub fn wire(ui: &SettingsWindow) {
    let p = ui.global::<WakeUi>();
    p.set_can_tap(!board::tap_wakers().is_empty());
    p.set_has_touch(board::has_touch_screen());
}

pub fn demo_data(ui: &SettingsWindow) {
    let p = ui.global::<WakeUi>();
    p.set_can_lift(true);
    p.set_can_tap(true);
    p.set_has_touch(true);
    p.set_on_lift(true);
    p.set_desktop_tap(2);
}
