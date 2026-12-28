//! Connected USB devices from sysfs and installed Windows INF driver discovery.

use std::fs;
use std::path::{Path, PathBuf};

/// Coarse USB device class used for categorisation and UI icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbClass {
    Audio,
    Communications,
    Hid,
    Printer,
    Storage,
    Video,
    Wireless,
    Hub,
    Vendor,
    Other,
}

impl UsbClass {
    fn from_code(code: u8) -> Self {
        match code {
            0x01 => Self::Audio,
            0x02 | 0x0A => Self::Communications,
            0x03 => Self::Hid,
            0x07 => Self::Printer,
            0x08 => Self::Storage,
            0x09 => Self::Hub,
            0x0E => Self::Video,
            0xE0 => Self::Wireless,
            0xFF => Self::Vendor,
            _ => Self::Other,
        }
    }
}

/// A connected USB device read from `/sys/bus/usb/devices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbDevice {
    pub sys_name: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
    pub speed_mbps: u32,
    pub class: UsbClass,
    pub linux_driver: String,
}

fn read_trimmed(path: &Path) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn read_hex_u16(path: &Path) -> Option<u16> {
    let raw = fs::read_to_string(path).ok()?;
    u16::from_str_radix(raw.trim(), 16).ok()
}

fn read_hex_u8(path: &Path) -> Option<u8> {
    let raw = fs::read_to_string(path).ok()?;
    u8::from_str_radix(raw.trim(), 16).ok()
}

fn parse_speed_mbps(raw: &str) -> u32 {
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v.trunc() as u32)
        .unwrap_or(0)
}

/// Returns interface directories (`<sys_name>:*`) sorted lexicographically.
/// Checks inside `dev_dir` first (standard sysfs layout), falling back to siblings in `sys_root`.
fn device_interfaces(sys_root: &Path, dev_dir: &Path, sys_name: &str) -> Vec<PathBuf> {
    let prefix = format!("{sys_name}:");
    let collect_from = |dir: &Path| -> Vec<PathBuf> {
        let Ok(rd) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out: Vec<PathBuf> = rd
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str.starts_with(&prefix) && entry.path().is_dir() {
                    Some(entry.path())
                } else {
                    None
                }
            })
            .collect();
        out.sort();
        out
    };

    let nested = collect_from(dev_dir);
    if !nested.is_empty() {
        nested
    } else {
        collect_from(sys_root)
    }
}

