//! The processor's part of the service: keeps the frequencies a person chose (Settings →
//! Processor) after a start, sleep, a core that came back and a change of the power mode, and
//! reads what only root may: power and voltage.
//!
//! The governor and the energy preference belong to both this and the power mode; chosen here, they
//! stay above it. On a board whose maker's own modes are known (`maker_modes`) the power mode also
//! brings frequency limits; those a person chose stay above them too.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use favor_config::cpu_tuning::{CpuLimit, CpuTuningConfig, MakerMode, Priority};
use favor_sys::cpu::{ticks, Root, Vendor};
use favor_sys::cpu_control as control;
use favor_sys::maker_modes::{self, Bounds};
use favor_sys::power::PowerMode;
use favor_sys::ram_speed;
use serde::{Deserialize, Serialize};

use crate::cpu_live::Meter;
use crate::Failure;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuRequest {
    State,
    /// Power and voltage now.
    Live,
    /// Frequencies in kHz for the policies with these first cores (none named: for all);
    /// `None`: no limit. `sure`: also one with which the system would crawl.
    Limits { cpus: Vec<u32>, min: Option<u32>, max: Option<u32>, sure: bool },
    Turbo(bool),
    /// `None`: as the power mode decides.
    Governor(Option<String>),
    Preference(Option<String>),
    /// One of the modes of the maker; `None`: as the power mode decides.
    Maker(Option<MakerMode>),
    /// Who gets the warmth of the chip; `None`: as the system finds best.
    Priority(Option<Priority>),
    /// One of the speeds of the memory in kB/s; `None`: the kernel chooses by the load.
    Memory(Option<u32>),
    /// The processor back to how it and the power mode have it; the speed of the memory stays.
    Reset,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuState {
    pub config: CpuTuningConfig,
    /// Watts by the part of the processor: `pkg`, `cores`, `ram`…
    pub watts: BTreeMap<String, f32>,
    /// Volts by the kernel's number of the core.
    pub volts: BTreeMap<u32, f32>,
}

/// How it was before the first change since the start of the computer.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Before {
    turbo: Option<bool>,
    governor: Option<String>,
    preference: Option<String>,
}

/// In hundredths; what was not measured counts as all of it.
fn share_of(part: u64, whole: u64) -> u64 {
    if whole == 0 { 100 } else { (part * 100 / whole).min(100) }
}

pub struct Processor {
    /// Where the settings are kept.
    root: PathBuf,
    sys: Root,
    /// Goes with a restart of the computer, not with one of the service.
    before: PathBuf,
    name: String,
    config: CpuTuningConfig,
    /// The modes of the maker of this board, if known.
    makers: &'static [Bounds],
    mode: PowerMode,
    /// The folder of the graphics on the same chip.
    graphics: Option<PathBuf>,
    /// The busy time of the graphics when it was last asked for, us, and that moment.
    worked: Option<(u64, std::time::Instant)>,
    /// What each processor had done then: busy and all ticks.
    ticks: BTreeMap<Option<u32>, (u64, u64)>,
    /// What is left to the processor and to the graphics, in hundredths (`share`).
    pub caps: (Option<u32>, Option<u32>),
    /// What is in force: the choice of the person and what the mode adds.
    applied: CpuTuningConfig,
    pub meter: Meter,
}

impl Processor {
    pub fn new(root: &Path, sys: Root, before: &Path) -> Self {
        let cpu = sys.cpu();
        let mut config = CpuTuningConfig::load(root);
        if config.processor != cpu.name {
            config = CpuTuningConfig { processor: cpu.name.clone(), ..Default::default() };
        }
        let meter = Meter::new(sys.clone(), cpu.vendor == Vendor::Intel);
        let board = fs::read(sys.at("proc/device-tree/compatible")).unwrap_or_default();
        let board: Vec<String> = board.split(|b| *b == 0).map(|s| String::from_utf8_lossy(s).into_owned()).collect();
        let applied = fs::read(before.with_extension("applied")).ok().and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default();
        Self { root: root.into(), graphics: maker_modes::graphics(&sys), sys, before: before.into(), name: cpu.name, config, makers: maker_modes::of(&board), mode: PowerMode::Balanced, worked: None, ticks: BTreeMap::new(), caps: (None, None), applied, meter }
    }

