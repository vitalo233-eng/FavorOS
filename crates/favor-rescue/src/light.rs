//! How bright the screen is: by the slider, by the light around the device, and less when nobody
//! looks. In points of the slider, 0–100; the eye sees even steps in them, the lamp does not.

use std::cell::Cell;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

use favor_sys::sensor_hub;

const LEAST: f32 = 8.0;
/// Of the usual brightness, when nobody has touched the screen for a while.
const RESTING: f32 = 0.47;
/// Seconds to believe a change: light is added soon, taken away slowly (a hand over the sensor).
const RISE: f32 = 0.8;
const FALL: f32 = 2.5;

/// What the slider and the sensor say, shared by the interface and the screen.
#[derive(Default)]
pub struct Levels {
    pub slider: Cell<f32>,
    pub auto: Cell<bool>,
    lux: Cell<Option<f32>>,
    /// What the person has added to the automatic brightness by hand.
    shift: Cell<f32>,
    believed: Cell<f32>,
    /// The brightness that suits this screen in a lit room.
    room: Cell<f32>,
}

fn level(lux: f32) -> f32 {
    (lux.clamp(0.0, 200_000.0) + 1.0).ln()
}

/// Points for a light, given as [`level`]; `room` is what suits this screen in a lit room.
fn curve(at: f32, room: f32) -> f32 {
    let points = [(0.0, room * 0.5), (5.0, room * 0.65), (30.0, room * 0.83), (100.0, room * 0.93), (300.0, room), (10_000.0, 100.0)];
    let (mut x0, mut y0) = (level(points[0].0), points[0].1);
    for (lux, y) in &points[1..] {
        let x = level(*lux);
        if at <= x {
            return y0 + (y - y0) * ((at - x0) / (x - x0)).clamp(0.0, 1.0);
        }
        (x0, y0) = (x, *y);
    }
    y0
}

impl Levels {
    pub fn by_hand(&self, points: f32) {
        self.slider.set(points);
        self.shift.set(points - curve(self.believed.get(), self.room.get()));
    }

    /// The first light heard of counts at once.
    pub fn light(&self, lux: f32) {
        if self.lux.replace(Some(lux)).is_none() {
            self.believed.set(level(lux));
        }
    }

    pub fn follow(&self, on: bool) {
        self.auto.set(on);
        self.shift.set(0.0);
    }

    /// `true` while the light is still being believed.
    fn step(&self, dt: f32) -> bool {
        let Some(lux) = self.lux.get() else { return false };
        let (now, was) = (level(lux), self.believed.get());
        let calm = (now - was).abs() < 0.02;
        self.believed.set(if calm { now } else { was + (now - was) * (1.0 - (-dt / if now > was { RISE } else { FALL }).exp()) });
        if self.auto.get() {
            self.slider.set((curve(self.believed.get(), self.room.get()) + self.shift.get()).clamp(LEAST, 100.0));
        }
        !calm && self.auto.get()
    }
}

/// A panel that shines by itself (its brightness is set over DSI) has much in reserve for sunlight;
/// one with a lamp behind it, driven by a chip of its own, needs most of its range in a room.
fn room(bus: &str) -> f32 {
    if bus == "mipi-dsi" { 53.0 } else { 80.0 }
}

fn raw(points: f32, full: u32) -> u32 {
    if points <= 0.0 { 0 } else { ((full as f32 * (points / 100.0).powi(2)) as u32).clamp(1, full.max(1)) }
}

pub struct Light {
    dir: Option<PathBuf>,
    full: u32,
    shown: Cell<f32>,
    written: Cell<Option<u32>>,
    pub levels: Rc<Levels>,
}

impl Light {
    pub fn find() -> Self {
        let dir = fs::read_dir("/sys/class/backlight").into_iter().flatten().flatten().map(|e| e.path()).next();
        let full = dir.as_ref().and_then(|d| fs::read_to_string(d.join("max_brightness")).ok()).and_then(|t| t.trim().parse().ok()).unwrap_or(0);
        let bus = dir.as_ref().and_then(|d| fs::canonicalize(d.join("device/subsystem")).ok());
        let room = room(bus.as_ref().and_then(|b| b.file_name()).and_then(|n| n.to_str()).unwrap_or(""));
        let levels = Rc::new(Levels { slider: Cell::new(room), room: Cell::new(room), ..Levels::default() });
        Self { dir, full, shown: Cell::new(0.0), written: Cell::new(None), levels }
    }

    pub fn there(&self) -> bool {
        self.dir.is_some()
    }

