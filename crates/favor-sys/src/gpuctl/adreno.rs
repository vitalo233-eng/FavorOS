//! Adreno in Qualcomm chips (Xiaomi 12, Xiaomi Pad 8 Pro, Legion Y700): the clock is led by
//! devfreq, the temperatures are thermal zones of the chip.
//!
//! Our kernel also takes another frequency and voltage level for each step while the GPU runs
//! (`gpu_steps`, `gpu_levels`: kernel-patches/sm/0038). For devfreq a step keeps its name.

use std::path::PathBuf;
use std::sync::Arc;

use super::load::Meter;
use super::{names, num, text, Caps, Card, Env, Info, Knob, Live, Tuning};

/// So many of the fastest steps can be tuned: below them a game never stays.
const TUNED: usize = 5;
/// A real clock under so many percent of the one that is set is not chance: at the settings of the
/// maker it is never below, one level of voltage too few halves it.
const SLOW: u64 = 85;
/// A judgement needs so much work of the GPU, ns.
const WORK: u64 = 300_000_000;
/// Levels of voltage below the one of the maker that are offered.
const LOWER: usize = 6;

/// A step of the driver: its name and its level, then what it is set to. MHz.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Step {
    khz: i64,
    level: i32,
    now_khz: i64,
    now_level: i32,
}

fn steps(t: &str) -> Vec<Step> {
    t.lines()
        .filter_map(|l| {
            let v: Vec<i64> = l.split_whitespace().filter_map(|n| n.parse().ok()).collect();
            let [khz, level, now_khz, now_level] = v[..] else { return None };
            Some(Step { khz, level: level as i32, now_khz, now_level: now_level as i32 })
        })
        .collect()
}

fn step_knobs(all: &[Step], levels: &[i32]) -> Vec<Knob> {
    let tuned = &all[all.len().saturating_sub(TUNED)..];
    // What lies below and is not offered stays as it is: nothing may go under it.
    let under = all.len().checked_sub(TUNED + 1).map(|i| all[i]);
    let Some(top) = tuned.last() else { return vec![] };
    let mhz = |khz: i64| (khz / 1000) as i32;
    let mut out = vec![];
    for (i, s) in tuned.iter().enumerate() {
        let lowest = under.map_or(0, |u| mhz(u.khz)).max(mhz(s.khz) * 3 / 4);
        let Some(k) = Knob::new(&format!("core{i}_mhz"), mhz(s.now_khz), (lowest, mhz(top.khz) * 115 / 100), true) else { return vec![] };
        out.push(Knob { factory: mhz(s.khz), ..k });
        let at = levels.iter().position(|l| *l >= s.level).unwrap_or(0);
        let stops: Vec<i32> = levels[at.saturating_sub(LOWER)..].iter().copied().filter(|l| under.is_none_or(|u| *l >= u.level)).collect();
        let (Some(lo), Some(hi)) = (stops.first().copied(), stops.last().copied()) else { return vec![] };
        if !stops.contains(&s.level) {
            return vec![];
        }
        let Some(k) = Knob::new(&format!("core{i}_level"), s.now_level, (lo, hi), true) else { return vec![] };
        out.push(Knob { factory: s.level, stops, ..k });
    }
    out
}

/// The table for the driver: only what differs from the maker's.
fn table(all: &[Step], t: &Tuning) -> String {
    let first = all.len().saturating_sub(TUNED);
    let lines: Vec<String> = all[first..]
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            let mhz = t.knobs.get(&format!("core{i}_mhz"));
            let level = t.knobs.get(&format!("core{i}_level"));
            (mhz.is_some() || level.is_some()).then(|| format!("{} {} {}", s.khz, mhz.map_or(s.khz, |m| i64::from(*m) * 1000), level.unwrap_or(&s.level)))
        })
        .collect();
    if lines.is_empty() { "factory\n".into() } else { lines.join("\n") + "\n" }
}

/// `gpu_clock_cycles` (kernel-patches/sm/0039): cycles of the work so far, as many as they would
/// be at the clock that is set, and the time of it, ns.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Cycles {
    real: u64,
    set: u64,
    ns: u64,
}

impl Cycles {
    fn parse(t: &str) -> Option<Self> {
        let v: Vec<u64> = t.split_whitespace().filter_map(|n| n.parse().ok()).collect();
        let [real, set, ns] = v[..] else { return None };
        Some(Cycles { real, set, ns })
    }

    /// The real clock since `was`, MHz, and whether the core slowed itself down.
    fn since(self, was: Cycles) -> Option<(u32, bool)> {
        let ns = self.ns.checked_sub(was.ns).filter(|n| *n >= WORK)?;
        let (real, set) = (self.real.checked_sub(was.real)?, self.set.checked_sub(was.set)?);
        Some(((u128::from(real) * 1000 / u128::from(ns)) as u32, real * 100 < set * SLOW))
    }
}

pub struct Adreno {
    env: Arc<Env>,
    freq: PathBuf,
    info: Info,
    meter: Meter,
    /// Where the count of cycles was read last, and what the last judgement was.
    cycles: Option<Cycles>,
    real: Option<(u32, bool)>,
}

impl Adreno {
    pub fn new(env: Arc<Env>, info: Info) -> Option<Self> {
        let dir = env.sys.join("class/devfreq");
        let freq = dir.join(names(&dir).into_iter().find(|n| n.ends_with(".gpu"))?);
        Some(Adreno { env, freq, info, meter: Meter::default(), cycles: None, real: None })
    }

    fn steps(&self) -> Vec<Step> {
        text(&self.freq.join("device/gpu_steps")).map(|t| steps(&t)).unwrap_or_default()
    }

