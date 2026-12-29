//! A pen near by that waits to be connected over Bluetooth. It writes without that too, but its
//! button and its battery are told only there.

use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::wireless::{self, BtPairPrompt, BtPairReply};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pen {
    pub mac: String,
    pub name: String,
    /// The only one that is heard, or by far the nearest: nobody else's.
    pub sure: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Look {
    /// There is one to connect.
    Found(Pen),
    /// Nothing near by.
    Nothing,
}

/// In dBm; there is no measure of the distance but this. A pen on the glass of the Legion Y700 was
/// heard at -68, so this is about half a metre.
const CLOSE: i16 = -73;
/// For a pen that is held in its pairing mode on purpose: in the same room.
const NEAR: i16 = -82;
/// So much stronger than the next one is the one that is meant.
const CLEARLY: i16 = 10;

fn info(mac: &str) -> String {
    let out = Command::new("bluetoothctl").args(["info", mac]).output();
    out.map(|o| wireless::strip_ansi(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default()
}

/// By what `bluetoothctl info` tells: the kind of the device, or the numbers of the Tab Pen Plus.
fn is_pen(raw: &str) -> bool {
    raw.lines().map(str::trim).any(|l| {
        // "Digital Pen" and "Stylus" of the assigned numbers.
        l.strip_prefix("Appearance:").is_some_and(|v| ["0x03c7", "0x03c8"].iter().any(|n| v.trim().starts_with(n)))
            || l.strip_prefix("Modalias:").is_some_and(|v| v.trim().starts_with("usb:v17EFp617F"))
            || l.strip_prefix("Name:").is_some_and(|v| v.trim().starts_with("Lenovo Tab Pen"))
    })
}

fn devices(which: &[&str]) -> Vec<String> {
    let out = Command::new("bluetoothctl").arg("devices").args(which).output();
    let text = out.map(|o| wireless::strip_ansi(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default();
    text.lines().filter_map(|l| l.trim().strip_prefix("Device ")?.split_whitespace().next().map(String::from)).collect()
}

fn is_on() -> bool {
    let show = Command::new("bluetoothctl").arg("show").output();
    show.is_ok_and(|o| wireless::parse_bluetoothctl_show(&String::from_utf8_lossy(&o.stdout)).powered)
}

/// A pen is connected, or was before: then it comes back by itself.
pub fn is_paired() -> bool {
    devices(&["Paired"]).iter().any(|m| is_pen(&info(m)))
}

pub fn is_wanted() -> bool {
    is_on() && !is_paired()
}

/// The person asked for the pen: Bluetooth is turned on for it.
pub fn turn_on() {
    if !is_on() {
        if let Err(e) = wireless::set_bluetooth_power(true) {
            eprintln!("Pen: Bluetooth stays off: {e}");
        }
        std::thread::sleep(Duration::from_millis(800));
    }
}

/// Looks around for as long as `lasts`, or until told to `stop`; for as long as `close` only right at
/// this device.
pub fn look(close: Duration, lasts: Duration, stop: &AtomicBool) -> Look {
    let _search = match wireless::start_bt_discovery() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Pen: no search: {e}");
            return Look::Nothing;
        }
    };
    let began = Instant::now();
    let until = began + lasts;
    let mut again = false;
    while Instant::now() < until && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(450));
        let near = if began.elapsed() < close { CLOSE } else { NEAR };
        let mut heard = Vec::new();
        for mac in devices(&[]) {
            let raw = info(&mac);
            let d = wireless::parse_bluetoothctl_info(&mac, &raw);
            // The strength is told only of what is heard right now.
            if let Some(rssi) = d.rssi.filter(|r| *r >= near && !d.paired && is_pen(&raw)) {
                heard.push((rssi, Pen { mac, name: d.name, sure: true }));
            }
        }
        // One more round after the first word, for a second pen that is as near.
        if !heard.is_empty() && !std::mem::replace(&mut again, true) {
            continue;
        }
        if let Some(pen) = nearest(heard) {
            return Look::Found(pen);
        }
    }
    Look::Nothing
}

fn nearest(heard: Vec<(i16, Pen)>) -> Option<Pen> {
    let (rssi, _) = *heard.iter().max_by_key(|(r, _)| *r)?;
    let sure = heard.iter().filter(|(r, _)| *r > rssi - CLEARLY).count() == 1;
    let (_, pen) = heard.into_iter().max_by_key(|(r, _)| *r)?;
    eprintln!("Pen: heard at {rssi} dBm, alone: {sure}");
    Some(Pen { sure, ..pen })
}

/// Connects it; its charge in percent, where it tells one.
pub fn connect(pen: &Pen) -> Result<Option<u8>, String> {
    // The search has ended by now and with it the memory of what was heard: once more, briefly.
    let search = wireless::start_bt_discovery();
    std::thread::sleep(Duration::from_millis(1200));
    let done = wireless::pair_and_connect_bluetooth(&pen.mac, |ask| match ask {
        // The person has just pressed "Connect" for this very pen, or its own button at the screen.
        BtPairPrompt::ConfirmPasskey { .. } => BtPairReply::Confirm(true),
        _ => BtPairReply::Cancel,
    });
    drop(search);
    if let Err(e) = done {
        // It may be connected although the last word was lost.
        if !wireless::parse_bluetoothctl_info(&pen.mac, &info(&pen.mac)).connected {
            return Err(e);
        }
    }
    for _ in 0..8 {
        let charge = wireless::parse_bluetoothctl_info(&pen.mac, &info(&pen.mac)).battery_pct;
        if charge.is_some() {
            return Ok(charge);
        }
        std::thread::sleep(Duration::from_millis(400));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pen_is_known_by_what_it_says() {
        assert!(is_pen("Device 00:11:22:33:44:55 (public)\n\tName: Some\n\tAppearance: 0x03c7 (967)\n"));
        assert!(is_pen("\tModalias: usb:v17EFp617Fd0001\n"));
        assert!(!is_pen("\tName: Pencil case speaker\n\tAppearance: 0x03c2 (962)\n"));
    }

    #[test]
    fn a_single_pen_needs_no_question() {
        let pen = |m: &str| Pen { mac: m.into(), name: "Pen".into(), sure: true };
        assert_eq!(nearest(vec![]).map(|p| p.mac), None);
        assert!(nearest(vec![(-69, pen("a"))]).unwrap().sure);
        let two = nearest(vec![(-68, pen("a")), (-63, pen("b"))]).unwrap();
        assert_eq!((two.mac.as_str(), two.sure), ("b", false));
        let two = nearest(vec![(-68, pen("a")), (-45, pen("b"))]).unwrap();
        assert_eq!((two.mac.as_str(), two.sure), ("b", true));
    }
}
