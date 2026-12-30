//! Automatic brightness: the built-in screen follows the light around it (ambient light sensor,
//! iio-sensor-proxy). The sensor is read only while the person has this turned on.
//!
//! The brightness people set by hand meanwhile is a correction, not a fight: whatever wrote it
//! (the slider, the keys, Settings), it stays exactly there in this light, and the curve bends to
//! go through that point, the way Android does it. Under the finger nothing moves on its own.

use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use smithay::reexports::calloop::{
    channel,
    timer::{TimeoutAction, Timer},
    RegistrationToken,
};
use tracing::warn;

use crate::state::{Backend, FavorState};
use crate::sys_monitor::SysCommand;

const TICK: Duration = Duration::from_millis(50);
const MIN: f32 = 5.0;
/// Smaller differences are not worth moving the light for.
const NOTICE: f32 = 4.0;
/// Seconds to believe a change: light is added soon, taken away slowly (a hand over the sensor).
const RISE: f32 = 0.8;
const FALL: f32 = 2.5;
/// Seconds after the last touch of the brightness in which it is left alone.
const HAND: f32 = 1.5;
/// Seconds of a dark screen after which a correction made in another light is forgotten.
const FORGET: Duration = Duration::from_secs(5 * 60);
/// What is another light than the one a brightness was chosen in, as a difference of [`level`]:
/// about 1.6 times.
const ELSEWHERE: f32 = 0.5;

/// Brightness in percent by the light in lux, straight lines between these on a logarithmic scale.
const CURVE: [(f32, f32); 8] =
    [(0.0, 8.0), (5.0, 14.0), (30.0, 24.0), (100.0, 36.0), (300.0, 48.0), (1000.0, 64.0), (3000.0, 82.0), (10000.0, 100.0)];

fn level(lux: f32) -> f32 {
    (lux.clamp(0.0, 200_000.0) + 1.0).ln()
}

fn curve(at: f32) -> f32 {
    let (mut x0, mut y0) = (level(CURVE[0].0), CURVE[0].1);
    for (lux, y) in &CURVE[1..] {
        let x = level(*lux);
        if at <= x {
            return y0 + (y - y0) * ((at - x0) / (x - x0)).clamp(0.0, 1.0);
        }
        (x0, y0) = (x, *y);
    }
    y0
}

