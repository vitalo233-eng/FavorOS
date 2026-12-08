//! Remote-access page wiring (SSH, RDP, VNC).
//! Audio, Display brightness, and Power live in their own modules (`audio.rs`, `display.rs`, `power.rs`).

use crate::SettingsWindow;
use slint::ComponentHandle;
use favor_sys::remote;

fn local_address() -> String {
    favor_sys::wireless::detect_wifi_interface()
        .and_then(|i| favor_sys::wireless::query_iface_ipv4(&i))
        .unwrap_or_default()
}

pub fn wire(ui: &SettingsWindow) {
    let root = favor_config::favor_root();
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
        let (ssh_changed, rdp_changed, vnc_changed) = (
            cfg.ssh_enabled != ui.get_remote_ssh() || cfg.ssh_allow_password != ui.get_remote_ssh_password(),
            cfg.rdp_enabled != ui.get_remote_rdp(),
            cfg.vnc_enabled != ui.get_remote_vnc(),
        );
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
    ui.set_remote_ssh(true);
    ui.set_remote_ssh_password(true);
    ui.set_remote_address("192.168.1.111".into());
}
