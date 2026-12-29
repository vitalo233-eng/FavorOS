//! The batteries of the computer in `/sys`: how they are and where charging stops.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use favor_sys::power::{estimate_battery_minutes, parse_battery_state, BatteryState};

#[derive(Debug, Clone, PartialEq)]
pub struct Battery {
    pub percent: u8,
    pub state: BatteryState,
    /// Minutes until it is empty, or until charging stops.
    pub minutes: Option<u32>,
    /// What goes in or out right now.
    pub watts: Option<f32>,
    /// What a full charge holds now, of what it held when new.
    pub health: Option<u8>,
    pub cycles: Option<u32>,
}

/// How this computer lets the charge be limited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    None,
    /// Any percentage.
    Percent,
    /// On or off; the manufacturer decided where charging stops.
    Switch,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LimitError {
    Unsupported,
    /// The firmware did not take the value.
    Refused,
}

/// `/sys`, or a made-up one in tests.
#[derive(Debug, Clone)]
pub struct Sys(pub PathBuf);

impl Default for Sys {
    fn default() -> Self {
        Self("/sys".into())
    }
}

fn text(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok().map(|t| t.trim().to_string())
}

/// Some drivers count the current of a battery in use below zero.
fn amount(p: &Path) -> Option<u64> {
    text(p)?.parse::<i64>().ok().map(i64::unsigned_abs)
}

fn put(p: &Path, value: &str) -> bool {
    fs::OpenOptions::new().write(true).truncate(true).open(p).and_then(|mut f| f.write_all(value.as_bytes())).is_ok()
}

impl Sys {
    fn supplies(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = fs::read_dir(self.0.join("class/power_supply")).into_iter().flatten().flatten().map(|e| e.path()).collect();
        v.sort();
        v
    }

    /// The computer's own batteries: mice, headsets and pens report theirs here too.
    fn batteries(&self) -> Vec<PathBuf> {
        self.supplies()
            .into_iter()
            .filter(|p| {
                text(&p.join("type")).is_some_and(|t| t.eq_ignore_ascii_case("Battery"))
                    && text(&p.join("scope")).as_deref() != Some("Device")
                    && text(&p.join("present")).as_deref() != Some("0")
                    && p.join("capacity").exists()
            })
            .collect()
    }

    pub fn on_ac(&self) -> bool {
        favor_sys::power::ac_online_in(&self.0)
    }

    /// All batteries of the computer as one.
    pub fn battery(&self) -> Option<Battery> {
        struct One {
            percent: u64,
            state: BatteryState,
            /// Microwatt hours and microwatts.
            now: Option<u64>,
            full: Option<u64>,
            design: Option<u64>,
            rate: Option<u64>,
            cycles: Option<u32>,
        }
        let all: Vec<One> = self
            .batteries()
            .iter()
            .filter_map(|p| {
                let volts = amount(&p.join("voltage_now")).filter(|v| *v > 0);
                // Charge (µAh) and current (µA) become energy and power with the voltage.
                let energy = |e: &str, c: &str| {
                    amount(&p.join(e)).or_else(|| Some((u128::from(amount(&p.join(c))?) * u128::from(volts?) / 1_000_000) as u64))
                };
                Some(One {
                    percent: amount(&p.join("capacity"))?.min(100),
                    state: parse_battery_state(&text(&p.join("status")).unwrap_or_default()),
                    now: energy("energy_now", "charge_now"),
                    full: energy("energy_full", "charge_full").filter(|v| *v > 0),
                    design: energy("energy_full_design", "charge_full_design").filter(|v| *v > 0),
                    // Some drivers have a power that is always 0 next to a true current.
                    rate: energy("power_now", "").filter(|r| *r > 0).or_else(|| energy("", "current_now")).or_else(|| energy("power_now", "")),
                    cycles: amount(&p.join("cycle_count")).filter(|v| *v > 0).map(|v| v as u32),
                })
            })
            .collect();
        if all.is_empty() {
            return None;
        }
        let sum = |f: fn(&One) -> Option<u64>| all.iter().map(f).sum::<Option<u64>>();
        let (now, full, design, rate) = (sum(|b| b.now), sum(|b| b.full), sum(|b| b.design), sum(|b| b.rate));
        let has = |s| all.iter().any(|b| b.state == s);
        let state = [BatteryState::Discharging, BatteryState::Charging, BatteryState::NotCharging, BatteryState::Full]
            .into_iter()
            .find(|s| has(*s))
            .unwrap_or(BatteryState::Unknown);
        let percent = match (all.len(), now, full) {
            (2.., Some(n), Some(f)) => (n * 100 / f).min(100),
            _ => all.iter().map(|b| b.percent).sum::<u64>() / all.len() as u64,
        } as u8;
        let stop = u64::from(self.limit().filter(|l| *l > percent).unwrap_or(100));
        let minutes = match (now, full, rate) {
            (Some(n), Some(f), Some(r)) => estimate_battery_minutes(state, n, f * stop / 100, r),
            _ => None,
        };
        Some(Battery {
            percent,
            state,
            minutes,
            watts: rate.filter(|r| *r > 0).map(|r| r as f32 / 1_000_000.0),
            health: full.zip(design).map(|(f, d)| (f * 100 / d).clamp(1, 100) as u8),
            cycles: all.iter().filter_map(|b| b.cycles).max(),
        })
    }

