//! Light from the fingerprint reader on the lock screen. It gathers where the finger lies, turns
//! red when the finger is the wrong one, and when it is the right one a wave runs out of the
//! reader and pushes the lock screen away before it.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use favor_shell::lock_bio::FingerLook;
use smithay::{
    backend::{input::TouchSlot, renderer::element::Id},
    output::Output,
    utils::{Logical, Point, Size, Transform},
};

use crate::state::{Backend, FavorState};

/// How long the wave takes to cross the screen, s.
const SWEEP: f32 = 0.85;
/// The windows come behind it.
const WINDOWS_AT: f32 = 0.30;
const WINDOWS_IN: f32 = 0.60;
/// The red wave of a wrong finger, s.
const REFUSED: f32 = 0.95;
/// After a dark panel has shown its first picture: the eye finds the screen first.
const WAKES: Duration = Duration::from_millis(90);
/// A panel that never says so is not waited for longer.
const WAKES_AT_MOST: Duration = Duration::from_millis(1200);

/// A program that asks for the spot has to ask again before that.
const ASKED: Duration = Duration::from_secs(2);
/// The light of the spot nobody touches yet, and how long it takes to go.
const CALM: f32 = 0.5;
const FADES: Duration = Duration::from_millis(900);
/// How far from its middle a finger still belongs to the reader, in widths of the panel.
const REACH: f32 = 0.11;

pub const SHADER: &str = include_str!("finger_light.frag");
pub const PUSH_SHADER: &str = include_str!("finger_push.frag");

#[derive(Debug)]
pub struct FingerLight {
    pub id: Id,
    pub push_id: Id,
    look: FingerLook,
    since: Instant,
    /// The light there was when `look` changed.
    from: f32,
    born: Instant,
    /// The red fades to its end even when the reader already waits again.
    wrong_at: Option<Instant>,
    sweep: Option<Instant>,
    /// The screen was dark when the finger was seen.
    pub dark: bool,
    /// The wave waits for the panel to wake.
    waits: bool,
    /// A finger is being added on the desktop: the spot is shown until then.
    until: Option<Instant>,
    asks: bool,
    /// The fingers on the spot; no program is told of them.
    pub fingers: Vec<TouchSlot>,
}

/// What the shaders are told. Lengths in heights of the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sample {
    pub charge: f32,
    pub wrong: f32,
    /// How far the red wave is and how strong it still is.
    pub refused: [f32; 2],
    pub radius: f32,
    /// 0..1, how far the wave is.
    pub way: f32,
    pub time: f32,
}

impl Default for FingerLight {
    fn default() -> Self {
        let now = Instant::now();
        Self { id: Id::new(), push_id: Id::new(), look: FingerLook::Away, since: now, from: 0.0, born: now, wrong_at: None, sweep: None, dark: false, waits: false, until: None, asks: false, fingers: Vec::new() }
    }
}

fn is_lit(look: FingerLook) -> bool {
    matches!(look, FingerLook::Reading | FingerLook::Right)
}

impl FingerLight {
    fn charge(&self, now: Instant) -> f32 {
        let t = now.saturating_duration_since(self.since).as_secs_f32();
        let (to, pace) = if is_lit(self.look) { (1.0, 0.11) } else if self.asks { (CALM, 0.20) } else { (0.0, 0.20) };
        to + (self.from - to) * (-t / pace).exp()
    }

    fn wrong(&self, now: Instant) -> f32 {
        let Some(at) = self.wrong_at else { return 0.0 };
        let t = now.saturating_duration_since(at).as_secs_f32();
        (t / 0.05).min(1.0) * (-t * 3.2).exp()
    }

    fn refused(&self, now: Instant, far: f32) -> [f32; 2] {
        let t = self.wrong_at.map_or(1.0, |at| now.saturating_duration_since(at).as_secs_f32() / REFUSED);
        if t >= 1.0 {
            return [0.0; 2];
        }
        // Fast at first, and weaker the farther it is.
        [(1.0 - (1.0 - t).powf(1.7)) * far * 1.05, (1.0 - t).powf(0.8) * (t / 0.04).min(1.0)]
    }

    /// Returns true when the look is another one.
    pub fn follow(&mut self, look: FingerLook, now: Instant) -> bool {
        if look == self.look {
            return false;
        }
        (self.from, self.since, self.look) = (self.charge(now), now, look);
        match look {
            FingerLook::Wrong => self.wrong_at = Some(now),
            FingerLook::Right => self.wrong_at = None,
            FingerLook::Reading | FingerLook::Away => {}
        }
        true
    }

