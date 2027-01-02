//! `favor-camera feed <number>`: the cameras of the case for another program, over the socket that
//! is the standard input. Android looks through them this way: its camera service knows only
//! cameras that make the picture themselves (`android/patches/12-hardware-interfaces.patch`).
//!
//! It is told of the camera at once. The sensor wakes when frames are asked for and sleeps when
//! they are not, or when the other side goes away. A message is six numbers of four bytes.

use favor_camera::camera::{self, Camera, Kind, Side};
use favor_camera::lamp::Lamp;
use favor_camera::session::{Feed, Flash, Mode, News, Order, Session, Settings, Sight};
use std::io::{self, IoSlice, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAGIC: u32 = u32::from_le_bytes(*b"FCAM");
const VERSION: u32 = 2;
/// What programs ask for, as far as the sensor gives it; all of the sensor comes on top.
const SIZES: [(u32, u32); 15] = [
    (640, 480), (1280, 720), (1280, 800), (1280, 960), (1600, 1200), (1920, 1080), (1920, 1152), (1920, 1200), (1920, 1280), (1920, 1344), (1920, 1440),
    (2560, 1440), (2560, 1600), (3264, 2448), (3840, 2160),
];
/// Pictures as wide as the sensor. Camera programs look for the shape of their window, which may be
/// any here, and take one that is near: these leave no gap between 4:3 and 16:9.
const WIDE: [(u32, u32); 5] = [(16, 9), (5, 3), (16, 10), (3, 2), (10, 7)];
const FPS: u32 = 30;
const MOST_BUFFERS: u32 = 8;
const ZOOM: u32 = 8;

mod ask {
    pub const BUFFERS: u32 = 1;
    pub const GO: u32 = 2;
    pub const QUEUE: u32 = 3;
    pub const STOP: u32 = 4;
    pub const SET: u32 = 5;
}
mod say {
    pub const BUFFERS: u32 = 1;
    pub const FRAME: u32 = 2;
    pub const STOPPED: u32 = 3;
    pub const LOST: u32 = 4;
    /// Goes before a frame: how long it was lit in microseconds, the gains in hundredths, the lens in thousandths.
    pub const LIGHT: u32 = 5;
}

type Words = [u32; 6];

fn bytes(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// The cameras of the case, the back one first. Those on a cable other programs open themselves.
fn sensors() -> Vec<Camera> {
    camera::all().into_iter().filter(|c| matches!(c.kind, Kind::Sensor { .. })).collect()
}

fn sizes(whole: (u32, u32)) -> Vec<(u32, u32)> {
    // None is wider against its height than the sensor is high: all are parts of the largest.
    let whole = (whole.0 & !7, whole.1 & !3);
    let mut v: Vec<_> = SIZES.into_iter().filter(|s| s.0 <= whole.0 && s.1 <= whole.1 && *s != whole).collect();
    v.extend(WIDE.map(|(w, h)| (whole.0, whole.0 * h / w & !3)).into_iter().filter(|s| s.1 < whole.1));
    v.push(whole);
    v
}

/// Which way a program has to turn the frames, in degrees clockwise, on the panel as built. Android
/// is told how the panel is held, so the frames go out as the sensor sees them.
fn orientation(side: Side, rotation: u32) -> u32 {
    favor_camera::session::turn(side, rotation, 0) * 90
}

/// What the other program set.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Wishes {
    hold: [bool; 2],
    torch: bool,
    bright: bool,
    shift: f32,
    zoom: f32,
    at: Option<[f32; 2]>,
    /// Changes with every touch, also of the same place.
    touch: u32,
}

impl Default for Wishes {
    fn default() -> Self {
        Self { hold: [false; 2], torch: false, bright: false, shift: 0.0, zoom: 1.0, at: None, touch: 0 }
    }
}

impl Wishes {
    /// Bits, thousandths of a stop, thousandths of the zoom, the place in 65535ths, the touch.
    fn read(w: &Words) -> Self {
        let bit = |n: u32| w[1] & 1 << n != 0;
        let part = |v: u32| (v & 0xffff) as f32 / 65535.0;
        Self {
            hold: [bit(0), bit(1)],
            torch: bit(2),
            bright: bit(3),
            shift: (w[2] as i32 as f32 / 1000.0).clamp(-3.0, 3.0),
            zoom: (w[3] as f32 / 1000.0).clamp(1.0, ZOOM as f32),
            at: (w[5] != 0).then(|| [part(w[4]), part(w[4] >> 16)]),
            touch: w[5],
        }
    }
}

fn hello(c: &Camera) -> Vec<u8> {
    let Kind::Sensor { modes, lens, .. } = &c.kind else { return Vec::new() };
    let all = sizes((modes[0].width, modes[0].height));
    let back = c.side == Side::Back;
    let able = back as u32 | ((back && Lamp::find().is_some()) as u32) << 1 | (lens.is_some() as u32) << 2;
    let mut out = bytes(&[MAGIC, VERSION, able, orientation(c.side, c.rotation), all.len() as u32, FPS]);
    for (w, h) in all {
        out.extend(bytes(&[w, h]));
    }
    let mut name = [0u8; 32];
    let n = c.name.len().min(31);
    name[..n].copy_from_slice(&c.name.as_bytes()[..n]);
    out.extend(name);
    out
}

/// Memory both sides see: `count` frames, one after another. Its size can not change any more.
struct Shared {
    at: *mut u8,
    one: usize,
    count: usize,
    fd: OwnedFd,
}

// SAFETY: the memory is written only under the lock of `State`.
unsafe impl Send for Shared {}

impl Shared {
    fn new(one: usize, count: usize) -> io::Result<Self> {
        // SAFETY: plain system calls; the descriptor is owned at once and the length is the file's.
        unsafe {
            let fd = libc::memfd_create(c"favor-camera".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let fd = OwnedFd::from_raw_fd(fd);
            if libc::ftruncate(fd.as_raw_fd(), (one * count) as i64) != 0
                || libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL) != 0
            {
                return Err(io::Error::last_os_error());
            }
            let at = libc::mmap(std::ptr::null_mut(), one * count, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0);
            if at == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { at: at.cast(), one, count, fd })
        }
    }

    fn write(&self, i: usize, data: &[u8]) {
        assert!(i < self.count && data.len() <= self.one);
        // SAFETY: inside the mapping, as just checked; the source is memory of our own.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), self.at.add(i * self.one), data.len()) }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `new`.
        unsafe { libc::munmap(self.at.cast(), self.one * self.count) };
    }
}

