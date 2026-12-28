//! Sleep with Wi-Fi connected: the adapter answers the network by itself and
//! wakes the device for what is addressed to it. Everything else on the network passes by.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::fs;

/// Adapters take at least this many patterns.
const PATTERNS: usize = 16;

/// Carried in the hand, like a phone: by itself only such a device stays connected in its sleep.
pub fn handheld() -> bool {
    let chassis = fs::read_to_string("/sys/class/dmi/id/chassis_type").unwrap_or_default();
    // 11: handheld, 30: tablet. Boards without DMI describe themselves in a device tree.
    matches!(chassis.trim(), "11" | "30") || (Path::new("/proc/device-tree/compatible").exists() && has_battery())
}

fn has_battery() -> bool {
    fs::read_dir("/sys/class/power_supply").into_iter().flatten().flatten().any(|e| {
        let read = |f: &str| fs::read_to_string(e.path().join(f)).unwrap_or_default();
        read("type").trim() == "Battery" && read("scope").trim() != "Device"
    })
}

fn iw(args: &[String]) -> Option<String> {
    let out = Command::new("iw").args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn words(s: &[&str]) -> Vec<String> {
    s.iter().map(|s| s.to_string()).collect()
}

const NET: &str = "/sys/class/net";

/// Wi-Fi interfaces with their phy. Not the shared network of this device: it is on the same
/// radio, which has room for the patterns of one.
fn radios(net: &Path) -> Vec<(String, String)> {
    fs::read_dir(net)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name() != *crate::wireless::HOTSPOT_IFACE)
        .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), fs::read_to_string(e.path().join("phy80211/name")).ok()?.trim().to_string())))
        .collect()
}

/// The adapters that can wake the device: interface and phy.
fn adapters() -> Vec<(String, String)> {
    radios(Path::new(NET))
        .into_iter()
        .filter(|(_, phy)| iw(&words(&["phy", phy, "info"])).is_some_and(|t| t.contains("wake up on pattern match")))
        .collect()
}

/// Written once the adapter has turned out not to keep its connection; gone after the next start.
const REFUSED: &str = "/run/favor-wifi-sleep-refused";

/// Some adapters agree to stay connected and drop the connection on the way to sleep all the same:
/// their firmware refuses. It shows only in a sleep.
pub fn note_refused() {
    let _ = fs::write(REFUSED, "");
}

pub fn refused() -> bool {
    Path::new(REFUSED).exists()
}

/// There is an adapter that can wake this device.
pub fn possible() -> bool {
    !refused() && !adapters().is_empty()
}

/// How often the adapters have lost their connections, counted by the kernel.
pub fn losses() -> u64 {
    losses_in(Path::new("/sys/class/net"))
}

fn losses_in(net: &Path) -> u64 {
    let nets = fs::read_dir(net).into_iter().flatten().flatten().filter(|e| e.path().join("phy80211").exists());
    nets.filter_map(|e| fs::read_to_string(e.path().join("carrier_down_count")).ok()?.trim().parse::<u64>().ok()).sum()
}

fn skip(n: usize) -> String {
    ":-".repeat(n)
}

/// TCP and UDP. Not ICMP: routers ping what is connected to them every few minutes.
const TALK: [&str; 2] = ["06", "11"];

/// What wakes: connections to an address of the adapter, and a new key from the access point.
/// The hardware address alone is not enough: routers turn what is meant for everybody into copies
/// for each device. `addresses`: the lines of `ip -o addr show`.
fn patterns(mac: &str, addresses: &str) -> Vec<String> {
    let mac = mac.trim();
    let key = format!("0+{mac}{}:88:8e", skip(6));
    let ip = addresses.lines().flat_map(|l| {
        let mut w = l.split_whitespace().skip(2);
        let addr = w.next().zip(w.next()).and_then(|(_, a)| a.split('/').next()?.parse::<IpAddr>().ok());
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!(":{b:02x}")).collect::<String>();
        TALK.iter()
            .filter_map(|talk| match addr? {
                IpAddr::V4(a) => Some(format!("0+{mac}{}:08:00{}:{talk}{}{}", skip(6), skip(9), skip(6), hex(&a.octets()))),
                // Addresses of the cable to the next neighbour (fe80::) hear only the network itself.
                IpAddr::V6(a) if a.segments()[0] & 0xffc0 == 0xfe80 => None,
                IpAddr::V6(a) => Some(format!("0+{mac}{}:86:dd{}:{talk}{}{}", skip(6), skip(6), skip(17), hex(&a.octets()))),
            })
            .collect::<Vec<_>>()
    });
    std::iter::once(key).chain(ip).take(PATTERNS).collect()
}