    /// Files that take a percentage, one per battery.
    fn ends(&self) -> Vec<PathBuf> {
        self.batteries().iter().map(|b| b.join("charge_control_end_threshold")).filter(|p| p.exists()).collect()
    }

    /// Batteries with a "long life" way of charging (kernel 6.14 and later).
    fn charge_types(&self) -> Vec<PathBuf> {
        self.batteries()
            .iter()
            .map(|b| b.join("charge_types"))
            .filter(|p| text(p).is_some_and(|t| t.contains("Long_Life") && t.contains("Standard")))
            .collect()
    }

    /// Lenovo's own switch of older kernels.
    fn conservation(&self) -> Option<PathBuf> {
        fs::read_dir(self.0.join("bus/platform/devices"))
            .ok()?
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("VPC2004"))
            .map(|e| e.path().join("conservation_mode"))
            .find(|p| p.exists())
    }

    pub fn limit_kind(&self) -> LimitKind {
        if !self.ends().is_empty() {
            LimitKind::Percent
        } else if !self.charge_types().is_empty() || (self.conservation().is_some() && !self.batteries().is_empty()) {
            LimitKind::Switch
        } else {
            LimitKind::None
        }
    }

    /// Where charging stops now, for computers that tell it in percent.
    pub fn limit(&self) -> Option<u8> {
        self.ends().first().and_then(|p| amount(p)).filter(|v| (1..=100).contains(v)).map(|v| v as u8)
    }

    /// The switch of [`LimitKind::Switch`] as it is now.
    pub fn protects(&self) -> bool {
        match self.charge_types().first() {
            Some(p) => text(p).is_some_and(|t| t.contains("[Long_Life]")),
            None => self.conservation().and_then(|p| text(&p)).as_deref() == Some("1"),
        }
    }

    /// The battery already keeps this limit.
    pub fn keeps(&self, pct: u8) -> bool {
        match self.limit_kind() {
            LimitKind::Percent => self.ends().iter().all(|p| amount(p) == Some(u64::from(pct))),
            LimitKind::Switch => self.protects() == (pct < 100),
            LimitKind::None => false,
        }
    }

    pub fn set_limit(&self, pct: u8) -> Result<(), LimitError> {
        let pct = pct.clamp(50, 100);
        match self.limit_kind() {
            LimitKind::None => return Err(LimitError::Unsupported),
            LimitKind::Percent => {
                for end in self.ends() {
                    // Charging starts again a little below. The start has to stay below the end at
                    // every moment, so it goes out of the way first.
                    let start = end.with_file_name("charge_control_start_threshold");
                    let has_start = start.exists();
                    if has_start {
                        put(&start, "0");
                    }
                    put(&end, &pct.to_string());
                    if has_start && pct < 100 {
                        put(&start, &(pct - 5).to_string());
                    }
                }
            }
            LimitKind::Switch => {
                let types = self.charge_types();
                for p in &types {
                    put(p, if pct < 100 { "Long_Life" } else { "Standard" });
                }
                if let Some(p) = self.conservation().filter(|_| types.is_empty()) {
                    put(&p, if pct < 100 { "1" } else { "0" });
                }
            }
        }
        // Read back: some firmware takes only a few values and ignores the others silently.
        if self.keeps(pct) { Ok(()) } else { Err(LimitError::Refused) }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub struct Fake(pub tempfile::TempDir);

    impl Fake {
        pub fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }
        pub fn sys(&self) -> Sys {
            Sys(self.0.path().into())
        }
        pub fn supply(&self, name: &str, files: &[(&str, &str)]) {
            let d = self.0.path().join("class/power_supply").join(name);
            fs::create_dir_all(&d).unwrap();
            for (f, v) in files {
                fs::write(d.join(f), format!("{v}\n")).unwrap();
            }
        }
        pub fn read(&self, name: &str, file: &str) -> String {
            text(&self.0.path().join("class/power_supply").join(name).join(file)).unwrap()
        }
    }

    #[test]
    fn a_mouse_is_not_the_computers_battery() {
        let f = Fake::new();
        f.supply("AAA_mouse", &[("type", "Battery"), ("scope", "Device"), ("capacity", "10"), ("status", "Discharging")]);
        assert!(f.sys().battery().is_none());
        assert_eq!(f.sys().limit_kind(), LimitKind::None);
        assert_eq!(f.sys().set_limit(80), Err(LimitError::Unsupported));
        f.supply(
            "BAT0",
            &[
                ("type", "Battery"), ("capacity", "74"), ("status", "Discharging"), ("power_now", "14500000"),
                ("energy_now", "29000000"), ("energy_full", "54000000"), ("energy_full_design", "60000000"), ("cycle_count", "82"),
            ],
        );
        let b = f.sys().battery().unwrap();
        assert_eq!((b.percent, b.state, b.minutes, b.health, b.cycles), (74, BatteryState::Discharging, Some(120), Some(90), Some(82)));
        assert!((b.watts.unwrap() - 14.5).abs() < 0.01);
    }

    #[test]
    fn two_batteries_count_as_one() {
        let f = Fake::new();
        let bat = |now: &'static str, full: &'static str, st: &'static str, p: &'static str| {
            vec![("type", "Battery"), ("capacity", "50"), ("status", st), ("energy_now", now), ("energy_full", full), ("power_now", p)]
        };
        f.supply("BAT0", &bat("10000000", "20000000", "Unknown", "0"));
        f.supply("BAT1", &bat("20000000", "80000000", "Discharging", "10000000"));
        let b = f.sys().battery().unwrap();
        assert_eq!((b.percent, b.state, b.minutes), (30, BatteryState::Discharging, Some(180)));
    }

    #[test]
    fn a_current_below_zero_and_a_charge_in_ampere_hours() {
        let f = Fake::new();
        f.supply(
            "qcom-battmgr-bat",
            &[
                ("type", "Battery"), ("capacity", "50"), ("status", "Discharging"), ("current_now", "-1000000"), ("voltage_now", "8000000"),
                ("charge_now", "4000000"), ("charge_full", "8000000"), ("charge_full_design", "0"), ("cycle_count", "0"),
            ],
        );
        let b = f.sys().battery().unwrap();
        assert_eq!((b.minutes, b.health, b.cycles), (Some(240), None, None));
        assert!((b.watts.unwrap() - 8.0).abs() < 0.01);
    }

    #[test]
    fn a_power_that_is_always_zero_is_counted_from_the_current() {
        let f = Fake::new();
        f.supply(
            "qcom-battmgr-bat",
            &[
                ("type", "Battery"), ("capacity", "90"), ("status", "Discharging"), ("power_now", "0"), ("current_now", "-1000000"),
                ("voltage_now", "4000000"), ("charge_now", "5000000"), ("charge_full", "6000000"),
            ],
        );
        let b = f.sys().battery().unwrap();
        assert_eq!(b.minutes, Some(300));
        assert!((b.watts.unwrap() - 4.0).abs() < 0.01);
    }

    #[test]
    fn the_time_of_charging_ends_at_the_limit() {
        let f = Fake::new();
        f.supply(
            "BAT0",
            &[
                ("type", "Battery"), ("capacity", "50"), ("status", "Charging"), ("energy_now", "50000000"), ("energy_full", "100000000"),
                ("power_now", "30000000"), ("charge_control_end_threshold", "80"),
            ],
        );
        assert_eq!(f.sys().battery().unwrap().minutes, Some(60));
    }

    #[test]
    fn the_limit_is_written_to_every_battery_with_its_start() {
        let f = Fake::new();
        for b in ["BAT0", "BAT1"] {
            f.supply(b, &[("type", "Battery"), ("capacity", "50"), ("charge_control_end_threshold", "100"), ("charge_control_start_threshold", "96")]);
        }
        assert_eq!(f.sys().limit_kind(), LimitKind::Percent);
        f.sys().set_limit(80).unwrap();
        for b in ["BAT0", "BAT1"] {
            assert_eq!((f.read(b, "charge_control_end_threshold"), f.read(b, "charge_control_start_threshold")), ("80".into(), "75".into()));
        }
        f.sys().set_limit(100).unwrap();
        assert_eq!(f.read("BAT1", "charge_control_start_threshold"), "0");
        // Out of range never reaches the battery.
        f.sys().set_limit(3).unwrap();
        assert_eq!(f.sys().limit(), Some(50));
    }

    #[test]
    fn a_limit_the_firmware_ignores_is_an_error() {
        let f = Fake::new();
        f.supply("BAT0", &[("type", "Battery"), ("capacity", "50"), ("charge_control_end_threshold", "100")]);
        let p = f.0.path().join("class/power_supply/BAT0/charge_control_end_threshold");
        fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink("/dev/null", &p).unwrap();
        assert_eq!(f.sys().set_limit(80), Err(LimitError::Refused));
    }

    #[test]
    fn computers_with_only_a_switch() {
        let f = Fake::new();
        f.supply("BAT0", &[("type", "Battery"), ("capacity", "50")]);
        let d = f.0.path().join("bus/platform/devices/VPC2004:00");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("conservation_mode"), "0\n").unwrap();
        assert_eq!((f.sys().limit_kind(), f.sys().protects()), (LimitKind::Switch, false));
        f.sys().set_limit(80).unwrap();
        assert!(f.sys().protects() && f.sys().keeps(80) && !f.sys().keeps(100));
        assert_eq!(f.sys().limit(), None);
    }
}
