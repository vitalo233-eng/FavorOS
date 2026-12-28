//! Fans and temperatures of the computer in `/sys/class/hwmon`, and how a fan is taken from the
//! board and given back.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{Role, CPU, GPU, HOTTEST};

/// `/sys`, or a made-up one in tests.
#[derive(Debug, Clone)]
pub struct Sys(pub PathBuf);

impl Default for Sys {
    fn default() -> Self {
        Self("/sys".into())
    }
}

/// How a fan can be steered. In `pwmN_enable` the kernel's drivers agree on 0 for full speed, 1 for
/// a speed set by hand and 2 or more for the board's own control.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    /// Only its speed is told, if anything.
    None,
    /// Any speed. `shared`: one switch between hand and automatic for all fans of the chip.
    Duty { pwm: PathBuf, enable: Option<PathBuf>, shared: bool },
    /// Any speed, given in turns (Apple).
    Turns { target: PathBuf, enable: PathBuf, least: u32, most: u32 },
    /// The firmware takes a whole curve and follows it with its own sensor (ASUS laptops).
    Curve { stem: String, enable: PathBuf, points: usize },
    /// Automatic or full speed, nothing between.
    Switch { enable: PathBuf },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ability {
    None,
    Speed,
    /// The firmware chooses the sensor.
    OwnSensor,
    FullOnly,
}

