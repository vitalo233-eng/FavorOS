//! Wi-Fi of the system: every adapter is started when it appears, with the country it works in.
//! An adapter may come long after the start: its firmware loads late, it is plugged in, its driver
//! starts again. Wired ones that are plugged in later are started here too.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use std::{fs, thread};

use favor_config::Settings;
use favor_sys::{netconfig, updater::Sha256, wifi_country, wireless::HOTSPOT_IFACE};

const CONF: &str = "/var/lib/favoros/wpa_supplicant.conf";
const WPA: &str = "/usr/sbin/wpa_supplicant";
const NET: &str = "/sys/class/net";

/// The network has told the time zone since the start.
pub static ZONE_FOUND: AtomicBool = AtomicBool::new(false);
/// Set once the firewall stands and the network of the system was started.
static READY: AtomicBool = AtomicBool::new(false);
/// Adapters already started: name → number the kernel gave it (a new one after every return).
static STARTED: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
/// Adapters that did not start yet.
static LATER: Mutex<Later> = Mutex::new(Later(BTreeMap::new()));
/// The same as `STARTED` for wired ones.
static WIRED: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// Counts the times a country was set: a check of an earlier one gives up.
static SETTING: AtomicU32 = AtomicU32::new(0);

/// To the console and to the log of the kernel, which is kept with the start it belongs to. In
/// English: `dmesg` shows other letters as codes.
fn note(text: &str) {
    println!("[favor-init] {text}");
    if let Ok(mut k) = fs::OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = std::io::Write::write_all(&mut k, format!("<6>favor-init: {text}\n").as_bytes());
    }
}

/// Before anyone chose or found the zone, the settings only repeat the default one.
fn zone_is_known(s: &Settings, installed: &str, found: bool) -> bool {
    let chosen = installed.lines().any(|l| {
        l.split_once('=').is_some_and(|(k, v)| k.trim() == "timezone" && !v.trim().trim_matches('"').is_empty())
    });
    found || chosen || !s.locale.auto_timezone || s.locale.timezone != favor_config::Locale::default().timezone
}

fn country(s: &Settings, root: &Path) -> Option<String> {
    let installed = fs::read_to_string(root.join("system/favor-install.toml")).unwrap_or_default();
    let zone = if zone_is_known(s, &installed, ZONE_FOUND.load(Ordering::Relaxed)) { s.locale.timezone.as_str() } else { "" };
    wifi_country::wanted(&s.network.wifi_country, zone)
}

pub fn is_adapter(sys: &Path) -> bool {
    sys.join("wireless").is_dir() || sys.join("phy80211").exists()
}

/// Network adapters with their numbers, those `fits` takes; never the one this computer shares with.
fn adapters(net: &Path, fits: impl Fn(&Path) -> bool) -> BTreeMap<String, String> {
    fs::read_dir(net)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| fits(&e.path()) && e.file_name() != *HOTSPOT_IFACE)
        .map(|e| {
            let index = fs::read_to_string(e.path().join("ifindex")).unwrap_or_default();
            (e.file_name().to_string_lossy().into_owned(), index.trim().to_string())
        })
        .collect()
}

/// Wired, or anything else without a radio. Once the system runs, only real devices count: a VPN
/// or a container makes adapters of its own and looks after them itself; so does this device when
/// it is the adapter of a computer it is plugged into.
fn is_wired(sys: &Path, starting: bool) -> bool {
    let real = || fs::canonicalize(sys.join("device")).is_ok_and(|d| !d.to_string_lossy().contains("/gadget"));
    !is_adapter(sys) && !sys.ends_with("lo") && (starting || real())
}

/// The adapters of `now` that were not started yet; what is gone is forgotten.
fn arrived(started: &mut BTreeMap<String, String>, now: BTreeMap<String, String>) -> Vec<String> {
    let new = now.iter().filter(|(n, i)| started.get(*n) != Some(*i)).map(|(n, _)| n.clone()).collect();
    *started = now;
    new
}

/// Adapters that did not start, as when their firmware is not ready: how often it was tried and
/// when it is time again.
struct Later(BTreeMap<String, (u32, Instant)>);

impl Later {
    /// The pause grows from two seconds to a minute.
    fn failed(&mut self, iface: &str, now: Instant) {
        let tries = self.0.get(iface).map_or(1, |t| t.0 + 1);
        let pause = Duration::from_secs(1 << tries.min(6)).min(Duration::from_secs(60));
        self.0.insert(iface.to_string(), (tries, now + pause));
    }

