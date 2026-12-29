//! The screen, the finger and the buttons of a device without a desktop: Slint draws in memory,
//! what changed goes to `/dev/fb0`, touches and keys come from `/dev/input`.

use std::cell::{Cell, RefCell};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::rc::Rc;
use std::time::{Duration, Instant};

use favor_sys::touch::{inputs, Input, EV_KEY, KEY_POWER, KEY_VOLUMEDOWN, KEY_VOLUMEUP};
use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{LogicalPosition, PhysicalSize};

use crate::light::Light;

struct Drawn(Rc<MinimalSoftwareWindow>, Instant);

impl Platform for Drawn {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.1.elapsed()
    }
}

/// Points of the interface across the short side: a phone gets the width it has under the desktop.
fn scale(w: u32, h: u32) -> f32 {
    let (short, long) = (w.min(h) as f32, w.max(h) as f32);
    let points = if long / short > 1.7 { 432.0 } else { 800.0 };
    (short / points).max(1.0)
}

struct Fb {
    file: File,
    w: u32,
    h: u32,
    line: usize,
    red: u32,
    blue: u32,
}

impl Fb {
    fn open() -> Result<Self, String> {
        let file = OpenOptions::new().read(true).write(true).open("/dev/fb0").map_err(|e| format!("/dev/fb0: {e}"))?;
        favor_sys::fbdev::switch_on(&file);
        // <linux/fb.h>: fb_var_screeninfo is 40 words, fb_fix_screeninfo 80 bytes.
        let (mut var, mut fix) = ([0u32; 40], [0u8; 96]);
        // SAFETY: both buffers are at least as large as the kernel's structures.
        let ok = unsafe { libc::ioctl(file.as_raw_fd(), 0x4600 as _, var.as_mut_ptr()) == 0 && libc::ioctl(file.as_raw_fd(), 0x4602 as _, fix.as_mut_ptr()) == 0 };
        if !ok || var[6] != 32 || var[0] == 0 || var[1] == 0 {
            return Err("/dev/fb0: not a screen of 32 bits".into());
        }
        let line = u32::from_ne_bytes(fix[48..52].try_into().unwrap()) as usize;
        Ok(Self { file, w: var[0], h: var[1], line, red: var[8], blue: var[14] })
    }

    /// A part of the picture, which is turned by quarters on the screen.
    fn put(&self, pixels: &[PremultipliedRgbaColor], turn: Turn, x: u32, y: u32, w: u32, h: u32) {
        let line = turn.size(self.w, self.h).0;
        let (x, y, w, h) = turn.on_screen(self.w, self.h, (x, y, w, h));
        let mut row = vec![0u8; w as usize * 4];
        // One step to the right on the screen, in the picture.
        let step = [1, -(line as isize), -1, line as isize][usize::from(turn.0 % 4)];
        for y in y..(y + h).min(self.h) {
            let (px, py) = turn.in_picture(self.w, self.h, x, y);
            let from = (py * line + px) as isize;
            for (i, d) in row.chunks_exact_mut(4).enumerate() {
                let p = &pixels[(from + step * i as isize) as usize];
                let v = u32::from(p.red) << self.red | u32::from(p.green) << 8 | u32::from(p.blue) << self.blue | 0xff00_0000;
                d.copy_from_slice(&v.to_ne_bytes());
            }
            let _ = self.file.write_all_at(&row, y as u64 * self.line as u64 + u64::from(x) * 4);
        }
    }
}

/// Quarter turns of the picture on the screen, clockwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Turn(u8);

impl Turn {
    /// How large the picture is on a screen of `w` by `h`.
    fn size(self, w: u32, h: u32) -> (u32, u32) {
        if self.0 % 2 == 0 { (w, h) } else { (h, w) }
    }

    /// The point of the picture shown at this point of the screen.
    fn in_picture(self, w: u32, h: u32, x: u32, y: u32) -> (u32, u32) {
        match self.0 % 4 {
            0 => (x, y),
            1 => (y, w - 1 - x),
            2 => (w - 1 - x, h - 1 - y),
            _ => (h - 1 - y, x),
        }
    }