impl Control {
    pub fn ability(&self) -> Ability {
        match self {
            Control::None => Ability::None,
            Control::Duty { .. } | Control::Turns { .. } => Ability::Speed,
            Control::Curve { .. } => Ability::OwnSensor,
            Control::Switch { .. } => Ability::FullOnly,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fan {
    /// Stays the same after a restart: chip, its place, number.
    pub id: String,
    pub chip: String,
    pub number: u32,
    pub label: Option<String>,
    pub role: Role,
    pub input: Option<PathBuf>,
    /// Turns per minute at most, when the chip tells it.
    pub most: Option<u32>,
    pub control: Control,
    /// Seconds after which the firmware takes the fan back when nobody writes (ThinkPad).
    pub watchdog: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Cpu,
    Gpu,
    Disk,
    Liquid,
    Board,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sensor {
    pub id: String,
    pub kind: Kind,
    pub chip: String,
    pub label: Option<String>,
    /// The most the part should be, °C.
    pub limit: f32,
    pub path: Option<PathBuf>,
    /// The device, to see whether it sleeps.
    pub power: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reading {
    Hot(f32),
    /// The device is switched off to save power: it needs no cooling, and is not woken.
    Asleep,
    Lost,
}

#[derive(Debug, Clone, Default)]
pub struct Found {
    pub fans: Vec<Fan>,
    pub sensors: Vec<Sensor>,
    /// A graphics card is here that steers fans of its own (Settings → Graphics).
    pub gpu_fan: bool,
}

pub fn text(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

pub fn number(p: &Path) -> Option<i64> {
    text(p)?.parse().ok()
}

pub fn put(p: &Path, value: impl std::fmt::Display) -> bool {
    fs::OpenOptions::new().write(true).truncate(true).open(p).and_then(|mut f| f.write_all(value.to_string().as_bytes())).is_ok()
}

fn mode_bits(p: &Path) -> u32 {
    fs::metadata(p).map_or(0, |m| m.permissions().mode())
}

fn writable(p: &Path) -> bool {
    mode_bits(p) & 0o200 != 0
}

struct Chip {
    dir: PathBuf,
    name: String,
    /// Where it sits, without what changes from start to start.
    id: String,
    device: Option<PathBuf>,
}

fn chips(sys: &Sys) -> Vec<Chip> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(sys.0.join("class/hwmon")).into_iter().flatten().flatten().map(|e| e.path()).collect();
    // hwmon2 before hwmon10.
    dirs.sort_by_key(|d| d.to_string_lossy().rsplit("hwmon").next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(u32::MAX));
    let mut seen: HashMap<String, u32> = HashMap::new();
    dirs.into_iter()
        .filter_map(|dir| {
            let name = text(&dir.join("name"))?;
            let device = fs::canonicalize(dir.join("device")).ok();
            let place = device.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            // «0003:1E71:2007.0005»: the last part counts connections.
            let place = match place.rsplit_once('.') {
                Some((head, tail)) if head.matches(':').count() == 2 && tail.len() == 4 => head.to_string(),
                _ => place,
            };
            let mut id = if place.is_empty() { name.clone() } else { format!("{name}@{place}") };
            let n = seen.entry(id.clone()).or_insert(0);
            *n += 1;
            if *n > 1 {
                id = format!("{id}#{n}");
            }
            Some(Chip { dir, name, id, device })
        })
        .collect()
}

/// `fan3_input` → 3.
fn numbers(dir: &Path, stem: &str, ends: &[&str]) -> Vec<u32> {
    let mut v: Vec<u32> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            let rest = n.strip_prefix(stem)?;
            ends.iter().find_map(|end| rest.strip_suffix(end)?.parse().ok())
        })
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

const CPU_CHIPS: [&str; 9] = ["k10temp", "zenpower", "coretemp", "k8temp", "via_cputemp", "cpu_thermal", "cpu-thermal", "soc_thermal", "x86_pkg_temp"];
const GPU_CHIPS: [&str; 5] = ["amdgpu", "nouveau", "radeon", "i915", "xe"];
/// Laptops and small computers: their fans cool the processor.
const LAPTOP_CHIPS: [&str; 16] = [
    "thinkpad", "dell_smm", "asus", "asus_custom_fan_curve", "hp", "acer", "gpdfan", "oxp_ec", "oxpec", "ayaneo_ec", "cros_ec", "system76_acpi", "uniwill",
    "applesmc", "msi_wmi_platform", "yogafan",
];

fn role(chip: &str, label: Option<&str>) -> Role {
    let l = label.unwrap_or_default().to_lowercase();
    if l.contains("pump") || l.contains("aio") {
        Role::Pump
    } else if l.contains("cpu") || l.contains("processor") || LAPTOP_CHIPS.contains(&chip) {
        Role::Cpu
    } else if ["cha", "case", "sys", "rear", "front"].iter().any(|w| l.starts_with(w)) {
        Role::Case
    } else {
        Role::Unknown
    }
}

fn control(c: &Chip, n: u32) -> Control {
    let at = |f: String| c.dir.join(f);
    let own = at(format!("pwm{n}_enable"));
    if c.name == "asus_custom_fan_curve" {
        let points = (1..=16).take_while(|k| writable(&at(format!("pwm{n}_auto_point{k}_temp")))).count();
        return if points >= 2 && writable(&own) { Control::Curve { stem: c.dir.join(format!("pwm{n}_auto_point")).to_string_lossy().into_owned(), enable: own, points } } else { Control::None };
    }
    let pwm = at(format!("pwm{n}"));
    if writable(&pwm) {
        let first = at("pwm1_enable".into());
        let (enable, shared) = match (writable(&own), writable(&first)) {
            (true, _) => (Some(own), false),
            (false, true) => (Some(first), true),
            _ => (None, false),
        };
        return Control::Duty { pwm, enable, shared };
    }
    if !writable(&own) {
        return Control::None;
    }
    let target = at(format!("fan{n}_target"));
    if let (true, Some(least), Some(most)) = (writable(&target), number(&at(format!("fan{n}_min"))), number(&at(format!("fan{n}_max")))) {
        if 0 <= least && least < most {
            return Control::Turns { target, enable: own, least: least as u32, most: most as u32 };
        }
    }
    // Only these two are known to take 0 as full speed without a speed beside it.
    if matches!(c.name.as_str(), "asus" | "hp") {
        return Control::Switch { enable: own };
    }
    Control::None
}

fn fans_of(c: &Chip, all: &[Chip]) -> Vec<Fan> {
    let curve = "asus_custom_fan_curve";
    // Its speeds are told by another chip.
    let speeds = if c.name == curve { all.iter().find(|o| o.name == "asus").unwrap_or(c) } else { c };
    let ends: &[&str] = if c.name == curve { &["_enable"] } else { &["", "_enable"] };
    let mut all_numbers = numbers(&c.dir, "pwm", ends);
    all_numbers.extend(numbers(&c.dir, "fan", &["_input"]));
    all_numbers.sort_unstable();
    all_numbers.dedup();
    let doubled = |n: u32| c.name == "asus" && all.iter().any(|o| o.name == curve && o.dir.join(format!("pwm{n}_enable")).exists());
    all_numbers
        .into_iter()
        .filter(|n| !doubled(*n))
        .filter_map(|n| {
            let input = Some(speeds.dir.join(format!("fan{n}_input"))).filter(|p| p.exists());
            let control = control(c, n);
            if input.is_none() && control == Control::None {
                return None;
            }
            let label = text(&speeds.dir.join(format!("fan{n}_label")));
            Some(Fan {
                id: format!("{}/fan{n}", c.id),
                chip: c.name.clone(),
                number: n,
                role: role(&c.name, label.as_deref()),
                label,
                input,
                most: number(&speeds.dir.join(format!("fan{n}_max"))).filter(|m| *m > 0).map(|m| m as u32),
                control,
                watchdog: c.device.as_ref().map(|d| d.join("driver/fan_watchdog")).filter(|p| writable(p)),
            })
        })
        .collect()
}

fn kind(chip: &str, label: &str) -> Kind {
    let l = label.to_lowercase();
    if CPU_CHIPS.contains(&chip) {
        Kind::Cpu
    } else if GPU_CHIPS.contains(&chip) || l == "gpu" {
        Kind::Gpu
    } else if matches!(chip, "nvme" | "drivetemp") {
        Kind::Disk
    } else if ["coolant", "liquid", "water"].iter().any(|w| l.contains(w)) {
        Kind::Liquid
    } else if l == "cpu" || l == "cpu temperature" {
        Kind::Cpu
    } else {
        Kind::Board
    }
}

fn sensors_of(c: &Chip) -> Vec<Sensor> {
    let of_supply = c.device.as_ref().is_some_and(|d| d.to_string_lossy().contains("/power_supply/"));
    if of_supply || c.name.starts_with("iwlwifi") || c.name.starts_with("mt79") || c.name.starts_with("ath1") {
        return Vec::new();
    }
    let mut out: Vec<Sensor> = numbers(&c.dir, "temp", &["_input"])
        .into_iter()
        .filter_map(|n| {
            let label = text(&c.dir.join(format!("temp{n}_label")));
            let l = label.as_deref().unwrap_or_default();
            // One number for the processor and one for a drive, not one for each part of it.
            if (c.name == "coretemp" && !l.starts_with("Package")) || (c.name == "k10temp" && l.starts_with("Tccd")) || (c.name == "nvme" && !l.is_empty() && l != "Composite") {
                return None;
            }
            let kind = kind(&c.name, l);
            let told = number(&c.dir.join(format!("temp{n}_crit"))).map(|m| m as f32 / 1000.0);
            Some(Sensor {
                id: format!("{}/temp{n}", c.id),
                limit: limit(kind, told),
                kind,
                chip: c.name.clone(),
                label: match kind {
                    Kind::Disk => c.device.as_ref().and_then(|d| text(&d.join("model")).or_else(|| text(&d.join("device/model")))).or(label),
                    _ => label,
                },
                path: Some(c.dir.join(format!("temp{n}_input"))),
                power: c.device.clone(),
            })
        })
        .collect();
    if c.name == "k10temp" && out.iter().any(|s| s.label.as_deref() == Some("Tdie")) {
        out.retain(|s| s.label.as_deref() != Some("Tctl"));
    }
    out
}

/// A little below what the part calls critical, and never past what is usual for its kind.
pub fn limit(kind: Kind, told: Option<f32>) -> f32 {
    let usual = match kind {
        Kind::Cpu | Kind::Gpu => 95.0,
        Kind::Disk => 75.0,
        Kind::Liquid => 55.0,
        Kind::Board => 95.0,
    };
    told.filter(|t| (45.0..=120.0).contains(t)).map_or(if kind == Kind::Cpu { 90.0 } else { usual }, |t| (t - 5.0).min(usual))
}

pub fn scan(sys: &Sys) -> Found {
    let chips = chips(sys);
    let mut found = Found::default();
    for c in &chips {
        if GPU_CHIPS.contains(&c.name.as_str()) {
            found.gpu_fan |= c.dir.join("fan1_input").exists();
        } else {
            found.fans.extend(fans_of(c, &chips));
        }
        found.sensors.extend(sensors_of(c));
    }
    for (place, dir) in nvidia(sys) {
        found.gpu_fan = true;
        found.sensors.push(Sensor {
            id: format!("nvidia@{place}"),
            kind: Kind::Gpu,
            chip: "nvidia".into(),
            label: Some("NVIDIA".into()),
            limit: limit(Kind::Gpu, None),
            path: None,
            power: Some(dir),
        });
    }
    found
}

/// Cards of NVIDIA's own driver, which tells nothing in `/sys`: address and folder.
fn nvidia(sys: &Sys) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = fs::read_dir(sys.0.join("bus/pci/drivers/nvidia"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(':') && text(&e.path().join("class")).is_some_and(|c| c.starts_with("0x03")))
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    v.sort();
    v
}

impl Sensor {
    pub fn asleep(&self) -> bool {
        self.power.as_ref().is_some_and(|d| text(&d.join("power/runtime_status")).as_deref() == Some("suspended"))
    }

    pub fn read(&self) -> Reading {
        let Some(p) = &self.path else { return Reading::Lost };
        if matches!(self.kind, Kind::Gpu | Kind::Disk) && self.asleep() {
            return Reading::Asleep;
        }
        // An input nothing is wired to says −60, 0 or 127.
        match number(p).map(|m| m as f32 / 1000.0) {
            Some(t) if t > 1.0 && t < 126.0 => Reading::Hot(t),
            _ => Reading::Lost,
        }
    }
}

/// The sensor that stands for the whole processor.
pub fn cpu(sensors: &[Sensor]) -> Option<&Sensor> {
    let first = |f: &dyn Fn(&&Sensor) -> bool| sensors.iter().find(f);
    first(&|s| CPU_CHIPS.contains(&s.chip.as_str())).or_else(|| first(&|s| s.kind == Kind::Cpu)).or_else(|| first(&|s| s.chip == "acpitz"))
}

/// Graphics cards; one sensor each, the hottest place first where there are several.
pub fn gpus(sensors: &[Sensor]) -> Vec<&Sensor> {
    let mut out: Vec<&Sensor> = Vec::new();
    for s in sensors.iter().filter(|s| s.kind == Kind::Gpu) {
        match out.iter_mut().find(|o| o.power.is_some() && o.power == s.power) {
            Some(o) if s.label.as_deref() == Some("junction") => *o = s,
            Some(_) => {}
            None => out.push(s),
        }
    }
    out
}

/// The sensors behind a choice of a curve that is not a mix.
pub fn behind<'a>(choice: &str, sensors: &'a [Sensor]) -> Vec<&'a Sensor> {
    match choice {
        CPU => cpu(sensors).into_iter().collect(),
        GPU => gpus(sensors),
        HOTTEST => cpu(sensors).into_iter().chain(gpus(sensors)).collect(),
        id => sensors.iter().filter(|s| s.id == id).collect(),
    }
}

/// How to give a fan back: written down before it is taken, and done in this order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Back {
    /// The board steers it again.
    pub automatic: bool,
    pub writes: Vec<(PathBuf, String)>,
}

impl Back {
    pub fn give(&self) -> bool {
        self.writes.iter().fold(true, |ok, (p, v)| put(p, v) && ok)
    }
}

pub fn duty_to_raw(duty: f32) -> u8 {
    (duty.clamp(0.0, 100.0) * 2.55).round() as u8
}

impl Fan {
    pub fn rpm(&self) -> Option<u32> {
        number(self.input.as_ref()?).filter(|n| (0..=30_000).contains(n)).map(|n| n as u32)
    }

