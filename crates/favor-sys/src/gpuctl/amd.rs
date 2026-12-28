//! Radeons: amdgpu's sysfs (Documentation/gpu/amdgpu/thermal.rst).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use super::{asleep, hwmon, links, num, temps, text, Brake, Caps, Card, Env, Fan, FanCaps, Info, Knob, Leader, Live, Tuning, CURVE_POINTS};

pub struct Amd {
    env: Arc<Env>,
    dev: PathBuf,
    info: Info,
    lead: Leader,
    /// The fan is in our hands.
    hands: bool,
}

/// `pp_od_clk_voltage` in parts. MHz, and mV where the level has it.
#[derive(Debug, Default, PartialEq)]
struct Table {
    sclk: Vec<(u32, i32, Option<i32>)>,
    mclk: Vec<(u32, i32, Option<i32>)>,
    curve: Vec<(u32, i32, Option<i32>)>,
    sclk_offset: Option<i32>,
    voltage: Option<i32>,
    range: HashMap<String, (i32, i32)>,
}

/// «1500Mhz», «-50mV», «100C», «35%».
fn unit(s: &str) -> Option<i32> {
    let end = s.char_indices().find(|(i, c)| !(c.is_ascii_digit() || (*i == 0 && *c == '-'))).map_or(s.len(), |(i, _)| i);
    s[..end].parse().ok()
}

fn table(t: &str) -> Table {
    let mut out = Table::default();
    let mut part = String::new();
    for l in t.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(name) = l.strip_suffix(':').filter(|n| n.starts_with("OD_")) {
            part = name.to_string();
            continue;
        }
        let (name, rest) = l.split_once(':').unwrap_or(("", l));
        let v: Vec<i32> = rest.split_whitespace().filter_map(unit).collect();
        if part == "OD_RANGE" {
            if let [a, b] = v[..] {
                out.range.insert(name.trim().into(), (a, b));
            }
            continue;
        }
        let level = || Some((name.trim().parse().ok()?, *v.first()?, v.get(1).copied()));
        match part.as_str() {
            "OD_SCLK" => out.sclk.extend(level()),
            "OD_MCLK" => out.mclk.extend(level()),
            "OD_VDDC_CURVE" => out.curve.extend(level()),
            "OD_SCLK_OFFSET" => out.sclk_offset = v.first().copied(),
            "OD_VDDGFX_OFFSET" => out.voltage = v.first().copied(),
            _ => {}
        }
    }
    out
}

impl Table {
    fn knobs(&self) -> Vec<Knob> {
        let range = |n: &str| self.range.get(n).copied().unwrap_or((0, 0));
        let mut out = vec![];
        for (kind, levels, clock) in [("core", &self.sclk, range("SCLK")), ("mem", &self.mclk, range("MCLK"))] {
            for (i, mhz, mv) in levels {
                match (mv, i) {
                    // Up to Vega 10 every level has its clock and voltage.
                    (Some(mv), _) => {
                        out.extend(Knob::new(&format!("{kind}{i}_mhz"), *mhz, clock, true));
                        out.extend(Knob::new(&format!("{kind}{i}_mv"), *mv, range("VDDC"), true));
                    }
                    (None, 0) => out.extend(Knob::new(&format!("{kind}_min"), *mhz, clock, true)),
                    (None, _) => out.extend(Knob::new(&format!("{kind}_max"), *mhz, clock, true)),
                }
            }
        }
        // A level is written with both numbers: half of one is of no use.
        let whole: Vec<String> = out.iter().map(|k| k.name.clone()).collect();
        out.retain(|k| match (k.name.strip_suffix("_mhz"), k.name.strip_suffix("_mv")) {
            (Some(l), _) => whole.contains(&format!("{l}_mv")),
            (_, Some(l)) => whole.contains(&format!("{l}_mhz")),
            _ => true,
        });
        if let Some(v) = self.sclk_offset {
            out.extend(Knob::new("core_offset", v, range("SCLK_OFFSET"), true));
        }
        for (i, _, mv) in &self.curve {
            if let Some(mv) = mv {
                out.extend(Knob::new(&format!("curve{i}_mv"), *mv, range(&format!("VDDC_CURVE_VOLT[{i}]")), true));
            }
        }
        // The driver of RX 6000 takes a voltage but tells no limits of it: then it is not offered.
        if let (Some(v), Some(r)) = (self.voltage, self.range.get("VDDGFX_OFFSET")) {
            out.extend(Knob::new("voltage", v, *r, true));
        }
        out
    }