/// The curve through the point (light, brightness) a person chose. In about the same light it is
/// exactly what they chose; beyond, all of it bends that way, most near the point. More light is
/// still never darker.
fn bent(at: f32, point: Option<(f32, f32)>) -> f32 {
    let Some((light, chosen)) = point else { return curve(at) };
    let at = light + (at - light).signum() * ((at - light).abs() - ELSEWHERE).max(0.0);
    let own = curve(light) / 100.0;
    // At the bright end the curve itself is at 100 % and cannot be bent.
    let gamma = if own < 0.99 { ((chosen / 100.0).max(0.01).ln() / own.ln()).clamp(1.0 / 3.0, 3.0) } else { 1.0 };
    let bend = |x: f32| (curve(x) / 100.0).powf(gamma) * 100.0;
    let rest = chosen - bend(light);
    let near = bend(at) + rest * (-(at - light).abs()).exp();
    match at.total_cmp(&light) {
        std::cmp::Ordering::Equal => chosen,
        std::cmp::Ordering::Greater if rest > 0.0 => bend(at).max(chosen),
        std::cmp::Ordering::Greater => near.max(chosen),
        std::cmp::Ordering::Less if rest < 0.0 => bend(at).min(chosen),
        std::cmp::Ordering::Less => near.min(chosen),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    /// Nothing to write yet, look again.
    Wait,
    Write(f32),
    Done,
}

/// From light to brightness, without the clock and the hardware.
#[derive(Debug, Default)]
struct Follow {
    /// The latest reading and the light believed in, as [`level`].
    now: f32,
    believed: Option<f32>,
    /// What the person set by hand: the light it was in and the brightness.
    point: Option<(f32, f32)>,
    /// Seconds in which the brightness belongs to the hand.
    held: f32,
    /// The brightness written last.
    written: Option<f32>,
    moving: bool,
}

impl Follow {
    /// A new reading; `actual` is the brightness of the screen now.
    fn light(&mut self, lux: f32, actual: f32, resting: bool) {
        self.now = level(lux);
        let Some(believed) = self.believed else {
            self.believed = Some(self.now);
            self.moving = true;
            self.written = Some(actual);
            return;
        };
        if resting {
            if self.written.is_some_and(|w| (w - actual).abs() > 1.5) {
                self.point = Some((believed, actual));
            }
            self.written = Some(actual);
        }
    }

    /// The person set the brightness: it is theirs, whatever was under way.
    fn by_hand(&mut self, pct: f32) {
        self.point = Some((self.believed.unwrap_or(self.now), pct));
        self.written = Some(pct);
        self.moving = false;
        self.held = HAND;
    }

    /// The screen comes back after a long time: a correction holds only in a light like it was made in.
    fn back_after_long(&mut self, lux: f32) {
        if self.point.is_some_and(|(light, _)| (level(lux) - light).abs() > ELSEWHERE) {
            self.point = None;
        }
    }

    fn target(&self) -> f32 {
        bent(self.believed.unwrap_or(self.now), self.point).clamp(MIN, 100.0)
    }

    fn step(&mut self, dt: f32, animate: bool) -> Step {
        if self.held > 0.0 {
            self.held -= dt;
            // The screen lights the sensor and the hand shades it: the choice belongs to the light after both.
            self.believed = Some(self.now);
            if let Some(p) = self.point.as_mut() {
                p.0 = self.now;
            }
            return Step::Wait;
        }
        let believed = self.believed.unwrap_or(self.now);
        let over = if self.now > believed { RISE } else { FALL };
        let next = believed + (self.now - believed) * (1.0 - (-dt / over).exp());
        let calm = (self.now - next).abs() < 0.02;
        self.believed = Some(if calm { self.now } else { next });
        let (to, at) = (self.target(), self.written.unwrap_or(MIN));
        let away = to - at;
        self.moving |= away.abs() >= NOTICE;
        if !self.moving {
            return if calm { Step::Done } else { Step::Wait };
        }
        let p = if away.abs() < 0.4 || !animate { to } else { at + away * (1.0 - (-dt / 0.25).exp()) };
        self.written = Some(p);
        // While the light is still being believed, the target moves on.
        if p == to && calm {
            self.moving = false;
        }
        Step::Write(p)
    }
}

/// Runs a program that prints readings until told to stop, and starts it anew when it ends.
#[derive(Debug)]
pub(crate) struct Watcher {
    wanted: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    source: RegistrationToken,
}

impl Watcher {
    /// `read` finds a reading in a line, `on` takes it on the main loop.
    pub(crate) fn start<B: Backend + 'static, T: Send + 'static>(
        state: &FavorState<B>,
        command: &'static [&'static str],
        read: impl Fn(&str) -> Option<T> + Send + 'static,
        on: impl Fn(&mut FavorState<B>, T) + 'static,
    ) -> Option<Self> {
        let (tx, rx) = channel::channel::<T>();
        let source = state.handle.insert_source(rx, move |evt, _, state| {
            if let channel::Event::Msg(v) = evt {
                on(state, v);
            }
        });
        let source = source.map_err(|err| warn!("{}: {err}", command[0])).ok()?;
        let wanted = Arc::new(AtomicBool::new(true));
        let child = Arc::new(Mutex::new(None));
        let (w, c) = (wanted.clone(), child.clone());
        if let Err(err) = std::thread::Builder::new().name("sensor".into()).spawn(move || watch(w, c, command, read, tx)) {
            state.handle.remove(source);
            warn!("{}: {err}", command[0]);
            return None;
        }
        Some(Self { wanted, child, source })
    }

    pub(crate) fn stop<B: Backend + 'static>(self, state: &FavorState<B>) {
        self.wanted.store(false, Ordering::SeqCst);
        if let Some(c) = self.child.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            let _ = c.kill();
        }
        state.handle.remove(self.source);
    }
}

#[derive(Debug, Default)]
pub struct AutoLight {
    follow: Follow,
    watcher: Option<Watcher>,
    rotation: Option<Watcher>,
    timer: Option<RegistrationToken>,
    /// Since when the screen has been off.
    dark: Option<Instant>,
}

