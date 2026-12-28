//! Intel: i915 (`gt_*_freq_mhz` of the DRM node) and xe (`tile0/gt0/freq0`).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use super::load::Meter;
use super::{asleep, hwmon, links, names, num, temps, text, Brake, Caps, Card, Env, Fan, FanCaps, Info, Knob, Live, Tuning};

pub struct Intel {
    env: Arc<Env>,
    node: PathBuf,
    dev: PathBuf,
    info: Info,
    meter: Meter,
    energy: Option<(Instant, u64)>,
}

/// `[base]    power_saving` → words and the chosen one.
fn choices(t: &str) -> (Vec<String>, String) {
    let bare = |w: &str| w.trim_matches(['[', ']']).to_string();
    (t.split_whitespace().map(bare).collect(), t.split_whitespace().find(|w| w.starts_with('[')).map(bare).unwrap_or_default())
}

impl Intel {
    pub fn new(env: Arc<Env>, node: PathBuf, info: Info) -> Self {
        let dev = node.join("device");
        Intel { env, node, dev, info, meter: Meter::default(), energy: None }
    }

    /// `min`, `max`, `act`, `rp0` (highest), `rpn` (lowest).
    fn freq(&self, what: &str) -> PathBuf {
        if self.info.driver == "xe" {
            return self.dev.join(format!("tile0/gt0/freq0/{what}_freq"));
        }
        let what = match what {
            "rp0" => "RP0",
            "rpn" => "RPn",
            w => w,
        };
        self.node.join(format!("gt_{what}_freq_mhz"))
    }

    fn mode_file(&self) -> PathBuf {
        if self.info.driver == "xe" { self.dev.join("tile0/gt0/freq0/power_profile") } else { self.node.join("gt/gt0/slpc_power_profile") }
    }

    /// The limit of the whole card, or of the chip where there is none.
    fn cap(&self) -> Option<(PathBuf, PathBuf)> {
        let mon = hwmon(&self.dev)?;
        ["power1", "power2"].iter().map(|n| mon.join(format!("{n}_max"))).find(|p| num::<u64>(p).is_some_and(|v| v > 0)).map(|p| {
            let rated = p.with_file_name(p.file_name().unwrap_or_default().to_string_lossy().replace("_max", "_rated_max"));
            (p, rated)
        })
    }

    fn knobs(&self) -> Vec<Knob> {
        let mut out = vec![];
        if let Some((cap, rated)) = self.cap() {
            let w = |p: &PathBuf| num::<u64>(p).map(|v| (v / 1_000_000) as i32);
            if let Some(now) = w(&cap) {
                let factory = self.env.with_originals(&self.info.key, vec![Knob { name: "power".into(), now, factory: now, min: 0, max: 0, stops: vec![], risky: false }])[0].factory;
                // Without a word about the highest the limit can only go down.
                let max = w(&rated).filter(|v| *v > 0).unwrap_or(factory).max(factory);
                out.extend(Knob::new("power", now, (factory / 4, max), false));
            }
        }
        let f = |w: &str| num::<i32>(&self.freq(w));
        if let (Some(lo), Some(hi)) = (f("rpn"), f("rp0")) {
            for (name, w) in [("core_min", "min"), ("core_max", "max")] {
                out.extend(f(w).and_then(|now| Knob::new(name, now, (lo, hi), false)));
            }
        }
        self.env.with_originals(&self.info.key, out)
    }

    /// Fans the driver lets go (xe): their numbers and how many points a curve has.
    fn fans(&self) -> Option<(PathBuf, Vec<u32>, usize)> {
        let mon = hwmon(&self.dev)?;
        let all = names(&mon);
        let fans: Vec<u32> = (1..=8).filter(|i| all.contains(&format!("pwm{i}_enable")) && all.contains(&format!("pwm{i}_auto_point1_pwm"))).collect();
        let points = all.iter().filter(|n| n.starts_with("pwm1_auto_point") && n.ends_with("_pwm")).count();
        (!fans.is_empty() && points >= super::CURVE_POINTS).then_some((mon, fans, points))
    }