    /// Those whose time has come; what is gone is forgotten.
    fn due(&mut self, there: &BTreeMap<String, String>, now: Instant) -> Vec<String> {
        self.0.retain(|n, _| there.contains_key(n));
        self.0.iter().filter(|(_, t)| t.1 <= now).map(|(n, _)| n.clone()).collect()
    }
}

/// Programs talk to `wpa_supplicant` of this adapter here; it is made once the adapter works.
fn socket(iface: &str) -> std::path::PathBuf {
    Path::new("/run/wpa_supplicant").join(iface)
}

/// `wpa_supplicant` left from an adapter of the same name that went away.
fn end_supplicant(iface: &str) {
    let mut found = false;
    for e in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
        let Ok(cmd) = fs::read(e.path().join("cmdline")) else { continue };
        let args: Vec<&[u8]> = cmd.split(|b| *b == 0).collect();
        if args[0].ends_with(b"wpa_supplicant") && args.windows(2).any(|w| w[0] == b"-i" && w[1] == iface.as_bytes()) {
            // SAFETY: kill(2) on a process id read from /proc.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            found = true;
        }
    }
    if found {
        thread::sleep(Duration::from_millis(300));
    }
    let _ = fs::remove_file(socket(iface));
}

/// Qualcomm firmware that was given no address makes up a new one at every load, and the router
/// sees a new device each time. Such an adapter gets one of its own that stays with this system.
fn steady_address(now: &str, machine_id: &str) -> Option<String> {
    if !now.trim().starts_with("00:03:7f:") || machine_id.trim().is_empty() {
        return None;
    }
    let mut sum = Sha256::new();
    sum.update(format!("favoros wi-fi {}", machine_id.trim()).as_bytes());
    let h = sum.finalize_hex();
    let first = u8::from_str_radix(&h[..2], 16).unwrap_or(0) & 0xfc | 2;
    // Set by the system, for one device: second bit on, first bit off.
    Some(format!("{first:02x}:{}:{}:{}:{}:{}", &h[2..4], &h[4..6], &h[6..8], &h[8..10], &h[10..12]))
}

/// `false`: the adapter does not work yet.
fn start(iface: &str) -> bool {
    let quiet = |c: &mut Command| c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    let read = |p: &Path| fs::read_to_string(p).unwrap_or_default();
    let now = read(&Path::new(NET).join(iface).join("address"));
    if let Some(own) = steady_address(&now, &read(Path::new("/etc/machine-id"))) {
        let _ = quiet(Command::new("/bin/ip").args(["link", "set", iface, "down"]));
        let _ = quiet(Command::new("/bin/ip").args(["link", "set", iface, "address", &own]));
    }
    let _ = quiet(Command::new("/bin/ip").args(["link", "set", iface, "up"]));
    note(&format!("Wi-Fi: {iface} found"));
    if !Path::new(CONF).is_file() || !Path::new(WPA).is_file() {
        note(&format!("Wi-Fi: {iface}: no saved networks"));
        return true;
    }
    end_supplicant(iface);
    let out = Command::new(WPA).args(["-B", "-i", iface, "-c", CONF]).stdin(Stdio::null()).output();
    if !out.as_ref().is_ok_and(|o| o.status.success()) {
        let said = out.map_or_else(|e| e.to_string(), |o| String::from_utf8_lossy(&o.stdout).into_owned());
        note(&format!("Wi-Fi: {iface} is not ready yet: {}", said.trim().replace('\n', "; ")));
        return false;
    }
    netconfig::start_dhcp(iface);
    note(&format!("Wi-Fi: {iface} joins the saved networks"));
    true
}

/// Sets the country and sees to it that 5 GHz still works with it: some firmware refuses every
/// search there, and the careful setting of the world is better than half of the networks missing.
fn set_country(c: &str) {
    wifi_country::note_refused(None);
    wifi_country::set(c);
    let mine = SETTING.fetch_add(1, Ordering::AcqRel) + 1;
    let c = c.to_string();
    thread::spawn(move || {
        let current = || SETTING.load(Ordering::Acquire) == mine;
        // The adapters are being started meanwhile.
        thread::sleep(Duration::from_secs(8));
        for i in adapters(Path::new(NET), is_adapter).into_keys() {
            if !current() || !wifi_country::refuses_5ghz(&i) || !current() {
                continue;
            }
            wifi_country::set_world();
            thread::sleep(Duration::from_secs(3));
            // Not the country's fault: it stays.
            if wifi_country::refuses_5ghz(&i) {
                if current() {
                    wifi_country::set(&c);
                }
                continue;
            }
            wifi_country::note_refused(Some(&c));
            note(&format!("Wi-Fi: {i} refuses to search 5 GHz with the rules of {c}, the common rules stay"));
            return;
        }
    });
}

