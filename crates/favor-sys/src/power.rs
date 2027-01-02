//! Power management backend: detailed battery status and power/performance profiles.
//!
//! Power profile switching tries, in order:
//! 1. Kernel ACPI platform profile (`/sys/firmware/acpi/platform_profile`),
//! 2. `powerprofilesctl` (power-profiles-daemon),
//! 3. CPU energy performance preference (`/sys/devices/system/cpu/cpu*/cpufreq/energy_performance_preference`,
//!    used by `amd-pstate` and `intel_pstate`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerMode {
    PowerSaver,
    Balanced,
    Performance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerBackend {
    PlatformProfile,
    PowerProfilesCtl,
    CpuEpp,
    CpuFreq,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryState {
    Charging,
    Discharging,
    Full,
    NotCharging,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryDetails {
    pub percent: u8,
    pub state: BatteryState,
    /// Estimated minutes until empty (discharging) or until full (charging).
    pub time_remaining_min: Option<u32>,
    pub ac_online: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerSnapshot {
    pub battery: Option<BatteryDetails>,
    pub ac_online: bool,
    pub mode: PowerMode,
    pub backend: PowerBackend,
    pub supported_modes: Vec<PowerMode>,
}

const ACPI_PROFILE: &str = "/sys/firmware/acpi/platform_profile";
const ACPI_CHOICES: &str = "/sys/firmware/acpi/platform_profile_choices";
const CPU0_EPP: &str = "/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference";
const CPU0_EPP_CHOICES: &str =
    "/sys/devices/system/cpu/cpu0/cpufreq/energy_performance_available_preferences";

pub fn parse_battery_state(raw: &str) -> BatteryState {
    match raw.trim().to_ascii_lowercase().as_str() {
        "charging" => BatteryState::Charging,
        "discharging" => BatteryState::Discharging,
        "full" => BatteryState::Full,
        "not charging" => BatteryState::NotCharging,
        _ => BatteryState::Unknown,
    }
}

/// Estimates remaining minutes from energy/charge counters and instantaneous power/current rate.
pub fn estimate_battery_minutes(
    state: BatteryState,
    now: u64,
    full: u64,
    rate: u64,
) -> Option<u32> {
    if rate == 0 {
        return None;
    }
    let delta = match state {
        BatteryState::Discharging => now,
        BatteryState::Charging => full.saturating_sub(now),
        _ => return None,
    };
    let mins = delta.saturating_mul(60) / rate;
    // Ignore nonsensical values (e.g. sensor glitch > 72 hours).
    (1..=72 * 60).contains(&mins).then_some(mins as u32)
}

fn read_u64(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

fn word(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok().map(|s| s.trim().to_string())
}

fn supplies(sys: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(sys.join("class/power_supply")).into_iter().flatten().flatten().map(|e| e.path()).collect();
    v.sort();
    v
}

/// Mice, headsets and pens report their own batteries and chargers in the same place.
fn of_a_device(supply: &Path) -> bool {
    word(&supply.join("scope")).is_some_and(|s| s.eq_ignore_ascii_case("Device"))
}

fn is_battery(supply: &Path) -> bool {
    word(&supply.join("type")).is_some_and(|t| t.eq_ignore_ascii_case("Battery"))
}

/// The battery of the computer itself: `BAT*` first, then any other name (`qcom-battmgr-bat`,
/// `macsmc-battery`).
pub fn battery_in(sys: &Path) -> Option<PathBuf> {
    let named = |p: &PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("BAT"));
    let mut all = supplies(sys);
    all.sort_by_key(|p| !named(p));
    all.into_iter().find(|p| (named(p) || is_battery(p)) && !of_a_device(p) && read_u64(&p.join("capacity")).is_some())
}

/// Power comes in: a cable or a wireless charger, however weak.
pub fn ac_online_in(sys: &Path) -> bool {
    supplies(sys).iter().any(|p| {
        let kind = word(&p.join("type"));
        kind.is_some_and(|k| !k.eq_ignore_ascii_case("Battery")) && !of_a_device(p) && word(&p.join("online")).as_deref() == Some("1")
    })
}

pub fn read_ac_online() -> bool {
    ac_online_in(Path::new("/sys"))
}

/// The charge rests at the limit that was set, and falls a little before charging starts again.
/// `long_life`: a computer that has only a switch and keeps the battery at 60 or 80 %.
pub fn kept_at_limit(percent: u8, limit: Option<u8>, long_life: bool) -> bool {
    match limit.filter(|l| *l < 100) {
        Some(l) => percent.saturating_add(6) >= l,
        None => long_life && percent >= 54,
    }
}

/// The cable is in and the battery still falls: a port of a computer gives less than is used.
pub fn weak_source(state: BatteryState, percent: u8, plugged: bool, kept: bool) -> bool {
    plugged && state == BatteryState::Discharging && percent < 98 && !kept
}

/// The limit of this battery: in percent, or whether its "long life" switch is on.
fn limit_in(sys: &Path, battery: &Path) -> (Option<u8>, bool) {
    let limit = read_u64(&battery.join("charge_control_end_threshold")).filter(|v| (1..=100).contains(v)).map(|v| v as u8);
    let long_life = word(&battery.join("charge_types")).is_some_and(|t| t.contains("[Long_Life]"))
        || fs::read_dir(sys.join("bus/platform/devices"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("VPC2004"))
            .any(|e| word(&e.path().join("conservation_mode")).as_deref() == Some("1"));
    (limit, long_life)
}

/// The battery and the cable as the panel shows them.
pub fn battery_status_in(sys: &Path) -> Option<crate::hardware::BatteryStatus> {
    let battery = battery_in(sys)?;
    let percent = read_u64(&battery.join("capacity"))?.min(100) as u8;
    let state = parse_battery_state(&word(&battery.join("status")).unwrap_or_default());
    let plugged = ac_online_in(sys) || state == BatteryState::Charging;
    let (limit, long_life) = limit_in(sys, &battery);
    Some(crate::hardware::BatteryStatus {
        percent,
        charging: matches!(state, BatteryState::Charging | BatteryState::Full),
        plugged,
        weak_source: weak_source(state, percent, plugged, kept_at_limit(percent, limit, long_life)),
    })
}

pub fn read_battery_details() -> Option<BatteryDetails> {
    let ac_online = read_ac_online();
    let p = battery_in(Path::new("/sys"))?;
    let cap = read_u64(&p.join("capacity"))?.min(100) as u8;
    let state = parse_battery_state(&fs::read_to_string(p.join("status")).unwrap_or_default());

    let time_remaining_min = if let (Some(now), Some(full), Some(power)) = (
        read_u64(&p.join("energy_now")),
        read_u64(&p.join("energy_full")),
        read_u64(&p.join("power_now")),
    ) {
        estimate_battery_minutes(state, now, full, power)
    } else if let (Some(now), Some(full), Some(curr)) = (
        read_u64(&p.join("charge_now")),
        read_u64(&p.join("charge_full")),
        read_u64(&p.join("current_now")),
    ) {
        estimate_battery_minutes(state, now, full, curr)
    } else {
        None
    };

    Some(BatteryDetails { percent: cap, state, time_remaining_min, ac_online })
}

pub fn parse_platform_profile(raw: &str) -> Option<PowerMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low-power" | "quiet" | "cool" => Some(PowerMode::PowerSaver),
        "balanced" | "balanced-performance" => Some(PowerMode::Balanced),
        "performance" => Some(PowerMode::Performance),
        _ => None,
    }
}

pub fn parse_platform_profile_choices(raw: &str) -> Vec<PowerMode> {
    let mut modes = Vec::new();
    for tok in raw.split_whitespace() {
        if let Some(m) = parse_platform_profile(tok) {
            if !modes.contains(&m) {
                modes.push(m);
            }
        }
    }
    modes
}

/// Picks the exact kernel token from `platform_profile_choices` for a requested mode.
pub fn platform_profile_token(mode: PowerMode, choices_raw: &str) -> Option<&'static str> {
    let tokens: Vec<&str> = choices_raw.split_whitespace().collect();
    let candidates: &[&str] = match mode {
        PowerMode::PowerSaver => &["low-power", "quiet", "cool"],
        PowerMode::Balanced => &["balanced", "balanced-performance"],
        PowerMode::Performance => &["performance"],
    };
    candidates.iter().copied().find(|c| tokens.contains(c))
}

pub fn parse_epp(raw: &str) -> Option<PowerMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "power" | "balance_power" => Some(PowerMode::PowerSaver),
        "balance_performance" | "default" => Some(PowerMode::Balanced),
        "performance" => Some(PowerMode::Performance),
        _ => None,
    }
}

