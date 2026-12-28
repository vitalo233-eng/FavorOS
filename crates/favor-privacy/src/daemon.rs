//! The service: one thread waits for all news and acts on them.

use crate::graph::Graph;
use crate::history::{self, Event};
use crate::{block, devices, State, Use};
use favor_config::privacy::{PrivacyConfig, FEED};
use favor_config::{Settings, Watcher};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

enum News {
    Graph(Value),
    GraphLost,
    /// Something was plugged in or out.
    Devices,
}

pub const LOCK: &str = "/run/favor-privacy.lock";

/// Follows the graph for as long as the program runs; PipeWire may come later or start again.
fn follow_graph(out: Sender<News>) {
    std::thread::spawn(move || loop {
        let child = Command::new("pw-dump").args(["--monitor"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
        if let Ok(mut child) = child {
            if let Some(o) = child.stdout.take() {
                for v in serde_json::Deserializer::from_reader(std::io::BufReader::new(o)).into_iter::<Value>() {
                    let Ok(v) = v else { break };
                    if out.send(News::Graph(v)).is_err() {
                        return;
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        if out.send(News::GraphLost).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_secs(3));
    });
}

/// The kernel's own word about new devices: a camera plugged in while cameras are off goes off
/// at once.
fn follow_devices(out: Sender<News>) {
    // SAFETY: a new socket, checked before use and owned by the File.
    let sock = unsafe {
        let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, libc::NETLINK_KOBJECT_UEVENT);
        if fd < 0 {
            return;
        }
        let f = File::from_raw_fd(fd);
        let mut a: libc::sockaddr_nl = std::mem::zeroed();
        a.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        a.nl_groups = 1;
        if libc::bind(fd, (&raw const a).cast(), std::mem::size_of::<libc::sockaddr_nl>() as u32) != 0 {
            return;
        }
        f
    };
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            // SAFETY: a buffer of our own of that length.
            let n = unsafe { libc::recv(sock.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            let Ok(n) = usize::try_from(n) else {
                // Too many at once (ENOBUFS): something changed for sure.
                if out.send(News::Devices).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
                continue;
            };
            let ours = buf[..n].split(|b| *b == 0).any(|l| matches!(l, b"SUBSYSTEM=usb" | b"SUBSYSTEM=video4linux" | b"SUBSYSTEM=sound"));
            if ours && out.send(News::Devices).is_err() {
                return;
            }
        }
    });
}

fn set_mute(id: u64, mute: bool) -> Result<(), String> {
    let o = Command::new("wpctl").args(["set-mute", &id.to_string(), if mute { "1" } else { "0" }]).stdin(Stdio::null()).output().map_err(|e| format!("wpctl: {e}"))?;
    if o.status.success() {
        return Ok(());
    }
    Err(format!("wpctl: {}", String::from_utf8_lossy(&o.stderr).trim()))
}

/// Starts and stops between two lists.
pub fn changes(before: &[Use], now: &[Use], ts_ms: u64) -> Vec<Event> {
    let event = |u: &Use, stop| Event { ts_ms, app: u.app.clone(), program: u.program.clone(), sensor: u.sensor, stop };
    let gone = before.iter().filter(|u| !now.contains(u)).map(|u| event(u, true));
    let new = now.iter().filter(|u| !before.contains(u)).map(|u| event(u, false));
    gone.chain(new).collect()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

struct Service {
    root: PathBuf,
    config: PrivacyConfig,
    graph: Graph,
    linked: bool,
    ours: BTreeSet<String>,
    modes: HashMap<PathBuf, u32>,
    known: HashMap<(PathBuf, u64), bool>,
    held: HashMap<u64, u32>,
    openings: Option<devices::Openings>,
    /// Somebody has or had a device a moment ago: look at the processes again.
    look: bool,
    direct: Vec<Use>,
    cameras: Vec<crate::Device>,
    camera_nodes: Vec<PathBuf>,
    camera_problem: String,
    mic_problem: String,
    state: State,
    /// Written to the history as begun.
    logged: Vec<Use>,
}

impl Service {
    fn ours_path(&self) -> PathBuf {
        self.root.join("system").join("privacy-muted.toml")
    }

    fn plugged(&mut self) {
        let (sys, dev) = (Path::new("/sys"), Path::new("/dev"));
        let mut problem = block::switch_usb_cameras(sys, self.config.camera_kill_switch).err();
        if let Err(e) = block::close_capture_nodes(dev, self.config.mic_kill_switch, &mut self.modes) {
            problem.get_or_insert(e);
        }
        self.camera_problem = problem.unwrap_or_default();
        self.cameras = block::cameras(sys, dev, &mut self.known);
        self.camera_nodes = devices::video_nodes(dev).into_iter().filter(|n| {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(n).is_ok_and(|m| *self.known.entry((n.clone(), m.ino())).or_insert_with(|| devices::is_camera_node(n)))
        }).collect();
        if let Some(o) = &mut self.openings {
            o.watch(self.camera_nodes.iter().cloned().chain(devices::capture_nodes(dev)).collect());
        }
        self.look = true;
    }

    fn microphones(&mut self) {
        let (plan, ours) = block::microphone_plan(&self.graph.sources(), self.config.mic_kill_switch, &self.ours);
        if !self.linked {
            return;
        }
        let mut problem = String::new();
        for (id, mute) in &plan {
            if let Err(e) = set_mute(*id, *mute) {
                problem = e;
            }
        }
        // Kept across restarts: otherwise a microphone muted here would stay muted for good.
        if ours != self.ours && problem.is_empty() {
            self.ours = ours;
            let text = toml::to_string(&HashMap::from([("muted", &self.ours)])).unwrap_or_default();
            if let Err(e) = crate::write_atomic(&self.ours_path(), text.as_bytes(), 0o600) {
                problem = e.to_string();
            }
        }
        self.mic_problem = problem;
    }

    fn directly(&mut self) {
        let opened = self.openings.as_mut().is_none_or(devices::Openings::any);
        if !opened && !self.look {
            return;
        }
        let proc = Path::new("/proc");
        self.direct = devices::camera_uses(proc, &self.camera_nodes, &mut self.held);
        self.direct.extend(devices::recording_uses(proc));
        self.look = opened || !self.held.is_empty() || !self.direct.is_empty();
    }

    fn publish(&mut self) {
        let mut s = State { service: std::process::id(), sound_system: self.linked, ..Default::default() };
        let mut uses = self.graph.uses(|pid| devices::program_of(Path::new("/proc"), pid));
        uses.extend(self.direct.iter().cloned());
        s.set_uses(uses);
        s.cameras.clone_from(&self.cameras);
        s.microphones = self.graph.sources().into_iter().filter(|m| !m.node.starts_with("favor-fx-")).map(|m| crate::Device { name: m.name, off: m.muted, can_switch: true }).collect();
        s.problem = [&self.camera_problem, &self.mic_problem].into_iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join("; ");
        // Turning the history off closes what is open in it; turning it on begins anew.
        let to_log = if self.config.audit_enabled { s.uses.clone() } else { Vec::new() };
        let events = changes(&self.logged, &to_log, now_ms());
        if !events.is_empty() {
            if let Err(e) = history::append(&history::path(&self.root), &events) {
                eprintln!("favor-privacy: history: {e}");
            }
            self.logged = to_log;
        }
        if s != self.state {
            if let Err(e) = s.write(Path::new(FEED)) {
                eprintln!("favor-privacy: {FEED}: {e}");
            }
            self.state = s;
        }
    }
}

/// Runs until the program is ended. `Err` when it cannot begin.
pub fn run(root: &Path) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    // SAFETY: always safe.
    if unsafe { libc::geteuid() } != 0 {
        return Err("the service needs root".into());
    }
    let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(LOCK).map_err(|e| format!("{LOCK}: {e}"))?;
    // SAFETY: a descriptor of our own, held until the end.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err("already running".into());
    }
    let (tx, news) = mpsc::channel();
    follow_graph(tx.clone());
    follow_devices(tx);
    let mut s = Service {
        root: root.to_path_buf(),
        config: Settings::load(root).privacy,
        graph: Graph::default(),
        linked: false,
        ours: BTreeSet::new(),
        modes: HashMap::new(),
        known: HashMap::new(),
        held: HashMap::new(),
        openings: devices::Openings::new(),
        look: true,
        direct: Vec::new(),
        cameras: Vec::new(),
        camera_nodes: Vec::new(),
        camera_problem: String::new(),
        mic_problem: String::new(),
        state: State::default(),
        logged: Vec::new(),
    };
    s.ours = std::fs::read_to_string(s.ours_path()).ok().and_then(|t| toml::from_str::<HashMap<String, BTreeSet<String>>>(&t).ok()).and_then(|mut m| m.remove("muted")).unwrap_or_default();
    // Uses that were open when the service last ended have no end; they are left so.
    s.plugged();
    s.publish();
    let mut settings = (favor_config::settings_path(root), Watcher::new(root));
    // udev sets the rights of a new node a moment after the kernel makes it.
    let mut again = 0u8;
    loop {
        match news.recv_timeout(Duration::from_secs(1)) {
            Ok(n) => {
                let mut plugged = false;
                for n in std::iter::once(n).chain(news.try_iter()) {
                    match n {
                        News::Graph(v) => {
                            s.graph.apply(&v);
                            s.linked = true;
                        }
                        News::GraphLost => {
                            s.graph = Graph::default();
                            s.linked = false;
                        }
                        News::Devices => plugged = true,
                    }
                }
                if plugged {
                    s.plugged();
                    again = 3;
                }
                s.microphones();
            }
            Err(RecvTimeoutError::Timeout) => {
                if again > 0 {
                    again -= 1;
                    s.plugged();
                }
            }
            Err(RecvTimeoutError::Disconnected) => return Err("no news any more".into()),
        }
        // Another person at the PC has a file of their own.
        let path = favor_config::settings_path(root);
        if settings.1.changed() || path != settings.0 {
            settings = (path, Watcher::new(root));
            let c = Settings::load(root).privacy;
            if c != s.config {
                s.config = c;
                s.plugged();
                s.microphones();
            }
        }
        s.directly();
        s.publish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Sensor;

    #[test]
    fn each_start_and_stop_is_told_once() {
        let u = |app: &str| Use { sensor: Sensor::Camera, app: app.into(), program: app.into() };
        let e = changes(&[u("a"), u("b")], &[u("b"), u("c")], 9);
        assert_eq!(e.iter().map(|e| (e.app.as_str(), e.stop)).collect::<Vec<_>>(), [("a", true), ("c", false)]);
        assert!(changes(&[u("a")], &[u("a")], 9).is_empty());
    }

    #[test]
    fn nobody_but_root_starts_it() {
        if unsafe { libc::geteuid() } != 0 {
            assert!(run(Path::new("/nowhere")).is_err());
        }
    }
}
