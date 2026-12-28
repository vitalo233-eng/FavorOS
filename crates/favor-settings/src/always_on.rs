//! Settings → Always-on display.

use favor_config::{always_on::{AlwaysOnFace, AlwaysOnWhen}, Settings};
use slint::ComponentHandle;

use crate::{AlwaysOnUi, SettingsWindow};

pub fn load_config(ui: &SettingsWindow, s: &Settings) {
    let (p, a) = (ui.global::<AlwaysOnUi>(), &s.always_on);
    p.set_on(a.enabled);
    p.set_when((a.when == AlwaysOnWhen::Charging) as i32);
    p.set_battery_min(a.battery_min as i32);
    p.set_mains_min(a.mains_min as i32);
    p.set_on_tap(a.on_tap);
    p.set_on_lift(a.on_lift);
    p.set_on_mouse(a.on_mouse);
    p.set_night_off(a.night_off);
    p.set_night_from(a.night_from.as_str().into());
    p.set_night_to(a.night_to.as_str().into());
    p.set_face(AlwaysOnFace::ALL.iter().position(|f| *f == a.face).unwrap_or(0) as i32);
    p.set_tinted(a.tinted);
    p.set_brightness(a.brightness as f32);
    p.set_adapt(a.adapt);
    p.set_date(a.date);
    p.set_battery(a.battery);
    p.set_notifications(a.notifications);
    p.set_weather(a.weather);
    p.set_city(a.city.as_str().into());
    p.set_fahrenheit(a.fahrenheit);
    show_now(ui, s);
}

/// The time and date of the preview.
pub fn show_now(ui: &SettingsWindow, s: &Settings) {
    let p = ui.global::<AlwaysOnUi>();
    let now = favor_ui::clock::now(&s.locale.timezone);
    let text = favor_ui::clock::time_text(&now, s.panel.clock_24h, false);
    let (time, suffix) = text.split_once(' ').unwrap_or((&text, ""));
    let (hh, mm) = time.split_once(':').unwrap_or((time, ""));
    p.set_hh(hh.into());
    p.set_mm(mm.into());
    p.set_suffix(suffix.into());
    p.set_minutes((now.hour * 60 + now.minute) as i32);
    let day = favor_ui::clock::long_date(&now, &s.locale.language);
    let mut c = day.chars();
    p.set_today(c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default().into());
}

pub fn store_config(ui: &SettingsWindow, s: &mut Settings) {
    let (p, a) = (ui.global::<AlwaysOnUi>(), &mut s.always_on);
    a.enabled = p.get_on();
    a.when = if p.get_when() == 1 { AlwaysOnWhen::Charging } else { AlwaysOnWhen::Always };
    a.battery_min = p.get_battery_min().max(0) as u32;
    a.mains_min = p.get_mains_min().max(0) as u32;
    a.on_tap = p.get_on_tap();
    a.on_lift = p.get_on_lift();
    a.on_mouse = p.get_on_mouse();
    a.night_off = p.get_night_off();
    a.night_from = crate::hhmm(&p.get_night_from(), &a.night_from);
    a.night_to = crate::hhmm(&p.get_night_to(), &a.night_to);
    a.face = AlwaysOnFace::ALL[p.get_face().clamp(0, 3) as usize];
    a.tinted = p.get_tinted();
    a.brightness = (p.get_brightness().round() as u32).clamp(5, 100);
    a.adapt = p.get_adapt();
    a.date = p.get_date();
    a.battery = p.get_battery();
    a.notifications = p.get_notifications();
    a.weather = p.get_weather();
    a.city = p.get_city().trim().to_string();
    a.fahrenheit = p.get_fahrenheit();
}

pub fn wire(ui: &SettingsWindow) {
    let p = ui.global::<AlwaysOnUi>();
    // The battery's firmware answers slowly.
    std::thread::spawn({
        let ui = ui.as_weak();
        move || {
            let has = favor_sys::power::battery_in(std::path::Path::new("/sys")).is_some();
            let _ = ui.upgrade_in_event_loop(move |ui| ui.global::<AlwaysOnUi>().set_has_battery(has));
        }
    });
    p.set_has_light_sensor(favor_config::board::can_sense_light());
    p.set_can_tap(favor_config::board::can_feel_when_dark());
    p.set_has_mouse(favor_config::board::has_mouse());
    if favor_config::board::may_notice_lift() {
        let ui = ui.as_weak();
        std::thread::spawn(move || {
            let can = std::process::Command::new("/usr/bin/favor-sensors").arg("--can-lift").status().is_ok_and(|s| s.success());
            let _ = ui.upgrade_in_event_loop(move |ui| {
                ui.global::<AlwaysOnUi>().set_can_lift(can);
                ui.global::<crate::WakeUi>().set_can_lift(can);
            });
        });
    }
}

pub fn demo_data(ui: &SettingsWindow, lang: &str) {
    let mut s = Settings::default();
    s.locale.language = lang.into();
    (s.always_on.enabled, s.always_on.weather) = (true, true);
    load_config(ui, &s);
    let p = ui.global::<AlwaysOnUi>();
    p.set_has_battery(true);
    p.set_has_light_sensor(true);
    p.set_can_tap(true);
    p.set_can_lift(true);
}