    /// Goes on after `dt` seconds; `true` while the brightness is still on its way.
    pub fn step(&self, dt: f32, resting: bool, dark: bool) -> bool {
        let dt = dt.min(0.1);
        let believing = self.levels.step(dt);
        let to = if dark { 0.0 } else { (self.levels.slider.get() * if resting { RESTING } else { 1.0 }).max(LEAST) };
        let was = self.shown.get();
        let there = dark || was == 0.0 || (to - was).abs() < 0.3;
        let now = if there { to } else { was + (to - was) * (1.0 - (-dt / 0.09).exp()) };
        self.shown.set(now);
        let v = raw(now, self.full);
        if let (Some(d), true) = (&self.dir, self.written.replace(Some(v)) != Some(v)) {
            let _ = fs::write(d.join("brightness"), v.to_string());
        }
        !dark && (!there || believing)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sensed {
    Lux(f32),
    /// Quarter turns of the picture that put its top where the upper edge of the device is.
    Turn(u8),
}

fn sensed(line: &str) -> Option<Sensed> {
    Some(match line.trim().split_once(' ')? {
        ("light", lux) => Sensed::Lux(lux.parse().ok()?),
        ("up", "normal") => Sensed::Turn(0),
        ("up", "right-up") => Sensed::Turn(1),
        ("up", "bottom-up") => Sensed::Turn(2),
        ("up", "left-up") => Sensed::Turn(3),
        _ => return None,
    })
}

/// Reads the light around the device and how it is held where a processor of its own watches the
/// sensors, for the life of the recovery.
pub fn watch(mut tell: impl FnMut(Sensed)) {
    const READER: &str = "/usr/bin/favor-sensors";
    let Some((data, hub)) = sensor_hub::of_this_device() else { return };
    if let Err(e) = sensor_hub::prepare(&data, &hub) {
        eprintln!("favor-rescue: calibration of the sensors: {e}");
    }
    while !std::path::Path::new(&hub.node).exists() {
        std::thread::sleep(Duration::from_secs(1));
    }
    let feed = format!("exec {} >/dev/null 2>&1", hub.command());
    std::thread::spawn(move || loop {
        let _ = Command::new("sh").args(["-c", &feed]).stdin(Stdio::null()).status();
        std::thread::sleep(Duration::from_secs(3));
    });
    let mut told = f32::NAN;
    loop {
        if let Ok(mut c) = Command::new(READER).arg("--tell").args(&hub.mount).stdin(Stdio::null()).stdout(Stdio::piped()).spawn() {
            for line in c.stdout.take().map(BufReader::new).into_iter().flat_map(BufRead::lines).map_while(Result::ok) {
                match sensed(&line) {
                    Some(Sensed::Lux(lux)) if !told.is_nan() && (level(lux) - level(told)).abs() <= 0.05 => {}
                    Some(s) => {
                        if let Sensed::Lux(lux) = s {
                            told = lux;
                        }
                        tell(s);
                    }
                    None => {}
                }
            }
            let _ = c.wait();
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels(room: f32) -> Levels {
        Levels { slider: Cell::new(room), room: Cell::new(room), ..Levels::default() }
    }

    #[test]
    fn the_slider_reaches_both_ends_of_the_lamp() {
        assert_eq!((raw(0.0, 2047), raw(LEAST, 2047), raw(100.0, 2047)), (0, 13, 2047));
        assert!((1300..1320).contains(&raw(room("i2c"), 2047)) && (1140..1160).contains(&raw(room("mipi-dsi"), 4095)));
    }

    #[test]
    fn the_screen_follows_the_light_and_the_hand() {
        let l = levels(80.0);
        l.light(300.0);
        assert!(!l.step(0.1) && l.slider.get() == 80.0, "nothing happens before it is wanted");
        l.follow(true);
        l.step(0.1);
        assert!((l.slider.get() - 80.0).abs() < 0.1);
        l.light(10_000.0);
        for _ in 0..200 { l.step(0.05); }
        assert!((l.slider.get() - 100.0).abs() < 0.1);
        l.light(0.0);
        assert!(l.step(0.05) && l.slider.get() > 90.0, "not at once");
        for _ in 0..600 { l.step(0.05); }
        assert!((l.slider.get() - 40.0).abs() < 0.5);
        // The hand moves the whole curve.
        l.by_hand(50.0);
        l.step(0.05);
        assert!((l.slider.get() - 50.0).abs() < 0.5);
        l.light(300.0);
        for _ in 0..200 { l.step(0.05); }
        assert!((l.slider.get() - 90.0).abs() < 0.5);
    }

    #[test]
    fn the_words_of_the_sensors_are_understood() {
        assert_eq!([sensed("light 12.5"), sensed("up left-up"), sensed("up undefined"), sensed("")], [Some(Sensed::Lux(12.5)), Some(Sensed::Turn(3)), None, None]);
    }

    #[test]
    fn it_dims_softly_and_goes_out_at_once() {
        let l = Light { dir: None, full: 2047, shown: Cell::new(0.0), written: Cell::new(None), levels: Rc::new(levels(80.0)) };
        assert!(!l.step(0.01, false, false) && l.written.get() == Some(raw(80.0, 2047)));
        assert!(l.step(0.01, true, false) && l.shown.get() > 70.0);
        for _ in 0..100 { l.step(0.016, true, false); }
        assert!((l.shown.get() - 80.0 * RESTING).abs() < 0.5);
        assert!(!l.step(0.016, true, true) && l.written.get() == Some(0));
    }
}
