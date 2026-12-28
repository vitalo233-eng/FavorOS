//! Container lifecycle state machine, advisory locking, and cgroup v2 helpers.
//!
//! States (`ANDROID-PLAN.md` §2):
//!   Stopped -> Starting -> Running -> Frozen -> Running / Stopped

use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::UserPaths;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    NotInstalled,
    Stopped,
    Starting,
    Running,
    Frozen,
}

impl LifecycleState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotInstalled => "not_installed",
            Self::Stopped => "stopped",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Frozen => "frozen",
        }
    }
}

/// Live runtime state persisted at `/run/favor-droid/<user>/state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeState {
    pub state: LifecycleState,
    pub init_pid: Option<u32>,
    pub bridge_pid: Option<u32>,
    pub adb_proxy_pid: Option<u32>,
    pub container_ip: String,
    pub host_ip: String,
    pub veth_host: String,
    pub started_at: u64,
    pub active_windows: Vec<ActiveWindow>,
    /// The driver that draws in this start (`gpu.rs`).
    #[serde(default)]
    pub video_driver: String,
    /// The cards programs can be put on, Android's own first.
    #[serde(default)]
    pub cards: Vec<CardState>,
    /// The renderers outside the container: numbers of their process groups.
    #[serde(default)]
    pub renderers: Vec<u32>,
    /// What this start has besides the system image: Google Play.
    #[serde(default)]
    pub google_play: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardState {
    /// `vvvv:dddd`.
    pub id: String,
    /// What the Vulkan loader in Android is told for it.
    pub prop: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveWindow {
    pub task_id: u32,
    pub package: String,
    pub title: String,
}

impl Default for RuntimeState {
    fn default() -> Self {
        Self {
            state: LifecycleState::Stopped,
            init_pid: None,
            bridge_pid: None,
            adb_proxy_pid: None,
            container_ip: String::new(),
            host_ip: String::new(),
            veth_host: String::new(),
            started_at: 0,
            active_windows: Vec::new(),
            video_driver: String::new(),
            cards: Vec::new(),
            renderers: Vec::new(),
            google_play: false,
        }
    }
}

impl RuntimeState {
    pub fn path(paths: &UserPaths) -> PathBuf {
        paths.run_dir.join("state.json")
    }

    pub fn load(paths: &UserPaths) -> Self {
        let p = Self::path(paths);
        let mut st: Self = fs::read_to_string(&p)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();

        // Reconcile against live process table so stale state files never lie.
        if let Some(pid) = st.init_pid {
            if !pid_alive(pid) {
                st.init_pid = None;
                st.active_windows.clear();
                st.state = if paths.has_images() {
                    LifecycleState::Stopped
                } else {
                    LifecycleState::NotInstalled
                };
            } else if cgroup_is_frozen(&paths.user) {
                st.state = LifecycleState::Frozen;
            }
        } else if !paths.has_images() {
            st.state = LifecycleState::NotInstalled;
        } else if st.state != LifecycleState::Starting {
            st.state = LifecycleState::Stopped;
        }
        st
    }

    pub fn save(&self, paths: &UserPaths) -> Result<(), String> {
        fs::create_dir_all(&paths.run_dir)
            .map_err(|e| format!("create {}: {e}", paths.run_dir.display()))?;
        let p = Self::path(paths);
        let tmp = p.with_extension("json.tmp");
        let raw = serde_json::to_string_pretty(self).map_err(|e| format!("serialize state: {e}"))?;
        fs::write(&tmp, raw).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &p).map_err(|e| format!("rename {}: {e}", p.display()))
    }
}

