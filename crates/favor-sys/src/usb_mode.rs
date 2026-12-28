//! Moves USB devices between their Linux driver and the Windows driver host (task 58.2).
//!
//! A device in Windows mode gets no Linux driver: the kernel's `usbcore.userspace_ids` list
//! (FavorOS kernel patch) covers rules by vendor/product, and `driver_override` on each interface
//! covers rules for one serial number. Interfaces a Linux driver already holds are unbound; back in
//! Linux mode the override is cleared and the kernel probes the interfaces again.
//!
//! When the Windows driver keeps failing, [`fall_back_to_linux`] puts the device back on its
//! Linux driver until the next boot (`/run/favor-usb/fallback`), whatever the settings say.

use std::fs;
use std::path::{Path, PathBuf};

use favor_config::{Devices, DriverStyle};

use crate::usb::{list_devices, UsbDevice};

pub const SYS_USB: &str = "/sys/bus/usb/devices";
const USERSPACE_IDS: &str = "/sys/module/usbcore/parameters/userspace_ids";
const PROBE: &str = "/sys/bus/usb/drivers_probe";
const FALLBACK: &str = "/run/favor-usb/fallback";
/// No driver has this name: an interface with it as `driver_override` stays free.
const OVERRIDE: &str = "favor-windows";

/// What [`sync`] did to one device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub sys_name: String,
    pub to: DriverStyle,
}

fn key(vendor: u16, product: u16, serial: &str) -> String {
    format!("{vendor:04x}:{product:04x}:{serial}")
}

fn fallbacks() -> Vec<String> {
    fs::read_to_string(FALLBACK)
        .map(|s| s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        .unwrap_or_default()
}

fn fallen_back(fb: &[String], d: &UsbDevice) -> bool {
    fb.iter()
        .any(|k| *k == key(d.vendor_id, d.product_id, &d.serial) || *k == key(d.vendor_id, d.product_id, ""))
}

/// The mode a connected device should be in now.
pub fn wanted(devices: &Devices, d: &UsbDevice) -> DriverStyle {
    if fallen_back(&fallbacks(), d) {
        return DriverStyle::Linux;
    }
    devices.driver_for(d.vendor_id, d.product_id, &d.serial)
}

/// `vvvv:pppp` list for the kernel: Windows rules for every unit of a model, minus models with a
/// Linux rule for some serial number (those are handled per interface) and fallen-back devices.
pub fn kernel_ids(devices: &Devices, fb: &[String]) -> String {
    let mut ids: Vec<String> = devices
        .usb
        .iter()
        .filter(|r| r.driver == DriverStyle::Windows && r.serial.is_empty())
        .filter(|r| {
            !devices.usb.iter().any(|o| {
                o.vendor_id == r.vendor_id && o.product_id == r.product_id && o.driver == DriverStyle::Linux
            })
        })
        .filter(|r| {
            !fb.iter().any(|k| k.starts_with(&format!("{:04x}:{:04x}:", r.vendor_id, r.product_id)))
        })
        .map(|r| format!("{:04x}:{:04x}", r.vendor_id, r.product_id))
        .collect();
    ids.sort();
    ids.dedup();
    ids.join(",")
}

fn interfaces(sys_root: &Path, sys_name: &str) -> Vec<PathBuf> {
    let prefix = format!("{sys_name}:");
    let Ok(rd) = fs::read_dir(sys_root) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with(&prefix)))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

fn driver_of(iface: &Path) -> Option<String> {
    fs::read_link(iface.join("driver"))
        .ok()
        .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_string))
}

