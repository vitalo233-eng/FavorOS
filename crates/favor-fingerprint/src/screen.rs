//! Goodix optical readers under the screen, through the application in the secure world.
//!
//! The reader takes a picture of the finger in the light of the screen. It gives no interrupt for
//! a finger: the touch screen says when one is there ([`crate::panel`]). A command is a block of
//! memory: a head of 0x1c bytes with its target and number and room for an error, then its own.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::app::App;
use crate::board::{Board, Spot};
use crate::files;
use crate::keymaster::{Secret, TOKEN_LEN};
use crate::lines::{Lines, Wiring};
use crate::panel::{Panel, Screen};
use crate::sensor::{Failure, Hint, News, Reader, Sensor};
use crate::side::{Passes, FOLDER};
use crate::tee::{Memory, Object, Tee, TeeError};

type Command = (u32, u32);

const KEEPER: u32 = 0x3e8;
const ALGORITHM: u32 = 0x3e9;
const CHIP: u32 = 0x3ea;

pub const GROUP: Command = (KEEPER, 0);
pub const AUTHENTICATE: Command = (KEEPER, 1);
pub const PRE_ENROLL: Command = (KEEPER, 2);
pub const ENROLL: Command = (KEEPER, 3);
pub const POST_ENROLL: Command = (KEEPER, 4);
pub const REMOVE: Command = (KEEPER, 6);
pub const CANCEL: Command = (KEEPER, 8);
pub const SAVE: Command = (KEEPER, 9);
pub const KEY: Command = (KEEPER, 0xa);
pub const SCREEN_ON: Command = (KEEPER, 0xb);
pub const LEARN: Command = (KEEPER, 0xc);
pub const READY: Command = (KEEPER, 0xd);
pub const VERDICT: Command = (KEEPER, 0x11);
pub const START_ALGORITHM: Command = (ALGORITHM, 0);
pub const ADD: Command = (ALGORITHM, 1);
pub const COMPARE: Command = (ALGORITHM, 2);
pub const FIND: Command = (CHIP, 0);
pub const DETECT: Command = (CHIP, 1);
pub const INIT: Command = (CHIP, 2);
pub const PICTURE: Command = (CHIP, 3);
pub const CONFIGURE: Command = (CHIP, 6);
pub const SLEEP: Command = (CHIP, 8);
pub const WAKE: Command = (CHIP, 9);
pub const END: Command = (CHIP, 0xb);

const HEAD: usize = 0x1c;
/// In a comparison: the token of the answer is at 0x3c, and its kind, «fingerprint», is given.
const TOKEN_KIND: usize = 0x3c + 25;
const NO_MATCH: u32 = 1008;
/// Nothing can be made of the picture.
const USELESS: u32 = 1011;
/// The picture came broken over the wire. Only a new start of the application helps.
const TORN: u32 = 1028;
const FULL: u32 = 1007;
const KNOWN: u32 = 1015;
const NOT_ALIVE: u32 = 1141;
const NOT_CALIBRATED: u32 = 1060;

/// Pictures of one touch, until one is good enough to say who it is.
const TRIES: u32 = 3;
/// Until the spot has its full light, a picture of the panel or two.
const LIT: Duration = Duration::from_millis(60);
const TICK: Duration = Duration::from_millis(200);

/// Each of the two areas of memory: for commands, and the one the application works in.
const BLOCK: usize = 4 << 20;

/// The application behind a request: its answer to a command, and the block filled in.
pub trait Secure: Send {
    fn command(&mut self, command: Command, block: &mut [u8]) -> Result<u32, TeeError>;
    /// Unloads the application.
    fn unload(&mut self);
    /// Loads it, unless it is.
    fn load(&mut self) -> Result<(), TeeError>;
}

pub struct Goodix {
    board: &'static Board,
    firmware: Option<PathBuf>,
    tee: Arc<Tee>,
    running: Option<(App, Memory, Memory)>,
    sequence: u32,
    /// Files for the application; they stay until it is unloaded for good.
    _files: Vec<Object>,
}

/// The request around a command block. The addresses, at 0 and 0x20, are written by QTEE.
fn request(sequence: u32, len: usize) -> [u8; 0x40] {
    let mut r = [0; 0x40];
    put(&mut r, 4, len as u32);
    put(&mut r, 8, sequence);
    put(&mut r, 0x24, BLOCK as u32);
    r
}

