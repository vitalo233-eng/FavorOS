//! The USB cable is a network of two: this device and a PC. The PC asks for an address the usual
//! way (DHCP), so its browser opens the page of the recovery without any settings.

use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::time::Duration;

pub const ADDRESS: &str = "10.77.0.1";
const PC: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 2);
/// The first stage gives this address to its end of the cable (favor-init, trial_usb.rs).
const MAC: &str = "02:fa:70:05:00:01";

fn card() -> Option<String> {
    fs::read_dir("/sys/class/net").ok()?.flatten().find(|e| fs::read_to_string(e.path().join("address")).is_ok_and(|a| a.trim() == MAC)).map(|e| e.file_name().to_string_lossy().into_owned())
}

/// For the whole life of the recovery.
pub fn serve() {
    loop {
        if let Some(card) = card() {
            let up = Command::new("busybox").args(["ifconfig", &card, ADDRESS, "netmask", "255.255.255.0", "up"]).stderr(Stdio::null()).status();
            if up.is_ok_and(|s| s.success()) {
                if let Err(e) = answer(&card) {
                    eprintln!("favor-rescue: cable: {e}");
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn answer(card: &str) -> std::io::Result<()> {
    let s = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 67))?;
    s.set_broadcast(true)?;
    // Only on the cable: a second server on somebody's Wi-Fi would break it.
    // SAFETY: the name is a valid buffer of the given length.
    if unsafe { libc::setsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_BINDTODEVICE, card.as_ptr().cast(), card.len() as _) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut buf = [0u8; 1500];
    loop {
        let (n, _) = s.recv_from(&mut buf)?;
        if let Some(out) = reply(&buf[..n]) {
            let _ = s.send_to(&out, SocketAddrV4::new(Ipv4Addr::BROADCAST, 68));
        }
    }
}

const COOKIE: [u8; 4] = [99, 130, 83, 99];

/// An offer for "discover", an acknowledgement for "request". No router and no name server: the
/// PC keeps its own way to the Internet.
fn reply(q: &[u8]) -> Option<Vec<u8>> {
    if q.len() < 244 || q[0] != 1 || q[236..240] != COOKIE {
        return None;
    }
    let mut kind = 0;
    let mut wanted = None;
    let mut rest = &q[240..];
    while let [code, tail @ ..] = rest {
        match (*code, tail) {
            (255, _) => break,
            (0, _) => rest = tail,
            (_, [len, tail @ ..]) if tail.len() >= usize::from(*len) => {
                let (value, next) = tail.split_at(usize::from(*len));
                match (*code, value) {
                    (53, [k]) => kind = *k,
                    (50, [a, b, c, d]) => wanted = Some(Ipv4Addr::new(*a, *b, *c, *d)),
                    _ => {}
                }
                rest = next;
            }
            _ => return None,
        }
    }
    let said = match kind {
        1 => 2,
        3 if wanted.is_none_or(|w| w == PC) => 5,
        3 => 6,
        _ => return None,
    };
    let own: Ipv4Addr = ADDRESS.parse().ok()?;
    let mut out = vec![0u8; 240];
    out[..4].copy_from_slice(&[2, 1, 6, 0]);
    out[4..8].copy_from_slice(&q[4..8]);
    out[10..12].copy_from_slice(&q[10..12]);
    if said != 6 {
        out[16..20].copy_from_slice(&PC.octets());
    }
    out[20..24].copy_from_slice(&own.octets());
    out[28..44].copy_from_slice(&q[28..44]);
    out[236..240].copy_from_slice(&COOKIE);
    out.extend([53, 1, said, 54, 4]);
    out.extend(own.octets());
    if said != 6 {
        out.extend([51, 4]);
        out.extend(3600u32.to_be_bytes());
        out.extend([1, 4, 255, 255, 255, 0]);
    }
    out.push(255);
    out.resize(out.len().max(300), 0);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(options: &[u8]) -> Vec<u8> {
        let mut q = vec![0u8; 240];
        q[..4].copy_from_slice(&[1, 1, 6, 0]);
        q[4..8].copy_from_slice(&[1, 2, 3, 4]);
        q[236..240].copy_from_slice(&COOKIE);
        q.extend(options);
        q
    }

    #[test]
    fn a_pc_gets_its_address() {
        let offer = reply(&ask(&[53, 1, 1, 255])).unwrap();
        assert_eq!((&offer[4..8], &offer[16..20], offer[242]), (&[1, 2, 3, 4][..], &PC.octets()[..], 2));
        let yes = reply(&ask(&[12, 2, b'p', b'c', 53, 1, 3, 50, 4, 10, 77, 0, 2, 255])).unwrap();
        assert_eq!(yes[242], 5);
        let no = reply(&ask(&[53, 1, 3, 50, 4, 192, 168, 1, 5, 255])).unwrap();
        assert_eq!((no[242], &no[16..20]), (6, &[0u8; 4][..]));
    }

    #[test]
    fn a_broken_question_is_not_answered() {
        for q in [vec![], vec![1; 100], ask(&[53, 9, 1]), ask(&[53]), ask(&[255]), ask(&[53, 1, 8, 255])] {
            assert!(reply(&q).is_none());
        }
    }

    /// With a real client: `unshare -Urn`, a veth pair fr0 (10.77.0.1/24) and fr1, `dhcpcd -T fr1`.
    #[test]
    #[ignore]
    fn serves_on_fr0() {
        answer("fr0").unwrap();
    }
}
