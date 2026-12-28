//! favor-soundd: keeps the sound effects running as the settings say.
//!
//! Each chain (output, microphone) is a separate `pipewire -c` process: if it fails, sound
//! goes on without effects. Switched off, the chain is stopped and sound goes straight to the
//! device. Changes of controls are applied live; the output follows the default device when
//! each device has its own settings. favor-init starts this service with the session.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use favor_sound::engine::{self, Chain, Links, RUN_DIR};

struct Runner {
    chain: Chain,
    child: Option<Child>,
    /// Values the running process has.
    applied: Option<Vec<f32>>,
    /// The graph it runs with.
    links: Links,
    node: Option<u32>,
    starts: Vec<Instant>,
    gave_up: bool,
}

impl Runner {
    fn new(chain: Chain) -> Self {
        Runner { chain, child: None, applied: None, links: Links::default(), node: None, starts: Vec::new(), gave_up: false }
    }

    fn conf_path(&self) -> PathBuf {
        Path::new(RUN_DIR).join(match self.chain {
            Chain::Output => "output.conf",
            Chain::Mic => "mic.conf",
        })
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
            let _ = std::fs::remove_file(self.chain.meters());
            if self.chain == Chain::Mic {
                let _ = std::fs::remove_file(engine::denoise_meters());
            }
        }
        self.applied = None;
        self.node = None;
    }

    fn running(&mut self) -> bool {
        match self.child.as_mut().map(|c| c.try_wait()) {
            Some(Ok(None)) => true,
            Some(_) => {
                self.child = None;
                self.applied = None;
                self.node = None;
                false
            }
            None => false,
        }
    }

    fn start(&mut self, values: &[f32]) {
        // A chain that keeps failing (a broken plugin, no device) stops being retried until
        // the settings change.
        let now = Instant::now();
        self.starts.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        if self.starts.len() >= 4 {
            if !self.gave_up {
                eprintln!("favor-soundd: {:?} chain keeps failing, sound goes without it", self.chain);
                self.gave_up = true;
            }
            return;
        }
        self.starts.push(now);
        let path = self.conf_path();
        if std::fs::write(&path, engine::conf(self.chain, values, self.links)).is_err() {
            return;
        }
        let mut cmd = Command::new("/usr/bin/pipewire");
        cmd.arg("-c")
            .arg(&path)
            .env("PIPEWIRE_REMOTE", engine::REMOTE)
            .env("XDG_RUNTIME_DIR", "/run/user/0")
            .env(favor_dsp::meters::VARIABLE, self.chain.meters())
            .env("FAVOR_DENOISE_METERS", engine::denoise_meters())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(|| {
                // The chain ends with this service.
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        match cmd.spawn() {
            Ok(c) => {
                self.child = Some(c);
                self.applied = Some(values.to_vec());
                self.node = None;
            }
            Err(e) => eprintln!("favor-soundd: cannot start pipewire: {e}"),
        }
    }

    /// Brings the chain to the wanted state.
    fn ensure(&mut self, enabled: bool, values: &[f32], links: Links) {
        if self.links != links {
            // Another graph, not another value: the chain starts anew.
            self.links = links;
            self.stop();
        }
        if !enabled {
            if self.child.is_some() {
                self.stop();
            }
            return;
        }
        if !self.running() {
            self.start(values);
            return;
        }
        let Some(old) = self.applied.clone() else { return };
        let changes = engine::diff(&old, values);
        if changes.is_empty() {
            return;
        }
        if self.node.is_none() {
            self.node = engine::node_id(self.chain.node());
        }
        let Some(node) = self.node else { return };
        if engine::set_params(self.chain, node, &changes, self.links) {
            self.applied = Some(values.to_vec());
        } else {
            // The node went away (restarted graph): look it up again next time.
            self.node = None;
        }
    }
}

/// Stops chains left by an earlier run of this service.
fn stop_strays() {
    let Ok(dir) = std::fs::read_dir("/proc") else { return };
    for e in dir.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<i32>() else { continue };
        let Ok(cmd) = std::fs::read(e.path().join("cmdline")) else { continue };
        let cmd = String::from_utf8_lossy(&cmd);
        if cmd.starts_with("/usr/bin/pipewire\0-c\0") && cmd.contains(RUN_DIR) {
            // SAFETY: plain kill(2).
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    }
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn main() {
    let _ = std::fs::create_dir_all(RUN_DIR);
    stop_strays();
    // Started together with PipeWire: the chains need its socket.
    while !Path::new(engine::REMOTE).exists() {
        std::thread::sleep(Duration::from_millis(250));
    }
    if !Path::new(engine::PLUGIN).exists() {
        eprintln!("favor-soundd: {} is missing, sound goes without effects", engine::PLUGIN);
    }
    let root = favor_config::favor_root();
    let mut output = Runner::new(Chain::Output);
    let mut mic = Runner::new(Chain::Mic);
    let mut seen: Option<(PathBuf, Option<SystemTime>)> = None;
    let mut fx = favor_config::Settings::load(&root).audio.fx;
    let mut sink = String::new();
    let mut sink_checked = Instant::now() - Duration::from_secs(10);
    loop {
        let path = favor_config::settings_path(&root);
        let stamp = (path.clone(), mtime(&path));
        if seen.as_ref() != Some(&stamp) {
            seen = Some(stamp);
            let new = favor_config::Settings::load(&root).audio.fx;
            if new != fx {
                output.gave_up = false;
                output.starts.clear();
                mic.gave_up = false;
                mic.starts.clear();
            }
            fx = new;
        }
        if fx.per_device && sink_checked.elapsed() > Duration::from_secs(2) {
            sink_checked = Instant::now();
            if let Some(s) = engine::default_sink() {
                sink = s;
            }
        }
        let o = fx.output_for(&sink);
        output.ensure(o.enabled, &engine::values(Chain::Output, &o.values), Links::default());
        let values = engine::values(Chain::Mic, &fx.mic.values);
        mic.ensure(fx.mic.enabled, &values, Links::of(&fx.mic, &values));
        std::thread::sleep(Duration::from_millis(300));
    }
}
