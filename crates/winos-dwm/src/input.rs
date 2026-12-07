//! Pure-Rust Linux `evdev` (`/dev/input/event*`) Input Manager with:
//! - Automatic hotplug detection (`rescan_devices()` for USB mice, keyboards, wireless dongles)
//! - Native laptop Precision Touchpad & PS/2 Synaptics/Elan/ALPS multi-touch support
//!   (smooth relative finger tracking, 1-finger tap-to-click, 2-finger right-click & 2-finger scroll)
//! - USB & PS/2 keyboards, standard & hi-res scroll mice, and VirtIO absolute tablet support.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::time::{Duration, Instant};

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;

const SYN_REPORT: u16 = 0x00;

const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_WHEEL: u16 = 0x08;
const REL_WHEEL_HI_RES: u16 = 0x0b;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_MT_SLOT: u16 = 0x2f;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;

pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;

const BTN_TOOL_FINGER: u16 = 0x145;
const BTN_TOUCH: u16 = 0x14a;
const BTN_TOOL_DOUBLETAP: u16 = 0x14d;

pub const KEY_TAB: u16 = 15;
pub const KEY_1: u16 = 2;
pub const KEY_2: u16 = 3;
pub const KEY_3: u16 = 4;
pub const KEY_LEFTSHIFT: u16 = 42;
pub const KEY_RIGHTSHIFT: u16 = 54;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_RIGHTALT: u16 = 100;
pub const KEY_LEFTCTRL: u16 = 29;
pub const KEY_RIGHTCTRL: u16 = 97;
pub const KEY_UP: u16 = 103;
pub const KEY_LEFT: u16 = 105;
pub const KEY_RIGHT: u16 = 106;

// Linux x86_64 evdev ioctl request codes
const EVIOCGNAME_128: libc::c_ulong = 0x8080_4506;
const EVIOCGPROP_8: libc::c_ulong = 0x8008_4509;
const EVIOCGBIT_KEY_96: libc::c_ulong = 0x8060_4521;
const EVIOCGBIT_ABS_8: libc::c_ulong = 0x8008_4523;
const EVIOCGABS_X: libc::c_ulong = 0x8018_4540;
const EVIOCGABS_Y: libc::c_ulong = 0x8018_4541;
const EVIOCGABS_MT_X: libc::c_ulong = 0x8018_4575;
const EVIOCGABS_MT_Y: libc::c_ulong = 0x8018_4576;

