//! Wi-Fi without a desktop: the list of networks, joining one, the address, the clock.

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use favor_config::i18n::pick;
use favor_sys::wireless::{self, WifiNetwork};

const CONF: &str = "/run/rescue/wpa_supplicant.conf";

/// The folder is there only once a system of ours was looked at: not on a device that had Android.
fn keep(conf: &Path, name: &str, password: &str) -> std::io::Result<()> {
    if let Some(dir) = conf.parent() {
        fs::create_dir_all(dir)?;
    }
    favor_sys::private_file::write(conf, wireless::build_wpa_supplicant_conf(name, password).as_bytes())
}

#[derive(Default)]
pub struct Wifi {
    supplicant: Option<Child>,
    pub joined: Option<String>,
}

pub fn card() -> Option<String> {
    fs::read_dir("/sys/class/net").ok()?.flatten().find(|e| e.path().join("phy80211").exists()).map(|e| e.file_name().to_string_lossy().into_owned())
}

fn quiet(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// Programs here talk to each other by 127.0.0.1.
pub fn own_address() {
    quiet("busybox", &["ifconfig", "lo", "127.0.0.1", "up"]);
}

pub fn scan(joined: Option<&str>) -> Result<Vec<WifiNetwork>, String> {
    let card = card().ok_or_else(|| pick("Адаптер Wi-Fi не найден", "No Wi-Fi adapter was found", "Адаптер Wi-Fi не знайдено").to_string())?;
    quiet("busybox", &["ifconfig", &card, "up"]);
    let mut last = String::new();
    // The card says "busy" while it still looks around by itself.
    for _ in 0..6 {
        let out = Command::new("iw").args(["dev", &card, "scan"]).output().map_err(|e| format!("iw: {e}"))?;
        if out.status.success() {
            return Ok(wireless::parse_iw_scan(&String::from_utf8_lossy(&out.stdout), joined));
        }
        last = String::from_utf8_lossy(&out.stderr).trim().to_string();
        std::thread::sleep(Duration::from_millis(700));
    }
    Err(last)
}

impl Wifi {
    /// The password stays in a file of this start; the installed system gets it from there.
    pub fn join(&mut self, name: &str, password: &str) -> Result<(), String> {
        let card = card().ok_or_else(|| pick("Адаптер Wi-Fi не найден", "No Wi-Fi adapter was found", "Адаптер Wi-Fi не знайдено").to_string())?;
        self.leave();
        if !password.is_empty() && !wireless::valid_passphrase(password) {
            return Err(pick("В пароле должно быть от 8 до 63 знаков", "The password has 8 to 63 characters", "У паролі має бути від 8 до 63 знаків").into());
        }
        keep(Path::new(CONF), name, password).map_err(|e| format!("{CONF}: {e}"))?;
        let _ = fs::create_dir_all("/run/wpa_supplicant");
        let child = Command::new("wpa_supplicant").args(["-i", &card, "-c", CONF, "-D", "nl80211"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        self.supplicant = Some(child.map_err(|e| format!("wpa_supplicant: {e}"))?);
        let began = Instant::now();
        let state = |s: &str| fs::read_to_string(format!("/sys/class/net/{card}/{s}")).unwrap_or_default();
        // `operstate` gets "up" only after the password was accepted.
        while state("operstate").trim() != "up" {
            if began.elapsed() > Duration::from_secs(25) {
                self.leave();
                return Err(pick("Не удалось подключиться. Проверьте пароль", "Could not connect. Check the password", "Не вдалося підключитися. Перевірте пароль").into());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        if !quiet("busybox", &["udhcpc", "-i", &card, "-n", "-q", "-t", "8", "-T", "2", "-s", "/usr/libexec/favor-rescue-dhcp"]) {
            self.leave();
            return Err(pick("Сеть не выдала адрес", "The network gave no address", "Мережа не надала адреси").into());
        }
        self.joined = Some(name.to_string());
        Ok(())
    }

    pub fn leave(&mut self) {
        self.joined = None;
        if let Some(mut c) = self.supplicant.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// The network this recovery joined goes on in the installed system.
pub fn carry_to(root: &Path) {
    let to = root.join("wpa_supplicant.conf");
    if let (false, Ok(conf)) = (to.exists(), fs::read(CONF)) {
        let _ = favor_sys::private_file::write(&to, &conf);
    }
}

/// The addresses of this device, without the one of the USB cable last.
pub fn addresses() -> Vec<String> {
    let mut found = Vec::new();
    // SAFETY: the list of getifaddrs is walked once and freed.
    unsafe {
        let mut all: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut all) != 0 {
            return found;
        }
        let mut at = all;
        while let Some(a) = at.as_ref() {
            if !a.ifa_addr.is_null() && i32::from((*a.ifa_addr).sa_family) == libc::AF_INET {
                let ip = std::net::Ipv4Addr::from(u32::from_be((*a.ifa_addr.cast::<libc::sockaddr_in>()).sin_addr.s_addr));
                if !ip.is_loopback() {
                    found.push(ip.to_string());
                }
            }
            at = a.ifa_next;
        }
        libc::freeifaddrs(all);
    }
    found.sort_by_key(|a| a == crate::cable::ADDRESS);
    found
}

/// Certificates are not valid in 1970: the clock is put to the time of the build, then to the one
/// the update server tells. What is installed is proved by its signature, not by the clock.
pub fn set_clock(server: Option<&str>) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let built = fs::metadata("/etc/favor-release").and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    if now < built {
        put_clock(built);
    }
    if let Some(at) = server.and_then(told_time).filter(|t| *t > built) {
        put_clock(at);
    }
}

fn put_clock(secs: u64) {
    let t = libc::timespec { tv_sec: secs as _, tv_nsec: 0 };
    // SAFETY: a valid timespec.
    unsafe { libc::clock_settime(libc::CLOCK_REALTIME, &t) };
}

fn told_time(server: &str) -> Option<u64> {
    let url = server.replacen("https://", "http://", 1);
    let out = Command::new("curl").args(["-sI", "--connect-timeout", "5", "--max-time", "8", &url]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    parse_date(text.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("date")).map(|(_, v)| v))?.trim())
}

/// `Sat, 26 Dec 2026 00:12:34 GMT`
fn parse_date(s: &str) -> Option<u64> {
    let p: Vec<&str> = s.split_whitespace().collect();
    let [_, day, month, year, time, "GMT"] = p[..] else { return None };
    let m = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"].iter().position(|m| *m == month)? as i64 + 1;
    let (d, y) = (day.parse::<i64>().ok()?, year.parse::<i64>().ok()?);
    let t: Vec<i64> = time.split(':').filter_map(|v| v.parse().ok()).collect();
    let [h, min, s] = t[..] else { return None };
    // Days since 1970 of a date of the Gregorian calendar.
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let days = y * 365 + y / 4 - y / 100 + y / 400 + (m * 153 + 2) / 5 + d - 1 - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + min * 60 + s).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_network_is_kept_on_a_device_without_our_system() {
        let d = tempfile::tempdir().unwrap();
        let conf = d.path().join("rescue/wpa_supplicant.conf");
        keep(&conf, "home", "12345678").unwrap();
        keep(&conf, "work", "12345678").unwrap();
        assert!(fs::read_to_string(&conf).unwrap().contains("work"));
    }

    #[test]
    fn the_time_of_a_server_is_read() {
        assert_eq!(parse_date("Thu, 01 Jan 1970 00:00:10 GMT"), Some(10));
        assert_eq!(parse_date("Sat, 26 Dec 2026 00:12:34 GMT"), Some(1_798_243_954));
        assert_eq!(parse_date("Tue, 29 Feb 2028 12:00:00 GMT"), Some(1_835_438_400));
        for wrong in ["", "yesterday", "Sat, 26 Foo 2026 00:12:34 GMT", "Sat, 26 Dec 2026 00:12 GMT"] {
            assert_eq!(parse_date(wrong), None, "{wrong}");
        }
    }
}
