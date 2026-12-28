//! Settings → Privacy: the switches, and the doors to programs of their own. Who uses the camera
//! and the microphone is in `sensors`.

use std::process::Stdio;

use favor_config::{tr, Settings};
use slint::ComponentHandle;

use crate::SettingsWindow;

/// Programs this page opens.
const PROGRAMS: [&str; 3] = ["favor-vault", "favor-timecapsule", "favor-migrate"];

pub fn load(ui: &SettingsWindow, s: &Settings) {
    ui.set_privacy_indicators(s.privacy.show_topbar_indicators);
    ui.set_privacy_history(s.privacy.audit_enabled);
    ui.set_privacy_camera_off(s.privacy.camera_kill_switch);
    ui.set_privacy_microphone_off(s.privacy.mic_kill_switch);
}

pub fn store(ui: &SettingsWindow, s: &mut Settings) {
    s.privacy.show_topbar_indicators = ui.get_privacy_indicators();
    s.privacy.audit_enabled = ui.get_privacy_history();
    s.privacy.camera_kill_switch = ui.get_privacy_camera_off();
    s.privacy.mic_kill_switch = ui.get_privacy_microphone_off();
}

pub fn wire(ui: &SettingsWindow) {
    let weak = ui.as_weak();
    ui.on_open_program(move |bin| {
        let bin = bin.to_string();
        if !PROGRAMS.contains(&bin.as_str()) {
            return;
        }
        // Settings runs as the system; programs of the person start as the person.
        let mut c = favor_fileops::apps::user_command(&[bin.as_str()]);
        match c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
            Err(e) => {
                eprintln!("favor-settings: {bin}: {e}");
                if let Some(ui) = weak.upgrade() {
                    ui.global::<crate::SensorsUi>().set_problem(tr!("Программа не открылась: {}", "The program did not open: {}", "Програма не відкрилася: {}", e).into());
                }
            }
        }
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    ui.set_privacy_microphone_off(true);
}