struct State {
    out: UnixStream,
    memory: Option<Shared>,
    /// Frames the other side is done with, the oldest first.
    free: Vec<u32>,
    on: bool,
}

impl State {
    fn say(&mut self, w: Words) -> io::Result<()> {
        self.out.write_all(&bytes(&w))
    }

    /// The same, and the memory of the frames goes along.
    fn hand(&mut self, w: Words) -> io::Result<()> {
        let Some(m) = &self.memory else { return Err(io::ErrorKind::NotFound.into()) };
        let data = bytes(&w);
        let io = IoSlice::new(&data);
        let mut room = [0u64; 4];
        // SAFETY: one control message with one descriptor in a buffer that has room for it.
        let sent = unsafe {
            let mut h: libc::msghdr = std::mem::zeroed();
            h.msg_iov = (&io as *const IoSlice) as *mut _;
            h.msg_iovlen = 1;
            h.msg_control = room.as_mut_ptr().cast();
            h.msg_controllen = libc::CMSG_SPACE(4) as _;
            let c = libc::CMSG_FIRSTHDR(&h);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(4) as _;
            libc::CMSG_DATA(c).cast::<i32>().write_unaligned(m.fd.as_raw_fd());
            libc::sendmsg(self.out.as_raw_fd(), &h, libc::MSG_NOSIGNAL)
        };
        if sent == data.len() as isize { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    fn frame(&mut self, data: &[u8], time: Duration, how: Sight) {
        // A program that keeps all frames gets the next one when it gives one back.
        if !self.on || self.free.is_empty() {
            return;
        }
        let i = self.free.remove(0);
        if let Some(m) = &self.memory {
            m.write(i as usize, data);
        }
        let _ = self.say([say::LIGHT, how.time.as_micros() as u32, (how.gain * 100.0) as u32, (how.after * 100.0) as u32, (how.lens.clamp(0.0, 1.0) * 1000.0) as u32, 0]);
        let _ = self.say([say::FRAME, i, data.len() as u32, time.as_secs() as u32, time.subsec_micros(), how.dark as u32 | (how.steady as u32) << 1 | (how.seeks as u32) << 2]);
    }
}

/// One line for each camera of the case: what `feed <number>` gives.
pub fn list() {
    for (i, c) in sensors().iter().enumerate() {
        println!("{i} {:?} {}", c.side, c.name);
    }
}

pub fn run(number: usize) -> Result<(), String> {
    // SAFETY: the standard input is the socket; nothing else here reads it.
    let mut link = unsafe { UnixStream::from_raw_fd(0) };
    serve(&mut link, number).map_err(|e| e.to_string())
}

fn serve(link: &mut UnixStream, number: usize) -> io::Result<()> {
    let cam = sensors().into_iter().nth(number).ok_or(io::ErrorKind::NotFound)?;
    link.write_all(&hello(&cam))?;

    let state = Arc::new(Mutex::new(State { out: link.try_clone()?, memory: None, free: Vec::new(), on: false }));
    // Films keep their pace in any light; a longer exposure is for photos of our own program.
    let set = move |fps: u32, w: &Wishes| Settings {
        mode: Mode::Video,
        fps,
        codes: false,
        flash: if w.torch { Flash::Torch } else { Flash::Off },
        bright: w.bright,
        shift: w.shift,
        zoom: w.zoom,
        hold: w.hold,
        ..Settings::default()
    };
    let wishes: Arc<Mutex<Wishes>> = Arc::default();
    let session: Arc<Mutex<Option<(Session, u32)>>> = Arc::default();
    let mut size = (0, 0);
    let mut raw = [0u8; 24];
    loop {
        match link.read_exact(&mut raw) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof || e.kind() == io::ErrorKind::ConnectionReset => break,
            Err(e) => return Err(e),
        }
        let w: Words = std::array::from_fn(|i| u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap()));
        match w[0] {
            ask::BUFFERS => {
                let Kind::Sensor { modes, .. } = &cam.kind else { unreachable!() };
                if !sizes((modes[0].width, modes[0].height)).contains(&(w[1], w[2])) || !(1..=MOST_BUFFERS).contains(&w[3]) {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                size = (w[1], w[2]);
                let one = (w[1] * w[2] * 3 / 2).next_multiple_of(4096);
                let mut s = state.lock().unwrap();
                s.free.clear();
                s.memory = Some(Shared::new(one as usize, w[3] as usize)?);
                s.hand([say::BUFFERS, one, w[3], 0, 0, 0])?;
            }
            ask::GO => {
                let fps = w[1].clamp(5, FPS);
                let to = state.clone();
                let s = Session::start(None, move |n| match n {
                    News::Fed(data, time, how) => to.lock().unwrap().frame(&data, time, how),
                    News::Lost(e) => {
                        eprintln!("camera for another program: {e}");
                        let mut s = to.lock().unwrap();
                        s.on = false;
                        let _ = s.say([say::LOST, 0, 0, 0, 0, 0]);
                    }
                    _ => {}
                });
                state.lock().unwrap().on = true;
                // The finder is only for the search for faces.
                s.send(Order::Size(320, 320 * size.1 / size.0.max(1)));
                s.send(Order::Set(Box::new(set(fps, &wishes.lock().unwrap()))));
                let back = (360 - orientation(cam.side, cam.rotation)) % 360 / 90;
                s.send(Order::Feed(Some(Feed { size, turn: back })));
                s.send(Order::Open(Box::new(cam.clone())));
                *session.lock().unwrap() = Some((s, fps));
            }
            ask::QUEUE => {
                let mut s = state.lock().unwrap();
                let count = s.memory.as_ref().map_or(0, |m| m.count as u32);
                if w[1] >= count || s.free.contains(&w[1]) {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                s.free.push(w[1]);
            }
            ask::SET => {
                let new = Wishes::read(&w);
                let old = std::mem::replace(&mut *wishes.lock().unwrap(), new);
                if let Some((s, fps)) = session.lock().unwrap().as_ref() {
                    if (Wishes { at: old.at, touch: old.touch, ..new }) != old {
                        s.send(Order::Set(Box::new(set(*fps, &new))));
                    }
                    if new.touch != old.touch {
                        s.send(Order::Point(new.at));
                    }
                }
            }
            ask::STOP => {
                // No lock is held: the last frames of the session still come through.
                let old = session.lock().unwrap().take();
                state.lock().unwrap().on = false;
                drop(old);
                let mut s = state.lock().unwrap();
                s.free.clear();
                s.memory = None;
                s.say([say::STOPPED, 0, 0, 0, 0, 0])?;
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
    let old = session.lock().unwrap().take();
    drop(old);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_parts_of_the_sensor() {
        let all = sizes((4080, 3072));
        assert_eq!(all.last(), Some(&(4080, 3072)));
        assert!(all.contains(&(3840, 2160)) && all.contains(&(640, 480)));
        let front = sizes((3264, 2448));
        assert_eq!(front.last(), Some(&(3264, 2448)));
        assert!(front.contains(&(2560, 1600)) && front.contains(&(3264, 2040)) && !front.contains(&(3840, 2160)));
        // A window of any shape between 4:3 and 16:9 has a picture near its own.
        let shapes: Vec<f64> = all.iter().filter(|s| s.0 == 4080).map(|s| s.0 as f64 / s.1 as f64).collect();
        assert!((134..178).all(|r| shapes.iter().any(|s| (s - r as f64 / 100.0).abs() < 0.055)), "{shapes:?}");
        // The video card packs four pixels into one and two lines into one.
        assert!(sizes((4208, 3120)).iter().all(|s| s.0 % 8 == 0 && s.1 % 4 == 0 || *s == (1920, 1080) || *s == (3840, 2160)));
    }

    #[test]
    fn wishes_come_over_the_socket() {
        let w = Wishes::read(&[ask::SET, 0b1101, (-1000i32) as u32, 2500, 0xffff | 0x8000 << 16, 7]);
        assert_eq!((w.hold, w.torch, w.bright, w.shift, w.zoom, w.touch), ([true, false], true, true, -1.0, 2.5, 7));
        assert!(w.at.is_some_and(|p| p[0] == 1.0 && (p[1] - 0.5).abs() < 1e-3));
        // Nothing beyond what the camera has, and no touch at all.
        assert_eq!(Wishes::read(&[ask::SET, 0, 1 << 30, 1 << 30, 0, 0]), Wishes { shift: 3.0, zoom: 8.0, ..Wishes::default() });
    }

    #[test]
    fn a_phone_has_its_cameras_on_their_sides() {
        assert_eq!((orientation(Side::Back, 270), orientation(Side::Front, 90)), (90, 270));
        assert_eq!((orientation(Side::Back, 0), orientation(Side::Front, 0)), (0, 0));
    }

    #[test]
    fn frames_go_only_where_there_is_room() {
        let (mut other, out) = UnixStream::pair().unwrap();
        let mut s = State { out, memory: Some(Shared::new(4096, 2).unwrap()), free: vec![1], on: true };
        s.hand([say::BUFFERS, 4096, 2, 0, 0, 0]).unwrap();
        s.frame(&[7; 100], Duration::from_micros(5_000_003), Sight { dark: true, steady: false, seeks: true, time: Duration::from_millis(10), gain: 2.0, after: 1.5, lens: 0.25 });
        // Nothing is free now.
        s.frame(&[8; 100], Duration::from_secs(6), Sight::default());
        drop(s);
        let mut all = Vec::new();
        other.read_to_end(&mut all).unwrap();
        assert_eq!(all[24..], bytes(&[say::LIGHT, 10_000, 200, 150, 250, 0, say::FRAME, 1, 100, 5, 3, 5]));
    }
}
