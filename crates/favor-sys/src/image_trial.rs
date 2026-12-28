//! A new system image is on trial until the desktop has run with it for a minute. One that does
//! not get there in three starts gives way to the previous image. The first stage of the start
//! goes back by itself only when an image cannot be opened at all.
//!
//! `favor-init` counts in the second stage, so this works with a first stage of any age; an image
//! whose own `favor-init` does not run is not covered.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const STARTS: u32 = 3;
const KEEP: usize = 4;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Record {
    /// Images the desktop has run with.
    good: Vec<String>,
    /// Images given up.
    failed: Vec<String>,
    trial: String,
    tries: u32,
    /// The version last given up, for people and for the automatic update.
    failed_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Known to work.
    Nothing,
    /// Say `confirm` once the desktop has run for a while.
    Watch,
    /// The previous image comes back with a restart.
    GoBack,
}

impl Record {
    fn parse(text: &str) -> Self {
        let mut r = Self::default();
        for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
            match k {
                "good" => r.good.push(v.into()),
                "failed" => r.failed.push(v.into()),
                "trial" => r.trial = v.into(),
                "tries" => r.tries = v.parse().unwrap_or(0),
                "failed_version" => r.failed_version = v.into(),
                _ => {}
            }
        }
        r
    }

    fn text(&self) -> String {
        let mut s = String::new();
        self.good.iter().for_each(|g| s += &format!("good={g}\n"));
        self.failed.iter().for_each(|f| s += &format!("failed={f}\n"));
        s + &format!("trial={}\ntries={}\nfailed_version={}\n", self.trial, self.tries, self.failed_version)
    }

    fn start(&mut self, now: &str, previous: Option<&str>, version: &str) -> Step {
        if self.good.iter().any(|g| g == now) {
            (self.trial, self.tries) = (String::new(), 0);
            return Step::Nothing;
        }
        if self.trial != now {
            (self.trial, self.tries) = (now.into(), 0);
        }
        // To one that worked, always. To an unknown one, once: two bad images must not take turns.
        let has = |list: &[String], id: &str| list.iter().any(|i| i == id);
        let back = previous.is_some_and(|p| {
            p != now && (has(&self.good, p) || !has(&self.failed, p) && !has(&self.failed, now))
        });
        if self.tries >= STARTS && back {
            keep(&mut self.failed, now);
            (self.trial, self.tries) = (String::new(), 0);
            self.failed_version = version.into();
            return Step::GoBack;
        }
        self.tries = self.tries.saturating_add(1);
        Step::Watch
    }

    fn confirm(&mut self, now: &str, version: &str) {
        keep(&mut self.good, now);
        self.failed.retain(|f| f != now);
        (self.trial, self.tries) = (String::new(), 0);
        if self.failed_version == version {
            self.failed_version.clear();
        }
    }
}

fn keep(list: &mut Vec<String>, id: &str) {
    list.retain(|i| i != id);
    list.push(id.into());
    if list.len() > KEEP {
        list.remove(0);
    }
}

fn file(system: &Path) -> PathBuf {
    system.join("image-trial")
}

fn load(system: &Path) -> Record {
    Record::parse(&fs::read_to_string(file(system)).unwrap_or_default())
}

/// On the disk before anything else happens: the next moment may be a crash.
fn save(system: &Path, r: &Record) -> std::io::Result<()> {
    let tmp = file(system).with_extension("tmp");
    fs::write(&tmp, r.text())?;
    fs::File::open(&tmp)?.sync_all()?;
    fs::rename(&tmp, file(system))?;
    fs::File::open(system)?.sync_all()
}

/// Tells images apart without reading them: the superblock of squashfs holds the time it was made,
/// its size and the places of its tables.
fn id(image: &Path) -> Option<String> {
    let mut head = [0u8; 96];
    fs::File::open(image).ok()?.read_exact(&mut head).ok()?;
    (&head[..4] == b"hsqs").then(|| {
        let mut sum = crate::updater::Sha256::new();
        sum.update(&head);
        sum.finalize_hex()[..32].to_string()
    })
}

fn current(system: &Path) -> Option<String> {
    id(&system.join("favor-rootfs.sqsh"))
}

/// At every start, with the running version. With `GoBack` everything is prepared for the restart.
pub fn start(system: &Path, version: &str) -> Step {
    // Not an installed system, or the person chose to go back already.
    let Some(now) = current(system) else { return Step::Nothing };
    let flag = system.join("update-rollback.flag");
    if flag.exists() {
        return Step::Nothing;
    }
    let mut r = load(system);
    let step = r.start(&now, id(&system.join("favor-rootfs.sqsh.prev")).as_deref(), version);
    // Without a record on the disk there is no end to going back and forth.
    if save(system, &r).is_err() {
        return Step::Nothing;
    }
    if step == Step::GoBack && fs::write(&flag, "rollback=1\n").is_err() {
        return Step::Nothing;
    }
    step
}

