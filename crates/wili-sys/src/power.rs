//! Power management backend: detailed battery status and power/performance profiles.
//!
//! Power profile switching tries, in order:
//! 1. Kernel ACPI platform profile (`/sys/firmware/acpi/platform_profile`),
//! 2. `powerprofilesctl` (power-profiles-daemon),
//! 3. CPU energy performance preference (`/sys/devices/system/cpu/cpu*/cpufreq/energy_performance_preference`,
//!    used by `amd-pstate` and `intel_pstate`).

use std::fs;
use std::path::Path;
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

pub fn read_ac_online() -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/power_supply") else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
        if kind.trim().eq_ignore_ascii_case("Mains")
            && fs::read_to_string(p.join("online"))
                .map(|s| s.trim() == "1")
                .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

pub fn read_battery_details() -> Option<BatteryDetails> {
    let ac_online = read_ac_online();
    let entries = fs::read_dir("/sys/class/power_supply").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("BAT") {
            continue;
        }
        let p = entry.path();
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

        return Some(BatteryDetails { percent: cap, state, time_remaining_min, ac_online });
    }
    None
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
            let mode = parse_epp(&cur).unwrap_or(PowerMode::Balanced);
            return (mode, PowerBackend::CpuEpp, supported);
        }
    }

    (
        PowerMode::Balanced,
        PowerBackend::None,
        vec![PowerMode::PowerSaver, PowerMode::Balanced, PowerMode::Performance],
    )
}

pub fn set_power_mode(mode: PowerMode) -> Result<PowerBackend, String> {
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

    Err("Unable to switch power profile (requires ACPI platform_profile, powerprofilesctl, or writable CPU EPP)".into())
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
}
