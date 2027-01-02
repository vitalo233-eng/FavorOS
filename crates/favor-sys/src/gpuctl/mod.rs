//! Tuning of graphics cards: what a card is, what it does now, what may be set on it and the
//! setting itself. AMD (amdgpu), Intel (i915, xe), NVIDIA (NVML) and Adreno (msm, devfreq).
//!
//! What may be set and its limits come from the driver; what it does not tell is not offered.
//! Reading works for everybody, writing needs root: the service `favor-power --gpu` does it.
//!
//! How the drivers of AMD, Intel and NVIDIA want to be asked, and in which order, was learnt from
//! LACT (https://github.com/ilya-zlobintsev/LACT, MIT, Copyright (c) 2023 Ilya Zlobintsev).

mod adreno;
mod amd;
mod intel;
mod load;
mod nvidia;
pub mod store;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub use nvidia::rest as rest_nvidia;

/// Points of a fan curve, for every card.
pub const CURVE_POINTS: usize = 5;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Info {
    /// Names the card in the settings: model, maker of the board and place.
    pub key: String,
    /// `vvvv:dddd`, as in `favor_config::gpu::Gpu::id`.
    pub id: String,
    /// `0000:01:00.0`; empty for a card inside a mobile chip.
    pub slot: String,
    pub driver: String,
    pub driver_version: String,
    pub vbios: String,
    /// The fastest link the card and the board agree on.
    pub pcie: String,
}

/// What the card does now. What it does not tell stays `None`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Live {
    /// The card is switched off to save power; it is not asked anything, that would wake it.
    pub asleep: bool,
    pub load: Option<f32>,
    pub mem_load: Option<f32>,
    pub core_mhz: Option<u32>,
    pub mem_mhz: Option<u32>,
    /// Place on the card («edge», «junction», «mem»…; empty: the card tells one) and °C.
    pub temps: Vec<(String, f32)>,
    pub power_w: Option<f32>,
    pub vram_used: Option<u64>,
    pub vram_total: Option<u64>,
    pub fan_pct: Option<f32>,
    pub fan_rpm: Option<u32>,
    pub voltage_mv: Option<u32>,
    pub pcie: String,
    /// What holds the card back.
    pub held_by: Vec<Brake>,
    /// The clock the core really ran at under load, where it can differ from the one that is set.
    #[serde(default)]
    pub real_mhz: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Brake {
    Power,
    Heat,
    /// Too little voltage for the clock: the core slows itself down.
    Voltage,
}

/// One number that can be set. Names: `power` (W), `core_min`, `core_max`, `mem_min`, `mem_max`,
/// `core_offset`, `mem_offset` (MHz), `voltage` (mV, added), `curve<N>_mv` (point of the voltage
/// curve), for old Radeons `core<N>_mhz`, `core<N>_mv`, `mem<N>_mhz`, `mem<N>_mv`, and for Adreno
/// `core<N>_mhz`, `core<N>_level` (a number of the chip's power controller that stands for a voltage).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Knob {
    pub name: String,
    pub now: i32,
    pub factory: i32,
    pub min: i32,
    pub max: i32,
    /// The only values there are, rising; empty: every one between the limits.
    #[serde(default)]
    pub stops: Vec<i32>,
    /// A wrong value can hang the card.
    #[serde(default)]
    pub risky: bool,
}

impl Knob {
    /// `None` when the driver's limits leave nothing to choose or do not hold its own value.
    fn new(name: &str, now: i32, (min, max): (i32, i32), risky: bool) -> Option<Self> {
        (min < max && (min..=max).contains(&now)).then(|| Knob { name: name.into(), now, factory: now, min, max, stops: vec![], risky })
    }

    pub fn takes(&self, v: i32) -> bool {
        (self.min..=self.max).contains(&v) && (self.stops.is_empty() || self.stops.contains(&v))
    }

