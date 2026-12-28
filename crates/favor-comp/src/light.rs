//! The coloured light built into the device (Settings → Display → Light on the case): a colour, a
//! slow breath or a rainbow, how the battery is charging, and three soft pulses for a notification.
//!
//! Everything is worked out on a thread of its own, step by step for lights that only know a
//! colour. Where the light turns its colours by itself, it is told once and nothing wakes up.

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use favor_config::{CaseLight, LightMode};

use crate::state::{Backend, FavorState};

type Rgb = [f32; 3];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Show {
    Dark,
    Steady(u32),
    Breathe(u32),
    Rainbow,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Order {
    /// What the light does from now on, and how brightly (0..=1).
    Show(Show, f32),
    /// What was just chosen in Settings, seen for a moment even while the battery is shown.
    Sample(Show, f32),
    /// Three pulses of a colour, then on with what it did.
    Pulse(u32, f32),
}

/// Held by the compositor.
#[derive(Debug, Default)]
pub struct Light {
    orders: Option<Sender<Order>>,
    /// Looked for once: no light, nothing to do.
    looked: bool,
    told: Option<Order>,
    set: Option<CaseLight>,
}

impl Light {
    fn orders(&mut self) -> Option<&Sender<Order>> {
        if !std::mem::replace(&mut self.looked, true) {
            let lamps = favor_config::case_lights();
            if !lamps.is_empty() {
                let (to, from) = channel();
                let made = std::thread::Builder::new().name("favor-light".into()).spawn(move || run(&from, &lamps));
                match made {
                    Ok(_) => self.orders = Some(to),
                    Err(err) => tracing::warn!(%err, "no thread for the light of the case"),
                }
            }
        }
        self.orders.as_ref()
    }
}

const CHARGING: u32 = 0xFF8A1E;
const FULL: u32 = 0x22E06A;

/// The battery comes first: that is what one looks for on a device lying on its face.
fn show_of(set: &CaseLight, battery: Option<u8>, charging: bool) -> Show {
    match battery {
        Some(pct) if set.charging && charging => {
            if pct >= 100 {
                Show::Steady(FULL)
            } else {
                Show::Breathe(CHARGING)
            }
        }
        _ => match set.mode {
            LightMode::Off => Show::Dark,
            LightMode::Steady => Show::Steady(set.color),
            LightMode::Breathe => Show::Breathe(set.color),
            LightMode::Rainbow => Show::Rainbow,
        },
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// The settings or the battery changed.
    pub(crate) fn light_refresh(&mut self) {
        let st = &self.builtin_shell.system_status();
        let set = &self.wm.settings.light;
        let bright = set.brightness.min(100) as f32 / 100.0;
        let order = Order::Show(show_of(set, st.battery.map(|b| b as u8), st.charging), bright);
        let look = |s: &CaseLight| (s.mode, s.color, s.brightness);
        let chosen = self.light.set.as_ref().is_some_and(|was| look(was) != look(set)) && set.mode != LightMode::Off;
        let sample = chosen.then(|| Order::Sample(show_of(set, None, false), bright));
        self.light.set = Some(set.clone());
        if self.light.told != Some(order) {
            self.light.told = Some(order);
            if let Some(to) = self.light.orders() {
                let _ = to.send(order);
            }
        }
        if let (Some(sample), Some(to)) = (sample, self.light.orders()) {
            let _ = to.send(sample);
        }
    }

    pub(crate) fn light_notify(&mut self) {
        let set = &self.wm.settings.light;
        if set.notifications {
            let pulse = Order::Pulse(self.wm.settings.appearance.accent.glow_rgb(), set.brightness.min(100) as f32 / 100.0);
            if let Some(to) = self.light.orders() {
                let _ = to.send(pulse);
            }
        }
    }
}

const STEP: Duration = Duration::from_millis(33);
const PULSE: f32 = 0.9;
const PULSES: f32 = 3.0;
const BREATH: f32 = 4.0;
const RAINBOW: f32 = 9.0;
const SAMPLE: Duration = Duration::from_secs(5);

fn run(orders: &Receiver<Order>, dirs: &[PathBuf]) {
    let mut lamps: Vec<Lamp> = dirs.iter().filter_map(|d| Lamp::open(d)).collect();
    let mut lasting = (Show::Dark, 0.0f32);
    let mut sample: Option<(Instant, Show, f32)> = None;
    let mut since = Instant::now();
    let mut pulse: Option<(Instant, Rgb)> = None;
    loop {
        let show = sample.map_or(lasting, |(_, s, b)| (s, b));
        let moves = sample.is_some() || pulse.is_some() || matches!(show.0, Show::Breathe(_)) || (show.0 == Show::Rainbow && lamps.iter().any(|l| !l.turns));
        let order = match orders.recv_timeout(if moves { STEP } else { Duration::from_secs(3600) }) {
            Ok(o) => Some(o),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return lamps.iter_mut().for_each(|l| l.colour([0.0; 3])),
        };
        match order {
            Some(Order::Show(s, b)) => {
                if s != lasting.0 {
                    since = Instant::now();
                }
                lasting = (s, b);
            }
            Some(Order::Sample(s, b)) => {
                if sample.is_none() {
                    since = Instant::now();
                }
                sample = Some((Instant::now(), s, b));
            }
            Some(Order::Pulse(c, b)) => pulse = Some((Instant::now(), scaled(rgb(c), b))),
            None => {}
        }
        if pulse.is_some_and(|(t, _)| t.elapsed().as_secs_f32() >= PULSE * PULSES) {
            pulse = None;
        }
        if sample.is_some_and(|(t, _, _)| t.elapsed() >= SAMPLE) {
            sample = None;
            since = Instant::now();
        }
        let show = sample.map_or(lasting, |(_, s, b)| (s, b));
        for lamp in &mut lamps {
            match pulse {
                Some((t, c)) => lamp.colour(scaled(c, wave(t.elapsed().as_secs_f32() / PULSE))),
                None if show.0 == Show::Rainbow && lamp.turns => lamp.turn(show.1),
                None => lamp.colour(scaled(colour_at(show.0, since.elapsed().as_secs_f32()), show.1)),
            }
        }
    }
}

fn rgb(c: u32) -> Rgb {
    [16, 8, 0].map(|s| ((c >> s) & 0xff) as f32 / 255.0)
}

fn scaled(c: Rgb, by: f32) -> Rgb {
    c.map(|v| v * by)
}

/// 0 → 1 → 0 over one turn, softly at both ends.
fn wave(turn: f32) -> f32 {
    0.5 - 0.5 * (turn * std::f32::consts::TAU).cos()
}

fn colour_at(show: Show, secs: f32) -> Rgb {
    match show {
        Show::Dark => [0.0; 3],
        Show::Steady(c) => rgb(c),
        // Never quite dark: a light that goes out looks like one that stopped.
        Show::Breathe(c) => scaled(rgb(c), 0.06 + 0.94 * wave(secs / BREATH)),
        Show::Rainbow => {
            let turn = secs / RAINBOW;
            [0.0, 1.0 / 3.0, 2.0 / 3.0].map(|at| {
                let d = (turn - at).rem_euclid(1.0);
                (2.0 - 6.0 * d.min(1.0 - d)).clamp(0.0, 1.0)
            })
        }
    }
}

/// One light of the kernel (`/sys/class/leds`, several colours in one).
#[derive(Debug)]
struct Lamp {
    dir: PathBuf,
    /// Its name for each channel, in its order: index into [`Rgb`].
    order: Vec<usize>,
    max: f32,
    /// It turns colours round the case by itself.
    turns: bool,
    /// What it was told last.
    is: String,
}

impl Lamp {
    fn open(dir: &std::path::Path) -> Option<Self> {
        let order = favor_config::light_channels(&fs::read_to_string(dir.join("multi_index")).ok()?)?;
        let max = fs::read_to_string(dir.join("max_brightness")).ok()?.trim().parse::<f32>().ok()?;
        // The kernel may show something with it by itself; now it is ours.
        let _ = fs::write(dir.join("trigger"), "none");
        Some(Self { order, max, turns: dir.join("rotation").exists(), is: String::new(), dir: dir.to_path_buf() })
    }

    fn write(&self, file: &str, text: &str) {
        if let Err(err) = fs::write(self.dir.join(file), text) {
            tracing::debug!(%err, file, text, "the light did not take it");
        }
    }

    fn colour(&mut self, c: Rgb) {
        // Eyes see small steps in the dark and none in the bright.
        let parts: Vec<String> = self.order.iter().map(|i| format!("{}", (c[*i].clamp(0.0, 1.0).powf(2.2) * self.max).round())).collect();
        let text = parts.join(" ");
        if self.is != text {
            let was_out = self.is.is_empty() || self.is.starts_with("turn");
            self.write("multi_intensity", &text);
            let dark = c.iter().all(|v| *v <= 0.0);
            if dark || was_out || self.out() {
                self.write("brightness", &if dark { "0".into() } else { format!("{}", self.max) });
            }
            self.is = text;
        }
    }

    /// All channels were at nothing, so the whole light was off.
    fn out(&self) -> bool {
        self.is.split(' ').all(|v| v == "0")
    }

    fn turn(&mut self, bright: f32) {
        let text = format!("turn {bright}");
        if self.is != text {
            let of = |c: u32| {
                let v = scaled(rgb(c), bright).map(|v| (v.powf(2.2) * 255.0).round() as u8);
                format!("{:02x}{:02x}{:02x}", v[0], v[1], v[2])
            };
            self.write("brightness", &format!("{}", self.max));
            let colours = [0xff0000, 0xffb000, 0x20ff00, 0x00ffb0, 0x0040ff, 0xc000ff].map(of).join(" ");
            self.write("rotation", &format!("700 cw {colours}"));
            self.is = text;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_battery_comes_before_the_chosen_colour() {
        let set = CaseLight { mode: LightMode::Steady, color: 0x123456, ..Default::default() };
        assert_eq!(show_of(&set, Some(40), true), Show::Breathe(CHARGING));
        assert_eq!(show_of(&set, Some(100), true), Show::Steady(FULL));
        assert_eq!(show_of(&set, Some(40), false), Show::Steady(0x123456));
        assert_eq!(show_of(&set, None, true), Show::Steady(0x123456));
        assert_eq!(show_of(&CaseLight { charging: false, ..set }, Some(40), true), Show::Steady(0x123456));
    }

    #[test]
    fn a_rainbow_passes_the_pure_colours() {
        for (at, i) in [(0.0, 0), (1.0 / 3.0, 1), (2.0 / 3.0, 2)] {
            let c = colour_at(Show::Rainbow, at * RAINBOW);
            assert!(c[i] > 0.99 && c.iter().sum::<f32>() < 1.02, "{c:?}");
        }
        assert!(wave(0.0) < 0.001 && wave(0.5) > 0.999);
    }

    #[test]
    fn a_light_gets_its_channels_in_its_own_order() {
        let dir = std::env::temp_dir().join(format!("favor-light-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("multi_index"), "blue green red\n").unwrap();
        fs::write(dir.join("max_brightness"), "255\n").unwrap();
        let mut lamp = Lamp::open(&dir).unwrap();
        let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
        lamp.colour(rgb(0xff0000));
        assert_eq!((read("multi_intensity"), read("brightness")), ("0 0 255".into(), "255".into()));
        lamp.colour([0.0; 3]);
        assert_eq!(read("brightness"), "0");
        lamp.colour(rgb(0x0000ff));
        assert_eq!((read("multi_intensity"), read("brightness")), ("255 0 0".into(), "255".into()));
        fs::remove_dir_all(&dir).unwrap();
    }
}
