//! FavorOS Widgets: cards with what the computer really knows (`favor-widgets`): the time, today's
//! events of Calendar, the load and memory, batteries, the latest notes. Nothing here is made up: a
//! card without data says so or is not shown. Weather is not here: nothing in the system has a
//! weather source.

pub mod cards;

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Which cards are shown. The file of the first versions (`<favor_root>/widgets.toml`) is read when
/// the new one is missing; its weather and lock screen entries are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WidgetsConfig {
    pub show_clock: bool,
    pub show_agenda: bool,
    pub show_system_pulse: bool,
    pub show_batteries: bool,
    pub show_notes: bool,
    /// The cards stand on the desktop (`favor-widgets --desktop` runs at sign-in).
    pub on_desktop: bool,
}

impl Default for WidgetsConfig {
    fn default() -> Self {
        Self { show_clock: true, show_agenda: true, show_system_pulse: true, show_batteries: true, show_notes: true, on_desktop: false }
    }
}

impl WidgetsConfig {
    pub fn default_path() -> PathBuf {
        favor_config::user_data_dir().join("favor-widgets").join("widgets.toml")
    }

    pub fn legacy_path(favor_root: &Path) -> PathBuf {
        favor_root.join("widgets.toml")
    }

    pub fn load(path: &Path, legacy: Option<&Path>) -> Self {
        let raw = fs::read_to_string(path).ok().or_else(|| legacy.and_then(|l| fs::read_to_string(l).ok()));
        // Older files had the cards as `show_batteries` etc.; unknown keys are ignored.
        raw.and_then(|r| toml::from_str(&r).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        favor_calendar::write_private_atomic(path, text.as_bytes())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceBattery {
    pub name: String,
    /// Of this computer, or a connected device (mouse, headset, phone).
    pub own: bool,
    pub percent: u8,
    pub charging: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SystemPulse {
    pub mem_used_gb: f32,
    pub mem_total_gb: f32,
    pub mem_pct: u8,
}

/// Batteries from `/sys/class/power_supply` (or a test folder). A battery that reports no charge
/// is left out rather than shown as full.
pub fn collect_batteries(dir: &Path) -> Vec<DeviceBattery> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else { return out };
    for entry in rd.flatten() {
        let p = entry.path();
        let read = |f: &str| fs::read_to_string(p.join(f)).ok().map(|s| s.trim().to_string());
        if read("type").as_deref() != Some("Battery") {
            continue;
        }
        let Some(percent) = read("capacity").and_then(|c| c.parse::<u8>().ok()) else { continue };
        let status = read("status").unwrap_or_default();
        let name = read("model_name").filter(|s| !s.is_empty()).unwrap_or_else(|| entry.file_name().to_string_lossy().into_owned());
        out.push(DeviceBattery { name, own: read("scope").as_deref() != Some("Device"), percent: percent.min(100), charging: status.eq_ignore_ascii_case("Charging") });
    }
    out.sort_by(|a, b| b.own.cmp(&a.own).then_with(|| a.name.cmp(&b.name)));
    out
}

/// `/proc/meminfo` text to numbers.
pub fn parse_system_pulse(meminfo: &str) -> SystemPulse {
    let kb = |key: &str| {
        meminfo
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|r| r.split_whitespace().next())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let (total, avail) = (kb("MemTotal:"), kb("MemAvailable:"));
    let used = total.saturating_sub(avail);
    SystemPulse {
        mem_used_gb: used as f32 / 1_048_576.0,
        mem_total_gb: total as f32 / 1_048_576.0,
        mem_pct: (used.saturating_mul(100)).checked_div(total).unwrap_or(0).min(100) as u8,
    }
}

pub fn collect_system_pulse() -> SystemPulse {
    parse_system_pulse(&fs::read_to_string("/proc/meminfo").unwrap_or_default())
}


// ---------------------------------------------------------------- processor use and temperature

/// Busy and total ticks of the whole processor from the first line of `/proc/stat`.
pub fn parse_cpu_times(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().next()?;
    let rest = line.strip_prefix("cpu")?.trim_start();
    let v: Vec<u64> = rest.split_whitespace().map(|x| x.parse().ok()).collect::<Option<_>>()?;
    if v.len() < 4 {
        return None;
    }
    let total: u64 = v.iter().take(8).sum();
    let idle = v[3] + v.get(4).copied().unwrap_or(0);
    Some((total.saturating_sub(idle), total))
}

/// Per cent of use between two samples; `None` when no time has passed.
pub fn cpu_percent(before: (u64, u64), after: (u64, u64)) -> Option<u8> {
    let total = after.1.checked_sub(before.1).filter(|t| *t > 0)?;
    let busy = after.0.saturating_sub(before.0).min(total);
    Some((busy * 100 / total) as u8)
}

/// Processor temperature in degrees from a sensor the kernel names as a processor's, or `None`.
pub fn cpu_temperature(sys: &Path) -> Option<f32> {
    let read = |p: &Path| fs::read_to_string(p).ok().map(|s| s.trim().to_string());
    let milli = |p: PathBuf| read(&p)?.parse::<i64>().ok().filter(|m| (1_000..150_000).contains(m)).map(|m| m as f32 / 1000.0);
    let mut hw: Vec<_> = fs::read_dir(sys.join("class/hwmon")).ok()?.flatten().map(|e| e.path()).collect();
    hw.sort();
    for dir in &hw {
        let name = read(&dir.join("name")).unwrap_or_default();
        if !["coretemp", "k10temp", "zenpower", "cpu_thermal", "cpu-thermal", "soc_thermal"].contains(&name.as_str()) {
            continue;
        }
        // The package or die value ("Tctl", "Package id 0") first, else the hottest core.
        let mut best: Option<f32> = None;
        for n in 1..=16 {
            let label = read(&dir.join(format!("temp{n}_label"))).unwrap_or_default();
            if let Some(t) = milli(dir.join(format!("temp{n}_input"))) {
                if label.starts_with("Tctl") || label.starts_with("Package") || label.starts_with("Tdie") {
                    return Some(t);
                }
                best = Some(best.map_or(t, |b| b.max(t)));
            }
        }
        if best.is_some() {
            return best;
        }
    }
    let mut zones: Vec<_> = fs::read_dir(sys.join("class/thermal")).ok()?.flatten().map(|e| e.path()).collect();
    zones.sort();
    for z in zones {
        let kind = read(&z.join("type")).unwrap_or_default();
        if kind.contains("x86_pkg_temp") || kind.contains("cpu") {
            if let Some(t) = milli(z.join("temp")) {
                return Some(t);
            }
        }
    }
    None
}

// ---------------------------------------------------------------- places on the desktop

/// Where each card stands on each screen; written only by the desktop part.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Places {
    /// `"<screen>/<card>"` to `[x, y]` in logical pixels.
    #[serde(default)]
    pub at: std::collections::BTreeMap<String, [i32; 2]>,
}

impl Places {
    pub fn default_path() -> PathBuf {
        favor_config::user_data_dir().join("favor-widgets").join("places.toml")
    }
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        favor_calendar::write_private_atomic(path, toml::to_string_pretty(self).map_err(std::io::Error::other)?.as_bytes())
    }
    pub fn get(&self, screen: &str, card: &str) -> Option<[i32; 2]> {
        self.at.get(&format!("{screen}/{card}")).copied()
    }
    pub fn set(&mut self, screen: &str, card: &str, at: [i32; 2]) {
        self.at.insert(format!("{screen}/{card}"), at);
    }
}

/// Keeps a card on the screen (at least a third of it, and its top edge, stays visible).
pub fn clamp_place(at: [i32; 2], card: [i32; 2], screen: [i32; 2]) -> [i32; 2] {
    let min_x = -(card[0] * 2 / 3);
    let max_x = (screen[0] - card[0] / 3).max(min_x);
    [at[0].clamp(min_x, max_x), at[1].clamp(0, (screen[1] - 40).max(0))]
}

// ---------------------------------------------------------------- the desktop part

pub const AUTOSTART_FILE: &str = "favor-widgets-desktop.desktop";

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

pub fn lock_path() -> PathBuf {
    runtime_dir().join("favor-widgets-desktop.lock")
}

/// Takes the lock that says "the desktop part runs" and writes our process number in it.
pub fn take_desktop_lock() -> Option<fs::File> {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    let mut f = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(lock_path()).ok()?;
    // SAFETY: flock on a descriptor we own.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return None;
    }
    f.set_len(0).ok()?;
    f.write_all(std::process::id().to_string().as_bytes()).ok()?;
    Some(f)
}