    pub fn nearest(&self, v: i32) -> i32 {
        self.stops.iter().copied().min_by_key(|s| (s - v).abs()).unwrap_or(v.clamp(self.min, self.max))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FanCaps {
    /// °C and percent a point may have.
    pub temp: (i32, i32),
    pub speed: (i32, i32),
    /// The fan may stop while the card is cool: now, when that can be chosen.
    pub stops: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Caps {
    pub knobs: Vec<Knob>,
    /// How eagerly the clocks rise: words of the driver, the first one is its own choice.
    pub modes: Vec<String>,
    pub mode: String,
    /// What the card is prepared for (AMD): number and word of the driver; the first is its own.
    pub workloads: Vec<(u32, String)>,
    pub workload: Option<u32>,
    pub fan: Option<FanCaps>,
    /// An AMD card whose driver was started without tuning.
    pub locked: bool,
}

impl Caps {
    pub fn knob(&self, name: &str) -> Option<&Knob> {
        self.knobs.iter().find(|k| k.name == name)
    }

    pub fn nothing(&self) -> bool {
        self.knobs.is_empty() && self.modes.is_empty() && self.workloads.is_empty() && self.fan.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fan {
    Fixed(i32),
    /// °C and percent, [`CURVE_POINTS`] of them.
    Curve(Vec<(i32, i32)>),
}

impl Fan {
    /// Percent at a temperature: straight lines between the points.
    pub fn at(&self, temp: f32) -> f32 {
        let p = match self {
            Fan::Fixed(v) => return *v as f32,
            Fan::Curve(p) => p,
        };
        let (Some(first), Some(last)) = (p.first(), p.last()) else { return 100.0 };
        if temp <= first.0 as f32 {
            return first.1 as f32;
        }
        p.windows(2)
            .find(|w| temp <= w[1].0 as f32)
            .map_or(last.1 as f32, |w| {
                let part = (temp - w[0].0 as f32) / (w[1].0 - w[0].0).max(1) as f32;
                w[0].1 as f32 + part * (w[1].1 - w[0].1) as f32
            })
    }
}

/// Changes against the factory settings: what is not here is as the maker set it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tuning {
    pub knobs: BTreeMap<String, i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workload: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fan: Option<Fan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fan_stops: Option<bool>,
}

impl Tuning {
    pub fn is_factory(&self) -> bool {
        *self == Tuning::default()
    }

    /// Leaves out what equals the factory settings.
    pub fn tidy(mut self, caps: &Caps) -> Self {
        self.knobs.retain(|n, v| caps.knob(n).is_none_or(|k| k.factory != *v));
        self.mode = self.mode.filter(|m| caps.modes.first() != Some(m));
        self.workload = self.workload.filter(|w| caps.workloads.first().map(|f| f.0) != Some(*w));
        self
    }

    /// Everything here is something the card offers, within its limits.
    pub fn fits(&self, caps: &Caps) -> bool {
        let value = |n: &str| self.knobs.get(n).copied().or_else(|| caps.knob(n).map(|k| k.factory));
        let ordered = |a: &str, b: &str| match (value(a), value(b)) {
            (Some(a), Some(b)) => a <= b,
            _ => true,
        };
        let fan = match (&self.fan, &caps.fan) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(Fan::Fixed(v)), Some(c)) => (c.speed.0..=c.speed.1).contains(v),
            (Some(Fan::Curve(p)), Some(c)) => {
                p.len() == CURVE_POINTS
                    && p.iter().all(|(t, s)| (c.temp.0..=c.temp.1).contains(t) && (c.speed.0..=c.speed.1).contains(s))
                    && p.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 <= w[1].1)
            }
        };
        let rising = |kind: &str, unit: &str| {
            let v: Vec<i32> = (0..16).map_while(|i| value(&format!("{kind}{i}_{unit}"))).collect();
            v.windows(2).all(|w| w[0] <= w[1])
        };
        self.knobs.iter().all(|(n, v)| caps.knob(n).is_some_and(|k| k.takes(*v)))
            && ordered("core_min", "core_max")
            && ordered("mem_min", "mem_max")
            && [("core", "mhz"), ("core", "mv"), ("core", "level"), ("mem", "mhz"), ("mem", "mv")].iter().all(|(k, u)| rising(k, u))
            && self.mode.as_ref().is_none_or(|m| caps.modes.contains(m))
            && self.workload.is_none_or(|w| caps.workloads.iter().any(|c| c.0 == w))
            // The driver takes a workload only while the clocks are not held.
            && !(self.workload.is_some() && self.mode.is_some())
            && (self.fan_stops.is_none() || caps.fan.as_ref().is_some_and(|f| f.stops.is_some()))
            && fan
    }

    /// Going from `was` to this can hang or overheat the card: it is tried first.
    pub fn is_risky(&self, was: &Tuning, caps: &Caps) -> bool {
        self.knobs.iter().any(|(n, v)| {
            was.knobs.get(n) != Some(v) && caps.knob(n).is_some_and(|k| k.risky || (n == "power" && *v > k.factory))
        }) || (self.fan.is_some() && self.fan != was.fan)
    }
}

pub trait Card: Send {
    fn info(&self) -> &Info;
    fn live(&mut self) -> Live;
    fn caps(&mut self) -> Caps;
    /// Sets the card to exactly this: what is not named goes back to the factory settings.
    /// `t` was checked with [`Tuning::fits`].
    fn apply(&mut self, t: &Tuning) -> Result<(), String>;
    /// The core slows itself down for want of voltage.
    fn starved(&mut self) -> bool {
        false
    }
    /// One step of a fan curve that the card cannot follow by itself. `Ok(false)`: there is none.
    fn turn_fan(&mut self) -> Result<bool, String> {
        Ok(false)
    }
    /// Gives a fan that was led by [`Card::turn_fan`] back to the card.
    fn free_fan(&mut self) {}
}

/// Where the cards are looked for, and what must outlive the service but not the computer's run.
#[derive(Debug)]
pub struct Env {
    pub sys: PathBuf,
    pub proc: PathBuf,
    /// Factory values that the driver tells only until they are changed.
    pub originals: PathBuf,
    pub nvidia: bool,
    /// Everything written, for the tests.
    pub written: Mutex<Vec<(String, String)>>,
}

impl Default for Env {
    fn default() -> Self {
        Env {
            sys: "/sys".into(),
            proc: "/proc".into(),
            originals: "/run/favor-gpu/originals.json".into(),
            nvidia: true,
            written: Mutex::default(),
        }
    }
}

impl Env {
    fn write(&self, p: &Path, text: &str) -> Result<(), String> {
        if cfg!(test) {
            if let Ok(mut w) = self.written.lock() {
                w.push((p.file_name().unwrap_or_default().to_string_lossy().into_owned(), text.into()));
            }
            // A table of the driver is a conversation, not a file.
            if ["pp_od_clk_voltage", "fan_curve"].iter().any(|n| p.ends_with(n)) {
                return Ok(());
            }
        }
        fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(p)
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .map_err(|e| format!("{} ← {}: {e}", p.display(), text.trim()))
    }

