//! The touch screen and the buttons read straight from the kernel, for programs that run before
//! the desktop: Favor Boot and the picture at the start.

use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
pub const EV_ABS: u16 = 3;
pub const ABS_MT_SLOT: u16 = 47;
pub const ABS_MT_POSITION_X: u16 = 53;
pub const ABS_MT_POSITION_Y: u16 = 54;
pub const ABS_MT_TRACKING_ID: u16 = 57;
pub const KEY_VOLUMEDOWN: u16 = 114;
pub const KEY_VOLUMEUP: u16 = 115;
pub const KEY_POWER: u16 = 116;

/// The finger that came first, in parts of the screen; the others change nothing while it is down.
#[derive(Default)]
pub struct Finger {
    slot: i32,
    /// Its place among the fingers: not every touch screen starts from the first one.
    mine: Option<i32>,
    pub down: bool,
    pub was: bool,
    pub at: (f32, f32),
    range: [(i32, i32); 2],
}

impl Finger {
    /// `true` when a whole report has come.
    pub fn take(&mut self, kind: u16, code: u16, value: i32) -> bool {
        let part = |(a, b): (i32, i32)| ((value - a) as f32 / (b - a).max(1) as f32).clamp(0.0, 1.0);
        match (kind, code) {
            (EV_ABS, ABS_MT_SLOT) => self.slot = value,
            (EV_ABS, ABS_MT_TRACKING_ID) if self.mine.is_none() && value >= 0 => (self.mine, self.down) = (Some(self.slot), true),
            (EV_ABS, _) if self.mine != Some(self.slot) => {}
            (EV_ABS, ABS_MT_TRACKING_ID) if value < 0 => (self.mine, self.down) = (None, false),
            (EV_ABS, ABS_MT_POSITION_X) => self.at.0 = part(self.range[0]),
            (EV_ABS, ABS_MT_POSITION_Y) => self.at.1 = part(self.range[1]),
            (EV_SYN, 0) => return true,
            _ => {}
        }
        false
    }
}

pub struct Input {
    pub file: File,
    name: PathBuf,
    pub finger: Finger,
}

fn abs_range(f: &File, axis: u16) -> Option<(i32, i32)> {
    let mut info = [0i32; 6];
    // SAFETY: EVIOCGABS(axis) writes struct input_absinfo, six ints.
    let ok = unsafe { libc::ioctl(f.as_raw_fd(), (0x8018_4540u32 + u32::from(axis)) as _, info.as_mut_ptr()) } == 0;
    (ok && info[2] > info[1]).then_some((info[1], info[2]))
}

/// Drivers of the touch screen may come later than the program.
pub fn inputs(known: &mut Vec<Input>) {
    for e in fs::read_dir("/dev/input").into_iter().flatten().flatten() {
        let name = e.path();
        if !e.file_name().to_string_lossy().starts_with("event") || known.iter().any(|i| i.name == name) {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&name) else { continue };
        let finger = Finger {
            range: [abs_range(&file, ABS_MT_POSITION_X).unwrap_or_default(), abs_range(&file, ABS_MT_POSITION_Y).unwrap_or_default()],
            ..Finger::default()
        };
        known.push(Input { file, name, finger });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_finger_is_followed_in_parts_of_the_screen() {
        let mut f = Finger { range: [(0, 1000), (0, 2000)], ..Finger::default() };
        for (k, c, v) in [(EV_ABS, ABS_MT_TRACKING_ID, 5), (EV_ABS, ABS_MT_POSITION_X, 500), (EV_ABS, ABS_MT_POSITION_Y, 500)] {
            assert!(!f.take(k, c, v));
        }
        assert!(f.take(EV_SYN, 0, 0) && f.down);
        assert_eq!(f.at, (0.5, 0.25));
        // The second finger changes nothing.
        for (c, v) in [(ABS_MT_SLOT, 1), (ABS_MT_TRACKING_ID, 6), (ABS_MT_POSITION_X, 10), (ABS_MT_TRACKING_ID, -1), (ABS_MT_SLOT, 0)] {
            f.take(EV_ABS, c, v);
        }
        assert!(f.down && f.at.0 == 0.5);
        f.take(EV_ABS, ABS_MT_TRACKING_ID, -1);
        assert!(!f.down);
        // The first one may have any place.
        for (c, v) in [(ABS_MT_SLOT, 5), (ABS_MT_TRACKING_ID, 7), (ABS_MT_POSITION_X, 250)] {
            f.take(EV_ABS, c, v);
        }
        assert!(f.down && f.at.0 == 0.25);
        f.take(EV_ABS, ABS_MT_TRACKING_ID, -1);
        assert!(!f.down);
    }
}
