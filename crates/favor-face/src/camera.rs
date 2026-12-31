//! Frames of the camera that looks at the person: the front one of a device before one that is
//! plugged in. An infrared one beside it is a second witness and never enough alone.

use crate::pic::Pic;
use favor_camera::camera::{self, Camera, Kind, Side};
use favor_camera::hw::v4l::{fourcc, Mode, Node, Stream};
use favor_camera::session::{decode, News, Order, Picture, Session, Settings};
use favor_camera::tuning::Tuning;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    None,
    Busy,
    /// The camera gives nothing.
    Silent,
}

/// A camera to look with.
pub enum Found {
    /// Gives finished frames by itself, in colour or (infrared) grey.
    Node { path: PathBuf, mode: Mode, grey: bool },
    /// A bare sensor of the device; its picture is made on the video card.
    Sensor(Box<Camera>),
}

/// The mode for a face: near 640×480, quick, and one of `formats`.
fn mode(all: &[Mode], formats: &[&[u8; 4]]) -> Option<Mode> {
    let want = 640.0 * 480.0;
    all.iter()
        .filter(|m| formats.iter().any(|f| fourcc(f) == m.format) && m.width.min(m.height) >= 240 && m.width <= 1920)
        .min_by(|a, b| {
            let cost = |m: &Mode| (m.width as f32 * m.height as f32 / want).log2().abs() + if m.fps < 14.0 { 4.0 } else { 0.0 };
            cost(a).total_cmp(&cost(b))
        })
        .cloned()
}

fn nodes() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("video")))
        .collect();
    v.sort();
    v
}

/// A camera with its own infrared lamp gives grey pictures and nothing else.
fn infrared(path: &Path) -> Option<Found> {
    let n = Node::open(path)?;
    if n.driver != "uvcvideo" {
        return None;
    }
    let modes = n.modes();
    if modes.is_empty() || modes.iter().any(|m| m.format != fourcc(b"GREY")) {
        return None;
    }
    Some(Found::Node { path: path.into(), mode: mode(&modes, &[b"GREY"])?, grey: true })
}

/// The infrared camera beside it, as laptops have.
pub fn find_infrared() -> Option<Found> {
    nodes().iter().find_map(|n| infrared(n))
}

/// The camera that looks at the person. Asks the devices what they are, never for a picture.
pub fn find() -> Option<Found> {
    let all = camera::all();
    let of = |c: Camera| match &c.kind {
        Kind::Ready { node, modes } => Some(Found::Node { path: node.clone(), mode: mode(modes, &[b"YUYV", b"MJPG", b"JPEG"])?, grey: false }),
        Kind::Sensor { .. } => Some(Found::Sensor(Box::new(c))),
    };
    let side = |c: &Camera| match c.side {
        Side::Front => 0,
        Side::Outside => 1,
        // It looks away from the person.
        Side::Back => 2,
    };
    let mut all: Vec<Camera> = all.into_iter().filter(|c| c.side != Side::Back).collect();
    all.sort_by_key(side);
    all.into_iter().find_map(of)
}

enum Source {
    Node(Stream),
    Sensor { news: Receiver<News>, _session: Session },
}

/// A camera at work. Dropped: it is off.
pub struct Eye {
    source: Source,
    grey: bool,
    /// Whether it turns with the device, so that a face may lie on its side.
    pub turns: bool,
    /// Living people are often taken for pictures on this camera.
    pub doubted: bool,
}

