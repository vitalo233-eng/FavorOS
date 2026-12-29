//! What a touch feels and sounds like: the motor of the device and its speakers, both only when
//! their drivers are there. The clicks are those of the desktop.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feel {
    Tap,
    Key,
    Go,
    Hold,
    Welcome,
    Ask,
    Done,
    Failed,
    Joined,
}

impl Feel {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "tap" | "toggle" => Self::Tap,
            "key" => Self::Key,
            "go" => Self::Go,
            "hold" => Self::Hold,
            "ask" => Self::Ask,
            _ => return None,
        })
    }

    /// Pushes of the motor: milliseconds, force, the rest after it.
    fn pushes(self) -> &'static [(u16, f32, u64)] {
        match self {
            Self::Key => &[(11, 0.55, 0)],
            Self::Tap => &[(12, 0.55, 0)],
            Self::Go | Self::Joined => &[(17, 0.75, 0)],
            Self::Hold => &[(28, 0.9, 0)],
            Self::Welcome => &[(18, 0.5, 90), (30, 0.8, 0)],
            Self::Ask => &[(22, 0.7, 0)],
            Self::Done => &[(20, 0.6, 90), (20, 0.6, 90), (45, 0.95, 0)],
            Self::Failed => &[(60, 0.9, 110), (60, 0.9, 0)],
        }
    }

    fn sound(self) -> Option<(&'static str, f32)> {
        Some(match self {
            Self::Key => ("touch-key", 0.5),
            Self::Tap => ("touch-tap", 0.6),
            Self::Go => ("touch-go", 0.7),
            Self::Hold => return None,
            Self::Welcome => ("desktop-login", 0.55),
            Self::Ask => ("dialog-question", 0.6),
            Self::Done => ("complete", 0.8),
            Self::Failed => ("dialog-error", 0.7),
            Self::Joined => ("network-connectivity-established", 0.6),
        })
    }
}

/// In hundredths; what every sound is made for.
pub const VOLUME: u32 = 90;

#[derive(Clone)]
pub struct Feeler(Vec<Sender<Feel>>, Arc<AtomicU32>);

impl Feeler {
    pub fn start() -> Self {
        let (motor, a) = channel();
        let (sound, b) = channel();
        std::thread::spawn(move || push(a));
        let volume = Arc::new(AtomicU32::new(VOLUME));
        let v = volume.clone();
        std::thread::spawn(move || play(b, &v));
        Self(vec![motor, sound], volume)
    }

    /// For pictures: nothing happens.
    pub fn none() -> Self {
        Self(Vec::new(), Arc::default())
    }

    pub fn volume(&self, percent: u32) {
        self.1.store(percent.min(100), Ordering::Relaxed);
    }

    pub fn feel(&self, what: Feel) {
        for t in &self.0 {
            let _ = t.send(what);
        }
    }
}

const EV_FF: u16 = 0x15;
const FF_RUMBLE: u16 = 0x50;
const FF_GAIN: u16 = 0x60;
/// `_IOW('E', 0x80, struct ff_effect)`
const EVIOCSFF: u64 = 0x4000_4580 | ((std::mem::size_of::<libc::ff_effect>() as u64) << 16);

struct Motor {
    dev: File,
    effect: i16,
    set: (u16, u16),
}

impl Motor {
    /// All of the device: some have one at each side.
    fn all() -> Vec<Self> {
        let open = |p: &std::path::PathBuf| {
            let mut m = Self { dev: OpenOptions::new().read(true).write(true).open(p).ok()?, effect: -1, set: (0, 0) };
            let _ = m.event(FF_GAIN, 0xffff);
            Some(m)
        };
        favor_config::motors().iter().filter_map(open).collect()
    }

    fn event(&mut self, code: u16, value: i32) -> std::io::Result<()> {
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
            let l = level.to_ne_bytes();
            e.u[0] = u64::from_ne_bytes([l[0], l[1], l[0], l[1], 0, 0, 0, 0]);
            // SAFETY: the descriptor is open, the kernel reads and writes one `ff_effect`.
            if unsafe { libc::ioctl(self.dev.as_raw_fd(), EVIOCSFF as _, &mut e) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
            (self.effect, self.set) = (e.id, (ms, level));
        }
        self.event(self.effect as u16, 1)
    }
}

fn push(orders: Receiver<Feel>) {
    let mut motors: Vec<Motor> = Vec::new();
    while let Ok(what) = orders.recv() {
        // The driver may come later than the first touch.
        if motors.is_empty() {
            motors = Motor::all();
        }
        for (ms, force, rest) in what.pushes() {
            motors.retain_mut(|m| m.push(*ms, (force * 65535.0) as u16).is_ok());
            if motors.is_empty() {
                break;
            }
            if *rest > 0 {
                std::thread::sleep(Duration::from_millis(u64::from(*ms) + rest));
            }
        }
    }
}

const RATE: usize = 48_000;
/// Stereo frames written at once: 10 ms.
const BLOCK: usize = RATE / 100;
const SILENCE: Duration = Duration::from_secs(3);