/// Starts the adapters that are there and not started yet. `country` goes first: the search for
/// networks depends on it.
fn start_arrived(country: Option<&str>) {
    // Held to the end: the start of the system and the watch must not both start one adapter.
    let mut started = STARTED.lock().unwrap_or_else(|e| e.into_inner());
    let mut later = LATER.lock().unwrap_or_else(|e| e.into_inner());
    let there = adapters(Path::new(NET), is_adapter);
    let mut new = arrived(&mut started, there.clone());
    new.iter().for_each(|i| drop(later.0.remove(i)));
    for i in later.due(&there, Instant::now()) {
        // Started from Settings meanwhile: that one stays.
        if socket(&i).exists() {
            later.0.remove(&i);
        } else {
            new.push(i);
        }
    }
    if new.is_empty() {
        return;
    }
    if let Some(c) = country {
        set_country(c);
    }
    for i in &new {
        if start(i) {
            later.0.remove(i);
        } else {
            later.failed(i, Instant::now());
        }
    }
}

/// Starts the wired adapters that are there and not started yet.
pub fn start_wired(starting: bool) {
    let mut started = WIRED.lock().unwrap_or_else(|e| e.into_inner());
    let now = adapters(Path::new(NET), |a| is_wired(a, starting));
    arrived(&mut started, now).iter().for_each(|i| crate::start_wired_adapter(i));
}

/// The rules of radio in each country come with the image. On devices with firmware of their own
/// the folder of that firmware lies over the one of the image: the rules are put into it.
fn uncover_rules() {
    const FW: &str = "/lib/firmware";
    let files = ["regulatory.db", "regulatory.db.p7s"];
    let below = "/run/favor-image-root";
    // A bind of `/` alone shows what lies under the other mounts.
    if fs::create_dir_all(below).is_err() || !crate::mount_fs("/", below, "", libc::MS_BIND, None) {
        return;
    }
    copy_newer_rules(&Path::new(below).join("lib/firmware"), Path::new(FW), &files);
    let _ = Command::new("/bin/umount").arg(below).status();
    let _ = fs::remove_dir(below);
}

fn copy_newer_rules(from: &Path, to: &Path, files: &[&str]) {
    for f in files {
        if let Ok(new) = fs::read(from.join(f)) {
            if fs::read(to.join(f)).ok().as_ref() != Some(&new) {
                let _ = fs::write(to.join(f), new);
            }
        }
    }
}

/// At the start of the system.
pub fn bring_up(root: &Path) {
    uncover_rules();
    wifi_country::load_rules();
    start_arrived(country(&Settings::load(root), root).as_deref());
    READY.store(true, Ordering::Release);
}

/// Follows the settings and the adapters; `tick` is called every second.
#[derive(Default)]
pub struct Watch {
    seen: Option<(String, String, bool, bool)>,
    country: Option<String>,
}

