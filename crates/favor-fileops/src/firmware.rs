//! Partitions an Android phone or tablet keeps for itself: boot stages, modem, calibration and
//! factory data. FavorOS may run on such a device from a card or from a partition of its own, and
//! sees them all. Writing to them, even by mounting or `fsck`, can break the device for good.

use std::process::{Command, Stdio};

/// Names found on Android devices only. One alone may be a coincidence, so a drive needs two.
const MARKS: &[&str] = &[
    "super", "userdata", "metadata", "persist", "frp", "vbmeta", "vbmeta_system", "vbmeta_vendor", "dtbo", "init_boot", "vendor_boot",
    "vendor_kernel_boot", "pvmfw", "modem", "modemst1", "modemst2", "fsg", "fsc", "xbl", "xbl_config", "sbl1", "abl", "aop", "tz", "hyp",
    "keymaster", "keymint", "keystore", "devcfg", "devinfo", "bluetooth", "dsp", "cdt", "ddr", "apdp", "qupfw", "cpucp", "uefisecapp", "imagefv",
    "multiimgoem", "multiimgqti", "preloader", "lk", "tee", "nvram", "nvdata", "nvcfg", "protect1", "protect2", "proinfo", "seccfg", "md1img",
    "scp", "sspm", "efs", "sec_efs", "radio", "bootloader", "trustzone",
];

/// Too common elsewhere to tell an Android drive, but the device's own on one.
const ORDINARY: &[&str] = &["boot", "recovery", "misc", "cache", "system", "system_ext", "vendor", "product", "odm", "oem", "logo", "splash", "logfs", "logdump"];

/// Partition types people's own Linux systems have: the general one, home, server data and the
/// root and `/usr` of 64-bit ARM.
const PEOPLES: &[&str] = &[
    "0fc63daf-8483-4772-8e79-3d69d8477de4",
    "933ac7e1-2eb4-4f13-b844-0e14e2aef915",
    "3b8f8425-20e0-4f3b-907f-1a25a76f98e8",
    "b921b045-1df0-41c3-af44-4c6f280d3fae",
    "b0e01050-ee5f-4390-949a-9101b17104e9",
];

/// The name without the slot: `boot_a` → `boot`.
fn base(name: &str) -> String {
    let n = name.trim().to_ascii_lowercase();
    n.strip_suffix("_a").or_else(|| n.strip_suffix("_b")).map(str::to_string).unwrap_or(n)
}

/// The drive with partitions of these names is the built-in storage of an Android device.
pub fn android_drive<'a>(names: impl IntoIterator<Item = &'a str>) -> bool {
    let mut found: Vec<String> = Vec::new();
    for b in names.into_iter().map(base) {
        if MARKS.contains(&b.as_str()) && !found.contains(&b) {
            found.push(b);
        }
    }
    found.len() >= 2
}

/// A partition of an Android drive (`android_drive`) that belongs to the device, not to a system
/// somebody installed beside Android. `kind`: the type from the partition table.
pub fn devices_own(name: &str, kind: &str) -> bool {
    let b = base(name);
    MARKS.contains(&b.as_str()) || ORDINARY.contains(&b.as_str()) || !PEOPLES.contains(&kind.trim().to_ascii_lowercase().as_str())
}

/// `/dev/sde6` is such a partition.
pub fn is_firmware(dev: &str) -> bool {
    let lsblk = |args: &[&str], dev: &str| {
        let out = Command::new("lsblk").args(args).arg(dev).stdin(Stdio::null()).stderr(Stdio::null()).output();
        out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
    };
    let parent = lsblk(&["-dnro", "PKNAME"], dev);
    if parent.trim().is_empty() {
        return false;
    }
    let names = lsblk(&["-nro", "PARTLABEL"], &format!("/dev/{}", parent.trim()));
    android_drive(names.lines()) && devices_own(&lsblk(&["-dnro", "PARTLABEL"], dev), &lsblk(&["-dnro", "PARTTYPE"], dev))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";
    const WINDOWS_DATA: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";

    #[test]
    fn drives_of_android_devices() {
        // Every drive a Qualcomm tablet shows.
        assert!(android_drive(["oemowninfo", "ssd", "persist", "misc", "super", "metadata", "userdata", "baldur-root"]));
        assert!(android_drive(["xbl_a", "xbl_config_a", "multiimgqti_a"]));
        assert!(android_drive(["ALIGN_TO_128K_1", "cdt", "ddr"]));
        assert!(android_drive(["ALIGN_TO_128K_2", "modemst1", "modemst2", "fsg"]));
        // MediaTek.
        assert!(android_drive(["proinfo", "nvram", "protect1", "lk"]));
    }

    #[test]
    fn drives_of_computers() {
        assert!(!android_drive(["EFI system partition", "Microsoft reserved partition", "Basic data partition", ""]));
        assert!(!android_drive(["boot", "recovery", "system", "misc"]));
        // The two slots of one name are one sign.
        assert!(!android_drive(["modem_a", "modem_b"]));
        assert!(!android_drive([]));
    }

    #[test]
    fn a_system_installed_beside_android_stays_the_persons() {
        assert!(!devices_own("baldur-root", LINUX));
        assert!(!devices_own("ubuntu", &LINUX.to_uppercase()));
        assert!(devices_own("persist", "6c95e238-e343-4ba8-b489-8681ed22ad0b"));
        // Some devices give every partition a general type.
        assert!(devices_own("modem_a", LINUX));
        assert!(devices_own("logfs", LINUX));
        assert!(devices_own("spunvm", WINDOWS_DATA));
        assert!(devices_own("qmcs", ""));
    }
}
