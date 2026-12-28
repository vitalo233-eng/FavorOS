//! «Power» page backend: battery details, power mode (ACPI platform_profile /
//! powerprofilesctl / CPU EPP), screen blank and automatic suspend timeouts.

use crate::SettingsWindow;
use slint::{ComponentHandle, SharedString};
use favor_config::{PowerProfile, Settings};
use favor_sys::power::{self, BatteryState, PowerBackend, PowerMode, PowerSnapshot};

pub const POWER_PAGE: i32 = 14;

/// Screen blank choices in minutes (`0` = Never).
pub const SCREEN_BLANK_MIN: [u32; 7] = [1, 2, 5, 10, 15, 30, 0];
/// Automatic suspend on battery in minutes (`0` = Never).
pub const SUSPEND_BAT_MIN: [u32; 7] = [15, 20, 30, 45, 60, 120, 0];
/// Automatic suspend when plugged in (`0` = Never).
pub const SUSPEND_AC_MIN: [u32; 5] = [15, 30, 60, 120, 0];

fn nearest_index(list: &[u32], val: u32) -> i32 {
    if let Some(i) = list.iter().position(|&x| x == val) {
        return i as i32;
    }
    if val == 0 {
        return (list.len() - 1) as i32;
    }
    list.iter()
        .enumerate()
        .filter(|(_, &v)| v > 0)
        .min_by_key(|(_, &v)| v.abs_diff(val))
        .map(|(i, _)| i as i32)
        .unwrap_or(0)
}

fn connected_sleep(s: &Settings) -> bool {
    s.power.connected_sleep.unwrap_or_else(favor_sys::wifi_wake::handheld)
}

pub fn load_config(ui: &SettingsWindow, s: &Settings) {
    ui.set_screen_off(nearest_index(&SCREEN_BLANK_MIN, s.session.screen_off_min));
    ui.set_suspend_battery(nearest_index(&SUSPEND_BAT_MIN, s.power.suspend_battery_min));
    ui.set_suspend_ac(nearest_index(&SUSPEND_AC_MIN, s.power.suspend_ac_min));
    ui.set_connected_sleep(connected_sleep(s));
    let lid = |a| favor_config::LidAction::ALL.iter().position(|x| *x == a).unwrap_or(0) as i32;
    ui.set_lid_battery(lid(s.power.lid_battery));
    ui.set_lid_ac(lid(s.power.lid_ac));
    ui.set_power_mode(match s.power.profile {
        PowerProfile::PowerSaver => 0,
        PowerProfile::Balanced => 1,
        PowerProfile::Performance => 2,
    });
}

pub fn store_config(ui: &SettingsWindow, s: &mut Settings) {
    s.session.screen_off_min =
        SCREEN_BLANK_MIN[ui.get_screen_off().clamp(0, SCREEN_BLANK_MIN.len() as i32 - 1) as usize];
    s.power.suspend_battery_min =
        SUSPEND_BAT_MIN[ui.get_suspend_battery().clamp(0, SUSPEND_BAT_MIN.len() as i32 - 1) as usize];
    s.power.suspend_ac_min =
        SUSPEND_AC_MIN[ui.get_suspend_ac().clamp(0, SUSPEND_AC_MIN.len() as i32 - 1) as usize];
    if ui.get_connected_sleep() != connected_sleep(s) {
        s.power.connected_sleep = Some(ui.get_connected_sleep());
    }
    let all = favor_config::LidAction::ALL;
    s.power.lid_battery = all[ui.get_lid_battery().clamp(0, all.len() as i32 - 1) as usize];
    s.power.lid_ac = all[ui.get_lid_ac().clamp(0, all.len() as i32 - 1) as usize];
    s.power.profile = match ui.get_power_mode() {
        0 => PowerProfile::PowerSaver,
        2 => PowerProfile::Performance,
        _ => PowerProfile::Balanced,
    };
}

fn apply_snapshot(ui: &SettingsWindow, snap: &PowerSnapshot) {
    if let Some(b) = &snap.battery {
        ui.set_battery(b.percent as i32);
        ui.set_battery_state(match b.state {
            BatteryState::Charging => 1,
            BatteryState::Discharging => 2,
            BatteryState::Full => 3,
            BatteryState::NotCharging => 4,
            BatteryState::Unknown => 0,
        });
        ui.set_battery_time_min(b.time_remaining_min.map(|m| m as i32).unwrap_or(-1));
    } else {
        ui.set_battery(-1);
        ui.set_battery_state(0);
        ui.set_battery_time_min(-1);
    }
    ui.set_ac_online(snap.ac_online);
    ui.set_power_backend(match snap.backend {
        PowerBackend::None => 0,
        PowerBackend::PlatformProfile => 1,
        PowerBackend::PowerProfilesCtl => 2,
        PowerBackend::CpuEpp | PowerBackend::CpuFreq => 3,
    });
    if snap.backend != PowerBackend::None {
        ui.set_power_mode(match snap.mode {
            PowerMode::PowerSaver => 0,
            PowerMode::Balanced => 1,
            PowerMode::Performance => 2,
        });
    }
}

/// Reads the battery and the power mode aside and shows them.
fn probe(ui: &SettingsWindow) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let snap = power::probe_power();
        let _ = weak.upgrade_in_event_loop(move |ui| apply_snapshot(&ui, &snap));
    });
}

pub fn wire(ui: &SettingsWindow) {
    // The firmware of a phone answers for its battery in tens of milliseconds: not before the
    // window is there.
    probe(ui);

    {
        let weak = ui.as_weak();
        ui.on_power_mode_selected(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_power_mode(idx);
            ui.set_power_message(SharedString::new());
            ui.invoke_changed();
            let mode = match idx {
                0 => PowerMode::PowerSaver,
                2 => PowerMode::Performance,
                _ => PowerMode::Balanced,
            };
            let weak2 = ui.as_weak();
            std::thread::spawn(move || {
                let res = power::set_power_mode(mode);
                let snap = power::probe_power();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak2.upgrade() {
                        apply_snapshot(&ui, &snap);
                        if let Err(e) = res {
                            ui.set_power_message(e.into());
                        }
                    }
                });
            });
        });
    }

    ui.set_has_lid(!favor_sys::wifi_wake::handheld());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let wakes = favor_sys::wifi_wake::possible();
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_wifi_wakes(wakes));
    });

    // Refresh battery & profile periodically while the Power page is open.
    let timer = std::rc::Rc::new(slint::Timer::default());
    let weak = ui.as_weak();
    let timer_keep = timer.clone();
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_secs(5),
        move || {
            let _ = &timer_keep;
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_section() != POWER_PAGE {
                return;
            }
            probe(&ui);
        },
    );
}

pub fn demo_data(ui: &SettingsWindow) {
    ui.set_battery(78);
    ui.set_battery_state(1);
    ui.set_battery_time_min(45);
    ui.set_ac_online(true);
    ui.set_power_mode(1);
    ui.set_power_backend(1);
    ui.set_screen_off(3); // 10 min
    ui.set_suspend_battery(1); // 20 min
    ui.set_suspend_ac(4); // Never
    ui.set_wifi_wakes(true);
    ui.set_connected_sleep(true);
}
