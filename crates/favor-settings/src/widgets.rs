//! Settings → Desktop → Widgets. `favor-widgets --cards` and `--card NAME on|off`, run as the
//! person, read and keep the choice and bring the desktop in line with it.

use std::process::Stdio;

use favor_config::tr;
use slint::ComponentHandle;

use crate::{SettingsWindow, WidgetsUi};

const PAGE: i32 = 22;

fn show(ui: &SettingsWindow, cards: Result<String, String>) {
    let w = ui.global::<WidgetsUi>();
    match cards {
        Ok(text) => {
            for (name, on) in text.lines().filter_map(|l| l.split_once('=')) {
                let on = on.trim() == "on";
                match name.trim() {
                    "desktop" => w.set_on_desktop(on),
                    "clock" => w.set_clock(on),
                    "agenda" => w.set_agenda(on),
                    "system" => w.set_system(on),
                    "batteries" => w.set_batteries(on),
                    "notes" => w.set_notes(on),
                    _ => {}
                }
            }
            w.set_problem("".into());
        }
        Err(e) => w.set_problem(tr!("Не удалось: {}", "Did not work: {}", "Не вдалося: {}", e).into()),
    }
}

fn ask(args: &[&str]) -> Result<String, String> {
    let out = favor_fileops::apps::user_command(&[&["favor-widgets"], args].concat()).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn shown(ui: &SettingsWindow, page: i32) {
    if page == PAGE {
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let cards = ask(&["--cards"]);
            let _ = weak.upgrade_in_event_loop(move |ui| show(&ui, cards));
        });
    }
}

pub fn wire(ui: &SettingsWindow) {
    // One change after another: each starts the desktop part anew.
    let (tx, rx) = std::sync::mpsc::channel::<(String, bool)>();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        for (name, on) in rx {
            let failure = ask(&["--card", &name, if on { "on" } else { "off" }]).err();
            // A failed switch goes back to what is true.
            let cards = if failure.is_some() { ask(&["--cards"]) } else { continue };
            let sent = weak.upgrade_in_event_loop(move |ui| {
                show(&ui, cards);
                if let Some(e) = failure {
                    show(&ui, Err(e));
                }
            });
            if sent.is_err() {
                return;
            }
        }
    });
    ui.global::<WidgetsUi>().on_changed(move |name, on| drop(tx.send((name.into(), on))));
}

pub fn demo_data(ui: &SettingsWindow) {
    show(ui, Ok("desktop=on".into()));
}
