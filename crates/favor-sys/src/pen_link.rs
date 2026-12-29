//! A pen near by that waits to be connected over Bluetooth. It writes without that too, but its
//! button and its battery are told only there.

use std::process::Command;
use std::time::{Duration, Instant};

use crate::wireless::{self, BtPairPrompt, BtPairReply};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pen {
    pub mac: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Look {
    /// There is one to connect.
    Found(Pen),
    /// Nothing near by.
    Nothing,
}

/// Weaker than this it lies on another desk.
const NEAR: i16 = -70;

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

/// False: one is connected or was before (it comes back by itself), or Bluetooth is off.
pub fn is_wanted() -> bool {
    let show = Command::new("bluetoothctl").arg("show").output();
    let on = show.is_ok_and(|o| wireless::parse_bluetoothctl_show(&String::from_utf8_lossy(&o.stdout)).powered);
    on && !devices(&["Paired"]).iter().any(|m| is_pen(&info(m)))
}

/// Looks around for a few seconds.
pub fn look() -> Look {
    let Ok(_search) = wireless::start_bt_discovery() else { return Look::Nothing };
    let until = Instant::now() + Duration::from_secs(8);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(450));
        for mac in devices(&[]) {
            let raw = info(&mac);
            let d = wireless::parse_bluetoothctl_info(&mac, &raw);
            // The strength is told only of what is heard right now.
            if is_pen(&raw) && !d.paired && d.rssi.is_some_and(|r| r >= NEAR) {
                return Look::Found(Pen { mac, name: d.name });
            }
        }
    }
    Look::Nothing
}

/// Connects it; its charge in percent, where it tells one.
pub fn connect(pen: &Pen) -> Result<Option<u8>, String> {
    // The search has ended by now and with it the memory of what was heard: once more, briefly.
    let search = wireless::start_bt_discovery();
    std::thread::sleep(Duration::from_millis(1200));
    let done = wireless::pair_and_connect_bluetooth(&pen.mac, |ask| match ask {
        // The person has just pressed "Connect" for this very pen.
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
}
