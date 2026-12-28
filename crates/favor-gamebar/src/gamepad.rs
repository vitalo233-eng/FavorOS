//! Gamepad input for Favor Game Bar (Linux evdev).
//!
//! * Guide / Xbox / PS button (`BTN_MODE`) toggles the bar.
//! * While the bar is open: LB/RB or D-pad left/right switch tabs, A confirms, B closes, and
//!   the controllers are grabbed (`EVIOCGRAB`) so the game does not react to those presses.
//!
//! Controllers are recognised by their capabilities (they report `BTN_SOUTH`/`BTN_GAMEPAD`),
//! not by name. New controllers are picked up every few seconds.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_MODE: u16 = 0x13c;
const BTN_DPAD_LEFT: u16 = 0x222;
const BTN_DPAD_RIGHT: u16 = 0x223;
const ABS_HAT0X: u16 = 0x10;

/// High-level Game Bar navigation actions decoded from raw `evdev` events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamepadAction {
    ToggleOverlay,
    PrevTab,
    NextTab,
    Confirm,
    Close,
    /// Any button, while a key of a layout is being chosen.
    Button(u16),
}

/// Decodes one 24-byte Linux 64-bit `struct input_event` (`timeval` 16B + `type` 2B + `code` 2B + `value` 4B).
pub fn decode_input_event(raw: &[u8; 24]) -> Option<GamepadAction> {
    let ev_type = u16::from_ne_bytes([raw[16], raw[17]]);
    let code = u16::from_ne_bytes([raw[18], raw[19]]);
    let value = i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]);
    match (ev_type, code, value) {
        (EV_KEY, BTN_MODE, 1) => Some(GamepadAction::ToggleOverlay),
        (EV_KEY, BTN_TL | BTN_DPAD_LEFT, 1) | (EV_ABS, ABS_HAT0X, -1) => Some(GamepadAction::PrevTab),
        (EV_KEY, BTN_TR | BTN_DPAD_RIGHT, 1) | (EV_ABS, ABS_HAT0X, 1) => Some(GamepadAction::NextTab),
        (EV_KEY, BTN_SOUTH, 1) => Some(GamepadAction::Confirm),
        (EV_KEY, BTN_EAST, 1) => Some(GamepadAction::Close),
        _ => None,
    }
}

/// The button pressed, by its code; the cross and the triggers count as buttons.
fn button_of(raw: &[u8; 24], file: &File) -> Option<u16> {
    let ev_type = u16::from_ne_bytes([raw[16], raw[17]]);
    let code = u16::from_ne_bytes([raw[18], raw[19]]);
    let value = i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]);
    const TRIGGERS: [(u16, u16); 4] = [(0x02, 0x138), (0x05, 0x139), (0x0a, 0x138), (0x09, 0x139)];
    match (ev_type, code, value) {
        (EV_KEY, BTN_MODE, _) => None,
        (EV_KEY, BTN_SOUTH..=0x22f, 1) => Some(code),
        (EV_ABS, ABS_HAT0X, -1) => Some(BTN_DPAD_LEFT),
        (EV_ABS, ABS_HAT0X, 1) => Some(BTN_DPAD_RIGHT),
        (EV_ABS, 0x11, -1) => Some(0x220),
        (EV_ABS, 0x11, 1) => Some(0x221),
        (EV_ABS, _, v) => {
            let (_, button) = TRIGGERS.iter().find(|(a, _)| *a == code)?;
            // Without a second pair of stick axes Z and RZ are the right stick, not triggers.
            if code < 0x09 && axis_max(file, 0x03).is_none() {
                return None;
            }
            (v * 10 > axis_max(file, code)? * 6).then_some(*button)
        }
        _ => None,
    }
}

/// The largest value of an axis; none when the controller has no such axis.
fn axis_max(file: &File, code: u16) -> Option<i32> {
    let mut info = [0i32; 6];
    // `EVIOCGABS(code)`.
    let req = (2u64 << 30) | (24 << 16) | (0x45 << 8) | (0x40 + u64::from(code));
    // SAFETY: the call writes one `struct input_absinfo`, six 32-bit numbers.
    let ok = unsafe { libc::ioctl(file.as_raw_fd(), req as _, info.as_mut_ptr()) } >= 0;
    (ok && info[2] > info[1]).then_some(info[2])
}

/// `EVIOCGBIT(EV_KEY, len)`.
const fn eviocgbit_key(len: usize) -> u64 {
    (2u64 << 30) | ((len as u64) << 16) | (0x45 << 8) | (0x20 + EV_KEY as u64)
}
/// `EVIOCGRAB`.
const EVIOCGRAB: u64 = 0x4004_4590;

/// True when the device reports gamepad buttons.
fn is_gamepad(file: &File) -> bool {
    let mut bits = [0u8; 0x300 / 8];
    // SAFETY: EVIOCGBIT writes at most `bits.len()` bytes into the buffer.
    let n = unsafe { libc::ioctl(file.as_raw_fd(), eviocgbit_key(bits.len()) as _, bits.as_mut_ptr()) };
    if n <= 0 {
        return false;
    }
    let has = |code: u16| bits.get(code as usize / 8).is_some_and(|b| b & (1 << (code % 8)) != 0);
    has(BTN_SOUTH) && (has(BTN_MODE) || has(BTN_TL) || has(BTN_EAST))
}