    /// Shows where the reader is, for as long as this is said again and again.
    pub fn ask(&mut self, on: bool, now: Instant) {
        if on || self.until.is_some() {
            self.until = Some(if on { now + ASKED } else { now });
        }
        self.tick(now);
    }

    /// Returns true while the spot is shown or fades.
    pub fn tick(&mut self, now: Instant) -> bool {
        let Some(until) = self.until else { return false };
        let asks = until > now;
        if asks != self.asks {
            (self.from, self.since, self.asks) = (self.charge(now), now, asks);
        }
        if !asks {
            self.follow(FingerLook::Away, now);
        }
        if now > until + FADES {
            self.stop();
        }
        true
    }

    /// The spot is shown now and takes the fingers on it.
    pub fn asks(&self, now: Instant) -> bool {
        self.until.is_some_and(|u| u > now)
    }

    /// The screen was locked: the light belongs to the lock screen.
    pub fn forget_asked(&mut self) {
        (self.until, self.asks) = (None, false);
    }

    pub fn is_shown_for_adding(&self) -> bool {
        self.until.is_some()
    }

    /// The wave starts.
    pub fn sweep(&mut self, now: Instant) {
        self.from = self.charge(now).max(if self.dark { 1.0 } else { 0.0 });
        self.waits = std::mem::take(&mut self.dark);
        let start = if self.waits { now + WAKES_AT_MOST } else { now };
        (self.since, self.look, self.sweep) = (start, FingerLook::Away, Some(start));
    }

    /// The panel has shown a picture. One that was dark takes a third of a second to do so, and a
    /// wave that had begun before would be seen from its middle.
    pub fn shown(&mut self, now: Instant) {
        if std::mem::take(&mut self.waits) && self.sweep.is_some_and(|s| s > now + WAKES) {
            (self.since, self.sweep) = (now + WAKES, Some(now + WAKES));
        }
    }

    pub fn stop(&mut self) {
        *self = Self { id: self.id.clone(), push_id: self.push_id.clone(), born: self.born, fingers: std::mem::take(&mut self.fingers), ..Self::default() };
    }

    pub fn is_sweeping(&self) -> bool {
        self.sweep.is_some()
    }

    /// How much of the windows is back, and whether all is over.
    pub fn windows(&self, now: Instant) -> Option<(f32, bool)> {
        let t = now.saturating_duration_since(self.sweep?).as_secs_f32();
        let x = ((t - WINDOWS_AT) / WINDOWS_IN).clamp(0.0, 1.0);
        Some((1.0 - (1.0 - x).powi(3), t >= SWEEP.max(WINDOWS_AT + WINDOWS_IN)))
    }

    /// `far`: from the reader to the farthest corner. None: nothing to see.
    pub fn sample(&self, now: Instant, far: f32) -> Option<Sample> {
        let way = self.sweep.map_or(0.0, |s| (now.saturating_duration_since(s).as_secs_f32() / SWEEP).clamp(0.0, 1.0));
        let (charge, wrong, refused) = (self.charge(now), self.wrong(now), self.refused(now, far));
        if !self.is_sweeping() && charge < 0.004 && wrong < 0.01 && refused[1] <= 0.0 {
            return None;
        }
        // Off with a jerk, then at an even pace out of the screen.
        let radius = way.powf(0.85) * (1.0 - 0.18 * (1.0 - way)) * (far + 0.25);
        Some(Sample { charge, wrong, refused, radius, way, time: now.saturating_duration_since(self.born).as_secs_f32() % 600.0 })
    }

    /// Something moves now.
    pub fn is_active(&self, now: Instant) -> bool {
        is_lit(self.look) || self.sample(now, 1.0).is_some()
    }
}

/// Where the reader is on `output`, in heights of its picture, and the way to the farthest corner.
/// Unknown readers: where the lock screen shows the mark.
pub fn origin(output: &Output, size: Size<i32, Logical>) -> ([f32; 2], f32) {
    on_picture(spot_of(output), size, output.current_transform())
}

