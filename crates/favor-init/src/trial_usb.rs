//! A trial start with the system coming over the USB cable: `favoros.trial=usb:SHA256`.
//!
//! For phones and tablets whose own storage stays untouched, encrypted Android data included. The
//! first stage becomes a USB network card, a PC sends the files (os-builder/arm64/trial-push.py),
//! and they stay in memory: the cable may be unplugged afterwards. The checksum of the system
//! image is on the kernel's command line, so only the image this start was made for runs.
//!
//! One TCP connection. The device sends `FAVORTRIAL1`, the length (u32, big endian) and the text
//! of its kernel log; the PC sends files: name length (u16), name, size (u64), contents; a name of
//! no length ends the list. The device answers `ok` or a line that says what is wrong.

use std::ffi::CString;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Ipv6Addr, SocketAddrV6, TcpListener, TcpStream};
use std::path::{Component, Path};
use std::time::Duration;

use favor_sys::updater::Sha256;

const PORT: u16 = 7019;
const GADGET: &str = "/config/usb_gadget/favor";
/// Locally administered: the PC finds its side by the second one, the address of the device
/// (fe80::fa:70ff:fe05:1) follows from the first.
const DEVICE_MAC: &str = "02:fa:70:05:00:01";
const PC_MAC: &str = "02:fa:70:05:00:02";
pub const IMAGE: &str = "live/favor-rootfs.sqsh";

/// The checksum of the image, if the start is one over USB.
pub fn wanted(cmdline: &str) -> Option<String> {
    let v = cmdline.split_whitespace().find_map(|t| t.strip_prefix("favoros.trial=usb:"))?;
    (v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())).then(|| v.to_ascii_lowercase())
}

/// Files go only below the directory and only where a trial start looks for them.
fn name_ok(name: &str) -> bool {
    let p = Path::new(name);
    name == IMAGE || (p.starts_with("device") && p.components().count() == 2 && p.components().all(|c| matches!(c, Component::Normal(_))))
}

fn receive(from: &mut impl Read, to: &Path, sha256: &str) -> io::Result<()> {
    let bad = |m: String| io::Error::new(io::ErrorKind::InvalidData, m);
    let mut image = false;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let mut n = [0u8; 2];
        from.read_exact(&mut n)?;
        let n = u16::from_be_bytes(n) as usize;
        if n == 0 {
            return if image { Ok(()) } else { Err(bad(format!("no {IMAGE}"))) };
        }
        let mut name = vec![0u8; n];
        from.read_exact(&mut name)?;
        let name = String::from_utf8(name).map_err(|_| bad("file name".into()))?;
        if !name_ok(&name) {
            return Err(bad(format!("unexpected file {name}")));
        }
        let mut size = [0u8; 8];
        from.read_exact(&mut size)?;
        let mut left = u64::from_be_bytes(size);
        let path = to.join(&name);
        fs::create_dir_all(path.parent().unwrap_or(to))?;
        let mut out = fs::File::create(&path)?;
        let mut sum = Sha256::new();
        while left > 0 {
            let part = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            from.read_exact(&mut buf[..part])?;
            out.write_all(&buf[..part])?;
            if name == IMAGE {
                sum.update(&buf[..part]);
            }
            left -= part as u64;
        }
        if name == IMAGE {
            let got = sum.finalize_hex();
            if got != sha256 {
                return Err(bad(format!("the image is {got}, this start wants {sha256}")));
            }
            image = true;
        }
    }
}

fn kernel_log() -> Vec<u8> {
    let mut buf = vec![0u8; 4 << 20];
    // SAFETY: SYSLOG_ACTION_READ_ALL writes at most the given length.
    let n = unsafe { libc::klogctl(3, buf.as_mut_ptr().cast(), buf.len() as libc::c_int) };
    buf.truncate(usize::try_from(n).unwrap_or(0));
    buf
}

fn serve(mut c: TcpStream, to: &Path, sha256: &str) -> io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(20)))?;
    let log = kernel_log();
    c.write_all(b"FAVORTRIAL1")?;
    c.write_all(&(log.len() as u32).to_be_bytes())?;
    c.write_all(&log)?;
    let r = receive(&mut c, to, sha256);
    let _ = c.write_all(r.as_ref().map_or_else(|e| format!("{e}\n"), |()| "ok\n".into()).as_bytes());
    r
}

