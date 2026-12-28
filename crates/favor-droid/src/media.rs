//! The user's folders inside Android. Android notices only the files its own programs write, so
//! what the desktop puts there is reported here: the gallery and the players then show it at once.

use crate::config::{UserAndroidConfig, UserPaths};
use crate::state::{LifecycleState, RuntimeState};
use crate::{access, container};
use std::collections::{BTreeSet, HashMap};
use std::ffi::CString;
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Folders watched at most: a copy of a large project in Documents must not use up the kernel's.
const MOST_FOLDERS: usize = 8192;
/// Changes are passed on after such a pause, or when they have been coming for so long.
const PAUSE: Duration = Duration::from_millis(1500);
const LONGEST: Duration = Duration::from_secs(6);
/// More changes than this in one folder: Android looks through the folder instead.
const SEPARATELY: usize = 3;

const EVENTS: u32 = libc::IN_CLOSE_WRITE
    | libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_ONLYDIR
    | libc::IN_DONT_FOLLOW;

struct Watch {
    fd: OwnedFd,
    folders: HashMap<i32, PathBuf>,
}

impl Watch {
    fn new() -> Option<Self> {
        // SAFETY: a new descriptor of our own, or -1.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        (fd >= 0).then(|| Watch { fd: unsafe { OwnedFd::from_raw_fd(fd) }, folders: HashMap::new() })
    }

    /// `top` and the folders below it, hidden ones and links aside.
    fn add(&mut self, top: PathBuf) {
        let mut next = vec![top];
        while let Some(dir) = next.pop() {
            if self.folders.len() >= MOST_FOLDERS {
                return;
            }
            let Ok(c) = CString::new(dir.as_os_str().as_bytes()) else { continue };
            // SAFETY: a valid descriptor and a C string.
            let id = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), c.as_ptr(), EVENTS) };
            if id < 0 {
                continue;
            }
            for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
                if e.file_type().is_ok_and(|t| t.is_dir()) && !hidden(e.file_name().as_bytes()) {
                    next.push(e.path());
                }
            }
            self.folders.insert(id, dir);
        }
    }

    /// Forgets `top` and everything below it: it is called something else now.
    fn remove(&mut self, top: &Path) {
        let fd = self.fd.as_raw_fd();
        self.folders.retain(|id, dir| {
            let gone = dir.starts_with(top);
            if gone {
                // SAFETY: a valid descriptor; an unknown number is only refused.
                unsafe { libc::inotify_rm_watch(fd, *id) };
            }
            !gone
        });
    }

    /// Waits up to `ms` (-1: for ever) and adds what changed; true when changes were lost.
    fn read(&mut self, ms: i32, changed: &mut BTreeSet<PathBuf>) -> bool {
        let mut p = libc::pollfd { fd: self.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        if unsafe { libc::poll(&mut p, 1, ms) } <= 0 {
            return false;
        }
        let mut buf = [0u8; 16384];
        // SAFETY: the buffer is ours and as long as said.
        let n = unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        let mut lost = false;
        for (id, mask, name) in events(&buf[..n.max(0) as usize]) {
            if mask & libc::IN_Q_OVERFLOW != 0 {
                lost = true;
            }
            if mask & libc::IN_IGNORED != 0 {
                self.folders.remove(&id);
            }
            if name.is_empty() || hidden(&name) {
                continue;
            }
            let Some(dir) = self.folders.get(&id) else { continue };
            let path = dir.join(std::ffi::OsString::from_vec(name));
            let folder = mask & libc::IN_ISDIR != 0;
            if folder && mask & (libc::IN_CREATE | libc::IN_MOVED_TO) != 0 {
                self.add(path.clone());
            } else if folder && mask & libc::IN_MOVED_FROM != 0 {
                self.remove(&path);
            } else if !folder && mask & libc::IN_CREATE != 0 {
                continue; // still being written
            }
            changed.insert(path);
        }
        lost
    }
}

fn hidden(name: &[u8]) -> bool {
    name.first() == Some(&b'.')
}

/// The kernel's records: number of the watch, what happened, the name.
fn events(mut buf: &[u8]) -> Vec<(i32, u32, Vec<u8>)> {
    let mut out = Vec::new();
    while buf.len() >= 16 {
        let word = |i: usize| <[u8; 4]>::try_from(&buf[i..i + 4]).unwrap();
        let (id, mask, len) = (i32::from_ne_bytes(word(0)), u32::from_ne_bytes(word(4)), u32::from_ne_bytes(word(12)) as usize);
        let Some(name) = buf.get(16..16 + len) else { break };
        out.push((id, mask, name.split(|b| *b == 0).next().unwrap_or_default().to_vec()));
        buf = &buf[16 + len..];
    }
    out
}

