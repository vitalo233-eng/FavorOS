//! The NFC adapter as the kernel gives it: generic netlink to switch it and to look for tags
//! (`linux/nfc.h`), a raw socket to talk to the one that was found. Firmware updates, card
//! emulation and the secure element are never asked for.

use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use crate::tag::{Protocol, Radio, Trouble};

const GET_DEVICE: u8 = 1;
const DEV_UP: u8 = 2;
const DEV_DOWN: u8 = 3;
const START_POLL: u8 = 6;
const STOP_POLL: u8 = 7;
const GET_TARGET: u8 = 8;
const TARGETS_FOUND: u8 = 9;
const DEVICE_ADDED: u8 = 10;
const DEVICE_REMOVED: u8 = 11;

const DEVICE_INDEX: u16 = 1;
const PROTOCOLS: u16 = 3;
const TARGET_INDEX: u16 = 4;
const SEL_RES: u16 = 6;
const NFCID1: u16 = 7;
const DEVICE_POWERED: u16 = 12;
const IM_PROTOCOLS: u16 = 13;
const ISO15693_UID: u16 = 27;

const JEWEL: u32 = 1;
const MIFARE: u32 = 2;
const FELICA: u32 = 3;
const ISO14443: u32 = 4;
const ISO14443_B: u32 = 6;
const ISO15693: u32 = 7;

const FAMILY_CTRL: u16 = 16;
const AF_NFC: libc::c_int = 39;

fn attribute(out: &mut Vec<u8>, id: u16, v: &[u8]) {
    out.extend((4 + v.len() as u16).to_ne_bytes());
    out.extend(id.to_ne_bytes());
    out.extend(v);
    out.resize(out.len().next_multiple_of(4), 0);
}

struct Attributes<'a>(&'a [u8]);

impl<'a> Iterator for Attributes<'a> {
    type Item = (u16, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let h = self.0.get(..4)?;
        let len = usize::from(u16::from_ne_bytes([h[0], h[1]]));
        let v = self.0.get(4..len)?;
        self.0 = self.0.get(len.next_multiple_of(4)..).unwrap_or_default();
        Some((u16::from_ne_bytes([h[2], h[3]]) & 0x3fff, v))
    }
}

fn of<'a>(attributes: &'a [u8], id: u16) -> Option<&'a [u8]> {
    Attributes(attributes).find(|a| a.0 == id).map(|a| a.1)
}

fn number(attributes: &[u8], id: u16) -> Option<u32> {
    of(attributes, id)?.get(..4)?.try_into().ok().map(u32::from_ne_bytes)
}

