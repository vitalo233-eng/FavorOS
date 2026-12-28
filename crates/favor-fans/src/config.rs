//! What the person chose for the fans, and the curves offered ready made. One set for the
//! computer, written only by the root service (`system/fans.toml`).

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The profile in which nothing is touched: the board or the firmware keeps the fans.
pub const AUTO: &str = "auto";
/// The ready profiles, from the quietest.
pub const READY: [&str; 3] = ["quiet", "normal", "power"];

pub const MAX_POINTS: usize = 10;
pub const MIN_TEMP: u8 = 20;
pub const MAX_TEMP: u8 = 100;
const MAX_PROFILES: usize = 24;
const MAX_MIXES: usize = 16;

/// The hottest of processor and graphics card, whatever they are called here.
pub const HOTTEST: &str = "hottest";
pub const CPU: &str = "cpu";
pub const GPU: &str = "gpu";
pub const MIX: &str = "mix:";

/// What a fan cools. It decides how slow the fan may get.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Nobody said and the board does not tell. It may be the pump of a liquid cooler, for most
    /// boards of PCs name no fan at all. See [`ready`].
    Unknown,
    Cpu,
    Pump,
    Case,
    /// Something else; the person said that it is no pump.
    Other,
}

impl Role {
    /// The slowest this fan may be, in percent. Only a case fan may stand still.
    pub fn floor(self) -> u8 {
        match self {
            Role::Cpu | Role::Other => 20,
            // An unknown one may be a pump. Only saying what it is lifts this, not a curve or a
            // speed set by hand: who made those need not know what hangs on the header.
            Role::Unknown | Role::Pump => 60,
            Role::Case => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Curve {
    /// [`CPU`], [`GPU`], [`HOTTEST`], `mix:<id>` or the id of a sensor.
    pub sensor: String,
    /// Temperature in °C and speed in percent, rising.
    pub points: Vec<(u8, u8)>,
    /// The fan slows down only after the temperature fell by this much.
    #[serde(default)]
    pub hysteresis: u8,
    /// Seconds from standing still to full speed.
    #[serde(default)]
    pub smooth: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Mode {
    /// The board or the firmware decides.
    Auto,
    Fixed { duty: u8 },
    Curve(Curve),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    /// Empty for the ready ones: they are named in the person's language.
    #[serde(default)]
    pub name: String,
    /// For a profile of one's own: the ready one it was made from.
    #[serde(default)]
    pub base: String,
    /// Only what differs from the ready curves.
    #[serde(default)]
    pub fans: BTreeMap<String, Mode>,
}

/// Several sensors taken as one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mix {
    pub id: String,
    pub name: String,
    pub sensors: Vec<String>,
    /// The average instead of the hottest.
    #[serde(default)]
    pub average: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub active: String,
    /// The profile changes together with the power mode.
    pub follow_power: bool,
    /// Profiles for the power modes: saver, balanced, performance.
    pub by_power: [String; 3],
    pub names: BTreeMap<String, String>,
    pub roles: BTreeMap<String, Role>,
    pub profiles: Vec<Profile>,
    pub mixes: Vec<Mix>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            active: AUTO.into(),
            follow_power: false,
            by_power: READY.map(String::from),
            names: BTreeMap::new(),
            roles: BTreeMap::new(),
            profiles: READY.iter().map(|id| Profile { id: id.to_string(), name: String::new(), base: id.to_string(), fans: BTreeMap::new() }).collect(),
            mixes: Vec::new(),
        }
    }
}

/// What a ready profile does with a fan of this kind.
///
/// A fan nobody named stays with the board until the person says what it is. A higher minimum for
/// it would have to be that of a pump, and then the quiet profile would make every case fan louder
/// than the board does; the board's own control is right for both, since a pump's header is set up
/// there. What the person sets for the fan by hand counts, down to [`Role::floor`].
pub fn ready(base: &str, role: Role) -> Mode {
    if role == Role::Unknown {
        return Mode::Auto;
    }
    if role == Role::Pump {
        return Mode::Fixed { duty: match base { "quiet" => 70, "power" => 100, _ => 85 } };
    }
    let (points, hysteresis, smooth): (&[(u8, u8)], u8, u8) = match base {
        "quiet" => (&[(40, 20), (55, 25), (65, 38), (75, 60), (85, 100)], 5, 20),
        "power" => (&[(30, 50), (45, 60), (55, 75), (65, 90), (75, 100)], 2, 3),
        _ => (&[(35, 30), (50, 40), (62, 55), (72, 75), (82, 100)], 3, 8),
    };
    let sensor = if role == Role::Cpu { CPU } else { HOTTEST };
    Mode::Curve(Curve { sensor: sensor.into(), points: points.to_vec(), hysteresis, smooth })
}

/// A curve that harms nothing, not even a pump: for a fan nobody named that cannot stay with the
/// board, and to begin with when the person makes a curve for one.
pub fn careful() -> Curve {
    let least = Role::Pump.floor();
    Curve { sensor: HOTTEST.into(), points: vec![(35, least), (62, least), (72, 75), (82, 100)], hysteresis: 3, smooth: 8 }
}

impl Curve {
    /// Brought to what makes sense: points in order, never falling with heat.
    pub fn tidy(mut self) -> Option<Self> {
        for p in &mut self.points {
            *p = (p.0.clamp(MIN_TEMP, MAX_TEMP), p.1.min(100));
        }
        self.points.sort();
        self.points.dedup_by_key(|p| p.0);
        let mut top = 0;
        for p in &mut self.points {
            top = top.max(p.1);
            p.1 = top;
        }
        self.hysteresis = self.hysteresis.min(15);
        self.smooth = self.smooth.min(60);
        ((2..=MAX_POINTS).contains(&self.points.len()) && !self.sensor.is_empty() && self.sensor.len() <= 200).then_some(self)
    }

