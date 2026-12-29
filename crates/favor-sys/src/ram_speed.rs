//! The speed of the memory on Snapdragon devices. The kernel changes it by the load; here one of its
//! steps can be held instead (os-builder/kernel-patches/sm/0034 and sm8850/0013). Other parts of
//! the chip ask for themselves, and the memory runs at the highest speed anybody asks for. Speeds
//! are in kB/s, as the kernel has them.

use std::fs;
use std::path::PathBuf;

use crate::cpu::{num, Root};

const MONITORS: &str = "sys/bus/platform/drivers/qcom-bwmon";
/// The firmware of newer chips raises the speed by itself and is held to the same step.
const FIRMWARE: &str = "sys/bus/faux/devices/ddr/memory_speed";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RamSpeed {
    /// The lowest first.
    pub steps: Vec<u32>,
    /// `None`: the kernel chooses.
    pub held: Option<u32>,
}

/// The clock of the memory in MHz: four bytes in a period.
pub fn mhz(kbps: u32) -> u32 {
    (kbps + 2000) / 4000
}

fn monitors(root: &Root) -> Vec<PathBuf> {
    let mut all: Vec<_> = fs::read_dir(root.0.join(MONITORS)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.join("memory_speeds").exists()).collect();
    all.sort();
    all
}

/// `None`: this device or its kernel does not offer it.
pub fn read(root: &Root) -> Option<RamSpeed> {
    let all = monitors(root);
    let mut lists = all.iter().map(|m| fs::read_to_string(m.join("memory_speeds")).unwrap_or_default().split_whitespace().filter_map(|w| w.parse().ok()).collect::<Vec<u32>>());
    let mut steps = lists.next()?;
    for l in lists {
        steps.retain(|s| l.contains(s));
    }
    steps.sort_unstable();
    let held = num(&all.first()?.join("memory_speed")).filter(|s| *s != 0);
    (steps.len() > 1).then_some(RamSpeed { steps, held })
}

/// Holds a step everywhere, or gives the choice back; writes only what is not so already.
pub fn set(root: &Root, speed: Option<u32>) -> bool {
    let value = speed.unwrap_or(0);
    let mut files: Vec<_> = monitors(root).into_iter().map(|m| m.join("memory_speed")).collect();
    if files.is_empty() {
        return false;
    }
    let firmware = root.0.join(FIRMWARE);
    if firmware.exists() {
        files.push(firmware);
    }
    files.iter().fold(true, |ok, f| {
        let there = || num::<u32>(f) == Some(value);
        (there() || (fs::write(f, value.to_string()).is_ok() && there())) && ok
    })
}

/// Made-up files of the kernel for tests, here and in `favor-power`.
#[doc(hidden)]
pub mod fake {
    use super::*;

    /// `lists`: the steps of each monitor; one more monitor asks only for the cache.
    pub fn monitors(root: &Root, lists: &[&str], firmware: bool) {
        let dir = |n: usize| root.0.join(MONITORS).join(format!("{n}.pmu"));
        for (n, l) in lists.iter().enumerate() {
            fs::create_dir_all(dir(n)).expect("a folder for the test");
            fs::write(dir(n).join("memory_speeds"), format!("{l} \n")).expect("a file for the test");
            fs::write(dir(n).join("memory_speed"), "0\n").expect("a file for the test");
        }
        fs::create_dir_all(dir(lists.len())).expect("a folder for the test");
        if firmware {
            let f = root.0.join(FIRMWARE);
            fs::create_dir_all(f.parent().unwrap_or(&root.0)).expect("a folder for the test");
            fs::write(f, "0\n").expect("a file for the test");
        }
    }

    /// What is written now: every monitor, then the firmware.
    pub fn written(root: &Root) -> Vec<u32> {
        super::monitors(root).iter().map(|m| m.join("memory_speed")).chain([root.0.join(FIRMWARE)]).filter_map(|f| num(&f)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_monitors_and_the_firmware_hold_one_step() {
        let t = tempfile::tempdir().unwrap();
        let root = Root(t.path().into());
        assert_eq!((read(&root), set(&root, None)), (None, false));
        fake::monitors(&root, &["2188000 8368000 21332000", "2188000 8368000 19120000 21332000"], true);
        assert_eq!(read(&root), Some(RamSpeed { steps: vec![2_188_000, 8_368_000, 21_332_000], held: None }));
        assert!(set(&root, Some(8_368_000)));
        assert_eq!((fake::written(&root), read(&root).unwrap().held), (vec![8_368_000; 3], Some(8_368_000)));
        assert!(set(&root, None));
        assert_eq!((fake::written(&root), read(&root).unwrap().held), (vec![0; 3], None));
    }

    #[test]
    fn clocks_people_know() {
        assert_eq!([2_188_000, 12_784_000, 19_046_400, 21_332_000].map(mhz), [547, 3196, 4762, 5333]);
    }
}