    /// What to write into the freshly reset table to get `t`.
    fn commands(&self, t: &Tuning) -> Vec<String> {
        let want = |n: &str| t.knobs.get(n).copied();
        let mut out = vec![];
        for (letter, kind, levels) in [("s", "core", &self.sclk), ("m", "mem", &self.mclk)] {
            for (i, mhz, mv) in levels {
                if let Some(mv) = mv {
                    let (a, b) = (want(&format!("{kind}{i}_mhz")), want(&format!("{kind}{i}_mv")));
                    if a.is_some() || b.is_some() {
                        out.push(format!("{letter} {i} {} {}", a.unwrap_or(*mhz), b.unwrap_or(*mv)));
                    }
                } else if let Some(v) = want(&format!("{kind}_{}", if *i == 0 { "min" } else { "max" })) {
                    out.push(format!("{letter} {i} {v}"));
                }
            }
        }
        if let Some(v) = want("core_offset") {
            out.push(format!("s {v}"));
        }
        for (n, (i, mhz, mv)) in self.curve.iter().enumerate() {
            // The curve ends at the highest clock.
            let end = want("core_max").filter(|v| {
                n + 1 == self.curve.len() && self.range.get(&format!("VDDC_CURVE_SCLK[{i}]")).is_some_and(|r| (r.0..=r.1).contains(v))
            });
            let volt = want(&format!("curve{i}_mv"));
            if let Some(mv) = volt.or(*mv).filter(|_| volt.is_some() || end.is_some()) {
                out.push(format!("vc {i} {} {mv}", end.unwrap_or(*mhz)));
            }
        }
        if let Some(v) = want("voltage") {
            out.push(format!("vo {v}"));
        }
        out
    }
}

/// Numbers and names of `pp_power_profile_mode`, and the one in use.
fn workloads(t: &str) -> (Vec<(u32, String)>, Option<u32>) {
    let (mut all, mut now) = (vec![], None);
    for l in t.lines() {
        let mut w = l.split_whitespace();
        let (Some(Ok(i)), Some(name)) = (w.next().map(str::parse::<u32>), w.next()) else { continue };
        let star = name.contains('*') || w.next().is_some_and(|n| n.starts_with('*'));
        let name = name.trim_end_matches([':', '*']);
        if !name.starts_with(|c: char| c.is_ascii_alphanumeric()) || name.parse::<i64>().is_ok() {
            continue;
        }
        if star {
            now = Some(i);
        }
        // CUSTOM is a table of a dozen numbers of the firmware, not a choice.
        if name != "CUSTOM" {
            all.push((i, name.to_string()));
        }
    }
    (all, now)
}

/// Points and limits of a fan curve the firmware follows by itself (RX 7000 and later).
#[derive(Debug, PartialEq)]
struct Firmware {
    temp: (i32, i32),
    speed: (i32, i32),
}

fn firmware_curve(t: &str) -> Option<Firmware> {
    let range = |n: &str| {
        let l = t.lines().find_map(|l| l.trim().strip_prefix(n))?;
        let v: Vec<i32> = l.split_whitespace().filter_map(unit).collect();
        (v.len() == 2 && v[0] < v[1]).then(|| (v[0], v[1]))
    };
    let points = t.lines().filter(|l| l.trim().starts_with(|c: char| c.is_ascii_digit())).count();
    (points == CURVE_POINTS).then_some(())?;
    Some(Firmware { temp: range("FAN_CURVE(hotspot temp):")?, speed: range("FAN_CURVE(fan speed):")? })
}