/// What the kernel tells: a command and its attributes.
struct Message {
    command: u8,
    attributes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapter {
    pub index: u32,
    protocols: u32,
    pub powered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    index: u32,
    kernel_protocol: u32,
    pub protocol: Protocol,
    /// The number of the chip: only to know it again, it does not leave the service.
    pub id: Vec<u8>,
}

pub enum Event {
    /// Adapters came or went.
    Adapters,
    Found(u32),
}

pub struct Kernel {
    fd: OwnedFd,
    family: u16,
    seq: u32,
    /// Events that came while an answer was waited for.
    early: Vec<Message>,
}

pub fn wait(fds: &[i32], limit: Option<Duration>) -> Vec<bool> {
    let mut p: Vec<libc::pollfd> = fds.iter().map(|fd| libc::pollfd { fd: *fd, events: libc::POLLIN, revents: 0 }).collect();
    let ms = limit.map_or(-1, |l| l.as_millis().min(60_000) as libc::c_int);
    // SAFETY: an array of pollfd and its length.
    let n = unsafe { libc::poll(p.as_mut_ptr(), p.len() as libc::nfds_t, ms) };
    p.iter().map(|p| n > 0 && p.revents != 0).collect()
}

impl Kernel {
    /// Not found: this kernel knows no NFC (yet).
    pub fn open() -> Result<Self> {
        // SAFETY: a new socket, owned below.
        let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_GENERIC) };
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: just opened.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut k = Self { fd, family: FAMILY_CTRL, seq: 0, early: Vec::new() };
        let mut name = Vec::new();
        attribute(&mut name, 2, b"nfc\0");
        let answer = k.ask(3, &name, false)?;
        let a = &answer.first().ok_or(ErrorKind::NotFound)?.attributes;
        k.family = of(a, 1).and_then(|f| f.get(..2)).map(|f| u16::from_ne_bytes([f[0], f[1]])).ok_or(ErrorKind::NotFound)?;
        let group = of(a, 7).and_then(|groups| Attributes(groups).find_map(|(_, g)| number(g, 2))).ok_or(ErrorKind::NotFound)?;
        // SAFETY: an int and its size.
        let r = unsafe { libc::setsockopt(k.fd.as_raw_fd(), libc::SOL_NETLINK, libc::NETLINK_ADD_MEMBERSHIP, std::ptr::from_ref(&group).cast(), 4) };
        if r < 0 { Err(Error::last_os_error()) } else { Ok(k) }
    }

    pub fn fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }

    /// Sends a command; the answers up to the end mark or the acknowledgement.
    fn ask(&mut self, command: u8, attributes: &[u8], dump: bool) -> Result<Vec<Message>> {
        self.seq += 1;
        let flags = libc::NLM_F_REQUEST | if dump { libc::NLM_F_DUMP } else { libc::NLM_F_ACK };
        let mut m = Vec::new();
        m.extend((20 + attributes.len() as u32).to_ne_bytes());
        m.extend(self.family.to_ne_bytes());
        m.extend((flags as u16).to_ne_bytes());
        m.extend(self.seq.to_ne_bytes());
        m.extend([0; 4]);
        m.extend([command, 1, 0, 0]);
        m.extend(attributes);
        // SAFETY: the bytes of `m`.
        if unsafe { libc::send(self.fd(), m.as_ptr().cast(), m.len(), 0) } < 0 {
            return Err(Error::last_os_error());
        }
        let (mut out, end) = (Vec::new(), Instant::now() + Duration::from_secs(8));
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if !wait(&[self.fd()], Some(left))[0] {
                return Err(ErrorKind::TimedOut.into());
            }
            if self.receive(&mut out)? {
                return Ok(out);
            }
        }
    }

    /// Takes one packet; true: the answer to the last question is complete.
    fn receive(&mut self, out: &mut Vec<Message>) -> Result<bool> {
        let mut b = vec![0u8; 32 * 1024];
        // SAFETY: the bytes of `b`.
        let n = unsafe { libc::recv(self.fd(), b.as_mut_ptr().cast(), b.len(), 0) };
        b.truncate(usize::try_from(n).map_err(|_| Error::last_os_error())?);
        let mut done = false;
        let mut rest = &b[..];
        while let Some(h) = rest.get(..16) {
            let len = u32::from_ne_bytes([h[0], h[1], h[2], h[3]]) as usize;
            let (kind, seq) = (u16::from_ne_bytes([h[4], h[5]]), u32::from_ne_bytes([h[8], h[9], h[10], h[11]]));
            let Some(body) = rest.get(16..len) else { break };
            match kind {
                2 if seq == self.seq => {
                    let e = body.get(..4).map_or(0, |e| i32::from_ne_bytes([e[0], e[1], e[2], e[3]]));
                    if e != 0 {
                        return Err(Error::from_raw_os_error(-e));
                    }
                    done = true;
                }
                3 if seq == self.seq => done = true,
                k if k == self.family && body.len() >= 4 => {
                    let m = Message { command: body[0], attributes: body[4..].to_vec() };
                    if seq == self.seq && seq != 0 { out.push(m) } else { self.early.push(m) }
                }
                _ => {}
            }
            rest = rest.get(len.next_multiple_of(4)..).unwrap_or_default();
        }
        Ok(done)
    }

    fn device(index: u32) -> Vec<u8> {
        let mut a = Vec::new();
        attribute(&mut a, DEVICE_INDEX, &index.to_ne_bytes());
        a
    }

    /// The first adapter.
    pub fn adapter(&mut self) -> Option<Adapter> {
        let of = |m: &Message| {
            let powered = of(&m.attributes, DEVICE_POWERED).is_some_and(|p| p.first() == Some(&1));
            Some(Adapter { index: number(&m.attributes, DEVICE_INDEX)?, protocols: number(&m.attributes, PROTOCOLS)?, powered })
        };
        self.ask(GET_DEVICE, &[], true).ok()?.iter().find_map(of)
    }

    pub fn power(&mut self, a: &Adapter, on: bool) -> Result<()> {
        match self.ask(if on { DEV_UP } else { DEV_DOWN }, &Self::device(a.index), false) {
            Err(e) if e.raw_os_error() == Some(libc::EALREADY) => Ok(()),
            r => r.map(drop),
        }
    }

    pub fn look(&mut self, a: &Adapter) -> Result<()> {
        let all = [JEWEL, MIFARE, FELICA, ISO14443, ISO14443_B, ISO15693].iter().fold(0, |m, p| m | 1 << p) & a.protocols;
        let mut m = Self::device(a.index);
        attribute(&mut m, IM_PROTOCOLS, &all.to_ne_bytes());
        match self.ask(START_POLL, &m, false) {
            Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
                // Still at what was before.
                let _ = self.stop(a);
                self.ask(START_POLL, &m, false).map(drop)
            }
            r => r.map(drop),
        }
    }

    pub fn stop(&mut self, a: &Adapter) -> Result<()> {
        self.ask(STOP_POLL, &Self::device(a.index), false).map(drop)
    }

    pub fn target(&mut self, a: &Adapter) -> Option<Target> {
        self.ask(GET_TARGET, &Self::device(a.index), true).ok()?.iter().find_map(|m| target(&m.attributes))
    }

    /// Reads what came by itself. Call it when the socket is readable, or before waiting.
    pub fn events(&mut self) -> Result<Vec<Event>> {
        while wait(&[self.fd()], Some(Duration::ZERO))[0] {
            match self.receive(&mut Vec::new()) {
                // Late words about a question that was given up.
                Err(e) if e.raw_os_error() == Some(libc::ENOBUFS) => return Err(e),
                _ => {}
            }
        }
        Ok(std::mem::take(&mut self.early)
            .iter()
            .filter_map(|m| match m.command {
                DEVICE_ADDED | DEVICE_REMOVED => Some(Event::Adapters),
                TARGETS_FOUND => Some(Event::Found(number(&m.attributes, DEVICE_INDEX)?)),
                _ => None,
            })
            .collect())
    }
}

