//! Settings → Network → Saved networks: what each of them does by itself, its password for another
//! device, forgetting it.

use std::cell::{Cell, RefCell};
use std::process::{Command, Stdio};

use favor_sys::wireless::{self, SavedNetwork, WirelessSnapshot};
use slint::{ComponentHandle, Image, ModelRc, SharedPixelBuffer, SharedString, VecModel};

use crate::fingerprint::{confirm, must_confirm};
use crate::{SavedNet, SavedNetUi, SettingsWindow};

thread_local! {
    /// The networks around, as last found: name, signal, connected.
    static AROUND: RefCell<Vec<(String, u8, bool)>> = const { RefCell::new(Vec::new()) };
    /// Nothing was searched for yet: a network that is not in the list may well be around.
    static UNSEARCHED: Cell<bool> = const { Cell::new(true) };
}

fn row(n: &SavedNetwork, around: &[(String, u8, bool)]) -> SavedNet {
    let here = around.iter().filter(|a| a.0 == n.ssid).max_by_key(|a| (a.2, a.1));
    SavedNet {
        ssid: n.ssid.as_str().into(),
        secured: n.password.is_some(),
        auto: n.auto,
        near: here.map_or(0, |a| if a.2 { 2 } else { 1 }),
        signal: here.map_or(0, |a| a.1 as i32),
    }
}

/// The connected one first, then those around by their signal, then the rest as they were chosen.
fn rows(saved: &[SavedNetwork], around: &[(String, u8, bool)]) -> Vec<SavedNet> {
    let mut v: Vec<SavedNet> = saved.iter().map(|n| row(n, around)).collect();
    v.sort_by_key(|n| (-n.near, -n.signal));
    v
}

fn fill(ui: &SettingsWindow, saved: &[SavedNetwork]) {
    let mut v = AROUND.with(|a| rows(saved, &a.borrow()));
    if UNSEARCHED.get() {
        v.iter_mut().filter(|n| n.near == 0).for_each(|n| n.near = -1);
    }
    ui.global::<SavedNetUi>().set_nets(ModelRc::new(VecModel::from(v)));
}

pub fn refresh(ui: &SettingsWindow) {
    fill(ui, &wireless::my_saved_networks());
}

/// The connection is known before the first search is over.
pub fn connected(ui: &SettingsWindow, ssid: Option<&str>) {
    if UNSEARCHED.get() {
        AROUND.with(|a| *a.borrow_mut() = ssid.map(|s| (s.to_string(), 100, true)).into_iter().collect());
        refresh(ui);
    }
}

/// What was found around has changed.
pub fn around(snap: &WirelessSnapshot) {
    let mut v: Vec<_> = snap.networks.iter().map(|n| (n.ssid.clone(), n.signal_pct, n.connected)).collect();
    if let Some(c) = snap.wifi_connected_ssid.as_ref().filter(|c| !v.iter().any(|a| a.0 == **c && a.2)) {
        v.push((c.clone(), 100, true));
    }
    AROUND.with(|a| *a.borrow_mut() = v);
    UNSEARCHED.set(false);
}

fn code_picture(text: &str) -> Image {
    let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else { return Image::default() };
    let w = code.width();
    let mut buf = SharedPixelBuffer::<slint::Rgb8Pixel>::new(w as u32, w as u32);
    for (p, c) in buf.make_mut_slice().iter_mut().zip(code.to_colors()) {
        *p = if c == qrcode::Color::Dark { slint::Rgb8Pixel { r: 11, g: 18, b: 36 } } else { slint::Rgb8Pixel { r: 255, g: 255, b: 255 } };
    }
    Image::from_rgb8(buf)
}

fn hide(ui: &SettingsWindow) {
    let g = ui.global::<SavedNetUi>();
    g.set_asking(false);
    g.set_wrong(false);
    g.set_typed(SharedString::new());
    g.set_secret(SharedString::new());
    g.set_code(Image::default());
}

fn reveal(ui: &SettingsWindow, ssid: &str, saved: &[SavedNetwork]) {
    hide(ui);
    let g = ui.global::<SavedNetUi>();
    // Another one may have been unfolded meanwhile.
    if let Some(n) = saved.iter().find(|n| n.ssid == ssid && g.get_open() == ssid) {
        g.set_secret(n.password.clone().unwrap_or_default().into());
        g.set_code(code_picture(&wireless::join_code(n)));
    }
}

