//! The screen of `/dev/fb0` before there is a desktop.

use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::path::Path;

/// Words of `fb_var_screeninfo` (<linux/fb.h>) and the place of `activate` among them.
const WORDS: usize = 40;
const ACTIVATE: usize = 21;
const FB_ACTIVATE_FORCE: u32 = 128;

/// There are screens, and none of them shows anything yet.
fn all_off(drm: &Path) -> bool {
    let said: Vec<String> = fs::read_dir(drm).into_iter().flatten().flatten().filter_map(|e| fs::read_to_string(e.path().join("enabled")).ok()).collect();
    !said.is_empty() && said.iter().all(|s| s.trim() != "enabled")
}

/// Switches the screen on when nobody has. The kernel does it with its text console, which a quiet
/// start keeps away from the first terminal (`fbcon=vc:2-6`): what is drawn would stay in memory.
/// A screen that shows something already is left as it is.
pub fn switch_on(fb: &File) {
    if !all_off(Path::new("/sys/class/drm")) {
        return;
    }
    let mut var = [0u32; WORDS];
    // SAFETY: FBIOGET_VSCREENINFO fills and FBIOPUT_VSCREENINFO reads these 160 bytes.
    unsafe {
        if libc::ioctl(fb.as_raw_fd(), 0x4600 as _, var.as_mut_ptr()) != 0 {
            return;
        }
        var[ACTIVATE] = FB_ACTIVATE_FORCE;
        if libc::ioctl(fb.as_raw_fd(), 0x4601 as _, var.as_mut_ptr()) != 0 {
            eprintln!("/dev/fb0: {}", std::io::Error::last_os_error());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_dark_device_is_switched_on() {
        let d = std::env::temp_dir().join(format!("favor-fbdev-{}", std::process::id()));
        assert!(!all_off(&d), "no screens at all");
        for (name, on) in [("card0-DSI-1", "disabled\n"), ("card0-Writeback-1", "disabled\n")] {
            fs::create_dir_all(d.join(name)).unwrap();
            fs::write(d.join(name).join("enabled"), on).unwrap();
        }
        fs::create_dir_all(d.join("card0")).unwrap();
        assert!(all_off(&d));
        fs::write(d.join("card0-DSI-1/enabled"), "enabled\n").unwrap();
        assert!(!all_off(&d));
        fs::remove_dir_all(&d).unwrap();
    }
}
