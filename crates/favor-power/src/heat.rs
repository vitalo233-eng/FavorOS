//! How warm the board may get before the kernel slows a tablet or a phone down.
//!
//! Such a device has a sensor on the board next to its case, with a row of thresholds: above each of
//! them the processor and the graphics get a little slower. The maker sets them for everyday use, in
//! the hand. In the mode «Performance» they move up together, as the game modes of the makers do; on
//! boards whose maker's own game mode is known (`MAKERS`), in every mode but «Power saving».
//!
//! The thresholds of the chip itself and of the battery are never touched, and with a warm battery
//! the everyday ones are back at once.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use favor_sys::power::PowerMode;

use crate::hw::Sys;

/// By how much the thresholds move, and what the highest of them never exceeds; in thousandths of a
/// degree, as everything here.
#[derive(Clone, Copy)]
struct Room {
    raise: i32,
    top: i32,
    /// In every mode but «Power saving», not in «Performance» alone.
    always: bool,
    /// With the battery as warm as this the everyday thresholds are back.
    battery: i32,
}

/// Where nothing is known of the maker's own modes.
const COMMON: Room = Room { raise: 8_000, top: 58_000, always: false, battery: 45_000 };
/// Boards whose maker says how warm they may get, by the name in the device tree.
const MAKERS: &[(&str, Room)] = &[
    // The strongest mode of Lenovo's own system (thermal_user_case.conf, 700): the graphics slow down
    // from 58 C, the processor from 61 C, the last step at 63 C. A warm battery only
    // gets less current there, so this is for an emergency; charging is held back by its own firmware.
    ("lenovo,baldur", Room { raise: 13_000, top: 63_000, always: true, battery: 50_000 }),
];
/// Everyday thresholds of a board lie here; those of a chip are far above.
const BOARD: std::ops::RangeInclusive<i32> = 35_000..=58_000;
/// Not raised again before the battery has cooled down by this much.
const BATTERY_REST: i32 = 3_000;
/// The battery and the board are watched this closely while the thresholds are up.
pub const WATCH: Duration = Duration::from_secs(5);

/// The everyday thresholds by the name of the zone and the number of the threshold.
type Everyday = BTreeMap<String, BTreeMap<u32, i32>>;

pub struct Heat {
    sys: PathBuf,
    room: Room,
    /// The everyday thresholds, kept over a restart of the service but not of the device.
    file: PathBuf,
    everyday: Everyday,
    zones: BTreeMap<String, PathBuf>,
    raised: bool,
    too_warm: bool,
}

fn number(p: &Path) -> Option<i32> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

fn name(zone: &Path) -> Option<String> {
    Some(fs::read_to_string(zone.join("type")).ok()?.trim().to_string())
}

/// The thresholds that slow the device down.
fn passive(zone: &Path) -> BTreeMap<u32, i32> {
    (0..32)
        .map_while(|n| Some((n, fs::read_to_string(zone.join(format!("trip_point_{n}_type"))).ok()?)))
        .filter(|(_, t)| t.trim() == "passive")
        .filter_map(|(n, _)| Some((n, number(&zone.join(format!("trip_point_{n}_temp")))?)))
        .collect()
}

/// A row of thresholds of a board, not of a chip, a battery or a charger.
fn of_a_board(name: &str, trips: &BTreeMap<u32, i32>) -> bool {
    let other = ["bat", "chg", "charg", "usb", "cpu", "gpu"];
    trips.len() > 1 && trips.values().all(|t| BOARD.contains(t)) && !other.iter().any(|o| name.contains(o))
}

