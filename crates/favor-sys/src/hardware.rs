//! Real Linux hardware integrations for FavorOS Shell Control Center, Top Bar, and Task Manager:
//! - Audio: PipeWire (`wpctl`)
//! - Backlight: `/sys/class/backlight/*`
//! - Battery: `/sys/class/power_supply/BAT*`
//! - Wi-Fi / Network: NetworkManager (`nmcli`)
//! - Bluetooth: BlueZ (`bluetoothctl`)
//! - Process control: safe `SIGTERM` termination

use favor_config::{i18n::pick, tr};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct BatteryStatus {
    pub percent: u8,
    pub charging: bool,
}

#[derive(Debug, Clone)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal: u8,
    pub connected: bool,
    pub secured: bool,
}

#[derive(Debug, Clone)]
pub struct HardwareSnapshot {
    pub volume_pct: f32,
    pub muted: bool,
    pub brightness_pct: f32,
    pub backlight_path: Option<PathBuf>,
    pub battery: Option<BatteryStatus>,
    pub active_network: Option<String>,
    pub wifi_networks: Vec<WifiNetwork>,
    pub bluetooth_on: bool,
}

impl HardwareSnapshot {
    pub fn probe() -> Self {
        let (volume_pct, muted) = read_pipewire_volume().unwrap_or((75.0, false));
        let (brightness_pct, backlight_path) = read_backlight().unwrap_or((85.0, None));
        let battery = read_battery();
        let active_network = read_active_network();
        let wifi_networks = list_wifi_networks();
        let bluetooth_on = read_bluetooth_powered();

        Self {
            volume_pct,
            muted,
            brightness_pct,
            backlight_path,
            battery,
            active_network,
            wifi_networks,
            bluetooth_on,
        }
    }
}

pub fn read_pipewire_volume() -> Option<(f32, bool)> {
    let out = Command::new("wpctl")
        .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_wpctl_volume(&text)
}

pub fn parse_wpctl_volume(text: &str) -> Option<(f32, bool)> {
    // Format: "Volume: 0.75" or "Volume: 0.75 [MUTED]"
    let muted = text.contains("MUTED");
    for token in text.split_whitespace() {
        if let Ok(val) = token.parse::<f32>() {
            return Some(((val * 100.0).clamp(0.0, 100.0), muted));
        }
    }
    None
}

pub fn set_pipewire_volume(pct: f32) {
    let clamped = (pct / 100.0).clamp(0.0, 1.0);
    let _ = Command::new("wpctl")
        .args([
            "set-volume",
            "@DEFAULT_AUDIO_SINK@",
            &format!("{clamped:.2}"),
        ])
        .output();
}

pub fn toggle_pipewire_mute() {
    let _ = Command::new("wpctl")
        .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "toggle"])
        .output();
}