/// The desktop part's process, when it runs: the number in the lock file counts only for a
/// process that really is `favor-widgets --desktop`.
pub fn running_desktop_pid() -> Option<i32> {
    let pid: i32 = fs::read_to_string(lock_path()).ok()?.trim().parse().ok()?;
    let cmd = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args: Vec<&[u8]> = cmd.split(|b| *b == 0).collect();
    let ours = args.first().is_some_and(|a| a.ends_with(b"favor-widgets")) && args.iter().any(|a| *a == b"--desktop");
    ours.then_some(pid)
}

pub fn stop_desktop() {
    if let Some(pid) = running_desktop_pid() {
        // SAFETY: a plain SIGTERM to our own program.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}

pub fn autostart_path() -> PathBuf {
    favor_config::user_home().join(".config").join("autostart").join(AUTOSTART_FILE)
}

pub const AUTOSTART_TEXT: &str = "[Desktop Entry]\nType=Application\nName=Desktop widgets\nExec=favor-widgets --desktop\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n";

/// Puts the autostart entry in place, or removes it.
pub fn set_autostart(on: bool) -> std::io::Result<()> {
    let p = autostart_path();
    if on {
        favor_calendar::write_private_atomic(&p, AUTOSTART_TEXT.as_bytes())
    } else {
        match fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

/// Starts the desktop part (it stops by itself when another one runs).
pub fn start_desktop() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    std::process::Command::new(exe)
        .arg("--desktop")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_reads_the_old_file_and_ignores_weather() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("widgets.toml");
        fs::write(&old, "show_weather = true\nweather_city = \"Kyiv\"\nweather_temp_c = 14\nshow_batteries = false\nshow_on_lockscreen = true\n").unwrap();
        let new = dir.path().join("data/widgets.toml");
        let c = WidgetsConfig::load(&new, Some(&old));
        assert!(!c.show_batteries && c.show_agenda);
        c.save(&new).unwrap();
        assert_eq!(WidgetsConfig::load(&new, Some(&old)), c);
        fs::write(&new, "= broken").unwrap();
        assert_eq!(WidgetsConfig::load(&new, None), WidgetsConfig::default());
    }

    #[test]
    fn batteries_are_real_or_absent() {
        let dir = tempfile::tempdir().unwrap();
        let mk = |name: &str, files: &[(&str, &str)]| {
            let p = dir.path().join(name);
            fs::create_dir_all(&p).unwrap();
            for (f, c) in files {
                fs::write(p.join(f), c).unwrap();
            }
        };
        mk("BAT0", &[("type", "Battery\n"), ("capacity", "82\n"), ("status", "Charging\n"), ("model_name", "Main\n")]);
        mk("hid-1", &[("type", "Battery\n"), ("capacity", "40\n"), ("scope", "Device\n"), ("model_name", "Mouse\n")]);
        mk("BAT1", &[("type", "Battery\n")]);
        mk("AC", &[("type", "Mains\n"), ("online", "1\n")]);
        let b = collect_batteries(dir.path());
        assert_eq!(b.len(), 2, "no charge reported, no card; the mains is not a battery");
        assert!(b[0].own && b[0].charging && b[0].percent == 82);
        assert!(!b[1].own && b[1].name == "Mouse");
        assert!(collect_batteries(&dir.path().join("none")).is_empty());
    }

    #[test]
    fn pulse_parses_and_survives_garbage() {
        let p = parse_system_pulse("MemTotal:       16777216 kB\nMemAvailable:    8388608 kB\n");
        assert_eq!(p.mem_pct, 50);
        assert_eq!(parse_system_pulse("nonsense").mem_pct, 0);
    }

    #[test]
    fn processor_use_from_two_samples() {
        let a = parse_cpu_times("cpu  100 0 100 700 100 0 0 0 0 0\ncpu0 1 1 1 1").unwrap();
        let b = parse_cpu_times("cpu  200 0 200 750 100 0 0 0 0 0").unwrap();
        assert_eq!(cpu_percent(a, b), Some(80));
        assert_eq!(cpu_percent(a, a), None, "no time passed");
        assert_eq!(parse_cpu_times("garbage"), None);
        assert_eq!(parse_cpu_times("cpu  1 2"), None);
    }

    #[test]
    fn temperature_only_from_a_processor_sensor() {
        let dir = tempfile::tempdir().unwrap();
        let hw = dir.path().join("class/hwmon");
        let mk = |n: &str, files: &[(&str, &str)]| {
            fs::create_dir_all(hw.join(n)).unwrap();
            for (f, c) in files {
                fs::write(hw.join(n).join(f), c).unwrap();
            }
        };
        assert_eq!(cpu_temperature(dir.path()), None, "no sensors: nothing shown");
        mk("hwmon0", &[("name", "nvme"), ("temp1_input", "41000")]);
        assert_eq!(cpu_temperature(dir.path()), None, "a disk is not the processor");
        mk("hwmon1", &[("name", "k10temp"), ("temp1_label", "Tctl"), ("temp1_input", "54250")]);
        assert_eq!(cpu_temperature(dir.path()), Some(54.25));
        mk("hwmon1", &[("temp1_input", "0")]);
        assert_eq!(cpu_temperature(dir.path()), None, "a zero reading is not a reading");
    }

    #[test]
    fn places() {
        let mut p = Places::default();
        p.set("DP-1", "clock", [10, 20]);
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("p.toml");
        p.save(&f).unwrap();
        assert_eq!(Places::load(&f).get("DP-1", "clock"), Some([10, 20]));
        assert_eq!(Places::load(&f).get("HDMI-1", "clock"), None);
        assert_eq!(clamp_place([5000, -5], [300, 100], [1920, 1080]), [1820, 0]);
        assert_eq!(clamp_place([-900, 5000], [300, 100], [1920, 1080]), [-200, 1040]);
    }
}