const INPUT_PROP_POINTER: usize = 0;
const INPUT_PROP_DIRECT: usize = 1;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LinuxInputEvent {
    tv_sec: i64,
    tv_usec: i64,
    type_: u16,
    code: u16,
    value: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputEvent {
    Key { code: u32, pressed: bool },
    PointerMotion { x: f64, y: f64 },
    PointerButton { button: u32, pressed: bool },
    PointerScroll { delta_y: f64 },
}

#[derive(Default)]
struct TouchpadState {
    mt_slot: i32,
    has_mt_tracking: bool,
    finger_down: bool,
    two_fingers: bool,
    had_two_fingers: bool,
    saw_mt_in_frame: bool,
    cur_x: Option<i32>,
    cur_y: Option<i32>,
    last_x: Option<i32>,
    last_y: Option<i32>,
    touch_start: Option<Instant>,
    total_dist_px: f64,
}

struct EvdevDevice {
    path: String,
    name: String,
    file: File,
    is_touchpad: bool,
    abs_x_range: Option<(i32, i32)>,
    abs_y_range: Option<(i32, i32)>,
    tp: TouchpadState,
    saw_hi_res_wheel: bool,
}

pub struct EvdevManager {
    devices: Vec<EvdevDevice>,
    opened_paths: HashSet<String>,
    pub cursor_x: f64,
    pub cursor_y: f64,
    pub screen_w: f64,
    pub screen_h: f64,
    pub alt_down: bool,
    pub ctrl_down: bool,
    pub shift_down: bool,
}

impl EvdevManager {
    /// Creates an inert input manager with no attached `/dev/input/event*` devices.
    /// Used in `--headless` offscreen rendering so host keyboard/mouse/scroll events
    /// never leak into deterministic screenshot or CI captures.
    pub fn empty(screen_w: u32, screen_h: u32) -> Self {
        Self {
            devices: Vec::new(),
            opened_paths: HashSet::new(),
            cursor_x: (screen_w as f64) * 0.5,
            cursor_y: (screen_h as f64) * 0.5,
            screen_w: screen_w.max(1) as f64,
            screen_h: screen_h.max(1) as f64,
            alt_down: false,
            ctrl_down: false,
            shift_down: false,
        }
    }

    /// Updates the cursor bounds after a display mode change.
    pub fn set_screen_size(&mut self, w: u32, h: u32) {
        self.screen_w = w.max(1) as f64;
        self.screen_h = h.max(1) as f64;
        self.cursor_x = self.cursor_x.clamp(0.0, self.screen_w - 1.0);
        self.cursor_y = self.cursor_y.clamp(0.0, self.screen_h - 1.0);
    }

    pub fn open_all(screen_w: u32, screen_h: u32) -> Self {
        let mut mgr = Self::empty(screen_w, screen_h);
        mgr.rescan_devices(false);
        mgr
    }

    /// Scans `/dev/input/event*` for newly connected USB mice, keyboards, wireless receivers,
    /// and late-probing I2C/PS2 laptop touchpads (safe to call periodically from the event loop).
    pub fn rescan_devices(&mut self, log_new: bool) -> usize {
        let mut added = 0usize;
        let Ok(entries) = fs::read_dir("/dev/input") else {
            return 0;
        };

        let mut paths: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with("event") {
                    Some(e.path().to_string_lossy().into_owned())
                } else {
                    None
                }
            })
            .collect();
        paths.sort();

        for path in paths {
            if self.opened_paths.contains(&path) {
                continue;
            }
            let Ok(file) = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
            else {
                continue;
            };
            let fd = file.as_raw_fd();
            let name = query_device_name(fd);
            let props = query_bits_8(fd, EVIOCGPROP_8);
            let key_bits = query_bits_96(fd, EVIOCGBIT_KEY_96);
            let abs_bits = query_bits_8(fd, EVIOCGBIT_ABS_8);

            let has_prop_pointer = test_bit(&props, INPUT_PROP_POINTER);
            let has_prop_direct = test_bit(&props, INPUT_PROP_DIRECT);
            let has_btn_finger = test_bit(&key_bits, BTN_TOOL_FINGER as usize);
            let has_mt_pos = test_bit(&abs_bits, ABS_MT_POSITION_X as usize)
                && test_bit(&abs_bits, ABS_MT_POSITION_Y as usize);

            // Laptop touchpads (I2C-HID Precision, Synaptics, Elan, ALPS) advertise
            // INPUT_PROP_POINTER or BTN_TOOL_FINGER or MT coords without INPUT_PROP_DIRECT.
            let has_abs_xy = test_bit(&abs_bits, ABS_X as usize) && test_bit(&abs_bits, ABS_Y as usize);
            // Обычные мыши (в т.ч. PS/2 с INPUT_PROP_POINTER) не имеют абсолютных осей — это не тачпад.
            let is_touchpad = !has_prop_direct
                && (has_abs_xy || has_mt_pos)
                && (has_prop_pointer || has_btn_finger || has_mt_pos);

            let abs_x_range = query_abs_range(fd, EVIOCGABS_MT_X)
                .or_else(|| query_abs_range(fd, EVIOCGABS_X));
            let abs_y_range = query_abs_range(fd, EVIOCGABS_MT_Y)
                .or_else(|| query_abs_range(fd, EVIOCGABS_Y));

            if log_new {
                println!(
                    "[winos-dwm] Hotplug input attached: {path} '{}' (touchpad={is_touchpad})",
                    name
                );
            }
            self.opened_paths.insert(path.clone());
            self.devices.push(EvdevDevice {
                path,
                name,
                file,
                is_touchpad,
                abs_x_range,
                abs_y_range,
                tp: TouchpadState::default(),
                saw_hi_res_wheel: false,
            });
            added += 1;
        }
        added
    }

    pub fn device_count(&self) -> usize {
        self.devices.len()
    }

    pub fn device_summary(&self) -> Vec<String> {
        self.devices
            .iter()
            .map(|d| {
                format!(
                    "{} '{}'{}",
                    d.path,
                    d.name,
                    if d.is_touchpad { " [touchpad]" } else { "" }
                )
            })
            .collect()
    }

    pub fn poll_events(&mut self) -> Vec<InputEvent> {
        let mut out = Vec::new();
        let mut raw_buf = [0u8; std::mem::size_of::<LinuxInputEvent>() * 32];
        let mut dead_indices = Vec::new();

        for idx in 0..self.devices.len() {
            loop {
                let read_res = self.devices[idx].file.read(&mut raw_buf);
                match read_res {
                    Ok(n) if n >= std::mem::size_of::<LinuxInputEvent>() => {
                        let count = n / std::mem::size_of::<LinuxInputEvent>();
                        for i in 0..count {
                            let ev = unsafe {
                                *(raw_buf
                                    .as_ptr()
                                    .add(i * std::mem::size_of::<LinuxInputEvent>())
                                    as *const LinuxInputEvent)
                            };
                            self.process_raw_event(idx, ev, &mut out);
                        }
                    }
                    Ok(_) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => {
                        // Device unplugged (ENODEV / EIO): schedule clean removal so replug works!
                        if matches!(e.raw_os_error(), Some(libc::ENODEV) | Some(libc::EIO)) {
                            dead_indices.push(idx);
                        }
                        break;
                    }
                }
            }
        }

        for idx in dead_indices.into_iter().rev() {
            let removed = self.devices.remove(idx);
            self.opened_paths.remove(&removed.path);
            println!(
                "[winos-dwm] Input detached: {} '{}'",
                removed.path, removed.name
            );
        }

        out
    }

    fn process_raw_event(&mut self, dev_idx: usize, ev: LinuxInputEvent, out: &mut Vec<InputEvent>) {
        let is_touchpad = self.devices[dev_idx].is_touchpad;
        let abs_x_range = self.devices[dev_idx].abs_x_range;
        let abs_y_range = self.devices[dev_idx].abs_y_range;

        match ev.type_ {
            EV_REL => match ev.code {
                REL_X => {
                    self.cursor_x =
                        (self.cursor_x + ev.value as f64).clamp(0.0, self.screen_w - 1.0);
                    out.push(InputEvent::PointerMotion {
                        x: self.cursor_x,
                        y: self.cursor_y,
                    });
                }
                REL_Y => {
                    self.cursor_y =
                        (self.cursor_y + ev.value as f64).clamp(0.0, self.screen_h - 1.0);
                    out.push(InputEvent::PointerMotion {
                        x: self.cursor_x,
                        y: self.cursor_y,
                    });
                }
                REL_WHEEL_HI_RES => {
                    self.devices[dev_idx].saw_hi_res_wheel = true;
                    out.push(InputEvent::PointerScroll {
                        delta_y: -(ev.value as f64) * 15.0 / 120.0,
                    });
                }
                REL_WHEEL => {
                    if !self.devices[dev_idx].saw_hi_res_wheel {
                        out.push(InputEvent::PointerScroll {
                            delta_y: -(ev.value as f64) * 15.0,
                        });
                    }
                }
                _ => {}
            },
            EV_ABS => {
                if is_touchpad {
                    let tp = &mut self.devices[dev_idx].tp;
                    match ev.code {
                        ABS_MT_SLOT => {
                            tp.mt_slot = ev.value;
                        }
                        ABS_MT_TRACKING_ID => {
                            if tp.mt_slot == 0 {
                                tp.has_mt_tracking = true;
                                if ev.value >= 0 {
                                    tp.finger_down = true;
                                    tp.last_x = None;
                                    tp.last_y = None;
                                    tp.cur_x = None;
                                    tp.cur_y = None;
                                    tp.touch_start = Some(Instant::now());
                                    tp.total_dist_px = 0.0;
                                    tp.had_two_fingers = tp.two_fingers;
                                } else {
                                    maybe_emit_tap(tp, out);
                                    tp.finger_down = false;
                                    tp.last_x = None;
                                    tp.last_y = None;
                                }
                            }
                        }
                        ABS_MT_POSITION_X => {
                            if tp.mt_slot == 0 {
                                tp.cur_x = Some(ev.value);
                                tp.saw_mt_in_frame = true;
                            }
                        }
                        ABS_MT_POSITION_Y => {
                            if tp.mt_slot == 0 {
                                tp.cur_y = Some(ev.value);
                                tp.saw_mt_in_frame = true;
                            }
                        }
                        ABS_X => {
                            if !tp.saw_mt_in_frame {
                                tp.cur_x = Some(ev.value);
                            }
                        }
                        ABS_Y => {
                            if !tp.saw_mt_in_frame {
                                tp.cur_y = Some(ev.value);
                            }
                        }
                        _ => {}
                    }
                } else {
                    // Direct touchscreen / VirtIO absolute tablet
                    match ev.code {
                        ABS_X => {
                            if let Some((min, max)) = abs_x_range {
                                let span = (max - min).max(1) as f64;
                                let norm = ((ev.value - min) as f64 / span).clamp(0.0, 1.0);
                                self.cursor_x = norm * (self.screen_w - 1.0);
                                out.push(InputEvent::PointerMotion {
                                    x: self.cursor_x,
                                    y: self.cursor_y,
                                });
                            }
                        }
                        ABS_Y => {
                            if let Some((min, max)) = abs_y_range {
                                let span = (max - min).max(1) as f64;
                                let norm = ((ev.value - min) as f64 / span).clamp(0.0, 1.0);
                                self.cursor_y = norm * (self.screen_h - 1.0);
                                out.push(InputEvent::PointerMotion {
                                    x: self.cursor_x,
                                    y: self.cursor_y,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            EV_SYN if ev.code == SYN_REPORT && is_touchpad => {
                let (dx_px, dy_px, two_fingers) = {
                    let tp = &mut self.devices[dev_idx].tp;
                    let mut res = (0.0f64, 0.0f64, tp.two_fingers);
                    if tp.finger_down {
                        if let (Some(cx), Some(cy)) = (tp.cur_x, tp.cur_y) {
                            if let (Some(lx), Some(ly)) = (tp.last_x, tp.last_y) {
                                let span_x = abs_x_range
                                    .map(|(lo, hi)| (hi - lo).max(1) as f64)
                                    .unwrap_or(1200.0);
                                let span_y = abs_y_range
                                    .map(|(lo, hi)| (hi - lo).max(1) as f64)
                                    .unwrap_or(800.0);
                                let raw_dx = (cx - lx) as f64;
                                let raw_dy = (cy - ly) as f64;
                                // Reject spurious multi-slot jumps (> 25% of pad in a single packet)
                                if raw_dx.abs() < span_x * 0.25 && raw_dy.abs() < span_y * 0.25 {
                                    let scale = (self.screen_w / span_x).clamp(0.15, 3.0) * 1.15;
                                    let scale_y = (self.screen_h / span_y).clamp(0.15, 3.0) * 1.15;
                                    let dx = raw_dx * scale;
                                    let dy = raw_dy * scale_y;
                                    tp.total_dist_px += dx.hypot(dy);
                                    res = (dx, dy, tp.two_fingers);
                                }
                            }
                            tp.last_x = Some(cx);
                            tp.last_y = Some(cy);
                        }
                    }
                    tp.saw_mt_in_frame = false;
                    res
                };

                if dx_px.abs() > 0.05 || dy_px.abs() > 0.05 {
                    if two_fingers {
                        out.push(InputEvent::PointerScroll {
                            delta_y: dy_px * 0.5,
                        });
                    } else {
                        self.cursor_x = (self.cursor_x + dx_px).clamp(0.0, self.screen_w - 1.0);
                        self.cursor_y = (self.cursor_y + dy_px).clamp(0.0, self.screen_h - 1.0);
                        out.push(InputEvent::PointerMotion {
                            x: self.cursor_x,
                            y: self.cursor_y,
                        });
                    }
                }
            }
            EV_KEY => {
                let pressed = ev.value != 0;
                match ev.code {
                    BTN_LEFT | BTN_RIGHT | BTN_MIDDLE => {
                        out.push(InputEvent::PointerButton {
                            button: ev.code as u32,
                            pressed,
                        });
                    }
                    BTN_TOUCH if is_touchpad => {
                        let tp = &mut self.devices[dev_idx].tp;
                        if !tp.has_mt_tracking {
                            if pressed {
                                tp.finger_down = true;
                                tp.last_x = None;
                                tp.last_y = None;
                                tp.touch_start = Some(Instant::now());
                                tp.total_dist_px = 0.0;
                                tp.had_two_fingers = tp.two_fingers;
                            } else {
                                maybe_emit_tap(tp, out);
                                tp.finger_down = false;
                                tp.last_x = None;
                                tp.last_y = None;
                            }
                        }
                    }
                    BTN_TOOL_DOUBLETAP if is_touchpad => {
                        let tp = &mut self.devices[dev_idx].tp;
                        tp.two_fingers = pressed;
                        if pressed {
                            tp.had_two_fingers = true;
                        }
                        // Prevent cursor jump when adding/lifting second finger
                        tp.last_x = None;
                        tp.last_y = None;
                    }
                    // Ignore non-keyboard mouse/touchpad/stylus button codes (0x110..=0x15f)
                    0x110..=0x15f => {}
                    code => {
                        match code {
                            KEY_LEFTALT | KEY_RIGHTALT => self.alt_down = pressed,
                            KEY_LEFTCTRL | KEY_RIGHTCTRL => self.ctrl_down = pressed,
                            KEY_LEFTSHIFT | KEY_RIGHTSHIFT => self.shift_down = pressed,
                            _ => {}
                        }
                        // Ignore autorepeat (value == 2) for raw key press/release
                        if ev.value == 0 || ev.value == 1 {
                            out.push(InputEvent::Key {
                                code: code as u32,
                                pressed,
                            });
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub fn modifiers_depressed(&self) -> u32 {
        let mut m = 0u32;
        if self.shift_down {
            m |= 1; // XKB Shift
        }
        if self.ctrl_down {
            m |= 4; // XKB Control
        }
        if self.alt_down {
            m |= 8; // XKB Mod1 (Alt)
        }
        m
    }
}

fn maybe_emit_tap(tp: &TouchpadState, out: &mut Vec<InputEvent>) {
    if let Some(start) = tp.touch_start {
        if start.elapsed() <= Duration::from_millis(230) && tp.total_dist_px < 14.0 {
            let btn = if tp.had_two_fingers {
                BTN_RIGHT as u32
            } else {
                BTN_LEFT as u32
            };
            out.push(InputEvent::PointerButton {
                button: btn,
                pressed: true,
            });
            out.push(InputEvent::PointerButton {
                button: btn,
                pressed: false,
            });
        }
    }
}

fn query_device_name(fd: i32) -> String {
    let mut buf = [0u8; 128];
    let rc = unsafe { libc::ioctl(fd, EVIOCGNAME_128 as _, buf.as_mut_ptr()) };
    if rc > 0 {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).trim().to_string()
    } else {
        "evdev".to_string()
    }
}

fn query_bits_8(fd: i32, req: libc::c_ulong) -> [u8; 8] {
    let mut bits = [0u8; 8];
    let _ = unsafe { libc::ioctl(fd, req as _, bits.as_mut_ptr()) };
    bits
}

fn query_bits_96(fd: i32, req: libc::c_ulong) -> [u8; 96] {
    let mut bits = [0u8; 96];
    let _ = unsafe { libc::ioctl(fd, req as _, bits.as_mut_ptr()) };
    bits
}

fn test_bit(bits: &[u8], bit: usize) -> bool {
    let byte = bit / 8;
    let mask = 1u8 << (bit % 8);
    bits.get(byte).map(|b| (*b & mask) != 0).unwrap_or(false)
}

fn query_abs_range(fd: i32, req: libc::c_ulong) -> Option<(i32, i32)> {
    let mut info = InputAbsInfo::default();
    if unsafe { libc::ioctl(fd, req as _, &mut info) } == 0 && info.maximum > info.minimum {
        Some((info.minimum, info.maximum))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn evdev_struct_sizes_match_linux_x86_64() {
        assert_eq!(size_of::<LinuxInputEvent>(), 24);
        assert_eq!(size_of::<InputAbsInfo>(), 24);
    }

    #[test]
    fn laptop_touchpad_multitouch_moves_relatively_and_supports_tap_to_click() {
        let dummy = OpenOptions::new().read(true).open("/dev/null").unwrap();
        let mut mgr = EvdevManager {
            devices: vec![EvdevDevice {
                path: "/dev/input/event99".into(),
                name: "ELAN Precision Touchpad".into(),
                file: dummy,
                is_touchpad: true,
                abs_x_range: Some((0, 1280)),
                abs_y_range: Some((0, 800)),
                tp: TouchpadState::default(),
                saw_hi_res_wheel: false,
            }],
            opened_paths: HashSet::new(),
            cursor_x: 640.0,
            cursor_y: 400.0,
            screen_w: 1280.0,
            screen_h: 800.0,
            alt_down: false,
            ctrl_down: false,
            shift_down: false,
        };

        let mut out = Vec::new();
        let send = |m: &mut EvdevManager, t: u16, c: u16, v: i32, out: &mut Vec<InputEvent>| {
            m.process_raw_event(
                0,
                LinuxInputEvent {
                    tv_sec: 0,
                    tv_usec: 0,
                    type_: t,
                    code: c,
                    value: v,
                },
                out,
            );
        };

        // Finger down at (200, 200) -> drag +40,+20 -> lift
        send(&mut mgr, EV_ABS, ABS_MT_TRACKING_ID, 1, &mut out);
        send(&mut mgr, EV_ABS, ABS_MT_POSITION_X, 200, &mut out);
        send(&mut mgr, EV_ABS, ABS_MT_POSITION_Y, 200, &mut out);
        send(&mut mgr, EV_SYN, SYN_REPORT, 0, &mut out);
        assert!(out.is_empty(), "initial touch down should not jump cursor");

        send(&mut mgr, EV_ABS, ABS_MT_POSITION_X, 240, &mut out);
        send(&mut mgr, EV_ABS, ABS_MT_POSITION_Y, 220, &mut out);
        send(&mut mgr, EV_SYN, SYN_REPORT, 0, &mut out);
        assert_eq!(out.len(), 1);
        assert!(mgr.cursor_x > 670.0 && mgr.cursor_y > 415.0);

        send(&mut mgr, EV_ABS, ABS_MT_TRACKING_ID, -1, &mut out);
        send(&mut mgr, EV_SYN, SYN_REPORT, 0, &mut out);

        // Quick tap-to-click -> emits BTN_LEFT press + release
        out.clear();
        send(&mut mgr, EV_ABS, ABS_MT_TRACKING_ID, 2, &mut out);
        send(&mut mgr, EV_ABS, ABS_MT_POSITION_X, 500, &mut out);
        send(&mut mgr, EV_ABS, ABS_MT_POSITION_Y, 500, &mut out);
        send(&mut mgr, EV_SYN, SYN_REPORT, 0, &mut out);
        send(&mut mgr, EV_ABS, ABS_MT_TRACKING_ID, -1, &mut out);
        assert_eq!(
            out,
            vec![
                InputEvent::PointerButton {
                    button: BTN_LEFT as u32,
                    pressed: true
                },
                InputEvent::PointerButton {
                    button: BTN_LEFT as u32,
                    pressed: false
                },
            ]
        );
    }
}
