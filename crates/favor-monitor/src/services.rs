//! «Services»: the daemons FavorOS runs for the system and the session. FavorOS has no service
//! manager — favor-init starts them — so state comes from the process list.

use crate::procs::Proc;

pub struct ServiceDef {
    /// Process name (comm / executable).
    pub name: &'static str,
    /// Session daemons can be restarted from here: favor-init respawns the audio stack; the
    /// others are started again by the task manager if they did not come back.
    pub restart: Restart,
    /// System-wide (true) or per-session.
    pub system: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    No,
    /// Supervisor brings it back after SIGTERM.
    Respawned,
    /// Start it again ourselves.
    Spawn,
}

pub const SERVICES: &[ServiceDef] = &[
    ServiceDef { name: "favor-comp", restart: Restart::No, system: false },
    ServiceDef { name: "favor-portal", restart: Restart::Spawn, system: false },
    ServiceDef { name: "favor-notifyd", restart: Restart::Spawn, system: false },
    ServiceDef { name: "pipewire", restart: Restart::Respawned, system: false },
    ServiceDef { name: "wireplumber", restart: Restart::Respawned, system: false },
    ServiceDef { name: "pipewire-pulse", restart: Restart::Respawned, system: false },
    ServiceDef { name: "xdg-desktop-portal", restart: Restart::Spawn, system: false },
    ServiceDef { name: "dbus-daemon", restart: Restart::No, system: true },
    ServiceDef { name: "seatd", restart: Restart::No, system: true },
    ServiceDef { name: "udevd", restart: Restart::No, system: true },
    ServiceDef { name: "wpa_supplicant", restart: Restart::No, system: true },
    ServiceDef { name: "bluetoothd", restart: Restart::No, system: true },
    ServiceDef { name: "favor-volumed", restart: Restart::No, system: true },
    ServiceDef { name: "dropbear", restart: Restart::No, system: true },
    ServiceDef { name: "xrdp", restart: Restart::No, system: true },
    ServiceDef { name: "Xwayland", restart: Restart::No, system: false },
];

#[derive(Debug, Clone, PartialEq)]
pub struct ServiceState {
    pub name: &'static str,
    pub pids: Vec<u32>,
    pub mem: u64,
    pub cpu: f32,
    pub restart: Restart,
    pub system: bool,
}

fn matches(def: &str, p: &Proc) -> bool {
    p.name == def || (def == "udevd" && p.name == "systemd-udevd")
}

/// Services FavorOS knows about; stopped optional daemons that are not installed are left out
/// (`installed` says whether the binary exists).
pub fn states(procs: &[Proc], installed: impl Fn(&str) -> bool) -> Vec<ServiceState> {
    SERVICES
        .iter()
        .filter_map(|d| {
            let ps: Vec<&Proc> = procs.iter().filter(|p| matches(d.name, p)).collect();
            if ps.is_empty() && !installed(d.name) {
                return None;
            }
            Some(ServiceState {
                name: d.name,
                pids: ps.iter().map(|p| p.pid).collect(),
                mem: ps.iter().map(|p| p.mem).sum(),
                cpu: ps.iter().map(|p| p.cpu).sum(),
                restart: d.restart,
                system: d.system,
            })
        })
        .collect()
}

pub fn installed(name: &str) -> bool {
    ["/usr/bin", "/usr/sbin", "/usr/libexec", "/usr/lib/bluetooth", "/sbin", "/bin"].iter().any(|d| std::path::Path::new(d).join(name).exists())
}

/// Starts a session daemon detached (its own session, no stdin).
pub fn spawn(name: &str) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(name);
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_and_missing() {
        let procs = vec![
            Proc { pid: 10, name: "pipewire".into(), mem: 5, cpu: 1.0, ..Default::default() },
            Proc { pid: 11, name: "pipewire".into(), mem: 7, ..Default::default() },
            Proc { pid: 12, name: "systemd-udevd".into(), ..Default::default() },
        ];
        let s = states(&procs, |n| n == "bluetoothd");
        let pw = s.iter().find(|x| x.name == "pipewire").unwrap();
        assert_eq!((pw.pids.clone(), pw.mem), (vec![10, 11], 12));
        assert_eq!(pw.restart, Restart::Respawned);
        assert!(s.iter().any(|x| x.name == "udevd" && x.pids == vec![12]));
        let bt = s.iter().find(|x| x.name == "bluetoothd").unwrap();
        assert!(bt.pids.is_empty(), "installed but stopped");
        assert!(!s.iter().any(|x| x.name == "xrdp"), "not installed, not running");
    }
}