    /// Where a part of the picture lies on the screen.
    fn on_screen(self, w: u32, h: u32, (x, y, pw, ph): (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
        match self.0 % 4 {
            0 => (x, y, pw, ph),
            1 => (w - y - ph, x, ph, pw),
            2 => (w - x - pw, h - y - ph, pw, ph),
            _ => (y, h - x - pw, ph, pw),
        }
    }

    /// A finger: both in parts of the whole.
    fn finger(self, (x, y): (f32, f32)) -> (f32, f32) {
        match self.0 % 4 {
            0 => (x, y),
            1 => (y, 1.0 - x),
            2 => (1.0 - x, 1.0 - y),
            _ => (1.0 - y, x),
        }
    }
}

/// So long the device is held the new way before the picture turns.
const HELD: Duration = Duration::from_millis(250);
const DIM_AFTER: Duration = Duration::from_secs(45);
const DARK_AFTER: Duration = Duration::from_secs(120);

pub struct Screen {
    window: Rc<MinimalSoftwareWindow>,
    fb: Fb,
    pub light: Light,
    /// How the picture should lie, in quarter turns.
    pub turn: Rc<Cell<u8>>,
    /// The picture has just been turned.
    pub turned: Rc<Cell<bool>>,
    /// Something is being written: the screen gets dim, but stays.
    pub busy: Rc<Cell<bool>>,
    /// Nobody has touched it for a while: nothing needs to move.
    pub resting: Rc<Cell<bool>>,
    /// Grows with every touch and every button pressed.
    pub touches: Rc<Cell<u32>>,
    waker: File,
}

/// Wakes the loop from another thread.
#[derive(Clone)]
pub struct Wake(std::sync::Arc<File>);

impl Wake {
    pub fn now(&self) {
        let _ = std::io::Write::write_all(&mut &*self.0, &1u64.to_ne_bytes());
    }
}

/// The display may need drivers that are being loaded right now: so long it is waited for.
const COMES: Duration = Duration::from_secs(15);

/// Tries until it works or the time is over; then the last error.
fn soon<T>(limit: Duration, mut get: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let until = Instant::now() + limit;
    loop {
        match get() {
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
            done => return done,
        }
    }
}

/// The text console would draw over the picture.
fn console_off() {
    if let Ok(t) = OpenOptions::new().read(true).write(true).open("/dev/tty0") {
        // SAFETY: KDSETMODE takes KD_GRAPHICS by value.
        unsafe { libc::ioctl(t.as_raw_fd(), 0x4B3A as _, 1) };
    }
    let _ = fs::write("/sys/class/graphics/fbcon/cursor_blink", "0");
}

impl Screen {
    /// Before the first component is made.
    pub fn new() -> Result<(Self, Wake), String> {
        use std::os::fd::FromRawFd;
        let fb = soon(COMES, Fb::open)?;
        console_off();
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        slint::platform::set_platform(Box::new(Drawn(window.clone(), Instant::now()))).map_err(|e| format!("{e:?}"))?;
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale(fb.w, fb.h) });
        window.set_size(PhysicalSize::new(fb.w, fb.h));
        // SAFETY: a new descriptor that belongs to nobody else.
        let waker = unsafe { File::from_raw_fd(libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK)) };
        let wake = Wake(std::sync::Arc::new(waker.try_clone().map_err(|e| e.to_string())?));
        Ok((Self { window, fb, light: Light::find(), turn: Rc::default(), turned: Rc::default(), busy: Rc::default(), resting: Rc::default(), touches: Rc::default(), waker }, wake))
    }

    fn key(&self, key: slint::SharedString) {
        self.window.dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        self.window.dispatch_event(WindowEvent::KeyReleased { text: key });
    }

    /// Runs until `each`, called after every wake, says that it is over.
    pub fn run(self, mut each: impl FnMut() -> bool) {
        let (w, h) = (self.fb.w, self.fb.h);
        let factor = self.window.scale_factor();
        let pixels = RefCell::new(vec![PremultipliedRgbaColor::default(); (w * h) as usize]);
        let mut known = Vec::new();
        let (mut looked, mut touched) = (None::<Instant>, Instant::now());
        // A touch that only wakes the screen presses nothing.
        let mut swallow = false;
        let mut stepped = Instant::now();
        let (mut turn, mut asked) = (Turn::default(), (0u8, Instant::now()));
        // Nothing of the picture on the screen is right any more.
        let mut anew = false;
        self.window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        loop {
            if self.turn.get() != asked.0 {
                asked = (self.turn.get(), Instant::now());
            }
            let turning = asked.0 != turn.0;
            if turning && asked.1.elapsed() >= HELD && !known.iter().any(|i: &Input| i.finger.down) {
                turn = Turn(asked.0);
                let (w, h) = turn.size(w, h);
                self.window.set_size(PhysicalSize::new(w, h));
                self.window.request_redraw();
                self.turned.set(true);
                anew = true;
            }
            if !each() {
                break;
            }
            if looked.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
                looked = Some(Instant::now());
                inputs(&mut known);
            }
            let idle = touched.elapsed();
            let dark = idle > DARK_AFTER && !self.busy.get();
            self.resting.set(idle > DIM_AFTER);
            let fading = self.light.step(std::mem::replace(&mut stepped, Instant::now()).elapsed().as_secs_f32(), idle > DIM_AFTER, dark);
            slint::platform::update_timers_and_animations();
            if !dark {
                self.window.draw_if_needed(|r| {
                    let mut px = pixels.borrow_mut();
                    r.set_repaint_buffer_type(if std::mem::take(&mut anew) { RepaintBufferType::NewBuffer } else { RepaintBufferType::ReusedBuffer });
                    let changed = r.render(&mut px, turn.size(w, h).0 as usize);
                    for (at, size) in changed.iter() {
                        self.fb.put(&px, turn, at.x.max(0) as u32, at.y.max(0) as u32, size.width, size.height);
                    }
                });
            }
            let wait_for_turn = if turning { HELD } else { Duration::from_secs(1) };
            let moving = !dark && self.window.has_active_animations();
            let wait = slint::platform::duration_until_next_timer_update().unwrap_or(Duration::from_secs(1)).min(wait_for_turn);
            let wait = if moving { Duration::from_millis(8) } else if fading { wait.min(Duration::from_millis(16)) } else { wait };
            let mut fds: Vec<libc::pollfd> = known.iter().map(|i| i.file.as_raw_fd()).chain([self.waker.as_raw_fd()]).map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
            // SAFETY: the list lives through the call.
            unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, wait.as_millis() as i32 + i32::from(!moving)) };
            let _ = (&self.waker).read(&mut [0u8; 8]);
            known.retain_mut(|i| {
                let mut buf = [0u8; 24 * 64];
                loop {
                    let n = match i.file.read(&mut buf) {
                        Ok(0) => return false,
                        Ok(n) => n,
                        Err(e) => return e.kind() == std::io::ErrorKind::WouldBlock,
                    };
                    for ev in buf[..n].chunks_exact(24) {
                        let (kind, code) = (u16::from_ne_bytes([ev[16], ev[17]]), u16::from_ne_bytes([ev[18], ev[19]]));
                        let value = i32::from_ne_bytes([ev[20], ev[21], ev[22], ev[23]]);
                        if kind == EV_KEY && value == 1 && matches!(code, KEY_POWER | KEY_VOLUMEUP | KEY_VOLUMEDOWN) {
                            let asleep = touched.elapsed() > DARK_AFTER && !self.busy.get();
                            touched = Instant::now();
                            self.touches.set(self.touches.get().wrapping_add(1));
                            match code {
                                _ if asleep => self.window.request_redraw(),
                                KEY_POWER => self.key(Key::Return.into()),
                                KEY_VOLUMEDOWN => self.key(Key::Tab.into()),
                                _ => self.key(Key::Backtab.into()),
                            }
                        }
                        if !i.finger.take(kind, code, value) || (!i.finger.down && !i.finger.was) {
                            continue;
                        }
                        let f = &mut i.finger;
                        let (at, size) = (turn.finger(f.at), turn.size(w, h));
                        let position = LogicalPosition::new(at.0 * size.0 as f32 / factor, at.1 * size.1 as f32 / factor);
                        if f.down && !f.was {
                            swallow = touched.elapsed() > DARK_AFTER && !self.busy.get();
                            if swallow {
                                self.window.request_redraw();
                            }
                        }
                        touched = Instant::now();
                        self.touches.set(self.touches.get().wrapping_add(1));
                        let (down, was) = (f.down, std::mem::replace(&mut f.was, f.down));
                        if swallow {
                            continue;
                        }
                        let button = PointerEventButton::Left;
                        match (down, was) {
                            (true, false) => self.window.dispatch_event(WindowEvent::PointerPressed { position, button }),
                            (true, true) => self.window.dispatch_event(WindowEvent::PointerMoved { position }),
                            _ => {
                                self.window.dispatch_event(WindowEvent::PointerReleased { position, button });
                                self.window.dispatch_event(WindowEvent::PointerExited);
                            }
                        }
                    }
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_that_comes_late_is_waited_for() {
        let mut tries = 0;
        let late = soon(Duration::from_secs(5), || { tries += 1; if tries < 4 { Err("not yet".to_string()) } else { Ok(tries) } });
        assert_eq!(late, Ok(4));
        assert_eq!(soon(Duration::from_millis(60), || Err::<(), _>("none".to_string())), Err("none".into()));
    }

    #[test]
    fn a_turned_picture_covers_the_screen() {
        let (w, h) = (5, 3);
        for t in (0..4).map(Turn) {
            let size = t.size(w, h);
            let mut seen = std::collections::BTreeSet::new();
            for (x, y) in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
                let (px, py) = t.in_picture(w, h, x, y);
                assert!(px < size.0 && py < size.1);
                assert_eq!(t.on_screen(w, h, (px, py, 1, 1)), (x, y, 1, 1), "{t:?}");
                let f = t.finger(((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32));
                assert_eq!(((f.0 * size.0 as f32) as u32, (f.1 * size.1 as f32) as u32), (px, py), "{t:?}");
                seen.insert((px, py));
            }
            assert_eq!(seen.len(), 15);
        }
        // The left edge is up: the top of the picture lies there.
        assert_eq!(Turn(3).on_screen(3200, 2136, (0, 0, 2136, 10)), (0, 0, 10, 2136));
        assert_eq!(Turn(1).on_screen(3200, 2136, (0, 0, 2136, 10)), (3190, 0, 10, 2136));
    }

    #[test]
    fn a_phone_is_as_wide_as_under_the_desktop() {
        assert_eq!(scale(1080, 2400), 2.5);
        assert_eq!(scale(2560, 1600), 2.0);
        assert_eq!(scale(320, 240), 1.0);
    }
}
