//! Network and Bluetooth pages: system calls run on worker threads, results come back to the
//! UI thread through `invoke_from_event_loop`.

use crate::{BtItem, SettingsWindow, WifiItem};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use wili_sys::wireless;

fn wifi_model(snap: &wireless::WirelessSnapshot) -> ModelRc<WifiItem> {
    let mut items: Vec<WifiItem> = snap
        .networks
        .iter()
        .filter(|n| !n.ssid.is_empty())
        .map(|n| WifiItem { ssid: n.ssid.as_str().into(), signal: n.signal_pct as i32, secured: n.secured, connected: n.connected })
        .collect();
    items.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)));
    ModelRc::new(VecModel::from(items))
}

fn bt_model(devs: &[wireless::BluetoothDevice]) -> ModelRc<BtItem> {
    let items: Vec<BtItem> = devs
        .iter()
        .map(|d| BtItem { mac: d.mac.as_str().into(), name: d.name.as_str().into(), paired: d.paired, connected: d.connected })
        .collect();
    ModelRc::new(VecModel::from(items))
}

fn apply_snapshot(ui: &SettingsWindow, snap: &wireless::WirelessSnapshot) {
    ui.set_wifi_iface(snap.wifi_iface.clone().unwrap_or_default().into());
    ui.set_wifi_ssid(snap.wifi_connected_ssid.clone().unwrap_or_default().into());
    ui.set_wifi_ip(snap.wifi_ip.clone().unwrap_or_default().into());
    ui.set_wifi_networks(wifi_model(snap));
    ui.set_bt_available(snap.bt_available);
    ui.set_bt_powered(snap.bt_powered);
    ui.set_bt_devices(bt_model(&snap.bt_devices));
}

/// Runs `work` on a thread and hands its result to `done` on the UI thread.
fn background<T: Send + 'static>(
    weak: Weak<SettingsWindow>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&SettingsWindow, T) + Send + 'static,
) {
    std::thread::spawn(move || {
        let r = work();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                done(&ui, r);
            }
        });
    });
}

fn refresh(ui: &SettingsWindow) {
    ui.set_wifi_busy(true);
    background(ui.as_weak(), wireless::scan_wifi_networks, |ui, snap| {
        apply_snapshot(ui, &snap);
        ui.set_wifi_busy(false);
    });
}

fn saved_list() -> Vec<String> {
    wireless::saved_networks(&std::fs::read_to_string("/var/lib/winos/wpa_supplicant.conf").unwrap_or_default())
}

fn refresh_saved(ui: &SettingsWindow) {
    let v: Vec<SharedString> = saved_list().into_iter().map(SharedString::from).collect();
    ui.set_wifi_saved(slint::ModelRc::new(slint::VecModel::from(v)));
}

pub fn wire(ui: &SettingsWindow) {
    refresh(ui);
    refresh_saved(ui);
    ui.on_wifi_is_saved(|s| saved_list().iter().any(|x| x == s.as_str()));
    ui.on_wifi_forget({
        let weak = ui.as_weak();
        move |ssid| {
            let Some(ui) = weak.upgrade() else { return };
            if let Err(e) = wireless::forget_wifi_network(&ssid) {
                ui.set_wifi_message(e.into());
            }
            refresh_saved(&ui);
        }
    });
    ui.on_wifi_scan({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_wifi_message(SharedString::new());
                refresh(&ui);
            }
        }
    });
    ui.on_wifi_connect({
        let weak = ui.as_weak();
        move |ssid, pw| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_wifi_busy(true);
            let (ssid, pw) = (ssid.to_string(), pw.to_string());
            background(ui.as_weak(), move || wireless::connect_wifi_network(&ssid, &pw), |ui, r| {
                ui.set_wifi_busy(false);
                match r {
                    Ok(msg) => {
                        ui.set_wifi_pending(SharedString::new());
                        ui.set_wifi_password(SharedString::new());
                        ui.set_wifi_message(msg.into());
                        refresh(ui);
                        refresh_saved(ui);
                    }
                    Err(e) => ui.set_wifi_message(e.into()),
                }
            });
        }
    });
    ui.on_bt_power({
        let weak = ui.as_weak();
        move |on| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_bt_busy(true);
            background(ui.as_weak(), move || wireless::set_bluetooth_power(on), |ui, r| {
                ui.set_bt_busy(false);
                if let Err(e) = r {
                    ui.set_bt_message(e.into());
                }
                refresh(ui);
            });
        }
    });
    ui.on_bt_scan({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_bt_busy(true);
            background(ui.as_weak(), || wireless::probe_bluetooth(true), |ui, (avail, powered, devs)| {
                ui.set_bt_busy(false);
                ui.set_bt_available(avail);
                ui.set_bt_powered(powered);
                ui.set_bt_devices(bt_model(&devs));
            });
        }
    });
    for disconnect in [false, true] {
        let weak = ui.as_weak();
        let cb = move |mac: SharedString| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_bt_busy(true);
            let mac = mac.to_string();
            background(
                ui.as_weak(),
                move || {
                    if disconnect {
                        wireless::disconnect_bluetooth_device(&mac)
                    } else {
                        wireless::connect_bluetooth_device(&mac)
                    }
                },
                |ui, r| {
                    ui.set_bt_busy(false);
                    ui.set_bt_message(match r {
                        Ok(m) | Err(m) => m.into(),
                    });
                    refresh(ui);
                },
            );
        };
        if disconnect {
            ui.on_bt_disconnect(cb);
        } else {
            ui.on_bt_connect(cb);
        }
    }
}

/// Fixed sample data for off-screen screenshots (no system calls).
pub fn demo_data(ui: &SettingsWindow) {
    let snap = wireless::WirelessSnapshot {
        wifi_iface: Some("wlan0".into()),
        wifi_connected_ssid: Some("Home-5G".into()),
        wifi_ip: Some("192.168.1.111".into()),
        networks: vec![
            wireless::WifiNetwork { ssid: "Home-5G".into(), signal_pct: 92, secured: true, connected: true },
            wireless::WifiNetwork { ssid: "Office".into(), signal_pct: 64, secured: true, connected: false },
            wireless::WifiNetwork { ssid: "Cafe Free".into(), signal_pct: 41, secured: false, connected: false },
        ],
        bt_available: true,
        bt_powered: true,
        bt_devices: vec![
            wireless::BluetoothDevice { mac: "AA:BB:CC:11:22:33".into(), name: "Наушники".into(), paired: true, connected: true },
            wireless::BluetoothDevice { mac: "AA:BB:CC:44:55:66".into(), name: "Мышь".into(), paired: true, connected: false },
        ],
    };
    apply_snapshot(ui, &snap);
    ui.set_wifi_pending("Office".into());
}
