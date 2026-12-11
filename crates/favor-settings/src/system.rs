//! Remote-access page wiring (SSH, RDP, VNC).
//! Audio, Display brightness, and Power live in their own modules (`audio.rs`, `display.rs`, `power.rs`).

use crate::SettingsWindow;
use slint::{ComponentHandle, ModelRc, VecModel};
use favor_sys::remote;

fn local_address() -> String {
    favor_sys::wireless::detect_wifi_interface()
        .and_then(|i| favor_sys::wireless::query_iface_ipv4(&i))
        .unwrap_or_default()
}

/// "comment" (or a short key fingerprint when there is none) and "type · …tail" for one key line.
fn key_row(line: &str) -> crate::SshKeyRow {
    let mut parts = line.split_whitespace();
    let kind = parts.next().unwrap_or_default().to_string();
    let blob = parts.next().unwrap_or_default();
    let comment: Vec<&str> = parts.collect();
    let tail: String = blob.chars().rev().take(12).collect::<Vec<_>>().into_iter().rev().collect();
    let title = if comment.is_empty() { format!("…{tail}") } else { comment.join(" ") };
    crate::SshKeyRow { title: title.into(), subtitle: format!("{kind} · …{tail}").into() }
}

fn refresh_keys(ui: &SettingsWindow, root: &std::path::Path) {
    let rows: Vec<_> = remote::load_ssh_authorized_keys(root).iter().map(|k| key_row(k)).collect();
    ui.set_remote_ssh_keys(ModelRc::new(VecModel::from(rows)));
}

pub fn wire(ui: &SettingsWindow) {
    let root = favor_config::favor_root();
    refresh_keys(ui, &root);
    {
        let weak = ui.as_weak();
        let root = root.clone();
        ui.on_remote_add_key(move |key| {
            let Some(ui) = weak.upgrade() else { return };
            match remote::add_ssh_authorized_key(&root, &key) {
                Ok(_) => {
                    ui.set_remote_new_key("".into());
                    ui.set_remote_key_error("".into());
                }
                Err(e) => ui.set_remote_key_error(e.into()),
            }
            refresh_keys(&ui, &root);
        });
    }
    {
        let weak = ui.as_weak();
        let root = root.clone();
        ui.on_remote_remove_key(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            if let Ok(i) = usize::try_from(i) {
                if let Err(e) = remote::remove_ssh_authorized_key(&root, i) {
                    ui.set_remote_key_error(e.into());
                }
            }
            refresh_keys(&ui, &root);
        });
    }
    let cfg = remote::RemoteAccessConfig::load(&root);
    ui.set_remote_ssh(cfg.ssh_enabled);
    ui.set_remote_ssh_password(cfg.ssh_allow_password);
    ui.set_remote_rdp(cfg.rdp_enabled);
    ui.set_remote_vnc(cfg.vnc_enabled);
    ui.set_remote_address(local_address().into());
    ui.set_remote_has_desktop_password(!cfg.rdp_password.is_empty());
    {
        let weak = ui.as_weak();
        let root = root.clone();
        ui.on_remote_set_desktop_password(move |pw| {
            let Some(ui) = weak.upgrade() else { return };
            let mut cfg = remote::RemoteAccessConfig::load(&root);
            cfg.rdp_password = pw.to_string();
            cfg.vnc_password = pw.to_string();
            ui.set_remote_busy(true);
            ui.set_remote_new_desktop_password("".into());
            ui.set_remote_has_desktop_password(!pw.is_empty());
            let root = root.clone();
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let mut msgs = Vec::new();
                if cfg.rdp_enabled {
                    msgs.push(remote::apply_rdp_service(&root, &cfg).unwrap_or_else(|e| e));
                }
                if cfg.vnc_enabled {
                    msgs.push(remote::apply_vnc_service(&root, &cfg).unwrap_or_else(|e| e));
                }
                if msgs.is_empty() {
                    if let Err(e) = cfg.save(&root) {
                        msgs.push(e);
                    }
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