impl Heat {
    /// `board`: the names of the device in the device tree, none on a PC.
    pub fn new(sys: &Sys, board: &[String], file: &Path) -> Self {
        let room = MAKERS.iter().find(|(b, _)| board.iter().any(|n| n == b)).map_or(COMMON, |(_, r)| *r);
        let mut heat = Self { sys: sys.0.clone(), room, file: file.into(), everyday: Everyday::new(), zones: BTreeMap::new(), raised: false, too_warm: false };
        let kept: Option<Everyday> = fs::read(file).ok().and_then(|t| serde_json::from_slice(&t).ok());
        for zone in fs::read_dir(sys.0.join("class/thermal")).into_iter().flatten().flatten().map(|e| e.path()) {
            let Some(name) = name(&zone) else { continue };
            let now = passive(&zone);
            let everyday = kept.as_ref().and_then(|k| k.get(&name)).unwrap_or(&now);
            if of_a_board(&name, everyday) {
                // Left up by the service that ran before.
                heat.raised |= *everyday != now;
                heat.everyday.insert(name.clone(), everyday.clone());
                heat.zones.insert(name, zone);
            }
        }
        heat
    }

    /// This device has such thresholds.
    pub fn exists(&self) -> bool {
        !self.zones.is_empty()
    }

    pub fn raised(&self) -> bool {
        self.raised
    }

    fn battery(&self) -> Option<i32> {
        let supplies = fs::read_dir(self.sys.join("class/power_supply")).ok()?;
        let say = |p: &Path, f: &str| fs::read_to_string(p.join(f)).unwrap_or_default().trim().to_string();
        // Mice and pens have batteries too. Tenths of a degree.
        supplies.flatten().map(|e| e.path()).filter(|p| say(p, "type") == "Battery" && say(p, "scope") != "Device").filter_map(|p| number(&p.join("temp"))).max().map(|t| t * 100)
    }

    pub fn look(&mut self, mode: PowerMode) {
        if !self.exists() {
            return;
        }
        let hard = mode == PowerMode::Performance || (self.room.always && mode != PowerMode::PowerSaver);
        // With no word from the battery it is taken for a warm one.
        let battery = self.battery().unwrap_or(self.room.battery);
        self.too_warm = battery >= self.room.battery || (self.too_warm && battery > self.room.battery - BATTERY_REST);
        let raise = hard && !self.too_warm;
        if raise == self.raised {
            return;
        }
        if raise && !self.remember() {
            return;
        }
        for (name, zone) in &self.zones {
            let everyday = &self.everyday[name];
            let up = if raise { self.room.raise.min(self.room.top - everyday.values().max().unwrap_or(&self.room.top)).max(0) } else { 0 };
            // They stay in order all the way: the highest first on the way up, the lowest on the way down.
            let mut row: Vec<_> = everyday.iter().map(|(n, t)| (*n, t + up)).collect();
            row.sort_by_key(|(_, t)| if raise { -t } else { *t });
            for (n, t) in row {
                if let Err(e) = fs::write(zone.join(format!("trip_point_{n}_temp")), t.to_string()) {
                    eprintln!("[favor-power] {name}, threshold {n}: {e}");
                }
            }
        }
        self.raised = raise;
        eprintln!("[favor-power] the board may get {}", if raise { "warmer: the game mode" } else { "as warm as every day" });
    }

