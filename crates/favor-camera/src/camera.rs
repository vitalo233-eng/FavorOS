//! Finds the cameras of the machine and opens them: bare sensors behind the receivers of a chip
//! (tablets, phones, many laptops) and cameras that make the picture themselves (USB).

use crate::frame::{Frame, Made};
use std::collections::VecDeque;
use crate::hw::media::{self, Media, Step};
use crate::hw::v4l::{self, cid, Knobs, Layout, Mode, Node, Range, Raw, Stream};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Front,
    Back,
    Outside,
}

/// A mode of a bare sensor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SensorMode {
    pub width: u32,
    pub height: u32,
    pub code: u32,
    pub raw: Raw,
}

#[derive(Debug, Clone)]
pub enum Kind {
    /// Gives what the pixels saw; the picture is made here.
    Sensor { media: PathBuf, sensor: PathBuf, lens: Option<PathBuf>, flash: Option<PathBuf>, modes: Vec<SensorMode> },
    /// Gives a picture.
    Ready { node: PathBuf, modes: Vec<Mode> },
}

#[derive(Debug, Clone)]
pub struct Camera {
    /// The same after a restart: the sensor with its bus, or the card with its port.
    pub id: String,
    /// The sensor or the name of the product.
    pub name: String,
    pub side: Side,
    /// How far the picture has to be turned clockwise to stand upright on the panel as built.
    pub rotation: u32,
    pub kind: Kind,
}

/// The chip in a name like «s5kjns 5-0056».
pub fn chip(name: &str) -> &str {
    name.split_whitespace().next().unwrap_or(name)
}

fn is_picture(format: u32) -> bool {
    [b"MJPG", b"YUYV", b"NV12", b"JPEG", b"UYVY", b"YU12", b"RGB3", b"BGR3"].iter().any(|f| v4l::fourcc(f) == format)
}

/// All cameras, those of the case first, the back one before the front one.
pub fn all() -> Vec<Camera> {
    let mut out = Vec::new();
    let mut taken = Vec::new();
    for m in media::all() {
        for e in &m.graph.entities {
            if m.graph.sensors().next().is_some() {
                taken.extend(e.node.clone());
            }
        }
        out.extend(m.graph.sensors().filter_map(|s| sensor(&m, s)));
    }
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("video")) && !taken.contains(p))
        .collect();
    nodes.sort_by_key(|p| p.to_string_lossy().trim_start_matches(|c: char| !c.is_ascii_digit()).parse::<u32>().unwrap_or(0));
    out.extend(nodes.iter().filter_map(|n| ready(n)));
    out.sort_by_key(|c| match c.side {
        Side::Back => 0,
        Side::Front => 1,
        Side::Outside => 2,
    });
    out
}

/// The largest mode goes first, but not one with every pixel of a sensor that has four of a colour
/// side by side: ten frames a second, and the colours lie in another order than the kernel has
/// names for. Such a sensor is a large one and has a mode of half the size with the four together.
fn best_first(modes: &mut [SensorMode]) {
    let all = modes.to_vec();
    let fours = |m: &SensorMode| {
        m.width as u64 * m.height as u64 > 24_000_000
            && all.iter().any(|h| h.width.abs_diff(m.width / 2) <= 16 && h.height.abs_diff(m.height / 2) <= 16)
    };
    modes.sort_by_key(|m| (fours(m), std::cmp::Reverse((m.width as u64 * m.height as u64, m.raw.bits))));
}

