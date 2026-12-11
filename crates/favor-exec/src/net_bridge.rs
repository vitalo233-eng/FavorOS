//! Network adapters run by Windows drivers as Linux interfaces `fwinN` (task 58.6):
//! `favor-netbridge.exe` (Wine, over ndisuio.sys) passes Ethernet frames over framed stdio;
//! this side asks favor-init for a tap (`/run/favor-net/fwinN`: MAC, then the adapter's device
//! name) and moves frames between the two.

use std::fs;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::serial_bridge::{data_frames, take_frames};

pub const HELPER: &str = "/usr/lib/favoros/favor-netbridge.exe";
pub const REQUESTS: &str = "/run/favor-net";

const TUNSETIFF: libc::c_ulong = 0x4004_54ca;

pub struct NetBridge {
    child: Child,
    request: PathBuf,
}

impl NetBridge {
    pub fn alive(&mut self) -> bool {
        let alive = matches!(self.child.try_wait(), Ok(None));
        if !alive {
            let _ = fs::remove_file(&self.request);
        }
        alive
    }
}

pub fn mac_text(mac: &[u8]) -> String {
    mac.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

fn wine(runtime: &Path, prefix: &Path) -> Command {
    let mut c = Command::new(runtime);
    c.env("WINEPREFIX", prefix).env("WINEARCH", "win64").env("WINEDEBUG", "-all").env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    c
}

/// Adapters of Windows drivers: device names (`\DEVICE\{GUID}`).
pub fn adapters(runtime: &Path, prefix: &Path) -> Vec<String> {
    if !Path::new(HELPER).exists() {
        return Vec::new();
    }
    let Ok(out) = wine(runtime, prefix).arg(HELPER).arg("list").stdin(Stdio::null()).stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split('\t').next().map(|d| d.trim().to_string()))
        .filter(|d| !d.is_empty())
        .collect()
}

/// The interface name for an adapter: the one already asked for it, or the first free fwinN.
fn interface_for(device: &str) -> String {
    let mut used = Vec::new();
    for e in fs::read_dir(REQUESTS).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if fs::read_to_string(e.path()).is_ok_and(|t| t.lines().nth(1) == Some(device)) {
            return name;
        }
        used.push(name);
    }
    (0..100).map(|n| format!("fwin{n}")).find(|n| !used.contains(n)).unwrap_or_else(|| "fwin99".into())
}

fn open_tap(name: &str) -> Option<fs::File> {
    let tun = fs::OpenOptions::new().read(true).write(true).open("/dev/net/tun").ok()?;
    let mut req = [0u8; 40];
    req[..name.len().min(15)].copy_from_slice(&name.as_bytes()[..name.len().min(15)]);
    req[16..18].copy_from_slice(&(0x0002i16 | 0x1000).to_ne_bytes()); // IFF_TAP | IFF_NO_PI
    // SAFETY: TUNSETIFF with a valid ifreq-sized buffer.
    (unsafe { libc::ioctl(tun.as_raw_fd(), TUNSETIFF as _, req.as_mut_ptr()) } == 0).then_some(tun)
}

pub fn start(runtime: &Path, prefix: &Path, device: &str) -> Option<NetBridge> {
    let _ = fs::create_dir_all(REQUESTS);
    let name = interface_for(device);
    let request = Path::new(REQUESTS).join(&name);
    fs::write(&request, format!("\n{device}\n")).ok()?;
    // favor-init creates the tap within a second or two.
    let tap = (0..50).find_map(|_| open_tap(&name).or_else(|| {
        thread::sleep(Duration::from_millis(200));
        None
    }));
    let Some(tap) = tap else {
        let _ = fs::remove_file(&request);
        return None;
    };
    let mut child = wine(runtime, prefix)
        .args([HELPER, "bridge", device])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdin = Arc::new(Mutex::new(child.stdin.take()?));
    let mut stdout = child.stdout.take()?;
    let mut tap_r = tap.try_clone().ok()?;
    let mut tap_w = tap;

    // Linux -> adapter: one read is one Ethernet frame.
    thread::spawn(move || {
        let mut buf = vec![0u8; 65536];
        while let Ok(n) = tap_r.read(&mut buf) {
            if n == 0 || stdin.lock().map(|mut s| s.write_all(&data_frames(&buf[..n]))).is_err() {
                break;
            }
        }
    });
    // Adapter -> Linux.
    let req = request.clone();
    let dev = device.to_string();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = vec![0u8; 65536];
        while let Ok(n) = stdout.read(&mut chunk) {
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            for (kind, payload) in take_frames(&mut buf) {
                match kind {
                    0 => {
                        let _ = tap_w.write_all(&payload);
                    }
                    2 => eprintln!("favor-win device-bridge: {dev}: {}", String::from_utf8_lossy(&payload)),
                    3 if payload.len() == 6 => {
                        let _ = fs::write(&req, format!("{}\n{dev}\n", mac_text(&payload)));
                    }
                    _ => {}
                }
            }
        }
    });
    Some(NetBridge { child, request })
}

#[cfg(test)]
mod tests {
    #[test]
    fn mac_text() {
        assert_eq!(super::mac_text(&[0, 0xe0, 0x4c, 0x68, 1, 2]), "00:e0:4c:68:01:02");
    }
}