/// The adapter and the bridges between it and the processor.
fn way(iface: &str) -> Vec<PathBuf> {
    let Ok(dev) = fs::canonicalize(Path::new("/sys/class/net").join(iface).join("device")) else { return Vec::new() };
    let pci = |p: &Path| p.join("subsystem").canonicalize().is_ok_and(|s| s.ends_with("bus/pci"));
    let bridges: Vec<PathBuf> = dev.ancestors().skip(1).filter(|p| pci(p)).map(PathBuf::from).collect();
    std::iter::once(dev).chain(bridges).collect()
}

fn ways() -> Vec<PathBuf> {
    radios(Path::new(NET)).iter().flat_map(|(iface, _)| way(iface)).collect()
}

/// How often the adapters have called, counted by the kernel.
pub fn calls() -> u64 {
    ways().iter().filter_map(|p| fs::read_to_string(p.join("power/wakeup_count")).ok()?.trim().parse::<u64>().ok()).sum()
}

/// The last sleep was ended by an adapter; `before` is what [`calls`] said on the way to it.
/// Where the adapter has a line of its own to call by, the kernel names the line and counts nothing.
pub fn called(before: u64) -> bool {
    let line = || {
        let irq = fs::read_to_string("/sys/power/pm_wakeup_irq").ok()?;
        fs::read_to_string(format!("/sys/kernel/irq/{}/actions", irq.trim())).ok()
    };
    calls() != before || line().is_some_and(|l| is_line_of(&l, &ways()))
}

/// `actions`: who listens to the line, such as `0000:00:00.0:wakeup`.
fn is_line_of(actions: &str, ways: &[PathBuf]) -> bool {
    let names = || ways.iter().filter_map(|p| p.file_name()?.to_str());
    actions.trim().split(',').any(|a| names().any(|n| a == n || a.strip_suffix(":wakeup") == Some(n)))
}

/// Right before the sleep, since the addresses change: connected adapters stay so and wake the
/// device. `false`: none does.
pub fn arm() -> bool {
    let mut armed = false;
    for (iface, phy) in adapters() {
        let sys = Path::new("/sys/class/net").join(&iface);
        let up = fs::read_to_string(sys.join("operstate")).is_ok_and(|s| s.trim() == "up");
        let mac = fs::read_to_string(sys.join("address")).unwrap_or_default();
        let addresses = Command::new("ip").args(["-o", "addr", "show", "dev", &iface]).stderr(Stdio::null()).output();
        let list = patterns(&mac, &addresses.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default());
        if !up || list.len() < 2 {
            let _ = iw(&words(&["phy", &phy, "wowlan", "disable"]));
            continue;
        }
        let mut args = words(&["phy", &phy, "wowlan", "enable", "disconnect", "patterns"]);
        args.extend(list);
        if iw(&args).is_some() {
            // The bridges pass its call on only when they are told to.
            for bridge in way(&iface).iter().skip(1) {
                let_pass(&bridge.join("power/wakeup"));
            }
            armed = true;
        }
    }
    armed
}

/// The bridges told to pass a call on, to be told otherwise again: the line of an adapter that is
/// off may call without end.
static PASSING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn let_pass(switch: &Path) {
    if fs::read_to_string(switch).is_ok_and(|s| s.trim() == "disabled") && fs::write(switch, "enabled").is_ok() {
        PASSING.lock().unwrap_or_else(|e| e.into_inner()).push(switch.into());
    }
}

fn stop_passing() {
    for switch in PASSING.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        let _ = fs::write(switch, "disabled");
    }
}