    fn brakes(&self) -> Vec<Brake> {
        let (dir, prefix) = if self.info.driver == "xe" { (self.dev.join("tile0/gt0/freq0/throttle"), "reason_") } else { (self.node.join("gt/gt0"), "throttle_reason_") };
        let mut v: Vec<Brake> = names(&dir)
            .iter()
            .filter_map(|n| {
                let kind = match n.strip_prefix(prefix)? {
                    r if r.starts_with("pl") => Brake::Power,
                    "prochot" | "thermal" | "vr_thermalert" => Brake::Heat,
                    _ => return None,
                };
                (num::<i32>(&dir.join(n)) == Some(1)).then_some(kind)
            })
            .collect();
        v.sort();
        v.dedup();
        v
    }
}

impl Card for Intel {
    fn info(&self) -> &Info {
        &self.info
    }

    fn live(&mut self) -> Live {
        if asleep(&self.dev) {
            return Live { asleep: true, ..Live::default() };
        }
        let mut l = Live {
            load: self.meter.read(&self.env.proc, &self.info.driver, &self.info.slot),
            core_mhz: num(&self.freq("act")),
            pcie: links(&self.dev).0,
            held_by: self.brakes(),
            ..Live::default()
        };
        if let Some(mon) = hwmon(&self.dev) {
            l.temps = temps(&mon);
            l.fan_rpm = (1..=4).filter_map(|i| num::<u32>(&mon.join(format!("fan{i}_input")))).max();
            l.voltage_mv = num::<u32>(&mon.join("in0_input")).or(num(&mon.join("in1_input"))).filter(|v| *v > 0);
            let used: Option<u64> = [1, 2].iter().filter_map(|i| num(&mon.join(format!("energy{i}_input")))).find(|v| *v > 0);
            if let Some(uj) = used {
                let now = Instant::now();
                if let Some((at, was)) = self.energy.replace((now, uj)) {
                    let s = now.duration_since(at).as_secs_f32();
                    l.power_w = (s > 0.0 && uj >= was).then(|| (uj - was) as f32 / 1e6 / s);
                }
            }
        }
        l
    }

    fn caps(&mut self) -> Caps {
        let (modes, mode) = choices(&text(&self.mode_file()).unwrap_or_default());
        let fan = self.fans().map(|_| FanCaps { temp: (20, 100), speed: (0, 100), stops: None });
        Caps { knobs: self.knobs(), modes, mode, fan, ..Caps::default() }
    }

    fn apply(&mut self, t: &Tuning) -> Result<(), String> {
        let knobs = self.knobs();
        self.env.keep_originals(&self.info.key, &knobs)?;
        let want = |n: &str| knobs.iter().find(|k| k.name == n).map(|k| (k, t.knobs.get(n).copied().unwrap_or(k.factory)));
        if let (Some((k, v)), Some((cap, _))) = (want("power"), self.cap()) {
            if v != k.now {
                self.env.write(&cap, &(i64::from(v) * 1_000_000).to_string())?;
            }
        }
        // The lowest may never stand above the highest, not even for a moment.
        if let (Some((lo, min)), Some((_, max))) = (want("core_min"), want("core_max")) {
            for (w, v) in [("min", lo.min), ("max", max), ("min", min)] {
                self.env.write(&self.freq(w), &v.to_string())?;
            }
        }
        let (modes, mode) = choices(&text(&self.mode_file()).unwrap_or_default());
        if let Some(m) = t.mode.as_ref().or(modes.first()).filter(|m| **m != mode) {
            self.env.write(&self.mode_file(), m)?;
        }
        if let Some((mon, fans, points)) = self.fans() {
            for f in fans {
                let put = |file: &str, v: i32| self.env.write(&mon.join(format!("pwm{f}{file}")), &v.to_string());
                match &t.fan {
                    None => put("_enable", 2)?,
                    Some(Fan::Fixed(v)) => {
                        put("_enable", 1)?;
                        put("", v * 255 / 100)?;
                    }
                    Some(c @ Fan::Curve(p)) => {
                        put("_enable", 1)?;
                        // The card has more points than the curve: they are laid along it.
                        let (a, b) = (p[0].0, p[p.len() - 1].0);
                        for i in 0..points as i32 {
                            let temp = a + (b - a) * i / (points as i32 - 1);
                            put(&format!("_auto_point{}_temp", i + 1), temp * 1000)?;
                            put(&format!("_auto_point{}_pwm", i + 1), (c.at(temp as f32) * 2.55).round() as i32)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