    /// The speed the chip has set now, in percent.
    pub fn duty(&self) -> Option<u8> {
        match &self.control {
            Control::Duty { pwm, .. } => number(pwm).filter(|v| (0..=255).contains(v)).map(|v| (v as f32 / 2.55).round() as u8),
            Control::Turns { target, least, most, .. } => {
                number(target).map(|t| ((t as f32 - *least as f32) * 100.0 / (*most - *least) as f32).clamp(0.0, 100.0).round() as u8)
            }
            _ => None,
        }
    }

    fn enable(&self) -> Option<&PathBuf> {
        match &self.control {
            Control::None => None,
            Control::Duty { enable, .. } => enable.as_ref(),
            Control::Turns { enable, .. } | Control::Curve { enable, .. } | Control::Switch { enable } => Some(enable),
        }
    }

    /// How it is given back, from how it stands before it is taken.
    pub fn back(&self) -> Back {
        let speed = |p: &PathBuf| number(p).map(|v| (p.clone(), v.to_string()));
        let Some(enable) = self.enable() else {
            // Nothing automatic to go back to: the speed it had.
            let Control::Duty { pwm, .. } = &self.control else { return Back::default() };
            return Back { automatic: false, writes: vec![speed(pwm).unwrap_or((pwm.clone(), "255".into()))] };
        };
        let was = number(enable);
        match (&self.control, was) {
            // Some chips do not tell (Dell): 2 is automatic for all of them.
            (_, None) | (Control::Curve { .. } | Control::Switch { .. } | Control::Turns { .. }, _) => Back { automatic: true, writes: vec![(enable.clone(), "2".into())] },
            (Control::Duty { pwm, .. }, Some(1)) => {
                Back { automatic: false, writes: std::iter::once((enable.clone(), "1".into())).chain(speed(pwm)).collect() }
            }
            (_, Some(v)) => Back { automatic: v >= 2, writes: vec![(enable.clone(), v.to_string())] },
        }
    }

