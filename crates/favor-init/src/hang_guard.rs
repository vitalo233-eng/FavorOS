//! The watchdog of the chip on phones and tablets: a device whose kernel stands still restarts by
//! itself instead of keeping a dark screen until its battery is empty.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Fed for as long as this process lives. A PC is left alone: its watchdog, where there is one, may
/// not know of a sleep.
pub fn start() {
    let Some(dev) = device(Path::new("/")) else { return };
    let every = pause(fs::read_to_string("/sys/class/watchdog/watchdog0/timeout").ok().as_deref());
    std::thread::spawn(move || {
        let Ok(mut f) = OpenOptions::new().write(true).open(dev) else { return };
        loop {
            let _ = f.write_all(b"1");
            std::thread::sleep(every);
        }
    });
}

fn device(root: &Path) -> Option<PathBuf> {
    let board = root.join("proc/device-tree/soc@0").is_dir();
    ["dev/watchdog0", "dev/watchdog"].map(|d| root.join(d)).into_iter().find(|d| board && d.exists())
}

/// A third of the time the watchdog waits, so that a busy moment does not matter.
fn pause(timeout: Option<&str>) -> Duration {
    let secs = timeout.and_then(|t| t.trim().parse().ok()).unwrap_or(30u64);
    Duration::from_secs((secs / 3).clamp(1, 10))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_board_has_its_watchdog_fed() {
        let d = std::env::temp_dir().join(format!("favor-hang-guard-{}", std::process::id()));
        fs::create_dir_all(d.join("dev")).unwrap();
        fs::write(d.join("dev/watchdog0"), "").unwrap();
        assert_eq!(device(&d), None);
        fs::create_dir_all(d.join("proc/device-tree/soc@0")).unwrap();
        assert_eq!(device(&d), Some(d.join("dev/watchdog0")));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn it_is_fed_well_before_the_time_is_up() {
        assert_eq!(pause(Some("32\n")), Duration::from_secs(10));
        assert_eq!(pause(Some("12")), Duration::from_secs(4));
        assert_eq!(pause(Some("2")), Duration::from_secs(1));
        assert_eq!(pause(None), Duration::from_secs(10));
    }
}
