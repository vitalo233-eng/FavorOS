//! Settings → Privacy: who uses the camera, the microphone and the screen, now and before.
//! `favor-privacy --daemon` sees and writes it, this page reads.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use favor_config::privacy::FEED;
use favor_config::tr;
use favor_privacy::history::{self, Span};
use favor_privacy::{Sensor, State, Use};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::watched::Watched;
use crate::{SensorsUi, SettingsWindow, UseRow};

pub const PAGE: i32 = 28;

fn on(ui: &SettingsWindow) -> SensorsUi<'_> {
    ui.global::<SensorsUi>()
}

fn kind(s: Sensor) -> i32 {
    match s {
        Sensor::Camera => 0,
        Sensor::Microphone => 1,
        Sensor::Screen => 2,
    }
}

fn name(u: &Use) -> String {
    // A program may call itself anything; the file it runs is shown when it is another word.
    let (a, p) = (u.app.to_lowercase(), u.program.to_lowercase());
    if p.is_empty() || a.contains(&p) || p.contains(&a) {
        u.app.clone()
    } else {
        format!("{} ({})", u.app, u.program)
    }
}

fn local(ms: u64) -> libc::tm {
    // SAFETY: plain C structures filled by the call.
    unsafe {
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&((ms / 1000) as libc::time_t), &mut t);
        t
    }
}

fn when(s: &Span, now_ms: u64) -> String {
    let (t, today) = (local(s.from_ms), local(now_ms));
    let time = format!("{:02}:{:02}", t.tm_hour, t.tm_min);
    let mut out = if (t.tm_year, t.tm_yday) == (today.tm_year, today.tm_yday) { time } else { format!("{:02}.{:02}, {time}", t.tm_mday, t.tm_mon + 1) };
    if let Some(to) = s.to_ms {
        let secs = to.saturating_sub(s.from_ms) / 1000;
        out += " · ";
        out += &match secs {
            0..=59 => tr!("{} с", "{} s", "{} с", secs.max(1)),
            60..=3599 => tr!("{} мин", "{} min", "{} хв", secs / 60),
            _ => tr!("{} ч {} мин", "{} h {} min", "{} год {} хв", secs / 3600, secs / 60 % 60),
        };
    }
    out
}

fn rows(list: Vec<UseRow>) -> ModelRc<UseRow> {
    ModelRc::new(VecModel::from(list))
}

fn show_state(ui: &SettingsWindow, s: &State) {
    let who = |sensor| {
        let mut n: Vec<String> = s.uses.iter().filter(|u| u.sensor == sensor).map(|u| u.app.clone()).collect();
        n.dedup();
        n.join(", ")
    };
    let free = || tr!("Не используется", "Not in use", "Не використовується");
    on(ui).set_running(true);
    on(ui).set_starting(false);
    on(ui).set_sound_system(s.sound_system);
    on(ui).set_problem(if s.problem.is_empty() { "".into() } else { tr!("Выключить удалось не всё: {}", "Not everything could be turned off: {}", "Вимкнути вдалося не все: {}", s.problem).into() });
    on(ui).set_camera_active(s.camera);
    on(ui).set_mic_active(s.microphone);
    on(ui).set_screen_active(s.screen);
    let all_off = !s.cameras.is_empty() && s.cameras.iter().all(|c| c.off);
    on(ui).set_camera_state(
        if s.camera {
            who(Sensor::Camera)
        } else if all_off {
            tr!("Выключена", "Off", "Вимкнено")
        } else if s.cameras.is_empty() {
            tr!("Камеры нет", "No camera", "Камери немає")
        } else {
            free()
        }
        .into(),
    );
    let muted = !s.microphones.is_empty() && s.microphones.iter().all(|m| m.off);
    on(ui).set_mic_state(
        if muted {
            tr!("Выключен", "Off", "Вимкнено")
        } else if s.microphone {
            who(Sensor::Microphone)
        } else if s.sound_system && s.microphones.is_empty() {
            tr!("Микрофона нет", "No microphone", "Мікрофона немає")
        } else {
            free()
        }
        .into(),
    );
    on(ui).set_screen_state(if s.screen { who(Sensor::Screen) } else { tr!("Никто не смотрит", "Nobody watches", "Ніхто не дивиться") }.into());
    on(ui).set_uses(rows(s.uses.iter().map(|u| UseRow { kind: kind(u.sensor), app: name(u).into(), detail: "".into() }).collect()));
    on(ui).set_has_switchable_camera(s.cameras.iter().any(|c| c.can_switch));
    let fixed: Vec<&str> = s.cameras.iter().filter(|c| !c.can_switch).map(|c| c.name.as_str()).collect();
    on(ui).set_camera_note(
        if fixed.is_empty() { String::new() } else { tr!("{}: эту камеру система отключить не умеет. Закройте её шторкой.", "{}: the system cannot turn this camera off. Cover it.", "{}: цю камеру система вимкнути не вміє. Закрийте її шторкою.", fixed.join(", ")) }.into(),
    );
}