    /// When something is wrong: what is safest without watching over it.
    pub fn safest(&self, back: &Back) -> Back {
        if back.automatic {
            return back.clone();
        }
        let full = match &self.control {
            Control::Duty { pwm, enable, .. } => enable.iter().map(|e| (e.clone(), "1".to_string())).chain([(pwm.clone(), "255".into())]).collect(),
            _ => back.writes.clone(),
        };
        Back { automatic: false, writes: full }
    }

    /// Puts the fan under our hand. Speed follows at once: some chips turn it up themselves here,
    /// others keep the last one.
    pub fn take(&self) -> bool {
        match &self.control {
            Control::Duty { enable: Some(e), .. } | Control::Turns { enable: e, .. } => number(e) == Some(1) || put(e, 1),
            Control::Duty { enable: None, .. } | Control::Curve { .. } | Control::Switch { .. } => true,
            Control::None => false,
        }
    }

    /// Is it still ours? A chip that does not tell is believed.
    pub fn ours(&self, full: bool) -> bool {
        let want = if full && matches!(self.control, Control::Switch { .. }) { 0 } else { 1 };
        self.enable().and_then(|e| number(e)).is_none_or(|v| v == want)
    }

    /// Sets a speed; `true` when the chip took it. Laptops know only a few steps: a speed above
    /// zero does not become a standstill by rounding.
    pub fn set(&self, duty: f32) -> bool {
        match &self.control {
            Control::Duty { pwm, .. } => {
                let mut raw = duty_to_raw(duty);
                loop {
                    if !put(pwm, raw) {
                        return false;
                    }
                    if raw == 0 || raw == 255 || number(pwm) != Some(0) {
                        return true;
                    }
                    raw = raw.saturating_add(26);
                }
            }
            Control::Turns { target, least, most, .. } => put(target, least + ((most - least) as f32 * duty.clamp(0.0, 100.0) / 100.0) as u32),
            Control::Switch { enable } => duty >= 99.5 && put(enable, 0),
            Control::Curve { .. } | Control::None => false,
        }
    }