/// The adapters sleep like everything else again.
pub fn disarm() {
    stop_passing();
    for (_, phy) in adapters() {
        let _ = iw(&words(&["phy", &phy, "wowlan", "disable"]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shared_network_does_not_wake_the_device() {
        let d = tempfile::tempdir().unwrap();
        for (name, phy) in [("wlan0", Some("phy0\n")), (crate::wireless::HOTSPOT_IFACE, Some("phy0\n")), ("eth0", None)] {
            let at = d.path().join(name).join("phy80211");
            fs::create_dir_all(if phy.is_some() { at.clone() } else { d.path().join(name) }).unwrap();
            if let Some(phy) = phy {
                fs::write(at.join("name"), phy).unwrap();
            }
        }
        assert_eq!(radios(d.path()), [("wlan0".to_string(), "phy0".to_string())]);
    }

    #[test]
    fn only_what_is_for_this_device_wakes_it() {
        let ip = "5: wlan0    inet 192.168.1.128/24 brd 192.168.1.255 scope global wlan0\\       valid_lft forever\n\
                  5: wlan0    inet6 2001:db8::1/64 scope global dynamic \\       valid_lft 1sec\n\
                  5: wlan0    inet6 fe80::1/64 scope link \\       valid_lft forever\n";
        let p = patterns("02:11:22:33:44:55\n", ip);
        assert_eq!(p.len(), 5, "{p:?}");
        assert_eq!(p[0], "0+02:11:22:33:44:55:-:-:-:-:-:-:88:8e");
        let bytes = |s: &str| s[2..].split(':').map(str::to_string).collect::<Vec<_>>();
        let v4 = bytes(&p[1]);
        // Ethernet header 14, the destination in an IPv4 header at 16, in an IPv6 one at 24.
        assert_eq!((v4.len(), v4[12..14].join(""), v4[23].as_str(), v4[30..].join(":")), (34, "0800".into(), "06", "c0:a8:01:80".into()));
        assert_eq!(bytes(&p[2])[23], "11");
        let v6 = bytes(&p[3]);
        assert_eq!((v6.len(), v6[12..14].join(""), v6[20].as_str(), v6[38].as_str(), v6[53].as_str()), (54, "86dd".into(), "06", "20", "01"));
    }

    #[test]
    fn the_line_of_the_adapter_is_told_from_others() {
        let ways = [PathBuf::from("/sys/devices/pci0000:00/0000:00:00.0/0000:01:00.0"), PathBuf::from("/sys/devices/pci0000:00/0000:00:00.0")];
        assert!(is_line_of("0000:00:00.0:wakeup\n", &ways));
        assert!(!is_line_of("0001:00:00.0:wakeup\n", &ways));
        assert!(!is_line_of("pm8xxx_rtc_alarm\n", &ways) && !is_line_of("\n", &ways));
    }

    #[test]
    fn only_what_was_turned_on_here_is_turned_off() {
        let d = tempfile::tempdir().unwrap();
        let (off, on) = (d.path().join("off"), d.path().join("on"));
        fs::write(&off, "disabled\n").unwrap();
        fs::write(&on, "enabled\n").unwrap();
        [&off, &off, &on].into_iter().for_each(|s| let_pass(s));
        assert_eq!(fs::read_to_string(&off).unwrap(), "enabled");
        stop_passing();
        assert_eq!((fs::read_to_string(&off).unwrap().as_str(), fs::read_to_string(&on).unwrap().trim()), ("disabled", "enabled"));
    }

    #[test]
    fn only_wireless_losses_count() {
        let d = tempfile::tempdir().unwrap();
        for (name, radio, n) in [("eth0", false, "7\n"), ("wlan0", true, "2\n"), ("wlan1", true, "1\n")] {
            fs::create_dir(d.path().join(name)).unwrap();
            fs::write(d.path().join(name).join("carrier_down_count"), n).unwrap();
            radio.then(|| fs::create_dir(d.path().join(name).join("phy80211")).unwrap());
        }
        assert_eq!(losses_in(d.path()), 3);
    }

    #[test]
    fn without_an_address_nothing_is_addressed_to_it() {
        assert_eq!(patterns("02:11:22:33:44:55", "").len(), 1);
    }
}
