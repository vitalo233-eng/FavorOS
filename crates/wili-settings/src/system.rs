//! Sound/brightness/battery and remote-access pages.

use crate::SettingsWindow;
use slint::{ComponentHandle, SharedString};
use std::path::PathBuf;
use wili_sys::{hardware, remote};

fn battery_text(b: &hardware::BatteryStatus) -> SharedString {
    if b.charging {
        slint::format!("{}% · charging", b.percent)
    } else {
        slint::format!("{}%", b.percent)
    }
}

fn local_address() -> String {
    wili_sys::wireless::detect_wifi_interface()
        .and_then(|i| wili_sys::wireless::query_iface_ipv4(&i))
        .unwrap_or_default()
}

pub fn wire(ui: &SettingsWindow) {
    if let Some((vol, muted)) = hardware::read_pipewire_volume() {
        ui.set_has_audio(true);
        ui.set_volume(vol);
        ui.set_muted(muted);
    }
    let backlight: Option<PathBuf> = match hardware::read_backlight() {
        Some((pct, path)) => {
            ui.set_has_backlight(path.is_some());
            ui.set_brightness(pct);
            path
        }
        None => None,
    };
    if let Some(b) = hardware::read_battery() {
        ui.set_battery(battery_text(&b));
    }
    ui.on_volume_changed(|v| hardware::set_pipewire_volume(v));
    ui.on_mute_changed(|_| hardware::toggle_pipewire_mute());
    ui.on_brightness_changed(move |v| {
        hardware::write_backlight(backlight.as_deref(), v);
    });

    let root = wili_config::winos_root();
    let cfg = remote::RemoteAccessConfig::load(&root);
    ui.set_remote_ssh(cfg.ssh_enabled);
    ui.set_remote_ssh_password(cfg.ssh_allow_password);
    ui.set_remote_rdp(cfg.rdp_enabled);
    ui.set_remote_vnc(cfg.vnc_enabled);
    ui.set_remote_address(local_address().into());
    let weak = ui.as_weak();
    ui.on_remote_apply(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut cfg = remote::RemoteAccessConfig::load(&root);
        let (ssh_changed, rdp_changed, vnc_changed) =
            (cfg.ssh_enabled != ui.get_remote_ssh() || cfg.ssh_allow_password != ui.get_remote_ssh_password(),
             cfg.rdp_enabled != ui.get_remote_rdp(),
             cfg.vnc_enabled != ui.get_remote_vnc());
        cfg.ssh_enabled = ui.get_remote_ssh();
        cfg.ssh_allow_password = ui.get_remote_ssh_password();
        cfg.rdp_enabled = ui.get_remote_rdp();
        cfg.vnc_enabled = ui.get_remote_vnc();
        ui.set_remote_busy(true);
        let root = root.clone();
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let mut msgs = Vec::new();
            if ssh_changed {
                msgs.push(remote::apply_ssh_service(&root, &cfg).unwrap_or_else(|e| e));
            }
            if rdp_changed {
                msgs.push(remote::apply_rdp_service(&root, &cfg).unwrap_or_else(|e| e));
            }
            if vnc_changed {
                msgs.push(remote::apply_vnc_service(&root, &cfg).unwrap_or_else(|e| e));
            }
            let text = msgs.join("\n");
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_remote_busy(false);
                    ui.set_remote_message(text.into());
                }
            });
        });
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    ui.set_has_audio(true);
    ui.set_volume(64.0);
    ui.set_has_backlight(true);
    ui.set_brightness(80.0);
    ui.set_battery(battery_text(&hardware::BatteryStatus { percent: 76, charging: true }));
    ui.set_remote_ssh(true);
    ui.set_remote_ssh_password(true);
    ui.set_remote_address("192.168.1.111".into());
}