/// The USB network card. Tried until the USB controller of the board has a driver.
fn gadget() -> io::Result<String> {
    let udc = fs::read_dir("/sys/class/udc")?
        .flatten()
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no USB device controller yet"))?
        .file_name()
        .to_string_lossy()
        .into_owned();
    let g = Path::new(GADGET);
    let name = || Ok(fs::read_to_string(g.join("functions/ncm.usb0/ifname"))?.trim().to_string());
    // It is one already: the recovery made it before the system started.
    if fs::read_to_string(g.join("UDC")).is_ok_and(|u| u.trim() == udc) {
        return name();
    }
    let put = |p: &str, v: &str| fs::write(g.join(p), v);
    for d in ["strings/0x409", "configs/c.1/strings/0x409", "functions/ncm.usb0"] {
        fs::create_dir_all(g.join(d))?;
    }
    put("idVendor", "0x1d6b")?; // Linux Foundation, multifunction gadget
    put("idProduct", "0x0104")?;
    put("strings/0x409/manufacturer", "FavorOS")?;
    put("strings/0x409/product", "FavorOS")?;
    put("configs/c.1/strings/0x409/configuration", "network")?;
    // What a port allows a configured device; the charger is told (usb-psy-name).
    put("configs/c.1/MaxPower", "500")?;
    let link = g.join("configs/c.1/ncm.usb0");
    if !link.exists() {
        put("functions/ncm.usb0/dev_addr", DEVICE_MAC)?;
        put("functions/ncm.usb0/host_addr", PC_MAC)?;
        std::os::unix::fs::symlink(g.join("functions/ncm.usb0"), &link)?;
    }
    put("UDC", &udc)?;
    name()
}

