//! The PC's gamepads for Android. Its window service (`gamepads.cpp`) alone may open them, in
//! `/dev/favor-pads`; the one gamepad Android programs see is made by that service and gets a node
//! in Android's `/dev/input`.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Android's number for the group of its input devices.
const AID_INPUT: u32 = 1004;
/// The gamepad the window service makes.
const OWN: &str = "FavorOS Gamepad";
const BTN_SOUTH: usize = 0x130;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pad {
    Real,
    Own,
}

/// A bit of a sysfs capability line: words of 64 bits in hex, the highest first.
fn has_bit(caps: &str, bit: usize) -> bool {
    let word = caps.split_whitespace().rev().nth(bit / 64).and_then(|w| u64::from_str_radix(w, 16).ok());
    word.is_some_and(|w| w & (1 << (bit % 64)) != 0)
}

/// Gamepads among the PC's input devices (`/sys/class/input`).
fn pads(sys: &Path) -> BTreeMap<String, Pad> {
    let names = fs::read_dir(sys).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned());
    let read = |n: &str, what: &str| fs::read_to_string(sys.join(n).join("device").join(what)).unwrap_or_default();
    names
        .filter(|n| n.starts_with("event") && has_bit(&read(n, "capabilities/key"), BTN_SOUTH))
        .map(|n| {
            let own = read(&n, "name").trim() == OWN;
            (n, if own { Pad::Own } else { Pad::Real })
        })
        .collect()
}

fn sync(sys: &Path, dev: &Path, inside: &Path, own: &mut Vec<String>) {
    let have = pads(sys);
    let of = |kind: Pad| have.iter().filter(move |(_, k)| **k == kind).map(|(n, _)| n.clone()).collect::<Vec<_>>();
    let number = |p: PathBuf| fs::metadata(p).map(|m| m.rdev()).ok();
    let real = of(Pad::Real);
    let shelf = inside.join("favor-pads");
    for e in fs::read_dir(&shelf).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !real.contains(&name) || number(dev.join(&name)) != number(e.path()) {
            let _ = fs::remove_file(e.path());
        }
    }
    for n in real.iter().filter(|n| !shelf.join(n).exists()) {
        crate::cameras::make(&dev.join(n), &shelf.join(n), AID_INPUT);
    }
    let input = inside.join("input");
    let mine = of(Pad::Own);
    for gone in own.iter().filter(|n| !mine.contains(n)) {
        let _ = fs::remove_file(input.join(gone));
    }
    for n in mine.iter().filter(|n| number(dev.join(n)) != number(input.join(n))) {
        let _ = fs::remove_file(input.join(n));
        crate::cameras::make(&dev.join(n), &input.join(n), AID_INPUT);
    }
    *own = mine;
}

/// The folder has to be there before Android starts: the window service watches it.
pub fn prepare(inside: &Path) {
    let shelf = inside.join("favor-pads");
    let _ = fs::create_dir_all(&shelf);
    let _ = std::os::unix::fs::chown(&shelf, Some(0), Some(AID_INPUT));
    let _ = fs::set_permissions(&shelf, fs::Permissions::from_mode(0o750));
}

/// Follows gamepads plugged in and out for as long as the bridge runs.
pub fn follow(inside: PathBuf) {
    std::thread::spawn(move || {
        let (sys, dev) = (Path::new("/sys/class/input"), Path::new("/dev/input"));
        // SAFETY: a descriptor of our own, a constant path, a buffer of the length said.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 || unsafe { libc::inotify_add_watch(fd, c"/dev/input".as_ptr(), libc::IN_CREATE | libc::IN_DELETE) } < 0 {
            return;
        }
        let mut own = Vec::new();
        sync(sys, dev, &inside, &mut own);
        let mut buf = [0u8; 4096];
        while unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {
            std::thread::sleep(Duration::from_millis(150));
            sync(sys, dev, &inside, &mut own);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gamepads_are_told_from_the_rest() {
        let sys = tempfile::tempdir().unwrap();
        for (n, name, keys) in [
            ("event3", "Xbox Wireless Controller", "7cdb000000000000 0 0 0 0"),
            ("event4", "AT keyboard", "402000000 3803078f800d001 feffffdfffefffff fffffffffffffffe"),
            ("event9", OWN, "7cdb000000000000 0 0 0 0"),
            ("mouse1", "Mouse", "7cdb000000000000 0 0 0 0"),
        ] {
            let d = sys.path().join(n).join("device/capabilities");
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("key"), keys).unwrap();
            fs::write(sys.path().join(n).join("device/name"), format!("{name}\n")).unwrap();
        }
        assert_eq!(pads(sys.path()), BTreeMap::from([("event3".into(), Pad::Real), ("event9".into(), Pad::Own)]));
    }
}