    /// The mode in which the whole device runs, the choice of a person included.
    pub fn strength(&self, mode: PowerMode) -> PowerMode {
        match self.config.maker {
            None => mode,
            Some(MakerMode::Saver) => PowerMode::PowerSaver,
            Some(MakerMode::Balance) => PowerMode::Balanced,
            Some(MakerMode::Strong | MakerMode::Full) => PowerMode::Performance,
        }
    }

    pub fn priority(&self) -> Option<Priority> {
        self.config.priority
    }

    /// The graphics now, if they share the chip: the part of their frequency that is used, their
    /// limit, the highest they have. The frequency alone says nothing: a mode may hold it up while
    /// nothing is drawn.
    pub fn graphics(&mut self) -> Option<(u64, u64, u64)> {
        let dir = self.graphics.clone()?;
        let n = |f: &str| fs::read_to_string(dir.join(f)).ok()?.trim().parse::<u64>().ok();
        let now = n("device/gpu_busy_time_us").map(|us| (us, std::time::Instant::now()));
        let load = now.zip(self.worked).map_or(100, |(a, b)| share_of(a.0.saturating_sub(b.0), (a.1 - b.1).as_micros() as u64));
        self.worked = now;
        Some((n("cur_freq")? * load / 100, n("max_freq")?, self.graphics_steps().into_iter().max()?))
    }

    fn graphics_steps(&self) -> Vec<u64> {
        let all = self.graphics.as_ref().and_then(|d| fs::read_to_string(d.join("available_frequencies")).ok()).unwrap_or_default();
        all.split_whitespace().filter_map(|s| s.parse().ok()).collect()
    }

    /// The cluster that is held down the most among those that work: the part of its frequency that
    /// its busiest core uses, its limit, and the limit asked for.
    pub fn hottest(&mut self) -> Option<(u64, u64, u64)> {
        let now: BTreeMap<_, _> = ticks(&fs::read_to_string(self.sys.at("proc/stat")).unwrap_or_default()).into_iter().collect();
        let before = std::mem::replace(&mut self.ticks, now);
        let load = |cpus: &[u32]| {
            let of = |c: &u32| {
                let (a, b) = (self.ticks.get(&Some(*c))?, before.get(&Some(*c))?);
                Some(share_of(a.0.saturating_sub(b.0), a.1.saturating_sub(b.1)))
            };
            cpus.iter().filter_map(of).max().unwrap_or(100)
        };
        let all = self.sys.policies().into_iter().filter_map(|p| {
            let is: u64 = fs::read_to_string(p.dir.join("scaling_cur_freq")).ok()?.trim().parse().ok()?;
            let asked = self.applied.limit(p.id).and_then(|l| control::fitted(&p, l).max).unwrap_or(p.highest);
            Some((is * load(&p.cpus) / 100, u64::from(p.max.max(1)), u64::from(asked.max(1))))
        });
        // A cluster at rest wants nothing.
        all.min_by_key(|(is, limit, asked)| (is * 2 < *limit, limit * 1000 / asked))
    }

    /// What has to be in force with this choice, and the highest frequency of the graphics.
    fn wanted(&self, chosen: &CpuTuningConfig) -> (CpuTuningConfig, Option<u64>) {
        let (mut c, mut graphics) = self.of_mode(chosen);
        if let Some(cap) = self.caps.0 {
            for p in self.sys.policies() {
                let most = (u64::from(p.highest) * u64::from(cap) / 100) as u32;
                let l = c.limit(p.id).copied().unwrap_or(CpuLimit { cpu: p.id, min: None, max: None });
                c.limits.retain(|o| o.cpu != p.id);
                let max = l.max.map_or(most, |m| m.min(most));
                c.limits.push(CpuLimit { min: l.min.map(|m| m.min(max)), max: Some(max), ..l });
            }
            c.limits.sort_by_key(|l| l.cpu);
        }
        if let Some(cap) = self.caps.1 {
            let most = self.graphics_steps().into_iter().max().unwrap_or(0) * u64::from(cap) / 100;
            graphics = Some(graphics.map_or(most, |g| g.min(most)));
        }
        (c, graphics)
    }

