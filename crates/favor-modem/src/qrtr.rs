//! Datagrams between the processors of a Snapdragon chip (AF_QIPCRTR).

use std::io::{Error, ErrorKind, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

const AF_QIPCRTR: i32 = 42;
const CTRL_PORT: u32 = 0xffff_fffe;
const NEW_SERVER: u32 = 4;
const DEL_SERVER: u32 = 5;
const NEW_LOOKUP: u32 = 10;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub struct Address {
    family: u16,
    pub node: u32,
    pub port: u32,
}

impl Address {
    pub fn is_control(&self) -> bool {
        self.port == CTRL_PORT
    }
}

pub struct Socket(OwnedFd);

const LEN: libc::socklen_t = size_of::<Address>() as libc::socklen_t;

fn check(r: isize) -> Result<usize> {
    usize::try_from(r).map_err(|_| Error::last_os_error())
}

/// A control message says that `service` is gone.
pub fn left(m: &[u8], service: u32) -> bool {
    m.starts_with(&[DEL_SERVER.to_le_bytes(), service.to_le_bytes()].concat())
}

impl Socket {
    pub fn new() -> Result<Socket> {
        // SAFETY: plain system call; the descriptor is owned from here on.
        unsafe {
            let fd = libc::socket(AF_QIPCRTR, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
            check(fd as isize)?;
            Ok(Socket(OwnedFd::from_raw_fd(fd)))
        }
    }

    /// A service of this processor that the others can find.
    pub fn serve(service: u32, version: u32) -> Result<Socket> {
        let s = Socket::new()?;
        let mut own = Address::default();
        let mut len = LEN;
        // SAFETY: `own` has the size given and the layout of sockaddr_qrtr.
        check(unsafe { libc::getsockname(s.0.as_raw_fd(), (&raw mut own).cast(), &mut len) } as isize)?;
        let mut m = Vec::new();
        for v in [NEW_SERVER, service, version, own.node, own.port] {
            m.extend_from_slice(&v.to_le_bytes());
        }
        s.send(&m, &Address { port: CTRL_PORT, ..own })?;
        Ok(s)
    }

    /// Where `service` of another processor is.
    pub fn find(&self, service: u32) -> Result<Address> {
        let mut own = Address::default();
        let mut len = LEN;
        // SAFETY: as in `serve`.
        check(unsafe { libc::getsockname(self.0.as_raw_fd(), (&raw mut own).cast(), &mut len) } as isize)?;
        let ask: Vec<u8> = [NEW_LOOKUP, service, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
        self.send(&ask, &Address { port: CTRL_PORT, ..own })?;
        let mut buf = [0; 64];
        loop {
            let (m, from) = self.receive(&mut buf)?;
            let w = |i: usize| m.get(i * 4..i * 4 + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            if from.is_control() && w(0) == NEW_SERVER {
                if w(1) == 0 {
                    return Err(ErrorKind::NotFound.into());
                }
                if w(1) == service {
                    return Ok(Address { node: w(3), port: w(4), ..own });
                }
            }
        }
    }

    /// `receive` gives up after this long.
    pub fn patience(&self, d: Duration) -> Result<()> {
        let tv = libc::timeval { tv_sec: d.as_secs() as _, tv_usec: d.subsec_micros() as _ };
        // SAFETY: a valid timeval of the size given.
        check(unsafe {
            libc::setsockopt(self.0.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVTIMEO, (&raw const tv).cast(), size_of_val(&tv) as u32)
        } as isize)?;
        Ok(())
    }

    pub fn send(&self, data: &[u8], to: &Address) -> Result<()> {
        // SAFETY: the pointers and lengths describe live objects.
        check(unsafe { libc::sendto(self.0.as_raw_fd(), data.as_ptr().cast(), data.len(), 0, (&raw const *to).cast(), LEN) })?;
        Ok(())
    }

    /// The next datagram and its sender.
    pub fn receive<'a>(&self, buf: &'a mut [u8]) -> Result<(&'a [u8], Address)> {
        loop {
            let mut from = Address::default();
            let mut len = LEN;
            // SAFETY: as in `send`.
            let r = check(unsafe {
                libc::recvfrom(self.0.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0, (&raw mut from).cast(), &mut len)
            });
            match r {
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
                Ok(n) => return Ok((&buf[..n], from)),
            }
        }
    }
}