fn set_grab(file: &File, grab: bool) {
    // SAFETY: EVIOCGRAB takes an int argument by value.
    unsafe {
        libc::ioctl(file.as_raw_fd(), EVIOCGRAB as _, libc::c_int::from(grab));
    }
}

/// Opens controllers not yet in `devices`.
fn scan(devices: &mut HashMap<PathBuf, File>, grabbed: bool) {
    let Ok(entries) = fs::read_dir("/dev/input") else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if devices.contains_key(&path) || !entry.file_name().to_string_lossy().starts_with("event") {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&path) else {
            continue;
        };
        if is_gamepad(&file) {
            if grabbed {
                set_grab(&file, true);
            }
            devices.insert(path, file);
        }
    }
}

/// Starts the controller thread. `grab` mirrors "bar is open"; `enabled` is the Guide-button
/// setting; while `choosing` every button is reported as it is; `wake` nudges the UI loop after an action was sent.
pub fn spawn_gamepad_listener(
    tx: Sender<GamepadAction>,
    grab: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    choosing: Arc<AtomicBool>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    thread::Builder::new()
        .name("gamebar-pad".into())
        .spawn(move || {
            let mut devices: HashMap<PathBuf, File> = HashMap::new();
            let mut grabbed = false;
            let mut last_scan = Instant::now() - Duration::from_secs(60);
            let mut buf = [0u8; 24];
            loop {
                if last_scan.elapsed() >= Duration::from_secs(3) {
                    scan(&mut devices, grabbed);
                    last_scan = Instant::now();
                }
                let want = grab.load(Ordering::Relaxed);
                if want != grabbed {
                    for f in devices.values() {
                        set_grab(f, want);
                    }
                    grabbed = want;
                }
                if devices.is_empty() {
                    thread::sleep(Duration::from_millis(500));
                    continue;
                }
                let paths: Vec<PathBuf> = devices.keys().cloned().collect();
                let mut fds: Vec<libc::pollfd> = paths
                    .iter()
                    .map(|p| libc::pollfd { fd: devices[p].as_raw_fd(), events: libc::POLLIN, revents: 0 })
                    .collect();
                // SAFETY: poll(2) on descriptors owned by `devices`, which outlive the call.
                let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 200) };
                if n <= 0 {
                    continue;
                }
                let mut gone = Vec::new();
                for (pfd, path) in fds.iter().zip(paths.iter()) {
                    if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                        gone.push(path.clone());
                        continue;
                    }
                    if pfd.revents & libc::POLLIN == 0 {
                        continue;
                    }
                    let Some(file) = devices.get_mut(path) else { continue };
                    loop {
                        match file.read(&mut buf) {
                            Ok(24) => {
                                if choosing.load(Ordering::Relaxed) {
                                    if let Some(b) = button_of(&buf, file) {
                                        if tx.send(GamepadAction::Button(b)).is_err() {
                                            return;
                                        }
                                        wake();
                                    }
                                    continue;
                                }
                                if !enabled.load(Ordering::Relaxed) {
                                    continue;
                                }
                                if let Some(action) = decode_input_event(&buf) {
                                    if tx.send(action).is_err() {
                                        return;
                                    }
                                    wake();
                                }
                            }
                            Ok(0) => {
                                gone.push(path.clone());
                                break;
                            }
                            Ok(_) => continue,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(_) => {
                                gone.push(path.clone());
                                break;
                            }
                        }
                    }
                }
                for p in gone {
                    devices.remove(&p);
                }
            }
        })
        .ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_event(ev_type: u16, code: u16, value: i32) -> [u8; 24] {
        let mut buf = [0u8; 24];
        buf[16..18].copy_from_slice(&ev_type.to_ne_bytes());
        buf[18..20].copy_from_slice(&code.to_ne_bytes());
        buf[20..24].copy_from_slice(&value.to_ne_bytes());
        buf
    }

    #[test]
    fn decodes_guide_and_nav_buttons() {
        assert_eq!(decode_input_event(&make_event(EV_KEY, BTN_MODE, 1)), Some(GamepadAction::ToggleOverlay));
        // Key release (`value == 0`) must be ignored.
        assert_eq!(decode_input_event(&make_event(EV_KEY, BTN_MODE, 0)), None);
        assert_eq!(decode_input_event(&make_event(EV_KEY, BTN_TR, 1)), Some(GamepadAction::NextTab));
        assert_eq!(decode_input_event(&make_event(EV_KEY, BTN_EAST, 1)), Some(GamepadAction::Close));
        assert_eq!(decode_input_event(&make_event(EV_KEY, BTN_SOUTH, 1)), Some(GamepadAction::Confirm));
    }

    #[test]
    fn dpad_hat_switches_tabs() {
        assert_eq!(decode_input_event(&make_event(EV_ABS, ABS_HAT0X, -1)), Some(GamepadAction::PrevTab));
        assert_eq!(decode_input_event(&make_event(EV_ABS, ABS_HAT0X, 1)), Some(GamepadAction::NextTab));
        assert_eq!(decode_input_event(&make_event(EV_ABS, ABS_HAT0X, 0)), None);
    }

    #[test]
    fn ioctl_numbers_match_linux() {
        // EVIOCGBIT(EV_KEY, 96) from <linux/input.h>.
        assert_eq!(eviocgbit_key(96), 0x8060_4521);
    }
}