    fn of_mode(&self, chosen: &CpuTuningConfig) -> (CpuTuningConfig, Option<u64>) {
        let mut c = chosen.clone();
        if self.makers.is_empty() {
            return (c, None);
        }
        let by = |m| self.makers.iter().find(|b| b.mode == m);
        let (bounds, lowest_only) = match (chosen.maker, self.mode) {
            (Some(MakerMode::Full), _) => {
                c.governor = Some("performance".into());
                (None, false)
            }
            (Some(m), _) => {
                c.governor = Some("schedutil".into());
                (by(m), false)
            }
            (None, PowerMode::PowerSaver) => (by(MakerMode::Saver), false),
            // Nothing held back, and never as slow as at rest.
            (None, PowerMode::Performance) => (by(MakerMode::Strong), true),
            (None, PowerMode::Balanced) => (None, false),
        };
        let Some(b) = bounds else { return (c, None) };
        for &(cpu, min, max) in b.cpu {
            let own = c.limit(cpu).copied().unwrap_or(CpuLimit { cpu, min: None, max: None });
            c.limits.retain(|l| l.cpu != cpu);
            let max = own.max.or((!lowest_only).then_some(max));
            let min = own.min.unwrap_or(min).min(max.unwrap_or(u32::MAX));
            c.limits.push(CpuLimit { cpu, min: Some(min), max });
        }
        c.limits.sort_by_key(|l| l.cpu);
        (c, (!lowest_only).then_some(b.gpu))
    }

    /// The graphics never go above this; `None`: all their frequencies.
    fn limit_graphics(&self, top: Option<u64>) {
        let (Some(dir), steps) = (&self.graphics, self.graphics_steps()) else { return };
        let Some(max) = steps.iter().copied().filter(|s| top.is_none_or(|t| *s <= t)).max().or(steps.iter().copied().min()) else { return };
        // Heat may hold them lower still: what was asked is known only here.
        let file = self.before.with_extension("graphics");
        let asked = fs::read_to_string(&file).ok().and_then(|t| t.trim().parse().ok());
        if asked == Some(max) || (asked.is_none() && top.is_none() && self.makers.is_empty()) {
            return;
        }
        if let Err(e) = fs::write(dir.join("max_freq"), max.to_string()).and_then(|()| fs::write(&file, max.to_string())) {
            eprintln!("[favor-power] graphics: {e}");
        }
    }

    /// Brings the processor from what is in force to what this choice and the mode want.
    fn apply(&mut self, chosen: &CpuTuningConfig) -> bool {
        let (new, graphics) = self.wanted(chosen);
        if !new.is_free() {
            self.remember();
        }
        let old = std::mem::replace(&mut self.applied, new.clone());
        self.release(&old, &new);
        self.limit_graphics(graphics);
        if old != new {
            let file = self.before.with_extension("applied");
            let done = if new.is_free() { fs::remove_file(&file).or(Ok(())) } else { serde_json::to_vec(&new).map_err(std::io::Error::other).and_then(|t| fs::write(&file, t)) };
            if let Err::<(), std::io::Error>(e) = done {
                eprintln!("[favor-power] processor: {e}");
            }
        }
        control::keep(&self.sys, &new)
    }

    /// There is something to keep.
    pub fn is_set(&self) -> bool {
        !self.config.is_free() || !self.applied.is_free()
    }

    /// The files another program may change under a choice made here.
    pub fn watched(&self) -> Vec<PathBuf> {
        let mut names = Vec::new();
        if self.applied.governor.is_some() {
            names.push("scaling_governor");
        }
        if self.applied.preference.is_some() {
            names.push("energy_performance_preference");
        }
        self.sys.policies().iter().flat_map(|p| names.iter().map(|n| p.dir.join(n)).collect::<Vec<_>>()).collect()
    }

    /// What the power mode writes to where there is nothing better.
    pub fn governors(&self) -> Vec<PathBuf> {
        self.sys.policies().iter().map(|p| p.dir.join("scaling_governor")).collect()
    }

    /// Once at the start of the service, before anything is remembered.
    pub fn start(&mut self) {
        if self.config.turbo.is_none() && control::turbo_left_off(&self.sys) && !control::set_turbo(&self.sys, true) {
            eprintln!("[favor-power] processor: the highest frequencies stay off");
        }
    }

    pub fn look(&mut self, mode: PowerMode) {
        self.mode = mode;
        if self.is_set() || !self.makers.is_empty() {
            let chosen = self.config.clone();
            self.apply(&chosen);
        }
    }

