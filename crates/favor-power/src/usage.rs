//! Which programs work the processor now: that is what empties a battery.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// Processor time of one process so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    name: String,
    ticks: u64,
}

/// Every process by its number and start time: a reused number is another process.
pub type Sample = HashMap<(u32, u64), Work>;

pub fn sample(proc: &Path) -> Sample {
    let mut out = Sample::new();
    for e in fs::read_dir(proc).into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        // The name may hold anything, brackets and bytes that are no text too.
        let Ok(raw) = fs::read(e.path().join("stat")) else { continue };
        let (Some(a), Some(b)) = (raw.iter().position(|c| *c == b'('), raw.iter().rposition(|c| *c == b')')) else { continue };
        if b <= a {
            continue;
        }
        let rest = String::from_utf8_lossy(&raw[b + 1..]).into_owned();
        let f: Vec<&str> = rest.split_whitespace().collect();
        let n = |i: usize| f.get(i).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        // Kernel threads (children of process 2) are not programs.
        if n(1) == 2 || pid == 2 {
            continue;
        }
        // The kernel cuts names at 15 letters; the program's file has the whole one.
        let short = String::from_utf8_lossy(&raw[a + 1..b]).into_owned();
        let name = if short.len() >= 15 {
            fs::read(e.path().join("cmdline"))
                .ok()
                .and_then(|c| {
                    let first = c.split(|b| *b == 0).next()?.to_vec();
                    let file = String::from_utf8_lossy(&first).rsplit(['/', '\\']).next()?.to_string();
                    file.starts_with(&short).then_some(file)
                })
                .unwrap_or(short)
        } else {
            short
        };
        out.insert((pid, n(19)), Work { name, ticks: n(11) + n(12) });
    }
    out
}

/// The busiest programs between two samples: (name, share of all work in percent).
pub fn busiest(before: &Sample, after: &Sample, count: usize) -> Vec<(String, u8)> {
    let mut by_name: HashMap<&str, u64> = HashMap::new();
    for (k, w) in after {
        // A process that began in between did all of its work in between.
        let d = w.ticks.saturating_sub(before.get(k).map_or(0, |b| b.ticks));
        if d > 0 {
            *by_name.entry(&w.name).or_default() += d;
        }
    }
    let all: u64 = by_name.values().sum();
    let mut v: Vec<(&str, u64)> = by_name.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    v.into_iter().take(count).map(|(n, t)| (n.to_string(), (t * 100 / all.max(1)) as u8)).filter(|(_, p)| *p > 0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(dir: &Path, pid: u32, name: &str, parent: u32, ticks: u64, start: u64) {
        let d = dir.join(pid.to_string());
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("stat"), format!("{pid} ({name}) R {parent} 1 1 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 {start} 0")).unwrap();
    }

    #[test]
    fn work_of_now_counts_not_of_the_whole_day() {
        let t = tempfile::tempdir().unwrap();
        process(t.path(), 10, "old giant", 1, 900_000, 5);
        process(t.path(), 11, "web ) x", 1, 100, 6);
        process(t.path(), 12, "web ) x", 1, 100, 7);
        process(t.path(), 13, "kworker/0:1", 2, 100, 7);
        process(t.path(), 14, "gone", 1, 50_000, 8);
        let a = sample(t.path());
        process(t.path(), 11, "web ) x", 1, 130, 6);
        process(t.path(), 12, "web ) x", 1, 130, 7);
        process(t.path(), 13, "kworker/0:1", 2, 9_000, 7);
        // The number was given to a new process.
        process(t.path(), 14, "new", 1, 20, 99);
        assert_eq!(busiest(&a, &sample(t.path()), 5), vec![("web ) x".to_string(), 75), ("new".to_string(), 25)]);
        assert!(busiest(&a, &a, 5).is_empty());
    }

    #[test]
    fn long_names_come_from_the_command_line() {
        let t = tempfile::tempdir().unwrap();
        process(t.path(), 10, "favor-notrespon", 1, 5, 5);
        fs::write(t.path().join("10/cmdline"), b"/usr/bin/favor-notresponding\0--x\0").unwrap();
        assert_eq!(busiest(&Sample::new(), &sample(t.path()), 5)[0].0, "favor-notresponding");
    }
}
