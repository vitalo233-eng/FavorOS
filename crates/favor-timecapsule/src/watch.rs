//! `favor-timecapsule --watch`: makes the copies by themselves, quietly and out of the way.

use crate::places::notify;
use favor_config::tr;
use favor_timecapsule::{config, Config, Error, Kind, Progress};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

const LOOK: Duration = Duration::from_secs(120);

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// Taken by the one that runs; the file is its sign.
fn only_one() -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(runtime_dir().join("favor-timecapsule.lock")).ok()?;
    // SAFETY: a descriptor of our own.
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(f)
}

/// Whether it is time. A clock set back does not stop the copies for good.
pub fn due(last: Option<u64>, now: u64, every_hours: u32) -> bool {
    every_hours > 0 && last.is_none_or(|l| l > now || now - l >= u64::from(every_hours) * 3600)
}

pub fn run(home: &Path) {
    let Some(_one) = only_one() else { return };
    // SAFETY: the priority of this process only.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 15);
        // The disk only when nobody else wants it.
        libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
    }
    // The desktop starts first.
    std::thread::sleep(Duration::from_secs(60));
    let mut looked: Option<u64> = None;
    let mut told = String::new();
    loop {
        let c = Config::load(home);
        if c.every_hours == 0 || !config::autostart_on(home) {
            return;
        }
        let now = favor_timecapsule::now();
        if due(looked, now, c.every_hours) {
            match once(home, &c, now) {
                Ok(true) => {
                    looked = Some(now);
                    told.clear();
                }
                Ok(false) | Err(Error::NoPlace | Error::InUse) => {}
                Err(e) => {
                    looked = Some(now);
                    let text = e.message();
                    if text != told && notify(&tr!("Копия файлов не сделана", "The copy of your files was not made", "Копію файлів не зроблено"), &text) {
                        told = text;
                    }
                }
            }
        }
        std::thread::sleep(LOOK);
    }
}

/// `false`: the last copy is still young.
fn once(home: &Path, c: &Config, now: u64) -> Result<bool, Error> {
    let capsule = c.open(home)?;
    let last = capsule.copies().iter().find(|h| h.kind != Kind::Before && !h.damaged).map(|h| h.created);
    if !due(last, now, c.every_hours) {
        return Ok(false);
    }
    let lock = capsule.lock()?;
    capsule.save(&c.roots(home), Kind::Auto, &lock, &Progress::default())?;
    capsule.thin(c.keep as usize, &lock)?;
    Ok(true)
}

/// Starts it now; at the next start of the desktop it comes from the list of startup programs.
pub fn start() {
    use std::os::unix::process::CommandExt;
    let Ok(me) = std::env::current_exe() else { return };
    let child = std::process::Command::new(me).arg("--watch").process_group(0).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).spawn();
    if let Ok(mut c) = child {
        std::thread::spawn(move || {
            let _ = c.wait();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_are_made_when_it_is_time() {
        assert!(due(None, 1000, 24));
        assert!(!due(Some(1000), 1000 + 3599, 1));
        assert!(due(Some(1000), 1000 + 3600, 1));
        assert!(due(Some(9_999_999), 1000, 24));
        assert!(!due(None, 1000, 0));
    }

    #[test]
    fn once_makes_a_copy_and_then_waits() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("Documents")).unwrap();
        std::fs::write(d.path().join("Documents/a"), "x").unwrap();
        let c = Config { every_hours: 24, ..Config::load(d.path()) };
        let now = favor_timecapsule::now();
        assert!(once(d.path(), &c, now).unwrap());
        assert!(!once(d.path(), &c, now).unwrap());
        assert!(once(d.path(), &c, now + 24 * 3600 + 5).unwrap());
        // Nothing had changed: no second one.
        assert_eq!(c.open(d.path()).unwrap().copies().len(), 1);
    }
}
