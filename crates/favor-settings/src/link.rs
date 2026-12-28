//! Settings → Device Link (page 27): what is stored in `favor.toml`, and the devices the service
//! knows. Pairing, transfers and what each device may do are in the Device Link window.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use favor_config::{tr, Settings};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{LinkDeviceRow, SettingsWindow};

pub fn load(ui: &SettingsWindow, s: &Settings) {
    ui.set_link_enabled(s.link.enabled);
    ui.set_link_auto_accept_mine(s.link.auto_accept_mine);
    ui.set_link_clipboard_sync(s.link.clipboard_sync);
    ui.set_link_notifications_sync(s.link.notifications_sync);
    ui.set_link_relay_enabled(s.link.relay_enabled);
    ui.set_link_sound_effects(s.link.sound_effects);
}

pub fn store(ui: &SettingsWindow, s: &mut Settings) {
    s.link.enabled = ui.get_link_enabled();
    s.link.auto_accept_mine = ui.get_link_auto_accept_mine();
    s.link.clipboard_sync = ui.get_link_clipboard_sync();
    s.link.notifications_sync = ui.get_link_notifications_sync();
    s.link.relay_enabled = ui.get_link_relay_enabled();
    s.link.sound_effects = ui.get_link_sound_effects();
}

/// The service runs as the person; this window runs as root and looks in their runtime folder.
fn socket() -> PathBuf {
    let uid = favor_config::session_account().map_or(favor_config::SESSION_UID, |a| a.1);
    format!("/run/user/{uid}/favor-link.sock").into()
}

fn call(cmd: &str, args: Value, limit: Duration) -> Option<Value> {
    let mut s = UnixStream::connect(socket()).ok()?;
    s.set_read_timeout(Some(limit)).ok()?;
    s.set_write_timeout(Some(limit)).ok()?;
    s.write_all(format!("{}\n", json!({ "cmd": cmd, "args": args })).as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(s.take(8 << 20)).read_line(&mut line).ok()?;
    let mut v: Value = serde_json::from_str(&line).ok()?;
    (v["ok"] == true).then(|| v["data"].take())
}

fn rows(snap: &Value) -> Vec<LinkDeviceRow> {
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    let all = snap["devices"].as_array().into_iter().flatten().filter(|d| d["paired"] == true);
    all.map(|d| {
        let state = match (d["connected"] == true, d["connection_path"].as_str()) {
            (false, _) => tr!("Не на связи", "Not connected", "Не на зв'язку"),
            (_, Some("relay")) => tr!("На связи через интернет", "Connected over the Internet", "На зв'язку через інтернет"),
            _ => tr!("На связи", "Connected", "На зв'язку"),
        };
        LinkDeviceRow { name: text(&d["name"]).into(), kind: text(&d["kind"]).into(), note: state.into(), connected: d["connected"] == true }
    })
    .collect()
}

fn state(snap: Option<&Value>) -> (String, bool) {
    let Some(s) = snap else {
        return (tr!("Служба не отвечает", "The service does not answer", "Служба не відповідає"), true);
    };
    if s["enabled"] != true {
        (tr!("Выключено: к компьютеру нельзя подключиться", "Turned off: nothing can connect to this computer", "Вимкнено: до комп'ютера не можна під'єднатися"), false)
    } else if s["port_error"].is_string() {
        (tr!("Порт занят другой программой", "Another program uses the port", "Порт зайнятий іншою програмою"), true)
    } else {
        (tr!("Этот компьютер: {}", "This computer: {}", "Цей комп'ютер: {}", s["device_name"].as_str().unwrap_or("")), false)
    }
}

fn show(ui: &SettingsWindow, snap: Option<&Value>) {
    let (text, bad) = state(snap);
    ui.set_link_state(text.into());
    ui.set_link_trouble(bad);
    ui.set_link_devices(ModelRc::new(VecModel::from(snap.map(rows).unwrap_or_default())));
}

static OPEN: AtomicBool = AtomicBool::new(false);
static WATCHED: AtomicBool = AtomicBool::new(false);

/// News of the service are followed only while the page is open.
pub fn shown(ui: &SettingsWindow, page: i32) {
    OPEN.store(page == 27, Ordering::SeqCst);
    if page != 27 || WATCHED.swap(true, Ordering::SeqCst) {
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let mut rev: Option<u64> = None;
        loop {
            while OPEN.load(Ordering::SeqCst) {
                let snap = match rev {
                    None => call("snapshot", json!({}), Duration::from_secs(3)),
                    Some(r) => call("wait", json!({ "since": r, "timeout_ms": 5000 }), Duration::from_secs(8)),
                };
                rev = snap.as_ref().and_then(|s| s["rev"].as_u64());
                let pause = Duration::from_millis(if snap.is_some() { 300 } else { 2000 });
                if weak.upgrade_in_event_loop(move |ui| show(&ui, snap.as_ref())).is_err() {
                    return;
                }
                std::thread::sleep(pause);
            }
            WATCHED.store(false, Ordering::SeqCst);
            // Opened again between the two lines above?
            if !OPEN.load(Ordering::SeqCst) || WATCHED.swap(true, Ordering::SeqCst) {
                return;
            }
        }
    });
}

/// The port in the firewall is open only while the service is on.
fn firewall(on: bool, port: u16) {
    static WANTED: AtomicBool = AtomicBool::new(false);
    static TURN: Mutex<()> = Mutex::new(());
    WANTED.store(on, Ordering::SeqCst);
    std::thread::spawn(move || {
        let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        let root = favor_config::favor_root();
        let mut cfg = favor_fwcore::FirewallConfig::load(&root);
        cfg.sync_device_link(port, WANTED.load(Ordering::SeqCst));
        if let Err(e) = favor_fwcore::apply_firewall_config(&root, &cfg) {
            eprintln!("favor-settings: firewall: {e}");
        }
    });
}

pub fn wire(ui: &SettingsWindow, settings: std::rc::Rc<std::cell::RefCell<Settings>>) {
    ui.on_link_power(move |on| firewall(on, settings.borrow().link.port));
    let weak = ui.as_weak();
    ui.on_link_open_app(move || match std::process::Command::new("favor-link").spawn() {
        Ok(mut c) => drop(std::thread::spawn(move || c.wait())),
        Err(_) => {
            if let Some(ui) = weak.upgrade() {
                ui.set_link_state(tr!("Окно «Связь устройств» не открылось", "The Device Link window did not open", "Вікно «Зв'язок пристроїв» не відкрилося").into());
                ui.set_link_trouble(true);
            }
        }
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    ui.set_link_enabled(true);
    show(
        ui,
        Some(&json!({
            "enabled": true, "device_name": "Studio",
            "devices": [
                { "name": "Pixel 9", "kind": "phone", "paired": true, "connected": true, "connection_path": "local" },
                { "name": "Xiaomi Pad", "kind": "tablet", "paired": true, "connected": true, "connection_path": "relay" },
                { "name": "ThinkPad", "kind": "laptop", "paired": true, "connected": false },
            ],
        })),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paired_devices_are_listed() {
        let s = json!({ "enabled": true, "devices": [
            { "name": "A", "paired": true, "connected": false },
            { "name": "B", "paired": false, "connected": false },
        ]});
        let r = rows(&s);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].name, "A");
        assert!(!r[0].connected);
        assert!(state(None).1 && !state(Some(&s)).1);
        assert!(state(Some(&json!({ "enabled": true, "port_error": "port_busy" }))).1);
    }
}
