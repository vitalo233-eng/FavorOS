//! Devices that programs open directly, past PipeWire.

use crate::{tidy, Sensor, Use};
use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// The sound and video services themselves; their users are found in the graph.
const SERVICES: [&str; 4] = ["pipewire", "wireplumber", "pipewire-pulse", "favor-privacy"];

/// The file a process runs; its name when the file cannot be read.
pub fn program_of(proc_root: &Path, pid: u64) -> Option<String> {
    let p = proc_root.join(pid.to_string());
    let exe = std::fs::read_link(p.join("exe")).ok().and_then(|e| Some(e.file_name()?.to_string_lossy().trim_end_matches(" (deleted)").to_string()));
    exe.or_else(|| Some(std::fs::read_to_string(p.join("comm")).ok()?.trim().to_string())).filter(|s| !s.is_empty())
}

fn numbered(dir: &Path, ok: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_name().to_str().is_some_and(&ok)).map(|e| e.path()).collect();
    v.sort();
    v
}

/// `/dev/video*`, cameras and other things.
pub fn video_nodes(dev: &Path) -> Vec<PathBuf> {
    numbered(dev, |n| n.strip_prefix("video").is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())))
}

/// `/dev/snd/pcmC0D0c`: the recording side of sound cards.
pub fn capture_nodes(dev: &Path) -> Vec<PathBuf> {
    numbered(&dev.join("snd"), |n| n.starts_with("pcmC") && n.ends_with('c'))
}

/// Whether the node gives pictures. Decoders of video have such nodes too, on tablets several.
pub fn is_camera_node(node: &Path) -> bool {
    const QUERYCAP: u64 = 0x8068_5600;
    let Ok(f) = std::fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(node) else { return false };
    if !f.metadata().is_ok_and(|m| m.file_type().is_char_device()) {
        return false;
    }
    let mut cap = [0u32; 26];
    // SAFETY: the kernel fills the 104 bytes of `struct v4l2_capability`.
    if unsafe { libc::ioctl(f.as_raw_fd(), QUERYCAP as _, cap.as_mut_ptr()) } != 0 {
        return false;
    }
    gives_pictures(cap[21], cap[22])
}

fn gives_pictures(all: u32, this: u32) -> bool {
    let caps = if all & 0x8000_0000 != 0 { this } else { all };
    caps & 0x1001 != 0 && caps & 0xC000 == 0
}

/// Notices that somebody opens one of the devices, so that the list of all processes is looked
/// through only then.
pub struct Openings {
    fd: std::fs::File,
    watched: Vec<PathBuf>,
}

impl Openings {
    pub fn new() -> Option<Self> {
        use std::os::fd::FromRawFd;
        // SAFETY: a new descriptor, owned from here on.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        // SAFETY: just checked and not used elsewhere.
        (fd >= 0).then(|| Self { fd: unsafe { std::fs::File::from_raw_fd(fd) }, watched: Vec::new() })
    }

    /// A node that was unplugged and came back is a new file: everything is watched anew.
    pub fn watch(&mut self, nodes: Vec<PathBuf>) {
        for n in &nodes {
            if let Ok(c) = CString::new(n.as_os_str().as_bytes()) {
                // SAFETY: a valid descriptor and string; the same file twice is one watch.
                unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), c.as_ptr(), libc::IN_OPEN) };
            }
        }
        self.watched = nodes;
    }

    /// Whether one was opened since the last time.
    pub fn any(&mut self) -> bool {
        use std::io::Read;
        let mut buf = [0u8; 4096];
        let mut seen = false;
        while matches!(self.fd.read(&mut buf), Ok(n) if n > 0) {
            seen = true;
        }
        seen
    }
}

/// Processes that hold a camera, with their numbers.
fn camera_holders(proc_root: &Path, cameras: &[PathBuf]) -> Vec<(u64, PathBuf)> {
    let mut found = Vec::new();
    for e in std::fs::read_dir(proc_root).into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u64>().ok()) else { continue };
        for fd in std::fs::read_dir(e.path().join("fd")).into_iter().flatten().flatten() {
            let Ok(t) = std::fs::read_link(fd.path()) else { continue };
            // In a container the same device can sit in another folder.
            if let Some(c) = cameras.iter().find(|c| t == **c || t.file_name() == c.file_name() && t.to_string_lossy().contains("/dev/")) {
                found.push((pid, c.clone()));
                break;
            }
        }
    }
    found
}

/// Programs using a camera directly. Opening it for a moment, to ask what it is, does not count:
/// a program is listed when it takes pictures into its memory or keeps the camera for longer than
/// one look. `held` remembers who had it at the last look.
pub fn camera_uses(proc_root: &Path, cameras: &[PathBuf], held: &mut HashMap<u64, u32>) -> Vec<Use> {
    let holders = camera_holders(proc_root, cameras);
    let mut now = HashMap::new();
    let mut uses = Vec::new();
    for (pid, node) in holders {
        // A service of the system may hold a camera for ever: that is no reason to go on looking.
        let Some(program) = program_of(proc_root, pid).filter(|p| !SERVICES.contains(&p.as_str())) else { continue };
        let looks = held.get(&pid).copied().unwrap_or(0) + 1;
        now.insert(pid, looks);
        let node = node.to_string_lossy().into_owned();
        let maps = std::fs::read(proc_root.join(pid.to_string()).join("maps")).unwrap_or_default();
        let takes = String::from_utf8_lossy(&maps).lines().any(|l| l.ends_with(&node));
        if takes || looks >= 3 {
            uses.push(Use { sensor: Sensor::Camera, app: tidy(&program), program: tidy(&program) });
        }
    }
    *held = now;
    uses
}