pub fn parse_epp_choices(raw: &str) -> Vec<PowerMode> {
    let mut modes = Vec::new();
    for tok in raw.split_whitespace() {
        if let Some(m) = parse_epp(tok) {
            if !modes.contains(&m) {
                modes.push(m);
            }
        }
    }
    modes
}

pub fn epp_token(mode: PowerMode, choices_raw: &str) -> Option<&'static str> {
    let tokens: Vec<&str> = choices_raw.split_whitespace().collect();
    let candidates: &[&str] = match mode {
        PowerMode::PowerSaver => &["power", "balance_power"],
        PowerMode::Balanced => &["balance_performance", "default"],
        PowerMode::Performance => &["performance"],
    };
    candidates.iter().copied().find(|c| tokens.contains(c))
}

pub fn parse_powerprofilesctl(raw: &str) -> Option<PowerMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "power-saver" => Some(PowerMode::PowerSaver),
        "balanced" => Some(PowerMode::Balanced),
        "performance" => Some(PowerMode::Performance),
        _ => None,
    }
}

fn powerprofilesctl_arg(mode: PowerMode) -> &'static str {
    match mode {
        PowerMode::PowerSaver => "power-saver",
        PowerMode::Balanced => "balanced",
        PowerMode::Performance => "performance",
    }
}

