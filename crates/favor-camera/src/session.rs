//! The camera at work: a thread that takes frames, keeps them well lit and sharp, draws the
//! finder and collects photos. Another thread develops them, so the finder never stops.

use crate::burst::{Joiner, Shot};
use crate::camera::{self, Camera, Kind, SensorRun, Side};
use crate::code::Code;
use crate::control::{self, Aim, Exposure, Focus, Meter, Program, Stats, White};
use crate::depth::Depth;
use crate::film::Film;
use crate::gl::{Gl, Shared, Store, Texture};
use crate::hw::v4l::{cid, fourcc, Knobs, Layout, Node, Raw, Stream};
use crate::isp::{Isp, Light, Look, View};
use crate::lamp::Lamp;
use crate::mind::{self, Ask, Cutout, Watch};
use crate::photo::{self, Facts};
use crate::tuning::Tuning;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Photo,
    Night,
    Video,
    Pro,
    /// A person before a soft background.
    Portrait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flash {
    Off,
    /// When it is dark.
    Auto,
    On,
    /// Shines all the time.
    Torch,
}

/// Everything a person can set.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub mode: Mode,
    pub flash: Flash,
    pub look: Look,
    /// Width against height of the picture as seen; zero is the whole sensor.
    pub aspect: f32,
    pub zoom: f32,
    /// Brighter or darker, in stops.
    pub shift: f32,
    pub raw: bool,
    pub zebra: bool,
    pub peak: bool,
    /// By hand; `None` leaves it to the camera.
    pub time: Option<Duration>,
    pub gain: Option<f32>,
    pub kelvin: Option<f32>,
    /// Far is 0, near is 1.
    pub lens: Option<f32>,
    /// Times a second the lamps blink: twice the mains.
    pub blink: u32,
    /// Photos of the front camera as in a mirror.
    pub mirror: bool,
    /// Degrees the content of the screen is turned on the panel.
    pub screen: u32,
    pub fps: u32,
    /// Finds faces and goes by them.
    pub faces: bool,
    /// Reads QR codes in the finder.
    pub codes: bool,
    /// How soft the background of a portrait is, 0..1.
    pub blur: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: Mode::Photo,
            flash: Flash::Off,
            look: Look::default(),
            aspect: 0.0,
            zoom: 1.0,
            shift: 0.0,
            raw: false,
            zebra: false,
            peak: false,
            time: None,
            gain: None,
            kelvin: None,
            lens: None,
            blink: 100,
            mirror: false,
            screen: 0,
            fps: 30,
            faces: true,
            codes: true,
            blur: 0.5,
        }
    }
}

pub enum Order {
    Open(Box<Camera>),
    Set(Box<Settings>),
    /// Pixels the finder has on the screen.
    Size(u32, u32),
    /// Sharp and well lit at this place of the finder (of one); `None` is everywhere again.
    Touch(Option<[f32; 2]>),
    Shoot,
    Film(bool),
    /// The window is done with a texture.
    Back(u32),
    /// Gives the camera to other programs until the next `Open`.
    Sleep,
}

pub enum Picture {
    Texture { id: NonZeroU32, w: u32, h: u32 },
    Pixels { rgba: Vec<u8>, w: u32, h: u32 },
}

/// The camera in numbers, for the edge of the finder.
#[derive(Debug, Clone, PartialEq)]
pub struct Now {
    pub time: Duration,
    pub gain: f32,
    pub kelvin: f32,
    /// 0 far, 1 near; `None` without a lens that moves.
    pub lens: Option<f32>,
    pub searching: bool,
    pub steps: [u32; control::STEPS],
    pub limits: Option<camera::Limits>,
    pub fps: f32,
    /// A hand would shake a single frame in this light.
    pub dark: bool,
    /// Width against height of all the camera sees, as it stands on the screen.
    pub ratio: f32,
    pub lamp: bool,
}

pub enum News {
    Picture(Picture),
    Now(Box<Now>),
    /// Left, top, width and height of each face in the finder, of one.
    Faces(Vec<[f32; 4]>),
    /// A portrait without anybody to take it of, or not so any more.
    Nobody(bool),
    /// A code in sight, or none any more.
    Code(Option<Code>),
    /// The frames are taken: the hand may move.
    Taken,
    Saved { path: PathBuf, small: Vec<u8>, w: u32, h: u32 },
    Filming(bool),
    /// There is no picture any more: «busy», «silent» or the words of the system.
    Lost(String),
    /// A photo or a film did not come out.
    Failed(String),
}

pub struct Session {
    orders: Option<Sender<Order>>,
    thread: Option<JoinHandle<()>>,
}