/// The desktop works with this image.
pub fn confirm(system: &Path, version: &str) {
    if let Some(now) = current(system) {
        let mut r = load(system);
        r.confirm(&now, version);
        let _ = save(system, &r);
    }
}

/// The desktop was there and the person switched off before the minute was over: not a failure.
pub fn ended_in_order(system: &Path) {
    let mut r = load(system);
    if r.tries > 0 {
        r.tries -= 1;
        let _ = save(system, &r);
    }
}

/// The version that did not start and was replaced by the previous one.
pub fn failed_version(root: &Path) -> Option<String> {
    Some(load(&root.join("system")).failed_version).filter(|v| !v.is_empty())
}

/// The same while that version is still kept as the other image.
pub fn came_back_from(root: &Path) -> Option<String> {
    let system = root.join("system");
    let other = id(&system.join("favor-rootfs.sqsh.prev"))?;
    load(&system).failed.contains(&other).then(|| failed_version(root))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_that_never_reaches_the_desktop_gives_way() {
        let mut r = Record::default();
        assert_eq!(r.start("old", None, "1"), Step::Watch);
        r.confirm("old", "1");
        assert_eq!(r.start("old", Some("older"), "1"), Step::Nothing);
        for _ in 0..3 {
            assert_eq!(r.start("new", Some("old"), "2"), Step::Watch);
        }
        assert_eq!(r.start("new", Some("old"), "2"), Step::GoBack);
        assert_eq!((r.failed_version.as_str(), &r.failed[..]), ("2", &["new".to_string()][..]));
        // The images have changed places.
        assert_eq!(r.start("old", Some("new"), "1"), Step::Nothing);
        // Tried once more by hand: the good one is still there to go back to.
        (0..3).for_each(|_| assert_eq!(r.start("new", Some("old"), "2"), Step::Watch));
        assert_eq!(r.start("new", Some("old"), "2"), Step::GoBack);
        assert_eq!(r.start("old", Some("new"), "1"), Step::Nothing);
        assert_eq!(r.start("new", Some("old"), "2"), Step::Watch);
        r.confirm("new", "2");
        assert_eq!((r.failed_version.as_str(), r.failed.len()), ("", 0));
        assert_eq!(Record::parse(&r.text()), r);
    }

    #[test]
    fn two_bad_images_do_not_take_turns() {
        let mut r = Record::default();
        (0..3).for_each(|_| assert_eq!(r.start("b", Some("a"), "2"), Step::Watch));
        assert_eq!(r.start("b", Some("a"), "2"), Step::GoBack);
        (0..9).for_each(|_| assert_eq!(r.start("a", Some("b"), "1"), Step::Watch));
        let mut alone = Record::default();
        (0..9).for_each(|_| assert_eq!(alone.start("a", None, "1"), Step::Watch, "nothing to go back to"));
    }

    #[test]
    fn the_files_of_a_failed_update() {
        let d = tempfile::tempdir().unwrap();
        let s = d.path();
        let image = |name: &str, made: u8| {
            let mut b = vec![made; 200];
            b[..4].copy_from_slice(b"hsqs");
            fs::write(s.join(name), b).unwrap();
        };
        assert_eq!(start(s, "1"), Step::Nothing, "not installed");
        image("favor-rootfs.sqsh", 1);
        assert_eq!(start(s, "1"), Step::Watch);
        confirm(s, "1");
        image("favor-rootfs.sqsh.prev", 1);
        image("favor-rootfs.sqsh", 2);
        for _ in 0..5 {
            assert_eq!(start(s, "2"), Step::Watch);
            ended_in_order(s);
        }
        (0..3).for_each(|_| assert_eq!(start(s, "2"), Step::Watch));
        assert!(!s.join("update-rollback.flag").exists());
        assert_eq!(start(s, "2"), Step::GoBack);
        assert!(s.join("update-rollback.flag").exists());
        assert_eq!(start(s, "2"), Step::Nothing, "a restart that is due already");
        fs::create_dir(s.join("system")).unwrap();
        fs::copy(file(s), s.join("system/image-trial")).unwrap();
        assert_eq!(failed_version(s).as_deref(), Some("2"));
        assert_eq!(came_back_from(s), None);
        fs::copy(s.join("favor-rootfs.sqsh"), s.join("system/favor-rootfs.sqsh.prev")).unwrap();
        assert_eq!(came_back_from(s).as_deref(), Some("2"));
    }
}
