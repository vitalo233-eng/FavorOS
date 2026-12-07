//! Real Hardware Wi-Fi (`iw` + `wpa_supplicant` + `udhcpc` / host `nmcli`) and
//! Bluetooth (`bluetoothd` + `bluetoothctl` + `rfkill`) backend for WiLi OS Shell.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal_pct: u8,
    pub secured: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BluetoothDevice {
    pub mac: String,
    pub name: String,
    pub paired: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, Default)]
pub struct WirelessSnapshot {
    pub wifi_iface: Option<String>,
    pub wifi_connected_ssid: Option<String>,
    pub wifi_ip: Option<String>,
    pub networks: Vec<WifiNetwork>,
    pub bt_available: bool,
    pub bt_powered: bool,
    pub bt_devices: Vec<BluetoothDevice>,
}

fn is_standalone_winos() -> bool {
    Path::new("/etc/winos-release").exists()
}

/// Finds the first Linux wireless network interface (e.g. `wlan0`, `wlp2s0`).
pub fn detect_wifi_interface() -> Option<String> {
    let entries = fs::read_dir("/sys/class/net").ok()?;
    let mut ifaces: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.join("wireless").is_dir() || p.join("phy80211").exists() {
                Some(e.file_name().to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    ifaces.sort();
    ifaces.into_iter().next()
}

pub fn query_connected_ssid(iface: &str) -> Option<String> {
    if let Ok(out) = Command::new("iw").args(["dev", iface, "link"]).output() {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if let Some(ssid) = line.trim().strip_prefix("SSID:") {
                    let s = ssid.trim();
                    if !s.is_empty() {
                        return Some(s.to_string());
                    }
                }
            }
        }
    }
    None
}

pub fn query_iface_ipv4(iface: &str) -> Option<String> {
    let out = Command::new("ip")
        .args(["-4", "addr", "show", "dev", iface])
        .output()
        .ok()?;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("inet ") {
            if let Some(ip) = rest.split_whitespace().next() {
                return Some(ip.to_string());
            }
        }
    }
    None
}