    fn remember(&self) {
        if self.before.exists() {
            return;
        }
        let b = Before { turbo: control::turbo(&self.sys), governor: control::governor(&self.sys), preference: control::preference(&self.sys) };
        if let Err(e) = serde_json::to_vec(&b).map_err(std::io::Error::other).and_then(|t| fs::write(&self.before, t)) {
            eprintln!("[favor-power] processor: {e}");
        }
    }

    fn before(&self) -> Before {
        fs::read(&self.before).ok().and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default()
    }

    /// Takes off what `old` had and `new` has no more. The preference after the governor.
    fn release(&self, old: &CpuTuningConfig, new: &CpuTuningConfig) {
        let b = self.before();
        if let (Some(_), None, Some(t)) = (old.turbo, new.turbo, b.turbo) {
            control::set_turbo(&self.sys, t);
        }
        if let (Some(_), None, Some(g)) = (&old.governor, &new.governor, &b.governor) {
            control::set_governor(&self.sys, g);
        }
        if let (Some(_), None, Some(e)) = (&old.preference, &new.preference, &b.preference) {
            control::set_preference(&self.sys, e);
        }
        if old.memory.is_some() && new.memory.is_none() {
            ram_speed::set(&self.sys, None);
        }
        for p in self.sys.policies() {
            let (o, n) = (old.limit(p.id), new.limit(p.id));
            let gone = |side: fn(&CpuLimit) -> Option<u32>| o.and_then(side).is_some() && n.and_then(side).is_none();
            control::free_limit(&p, gone(|l| l.min), gone(|l| l.max));
        }
    }

    fn state(&self) -> CpuState {
        CpuState { config: self.config.clone(), ..Default::default() }
    }

    /// The answer, and whether the power mode has to be set anew: it decides something again.
    pub fn answer(&mut self, req: &CpuRequest) -> (Result<CpuState, Failure>, bool) {
        let old = self.config.clone();
        let mut new = old.clone();
        new.processor.clone_from(&self.name);
        let policies = self.sys.policies();
        match req {
            CpuRequest::State => return (Ok(self.state()), false),
            CpuRequest::Live => {
                let (watts, volts) = self.meter.read();
                return (Ok(CpuState { watts, volts, ..self.state() }), false);
            }
            CpuRequest::Limits { cpus, min, max, sure } => {
                if policies.is_empty() {
                    return (Err(Failure::Unsupported), false);
                }
                let chosen: Vec<_> = policies.iter().filter(|p| cpus.is_empty() || cpus.contains(&p.id)).collect();
                let lowest = chosen.iter().map(|p| p.lowest).min().unwrap_or(u32::MAX);
                let highest = chosen.iter().map(|p| p.highest).max().unwrap_or(0);
                let inside = |v: &Option<u32>| v.is_none_or(|v| (lowest..=highest).contains(&v));
                let all_known = cpus.iter().all(|c| policies.iter().any(|p| p.id == *c));
                if !all_known || !inside(min) || !inside(max) || matches!((min, max), (Some(a), Some(b)) if a > b) {
                    return (Err(Failure::BadRequest), false);
                }
                for p in chosen {
                    new.limits.retain(|l| l.cpu != p.id);
                    let mut l = control::fitted(p, &CpuLimit { cpu: p.id, min: *min, max: *max });
                    // The end of what a slower core can do is no limit for it.
                    l.max = l.max.filter(|m| *m < p.highest);
                    l.min = l.min.filter(|m| *m != p.usual_min);
                    if l.min.is_some() || l.max.is_some() {
                        new.limits.push(l);
                    }
                }
                new.limits.sort_by_key(|l| l.cpu);
                if !sure && control::too_low(&policies, &new) && !control::too_low(&policies, &old) {
                    return (Err(Failure::TooLow), false);
                }
            }
            CpuRequest::Turbo(on) => {
                if control::turbo(&self.sys).is_none() {
                    return (Err(Failure::Unsupported), false);
                }
                self.remember();
                new.turbo = (self.before().turbo != Some(*on)).then_some(*on);
            }
            CpuRequest::Governor(g) => {
                if g.as_ref().is_some_and(|g| !control::governors(&self.sys).contains(g)) {
                    return (Err(Failure::BadRequest), false);
                }
                new.governor.clone_from(g);
                if g.is_some() {
                    new.maker = None;
                }
            }
            CpuRequest::Preference(e) => {
                if e.as_ref().is_some_and(|e| !control::preferences(&self.sys).contains(e)) {
                    return (Err(Failure::BadRequest), false);
                }
                new.preference.clone_from(e);
            }
            CpuRequest::Maker(m) => {
                if self.makers.is_empty() {
                    return (Err(Failure::Unsupported), false);
                }
                new.maker = *m;
                if m.is_some() {
                    new.governor = None;
                }
            }
            CpuRequest::Priority(p) => {
                if self.graphics.is_none() {
                    return (Err(Failure::Unsupported), false);
                }
                new.priority = *p;
            }
            CpuRequest::Memory(speed) => {
                let Some(ram) = ram_speed::read(&self.sys) else { return (Err(Failure::Unsupported), false) };
                if speed.is_some_and(|s| !ram.steps.contains(&s)) {
                    return (Err(Failure::BadRequest), false);
                }
                new.memory = *speed;
            }
            CpuRequest::Reset => new = CpuTuningConfig { processor: self.name.clone(), memory: old.memory, ..Default::default() },
        }
        self.remember();
        let mode_decides = (old.governor.is_some() && new.governor.is_none()) || (old.maker.is_some() && new.maker.is_none()) || (old.preference.is_some() && new.preference.is_none());
        let saved = if self.apply(&new) { new.save(&self.root).map_err(|e| eprintln!("[favor-power] settings: {e}")).map_err(|()| Failure::NotSaved) } else { Err(Failure::Refused) };
        if let Err(f) = saved {
            // Half of a refused change is not left behind.
            self.apply(&old);
            return (Err(f), mode_decides);
        }
        self.config = new;
        (Ok(self.state()), mode_decides)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_sys::cpu::fake;

    struct Pc {
        dir: tempfile::TempDir,
        sys: Root,
    }

    impl Pc {
        fn new(make: fn(&Path) -> Root) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let sys = make(&dir.path().join("root"));
            Self { sys, dir }
        }
        fn service(&self) -> Processor {
            Processor::new(self.dir.path(), self.sys.clone(), &self.dir.path().join("before"))
        }
        fn read(&self, id: u32, f: &str) -> String {
            fs::read_to_string(self.sys.cpu_dir().join(format!("cpufreq/policy{id}/{f}"))).unwrap().trim().into()
        }
        fn write(&self, id: u32, f: &str, v: &str) {
            fs::write(self.sys.cpu_dir().join(format!("cpufreq/policy{id}/{f}")), v).unwrap();
        }
    }