/// What `gpu_metrics` says about holding back (`struct gpu_metrics_v1_3`: a word of 64 bits at
/// byte 112, power and current in its lower half, heat in the next 24 bits).
fn brakes(m: &[u8]) -> Vec<Brake> {
    if m.len() < 120 || m[2] != 1 || m[3] != 3 {
        return vec![];
    }
    let bits = u64::from_le_bytes(m[112..120].try_into().unwrap_or_default());
    // All ones: the firmware of this card does not tell.
    if bits == u64::MAX {
        return vec![];
    }
    let mut v = vec![];
    if bits & 0xFFFF_FFFF != 0 {
        v.push(Brake::Power);
    }
    if (bits >> 32) & 0xFF_FFFF != 0 {
        v.push(Brake::Heat);
    }
    v
}

impl Amd {
    pub fn new(env: Arc<Env>, dev: PathBuf, mut info: Info) -> Self {
        info.vbios = text(&dev.join("vbios_version")).unwrap_or_default();
        let hands = env.is_led(&info.key);
        Amd { env, dev, info, lead: Leader::default(), hands }
    }

    fn mon(&self) -> Option<PathBuf> {
        hwmon(&self.dev)
    }

    fn table(&self) -> Option<Table> {
        text(&self.dev.join("pp_od_clk_voltage")).map(|t| table(&t))
    }

    fn put(&self, file: &str, value: &str) -> Result<(), String> {
        self.env.write(&self.dev.join(file), &format!("{value}\n"))
    }

    fn power(&self) -> Option<Knob> {
        let mon = self.mon()?;
        let w = |n: &str| num::<u64>(&mon.join(n)).map(|v| (v / 1_000_000) as i32);
        let (now, max) = (w("power1_cap")?, w("power1_cap_max")?);
        let factory = w("power1_cap_default").unwrap_or(now);
        // Old cards name zero as the lowest: with that they would not draw a picture any more.
        let min = w("power1_cap_min").unwrap_or(0).max(factory / 4);
        Some(Knob { factory, ..Knob::new("power", now, (min, max), false)? })
    }

    fn firmware(&self) -> Option<Firmware> {
        firmware_curve(&text(&self.dev.join("gpu_od/fan_ctrl/fan_curve"))?)
    }

    fn led_by_us(&self) -> bool {
        self.firmware().is_none() && self.mon().is_some_and(|m| m.join("pwm1").exists() && m.join("pwm1_enable").exists())
    }

    /// The hottest place that has its own limit: the junction, or the edge on older cards.
    fn hot(&self) -> Option<(f32, f32)> {
        let mon = self.mon()?;
        let t = temps(&mon);
        let i = t.iter().position(|(n, _)| n == "junction").or(t.iter().position(|(n, _)| n == "edge" || n.is_empty()))?;
        let crit = num::<f32>(&mon.join(format!("temp{}_crit", i + 1))).map_or(100.0, |v| v / 1000.0);
        Some((t[i].1, crit))
    }

    fn set_fan(&mut self, t: &Tuning) -> Result<(), String> {
        let ctl = self.dev.join("gpu_od/fan_ctrl");
        if let Some(fw) = self.firmware() {
            let curve = ctl.join("fan_curve");
            let points = match &t.fan {
                None => vec![],
                Some(Fan::Curve(p)) => p.clone(),
                Some(Fan::Fixed(v)) => (0..CURVE_POINTS as i32).map(|i| (fw.temp.0 + (fw.temp.1 - fw.temp.0) * i / (CURVE_POINTS as i32 - 1), *v)).collect(),
            };
            if points.is_empty() {
                self.env.write(&curve, "r\n")?;
            }
            for (i, (temp, speed)) in points.iter().enumerate() {
                self.env.write(&curve, &format!("{i} {temp} {speed}\n"))?;
            }
            self.env.write(&curve, "c\n")?;
            let zero = ctl.join("fan_zero_rpm_enable");
            if zero.exists() {
                // A fixed speed means that speed.
                let stops = t.fan_stops.or(matches!(t.fan, Some(Fan::Fixed(_))).then_some(false));
                self.env.write(&zero, &stops.map_or("r\n".into(), |on| format!("{}\n", i32::from(on))))?;
                self.env.write(&zero, "c\n")?;
            }
            return Ok(());
        }
        self.lead.fan = None;
        if t.fan.is_none() || !self.led_by_us() {
            // Held by another program or by the service before this one: free as well.
            self.hands = true;
            self.free_fan();
            return Ok(());
        }
        let crit = self.hot().ok_or("no temperature")?.1;
        self.lead = Leader { fan: t.fan.clone(), last: None, alarm: (crit - 10.0).min(95.0) };
        self.turn_fan().map(|_| ())
    }
}

