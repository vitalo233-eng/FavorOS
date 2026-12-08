//! Network (Wi-Fi) and Bluetooth pages:
//! - Wi-Fi scans and connects on worker threads.
//! - Bluetooth runs independently from Wi-Fi with real-time discovery while the Bluetooth page
//!   is open, separate «My devices» (paired) and «Nearby devices» lists, Forget (`remove`), and
//!   interactive PIN/passkey confirmation dialogs.

use crate::{BtItem, SettingsWindow, WifiItem};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use favor_sys::wireless::{self, BtAdapterStatus, BtDeviceDetail, BtDiscoveryHandle, BtPairPrompt, BtPairReply};

pub const BT_PAGE: i32 = 5;

fn wifi_model(snap: &wireless::WirelessSnapshot) -> ModelRc<WifiItem> {
    let mut items: Vec<WifiItem> = snap
        .networks
        .iter()
        .filter(|n| !n.ssid.is_empty())
        .map(|n| WifiItem {
            ssid: n.ssid.as_str().into(),
            signal: n.signal_pct as i32,
            secured: n.secured,
            connected: n.connected,
        })
        .collect();
    items.sort_by(|a, b| b.connected.cmp(&a.connected).then(b.signal.cmp(&a.signal)));
    ModelRc::new(VecModel::from(items))
}

fn to_bt_item(d: &BtDeviceDetail) -> BtItem {
    BtItem {
        mac: d.mac.as_str().into(),
        name: d.name.as_str().into(),
        icon: d.icon.as_str().into(),
        paired: d.paired,
        connected: d.connected,
        battery: d.battery_pct.map(|b| b as i32).unwrap_or(-1),
    }
}

fn apply_wifi_snapshot(ui: &SettingsWindow, snap: &wireless::WirelessSnapshot) {
    ui.set_wifi_iface(snap.wifi_iface.clone().unwrap_or_default().into());
    ui.set_wifi_ssid(snap.wifi_connected_ssid.clone().unwrap_or_default().into());
    ui.set_wifi_ip(snap.wifi_ip.clone().unwrap_or_default().into());
    ui.set_wifi_networks(wifi_model(snap));
}

