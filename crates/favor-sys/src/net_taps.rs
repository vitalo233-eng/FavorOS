//! tap interfaces for network adapters run by Windows drivers (task 58.6). `favor-win
//! device-bridge` (user) asks for one with a file `/run/favor-net/fwinN` (first line: the MAC
//! address, may be empty at first); favor-init (root) creates the tap persistent and owned by
//! that user, sets its MAC, brings it up, and deletes taps whose request is gone. The bridge
//! then attaches to it with TUNSETIFF like any owner may.

use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

pub const REQUESTS: &str = "/run/favor-net";

const TUNSETIFF: libc::c_ulong = 0x4004_54ca;
const TUNSETPERSIST: libc::c_ulong = 0x4004_54cb;
const TUNSETOWNER: libc::c_ulong = 0x4004_54cc;
const IFF_TAP: libc::c_short = 0x0002;
const IFF_NO_PI: libc::c_short = 0x1000;

#[repr(C)]
struct IfReq {
    name: [u8; 16],
    data: [u8; 24],
}

fn ifreq(name: &str) -> IfReq {
    let mut r = IfReq { name: [0; 16], data: [0; 24] };
    r.name[..name.len().min(15)].copy_from_slice(&name.as_bytes()[..name.len().min(15)]);
    r
}

pub fn valid_name(name: &str) -> bool {
    name.strip_prefix("fwin").is_some_and(|n| !n.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// "aa:bb:cc:dd:ee:ff" → bytes.
pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let parts: Vec<u8> = s.trim().split(':').filter_map(|p| u8::from_str_radix(p, 16).ok()).collect();
    <[u8; 6]>::try_from(parts.as_slice()).ok().filter(|m| m.iter().any(|b| *b != 0))
}

fn exists(name: &str) -> bool {
    Path::new("/sys/class/net").join(name).exists()
}

fn create(name: &str, uid: u32) -> bool {
    let Ok(tun) = fs::OpenOptions::new().read(true).write(true).open("/dev/net/tun") else { return false };
    let mut r = ifreq(name);
    r.data[..2].copy_from_slice(&(IFF_TAP | IFF_NO_PI).to_ne_bytes());
    // SAFETY: tun ioctls with a valid ifreq / integer argument.
    unsafe {
        libc::ioctl(tun.as_raw_fd(), TUNSETIFF as _, &mut r) == 0
            && libc::ioctl(tun.as_raw_fd(), TUNSETOWNER as _, uid as libc::c_ulong) == 0
            && libc::ioctl(tun.as_raw_fd(), TUNSETPERSIST as _, 1 as libc::c_ulong) == 0
    }
}

fn delete(name: &str) {
    let Ok(tun) = fs::OpenOptions::new().read(true).write(true).open("/dev/net/tun") else { return };
    let mut r = ifreq(name);
    r.data[..2].copy_from_slice(&(IFF_TAP | IFF_NO_PI).to_ne_bytes());
    // SAFETY: as in `create`.
    unsafe {
        if libc::ioctl(tun.as_raw_fd(), TUNSETIFF as _, &mut r) == 0 {
            libc::ioctl(tun.as_raw_fd(), TUNSETPERSIST as _, 0 as libc::c_ulong);
        }
    }
}

/// Sets the MAC (link down meanwhile) and brings the link up. True when the MAC was changed.
fn configure(name: &str, mac: Option<[u8; 6]>) -> bool {
    let mut changed = false;
    // SAFETY: a datagram socket for interface ioctls, closed on return.
    let sock = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if sock < 0 {
        return false;
    }
    let mut r = ifreq(name);
    // SAFETY: interface ioctls on our socket with a valid ifreq.
    unsafe {
        if libc::ioctl(sock, libc::SIOCGIFFLAGS as _, &mut r) == 0 {
            let flags = libc::c_short::from_ne_bytes([r.data[0], r.data[1]]);
            if let Some(mac) = mac {
                let mut cur = ifreq(name);
                let have = libc::ioctl(sock, libc::SIOCGIFHWADDR as _, &mut cur) == 0 && cur.data[2..8] == mac;
                if !have {
                    let mut down = ifreq(name);
                    down.data[..2].copy_from_slice(&(flags & !(libc::IFF_UP as libc::c_short)).to_ne_bytes());
                    libc::ioctl(sock, libc::SIOCSIFFLAGS as _, &mut down);
                    let mut hw = ifreq(name);
                    hw.data[..2].copy_from_slice(&(libc::ARPHRD_ETHER as u16).to_ne_bytes());
                    hw.data[2..8].copy_from_slice(&mac);
                    changed = libc::ioctl(sock, libc::SIOCSIFHWADDR as _, &mut hw) == 0;
                }
            }
            let mut up = ifreq(name);
            up.data[..2].copy_from_slice(&(flags | libc::IFF_UP as libc::c_short).to_ne_bytes());
            libc::ioctl(sock, libc::SIOCSIFFLAGS as _, &mut up);
        }
        libc::close(sock);
    }
    changed
}

/// Returns the interfaces that just got their adapter's MAC: ready for DHCP.
pub fn sync() -> Vec<String> {
    let mut ready = Vec::new();
    let mut wanted = Vec::new();
    for e in fs::read_dir(REQUESTS).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let (Ok(meta), Ok(text)) = (e.metadata(), fs::read_to_string(e.path())) else { continue };
        if !valid_name(&name) || meta.uid() == 0 {
            continue;
        }
        if !exists(&name) && !create(&name, meta.uid()) {
            continue;
        }
        if configure(&name, text.lines().next().and_then(parse_mac)) {
            ready.push(name.clone());
        }
        wanted.push(name);
    }
    for e in fs::read_dir("/sys/class/net").into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if valid_name(&name) && !wanted.contains(&name) {
            delete(&name);
        }
    }
    ready
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_macs() {
        assert!(valid_name("fwin0"));
        assert!(valid_name("fwin12"));
        assert!(!valid_name("fwin"));
        assert!(!valid_name("eth0"));
        assert!(!valid_name("fwin1x"));
        assert_eq!(parse_mac("00:e0:4c:68:01:02"), Some([0, 0xe0, 0x4c, 0x68, 1, 2]));
        assert_eq!(parse_mac("00:00:00:00:00:00"), None);
        assert_eq!(parse_mac(""), None);
    }
}