fn override_of(iface: &Path) -> String {
    fs::read_to_string(iface.join("driver_override"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// The device's usbfs node: open to the person's Windows drivers (Wine runs as them) in Windows
/// mode, root only otherwise.
fn device_node_access(sys_root: &Path, sys_name: &str, windows: bool) {
    use std::os::unix::fs::PermissionsExt;
    let dir = sys_root.join(sys_name);
    let num = |f: &str| fs::read_to_string(dir.join(f)).ok().and_then(|s| s.trim().parse::<u32>().ok());
    let (Some(bus), Some(dev)) = (num("busnum"), num("devnum")) else { return };
    let node = PathBuf::from(format!("/dev/bus/usb/{bus:03}/{dev:03}"));
    let mode = if windows { 0o666 } else { 0o664 };
    if fs::metadata(&node).is_ok_and(|m| m.permissions().mode() & 0o777 != mode) {
        let _ = fs::set_permissions(&node, fs::Permissions::from_mode(mode));
    }
}

/// `/dev/uhid`: Wine's hidclass.sys shows HID devices run by Windows drivers to the system through
/// it (Wine patch 0007). Open while a device is in Windows mode, root only otherwise.
fn uhid_access(any_windows: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = if any_windows { 0o666 } else { 0o600 };
    if fs::metadata(UHID).is_ok_and(|m| m.permissions().mode() & 0o777 != mode) {
        let _ = fs::set_permissions(UHID, fs::Permissions::from_mode(mode));
    }
}

const UHID: &str = "/dev/uhid";

/// Brings every connected device into its wanted mode. Returns the devices that changed.
/// `/dev/bus/usb/BBB/DDD` of a device.
fn device_node(sys_root: &Path, sys_name: &str) -> Option<PathBuf> {
    let num = |f: &str| fs::read_to_string(sys_root.join(sys_name).join(f)).ok()?.trim().parse::<u32>().ok();
    Some(PathBuf::from(format!("/dev/bus/usb/{:03}/{:03}", num("busnum")?, num("devnum")?)))
}

/// Windows driver hosts (Wine's winedevice.exe) of `procs` that have `node` open.
fn windows_hosts_holding(procs: &Path, node: &Path) -> Vec<i32> {
    let Ok(rd) = fs::read_dir(procs) else { return Vec::new() };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
        let cmd = fs::read(e.path().join("cmdline")).unwrap_or_default();
        if !String::from_utf8_lossy(&cmd).to_ascii_lowercase().contains("winedevice") {
            continue;
        }
        let holds = fs::read_dir(e.path().join("fd"))
            .map(|fds| fds.flatten().any(|fd| fs::read_link(fd.path()).is_ok_and(|t| t == node)))
            .unwrap_or(false);
        if holds {
            out.push(pid);
        }
    }
    out
}

/// A device leaves Windows mode: the driver host that has it open is stopped (Wine starts a new
/// one for the drivers that are still needed), and its claims on the interfaces go with it.
/// Without this the keyboard or mouse stays with a driver nobody listens to: dead until replugged.
fn release_from_windows_host(sys_root: &Path, sys_name: &str) {
    let Some(node) = device_node(sys_root, sys_name) else { return };
    let pids = windows_hosts_holding(Path::new("/proc"), &node);
    if pids.is_empty() {
        return;
    }
    for pid in &pids {
        // SAFETY: plain kill(2).
        unsafe { libc::kill(*pid, libc::SIGKILL) };
    }
    // The claims are dropped when the process is gone.
    for _ in 0..40 {
        if pids.iter().all(|pid| !Path::new(&format!("/proc/{pid}")).exists()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

pub fn sync(devices: &Devices) -> Vec<Change> {
    sync_in(Path::new(SYS_USB), devices)
}

fn write_userspace_ids(path: &Path, ids: &str) -> String {
    let prev = fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if prev != ids {
        // Always include a trailing newline: std::fs::write(path, "") performs zero write()
        // syscalls (and sysfs ignores O_TRUNC), so an empty write never clears usbcore.userspace_ids.
        let _ = fs::write(path, format!("{ids}\n"));
    }
    prev
}

fn sync_in(sys_root: &Path, devices: &Devices) -> Vec<Change> {
    let fb = fallbacks();
    let ids = kernel_ids(devices, &fb);
    let prev_ids = write_userspace_ids(Path::new(USERSPACE_IDS), &ids);
    let mut changes = Vec::new();
    let mut any_windows = false;
    for d in list_devices(sys_root) {
        let want = if fallen_back(&fb, &d) {
            DriverStyle::Linux
        } else {
            devices.driver_for(d.vendor_id, d.product_id, &d.serial)
        };
        let vid_pid = format!("{:04x}:{:04x}", d.vendor_id, d.product_id);
        let was_in_userspace_ids = prev_ids.split(',').any(|p| p == vid_pid);
        let mut changed = false;
        let mut released = false;
        let mut held: Option<bool> = None;
        any_windows |= want == DriverStyle::Windows;
        device_node_access(sys_root, &d.sys_name, want == DriverStyle::Windows);
        for iface in interfaces(sys_root, &d.sys_name) {
            let name = iface.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            let drv = driver_of(&iface);
            match want {
                DriverStyle::Windows => {
                    if override_of(&iface) != OVERRIDE {
                        let _ = fs::write(iface.join("driver_override"), OVERRIDE);
                    }
                    // Taken by a Linux driver before the rule existed: let go. usbfs = the host.
                    if drv.is_some_and(|d| d != "usbfs") {
                        let _ = fs::write(iface.join("driver").join("unbind"), &name);
                        changed = true;
                    }
                }
                DriverStyle::Linux => {
                    let had_override = override_of(&iface) == OVERRIDE;
                    // Held by a Windows driver host although the rule says Linux (the switch
                    // happened while the host was running): counts as coming from Windows mode.
                    let host_held = drv.as_deref() == Some("usbfs")
                        && *held.get_or_insert_with(|| {
                            sys_root == Path::new(SYS_USB)
                                && device_node(sys_root, &d.sys_name)
                                    .is_some_and(|n| !windows_hosts_holding(Path::new("/proc"), &n).is_empty())
                        });
                    let was_windows = had_override || was_in_userspace_ids || host_held;
                    if had_override {
                        let _ = fs::write(iface.join("driver_override"), "\n");
                    }
                    if drv.as_deref() == Some("usbfs") && was_windows {
                        // The Windows driver host still has the device open and would take the
                        // interface back the moment the Linux driver gets it: it goes first.
                        if !released && sys_root == Path::new(SYS_USB) {
                            release_from_windows_host(sys_root, &d.sys_name);
                            released = true;
                        }
                        if driver_of(&iface).as_deref() == Some("usbfs") {
                            let _ = fs::write(iface.join("driver").join("unbind"), &name);
                        }
                    }
                    if (was_windows || drv.is_none()) && driver_of(&iface).is_none() {
                        let _ = fs::write(PROBE, &name);
                        changed |= driver_of(&iface).is_some();
                    }
                }
            }
        }
        if changed {
            changes.push(Change { sys_name: d.sys_name.clone(), to: want });
        }
    }
    if sys_root == Path::new(SYS_USB) {
        uhid_access(any_windows);
    }
    changes
}

/// The Windows driver of `d` keeps failing: back to Linux until the next boot.
pub fn fall_back_to_linux(devices: &Devices, d: &UsbDevice) -> Vec<Change> {
    let _ = fs::create_dir_all("/run/favor-usb");
    let k = key(d.vendor_id, d.product_id, &d.serial);
    let mut fb = fallbacks();
    if !fb.contains(&k) {
        fb.push(k);
        let _ = fs::write(FALLBACK, fb.join("\n") + "\n");
    }
    sync(devices)
}

/// Clears a fallback (the person chose the Windows driver again).
pub fn clear_fallback(d: &UsbDevice) {
    let k = key(d.vendor_id, d.product_id, &d.serial);
    let fb: Vec<String> = fallbacks().into_iter().filter(|x| *x != k).collect();
    let _ = fs::write(FALLBACK, if fb.is_empty() { String::new() } else { fb.join("\n") + "\n" });
}

/// Connected USB devices currently assigned to Windows mode (excluding ones already in fallback).
pub fn active_windows_devices(devices: &Devices) -> Vec<UsbDevice> {
    let fb = fallbacks();
    list_devices(Path::new(SYS_USB))
        .into_iter()
        .filter(|d| {
            let k = key(d.vendor_id, d.product_id, &d.serial);
            !fb.contains(&k) && devices.driver_for(d.vendor_id, d.product_id, &d.serial) == DriverStyle::Windows
        })
        .collect()
}

/// Snapshot of Wine driver-host processes used by [`DriverWatchdog`] to detect crash loops (task 58.3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcSnapshot {
    pub wineserver_pid: Option<u32>,
    pub winedevice_pids: Vec<u32>,
    pub winedbg_pids: Vec<u32>,
}

impl ProcSnapshot {
    /// Reads `/proc` to collect live `wineserver`, `winedevice.exe`, and `winedbg` PIDs.
    pub fn capture() -> Self {
        let mut snap = Self::default();
        let Ok(rd) = fs::read_dir("/proc") else {
            return snap;
        };
        for entry in rd.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let dir = entry.path();
            let Ok(comm) = fs::read_to_string(dir.join("comm")) else {
                continue;
            };
            let comm = comm.trim();
            if comm == "wineserver" {
                snap.wineserver_pid = Some(pid);
                continue;
            }
            if comm == "winedbg" {
                snap.winedbg_pids.push(pid);
                continue;
            }
            if comm.starts_with("winedevice") {
                snap.winedevice_pids.push(pid);
                continue;
            }
            if let Ok(cmd) = fs::read(dir.join("cmdline")) {
                let text = String::from_utf8_lossy(&cmd);
                if text.contains("winedevice.exe") {
                    snap.winedevice_pids.push(pid);
                } else if text.contains("winedbg") {
                    snap.winedbg_pids.push(pid);
                }
            }
        }
        snap.winedevice_pids.sort_unstable();
        snap.winedbg_pids.sort_unstable();
        snap
    }
}

/// Counts Windows driver-host crashes in a rolling window and signals fallback to Linux
/// when a device's Windows driver keeps crashing (3 crashes within 60 seconds).
pub struct DriverWatchdog {
    last: ProcSnapshot,
    crashes: Vec<std::time::Instant>,
}

impl Default for DriverWatchdog {
    fn default() -> Self {
        Self::new()
    }
}

impl DriverWatchdog {
    pub const WINDOW_SECS: u64 = 60;
    pub const MAX_CRASHES: usize = 3;

    pub fn new() -> Self {
        Self {
            last: ProcSnapshot::default(),
            crashes: Vec::new(),
        }
    }

    /// Processes a new snapshot. Returns `true` when the crash threshold is reached
    /// and Windows-mode USB devices should be reverted to their Linux drivers.
    pub fn observe(
        &mut self,
        snap: &ProcSnapshot,
        now: std::time::Instant,
        has_windows_devices: bool,
    ) -> bool {
        if !has_windows_devices {
            self.last = snap.clone();
            self.crashes.clear();
            return false;
        }

        let mut crashed = false;
        // 1. A new winedbg instance appeared (unhandled fault in Wine / winedevice).
        if snap.winedbg_pids.iter().any(|p| !self.last.winedbg_pids.contains(p)) {
            crashed = true;
        }
        // 2. A winedevice.exe process exited unexpectedly while the same wineserver stayed up.
        if !crashed
            && snap.wineserver_pid.is_some()
            && snap.wineserver_pid == self.last.wineserver_pid
            && self.last.winedevice_pids.iter().any(|p| !snap.winedevice_pids.contains(p))
        {
            crashed = true;
        }

        self.last = snap.clone();

        if !crashed {
            return false;
        }

        let window = std::time::Duration::from_secs(Self::WINDOW_SECS);
        self.crashes.retain(|t| now.saturating_duration_since(*t) <= window);
        self.crashes.push(now);
        if self.crashes.len() >= Self::MAX_CRASHES {
            self.crashes.clear();
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_windows_host_with_the_device_open_is_found() {
        let t = tempfile::tempdir().unwrap();
        let node = t.path().join("node");
        fs::write(&node, "").unwrap();
        let other = t.path().join("other");
        fs::write(&other, "").unwrap();
        let mk = |pid: &str, cmd: &str, target: &Path| {
            let d = t.path().join("proc").join(pid);
            fs::create_dir_all(d.join("fd")).unwrap();
            fs::write(d.join("cmdline"), cmd).unwrap();
            std::os::unix::fs::symlink(target, d.join("fd/5")).unwrap();
        };
        mk("10", "C:\\windows\\system32\\winedevice.exe\0", &node);
        mk("11", "C:\\windows\\system32\\winedevice.exe\0", &other);
        mk("12", "/usr/bin/lsusb\0", &node);
        assert_eq!(windows_hosts_holding(&t.path().join("proc"), &node), vec![10]);
    }

    #[test]
    fn kernel_ids_skip_models_with_a_linux_unit_and_fallbacks() {
        let mut d = Devices::default();
        d.set_driver(0x1532, 0x0084, "", DriverStyle::Windows);
        d.set_driver(0x046d, 0xc52b, "", DriverStyle::Windows);
        d.set_driver(0x046d, 0xc52b, "SN1", DriverStyle::Linux);
        d.set_driver(0x0483, 0x5740, "", DriverStyle::Windows);
        d.set_driver(0x2341, 0x0043, "X", DriverStyle::Windows);
        let fb = vec!["0483:5740:".to_string()];
        assert_eq!(kernel_ids(&d, &fb), "1532:0084");
    }

    #[test]
    fn watchdog_ignores_wineserver_restart_and_triggers_on_repeated_crashes() {
        use std::time::{Duration, Instant};

        let mut wd = DriverWatchdog::new();
        let t0 = Instant::now();
        let healthy = ProcSnapshot {
            wineserver_pid: Some(100),
            winedevice_pids: vec![101, 102],
            winedbg_pids: vec![],
        };
        assert!(!wd.observe(&healthy, t0, true));

        // Normal wineserver shutdown/restart must NOT count as a driver crash.
        let restarted = ProcSnapshot {
            wineserver_pid: Some(200),
            winedevice_pids: vec![201],
            winedbg_pids: vec![],
        };
        assert!(!wd.observe(&restarted, t0 + Duration::from_secs(1), true));

        // Crash 1: winedevice 201 vanishes while wineserver 200 stays alive.
        let c1 = ProcSnapshot {
            wineserver_pid: Some(200),
            winedevice_pids: vec![202],
            winedbg_pids: vec![],
        };
        assert!(!wd.observe(&c1, t0 + Duration::from_secs(2), true));

        // Crash 2: winedbg spawns.
        let c2 = ProcSnapshot {
            wineserver_pid: Some(200),
            winedevice_pids: vec![202],
            winedbg_pids: vec![250],
        };
        assert!(!wd.observe(&c2, t0 + Duration::from_secs(5), true));

        // Crash 3 within 60s -> triggers fallback to Linux!
        let c3 = ProcSnapshot {
            wineserver_pid: Some(200),
            winedevice_pids: vec![203],
            winedbg_pids: vec![],
        };
        assert!(wd.observe(&c3, t0 + Duration::from_secs(10), true));

        // Counter resets after fallback trigger.
        assert!(!wd.observe(&c3, t0 + Duration::from_secs(11), true));
    }

    #[test]
    fn clearing_userspace_ids_writes_nonempty_newline_for_sysfs() {
        let dir = std::env::temp_dir().join(format!("favor-usb-mode-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let p = dir.join("userspace_ids");
        fs::write(&p, "09da:33fb\n").unwrap();

        let prev = write_userspace_ids(&p, "");
        assert_eq!(prev, "09da:33fb");
        // Must be "\n" (1 byte), never "" (0 bytes), so Linux kernfs invokes param_attr_store.
        assert_eq!(fs::read_to_string(&p).unwrap(), "\n");

        let _ = fs::remove_dir_all(&dir);
    }
}
