//! Adreno in Qualcomm chips (Xiaomi 12, Xiaomi Pad 8 Pro, Legion Y700): the clock is led by
//! devfreq, the temperatures are thermal zones of the chip.

use std::path::PathBuf;
use std::sync::Arc;

use super::load::Meter;
use super::{names, num, text, Caps, Card, Env, Info, Knob, Live, Tuning};

pub struct Adreno {
    env: Arc<Env>,
    freq: PathBuf,
    info: Info,
    meter: Meter,
}

impl Adreno {
    pub fn new(env: Arc<Env>, info: Info) -> Option<Self> {
        let dir = env.sys.join("class/devfreq");
        let freq = dir.join(names(&dir).into_iter().find(|n| n.ends_with(".gpu"))?);
        Some(Adreno { env, freq, info, meter: Meter::default() })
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
        Live {
            load: self.meter.read(&self.env.proc, "msm", ""),
            core_mhz: num::<u64>(&self.freq.join("cur_freq")).map(|v| (v / 1_000_000) as u32),
            temps: hot.map(|t| (String::new(), t)).into_iter().collect(),
            ..Live::default()
        }
    }

    fn caps(&mut self) -> Caps {
        let (modes, mode) = self.governors();
        Caps { knobs: self.knobs(), modes, mode, ..Caps::default() }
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
        let (modes, now) = self.governors();
        if let Some(m) = t.mode.as_ref().or(modes.first()).filter(|m| **m != now) {
            self.env.write(&self.freq.join("governor"), m)?;
        }
        Ok(())
    }
}