/// Programs recording from a sound card directly: `/proc/asound/card0/pcm0c/sub0/status`.
pub fn recording_uses(proc_root: &Path) -> Vec<Use> {
    let mut uses = Vec::new();
    for card in numbered(&proc_root.join("asound"), |n| n.starts_with("card") && n != "cards") {
        for pcm in numbered(&card, |n| n.starts_with("pcm") && n.ends_with('c')) {
            for sub in numbered(&pcm, |n| n.starts_with("sub")) {
                let Ok(s) = std::fs::read_to_string(sub.join("status")) else { continue };
                let field = |k: &str| s.lines().find_map(|l| l.strip_prefix(k)?.trim_start().strip_prefix(':')).map(str::trim);
                if field("state") != Some("RUNNING") {
                    continue;
                }
                let Some(pid) = field("owner_pid").and_then(|p| p.parse().ok()) else { continue };
                // The owner can be a thread; it has an entry of its own that is only not listed.
                if let Some(program) = program_of(proc_root, pid).filter(|p| !SERVICES.contains(&p.as_str())) {
                    uses.push(Use { sensor: Sensor::Microphone, app: tidy(&program), program: tidy(&program) });
                }
            }
        }
    }
    uses
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn process(root: &Path, pid: u32, exe: &str, holds: &str, maps: &str) {
        let p = root.join(pid.to_string());
        fs::create_dir_all(p.join("fd")).unwrap();
        symlink(exe, p.join("exe")).unwrap();
        symlink(holds, p.join("fd/7")).unwrap();
        fs::write(p.join("maps"), maps).unwrap();
    }

    #[test]
    fn who_takes_pictures_and_who_only_asked() {
        let d = tempfile::tempdir().unwrap();
        let cams = [PathBuf::from("/dev/video0")];
        process(d.path(), 10, "/usr/bin/guvcview", "/dev/video0", "7f0-7f1 rw-s 00000000 00:06 12 /dev/video0\n");
        process(d.path(), 11, "/usr/bin/asks", "/dev/video0", "");
        process(d.path(), 12, "/usr/bin/pipewire", "/dev/video0", "7f0-7f1 rw-s 0 0 0 /dev/video0\n");
        process(d.path(), 13, "/usr/bin/decoder", "/dev/video1", "");
        let mut held = HashMap::new();
        let names = |u: Vec<Use>| u.into_iter().map(|u| u.program).collect::<Vec<_>>();
        assert_eq!(names(camera_uses(d.path(), &cams, &mut held)), ["guvcview"]);
        assert!(!held.contains_key(&12));
        camera_uses(d.path(), &cams, &mut held);
        let mut third = names(camera_uses(d.path(), &cams, &mut held));
        third.sort();
        assert_eq!(third, ["asks", "guvcview"]);
        fs::remove_file(d.path().join("11/fd/7")).unwrap();
        assert_eq!(names(camera_uses(d.path(), &cams, &mut held)), ["guvcview"]);
        assert!(!held.contains_key(&11));
    }

    #[test]
    fn a_direct_recording_is_seen() {
        let d = tempfile::tempdir().unwrap();
        let sub = d.path().join("asound/card0/pcm0c/sub0");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(d.path().join("asound/card0/pcm0p/sub0")).unwrap();
        fs::write(sub.join("status"), "closed\n").unwrap();
        process(d.path(), 40, "/usr/bin/arecord", "/dev/snd/pcmC0D0c", "");
        assert!(recording_uses(d.path()).is_empty());
        fs::write(sub.join("status"), "state: RUNNING\nowner_pid   : 40\ntrigger_time: 1.0\n").unwrap();
        assert_eq!(recording_uses(d.path())[0].program, "arecord");
    }

    #[test]
    fn a_decoder_is_no_camera() {
        assert!(gives_pictures(0x84a0_0001, 0x0420_0001));
        // The second node of a webcam gives only data about the pictures.
        assert!(!gives_pictures(0x84a0_0001, 0x04a0_0000));
        assert!(!gives_pictures(0x8420_4000, 0x0420_4000));
        assert!(!is_camera_node(Path::new("/dev/null")));
    }

    #[test]
    fn an_opening_is_noticed() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("video0");
        fs::write(&f, "").unwrap();
        fs::write(d.path().join("videodev"), "").unwrap();
        assert_eq!(video_nodes(d.path()), [f.clone()]);
        let mut o = Openings::new().unwrap();
        o.watch(video_nodes(d.path()));
        assert!(!o.any());
        fs::read(&f).unwrap();
        assert!(o.any() && !o.any());
    }
}