impl Card for Amd {
    fn info(&self) -> &Info {
        &self.info
    }

    fn live(&mut self) -> Live {
        if asleep(&self.dev) {
            return Live { asleep: true, ..Live::default() };
        }
        let d = |f: &str| self.dev.join(f);
        let mut l = Live {
            load: num(&d("gpu_busy_percent")),
            mem_load: num(&d("mem_busy_percent")),
            vram_used: num(&d("mem_info_vram_used")),
            vram_total: num(&d("mem_info_vram_total")).filter(|v| *v > 0),
            pcie: links(&self.dev).0,
            held_by: std::fs::read(d("gpu_metrics")).map(|m| brakes(&m)).unwrap_or_default(),
            ..Live::default()
        };
        if let Some(mon) = self.mon() {
            let n = |f: &str| num::<u64>(&mon.join(f));
            l.temps = temps(&mon);
            l.core_mhz = n("freq1_input").map(|v| (v / 1_000_000) as u32);
            l.mem_mhz = n("freq2_input").map(|v| (v / 1_000_000) as u32);
            l.voltage_mv = n("in0_input").map(|v| v as u32).filter(|v| *v > 0);
            l.power_w = n("power1_average").or(n("power1_input")).map(|v| v as f32 / 1e6);
            l.fan_rpm = n("fan1_input").map(|v| v as u32);
            l.fan_pct = n("pwm1").map(|v| v as f32 * 100.0 / n("pwm1_max").filter(|m| *m > 0).unwrap_or(255) as f32);
        }
        l
    }

    fn caps(&mut self) -> Caps {
        let mut c = Caps::default();
        let od = self.table();
        let open = text(&self.env.proc.join("cmdline")).is_some_and(|l| l.contains(crate::boot_args::AMDGPU_OVERCLOCK_ARG));
        c.locked = self.info.driver == "amdgpu" && od.is_none() && self.power().is_some() && !open;
        c.knobs.extend(self.power());
        c.knobs.extend(self.env.with_originals(&self.info.key, od.map(|t| t.knobs()).unwrap_or_default()));
        if let Some(m) = text(&self.dev.join("power_dpm_force_performance_level")) {
            c.modes = ["auto", "low", "high"].map(String::from).into();
            let (all, now) = workloads(&text(&self.dev.join("pp_power_profile_mode")).unwrap_or_default());
            c.workloads = all;
            c.workload = now;
            c.mode = if c.modes.contains(&m) { m } else { "auto".into() };
        }
        c.fan = if let Some(f) = self.firmware() {
            let zero = text(&self.dev.join("gpu_od/fan_ctrl/fan_zero_rpm_enable"));
            Some(FanCaps { temp: f.temp, speed: f.speed, stops: zero.and_then(|z| z.lines().nth(1)?.trim().parse::<i32>().ok()).map(|v| v == 1) })
        } else {
            self.led_by_us().then_some(FanCaps { temp: (30, 100), speed: (0, 100), stops: None })
        };
        c
    }