    fn all_originals(&self) -> BTreeMap<String, BTreeMap<String, i32>> {
        text(&self.originals).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Puts the values the card had before the first change into `factory`.
    fn with_originals(&self, key: &str, mut knobs: Vec<Knob>) -> Vec<Knob> {
        if let Some(o) = self.all_originals().get(key) {
            for k in &mut knobs {
                k.factory = o.get(&k.name).copied().unwrap_or(k.factory);
            }
        }
        knobs
    }

    /// Remembers them, once, before the first change.
    fn keep_originals(&self, key: &str, knobs: &[Knob]) -> Result<(), String> {
        if self.all_originals().contains_key(key) {
            return Ok(());
        }
        self.remember(key, Some(knobs.iter().map(|k| (k.name.clone(), k.now)).collect()))
    }

    /// Keeps numbers until the computer is restarted; `None` forgets them.
    fn remember(&self, key: &str, what: Option<BTreeMap<String, i32>>) -> Result<(), String> {
        let mut all = self.all_originals();
        match what {
            Some(w) => all.insert(key.into(), w),
            None => all.remove(key),
        };
        let save = || -> std::io::Result<()> {
            if let Some(d) = self.originals.parent() {
                fs::create_dir_all(d)?;
            }
            let tmp = self.originals.with_extension("tmp");
            fs::write(&tmp, serde_json::to_string(&all)?)?;
            fs::rename(tmp, &self.originals)
        };
        save().map_err(|e| format!("{}: {e}", self.originals.display()))
    }

    /// The service leads the fan of this card: should it die, the next one gives the fan back.
    fn led(&self, key: &str, on: bool) -> Result<(), String> {
        if self.is_led(key) == on {
            return Ok(());
        }
        self.remember(&format!("{key} fan"), on.then(BTreeMap::new))
    }

    /// The service has set something on this card since the computer was started.
    pub fn touched(&self, key: &str) -> bool {
        self.all_originals().contains_key(key)
    }

    fn is_led(&self, key: &str) -> bool {
        self.all_originals().contains_key(&format!("{key} fan"))
    }
}

/// A small text file; amdgpu pads some of its tables with zero bytes.
fn text(p: &Path) -> Option<String> {
    let t = String::from_utf8_lossy(&fs::read(p).ok()?).replace('\0', "");
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_string())
}

fn num<T: std::str::FromStr>(p: &Path) -> Option<T> {
    text(p)?.parse().ok()
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

/// The folder with the sensors of a card.
fn hwmon(dev: &Path) -> Option<PathBuf> {
    let d = dev.join("hwmon");
    names(&d).into_iter().find(|n| n.starts_with("hwmon")).map(|n| d.join(n))
}

/// Temperatures of a hwmon folder by their names.
fn temps(mon: &Path) -> Vec<(String, f32)> {
    (1..=8)
        .filter_map(|i| {
            let v: f32 = num(&mon.join(format!("temp{i}_input")))?;
            Some((text(&mon.join(format!("temp{i}_label"))).unwrap_or_default(), v / 1000.0))
        })
        .collect()
}

/// «16.0 GT/s PCIe» and 16 → «PCIe 4.0 ×16».
fn link(speed: &str, width: &str) -> String {
    let gen = match speed.split_whitespace().next().unwrap_or_default() {
        "2.5" => "1.1",
        "5" | "5.0" => "2.0",
        "8" | "8.0" => "3.0",
        "16" | "16.0" => "4.0",
        "32" | "32.0" => "5.0",
        "64" | "64.0" => "6.0",
        _ => return String::new(),
    };
    match width.trim().parse::<u32>() {
        Ok(w) if (1..=32).contains(&w) => format!("PCIe {gen} ×{w}"),
        _ => String::new(),
    }
}

/// The link now and at best. The card's own bridges (Radeon, Arc) show a link that never changes:
/// the one to the board is at the topmost bridge of the same maker.
fn links(dev: &Path) -> (String, String) {
    let mut at = fs::canonicalize(dev).unwrap_or_else(|_| dev.into());
    let maker = text(&at.join("vendor"));
    while let Some(up) = at.parent().filter(|u| maker.is_some() && text(&u.join("vendor")) == maker && u.join("current_link_speed").exists()) {
        // The root port of an Intel or AMD board belongs to the board.
        if up.parent().is_none_or(|p| text(&p.join("vendor")).is_none()) {
            break;
        }
        at = up.into();
    }
    let of = |kind: &str| link(&text(&at.join(format!("{kind}_link_speed"))).unwrap_or_default(), &text(&at.join(format!("{kind}_link_width"))).unwrap_or_default());
    (of("current"), of("max"))
}

fn asleep(dev: &Path) -> bool {
    text(&dev.join("power/runtime_status")).is_some_and(|s| s == "suspended")
}

/// The cards of this computer. `known`: found before; those still there stay as they are.
pub fn find(env: &std::sync::Arc<Env>, known: Vec<Box<dyn Card>>) -> Vec<Box<dyn Card>> {
    let mut known = known;
    let drm = env.sys.join("class/drm");
    let mut out: Vec<Box<dyn Card>> = vec![];
    for name in names(&drm) {
        if !name.strip_prefix("card").is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        let node = drm.join(&name);
        let dev = node.join("device");
        let uevent = text(&dev.join("uevent")).unwrap_or_default();
        let field = |k: &str| uevent.lines().find_map(|l| l.strip_prefix(k)).unwrap_or_default().trim().to_string();
        let driver = fs::read_link(dev.join("driver")).ok().and_then(|t| Some(t.file_name()?.to_string_lossy().into_owned())).unwrap_or_else(|| field("DRIVER="));
        let hex = |f: &str| text(&dev.join(f)).map(|t| t.trim_start_matches("0x").to_ascii_lowercase()).unwrap_or_default();
        let slot = field("PCI_SLOT_NAME=").to_ascii_lowercase();
        let kernel = text(&env.proc.join("sys/kernel/osrelease")).unwrap_or_default();
        let info = if matches!(driver.as_str(), "msm" | "msm_dpu") {
            Info { key: "adreno".into(), id: "5143:0840".into(), driver, driver_version: kernel, ..Info::default() }
        } else {
            let id = format!("{}:{}", hex("vendor"), hex("device"));
            let key = format!("{id}-{}:{}-{slot}", hex("subsystem_vendor"), hex("subsystem_device"));
            Info { key, id, slot, driver, driver_version: kernel, vbios: String::new(), pcie: links(&dev).1 }
        };
        if out.iter().any(|c| c.info().key == info.key) {
            continue;
        }
        if let Some(i) = known.iter().position(|c| c.info().key == info.key) {
            out.push(known.swap_remove(i));
            continue;
        }
        let env = env.clone();
        let card: Option<Box<dyn Card>> = match info.driver.as_str() {
            "amdgpu" | "radeon" => Some(Box::new(amd::Amd::new(env, dev, info))),
            "i915" | "xe" => Some(Box::new(intel::Intel::new(env, node, info))),
            "nvidia" if env.nvidia => Some(Box::new(nvidia::Nvidia::new(env, dev, info))),
            "msm" | "msm_dpu" => adreno::Adreno::new(env, info).map(|a| Box::new(a) as Box<dyn Card>),
            _ => None,
        };
        out.extend(card);
    }
    out
}

/// Leads a fan along a curve for a card that cannot do it by itself.
#[derive(Debug, Default)]
struct Leader {
    fan: Option<Fan>,
    /// Percent set last and the temperature it was set for.
    last: Option<(i32, f32)>,
    /// °C at which the curve does not count any more and the fan runs at full speed.
    alarm: f32,
}

impl Leader {
    /// The new speed, when it should change. Slower only after three degrees less, or the fan
    /// would go up and down all the time.
    fn step(&mut self, temp: f32) -> Option<i32> {
        let want = if temp >= self.alarm { 100 } else { self.fan.as_ref()?.at(temp).round() as i32 };
        let change = match self.last {
            None => true,
            Some((was, _)) if want > was => true,
            Some((was, at)) => want < was && temp <= at - 3.0,
        };
        if change {
            self.last = Some((want, temp));
        } else if let Some((_, at)) = &mut self.last {
            *at = at.max(temp);
        }
        change.then_some(want)
    }
}

#[cfg(test)]
mod tests;
