//! Addresses for guests: a small DHCP server for one interface. It gives the address, this
//! computer as the way out and as the names server, and remembers how each device calls itself.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::net::Subnet;

pub type Mac = [u8; 6];

const LEASE: Duration = Duration::from_secs(3600);
/// An offer is held this long for the device to take it.
const OFFER: Duration = Duration::from_secs(30);
/// So long a device that left finds its name and address again.
const REMEMBERED: Duration = Duration::from_secs(24 * 3600);
/// Phones come with a new hardware address every time. More than twice the addresses there are, so
/// the oldest one is never in use.
const MOST: usize = 512;
const COOKIE: [u8; 4] = [99, 130, 83, 99];

const DISCOVER: u8 = 1;
const OFFERED: u8 = 2;
const REQUEST: u8 = 3;
const DECLINE: u8 = 4;
const ACK: u8 = 5;
const NAK: u8 = 6;
const RELEASE: u8 = 7;
const INFORM: u8 = 8;

#[derive(Debug, Clone)]
struct Lease {
    host: u8,
    name: String,
    until: Instant,
}

#[derive(Debug)]
pub struct Leases {
    net: Subnet,
    of: HashMap<Mac, Lease>,
    /// Somebody else has these.
    declined: HashMap<u8, Instant>,
}

struct Asked {
    kind: u8,
    mac: Mac,
    wants: Option<Ipv4Addr>,
    server: Option<Ipv4Addr>,
    name: String,
}

/// Name a device gave itself, fit to be shown.
fn clean_name(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    s.chars().filter(|c| !c.is_control() && *c != char::REPLACEMENT_CHARACTER).take(63).collect::<String>().trim().to_string()
}

fn read(p: &[u8]) -> Option<Asked> {
    // A request of an Ethernet-like device.
    if p.len() < 241 || p[0] != 1 || p[1] != 1 || p[2] != 6 || p[236..240] != COOKIE {
        return None;
    }
    let mac: Mac = p[28..34].try_into().ok()?;
    if mac[0] & 1 == 1 || mac == [0; 6] {
        return None;
    }
    let address = |v: &[u8]| <[u8; 4]>::try_from(v).ok().map(Ipv4Addr::from);
    let mut a = Asked { kind: 0, mac, wants: address(&p[12..16]).filter(|a| !a.is_unspecified()), server: None, name: String::new() };
    let mut at = 240;
    while at < p.len() && p[at] != 255 {
        if p[at] == 0 {
            at += 1;
            continue;
        }
        let len = usize::from(*p.get(at + 1)?);
        let v = p.get(at + 2..at + 2 + len)?;
        match p[at] {
            53 => a.kind = *v.first()?,
            50 => a.wants = address(v).or(a.wants),
            54 => a.server = address(v),
            12 => a.name = clean_name(v),
            _ => {}
        }
        at += 2 + len;
    }
    (a.kind != 0).then_some(a)
}

impl Leases {
    pub fn new(net: Subnet) -> Self {
        Self { net, of: HashMap::new(), declined: HashMap::new() }
    }

    fn is_free(&self, host: u8, mac: &Mac, now: Instant) -> bool {
        (2..=254).contains(&host)
            && !self.declined.get(&host).is_some_and(|t| *t > now)
            && !self.of.iter().any(|(m, l)| m != mac && l.host == host && l.until > now)
    }