    /// The speed at a temperature. Past the last point the line goes on to full speed at `limit`,
    /// the most the measured part should be.
    pub fn at(&self, t: f32, limit: f32) -> f32 {
        let (Some(first), Some(last)) = (self.points.first(), self.points.last()) else { return 100.0 };
        if t >= limit {
            return 100.0;
        }
        if t <= f32::from(first.0) {
            return first.1.into();
        }
        let line = |a: (f32, f32), b: (f32, f32)| a.1 + (b.1 - a.1) * (t - a.0) / (b.0 - a.0).max(0.1);
        let f = |p: (u8, u8)| (f32::from(p.0), f32::from(p.1));
        for w in self.points.windows(2) {
            if t <= f32::from(w[1].0) {
                return line(f(w[0]), f(w[1]));
            }
        }
        line(f(*last), (limit, 100.0))
    }
}

/// A name a person gave: one line, not endless.
pub fn tidy_name(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).collect::<String>().trim().chars().take(40).collect()
}

pub fn path(root: &Path) -> PathBuf {
    root.join("system").join("fans.toml")
}

impl Config {
    pub fn load(root: &Path) -> Self {
        fs::read_to_string(path(root)).ok().and_then(|t| toml::from_str::<Self>(&t).ok()).unwrap_or_default().tidy()
    }

    fn tidy(mut self) -> Self {
        for p in &mut self.profiles {
            p.fans = std::mem::take(&mut p.fans).into_iter().filter_map(|(k, m)| Some((k, tidy_mode(m)?))).collect();
        }
        for id in READY.iter().rev() {
            if !self.profiles.iter().any(|p| p.id == *id) {
                self.profiles.insert(0, Profile { id: id.to_string(), name: String::new(), base: id.to_string(), fans: BTreeMap::new() });
            }
        }
        if !self.known(&self.active) {
            self.active = AUTO.into();
        }
        for i in 0..3 {
            if !self.known(&self.by_power[i]) {
                self.by_power[i] = READY[i].into();
            }
        }
        self
    }

