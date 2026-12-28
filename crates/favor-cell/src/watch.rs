//! What the kernel tells: networks that come and go, and modems that are plugged in.

use std::io::{Error, Read, Result};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;

/// A netlink socket that hears `groups`.
fn listen(protocol: libc::c_int, groups: u32) -> Result<std::fs::File> {
    // SAFETY: the descriptor is new and owned by the file from here on.
    let f = unsafe {
        let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, protocol);
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        std::fs::File::from_raw_fd(fd)
    };
    // SAFETY: a zeroed address of the size passed along.
    let bound = unsafe {
        let mut a: libc::sockaddr_nl = std::mem::zeroed();
        a.nl_family = libc::AF_NETLINK as _;
        a.nl_groups = groups;
        libc::bind(f.as_raw_fd(), std::ptr::addr_of!(a).cast(), std::mem::size_of::<libc::sockaddr_nl>() as _)
    };
    if bound == 0 { Ok(f) } else { Err(Error::last_os_error()) }
}

fn each(mut f: std::fs::File, mut on_change: impl FnMut()) {
    let mut buf = vec![0; 32 << 10];
    loop {
        match f.read(&mut buf) {
            // Too many at once for the socket: something has changed in any case.
            Ok(_) => on_change(),
            Err(e) if e.raw_os_error() == Some(libc::ENOBUFS) => on_change(),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Calls back on every change of links and routes; returns only on an error.
pub fn networks(on_change: impl FnMut()) -> Result<()> {
    let groups = libc::RTMGRP_LINK | libc::RTMGRP_IPV4_ROUTE | libc::RTMGRP_IPV6_ROUTE;
    each(listen(libc::NETLINK_ROUTE, groups as u32)?, on_change);
    Ok(())
}

/// Calls back on every device that comes or goes.
pub fn devices(on_change: impl FnMut()) -> Result<()> {
    each(listen(libc::NETLINK_KOBJECT_UEVENT, 1)?, on_change);
    Ok(())
}

/// There is something ModemManager may work with.
pub fn is_modem_there(sys: &Path) -> bool {
    let any = |dir: &str, fits: &dyn Fn(&Path) -> bool| std::fs::read_dir(sys.join(dir)).into_iter().flatten().flatten().any(|e| fits(&e.path()));
    let named = |p: &Path, start: &str| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(start));
    any("class/wwan", &|_| true)
        || any("class/rmtfs", &|_| true)
        || any("class/usbmisc", &|p| named(p, "cdc-wdm"))
        || any("class/net", &favor_sys::netconfig::is_mobile)
        || any("bus/usb-serial/devices", &|p| {
            let driver = std::fs::canonicalize(p.join("driver")).unwrap_or_default();
            ["option", "qcserial", "sierra", "hso"].iter().any(|d| driver.file_name().is_some_and(|n| n.to_string_lossy().starts_with(d)))
        })
}

/// Lets a call or a message end the sleep of the device, where the modem is a part of the chip. Off
/// without a working card: then there is nothing to be woken for. Modems of other kinds are left as
/// they are.
pub fn let_modem_wake(sys: &Path, on: bool) {
    let list = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let word = if on { "enabled" } else { "disabled" };
    for part in list(&sys.join("class/remoteproc")) {
        if !std::fs::read_to_string(part.join("name")).is_ok_and(|n| matches!(n.trim(), "modem" | "mpss" | "mss")) {
            continue;
        }
        for link in list(&part).iter().flat_map(|edge| list(edge)).filter(|p| p.to_string_lossy().contains(".IPCRTR.")) {
            let switch = link.join("power/wakeup");
            if std::fs::read_to_string(&switch).is_ok_and(|now| now.trim() != word) {
                if let Err(e) = std::fs::write(&switch, word) {
                    eprintln!("[favor-celld] waking by the modem: {e}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_modem_of_the_chip_may_wake() {
        let d = tempfile::tempdir().unwrap();
        let link = |part: &str, name: &str| {
            let at = d.path().join("class/remoteproc").join(part);
            let power = at.join("x:glink-edge/x:glink-edge.IPCRTR.-1.-1/power");
            std::fs::create_dir_all(&power).unwrap();
            std::fs::write(at.join("name"), format!("{name}\n")).unwrap();
            std::fs::write(power.join("wakeup"), "disabled\n").unwrap();
            power.join("wakeup")
        };
        let (sensors, modem) = (link("remoteproc0", "slpi"), link("remoteproc3", "modem"));
        let read = |p: &Path| std::fs::read_to_string(p).unwrap().trim().to_string();
        let_modem_wake(d.path(), true);
        assert_eq!((read(&sensors), read(&modem)), ("disabled".into(), "enabled".into()));
        let_modem_wake(d.path(), false);
        assert_eq!(read(&modem), "disabled");
    }

    #[test]
    fn a_computer_without_a_modem_starts_nothing() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("class/net/eth0")).unwrap();
        std::fs::create_dir_all(d.path().join("class/usbmisc/hiddev0")).unwrap();
        assert!(!is_modem_there(d.path()));
        std::fs::create_dir_all(d.path().join("class/usbmisc/cdc-wdm0")).unwrap();
        assert!(is_modem_there(d.path()));
    }
}