/// Where the reader is on the panel of `output`, if it is the built-in one.
pub fn spot_of(output: &Output) -> Option<(f32, f32)> {
    static SPOT: OnceLock<Option<(f32, f32)>> = OnceLock::new();
    SPOT.get_or_init(favor_config::board::reader_spot).filter(|_| output.name().starts_with("DSI-"))
}

/// Whether a finger at `at`, from the corner of the picture, is on the reader.
fn is_on(spot: (f32, f32), size: Size<i32, Logical>, transform: Transform, at: Point<f64, Logical>) -> bool {
    let ([x, y], _) = on_picture(Some(spot), size, transform);
    let h = f64::from(size.h.max(1));
    let panel = transform.invert().transform_size(size);
    (at.x - f64::from(x) * h).hypot(at.y - f64::from(y) * h) <= f64::from(REACH) * f64::from(panel.w)
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// `finger-spot on|off`. False: this device has no reader at its screen.
    pub(crate) fn ask_finger_spot(&mut self, on: bool) -> bool {
        if on && !self.space.outputs().any(|o| spot_of(o).is_some()) {
            return false;
        }
        self.builtin_shell.finger_light.ask(on && !self.is_session_locked(), Instant::now());
        self.mark_dirty();
        true
    }

    /// A finger on the spot of the reader while one is being added: only the reader sees it.
    pub(crate) fn spot_takes(&mut self, slot: TouchSlot, at: Point<f64, Logical>) -> bool {
        let now = Instant::now();
        if self.is_session_locked() || !self.builtin_shell.finger_light.asks(now) {
            return false;
        }
        let on = self.space.outputs().any(|o| {
            let (Some(spot), Some(geo)) = (spot_of(o), self.space.output_geometry(o)) else { return false };
            is_on(spot, geo.size, o.current_transform(), at - geo.loc.to_f64())
        });
        if on {
            let light = &mut self.builtin_shell.finger_light;
            light.fingers.push(slot);
            light.follow(FingerLook::Reading, now);
            self.mark_dirty();
        }
        on
    }

    pub(crate) fn spot_holds(&self, slot: TouchSlot) -> bool {
        self.builtin_shell.finger_light.fingers.contains(&slot)
    }

    /// Returns true when the finger was one of the spot.
    pub(crate) fn spot_lets_go(&mut self, slot: TouchSlot) -> bool {
        if !self.spot_holds(slot) {
            return false;
        }
        let light = &mut self.builtin_shell.finger_light;
        light.fingers.retain(|s| *s != slot);
        if light.fingers.is_empty() && light.is_shown_for_adding() {
            light.follow(FingerLook::Away, Instant::now());
        }
        self.mark_dirty();
        true
    }
}