/// Lists connected USB devices under `sys_root` (normally `/sys/bus/usb/devices`).
/// Skips interfaces (`*:*`), root hubs (`usbN`), and hubs (`bDeviceClass == 09`).
/// Sorted by manufacturer name, then product name.
pub fn list_devices(sys_root: &Path) -> Vec<UsbDevice> {
    let Ok(rd) = fs::read_dir(sys_root) else {
        return Vec::new();
    };

    let mut devices = Vec::new();
    for entry in rd.flatten() {
        let name_os = entry.file_name();
        let sys_name = name_os.to_string_lossy().into_owned();

        // Skip interfaces and root hubs.
        if sys_name.contains(':') || sys_name.starts_with("usb") {
            continue;
        }
        let dev_dir = entry.path();
        if !dev_dir.is_dir() {
            continue;
        }

        let (Some(vendor_id), Some(product_id)) = (
            read_hex_u16(&dev_dir.join("idVendor")),
            read_hex_u16(&dev_dir.join("idProduct")),
        ) else {
            continue;
        };

        let dev_class_code = read_hex_u8(&dev_dir.join("bDeviceClass")).unwrap_or(0);
        if dev_class_code == 0x09 {
            continue;
        }

        let ifaces = device_interfaces(sys_root, &dev_dir, &sys_name);
        let first_iface = ifaces.first();

        let class = if dev_class_code == 0 {
            first_iface
                .and_then(|iface| read_hex_u8(&iface.join("bInterfaceClass")))
                .map(UsbClass::from_code)
                .unwrap_or(UsbClass::Other)
        } else {
            UsbClass::from_code(dev_class_code)
        };

        let linux_driver = first_iface
            .and_then(|iface| fs::read_link(iface.join("driver")).ok())
            .and_then(|target| target.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();

        let manufacturer = read_trimmed(&dev_dir.join("manufacturer"));
        let product = read_trimmed(&dev_dir.join("product"));
        let serial = read_trimmed(&dev_dir.join("serial"));
        let speed_mbps = parse_speed_mbps(&read_trimmed(&dev_dir.join("speed")));

        devices.push(UsbDevice {
            sys_name,
            vendor_id,
            product_id,
            manufacturer,
            product,
            serial,
            speed_mbps,
            class,
            linux_driver,
        });
    }

    devices.sort_by(|a, b| {
        a.manufacturer
            .to_lowercase()
            .cmp(&b.manufacturer.to_lowercase())
            .then_with(|| a.product.to_lowercase().cmp(&b.product.to_lowercase()))
            .then_with(|| a.sys_name.cmp(&b.sys_name))
    });
    devices
}

pub(crate) fn decode_inf_text(bytes: &[u8]) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

/// Finds `*.inf` files in `inf_dir` (case-insensitive filename and content match) that reference
/// `USB\VID_xxxx&PID_yyyy` for the given device.
pub fn windows_driver_infs(inf_dir: &Path, vendor_id: u16, product_id: u16) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(inf_dir) else {
        return Vec::new();
    };
    let needle = format!("usb\\vid_{vendor_id:04x}&pid_{product_id:04x}");
    let mut matches = Vec::new();

    for entry in rd.flatten() {
        let path = entry.path();
        let is_inf = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("inf"));
        if !is_inf || !path.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let text = decode_inf_text(&bytes);
        if text.to_ascii_lowercase().contains(&needle) {
            matches.push(path);
        }
    }

    matches.sort();
    matches
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[test]
    fn lists_devices_skips_hubs_and_reads_interface_class_and_driver() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        // Root hub (must be skipped).
        write_file(&root.join("usb1/idVendor"), "1d6b\n");
        write_file(&root.join("usb1/idProduct"), "0002\n");
        write_file(&root.join("usb1/bDeviceClass"), "09\n");

        // External USB hub (must be skipped by bDeviceClass == 09).
        write_file(&root.join("1-1/idVendor"), "05e3\n");
        write_file(&root.join("1-1/idProduct"), "0608\n");
        write_file(&root.join("1-1/bDeviceClass"), "09\n");
        write_file(&root.join("1-1/manufacturer"), "Genesys Logic\n");
        write_file(&root.join("1-1/product"), "USB2.0 Hub\n");

        // HID mouse with bDeviceClass == 00 and interface class 03 + driver usbhid.
        let mouse = root.join("1-2");
        write_file(&mouse.join("idVendor"), "1532\n");
        write_file(&mouse.join("idProduct"), "0084\n");
        write_file(&mouse.join("bDeviceClass"), "00\n");
        write_file(&mouse.join("manufacturer"), "Razer\n");
        write_file(&mouse.join("product"), "DeathAdder V2\n");
        write_file(&mouse.join("serial"), "RZ12345\n");
        write_file(&mouse.join("speed"), "12\n");
        let mouse_if0 = mouse.join("1-2:1.0");
        write_file(&mouse_if0.join("bInterfaceClass"), "03\n");
        let fake_drv = root.join("_drivers/usbhid");
        fs::create_dir_all(&fake_drv).unwrap();
        symlink(&fake_drv, mouse_if0.join("driver")).unwrap();

        // USB flash drive (Mass Storage 08, speed 5000).
        let flash = root.join("3-1.4");
        write_file(&flash.join("idVendor"), "0781\n");
        write_file(&flash.join("idProduct"), "5583\n");
        write_file(&flash.join("bDeviceClass"), "00\n");
        write_file(&flash.join("manufacturer"), "SanDisk\n");
        write_file(&flash.join("product"), "Ultra Fit\n");
        write_file(&flash.join("serial"), "SD999\n");
        write_file(&flash.join("speed"), "5000\n");
        let flash_if0 = flash.join("3-1.4:1.0");
        write_file(&flash_if0.join("bInterfaceClass"), "08\n");
        let fake_storage = root.join("_drivers/usb-storage");
        fs::create_dir_all(&fake_storage).unwrap();
        symlink(&fake_storage, flash_if0.join("driver")).unwrap();

        // Low-speed HID device (speed 1.5 -> 1, no driver).
        let low = root.join("2-1");
        write_file(&low.join("idVendor"), "046d\n");
        write_file(&low.join("idProduct"), "c077\n");
        write_file(&low.join("bDeviceClass"), "00\n");
        write_file(&low.join("manufacturer"), "Logitech\n");
        write_file(&low.join("product"), "Optical Mouse\n");
        write_file(&low.join("speed"), "1.5\n");
        write_file(&low.join("2-1:1.0/bInterfaceClass"), "03\n");

        // Top-level interface entry (must be skipped).
        write_file(&root.join("1-2:1.0/bInterfaceClass"), "03\n");

        let list = list_devices(root);
        assert_eq!(list.len(), 3);

        // Sorted by manufacturer: Logitech, Razer, SanDisk.
        assert_eq!(list[0].manufacturer, "Logitech");
        assert_eq!(list[0].product, "Optical Mouse");
        assert_eq!(list[0].speed_mbps, 1);
        assert_eq!(list[0].class, UsbClass::Hid);
        assert_eq!(list[0].linux_driver, "");

        assert_eq!(list[1].sys_name, "1-2");
        assert_eq!(list[1].vendor_id, 0x1532);
        assert_eq!(list[1].product_id, 0x0084);
        assert_eq!(list[1].manufacturer, "Razer");
        assert_eq!(list[1].product, "DeathAdder V2");
        assert_eq!(list[1].serial, "RZ12345");
        assert_eq!(list[1].speed_mbps, 12);
        assert_eq!(list[1].class, UsbClass::Hid);
        assert_eq!(list[1].linux_driver, "usbhid");

        assert_eq!(list[2].sys_name, "3-1.4");
        assert_eq!(list[2].vendor_id, 0x0781);
        assert_eq!(list[2].product_id, 0x5583);
        assert_eq!(list[2].manufacturer, "SanDisk");
        assert_eq!(list[2].product, "Ultra Fit");
        assert_eq!(list[2].speed_mbps, 5000);
        assert_eq!(list[2].class, UsbClass::Storage);
        assert_eq!(list[2].linux_driver, "usb-storage");
    }

    #[test]
    fn finds_matching_windows_driver_infs_case_insensitively() {
        let tmp = tempfile::tempdir().unwrap();
        let inf_dir = tmp.path();

        write_file(
            &inf_dir.join("RazerMouse.INF"),
            "[Razer.NTamd64]\n%DeviceDesc% = Razer_Inst, USB\\Vid_1532&Pid_0084&MI_00\n",
        );
        write_file(
            &inf_dir.join("other.inf"),
            "[Other]\n%Desc% = Inst, USB\\VID_046D&PID_C077\n",
        );
        write_file(
            &inf_dir.join("readme.txt"),
            "USB\\VID_1532&PID_0084\n",
        );

        // Also verify UTF-16LE INF support.
        let utf16_text = "[Device]\r\n%D% = Inst, USB\\VID_1532&PID_0084\r\n";
        let mut utf16_bytes = vec![0xFFu8, 0xFE];
        for unit in utf16_text.encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(inf_dir.join("oem1.inf"), utf16_bytes).unwrap();

        let found = windows_driver_infs(inf_dir, 0x1532, 0x0084);
        assert_eq!(found.len(), 2);
        assert!(found.contains(&inf_dir.join("RazerMouse.INF")));
        assert!(found.contains(&inf_dir.join("oem1.inf")));

        assert!(windows_driver_infs(inf_dir, 0x1532, 0x9999).is_empty());
        assert!(windows_driver_infs(&inf_dir.join("missing"), 0x1532, 0x0084).is_empty());
    }
}