    /// Without the everyday thresholds on record nothing is raised: they could not be put back.
    fn remember(&self) -> bool {
        let done = serde_json::to_vec(&self.everyday).map_err(std::io::Error::other).and_then(|t| fs::write(&self.file, t));
        done.inspect_err(|e| eprintln!("[favor-power] {}: {e}", self.file.display())).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PowerMode::*;

    struct Tablet(tempfile::TempDir);

    impl Tablet {
        fn new() -> Self {
            let t = Self(tempfile::tempdir().unwrap());
            t.zone(0, "cpu-0-0-0-thermal", &[("passive", 95_000), ("passive", 100_000), ("critical", 125_000)]);
            t.zone(1, "quiet-thermal", &[("hot", 80_000), ("passive", 43_000), ("passive", 46_000), ("passive", 50_000)]);
            t.zone(2, "batt-thermal", &[("passive", 42_000), ("passive", 45_000)]);
            t.battery(370);
            t
        }
        fn zone(&self, n: u32, name: &str, trips: &[(&str, i32)]) {
            let d = self.0.path().join(format!("class/thermal/thermal_zone{n}"));
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("type"), format!("{name}\n")).unwrap();
            for (i, (kind, t)) in trips.iter().enumerate() {
                fs::write(d.join(format!("trip_point_{i}_type")), format!("{kind}\n")).unwrap();
                fs::write(d.join(format!("trip_point_{i}_temp")), format!("{t}\n")).unwrap();
            }
        }
        fn battery(&self, tenths: i32) {
            let d = self.0.path().join("class/power_supply/battery");
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("type"), "Battery\n").unwrap();
            fs::write(d.join("temp"), format!("{tenths}\n")).unwrap();
        }
        fn heat(&self) -> Heat {
            self.of(&[])
        }
        fn of(&self, board: &[String]) -> Heat {
            Heat::new(&Sys(self.0.path().into()), board, &self.0.path().join("everyday.json"))
        }
        fn trips(&self, n: u32) -> Vec<i32> {
            (0..4).map_while(|i| number(&self.0.path().join(format!("class/thermal/thermal_zone{n}/trip_point_{i}_temp")))).collect()
        }
    }

    #[test]
    fn only_the_board_gets_more_room_and_only_in_performance_mode() {
        let t = Tablet::new();
        let mut h = t.heat();
        h.look(Balanced);
        assert_eq!(t.trips(1), [80_000, 43_000, 46_000, 50_000]);
        h.look(Performance);
        assert_eq!(t.trips(1), [80_000, 51_000, 54_000, 58_000]);
        assert_eq!((t.trips(0), t.trips(2)), (vec![95_000, 100_000, 125_000], vec![42_000, 45_000]));
        h.look(Balanced);
        assert_eq!(t.trips(1), [80_000, 43_000, 46_000, 50_000]);
    }

    #[test]
    fn a_warm_battery_ends_it_until_it_is_cool_again() {
        let t = Tablet::new();
        let mut h = t.heat();
        h.look(Performance);
        t.battery(450);
        h.look(Performance);
        assert_eq!(t.trips(1)[1], 43_000);
        t.battery(430);
        h.look(Performance);
        assert!(!h.raised());
        t.battery(420);
        h.look(Performance);
        assert!(h.raised());
        // A battery that says nothing.
        fs::remove_file(t.0.path().join("class/power_supply/battery/temp")).unwrap();
        h.look(Performance);
        assert!(!h.raised());
    }

    #[test]
    fn a_new_service_knows_the_everyday_thresholds() {
        let t = Tablet::new();
        t.heat().look(Performance);
        let mut h = t.heat();
        assert!(h.raised());
        h.look(Performance);
        assert_eq!(t.trips(1)[3], 58_000);
        h.look(Balanced);
        assert_eq!(t.trips(1), [80_000, 43_000, 46_000, 50_000]);
    }

    #[test]
    fn a_known_board_goes_as_far_as_its_maker_does_in_every_mode() {
        let t = Tablet::new();
        let mut h = t.of(&["lenovo,baldur".into(), "qcom,kaanapali".into()]);
        for mode in [Performance, Balanced] {
            h.look(mode);
            assert_eq!(t.trips(1), [80_000, 56_000, 59_000, 63_000]);
        }
        t.battery(480);
        h.look(Balanced);
        assert!(h.raised());
        t.battery(500);
        h.look(Balanced);
        assert!(!h.raised());
        t.battery(470);
        h.look(Balanced);
        assert!(h.raised());
        h.look(PowerSaver);
        assert_eq!(t.trips(1)[1], 43_000);
    }

    #[test]
    fn a_high_row_stays_below_the_top() {
        let t = Tablet::new();
        t.zone(3, "skin-thermal", &[("passive", 50_000), ("passive", 55_000)]);
        t.heat().look(Performance);
        assert_eq!(t.trips(3), [53_000, 58_000]);
    }
}