    fn apply(&mut self, t: &Tuning) -> Result<(), String> {
        let level = "power_dpm_force_performance_level";
        let has_level = self.dev.join(level).exists();
        if let Some(od) = self.table() {
            self.env.keep_originals(&self.info.key, &od.knobs())?;
            // Some cards take a table only with the clocks held by hand.
            if has_level {
                self.put(level, "manual")?;
            }
            self.put("pp_od_clk_voltage", "r")?;
            self.put("pp_od_clk_voltage", "c")?;
            // The levels as the maker set them.
            let od = self.table().unwrap_or(od);
            let commands = od.commands(t);
            for c in &commands {
                self.put("pp_od_clk_voltage", c)?;
            }
            if !commands.is_empty() {
                self.put("pp_od_clk_voltage", "c")?;
            }
        }
        if let Some(p) = self.power() {
            let want = t.knobs.get("power").copied().unwrap_or(p.factory);
            if want != p.now {
                let mon = self.mon().ok_or("no sensors")?;
                self.env.write(&mon.join("power1_cap"), &format!("{}\n", i64::from(want) * 1_000_000))?;
            }
        }
        if has_level {
            match t.workload {
                Some(w) => {
                    self.put(level, "manual")?;
                    self.put("pp_power_profile_mode", &w.to_string())?;
                }
                None => {
                    let (all, now) = workloads(&text(&self.dev.join("pp_power_profile_mode")).unwrap_or_default());
                    if let Some((first, _)) = all.first().filter(|f| now.is_some_and(|n| n != f.0)) {
                        self.put(level, "manual")?;
                        // Some cards choose it by themselves and refuse: `auto` below settles it.
                        let _ = self.put("pp_power_profile_mode", &first.to_string());
                    }
                    self.put(level, t.mode.as_deref().unwrap_or("auto"))?;
                }
            }
        }
        self.set_fan(t)
    }

    fn turn_fan(&mut self) -> Result<bool, String> {
        if self.lead.fan.is_none() {
            return Ok(false);
        }
        if asleep(&self.dev) {
            return Ok(true);
        }
        let (Some((temp, _)), Some(mon)) = (self.hot(), self.mon()) else {
            self.free_fan();
            return Err("the temperature is gone, the fan is back with the card".into());
        };
        let auto = num::<i32>(&mon.join("pwm1_enable")) != Some(1);
        if auto {
            // At the start, and after a reset of the card.
            self.env.led(&self.info.key, true)?;
            self.hands = true;
            self.env.write(&mon.join("pwm1_enable"), "1\n").inspect_err(|_| self.lead.fan = None)?;
            self.lead.last = None;
        }
        if let Some(pct) = self.lead.step(temp) {
            let top = num::<i32>(&mon.join("pwm1_max")).unwrap_or(255);
            if let Err(e) = self.env.write(&mon.join("pwm1"), &format!("{}\n", pct * top / 100)) {
                self.free_fan();
                return Err(e);
            }
        }
        Ok(true)
    }