    pub fn known(&self, id: &str) -> bool {
        id == AUTO || self.profiles.iter().any(|p| p.id == id)
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        let p = path(root);
        if let Some(dir) = p.parent() {
            fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = p.with_extension("toml.tmp");
        let mut f = fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        fs::rename(tmp, p)
    }

    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// What the profile in use wants from a fan.
    pub fn mode(&self, fan: &str, role: Role) -> Mode {
        match self.profile(&self.active) {
            None => Mode::Auto,
            Some(p) => p.fans.get(fan).cloned().unwrap_or_else(|| ready(&p.base, role)),
        }
    }

    fn new_id(&self, prefix: &str) -> String {
        (1..).map(|n| format!("{prefix}{n}")).find(|id| !self.known(id) && !self.mixes.iter().any(|m| m.id == *id)).unwrap_or_default()
    }

    /// A profile of one's own, like the one in use, which it becomes itself.
    pub fn create(&mut self, name: &str) -> bool {
        let name = tidy_name(name);
        if name.is_empty() || self.profiles.len() >= MAX_PROFILES {
            return false;
        }
        let (base, fans) = self.profile(&self.active).map_or_else(|| ("normal".to_string(), BTreeMap::new()), |p| (p.base.clone(), p.fans.clone()));
        let id = self.new_id("own");
        self.profiles.push(Profile { id: id.clone(), name, base, fans });
        self.active = id;
        true
    }

    pub fn remove(&mut self, id: &str) -> bool {
        if READY.contains(&id) || self.profile(id).is_none() {
            return false;
        }
        let base = self.profile(id).map(|p| p.base.clone()).unwrap_or_default();
        self.profiles.retain(|p| p.id != id);
        let base = if self.known(&base) { base } else { AUTO.into() };
        if self.active == id {
            self.active = base.clone();
        }
        for p in &mut self.by_power {
            if p == id {
                *p = base.clone();
            }
        }
        true
    }

    /// Adds a mix (`id` empty) or changes one.
    pub fn set_mix(&mut self, mut m: Mix) -> bool {
        m.name = tidy_name(&m.name);
        m.sensors.sort();
        m.sensors.dedup();
        // A mix of mixes could turn in a circle.
        let fine = !m.name.is_empty() && (2..=8).contains(&m.sensors.len()) && m.sensors.iter().all(|s| !s.starts_with(MIX) && !s.is_empty() && s.len() <= 200);
        if !fine {
            return false;
        }
        if let Some(old) = self.mixes.iter_mut().find(|o| o.id == m.id) {
            *old = m;
            return true;
        }
        if !m.id.is_empty() || self.mixes.len() >= MAX_MIXES {
            return false;
        }
        m.id = self.new_id("m");
        self.mixes.push(m);
        true
    }

    /// Curves that used the mix go back to the hottest of processor and graphics card.
    pub fn remove_mix(&mut self, id: &str) -> bool {
        let before = self.mixes.len();
        self.mixes.retain(|m| m.id != id);
        let gone = format!("{MIX}{id}");
        for mode in self.profiles.iter_mut().flat_map(|p| p.fans.values_mut()) {
            if let Mode::Curve(c) = mode {
                if c.sensor == gone {
                    c.sensor = HOTTEST.into();
                }
            }
        }
        before != self.mixes.len()
    }
}

pub fn tidy_mode(m: Mode) -> Option<Mode> {
    Some(match m {
        Mode::Auto => Mode::Auto,
        Mode::Fixed { duty } => Mode::Fixed { duty: duty.min(100) },
        Mode::Curve(c) => Mode::Curve(c.tidy()?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn curve(points: &[(u8, u8)]) -> Curve {
        Curve { sensor: CPU.into(), points: points.to_vec(), hysteresis: 0, smooth: 0 }
    }

    #[test]
    fn a_curve_rises_and_ends_at_full_speed() {
        let c = curve(&[(70, 40), (30, 50), (50, 20), (50, 90)]).tidy().unwrap();
        assert_eq!(c.points, [(30, 50), (50, 50), (70, 50)]);
        let c = curve(&[(40, 20), (60, 40)]);
        assert_eq!((c.at(10.0, 90.0), c.at(40.0, 90.0), c.at(50.0, 90.0), c.at(60.0, 90.0)), (20.0, 20.0, 30.0, 40.0));
        assert_eq!((c.at(75.0, 90.0), c.at(90.0, 90.0), c.at(200.0, 90.0)), (70.0, 100.0, 100.0));
        // The limit lies before the last point.
        assert_eq!(c.at(56.0, 55.0), 100.0);
        assert_eq!(curve(&[(40, 20)]).tidy(), None);
        for base in READY {
            let Mode::Curve(c) = ready(base, Role::Cpu) else { panic!() };
            assert_eq!(c.clone().tidy().unwrap(), c);
            assert!(c.points.iter().all(|p| p.1 >= Role::Cpu.floor()) && c.points.last().unwrap().1 == 100);
        }
    }

    #[test]
    fn everything_is_kept_and_a_broken_file_does_no_harm() {
        let t = tempfile::tempdir().unwrap();
        let mut c = Config::load(t.path());
        assert_eq!(c, Config::default());
        assert_eq!(c.mode("x", Role::Cpu), Mode::Auto, "nothing is touched before a choice");
        assert!(!c.create("  \n") && c.create("Ночь"));
        let id = c.active.clone();
        c.profiles.last_mut().unwrap().fans.insert("a/fan1".into(), Mode::Curve(curve(&[(40, 20), (60, 40)])));
        c.profiles.last_mut().unwrap().fans.insert("a/fan2".into(), Mode::Fixed { duty: 35 });
        c.names.insert("a/fan1".into(), "Top".into());
        c.roles.insert("a/fan1".into(), Role::Pump);
        assert!(c.set_mix(Mix { id: String::new(), name: "Both".into(), sensors: vec!["a".into(), "b".into()], average: false }));
        c.save(t.path()).unwrap();
        assert_eq!(Config::load(t.path()), c);
        assert!(c.remove(&id) && !c.remove("quiet") && !c.remove(AUTO));
        assert_eq!(c.active, "normal");
        fs::write(path(t.path()), "active = 5").unwrap();
        assert_eq!(Config::load(t.path()), Config::default());
        fs::write(path(t.path()), "active = \"gone\"\nprofiles = []\nby_power = [\"x\", \"auto\", \"power\"]\n").unwrap();
        let c = Config::load(t.path());
        assert_eq!((c.active.as_str(), c.profiles.len(), c.by_power[0].as_str(), c.by_power[1].as_str()), (AUTO, 3, "quiet", "auto"));
    }

    #[test]
    fn a_mix_that_is_gone_leaves_no_curve_behind() {
        let mut c = Config::default();
        assert!(c.set_mix(Mix { id: String::new(), name: "M".into(), sensors: vec!["a".into(), "b".into()], average: true }));
        let id = c.mixes[0].id.clone();
        assert!(!c.set_mix(Mix { id: String::new(), name: "N".into(), sensors: vec!["a".into(), format!("mix:{id}")], average: true }));
        assert!(!c.set_mix(Mix { id: "other".into(), name: "N".into(), sensors: vec!["a".into(), "b".into()], average: true }));
        c.profiles[0].fans.insert("f".into(), Mode::Curve(Curve { sensor: format!("mix:{id}"), ..curve(&[(40, 20), (60, 40)]) }));
        assert!(c.remove_mix(&id));
        assert!(matches!(&c.profiles[0].fans["f"], Mode::Curve(c) if c.sensor == HOTTEST));
    }
}
