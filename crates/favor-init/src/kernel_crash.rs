//! What is left of a kernel that went down, and what happens to the device then.
//!
//! The kernel keeps its last words in memory that outlives a restart (pstore). They are taken out
//! at the next start, before something else is written over them.

use std::fs;
use std::path::{Path, PathBuf};

/// Crashes to keep.
const KEPT: usize = 5;

/// A Qualcomm board can stop for good after a crash, with a dark screen, and wait for a cable that
/// takes its memory out. Nobody has such a cable: it restarts instead.
pub fn restart_after_crash() {
    restart_after_crash_in(Path::new("/"));
}

fn restart_after_crash_in(root: &Path) {
    let dump = root.join("sys/module/qcom_scm/parameters/download_mode");
    if !dump.is_file() {
        return;
    }
    let _ = fs::write(&dump, "off");
    // 0: a crashed kernel stands still for ever.
    let panic = root.join("proc/sys/kernel/panic");
    if fs::read_to_string(&panic).is_ok_and(|s| s.trim() == "0") {
        let _ = fs::write(panic, "10");
    }
}

/// Moves the last words of the previous kernel out of `pstore`: crashes to `crashes`, one directory
/// each, and the messages it had shown to `log`, where the support report finds them.
/// Returns the directory of a crash.
pub fn keep(pstore: &Path, crashes: &Path, log: &Path, now: u64) -> Option<PathBuf> {
    let mut left: Vec<PathBuf> = fs::read_dir(pstore).ok()?.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    left.sort();
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let crashed = left.iter().any(|p| name(p).starts_with("dmesg-"));
    let dir = crashes.join(format!("{now:012}"));
    if crashed {
        fs::create_dir_all(&dir).ok()?;
    }
    let mut shown = Vec::new();
    for p in &left {
        let Ok(text) = fs::read(p) else { continue };
        if !name(p).starts_with("pmsg-") {
            shown.extend_from_slice(&text);
        }
        // Removed from the memory only once it is on the disk.
        if !crashed || fs::write(dir.join(name(p)), &text).is_ok() {
            let _ = fs::remove_file(p);
        }
    }
    if !shown.is_empty() {
        let _ = fs::write(log, shown);
    }
    if !crashed {
        return None;
    }
    let mut old: Vec<PathBuf> = fs::read_dir(crashes).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    old.sort();
    for p in old.iter().rev().skip(KEPT) {
        let _ = fs::remove_dir_all(p);
    }
    Some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("favor-kernel-crash-{n}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_crash_is_kept_and_leaves_the_memory() {
        let d = dir("keep");
        let (store, crashes, log) = (d.join("pstore"), d.join("crashes"), d.join("previous.log"));
        fs::create_dir_all(&store).unwrap();
        for n in 1..=7u64 {
            fs::write(store.join("dmesg-ramoops-0"), format!("Panic#1 {n}\n")).unwrap();
            fs::write(store.join("console-ramoops-0"), "suspend entry\n").unwrap();
            let kept = keep(&store, &crashes, &log, n).unwrap();
            assert_eq!(fs::read_to_string(kept.join("dmesg-ramoops-0")).unwrap(), format!("Panic#1 {n}\n"));
            assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
        }
        assert_eq!(fs::read_to_string(&log).unwrap(), "suspend entry\nPanic#1 7\n");
        let mut names: Vec<_> = fs::read_dir(&crashes).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["000000000003", "000000000004", "000000000005", "000000000006", "000000000007"]);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_plain_restart_is_no_crash() {
        let d = dir("plain");
        let (store, crashes, log) = (d.join("pstore"), d.join("crashes"), d.join("previous.log"));
        fs::create_dir_all(&store).unwrap();
        assert_eq!(keep(&store, &crashes, &log, 1), None);
        assert!(!log.exists());
        fs::write(store.join("console-ramoops-0"), "bye\n").unwrap();
        fs::write(store.join("pmsg-ramoops-0"), "x").unwrap();
        assert_eq!(keep(&store, &crashes, &log, 2), None);
        assert_eq!(fs::read_to_string(&log).unwrap(), "bye\n");
        assert!(!crashes.exists());
        assert_eq!(keep(&d.join("none"), &crashes, &log, 3), None);
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_board_that_waits_for_a_cable_restarts() {
        let d = dir("dump");
        let (scm, kernel) = (d.join("sys/module/qcom_scm/parameters"), d.join("proc/sys/kernel"));
        fs::create_dir_all(&kernel).unwrap();
        fs::write(kernel.join("panic"), "0\n").unwrap();
        // Not such a board: nothing changes.
        restart_after_crash_in(&d);
        assert_eq!(fs::read_to_string(kernel.join("panic")).unwrap(), "0\n");
        fs::create_dir_all(&scm).unwrap();
        fs::write(scm.join("download_mode"), "full\n").unwrap();
        restart_after_crash_in(&d);
        assert_eq!(fs::read_to_string(scm.join("download_mode")).unwrap(), "off");
        assert_eq!(fs::read_to_string(kernel.join("panic")).unwrap(), "10");
        // A time the board has chosen itself stays.
        fs::write(kernel.join("panic"), "30\n").unwrap();
        restart_after_crash_in(&d);
        assert_eq!(fs::read_to_string(kernel.join("panic")).unwrap(), "30\n");
        fs::remove_dir_all(d).unwrap();
    }
}