impl Secure for Goodix {
    fn command(&mut self, command: Command, block: &mut [u8]) -> Result<u32, TeeError> {
        let Some((app, memory, second)) = &mut self.running else { return Err(TeeError::Answer("no application")) };
        if block.len() < HEAD || block.len() > BLOCK {
            return Err(TeeError::Answer("command size"));
        }
        self.sequence += 1;
        put(block, 4, command.0);
        put(block, 8, command.1);
        memory.write(0, block);
        let mut r = request(self.sequence, block.len());
        let mut response = [0; 0x40];
        let sent = app.request(&mut r, &mut response, &[(0, memory), (0x20, second)]);
        if sent.is_ok() {
            memory.read(0, block);
        }
        memory.clear(block.len());
        sent?;
        // The error is in the block, or in the answer when the command was not even begun.
        Ok(match get(block, 0xc) {
            0 => get(&response, 0x1c),
            e => e,
        })
    }

    fn unload(&mut self) {
        if let Some((app, ..)) = self.running.take() {
            let _ = app.unload();
        }
    }

    fn load(&mut self) -> Result<(), TeeError> {
        if self.running.is_none() {
            let app = App::start(&self.tee, self.board.app, self.board.wide, || crate::image::find(self.firmware.as_deref(), self.board.app))?;
            let (memory, second) = (app.memory(BLOCK)?, app.memory(BLOCK)?);
            self.running = Some((app, memory, second));
        }
        Ok(())
    }
}