/// What Android is to look at: single files, or their folder when many of them changed.
fn to_scan(changed: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    let mut by_folder: HashMap<&Path, usize> = HashMap::new();
    for p in changed {
        *by_folder.entry(p.parent().unwrap_or(p)).or_default() += 1;
    }
    let all: BTreeSet<PathBuf> = changed
        .iter()
        .map(|p| match p.parent() {
            Some(dir) if by_folder[dir] > SEPARATELY => dir.to_path_buf(),
            _ => p.clone(),
        })
        .collect();
    let covered = |p: &Path| p.ancestors().skip(1).any(|a| all.contains(a));
    all.iter().filter(|p| !covered(p)).cloned().collect()
}

/// Where a file of the desktop lies inside Android.
fn inside(folders: &[(&'static str, PathBuf)], path: &Path) -> Option<String> {
    folders.iter().find_map(|(name, host)| {
        let rest = path.strip_prefix(host).ok()?.to_str()?;
        Some(format!("/storage/emulated/0/{name}/{rest}").trim_end_matches('/').to_string())
    })
}

/// Follows the shared folders for as long as the bridge runs.
pub fn follow(paths: Arc<UserPaths>) {
    std::thread::spawn(move || {
        let folders = container::resolve_shared_folders(&paths, &UserAndroidConfig::load(&paths.user_config).shared_folders);
        let Some(mut watch) = Watch::new() else { return };
        access::as_user(&paths, || folders.iter().for_each(|(_, host)| watch.add(host.clone())));
        let mut changed = BTreeSet::new();
        loop {
            let mut lost = access::as_user(&paths, || watch.read(-1, &mut changed));
            let first = Instant::now();
            while first.elapsed() < LONGEST {
                let before = Instant::now();
                lost |= access::as_user(&paths, || watch.read(PAUSE.as_millis() as i32, &mut changed));
                if before.elapsed() >= PAUSE {
                    break;
                }
            }
            if lost {
                changed.extend(folders.iter().map(|(_, host)| host.clone()));
            }
            for path in to_scan(&std::mem::take(&mut changed)) {
                if let Some(p) = inside(&folders, &path) {
                    scan(&paths, &p);
                }
            }
        }
    });
}

/// Asks Android's media library to look at `path`, a file or a folder, also one that is gone.
fn scan(paths: &UserPaths, path: &str) {
    for _ in 0..30 {
        // Asleep, Android would not answer; while it starts, there is nobody to ask yet.
        if RuntimeState::load(paths).state == LifecycleState::Running {
            let args = ["/system/bin/content", "call", "--uri", "content://media/", "--method", "scan_file", "--arg", path];
            if container::exec_in_container(paths, &args).is_ok_and(|out| out.contains("Result")) {
                return;
            }
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_files_of_a_folder_are_looked_at_together() {
        let set = |l: &[&str]| l.iter().map(PathBuf::from).collect::<BTreeSet<_>>();
        assert_eq!(to_scan(&set(&["/m/a", "/m/b"])), [PathBuf::from("/m/a"), "/m/b".into()]);
        assert_eq!(to_scan(&set(&["/m/a", "/m/b", "/m/c", "/m/d"])), [PathBuf::from("/m")]);
        assert_eq!(to_scan(&set(&["/m/x", "/m/x/1", "/m/x/2"])), [PathBuf::from("/m/x")]);
    }

    #[test]
    fn names_of_android_are_used() {
        let folders = [("Movies", PathBuf::from("/home/u/Видео"))];
        assert_eq!(inside(&folders, Path::new("/home/u/Видео/a b/ж.mp4")).as_deref(), Some("/storage/emulated/0/Movies/a b/ж.mp4"));
        assert_eq!(inside(&folders, Path::new("/home/u/Видео")).as_deref(), Some("/storage/emulated/0/Movies"));
        assert_eq!(inside(&folders, Path::new("/home/u/other")), None);
    }

    #[test]
    fn changes_in_new_folders_are_seen() {
        let top = std::env::temp_dir().join(format!("favor-media-{}", std::process::id()));
        fs::create_dir_all(top.join("old")).unwrap();
        let mut w = Watch::new().unwrap();
        w.add(top.clone());
        let mut changed = BTreeSet::new();
        fs::create_dir(top.join("new")).unwrap();
        w.read(1000, &mut changed);
        fs::write(top.join("new/a.png"), "x").unwrap();
        fs::write(top.join("old/.hidden"), "x").unwrap();
        w.read(1000, &mut changed);
        assert_eq!(changed, BTreeSet::from([top.join("new"), top.join("new/a.png")]));
        fs::rename(top.join("new"), top.join("moved")).unwrap();
        changed.clear();
        w.read(1000, &mut changed);
        assert!(changed.contains(&top.join("new")) && changed.contains(&top.join("moved")));
        fs::write(top.join("moved/b.png"), "x").unwrap();
        changed.clear();
        w.read(1000, &mut changed);
        assert_eq!(changed, BTreeSet::from([top.join("moved/b.png")]));
        fs::remove_dir_all(&top).unwrap();
    }
}