/// Waits until the photos and films that were begun are written and the video card is let go.
impl Drop for Session {
    fn drop(&mut self) {
        self.orders = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Session {
    /// `news` is called on the threads of the camera.
    pub fn start(shared: Option<Shared>, news: impl Fn(News) + Send + Sync + Clone + 'static) -> Self {
        let (orders, inbox) = channel();
        let thread = std::thread::Builder::new()
            .name("favor-camera".into())
            .spawn(move || {
                let tell = news.clone();
                if let Err(e) = run(shared, inbox, news) {
                    tell(News::Lost(e));
                }
            })
            .expect("a thread");
        Self { orders: Some(orders), thread: Some(thread) }
    }

    pub fn send(&self, o: Order) {
        if let Some(to) = &self.orders {
            let _ = to.send(o);
        }
    }
}

/// Turn of the picture in quarters clockwise, so that it stands upright on the screen.
/// `rotation` is what the kernel says of the sensor: how far the picture must go against the clock
/// on the panel as built; `screen` is how the desktop is turned on the panel.
pub fn turn(side: Side, rotation: u32, screen: u32) -> u32 {
    let own = 360 - rotation % 360;
    let t = match side {
        Side::Back => own + screen,
        Side::Front => own + 360 - screen % 360,
        Side::Outside => return 0,
    };
    t % 360 / 90
}

/// A camera at work, of either kind.
enum Source {
    Sensor(Box<SensorRun>),
    Ready { stream: Stream, knobs: Option<Knobs> },
}

struct Work {
    source: Source,
    cam: Camera,
    tuning: Tuning,
    meter: Meter,
    white: White,
    focus: Option<Focus>,
    light: Light,
    exposure: Exposure,
    /// Frames of the photo that is being taken.
    wanted: Option<Wanted>,
    lamp: Option<Lamp>,
    /// Frames until the photo, while the light of the lamp is measured.
    lit: u32,
    seen: u32,
    last: Instant,
    fps: f32,
    /// Where someone touched the finder.
    touched: Option<Touched>,
    /// The main face in the finder, and when it was seen.
    face: Option<([f32; 2], Instant)>,
}

/// A place someone chose counts until the scene is another one.
struct Touched {
    at: [f32; 2],
    /// The light of the scene then, and for how many frames it has been another.
    light: Vec<f32>,
    odd: u32,
}

impl Touched {
    /// Whether the place is still good for a scene lit like this.
    fn holds(&mut self, light: Vec<f32>) -> bool {
        if self.light.len() != light.len() {
            self.light = light;
            return true;
        }
        let off = self.light.iter().zip(&light).map(|(a, b)| (a - b).abs().min(3.0)).sum::<f32>() / light.len().max(1) as f32;
        self.odd = if off > 0.8 { self.odd + 1 } else { 0 };
        self.odd < 24
    }
}

struct Wanted {
    skip: u32,
    left: u32,
    frames: Vec<Vec<u8>>,
    exposure: Exposure,
    light: Light,
    view: View,
    look: Look,
    raw: bool,
    blur: Option<f32>,
}

/// What the developing thread gets.
struct Job {
    frames: Vec<Vec<u8>>,
    layout: Layout,
    raw: Option<Raw>,
    tuning: Tuning,
    light: Light,
    view: View,
    look: Look,
    keep_raw: bool,
    /// A portrait, and how soft its background is.
    blur: Option<f32>,
    facts: Facts,
}

impl Work {
    fn open(cam: Camera, s: &Settings) -> Result<Self, String> {
        let tuning = if matches!(cam.kind, Kind::Sensor { .. }) { Tuning::of(&cam.name) } else { Tuning::default() };
        let busy = |e: std::io::Error| if e.kind() == std::io::ErrorKind::ResourceBusy { "busy".to_string() } else { e.to_string() };
        let mut focus = None;
        let exposure = Exposure { time: Duration::from_millis(10), gain: 2.0, after: 1.0 };
        let source = match &cam.kind {
            Kind::Sensor { modes, .. } => {
                let mut run = SensorRun::start(&cam, modes[0], 6).map_err(busy)?;
                run.expose(exposure.time, exposure.gain);
                if let Some(r) = run.lens() {
                    let mut f = Focus::new(tuning.lens.unwrap_or([r.min, r.max]), tuning.lens_step);
                    f.start();
                    focus = Some(f);
                }
                Source::Sensor(Box::new(run))
            }
            Kind::Ready { node, modes } => {
                let n = Node::open(node).ok_or("no camera")?;
                let film = s.mode == Mode::Video;
                // The largest that still moves; for photos a slower one will do.
                let good = |m: &&crate::hw::v4l::Mode| [*b"MJPG", *b"JPEG", *b"YUYV"].iter().any(|f| fourcc(f) == m.format);
                let m = modes
                    .iter()
                    .filter(good)
                    .max_by_key(|m| {
                        let quick = m.fps >= if film { 24.0 } else { 9.0 };
                        (quick, m.width as u64 * m.height as u64, m.fps as u32)
                    })
                    .ok_or("no format we read")?;
                let l = n.set(m.width, m.height, m.format).map_err(busy)?;
                n.set_rate(s.fps.min(m.fps.round() as u32).max(1));
                Source::Ready { stream: n.start(l, 4).map_err(busy)?, knobs: Knobs::open(node).ok() }
            }
        };
        let light = Light { white: tuning.gains(5000.0), kelvin: 5000.0, gain: 1.0, noise: crate::sim::noise_at(&tuning, 2.0) };
        let mut meter = Meter::default();
        meter.given(exposure);
        let lamp = if cam.side == Side::Back { Lamp::find() } else { None };
        Ok(Self { source, cam, tuning, meter, white: White::default(), focus, light, exposure, wanted: None, lamp, lit: 0, seen: 0, last: Instant::now(), fps: 0.0, touched: None, face: None })
    }

    fn stream(&self) -> &Stream {
        match &self.source {
            Source::Sensor(r) => &r.stream,
            Source::Ready { stream, .. } => stream,
        }
    }

    fn view(&self, s: &Settings, aspect: f32) -> View {
        let l = self.stream().layout;
        let turn = turn(self.cam.side, self.cam.rotation, s.screen);
        // The front camera shows a mirror; an outside one too, for it looks at its owner.
        let mirror = self.cam.side != Side::Back;
        let v = View { turn, mirror, zebra: s.zebra, peak: s.peak, ..View::default() };
        let own = if turn % 2 == 0 { l.width as f32 / l.height as f32 } else { l.height as f32 / l.width as f32 };
        v.part(l.width, l.height, if aspect > 0.0 { aspect } else { own }, s.zoom, [0.5, 0.5])
    }

    fn program(&self, s: &Settings, limits: &camera::Limits) -> Program {
        let film = s.mode == Mode::Video;
        let longest = if film { Duration::from_secs_f32(1.0 / s.fps.max(1) as f32) } else { limits.exposure.1.min(Duration::from_millis(66)) };
        Program {
            time: (limits.exposure.0, longest),
            steady: Duration::from_micros(if film { 1_000_000 / s.fps.max(1) as u64 } else { 33_333 }),
            gain: limits.gain.1,
            blink: if s.blink > 0 { Duration::from_secs_f64(1.0 / s.blink as f64) } else { Duration::ZERO },
        }
    }

    /// How the frames of a photo are lit: many short ones instead of a long one a hand would shake.
    fn plan(&self, s: &Settings, limits: &camera::Limits) -> (Exposure, u32) {
        let e = self.exposure;
        if s.mode == Mode::Pro && (s.time.is_some() || s.gain.is_some()) {
            return (e, 1);
        }
        let (steady, most) = if s.mode == Mode::Night { (Duration::from_millis(80), 16) } else { (Duration::from_millis(40), 9) };
        let whole = e.whole() * if s.mode == Mode::Night { 1.5 } else { 1.0 };
        let p = Program { steady, time: (limits.exposure.0, steady.min(limits.exposure.1)), ..self.program(s, limits) };
        let (time, gain) = p.share(whole / e.after.max(1.0));
        let after = (whole / (time.as_secs_f32() * gain)).clamp(1.0, 24.0);
        // The noise seen in the end: that of the gain, stretched by what is added after.
        let n = (1.5 + 1.6 * (gain * after).max(1.0).log2()).round() as u32;
        (Exposure { time, gain, after }, n.clamp(if s.mode == Mode::Night { 8 } else { 3 }, most))
    }
}

fn run(shared: Option<Shared>, inbox: Receiver<Order>, news: impl Fn(News) + Send + Sync + Clone + 'static) -> Result<(), String> {
    let gl = Gl::new(shared)?;
    let common = gl.shared;
    let mut isp = Isp::new(gl, Tuning::default())?;
    let (jobs, work) = channel::<Job>();
    let tell = news.clone();
    let dev = std::thread::Builder::new().name("favor-camera-dev".into()).spawn(move || develop(work, tell)).map_err(|e| e.to_string())?;
    // Films that are still being written.
    let mut writers: Vec<JoinHandle<()>> = Vec::new();
    let mut s = Settings::default();
    let mut size = (1280u32, 960u32);
    let mut w: Option<Work> = None;
    let mut film: Option<Film> = None;
    // Finders: those free, and those the window has.
    let mut free: Vec<Texture> = Vec::new();
    let mut away: Vec<Texture> = Vec::new();
    let (maker, model) = photo::machine();
    let mut told = Instant::now();
    let mut eyes = Eyes::default();
    'work: loop {
        // Without a camera there is nothing to do but listen.
        loop {
            let o = if w.is_some() {
                match inbox.try_recv() {
                    Ok(o) => o,
                    Err(TryRecvError::Empty) => break,
                    // A photo that was begun is finished first.
                    Err(TryRecvError::Disconnected) if w.as_ref().is_some_and(|w| w.wanted.is_some() || w.lit > 0) => break,
                    Err(TryRecvError::Disconnected) => break 'work,
                }
            } else {
                match inbox.recv() {
                    Ok(o) => o,
                    Err(_) => break 'work,
                }
            };
            match o {
                Order::Open(cam) => {
                    if let Some(f) = film.take() {
                        writers.extend(f.stop());
                        news(News::Filming(false));
                    }
                    // The old camera goes first: both may hang on one receiver.
                    drop(w.take());
                    match Work::open(*cam, &s) {
                        Ok(n) => {
                            isp.change(n.tuning.clone());
                            w = Some(n);
                        }
                        Err(e) => news(News::Lost(e)),
                    }
                }
                Order::Set(n) => {
                    let again = (n.mode == Mode::Video) != (s.mode == Mode::Video);
                    let hands = n.lens.is_none() && s.lens.is_some();
                    s = *n;
                    if let Some(l) = w.as_mut().filter(|w| w.lit == 0 && w.wanted.is_none()).and_then(|w| w.lamp.as_mut()) {
                        l.shine(idle(&s));
                    }
                    if let Some(x) = w.as_mut() {
                        if let (Some(f), true) = (x.focus.as_mut(), hands) {
                            f.start();
                        }
                        if again && matches!(x.source, Source::Ready { .. }) {
                            let cam = x.cam.clone();
                            drop(w.take());
                            match Work::open(cam, &s) {
                                Ok(n) => w = Some(n),
                                Err(e) => news(News::Lost(e)),
                            }
                        }
                    }
                }
                Order::Size(a, b) => size = (a.clamp(16, 4096), b.clamp(16, 4096)),
                Order::Touch(p) => {
                    if let Some(w) = w.as_mut() {
                        w.touched = p.map(|at| Touched { at, light: Vec::new(), odd: 0 });
                        if let Some(f) = w.focus.as_mut() {
                            f.start();
                        }
                    }
                }
                Order::Shoot => {
                    if let Some(w) = w.as_mut().filter(|w| w.wanted.is_none() && w.lit == 0) {
                        let dark = w.meter.scene() < DARK;
                        match w.lamp.as_mut().filter(|_| s.flash == Flash::On || (s.flash == Flash::Auto && dark)) {
                            Some(l) => {
                                l.shine(1.0);
                                w.lit = 20;
                            }
                            None => shoot(w, &s),
                        }
                    }
                }
                Order::Film(on) => {
                    if let (Some(x), true, true) = (w.as_ref(), on, film.is_none()) {
                        let v = x.view(&s, if s.aspect > 0.0 { s.aspect } else if size.0 >= size.1 { 16.0 / 9.0 } else { 9.0 / 16.0 });
                        let l = x.stream().layout;
                        match Film::start(v.size(l.width, l.height), s.fps, news.clone()) {
                            Ok(f) => {
                                film = Some(f);
                                news(News::Filming(true));
                            }
                            Err(e) => news(News::Failed(e)),
                        }
                    } else if let (false, Some(f)) = (on, film.take()) {
                        writers.extend(f.stop());
                        news(News::Filming(false));
                    }
                }
                Order::Back(id) => {
                    if let Some(i) = away.iter().position(|t| t.id.0.get() == id) {
                        free.push(away.remove(i));
                    }
                }
                Order::Sleep => {
                    if let Some(f) = film.take() {
                        writers.extend(f.stop());
                        news(News::Filming(false));
                    }
                    w = None;
                }
            }
        }
        let Some(x) = w.as_mut() else { continue };
        let got = match x.stream().next(Duration::from_millis(1500)) {
            Ok(Some(f)) => f,
            Ok(None) => {
                // A receiver that lost its way is started anew; a camera that never gave a frame,
                // or falls silent again at once, is told of.
                let (cam, seen, again) = (x.cam.clone(), x.seen, x.last.elapsed());
                eprintln!("camera: silent for {again:?} after {seen} frames");
                w = None;
                if seen > 15 {
                    w = Work::open(cam, &s).ok();
                }
                if w.is_none() {
                    news(News::Lost("silent".into()));
                }
                continue;
            }
            Err(e) => {
                news(News::Lost(e.to_string()));
                w = None;
                continue;
            }
        };
        if got.damaged {
            let _ = x.stream().give_back(got.index);
            continue;
        }
        let gap = x.last.elapsed().as_secs_f32();
        x.last = Instant::now();
        x.fps = if x.fps == 0.0 { 1.0 / gap.max(0.001) } else { x.fps * 0.95 + 0.05 / gap.max(0.001) };
        x.seen += 1;
        let step = frame(x, &mut isp, &s, size.0 as f32 / size.1 as f32, got.index, got.used);
        if x.lit > 0 {
            x.lit -= 1;
            if x.lit == 0 {
                shoot(x, &s);
            }
        }
        let layout = x.stream().layout;
        let raw = if let Source::Sensor(r) = &x.source { Some(r.raw) } else { None };
        if let Some(mut p) = x.wanted.take() {
            if p.skip > 0 {
                p.skip -= 1;
                x.wanted = Some(p);
            } else {
                p.frames.push(x.stream().data(got.index)[..got.used.min(x.stream().data(got.index).len())].to_vec());
                p.left -= 1;
                if p.left == 0 {
                    news(News::Taken);
                    if let Some(l) = x.lamp.as_mut() {
                        l.shine(idle(&s));
                    }
                    let facts = Facts {
                        maker: maker.clone(),
                        model: model.clone(),
                        camera: x.cam.name.clone(),
                        time: p.exposure.time,
                        gain: p.exposure.gain,
                        when: photo::now(),
                        width: 0,
                        height: 0,
                        frames: p.frames.len() as u32,
                    };
                    let _ = jobs.send(Job { frames: p.frames, layout, raw, tuning: x.tuning.clone(), light: p.light, view: p.view, look: p.look, keep_raw: p.raw && raw.is_some(), blur: p.blur, facts });
                } else {
                    x.wanted = Some(p);
                }
            }
        }
        let _ = x.stream().give_back(got.index);
        let stats = match step {
            Ok(s) => s,
            // A torn frame of a USB camera: the next one will do.
            Err(_) => continue,
        };
        let v = x.view(&s, size.0 as f32 / size.1 as f32);
        if let Some(f) = film.as_mut() {
            let (fw, fh) = f.size();
            let fv = View { zebra: false, peak: false, mirror: v.mirror && s.mirror, ..x.view(&s, fw as f32 / fh as f32) };
            if let Err(e) = f.frame(&mut isp, &fv, &s.look, &x.light, got.time) {
                news(News::Failed(e));
                film = None;
                news(News::Filming(false));
            }
        }
        let portrait = s.mode == Mode::Portrait;
        eyes.look(x, &mut isp, &s, &v, size, film.is_some(), &news)?;
        // The window may be slow: then this frame is not shown.
        while let Some(i) = free.iter().position(|t| (t.w, t.h) != size) {
            let t = free.remove(i);
            isp.gl.free(t);
        }
        if free.is_empty() && away.len() < 3 {
            free.push(isp.gl.texture(size.0, size.1, Store::Rgba8, None)?);
        }
        if let Some(t) = free.pop() {
            if portrait && eyes.depth.as_ref().is_some_and(|d| d.has_person()) {
                eyes.portrait(&mut isp, &t, &v, &s, &x.light)?;
            } else {
                isp.view(&t, &v, &s.look, &x.light)?;
            }
            if common {
                isp.gl.finish();
                news(News::Picture(Picture::Texture { id: t.id.0, w: t.w, h: t.h }));
                away.push(t);
            } else {
                let rgba = isp.gl.read(&t, 0, 0, t.w, t.h);
                news(News::Picture(Picture::Pixels { rgba, w: t.w, h: t.h }));
                free.push(t);
            }
        }
        if told.elapsed() > Duration::from_millis(120) {
            told = Instant::now();
            let limits = if let Source::Sensor(r) = &x.source { Some(r.limits()) } else { None };
            let e = x.meter.shown().unwrap_or(x.exposure);
            let lens = if let Source::Sensor(r) = &x.source { r.lens().map(|l| x.tuning.lens.unwrap_or([l.min, l.max])) } else { None };
            news(News::Now(Box::new(Now {
                time: e.time,
                gain: e.gain,
                kelvin: x.light.kelvin,
                lens: lens.zip(x.focus.as_ref()).map(|(l, f)| (f.at() - l[0]) as f32 / (l[1] - l[0]).max(1) as f32),
                searching: x.focus.as_ref().is_some_and(|f| f.busy()),
                steps: stats.map_or([0; control::STEPS], |s| s.steps),
                limits,
                fps: x.fps,
                dark: x.meter.scene() < DARK && raw.is_some(),
                ratio: if v.turn % 2 == 0 { layout.width as f32 / layout.height as f32 } else { layout.height as f32 / layout.width as f32 },
                lamp: x.lamp.is_some(),
            })));
        }
    }
    writers.extend(film.and_then(|f| f.stop()));
    // The camera goes first: its light goes off at once.
    drop(w);
    drop(jobs);
    for t in writers.into_iter().chain([dev]) {
        let _ = t.join();
    }
    Ok(())
}

/// What is recognised in the finder.
#[derive(Default)]
struct Eyes {
    watch: Option<Watch>,
    depth: Option<Depth>,
    /// The finder before its background goes soft.
    plain: Option<Texture>,
    /// Faces are on the screen.
    told: bool,
    nobody: Option<bool>,
    turns: u32,
    /// The code on the screen, and when it was seen.
    code: Option<(Code, Instant)>,
    asked: Option<Instant>,
}

impl Eyes {
    #[allow(clippy::too_many_arguments)]
    fn look(&mut self, x: &mut Work, isp: &mut Isp, s: &Settings, v: &View, size: (u32, u32), filming: bool, news: &impl Fn(News)) -> Result<(), String> {
        let portrait = s.mode == Mode::Portrait;
        if !portrait {
            self.nobody = None;
            if let Some(d) = self.depth.as_mut() {
                d.free(&isp.gl);
            }
            if let Some(t) = self.plain.take() {
                isp.gl.free(t);
            }
        }
        let codes = s.codes && s.mode == Mode::Photo;
        if !codes && self.code.take().is_some() {
            news(News::Code(None));
        }
        if !s.faces {
            x.face = None;
            if std::mem::take(&mut self.told) {
                news(News::Faces(Vec::new()));
            }
        }
        if !s.faces && !portrait && !codes {
            // Nobody asks: the thread ends and gives its memory back.
            self.watch = None;
            return Ok(());
        }
        if self.watch.is_none() {
            self.watch = Some(Watch::start()?);
        }
        let w = self.watch.as_mut().unwrap();
        if let Some(a) = w.answer() {
            if let Some(f) = a.faces.filter(|_| s.faces) {
                match mind::main_face(&f, x.face.map(|f| f.0)) {
                    Some(m) => {
                        // Somebody came: the lens goes to them, unless someone pointed elsewhere.
                        if x.face.is_none() && x.touched.is_none() && s.lens.is_none() {
                            if let Some(l) = x.focus.as_mut() {
                                l.start();
                            }
                        }
                        x.face = Some((m.middle(), Instant::now()));
                    }
                    None if x.face.is_some_and(|f| f.1.elapsed() > Duration::from_secs(1)) => x.face = None,
                    None => {}
                }
                if self.told || !f.is_empty() {
                    self.told = !f.is_empty();
                    news(News::Faces(f.iter().map(|f| f.at).collect()));
                }
            }
            match a.code {
                Some(Some(c)) if codes => {
                    if self.code.as_ref().is_none_or(|o| o.0 != c) {
                        news(News::Code(Some(c.clone())));
                    }
                    self.code = Some((c, Instant::now()));
                }
                // One bad frame does not take it away from under the finger.
                Some(None) if self.code.as_ref().is_some_and(|c| c.1.elapsed() > Duration::from_secs(2)) => {
                    self.code = None;
                    news(News::Code(None));
                }
                _ => {}
            }
            if let (Some((p, share)), true) = (a.people, portrait) {
                let some = share > mind::NOBODY;
                if self.depth.is_none() {
                    self.depth = Some(Depth::new(&isp.gl)?);
                }
                self.depth.as_mut().unwrap().person(&isp.gl, some.then_some(&p))?;
                if self.nobody != Some(!some) {
                    self.nobody = Some(!some);
                    news(News::Nobody(!some));
                }
            }
        }
        // While a photo or a film is made the processor has other work.
        let wait = if x.wanted.is_some() { return Ok(()) } else if filming { 0.5 } else if !portrait { 0.15 } else if self.nobody == Some(true) { 0.2 } else { 0.04 };
        if w.free().is_none_or(|t| t < wait) {
            return Ok(());
        }
        let v = View { zebra: false, peak: false, ..*v };
        let mut small = |w: u32, h: u32| -> Result<mind::Small, String> {
            let t = isp.gl.texture(w, h, Store::Rgba8, None)?;
            isp.view(&t, &v, &s.look, &x.light)?;
            let px = isp.gl.read(&t, 0, 0, w, h);
            isp.gl.free(t);
            Ok(mind::Small { px, w, h })
        };
        self.turns += 1;
        let faces = if s.faces && (!portrait || self.turns % 3 == 0) {
            let k = mind::FACE_SIDE as f32 / size.0.max(size.1) as f32;
            Some(small(((size.0 as f32 * k) as u32).max(16), ((size.1 as f32 * k) as u32).max(16))?)
        } else {
            None
        };
        let people = if portrait {
            let (w, h) = Cutout::size(size.0, size.1, 256);
            Some(small(w, h)?)
        } else {
            None
        };
        let code = if codes && !filming && self.asked.is_none_or(|t| t.elapsed() > Duration::from_millis(400)) {
            self.asked = Some(Instant::now());
            let k = 1000.0 / size.0.max(size.1) as f32;
            Some(small(((size.0 as f32 * k) as u32).max(16), ((size.1 as f32 * k) as u32).max(16))?)
        } else {
            None
        };
        w.ask(Ask { faces, people, code });
        Ok(())
    }