fn get(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn broken(e: impl std::fmt::Display) -> Failure {
    Failure::Broken(e.to_string())
}

fn refused(c: Command, e: u32) -> Failure {
    match e {
        NOT_CALIBRATED => Failure::Broken("the reader has no calibration".into()),
        FULL => Failure::Full,
        KNOWN => Failure::Known,
        e => Failure::Broken(format!("command {:#x}, {:#x}: error {e} of the application", c.0, c.1)),
    }
}

fn hint(e: u32) -> Hint {
    match e {
        1013 => Hint::Centre,
        1052 | 1096 => Hint::TooFast,
        // The same part once more.
        1047 => Hint::Lift,
        _ => Hint::Again,
    }
}

/// Whether another touch can mend it.
fn passing(e: u32) -> bool {
    matches!(e, NO_MATCH | USELESS | 1013 | 1014 | 1047 | 1052 | 1054 | 1066 | 1096 | 1101..=1105 | 1141 | 1145..=1148)
}

pub struct Under<S: Secure, W: Wiring, P: Panel> {
    secure: S,
    wiring: W,
    panel: P,
    passes: Arc<dyn Passes>,
    /// The finger of the last reading still lies there.
    resting: bool,
    lit: Duration,
}

impl<S: Secure, W: Wiring, P: Panel> Under<S, W, P> {
    pub fn new(secure: S, wiring: W, panel: P, passes: Arc<dyn Passes>) -> Self {
        Self { secure, wiring, panel, passes, resting: false, lit: LIT }
    }

    /// The answer of the application, without a meaning yet.
    fn raw(&mut self, c: Command, block: &mut [u8]) -> Result<u32, Failure> {
        self.secure.command(c, block).map_err(broken)
    }

    fn command(&mut self, c: Command, len: usize, fill: impl FnOnce(&mut [u8])) -> Result<Vec<u8>, Failure> {
        let mut b = vec![0; len];
        fill(&mut b);
        match self.raw(c, &mut b)? {
            0 => Ok(b),
            e => Err(refused(c, e)),
        }
    }

    /// Loads the application anew, resets the reader and starts both.
    fn start(&mut self) -> Result<(), Failure> {
        self.secure.unload();
        self.wiring.reset().map_err(broken)?;
        self.secure.load().map_err(broken)?;
        self.command(WAKE, 0x20, |_| {})?;
        self.command(FIND, 0x1c, |_| {})?;
        self.command(DETECT, 0x2c, |_| {})?;
        let mut found = self.command(INIT, 0x2d8, |_| {})?;
        self.command(CONFIGURE, 0x1d0, |b| b[0x20..].copy_from_slice(&found[0x20..0x1d0]))?;
        found.fill(0);
        self.command(START_ALGORITHM, 0xb4, |b| put(b, 0x24, 1))?;
        if let Some(k) = self.passes.key().map_err(broken)? {
            self.command(KEY, 0x11c, |b| b[HEAD..HEAD + k.0.len()].copy_from_slice(&k.0))?;
        }
        self.command(READY, 0x1c, |_| {})?;
        self.command(SCREEN_ON, 0x24, |b| put(b, 0x1c, 1)).map(|_| ())
    }

    /// A picture; the answer of the application is given back.
    fn picture(&mut self, again: u32, what_for: u32) -> Result<u32, Failure> {
        let mut b = [0; 0x28];
        put(&mut b, 0x1c, again);
        put(&mut b, 0x20, what_for);
        self.raw(PICTURE, &mut b)
    }

    /// Makes the reader ready. After a start that took pictures the first one of the next start
    /// comes torn: that is seen here, not at the first touch.
    pub fn prepare(&mut self) -> Result<(), Failure> {
        self.wiring.on().map_err(broken)?;
        for _ in 0..3 {
            self.start()?;
            match self.picture(0, COMPARING)? {
                TORN => {}
                0 => return self.command(SLEEP, 0x20, |_| {}).map(|_| ()),
                e => return Err(refused(PICTURE, e)),
            }
        }
        Err(refused(PICTURE, TORN))
    }

    /// Whose fingers count from now on.
    fn group(&mut self, person: u32) -> Result<(), Failure> {
        self.command(GROUP, 0x120, |b| {
            put(b, 0x1c, person);
            let path = format!("{FOLDER}/{person}");
            b[0x20..0x20 + path.len()].copy_from_slice(path.as_bytes());
        })
        .map(|_| ())
    }

    /// Waits for a finger that was not there at the last reading.
    fn touch(&mut self, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<(), Failure> {
        loop {
            if stop.load(Ordering::Acquire) {
                return Err(Failure::Stopped);
            }
            // While it lies there a wait would end at once.
            let there = self.panel.finger(if self.resting { Duration::ZERO } else { TICK }).map_err(broken)?;
            match (self.resting, there) {
                (false, true) => {
                    self.resting = true;
                    news(News::Down);
                    return Ok(());
                }
                (true, false) => {
                    self.resting = false;
                    news(News::Up);
                }
                (true, true) => std::thread::sleep(Duration::from_millis(20)),
                (false, false) => {}
            }
        }
    }

    /// A picture in the light of the spot, which never stays on.
    fn lit_picture(&mut self, again: u32, what_for: u32) -> Result<u32, Failure> {
        // Refused by a panel that is off: nothing can be seen then.
        if self.panel.light(true).is_err() {
            return Ok(USELESS);
        }
        std::thread::sleep(self.lit);
        let r = self.picture(again, what_for);
        self.panel.light(false).map_err(broken)?;
        r
    }

    /// Who lies there: a finger, or what was wrong with the last picture.
    fn who(&mut self, person: u32) -> Result<Result<u32, u32>, Failure> {
        self.command(WAKE, 0x20, |_| {})?;
        let mut last = NO_MATCH;
        for again in 0..TRIES {
            if again > 0 && !self.panel.finger(Duration::ZERO).map_err(broken)? {
                break;
            }
            let mut b = [0; 0xc4];
            last = self.lit_picture(again, COMPARING)?;
            if last == 0 {
                put(&mut b, 0x1c, again);
                put(&mut b, TOKEN_KIND, 2u32.swap_bytes());
                last = self.raw(COMPARE, &mut b)?;
            }
            let (group, finger) = (get(&b, 0x2c), get(&b, 0x30));
            if last == 0 && group == person && finger != 0 {
                // It may learn from the picture. A failure of that changes nothing about the finger.
                let mut l = [0; 0x30];
                for (to, from) in [(0x1c, 0x1c), (0x20, 0x28), (0x24, 0x2c), (0x28, 0x30)] {
                    put(&mut l, to, get(&b, from));
                }
                if let Err(e) = self.raw(LEARN, &mut l) {
                    eprintln!("fingerprint: {e}");
                }
                self.over(0, finger, again)?;
                return Ok(Ok(finger));
            }
            // Success without a finger of this person is no success.
            last = if last == 0 { NO_MATCH } else { last };
            if !matches!(last, NO_MATCH | USELESS | 1066 | 1104 | 1105) {
                break;
            }
        }
        self.over(last, 0, 0)?;
        Ok(Err(last))
    }

    /// Compares one picture without waiting for a finger: the light, the calibration and the
    /// algorithm at work. The answer of the application is given back: 1004 for a person without
    /// fingers, whatever is in the picture; 1060 without a calibration.
    pub fn trial(&mut self, person: u32) -> Result<u32, Failure> {
        self.group(person)?;
        self.command(AUTHENTICATE, 0x30, |b| put(b, 0x1c, person))?;
        self.command(WAKE, 0x20, |_| {})?;
        self.panel.light(true).map_err(|e| Failure::Broken(format!("the light: {e}; is the screen on?")))?;
        let e = match self.lit_picture(0, COMPARING)? {
            0 => {
                let mut b = [0; 0xc4];
                put(&mut b, TOKEN_KIND, 2u32.swap_bytes());
                self.raw(COMPARE, &mut b)?
            }
            e => e,
        };
        self.over(e, 0, 0)?;
        Ok(e)
    }

    /// Tells the application how a comparison ended, and lets the reader sleep.
    fn over(&mut self, error: u32, finger: u32, again: u32) -> Result<(), Failure> {
        let mut b = [0; 0x30];
        for (at, v) in [(0x1c, error), (0x20, finger), (0x24, again)] {
            put(&mut b, at, v);
        }
        self.raw(VERDICT, &mut b)?;
        self.raw(END, &mut [0; 0x1c])?;
        self.raw(SLEEP, &mut [0; 0x20]).map(|_| ())
    }

    fn cancel(&mut self) {
        let _ = self.raw(CANCEL, &mut [0; 0x1c]);
        let _ = self.raw(SLEEP, &mut [0; 0x20]);
    }

    /// The touches that make up a new finger.
    fn collect(&mut self, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<(u32, u32), Failure> {
        loop {
            self.touch(stop, news)?;
            self.command(WAKE, 0x20, |_| {})?;
            let mut b = [0; 0x30];
            let e = match self.lit_picture(0, ADDING)? {
                0 => self.raw(ADD, &mut b)?,
                e => e,
            };
            match e {
                0 => {
                    let (group, finger, left) = (get(&b, 0x1c), get(&b, 0x20), get(&b, 0x28) & 0xffff);
                    if left == 0 && finger != 0 {
                        return Ok((group, finger));
                    }
                    news(News::Stage);
                }
                e if passing(e) => news(News::Hint(hint(e))),
                e => return Err(refused(ADD, e)),
            }
            self.command(SLEEP, 0x20, |_| {})?;
        }
    }
}

/// What a picture is for.
const ADDING: u32 = 1;
const COMPARING: u32 = 2;

impl<S: Secure, W: Wiring, P: Panel> Sensor for Under<S, W, P> {
    fn verify(&mut self, person: u32, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<Option<u32>, Failure> {
        let mut torn = 0;
        loop {
            self.group(person)?;
            self.command(AUTHENTICATE, 0x30, |b| put(b, 0x1c, person))?;
            if let Err(e) = self.touch(stop, news) {
                self.cancel();
                return Err(e);
            }
            match self.who(person)? {
                Ok(finger) => return Ok(Some(finger)),
                Err(NO_MATCH | NOT_ALIVE) => return Ok(None),
                // Not the finger's fault: the same touch counts again.
                Err(TORN) if torn == 0 => {
                    torn += 1;
                    self.prepare()?;
                    self.resting = false;
                }
                Err(e) if passing(e) => news(News::Hint(hint(e))),
                Err(e) => return Err(refused(COMPARE, e)),
            }
        }
    }

    fn enroll(&mut self, person: u32, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<u32, Failure> {
        self.passes.available().map_err(Failure::Blocked)?;
        self.group(person)?;
        let b = self.command(PRE_ENROLL, 0x28, |_| {})?;
        let challenge = u64::from(get(&b, 0x20)) | u64::from(get(&b, 0x24)) << 32;
        // The password check writes to a storage that wears out: not for somebody who has gone.
        if stop.load(Ordering::Acquire) {
            let _ = self.raw(POST_ENROLL, &mut [0; 0x1c]);
            return Err(Failure::Stopped);
        }
        let pass = self.passes.pass(challenge).map_err(Failure::Blocked)?;
        let mut b = vec![0; 0x6c];
        put(&mut b, 0x1c, person);
        b[0x21..0x21 + TOKEN_LEN].copy_from_slice(&pass);
        match self.raw(ENROLL, &mut b)? {
            0 => {}
            1057..=1059 | 1142 => return Err(Failure::Blocked("the secure world does not accept the permission to add a finger".into())),
            e => return Err(refused(ENROLL, e)),
        }
        let finger = match self.collect(stop, news) {
            Ok((group, finger)) => self
                .command(SAVE, 0x24, |b| {
                    put(b, 0x1c, group);
                    put(b, 0x20, finger);
                })
                .map(|_| finger),
            Err(e) => {
                self.cancel();
                Err(e)
            }
        };
        let _ = self.raw(POST_ENROLL, &mut [0; 0x1c]);
        let _ = self.raw(SLEEP, &mut [0; 0x20]);
        finger
    }

    fn remove(&mut self, person: u32, finger: u32) -> Result<(), Failure> {
        // 0 would mean all fingers.
        if finger == 0 {
            return Err(Failure::Broken("no such finger".into()));
        }
        self.group(person)?;
        self.command(REMOVE, 0x78, |b| {
            put(b, 0x1c, person);
            put(b, 0x20, finger);
        })
        .map(|_| ())
    }
}

impl<S: Secure, W: Wiring, P: Panel> Drop for Under<S, W, P> {
    fn drop(&mut self) {
        let _ = self.panel.light(false);
        self.secure.unload();
        self.wiring.off();
    }
}

/// Keeps this thread, and those it starts, off the slowest cores. For every request QTEE maps the
/// memory of the application, which takes a slow core a quarter of a second.
fn fast() {
    // Not `cpu_capacity`: device trees without the numbers for it make all cores alike.
    let speed = |n: usize| -> Option<u32> {
        std::fs::read_to_string(format!("/sys/devices/system/cpu/cpu{n}/cpufreq/cpuinfo_max_freq")).ok()?.trim().parse().ok()
    };
    let cores: Vec<(usize, u32)> = (0..64).map_while(|n| speed(n).map(|s| (n, s))).collect();
    let Some(slowest) = cores.iter().map(|c| c.1).min() else { return };
    // SAFETY: a set of bits, for which all zero is valid; the numbers are below its size.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        cores.iter().filter(|c| c.1 > slowest).for_each(|c| libc::CPU_SET(c.0, &mut set));
        // Cores that are all alike leave the set empty, which the kernel refuses: nothing changes.
        libc::sched_setaffinity(0, size_of_val(&set), &set);
    }
}

/// The reader of a [`Board`] that has it under the screen.
pub struct ScreenReader {
    pub board: &'static Board,
    pub spot: &'static Spot,
    pub firmware: Option<PathBuf>,
    pub passes: Arc<dyn Passes>,
    pub files: Option<(PathBuf, files::Log)>,
}

impl ScreenReader {
    /// The reader, ready for a finger. `step` hears what is done.
    pub fn start(&self, step: &mut dyn FnMut(&str)) -> Result<Under<Goodix, Lines, Screen>, Failure> {
        let others = crate::app::others();
        if !others.is_empty() {
            return Err(Failure::Broken(format!("the secure world is in use by {}", others.join(", "))));
        }
        fast();
        let lines = Lines::open(self.board).map_err(broken)?;
        let panel = Screen::open(self.spot).map_err(broken)?;
        step("reset line, touch screen and spot found");
        let tee = Tee::open().map_err(broken)?;
        step("QTEE answers");
        let files = crate::side::serve_files(self.board, &tee, self.files.as_ref(), step)?;
        let secure = Goodix { board: self.board, firmware: self.firmware.clone(), tee, running: None, sequence: 0, _files: files };
        let mut under = Under::new(secure, lines, panel, self.passes.clone());
        under.prepare()?;
        step("application runs, reader started, first picture taken without a finger");
        Ok(under)
    }
}

impl Reader for ScreenReader {
    fn name(&self) -> String {
        self.board.reader.into()
    }

    fn place(&self) -> &'static str {
        "screen"
    }

    fn can_enroll(&self) -> Result<(), String> {
        self.passes.available()
    }

    fn prove(&self, login: &str, password: Secret) {
        self.passes.prove(login, password);
    }

    fn proved(&self, login: &str) -> bool {
        self.passes.proved(login)
    }

    fn stages(&self) -> u32 {
        20
    }

    fn open(&self) -> Result<Box<dyn Sensor>, Failure> {
        Ok(Box::new(self.start(&mut |_| {})?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::side::NoPasses;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    type Step = (Command, u32, Box<dyn Fn(&mut [u8]) + Send>);

    #[derive(Default)]
    struct Script {
        steps: VecDeque<Step>,
        seen: Arc<Mutex<Vec<Command>>>,
    }

    impl Script {
        fn then(mut self, c: Command, result: u32, f: impl Fn(&mut [u8]) + Send + 'static) -> Self {
            self.steps.push_back((c, result, Box::new(f)));
            self
        }
        fn all(self, cs: &[Command]) -> Self {
            cs.iter().fold(self, |s, c| s.then(*c, 0, |_| {}))
        }
        /// Up to the picture without a finger.
        fn start(self) -> Self {
            self.all(&[WAKE, FIND, DETECT])
                .then(INIT, 0, |b| b[0x20..0x1d0].fill(5))
                .then(CONFIGURE, 0, |b| assert!(b.len() == 0x1d0 && b[0x20..].iter().all(|b| *b == 5)))
                .all(&[START_ALGORITHM, READY, SCREEN_ON])
        }
    }

    impl Secure for Script {
        fn command(&mut self, c: Command, block: &mut [u8]) -> Result<u32, TeeError> {
            self.seen.lock().unwrap().push(c);
            let Some((want, result, f)) = self.steps.pop_front() else { panic!("{c:x?} is not expected") };
            assert_eq!(c, want);
            f(block);
            Ok(result)
        }
        fn unload(&mut self) {}
        fn load(&mut self) -> Result<(), TeeError> {
            Ok(())
        }
    }

    impl Drop for Script {
        fn drop(&mut self) {
            assert!(std::thread::panicking() || self.steps.is_empty(), "{} more expected", self.steps.len());
        }
    }

    struct Wires;
    impl Wiring for Wires {
        fn on(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn off(&mut self) {}
        fn reset(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn interrupt(&mut self, _: Duration) -> std::io::Result<bool> {
            Ok(false)
        }
    }

    /// Whether the finger is there, at each question; the last holds. And the light: now, and how often.
    #[derive(Clone)]
    struct Glass(Arc<Mutex<(VecDeque<bool>, bool, u32)>>);
    impl Panel for Glass {
        fn light(&mut self, on: bool) -> std::io::Result<()> {
            let mut g = self.0.lock().unwrap();
            g.2 += u32::from(on && !g.1);
            g.1 = on;
            Ok(())
        }
        fn finger(&mut self, _: Duration) -> std::io::Result<bool> {
            let mut g = self.0.lock().unwrap();
            assert!(!g.1, "nobody waits in the light");
            Ok(if g.0.len() > 1 { g.0.pop_front().unwrap() } else { g.0[0] })
        }
    }

    struct Signed;
    impl Passes for Signed {
        fn available(&self) -> Result<(), String> {
            Ok(())
        }
        fn pass(&self, challenge: u64) -> Result<[u8; TOKEN_LEN], String> {
            let mut p = [7; TOKEN_LEN];
            p[1..9].copy_from_slice(&challenge.to_le_bytes());
            Ok(p)
        }
    }

    fn under(s: Script, finger: &[bool], p: impl Passes + 'static) -> (Under<Script, Wires, Glass>, Glass) {
        let g = Glass(Arc::new(Mutex::new((finger.iter().copied().collect(), false, 0))));
        let mut u = Under::new(s, Wires, g.clone(), Arc::new(p));
        u.lit = Duration::ZERO;
        (u, g)
    }

    fn finger(person: u32, finger: u32) -> impl Fn(&mut [u8]) + Send {
        move |b| {
            assert_eq!((b.len(), get(b, 0x55)), (0xc4, 0x200_0000));
            put(b, 0x2c, person);
            put(b, 0x30, finger);
        }
    }

    #[test]
    fn request_layout() {
        let r = request(3, 0x28);
        assert_eq!([get(&r, 0), get(&r, 4), get(&r, 8), get(&r, 0x20), get(&r, 0x24)], [0, 0x28, 3, 0, 4 << 20]);
    }

    #[test]
    fn a_torn_picture_means_a_new_start() {
        let s = Script::default().start().then(PICTURE, TORN, |_| {}).start().all(&[PICTURE, SLEEP]);
        under(s, &[false], NoPasses).0.prepare().unwrap();
        let s = (0..3).fold(Script::default(), |s, _| s.start().then(PICTURE, TORN, |_| {}));
        assert!(matches!(under(s, &[false], NoPasses).0.prepare(), Err(Failure::Broken(_))));
    }

    #[test]
    fn verifies_at_the_second_picture() {
        let s = Script::default()
            .then(GROUP, 0, |b| assert!(get(b, 0x1c) == 4 && b[0x20..].starts_with(b"/var/lib/")))
            .all(&[AUTHENTICATE, WAKE, PICTURE])
            .then(COMPARE, NO_MATCH, |_| {})
            .then(PICTURE, 0, |b| assert_eq!((get(b, 0x1c), get(b, 0x20)), (1, 2)))
            .then(COMPARE, 0, finger(4, 77))
            .then(LEARN, 0, |b| assert_eq!((get(b, 0x24), get(b, 0x28)), (4, 77)))
            .then(VERDICT, 0, |b| assert_eq!((get(b, 0x1c), get(b, 0x20), get(b, 0x24)), (0, 77, 1)))
            .all(&[END, SLEEP]);
        let (mut u, g) = under(s, &[false, true], NoPasses);
        let mut news = Vec::new();
        assert_eq!(u.verify(4, &AtomicBool::new(false), &mut |n| news.push(n)), Ok(Some(77)));
        assert_eq!(news, [News::Down]);
        let g = g.0.lock().unwrap();
        assert_eq!((g.1, g.2), (false, 2));
    }

    #[test]
    fn a_stranger_and_a_finger_of_somebody_else() {
        for (result, person, number) in [(NO_MATCH, 1, 77), (0, 2, 77), (0, 1, 0)] {
            let s = Script::default()
                .all(&[GROUP, AUTHENTICATE, WAKE, PICTURE])
                .then(COMPARE, result, finger(person, number))
                .then(VERDICT, 0, |b| assert_eq!(get(b, 0x1c), NO_MATCH))
                .all(&[END, SLEEP]);
            // Lifted after the first picture.
            let (mut u, _) = under(s, &[true, false], NoPasses);
            assert_eq!(u.verify(1, &AtomicBool::new(false), &mut |_| {}), Ok(None));
        }
    }

    #[test]
    fn a_resting_finger_is_read_once() {
        let once = |s: Script| s.all(&[GROUP, AUTHENTICATE, WAKE, PICTURE]).then(COMPARE, 1103, |_| {}).all(&[VERDICT, END, SLEEP]);
        let s = once(once(Script::default())).all(&[GROUP, AUTHENTICATE, CANCEL, SLEEP]);
        let (mut u, _) = under(s, &[true, true, true, false, true, false], NoPasses);
        let (stop, mut news) = (AtomicBool::new(false), Vec::new());
        let r = u.verify(1, &stop, &mut |n| {
            news.push(n);
            stop.store(news.len() == 6, Ordering::Release);
        });
        let again = News::Hint(Hint::Again);
        assert_eq!((r, news), (Err(Failure::Stopped), vec![News::Down, again, News::Up, News::Down, again, News::Up]));
    }

    #[test]
    fn torn_while_comparing() {
        let s = Script::default()
            .all(&[GROUP, AUTHENTICATE, WAKE])
            .then(PICTURE, TORN, |_| {})
            .all(&[VERDICT, END, SLEEP])
            .start()
            .all(&[PICTURE, SLEEP, GROUP, AUTHENTICATE, WAKE, PICTURE])
            .then(COMPARE, 0, finger(1, 9))
            .all(&[LEARN, VERDICT, END, SLEEP]);
        assert_eq!(under(s, &[true], NoPasses).0.verify(1, &AtomicBool::new(false), &mut |_| {}), Ok(Some(9)));
    }

    #[test]
    fn adds_a_finger() {
        let add = |s: Script, result, left| {
            s.all(&[WAKE]).then(PICTURE, 0, |b| assert_eq!(get(b, 0x20), 1)).then(ADD, result, move |b| {
                put(b, 0x1c, 2);
                put(b, 0x20, 9);
                put(b, 0x28, left);
            })
        };
        let s = Script::default().all(&[GROUP]).then(PRE_ENROLL, 0, |b| put(b, 0x20, 0x1234)).then(ENROLL, 0, |b| {
            assert_eq!((b.len(), get(b, 0x1c), b[0x20], b[0x21]), (0x6c, 2, 0, 7));
            assert_eq!(b[0x22..0x26], 0x1234u32.to_le_bytes());
        });
        let s = add(add(s, 0, 1).all(&[SLEEP]), 1047, 1).all(&[SLEEP]);
        let s = add(s, 0, 0).then(SAVE, 0, |b| assert_eq!((get(b, 0x1c), get(b, 0x20)), (2, 9))).all(&[POST_ENROLL, SLEEP]);
        let mut news = Vec::new();
        let (mut u, g) = under(s, &[true, false, true, false, true], Signed);
        assert_eq!(u.enroll(2, &AtomicBool::new(false), &mut |n| news.push(n)), Ok(9));
        assert_eq!(news, [News::Down, News::Stage, News::Up, News::Down, News::Hint(Hint::Lift), News::Up, News::Down]);
        assert!(!g.0.lock().unwrap().1);
    }

    #[test]
    fn no_finger_without_a_permission() {
        let (mut u, _) = under(Script::default(), &[true], NoPasses);
        assert!(matches!(u.enroll(1, &AtomicBool::new(false), &mut |_| {}), Err(Failure::Blocked(_))));
        assert!(matches!(u.remove(1, 0), Err(Failure::Broken(_))));
        let s = Script::default().all(&[GROUP, PRE_ENROLL]).then(ENROLL, 1058, |_| {});
        assert!(matches!(under(s, &[true], Signed).0.enroll(1, &AtomicBool::new(false), &mut |_| {}), Err(Failure::Blocked(_))));
    }

    /// The person gives up while the password is checked.
    struct Leaves(Arc<AtomicBool>);
    impl Passes for Leaves {
        fn available(&self) -> Result<(), String> {
            Ok(())
        }
        fn pass(&self, challenge: u64) -> Result<[u8; TOKEN_LEN], String> {
            assert!(!self.0.swap(true, Ordering::AcqRel), "no password check after the end");
            Signed.pass(challenge)
        }
    }

    #[test]
    fn called_off() {
        let stop = Arc::new(AtomicBool::new(false));
        let s = Script::default().all(&[GROUP, PRE_ENROLL, ENROLL, CANCEL, SLEEP, POST_ENROLL, SLEEP]);
        assert_eq!(under(s, &[true], Leaves(stop.clone())).0.enroll(1, &stop, &mut |_| {}), Err(Failure::Stopped));
        // Before the password was checked: it is not.
        let s = Script::default().all(&[GROUP, PRE_ENROLL, POST_ENROLL]);
        assert_eq!(under(s, &[true], Leaves(stop.clone())).0.enroll(1, &stop, &mut |_| {}), Err(Failure::Stopped));
    }

    #[test]
    fn a_finger_that_is_known() {
        let s = Script::default().all(&[GROUP, PRE_ENROLL, ENROLL, WAKE, PICTURE]).then(ADD, KNOWN, |_| {}).all(&[CANCEL, SLEEP, POST_ENROLL, SLEEP]);
        assert_eq!(under(s, &[true], Signed).0.enroll(1, &AtomicBool::new(false), &mut |_| {}), Err(Failure::Known));
    }
}
