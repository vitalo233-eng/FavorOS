//! The Snapdragon Sensor Core: a QMI service on the sensor (or sound) processor, reached over QRTR.

use crate::proto::{self, Suid};
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

const AF_QIPCRTR: i32 = 42;
const SERVICE: u32 = 400;
const CTRL_PORT: u32 = 0xffff_fffe;
const NEW_SERVER: u32 = 4;
const DEL_SERVER: u32 = 5;
const NEW_LOOKUP: u32 = 10;
const REQUEST: u16 = 0x20;
const REPORT: u16 = 0x21;
const LARGE_REPORT: u16 = 0x22;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Default)]
struct Address {
    family: u16,
    node: u32,
    port: u32,
}

pub struct Core {
    fd: OwnedFd,
    server: Address,
    txn: u16,
    buf: Vec<u8>,
}

fn check(r: isize) -> Result<usize> {
    usize::try_from(r).map_err(|_| Error::last_os_error())
}

/// The client's request as a QMI message: type, transaction, id, length, then the payload with its
/// own length, and the leave to answer with large reports.
fn frame(txn: u16, payload: &[u8]) -> Vec<u8> {
    let n = payload.len() as u16;
    let mut m = vec![0];
    m.extend_from_slice(&txn.to_le_bytes());
    m.extend_from_slice(&REQUEST.to_le_bytes());
    m.extend_from_slice(&(n + 5 + 4).to_le_bytes());
    m.push(1);
    m.extend_from_slice(&(n + 2).to_le_bytes());
    m.extend_from_slice(&n.to_le_bytes());
    m.extend_from_slice(payload);
    m.extend_from_slice(&[0x10, 1, 0, 1]);
    m
}

/// The protobuf payload of a report.
fn report(m: &[u8]) -> Option<&[u8]> {
    let word = |at: usize| Some(u16::from_le_bytes([*m.get(at)?, *m.get(at + 1)?]));
    if *m.first()? != 4 || !matches!(word(3)?, REPORT | LARGE_REPORT) {
        return None;
    }
    let mut at = 7;
    loop {
        let (kind, len) = (*m.get(at)?, usize::from(word(at + 1)?));
        if kind == 2 {
            let n = usize::from(word(at + 3)?);
            return m.get(at + 5..at + 5 + n);
        }
        at += 3 + len;
    }
}

/// Waits for messages that are to be heard in a sleep.
pub struct Alarm(OwnedFd);

impl Alarm {
    pub fn wait(&self) -> Result<()> {
        let mut event = libc::epoll_event { events: 0, u64: 0 };
        loop {
            // SAFETY: room for the one event asked for.
            match check(unsafe { libc::epoll_wait(self.0.as_raw_fd(), &mut event, 1, -1) } as isize)
            {
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                r => return r.map(|_| ()),
            }
        }
    }
}