const CPU0_GOV: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor";
const CPU0_GOV_CHOICES: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_available_governors";

pub fn parse_cpufreq_governor(raw: &str) -> Option<PowerMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "powersave" | "conservative" => Some(PowerMode::PowerSaver),
        "schedutil" | "ondemand" => Some(PowerMode::Balanced),
        "performance" => Some(PowerMode::Performance),
        _ => None,
    }
}

/// Whether the cores speed up by their load in every mode, as the systems of the makers of phones and
/// tablets have it. The modes then differ by what `favor-power --service` adds: limits and eagerness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByLoad {
    No,
    Yes,
    /// The limits for saving are known too (`maker_modes`).
    AndSaver,
}

pub fn by_load() -> ByLoad {
    static ONCE: std::sync::OnceLock<ByLoad> = std::sync::OnceLock::new();
    *ONCE.get_or_init(|| {
        if !cfg!(target_arch = "aarch64") {
            ByLoad::No
        } else if crate::maker_modes::of(&crate::phone_boot::compatible()).is_empty() {
            ByLoad::Yes
        } else {
            ByLoad::AndSaver
        }
    })
}

pub fn cpufreq_token(mode: PowerMode, choices_raw: &str, by_load: ByLoad) -> Option<&'static str> {
    let tokens: Vec<&str> = choices_raw.split_whitespace().collect();
    let candidates: &[&str] = match mode {
        PowerMode::PowerSaver if by_load == ByLoad::AndSaver => &["schedutil", "powersave", "conservative"],
        PowerMode::PowerSaver => &["powersave", "conservative"],
        PowerMode::Balanced => &["schedutil", "ondemand"],
        PowerMode::Performance if by_load != ByLoad::No => &["schedutil", "performance"],
        PowerMode::Performance => &["performance"],
    };
    candidates.iter().copied().find(|c| tokens.contains(c))
}

fn cpufreq_modes(choices_raw: &str, by_load: ByLoad) -> Vec<PowerMode> {
    [PowerMode::PowerSaver, PowerMode::Balanced, PowerMode::Performance].into_iter().filter(|m| cpufreq_token(*m, choices_raw, by_load).is_some()).collect()
}

/// One governor may stand for several modes: then the mode set last is meant.
fn cpufreq_mode(governor: &str, choices_raw: &str, by_load: ByLoad, told: Option<PowerMode>) -> Option<PowerMode> {
    told.filter(|m| cpufreq_token(*m, choices_raw, by_load) == Some(governor.trim())).or_else(|| parse_cpufreq_governor(governor))
}

fn cpu_choice() -> favor_config::cpu_tuning::CpuTuningConfig {
    favor_config::cpu_tuning::CpuTuningConfig::load(&favor_config::favor_root())
}