    fn portrait(&mut self, isp: &mut Isp, to: &Texture, v: &View, s: &Settings, light: &Light) -> Result<(), String> {
        if self.plain.as_ref().is_none_or(|t| (t.w, t.h) != (to.w, to.h)) {
            if let Some(t) = self.plain.replace(isp.gl.deep(to.w, to.h, Store::Rgba8)?) {
                isp.gl.free(t);
            }
        }
        let from = self.plain.as_ref().unwrap();
        isp.view(from, v, &s.look, light)?;
        isp.gl.copies(from);
        self.depth.as_mut().ok_or("no person")?.draw(&isp.gl, from, to, s.blur, false)
    }
}

/// The light of a scene, in stops, below which the lamp helps.
const DARK: f32 = -3.0;

/// How the lamp shines while nothing is being taken: gently, for it may stay on for long.
fn idle(s: &Settings) -> f32 {
    if s.flash == Flash::Torch { 0.4 } else { 0.0 }
}

fn shoot(w: &mut Work, s: &Settings) {
    let view = View { zebra: false, peak: false, ..w.view(s, s.aspect) };
    let view = View { mirror: view.mirror && s.mirror, ..view };
    let mut look = s.look;
    if s.mode == Mode::Night {
        look.shadows = (look.shadows + 0.3).min(1.0);
        look.highlights = (look.highlights + 0.3).min(1.0);
    }
    let (exposure, n, light) = match &mut w.source {
        Source::Sensor(r) => {
            let limits = r.limits();
            let (want, n) = w.plan(s, &limits);
            let Source::Sensor(r) = &mut w.source else { unreachable!() };
            let (time, gain) = r.expose(want.time, want.gain);
            let after = (want.whole() / (time.as_secs_f32() * gain)).clamp(1.0, 32.0);
            let e = Exposure { time, gain, after };
            (e, n, Light { gain: after, noise: crate::sim::noise_at(&w.tuning, gain), ..w.light })
        }
        Source::Ready { .. } => (w.exposure, 1, w.light),
    };
    // Orders show a few frames later; without a change the next frame is good.
    let same = (exposure.sensor() / w.exposure.sensor()).ln().abs() < 0.02 && exposure.time == w.exposure.time;
    let skip = if same { 0 } else { w.meter.delay as u32 + 1 };
    w.wanted = Some(Wanted { skip, left: n, frames: Vec::with_capacity(n as usize), exposure, light, view, look, raw: s.raw, blur: (s.mode == Mode::Portrait).then_some(s.blur) });
}

/// Works on one frame: into the video card, and what follows for the next ones.
fn frame(x: &mut Work, isp: &mut Isp, s: &Settings, aspect: f32, index: usize, used: usize) -> Result<Option<Stats>, String> {
    let view = x.view(s, aspect);
    match &x.source {
        Source::Ready { stream, knobs } => {
            let l = stream.layout;
            let data = &stream.data(index)[..used.min(stream.data(index).len())];
            let (rgba, w, h) = decode(data, l)?;
            isp.take_ready(&rgba, w, h)?;
            let k = s.kelvin.unwrap_or(6500.0);
            let t = Tuning::default();
            let (a, b) = (t.gains(k), t.gains(6500.0));
            x.light = Light { white: [a[0] / b[0], a[1] / b[1]], kelvin: k, gain: s.shift.exp2(), noise: [1e-4, 1e-6] };
            if let (Some(k), Some(v), true) = (knobs, s.lens, x.seen % 8 == 0) {
                k.set(cid::FOCUS_AUTO, 0);
                if let Some(r) = k.range(cid::FOCUS_ABSOLUTE) {
                    k.set(cid::FOCUS_ABSOLUTE, r.min + ((r.max - r.min) as f32 * v) as i32);
                }
            }
            let mut steps = [0; control::STEPS];
            for p in rgba.chunks_exact(4).step_by(97) {
                steps[(p[0].max(p[1]).max(p[2]) as usize) * control::STEPS / 256] += 1;
            }
            return Ok(Some(Stats { cells: Vec::new(), full: Vec::new(), steps }));
        }
        Source::Sensor(r) => {
            let data = r.stream.data(index);
            let keep = if x.wanted.is_some() || s.mode == Mode::Video { 0.0 } else { 0.72 };
            isp.take(data, r.stream.layout, r.raw, r.raw.bayer, x.light.noise, keep)?;
        }
    }
    let Source::Sensor(r) = &mut x.source else { unreachable!() };
    let (l, raw) = (r.stream.layout, r.raw);
    let stats = Stats::of(r.stream.data(index), l, raw, x.tuning.black);
    let light = x.meter.map(&stats);
    if x.touched.as_mut().is_some_and(|t| !t.holds(light)) {
        x.touched = None;
    }
    // A place of the finder is another place of the sensor.
    let spot = |p: [f32; 2]| {
        let u = if view.mirror { 1.0 - p[0] } else { p[0] };
        let (a, b) = match view.turn {
            0 => (u, p[1]),
            1 => (p[1], 1.0 - u),
            2 => (1.0 - u, 1.0 - p[1]),
            _ => (1.0 - p[1], u),
        };
        [view.crop[0] + a * view.crop[2], view.crop[1] + b * view.crop[3]]
    };
    let aim = match (&x.touched, x.face) {
        (Some(t), _) => Some(Aim::Touched(spot(t.at))),
        (None, Some(f)) => Some(Aim::Face(spot(f.0))),
        _ => None,
    };
    let (white, kelvin) = match s.kelvin {
        Some(k) => (x.tuning.gains(k), k),
        None => x.white.next(&stats, &x.tuning),
    };
    if let Some(f) = x.focus.as_mut() {
        let go = match (s.lens, x.tuning.lens.or(r.lens().map(|l| [l.min, l.max]))) {
            (Some(v), Some(l)) => Some(l[0] + ((l[1] - l[0]) as f32 * v.clamp(0.0, 1.0)) as i32),
            _ => {
                let sharp = control::sharpness(r.stream.data(index), l, raw, x.tuning.black, x.light.noise, aim.map_or([0.5, 0.5], |a| a.place()));
                let steady = x.meter.shown().is_some_and(|e| (e.sensor() / x.exposure.sensor()).ln().abs() < 0.12);
                f.next(sharp, steady)
            }
        };
        if let Some(p) = go {
            r.focus(p);
        }
    }
    if x.wanted.is_none() {
        let limits = r.limits();
        let Source::Sensor(_) = &x.source else { unreachable!() };
        let p = x.program(s, &limits);
        let mut e = x.meter.next(&stats, white, &p, s.shift, aim);
        // By hand: the other of the two still follows the light, unless both are set.
        match (s.time, s.gain) {
            (Some(t), Some(g)) => e = Exposure { time: t, gain: g, after: s.shift.exp2() },
            (Some(t), None) => {
                let g = (e.whole() / t.as_secs_f32()).clamp(1.0, limits.gain.1);
                e = Exposure { time: t, gain: g, after: 1.0 };
            }
            (None, Some(g)) => {
                let t = Duration::from_secs_f32((e.whole() / g).clamp(limits.exposure.0.as_secs_f32(), limits.exposure.1.as_secs_f32()));
                e = Exposure { time: t, gain: g, after: 1.0 };
            }
            _ => {}
        }
        let Source::Sensor(r) = &mut x.source else { unreachable!() };
        let (time, gain) = r.expose(e.time, e.gain);
        let after = if s.time.is_some() || s.gain.is_some() { e.after } else { (e.whole() / (time.as_secs_f32() * gain)).clamp(1.0, 32.0) };
        x.exposure = Exposure { time, gain, after };
        x.meter.given(x.exposure);
    }
    let shown = x.meter.shown().unwrap_or(x.exposure);
    x.light = Light { white, kelvin, gain: shown.after, noise: crate::sim::noise_at(&x.tuning, shown.gain) };
    Ok(Some(stats))
}

/// A frame of a USB camera as RGBA.
pub fn decode(data: &[u8], l: Layout) -> Result<(Vec<u8>, u32, u32), String> {
    if l.format == fourcc(b"YUYV") {
        let mut out = Vec::with_capacity((l.width * l.height * 4) as usize);
        for y in 0..l.height as usize {
            let row = data.get(y * l.stride as usize..).and_then(|r| r.get(..l.width as usize * 2)).ok_or("a torn frame")?;
            for p in row.chunks_exact(4) {
                let (u, v) = (p[1] as f32 - 128.0, p[3] as f32 - 128.0);
                for y in [p[0], p[2]] {
                    let y = (y as f32 - 16.0) * 1.164;
                    let c = |v: f32| v.round().clamp(0.0, 255.0) as u8;
                    out.extend([c(y + 1.596 * v), c(y - 0.392 * u - 0.813 * v), c(y + 2.017 * u), 255]);
                }
            }
        }
        return Ok((out, l.width, l.height));
    }
    use zune_jpeg::zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
    let o = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), o);
    let px = d.decode().map_err(|e| e.to_string())?;
    let (w, h) = d.dimensions().ok_or("no size")?;
    (px.len() == w * h * 4).then_some((px, w as u32, h as u32)).ok_or_else(|| "not a colour picture".into())
}

