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
