//! What the kernel says about cards that hung: `WEDGED=` of the DRM drivers (amdgpu sends it
//! after every reset, also a good one), and in the kernel log the Xid errors of NVIDIA's driver
//! and the recoveries of msm.

use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;

/// Of the hundreds of Xid errors those that mean the card itself stopped, not a program that
/// did something wrong: the GPU stopped processing, its firmware halted or timed out, a context
/// switch timed out, it has fallen off the bus.
const XIDS: [u32; 7] = [8, 61, 62, 79, 109, 119, 120];

pub struct News {
    events: Option<OwnedFd>,
    log: Option<File>,
}

impl News {
    /// From now on: what was said before is passed over.
    pub fn open() -> Self {
        let log = File::options().read(true).custom_flags(libc::O_NONBLOCK).open("/dev/kmsg").and_then(|mut f| f.seek(SeekFrom::End(0)).map(|_| f));
        News { events: crate::service::uevents(), log: log.inspect_err(|e| eprintln!("[gpu] kernel log: {e}")).ok() }
    }

    pub fn fds(&self) -> [RawFd; 2] {
        [self.events.as_ref().map_or(-1, AsRawFd::as_raw_fd), self.log.as_ref().map_or(-1, AsRawFd::as_raw_fd)]
    }

    /// The slots of the cards that hung.
    pub fn hung(&mut self) -> Vec<String> {
        let mut out = vec![];
        let mut buf = [0u8; 8192];
        while let Some(fd) = &self.events {
            // SAFETY: the buffer and its length.
            let n = unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n >= 0 {
                out.extend(wedged(&buf[..n as usize]));
            } else if !matches!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ENOBUFS | libc::EINTR)) {
                break;
            }
        }
        while let Some(f) = &mut self.log {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let record = String::from_utf8_lossy(&buf[..n]);
                    out.extend(xid(&record).or_else(|| adreno(&record)));
                }
                // EPIPE: some records were overwritten before they were read.
                Err(e) if e.kind() == ErrorKind::Interrupted || e.raw_os_error() == Some(libc::EPIPE) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => self.log = None,
            }
        }
        out
    }
}

/// `change@/devices/pci0000:00/…/0000:03:00.0/drm/card0`, then `NAME=value` after zeros.
fn wedged(m: &[u8]) -> Option<String> {
    let mut parts = m.split(|b| *b == 0);
    let path = std::str::from_utf8(parts.next()?).ok()?.strip_prefix("change@")?;
    parts.any(|p| p.starts_with(b"WEDGED=")).then_some(())?;
    let (dev, _) = path.split_once("/drm/")?;
    Some(dev.rsplit('/').next()?.to_string())
}

/// `4,1234,5678,-;NVRM: Xid (PCI:0000:01:00): 79, pid=…`. Only the kernel itself is believed:
/// what a program writes into the log has another facility.
fn xid(record: &str) -> Option<String> {
    let (head, text) = record.split_once(';')?;
    if head.split(',').next()?.parse::<u32>().ok()? >> 3 != 0 {
        return None;
    }
    let (slot, rest) = text.strip_prefix("NVRM: Xid (PCI:")?.split_once("): ")?;
    let n: u32 = rest.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
    XIDS.contains(&n).then(|| if slot.contains('.') { slot.to_string() } else { format!("{slot}.0") })
}

/// The one GPU of a mobile chip, which has no slot.
pub const ADRENO: &str = "msm";

/// `3,1234,5678,-;msm_dpu …: [drm:recover_worker] *ERROR* 8.4.0.2: hangcheck recover!`
fn adreno(record: &str) -> Option<String> {
    let (head, text) = record.split_once(';')?;
    (head.split(',').next()?.parse::<u32>().ok()? >> 3 == 0 && text.contains("hangcheck recover!")).then(|| ADRENO.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_kernel_says() {
        let m = b"change@/devices/pci0000:00/0000:00:01.0/0000:03:00.0/drm/card0\0ACTION=change\0SUBSYSTEM=drm\0WEDGED=none\0";
        assert_eq!(wedged(m).as_deref(), Some("0000:03:00.0"));
        assert_eq!(wedged(b"change@/devices/pci0000:00/0000:03:00.0/drm/card0\0ACTION=change\0HOTPLUG=1\0"), None);
        assert_eq!(xid("4,99,1234,-;NVRM: Xid (PCI:0000:01:00): 79, pid=1, GPU has fallen off the bus.\n").as_deref(), Some("0000:01:00.0"));
        // An error of a program, and a line written by a program.
        assert_eq!(xid("4,99,1234,-;NVRM: Xid (PCI:0000:01:00): 31, pid=1, name=game\n"), None);
        assert_eq!(xid("12,99,1234,-;NVRM: Xid (PCI:0000:01:00): 79, pid=1\n"), None);
        assert_eq!(xid("6,1,2,-;usb 1-1: new device"), None);
        assert_eq!(adreno("3,9,9,-;msm_dpu ae01000.display-controller: [drm:recover_worker] *ERROR* 8.4.0.2: hangcheck recover!\n").as_deref(), Some(ADRENO));
        assert_eq!(adreno("11,9,9,-;hangcheck recover!\n"), None);
    }
}
