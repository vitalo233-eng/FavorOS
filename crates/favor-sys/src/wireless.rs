//! Real Hardware Wi-Fi (`iw` + `wpa_supplicant` + `dhcpcd` / host `nmcli`) and
//! Bluetooth (`bluetoothd` + `bluetoothctl` + `rfkill`) backend for FavorOS Shell.

use favor_config::{i18n::pick, tr};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtDeviceDetail {
    pub mac: String,
    pub name: String,
    pub icon: String,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    pub rssi: Option<i16>,
    pub battery_pct: Option<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BtAdapterStatus {
    pub available: bool,
    pub powered: bool,
    pub discovering: bool,
    pub alias: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BtPairPrompt {
    ConfirmPasskey { mac: String, code: String },
    EnterPin { mac: String, is_passkey: bool },
    DisplayPasskey { mac: String, code: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BtPairReply {
    Confirm(bool),
    Pin(String),
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BtAgentEvent {
    ConfirmPasskey(String),
    EnterPin,
    EnterPasskey,
    DisplayPasskey(String),
    PairingSuccess,
    ConnectionSuccess,
    Failed(String),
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

fn is_standalone_favoros() -> bool {
    Path::new("/etc/favor-release").exists()
}

/// The interface of this computer's own hotspot (`favor-hotspot`): never a way to the internet.
pub const HOTSPOT_IFACE: &str = "hotspot0";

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
        .filter(|n| n != HOTSPOT_IFACE)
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

/// Maps a 0..=100 Wi-Fi signal percentage to 1..=3 signal bars.
pub fn signal_pct_to_bars(pct: u8) -> i32 {
    if pct >= 66 {
        3
    } else if pct >= 33 {
        2
    } else {
        1
    }
}

/// Scans nearby Wi-Fi networks only (without modifying rfkill or probing Bluetooth).
pub fn scan_wifi_only() -> (Option<String>, Vec<WifiNetwork>) {
    let Some(iface) = detect_wifi_interface() else {
        return (None, Vec::new());
    };
    let mut connected_ssid = query_connected_ssid(&iface);
    let mut networks = Command::new("iw")
        .args(["dev", &iface, "scan"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_iw_scan(&String::from_utf8_lossy(&o.stdout), connected_ssid.as_deref()))
        .unwrap_or_default();

    if networks.is_empty() && !is_standalone_favoros() {
        if let Ok(out) = Command::new("nmcli")
            .args(["-t", "-f", "ACTIVE,SSID,SIGNAL,SECURITY", "dev", "wifi", "list"])
            .output()
        {
            if out.status.success() {
                networks = parse_nmcli_wifi(&String::from_utf8_lossy(&out.stdout));
                if connected_ssid.is_none() {
                    connected_ssid = networks
                        .iter()
                        .find(|n| n.connected)
                        .map(|n| n.ssid.clone());
                }
            }
        }
    }
    (connected_ssid, networks)
}

/// Parses `nmcli -t -f TYPE,NAME connection show` output into saved Wi-Fi connection names.
pub fn parse_nmcli_saved_wifi(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        if let Some((kind, name)) = line.split_once(':') {
            let k = kind.trim();
            let n = name.trim();
            if (k == "802-11-wireless" || k == "wifi") && !n.is_empty() && !out.iter().any(|x| x == n) {
                out.push(n.to_string());
            }
        }
    }
    out
}

const WPA_CONF: &str = "/var/lib/favoros/wpa_supplicant.conf";

/// Returns SSIDs that already have saved credentials (wpa_supplicant config, plus nmcli on host).
pub fn saved_wifi_ssids() -> Vec<String> {
    let mut out = saved_networks(
        &fs::read_to_string("/var/lib/favoros/wpa_supplicant.conf").unwrap_or_default(),
    );
    if !is_standalone_favoros() && Path::new("/usr/bin/nmcli").exists() {
        if let Ok(out_cmd) = Command::new("nmcli")
            .args(["-t", "-f", "TYPE,NAME", "connection", "show"])
            .output()
        {
            if out_cmd.status.success() {
                for name in parse_nmcli_saved_wifi(&String::from_utf8_lossy(&out_cmd.stdout)) {
                    if !out.iter().any(|x| x == &name) {
                        out.push(name);
                    }
                }
            }
        }
    }
    out
}

/// The adapter and its connection, without a search: at once.
pub fn wifi_connection() -> WirelessSnapshot {
    let wifi_iface = detect_wifi_interface();
    let of = |f: fn(&str) -> Option<String>| wifi_iface.as_deref().and_then(f);
    WirelessSnapshot { wifi_connected_ssid: of(query_connected_ssid), wifi_ip: of(query_iface_ipv4), wifi_iface, ..Default::default() }
}

/// Scans nearby Wi-Fi networks using real `iw dev <iface> scan` (standalone FavorOS) or `nmcli` fallback.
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

        // Try `iw dev <iface> scan` (works natively in FavorOS without NetworkManager)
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
        if snap.networks.is_empty() && !is_standalone_favoros() {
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

/// Connects to a Wi-Fi network persistently via `wpa_supplicant` + DHCP (or `nmcli` on host).
pub fn connect_wifi_network(ssid: &str, password: &str) -> Result<String, String> {
    let ssid = ssid.trim();
    if ssid.is_empty() {
        return Err(pick(
            "Укажите имя сети (SSID)",
            "Enter the network name (SSID)",
            "Вкажіть назву мережі (SSID)",
        ).to_string());
    }
    if !password.is_empty() && !valid_passphrase(password) {
        return Err(pick(
            "Пароль Wi-Fi — от 8 до 63 латинских букв, цифр и знаков",
            "A Wi-Fi password is 8 to 63 Latin letters, digits and symbols",
            "Пароль Wi-Fi — від 8 до 63 латинських літер, цифр і знаків",
        ).to_string());
    }

    if !is_standalone_favoros() && Path::new("/usr/bin/nmcli").exists() {
        let mut cmd = Command::new("nmcli");
        cmd.args(["dev", "wifi", "connect", ssid]);
        if !password.is_empty() {
            cmd.args(["password", password]);
        }
        let out = cmd
            .output()
            .map_err(|e| tr!(
                "Не удалось запустить nmcli: {0}",
                "Could not start nmcli: {0}",
                "Не вдалося запустити nmcli: {0}", e
            ))?;
        if out.status.success() {
            return Ok(tr!(
                "Подключено к Wi-Fi «{0}»",
                "Connected to Wi-Fi “{0}”",
                "Підключено до Wi-Fi «{0}»", ssid
            ));
        }
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }

    let iface = detect_wifi_interface()
        .ok_or_else(|| pick(
            "Wi-Fi адаптер не обнаружен (/sys/class/net/*/wireless)",
            "No Wi-Fi adapter found (/sys/class/net/*/wireless)",
            "Wi-Fi адаптер не виявлено (/sys/class/net/*/wireless)",
        ).to_string())?;

    let _ = Command::new("rfkill").args(["unblock", "wifi"]).status();
    let _ = Command::new("ip").args(["link", "set", &iface, "up"]).status();

    // Persist credentials in /var/lib/favoros/wpa_supplicant.conf; other saved networks stay,
    // the new one gets the highest priority.
    let _ = fs::create_dir_all("/var/lib/favoros");
    let conf_path = "/var/lib/favoros/wpa_supplicant.conf";
    let old = fs::read_to_string(conf_path).unwrap_or_default();
    let conf = upsert_network(&old, ssid, password);
    crate::private_file::write(Path::new(conf_path), conf.as_bytes())
        .map_err(|e| tr!(
            "Не удалось записать {0}: {1}",
            "Could not write {0}: {1}",
            "Не вдалося записати {0}: {1}", conf_path, e
        ))?;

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
        .map_err(|e| tr!(
            "Не удалось запустить wpa_supplicant: {0}",
            "Could not start wpa_supplicant: {0}",
            "Не вдалося запустити wpa_supplicant: {0}", e
        ))?;
    if !wpa_out.status.success() {
        return Err(tr!(
            "wpa_supplicant ошибка: {}", "wpa_supplicant error: {}", "Помилка wpa_supplicant: {}",
            String::from_utf8_lossy(&wpa_out.stderr).trim()
        ));
    }

    // One that is joined only when picked: this is the pick.
    if let Some(n) = number_of(&conf, ssid).filter(|_| saved_details(&conf).iter().any(|s| s.ssid == ssid && !s.auto)) {
        wpa_cli(&["enable_network", &n]);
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
        return Err(tr!(
            "Не удалось авторизоваться в «{0}» (проверьте пароль Wi-Fi)",
            "Could not authenticate to “{0}” (check the Wi-Fi password)",
            "Не вдалося авторизуватися в «{0}» (перевірте пароль Wi-Fi)"
        , ssid));
    }

    // Acquire IP + DNS via DHCP. The client stays in the background (-b) and renews the
    // lease; the old `-q` quit right after the first lease, so the network dropped later.
    if crate::netconfig::dhcp_available() {
        crate::netconfig::stop_dhcp(&iface);
        crate::netconfig::start_dhcp(&iface);
        for _ in 0..12 {
            if query_iface_ipv4(&iface).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    let ip = query_iface_ipv4(&iface).unwrap_or_else(|| "DHCP...".to_string());
    Ok(tr!(
        "Подключено к Wi-Fi «{0}» ({1}: {2})",
        "Connected to Wi-Fi “{0}” ({1}: {2})",
        "Підключено до Wi-Fi «{0}» ({1}: {2})", ssid, iface, ip
    ))
}

/// Saved networks in a wpa_supplicant config, in file order.
pub fn saved_networks(conf: &str) -> Vec<String> {
    network_blocks(conf).into_iter().filter_map(|b| block_ssid(&b)).collect()
}

/// A saved network as Settings shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedNetwork {
    pub ssid: String,
    /// `None`: an open network.
    pub password: Option<String>,
    /// Joined without being asked for.
    pub auto: bool,
}

/// Saved networks, the one chosen last first.
pub fn saved_details(conf: &str) -> Vec<SavedNetwork> {
    let of = |b: String| Some(SavedNetwork { ssid: block_ssid(&b)?, password: block_psk(&b), auto: !is_manual(&b) });
    network_blocks(conf).into_iter().rev().filter_map(of).collect()
}

/// The networks saved on this device.
pub fn my_saved_networks() -> Vec<SavedNetwork> {
    saved_details(&fs::read_to_string(WPA_CONF).unwrap_or_default())
}

fn is_manual(block: &str) -> bool {
    block.lines().any(|l| l.trim() == "disabled=1")
}

/// The config with `ssid` joined by itself (`on`) or only when it is picked; the order stays.
fn with_auto(conf: &str, ssid: &str, on: bool) -> String {
    let mut blocks = network_blocks(conf);
    for b in blocks.iter_mut().filter(|b| block_ssid(b).as_deref() == Some(ssid)) {
        *b = b.lines().filter(|l| !l.trim().starts_with("disabled=")).map(|l| format!("{l}\n")).collect();
        if !on {
            b.push_str("disabled=1\n");
        }
    }
    render_conf(&blocks)
}

/// The number a running `wpa_supplicant` knows the network by: they are counted in file order.
fn number_of(conf: &str, ssid: &str) -> Option<String> {
    network_blocks(conf).iter().position(|b| block_ssid(b).as_deref() == Some(ssid)).map(|i| i.to_string())
}

fn wpa_cli(args: &[&str]) {
    let mut c = Command::new("wpa_cli");
    c.args(["-p", "/run/wpa_supplicant"]);
    if let Some(i) = detect_wifi_interface() {
        c.args(["-i", &i]);
    }
    let _ = c.args(args).output();
}

/// Lets the `wpa_supplicant` of `iface` join a network that waits to be picked, this one time.
pub fn pick_saved(iface: &str, ssid: &str) {
    let conf = fs::read_to_string(WPA_CONF).unwrap_or_default();
    if let Some(n) = number_of(&conf, ssid).filter(|_| saved_details(&conf).iter().any(|s| s.ssid == ssid && !s.auto)) {
        let _ = Command::new("wpa_cli").args(["-p", "/run/wpa_supplicant", "-i", iface, "enable_network", &n]).output();
    }
}

/// Joins a saved network by itself from now on, or only when it is picked. A connection that is up
/// stays up.
pub fn set_auto_connect(ssid: &str, on: bool) -> Result<(), String> {
    let old = fs::read_to_string(WPA_CONF).unwrap_or_default();
    let new = with_auto(&old, ssid, on);
    crate::private_file::write(Path::new(WPA_CONF), new.as_bytes()).map_err(|e| e.to_string())?;
    if let Some(n) = number_of(&new, ssid) {
        if on {
            wpa_cli(&["enable_network", &n]);
        } else {
            wpa_cli(&["set_network", &n, "disabled", "1"]);
        }
    }
    Ok(())
}

/// The text of a QR code phones join a network by.
pub fn join_code(n: &SavedNetwork) -> String {
    let quoted = |s: &str| s.chars().flat_map(|c| r#"\;,:""#.contains(c).then_some('\\').into_iter().chain([c])).collect::<String>();
    match &n.password {
        Some(p) => format!("WIFI:T:WPA;S:{};P:{};;", quoted(&n.ssid), quoted(p)),
        None => format!("WIFI:T:nopass;S:{};;", quoted(&n.ssid)),
    }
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

/// A wpa_supplicant string value: `"text"` (everything up to the last quote, no escapes),
/// hex bytes, or `P"text"` with printf escapes.
fn wpa_value(v: &str) -> Option<String> {
    let v = v.trim();
    if let Some(r) = v.strip_prefix("P\"") {
        let inner = &r[..r.rfind('"')?];
        let mut out = String::new();
        let mut it = inner.chars();
        while let Some(c) = it.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match it.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('e') => out.push('\x1b'),
                Some(o) => out.push(o),
                None => {}
            }
        }
        return Some(out);
    }
    if let Some(r) = v.strip_prefix('"') {
        return Some(r[..r.rfind('"')?].to_string());
    }
    if v.len() % 2 == 0 && !v.is_empty() && v.bytes().all(|b| b.is_ascii_hexdigit()) {
        let bytes: Vec<u8> = (0..v.len()).step_by(2).filter_map(|i| u8::from_str_radix(&v[i..i + 2], 16).ok()).collect();
        return Some(String::from_utf8_lossy(&bytes).into_owned());
    }
    None
}

fn block_ssid(block: &str) -> Option<String> {
    block.lines().find_map(|l| l.trim().strip_prefix("ssid=").and_then(wpa_value))
}

fn block_psk(block: &str) -> Option<String> {
    block.lines().find_map(|l| l.trim().strip_prefix("psk=\"").map(|r| format!("\"{r}")).and_then(|v| wpa_value(&v)))
}

/// The SSID as a config value: quoted when it is plain text (wpa_supplicant reads up to the
/// last quote and has no escapes), hex otherwise.
fn ssid_value(ssid: &str) -> String {
    if ssid.chars().any(|c| c.is_control()) {
        ssid.bytes().map(|b| format!("{b:02x}")).collect()
    } else {
        format!("\"{ssid}\"")
    }
}

/// A WPA passphrase is 8 to 63 printable ASCII characters; anything else would not connect
/// (and a line break would end the config line).
pub fn valid_passphrase(p: &str) -> bool {
    (8..=63).contains(&p.len()) && p.bytes().all(|b| (0x20..0x7f).contains(&b))
}

fn network_body(ssid: &str, password: &str, priority: u32) -> String {
    let ssid = ssid_value(ssid);
    if password.is_empty() {
        format!("    ssid={ssid}\n    key_mgmt=NONE\n    priority={priority}\n")
    } else {
        format!("    ssid={ssid}\n    psk=\"{password}\"\n    key_mgmt=WPA-PSK SAE\n    ieee80211w=1\n    priority={priority}\n")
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
        .and_then(|b| block_psk(&b));
    let password = if password.is_empty() { saved_psk.as_deref().unwrap_or("") } else { password };
    let (same, mut blocks): (Vec<String>, Vec<String>) = network_blocks(conf).into_iter().partition(|b| block_ssid(b).as_deref() == Some(ssid));
    let top = blocks
        .iter()
        .filter_map(|b| b.lines().find_map(|l| l.strip_prefix("priority=")).and_then(|p| p.trim().parse::<u32>().ok()))
        .max()
        .unwrap_or(0);
    let mut body = network_body(ssid, password, top + 1);
    if same.iter().any(|b| is_manual(b)) {
        body.push_str("    disabled=1\n");
    }
    blocks.push(body);
    render_conf(&blocks)
}

/// Removes a saved network («Forget»).
pub fn forget_network(conf: &str, ssid: &str) -> String {
    let blocks: Vec<String> = network_blocks(conf).into_iter().filter(|b| block_ssid(b).as_deref() != Some(ssid)).collect();
    render_conf(&blocks)
}

/// Forgets a network in the system config and tells a running wpa_supplicant.
pub fn forget_wifi_network(ssid: &str) -> Result<(), String> {
    let conf_path = "/var/lib/favoros/wpa_supplicant.conf";
    let old = fs::read_to_string(conf_path).unwrap_or_default();
    crate::private_file::write(Path::new(conf_path), forget_network(&old, ssid).as_bytes()).map_err(|e| e.to_string())?;
    wpa_cli(&["reconfigure"]);
    Ok(())
}

pub fn build_wpa_supplicant_conf(ssid: &str, password: &str) -> String {
    upsert_network("", ssid, password)
}

/// Strips ANSI escape sequences and carriage returns emitted by interactive `bluetoothctl`.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' || (ch == '\x1b' && chars.peek() == Some(&'\\')) {
                            if ch == '\x1b' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if c != '\r' && c != '\x01' && c != '\x02' {
            out.push(c);
        }
    }
    out
}

/// Parses `bluetoothctl show` output into adapter status.
pub fn parse_bluetoothctl_show(raw: &str) -> BtAdapterStatus {
    let clean = strip_ansi(raw);
    if clean.contains("No default controller") || !clean.contains("Controller ") {
        return BtAdapterStatus::default();
    }
    let mut st = BtAdapterStatus { available: true, ..Default::default() };
    for line in clean.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("Alias:") {
            st.alias = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("Name:") {
            if st.alias.is_empty() {
                st.alias = v.trim().to_string();
            }
        } else if let Some(v) = t.strip_prefix("Powered:") {
            st.powered = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = t.strip_prefix("Discovering:") {
            st.discovering = v.trim().eq_ignore_ascii_case("yes");
        }
    }
    st
}

/// Parses `bluetoothctl info <mac>` output into rich device details.
pub fn parse_bluetoothctl_info(mac: &str, raw: &str) -> BtDeviceDetail {
    let clean = strip_ansi(raw);
    let mut name = String::new();
    let mut alias = String::new();
    let mut icon = String::new();
    let mut paired = false;
    let mut trusted = false;
    let mut connected = false;
    let mut rssi = None;
    let mut battery_pct = None;

    for line in clean.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("Name:") {
            name = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("Alias:") {
            alias = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("Icon:") {
            icon = v.trim().to_string();
        } else if let Some(v) = t.strip_prefix("Paired:") {
            paired = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = t.strip_prefix("Trusted:") {
            trusted = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = t.strip_prefix("Connected:") {
            connected = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = t.strip_prefix("RSSI:") {
            // Format: "RSSI: 0xffffffc2 (-62)" or "RSSI: -62"
            if let Some(in_paren) = v.split('(').nth(1).and_then(|s| s.split(')').next()) {
                rssi = in_paren.trim().parse::<i16>().ok();
            } else {
                rssi = v.trim().parse::<i16>().ok();
            }
        } else if let Some(v) = t.strip_prefix("Battery Percentage:") {
            // Format: "Battery Percentage: 0x55 (85)"
            if let Some(in_paren) = v.split('(').nth(1).and_then(|s| s.split(')').next()) {
                battery_pct = in_paren.trim().parse::<u8>().ok().map(|b| b.min(100));
            }
        }
    }

    let display = if !alias.is_empty() {
        alias
    } else if !name.is_empty() {
        name
    } else {
        mac.to_string()
    };

    BtDeviceDetail {
        mac: mac.to_string(),
        name: display,
        icon,
        paired,
        trusted,
        connected,
        rssi,
        battery_pct,
    }
}

/// Parses a single cleaned line of interactive `bluetoothctl` output for agent/pairing events.
pub fn parse_bt_agent_event(line: &str) -> Option<BtAgentEvent> {
    let clean = strip_ansi(line);
    let t = clean.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(idx) = t.find("Confirm passkey ") {
        let rest = &t[idx + "Confirm passkey ".len()..];
        let code = rest.split_whitespace().next().unwrap_or("").trim();
        if !code.is_empty() {
            return Some(BtAgentEvent::ConfirmPasskey(code.to_string()));
        }
    }
    if t.contains("Enter PIN code") {
        return Some(BtAgentEvent::EnterPin);
    }
    if t.contains("Enter passkey") {
        return Some(BtAgentEvent::EnterPasskey);
    }
    if let Some(idx) = t.find("Passkey: ") {
        let code = t[idx + "Passkey: ".len()..].split_whitespace().next().unwrap_or("");
        if !code.is_empty() {
            return Some(BtAgentEvent::DisplayPasskey(code.to_string()));
        }
    }
    if let Some(idx) = t.find("PIN code: ") {
        let code = t[idx + "PIN code: ".len()..].split_whitespace().next().unwrap_or("");
        if !code.is_empty() {
            return Some(BtAgentEvent::DisplayPasskey(code.to_string()));
        }
    }
    if t.contains("Pairing successful") {
        return Some(BtAgentEvent::PairingSuccess);
    }
    if t.contains("Connection successful") {
        return Some(BtAgentEvent::ConnectionSuccess);
    }
    if t.contains("Failed to pair:")
        || t.contains("Failed to connect:")
        || t.contains("Failed to set power")
        || t.contains("Failed to remove")
        || t.contains("org.bluez.Error.")
    {
        return Some(BtAgentEvent::Failed(humanize_bt_error(t)));
    }
    None
}

/// Converts raw BlueZ / bluetoothctl error text into a concise, understandable error message.
pub fn humanize_bt_error(raw: &str) -> String {
    let clean = strip_ansi(raw);
    let low = clean.to_ascii_lowercase();
    if low.contains("blocked") || low.contains("rfkill") {
        return "Bluetooth adapter is blocked (rfkill)".into();
    }
    if low.contains("authenticationfailed") || low.contains("authentication failed") {
        return "Pairing failed: wrong PIN or rejected by device".into();
    }
    if low.contains("authenticationcanceled") || low.contains("canceled") {
        return "Pairing was cancelled".into();
    }
    if low.contains("authenticationtimeout") {
        return "Pairing timed out — confirm on the device and try again".into();
    }
    if low.contains("page timeout") || low.contains("host is down") {
        return "Device did not respond — make sure it is turned on and in pairing mode".into();
    }
    if low.contains("profile-unavailable") || low.contains("br-connection-profile-unavailable") {
        return "Audio profile unavailable — check that PipeWire Bluetooth support is running".into();
    }
    if low.contains("alreadyexists") || low.contains("already paired") {
        return "Device is already paired".into();
    }
    if low.contains("inprogress") {
        return "Another Bluetooth operation is already in progress".into();
    }
    if low.contains("notready") {
        return "Bluetooth adapter is turned off".into();
    }
    if low.contains("no default controller") {
        return "No Bluetooth adapter found (check bluetoothd)".into();
    }
    clean.trim().to_string()
}

fn has_hci_adapter() -> bool {
    fs::read_dir("/sys/class/bluetooth")
        .ok()
        .map(|mut rd| rd.next().is_some())
        .unwrap_or(false)
}

fn is_mac_only_name(name: &str, mac: &str) -> bool {
    let norm = name.replace('-', ":");
    norm.eq_ignore_ascii_case(mac) || name.is_empty()
}

/// Probes paired Bluetooth devices with type icon, connection state, and battery percentage.
pub fn probe_paired_bluetooth_devices() -> Vec<BtDeviceDetail> {
    let raw = Command::new("bluetoothctl")
        .args(["devices", "Paired"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());

    let base_devs = match raw {
        Some(text) if !text.contains("Invalid") => parse_bluetoothctl_devices(&text),
        _ => {
            let (st, all) = probe_bluetooth_detailed();
            if !st.available {
                return Vec::new();
            }
            return all.into_iter().filter(|d| d.paired).collect();
        }
    };

    let mut details = Vec::with_capacity(base_devs.len());
    for d in base_devs {
        let mut detail = match Command::new("bluetoothctl").args(["info", &d.mac]).output() {
            Ok(info) if info.status.success() => {
                parse_bluetoothctl_info(&d.mac, &String::from_utf8_lossy(&info.stdout))
            }
            _ => BtDeviceDetail {
                mac: d.mac.clone(),
                name: d.name.clone(),
                icon: String::new(),
                paired: true,
                trusted: false,
                connected: false,
                rssi: None,
                battery_pct: None,
            },
        };
        if detail.name.is_empty() && !d.name.is_empty() {
            detail.name = d.name;
        }
        if detail.paired {
            details.push(detail);
        }
    }

    details.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    details
}

/// Probes Bluetooth adapter and detailed device list without blocking on Wi-Fi.
pub fn probe_bluetooth_detailed() -> (BtAdapterStatus, Vec<BtDeviceDetail>) {
    let hci = has_hci_adapter();
    let show_out = Command::new("bluetoothctl").arg("show").output();
    let mut status = match show_out {
        Ok(o) => {
            let txt = format!(
                "{}\n{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            parse_bluetoothctl_show(&txt)
        }
        Err(e) => BtAdapterStatus {
            available: hci,
            error: Some(format!("bluetoothctl unavailable: {e}")),
            ..Default::default()
        },
    };

    if !status.available {
        if hci {
            status.available = true;
            status.error = Some("Bluetooth service (bluetoothd) is not responding".into());
        }
        return (status, Vec::new());
    }

    let raw_devs = Command::new("bluetoothctl")
        .arg("devices")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();

    let base_devs = parse_bluetoothctl_devices(&raw_devs);
    let mut details = Vec::with_capacity(base_devs.len());
    for d in base_devs {
        let mut detail = match Command::new("bluetoothctl").args(["info", &d.mac]).output() {
            Ok(info) if info.status.success() => {
                parse_bluetoothctl_info(&d.mac, &String::from_utf8_lossy(&info.stdout))
            }
            _ => BtDeviceDetail {
                mac: d.mac.clone(),
                name: d.name.clone(),
                icon: String::new(),
                paired: false,
                trusted: false,
                connected: false,
                rssi: None,
                battery_pct: None,
            },
        };
        if detail.name.is_empty() && !d.name.is_empty() {
            detail.name = d.name;
        }
        details.push(detail);
    }

    details.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| b.paired.cmp(&a.paired))
            .then_with(|| {
                is_mac_only_name(&a.name, &a.mac).cmp(&is_mac_only_name(&b.name, &b.mac))
            })
            .then_with(|| b.rssi.unwrap_or(-120).cmp(&a.rssi.unwrap_or(-120)))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    (status, details)
}

/// Active background `bluetoothctl` discovery handle; stops scanning cleanly on drop.
pub struct BtDiscoveryHandle {
    child: Option<Child>,
}

impl BtDiscoveryHandle {
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(b"scan off\nquit\n");
                let _ = stdin.flush();
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for BtDiscoveryHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts continuous Bluetooth discovery via an interactive `bluetoothctl` process.
pub fn start_bt_discovery() -> Result<BtDiscoveryHandle, String> {
    let mut child = Command::new("bluetoothctl")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to start bluetoothctl: {e}"))?;

    if let Some(stdin) = child.stdin.as_mut() {
        let _ = stdin.write_all(b"scan on\n");
        let _ = stdin.flush();
    }
    Ok(BtDiscoveryHandle { child: Some(child) })
}

/// Probes Bluetooth adapter & devices; when `do_scan == true`, runs a 4-second discovery sweep.
pub fn probe_bluetooth(do_scan: bool) -> (bool, bool, Vec<BluetoothDevice>) {
    let (status, _) = probe_bluetooth_detailed();
    if !status.available {
        return (false, false, Vec::new());
    }
    if do_scan && status.powered {
        if let Ok(mut h) = start_bt_discovery() {
            std::thread::sleep(Duration::from_secs(4));
            h.stop();
        }
    }
    let (status, details) = probe_bluetooth_detailed();
    let devices = details
        .into_iter()
        .map(|d| BluetoothDevice {
            mac: d.mac,
            name: d.name,
            paired: d.paired,
            connected: d.connected,
        })
        .collect();
    (status.available, status.powered, devices)
}

pub fn set_bluetooth_power(enable: bool) -> Result<String, String> {
    if enable {
        let _ = Command::new("rfkill").args(["unblock", "bluetooth"]).status();
        std::thread::sleep(Duration::from_millis(120));
    }
    let arg = if enable { "on" } else { "off" };
    let out = Command::new("bluetoothctl")
        .args(["power", arg])
        .output()
        .map_err(|e| format!("Failed to run bluetoothctl: {e}"))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let clean = strip_ansi(&combined);
    if out.status.success() && !clean.contains("Failed to set power") {
        Ok(String::new())
    } else {
        Err(humanize_bt_error(&clean))
    }
}

/// Pairs (with interactive PIN/passkey confirmation via `on_prompt`), trusts, and connects to `mac`.
pub fn pair_and_connect_bluetooth<F>(mac: &str, mut on_prompt: F) -> Result<String, String>
where
    F: FnMut(BtPairPrompt) -> BtPairReply,
{
    let already_paired = Command::new("bluetoothctl")
        .args(["info", mac])
        .output()
        .ok()
        .map(|o| parse_bluetoothctl_info(mac, &String::from_utf8_lossy(&o.stdout)).paired)
        .unwrap_or(false);

    if already_paired {
        let _ = Command::new("bluetoothctl").args(["trust", mac]).output();
        return connect_only_bluetooth(mac);
    }

    let mut child = Command::new("bluetoothctl")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Failed to start bluetoothctl: {e}"))?;

    let mut stdin = child.stdin.take().ok_or("bluetoothctl stdin unavailable")?;
    let stdout = child.stdout.take().ok_or("bluetoothctl stdout unavailable")?;

    let _ = writeln!(stdin, "agent DisplayYesNo");
    let _ = writeln!(stdin, "default-agent");
    let _ = writeln!(stdin, "pair {mac}");
    let _ = stdin.flush();

    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let deadline = Instant::now() + Duration::from_secs(35);
    let mut paired = false;
    let mut result: Result<(), String> = Err("Pairing timed out".into());

    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(line) => {
                if let Some(ev) = parse_bt_agent_event(&line) {
                    match ev {
                        BtAgentEvent::ConfirmPasskey(code) => {
                            let reply = on_prompt(BtPairPrompt::ConfirmPasskey {
                                mac: mac.to_string(),
                                code,
                            });
                            let cmd = match reply {
                                BtPairReply::Confirm(true) => "yes",
                                _ => "no",
                            };
                            let _ = writeln!(stdin, "{cmd}");
                            let _ = stdin.flush();
                        }
                        BtAgentEvent::EnterPin => {
                            let reply = on_prompt(BtPairPrompt::EnterPin {
                                mac: mac.to_string(),
                                is_passkey: false,
                            });
                            match reply {
                                BtPairReply::Pin(pin) if !pin.trim().is_empty() => {
                                    let _ = writeln!(stdin, "{}", pin.trim());
                                }
                                _ => {
                                    let _ = writeln!(stdin, "cancel");
                                }
                            }
                            let _ = stdin.flush();
                        }
                        BtAgentEvent::EnterPasskey => {
                            let reply = on_prompt(BtPairPrompt::EnterPin {
                                mac: mac.to_string(),
                                is_passkey: true,
                            });
                            match reply {
                                BtPairReply::Pin(pin) if !pin.trim().is_empty() => {
                                    let _ = writeln!(stdin, "{}", pin.trim());
                                }
                                _ => {
                                    let _ = writeln!(stdin, "cancel");
                                }
                            }
                            let _ = stdin.flush();
                        }
                        BtAgentEvent::DisplayPasskey(code) => {
                            let _ = on_prompt(BtPairPrompt::DisplayPasskey {
                                mac: mac.to_string(),
                                code,
                            });
                        }
                        BtAgentEvent::PairingSuccess => {
                            paired = true;
                            let _ = writeln!(stdin, "trust {mac}");
                            let _ = writeln!(stdin, "connect {mac}");
                            let _ = stdin.flush();
                        }
                        BtAgentEvent::ConnectionSuccess => {
                            result = Ok(());
                            break;
                        }
                        BtAgentEvent::Failed(msg) => {
                            // If already paired, fall through to trust+connect.
                            if !paired && msg.contains("already paired") {
                                paired = true;
                                let _ = writeln!(stdin, "trust {mac}");
                                let _ = writeln!(stdin, "connect {mac}");
                                let _ = stdin.flush();
                            } else {
                                result = Err(msg);
                                break;
                            }
                        }
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let _ = writeln!(stdin, "quit");
    let _ = stdin.flush();
    let _ = child.kill();
    let _ = child.wait();

    result.map(|()| format!("Connected {mac}"))
}

fn connect_only_bluetooth(mac: &str) -> Result<String, String> {
    let out = Command::new("bluetoothctl")
        .args(["connect", mac])
        .output()
        .map_err(|e| format!("bluetoothctl error: {e}"))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let clean = strip_ansi(&combined);
    if out.status.success() && !clean.contains("Failed to connect") {
        Ok(format!("Connected {mac}"))
    } else {
        Err(humanize_bt_error(&clean))
    }
}

pub fn connect_bluetooth_device(mac: &str) -> Result<String, String> {
    pair_and_connect_bluetooth(mac, |_| BtPairReply::Confirm(true))
}

pub fn disconnect_bluetooth_device(mac: &str) -> Result<String, String> {
    let out = Command::new("bluetoothctl")
        .args(["disconnect", mac])
        .output()
        .map_err(|e| format!("bluetoothctl error: {e}"))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let clean = strip_ansi(&combined);
    if out.status.success() && !clean.contains("Failed to disconnect") {
        Ok(format!("Disconnected {mac}"))
    } else {
        Err(humanize_bt_error(&clean))
    }
}

pub fn remove_bluetooth_device(mac: &str) -> Result<String, String> {
    let _ = Command::new("bluetoothctl").args(["disconnect", mac]).output();
    let out = Command::new("bluetoothctl")
        .args(["remove", mac])
        .output()
        .map_err(|e| format!("bluetoothctl error: {e}"))?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let clean = strip_ansi(&combined);
    if out.status.success() && !clean.contains("Failed to remove") {
        Ok(String::new())
    } else {
        Err(humanize_bt_error(&clean))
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
    let clean = strip_ansi(raw);
    let mut seen: BTreeMap<String, BluetoothDevice> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for line in clean.lines() {
        let t = line.trim();
        let rest = if let Some(r) = t.strip_prefix("Device ") {
            r
        } else if let Some(idx) = t.find("Device ") {
            // Handles "[NEW] Device AA:BB:..." or "[CHG] Device AA:BB:..."
            if t.starts_with("[DEL]") {
                continue;
            }
            &t[idx + "Device ".len()..]
        } else {
            continue;
        };
        let mut parts = rest.splitn(2, ' ');
        if let Some(mac) = parts.next() {
            let mac = mac.trim();
            let name = parts.next().unwrap_or("").trim();
            if mac.len() == 17 && mac.chars().filter(|&c| c == ':').count() == 5 {
                let key = mac.to_ascii_uppercase();
                if !seen.contains_key(&key) {
                    order.push(key.clone());
                }
                seen.insert(
                    key.clone(),
                    BluetoothDevice {
                        mac: key,
                        name: name.to_string(),
                        paired: false,
                        connected: false,
                    },
                );
            }
        }
    }
    order.into_iter().filter_map(|k| seen.remove(&k)).collect()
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

        // wpa_supplicant reads a quoted value up to the last quote, with no escapes.
        let conf = build_wpa_supplicant_conf("My\"WiFi", "Pass\\123\"x");
        assert!(conf.contains("ssid=\"My\"WiFi\"\n"), "{conf}");
        assert!(conf.contains("psk=\"Pass\\123\"x\"\n"), "{conf}");
        assert_eq!(saved_networks(&conf), vec!["My\"WiFi"]);
        assert_eq!(block_psk(&network_blocks(&conf)[0]).as_deref(), Some("Pass\\123\"x"));
        // A control character in a name goes as hex, so it cannot end the line.
        let conf = build_wpa_supplicant_conf("a\nnetwork={", "");
        assert!(conf.contains("ssid=610a6e6574776f726b3d7b\n"), "{conf}");
        assert_eq!(saved_networks(&conf), vec!["a\nnetwork={"]);
        // What wpa_supplicant itself writes back.
        assert_eq!(wpa_value("P\"a\\nb\""), Some("a\nb".into()));
        assert!(valid_passphrase("12345678") && !valid_passphrase("1234567") && !valid_passphrase("pass\nword1"));
    }

    #[test]
    fn parses_bluetoothctl_show_info_ansi_and_agent_prompts() {
        let show = "\x1b[0;94mController 14:AB:C5:12:34:56 (public)\x1b[0m\n\
                    \tName: favor-laptop\n\
                    \tAlias: FavorOS Laptop\n\
                    \tPowered: yes\n\
                    \tDiscovering: yes\n";
        let st = parse_bluetoothctl_show(show);
        assert!(st.available);
        assert!(st.powered);
        assert!(st.discovering);
        assert_eq!(st.alias, "FavorOS Laptop");

        assert!(!parse_bluetoothctl_show("No default controller available\n").available);

        let devs = parse_bluetoothctl_devices(
            "\x1b[0;92m[NEW]\x1b[0m Device AA:BB:CC:11:22:33 Sony WH-1000XM5\n\
             Device aa:bb:cc:11:22:33 Sony WH-1000XM5\n\
             [DEL] Device FF:FF:FF:FF:FF:FF Gone\n\
             Device 11:22:33:44:55:66 Keychron K2\n",
        );
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].mac, "AA:BB:CC:11:22:33");
        assert_eq!(devs[1].name, "Keychron K2");

        let info = "\
Device AA:BB:CC:11:22:33 (public)
\tName: WH-1000XM5
\tAlias: Sony WH-1000XM5
\tIcon: audio-headphones
\tPaired: yes
\tTrusted: yes
\tConnected: yes
\tRSSI: 0xffffffc4 (-60)
\tBattery Percentage: 0x55 (85)
";
        let d = parse_bluetoothctl_info("AA:BB:CC:11:22:33", info);
        assert_eq!(d.name, "Sony WH-1000XM5");
        assert_eq!(d.icon, "audio-headphones");
        assert!(d.paired && d.trusted && d.connected);
        assert_eq!(d.rssi, Some(-60));
        assert_eq!(d.battery_pct, Some(85));

        assert_eq!(
            parse_bt_agent_event("\x1b[0;93m[agent]\x1b[0m Confirm passkey 482910 (yes/no):"),
            Some(BtAgentEvent::ConfirmPasskey("482910".into()))
        );
        assert_eq!(
            parse_bt_agent_event("[agent] Enter PIN code:"),
            Some(BtAgentEvent::EnterPin)
        );
        assert_eq!(
            parse_bt_agent_event("[agent] Passkey: 901234"),
            Some(BtAgentEvent::DisplayPasskey("901234".into()))
        );
        assert_eq!(
            parse_bt_agent_event("Pairing successful"),
            Some(BtAgentEvent::PairingSuccess)
        );
        assert_eq!(
            parse_bt_agent_event("Connection successful"),
            Some(BtAgentEvent::ConnectionSuccess)
        );
        assert!(humanize_bt_error("Failed to pair: org.bluez.Error.AuthenticationFailed")
            .contains("wrong PIN"));
        assert!(humanize_bt_error("Failed to connect: br-connection-profile-unavailable")
            .contains("Audio profile"));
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

        assert_eq!(signal_pct_to_bars(90), 3);
        assert_eq!(signal_pct_to_bars(66), 3);
        assert_eq!(signal_pct_to_bars(50), 2);
        assert_eq!(signal_pct_to_bars(33), 2);
        assert_eq!(signal_pct_to_bars(15), 1);

        let c = with_auto(&c, "Office \"5G\"", false);
        let of = |ssid: &str, password: Option<&str>, auto| SavedNetwork { ssid: ssid.into(), password: password.map(String::from), auto };
        assert_eq!(saved_details(&c), [of("Home", Some("new"), true), of("Office \"5G\"", Some("p@ss"), false)]);
        assert_eq!(number_of(&c, "Home").as_deref(), Some("1"));
        assert_eq!(number_of(&c, "Cafe"), None);
        let c = upsert_network(&c, "Office \"5G\"", "");
        assert_eq!(saved_details(&c)[0], of("Office \"5G\"", Some("p@ss"), false), "picking it does not change the choice");
        let c = with_auto(&with_auto(&c, "Office \"5G\"", true), "Nowhere", false);
        assert!(!c.contains("disabled"), "{c}");

        assert_eq!(join_code(&of("a;b", Some("p:\\\"q"), true)), "WIFI:T:WPA;S:a\\;b;P:p\\:\\\\\\\"q;;");
        assert_eq!(join_code(&of("Cafe", None, true)), "WIFI:T:nopass;S:Cafe;;");

        let nm = "802-11-wireless:Home-5G\n802-3-ethernet:Wired connection 1\nwifi:Office\n";
        assert_eq!(parse_nmcli_saved_wifi(nm), vec!["Home-5G", "Office"]);
    }
}