fn copy(text: &str) {
    let child = Command::new("wl-copy").arg("--sensitive").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    if let Ok(mut child) = child {
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            let _ = stdin.write_all(text.as_bytes());
        }
        std::thread::spawn(move || child.wait());
    }
}

pub fn wire(ui: &SettingsWindow) {
    refresh(ui);
    let g = ui.global::<SavedNetUi>();
    let with = |f: fn(&SettingsWindow, SharedString)| {
        let weak = ui.as_weak();
        move |s: SharedString| {
            if let Some(ui) = weak.upgrade() {
                f(&ui, s);
            }
        }
    };
    g.on_unfold(with(|ui, ssid| {
        hide(ui);
        let g = ui.global::<SavedNetUi>();
        g.set_forgetting(false);
        g.set_open(if g.get_open() == ssid { SharedString::new() } else { ssid });
    }));
    g.on_show(with(|ui, ssid| {
        let saved = wireless::my_saved_networks();
        let open = saved.iter().any(|n| n.ssid == ssid.as_str() && n.password.is_none());
        if open || !must_confirm() {
            return reveal(ui, &ssid, &saved);
        }
        ui.global::<SavedNetUi>().set_asking(true);
    }));
    g.on_forget(with(|ui, ssid| {
        if let Err(e) = wireless::forget_wifi_network(&ssid) {
            ui.set_wifi_message(e.into());
        }
        hide(ui);
        let g = ui.global::<SavedNetUi>();
        g.set_forgetting(false);
        g.set_open(SharedString::new());
        refresh(ui);
        ui.invoke_wifi_scan();
    }));
    g.on_connect(with(|ui, ssid| ui.invoke_wifi_connect(ssid, SharedString::new())));
    let weak = ui.as_weak();
    g.on_hide(move || {
        if let Some(ui) = weak.upgrade() {
            hide(&ui);
        }
    });
    g.on_copy(|s| copy(&s));
    let weak = ui.as_weak();
    g.on_answer(move |ssid, typed| {
        let Some(ui) = weak.upgrade() else { return };
        let g = ui.global::<SavedNetUi>();
        if g.get_checking() || typed.is_empty() {
            return;
        }
        g.set_checking(true);
        g.set_wrong(false);
        confirm(&ui, typed.to_string(), move |ui, right| {
            let g = ui.global::<SavedNetUi>();
            g.set_checking(false);
            if right {
                reveal(ui, &ssid, &wireless::my_saved_networks());
            } else {
                g.set_typed(SharedString::new());
                g.set_wrong(true);
            }
        });
    });
    let weak = ui.as_weak();
    g.on_auto_changed(move |ssid, on| {
        let done = wireless::set_auto_connect(&ssid, on);
        if let Some(ui) = weak.upgrade() {
            if let Err(e) = done {
                ui.set_wifi_message(e.into());
            }
            refresh(&ui);
        }
    });
}

/// Fixed sample data for off-screen screenshots (no system calls).
pub fn demo_data(ui: &SettingsWindow) {
    let of = |ssid: &str, password: Option<&str>, auto| SavedNetwork { ssid: ssid.into(), password: password.map(String::from), auto };
    let saved = [of("Home-5G", Some("example-password"), true), of("Hotel", Some("example-password"), true), of("Cafe Free", None, false), of("Office", Some("example-password"), true)];
    fill(ui, &saved);
    ui.global::<SavedNetUi>().set_open("Office".into());
    reveal(ui, "Office", &saved);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_networks_come_first() {
        let of = |ssid: &str| SavedNetwork { ssid: ssid.into(), password: None, auto: true };
        let around = [("Far".to_string(), 20, false), ("Home".into(), 50, false), ("Home".into(), 40, true), ("Near".into(), 90, false), ("Other".into(), 99, false)];
        let v = rows(&[of("Away"), of("Far"), of("Gone"), of("Near"), of("Home")], &around);
        let got: Vec<_> = v.iter().map(|n| (n.ssid.as_str(), n.near, n.signal)).collect();
        assert_eq!(got, [("Home", 2, 40), ("Near", 1, 90), ("Far", 1, 20), ("Away", 0, 0), ("Gone", 0, 0)]);
    }
}