pub fn probe_power_profile() -> (PowerMode, PowerBackend, Vec<PowerMode>) {
    if let (Ok(cur), Ok(choices)) = (fs::read_to_string(ACPI_PROFILE), fs::read_to_string(ACPI_CHOICES)) {
        let supported = parse_platform_profile_choices(&choices);
        if !supported.is_empty() {
            let mode = parse_platform_profile(&cur).unwrap_or(PowerMode::Balanced);
            return (mode, PowerBackend::PlatformProfile, supported);
        }
    }

    if let Ok(out) = Command::new("powerprofilesctl").arg("get").output() {
        if out.status.success() {
            if let Some(mode) = parse_powerprofilesctl(&String::from_utf8_lossy(&out.stdout)) {
                return (
                    mode,
                    PowerBackend::PowerProfilesCtl,
                    vec![PowerMode::PowerSaver, PowerMode::Balanced, PowerMode::Performance],
                );
            }
        }
    }

    if let (Ok(cur), Ok(choices)) = (fs::read_to_string(CPU0_EPP), fs::read_to_string(CPU0_EPP_CHOICES)) {
        let supported = parse_epp_choices(&choices);
        if !supported.is_empty() {
            // Held by a choice in Settings → Processor, it says nothing about the mode.
            let held = cpu_choice().preference.is_some();
            let mode = if held { saved_power_mode() } else { parse_epp(&cur) }.unwrap_or(PowerMode::Balanced);
            return (mode, PowerBackend::CpuEpp, supported);
        }
    }

    if let (Ok(cur), Ok(choices)) = (fs::read_to_string(CPU0_GOV), fs::read_to_string(CPU0_GOV_CHOICES)) {
        let supported = cpufreq_modes(&choices, by_load());
        if !supported.is_empty() {
            let c = cpu_choice();
            let held = c.governor.is_some() || c.maker.is_some();
            let mode = if held { told_power_mode() } else { cpufreq_mode(&cur, &choices, by_load(), told_power_mode()) }.unwrap_or(PowerMode::Balanced);
            return (mode, PowerBackend::CpuFreq, supported);
        }
    }

    (
        PowerMode::Balanced,
        PowerBackend::None,
        vec![PowerMode::PowerSaver, PowerMode::Balanced, PowerMode::Performance],
    )
}

/// The mode chosen last (Settings or the quick panel), applied again at every start.
pub const SAVED_MODE: &str = "/var/lib/favoros/system/power-mode";

pub fn saved_mode_name(mode: PowerMode) -> &'static str {
    powerprofilesctl_arg(mode)
}

/// The mode chosen last, if any.
pub fn saved_power_mode() -> Option<PowerMode> {
    parse_powerprofilesctl(&fs::read_to_string(SAVED_MODE).ok()?)
}

/// The mode `favor-power --service` has set for a while, over the saved one.
pub const PASSING_MODE: &str = "/run/favor-powerd-mode";

/// The mode set last: the saved one, or the passing one if that was later.
pub fn told_power_mode() -> Option<PowerMode> {
    told_in(Path::new(SAVED_MODE), Path::new(PASSING_MODE))
}

fn told_in(saved: &Path, passing: &Path) -> Option<PowerMode> {
    let read = |p: &Path| Some((fs::metadata(p).and_then(|m| m.modified()).ok()?, parse_powerprofilesctl(&fs::read_to_string(p).ok()?)?));
    match (read(saved), read(passing)) {
        (Some(s), Some(p)) => Some(if p.0 > s.0 { p.1 } else { s.1 }),
        (s, p) => s.or(p).map(|m| m.1),
    }
}

/// Asks the service, which may write what a person's program may not. `None`: it does not answer.
fn ask_service(mode: PowerMode) -> Option<bool> {
    use std::io::{Read, Write};
    let mut s = std::os::unix::net::UnixStream::connect("/run/favor-powerd.sock").ok()?;
    s.set_read_timeout(Some(std::time::Duration::from_secs(3))).ok()?;
    let name = powerprofilesctl_arg(mode).replace('-', "_");
    writeln!(s, "{{\"mode\":\"{name}\"}}").ok()?;
    let mut answer = String::new();
    s.take(16 << 10).read_to_string(&mut answer).ok()?;
    Some(answer.contains("\"Ok\""))
}