    /// Hands a curve to the firmware.
    pub fn upload(&self, at: impl Fn(f32) -> f32) -> bool {
        let Control::Curve { stem, enable, points } = &self.control else { return false };
        (0..*points).all(|k| {
            let t = 30.0 + 65.0 * k as f32 / (*points - 1) as f32;
            put(Path::new(&format!("{stem}{}_temp", k + 1)), t.round() as u8) && put(Path::new(&format!("{stem}{}_pwm", k + 1)), duty_to_raw(at(t)))
        }) && put(enable, 1)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A made-up `/sys`.
    pub struct Fake(pub tempfile::TempDir);

    impl Fake {
        pub fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }
        pub fn sys(&self) -> Sys {
            Sys(self.0.path().into())
        }
        pub fn chip(&self, n: u32, name: &str, device: &str, files: &[(&str, &str)]) -> PathBuf {
            let dir = self.0.path().join(format!("class/hwmon/hwmon{n}"));
            let dev = self.0.path().join("devices").join(device);
            fs::create_dir_all(&dir).unwrap();
            fs::create_dir_all(&dev).unwrap();
            let _ = std::os::unix::fs::symlink(&dev, dir.join("device"));
            fs::write(dir.join("name"), name).unwrap();
            for (f, v) in files {
                fs::write(dir.join(f), v).unwrap();
                let read_only = f.ends_with("_input") || f.ends_with("_label") || f.ends_with("_max");
                fs::set_permissions(dir.join(f), fs::Permissions::from_mode(if read_only { 0o444 } else { 0o644 })).unwrap();
            }
            dir
        }
    }

