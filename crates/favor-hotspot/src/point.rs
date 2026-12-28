//! The access point itself: an interface of its own on the card and a `wpa_supplicant` for it.
//!
//! `wpa_supplicant` and not `hostapd`: it is in the system already, on both architectures, does
//! WPA2 and WPA3 as an access point, and is the only one of the two that can make the access point
//! as a Wi-Fi Direct group owner. Common cards allow only that on a channel of its own beside a
//! Wi-Fi network.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use favor_sys::wireless::HOTSPOT_IFACE as IFACE;

use crate::card::{self, Plan};
use crate::net::{run, said};
use crate::{Band, Config};

const STARTS_WITHIN: Duration = Duration::from_secs(8);

pub struct Point {
    child: Child,
    pub plan: Plan,
    pub wpa3: bool,
}

/// Configuration of `wpa_supplicant`. The name goes as hex: it may hold any sign.
fn conf(plan: &Plan, cfg: &Config, wpa3: bool) -> String {
    let six = card::band_of(plan.freq) == Band::Ghz6;
    let five = card::band_of(plan.freq) == Band::Ghz5;
    let name: String = cfg.name.bytes().map(|b| format!("{b:02x}")).collect();
    let (keys, protect) = if six { ("SAE", 2) } else if wpa3 { ("WPA-PSK SAE", 1) } else { ("WPA-PSK", 0) };
    let mut s = String::from("ap_scan=2\nsae_pwe=2\n");
    if !plan.group_owner {
        // No Wi-Fi Direct interface beside it: that place may be taken on the card.
        s.push_str("p2p_disabled=1\n");
    }
    s.push_str(&format!(
        "network={{\n\tssid={name}\n\tmode={}\n\tfrequency={}\n\tproto=RSN\n\tkey_mgmt={keys}\n\tpairwise=CCMP\n\tgroup=CCMP\n\tpsk=\"{}\"\n\tieee80211w={protect}\n\twps_disabled=1\n",
        if plan.group_owner { 3 } else { 2 },
        plan.freq,
        cfg.password
    ));
    if plan.width >= 40 && plan.ht40 && !six {
        s.push_str("\tht40=1\n");
    }
    if five && plan.vht {
        s.push_str("\tvht=1\n");
    }
    if plan.he {
        s.push_str("\the=1\n");
    }
    if plan.width == 80 {
        s.push_str(&format!("\tmax_oper_chwidth=1\n\tvht_center_freq1={}\n", plan.middle));
    }
    s.push_str("}\n");
    s
}

/// The interface is an access point on a channel.
pub fn is_up() -> bool {
    card::ifaces(&said("iw", &["dev"])).iter().any(|i| i.name == IFACE && i.freq > 0 && (i.kind == card::POINT || i.kind == card::GROUP_OWNER))
}

impl Point {
    pub fn start(plan: Plan, cfg: &Config) -> Result<Self, String> {
        let six = card::band_of(plan.freq) == Band::Ghz6;
        let narrow = Plan { width: 20, middle: plan.freq, ..plan.clone() };
        let mut ways = vec![(&plan, plan.sae)];
        if plan.width > 20 {
            ways.push((&narrow, plan.sae));
        }
        if plan.sae && !six {
            ways.push((&narrow, false));
        }
        let mut last = String::new();
        for (plan, wpa3) in ways {
            match Self::try_start(plan, cfg, wpa3) {
                Ok(p) => return Ok(p),
                Err(e) => last = e,
            }
            let _ = run("iw", &["dev", IFACE, "del"]);
        }
        Err(last)
    }