fn show_history(ui: &SettingsWindow, spans: &[Span]) {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    on(ui).set_history(rows(spans.iter().map(|s| UseRow { kind: kind(s.what.sensor), app: name(&s.what).into(), detail: when(s, now).into() }).collect()));
}

fn stamp(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).ok()?.modified().ok()
}

fn log() -> PathBuf {
    history::path(&favor_config::favor_root())
}

/// Looks only at the times of two files; the page changes when one of them does.
pub fn shown(ui: &SettingsWindow, page: i32) {
    static OPEN: Watched = Watched::new();
    let weak = ui.as_weak();
    let mut seen = None;
    OPEN.shown(page == PAGE, move || {
        let state = State::read(Path::new(FEED), Path::new("/proc"));
        let now = Some((stamp(Path::new(FEED)), stamp(&log()), state.is_some()));
        if now != seen {
            seen = now;
            let spans = history::read(&log(), 60);
            let sent = weak.upgrade_in_event_loop(move |ui| {
                match &state {
                    Some(s) => show_state(&ui, s),
                    None => on(&ui).set_running(false),
                }
                show_history(&ui, &spans);
            });
            if sent.is_err() {
                return false;
            }
        }
        std::thread::sleep(Duration::from_millis(700));
        true
    });
}

pub fn wire(ui: &SettingsWindow) {
    let weak = ui.as_weak();
    on(ui).on_clear_history(move || {
        let Some(ui) = weak.upgrade() else { return };
        match history::clear(&log()) {
            Ok(()) => show_history(&ui, &[]),
            Err(e) => on(&ui).set_problem(tr!("История не очищена: {}", "The history was not cleared: {}", "Історію не очищено: {}", e).into()),
        }
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    let device = |name: &str, off| favor_privacy::Device { name: name.into(), off, can_switch: true };
    let using = |sensor, app: &str, program: &str| Use { sensor, app: app.into(), program: program.into() };
    let mut s = State { sound_system: true, ..Default::default() };
    s.cameras = vec![device("Webcam", false)];
    s.microphones = vec![device("Microphone", true)];
    s.set_uses(vec![using(Sensor::Camera, "Firefox", "firefox")]);
    show_state(ui, &s);
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let span = |sensor, app: &str, ago: u64, secs: u64| Span { what: using(sensor, app, ""), from_ms: now - ago * 1000, to_ms: Some(now - ago * 1000 + secs * 1000) };
    show_history(ui, &[span(Sensor::Camera, "Firefox", 90_000, 1500), span(Sensor::Screen, "Meeting", 95_000, 4000), span(Sensor::Microphone, "Voice chat", 200_000, 40)]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_cannot_hide_behind_a_name() {
        let u = |app: &str, program: &str| name(&Use { sensor: Sensor::Camera, app: app.into(), program: program.into() });
        assert_eq!(u("Firefox", "firefox-bin"), "Firefox");
        assert_eq!(u("Firefox", "evil"), "Firefox (evil)");
        assert_eq!(u("OBS", ""), "OBS");
    }
}