fn sensor(m: &Media, s: &media::Entity) -> Option<Camera> {
    let path = s.node.clone()?;
    if m.graph.ways(s.id).is_empty() {
        return None;
    }
    let knobs = Knobs::open(&path).ok()?;
    let mut modes: Vec<SensorMode> = v4l::sub_modes(knobs.file())
        .into_iter()
        .filter_map(|(width, height, code)| Some(SensorMode { width, height, code, raw: v4l::raw_of_code(code)?.0 }))
        .collect();
    best_first(&mut modes);
    if modes.is_empty() {
        return None;
    }
    let side = match knobs.get(cid::ORIENTATION) {
        Some(0) => Side::Front,
        Some(1) => Side::Back,
        _ => Side::Outside,
    };
    let helper = |f| m.graph.helper(s.id, f).and_then(|e| e.node.clone());
    Some(Camera {
        id: s.name.clone(),
        name: chip(&s.name).to_string(),
        side,
        rotation: knobs.get(cid::ROTATION).unwrap_or(0).rem_euclid(360) as u32,
        kind: Kind::Sensor { media: m.path.clone(), sensor: path, lens: helper(media::LENS), flash: helper(media::FLASH), modes },
    })
}

fn ready(path: &Path) -> Option<Camera> {
    let n = Node::open(path)?;
    let mut modes: Vec<Mode> = n.modes().into_iter().filter(|m| is_picture(m.format)).collect();
    if modes.is_empty() {
        return None;
    }
    modes.sort_by(|a, b| (b.width * b.height).cmp(&(a.width * a.height)).then(b.fps.total_cmp(&a.fps)));
    Some(Camera {
        id: format!("{}@{}", n.card, n.bus),
        name: n.card.split(':').next().unwrap_or(&n.card).trim().to_string(),
        side: Side::Outside,
        rotation: 0,
        kind: Kind::Ready { node: path.into(), modes },
    })
}

/// What a sensor can do in its present mode, in units people know.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub line: Duration,
    pub exposure: (Duration, Duration),
    pub gain: (f32, f32),
    pub fps: f32,
}

/// How the number of a sensor turns into a gain. Nothing in the kernel tells it, but the number
/// that means «one» is the lowest: 32, 256 or 1024 on linear sensors, and 0 on those of Sony.
pub fn gain_of_code(r: Range, code: i32) -> f32 {
    if r.min > 0 {
        code as f32 / r.min as f32
    } else {
        let full = if r.max < 512 { 512.0 } else { 1024.0 };
        full / (full - code as f32).max(1.0)
    }
}

pub fn code_of_gain(r: Range, gain: f32) -> i32 {
    let g = gain.max(1.0);
    r.fit(if r.min > 0 {
        (g * r.min as f32).round() as i32
    } else {
        let full = if r.max < 512 { 512.0 } else { 1024.0 };
        (full - full / g).round() as i32
    })
}

/// Frames until new gains of the chip show.
const WHITE_DELAY: usize = 2;

fn unit(v: f32) -> i32 {
    (v * 1024.0).round() as i32
}

/// The chip balances white and bends the brightness; matrix, contrast and gain stay ours, for they
/// go by the light of each place.
fn plain(k: &Knobs, white: [f32; 2]) -> io::Result<()> {
    for (id, v) in [(cid::RED_BALANCE, unit(white[0])), (cid::BLUE_BALANCE, unit(white[1])), (cid::DIGITAL_GAIN, 1024), (cid::CONTRAST, 0)] {
        k.set(id, v);
    }
    if let Some(r) = k.range(cid::SATURATION) {
        k.set(cid::SATURATION, r.default);
    }
    k.set_all(cid::COLOUR_MATRIX, &[1024, 0, 0, 0, 1024, 0, 0, 0, 1024])
}

/// The curve of the front ends since the SM8750 has 64 straight pieces, that of those before 256.
fn pieces() -> u32 {
    let of = std::fs::read("/sys/firmware/devicetree/base/compatible").unwrap_or_default();
    let of = String::from_utf8_lossy(&of);
    if ["sm8750", "sm8850"].iter().any(|c| of.contains(c)) { 64 } else { 256 }
}