/// The light in a line of `monitor-sensor --light`.
pub(crate) fn lux_in(line: &str) -> Option<f32> {
    let rest = match line.split_once("Light changed:") {
        Some((_, r)) => r,
        None => line.split_once("ambient light sensor (value:")?.1,
    };
    let number = rest.trim_start().split([' ', ',', '(']).next()?;
    number.parse().ok().filter(|v: &f32| v.is_finite() && *v >= 0.0)
}

/// The edge that is up in a line of `monitor-sensor --accel`.
fn edge_in(line: &str) -> Option<&str> {
    match line.split_once("orientation changed:") {
        Some((_, r)) => Some(r.trim()),
        None => line.split_once("orientation:")?.1.split([',', ')']).next().map(str::trim),
    }
}

fn watch<T>(
    wanted: Arc<AtomicBool>,
    slot: Arc<Mutex<Option<Child>>>,
    command: &[&str],
    read: impl Fn(&str) -> Option<T>,
    tx: channel::Sender<T>,
) {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    while wanted.load(Ordering::SeqCst) {
        let started = Command::new(command[0])
            .args(&command[1..])
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut child) = started {
            let out = child.stdout.take();
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
            // Turned off between the check above and here: nobody else would stop this one.
            if !wanted.load(Ordering::SeqCst) {
                if let Some(c) = slot.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                    let _ = c.kill();
                }
            }
            for line in out.into_iter().flat_map(|o| BufReader::new(o).lines().map_while(Result::ok)) {
                if read(&line).is_some_and(|v| tx.send(v).is_err()) {
                    wanted.store(false, Ordering::SeqCst);
                    break;
                }
            }
            if let Some(mut c) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        for _ in 0..20 {
            if !wanted.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Starts or stops following the light, as Settings say.
    pub fn sync_auto_light(&mut self) {
        if self.idle.is_screen_off() {
            self.auto_light.dark.get_or_insert_with(Instant::now);
        }
        let auto = self.wm.settings.display.auto_brightness;
        let resting = self.builtin_shell.is_ambient() && self.wm.settings.always_on.adapt;
        let on = if self.idle.is_screen_off() { resting } else { auto } && favor_config::board::can_sense_light();
        if on == self.auto_light.watcher.is_some() {
            return;
        }
        if on {
            self.auto_light.watcher = Watcher::start(self, &["/usr/bin/monitor-sensor", "--light"], lux_in, Self::light_changed);
            return;
        }
        if let Some(w) = self.auto_light.watcher.take() {
            w.stop(self);
        }
        if let Some(t) = self.auto_light.timer.take() {
            self.handle.remove(t);
        }
        // While the screen is off it only pauses: what the person corrected by hand stays.
        if !auto {
            self.auto_light.follow = Follow::default();
        }
        self.always_on.lux = None;
    }

    /// The edge of the device that is up is asked for only while there is something to turn.
    pub fn sync_rotation_watch(&mut self) {
        let on = !self.idle.is_screen_off() && std::path::Path::new("/usr/bin/monitor-sensor").is_file();
        if on == self.auto_light.rotation.is_some() {
            return;
        }
        if let Some(w) = self.auto_light.rotation.take() {
            w.stop(self);
            return;
        }
        let tablet = favor_config::board::is_tb323fu();
        let read = move |line: &str| crate::rotation_transition::map_sensor_orientation(edge_in(line)?, tablet).map(str::to_string);
        self.auto_light.rotation = Watcher::start(self, &["/usr/bin/monitor-sensor", "--accel"], read, |state, edge| {
            if state.last_orientation.as_ref() != Some(&edge) {
                state.last_orientation = Some(edge);
                state.follow_orientation();
            }
        });
    }

    fn light_changed(&mut self, lux: f32) {
        self.always_on.lux = Some(lux);
        if self.idle.is_screen_off() {
            self.light_around_rest();
            return;
        }
        if self.light_is_borrowed() || !self.wm.settings.display.auto_brightness {
            return;
        }
        if self.auto_light.dark.take().is_some_and(|since| since.elapsed() >= FORGET) {
            self.auto_light.follow.back_after_long(lux);
        }
        let resting = self.auto_light.timer.is_none();
        let actual = favor_sys::hardware::read_backlight()
            .filter(|(_, path)| path.is_some())
            .map_or_else(|| self.builtin_shell.brightness(), |(p, _)| p);
        self.auto_light.follow.light(lux, actual, resting);
        self.run_auto_light();
    }

    /// The person set the brightness of the built-in screen.
    pub(crate) fn brightness_by_hand(&mut self, pct: f32) {
        if self.auto_light.watcher.is_none() || self.idle.is_screen_off() || self.light_is_borrowed() {
            return;
        }
        self.auto_light.follow.by_hand(pct);
        self.run_auto_light();
    }

    fn run_auto_light(&mut self) {
        if self.auto_light.timer.is_some() {
            return;
        }
        let timer = self.handle.insert_source(Timer::from_duration(TICK), |_, _, state| {
            // The screen fades out, sleeps or shows its resting light: nothing of that is written over or learned from.
            if state.idle.is_screen_off() || state.light_is_borrowed() {
                state.auto_light.timer = None;
                return TimeoutAction::Drop;
            }
            match state.auto_light.follow.step(TICK.as_secs_f32(), state.wm.animations_enabled()) {
                Step::Wait => {}
                Step::Write(p) => state.show_auto_brightness(p),
                Step::Done => {
                    state.auto_light.timer = None;
                    return TimeoutAction::Drop;
                }
            }
            TimeoutAction::ToDuration(TICK)
        });
        match timer {
            Ok(t) => self.auto_light.timer = Some(t),
            Err(err) => warn!("Automatic brightness: {err}"),
        }
    }

    /// The backlight is the interface's again: the light may have changed meanwhile, and a steady one sends nothing.
    pub(crate) fn light_is_back(&mut self) {
        if let Some(lux) = self.always_on.lux.filter(|_| !self.idle.is_screen_off()) {
            self.light_changed(lux);
        }
    }

    fn show_auto_brightness(&mut self, pct: f32) {
        // The resting screen has its own light.
        if self.idle.is_screen_off() || self.light_is_borrowed() {
            return;
        }
        self.builtin_shell.auto_brightness(pct, SysCommand::AutoBrightness(pct));
    }

    /// Tile «Auto brightness».
    pub(crate) fn toggle_auto_light(&mut self) {
        let d = &mut self.wm.settings.display;
        d.auto_brightness = !d.auto_brightness;
        self.save_sensor_choice();
        self.sync_auto_light();
    }

    /// Tile «Auto-rotate».
    pub(crate) fn toggle_auto_rotate(&mut self) {
        let on = !self.auto_rotates();
        self.wm.settings.display.auto_rotate = Some(on);
        self.save_sensor_choice();
        self.follow_orientation();
    }

    fn save_sensor_choice(&mut self) {
        if let Err(err) = self.wm.save_settings() {
            warn!(%err, "Failed to save the display settings");
        }
        self.builtin_shell.show_sensor_tiles(&self.wm.settings.display);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_upper_edge_in_a_line() {
        assert_eq!(edge_in("=== Has accelerometer (orientation: normal, tilt: face-up)"), Some("normal"));
        assert_eq!(edge_in("=== Has accelerometer (orientation: left-up)"), Some("left-up"));
        assert_eq!(edge_in("    Accelerometer orientation changed: bottom-up"), Some("bottom-up"));
        assert_eq!(edge_in("    Tilt changed: face-up"), None);
    }

    fn settle(f: &mut Follow) -> (f32, usize) {
        let mut last = f.written.unwrap();
        for n in 0..2000 {
            match f.step(0.05, true) {
                Step::Write(p) => {
                    assert!((p - last).abs() < 12.0, "a jump from {last} to {p}");
                    last = p;
                }
                Step::Wait => {}
                Step::Done => return (last, n),
            }
        }
        panic!("never at rest: {f:?}");
    }

    #[test]
    fn reads_the_sensor() {
        assert_eq!(lux_in("=== Has ambient light sensor (value: 0.000000, unit: lux)"), Some(0.0));
        assert_eq!(lux_in("    Light changed: 312.500000 (lux)"), Some(312.5));
        assert_eq!(lux_in("+++ iio-sensor-proxy appeared"), None);
        assert_eq!(lux_in("    Light changed: nan (lux)"), None);
    }

    #[test]
    fn more_light_is_never_darker() {
        let all: Vec<f32> = (0..200).map(|i| curve(level(1.08f32.powi(i) - 1.0))).collect();
        assert!(all.windows(2).all(|p| p[0] <= p[1]));
        assert_eq!((curve(level(0.0)), curve(level(1e6))), (8.0, 100.0));
        assert!((curve(level(300.0)) - 48.0).abs() < 0.01);
    }

    #[test]
    fn follows_the_light_and_comes_to_rest() {
        let mut f = Follow::default();
        f.light(300.0, 90.0, true);
        assert!((settle(&mut f).0 - 48.0).abs() < 0.5);
        f.light(10_000.0, 48.0, true);
        assert!((settle(&mut f).0 - 100.0).abs() < 0.5);
        // A flicker nobody sees moves nothing.
        f.light(9_000.0, 100.0, true);
        assert!((settle(&mut f).0 - 100.0).abs() < 0.01);
    }

    #[test]
    fn a_passing_shadow_is_not_believed() {
        let mut f = Follow::default();
        f.light(300.0, 48.0, true);
        settle(&mut f);
        f.light(20.0, 48.0, true);
        for _ in 0..4 {
            assert!(!matches!(f.step(0.05, true), Step::Write(_)));
        }
        f.light(300.0, 48.0, false);
        assert!((settle(&mut f).0 - 48.0).abs() < 1.0);
    }

    #[test]
    fn a_pause_is_not_a_correction() {
        let mut f = Follow::default();
        f.light(300.0, 48.0, true);
        settle(&mut f);
        // On the way up the screen fades out: the steps stop, then the light is back at what was written last.
        f.light(1000.0, 48.0, true);
        for _ in 0..20 {
            f.step(0.05, true);
        }
        f.light(300.0, f.written.unwrap(), true);
        assert!((settle(&mut f).0 - 48.0).abs() < 1.0, "{f:?}");
        assert_eq!(f.point, None);
    }

    #[test]
    fn what_the_person_set_stays() {
        let mut f = Follow::default();
        f.light(300.0, 48.0, true);
        settle(&mut f);
        // Made brighter by something else than the shell; the light then changes.
        f.light(1000.0, 68.0, true);
        assert!(settle(&mut f).0 > 72.0, "{f:?}");
        f.light(300.0, f.written.unwrap(), true);
        assert!((settle(&mut f).0 - 68.0).abs() < 1.0, "{f:?}");
    }

    #[test]
    fn full_brightness_in_the_dark_is_not_taken_back() {
        let mut f = Follow::default();
        f.light(300.0, 48.0, true);
        settle(&mut f);
        // The light is still on its way down when the finger takes the slider.
        f.light(3.0, 48.0, true);
        for _ in 0..20 {
            f.step(0.05, true);
        }
        for pct in [40.0, 70.0, 100.0] {
            f.by_hand(pct);
            assert_eq!(f.step(0.05, true), Step::Wait);
        }
        // The screen itself lights the sensor.
        f.light(9.0, 100.0, false);
        for _ in 0..200 {
            if let Step::Write(p) = f.step(0.05, true) {
                assert!((p - 100.0).abs() < 0.01, "taken back to {p}");
            }
        }
        // The sensor thinks again; that is no other light.
        f.light(6.5, 100.0, true);
        assert_eq!(settle(&mut f).0, 100.0);
        f.light(300.0, 100.0, true);
        assert!((settle(&mut f).0 - 100.0).abs() < 0.01);
    }

    #[test]
    fn the_curve_goes_through_the_point_and_never_turns_back() {
        for light in [0.0, 4.0, 50.0, 400.0, 20_000.0] {
            for chosen in [5.0, 20.0, 60.0, 100.0] {
                let point = Some((level(light), chosen));
                assert_eq!(bent(level(light), point), chosen);
                let all: Vec<f32> = (0..400).map(|i| bent(i as f32 * 0.03, point)).collect();
                assert!(all.windows(2).all(|p| p[0] <= p[1] + 0.001), "{light} lux at {chosen}: {all:?}");
                assert!(all.iter().all(|p| (0.0..=100.0).contains(p)), "{light} lux at {chosen}");
            }
        }
    }

    #[test]
    fn a_correction_is_forgotten_in_another_light_only() {
        let mut f = Follow::default();
        f.light(300.0, 48.0, true);
        f.by_hand(90.0);
        f.back_after_long(330.0);
        assert!(f.point.is_some());
        f.back_after_long(20.0);
        assert_eq!(f.point, None);
    }
}
