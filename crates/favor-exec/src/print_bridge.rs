//! Printers in Windows mode (task 58.6). Neither Wine nor LiberNT has `usbprint.sys`, so the
//! Windows driver's output leaves through a Wine pipe port, `|/usr/bin/favor-win usb-print ID`,
//! which writes it to the printer's bulk-out endpoint through usbfs. Linux programs print to a
//! CUPS queue `Windows-<name>` (made by favor-init from requests in `/run/favor-printers`) whose
//! backend `favor-windows` renders the job into page images that `favor-printbridge.exe` prints
//! through the Windows driver.

use std::fs;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const HELPER: &str = "/usr/lib/favoros/favor-printbridge.exe";
pub const STANDARD_DRIVERS: &str = "/usr/share/favor/windows-drivers";
pub const REQUESTS: &str = "/run/favor-printers";
const SYS_USB: &str = "/sys/bus/usb/devices";

/// A connected USB printer: its id for the port command and its usbfs details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbPrinter {
    pub id: String,
    pub node: PathBuf,
    pub interface: u32,
    pub endpoint: u8,
}

fn read(dir: &Path, f: &str) -> String {
    fs::read_to_string(dir.join(f)).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// USB printers (interface class 07 with a bulk-out endpoint) under `sys_root`.
pub fn usb_printers(sys_root: &Path) -> Vec<UsbPrinter> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(sys_root) else { return out };
    let mut names: Vec<String> = rd.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    names.sort();
    for name in names.iter().filter(|n| n.contains(':')) {
        let iface = sys_root.join(name);
        if read(&iface, "bInterfaceClass") != "07" {
            continue;
        }
        let Some(dev_name) = name.split(':').next() else { continue };
        let dev = sys_root.join(dev_name);
        let endpoint = fs::read_dir(&iface).into_iter().flatten().flatten().find_map(|e| {
            let p = e.path();
            (e.file_name().to_string_lossy().starts_with("ep_")
                && read(&p, "type") == "Bulk"
                && read(&p, "direction") == "out")
                .then(|| u8::from_str_radix(&read(&p, "bEndpointAddress"), 16).ok())
                .flatten()
        });
        let (Some(endpoint), Ok(bus), Ok(devnum), Ok(interface)) = (
            endpoint,
            read(&dev, "busnum").parse::<u32>(),
            read(&dev, "devnum").parse::<u32>(),
            u32::from_str_radix(&read(&iface, "bInterfaceNumber"), 16),
        ) else {
            continue;
        };
        let serial = read(&dev, "serial");
        let mut id = format!("{}:{}", read(&dev, "idVendor"), read(&dev, "idProduct"));
        if !serial.is_empty() {
            id = format!("{id}:{serial}");
        }
        out.push(UsbPrinter {
            id,
            node: PathBuf::from(format!("/dev/bus/usb/{bus:03}/{devnum:03}")),
            interface,
            endpoint,
        });
    }
    out
}

pub fn port_name(p: &UsbPrinter) -> String {
    format!("|/usr/bin/favor-win usb-print {}", p.id)
}

#[repr(C)]
struct BulkTransfer {
    ep: u32,
    len: u32,
    timeout: u32,
    data: *mut libc::c_void,
}

const USBDEVFS_BULK: libc::c_ulong = 0xc018_5502;
const USBDEVFS_CLAIMINTERFACE: libc::c_ulong = 0x8004_550f;
const USBDEVFS_RELEASEINTERFACE: libc::c_ulong = 0x8004_5510;

/// `favor-win usb-print ID`: stdin (the Windows driver's output) to the printer.
pub fn usb_print(id: &str) -> Result<(), String> {
    let p = usb_printers(Path::new(SYS_USB))
        .into_iter()
        .find(|p| p.id == id || p.id.starts_with(&format!("{id}:")))
        .ok_or_else(|| format!("printer {id} is not connected"))?;
    let dev = fs::OpenOptions::new().read(true).write(true).open(&p.node).map_err(|e| format!("{}: {e}", p.node.display()))?;
    let fd = dev.as_raw_fd();
    let mut iface = p.interface;
    // SAFETY: usbfs ioctls on an open device node with valid pointers.
    if unsafe { libc::ioctl(fd, USBDEVFS_CLAIMINTERFACE as _, &mut iface) } != 0 {
        return Err(format!("cannot claim the printer: {}", std::io::Error::last_os_error()));
    }
    let mut buf = vec![0u8; 16384];
    let mut stdin = std::io::stdin();
    let result = loop {
        let n = match stdin.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => n,
            Err(e) => break Err(e.to_string()),
        };
        let mut off = 0;
        while off < n {
            let mut t = BulkTransfer {
                ep: u32::from(p.endpoint),
                len: (n - off) as u32,
                timeout: 120_000,
                data: buf[off..].as_mut_ptr().cast(),
            };
            // SAFETY: as above; `t.data` points into `buf` for `t.len` bytes.
            let r = unsafe { libc::ioctl(fd, USBDEVFS_BULK as _, &mut t) };
            if r < 0 {
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::ETIMEDOUT) {
                    continue; // busy printer (paper, warming up): keep waiting
                }
                return Err(format!("write to the printer failed: {e}"));
            }
            off += r as usize;
        }
    };
    // SAFETY: as above.
    unsafe { libc::ioctl(fd, USBDEVFS_RELEASEINTERFACE as _, &mut iface) };
    result
}