/// Scans nearby Wi-Fi networks using real `iw dev <iface> scan` (standalone WiLi OS) or `nmcli` fallback.
pub fn scan_wifi_networks() -> WirelessSnapshot {
    let mut snap = WirelessSnapshot { wifi_iface: detect_wifi_interface(), ..Default::default() };

    if let Some(ref iface) = snap.wifi_iface {
        let _ = Command::new("rfkill")
            .args(["unblock", "wifi"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new("ip")
            .args(["link", "set", iface, "up"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        snap.wifi_connected_ssid = query_connected_ssid(iface);
        snap.wifi_ip = query_iface_ipv4(iface);

        // Try `iw dev <iface> scan` (works natively in WiLi OS without NetworkManager)
        let iw_ok = Command::new("iw")
            .args(["dev", iface, "scan"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| parse_iw_scan(&String::from_utf8_lossy(&o.stdout), snap.wifi_connected_ssid.as_deref()));

        if let Some(list) = iw_ok {
            if !list.is_empty() {
                snap.networks = list;
            }
        }

        // Fallback to `nmcli` when previewing on a host Linux desktop (where iw scan needs root)
        if snap.networks.is_empty() && !is_standalone_winos() {
            if let Ok(out) = Command::new("nmcli")
                .args(["-t", "-f", "ACTIVE,SSID,SIGNAL,SECURITY", "dev", "wifi", "list"])
                .output()
            {
                if out.status.success() {
                    snap.networks = parse_nmcli_wifi(&String::from_utf8_lossy(&out.stdout));
                    if snap.wifi_connected_ssid.is_none() {
                        snap.wifi_connected_ssid = snap
                            .networks
                            .iter()
                            .find(|n| n.connected)
                            .map(|n| n.ssid.clone());
                    }
                }
            }
        }
    }

    let (bt_avail, bt_pow, bt_devs) = probe_bluetooth(false);
    snap.bt_available = bt_avail;
    snap.bt_powered = bt_pow;
    snap.bt_devices = bt_devs;
    snap
}

/// Connects to a Wi-Fi network persistently via `wpa_supplicant` + `udhcpc` (or `nmcli` on host).
pub fn connect_wifi_network(ssid: &str, password: &str) -> Result<String, String> {
    let ssid = ssid.trim();
    if ssid.is_empty() {
        return Err("Укажите имя сети (SSID)".to_string());
    }

    if !is_standalone_winos() && Path::new("/usr/bin/nmcli").exists() {
        let mut cmd = Command::new("nmcli");
        cmd.args(["dev", "wifi", "connect", ssid]);
        if !password.is_empty() {
            cmd.args(["password", password]);
        }
        let out = cmd
            .output()
            .map_err(|e| format!("Не удалось запустить nmcli: {e}"))?;
        if out.status.success() {
            return Ok(format!("Подключено к Wi-Fi «{ssid}»"));
        }
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }

    let iface = detect_wifi_interface()
        .ok_or_else(|| "Wi-Fi адаптер не обнаружен (/sys/class/net/*/wireless)".to_string())?;

    let _ = Command::new("rfkill").args(["unblock", "wifi"]).status();
    let _ = Command::new("ip").args(["link", "set", &iface, "up"]).status();

    // Persist credentials in /var/lib/winos/wpa_supplicant.conf; other saved networks stay,
    // the new one gets the highest priority.
    let _ = fs::create_dir_all("/var/lib/winos");
    let conf_path = "/var/lib/winos/wpa_supplicant.conf";
    let old = fs::read_to_string(conf_path).unwrap_or_default();
    let conf = upsert_network(&old, ssid, password);
    fs::write(conf_path, conf)
        .map_err(|e| format!("Не удалось записать {conf_path}: {e}"))?;

    let _ = Command::new("killall").arg("wpa_supplicant").status();
    let _ = Command::new("pkill").arg("wpa_supplicant").status();
    let _ = fs::remove_dir_all("/run/wpa_supplicant");
    std::thread::sleep(Duration::from_millis(250));

    let wpa_bin = if Path::new("/usr/sbin/wpa_supplicant").is_file() {
        "/usr/sbin/wpa_supplicant"
    } else {
        "wpa_supplicant"
    };
    let wpa_out = Command::new(wpa_bin)
        .args(["-B", "-i", &iface, "-c", conf_path])
        .output()
        .map_err(|e| format!("Не удалось запустить wpa_supplicant: {e}"))?;
    if !wpa_out.status.success() {
        return Err(format!(
            "wpa_supplicant ошибка: {}",
            String::from_utf8_lossy(&wpa_out.stderr).trim()
        ));
    }

    // Wait up to 8s for WPA2/WPA3 link association
    let mut linked = false;
    for _ in 0..16 {
        std::thread::sleep(Duration::from_millis(500));
        if query_connected_ssid(&iface).is_some() {
            linked = true;
            break;
        }
    }
    if !linked {
        return Err(format!(
            "Не удалось авторизоваться в «{ssid}» (проверьте пароль Wi-Fi)"
        ));
    }

    // Acquire IP + DNS via DHCP. The client stays in the background (-b) and renews the
    // lease; the old `-q` quit right after the first lease, so the network dropped later.
    if Path::new("/bin/udhcpc").exists() && Path::new("/etc/udhcpc.script").exists() {
        let pid = format!("/run/udhcpc.{iface}.pid");
        if let Ok(p) = fs::read_to_string(&pid) {
            let _ = Command::new("kill").arg(p.trim()).status();
        }
        let _ = Command::new("/bin/udhcpc")
            .args(["-i", &iface, "-b", "-t", "6", "-p", &pid, "-s", "/etc/udhcpc.script"])
            .output();
        for _ in 0..12 {
            if query_iface_ipv4(&iface).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    let ip = query_iface_ipv4(&iface).unwrap_or_else(|| "DHCP...".to_string());
    Ok(format!("Подключено к Wi-Fi «{ssid}» ({iface}: {ip})"))
}

/// Saved networks in a wpa_supplicant config, in file order.
pub fn saved_networks(conf: &str) -> Vec<String> {
    network_blocks(conf).into_iter().filter_map(|b| block_ssid(&b)).collect()
}

fn network_blocks(conf: &str) -> Vec<String> {
    let mut v = Vec::new();
    let mut cur: Option<String> = None;
    for line in conf.lines() {
        let t = line.trim();
        if t.starts_with("network={") {
            cur = Some(String::new());
        } else if t == "}" {
            if let Some(b) = cur.take() {
                v.push(b);
            }
        } else if let Some(b) = cur.as_mut() {
            b.push_str(t);
            b.push('\n');
        }
    }
    v
}

fn block_ssid(block: &str) -> Option<String> {
    block.lines().find_map(|l| l.strip_prefix("ssid=\"").and_then(|r| r.strip_suffix('"'))).map(|s| s.replace("\\\"", "\"").replace("\\\\", "\\"))
}

fn network_body(ssid: &str, password: &str, priority: u32) -> String {
    let esc_ssid = ssid.replace('\\', "\\\\").replace('"', "\\\"");
    if password.is_empty() {
        format!("    ssid=\"{esc_ssid}\"\n    key_mgmt=NONE\n    priority={priority}\n")
    } else {
        let esc_psk = password.replace('\\', "\\\\").replace('"', "\\\"");
        format!("    ssid=\"{esc_ssid}\"\n    psk=\"{esc_psk}\"\n    key_mgmt=WPA-PSK SAE\n    ieee80211w=1\n    priority={priority}\n")
    }
}

fn render_conf(blocks: &[String]) -> String {
    let mut s = String::from("ctrl_interface=/run/wpa_supplicant\nupdate_config=1\nsae_pwe=2\n");
    for b in blocks {
        s.push_str("\nnetwork={\n");
        for l in b.lines() {
            s.push_str("    ");
            s.push_str(l.trim());
            s.push('\n');
        }
        s.push_str("}\n");
    }
    s
}

/// Adds or replaces `ssid` and makes it the preferred network (highest priority).
pub fn upsert_network(conf: &str, ssid: &str, password: &str) -> String {
    // Reconnecting to a saved secured network without typing the password keeps its key.
    let saved_psk = network_blocks(conf)
        .into_iter()
        .find(|b| block_ssid(b).as_deref() == Some(ssid))
        .and_then(|b| b.lines().find_map(|l| l.strip_prefix("psk=\"").and_then(|r| r.strip_suffix('"')).map(|p| p.replace("\\\"", "\"").replace("\\\\", "\\"))));
    let password = if password.is_empty() { saved_psk.as_deref().unwrap_or("") } else { password };
    let mut blocks: Vec<String> = network_blocks(conf).into_iter().filter(|b| block_ssid(b).as_deref() != Some(ssid)).collect();
    let top = blocks
        .iter()
        .filter_map(|b| b.lines().find_map(|l| l.strip_prefix("priority=")).and_then(|p| p.trim().parse::<u32>().ok()))
        .max()
        .unwrap_or(0);
    blocks.push(network_body(ssid, password, top + 1));
    render_conf(&blocks)
}

/// Removes a saved network («Forget»).
pub fn forget_network(conf: &str, ssid: &str) -> String {
    let blocks: Vec<String> = network_blocks(conf).into_iter().filter(|b| block_ssid(b).as_deref() != Some(ssid)).collect();
    render_conf(&blocks)
}

/// Forgets a network in the system config and tells a running wpa_supplicant.
pub fn forget_wifi_network(ssid: &str) -> Result<(), String> {
    let conf_path = "/var/lib/winos/wpa_supplicant.conf";
    let old = fs::read_to_string(conf_path).unwrap_or_default();
    fs::write(conf_path, forget_network(&old, ssid)).map_err(|e| e.to_string())?;
    let _ = Command::new("wpa_cli").args(["-p", "/run/wpa_supplicant", "reconfigure"]).output();
    Ok(())
}

pub fn build_wpa_supplicant_conf(ssid: &str, password: &str) -> String {
    let esc_ssid = ssid.replace('\\', "\\\\").replace('"', "\\\"");
    if password.is_empty() {
        format!(
            "ctrl_interface=/run/wpa_supplicant\nupdate_config=1\n\nnetwork={{\n    ssid=\"{esc_ssid}\"\n    key_mgmt=NONE\n}}\n"
        )
    } else {
        let esc_psk = password.replace('\\', "\\\\").replace('"', "\\\"");
        format!(
            "ctrl_interface=/run/wpa_supplicant\nupdate_config=1\nsae_pwe=2\n\nnetwork={{\n    ssid=\"{esc_ssid}\"\n    psk=\"{esc_psk}\"\n    key_mgmt=WPA-PSK SAE\n    ieee80211w=1\n}}\n"
        )
    }
}

/// Probes Bluetooth adapter & devices; when `do_scan == true`, runs a 4-second discovery sweep.
pub fn probe_bluetooth(do_scan: bool) -> (bool, bool, Vec<BluetoothDevice>) {
    let has_hci = fs::read_dir("/sys/class/bluetooth")
        .ok()
        .map(|mut rd| rd.next().is_some())
        .unwrap_or(false);
    if !has_hci {
        return (false, false, Vec::new());
    }

    let powered = Command::new("bluetoothctl")
        .arg("show")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("Powered: yes"))
        .unwrap_or(false);

    if do_scan && powered {
        let _ = Command::new("bluetoothctl")
            .args(["--timeout", "4", "scan", "on"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    let raw_devs = Command::new("bluetoothctl")
        .arg("devices")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();

    let mut devices = parse_bluetoothctl_devices(&raw_devs);
    for dev in &mut devices {
        if let Ok(info) = Command::new("bluetoothctl").args(["info", &dev.mac]).output() {
            let txt = String::from_utf8_lossy(&info.stdout);
            dev.paired = txt.contains("Paired: yes");
            dev.connected = txt.contains("Connected: yes");
        }
    }
    devices.sort_by_key(|d| (!d.connected, !d.paired, d.name.clone()));
    (true, powered, devices)
}

pub fn set_bluetooth_power(enable: bool) -> Result<String, String> {
    if enable {
        let _ = Command::new("rfkill").args(["unblock", "bluetooth"]).status();
    }
    let arg = if enable { "on" } else { "off" };
    let out = Command::new("bluetoothctl")
        .args(["power", arg])
        .output()
        .map_err(|e| format!("Не удалось запустить bluetoothctl: {e}"))?;
    if out.status.success() {
        Ok(if enable {
            "Bluetooth включён".to_string()
        } else {
            "Bluetooth выключен".to_string()
        })
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

pub fn connect_bluetooth_device(mac: &str) -> Result<String, String> {
    let _ = Command::new("bluetoothctl").args(["pair", mac]).output();
    let _ = Command::new("bluetoothctl").args(["trust", mac]).output();
    let out = Command::new("bluetoothctl")
        .args(["connect", mac])
        .output()
        .map_err(|e| format!("Ошибка bluetoothctl: {e}"))?;
    if out.status.success() {
        Ok(format!("Подключено Bluetooth-устройство {mac}"))
    } else {
        let err = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Err(if err.is_empty() {
            format!("Не удалось подключить {mac}")
        } else {
            err
        })
    }
}

pub fn disconnect_bluetooth_device(mac: &str) -> Result<String, String> {
    let out = Command::new("bluetoothctl")
        .args(["disconnect", mac])
        .output()
        .map_err(|e| format!("Ошибка bluetoothctl: {e}"))?;
    if out.status.success() {
        Ok(format!("Отключено устройство {mac}"))
    } else {
        Err(format!("Не удалось отключить {mac}"))
    }
}

pub fn parse_iw_scan(raw: &str, active_ssid: Option<&str>) -> Vec<WifiNetwork> {
    let mut best: BTreeMap<String, WifiNetwork> = BTreeMap::new();
    let mut cur_ssid: Option<String> = None;
    let mut cur_signal: u8 = 50;
    let mut cur_secured = false;

    let flush = |best: &mut BTreeMap<String, WifiNetwork>,
                 ssid: &mut Option<String>,
                 sig: u8,
                 sec: bool| {
        if let Some(name) = ssid.take() {
            if !name.is_empty() {
                let connected = active_ssid == Some(name.as_str());
                let replace = best
                    .get(&name)
                    .map(|prev| sig > prev.signal_pct || connected)
                    .unwrap_or(true);
                if replace {
                    best.insert(
                        name.clone(),
                        WifiNetwork {
                            ssid: name,
                            signal_pct: sig,
                            secured: sec,
                            connected,
                        },
                    );
                }
            }
        }
    };

    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with("BSS ") {
            flush(&mut best, &mut cur_ssid, cur_signal, cur_secured);
            cur_signal = 50;
            cur_secured = false;
        } else if let Some(rest) = t.strip_prefix("SSID:") {
            let s = rest.trim();
            if !s.is_empty() && !s.starts_with("\\x00") {
                cur_ssid = Some(s.to_string());
            }
        } else if let Some(rest) = t.strip_prefix("signal:") {
            if let Some(dbm_str) = rest.split_whitespace().next() {
                if let Ok(dbm) = dbm_str.parse::<f32>() {
                    // Convert -90..-30 dBm into 0..100%
                    let pct = (((dbm + 95.0) / 60.0) * 100.0).clamp(5.0, 100.0) as u8;
                    cur_signal = pct;
                }
            }
        } else if t.starts_with("RSN:") || t.starts_with("WPA:") || t.contains("Privacy") {
            cur_secured = true;
        }
    }
    flush(&mut best, &mut cur_ssid, cur_signal, cur_secured);

    let mut list: Vec<WifiNetwork> = best.into_values().collect();
    list.sort_by_key(|n| (!n.connected, std::cmp::Reverse(n.signal_pct), n.ssid.clone()));
    list
}

fn parse_nmcli_wifi(raw: &str) -> Vec<WifiNetwork> {
    let mut best: BTreeMap<String, WifiNetwork> = BTreeMap::new();
    for line in raw.lines() {
        let parts: Vec<&str> = line.split(':').collect();
        if parts.len() < 4 {
            continue;
        }
        let active = parts[0].trim() == "yes";
        let ssid = parts[1].trim();
        if ssid.is_empty() {
            continue;
        }
        let signal = parts[2].trim().parse::<u8>().unwrap_or(50);
        let secured = !parts[3].trim().is_empty() && parts[3].trim() != "--";
        let replace = best
            .get(ssid)
            .map(|p| active || signal > p.signal_pct)
            .unwrap_or(true);
        if replace {
            best.insert(
                ssid.to_string(),
                WifiNetwork {
                    ssid: ssid.to_string(),
                    signal_pct: signal,
                    secured,
                    connected: active,
                },
            );
        }
    }
    let mut list: Vec<WifiNetwork> = best.into_values().collect();
    list.sort_by_key(|n| (!n.connected, std::cmp::Reverse(n.signal_pct), n.ssid.clone()));
    list
}

pub fn parse_bluetoothctl_devices(raw: &str) -> Vec<BluetoothDevice> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Device ") {
            let mut parts = rest.splitn(2, ' ');
            if let (Some(mac), Some(name)) = (parts.next(), parts.next()) {
                if mac.contains(':') {
                    out.push(BluetoothDevice {
                        mac: mac.trim().to_string(),
                        name: name.trim().to_string(),
                        paired: false,
                        connected: false,
                    });
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_iw_scan_and_bluetoothctl_outputs() {
        let sample_iw = "\
BSS aa:bb:cc:dd:ee:01(on wlan0)
\tsignal: -48.00 dBm
\tSSID: Home_5G
\tRSN: * Version: 1
BSS aa:bb:cc:dd:ee:02(on wlan0)
\tsignal: -75.00 dBm
\tSSID: Cafe_Free
";
        let nets = parse_iw_scan(sample_iw, Some("Home_5G"));
        assert_eq!(nets.len(), 2);
        assert_eq!(nets[0].ssid, "Home_5G");
        assert!(nets[0].connected);
        assert!(nets[0].secured);
        assert!(nets[0].signal_pct >= 70);
        assert_eq!(nets[1].ssid, "Cafe_Free");
        assert!(!nets[1].secured);

        let bt = parse_bluetoothctl_devices(
            "Device AA:BB:CC:11:22:33 MX Master 3S\nDevice 11:22:33:44:55:66 AirPods Pro\n",
        );
        assert_eq!(bt.len(), 2);
        assert_eq!(bt[0].mac, "AA:BB:CC:11:22:33");
        assert_eq!(bt[0].name, "MX Master 3S");

        let conf = build_wpa_supplicant_conf("My\"WiFi", "Pass\\123");
        assert!(conf.contains("ssid=\"My\\\"WiFi\""));
        assert!(conf.contains("psk=\"Pass\\\\123\""));
    }
}

#[cfg(test)]
mod saved_tests {
    use super::*;

    #[test]
    fn several_networks_are_kept() {
        let c = upsert_network("", "Home", "secret1");
        let c = upsert_network(&c, "Office \"5G\"", "p@ss");
        let c = upsert_network(&c, "Cafe", "");
        assert_eq!(saved_networks(&c), vec!["Home", "Office \"5G\"", "Cafe"]);
        let c = upsert_network(&c, "Home", "new");
        assert_eq!(saved_networks(&c), vec!["Office \"5G\"", "Cafe", "Home"]);
        assert!(c.contains("psk=\"new\"") && !c.contains("secret1"));
        assert!(c.contains("priority=4"), "{c}");
        let c2 = upsert_network(&c, "Office \"5G\"", "");
        assert!(c2.contains("psk=\"p@ss\""), "saved key reused: {c2}");
        let c = forget_network(&c, "Cafe");
        assert_eq!(saved_networks(&c), vec!["Office \"5G\"", "Home"]);
    }
}
