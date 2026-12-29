//! What a touch feels and sounds like: the motors of the device and short clicks.
//!
//! The shell knows best what a finger did (a gesture reached its point, a menu opened under a
//! resting finger); the on-screen keyboard and the programs of the system say it with `feel <what>`
//! on the control socket. A click must come at once, so the motors and the stream of sound are held
//! open by a thread of their own and nothing here ever waits for them.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

use favor_config::{Feedback, Ring};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

use crate::state::{Backend, FavorState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Feel {
    /// A letter of the on-screen keyboard.
    Key,
    /// Its bigger keys: space, enter, delete.
    BigKey,
    /// Something was chosen: an icon, a row, a button.
    Tap,
    /// A switch was turned.
    Toggle,
    /// The finger reached the point from which letting go does something.
    Point,
    /// The gesture did it: back, home, another program.
    Go,
    /// The finger rested and a menu opened.
    Hold,
}

impl Feel {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "key" => Self::Key,
            "big-key" => Self::BigKey,
            "tap" => Self::Tap,
            "toggle" => Self::Toggle,
            "point" => Self::Point,
            "go" => Self::Go,
            "hold" => Self::Hold,
            _ => return None,
        })
    }

    fn typing(self) -> bool {
        matches!(self, Self::Key | Self::BigKey)
    }

    /// How long and how hard the motors push: milliseconds, share of their force.
    fn push(self) -> (u16, f32) {
        match self {
            Self::Key => (11, 0.55),
            Self::BigKey => (15, 0.7),
            Self::Tap => (11, 0.5),
            Self::Toggle => (15, 0.65),
            Self::Point => (10, 0.6),
            Self::Go => (17, 0.75),
            Self::Hold => (28, 0.9),
        }
    }

    /// The click in the theme of sounds.
    fn click(self) -> Option<&'static str> {
        Some(match self {
            Self::Key => "touch-key",
            Self::BigKey => "touch-key-big",
            Self::Tap => "touch-tap",
            Self::Toggle => "touch-toggle",
            Self::Go => "touch-go",
            Self::Point | Self::Hold => return None,
        })
    }
}

/// Length and force of a push as the person set it. The motors have a highest force; above it only
/// a longer push is felt more.
fn push_of(what: Feel, strength: u32) -> (u16, u16) {
    let (ms, force) = what.push();
    let s = strength.min(100) as f32 / 100.0;
    let wanted = force * s / 0.6;
    let longer = 1.0 + 0.6 * (wanted - 1.0).max(0.0) + 0.35 * (s - 0.6).max(0.0);
    ((f32::from(ms) * longer).round() as u16, (wanted.min(1.0) * 65535.0) as u16)
}

#[derive(Debug)]
enum Order {
    Push { ms: u16, level: u16 },
    Click { name: &'static str, volume: f32 },
    /// A finger is down: a click may follow, the stream of sound opens.
    Warm,
}

/// Held by the compositor.
#[derive(Debug, Default)]
pub struct Feeler {
    orders: Option<Sender<Order>>,
    /// The last time a finger or a pen that acts as one was on the screen.
    touched: Option<Instant>,
    /// Tests have no motors.
    pub shakes: bool,
    /// The newest last, for `feel` on the control socket.
    pub(crate) lately: std::collections::VecDeque<Feel>,
}

/// A gesture may rest a while before it is decided.
const TOUCH_COUNTS: Duration = Duration::from_millis(1500);

impl Feeler {
    /// There is something to shake the device with.
    pub(crate) fn vibrates(&self) -> bool {
        self.shakes || !favor_config::motors().is_empty()
    }

    fn give(&mut self, order: Order) {
        let orders = self.orders.get_or_insert_with(|| {
            let (to, from) = channel();
            let made = std::thread::Builder::new().name("favor-feel".into()).spawn(move || run(from));
            if let Err(err) = made {
                tracing::warn!(%err, "no thread for the feedback of touches");
            }
            to
        });
        let _ = orders.send(order);
    }

