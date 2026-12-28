//! How busy a card is, from what the kernel tells about every program that has it open
//! (`/proc/<pid>/fdinfo`, Documentation/gpu/drm-usage-stats.rst): for the drivers that have no
//! number of their own. Complete only for root.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Instant;

use super::names;

/// Work of an engine and, where the driver counts in its own ticks, their total.
type Work = HashMap<String, (u64, Option<u64>)>;

#[derive(Debug, Default)]
pub struct Meter(Option<(Instant, Work)>);

fn add(work: &mut Work, seen: &mut HashSet<String>, info: &str, driver: &str, slot: &str) {
    let mut fields = HashMap::new();
    for l in info.lines() {
        if let Some((k, v)) = l.split_once(':') {
            fields.insert(k.trim(), v.trim());
        }
    }
    // One program may hold the same client through several descriptors.
    let known = fields.get("drm-driver").is_some_and(|d| *d == driver || driver.starts_with(d))
        && (slot.is_empty() || fields.get("drm-pdev").is_some_and(|p| p.eq_ignore_ascii_case(slot)));
    if !known || !fields.get("drm-client-id").is_some_and(|c| seen.insert(c.to_string())) {
        return;
    }
    let first = |v: &str| v.split_whitespace().next().and_then(|n| n.parse::<u64>().ok());
    for (k, v) in &fields {
        let (engine, total) = if let Some(e) = k.strip_prefix("drm-engine-").filter(|e| !e.starts_with("capacity")) {
            (e, None)
        } else if let Some(e) = k.strip_prefix("drm-cycles-") {
            (e, fields.get(format!("drm-total-cycles-{e}").as_str()).and_then(|t| first(t)))
        } else {
            continue;
        };
        if let Some(n) = first(v) {
            let w = work.entry(engine.to_string()).or_default();
            w.0 += n;
            w.1 = w.1.max(total);
        }
    }
}

fn busiest(was: &Work, now: &Work, ns: u64) -> f32 {
    now.iter()
        .filter_map(|(e, (n, total))| {
            let (w, wt) = was.get(e)?;
            let of = match (total, wt) {
                (Some(t), Some(wt)) => t.saturating_sub(*wt),
                _ => ns,
            };
            // Programs that ended took their numbers with them.
            (of > 0).then(|| n.saturating_sub(*w) as f32 / of as f32 * 100.0)
        })
        .fold(0.0, f32::max)
        .min(100.0)
}

impl Meter {
    /// Percent since the last call; `None` at the first one.
    pub fn read(&mut self, proc: &Path, driver: &str, slot: &str) -> Option<f32> {
        // SAFETY: always safe.
        if !cfg!(test) && unsafe { libc::geteuid() } != 0 {
            return None;
        }
        let (mut work, mut seen) = (Work::new(), HashSet::new());
        for pid in names(proc).iter().filter(|n| n.bytes().all(|b| b.is_ascii_digit())) {
            let dir = proc.join(pid);
            for fd in fs::read_dir(dir.join("fd")).into_iter().flatten().flatten() {
                if fs::read_link(fd.path()).is_ok_and(|t| t.starts_with("/dev/dri")) {
                    let info = fs::read_to_string(dir.join("fdinfo").join(fd.file_name())).unwrap_or_default();
                    add(&mut work, &mut seen, &info, driver, slot);
                }
            }
        }
        let now = Instant::now();
        let was = self.0.replace((now, work));
        let (at, was) = was?;
        let work = &self.0.as_ref()?.1;
        Some(busiest(&was, work, now.duration_since(at).as_nanos() as u64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_of_all_programs_counts_once() {
        let (mut a, mut b) = (Work::new(), Work::new());
        let mut seen = HashSet::new();
        let info = |id: u32, ns: u64| format!("pos:\t0\ndrm-driver:\ti915\ndrm-pdev:\t0000:00:02.0\ndrm-client-id:\t{id}\ndrm-engine-render:\t{ns} ns\ndrm-engine-capacity-video:\t2\ndrm-engine-copy:\t0 ns\n");
        add(&mut a, &mut seen, &info(1, 100), "i915", "0000:00:02.0");
        add(&mut a, &mut seen, &info(1, 100), "i915", "0000:00:02.0");
        add(&mut a, &mut seen, &info(2, 50), "i915", "0000:00:02.0");
        add(&mut a, &mut seen, &info(3, 50), "i915", "0000:03:00.0");
        assert_eq!(a["render"], (150, None));
        seen.clear();
        add(&mut b, &mut seen, &info(1, 500), "i915", "0000:00:02.0");
        add(&mut b, &mut seen, &info(2, 150), "i915", "0000:00:02.0");
        assert_eq!(busiest(&a, &b, 1000), 50.0);
        // xe counts in ticks of the card.
        let (mut a, mut b) = (Work::new(), Work::new());
        let info = |c: u32, t: u32| format!("drm-driver:\txe\ndrm-pdev:\t0000:03:00.0\ndrm-client-id:\t1\ndrm-cycles-rcs:\t{c}\ndrm-total-cycles-rcs:\t{t}\n");
        add(&mut a, &mut HashSet::new(), &info(100, 1000), "xe", "0000:03:00.0");
        add(&mut b, &mut HashSet::new(), &info(350, 2000), "xe", "0000:03:00.0");
        assert_eq!(busiest(&a, &b, 1), 25.0);
    }
}