    /// The address of a device: the one it has, the one it wants, or one that comes from its
    /// hardware address, so that it gets the same one next time.
    fn pick(&self, a: &Asked, now: Instant) -> Option<u8> {
        if let Some(l) = self.of.get(&a.mac).filter(|l| self.is_free(l.host, &a.mac, now)) {
            return Some(l.host);
        }
        let wants = a.wants.filter(|w| self.net.holds(*w)).map(|w| w.octets()[3]);
        let sum = a.mac.iter().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(*b)));
        let own = (0..253u32).map(|i| (2 + (sum + i) % 253) as u8);
        wants.into_iter().chain(own).find(|h| self.is_free(*h, &a.mac, now))
    }

    fn hold(&mut self, a: &Asked, host: u8, now: Instant, time: Duration) {
        let until = now + time;
        let old = self.of.remove(&a.mac).map(|l| l.name).unwrap_or_default();
        let name = if a.name.is_empty() { old } else { a.name.clone() };
        self.of.retain(|_, l| l.until + REMEMBERED > now);
        while self.of.len() >= MOST {
            let Some(oldest) = self.of.iter().min_by_key(|(_, l)| l.until).map(|(m, _)| *m) else { break };
            self.of.remove(&oldest);
        }
        self.of.insert(a.mac, Lease { host, name, until });
    }

    /// The answer to one packet and where it goes; `None`: nothing to say.
    pub fn answer(&mut self, p: &[u8], now: Instant) -> Option<(Vec<u8>, Ipv4Addr)> {
        let a = read(p)?;
        let own = self.net.own();
        let for_us = a.server.is_none_or(|s| s == own);
        match a.kind {
            DISCOVER => {
                let host = self.pick(&a, now)?;
                if !self.of.get(&a.mac).is_some_and(|l| l.host == host && l.until > now + OFFER) {
                    self.hold(&a, host, now, OFFER);
                }
                Some(self.reply(p, OFFERED, Some(host)))
            }
            REQUEST if !for_us => {
                // It took the offer of somebody else.
                self.of.remove(&a.mac);
                None
            }
            REQUEST => {
                let host = a.wants.filter(|w| self.net.holds(*w)).map(|w| w.octets()[3]).filter(|h| self.is_free(*h, &a.mac, now));
                match host {
                    Some(h) => {
                        self.hold(&a, h, now, LEASE);
                        Some(self.reply(p, ACK, Some(h)))
                    }
                    None => Some(self.reply(p, NAK, None)),
                }
            }
            DECLINE if for_us => {
                if let Some(l) = self.of.remove(&a.mac) {
                    self.declined.insert(l.host, now + LEASE);
                }
                None
            }
            RELEASE if for_us => {
                if let Some(l) = self.of.get_mut(&a.mac) {
                    l.until = now;
                }
                None
            }
            INFORM => Some(self.reply(p, ACK, None)),
            _ => None,
        }
    }

    fn reply(&self, p: &[u8], kind: u8, host: Option<u8>) -> (Vec<u8>, Ipv4Addr) {
        let own = self.net.own();
        let mut r = vec![0u8; 236];
        r[0] = 2;
        r[1..3].copy_from_slice(&[1, 6]);
        r[4..8].copy_from_slice(&p[4..8]);
        r[10..12].copy_from_slice(&p[10..12]);
        if kind == ACK {
            r[12..16].copy_from_slice(&p[12..16]);
        }
        if let Some(h) = host {
            r[16..20].copy_from_slice(&self.net.host(h).octets());
        }
        r[28..44].copy_from_slice(&p[28..44]);
        r.extend(COOKIE);
        let mut option = |code: u8, v: &[u8]| {
            r.push(code);
            r.push(v.len() as u8);
            r.extend(v);
        };
        option(53, &[kind]);
        option(54, &own.octets());
        if kind != NAK {
            if host.is_some() {
                option(51, &(LEASE.as_secs() as u32).to_be_bytes());
            }
            option(1, &[255, 255, 255, 0]);
            option(3, &own.octets());
            option(6, &own.octets());
            option(28, &self.net.host(255).octets());
        }
        r.push(255);
        r.resize(r.len().max(300), 0);
        // A device that has an address is spoken to; one that has none listens to everybody.
        let has = Ipv4Addr::new(p[12], p[13], p[14], p[15]);
        let to = if kind != NAK && self.net.holds(has) { has } else { Ipv4Addr::BROADCAST };
        (r, to)
    }

    /// Address and name of a device.
    pub fn who(&self, mac: &Mac) -> Option<(Ipv4Addr, &str)> {
        self.of.get(mac).map(|l| (self.net.host(l.host), l.name.as_str()))
    }
}

/// A UDP socket that hears only one interface.
fn bind_to(iface: &str, port: u16) -> io::Result<UdpSocket> {
    // SAFETY: plain libc calls on a descriptor owned here, with sizes of the values passed.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let on: libc::c_int = 1;
        for opt in [libc::SO_REUSEADDR, libc::SO_BROADCAST] {
            let n = std::mem::size_of_val(&on) as libc::socklen_t;
            if libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, opt, std::ptr::addr_of!(on).cast(), n) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        let n = iface.len() as libc::socklen_t;
        if libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_BINDTODEVICE, iface.as_ptr().cast(), n) != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut a: libc::sockaddr_in = std::mem::zeroed();
        a.sin_family = libc::AF_INET as libc::sa_family_t;
        a.sin_port = port.to_be();
        if libc::bind(fd.as_raw_fd(), std::ptr::addr_of!(a).cast(), std::mem::size_of_val(&a) as libc::socklen_t) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(UdpSocket::from(fd))
    }
}

