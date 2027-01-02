//! Changes the frequencies of the processor through the kernel's cpufreq (intel_pstate, amd-pstate,
//! acpi-cpufreq, qcom-cpufreq-hw, scmi). Limits come from the driver; heat protection of the kernel
//! and the firmware stays above everything set here. For the root service only.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use favor_config::cpu_tuning::{CpuLimit, CpuTuningConfig};

use crate::cpu::{num, word, Policy, Root};

/// What the kernel takes for "no limit of ours": the driver's own lowest and highest come back,
/// also when turbo changes the highest later.
const NO_MIN: u32 = 0;
const NO_MAX: u32 = i32::MAX as u32;

fn put(p: &Path, value: &str) -> bool {
    fs::OpenOptions::new().write(true).truncate(true).open(p).and_then(|mut f| f.write_all(value.as_bytes())).is_ok()
}

/// Governors a person may choose: `userspace` waits for a program that sets each frequency.
pub fn governors(root: &Root) -> Vec<String> {
    choices(root, "scaling_available_governors").into_iter().filter(|g| g != "userspace").collect()
}

pub fn preferences(root: &Root) -> Vec<String> {
    choices(root, "energy_performance_available_preferences").into_iter().filter(|g| g != "default").collect()
}

/// What every policy offers.
fn choices(root: &Root, file: &str) -> Vec<String> {
    let mut lists = root.policies().into_iter().map(|p| word(&p.dir.join(file)).unwrap_or_default().split_whitespace().map(String::from).collect::<Vec<_>>());
    let mut out = lists.next().unwrap_or_default();
    for l in lists {
        out.retain(|g| l.contains(g));
    }
    out
}

fn common(root: &Root, file: &str) -> Option<String> {
    word(&root.policies().first()?.dir.join(file))
}

pub fn governor(root: &Root) -> Option<String> {
    common(root, "scaling_governor")
}

pub fn preference(root: &Root) -> Option<String> {
    common(root, "energy_performance_preference")
}

/// The switch of turbo and whether it is written the other way round.
fn turbo_file(root: &Root) -> Option<(PathBuf, bool)> {
    let dir = root.cpu_dir();
    [(dir.join("intel_pstate/no_turbo"), true), (dir.join("cpufreq/boost"), false)].into_iter().find(|(p, _)| num::<u32>(p).is_some())
}

pub fn turbo(root: &Root) -> Option<bool> {
    let (p, inverted) = turbo_file(root)?;
    Some((num::<u32>(&p)? != 0) != inverted)
}

pub fn set_turbo(root: &Root, on: bool) -> bool {
    if turbo(root) == Some(on) {
        return true;
    }
    let Some((p, inverted)) = turbo_file(root) else { return false };
    put(&p, if on != inverted { "1" } else { "0" }) && turbo(root) == Some(on)
}

/// Some drivers with a table of frequencies (qcom-cpufreq-hw) start with the highest ones switched
/// off. Nobody chose that: the best core then is slower than the next ones.
pub fn turbo_left_off(root: &Root) -> bool {
    turbo(root) == Some(false) && root.policies().iter().any(|p| word(&p.dir.join("scaling_boost_frequencies")).is_some_and(|f| !f.is_empty()))
}

/// Writes `value` where it is not there yet; did every policy take it?
fn set_all(root: &Root, file: &str, value: &str) -> bool {
    let all = root.policies();
    !all.is_empty()
        && all.iter().fold(true, |ok, p| {
            let f = p.dir.join(file);
            let there = || word(&f).as_deref() == Some(value);
            (there() || (put(&f, value) && there())) && ok
        })
}

pub fn set_governor(root: &Root, name: &str) -> bool {
    set_all(root, "scaling_governor", name)
}

pub fn set_preference(root: &Root, name: &str) -> bool {
    set_all(root, "energy_performance_preference", name)
}

/// The limit as this policy can follow it: inside what the hardware does, the lowest not above the
/// highest, and on one of its steps.
pub fn fitted(p: &Policy, l: &CpuLimit) -> CpuLimit {
    let max = l.max.map(|m| {
        let m = m.clamp(p.lowest, p.highest);
        p.steps.iter().copied().filter(|s| *s <= m).max().unwrap_or(m)
    });
    let min = l.min.map(|m| {
        let m = m.clamp(p.lowest, max.unwrap_or(p.highest));
        p.steps.iter().copied().filter(|s| *s <= m).max().unwrap_or(m)
    });
    CpuLimit { cpu: p.id, min, max }
}

/// Brings a policy to a limit. A lower highest than asked is not a fault: heat holds it down.
pub fn set_limit(p: &Policy, l: &CpuLimit) -> bool {
    let l = fitted(p, l);
    let (min, max) = (p.dir.join("scaling_min_freq"), p.dir.join("scaling_max_freq"));
    let mut ok = true;
    let mut write_max = || {
        if let Some(m) = l.max.filter(|m| *m != p.max) {
            ok &= put(&max, &m.to_string());
        }
    };
    // The lowest never goes above the highest on the way.
    let raises = l.min.is_some_and(|m| m > p.max);
    if raises {
        write_max();
    }
    let min_ok = l.min.filter(|m| *m != p.min).is_none_or(|m| put(&min, &m.to_string()));
    if !raises {
        write_max();
    }
    ok && min_ok
}

/// Takes the limits off these sides of a policy.
pub fn free_limit(p: &Policy, min: bool, max: bool) -> bool {
    (!max || put(&p.dir.join("scaling_max_freq"), &NO_MAX.to_string())) & (!min || put(&p.dir.join("scaling_min_freq"), &NO_MIN.to_string()))
}

/// The highest frequency below which the whole system would crawl.
pub fn crawl_line(policies: &[Policy]) -> u32 {
    let top = policies.iter().map(|p| p.highest).max().unwrap_or(0);
    (u64::from(top) * 3 / 10) as u32
}