/// Switches the mode and remembers it for the next start.
pub fn set_power_mode(mode: PowerMode) -> Result<PowerBackend, String> {
    // Here the mode is known only from what is saved.
    // SAFETY: always safe.
    if by_load() != ByLoad::No && unsafe { libc::geteuid() } != 0 && ask_service(mode) == Some(true) {
        return Ok(PowerBackend::CpuFreq);
    }
    let res = apply_power_mode(mode);
    if res.is_ok() {
        let _ = fs::write(SAVED_MODE, format!("{}\n", saved_mode_name(mode)));
    }
    res
}

/// Switches the mode without remembering it.
pub fn apply_power_mode(mode: PowerMode) -> Result<PowerBackend, String> {
    if let Ok(choices) = fs::read_to_string(ACPI_CHOICES) {
        if let Some(tok) = platform_profile_token(mode, &choices) {
            if fs::write(ACPI_PROFILE, format!("{tok}\n")).is_ok() {
                return Ok(PowerBackend::PlatformProfile);
            }
        }
    }

    if let Ok(out) = Command::new("powerprofilesctl").args(["set", powerprofilesctl_arg(mode)]).output() {
        if out.status.success() {
            return Ok(PowerBackend::PowerProfilesCtl);
        }
    }

    if let Ok(choices) = fs::read_to_string(CPU0_EPP_CHOICES) {
        if let Some(tok) = epp_token(mode, &choices) {
            let mut wrote = false;
            if let Ok(entries) = fs::read_dir("/sys/devices/system/cpu") {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let s = name.to_string_lossy();
                    if s.starts_with("cpu") && s[3..].chars().all(|c| c.is_ascii_digit()) {
                        let epp_path = entry.path().join("cpufreq/energy_performance_preference");
                        if epp_path.is_file() && fs::write(&epp_path, format!("{tok}\n")).is_ok() {
                            wrote = true;
                        }
                    }
                }
            }
            if wrote {
                return Ok(PowerBackend::CpuEpp);
            }
        }
    }

    if let Ok(choices) = fs::read_to_string(CPU0_GOV_CHOICES) {
        if let Some(tok) = cpufreq_token(mode, &choices, by_load()) {
            let mut wrote = false;
            if let Ok(entries) = fs::read_dir("/sys/devices/system/cpu/cpufreq") {
                for entry in entries.flatten() {
                    let gov_path = entry.path().join("scaling_governor");
                    if gov_path.is_file() && fs::write(&gov_path, format!("{tok}\n")).is_ok() {
                        wrote = true;
                    }
                }
            }
            if wrote {
                return Ok(PowerBackend::CpuFreq);
            }
        }
    }

    Err("Unable to switch power profile (requires ACPI platform_profile, powerprofilesctl, CPU EPP, or writable cpufreq governor)".into())
}