fn on_picture(spot: Option<(f32, f32)>, size: Size<i32, Logical>, transform: Transform) -> ([f32; 2], f32) {
    let (w, h) = (f64::from(size.w.max(1)), f64::from(size.h.max(1)));
    let p = match spot {
        // As touches are turned with the picture.
        Some((x, y)) => {
            let panel = transform.invert().transform_size(size).to_f64();
            transform.transform_point_in(Point::<f64, Logical>::from((f64::from(x) * panel.w, f64::from(y) * panel.h)), &panel)
        }
        None => Point::from((w * 0.5, h * 0.72)),
    };
    let (x, y, wide) = ((p.x / h) as f32, (p.y / h) as f32, (w / h) as f32);
    ([x, y], x.max(wide - x).hypot(y.max(1.0 - y)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gathers_goes_red_and_sweeps() {
        let mut l = FingerLight::default();
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        assert!(!l.is_active(t0) && l.sample(t0, 1.0).is_none());
        assert!(l.follow(FingerLook::Reading, t0) && !l.follow(FingerLook::Reading, at(5)));
        assert!(l.is_active(t0), "the first picture is still dark");
        assert!(l.sample(at(400), 1.0).unwrap().charge > 0.95);
        l.follow(FingerLook::Wrong, at(400));
        let s = l.sample(at(460), 1.0).unwrap();
        assert!(s.wrong > 0.7 && s.charge < 0.95 && s.radius == 0.0 && s.refused[0] > 0.05);
        l.follow(FingerLook::Reading, at(700));
        let later = l.sample(at(1000), 1.0).unwrap();
        assert!(later.refused[0] > s.refused[0] && later.refused[1] > 0.0, "another try does not stop the wave");
        l.follow(FingerLook::Away, at(1100));
        assert!(!l.is_active(at(5000)), "a wrong finger is forgotten");
        l.follow(FingerLook::Right, at(5000));
        l.sweep(at(5200));
        assert_eq!(l.windows(at(5300)), Some((0.0, false)));
        let mut last = 0.0;
        for ms in (5200..6050).step_by(10) {
            let r = l.sample(at(ms), 1.8).unwrap().radius;
            assert!(r >= last, "it never comes back");
            last = r;
        }
        assert!(l.sample(at(6050), 1.8).unwrap().radius > 1.95, "out of the picture");
        assert_eq!(l.windows(at(6200)), Some((1.0, true)));
        l.stop();
        assert!(!l.is_active(at(6200)));
    }

    #[test]
    fn shows_the_place_while_a_finger_is_added() {
        let mut l = FingerLight::default();
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        l.ask(false, t);
        assert!(!l.tick(t) && !l.is_shown_for_adding(), "nothing to end");
        l.ask(true, t);
        l.ask(true, at(700));
        assert!(l.tick(at(2500)) && l.asks(at(2500)));
        let calm = l.sample(at(2500), 1.0).unwrap().charge;
        assert!((calm - CALM).abs() < 0.02);
        l.follow(FingerLook::Reading, at(2500));
        assert!(l.sample(at(2690), 1.0).unwrap().charge > calm + 0.3);
        // Nobody asks any more: it goes by itself, the finger that still lies there stays known.
        l.fingers.push(None.into());
        assert!(l.tick(at(2750)) && !l.asks(at(2750)));
        assert!(l.sample(at(2800), 1.0).unwrap().charge < 1.0);
        l.tick(at(3700));
        assert!(!l.tick(at(3700)) && l.sample(at(3700), 1.0).is_none() && l.fingers.len() == 1);
        // Ended by the program.
        l.ask(true, at(5000));
        l.ask(false, at(5100));
        assert!(!l.asks(at(5100)) && l.is_shown_for_adding());
    }

    #[test]
    fn only_a_finger_on_the_reader() {
        // The Xiaomi 12, upright and lying.
        let spot = (0.5, 0.901);
        let (tall, wide) = (Size::from((393, 873)), Size::from((873, 393)));
        let on = |x: f64, y: f64| is_on(spot, tall, Transform::Normal, Point::from((x, y)));
        assert!(on(196.0, 787.0) && on(196.0, 750.0) && on(230.0, 787.0));
        assert!(!on(196.0, 700.0) && !on(100.0, 787.0) && !on(196.0, 860.0));
        let turned = |x: f64| is_on(spot, wide, Transform::_90, Point::from((x, 196.0)));
        assert!(turned(787.0) != turned(86.0));
    }

    #[test]
    fn a_dark_screen_lights_up_first() {
        let mut l = FingerLight { dark: true, ..Default::default() };
        let t = Instant::now();
        l.sweep(t);
        let at = |ms| t + Duration::from_millis(ms);
        let s = l.sample(at(700), 1.0).unwrap();
        assert_eq!((s.radius, s.charge), (0.0, 1.0), "it waits for the panel");
        l.shown(at(700));
        l.shown(at(740));
        assert_eq!(l.sample(at(780), 1.0).unwrap().radius, 0.0);
        assert!(!l.dark && l.sample(at(1000), 1.0).unwrap().radius > 0.1);
        assert_eq!(l.windows(at(1800)), Some((1.0, true)));
    }

    #[test]
    fn stays_at_the_reader_when_the_picture_turns() {
        let near = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01;
        let spot = Some((0.0, 0.1));
        let wide = Size::from((1600, 1000));
        assert!(near(on_picture(spot, wide, Transform::Normal).0, [0.0, 0.1]));
        assert!(near(on_picture(spot, wide, Transform::_180).0, [1.6, 0.9]));
        // Turned by a quarter the left edge is above or below.
        let tall = Size::from((1000, 1600));
        let (a, b) = (on_picture(spot, tall, Transform::_90).0, on_picture(spot, tall, Transform::_270).0);
        assert!([a[1], b[1]].iter().any(|y| *y < 0.01) && [a[1], b[1]].iter().any(|y| *y > 0.99), "{a:?} {b:?}");
        let (p, far) = on_picture(None, wide, Transform::Normal);
        assert!(near(p, [0.8, 0.72]) && far > 1.0);
    }

    /// Needs a GPU, like `tablet_mode::tests::wave_frames`: FAVOR_PICTURE is the lock screen,
    /// FAVOR_BEHIND what comes after it.
    #[test]
    #[ignore]
    fn finger_frames() {
        use smithay::{
            backend::{
                allocator::Fourcc,
                renderer::{gles::GlesTexture, gles::Uniform, Bind, ExportMem, Frame, ImportMem, Offscreen, Renderer},
            },
            utils::{Physical, Rectangle},
        };
        let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n}"));
        let node = std::env::var("FAVOR_RENDER_NODE").unwrap_or_else(|_| "/dev/dri/renderD128".into());
        let dir = std::path::PathBuf::from(var("FAVOR_PREVIEW_DIR"));
        let mut gles = crate::headless::open_renderer(&node).expect("open GPU");
        let mut cache = crate::render::ShaderCache::default();
        let shaders = cache.get_or_compile(&mut gles).expect("shaders");
        let (w, h) = (1200, 800);
        let load = |n: &str, up: bool| {
            let p = image::open(var(n)).unwrap().resize_exact(w as u32, h as u32, image::imageops::FilterType::Triangle).to_rgba8();
            if up { image::imageops::flip_vertical(&p) } else { p }
        };
        let lock = gles.import_memory(&load("FAVOR_PICTURE", true), Fourcc::Abgr8888, (w, h).into(), false).unwrap();
        let behind = gles.import_memory(&load("FAVOR_BEHIND", false), Fourcc::Abgr8888, (w, h).into(), false).unwrap();
        let (origin, far) = on_picture(Some((0.0, 0.1)), Size::from((w, h)), Transform::Normal);
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut l = FingerLight { born: t0, ..Default::default() };
        let size = Size::<i32, Physical>::from((w, h));
        let (all, src) = ([Rectangle::from_size(size)], Rectangle::from_size((f64::from(w), f64::from(h)).into()));
        for (n, ms) in [300, 380, 440, 520, 640, 800, 960, 1150, 1300, 1420, 1500, 1600].into_iter().enumerate() {
            match n {
                0 => drop(l.follow(FingerLook::Reading, t0)),
                1 => drop(l.follow(FingerLook::Wrong, at(340))),
                7 => {
                    l.follow(FingerLook::Right, at(1000));
                    l.sweep(at(1060));
                }
                _ => {}
            }
            let s = l.sample(at(ms), far).unwrap();
            let mut tex: GlesTexture = gles.create_buffer(Fourcc::Abgr8888, (w, h).into()).unwrap();
            let mut fb = gles.bind(&mut tex).unwrap();
            let mut frame = gles.render(&mut fb, size, Transform::Normal).unwrap();
            frame.render_texture_from_to(&behind, src, all[0], &all, &[], Transform::Normal, 1.0, None, &[]).unwrap();
            let push = [
                Uniform::new("u_origin", origin),
                Uniform::new("u_wide", w as f32 / h as f32),
                Uniform::new("u_radius", s.radius),
                Uniform::new("u_way", s.way),
            ];
            let program = l.is_sweeping().then_some(&shaders.finger_push);
            frame.render_texture_from_to(&lock, src, all[0], &all, &[], Transform::Flipped180, 1.0, program, if program.is_some() { &push } else { &[] }).unwrap();
            frame
                .render_pixel_shader_to(
                    &shaders.finger_light,
                    src,
                    all[0],
                    (w, h).into(),
                    Some(&all),
                    1.0,
                    &[
                        Uniform::new("u_origin", origin),
                        Uniform::new("u_color", [0.29f32, 0.56, 1.0]),
                        Uniform::new("u_second", [0.49f32, 0.42, 1.0]),
                        Uniform::new("u_charge", s.charge),
                        Uniform::new("u_wrong", s.wrong),
                        Uniform::new("u_refused", s.refused),
                        Uniform::new("u_radius", s.radius),
                        Uniform::new("u_way", s.way),
                        Uniform::new("u_time", s.time),
                    ],
                )
                .unwrap();
            let _ = frame.finish().unwrap();
            let map = gles.copy_framebuffer(&fb, Rectangle::from_size((w, h).into()), Fourcc::Abgr8888).unwrap();
            let px = gles.map_texture(&map).unwrap();
            image::save_buffer(dir.join(format!("finger-{n:02}.png")), px, w as u32, h as u32, image::ColorType::Rgba8).unwrap();
        }
    }
}
