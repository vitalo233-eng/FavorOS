//! Requests to applications of the secure world that take them by the older call of the kernel
//! only (`/dev/qsee-app`, `include/uapi/linux/qsee_app.h`), as Android asks them there. What an
//! application wants of a listener meanwhile comes back to us in the middle of the request.

use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Result};
use std::os::fd::AsRawFd;

use crate::listen::Listen;

const DEVICE: &str = "/dev/qsee-app";

#[repr(C)]
struct Offer {
    id: u32,
    size: u32,
}

#[repr(C)]
struct Call {
    name: [u8; 64],
    request: u64,
    response: u64,
    block: u64,
    request_len: u32,
    response_len: u32,
    block_len: u32,
    asked: u32,
    listener: u32,
    refuse: u32,
}

const fn command(way: u64, nr: u64, size: usize) -> u64 {
    (way << 30) | ((size as u64) << 16) | ((b'q' as u64) << 8) | nr
}
const LISTEN: u64 = command(1, 0x60, size_of::<Offer>());
const SEND: u64 = command(3, 0x61, size_of::<Call>());
const ANSWER: u64 = command(3, 0x62, size_of::<Call>());

fn ioctl<T>(fd: &File, request: u64, arg: &mut T) -> Result<()> {
    // SAFETY: `arg` is the struct the request is defined with; the buffers it names outlive the call.
    match unsafe { libc::ioctl(fd.as_raw_fd(), request as _, arg as *mut T) } {
        0 => Ok(()),
        _ => Err(Error::last_os_error()),
    }
}

/// A listener for the time of a request.
pub struct Offered {
    pub id: u32,
    pub block: usize,
    pub listener: Box<dyn Listen>,
}

/// One request to `app`. The listener is there only until this returns, so nobody else is served.
pub fn ask(app: &str, request: &[u8], response: &mut [u8], offered: Option<&mut Offered>) -> Result<()> {
    let fd = OpenOptions::new().read(true).write(true).open(DEVICE)?;
    let mut block = vec![0; offered.as_ref().map_or(0, |o| o.block)];
    if let Some(o) = &offered {
        ioctl(&fd, LISTEN, &mut Offer { id: o.id, size: o.block as u32 })?;
    }
    let mut call = Call {
        name: [0; 64],
        request: request.as_ptr() as u64,
        response: response.as_mut_ptr() as u64,
        block: block.as_mut_ptr() as u64,
        request_len: request.len() as u32,
        response_len: response.len() as u32,
        block_len: block.len() as u32,
        asked: 0,
        listener: 0,
        refuse: 0,
    };
    call.name.get_mut(..app.len()).filter(|_| app.len() < 64).ok_or(ErrorKind::InvalidInput)?.copy_from_slice(app.as_bytes());
    ioctl(&fd, SEND, &mut call)?;
    let mut offered = offered;
    while call.asked != 0 {
        match offered.as_deref_mut().filter(|o| o.id == call.listener) {
            Some(o) => {
                o.listener.answer(&mut block);
                call.refuse = 0;
            }
            None => call.refuse = 1,
        }
        ioctl(&fd, ANSWER, &mut call)?;
    }
    block.fill(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_the_kernel() {
        assert_eq!((size_of::<Offer>(), size_of::<Call>()), (8, 112));
        assert_eq!([LISTEN, SEND, ANSWER], [0x4008_7160, 0xc070_7161, 0xc070_7162]);
    }
}