    #[test]
    fn a_board_a_card_and_a_drive() {
        let f = Fake::new();
        f.chip(
            4,
            "nct6798",
            "nct6775.656",
            &[("pwm1", "120"), ("pwm1_enable", "5"), ("fan1_input", "900"), ("pwm2", "77"), ("pwm2_enable", "5"), ("fan2_input", "1300"), ("fan3_input", "0"), ("temp1_input", "31000"), ("temp1_label", "SYSTIN"), ("temp2_input", "-60000")],
        );
        f.chip(10, "coretemp", "coretemp.0", &[("temp1_input", "44000"), ("temp1_label", "Package id 0"), ("temp1_crit", "100000"), ("temp2_input", "41000"), ("temp2_label", "Core 0")]);
        f.chip(2, "amdgpu", "0000:03:00.0", &[("pwm1", "50"), ("pwm1_enable", "2"), ("fan1_input", "0"), ("temp1_input", "40000"), ("temp1_label", "edge"), ("temp2_input", "47000"), ("temp2_label", "junction")]);
        let r = scan(&f.sys());
        assert_eq!(r.fans.iter().map(|f| (f.id.as_str(), f.control.ability(), f.rpm(), f.duty())).collect::<Vec<_>>(), [
            ("nct6798@nct6775.656/fan1", Ability::Speed, Some(900), Some(47)),
            ("nct6798@nct6775.656/fan2", Ability::Speed, Some(1300), Some(30)),
            ("nct6798@nct6775.656/fan3", Ability::None, Some(0), None),
        ]);
        assert!(r.gpu_fan, "the card's fan belongs to Graphics");
        assert_eq!(r.sensors.len(), 5, "cores are not listed one by one");
        assert_eq!(cpu(&r.sensors).unwrap().read(), Reading::Hot(44.0));
        assert_eq!(cpu(&r.sensors).unwrap().limit, 95.0);
        let hot = behind(HOTTEST, &r.sensors);
        assert_eq!(hot.iter().map(|s| s.label.as_deref().unwrap()).collect::<Vec<_>>(), ["Package id 0", "junction"]);
        assert_eq!(behind("nct6798@nct6775.656/temp2", &r.sensors)[0].read(), Reading::Lost);
    }

