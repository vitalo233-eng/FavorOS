//! Which programs use a folder now.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use crate::disk::unescape;

fn comm(pid: &Path) -> String {
    fs::read_to_string(pid.join("comm")).unwrap_or_default().trim().to_string()
}

fn pids(proc: &Path) -> Vec<PathBuf> {
    let me = std::process::id().to_string();
    let all = fs::read_dir(proc).into_iter().flatten().flatten().map(|e| e.path());
    all.filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n != me && n.bytes().all(|b| b.is_ascii_digit()))).collect()
}

fn uses(pid: &Path, dirs: &[PathBuf]) -> bool {
    let inside = |p: &Path| dirs.iter().any(|d| p.starts_with(d));
    if ["exe", "cwd", "root"].iter().any(|l| fs::read_link(pid.join(l)).is_ok_and(|p| inside(&p))) {
        return true;
    }
    if fs::read_dir(pid.join("fd")).into_iter().flatten().flatten().any(|e| fs::read_link(e.path()).is_ok_and(|p| inside(&p))) {
        return true;
    }
    // A program or library mapped into memory, with its file closed.
    let maps = fs::read(pid.join("maps")).unwrap_or_default();
    maps.split(|b| *b == b'\n').any(|l| {
        let Some(at) = l.iter().position(|b| *b == b'/') else { return false };
        inside(Path::new(&*String::from_utf8_lossy(&l[at..])))
    })
}

/// Where `path` is on its file system: the device and the path from the root of that.
fn on_device(mountinfo: &str, path: &Path) -> Option<(String, PathBuf)> {
    let lines = mountinfo.lines().filter_map(|l| {
        let f: Vec<&str> = l.split(' ').collect();
        Some((f.get(2)?.to_string(), unescape(f.get(3)?), unescape(f.get(4)?)))
    });
    // Of two mounts at the same place the later one is seen.
    let (dev, root, at) = lines.filter(|(_, _, at)| path.starts_with(at)).max_by_key(|(_, _, at)| at.components().count())?;
    Some((dev, root.join(path.strip_prefix(at).ok()?)))
}

/// A box, Android and the programs of Flathub see their folder under another name: as a mount.
fn holds(pid: &Path, dirs: &[(String, PathBuf)]) -> bool {
    let text = fs::read_to_string(pid.join("mountinfo")).unwrap_or_default();
    text.lines().any(|l| {
        let mut f = l.split(' ').skip(2);
        let (Some(dev), Some(root)) = (f.next(), f.next()) else { return false };
        dirs.iter().any(|(d, p)| d == dev && unescape(root).starts_with(p))
    })
}

fn who_in(proc: &Path, path: &Path, mounts: bool) -> Vec<String> {
    let mut dirs = vec![path.to_path_buf()];
    dirs.extend(fs::canonicalize(path).ok().filter(|p| p != path));
    let own = if mounts { fs::read_to_string(proc.join("self/mountinfo")).unwrap_or_default() } else { String::new() };
    let on: Vec<_> = dirs.iter().filter_map(|d| on_device(&own, d)).collect();
    let names: BTreeSet<String> = pids(proc).iter().filter(|p| uses(p, &dirs) || holds(p, &on)).map(|p| comm(p)).filter(|n| !n.is_empty()).collect();
    let more = names.len() > 4;
    let mut names: Vec<String> = names.into_iter().take(4).collect();
    if more {
        names.push("…".into());
    }
    names
}

/// Names of the programs using `path`. `mounts`: a store, seen by its programs as a mount.
pub fn who(path: &Path, mounts: bool) -> Vec<String> {
    who_in(Path::new("/proc"), path, mounts)
}

/// Asks from a thread of its own. The one that copies has given up the rights of root by then,
/// and would not see the programs of others.
pub struct Watcher {
    ask: mpsc::Sender<(PathBuf, bool, mpsc::Sender<Vec<String>>)>,
}

impl Watcher {
    pub fn start() -> Self {
        Self::with(who)
    }

    fn with(who: fn(&Path, bool) -> Vec<String>) -> Self {
        let (ask, asked) = mpsc::channel::<(PathBuf, bool, mpsc::Sender<Vec<String>>)>();
        std::thread::spawn(move || {
            for (path, mounts, answer) in asked {
                let _ = answer.send(who(&path, mounts));
            }
        });
        Self { ask }
    }

    /// Sees nobody; for tests that ask thousands of times.
    #[cfg(test)]
    pub fn blind() -> Self {
        Self::with(|_, _| vec![])
    }

    pub fn who(&self, path: &Path, mounts: bool) -> Vec<String> {
        let (tx, rx) = mpsc::channel();
        let _ = self.ask.send((path.to_path_buf(), mounts, tx));
        // Without an answer nobody knows: better not to touch the folder.
        rx.recv().unwrap_or_else(|_| vec!["?".into()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_file_a_working_folder_and_a_mount_are_seen() {
        let t = tempfile::tempdir().unwrap();
        let app = t.path().join("App");
        fs::create_dir(&app).unwrap();
        assert!(who(&app, true).is_empty());
        let mut child = std::process::Command::new("sleep").arg("30").current_dir(&app).spawn().unwrap();
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&app, &link).unwrap();
        let seen = Watcher::start().who(&link, false);
        let beside = who(&t.path().join("Ap"), false);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(seen, ["sleep"]);
        assert!(beside.is_empty());
        let proc = t.path().join("proc/12");
        fs::create_dir_all(&proc).unwrap();
        fs::write(proc.join("comm"), "gimp\n").unwrap();
        fs::write(proc.join("mountinfo"), "50 1 9:1 /fav/boxes/ubuntu/rootfs/usr /usr rw - ext4 /dev/md1 rw\n51 1 9:2 /fav/boxes/arch /x rw - ext4 /dev/md2 rw\n").unwrap();
        fs::create_dir(t.path().join("proc/self")).unwrap();
        fs::write(t.path().join("proc/self/mountinfo"), "20 1 9:0 / / rw - ext4 /dev/md0 rw\n21 20 9:1 /fav /var/lib/favoros rw - ext4 /dev/md1 rw\n").unwrap();
        let p = t.path().join("proc");
        assert_eq!(who_in(&p, Path::new("/var/lib/favoros/boxes/ubuntu"), true), ["gimp"]);
        assert!(who_in(&p, Path::new("/var/lib/favoros/boxes/ubuntu"), false).is_empty());
        assert!(who_in(&p, Path::new("/var/lib/favoros/boxes/arch"), true).is_empty());
    }
}
