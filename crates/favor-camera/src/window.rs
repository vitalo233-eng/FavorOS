//! The window: what is touched becomes orders to the camera, its news become the picture.

use crate::desk::Desk;
use favor_camera::camera::{self, Camera, Kind, Side};
use favor_camera::code::Code;
use favor_camera::control::STEPS;
use favor_camera::gl::Shared;
use favor_camera::isp::Look;
use favor_camera::mind::Cutout;
use favor_camera::session::{Flash, Mode, News, Now, Order, Picture, Session, Settings};
use favor_camera::tuning::Tuning;
use favor_camera::{film, photo};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

slint::include_modules!();

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` with the program; nothing happens before it starts and after it ends.
fn with(f: impl FnOnce(&mut App)) {
    APP.with(|a| {
        if let Ok(mut a) = a.try_borrow_mut() {
            if let Some(a) = a.as_mut() {
                f(a);
            }
        }
    });
}

/// What is remembered until the next start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    camera: String,
    shape: i32,
    flash: i32,
    timer: i32,
    style: i32,
    grid: bool,
    histogram: bool,
    zebra: bool,
    peak: bool,
    raw: bool,
    mirror: bool,
    faces: bool,
    codes: bool,
    /// Softness of a portrait's background.
    blur: f32,
    /// Hertz; 0 until somebody chooses.
    mains: i32,
}

impl Default for Kept {
    fn default() -> Self {
        Self { camera: String::new(), shape: 0, flash: 0, timer: 0, style: 0, grid: true, histogram: false, zebra: false, peak: false, raw: false, mirror: false, faces: true, codes: true, blur: 0.5, mains: 0 }
    }
}

impl Kept {
    fn file() -> PathBuf {
        let conf = std::env::var_os("XDG_CONFIG_HOME").filter(|s| !s.is_empty()).map(PathBuf::from);
        conf.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")).join("favor/camera.toml")
    }
    fn load() -> Self {
        std::fs::read_to_string(Self::file()).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
    }
    fn save(&self) {
        if let Ok(t) = toml::to_string(self) {
            let _ = photo::write(&Self::file(), t.as_bytes());
        }
    }
}

/// Lamps blink at the mains' frequency: 60 Hz in most of the Americas and some of Asia.
fn mains(zone: &str) -> i32 {
    const SIXTY: [&str; 9] = ["Asia/Seoul", "Asia/Taipei", "Asia/Manila", "Asia/Riyadh", "Pacific/Honolulu", "Pacific/Guam", "Asia/Osaka", "US/", "Canada/"];
    const FIFTY: [&str; 9] = ["Buenos_Aires", "Argentina/", "Santiago", "Montevideo", "Asuncion", "La_Paz", "Jamaica", "Punta_Arenas", "Cayenne"];
    let sixty = SIXTY.iter().any(|z| zone.starts_with(z)) || (zone.starts_with("America/") && !FIFTY.iter().any(|z| zone.contains(z)));
    if sixty { 60 } else { 50 }
}

fn style(i: i32) -> Look {
    let l = Look::default();
    match i {
        1 => Look { contrast: 1.16, colour: 1.34, ..l },
        2 => Look { warmth: 0.35, colour: 1.12, ..l },
        3 => Look { warmth: -0.35, ..l },
        4 => Look { contrast: 0.94, colour: 0.95, shadows: 0.55, sharp: 0.4, ..l },
        5 => Look { mono: true, contrast: 1.2, ..l },
        _ => l,
    }
}

/// A place on a scale where every step multiplies, and back.
fn along(v: f32, a: f32, b: f32) -> f32 {
    ((v / a).ln() / (b / a).ln()).clamp(0.0, 1.0)
}
fn value(p: f32, a: f32, b: f32) -> f32 {
    a * (b / a).powf(p.clamp(0.0, 1.0))
}

fn time_text(t: Duration) -> String {
    let s = t.as_secs_f32();
    if s >= 0.4 { format!("{s:.1} s") } else { format!("1/{:.0}", 1.0 / s.max(1e-6)) }
}

/// A shape 80 wide and 24 high; small counts stay visible.
fn histogram(steps: &[u32; STEPS]) -> String {
    use std::fmt::Write;
    let most = steps[1..STEPS - 1].iter().copied().max().unwrap_or(1).max(1) as f32;
    let mut s = String::from("M0 24");
    for (i, n) in steps.iter().enumerate() {
        let h = (*n as f32 / most).sqrt().min(1.0) * 24.0;
        let x = i as f32 * 80.0 / (STEPS - 1) as f32;
        let _ = write!(s, " L{x:.1} {:.1}", 24.0 - h);
    }
    s.push_str(" L80 24 Z");
    s
}

const KELVIN: (f32, f32) = (2500.0, 9000.0);

struct App {
    ui: slint::Weak<CameraWindow>,
    session: Option<Session>,
    news: Receiver<News>,
    tell: Sender<News>,
    cams: Vec<Camera>,
    lenses: Vec<Lens>,
    at: usize,
    kept: Kept,
    set: Settings,
    now: Option<Now>,
    /// Textures shown before the one that is shown now, with the frames drawn since.
    old: Vec<(u32, u32)>,
    shown: Option<u32>,
    desk: Option<Desk>,
    started: Option<Instant>,
    last: Option<PathBuf>,
    asleep: bool,
    code: Option<Code>,
    /// When the window was drawn last; `None` when nobody tells.
    drawn: Option<Instant>,
    timers: Timers,
}

/// What a camera is beside the others of the device.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Lens {
    side: Side,
    zoom: f32,
    close: bool,
}

impl Lens {
    fn of(c: &Camera) -> Self {
        let t = if matches!(c.kind, Kind::Sensor { .. }) { Tuning::of(camera::chip(&c.name)) } else { Tuning::default() };
        Self { side: c.side, zoom: t.zoom, close: t.close }
    }

    fn main(&self) -> bool {
        self.zoom == 1.0 && !self.close
    }
}

/// The camera a side begins with. One that has no main lens beside it stands for itself.
fn first(all: &[Lens], at: usize) -> usize {
    let Some(me) = all.get(at) else { return 0 };
    if me.main() { at } else { all.iter().position(|l| l.side == me.side && l.main()).unwrap_or(at) }
}

/// The lenses one may turn to: the wide one and that for close things belong to the main one.
fn sides(all: &[Lens]) -> Vec<usize> {
    (0..all.len()).filter(|&i| first(all, i) == i).collect()
}

/// The wide lens beside a main one.
fn wider(all: &[Lens], at: usize) -> Option<usize> {
    let main = first(all, at);
    (0..all.len()).find(|&i| i != main && first(all, i) == main && all[i].zoom < 1.0)
}

/// The lens for close things beside a main one.
fn closer(all: &[Lens], at: usize) -> Option<usize> {
    let main = first(all, at);
    (0..all.len()).find(|&i| i != main && first(all, i) == main && all[i].close)
}

/// The lens for a zoom. The main one stays a little below its end, so that fingers near the border
/// do not change lenses all the time.
fn for_zoom(all: &[Lens], at: usize, zoom: f32) -> usize {
    match (all.get(at), wider(all, at)) {
        (Some(me), Some(w)) if !me.close => {
            if zoom < if at == w { 0.995 } else { 0.95 } { w } else { first(all, at) }
        }
        _ => at,
    }
}

#[derive(Default)]
struct Timers {
    size: Timer,
    count: Timer,
    film: Timer,
    note: Timer,
    turn: Timer,
    again: Timer,
    keep: Timer,
}

fn pump() {
    with(|a| {
        while let Ok(n) = a.news.try_recv() {
            a.hear(n);
        }
    });
}

impl App {
    fn send(&self, o: Order) {
        if let Some(s) = &self.session {
            s.send(o);
        }
    }

    fn start(&mut self, shared: Option<Shared>) {
        let tell = self.tell.clone();
        self.session = Some(Session::start(shared, move |n| {
            if tell.send(n).is_ok() {
                let _ = slint::invoke_from_event_loop(pump);
            }
        }));
        self.open();
    }

    /// Looks for cameras beside the window's work: asking USB ones takes a moment.
    fn look(&self) {
        std::thread::spawn(|| {
            let all = camera::all();
            let _ = slint::invoke_from_event_loop(move || with(|a| a.found(all)));
        });
    }

    fn found(&mut self, all: Vec<Camera>) {
        self.lenses = all.iter().map(Lens::of).collect();
        self.at = first(&self.lenses, all.iter().position(|c| c.id == self.kept.camera).unwrap_or(0));
        self.cams = all;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_cameras(sides(&self.lenses).len() as i32);
            ui.set_zoom(1.0);
            self.lens_shown(&ui);
            if self.cams.is_empty() {
                ui.set_live(false);
                ui.set_trouble("none".into());
                // One may be connected at any time.
                self.timers.again.start(TimerMode::SingleShot, Duration::from_secs(2), || with(|a| a.look()));
                return;
            }
        }
        self.open();
    }

    fn open(&mut self) {
        let (Some(cam), Some(ui)) = (self.cams.get(self.at).cloned(), self.ui.upgrade()) else { return };
        if self.session.is_none() || self.asleep {
            return;
        }
        ui.set_trouble("".into());
        ui.set_bare(matches!(cam.kind, Kind::Sensor { .. }));
        self.read(&ui);
        self.send(Order::Open(Box::new(cam)));
        self.awake(true);
    }

    /// What the window offers with this lens.
    fn lens_shown(&self, ui: &CameraWindow) {
        let l = &self.lenses;
        let here = l.get(self.at).copied();
        let close = here.is_some_and(|h| h.close && !h.main()) && first(l, self.at) != self.at;
        // Films stay with the lens they were begun with.
        let least = match (here, wider(l, self.at)) {
            _ if close => 1.0,
            (Some(h), _) if ui.get_filming() => h.zoom.min(1.0),
            (Some(_), Some(w)) => l[w].zoom,
            _ => 1.0,
        };
        ui.set_least(least);
        ui.set_has_macro(closer(l, self.at).is_some());
        ui.set_macro(close);
    }

    /// Goes over to another camera.
    fn turn_to(&mut self, ui: &CameraWindow, at: usize) {
        self.at = at;
        ui.set_live(false);
        ui.set_faces(ModelRc::default());
        ui.set_nobody(false);
        ui.set_held(false);
        ui.set_has_lamp(false);
        ui.invoke_quiet();
        self.now = None;
        self.lens_shown(ui);
        self.open();
    }

    fn awake(&mut self, on: bool) {
        if let Some(d) = self.desk.as_mut() {
            d.awake(on);
        }
    }

    /// What is set in the window, to the camera.
    fn read(&mut self, ui: &CameraWindow) {
        let to = for_zoom(&self.lenses, self.at, ui.get_zoom());
        if to != self.at && !ui.get_filming() && !ui.get_holding() && !ui.get_developing() {
            // Opening reads all this again.
            return self.turn_to(ui, to);
        }
        let k = Kept {
            camera: self.cams.get(self.at).map_or_else(String::new, |c| c.id.clone()),
            shape: ui.get_shape(),
            flash: ui.get_flash(),
            timer: ui.get_timer(),
            style: ui.get_style(),
            grid: ui.get_grid(),
            histogram: ui.get_show_histogram(),
            zebra: ui.get_zebra(),
            peak: ui.get_peak(),
            raw: ui.get_raw(),
            mirror: ui.get_mirror(),
            faces: ui.get_find_faces(),
            codes: ui.get_read_codes(),
            blur: ui.get_blur(),
            mains: ui.get_mains(),
        };
        if k != self.kept {
            self.kept = k;
            self.timers.keep.start(TimerMode::SingleShot, Duration::from_millis(800), || with(|a| a.kept.save()));
        }
        let s = &mut self.set;
        let mode = [Mode::Night, Mode::Photo, Mode::Video, Mode::Pro, Mode::Portrait][ui.get_mode().clamp(0, 4) as usize];
        if mode != Mode::Pro {
            (s.time, s.gain, s.kelvin, s.lens) = (None, None, None, None);
        }
        s.mode = mode;
        s.flash = [Flash::Off, Flash::Auto, Flash::On, Flash::Torch][ui.get_flash().clamp(0, 3) as usize];
        s.look = style(ui.get_style());
        let wide = ui.get_ratio() >= 1.0;
        s.aspect = match ui.get_shape() {
            _ if mode == Mode::Video => 0.0,
            1 => if wide { 16.0 / 9.0 } else { 9.0 / 16.0 },
            2 => 1.0,
            3 => {
                let z = ui.window().size();
                z.width as f32 / z.height.max(1) as f32
            }
            _ => 0.0,
        };
        s.zoom = (ui.get_zoom() / self.lenses.get(self.at).map_or(1.0, |l| l.zoom)).max(1.0);
        s.shift = ui.get_shift();
        s.raw = ui.get_raw();
        s.zebra = ui.get_zebra();
        s.peak = ui.get_peak();
        s.mirror = ui.get_mirror();
        s.faces = ui.get_find_faces();
        s.codes = ui.get_read_codes();
        s.blur = ui.get_blur();
        s.blink = ui.get_mains().max(1) as u32 * 2;
        if let Some(d) = self.desk.as_mut() {
            s.screen = d.turn();
        }
        self.send(Order::Set(Box::new(self.set.clone())));
        self.knobs(ui);
    }

    fn knobs(&self, ui: &CameraWindow) {
        let (s, n) = (&self.set, self.now.as_ref());
        let limits = n.and_then(|n| n.limits.as_ref());
        let k = |name: slint::SharedString, value: String, own: bool, there: bool| Knob { name, value: value.into(), own, there };
        let list = [
            k(ui.get_t_shutter(), s.time.or(n.map(|n| n.time)).map_or("–".into(), time_text), s.time.is_some(), limits.is_some()),
            k("ISO".into(), s.gain.or(n.map(|n| n.gain)).map_or("–".into(), |g| format!("{:.0}", g * 100.0)), s.gain.is_some(), limits.is_some()),
            k(ui.get_t_white(), s.kelvin.or(n.map(|n| n.kelvin)).map_or("–".into(), |v| format!("{:.0} K", (v / 50.0).round() * 50.0)), s.kelvin.is_some(), true),
            k(ui.get_t_focus(), s.lens.map_or("A".into(), |v| format!("{:.0}", v * 100.0)), s.lens.is_some(), n.is_some_and(|n| n.lens.is_some())),
            k(ui.get_t_light(), format!("{:+.1}", s.shift), s.shift != 0.0, true),
        ];
        let m = ui.get_knobs();
        if m.row_count() != list.len() {
            ui.set_knobs(ModelRc::new(VecModel::from(list.to_vec())));
            return;
        }
        for (i, k) in list.into_iter().enumerate() {
            if m.row_data(i).as_ref() != Some(&k) {
                m.set_row_data(i, k);
            }
        }
    }

    /// Shortest and longest time one may choose by hand.
    fn times(&self) -> (f32, f32) {
        let l = self.now.as_ref().and_then(|n| n.limits.as_ref());
        l.map_or((1e-4, 0.1), |l| (l.exposure.0.as_secs_f32().max(1.0 / 16000.0), l.exposure.1.as_secs_f32()))
    }

    fn gains(&self) -> (f32, f32) {
        self.now.as_ref().and_then(|n| n.limits.as_ref()).map_or((1.0, 16.0), |l| (l.gain.0.max(1.0), l.gain.1))
    }

    fn knob_place(&self, i: i32) -> f32 {
        let (t, g) = (self.times(), self.gains());
        let n = self.now.as_ref();
        match i {
            0 => self.set.time.or(n.map(|n| n.time)).map_or(0.5, |v| along(v.as_secs_f32(), t.0, t.1)),
            1 => self.set.gain.or(n.map(|n| n.gain)).map_or(0.5, |v| along(v, g.0, g.1)),
            2 => along(self.set.kelvin.or(n.map(|n| n.kelvin)).unwrap_or(5000.0), KELVIN.0, KELVIN.1),
            3 => self.set.lens.or(n.and_then(|n| n.lens)).unwrap_or(0.0),
            _ => (self.set.shift + 3.0) / 6.0,
        }
    }

    fn knob(&mut self, i: i32, at: Option<f32>) {
        let (t, g) = (self.times(), self.gains());
        let Some(ui) = self.ui.upgrade() else { return };
        match i {
            0 => self.set.time = at.map(|p| Duration::from_secs_f32(value(p, t.0, t.1))),
            1 => self.set.gain = at.map(|p| value(p, g.0, g.1)),
            2 => self.set.kelvin = at.map(|p| value(p, KELVIN.0, KELVIN.1)),
            3 => self.set.lens = at,
            _ => ui.set_shift(at.map_or(0.0, |p| ((p * 6.0 - 3.0) * 10.0).round() / 10.0)),
        }
        self.read(&ui);
        if at.is_none() {
            ui.set_knob_at(self.knob_place(i));
        }
    }

    fn say(&mut self, text: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_note(text.into());
        self.timers.note.start(TimerMode::SingleShot, Duration::from_millis(2500), || {
            with(|a| {
                if let Some(ui) = a.ui.upgrade() {
                    ui.set_note("".into());
                }
            });
        });
    }

    fn shoot(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if !ui.get_live() || ui.get_holding() {
            return;
        }
        if ui.get_mode() == 2 {
            self.send(Order::Film(!ui.get_filming()));
            return;
        }
        if ui.get_countdown() > 0 {
            // A second press thinks better of it.
            self.timers.count.stop();
            ui.set_countdown(0);
        } else if ui.get_timer() > 0 {
            ui.set_countdown(ui.get_timer());
            self.timers.count.start(TimerMode::Repeated, Duration::from_secs(1), || {
                with(|a| {
                    let Some(ui) = a.ui.upgrade() else { return };
                    let left = ui.get_countdown() - 1;
                    ui.set_countdown(left);
                    favor_config::feel("tap");
                    if left <= 0 {
                        a.timers.count.stop();
                        a.take(&ui);
                    }
                });
            });
        } else {
            self.take(&ui);
        }
    }

    /// The person agreed to what the code asks for.
    fn use_code(&mut self) {
        let (Some(ui), Some(c)) = (self.ui.upgrade(), self.code.clone()) else { return };
        let run = |mut c: std::process::Command| {
            std::thread::spawn(move || c.stdin(std::process::Stdio::null()).status());
        };
        match c {
            Code::Link(l) => {
                let mut c = std::process::Command::new("xdg-open");
                c.arg(l);
                run(c);
            }
            Code::Text(t) => {
                let mut c = std::process::Command::new("wl-copy");
                c.arg("--").arg(t);
                run(c);
                self.say(&ui.get_t_copied());
            }
            Code::Wifi { name, password } => {
                self.say(&ui.get_t_joining());
                std::thread::spawn(move || {
                    let r = favor_sys::wireless::connect_wifi_network(&name, &password);
                    let _ = slint::invoke_from_event_loop(move || {
                        with(|a| {
                            let Some(ui) = a.ui.upgrade() else { return };
                            match r {
                                Ok(_) => a.say(&ui.get_t_joined()),
                                Err(e) => {
                                    eprintln!("camera: {e}");
                                    a.say(&ui.get_t_not_joined());
                                }
                            }
                        });
                    });
                });
            }
        }
    }

    fn take(&mut self, ui: &CameraWindow) {
        ui.set_holding(true);
        self.send(Order::Shoot);
    }

    fn hear(&mut self, n: News) {
        let Some(ui) = self.ui.upgrade() else { return };
        match n {
            News::Picture(p) => {
                if self.asleep {
                    if let Picture::Texture { id, .. } = p {
                        self.send(Order::Back(id.get()));
                    }
                    return;
                }
                let img = match p {
                    Picture::Texture { id, w, h } => {
                        if let Some(o) = self.shown.replace(id.get()) {
                            self.old.push((o, 0));
                        }
                        // SAFETY: a texture of a context that shares with the window's; it is not
                        // drawn to until it is given back.
                        unsafe { slint::BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(id, (w, h).into()).build() }
                    }
                    Picture::Pixels { rgba, w, h } => Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h)),
                };
                ui.set_picture(img);
                if !ui.get_live() {
                    ui.set_live(true);
                    ui.set_trouble("".into());
                }
            }
            News::Now(n) => {
                ui.set_has_lamp(n.lamp);
                ui.set_searching(n.searching);
                let turned = (ui.get_ratio() - n.ratio).abs() > 0.01;
                ui.set_ratio(n.ratio);
                if ui.get_show_histogram() {
                    ui.set_histogram(histogram(&n.steps).into());
                    let facts = if n.limits.is_some() { format!("{}   ISO {:.0}   {:.0} K", time_text(n.time), n.gain * 100.0, n.kelvin) } else { format!("{:.0} fps", n.fps) };
                    ui.set_facts(facts.into());
                }
                self.now = Some(*n);
                if turned {
                    self.read(&ui);
                }
                if ui.get_mode() == 3 {
                    self.knobs(&ui);
                }
            }
            News::Faces(f) => {
                // The same rows, so that each frame glides to where its face went.
                let m = ui.get_faces();
                let f: Vec<FaceAt> = f.into_iter().map(|[x, y, w, h]| FaceAt { x, y, w, h }).collect();
                if m.row_count() == f.len() {
                    f.into_iter().enumerate().for_each(|(i, f)| m.set_row_data(i, f));
                } else {
                    ui.set_faces(ModelRc::new(VecModel::from(f)));
                }
            }
            News::Held(h) => {
                ui.set_held(h.is_some());
                if let Some(([x, y, w, h], seen)) = h {
                    ui.set_held_at(FaceAt { x, y, w, h });
                    ui.set_held_seen(seen);
                }
            }
            News::Nobody(on) => ui.set_nobody(on),
            News::Code(c) => {
                if let Some(c) = &c {
                    ui.set_code(c.shown().into());
                    ui.set_code_kind(match c {
                        Code::Link(_) => 1,
                        Code::Wifi { .. } => 2,
                        Code::Text(_) => 3,
                    });
                } else {
                    ui.set_code_kind(0);
                }
                self.code = c;
            }
            // Frames for other programs never come here: a window asks for none.
            News::Fed(..) => {}
            News::Taken => {
                ui.set_holding(false);
                ui.set_developing(true);
                favor_config::feel("hold");
            }
            News::Saved { path, small, w, h } => {
                ui.set_developing(false);
                let img = if w > 0 { Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&small, w, h)) } else { Image::default() };
                if path.with_extension("dng").exists() {
                    self.say(&ui.get_t_saved_raw());
                }
                ui.set_last(img);
                ui.set_has_last(true);
                self.last = Some(path);
            }
            News::Filming(on) => {
                ui.set_filming(on);
                self.lens_shown(&ui);
                if on {
                    self.started = Some(Instant::now());
                    ui.set_film_time("00:00".into());
                    self.timers.film.start(TimerMode::Repeated, Duration::from_millis(200), || {
                        with(|a| {
                            if let (Some(ui), Some(t)) = (a.ui.upgrade(), a.started) {
                                let s = t.elapsed().as_secs();
                                let t = if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{:02}:{:02}", s / 60, s % 60) };
                                if ui.get_film_time() != t.as_str() {
                                    ui.set_film_time(t.into());
                                }
                            }
                        });
                    });
                } else {
                    self.timers.film.stop();
                    self.started = None;
                }
            }
            News::Lost(e) => {
                eprintln!("camera: {e}");
                ui.set_live(false);
                ui.set_holding(false);
                ui.set_trouble(e.into());
                self.awake(false);
            }
            News::Failed(e) => {
                eprintln!("camera: {e}");
                ui.set_holding(false);
                ui.set_developing(false);
                self.say(&format!("{}: {e}", ui.get_t_not_saved()));
            }
        }
    }

    /// The window has been drawn once more: what it showed two times ago is free.
    fn drawn(&mut self) {
        self.drawn = Some(Instant::now());
        if self.asleep {
            let _ = slint::invoke_from_event_loop(|| with(|a| a.sleep(false)));
        }
        let mut back = Vec::new();
        self.old.retain_mut(|o| {
            o.1 += 1;
            if o.1 > 1 {
                back.push(o.0);
            }
            o.1 <= 1
        });
        back.into_iter().for_each(|i| self.send(Order::Back(i)));
    }

    /// Nobody sees the window: the camera and its light go off, other programs may have it.
    fn sleep(&mut self, on: bool) {
        if self.asleep == on {
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        // A film goes on behind other windows.
        if on && ui.get_filming() {
            return;
        }
        self.asleep = on;
        if on {
            self.timers.count.stop();
            ui.set_countdown(0);
            ui.set_holding(false);
            ui.set_live(false);
            self.send(Order::Sleep);
            self.awake(false);
        } else {
            self.open();
        }
    }
}

/// The newest picture or film taken before, with a small copy of a picture.
fn newest() -> Option<(PathBuf, Option<(Vec<u8>, u32, u32)>)> {
    let of = |d: PathBuf, e: &'static str| {
        let files = std::fs::read_dir(d).into_iter().flatten().flatten().map(|f| f.path()).filter(move |p| p.extension().is_some_and(|x| x == e));
        files.filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
    };
    let (_, p) = of(photo::folder("XDG_PICTURES_DIR", "Pictures"), "jpg").chain(of(film::folder(), "mp4")).max()?;
    let small = (p.extension().is_some_and(|e| e == "jpg")).then(|| image::open(&p).ok()).flatten().map(|i| {
        let i = i.thumbnail(256, 256).to_rgba8();
        let (w, h) = i.dimensions();
        (i.into_raw(), w, h)
    });
    Some((p, small))
}

fn wire(ui: &CameraWindow, kept: Kept) {
    ui.set_shape(kept.shape);
    ui.set_flash(kept.flash);
    ui.set_timer(kept.timer);
    ui.set_style(kept.style);
    ui.set_grid(kept.grid);
    ui.set_show_histogram(kept.histogram);
    ui.set_zebra(kept.zebra);
    ui.set_peak(kept.peak);
    ui.set_raw(kept.raw);
    ui.set_mirror(kept.mirror);
    ui.set_find_faces(kept.faces);
    ui.set_read_codes(kept.codes);
    ui.set_blur(kept.blur);
    ui.set_portraits(Cutout::there());
    let zone = std::fs::read_link("/etc/localtime").map(|p| p.to_string_lossy().split("zoneinfo/").last().unwrap_or("").to_string()).unwrap_or_default();
    ui.set_mains(if kept.mains > 0 { kept.mains } else { mains(&zone) });
    let (tell, news) = channel();
    APP.set(Some(App {
        ui: ui.as_weak(),
        session: None,
        news,
        tell,
        cams: Vec::new(),
        lenses: Vec::new(),
        at: 0,
        kept,
        set: Settings::default(),
        now: None,
        old: Vec::new(),
        shown: None,
        desk: None,
        started: None,
        last: None,
        asleep: false,
        code: None,
        drawn: None,
        timers: Timers::default(),
    }));
    ui.on_set(|| {
        with(|a| {
            if let Some(ui) = a.ui.upgrade() {
                a.read(&ui);
            }
        });
    });
    ui.on_shoot(|| with(|a| a.shoot()));
    ui.on_swap(|| {
        with(|a| {
            let Some(ui) = a.ui.upgrade() else { return };
            let sides = sides(&a.lenses);
            if sides.len() > 1 && !ui.get_filming() && !ui.get_holding() {
                let here = first(&a.lenses, a.at);
                let next = sides[(sides.iter().position(|&i| i == here).unwrap_or(0) + 1) % sides.len()];
                ui.set_zoom(1.0);
                a.turn_to(&ui, next);
            }
        });
    });
    ui.on_pick_macro(|| {
        with(|a| {
            let Some(ui) = a.ui.upgrade() else { return };
            if let Some(near) = closer(&a.lenses, a.at).filter(|_| !ui.get_filming() && !ui.get_holding()) {
                let to = if a.at == near { first(&a.lenses, a.at) } else { near };
                ui.set_zoom(1.0);
                a.turn_to(&ui, to);
            }
        });
    });
    ui.on_again(|| with(|a| a.look()));
    ui.on_touch(|x, y| with(|a| a.send(Order::Touch(Some([x, y])))));
    ui.on_everywhere(|| with(|a| a.send(Order::Touch(None))));
    ui.on_knob_moved(|i, v| with(|a| a.knob(i, Some(v))));
    ui.on_knob_auto(|i| with(|a| a.knob(i, None)));
    ui.on_knob_opened(|i| {
        with(|a| {
            if let Some(ui) = a.ui.upgrade() {
                ui.set_knob_at(a.knob_place(i));
            }
        });
    });
    ui.on_finder_size(|w, h| {
        with(|a| {
            a.timers.size.start(TimerMode::SingleShot, Duration::from_millis(60), move || {
                with(|a| {
                    let Some(ui) = a.ui.upgrade() else { return };
                    let k = ui.window().scale_factor();
                    a.send(Order::Size((w * k).round() as u32, (h * k).round() as u32));
                    a.read(&ui);
                });
            });
        });
    });
    ui.on_use_code(|| with(|a| a.use_code()));
    ui.on_open_last(|| {
        with(|a| {
            if let Some(p) = &a.last {
                let program = if p.extension().is_some_and(|e| e == "mp4") { "favor-media" } else { "favor-viewer" };
                if let Ok(mut c) = std::process::Command::new(program).arg(p).spawn() {
                    std::thread::spawn(move || c.wait());
                }
            }
        });
    });
}

pub fn run(film: bool) -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let settings = favor_config::Settings::load(&favor_config::favor_root());
    let ui = CameraWindow::new()?;
    favor_ui::init_app("favor-camera", &settings.locale.language);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    let theme = ui.global::<Theme>();
    theme.set_dark(true);
    theme.set_accent(favor_ui::accent_color(settings.appearance.accent));
    theme.set_animations(settings.appearance.animations);
    theme.on_feel(|what| favor_config::feel(&what));
    wire(&ui, Kept::load());
    if film {
        // Read once a camera is opened: before that the remembered one would be forgotten.
        ui.set_mode(2);
    }
    std::thread::spawn(|| {
        if let Some((p, small)) = newest() {
            let _ = slint::invoke_from_event_loop(move || {
                with(|a| {
                    let Some(ui) = a.ui.upgrade().filter(|ui| !ui.get_has_last()) else { return };
                    if let Some((px, w, h)) = small {
                        ui.set_last(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&px, w, h)));
                    }
                    ui.set_has_last(true);
                    a.last = Some(p);
                });
            });
        }
    });
    let told = ui.window().set_rendering_notifier(|state, _| match state {
        slint::RenderingState::RenderingSetup => with(|a| a.start(Shared::current())),
        slint::RenderingState::AfterRendering => with(|a| a.drawn()),
        slint::RenderingState::RenderingTeardown => with(|a| a.session = None),
        _ => {}
    });
    if told.is_err() {
        // The window is drawn by the processor: pictures come as pixels.
        with(|a| a.start(None));
    }
    with(|a| a.look());
    // The way the tablet is held, and the link to the desktop once there is a window.
    let weak = ui.as_weak();
    with(|a| {
        a.timers.turn.start(TimerMode::Repeated, Duration::from_millis(250), move || {
            let Some(ui) = weak.upgrade() else { return };
            with(|a| {
                if a.desk.is_none() {
                    a.desk = desk(&ui);
                    let on = a.desk.is_some() && !a.asleep && !a.cams.is_empty();
                    a.awake(on);
                }
                // Every picture asks for drawing. A window nobody sees is not drawn.
                if ui.get_live() && !ui.get_holding() && a.drawn.is_some_and(|t| t.elapsed() > Duration::from_millis(1500)) {
                    a.sleep(true);
                }
                if a.desk.as_mut().is_some_and(|d| d.turn() != a.set.screen) {
                    a.read(&ui);
                }
            });
        });
    });
    ui.run()?;
    with(|a| a.kept.save());
    // Photos and films that were begun are written before the program ends.
    APP.set(None);
    Ok(())
}

pub(crate) fn desk(ui: &impl ComponentHandle) -> Option<Desk> {
    use slint::winit_030::winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    ui.window()
        .with_winit_window(|w| match (w.display_handle().ok()?.as_raw(), w.window_handle().ok()?.as_raw()) {
            // SAFETY: the window lives until the program ends its loop, and the value goes with it.
            (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(s)) => unsafe { Desk::new(d.display.as_ptr(), s.surface.as_ptr()) },
            _ => None,
        })
        .flatten()
}

/// The window without a screen and without a camera, for looking at it.
pub fn shots(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = CameraWindow::new()?;
    favor_ui::apply_language(&std::env::var("SHOT_LANG").unwrap_or_else(|_| "ru".into()));
    ui.global::<Theme>().set_animations(false);
    wire(&ui, Kept::default());
    let mut img = SharedPixelBuffer::<Rgba8Pixel>::new(1200, 900);
    for (i, p) in img.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i % 1200) as f32 / 1200.0, (i / 1200) as f32 / 900.0);
        let hill = 0.62 + 0.08 * (x * 9.0).sin() + 0.03 * (x * 23.0).cos();
        let sun = (1.0 - ((x - 0.7).hypot((y - 0.35) * 0.75) * 5.0)).clamp(0.0, 1.0);
        let c = if y > hill { [40.0 + 60.0 * y, 90.0 - 40.0 * x, 60.0] } else { [250.0 - 90.0 * (1.0 - y) + 60.0 * sun, 130.0 + 60.0 * y + 120.0 * sun, 120.0 + 90.0 * (1.0 - y)] };
        *p = Rgba8Pixel { r: c[0].min(255.0) as u8, g: c[1].min(255.0) as u8, b: c[2] as u8, a: 255 };
    }
    let img = Image::from_rgba8(img);
    let mut steps = [0u32; STEPS];
    steps.iter_mut().enumerate().for_each(|(i, s)| *s = (900.0 * (-((i as f32 - 26.0) / 11.0).powi(2)).exp() + 300.0 * (-((i as f32 - 48.0) / 5.0).powi(2)).exp()) as u32);
    ui.set_histogram(histogram(&steps).into());
    ui.set_facts("1/120   ISO 250   5200 K".into());
    ui.set_last(img.clone());
    ui.set_has_last(true);
    ui.set_cameras(2);
    ui.set_least(0.6);
    ui.set_has_macro(true);
    ui.set_bare(true);
    ui.set_has_lamp(true);
    ui.set_portraits(true);
    type Change = fn(&CameraWindow);
    let scenes: [(&str, (u32, u32), f32, Change); 18] = [
        ("wide-photo", (1520, 918), 1.333, |_| {}),
        ("tall-photo", (952, 1486), 0.75, |ui| ui.set_show_histogram(true)),
        ("wide-pro", (1520, 918), 1.333, |ui| {
            ui.set_mode(3);
            ui.set_knob(1);
            ui.set_knob_at(0.4);
        }),
        ("tall-pro", (952, 1486), 0.75, |ui| {
            ui.set_mode(3);
            ui.set_knob(2);
            ui.set_knob_at(0.6);
        }),
        ("wide-film", (1520, 918), 1.333, |ui| {
            ui.set_mode(2);
            ui.set_filming(true);
            ui.set_film_time("01:24".into());
        }),
        ("wide-styles", (1520, 918), 1.333, |ui| ui.invoke_open_menu(1)),
        ("tall-menu", (952, 1486), 0.75, |ui| ui.invoke_open_menu(2)),
        ("wide-portrait", (1520, 918), 1.333, |ui| {
            ui.set_mode(4);
            ui.set_faces(ModelRc::new(VecModel::from(vec![FaceAt { x: 0.4, y: 0.2, w: 0.17, h: 0.3 }])));
        }),
        ("wide-held", (1520, 918), 1.333, |ui| {
            ui.set_held(true);
            ui.set_held_seen(true);
            ui.set_held_at(FaceAt { x: 0.55, y: 0.4, w: 0.12, h: 0.16 });
        }),
        ("tall-portrait", (952, 1486), 0.75, |ui| {
            ui.set_mode(4);
            ui.set_nobody(true);
        }),
        ("tall-code", (952, 1486), 0.75, |ui| {
            ui.set_code_kind(1);
            ui.set_code("https://favoros.pp.ua/support".into());
        }),
        ("small", (420, 760), 0.75, |ui| ui.set_timer(3)),
        ("phone-photo", (432, 900), 0.75, |ui| ui.set_show_histogram(true)),
        ("phone-pro", (432, 900), 0.75, |ui| {
            ui.set_mode(3);
            ui.set_knob(1);
            ui.set_knob_at(0.4);
        }),
        ("phone-portrait", (432, 900), 0.75, |ui| {
            ui.set_mode(4);
            ui.set_nobody(true);
        }),
        ("phone-code", (432, 900), 0.75, |ui| {
            ui.set_shape(3);
            ui.set_code_kind(2);
            ui.set_code("Home".into());
        }),
        ("phone-menu", (432, 900), 0.75, |ui| ui.invoke_open_menu(2)),
        ("none", (1000, 640), 1.333, |ui| {
            ui.set_live(false);
            ui.set_trouble("none".into());
        }),
    ];
    ui.show()?;
    for (name, (w, h), ratio, change) in scenes {
        ui.set_picture(img.clone());
        ui.set_live(true);
        ui.set_trouble("".into());
        ui.set_mode(1);
        ui.set_shape(0);
        ui.set_faces(ModelRc::default());
        ui.set_held(false);
        ui.set_nobody(false);
        ui.set_code_kind(0);
        ui.set_knob(-1);
        ui.set_filming(false);
        ui.set_show_histogram(false);
        ui.set_timer(0);
        ui.invoke_open_menu(0);
        ui.set_ratio(ratio);
        change(&ui);
        with(|a| a.knobs(&ui));
        let k: f32 = std::env::var("SHOT_SCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(1.0);
        window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: k });
        let (w, h) = ((w as f32 * k) as u32, (h as f32 * k) as u32);
        window.set_size(slint::PhysicalSize::new(w, h));
        let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        for _ in 0..4 {
            slint::platform::update_timers_and_animations();
            std::thread::sleep(Duration::from_millis(20));
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut buf, w as usize);
            });
        }
        let rgb: Vec<u8> = buf.iter().flat_map(|p| [p.red, p.green, p.blue]).collect();
        image::RgbImage::from_raw(w, h, rgb).ok_or("size")?.save(dir.join(format!("{name}.jpg")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_go_there_and_back() {
        for v in [0.0001, 0.01, 0.6] {
            assert!((value(along(v, 0.0001, 0.6), 0.0001, 0.6) / v - 1.0).abs() < 1e-3);
        }
        assert_eq!(along(9.0, 1.0, 4.0), 1.0);
    }

    #[test]
    fn times_read_as_on_a_camera() {
        assert_eq!(time_text(Duration::from_micros(8333)), "1/120");
        assert_eq!(time_text(Duration::from_millis(500)), "0.5 s");
    }

    #[test]
    fn lamps_blink_as_the_mains_do() {
        assert_eq!([mains("Europe/Kyiv"), mains("America/New_York"), mains("America/Argentina/Buenos_Aires"), mains("Asia/Seoul"), mains("")], [50, 60, 50, 60, 50]);
    }

    #[test]
    fn the_histogram_stays_in_its_box() {
        let mut s = [0; STEPS];
        s[10] = 5;
        s[0] = 90;
        let h = histogram(&s);
        assert!(h.starts_with("M0 24 L0.0 0.0") && h.ends_with("L80 24 Z") && !h.contains('-'), "{h}");
    }

    #[test]
    fn what_is_kept_reads_back() {
        let k = Kept { raw: true, style: 3, blur: 0.25, camera: "a b".into(), ..Kept::default() };
        assert_eq!(toml::from_str::<Kept>(&toml::to_string(&k).unwrap()).unwrap(), k);
        assert_eq!(toml::from_str::<Kept>("raw = true").unwrap(), Kept { raw: true, ..Kept::default() });
    }

    #[test]
    fn lenses_of_one_side_are_one_camera() {
        let l = |side, zoom, close| Lens { side, zoom, close };
        // As the Xiaomi 12 lists them: close things, wide, front, main.
        let all = [l(Side::Back, 1.0, true), l(Side::Back, 0.6, false), l(Side::Front, 1.0, false), l(Side::Back, 1.0, false)];
        assert_eq!(sides(&all), [2, 3]);
        assert_eq!((first(&all, 0), first(&all, 1), wider(&all, 3), closer(&all, 3)), (3, 3, Some(1), Some(0)));
        assert_eq!((wider(&all, 2), closer(&all, 2)), (None, None));
        assert_eq!([0.6, 0.94, 0.97, 1.0, 5.0].map(|z| for_zoom(&all, 3, z)), [1, 1, 3, 3, 3]);
        assert_eq!([0.6, 0.97, 1.0].map(|z| for_zoom(&all, 1, z)), [1, 1, 3]);
        assert_eq!((for_zoom(&all, 0, 0.6), for_zoom(&all, 2, 0.6)), (0, 2));
        // Nothing known about them: each stands for itself.
        let plain = [l(Side::Back, 1.0, false), l(Side::Back, 1.0, false), l(Side::Outside, 0.6, false)];
        assert_eq!(sides(&plain), [0, 1, 2]);
        assert_eq!(for_zoom(&plain, 2, 0.5), 2);
        assert!(sides(&[]).is_empty() && first(&[], 0) == 0 && for_zoom(&[], 0, 1.0) == 0);
    }
}