    fn limits(cpus: &[u32], min: Option<u32>, max: Option<u32>) -> CpuRequest {
        CpuRequest::Limits { cpus: cpus.to_vec(), min, max, sure: false }
    }

    #[test]
    fn limits_for_all_and_for_one_and_after_a_start() {
        let pc = Pc::new(fake::intel);
        let mut s = pc.service();
        let st = s.answer(&limits(&[], None, Some(5_000_000))).0.unwrap();
        // The small cores do not reach that: there is nothing to limit on them.
        assert_eq!(st.config.limits.iter().map(|l| l.cpu).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!((pc.read(0, "scaling_max_freq"), pc.read(4, "scaling_max_freq")), ("5000000".into(), "4700000".into()));
        s.answer(&limits(&[4], Some(1_000_000), Some(2_000_000))).0.unwrap();
        // Forgotten by the kernel in a restart, a core gone and come back.
        for id in [0, 4] {
            pc.write(id, "scaling_max_freq", "5900000");
        }
        let mut s = pc.service();
        s.look(PowerMode::Balanced);
        assert_eq!((pc.read(0, "scaling_max_freq"), pc.read(4, "scaling_max_freq"), pc.read(4, "scaling_min_freq")), ("5000000".into(), "2000000".into(), "1000000".into()));
        s.answer(&CpuRequest::Reset).0.unwrap();
        assert!(!s.is_set());
        assert!(!favor_config::cpu_tuning::path(pc.dir.path()).exists());
        let p = pc.sys.policies();
        assert_eq!((p[0].max, p[4].min, p[4].max), (5_900_000, 800_000, 4_700_000));
    }

    #[test]
    fn amd_can_be_let_lower_than_it_goes_by_itself() {
        let pc = Pc::new(fake::amd);
        let mut s = pc.service();
        let st = s.answer(&limits(&[], Some(400_000), Some(5_881_000))).0.unwrap();
        assert_eq!((st.config.limits.len(), st.config.limits[0].min, st.config.limits[0].max), (4, Some(400_000), None));
        assert_eq!(pc.read(1, "scaling_min_freq"), "400000");
        assert!(s.answer(&limits(&[], Some(2_983_000), Some(5_881_000))).0.unwrap().config.limits.is_empty());
    }

    #[test]
    fn values_nobody_offers_change_nothing() {
        for make in [fake::intel as fn(&Path) -> Root, fake::amd, fake::snapdragon_8_gen_1, fake::snapdragon_8_elite] {
            let pc = Pc::new(make);
            let mut s = pc.service();
            for bad in [
                limits(&[], Some(1), None),
                limits(&[], None, Some(9_900_000)),
                limits(&[77], None, None),
                limits(&[0], Some(1_700_000), Some(1_000_000)),
                CpuRequest::Governor(Some("userspace".into())),
                CpuRequest::Governor(Some("../../x".into())),
                CpuRequest::Preference(Some("fast".into())),
            ] {
                assert_eq!(s.answer(&bad).0, Err(Failure::BadRequest), "{bad:?}");
            }
            assert!(!s.is_set() && !pc.dir.path().join("before").exists());
        }
    }

    #[test]
    fn a_crawling_system_has_to_be_wanted() {
        let pc = Pc::new(fake::snapdragon_8_elite);
        let mut s = pc.service();
        assert_eq!(s.answer(&limits(&[], None, Some(1_100_000))).0, Err(Failure::TooLow));
        assert_eq!(pc.read(6, "scaling_max_freq"), "4320000");
        // One slow part is no harm.
        s.answer(&limits(&[0], None, Some(1_100_000))).0.unwrap();
        assert_eq!(pc.read(0, "scaling_max_freq"), "1017600");
        s.answer(&CpuRequest::Limits { cpus: vec![], min: None, max: Some(1_100_000), sure: true }).0.unwrap();
        assert_eq!(pc.read(6, "scaling_max_freq"), "1017600");
        // Widening it a little again is no reason to ask about the highest.
        assert_eq!(s.answer(&limits(&[], None, None)).0.unwrap().config.limits, []);
    }

    #[test]
    fn turbo_and_preference_go_back() {
        let pc = Pc::new(fake::amd);
        let mut s = pc.service();
        assert_eq!(s.answer(&CpuRequest::Turbo(false)).0.unwrap().config.turbo, Some(false));
        assert_eq!(control::turbo(&pc.sys), Some(false));
        assert_eq!(s.answer(&CpuRequest::Turbo(true)).0.unwrap().config.turbo, None);
        assert_eq!(control::turbo(&pc.sys), Some(true));

        assert!(s.answer(&CpuRequest::Preference(Some("power".into()))).0.is_ok());
        assert_eq!(s.watched().len(), 4);
        // The power mode wrote its own: the choice made here holds.
        pc.write(2, "energy_performance_preference", "performance");
        s.look(PowerMode::Balanced);
        assert_eq!(pc.read(2, "energy_performance_preference"), "power");
        let (r, mode) = s.answer(&CpuRequest::Preference(None));
        assert!(r.is_ok() && mode);
        assert_eq!(pc.read(2, "energy_performance_preference"), "balance_performance");
        assert!(s.watched().is_empty());
        let pc = Pc::new(fake::snapdragon_8_gen_1);
        assert_eq!(pc.service().answer(&CpuRequest::Turbo(false)).0, Err(Failure::Unsupported));
    }

    #[test]
    fn highest_frequencies_are_on_unless_switched_off() {
        let off = |pc: &Pc| fs::write(pc.sys.cpu_dir().join("cpufreq/boost"), "0").unwrap();
        let pc = Pc::new(fake::snapdragon_8_elite);
        off(&pc);
        let mut s = pc.service();
        s.start();
        assert_eq!(control::turbo(&pc.sys), Some(true));
        assert!(!s.is_set());
        // A person switched them off: that holds after a restart of the computer.
        s.answer(&CpuRequest::Turbo(false)).0.unwrap();
        pc.service().start();
        assert_eq!(control::turbo(&pc.sys), Some(false));
        // On a PC it may be the choice of the BIOS.
        let pc = Pc::new(fake::amd);
        off(&pc);
        pc.service().start();
        assert_eq!(control::turbo(&pc.sys), Some(false));
    }

    #[test]
    fn a_refused_change_leaves_nothing_behind() {
        let pc = Pc::new(fake::intel);
        let mut s = pc.service();
        let f = pc.sys.cpu_dir().join("cpufreq/policy5/scaling_governor");
        fs::remove_file(&f).unwrap();
        std::os::unix::fs::symlink("/dev/null", &f).unwrap();
        fs::write(pc.sys.cpu_dir().join("cpufreq/policy5/scaling_available_governors"), "performance powersave").unwrap();
        assert_eq!(s.answer(&CpuRequest::Governor(Some("performance".into()))).0, Err(Failure::Refused));
        assert_eq!(pc.read(0, "scaling_governor"), "powersave");
        assert!(!s.is_set());
    }

    #[test]
    fn a_speed_of_the_memory_holds_after_a_start() {
        let pc = Pc::new(fake::snapdragon_8_elite);
        assert_eq!(pc.service().answer(&CpuRequest::Memory(None)).0, Err(Failure::Unsupported));
        ram_speed::fake::monitors(&pc.sys, &["2188000 8371200 19046400"; 2], false);
        let mut s = pc.service();
        assert_eq!(s.answer(&CpuRequest::Memory(Some(5))).0, Err(Failure::BadRequest));
        assert_eq!(s.answer(&CpuRequest::Memory(Some(8_371_200))).0.unwrap().config.memory, Some(8_371_200));
        // Gone with a restart.
        ram_speed::set(&pc.sys, None);
        let mut s = pc.service();
        s.look(PowerMode::Balanced);
        assert_eq!(ram_speed::fake::written(&pc.sys), [8_371_200; 2]);
        s.answer(&limits(&[0], None, Some(1_100_000))).0.unwrap();
        s.answer(&CpuRequest::Memory(None)).0.unwrap();
        assert_eq!(ram_speed::fake::written(&pc.sys), [0; 2]);
        assert!(s.is_set());
        s.answer(&CpuRequest::Memory(Some(2_188_000))).0.unwrap();
        s.answer(&limits(&[0], None, Some(1_100_000))).0.unwrap();
        // The processor is let go, the memory is not.
        let left = s.answer(&CpuRequest::Reset).0.unwrap().config;
        assert_eq!((left.memory, left.limits.len(), ram_speed::fake::written(&pc.sys)), (Some(2_188_000), 0, vec![2_188_000; 2]));
        s.answer(&CpuRequest::Memory(None)).0.unwrap();
        assert_eq!((ram_speed::fake::written(&pc.sys), s.is_set()), (vec![0; 2], false));
    }

    #[test]
    fn numbers_of_another_processor_are_not_used() {
        let pc = Pc::new(fake::intel);
        let c = CpuTuningConfig { processor: "Another".into(), limits: vec![CpuLimit { cpu: 0, min: None, max: Some(900_000) }], ..Default::default() };
        c.save(pc.dir.path()).unwrap();
        let mut s = pc.service();
        s.look(PowerMode::Balanced);
        assert_eq!(pc.read(0, "scaling_max_freq"), "5900000");
    }

    /// The Legion Y700 of the fifth generation by its name, with the clusters of a tablet like it.
    fn legion(root: &Path) -> Root {
        let sys = fake::snapdragon_8_elite(root);
        fs::write(root.join("proc/device-tree/compatible"), "lenovo,baldur\0qcom,kaanapali\0").unwrap();
        let gpu = root.join("sys/class/devfreq/3d00000.gpu");
        fs::create_dir_all(&gpu).unwrap();
        fs::write(gpu.join("available_frequencies"), "160000000 646000000 826000000 1200000000\n").unwrap();
        fs::write(gpu.join("max_freq"), "1200000000\n").unwrap();
        sys
    }

    #[test]
    fn the_modes_of_the_maker() {
        let pc = Pc::new(legion);
        let gpu = || fs::read_to_string(pc.sys.at("sys/class/devfreq/3d00000.gpu/max_freq")).unwrap().trim().to_string();
        let now = || {
            let p = pc.sys.policies();
            (pc.read(0, "scaling_governor"), (p[0].min, p[0].max), (p[1].min, p[1].max), gpu())
        };
        let is = |g: &str, a, b, gpu: &str| (g.to_string(), a, b, gpu.to_string());
        let (all, all_big) = ((384_000, 3_532_800), (1_017_600, 4_320_000));
        let free = is("schedutil", all, all_big, "1200000000");
        let mut s = pc.service();
        s.look(PowerMode::Balanced);
        assert_eq!(now(), free);
        assert!(!s.is_set());
        // The power mode alone.
        s.look(PowerMode::PowerSaver);
        assert_eq!(now(), is("schedutil", (384_000, 1_017_600), (1_017_600, 1_017_600), "646000000"));
        // The service starts anew and the mode is another one by then: nothing stays behind.
        let mut s = pc.service();
        s.look(PowerMode::Performance);
        assert_eq!(now(), free);
        // One of the two yields to the other.
        s.caps = (Some(55), None);
        s.look(PowerMode::Performance);
        assert_eq!(now(), is("schedutil", (384_000, 1_017_600), (1_017_600, 1_017_600), "1200000000"));
        s.caps = (None, Some(70));
        s.look(PowerMode::Performance);
        assert_eq!(now(), is("schedutil", all, all_big, "826000000"));
        // The service starts anew meanwhile.
        let mut s = pc.service();
        s.look(PowerMode::Performance);
        assert_eq!(now(), free);
        // Chosen by hand: above the power mode, also after a start.
        s.answer(&CpuRequest::Maker(Some(MakerMode::Balance))).0.unwrap();
        let balance = is("schedutil", (384_000, 1_017_600), (1_017_600, 2_438_400), "826000000");
        assert_eq!(now(), balance);
        let mut s = pc.service();
        s.look(PowerMode::PowerSaver);
        assert_eq!((now(), s.strength(PowerMode::PowerSaver)), (balance, PowerMode::Balanced));
        s.answer(&CpuRequest::Maker(Some(MakerMode::Full))).0.unwrap();
        assert_eq!(now(), is("performance", all, all_big, "1200000000"));
        assert!(!s.watched().is_empty());
        // A limit of one's own stays above the mode of the maker.
        s.answer(&limits(&[6], None, Some(3_840_000))).0.unwrap();
        s.answer(&CpuRequest::Maker(Some(MakerMode::Strong))).0.unwrap();
        assert_eq!(now(), is("schedutil", (384_000, 2_112_000), (1_017_600, 3_840_000), "826000000"));
        // The governor and the mode of the maker are one choice.
        let st = s.answer(&CpuRequest::Governor(Some("ondemand".into()))).0.unwrap();
        assert_eq!((st.config.maker, pc.read(6, "scaling_governor")), (None, "ondemand".into()));
        let (st, mode_decides) = s.answer(&CpuRequest::Reset);
        assert!(st.is_ok() && mode_decides);
        s.look(PowerMode::Balanced);
        assert_eq!(now(), free);
        assert!(!s.is_set());
        // Who goes first is a choice of its own.
        s.answer(&CpuRequest::Priority(Some(Priority::Processor))).0.unwrap();
        assert_eq!(pc.service().priority(), Some(Priority::Processor));
        // Heat holds the small cores down, and they work.
        pc.write(0, "scaling_cur_freq", "2112000");
        pc.write(0, "scaling_max_freq", "2112000");
        pc.write(6, "scaling_cur_freq", "1017600");
        assert_eq!(s.hottest(), Some((2_112_000, 2_112_000, 3_532_800)));
        // Both stand at their highest frequency, and only the big cores do something.
        let stat = |busy: u64| (0..8).map(|c| format!("cpu{c} {} 0 0 {} 0 0 0 0 0 0\n", if c < 6 { 0 } else { busy }, if c < 6 { busy } else { 0 })).collect::<String>();
        favor_sys::cpu::fake::put(&pc.dir.path().join("root"), "proc/stat", &stat(100));
        pc.write(6, "scaling_cur_freq", "4608000");
        s.hottest();
        favor_sys::cpu::fake::put(&pc.dir.path().join("root"), "proc/stat", &stat(300));
        assert_eq!(s.hottest().map(|h| h.0), Some(4_608_000));
        // Another device has no such modes.
        let pc = Pc::new(fake::snapdragon_8_elite);
        assert_eq!(pc.service().answer(&CpuRequest::Maker(Some(MakerMode::Full))).0, Err(Failure::Unsupported));
        assert_eq!(pc.service().answer(&CpuRequest::Priority(Some(Priority::Graphics))).0, Err(Failure::Unsupported));
    }
}