    fn levels(&self) -> Vec<i32> {
        let mut v: Vec<i32> = text(&self.freq.join("device/gpu_levels")).unwrap_or_default().split_whitespace().filter_map(|v| v.parse().ok()).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    fn knobs(&self) -> Vec<Knob> {
        let mut stops: Vec<i32> = text(&self.freq.join("available_frequencies"))
            .unwrap_or_default()
            .split_whitespace()
            .filter_map(|v| Some((v.parse::<u64>().ok()? / 1_000_000) as i32))
            .collect();
        stops.sort_unstable();
        stops.dedup();
        let (Some(lo), Some(hi)) = (stops.first().copied(), stops.last().copied()) else { return vec![] };
        let knobs = [("core_min", "min_freq"), ("core_max", "max_freq")]
            .iter()
            .filter_map(|(name, file)| {
                let now = (num::<u64>(&self.freq.join(file))? / 1_000_000) as i32;
                // The limits may lie between two steps.
                let now = *stops.iter().min_by_key(|s| (*s - now).abs())?;
                Some(Knob { stops: stops.clone(), ..Knob::new(name, now, (lo, hi), false)? })
            })
            .collect();
        self.env.with_originals(&self.info.key, knobs)
    }

    /// The driver compares with its own table: exactly its number is written.
    fn hz(&self, mhz: i32) -> String {
        text(&self.freq.join("available_frequencies"))
            .unwrap_or_default()
            .split_whitespace()
            .find(|v| v.parse::<u64>().is_ok_and(|v| (v / 1_000_000) as i32 == mhz))
            .map_or_else(|| (i64::from(mhz) * 1_000_000).to_string(), String::from)
    }

    /// `userspace` waits for a program that sets the clock, `passive` for another device.
    fn governors(&self) -> (Vec<String>, String) {
        let now = text(&self.freq.join("governor")).unwrap_or_default();
        let usual = "simple_ondemand";
        let mut v: Vec<String> = text(&self.freq.join("available_governors"))
            .unwrap_or_default()
            .split_whitespace()
            .filter(|g| [usual, "powersave", "performance"].contains(g))
            .map(String::from)
            .collect();
        v.sort_by_key(|g| ([usual, "powersave", "performance"].iter().position(|w| w == g), g.clone()));
        if v.first().map(String::as_str) != Some(usual) || v.len() < 2 {
            v.clear();
        }
        (v, now)
    }
}

impl Adreno {
    fn judge(&mut self) -> Option<(u32, bool)> {
        let now = Cycles::parse(&text(&self.freq.join("device/gpu_clock_cycles"))?)?;
        match self.cycles {
            Some(was) if now.ns >= was.ns && now.ns - was.ns < WORK => {}
            Some(was) => {
                self.real = now.since(was);
                self.cycles = Some(now);
            }
            None => self.cycles = Some(now),
        }
        self.real
    }
}

impl Card for Adreno {
    fn info(&self) -> &Info {
        &self.info
    }

    fn live(&mut self) -> Live {
        let zones = self.env.sys.join("class/thermal");
        // A sensor of a part that is switched off now answers with an error or nonsense.
        let hot = names(&zones)
            .iter()
            .filter(|z| text(&zones.join(z).join("type")).is_some_and(|t| t.starts_with("gpu")))
            .filter_map(|z| num::<f32>(&zones.join(z).join("temp")).map(|t| t / 1000.0))
            .filter(|t| (1.0..150.0).contains(t))
            .reduce(f32::max);
        let real = self.judge();
        Live {
            real_mhz: real.map(|r| r.0),
            held_by: real.filter(|r| r.1).map(|_| super::Brake::Voltage).into_iter().collect(),
            load: self.meter.read(&self.env.proc, "msm", ""),
            core_mhz: num::<i64>(&self.freq.join("cur_freq")).map(|v| {
                let khz = self.steps().iter().find(|s| s.khz == v / 1000).map_or(v / 1000, |s| s.now_khz);
                (khz / 1000) as u32
            }),
            temps: hot.map(|t| (String::new(), t)).into_iter().collect(),
            ..Live::default()
        }
    }

    fn caps(&mut self) -> Caps {
        let (modes, mode) = self.governors();
        let mut knobs = self.knobs();
        knobs.extend(step_knobs(&self.steps(), &self.levels()));
        Caps { knobs, modes, mode, ..Caps::default() }
    }

    fn starved(&mut self) -> bool {
        self.judge().is_some_and(|r| r.1)
    }

    fn apply(&mut self, t: &Tuning) -> Result<(), String> {
        let knobs = self.knobs();
        self.env.keep_originals(&self.info.key, &knobs)?;
        let want = |n: &str| knobs.iter().find(|k| k.name == n).map(|k| t.knobs.get(n).copied().unwrap_or(k.factory));
        if let (Some(min), Some(max), Some(lo)) = (want("core_min"), want("core_max"), knobs.first().map(|k| k.min)) {
            for (file, v) in [("min_freq", lo), ("max_freq", max), ("min_freq", min)] {
                self.env.write(&self.freq.join(file), &self.hz(v))?;
            }
        }
        let all = self.steps();
        let want = table(&all, t);
        // The driver stops the GPU for a moment: not for nothing.
        if !all.is_empty() && (want != "factory\n" || all.iter().any(|s| (s.khz, s.level) != (s.now_khz, s.now_level))) {
            self.env.write(&self.freq.join("device/gpu_steps"), &want)?;
            // What it did before says nothing about the new steps.
            (self.cycles, self.real) = (None, None);
        }
        let (modes, now) = self.governors();
        if let Some(m) = t.mode.as_ref().or(modes.first()).filter(|m| **m != now) {
            self.env.write(&self.freq.join("governor"), m)?;
        }
        Ok(())
    }
}