    fn free_fan(&mut self) {
        self.lead.fan = None;
        if !std::mem::take(&mut self.hands) {
            return;
        }
        if let Some(p) = self.mon().map(|m| m.join("pwm1_enable")).filter(|p| num::<i32>(p) == Some(1)) {
            let _ = self.env.write(&p, "2\n").inspect_err(|e| eprintln!("[gpu] {e}"));
        }
        let _ = self.env.led(&self.info.key, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RX9070: &str = "OD_SCLK_OFFSET:\n0Mhz\nOD_MCLK:\n0: 97Mhz\n1: 1259MHz\n\0\0  OD_VDDGFX_OFFSET:\n-50mV\n   OD_RANGE:\nSCLK_OFFSET:    -500Mhz       1000Mhz\nMCLK:      97Mhz       1500Mhz\nVDDGFX_OFFSET:    -200mv          0mv\n";
    const RX5700: &str = "OD_SCLK:\n0: 800Mhz\n1: 2064Mhz\nOD_MCLK:\n1: 875MHz\nOD_VDDC_CURVE:\n0: 800MHz 716mV\n1: 1432MHz 811mV\n2: 2064MHz 1190mV\nOD_RANGE:\nSCLK:     800Mhz       2150Mhz\nMCLK:     625Mhz        950Mhz\nVDDC_CURVE_SCLK[0]:     800Mhz       2150Mhz\nVDDC_CURVE_VOLT[0]:     750mV        1200mV\nVDDC_CURVE_SCLK[1]:     800Mhz       2150Mhz\nVDDC_CURVE_VOLT[1]:     750mV        1200mV\nVDDC_CURVE_SCLK[2]:     800Mhz       2150Mhz\nVDDC_CURVE_VOLT[2]:     750mV        1200mV\n";
    const RX580: &str = "OD_SCLK:\n0:        300MHz        750mV\n1:        600MHz        769mV\nOD_MCLK:\n0:        300MHz        750mV\n1:       1000MHz        825mV\nOD_RANGE:\nSCLK:     300MHz       2000MHz\nMCLK:     300MHz       2250MHz\nVDDC:     750mV        1200mV\n";
    const RX6600: &str = "OD_SCLK:\n0: 2600Mhz\n1: 2700Mhz\nOD_MCLK:\n0: 97Mhz\n1: 925MHz\nOD_VDDGFX_OFFSET:\n0mV\nOD_RANGE:\nSCLK:     500Mhz       2900Mhz\nMCLK:     674Mhz        950Mhz\n";

    fn names(t: &str) -> Vec<String> {
        table(t).knobs().into_iter().map(|k| k.name).collect()
    }

    fn set(v: &[(&str, i32)]) -> Tuning {
        Tuning { knobs: v.iter().map(|(n, v)| (n.to_string(), *v)).collect(), ..Tuning::default() }
    }

    #[test]
    fn tables_of_real_cards() {
        let t = table(&RX9070.replace('\0', ""));
        assert_eq!(names(&RX9070.replace('\0', "")), ["mem_min", "mem_max", "core_offset", "voltage"]);
        assert_eq!((t.voltage, t.range["VDDGFX_OFFSET"]), (Some(-50), (-200, 0)));
        assert_eq!(t.commands(&set(&[("core_offset", 100), ("mem_max", 1400), ("voltage", -80)])), ["m 1 1400", "s 100", "vo -80"]);
        // The first point has less than the driver itself allows: it is left alone.
        assert_eq!(names(RX5700), ["core_min", "core_max", "mem_max", "curve1_mv", "curve2_mv"]);
        assert_eq!(table(RX5700).commands(&set(&[("core_max", 2100), ("curve1_mv", 800)])), ["s 1 2100", "vc 1 1432 800", "vc 2 2100 1190"]);
        assert_eq!(names(RX580)[..3], ["core0_mhz", "core0_mv", "core1_mhz"]);
        assert_eq!(table(RX580).commands(&set(&[("mem1_mhz", 1100), ("core1_mv", 760)])), ["s 1 600 760", "m 1 1100 825"]);
        // No limit told for the voltage: not offered. The lowest memory clock is out of range.
        assert_eq!(names(RX6600), ["core_min", "core_max", "mem_max"]);
        assert!(table("").knobs().is_empty() && table("r").knobs().is_empty());
    }

    #[test]
    fn workloads_old_and_new() {
        let old = "NUM        MODE_NAME     SCLK_UP_HYST\n  0   BOOTUP_DEFAULT:        -\n  1 3D_FULL_SCREEN *:        0              100\n  6           CUSTOM:        -\n";
        assert_eq!(workloads(old), (vec![(0, "BOOTUP_DEFAULT".into()), (1, "3D_FULL_SCREEN".into())], Some(1)));
        let new = "PROFILE_INDEX(NAME) CLOCK_TYPE(NAME) FPS\n 0 BOOTUP_DEFAULT :\n                    0(       GFXCLK)       0       1\n 5        COMPUTE*:\n                    1(         FCLK)       0\n";
        assert_eq!(workloads(new), (vec![(0, "BOOTUP_DEFAULT".into()), (5, "COMPUTE".into())], Some(5)));
    }

    #[test]
    fn what_holds_the_card_back() {
        let mut m = vec![0u8; 120];
        (m[2], m[3]) = (1, 3);
        assert!(brakes(&m).is_empty());
        m[112] = 1;
        m[116] = 0x10;
        assert_eq!(brakes(&m), [Brake::Power, Brake::Heat]);
        m[112..].fill(0xFF);
        assert!(brakes(&m).is_empty());
    }
}