fn interface_up(name: &str) -> io::Result<()> {
    // SAFETY: a zeroed ifreq is valid; the name is cut to fit with its final zero.
    unsafe {
        let s = libc::socket(libc::AF_INET6, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if s < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut r: libc::ifreq = std::mem::zeroed();
        for (to, from) in r.ifr_name.iter_mut().take(libc::IFNAMSIZ - 1).zip(name.bytes()) {
            *to = from as libc::c_char;
        }
        r.ifr_ifru.ifru_flags = (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
        let rc = libc::ioctl(s, libc::SIOCSIFFLAGS as _, &r);
        let e = io::Error::last_os_error();
        libc::close(s);
        if rc == 0 { Ok(()) } else { Err(e) }
    }
}

fn say(text: &str) {
    println!("[favor-init] {text}");
}

/// Makes the device a USB network card, as soon as its USB controller has a driver; its name.
pub fn cable() -> String {
    let _ = fs::create_dir_all("/config");
    crate::mount_fs("configfs", "/config", "configfs", 0, None);
    let mut said = String::new();
    let name = loop {
        match gadget().and_then(|n| interface_up(&n).map(|()| n)) {
            Ok(n) => break n,
            Err(e) => {
                if e.to_string() != said {
                    said = e.to_string();
                    say(&format!("USB: {said}"));
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    };
    // A mount below /sys or / would only be in the way of the next stage; the gadget itself stays.
    crate::umount_fs("/config");
    name
}

/// In the description of a board (its device tree) whose port was tried as a USB network card.
const BOARD_MAY: &str = "favoros,usb-network";

/// Whether the port may become a network card now: the board says so, and nothing is plugged in
/// that the port feeds.
fn may_be_a_card(tree: &Path, sys: &Path) -> bool {
    let host = |dir: &str, file: &str, word: &str| {
        fs::read_dir(sys.join(dir)).into_iter().flatten().flatten().any(|e| fs::read_to_string(e.path().join(file)).is_ok_and(|t| t.contains(word)))
    };
    tree.join(BOARD_MAY).exists() && fs::read_dir(sys.join("udc")).is_ok_and(|mut d| d.next().is_some()) && !host("usb_role", "role", "host") && !host("typec", "data_role", "[host]")
}

/// A message of the kernel: the port has become one of a device.
fn port_is_ready(message: &[u8]) -> bool {
    let mut words = message.split(|b| *b == 0);
    words.next().is_some_and(|w| w.starts_with(b"add@")) && words.any(|w| w == b"SUBSYSTEM=udc")
}

/// Remote access of a phone over its cable, for as long as the system runs: the port loses the
/// network card each time something is plugged into it that it feeds. The PC finds the device at
/// the same address as in the recovery; who gets in is the matter of SSH.
///
/// Only on a board that says so. Nothing here wakes the device: it waits for the kernel to tell
/// that the port is one of a device again.
pub fn keep_cable() {
    static RUNS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let (tree, sys) = (Path::new("/proc/device-tree"), Path::new("/sys/class"));
    if !tree.join(BOARD_MAY).exists() || RUNS.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    // SAFETY: a netlink socket for the messages of the kernel; owned from here on.
    let news = unsafe {
        let s = libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, libc::NETLINK_KOBJECT_UEVENT);
        if s < 0 {
            return say(&format!("USB network: {}", io::Error::last_os_error()));
        }
        let s = <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(s);
        let mut at: libc::sockaddr_nl = std::mem::zeroed();
        at.nl_family = libc::AF_NETLINK as _;
        at.nl_groups = 1;
        if libc::bind(std::os::fd::AsRawFd::as_raw_fd(&s), (&raw const at).cast(), std::mem::size_of_val(&at) as _) < 0 {
            return say(&format!("USB network: {}", io::Error::last_os_error()));
        }
        s
    };
    let mut buf = vec![0u8; 16 << 10];
    loop {
        if may_be_a_card(tree, sys) {
            become_a_card();
        }
        loop {
            // SAFETY: at most the length of the buffer is written.
            let n = unsafe { libc::recv(std::os::fd::AsRawFd::as_raw_fd(&news), buf.as_mut_ptr().cast(), buf.len(), 0) };
            match usize::try_from(n) {
                Ok(n) if port_is_ready(&buf[..n]) => break,
                Ok(_) => {}
                // Too many messages at once: one of them may have been ours.
                Err(_) if io::Error::last_os_error().raw_os_error() == Some(libc::ENOBUFS) => break,
                Err(_) if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
        // The driver of the port ends what it began.
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn become_a_card() {
    let _ = fs::create_dir_all("/config");
    if crate::mount_fs("configfs", "/config", "configfs", 0, None) {
        let is = gadget().and_then(|n| interface_up(&n));
        crate::umount_fs("/config");
        say(&format!("USB network: {}", is.map_or_else(|e| e.to_string(), |()| "ready".into())));
    }
}

/// Waits for a PC as long as it takes; returns when the files are in `to`.
pub fn fetch(to: &Path, sha256: &str) {
    let name = cable();
    let index = CString::new(name.as_str()).map_or(0, |c| unsafe { libc::if_nametoindex(c.as_ptr()) });
    let listener = loop {
        match TcpListener::bind(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, PORT, 0, index)) {
            Ok(l) => break l,
            Err(e) => say(&format!("USB: {e}")),
        }
        std::thread::sleep(Duration::from_secs(1));
    };
    loop {
        say("Пробный запуск: жду систему по USB / waiting for the system over USB");
        let Ok((c, _)) = listener.accept() else { continue };
        say("Получаю систему / receiving the system");
        match serve(c, to, sha256) {
            Ok(()) => return,
            Err(e) => say(&format!("USB: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn file(name: &str, data: &[u8]) -> Vec<u8> {
        let mut v = (name.len() as u16).to_be_bytes().to_vec();
        v.extend(name.as_bytes());
        v.extend((data.len() as u64).to_be_bytes());
        v.extend(data);
        v
    }

    #[test]
    fn only_a_checksum_asks_for_usb() {
        assert_eq!(wanted(&format!("quiet favoros.trial=usb:{ABC} x")).as_deref(), Some(ABC));
        assert_eq!(wanted("favoros.trial=usb:/dir"), None);
        assert_eq!(wanted("favoros.trial=linux_data:/irina/favoros"), None);
    }

    #[test]
    fn only_a_board_that_says_so_becomes_a_network_card() {
        let d = tempfile::tempdir().unwrap();
        let (tree, sys) = (d.path().join("tree"), d.path().join("class"));
        let put = |p: &str, t: &str| {
            let p = sys.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, t).unwrap();
        };
        fs::create_dir_all(&tree).unwrap();
        put("udc/a600000.usb/state", "not attached\n");
        put("usb_role/a600000.usb-role-switch/role", "device\n");
        put("typec/port0/data_role", "host [device]\n");
        // A tablet, a board, a PC: everything is there but the word of the board.
        assert!(!may_be_a_card(&tree, &sys));
        fs::write(tree.join(BOARD_MAY), "").unwrap();
        assert!(may_be_a_card(&tree, &sys));
        put("usb_role/a600000.usb-role-switch/role", "host\n");
        assert!(!may_be_a_card(&tree, &sys), "a stick is plugged in");
        put("usb_role/a600000.usb-role-switch/role", "none\n");
        put("typec/port0/data_role", "[host] device\n");
        assert!(!may_be_a_card(&tree, &sys));
        put("typec/port0/data_role", "host [device]\n");
        fs::remove_dir_all(sys.join("udc/a600000.usb")).unwrap();
        assert!(!may_be_a_card(&tree, &sys), "the port is not one of a device");

        let port = b"add@/devices/platform/soc/a600000.usb/udc/a600000.usb\0ACTION=add\0SUBSYSTEM=udc\0";
        assert!(port_is_ready(port));
        assert!(!port_is_ready(b"remove@/devices/x\0ACTION=remove\0SUBSYSTEM=udc\0") && !port_is_ready(b"add@/devices/y\0SUBSYSTEM=usb\0") && !port_is_ready(b""));
    }

    #[test]
    fn files_arrive_where_they_belong() {
        let d = std::env::temp_dir().join(format!("favor-trial-{}", std::process::id()));
        let end = [0u8, 0];
        let get = |parts: &[&[u8]]| receive(&mut parts.concat().as_slice(), &d, ABC).map_err(|e| e.to_string());
        assert_eq!(get(&[&file("device/authorized_keys", b"key"), &file(IMAGE, b"abc"), &end]), Ok(()));
        assert_eq!(fs::read(d.join(IMAGE)).unwrap(), b"abc");
        assert_eq!(fs::read(d.join("device/authorized_keys")).unwrap(), b"key");
        assert!(get(&[&file(IMAGE, b"abd"), &end]).unwrap_err().contains("this start wants"));
        assert!(get(&[&file("device/a", b""), &end]).is_err());
        assert!(get(&[&file(IMAGE, b"abc")]).is_err());
        for bad in ["/etc/passwd", "device/../x", "device/a/b", "device", "live/x", "../device/x"] {
            assert!(get(&[&file(bad, b"x"), &end]).unwrap_err().contains("unexpected file"), "{bad}");
        }
        let _ = fs::remove_dir_all(&d);
    }
}