pub fn probe_power() -> PowerSnapshot {
    let battery = read_battery_details();
    let ac_online = battery.as_ref().map(|b| b.ac_online).unwrap_or_else(read_ac_online);
    let (mode, backend, supported_modes) = probe_power_profile();
    PowerSnapshot { battery, ac_online, mode, backend, supported_modes }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/sys` with the supplies of one computer.
    fn sys(supplies: &[(&str, &[(&str, &str)])]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, files) in supplies {
            let at = dir.path().join("class/power_supply").join(name);
            fs::create_dir_all(&at).unwrap();
            for (file, text) in *files {
                fs::write(at.join(file), format!("{text}\n")).unwrap();
            }
        }
        dir
    }

    /// Percent, charging, plugged, weak source.
    fn status(dir: &tempfile::TempDir) -> Option<(u8, bool, bool, bool)> {
        battery_status_in(dir.path()).map(|b| (b.percent, b.charging, b.plugged, b.weak_source))
    }

    #[test]
    fn a_cable_that_gives_too_little_is_still_a_cable() {
        let tablet = |online, state| {
            sys(&[
                ("qcom-battmgr-bat", &[("type", "Battery"), ("capacity", "42"), ("status", state)]),
                ("qcom-battmgr-usb", &[("type", "USB"), ("online", online)]),
                ("qcom-battmgr-wls", &[("type", "Wireless"), ("online", "0")]),
            ])
        };
        assert_eq!(status(&tablet("1", "Discharging")), Some((42, false, true, true)));
        assert_eq!(status(&tablet("1", "Charging")), Some((42, true, true, false)));
        assert_eq!(status(&tablet("1", "Not charging")), Some((42, false, true, false)));
        assert_eq!(status(&tablet("0", "Discharging")), Some((42, false, false, false)));
        // Some drivers tell only the battery, or call the port by a name of their own.
        assert_eq!(status(&tablet("0", "Charging")), Some((42, true, true, false)));
        let port = sys(&[("BAT1", &[("type", "Battery"), ("capacity", "9"), ("status", "Discharging")]), ("ucsi", &[("type", "USB_PD"), ("online", "1")])]);
        assert_eq!(status(&port), Some((9, false, true, true)));
    }

    #[test]
    fn a_pen_and_a_mouse_are_not_the_computer() {
        let pen: (&str, &[(&str, &str)]) = ("a-pen", &[("type", "Battery"), ("scope", "Device"), ("capacity", "7"), ("status", "Discharging")]);
        let cradle: (&str, &[(&str, &str)]) = ("a-cradle", &[("type", "Mains"), ("scope", "Device"), ("online", "1")]);
        assert_eq!(status(&sys(&[pen, cradle])), None);
        assert!(!ac_online_in(sys(&[pen, cradle]).path()));
        let with_battery = sys(&[pen, cradle, ("battery", &[("type", "Battery"), ("scope", "System"), ("capacity", "80"), ("status", "Discharging")])]);
        assert_eq!(status(&with_battery), Some((80, false, false, false)));
        let mouse_named_so = sys(&[("BAT0", &[("type", "Battery"), ("scope", "Device"), ("capacity", "5")]), ("BAT1", &[("type", "Battery"), ("capacity", "60"), ("status", "Full")])]);
        assert_eq!(status(&mouse_named_so), Some((60, true, false, false)));
    }

    #[test]
    fn a_battery_kept_at_its_limit_has_no_weak_source() {
        let laptop = |percent, more: (&str, &str)| {
            let dir = sys(&[("BAT0", &[("type", "Battery"), ("capacity", percent), ("status", "Discharging"), more]), ("AC", &[("type", "Mains"), ("online", "1")])]);
            status(&dir).unwrap().3
        };
        let limit = ("charge_control_end_threshold", "80");
        assert!(!laptop("79", limit) && !laptop("75", limit), "falls a little until charging starts again");
        assert!(laptop("60", limit));
        assert!(!laptop("100", ("charge_control_end_threshold", "100")) && laptop("80", ("charge_control_end_threshold", "100")));
        assert!(!laptop("79", ("charge_types", "Fast [Long_Life] Standard")) && laptop("79", ("charge_types", "Fast Long_Life [Standard]")));
        let dir = sys(&[("BAT0", &[("type", "Battery"), ("capacity", "59"), ("status", "Discharging")]), ("ADP0", &[("type", "Mains"), ("online", "1")])]);
        assert!(status(&dir).unwrap().3);
        let switch = dir.path().join("bus/platform/devices/VPC2004:00");
        fs::create_dir_all(&switch).unwrap();
        fs::write(switch.join("conservation_mode"), "1\n").unwrap();
        assert!(!status(&dir).unwrap().3);
    }

    #[test]
    fn parses_acpi_platform_profiles() {
        let choices = "low-power balanced performance\n";
        assert_eq!(
            parse_platform_profile_choices(choices),
            vec![PowerMode::PowerSaver, PowerMode::Balanced, PowerMode::Performance]
        );
        assert_eq!(parse_platform_profile("low-power\n"), Some(PowerMode::PowerSaver));
        assert_eq!(parse_platform_profile("quiet"), Some(PowerMode::PowerSaver));
        assert_eq!(parse_platform_profile("balanced"), Some(PowerMode::Balanced));
        assert_eq!(parse_platform_profile("performance"), Some(PowerMode::Performance));
        assert_eq!(platform_profile_token(PowerMode::PowerSaver, "quiet balanced performance"), Some("quiet"));
        assert_eq!(platform_profile_token(PowerMode::Balanced, choices), Some("balanced"));
        assert_eq!(platform_profile_token(PowerMode::Performance, "low-power balanced"), None);
    }

    #[test]
    fn parses_amd_pstate_epp_and_powerprofilesctl() {
        let choices = "default performance balance_performance balance_power power\n";
        let supported = parse_epp_choices(choices);
        assert!(supported.contains(&PowerMode::PowerSaver));
        assert!(supported.contains(&PowerMode::Balanced));
        assert!(supported.contains(&PowerMode::Performance));
        assert_eq!(parse_epp("balance_performance\n"), Some(PowerMode::Balanced));
        assert_eq!(parse_epp("power"), Some(PowerMode::PowerSaver));
        assert_eq!(epp_token(PowerMode::PowerSaver, choices), Some("power"));
        assert_eq!(epp_token(PowerMode::PowerSaver, "performance balance_power"), Some("balance_power"));
        assert_eq!(epp_token(PowerMode::Balanced, choices), Some("balance_performance"));

        assert_eq!(parse_powerprofilesctl("power-saver\n"), Some(PowerMode::PowerSaver));
        assert_eq!(parse_powerprofilesctl("balanced"), Some(PowerMode::Balanced));
        assert_eq!(parse_powerprofilesctl("performance"), Some(PowerMode::Performance));
        assert_eq!(parse_powerprofilesctl("unknown"), None);
    }

    #[test]
    fn estimates_battery_time_remaining() {
        // 30 Wh remaining at 10 W draw -> 180 min
        assert_eq!(
            estimate_battery_minutes(BatteryState::Discharging, 30_000_000, 60_000_000, 10_000_000),
            Some(180)
        );
        // 45 Wh of 60 Wh charging at 30 W -> 30 min until full
        assert_eq!(
            estimate_battery_minutes(BatteryState::Charging, 45_000_000, 60_000_000, 30_000_000),
            Some(30)
        );
        assert_eq!(estimate_battery_minutes(BatteryState::Full, 60_000_000, 60_000_000, 10_000_000), None);
        assert_eq!(estimate_battery_minutes(BatteryState::Discharging, 30_000_000, 60_000_000, 0), None);
    }

    #[test]
    fn one_governor_for_several_modes() {
        let all = "ondemand userspace performance schedutil powersave";
        let token = |m, l| cpufreq_token(m, all, l);
        assert_eq!([ByLoad::No, ByLoad::Yes, ByLoad::AndSaver].map(|l| token(PowerMode::Performance, l)), [Some("performance"), Some("schedutil"), Some("schedutil")]);
        assert_eq!([ByLoad::No, ByLoad::Yes, ByLoad::AndSaver].map(|l| token(PowerMode::PowerSaver, l)), [Some("powersave"), Some("powersave"), Some("schedutil")]);
        assert_eq!(cpufreq_modes("performance schedutil", ByLoad::Yes), [PowerMode::Balanced, PowerMode::Performance]);
        // What was set last decides, unless another program has changed the governor since.
        let now = |g, told| cpufreq_mode(g, all, ByLoad::AndSaver, told);
        assert_eq!(now("schedutil\n", Some(PowerMode::Performance)), Some(PowerMode::Performance));
        assert_eq!(now("schedutil", Some(PowerMode::PowerSaver)), Some(PowerMode::PowerSaver));
        assert_eq!(now("schedutil", None), Some(PowerMode::Balanced));
        assert_eq!(now("performance", Some(PowerMode::Balanced)), Some(PowerMode::Performance));
    }

    #[test]
    fn the_later_of_the_saved_and_the_passing_mode() {
        let t = tempfile::tempdir().unwrap();
        let (saved, passing) = (t.path().join("s"), t.path().join("p"));
        assert_eq!(told_in(&saved, &passing), None);
        fs::write(&saved, "performance\n").unwrap();
        assert_eq!(told_in(&saved, &passing), Some(PowerMode::Performance));
        fs::write(&passing, "power-saver\n").unwrap();
        let at = |p: &Path, s| fs::File::options().write(true).open(p).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(s)).unwrap();
        at(&saved, 10);
        at(&passing, 20);
        assert_eq!(told_in(&saved, &passing), Some(PowerMode::PowerSaver));
        at(&saved, 30);
        assert_eq!(told_in(&saved, &passing), Some(PowerMode::Performance));
    }
}