fn target(a: &[u8]) -> Option<Target> {
    let protocols = number(a, PROTOCOLS)?;
    let has = |p: u32| protocols & 1 << p != 0;
    let sel = of(a, SEL_RES).and_then(|s| s.first()).copied().unwrap_or(0);
    let (kernel_protocol, protocol) = match () {
        // Bits 6 and 7 are zero on a tag of type 2; a card of a door says something else there.
        () if has(MIFARE) && sel & 0x18 == 0 => (MIFARE, Protocol::Type2),
        () if has(ISO14443) => (ISO14443, Protocol::IsoDep),
        () if has(ISO14443_B) => (ISO14443_B, Protocol::IsoDep),
        () if has(ISO15693) => (ISO15693, Protocol::Type5),
        () => (0, Protocol::Other),
    };
    let id = of(a, NFCID1).or_else(|| of(a, ISO15693_UID)).unwrap_or_default().to_vec();
    Some(Target { index: number(a, TARGET_INDEX)?, kernel_protocol, protocol, id })
}

#[repr(C)]
struct Address {
    family: libc::sa_family_t,
    device: u32,
    target: u32,
    protocol: u32,
}

/// The tag in the field; dropped, the adapter lets it go.
pub struct Link(OwnedFd);

impl Link {
    pub fn open(a: &Adapter, t: &Target) -> Result<Self> {
        // SAFETY: a new socket, owned below.
        let fd = unsafe { libc::socket(AF_NFC, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: just opened.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let to = Address { family: AF_NFC as libc::sa_family_t, device: a.index, target: t.index, protocol: t.kernel_protocol };
        // SAFETY: `struct sockaddr_nfc` and its size.
        let r = unsafe { libc::connect(fd.as_raw_fd(), std::ptr::from_ref(&to).cast(), std::mem::size_of::<Address>() as libc::socklen_t) };
        if r < 0 { Err(Error::last_os_error()) } else { Ok(Self(fd)) }
    }
}

impl Radio for Link {
    fn ask(&mut self, command: &[u8]) -> std::result::Result<Vec<u8>, Trouble> {
        let fd = self.0.as_raw_fd();
        // SAFETY: the bytes of `command`.
        if unsafe { libc::send(fd, command.as_ptr().cast(), command.len(), libc::MSG_NOSIGNAL) } < 0 {
            return Err(Trouble::Gone);
        }
        if !wait(&[fd], Some(Duration::from_secs(2)))[0] {
            return Err(Trouble::Gone);
        }
        let mut b = [0u8; 1024];
        // SAFETY: the bytes of `b`.
        let n = unsafe { libc::recv(fd, b.as_mut_ptr().cast(), b.len(), 0) };
        // One byte of the kernel's own comes first.
        match usize::try_from(n) {
            Ok(n) if n >= 1 => Ok(b[1..n].to_vec()),
            _ => Err(Trouble::Gone),
        }
    }
}

#[cfg(test)]
pub fn pretend_adapter() -> Adapter {
    Adapter { index: 0, protocols: 0xfe, powered: false }
}

#[cfg(test)]
pub fn pretend_target(protocol: Protocol, id: &[u8]) -> Target {
    Target { index: 0, kernel_protocol: 0, protocol, id: id.to_vec() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(protocols: u32, sel: u8) -> Protocol {
        let mut a = Vec::new();
        attribute(&mut a, TARGET_INDEX, &5u32.to_ne_bytes());
        attribute(&mut a, PROTOCOLS, &protocols.to_ne_bytes());
        attribute(&mut a, SEL_RES, &[sel]);
        attribute(&mut a, NFCID1, &[4, 1, 2, 3, 4, 5, 6]);
        let t = target(&a).unwrap();
        assert_eq!((t.index, t.id.len()), (5, 7));
        t.protocol
    }

    #[test]
    fn kinds_of_targets() {
        assert_eq!(seen(1 << MIFARE, 0), Protocol::Type2);
        assert_eq!(seen(1 << MIFARE, 8), Protocol::Other, "MIFARE Classic");
        assert_eq!(seen(1 << MIFARE | 1 << ISO14443, 0x28), Protocol::IsoDep);
        assert_eq!(seen(1 << ISO15693, 0), Protocol::Type5);
        assert_eq!(seen(1 << FELICA, 0), Protocol::Other);
    }

    #[test]
    fn short_words_of_the_kernel_are_survived() {
        assert_eq!(Attributes(&[9, 0, 1, 0, 1]).count(), 0);
        assert_eq!(Attributes(&[0, 0, 1, 0]).count(), 0);
        assert_eq!(target(&[]), None);
    }
}