/// Answers devices until `stop`.
pub fn serve(iface: &str, leases: Arc<Mutex<Leases>>, stop: Arc<std::sync::atomic::AtomicBool>) -> io::Result<std::thread::JoinHandle<()>> {
    let s = bind_to(iface, 67)?;
    s.set_read_timeout(Some(Duration::from_millis(500)))?;
    std::thread::Builder::new().name("hotspot-dhcp".into()).spawn(move || {
        let mut buf = [0u8; 1500];
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            let n = match s.recv_from(&mut buf) {
                Ok((n, _)) => n,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => continue,
                // The interface is gone.
                Err(_) => {
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };
            let answer = leases.lock().unwrap_or_else(|e| e.into_inner()).answer(&buf[..n], Instant::now());
            if let Some((packet, to)) = answer {
                let _ = s.send_to(&packet, SocketAddrV4::new(to, 68));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(kind: u8, mac: u8, has: [u8; 4], options: &[(u8, &[u8])]) -> Vec<u8> {
        let mut p = vec![0u8; 236];
        p[..3].copy_from_slice(&[1, 1, 6]);
        p[4..8].copy_from_slice(&[9, 8, 7, 6]);
        p[12..16].copy_from_slice(&has);
        p[28..34].copy_from_slice(&[2, 0, 0, 0, 0, mac]);
        p.extend(COOKIE);
        p.extend([53, 1, kind]);
        for (c, v) in options {
            p.push(*c);
            p.push(v.len() as u8);
            p.extend(*v);
        }
        p.push(255);
        p
    }

    fn option(p: &[u8], code: u8) -> Option<Vec<u8>> {
        let mut at = 240;
        while p[at] != 255 {
            let len = usize::from(p[at + 1]);
            if p[at] == code {
                return Some(p[at + 2..at + 2 + len].to_vec());
            }
            at += 2 + len;
        }
        None
    }

    const NET: Subnet = Subnet([10, 42, 77]);

    #[test]
    fn a_phone_gets_an_address_and_keeps_it() {
        let (mut l, now) = (Leases::new(NET), Instant::now());
        let (offer, to) = l.answer(&packet(DISCOVER, 1, [0; 4], &[(12, b"Pixel 9")]), now).unwrap();
        assert_eq!(to, Ipv4Addr::BROADCAST);
        assert_eq!(option(&offer, 53), Some(vec![OFFERED]));
        assert_eq!(offer[4..8], [9, 8, 7, 6]);
        let given: [u8; 4] = offer[16..20].try_into().unwrap();
        assert!(NET.holds(given.into()) && given[3] >= 2);
        let (ack, _) = l.answer(&packet(REQUEST, 1, [0; 4], &[(50, &given), (54, &[10, 42, 77, 1])]), now).unwrap();
        assert_eq!((option(&ack, 53), &ack[16..20]), (Some(vec![ACK]), &given[..]));
        assert_eq!(option(&ack, 3), Some(vec![10, 42, 77, 1]));
        assert_eq!(option(&ack, 6), Some(vec![10, 42, 77, 1]));
        assert_eq!(option(&ack, 1), Some(vec![255, 255, 255, 0]));
        assert_eq!(l.who(&[2, 0, 0, 0, 0, 1]), Some((given.into(), "Pixel 9")));
        // Renewal: it has the address and is spoken to directly.
        let (ack, to) = l.answer(&packet(REQUEST, 1, given, &[]), now + LEASE / 2).unwrap();
        assert_eq!((option(&ack, 53), to), (Some(vec![ACK]), given.into()));
        // The same one after a new start of the hotspot.
        let (offer, _) = Leases::new(NET).answer(&packet(DISCOVER, 1, [0; 4], &[]), now).unwrap();
        assert_eq!(offer[16..20], given);
    }

    #[test]
    fn devices_that_left_are_forgotten() {
        let (mut l, mut now) = (Leases::new(NET), Instant::now());
        l.answer(&packet(DISCOVER, 1, [0; 4], &[(12, b"Pixel 9")]), now);
        let phone = [2, 0, 0, 0, 0, 1];
        l.answer(&packet(DISCOVER, 2, [0; 4], &[]), now + REMEMBERED / 2);
        assert!(l.who(&phone).is_some());
        l.answer(&packet(DISCOVER, 2, [0; 4], &[]), now + REMEMBERED + OFFER);
        assert!(l.who(&phone).is_none());
        // Every request with a new hardware address, somebody stays connected all the time.
        now += REMEMBERED + OFFER;
        for n in 0..3000u16 {
            let mut p = packet(DISCOVER, 0, [0; 4], &[]);
            p[29..31].copy_from_slice(&n.to_be_bytes());
            p[33] = 7;
            l.answer(&p, now);
            now += Duration::from_secs(1);
            let host = l.pick(&read(&packet(REQUEST, 1, [0; 4], &[])).unwrap(), now).unwrap();
            assert!(l.answer(&packet(REQUEST, 1, [0; 4], &[(50, &[10, 42, 77, host])]), now).is_some());
        }
        assert!(l.of.len() <= MOST);
        assert!(l.who(&phone).is_some(), "the one in use stays");
    }

    #[test]
    fn nobody_gets_the_address_of_another() {
        let (mut l, now) = (Leases::new(NET), Instant::now());
        let mut seen = std::collections::HashSet::new();
        for m in 0..=252 {
            let (o, _) = l.answer(&packet(DISCOVER, m, [0; 4], &[]), now).unwrap();
            assert!(seen.insert(o[19]) && (2..=254).contains(&o[19]));
        }
        assert!(l.answer(&packet(DISCOVER, 253, [0; 4], &[]), now).is_none(), "full");
        assert!(l.answer(&packet(DISCOVER, 253, [0; 4], &[]), now + OFFER * 2).is_some(), "offers nobody took");
        let taken = *seen.iter().next().unwrap();
        let mut l = Leases::new(NET);
        l.answer(&packet(REQUEST, 1, [0; 4], &[(50, &[10, 42, 77, taken])]), now).unwrap();
        let (no, to) = l.answer(&packet(REQUEST, 2, [0; 4], &[(50, &[10, 42, 77, taken])]), now).unwrap();
        assert_eq!((option(&no, 53), to), (Some(vec![NAK]), Ipv4Addr::BROADCAST));
        let (no, _) = l.answer(&packet(REQUEST, 3, [192, 168, 1, 7], &[]), now).unwrap();
        assert_eq!(option(&no, 53), Some(vec![NAK]), "an address of another network");
        let (no, _) = l.answer(&packet(REQUEST, 3, [0; 4], &[(50, &[10, 42, 77, 1])]), now).unwrap();
        assert_eq!(option(&no, 53), Some(vec![NAK]), "the address of the computer");
    }

    #[test]
    fn a_declined_address_is_not_given_again() {
        let (mut l, now) = (Leases::new(NET), Instant::now());
        let (o, _) = l.answer(&packet(DISCOVER, 1, [0; 4], &[]), now).unwrap();
        assert!(l.answer(&packet(DECLINE, 1, [0; 4], &[(50, &o[16..20])]), now).is_none());
        let (again, _) = l.answer(&packet(DISCOVER, 1, [0; 4], &[]), now).unwrap();
        assert_ne!(again[19], o[19]);
    }

    #[test]
    fn rubbish_is_not_answered() {
        let (mut l, now) = (Leases::new(NET), Instant::now());
        assert!(l.answer(&[], now).is_none());
        assert!(l.answer(&[1; 600], now).is_none());
        let mut p = packet(DISCOVER, 1, [0; 4], &[]);
        p.truncate(p.len() - 1);
        p.extend([12, 200, b'x']);
        assert!(l.answer(&p, now).is_none(), "an option longer than the packet");
        assert!(l.answer(&packet(REQUEST, 1, [0; 4], &[(54, &[1, 2, 3, 4])]), now).is_none(), "for another server");
        let (_, _) = l.answer(&packet(DISCOVER, 7, [0; 4], &[(12, b"a\n\x1b[2Jb")]), now).unwrap();
        assert_eq!(l.who(&[2, 0, 0, 0, 0, 7]).unwrap().1, "a[2Jb");
    }
}