impl Watch {
    pub fn tick(&mut self, s: &Settings, root: &Path) {
        if !READY.load(Ordering::Acquire) {
            return;
        }
        let now = (
            s.network.wifi_country.clone(),
            s.locale.timezone.clone(),
            s.locale.auto_timezone,
            ZONE_FOUND.load(Ordering::Relaxed),
        );
        if self.seen.as_ref() != Some(&now) {
            self.seen = Some(now);
            let c = country(s, root);
            if c.is_some() && c != self.country {
                let c = c.as_deref().unwrap_or_default();
                note(&format!("Wi-Fi: country {c}"));
                set_country(c);
            }
            self.country = c;
        }
        start_arrived(self.country.as_deref());
        start_wired(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(v: &[(&str, &str)]) -> BTreeMap<String, String> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn an_adapter_is_started_once_each_time_it_comes() {
        let mut started = map(&[]);
        assert!(arrived(&mut started, map(&[])).is_empty());
        assert_eq!(arrived(&mut started, map(&[("wlan0", "4")])), ["wlan0"], "late firmware");
        assert!(arrived(&mut started, map(&[("wlan0", "4")])).is_empty());
        assert_eq!(arrived(&mut started, map(&[("wlan0", "7")])), ["wlan0"], "the driver started again");
        assert_eq!(arrived(&mut started, map(&[("wlan0", "7"), ("wlan1", "9")])), ["wlan1"]);
        assert!(arrived(&mut started, map(&[("wlan0", "7")])).is_empty());
        assert_eq!(arrived(&mut started, map(&[("wlan0", "7"), ("wlan1", "9")])), ["wlan1"]);
    }

    #[test]
    fn an_adapter_that_is_not_ready_is_tried_again() {
        let (mut later, t) = (Later(BTreeMap::new()), Instant::now());
        let at = |s| t + Duration::from_secs(s);
        let there = map(&[("wlan0", "4")]);
        assert!(later.due(&there, t).is_empty());
        later.failed("wlan0", t);
        assert!(later.due(&there, at(1)).is_empty());
        assert_eq!(later.due(&there, at(2)), ["wlan0"]);
        later.failed("wlan0", at(2));
        assert!(later.due(&there, at(5)).is_empty(), "the pause grows");
        assert_eq!(later.due(&there, at(6)), ["wlan0"]);
        (0..50).for_each(|_| later.failed("wlan0", at(6)));
        assert_eq!(later.due(&there, at(66)), ["wlan0"], "never more than a minute");
        assert!(later.due(&map(&[]), at(66)).is_empty());
        assert!(later.0.is_empty(), "gone and forgotten");
    }

    #[test]
    fn wired_adapters_are_told_from_radios_and_made_up_ones() {
        let d = tempfile::tempdir().unwrap();
        for (name, parts) in [("lo", ""), ("eth0", "device"), ("wlan0", "device wireless"), ("tun0", ""), (HOTSPOT_IFACE, "device wireless")] {
            fs::create_dir(d.path().join(name)).unwrap();
            fs::write(d.path().join(name).join("ifindex"), "3\n").unwrap();
            parts.split_whitespace().for_each(|p| fs::create_dir(d.path().join(name).join(p)).unwrap());
        }
        let (own, side) = (d.path().join("usb0"), d.path().join("lo/gadget.0"));
        fs::create_dir_all(&side).unwrap();
        fs::create_dir(&own).unwrap();
        std::os::unix::fs::symlink(&side, own.join("device")).unwrap();
        assert_eq!(adapters(d.path(), |a| is_wired(a, false)), map(&[("eth0", "3")]));
        fs::remove_dir_all(&own).unwrap();
        assert_eq!(adapters(d.path(), |a| is_wired(a, true)), map(&[("eth0", "3"), ("tun0", "3")]));
        assert_eq!(adapters(d.path(), is_adapter), map(&[("wlan0", "3")]));
    }

    #[test]
    fn the_rules_of_the_image_replace_older_ones() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::write(a.path().join("regulatory.db"), "new").unwrap();
        fs::write(b.path().join("regulatory.db"), "old").unwrap();
        fs::write(b.path().join("regulatory.db.p7s"), "own").unwrap();
        copy_newer_rules(a.path(), b.path(), &["regulatory.db", "regulatory.db.p7s"]);
        assert_eq!(fs::read_to_string(b.path().join("regulatory.db")).unwrap(), "new");
        assert_eq!(fs::read_to_string(b.path().join("regulatory.db.p7s")).unwrap(), "own", "not in the image: stays");
    }

    #[test]
    fn a_made_up_address_is_replaced_by_a_steady_one() {
        let a = steady_address("00:03:7f:12:34:56\n", "0123\n").unwrap();
        assert_eq!(steady_address("00:03:7f:65:43:21", "0123").as_ref(), Some(&a), "the same after every load");
        assert_ne!(steady_address("00:03:7f:12:34:56", "0124").as_ref(), Some(&a));
        assert_eq!(u8::from_str_radix(&a[..2], 16).unwrap() & 3, 2, "{a}");
        assert_eq!(a.len(), 17);
        assert_eq!(steady_address("28:cd:c4:12:34:56", "0123"), None, "an address of its own stays");
        assert_eq!(steady_address("00:03:7f:12:34:56", ""), None);
    }

    #[test]
    fn the_default_zone_is_not_where_the_person_is() {
        let mut s = Settings::default();
        assert!(!zone_is_known(&s, "", false));
        assert!(!zone_is_known(&s, "timezone = \"\"", false));
        assert!(zone_is_known(&s, "timezone = \"Europe/Kyiv\"", false), "chosen in the installer");
        assert!(zone_is_known(&s, "", true), "found by the network");
        s.locale.timezone = "Europe/Berlin".into();
        assert!(zone_is_known(&s, "", false));
        s = Settings::default();
        s.locale.auto_timezone = false;
        assert!(zone_is_known(&s, "", false), "chosen in Settings");
    }
}