fn apply_bt_snapshot(ui: &SettingsWindow, status: &BtAdapterStatus, devs: &[BtDeviceDetail]) {
    ui.set_bt_available(status.available);
    ui.set_bt_powered(status.powered);
    if let Some(err) = &status.error {
        ui.set_bt_message(err.as_str().into());
    }
    let paired: Vec<BtItem> = devs.iter().filter(|d| d.paired).map(to_bt_item).collect();
    let nearby: Vec<BtItem> = devs.iter().filter(|d| !d.paired).map(to_bt_item).collect();
    ui.set_bt_paired_devices(ModelRc::new(VecModel::from(paired)));
    ui.set_bt_nearby_devices(ModelRc::new(VecModel::from(nearby)));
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

fn refresh_wifi(ui: &SettingsWindow) {
    ui.set_wifi_busy(true);
    background(ui.as_weak(), wireless::scan_wifi_networks, |ui, snap| {
        apply_wifi_snapshot(ui, &snap);
        ui.set_wifi_busy(false);
    });
}

fn refresh_bt(ui: &SettingsWindow, busy_flag: &Arc<AtomicBool>) {
    if busy_flag.swap(true, Ordering::AcqRel) {
        return;
    }
    let flag = busy_flag.clone();
    background(ui.as_weak(), wireless::probe_bluetooth_detailed, move |ui, (status, devs)| {
        flag.store(false, Ordering::Release);
        apply_bt_snapshot(ui, &status, &devs);
    });
}

fn saved_list() -> Vec<String> {
    wireless::saved_networks(
        &std::fs::read_to_string("/var/lib/favoros/wpa_supplicant.conf").unwrap_or_default(),
    )
}

fn refresh_saved(ui: &SettingsWindow) {
    let v: Vec<SharedString> = saved_list().into_iter().map(SharedString::from).collect();
    ui.set_wifi_saved(ModelRc::new(VecModel::from(v)));
}

struct BtShared {
    discovery: Mutex<Option<BtDiscoveryHandle>>,
    probing: Arc<AtomicBool>,
}

pub fn wire(ui: &SettingsWindow) {
    refresh_wifi(ui);
    refresh_saved(ui);

    let bt_shared = Arc::new(BtShared {
        discovery: Mutex::new(None),
        probing: Arc::new(AtomicBool::new(false)),
    });
    refresh_bt(ui, &bt_shared.probing);

    let pair_reply_tx: Arc<Mutex<Option<Sender<BtPairReply>>>> = Arc::new(Mutex::new(None));

    // Wi-Fi callbacks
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
                refresh_wifi(&ui);
            }
        }
    });
    ui.on_wifi_connect({
        let weak = ui.as_weak();
        move |ssid, pw| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_wifi_busy(true);
            let (ssid, pw) = (ssid.to_string(), pw.to_string());
            background(
                ui.as_weak(),
                move || wireless::connect_wifi_network(&ssid, &pw),
                |ui, r| {
                    ui.set_wifi_busy(false);
                    match r {
                        Ok(msg) => {
                            ui.set_wifi_pending(SharedString::new());
                            ui.set_wifi_password(SharedString::new());
                            ui.set_wifi_message(msg.into());
                            refresh_wifi(ui);
                            refresh_saved(ui);
                        }
                        Err(e) => ui.set_wifi_message(e.into()),
                    }
                },
            );
        }
    });

    // Bluetooth power toggle (does NOT trigger slow Wi-Fi scan!)
    {
        let weak = ui.as_weak();
        let sh = bt_shared.clone();
        ui.on_bt_power(move |on| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_bt_busy(true);
            ui.set_bt_message(SharedString::new());
            if !on {
                if let Ok(mut guard) = sh.discovery.lock() {
                    if let Some(mut d) = guard.take() {
                        d.stop();
                    }
                }
                ui.set_bt_scanning(false);
            }
            let sh2 = sh.clone();
            background(
                ui.as_weak(),
                move || {
                    let res = wireless::set_bluetooth_power(on);
                    let probed = wireless::probe_bluetooth_detailed();
                    (res, probed)
                },
                move |ui, (res, (status, devs))| {
                    ui.set_bt_busy(false);
                    if let Err(e) = res {
                        ui.set_bt_message(e.into());
                    }
                    apply_bt_snapshot(ui, &status, &devs);
                    if status.powered && ui.get_section() == BT_PAGE {
                        if let Ok(mut guard) = sh2.discovery.lock() {
                            if guard.is_none() {
                                if let Ok(h) = wireless::start_bt_discovery() {
                                    *guard = Some(h);
                                    ui.set_bt_scanning(true);
                                }
                            }
                        }
                    }
                },
            );
        });
    }

    // Manual Bluetooth refresh / restart discovery
    {
        let weak = ui.as_weak();
        let sh = bt_shared.clone();
        ui.on_bt_scan(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_bt_message(SharedString::new());
            if ui.get_bt_powered() {
                if let Ok(mut guard) = sh.discovery.lock() {
                    if guard.is_none() {
                        match wireless::start_bt_discovery() {
                            Ok(h) => {
                                *guard = Some(h);
                                ui.set_bt_scanning(true);
                            }
                            Err(e) => ui.set_bt_message(e.into()),
                        }
                    }
                }
            }
            refresh_bt(&ui, &sh.probing);
        });
    }

    // Pair / Connect with interactive PIN/passkey confirmation dialog
    {
        let weak = ui.as_weak();
        let reply_slot = pair_reply_tx.clone();
        ui.on_bt_connect(move |mac| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_bt_busy(true);
            ui.set_bt_message(SharedString::new());
            let mac_str = mac.to_string();
            let weak_bg = ui.as_weak();
            let slot_bg = reply_slot.clone();

            std::thread::spawn(move || {
                let weak_prompt = weak_bg.clone();
                let res = wireless::pair_and_connect_bluetooth(&mac_str, move |prompt| {
                    let (tx, rx) = std::sync::mpsc::channel::<BtPairReply>();
                    if let Ok(mut guard) = slot_bg.lock() {
                        *guard = Some(tx);
                    }
                    let weak_ui = weak_prompt.clone();
                    let prompt_copy = prompt.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak_ui.upgrade() {
                            match prompt_copy {
                                BtPairPrompt::ConfirmPasskey { mac, code } => {
                                    ui.set_bt_pair_device(mac.into());
                                    ui.set_bt_pair_code(code.into());
                                    ui.set_bt_pair_pin(SharedString::new());
                                    ui.set_bt_pair_mode(1);
                                }
                                BtPairPrompt::EnterPin { mac, .. } => {
                                    ui.set_bt_pair_device(mac.into());
                                    ui.set_bt_pair_code(SharedString::new());
                                    ui.set_bt_pair_pin(SharedString::new());
                                    ui.set_bt_pair_mode(2);
                                }
                                BtPairPrompt::DisplayPasskey { mac, code } => {
                                    ui.set_bt_pair_device(mac.into());
                                    ui.set_bt_pair_code(code.into());
                                    ui.set_bt_pair_mode(3);
                                }
                            }
                        }
                    });
                    if matches!(prompt, BtPairPrompt::DisplayPasskey { .. }) {
                        return BtPairReply::Confirm(true);
                    }
                    let reply = rx
                        .recv_timeout(Duration::from_secs(30))
                        .unwrap_or(BtPairReply::Cancel);
                    if let Ok(mut guard) = slot_bg.lock() {
                        *guard = None;
                    }
                    reply
                });

                let probed = wireless::probe_bluetooth_detailed();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak_bg.upgrade() {
                        ui.set_bt_busy(false);
                        ui.set_bt_pair_mode(0);
                        if let Err(e) = res {
                            ui.set_bt_message(e.into());
                        }
                        apply_bt_snapshot(&ui, &probed.0, &probed.1);
                    }
                });
            });
        });
    }

    // Pairing dialog replies
    {
        let weak = ui.as_weak();
        let slot = pair_reply_tx.clone();
        ui.on_bt_pair_confirm(move |ok| {
            if let Ok(mut guard) = slot.lock() {
                if let Some(tx) = guard.take() {
                    let _ = tx.send(BtPairReply::Confirm(ok));
                }
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_bt_pair_mode(0);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let slot = pair_reply_tx.clone();
        ui.on_bt_pair_submit_pin(move |pin| {
            if let Ok(mut guard) = slot.lock() {
                if let Some(tx) = guard.take() {
                    let _ = tx.send(BtPairReply::Pin(pin.to_string()));
                }
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_bt_pair_mode(0);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let slot = pair_reply_tx.clone();
        ui.on_bt_pair_cancel(move || {
            if let Ok(mut guard) = slot.lock() {
                if let Some(tx) = guard.take() {
                    let _ = tx.send(BtPairReply::Cancel);
                }
            }
            if let Some(ui) = weak.upgrade() {
                ui.set_bt_pair_mode(0);
            }
        });
    }

    // Disconnect & Forget Bluetooth devices
    {
        let weak = ui.as_weak();
        ui.on_bt_disconnect(move |mac| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_bt_busy(true);
            ui.set_bt_message(SharedString::new());
            let mac = mac.to_string();
            background(
                ui.as_weak(),
                move || {
                    let res = wireless::disconnect_bluetooth_device(&mac);
                    let probed = wireless::probe_bluetooth_detailed();
                    (res, probed)
                },
                |ui, (res, (status, devs))| {
                    ui.set_bt_busy(false);
                    if let Err(e) = res {
                        ui.set_bt_message(e.into());
                    }
                    apply_bt_snapshot(ui, &status, &devs);
                },
            );
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_bt_forget(move |mac| {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_bt_busy(true);
            ui.set_bt_message(SharedString::new());
            let mac = mac.to_string();
            background(
                ui.as_weak(),
                move || {
                    let res = wireless::remove_bluetooth_device(&mac);
                    let probed = wireless::probe_bluetooth_detailed();
                    (res, probed)
                },
                |ui, (res, (status, devs))| {
                    ui.set_bt_busy(false);
                    if let Err(e) = res {
                        ui.set_bt_message(e.into());
                    }
                    apply_bt_snapshot(ui, &status, &devs);
                },
            );
        });
    }

    // Real-time Bluetooth discovery & polling ONLY while Bluetooth page is open and powered.
    let bt_timer = Rc::new(slint::Timer::default());
    let weak = ui.as_weak();
    let sh_poll = bt_shared.clone();
    let timer_keep = bt_timer.clone();
    bt_timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(2),
        move || {
            let _ = &timer_keep;
            let Some(ui) = weak.upgrade() else { return };
            let on_page = ui.get_section() == BT_PAGE;
            let powered = ui.get_bt_powered();
            if on_page && powered {
                if let Ok(mut guard) = sh_poll.discovery.lock() {
                    if guard.is_none() {
                        if let Ok(h) = wireless::start_bt_discovery() {
                            *guard = Some(h);
                            ui.set_bt_scanning(true);
                        }
                    }
                }
                refresh_bt(&ui, &sh_poll.probing);
            } else if let Ok(mut guard) = sh_poll.discovery.lock() {
                if let Some(mut d) = guard.take() {
                    d.stop();
                    ui.set_bt_scanning(false);
                }
            }
        },
    );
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
        bt_devices: Vec::new(),
    };
    apply_wifi_snapshot(ui, &snap);
    ui.set_wifi_saved(ModelRc::new(VecModel::from(vec![
        SharedString::from("Home-5G"),
        SharedString::from("Office"),
    ])));
    ui.set_wifi_pending("Office".into());

    let bt_status = BtAdapterStatus {
        available: true,
        powered: true,
        discovering: true,
        alias: "FavorOS Laptop".into(),
        error: None,
    };
    let bt_devs = vec![
        BtDeviceDetail {
            mac: "AA:BB:CC:11:22:33".into(),
            name: "Sony WH-1000XM5".into(),
            icon: "audio-headphones".into(),
            paired: true,
            trusted: true,
            connected: true,
            rssi: Some(-52),
            battery_pct: Some(85),
        },
        BtDeviceDetail {
            mac: "AA:BB:CC:44:55:66".into(),
            name: "MX Master 3S".into(),
            icon: "input-mouse".into(),
            paired: true,
            trusted: true,
            connected: false,
            rssi: None,
            battery_pct: None,
        },
        BtDeviceDetail {
            mac: "DE:AD:BE:EF:00:01".into(),
            name: "Keychron K2 Pro".into(),
            icon: "input-keyboard".into(),
            paired: false,
            trusted: false,
            connected: false,
            rssi: Some(-64),
            battery_pct: None,
        },
        BtDeviceDetail {
            mac: "DE:AD:BE:EF:00:02".into(),
            name: "AirPods Pro".into(),
            icon: "audio-headset".into(),
            paired: false,
            trusted: false,
            connected: false,
            rssi: Some(-71),
            battery_pct: None,
        },
    ];
    apply_bt_snapshot(ui, &bt_status, &bt_devs);
    ui.set_bt_scanning(true);
}