/// Makes photos out of frames, one after another.
fn develop(work: Receiver<Job>, news: impl Fn(News)) {
    let mut tools: Option<(Isp, Joiner)> = None;
    let mut people: Option<(Cutout, Depth)> = None;
    loop {
        let job = match work.recv_timeout(Duration::from_secs(20)) {
            Ok(j) => j,
            Err(RecvTimeoutError::Timeout) => {
                // The model takes much memory: not longer than it is of use.
                if let (Some((_, mut d)), Some((isp, _))) = (people.take(), &tools) {
                    d.free(&isp.gl);
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let r = (|| {
            if tools.is_none() {
                let isp = Isp::new(Gl::new(None)?, job.tuning.clone())?;
                let j = Joiner::new(&isp.gl)?;
                tools = Some((isp, j));
            }
            let (isp, j) = tools.as_mut().unwrap();
            isp.change(job.tuning.clone());
            if job.blur.is_some() && people.is_none() {
                // Without it the photo is still a photo.
                match Cutout::load(true).and_then(|c| Ok((c, Depth::new(&isp.gl)?))) {
                    Ok(p) => people = Some(p),
                    Err(e) => eprintln!("camera: {e}"),
                }
            }
            one(isp, j, people.as_mut(), &job)
        })();
        match r {
            Ok((path, small, w, h)) => news(News::Saved { path, small, w, h }),
            Err(e) => {
                (tools, people) = (None, None);
                news(News::Failed(e));
            }
        }
    }
}

/// The background of a portrait made soft; the photo as it was if nobody is in it.
fn portrait(isp: &Isp, (cut, depth): (&Cutout, &mut Depth), photo: Texture, blur: f32) -> Result<Texture, String> {
    let (w, h) = Cutout::size(photo.w, photo.h, 512);
    isp.gl.copies(&photo);
    let small = depth.small(&isp.gl, &photo, w, h)?;
    let mask = cut.find(&small)?;
    if mind::share(&mask) < mind::NOBODY {
        return Ok(photo);
    }
    depth.person(&isp.gl, Some(&mind::with_mask(&small, &mask)))?;
    let to = isp.gl.texture(photo.w, photo.h, Store::Rgba8, None)?;
    depth.draw(&isp.gl, &photo, &to, blur, true)?;
    isp.gl.free(photo);
    Ok(to)
}

fn one(isp: &mut Isp, j: &Joiner, people: Option<&mut (Cutout, Depth)>, job: &Job) -> Result<(PathBuf, Vec<u8>, u32, u32), String> {
    let mut count = None;
    match job.raw {
        Some(raw) => {
            let shots: Vec<Shot> = job.frames.iter().map(|f| Shot { data: f, light: 1.0 }).collect();
            count = Some(j.join(isp, &shots, job.layout, raw, job.light.noise)?.0);
        }
        None => {
            let (px, w, h) = decode(&job.frames[0], job.layout)?;
            isp.take_ready(&px, w, h)?;
        }
    }
    let mut photo = isp.photo_texture(&job.view, &job.look, &job.light, count.as_ref())?;
    if let (Some(b), Some((c, d))) = (job.blur, people) {
        photo = portrait(isp, (c, d), photo, b)?;
    }
    let (px, w, h) = (isp.gl.read(&photo, 0, 0, photo.w, photo.h), photo.w, photo.h);
    isp.gl.free(photo);
    if let Some(c) = count {
        isp.gl.free(c);
    }
    let facts = Facts { width: w, height: h, ..job.facts.clone() };
    let base = photo::free_name(&photo::folder("XDG_PICTURES_DIR", "Pictures"), "IMG", facts.when, &["jpg", "dng"]);
    let path = base.with_extension("jpg");
    photo::write(&path, &photo::jpeg(&px, w, h, &facts)?)?;
    if let (true, Some(raw), Some(p)) = (job.keep_raw, job.raw, isp.planes()) {
        let d = photo::dng(&isp.gl.read_f32(p), job.layout.width, job.layout.height, raw.bayer, &job.tuning, job.light.white, job.light.kelvin, job.view.turn, &facts);
        photo::write(&base.with_extension("dng"), &d)?;
    }
    let (small, sw, sh) = shrink(&px, w, h, 256);
    Ok((path, small, sw, sh))
}

/// A small copy whose shorter side has `side` pixels.
pub(crate) fn shrink(px: &[u8], w: u32, h: u32, side: u32) -> (Vec<u8>, u32, u32) {
    let k = (w.min(h) / side).max(1);
    let (sw, sh) = (w / k, h / k);
    let mut out = Vec::with_capacity((sw * sh * 4) as usize);
    for y in 0..sh {
        for x in 0..sw {
            let mut s = [0u32; 3];
            let mut n = 0;
            for j in (0..k).step_by((k as usize / 3).max(1)) {
                for i in (0..k).step_by((k as usize / 3).max(1)) {
                    let p = (((y * k + j) * w + x * k + i) * 4) as usize;
                    s.iter_mut().zip(&px[p..p + 3]).for_each(|(a, b)| *a += *b as u32);
                    n += 1;
                }
            }
            out.extend([(s[0] / n) as u8, (s[1] / n) as u8, (s[2] / n) as u8, 255]);
        }
    }
    (out, sw, sh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_stands_upright_however_the_tablet_is_held() {
        // A sensor mounted as in most phones: the picture goes a quarter clockwise on a tall screen,
        // and stands as it is on the usual wide one.
        assert_eq!(turn(Side::Back, 270, 0), 1);
        assert_eq!(turn(Side::Back, 270, 270), 0);
        assert_eq!(turn(Side::Back, 270, 90), 2);
        assert_eq!(turn(Side::Front, 90, 0), 3);
        assert_eq!(turn(Side::Front, 90, 270), 0);
        assert_eq!(turn(Side::Outside, 90, 270), 0);
    }

    #[test]
    fn a_place_someone_chose_counts_until_the_scene_is_another() {
        let mut t = Touched { at: [0.5, 0.5], light: Vec::new(), odd: 0 };
        assert!(t.holds(vec![1.0; 8]));
        // Somebody walks by: a few cells change, or all of them for a moment.
        assert!((0..100).all(|_| t.holds(vec![1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 3.0])));
        assert!((0..20).all(|_| t.holds(vec![3.0; 8])));
        assert!(t.holds(vec![1.1; 8]));
        assert!(!(0..30).all(|_| t.holds(vec![-1.0; 8])));
    }

    #[test]
    fn the_finder_shows_a_portrait() {
        let Ok(gl) = Gl::new(None) else { return };
        let mut isp = Isp::new(gl, Tuning::default()).unwrap();
        let (w, h) = (640u32, 480u32);
        let px: Vec<u8> = (0..w * h).flat_map(|i| if i % w / 8 % 2 == 0 { [40, 40, 40, 255] } else { [180, 180, 180, 255] }).collect();
        isp.take_ready(&px, w, h).unwrap();
        let light = Light { white: [1.0, 1.0], kelvin: 6500.0, gain: 1.0, noise: [1e-4, 1e-6] };
        let s = Settings { mode: Mode::Portrait, blur: 1.0, ..Settings::default() };
        let mut e = Eyes { depth: Some(Depth::new(&isp.gl).unwrap()), ..Eyes::default() };
        // The person is the left half.
        let mask: Vec<u8> = (0..64 * 48).flat_map(|i| [100, 100, 100, if i % 64 < 32 { 255 } else { 0 }]).collect();
        e.depth.as_mut().unwrap().person(&isp.gl, Some(&mind::Small { px: mask, w: 64, h: 48 })).unwrap();
        let to = isp.gl.texture(w, h, Store::Rgba8, None).unwrap();
        e.portrait(&mut isp, &to, &View::default(), &s, &light).unwrap();
        let out = isp.gl.read(&to, 0, 0, w, h);
        let range = |from: u32| {
            let row: Vec<u8> = (from..from + 100).map(|x| out[((240 * w + x) * 4) as usize]).collect();
            row.iter().max().unwrap() - row.iter().min().unwrap()
        };
        assert!(range(100) > 80 && range(450) < 20, "{} {}", range(100), range(450));
    }

    #[test]
    fn a_small_copy_keeps_the_shape() {
        let px = vec![200u8; 1200 * 800 * 4];
        let (s, w, h) = shrink(&px, 1200, 800, 256);
        assert_eq!((w, h, s.len()), (400, 266, 400 * 266 * 4));
        assert_eq!(s[..4], [200, 200, 200, 255]);
    }

    #[test]
    fn frames_of_usb_cameras_are_read() {
        let l = Layout { width: 4, height: 2, stride: 8, format: fourcc(b"YUYV") };
        let (px, w, h) = decode(&[235, 128, 16, 128, 235, 128, 16, 128, 81, 90, 81, 240, 81, 90, 81, 240], l).unwrap();
        assert_eq!((w, h), (4, 2));
        assert_eq!(px[..8], [255, 255, 255, 255, 0, 0, 0, 255]);
        assert!(px[16] > 240 && px[17] < 15 && px[18] < 15, "red: {:?}", &px[16..20]);
        assert!(decode(&[0; 3], l).is_err());
    }
}
