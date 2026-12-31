//! Names that depend on the processor architecture. One source tree builds the x86_64 image and
//! the arm64 image; nothing else in the code may spell a library directory or a package
//! architecture out.

/// Flatpak, rpm, Arch and `uname -m` name.
#[cfg(target_arch = "x86_64")]
pub const ARCH: &str = "x86_64";
#[cfg(target_arch = "aarch64")]
pub const ARCH: &str = "aarch64";

/// Debian, Ubuntu and LXC image name.
#[cfg(target_arch = "x86_64")]
pub const DEB_ARCH: &str = "amd64";
#[cfg(target_arch = "aarch64")]
pub const DEB_ARCH: &str = "arm64";

/// System libraries (Debian multiarch directory).
#[cfg(target_arch = "x86_64")]
pub const LIB_DIR: &str = "/usr/lib/x86_64-linux-gnu";
#[cfg(target_arch = "aarch64")]
pub const LIB_DIR: &str = "/usr/lib/aarch64-linux-gnu";

/// The same directory inside another root (a distribution box).
#[cfg(target_arch = "x86_64")]
pub const LIB_DIR_REL: &str = "usr/lib/x86_64-linux-gnu";
#[cfg(target_arch = "aarch64")]
pub const LIB_DIR_REL: &str = "usr/lib/aarch64-linux-gnu";

/// GIO modules (TLS for GLib programs).
#[cfg(target_arch = "x86_64")]
pub const GIO_MODULES: &str = "/usr/lib/x86_64-linux-gnu/gio/modules";
#[cfg(target_arch = "aarch64")]
pub const GIO_MODULES: &str = "/usr/lib/aarch64-linux-gnu/gio/modules";

/// Boot loader file UEFI firmware starts from `EFI/BOOT`.
#[cfg(target_arch = "x86_64")]
pub const EFI_BOOT_FILE: &str = "BOOTX64.EFI";
#[cfg(target_arch = "aarch64")]
pub const EFI_BOOT_FILE: &str = "BOOTAA64.EFI";

/// Serial console of PCs (x86_64) and of arm64 virtual machines and servers.
#[cfg(target_arch = "x86_64")]
pub const SERIAL_TTY: &str = "ttyS0";
#[cfg(target_arch = "aarch64")]
pub const SERIAL_TTY: &str = "ttyAMA0";

/// Update manifest on the update server; x86_64 keeps the path older versions read.
#[cfg(target_arch = "x86_64")]
pub const UPDATE_MANIFEST: &str = "updates/latest.json";
#[cfg(target_arch = "aarch64")]
pub const UPDATE_MANIFEST: &str = "updates/arm64/latest.json";

/// The translator of Linux programs for PCs (FEX), on ARM devices: `os-builder/arm64/build-fex-linux.sh`.
/// favor-init tells the kernel to start such programs through it; their libraries are in boxes of
/// their own (favor-box), whose names begin with `x86`.
pub const TRANSLATOR: &str = "/usr/lib/favoros/x86";

pub fn translator() -> bool {
    cfg!(target_arch = "aarch64") && std::path::Path::new(TRANSLATOR).join("FEX").exists()
}

/// An Adreno GPU (phones, tablets, Snapdragon laptops) described by the device tree.
pub fn has_adreno(platform_devices: &std::path::Path) -> bool {
    std::fs::read_dir(platform_devices).into_iter().flatten().flatten().any(|e| {
        std::fs::read(e.path().join("of_node/compatible")).is_ok_and(|c| c.split(|b| *b == 0).any(|s| s.starts_with(b"qcom,adreno-")))
    })
}

/// A program (an AppImage is one too) for PCs: x86-64 or x86.
pub fn program_is_for_pc(path: &std::path::Path) -> bool {
    use std::io::Read;
    let mut h = [0u8; 20];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut h)).is_ok()
        && &h[..4] == b"\x7fELF"
        && [3, 62].contains(&u16::from_le_bytes([h[18], h[19]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directories_match_the_architecture() {
        assert_eq!(ARCH, std::env::consts::ARCH);
        assert_eq!(LIB_DIR, format!("/usr/lib/{ARCH}-linux-gnu"));
        assert_eq!(format!("/{LIB_DIR_REL}"), LIB_DIR);
        assert_eq!(GIO_MODULES, format!("{LIB_DIR}/gio/modules"));
    }
}