impl Eye {
    pub fn open(f: &Found) -> Result<Self, Trouble> {
        match f {
            Found::Node { path, mode, grey } => {
                let busy = |e: std::io::Error| if e.raw_os_error() == Some(libc::EBUSY) { Trouble::Busy } else { Trouble::Silent };
                let n = Node::open(path).ok_or(Trouble::None)?;
                let l = n.set(mode.width, mode.height, mode.format).map_err(busy)?;
                n.set_rate(30.min(mode.fps.round() as u32).max(1));
                Ok(Self { source: Source::Node(n.start(l, 4).map_err(busy)?), grey: *grey, turns: false, doubted: false })
            }
            Found::Sensor(cam) => {
                let (tx, news) = channel();
                let s = Session::start(None, move |n| {
                    let _ = tx.send(n);
                });
                // Upright as the device is held upright; a mirror as the camera program shows it.
                s.send(Order::Size(720, 960));
                // Its own search for faces stays: it sets the light by them.
                s.send(Order::Set(Box::new(Settings { aspect: 0.75, codes: false, judge: true, ..Settings::default() })));
                s.send(Order::Open(cam.clone()));
                Ok(Self { source: Source::Sensor { news, _session: s }, grey: false, turns: true, doubted: Tuning::of(camera::chip(&cam.name)).plain_faces })
            }
        }
    }

    /// The newest frame: those that came while the last one was looked at are passed over.
    pub fn next(&mut self, wait: Duration) -> Result<Option<Pic>, Trouble> {
        match &self.source {
            Source::Node(s) => {
                let fail = |_| Trouble::Silent;
                let Some(mut t) = s.next(wait).map_err(fail)? else { return Ok(None) };
                while let Some(n) = s.next(Duration::ZERO).map_err(fail)? {
                    s.give_back(t.index).map_err(fail)?;
                    t = n;
                }
                let l = s.layout;
                let data = s.data(t.index);
                let data = &data[..t.used.min(data.len())];
                let p = if t.damaged {
                    None
                } else if self.grey {
                    grey(data, l.width as usize, l.height as usize, l.stride as usize)
                } else {
                    decode(data, l).ok().map(|(px, w, h)| of_rgba(&px, w, h))
                };
                s.give_back(t.index).map_err(fail)?;
                Ok(p)
            }
            Source::Sensor { news, .. } => {
                let mut last = None;
                let until = std::time::Instant::now() + wait;
                loop {
                    let left = if last.is_some() { Duration::ZERO } else { until.saturating_duration_since(std::time::Instant::now()) };
                    match news.recv_timeout(left) {
                        Ok(News::Picture(Picture::Pixels { rgba, w, h })) => last = Some((rgba, w, h)),
                        Ok(News::Lost(e)) => return Err(if e == "busy" { Trouble::Busy } else { Trouble::Silent }),
                        Ok(_) => {}
                        Err(RecvTimeoutError::Timeout) => return Ok(last.map(|(px, w, h)| of_rgba(&px, w, h).mirrored())),
                        Err(RecvTimeoutError::Disconnected) => return Err(Trouble::Silent),
                    }
                }
            }
        }
    }
}

fn of_rgba(px: &[u8], w: u32, h: u32) -> Pic {
    Pic { width: w as usize, height: h as usize, rgb: px.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect() }
}

fn grey(data: &[u8], w: usize, h: usize, stride: usize) -> Option<Pic> {
    let mut g = Vec::with_capacity(w * h);
    for y in 0..h {
        g.extend_from_slice(data.get(y * stride..)?.get(..w)?);
    }
    Some(Pic::grey(w, h, &g))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_quick_mode_is_picked() {
        let m = |width, height, f: &[u8; 4], fps| Mode { width, height, format: fourcc(f), fps };
        let all = [m(3840, 2160, b"MJPG", 30.0), m(1280, 720, b"MJPG", 30.0), m(640, 480, b"YUYV", 5.0), m(640, 360, b"MJPG", 30.0), m(160, 120, b"YUYV", 30.0)];
        assert_eq!(mode(&all, &[b"YUYV", b"MJPG"]).map(|m| (m.width, m.height)), Some((640, 360)));
        assert!(mode(&all, &[b"GREY"]).is_none());
    }

    #[test]
    fn grey_lines_may_have_a_tail() {
        let p = grey(&[1, 2, 0, 3, 4, 0], 2, 2, 3).unwrap();
        assert_eq!(p.rgb, [1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4]);
        assert!(grey(&[1, 2, 0, 3], 2, 2, 3).is_none());
    }
}