pub fn read_backlight() -> Option<(f32, Option<PathBuf>)> {
    let dir = Path::new("/sys/class/backlight");
    let first = fs::read_dir(dir).ok()?.flatten().next()?.path();
    let cur: f32 = fs::read_to_string(first.join("brightness"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let max: f32 = fs::read_to_string(first.join("max_brightness"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    if max <= 0.0 {
        return None;
    }
    Some((((cur / max) * 100.0).clamp(5.0, 100.0), Some(first)))
}

pub fn write_backlight(backlight_dir: Option<&Path>, pct: f32) -> bool {
    let Some(dir) = backlight_dir else {
        return false;
    };
    let Ok(max_str) = fs::read_to_string(dir.join("max_brightness")) else {
        return false;
    };
    let Ok(max) = max_str.trim().parse::<f32>() else {
        return false;
    };
    let raw = ((pct.clamp(5.0, 100.0) / 100.0) * max).round() as u32;
    fs::write(dir.join("brightness"), raw.to_string()).is_ok()
}

pub fn read_battery() -> Option<BatteryStatus> {
    let dir = Path::new("/sys/class/power_supply");
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("BAT") {
            continue;
        }
        let path = entry.path();
        let cap: u8 = fs::read_to_string(path.join("capacity"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let status = fs::read_to_string(path.join("status")).unwrap_or_default();
        let charging = status.trim().eq_ignore_ascii_case("Charging")
            || status.trim().eq_ignore_ascii_case("Full");
        return Some(BatteryStatus {
            percent: cap.min(100),
            charging,
        });
    }
    None
}

pub fn read_active_network() -> Option<String> {
    let out = Command::new("nmcli")
        .args(["-t", "-f", "TYPE,STATE,CONNECTION", "dev"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let parts: Vec<&str> = line.splitn(3, ':').collect();
        if parts.len() == 3 && parts[1] == "connected" && !parts[2].is_empty() {
            let kind = match parts[0] {
                "wifi" => "Wi-Fi",
                "ethernet" => "Ethernet",
                other => other,
            };
            return Some(format!("{kind}: {}", parts[2]));
        }
    }
    None
}

pub fn list_wifi_networks() -> Vec<WifiNetwork> {
    let Ok(out) = Command::new("nmcli")
        .args([
            "-t",
            "-f",
            "IN-USE,SSID,SIGNAL,SECURITY",
            "dev",
            "wifi",
            "list",
            "--rescan",
            "no",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_nmcli_wifi(&text)
}

pub fn parse_nmcli_wifi(text: &str) -> Vec<WifiNetwork> {
    let mut nets = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.splitn(4, ':').collect();
        if parts.len() < 3 {
            continue;
        }
        let ssid = parts[1].trim();
        if ssid.is_empty() || nets.iter().any(|n: &WifiNetwork| n.ssid == ssid) {
            continue;
        }
        let connected = parts[0].trim() == "*";
        let signal = parts[2].trim().parse::<u8>().unwrap_or(0);
        let secured = parts.get(3).map(|s| !s.trim().is_empty()).unwrap_or(false);
        nets.push(WifiNetwork {
            ssid: ssid.to_string(),
            signal,
            connected,
            secured,
        });
    }
    nets.sort_by(|a, b| b.connected.cmp(&a.connected).then_with(|| b.signal.cmp(&a.signal)));
    nets.truncate(5);
    nets
}

pub fn read_bluetooth_powered() -> bool {
    // Fast non-blocking sysfs check via rfkill + /sys/class/bluetooth (avoids D-Bus stalls)
    let bt_dir = Path::new("/sys/class/bluetooth");
    let has_adapter = fs::read_dir(bt_dir)
        .map(|mut rd| rd.next().is_some())
        .unwrap_or(false);
    if !has_adapter {
        return false;
    }
    if let Ok(entries) = fs::read_dir("/sys/class/rfkill") {
        for entry in entries.flatten() {
            let p = entry.path();
            let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
            if kind.trim() == "bluetooth" {
                let soft = fs::read_to_string(p.join("soft")).unwrap_or_default();
                let hard = fs::read_to_string(p.join("hard")).unwrap_or_default();
                return soft.trim() == "0" && hard.trim() == "0";
            }
        }
    }
    true
}

/// Safely sends `SIGTERM` to a user process from Task Manager (blocks PID <= 1 and FavorOS Shell itself).
pub fn terminate_process(pid: u32) -> Result<(), String> {
    if pid <= 1 || pid == std::process::id() {
        return Err(pick(
            "Нельзя завершить системный процесс или саму оболочку FavorOS.",
            "Cannot end a system process or the FavorOS shell itself.",
            "Не можна завершити системний процес або саму оболонку FavorOS.",
        ).to_string());
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    if rc == 0 {
        Ok(())
    } else {
        Err(tr!(
            "Не удалось завершить PID {1}: {}",
            "Could not end PID {1}: {}",
            "Не вдалося завершити PID {1}: {}",
            std::io::Error::last_os_error(), pid
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wpctl_and_nmcli_outputs() {
        assert_eq!(parse_wpctl_volume("Volume: 0.64"), Some((64.0, false)));
        assert_eq!(
            parse_wpctl_volume("Volume: 0.50 [MUTED]"),
            Some((50.0, true))
        );

        let sample = "*:HomeWiFi:88:WPA2\n :GuestNet:42:\n :HomeWiFi:70:WPA2\n";
        let nets = parse_nmcli_wifi(sample);
        assert_eq!(nets.len(), 2);
        assert_eq!(nets[0].ssid, "HomeWiFi");
        assert!(nets[0].connected);
        assert!(nets[0].secured);
        assert_eq!(nets[1].ssid, "GuestNet");
        assert!(!nets[1].secured);
    }

    #[test]
    fn refuses_terminating_pid_1_or_self() {
        assert!(terminate_process(1).is_err());
        assert!(terminate_process(std::process::id()).is_err());
    }
}

/// Keyboard backlight LED (`/sys/class/leds/*kbd_backlight*`), if the laptop has one.
pub fn kbd_backlight_dir() -> Option<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir("/sys/class/leds")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().contains("kbd_backlight")))
        .collect();
    v.sort();
    v.into_iter().next()
}

/// Keyboard backlight `(level, max_level)`.
pub fn read_kbd_backlight() -> Option<(u32, u32)> {
    let dir = kbd_backlight_dir()?;
    let cur = fs::read_to_string(dir.join("brightness")).ok()?.trim().parse().ok()?;
    let max: u32 = fs::read_to_string(dir.join("max_brightness")).ok()?.trim().parse().ok()?;
    (max > 0).then_some((cur, max))
}

/// Sets the keyboard backlight in the background: on many laptops (Lenovo `ideapad`, ASUS…)
/// the LED is behind the embedded controller and a read or write can take hundreds of
/// milliseconds or hang — never on a UI thread. Requests coalesce: only the latest level is
/// written once the previous write returns.
pub fn set_kbd_backlight_async(level: u32) {
    use std::sync::{Condvar, Mutex, OnceLock};
    static PENDING: OnceLock<(Mutex<Option<u32>>, Condvar)> = OnceLock::new();
    let mut started = false;
    let slot = PENDING.get_or_init(|| {
        started = true;
        (Mutex::new(None), Condvar::new())
    });
    if started {
        let _ = std::thread::Builder::new().name("kbd-backlight".into()).spawn(move || loop {
            let next = {
                let mut g = match slot.0.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                while g.is_none() {
                    g = match slot.1.wait(g) {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                }
                g.take()
            };
            if let Some(level) = next {
                write_kbd_backlight(level);
            }
        });
    }
    if let Ok(mut g) = slot.0.lock() {
        *g = Some(level);
        slot.1.notify_one();
    }
}

/// Sets the keyboard backlight level (clamped to `0..=max`). Blocking: see
/// [`set_kbd_backlight_async`].
pub fn write_kbd_backlight(level: u32) -> bool {
    let Some(dir) = kbd_backlight_dir() else { return false };
    let Some((_, max)) = read_kbd_backlight() else { return false };
    fs::write(dir.join("brightness"), level.min(max).to_string()).is_ok()
}