/// The sound card, set up for its speakers, and the output they are at; it needs its own
/// processor, which starts late.
fn card() -> Option<String> {
    if fs::read_to_string("/proc/asound/cards").map_or(true, |t| !t.trim_start().starts_with('0')) {
        return None;
    }
    let speakers = ["-c", "hw:0", "set", "_verb", "HiFi", "set", "_enadev", "Speaker"];
    let ucm = |more: &[&str]| Command::new("alsaucm").args(speakers).args(more).stdin(Stdio::null()).stderr(Stdio::null()).output().ok().filter(|o| o.status.success());
    let said = ucm(&["get", "PlaybackPCM/Speaker"]).or_else(|| ucm(&[]))?;
    Some(output(&String::from_utf8_lossy(&said.stdout)))
}

/// `PlaybackPCM/Speaker=_ucm0001.hw:CARD,1`: the number at the end; the first output when it is not told.
fn output(said: &str) -> String {
    let n = said.trim().rsplit_once("hw:").and_then(|(_, at)| at.split(',').nth(1)?.trim().parse::<u8>().ok());
    format!("hw:0,{}", n.unwrap_or(0))
}

/// The ear hears even steps of a slider that the numbers do not have.
fn loudness(percent: u32) -> f32 {
    (percent as f32 / VOLUME as f32).powi(2)
}

fn play(orders: Receiver<Feel>, volume: &AtomicU32) {
    let mut ready: Option<String> = None;
    let mut looked: Option<Instant> = None;
    let mut known: HashMap<&'static str, Vec<i16>> = HashMap::new();
    let mut voices: Vec<(&'static str, usize, f32)> = Vec::new();
    let mut stream: Option<Child> = None;
    let mut last = Instant::now();
    loop {
        let order = if stream.is_some() { orders.try_recv().ok() } else {
            match orders.recv_timeout(Duration::from_secs(5)) {
                Ok(o) => Some(o),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        };
        if ready.is_none() && looked.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
            looked = Some(Instant::now());
            ready = card();
        }
        if let (Some((name, force)), Some(output)) = (order.and_then(Feel::sound), &ready) {
            known.entry(name).or_insert_with(|| favor_config::sound::samples_of(name).unwrap_or_default());
            if voices.len() >= 5 {
                voices.remove(0);
            }
            voices.push((name, 0, force));
            last = Instant::now();
            if stream.is_none() {
                stream = Command::new("aplay").args(["-q", "-D", output, "-t", "raw", "-f", "S16_LE", "-c", "2", "-r", "48000", "--buffer-time=60000"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok();
                if let Some(pipe) = stream.as_ref().and_then(|c| c.stdin.as_ref()) {
                    // What the pipe holds is what a click waits for.
                    // SAFETY: the descriptor of the pipe is open.
                    unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETPIPE_SZ, 4096) };
                }
            }
        }
        let Some(child) = &mut stream else { continue };
        let block = mix(&known, &mut voices, loudness(volume.load(Ordering::Relaxed)));
        // The stream takes as much as it plays: that is the clock of this loop.
        let gone = child.stdin.as_mut().is_none_or(|p| p.write_all(&block).is_err());
        if gone || (voices.is_empty() && last.elapsed() > SILENCE) {
            voices.clear();
            drop(child.stdin.take());
            let _ = child.kill();
            let _ = child.wait();
            stream = None;
            // Without a stream the card is looked at anew.
            ready = ready.filter(|_| !gone);
        }
    }
}

fn mix(known: &HashMap<&'static str, Vec<i16>>, voices: &mut Vec<(&'static str, usize, f32)>, loud: f32) -> Vec<u8> {
    let mut out = vec![0f32; BLOCK * 2];
    voices.retain_mut(|(name, at, volume)| {
        let Some(s) = known.get(name) else { return false };
        for (o, x) in out.iter_mut().zip(&s[(*at).min(s.len())..]) {
            *o += f32::from(*x) * *volume;
        }
        *at += BLOCK * 2;
        *at < s.len()
    });
    out.iter().flat_map(|v| ((v * loud).clamp(-32768.0, 32767.0) as i16).to_le_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speakers_are_where_the_card_says() {
        assert_eq!(output("  PlaybackPCM/Speaker=_ucm0001.hw:LenovoY700TB321,1\n"), "hw:0,1");
        assert_eq!(output("  PlaybackPCM/Speaker=hw:card,0\n"), "hw:0,0");
        assert_eq!([output(""), output("x=hw:card")], ["hw:0,0", "hw:0,0"]);
    }

    #[test]
    fn sounds_add_up_and_end() {
        let known = HashMap::from([("a", vec![1000i16; BLOCK * 2 + 4]), ("b", vec![32000i16; 2])]);
        let mut voices = vec![("a", 0, 0.5), ("b", 0, 2.0), ("none", 0, 1.0)];
        let one = mix(&known, &mut voices, 1.0);
        assert_eq!((one.len(), i16::from_le_bytes([one[0], one[1]]), i16::from_le_bytes([one[4], one[5]])), (BLOCK * 4, 32767, 500));
        assert_eq!(voices.len(), 1);
        mix(&known, &mut voices, 1.0);
        assert!(voices.is_empty());
        let mut voices = vec![("a", 0, 1.0)];
        assert!(mix(&known, &mut voices, loudness(0)).iter().all(|b| *b == 0));
        assert_eq!(loudness(VOLUME), 1.0);
    }
}