    fn try_start(plan: &Plan, cfg: &Config, wpa3: bool) -> Result<Self, String> {
        // An access point from the start, also for a group owner: as a client it would take the
        // only place for one on the card, and it would not come up.
        run("iw", &["phy", &plan.phy, "interface", "add", IFACE, "type", "__ap"])?;
        let _ = std::fs::write(format!("/proc/sys/net/ipv6/conf/{IFACE}/disable_ipv6"), "1\n");
        let file = crate::run_dir().join("point.conf");
        favor_sys::private_file::write(&file, conf(plan, cfg, wpa3).as_bytes()).map_err(|e| e.to_string())?;
        let mut c = Command::new("wpa_supplicant");
        c.args(["-i", IFACE, "-c"]).arg(&file).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        // SAFETY: prctl(2) is async-signal-safe; the access point does not outlive its service.
        unsafe {
            c.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let mut child = c.spawn().map_err(|e| format!("wpa_supplicant: {e}"))?;
        let heard: Arc<Mutex<VecDeque<String>>> = Arc::default();
        if let Some(out) = child.stdout.take() {
            let h = heard.clone();
            // Read to the end, or it would stop at a full pipe.
            std::thread::spawn(move || {
                for l in BufReader::new(out).lines().map_while(Result::ok) {
                    let mut h = h.lock().unwrap_or_else(|e| e.into_inner());
                    h.push_back(l);
                    if h.len() > 12 {
                        h.pop_front();
                    }
                }
            });
        }
        let mut p = Self { child, plan: plan.clone(), wpa3 };
        let since = Instant::now();
        while since.elapsed() < STARTS_WITHIN && p.runs() {
            if is_up() {
                let _ = std::fs::remove_file(&file);
                return Ok(p);
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        drop(p);
        let _ = std::fs::remove_file(&file);
        let heard = heard.lock().unwrap_or_else(|e| e.into_inner());
        Err(heard.iter().filter(|l| !l.contains("DSCP")).cloned().collect::<Vec<_>>().join(" | "))
    }

    pub fn runs(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Point {
    fn drop(&mut self) {
        // SAFETY: a signal to our own child, not waited for yet.
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let since = Instant::now();
        while since.elapsed() < Duration::from_secs(2) {
            if !self.runs() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A connected device: its address, bytes it received and sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Station {
    pub mac: [u8; 6],
    pub down: u64,
    pub up: u64,
}

/// Reads `iw dev hotspot0 station dump`; devices that did not give the password yet are left out.
pub fn stations(text: &str) -> Vec<Station> {
    let mut out: Vec<(Station, bool)> = Vec::new();
    for l in text.lines() {
        if let Some(m) = l.strip_prefix("Station ") {
            let mut mac = [0u8; 6];
            for (b, h) in mac.iter_mut().zip(m.split(' ').next().unwrap_or("").split(':')) {
                *b = u8::from_str_radix(h, 16).unwrap_or(0);
            }
            out.push((Station { mac, down: 0, up: 0 }, true));
        } else if let Some((s, allowed)) = out.last_mut() {
            let value = |k: &str| l.trim().strip_prefix(k).map(str::trim);
            if let Some(v) = value("rx bytes:") {
                s.up = v.parse().unwrap_or(0);
            } else if let Some(v) = value("tx bytes:") {
                s.down = v.parse().unwrap_or(0);
            } else if value("authorized:") == Some("no") {
                *allowed = false;
            }
        }
    }
    out.into_iter().filter(|(_, a)| *a).map(|(s, _)| s).collect()
}

/// A process `wpa_supplicant` that keeps a client interface connected.
pub fn supplicant_of(iface: &str) -> Option<i32> {
    std::fs::read_dir("/proc").ok()?.flatten().find_map(|e| {
        let pid = e.file_name().to_string_lossy().parse::<i32>().ok()?;
        let cmd = std::fs::read(e.path().join("cmdline")).ok()?;
        let args: Vec<&[u8]> = cmd.split(|b| *b == 0).collect();
        let serves = args[0].ends_with(b"wpa_supplicant") && args.windows(2).any(|w| w[0] == b"-i" && w[1] == iface.as_bytes());
        serves.then_some(pid)
    })
}

const CLIENT_CONF: &str = "/var/lib/favoros/wpa_supplicant.conf";

/// Takes a client interface off its network for the time of sharing.
pub fn stop_client(iface: &str) {
    if let Some(pid) = supplicant_of(iface) {
        // SAFETY: kill(2) on a process id read from /proc.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let since = Instant::now();
        while supplicant_of(iface).is_some() && since.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    favor_sys::netconfig::stop_dhcp(iface);
    let _ = run("ip", &["addr", "flush", "dev", iface]);
    let _ = run("ip", &["link", "set", iface, "down"]);
}

/// Back to the saved networks, as at the start of the system, and to `network` also when it is one
/// that is only joined when picked: it was.
pub fn start_client(iface: &str, network: Option<&str>) {
    let _ = run("ip", &["link", "set", iface, "up"]);
    if supplicant_of(iface).is_none() && Path::new(CLIENT_CONF).is_file() {
        let quiet = Stdio::null;
        let _ = Command::new("wpa_supplicant").args(["-B", "-i", iface, "-c", CLIENT_CONF]).stdin(quiet()).stdout(quiet()).stderr(quiet()).status();
        if let Some(n) = network {
            favor_sys::wireless::pick_saved(iface, n);
        }
        favor_sys::netconfig::start_dhcp(iface);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(freq: u32, width: u32, group_owner: bool) -> Plan {
        Plan {
            phy: "phy0".into(),
            group_owner,
            freq,
            width,
            middle: freq + 30,
            follows: None,
            stops: None,
            other_band: false,
            sae: true,
            ht40: true,
            vht: true,
            he: true,
        }
    }

    #[test]
    fn the_configuration_fits_the_channel() {
        let cfg = Config { name: "Дом\"\n}".into(), password: "a\"b c}defg".into(), ..Config::default() };
        let c = conf(&plan(5180, 80, false), &cfg, true);
        assert!(c.contains("\tssid=d094d0bed0bc220a7d\n") && c.contains("\tpsk=\"a\"b c}defg\"\n"));
        assert!(c.contains("mode=2\n") && c.contains("p2p_disabled=1") && c.contains("key_mgmt=WPA-PSK SAE\n"));
        assert!(c.contains("vht=1") && c.contains("vht_center_freq1=5210"));
        let c = conf(&plan(2437, 20, true), &cfg, false);
        assert!(c.contains("mode=3\n") && !c.contains("p2p_disabled") && c.contains("key_mgmt=WPA-PSK\n"));
        assert!(!c.contains("vht") && !c.contains("ht40"));
        let c = conf(&plan(5975, 20, false), &cfg, true);
        assert!(c.contains("key_mgmt=SAE\n") && c.contains("ieee80211w=2"));
    }

    #[test]
    fn devices_and_their_traffic() {
        let t = "Station 02:00:00:00:01:0a (on hotspot0)\n\tinactive time:\t10 ms\n\trx bytes:\t1200\n\trx packets:\t10\n\ttx bytes:\t34000\n\tauthorized:\tyes\nStation 02:00:00:00:02:00 (on hotspot0)\n\trx bytes:\t5\n\tauthorized:\tno\n";
        assert_eq!(stations(t), [Station { mac: [2, 0, 0, 0, 1, 10], down: 34000, up: 1200 }]);
        assert!(stations("").is_empty());
    }
}
