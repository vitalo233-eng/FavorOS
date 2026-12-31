//! The processor's part of the service: keeps the frequencies a person chose (Settings →
//! Processor) after a start, sleep, a core that came back and a change of the power mode, and
//! reads what only root may: power and voltage.
//!
//! The power mode never moves frequency limits, so both hold together. Only the governor and the
//! energy preference belong to both; chosen here, they stay above the power mode.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use favor_config::cpu_tuning::{CpuLimit, CpuTuningConfig};
use favor_sys::cpu::{Root, Vendor};
use favor_sys::cpu_control as control;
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

pub struct Processor {
    /// Where the settings are kept.
    root: PathBuf,
    sys: Root,
    /// Goes with a restart of the computer, not with one of the service.
    before: PathBuf,
    name: String,
    config: CpuTuningConfig,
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
        Self { root: root.into(), sys, before: before.into(), name: cpu.name, config, meter }
    }

    /// There is something to keep.
    pub fn is_set(&self) -> bool {
        !self.config.is_free()
    }

    /// The files another program may change under a choice made here.
    pub fn watched(&self) -> Vec<PathBuf> {
        let mut names = Vec::new();
        if self.config.governor.is_some() {
            names.push("scaling_governor");
        }
        if self.config.preference.is_some() {
            names.push("energy_performance_preference");
        }
        self.sys.policies().iter().flat_map(|p| names.iter().map(|n| p.dir.join(n)).collect::<Vec<_>>()).collect()
    }

    /// What the power mode writes to where there is nothing better.
    pub fn governors(&self) -> Vec<PathBuf> {
        self.sys.policies().iter().map(|p| p.dir.join("scaling_governor")).collect()
    }

    pub fn look(&mut self) {
        if self.is_set() {
            self.remember();
            control::keep(&self.sys, &self.config);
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
            }
            CpuRequest::Preference(e) => {
                if e.as_ref().is_some_and(|e| !control::preferences(&self.sys).contains(e)) {
                    return (Err(Failure::BadRequest), false);
                }
                new.preference.clone_from(e);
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
        self.release(&old, &new);
        let mode_decides = (old.governor.is_some() && new.governor.is_none()) || (old.preference.is_some() && new.preference.is_none());
        let saved = if control::keep(&self.sys, &new) { new.save(&self.root).map_err(|e| eprintln!("[favor-power] settings: {e}")).map_err(|()| Failure::NotSaved) } else { Err(Failure::Refused) };
        if let Err(f) = saved {
            // Half of a refused change is not left behind.
            self.release(&new, &old);
            control::keep(&self.sys, &old);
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
        s.look();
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
        s.look();
        assert_eq!(pc.read(2, "energy_performance_preference"), "power");
        let (r, mode) = s.answer(&CpuRequest::Preference(None));
        assert!(r.is_ok() && mode);
        assert_eq!(pc.read(2, "energy_performance_preference"), "balance_performance");
        assert!(s.watched().is_empty());
        let pc = Pc::new(fake::snapdragon_8_gen_1);
        assert_eq!(pc.service().answer(&CpuRequest::Turbo(false)).0, Err(Failure::Unsupported));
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
        s.look();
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
        s.look();
        assert_eq!(pc.read(0, "scaling_max_freq"), "5900000");
    }
}