/// Queue name for a Windows printer: CUPS allows letters, digits, `-` and `_`.
pub fn queue_name(printer: &str) -> String {
    let mut q: String = printer
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    q.truncate(100);
    format!("Windows-{q}")
}

fn wine(runtime: &Path, prefix: &Path) -> Command {
    let mut c = Command::new(runtime);
    c.env("WINEPREFIX", prefix).env("WINEARCH", "win64").env("WINEDEBUG", "-all").env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
    c.stdin(Stdio::null()).stderr(Stdio::null());
    c
}

fn reg_add(runtime: &Path, prefix: &Path, key: &str, name: &str, data: &str) {
    let _ = wine(runtime, prefix).args(["reg", "add", key, "/v", name, "/t", "REG_SZ", "/d", data, "/f"]).stdout(Stdio::null()).status();
}

/// Run by `favor-win device-bridge` (user): Windows printers on USB printers in Windows mode
/// print through `usb-print`, and get a CUPS queue for Linux programs.
pub fn sync(runtime: &Path, prefix: &Path, done: &mut Vec<String>) {
    use std::os::unix::fs::PermissionsExt;
    let printers: Vec<UsbPrinter> = usb_printers(Path::new(SYS_USB))
        .into_iter()
        .filter(|p| fs::metadata(&p.node).is_ok_and(|m| m.permissions().mode() & 0o777 == 0o666))
        .collect();
    if printers.is_empty() || !Path::new(HELPER).exists() {
        return;
    }
    let ports_key = r"HKLM\Software\Microsoft\Windows NT\CurrentVersion\Ports";
    for p in &printers {
        let port = port_name(p);
        if !done.contains(&port) {
            reg_add(runtime, prefix, ports_key, &port, "");
            done.push(port);
        }
    }
    let Ok(out) = wine(runtime, prefix).arg(HELPER).arg("list").output() else { return };
    let list = String::from_utf8_lossy(&out.stdout).to_string();
    let _ = fs::create_dir_all(REQUESTS);
    for line in list.lines() {
        let Some((name, port)) = line.split_once('\t') else { continue };
        let mut port = port.trim().to_string();
        // Installed by the manufacturer for usbmon (USB001...): without usbprint.sys it cannot
        // print; with a single printer in Windows mode it is that one.
        if port.to_ascii_uppercase().starts_with("USB") && printers.len() == 1 {
            port = port_name(&printers[0]);
            reg_add(runtime, prefix, &format!(r"HKLM\System\CurrentControlSet\Control\Print\Printers\{name}"), "Port", &port);
        }
        if printers.iter().any(|p| port_name(p) == port) {
            let req = Path::new(REQUESTS).join(queue_name(name));
            if fs::read_to_string(&req).ok().as_deref() != Some(name) {
                let _ = fs::write(&req, name);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_printer_interface_and_bulk_out() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let w = |p: &str, v: &str| {
            let f = root.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, v).unwrap();
        };
        for (f, v) in [("idVendor", "04b8"), ("idProduct", "0005"), ("serial", "X1"), ("busnum", "1"), ("devnum", "7")] {
            w(&format!("1-2/{f}"), v);
        }
        w("1-2:1.0/bInterfaceClass", "07");
        w("1-2:1.0/bInterfaceNumber", "00");
        w("1-2:1.0/ep_81/type", "Bulk");
        w("1-2:1.0/ep_81/direction", "in");
        w("1-2:1.0/ep_81/bEndpointAddress", "81");
        w("1-2:1.0/ep_02/type", "Bulk");
        w("1-2:1.0/ep_02/direction", "out");
        w("1-2:1.0/ep_02/bEndpointAddress", "02");
        w("1-3:1.0/bInterfaceClass", "03");
        let found = usb_printers(root);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "04b8:0005:X1");
        assert_eq!(found[0].endpoint, 2);
        assert_eq!(found[0].node, PathBuf::from("/dev/bus/usb/001/007"));
        assert_eq!(port_name(&found[0]), "|/usr/bin/favor-win usb-print 04b8:0005:X1");
        assert_eq!(queue_name("EPSON L3150 Series"), "Windows-EPSON_L3150_Series");
    }
}