/// Whether Android of any user runs.
pub fn anyone_running() -> bool {
    let Ok(users) = fs::read_dir(crate::config::runtime_root()) else { return false };
    users.flatten().any(|u| {
        fs::read_to_string(u.path().join("state.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<RuntimeState>(&raw).ok())
            .is_some_and(|st| st.state == LifecycleState::Starting || st.init_pid.is_some_and(pid_alive))
    })
}

/// Cross-process advisory lock preventing concurrent start/stop/install races for a user.
pub struct InstanceLock(#[allow(dead_code)] File);

impl InstanceLock {
    pub fn acquire(paths: &UserPaths) -> Result<Self, String> {
        fs::create_dir_all(&paths.run_dir)
            .map_err(|e| format!("create {}: {e}", paths.run_dir.display()))?;
        let lock_path = paths.run_dir.join("instance.lock");
        let f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("open {}: {e}", lock_path.display()))?;
        // SAFETY: flock on an open file descriptor; unlocked automatically when dropped.
        let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
        if rc != 0 {
            return Err(format!("flock {}: {}", lock_path.display(), std::io::Error::last_os_error()));
        }
        Ok(Self(f))
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: kill(pid, 0) checks process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        // Also ensure it is not a zombie.
        if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some(after_comm) = stat.rsplit_once(')') {
                if after_comm.1.trim_start().starts_with('Z') {
                    return false;
                }
            }
        }
        true
    } else {
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

/// Cgroup v2 directory for a user's Android container.
pub fn cgroup_dir(user: &str) -> PathBuf {
    let safe: String = user
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    PathBuf::from("/sys/fs/cgroup").join(format!("favor-droid-{safe}"))
}

pub fn cgroup_is_frozen(user: &str) -> bool {
    let p = cgroup_dir(user).join("cgroup.freeze");
    fs::read_to_string(p).ok().map(|s| s.trim() == "1").unwrap_or(false)
}

/// Reads current container memory usage in bytes from cgroup v2 (or `/proc/<pid>/status` VmRSS fallback).
/// Returns 0 when the container has no active PID (stopped/not installed).
pub fn memory_usage_bytes(user: &str, init_pid: Option<u32>) -> u64 {
    let Some(pid) = init_pid else { return 0 };
    let cg = cgroup_dir(user).join("memory.current");
    if let Ok(raw) = fs::read_to_string(&cg) {
        if let Ok(bytes) = raw.trim().parse::<u64>() {
            return bytes;
        }
    }
    let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else { return 0 };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            return kb.saturating_mul(1024);
        }
    }
    0
}

/// Deterministically allocates a per-user `/30` subnet (`10.200.<slot>.1` host, `.2` container)
/// so multiple simultaneous logged-in FavorOS users can each run an isolated Android container (`59.3`).
pub fn user_subnet(uid: u32) -> (String, String, String) {
    let slot = ((uid % 200) + 10) as u8;
    (
        format!("10.200.{slot}.1"),
        format!("10.200.{slot}.2"),
        format!("fd-{slot}-h"),
    )
}

/// Ensures a directory exists with given mode (best-effort chmod).
pub fn ensure_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("create {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_users_get_distinct_subnets() {
        let (h1, c1, v1) = user_subnet(1000);
        let (h2, c2, v2) = user_subnet(1001);
        assert_ne!(h1, h2);
        assert_ne!(c1, c2);
        assert_ne!(v1, v2);
        assert!(h1.starts_with("10.200."));
        assert!(c1.ends_with(".2"));
    }

    #[test]
    fn runtime_state_reconciles_dead_pid() {
        let tmp = tempfile::tempdir().unwrap();
        let mut paths = UserPaths::for_user("alice", 1000, 1000, tmp.path().join("home"));
        paths.run_dir = tmp.path().join("run");
        paths.system_img = tmp.path().join("system.img");
        paths.vendor_img = tmp.path().join("vendor.img");
        fs::write(&paths.system_img, b"sys").unwrap();
        fs::write(&paths.vendor_img, b"ven").unwrap();

        let st = RuntimeState {
            state: LifecycleState::Running,
            init_pid: Some(999_999_999),
            ..Default::default()
        };
        st.save(&paths).unwrap();
        let reloaded = RuntimeState::load(&paths);
        assert_eq!(reloaded.state, LifecycleState::Stopped);
        assert_eq!(reloaded.init_pid, None);
    }
}