/// With these limits even the fastest core stays below that line.
pub fn too_low(policies: &[Policy], c: &CpuTuningConfig) -> bool {
    let line = crawl_line(policies);
    !policies.is_empty() && policies.iter().all(|p| c.limit(p.id).and_then(|l| fitted(p, l).max).unwrap_or(p.highest) < line)
}

/// Puts everything a person set in force again; writes only what is not so already.
pub fn keep(root: &Root, c: &CpuTuningConfig) -> bool {
    let mut ok = true;
    // Turbo first: it moves the highest frequency. The governor before the preference: some
    // governors allow only one.
    if let Some(t) = c.turbo {
        ok &= set_turbo(root, t);
    }
    if let Some(g) = &c.governor {
        ok &= set_governor(root, g);
    }
    if let Some(e) = &c.preference {
        ok &= set_preference(root, e);
    }
    if !c.limits.is_empty() {
        for p in root.policies() {
            if let Some(l) = c.limit(p.id) {
                ok &= set_limit(&p, l);
            }
        }
    }
    // A step the kernel no longer offers is no fault of the rest.
    if let Some(m) = c.memory.filter(|m| crate::ram_speed::read(root).is_some_and(|r| r.steps.contains(m))) {
        ok &= crate::ram_speed::set(root, Some(m));
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::fake;

    fn read(root: &Root, id: u32, f: &str) -> String {
        word(&root.cpu_dir().join(format!("cpufreq/policy{id}/{f}"))).unwrap()
    }

    fn limit(cpu: u32, min: u32, max: u32) -> CpuLimit {
        CpuLimit { cpu, min: (min > 0).then_some(min), max: (max > 0).then_some(max) }
    }

    #[test]
    fn a_limit_stays_inside_the_hardware() {
        let t = tempfile::tempdir().unwrap();
        let root = fake::intel(t.path());
        let p = root.policies();
        assert_eq!(fitted(&p[4], &limit(4, 5_000_000, 9_000_000)), limit(4, 4_700_000, 4_700_000));
        assert_eq!(fitted(&p[0], &limit(0, 3_000_000, 2_000_000)), limit(0, 2_000_000, 2_000_000));
        assert_eq!(fitted(&p[0], &limit(0, 1, 2)), limit(0, 800_000, 800_000));
        assert!(set_limit(&p[0], &limit(0, 1_000_000, 4_000_000)));
        assert_eq!((read(&root, 0, "scaling_min_freq"), read(&root, 0, "scaling_max_freq")), ("1000000".into(), "4000000".into()));
        assert_eq!(read(&root, 1, "scaling_max_freq"), "5900000");
        assert!(free_limit(&root.policies()[0], true, true));
        let p = &root.policies()[0];
        assert_eq!((p.min, p.max), (800_000, 5_900_000));
    }

    #[test]
    fn a_phone_goes_by_its_steps_and_clusters() {
        let t = tempfile::tempdir().unwrap();
        let root = fake::snapdragon_8_gen_1(t.path());
        let c = CpuTuningConfig { limits: vec![limit(0, 0, 1_500_000), limit(7, 1_000_000, 2_600_000)], governor: Some("performance".into()), ..Default::default() };
        assert!(keep(&root, &c));
        assert_eq!(read(&root, 0, "scaling_max_freq"), "1363200");
        assert_eq!((read(&root, 7, "scaling_min_freq"), read(&root, 7, "scaling_max_freq")), ("806400".into(), "2515200".into()));
        assert_eq!((read(&root, 4, "scaling_max_freq"), read(&root, 4, "scaling_governor")), ("2496000".into(), "performance".into()));
        assert_eq!(governors(&root), ["ondemand", "performance", "schedutil"]);
        assert_eq!((turbo(&root), preference(&root), preferences(&root).len()), (None, None, 0));
        assert!(!set_turbo(&root, false) && !set_preference(&root, "power"));
    }

    #[test]
    fn turbo_of_both_makers() {
        for (make, file, off) in [(fake::intel as fn(&Path) -> Root, "intel_pstate/no_turbo", "1"), (fake::amd, "cpufreq/boost", "0")] {
            let t = tempfile::tempdir().unwrap();
            let root = make(t.path());
            assert_eq!(turbo(&root), Some(true));
            assert!(set_turbo(&root, false));
            assert_eq!(word(&root.cpu_dir().join(file)).as_deref(), Some(off));
            assert_eq!(turbo(&root), Some(false));
        }
    }

    #[test]
    fn a_system_that_would_crawl_is_seen() {
        let t = tempfile::tempdir().unwrap();
        let root = fake::snapdragon_8_elite(t.path());
        let p = root.policies();
        let c = |a, b| CpuTuningConfig { limits: vec![limit(0, 0, a), limit(6, 0, b)], ..Default::default() };
        assert!(too_low(&p, &c(1_017_600, 1_017_600)));
        assert!(!too_low(&p, &c(384_000, 2_438_400)));
        assert!(!too_low(&p, &CpuTuningConfig { limits: vec![limit(6, 0, 1_017_600)], ..Default::default() }));
        assert!(!too_low(&[], &c(1, 1)));
    }

    #[test]
    fn a_driver_that_refuses_is_a_fault() {
        let t = tempfile::tempdir().unwrap();
        let root = fake::intel(t.path());
        let f = root.cpu_dir().join("cpufreq/policy2/energy_performance_preference");
        fs::remove_file(&f).unwrap();
        std::os::unix::fs::symlink("/dev/null", &f).unwrap();
        assert!(!set_preference(&root, "power"));
        assert_eq!(read(&root, 0, "energy_performance_preference"), "power");
    }
}