/// A bare sensor at work.
pub struct SensorRun {
    pub stream: Stream,
    pub mode: SensorMode,
    /// The format in memory (the node may have chosen the unpacked one).
    pub raw: Raw,
    knobs: Knobs,
    lens: Option<Knobs>,
    line: f64,
    blank: i32,
    /// The part of the chip that makes the picture, when it does.
    maker: Option<Knobs>,
    pieces: u32,
    /// Gains of red and blue the chip was given last, the oldest first: they show frames later.
    whites: VecDeque<[f32; 2]>,
    _media: Media,
}

impl SensorRun {
    pub fn start(cam: &Camera, mode: SensorMode, buffers: u32) -> io::Result<Self> {
        Self::begin(cam, mode, buffers, None)
    }

    /// The same, but the chip makes the picture (NV12, full range) of this size by itself, with
    /// these gains of red and blue. Fails with `Unsupported` where it cannot.
    pub fn start_made(cam: &Camera, mode: SensorMode, buffers: u32, to: (u32, u32), white: [f32; 2]) -> io::Result<Self> {
        let mut run = Self::begin(cam, mode, buffers, Some((to, white)))?;
        run.whites.push_back(white);
        Ok(run)
    }

    fn begin(cam: &Camera, mode: SensorMode, buffers: u32, made: Option<((u32, u32), [f32; 2])>) -> io::Result<Self> {
        let Kind::Sensor { media, sensor, lens, .. } = &cam.kind else { return Err(io::ErrorKind::InvalidInput.into()) };
        let mut m = Media::open(media)?;
        m.lock().map_err(|_| io::Error::from(io::ErrorKind::ResourceBusy))?;
        let id = m.graph.sensors().find(|s| s.name == cam.id).map(|s| s.id).ok_or(io::ErrorKind::NotFound)?;
        let mut last = io::Error::from(if made.is_some() { io::ErrorKind::Unsupported } else { io::ErrorKind::NotFound });
        for way in m.graph.ways(id) {
            let maker = way.last().and_then(|s| m.graph.entity(s.from.0)?.node.clone()).and_then(|p| Knobs::open(&p).ok()).filter(|k| k.range(cid::RED_BALANCE).is_some());
            if maker.is_some() != made.is_some() {
                continue;
            }
            match Self::carry(&mut m, &way, mode, made.map(|m| m.0)) {
                Ok((node, layout, raw)) => {
                    let mut knobs = Knobs::open(sensor)?;
                    knobs.refresh();
                    // The lens wakes with its file and sleeps when it is closed.
                    let lens = lens.as_deref().and_then(|l| Knobs::open(l).ok());
                    let rate = knobs.get64(cid::PIXEL_RATE).unwrap_or(0) as f64;
                    let across = (mode.width as i32 + knobs.get(cid::HBLANK).unwrap_or(0)) as f64;
                    let line = if rate > 0.0 { across / rate } else { 1.0 / 30.0 / mode.height as f64 };
                    // A sensor keeps the long frames of the last night picture.
                    let blank = knobs.get(cid::VBLANK).unwrap_or(0);
                    if let (Some(k), Some((_, white))) = (&maker, made) {
                        plain(k, white)?;
                    }
                    let stream = node.start(layout, buffers)?;
                    return Ok(Self { stream, mode, raw, knobs, lens, line, blank, maker, pieces: pieces(), whites: VecDeque::new(), _media: m });
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Gives every part of the way the format of the sensor.
    fn carry(m: &mut Media, way: &[Step], mode: SensorMode, made: Option<(u32, u32)>) -> io::Result<(Node, Layout, Raw)> {
        m.connect(way)?;
        let file = |id: u32| {
            let p = m.graph.entity(id).and_then(|e| e.node.clone()).ok_or(io::ErrorKind::NotFound)?;
            Ok::<_, io::Error>((super::hw::ioctl::open(&p)?, p))
        };
        let mut now = (mode.width, mode.height, mode.code);
        for (i, s) in way.iter().enumerate() {
            let from = file(s.from.0)?.0;
            if let (Some(to), true) = (made, i + 1 == way.len()) {
                // The part before the node takes raw frames and gives a finished picture.
                v4l::sub_scale(&from, way[i - 1].to.1, to)?;
                let (w, h, _) = v4l::sub_format(&from, s.from.1, None)?;
                let node = Node::open(&file(s.to.0)?.1).ok_or(io::ErrorKind::Unsupported)?;
                // Lines lie as far apart as video cards like them.
                let l = node.set_wide(w, h, v4l::fourcc(b"NV12"), w.next_multiple_of(256))?;
                return if (l.width, l.height) == (w, h) { Ok((node, l, mode.raw)) } else { Err(io::ErrorKind::Unsupported.into()) };
            }
            let got = v4l::sub_format(&from, s.from.1, Some(now))?;
            if got != now {
                return Err(io::Error::new(io::ErrorKind::Unsupported, format!("{:?} became {got:?}", now)));
            }
            now = got;
            if i + 1 < way.len() {
                let to = file(s.to.0)?.0;
                now = v4l::sub_format(&to, s.to.1, Some(now))?;
            }
        }
        let path = file(way.last().ok_or(io::ErrorKind::NotFound)?.to.0)?.1;
        let node = Node::open(&path).ok_or(io::ErrorKind::Unsupported)?;
        let (_, want) = v4l::raw_of_code(now.2).ok_or(io::ErrorKind::Unsupported)?;
        let mut last = io::Error::from(io::ErrorKind::Unsupported);
        for f in want {
            match node.set(now.0, now.1, f) {
                Ok(l) if (l.width, l.height) == (now.0, now.1) => return Ok((node, l, v4l::raw_of_format(f).unwrap())),
                Ok(_) => {}
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn exposure_range(&self) -> Range {
        self.knobs.range(cid::EXPOSURE).unwrap_or(Range { min: 1, max: 1, step: 1, default: 1, writable: false })
    }

    fn gain_range(&self) -> Range {
        self.knobs.range(cid::ANALOGUE_GAIN).unwrap_or(Range { min: 1, max: 1, step: 1, default: 1, writable: false })
    }

    pub fn limits(&self) -> Limits {
        let e = self.exposure_range();
        let g = self.gain_range();
        let v = self.knobs.range(cid::VBLANK);
        let time = |l: i32| Duration::from_secs_f64(l.max(1) as f64 * self.line);
        // The exposure ends a few lines before the frame does; a longer frame lets it grow.
        let spare = self.mode.height as i32 + self.blank - e.max;
        let longest = v.filter(|v| v.writable).map_or(e.max, |v| self.mode.height as i32 + v.max - spare.max(0));
        Limits {
            line: time(1),
            exposure: (time(e.min), time(longest.max(e.max))),
            gain: (1.0, gain_of_code(g, g.max)),
            fps: self.rate(self.blank),
        }
    }

    fn rate(&self, blank: i32) -> f32 {
        (1.0 / (self.line * (self.mode.height as i32 + blank) as f64)) as f32
    }

    /// Sets the time of light and the gain. A frame gets longer when the time asks for it.
    /// Returns what the sensor took.
    pub fn expose(&mut self, time: Duration, gain: f32) -> (Duration, f32) {
        let lines = (time.as_secs_f64() / self.line).round() as i32;
        if let Some(v) = self.knobs.range(cid::VBLANK).filter(|v| v.writable) {
            let spare = (self.mode.height as i32 + self.blank - self.exposure_range().max).clamp(0, 64);
            let need = v.fit((lines + spare - self.mode.height as i32).max(v.default));
            if need != self.blank && self.knobs.set(cid::VBLANK, need).is_some() {
                self.blank = need;
                self.knobs.refresh();
            }
        }
        let l = self.knobs.set(cid::EXPOSURE, lines).unwrap_or(lines);
        let g = self.gain_range();
        let code = self.knobs.set(cid::ANALOGUE_GAIN, code_of_gain(g, gain)).unwrap_or(g.min);
        (Duration::from_secs_f64(l as f64 * self.line), gain_of_code(g, code))
    }

    /// The chip makes the picture.
    pub fn made(&self) -> Option<Made> {
        self.maker.as_ref().map(|_| Made { white: self.whites.front().copied().unwrap_or([1.0; 2]), pieces: self.pieces })
    }

    /// A frame with all that is known of it.
    pub fn frame(&self, index: usize, black: f32) -> Frame<'_> {
        let (data, l) = (self.stream.data(index), self.stream.layout);
        match self.made() {
            Some(made) => Frame::Made { data, l, made },
            None => Frame::Raw { data, l, raw: self.raw, black },
        }
    }

    /// Tells the chip what is white, once for every frame.
    pub fn balance(&mut self, white: [f32; 2]) {
        let Some(k) = &self.maker else { return };
        // Steps nobody sees are not worth an order.
        let last = self.whites.back().copied().unwrap_or([0.0; 2]);
        let next = if last.iter().zip(&white).any(|(a, b)| (a / b - 1.0).abs() > 0.004) {
            k.set(cid::RED_BALANCE, unit(white[0]));
            k.set(cid::BLUE_BALANCE, unit(white[1]));
            white
        } else {
            last
        };
        self.whites.push_back(next);
        while self.whites.len() > WHITE_DELAY + 1 {
            self.whites.pop_front();
        }
    }

    /// Colours and brightness of a picture the chip makes: gains of red and blue, a gain for all,
    /// the matrix row by row.
    pub fn paint(&self, white: [f32; 2], gain: f32, matrix: [f32; 9]) -> io::Result<()> {
        let k = self.maker.as_ref().ok_or(io::ErrorKind::Unsupported)?;
        k.set(cid::RED_BALANCE, unit(white[0]));
        k.set(cid::BLUE_BALANCE, unit(white[1]));
        k.set(cid::DIGITAL_GAIN, unit(gain));
        k.set_all(cid::COLOUR_MATRIX, &matrix.map(unit))
    }

    pub fn lens(&self) -> Option<Range> {
        self.lens.as_ref()?.range(cid::FOCUS_ABSOLUTE)
    }

    /// Moves the lens; the greatest number is the nearest.
    pub fn focus(&self, at: i32) -> Option<i32> {
        self.lens.as_ref()?.set(cid::FOCUS_ABSOLUTE, at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gains_of_linear_sensors_and_those_of_sony() {
        let r = |min, max| Range { min, max, step: 1, default: min, writable: true };
        assert_eq!(gain_of_code(r(32, 2048), 64), 2.0);
        assert_eq!(code_of_gain(r(1024, 16384), 4.0), 4096);
        assert_eq!(gain_of_code(r(0, 978), 512), 2.0);
        assert_eq!(code_of_gain(r(0, 978), 2.0), 512);
        assert_eq!(code_of_gain(r(0, 240), 2.0), 240);
        assert_eq!(code_of_gain(r(32, 512), 999.0), 512);
    }

    #[test]
    fn pixels_in_fours_come_last() {
        let raw = v4l::raw_of_format(v4l::fourcc(b"pgAA")).unwrap();
        let order = |sizes: &[(u32, u32)]| {
            let mut m: Vec<SensorMode> = sizes.iter().map(|s| SensorMode { width: s.0, height: s.1, code: 0, raw }).collect();
            best_first(&mut m);
            m.iter().map(|m| m.width).collect::<Vec<_>>()
        };
        assert_eq!(order(&[(8160, 6144), (4080, 3072)]), [4080, 8160]);
        assert_eq!(order(&[(3264, 1836), (6528, 4896), (3264, 2448)]), [3264, 3264, 6528]);
        // An ordinary sensor keeps all its pixels.
        assert_eq!(order(&[(2104, 1560), (4208, 3120)]), [4208, 2104]);
    }

    #[test]
    fn the_chip_is_the_first_word() {
        assert_eq!(chip("s5kjns 5-0056"), "s5kjns");
    }
}