    #[test]
    fn names_stay_when_the_numbers_change() {
        let ids = |a: u32, b: u32, tail: &str| {
            let f = Fake::new();
            f.chip(a, "nzxtsmart2", &format!("0003:1E71:2009.{tail}"), &[("fan1_input", "5"), ("fan1_label", "FAN 1")]);
            f.chip(b, "x53", "0003:1E71:2007.0001", &[("fan1_input", "5"), ("fan1_label", "Pump speed"), ("pwm1", "9")]);
            let mut v: Vec<(String, Role)> = scan(&f.sys()).fans.into_iter().map(|f| (f.id, f.role)).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        assert_eq!(ids(1, 2, "0004"), ids(7, 3, "000A"));
        assert_eq!(ids(1, 2, "0004")[1], ("x53@0003:1E71:2007/fan1".into(), Role::Pump));
        // Two of the same.
        let f = Fake::new();
        f.chip(1, "nzxtsmart2", "0003:1E71:2009.0001", &[("fan1_input", "5")]);
        f.chip(2, "nzxtsmart2", "0003:1E71:2009.0002", &[("fan1_input", "5")]);
        let v = scan(&f.sys()).fans;
        assert_ne!(v[0].id, v[1].id);
    }

    #[test]
    fn a_fan_goes_back_to_how_it_was() {
        let f = Fake::new();
        let d = f.chip(1, "it8688", "it87.1", &[("pwm1", "90"), ("pwm1_enable", "2"), ("pwm2", "60"), ("pwm2_enable", "1"), ("pwm3", "10"), ("pwm3_enable", "0")]);
        let fans = scan(&f.sys()).fans;
        let backs: Vec<Back> = fans.iter().map(Fan::back).collect();
        assert_eq!(backs.iter().map(|b| b.automatic).collect::<Vec<_>>(), [true, false, false]);
        for x in &fans {
            assert!(x.take() && x.set(50.0) && x.ours(false));
        }
        let now = |n: &str| text(&d.join(n)).unwrap();
        assert_eq!((now("pwm1"), now("pwm1_enable")), ("128".into(), "1".into()));
        assert!(backs.iter().all(Back::give));
        assert_eq!((now("pwm1_enable"), now("pwm2_enable"), now("pwm2"), now("pwm3_enable")), ("2".into(), "1".into(), "60".into(), "0".into()));
        // In trouble a fan nobody steers goes to full speed.
        assert!(fans[1].safest(&backs[1]).give() && fans[0].safest(&backs[0]).give());
        assert_eq!((now("pwm2"), now("pwm1_enable")), ("255".into(), "2".into()));
    }

    #[test]
    fn laptops() {
        let f = Fake::new();
        // Tells speeds in one place and takes curves in another.
        f.chip(1, "asus", "asus-nb-wmi", &[("fan1_input", "2200"), ("fan1_label", "cpu_fan"), ("pwm1_enable", "2"), ("fan2_input", "2300"), ("fan2_label", "gpu_fan")]);
        let files: Vec<(String, &str)> = [1, 2].iter().flat_map(|n| (1..=8).flat_map(move |k| [(format!("pwm{n}_auto_point{k}_temp"), "40"), (format!("pwm{n}_auto_point{k}_pwm"), "0")]).chain([(format!("pwm{n}_enable"), "2")])).collect();
        let files: Vec<(&str, &str)> = files.iter().map(|(a, b)| (a.as_str(), *b)).collect();
        let d = f.chip(2, "asus_custom_fan_curve", "asus-nb-wmi", &files);
        let r = scan(&f.sys());
        assert_eq!(r.fans.iter().map(|f| (f.control.ability(), f.rpm(), f.role)).collect::<Vec<_>>(), [(Ability::OwnSensor, Some(2200), Role::Cpu), (Ability::OwnSensor, Some(2300), Role::Cpu)]);
        assert!(r.fans[0].upload(|t| t));
        let n = |s: &str| text(&d.join(s)).unwrap();
        assert_eq!((n("pwm1_auto_point1_temp"), n("pwm1_auto_point8_temp"), n("pwm1_auto_point8_pwm"), n("pwm1_enable")), ("30".into(), "95".into(), "242".into(), "1".into()));
        assert_eq!(r.fans[0].back().writes[0].1, "2");
        // One switch for both fans; automatic or full only; Apple's turns.
        let f = Fake::new();
        f.chip(1, "hp", "hp-wmi", &[("pwm1", "0"), ("pwm1_enable", "2"), ("fan1_input", "0"), ("pwm2", "0"), ("fan2_input", "0")]);
        f.chip(2, "asus", "asus-nb-wmi", &[("pwm1_enable", "2"), ("fan1_input", "10")]);
        f.chip(3, "applesmc", "applesmc.768", &[("pwm1_enable", "2"), ("fan1_target", "2000"), ("fan1_min", "2000"), ("fan1_max", "6000"), ("fan1_input", "10")]);
        let r = scan(&f.sys());
        assert!(matches!(&r.fans[1].control, Control::Duty { shared: true, enable: Some(e), .. } if e.ends_with("pwm1_enable")));
        assert_eq!(r.fans[2].control.ability(), Ability::FullOnly);
        assert!(!r.fans[2].set(60.0) && r.fans[2].set(100.0) && r.fans[2].ours(true));
        assert!(r.fans[3].take() && r.fans[3].set(50.0));
        assert_eq!((number(&f.0.path().join("class/hwmon/hwmon3/fan1_target")), r.fans[3].duty()), (Some(4000), Some(50)));
    }
}