impl Core {
    /// Waits up to `patience` for the sensor service to appear.
    pub fn open(patience: Duration) -> Result<Core> {
        // SAFETY: plain system call; the descriptor is owned from here on.
        let fd = unsafe { libc::socket(AF_QIPCRTR, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
        check(fd as isize)?;
        // SAFETY: just created.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut own = Address::default();
        let mut len = size_of::<Address>() as libc::socklen_t;
        // SAFETY: `own` has the size given and the layout of sockaddr_qrtr.
        check(
            unsafe { libc::getsockname(fd.as_raw_fd(), (&raw mut own).cast(), &mut len) } as isize,
        )?;
        let mut core = Core {
            fd,
            server: Address {
                port: CTRL_PORT,
                ..own
            },
            txn: 0,
            buf: vec![0; 65536],
        };
        let mut ask = Vec::new();
        for v in [NEW_LOOKUP, SERVICE, 0, 0, 0] {
            ask.extend_from_slice(&u32::to_le_bytes(v));
        }
        core.write(&ask)?;
        let until = Instant::now() + patience;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            if !core.wait(left, None)? {
                break;
            }
            let (from, n) = core.read()?;
            let w = |i: usize| {
                core.buf[..n]
                    .get(i * 4..i * 4 + 4)
                    .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            };
            if from.port == CTRL_PORT && w(0) == NEW_SERVER && w(1) == SERVICE {
                core.server = Address {
                    family: own.family,
                    node: w(3),
                    port: w(4),
                };
                return Ok(core);
            }
        }
        Err(Error::new(ErrorKind::NotFound, "no sensor processor"))
    }

    fn write(&self, data: &[u8]) -> Result<()> {
        // SAFETY: the pointers and lengths describe live objects.
        check(unsafe {
            libc::sendto(
                self.fd.as_raw_fd(),
                data.as_ptr().cast(),
                data.len(),
                0,
                (&raw const self.server).cast(),
                size_of::<Address>() as libc::socklen_t,
            )
        })?;
        Ok(())
    }

    fn read(&mut self) -> Result<(Address, usize)> {
        let mut from = Address::default();
        let mut len = size_of::<Address>() as libc::socklen_t;
        // SAFETY: as in `write`.
        let n = check(unsafe {
            libc::recvfrom(
                self.fd.as_raw_fd(),
                self.buf.as_mut_ptr().cast(),
                self.buf.len(),
                0,
                (&raw mut from).cast(),
                &mut len,
            )
        })?;
        Ok((from, n))
    }

    /// True when a message is there; also returns (false) once `wake` can be read.
    pub fn wait(&self, patience: Duration, wake: Option<&OwnedFd>) -> Result<bool> {
        let poll = |fd: i32| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut fds = [
            poll(self.fd.as_raw_fd()),
            poll(wake.map_or(-1, |w| w.as_raw_fd())),
        ];
        // Rounded up: a wait of less than a millisecond must not become a busy loop.
        let ms = i32::try_from(patience.as_millis() + 1).unwrap_or(i32::MAX);
        // SAFETY: two valid entries.
        match check(unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) } as isize) {
            Err(e) if e.kind() == ErrorKind::Interrupted => Ok(false),
            Err(e) => Err(e),
            Ok(_) => Ok(fds[0].revents != 0),
        }
    }

    pub fn send(&mut self, to: Suid, msg_id: u32, payload: &[u8]) -> Result<()> {
        self.ask(to, msg_id, payload, false)
    }

    /// As `send`; with `wake` the answers come also while the main processor sleeps.
    pub fn ask(&mut self, to: Suid, msg_id: u32, payload: &[u8], wake: bool) -> Result<()> {
        self.txn = self.txn.wrapping_add(1).max(1);
        self.write(&frame(
            self.txn,
            &proto::request(to, msg_id, payload, wake),
        ))
    }

    /// Messages to this program wake the system from now on, and keep it awake until they are read
    /// and `Alarm::wait` is called again.
    pub fn alarm(&self) -> Result<Alarm> {
        // SAFETY: plain system calls; the descriptor is owned from here on.
        unsafe {
            let ep = check(libc::epoll_create1(libc::EPOLL_CLOEXEC) as isize)? as i32;
            let ep = OwnedFd::from_raw_fd(ep);
            let mut event = libc::epoll_event {
                events: (libc::EPOLLIN | libc::EPOLLWAKEUP) as u32,
                u64: 0,
            };
            check(libc::epoll_ctl(
                ep.as_raw_fd(),
                libc::EPOLL_CTL_ADD,
                self.fd.as_raw_fd(),
                &mut event,
            ) as isize)?;
            Ok(Alarm(ep))
        }
    }

    /// Reads one message; an error when the sensor processor is gone.
    pub fn receive(&mut self, each: impl FnMut(Suid, u32, &[u8])) -> Result<()> {
        let (from, n) = self.read()?;
        let m = &self.buf[..n];
        if from.port == CTRL_PORT {
            let kind = m
                .get(..4)
                .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            let node = m
                .get(12..16)
                .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            if kind == DEL_SERVER && node == self.server.node {
                return Err(Error::new(
                    ErrorKind::ConnectionReset,
                    "the sensor processor stopped",
                ));
            }
        } else if from.node == self.server.node && from.port == self.server.port {
            if let Some(payload) = report(m) {
                proto::events(payload, each);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_has_the_kernel_layout() {
        assert_eq!(size_of::<Address>(), 12);
        assert_eq!(std::mem::offset_of!(Address, node), 4);
    }

    #[test]
    fn a_frame_counts_its_own_length() {
        let m = frame(3, &[9; 40]);
        assert_eq!(usize::from(u16::from_le_bytes([m[5], m[6]])), m.len() - 7);
        assert_eq!(&m[7..12], &[1, 42, 0, 40, 0]);
    }

    #[test]
    fn a_report_gives_its_payload() {
        let mut m = vec![4, 0, 0, 0x21, 0, 0, 0, 1, 8, 0];
        m.extend_from_slice(&[0; 8]);
        m.extend_from_slice(&[2, 5, 0, 3, 0, 7, 8, 9]);
        assert_eq!(report(&m), Some(&[7, 8, 9][..]));
        for n in 0..m.len() {
            assert_eq!(report(&m[..n]), None);
        }
    }
}