    fn does(&mut self, set: &Feedback, sounds: bool, what: Feel) {
        if set.vibration && if what.typing() { set.vibrate_keys } else { set.vibrate_touch } {
            let (ms, level) = push_of(what, set.strength);
            if level > 0 {
                self.give(Order::Push { ms, level });
            }
        }
        let click = what.click().filter(|_| sounds && set.volume > 0 && if what.typing() { set.key_sound } else { set.touch_sound });
        if let Some(name) = click {
            // Loudness is heard by its square.
            let v = set.volume.min(100) as f32 / 100.0;
            self.give(Order::Click { name, volume: v * v });
        }
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Something happened under a finger. Mice and touchpads feel and sound as they are.
    pub(crate) fn feel(&mut self, what: Feel) {
        if self.feeler.touched.is_some_and(|t| t.elapsed() < TOUCH_COUNTS) {
            let sounds = self.wm.settings.audio.system_sounds_enabled && self.wm.settings.ring() == Ring::Sound;
            let set = self.wm.settings.feedback.clone();
            self.feeler.does(&set, sounds, what);
            self.feeler.lately.push_back(what);
            if self.feeler.lately.len() > 12 {
                self.feeler.lately.pop_front();
            }
        }
    }

    /// A call rings, whatever was touched before.
    pub(crate) fn feel_ring(&mut self) {
        if self.wm.settings.ring() != Ring::Silent {
            self.shake(900);
        }
    }

    /// A notification that cannot be heard is felt (`config_defaultNotificationVibePattern`).
    pub(crate) fn feel_note(&mut self) {
        if self.wm.settings.ring() == Ring::Vibrate {
            self.feel_twice(350, 250, 350);
        }
    }

    fn shake(&mut self, ms: u16) {
        let set = &self.wm.settings.feedback;
        if set.vibration {
            let level = (set.strength.clamp(40, 100) as f32 / 100.0 * 65535.0) as u16;
            self.feeler.give(Order::Push { ms, level });
        }
    }

    pub(crate) fn feel_twice(&mut self, first: u16, rest: u16, second: u16) {
        self.shake(first);
        let again = Timer::from_duration(Duration::from_millis(u64::from(first + rest)));
        let made = self.handle.insert_source(again, move |_, _, state| {
            state.shake(second);
            TimeoutAction::Drop
        });
        if let Err(err) = made {
            tracing::warn!(%err, "no second push");
        }
    }

    /// Settings shows how a choice feels, whatever it was made with.
    pub(crate) fn feel_sample(&mut self, what: Feel) {
        self.feeler.touched = Some(Instant::now());
        self.feel(what);
    }

    /// A finger is on the screen.
    pub(crate) fn feel_touch(&mut self) {
        let now = Instant::now();
        let first = self.feeler.touched.replace(now).is_none_or(|t| now.duration_since(t) > Duration::from_millis(700));
        let (set, audio) = (&self.wm.settings.feedback, &self.wm.settings.audio);
        let heard = audio.system_sounds_enabled && set.volume > 0;
        let expected = (set.touch_sound && self.tablet_mode.is_on()) || (set.key_sound && self.osk.is_shown());
        if first && heard && expected {
            self.feeler.give(Order::Warm);
        }
    }
}

/// Without a click for this long the stream is closed, so that the amplifier may sleep.
const SILENCE: Duration = Duration::from_secs(4);
/// Look again for motors after this time when there were none.
const LOOK_AGAIN: Duration = Duration::from_secs(20);

fn run(orders: Receiver<Order>) {
    let mut motors = Motors::default();
    let mut clicks = Clicks::default();
    loop {
        let order = if clicks.runs() {
            match orders.try_recv() {
                Ok(o) => Some(o),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return,
            }
        } else {
            match orders.recv_timeout(Duration::from_secs(3600)) {
                Ok(o) => Some(o),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        };
        match order {
            Some(Order::Push { ms, level }) => motors.push(ms, level),
            Some(Order::Click { name, volume }) => clicks.click(name, volume),
            Some(Order::Warm) => clicks.open(),
            // The stream takes as much as it plays: that is the clock of this loop.
            None => clicks.feed(),
        }
    }
}

// --- motors ---------------------------------------------------------------------------------

/// Every motor built into the device; several push together. Game controllers have motors too, but
/// also buttons: those belong to the games.
#[derive(Debug, Default)]
struct Motors {
    open: Vec<Motor>,
    looked: Option<Instant>,
}

#[derive(Debug)]
struct Motor {
    dev: File,
    effect: i16,
    /// What is in the device.
    set: (u16, u16),
}

const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;
const FF_GAIN: u16 = 0x60;
/// `_IOW('E', 0x80, struct ff_effect)`
const EVIOCSFF: u64 = 0x4000_4580 | ((std::mem::size_of::<libc::ff_effect>() as u64) << 16);

impl Motors {
    fn push(&mut self, ms: u16, level: u16) {
        if self.open.is_empty() && self.looked.is_none_or(|t| t.elapsed() > LOOK_AGAIN) {
            self.looked = Some(Instant::now());
            self.open = favor_config::motors().iter().filter_map(|p| Motor::open(p)).collect();
            tracing::debug!(motors = self.open.len(), "looked for motors");
        }
        self.open.retain_mut(|m| m.push(ms, level).inspect_err(|err| tracing::debug!(%err, "a motor is gone")).is_ok());
    }
}

impl Motor {
    fn open(path: &Path) -> Option<Self> {
        let dev = OpenOptions::new().read(true).write(true).open(path).ok()?;
        let mut motor = Self { dev, effect: -1, set: (0, 0) };
        // Not every driver has a gain.
        let _ = motor.event(FF_GAIN, 0xffff);
        Some(motor)
    }

    fn event(&mut self, code: u16, value: i32) -> std::io::Result<()> {
        // `struct input_event`: the time is not read, then type, code, value.
        let mut e = [0u8; std::mem::size_of::<libc::input_event>()];
        let at = e.len() - 8;
        e[at..at + 2].copy_from_slice(&EV_FF.to_ne_bytes());
        e[at + 2..at + 4].copy_from_slice(&code.to_ne_bytes());
        e[at + 4..].copy_from_slice(&value.to_ne_bytes());
        self.dev.write_all(&e)
    }

    fn push(&mut self, ms: u16, level: u16) -> std::io::Result<()> {
        if self.effect < 0 || self.set != (ms, level) {
            // SAFETY: a C struct of numbers; all zero is a value of it.
            let mut e: libc::ff_effect = unsafe { std::mem::zeroed() };
            e.type_ = FF_RUMBLE;
            e.id = self.effect;
            e.replay.length = ms;
            // `ff_rumble_effect`: strong and weak magnitude at the start of the union.
            let both = level.to_ne_bytes();
            let mut first = [0u8; 8];
            first[..2].copy_from_slice(&both);
            first[2..4].copy_from_slice(&both);
            e.u[0] = u64::from_ne_bytes(first);
            // SAFETY: the descriptor is open, the kernel reads and writes one `ff_effect`.
            if unsafe { libc::ioctl(self.dev.as_raw_fd(), EVIOCSFF as _, &mut e) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
            self.effect = e.id;
            self.set = (ms, level);
        }
        self.event(self.effect as u16, 1)
    }
}

// --- clicks ---------------------------------------------------------------------------------

const RATE: usize = 48_000;
/// Stereo frames written at once: 5 ms.
const BLOCK: usize = RATE / 200;
/// What the pipe holds is what a click waits for: one page, about 20 ms.
const PIPE: i32 = 4096;
/// A stream that takes nothing for this long does not play.
const STUCK: Duration = Duration::from_millis(1200);

#[derive(Debug, Default)]
struct Clicks {
    /// Samples of the theme, stereo.
    known: HashMap<&'static str, std::sync::Arc<Vec<i16>>>,
    stream: Option<(Child, ChildStdin)>,
    /// What sounds now: samples, how far, how loud.
    voices: Vec<(std::sync::Arc<Vec<i16>>, usize, f32)>,
    last: Option<Instant>,
    /// Mixed, but the pipe was full.
    ready: Option<[u8; BLOCK * 4]>,
    /// The last time the stream took something.
    took: Option<Instant>,
}

impl Clicks {
    fn runs(&self) -> bool {
        self.stream.is_some()
    }

    fn open(&mut self) {
        self.last = Some(Instant::now());
        if self.stream.is_some() {
            return;
        }
        let Some(mut cmd) = favor_config::sound::raw_player(RATE as u32) else {
            tracing::debug!("no player for the clicks of touches");
            return;
        };
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => return tracing::warn!(%err, "the clicks of touches do not play"),
        };
        let Some(pipe) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return;
        };
        // SAFETY: the descriptor of the pipe is open.
        unsafe {
            libc::fcntl(pipe.as_raw_fd(), libc::F_SETPIPE_SZ, PIPE);
            libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        }
        self.took = Some(Instant::now());
        self.stream = Some((child, pipe));
    }

    fn click(&mut self, name: &'static str, volume: f32) {
        let samples = self
            .known
            .entry(name)
            .or_insert_with(|| {
                let found = favor_config::sound::samples_of(name).unwrap_or_default();
                if found.is_empty() {
                    tracing::warn!(name, "no such click in the theme of sounds: touches stay silent");
                }
                std::sync::Arc::new(found)
            })
            .clone();
        if samples.is_empty() {
            return;
        }
        self.open();
        // Fast typing: the newest few are enough.
        if self.voices.len() >= 6 {
            self.voices.remove(0);
        }
        self.voices.push((samples, 0, volume));
    }

    fn feed(&mut self) {
        let voices = &mut self.voices;
        let block = *self.ready.get_or_insert_with(|| {
            let mut out = [0u8; BLOCK * 4];
            mix(voices, &mut out);
            out
        });
        let silent = self.voices.is_empty() && self.last.is_none_or(|t| t.elapsed() > SILENCE);
        let Some((_, pipe)) = self.stream.as_mut().filter(|_| !silent) else { return self.close() };
        // A block is smaller than what a pipe takes at once: all of it or nothing.
        match pipe.write(&block) {
            Ok(_) => {
                self.ready = None;
                self.took = Some(Instant::now());
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock && self.took.is_some_and(|t| t.elapsed() < STUCK) => {
                std::thread::sleep(Duration::from_millis(2));
            }
            // Gone, or it started while the output fell asleep and never plays: a new one next time.
            Err(_) => self.close(),
        }
    }

    fn close(&mut self) {
        self.voices.clear();
        self.ready = None;
        if let Some((mut child, pipe)) = self.stream.take() {
            drop(pipe);
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Clicks {
    fn drop(&mut self) {
        self.close();
    }
}

fn mix(voices: &mut Vec<(std::sync::Arc<Vec<i16>>, usize, f32)>, out: &mut [u8]) {
    for (i, sample) in out.chunks_exact_mut(2).enumerate() {
        let sum: f32 = voices.iter().map(|(s, at, v)| s.get(at + i).map_or(0.0, |x| f32::from(*x) * v)).sum();
        sample.copy_from_slice(&(sum.clamp(-32768.0, 32767.0) as i16).to_ne_bytes());
    }
    let n = out.len() / 2;
    voices.retain_mut(|(s, at, _)| {
        *at += n;
        *at < s.len()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strength_makes_a_push_harder_then_longer() {
        let (ms, level) = push_of(Feel::Key, 60);
        assert_eq!(ms, 11);
        assert!((0.5..0.6).contains(&(f32::from(level) / 65535.0)));
        let weak = push_of(Feel::Key, 20);
        assert!(weak.1 < level && weak.0 == 11);
        let hard = push_of(Feel::Hold, 100);
        assert!(hard.1 == 65535 && hard.0 > 28, "more than all of the force is time");
        assert_eq!(push_of(Feel::Key, 0).1, 0);
    }

    #[test]
    fn clicks_add_up_and_end() {
        let s = std::sync::Arc::new(vec![1000i16, 1000, 1000]);
        let mut voices = vec![(s.clone(), 0, 1.0), (s, 1, 0.5)];
        let mut out = [0u8; 4];
        mix(&mut voices, &mut out);
        assert_eq!(i16::from_ne_bytes([out[0], out[1]]), 1500);
        assert_eq!(voices.len(), 1, "the second one is over");
        mix(&mut voices, &mut out);
        assert_eq!(i16::from_ne_bytes([out[2], out[3]]), 0);
        assert!(voices.is_empty());
    }

    #[test]
    fn every_name_is_understood() {
        for n in ["key", "big-key", "tap", "toggle", "point", "go", "hold"] {
            assert!(Feel::parse(n).is_some(), "{n}");
        }
        assert_eq!(Feel::parse("loud"), None);
    }
}
