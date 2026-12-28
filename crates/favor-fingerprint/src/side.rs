//! Goodix readers in a power button, through the application in the secure world.
//!
//! A command is a block of memory the application reads and fills in. Its first 0x6c bytes are
//! common to all commands; the offsets below are those of the block.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::app::App;
use crate::board::Board;
use crate::files;
use crate::keymaster::{Secret, TOKEN_LEN};
use crate::lines::{Lines, Wiring};
use crate::listen::listen;
use crate::sensor::{Failure, Hint, News, Reader, Sensor};
use crate::tee::{Memory, Object, Tee, TeeError};

pub const DETECT: u32 = 0x3e8;
pub const INIT: u32 = 0x3e9;
pub const EXIT: u32 = 0x3ea;
pub const READY: u32 = 0x3ed;
pub const PRE_ENROLL: u32 = 0x3ee;
pub const ENROLL: u32 = 0x3ef;
pub const POST_ENROLL: u32 = 0x3f0;
pub const CANCEL: u32 = 0x3f1;
pub const AUTHENTICATE: u32 = 0x3f2;
pub const SAVE: u32 = 0x3f4;
pub const REMOVE: u32 = 0x3f5;
pub const GROUP: u32 = 0x3f6;
const NUMBER: u32 = 0x3f3;
const NEW_NUMBER: u32 = 0x45a;
pub const INTERRUPT: u32 = 0x3f8;
/// The key of the permissions, for the part of the application that works with other ones.
pub const KEY: u32 = 0x6d;
/// A piece of something larger, which is a command of its own when it is whole.
const PIECE: u32 = 0x459;
const MODEL: u32 = 0x457;
const PIECE_SIZE: usize = 0x7_cf9c;

const NO_MATCH: u32 = 0x3ee;
const FAKE: u32 = 0x45f;
const ONCE_MORE: u32 = 0x428;

/// Where the application thinks it keeps the fingers of a person ([`crate::files`]).
pub(crate) const FOLDER: &str = "/var/lib/fprint/goodix";
/// Room for the largest command.
const BLOCK: usize = 0x80000;
const INTERRUPT_LEN: usize = 0xd134;
/// The application behind a request: a command block in, its result and the block out.
pub trait Secure: Send {
    fn command(&mut self, command: u32, block: &mut [u8]) -> Result<u32, TeeError>;
}

/// Permissions to add a finger. They are signed by the secure world after it has checked the
/// password of the person, and the application for the reader checks the signature.
pub trait Passes: Send + Sync {
    fn available(&self) -> Result<(), String>;
    /// The key the application checks permissions with, readable only by it. None: it gets none.
    fn key(&self) -> Result<Option<Secret>, String> {
        Ok(None)
    }
    /// The password of `login`, for the fingers added in the next minutes.
    fn prove(&self, _login: &str, _password: Secret) {}
    fn proved(&self, _login: &str) -> bool {
        false
    }
    fn pass(&self, challenge: u64) -> Result<[u8; TOKEN_LEN], String>;
}

/// This system has nothing that can sign one.
pub struct NoPasses;

const NO_PASS: &str = "adding a finger needs a permission signed by the password check of the secure world \
                       (gatekeeper), which this system does not have";

impl Passes for NoPasses {
    fn available(&self) -> Result<(), String> {
        Err(NO_PASS.into())
    }

    fn pass(&self, _: u64) -> Result<[u8; TOKEN_LEN], String> {
        Err(NO_PASS.into())
    }
}

/// The real application.
pub struct Goodix {
    app: App,
    memory: Memory,
    sequence: u32,
    /// Files for the application; they stay until it is unloaded.
    _files: Vec<Object>,
}

impl Goodix {
    pub fn new(app: App, files: Vec<Object>) -> Result<Self, TeeError> {
        let memory = app.memory(BLOCK + 0x100)?;
        Ok(Self { app, memory, sequence: 0, _files: files })
    }
}

/// The request around a command block. The address of the block, at 0, is written by QTEE.
fn request(sequence: u32, command: u32, len: usize) -> [u8; 0x80] {
    let mut r = [0; 0x80];
    put(&mut r, 0x08, sequence);
    // 1 for ordinary commands, 2 for other applications, 3 for tests of the factory.
    put(&mut r, 0x0c, if command == KEY { 2 } else { 1 });
    put(&mut r, 0x20, command);
    put(&mut r, 0x24, len as u32);
    r
}

impl Secure for Goodix {
    fn command(&mut self, command: u32, block: &mut [u8]) -> Result<u32, TeeError> {
        if block.len() > BLOCK {
            return Err(TeeError::Answer("command size"));
        }
        self.sequence += 1;
        // Zeros behind it: every command wipes what it used.
        self.memory.write(0, block);
        let mut r = request(self.sequence, command, block.len());
        let mut response = [0; 0x40];
        let sent = self.app.request(&mut r, &mut response, &[(0, &self.memory)]);
        if sent.is_ok() {
            self.memory.read(0, block);
        }
        self.memory.clear(block.len());
        sent?;
        match get(&response, 4) {
            0 => Ok(get(&response, 0)),
            e => Err(TeeError::Other(format!("the application did not accept the request: error {e}"))),
        }
    }
}

fn get(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// What the reader says of itself. Its serial number and factory data are never taken out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chip {
    pub kind: u32,
    pub series: u32,
    pub fingers: u32,
    /// Tables the application waits for: of living fingers, in the second form of the chip or
    /// the first, and of palms.
    pub live: bool,
    pub second: bool,
    pub palm: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Matrix {
    pub rows: u32,
    pub columns: u32,
    pub factory_data: bool,
    pub application: u8,
}

pub struct Side<S: Secure, W: Wiring> {
    secure: S,
    wiring: W,
    passes: Arc<dyn Passes>,
    started: bool,
    keyed: bool,
    chip: Option<Chip>,
    /// The library with the tables for the application.
    library: Option<Arc<Vec<u8>>>,
}

fn number(b: &[u8]) -> [u8; 8] {
    std::array::from_fn(|n| b[0x70 + n])
}

fn broken(e: impl std::fmt::Display) -> Failure {
    Failure::Broken(e.to_string())
}

/// One interrupt, as far as the caller is concerned.
#[derive(Debug, PartialEq, Eq)]
enum Reading {
    Nothing,
    /// An image was compared or added.
    Image { result: u32, finger: u32, left: u32 },
}

impl<S: Secure, W: Wiring> Side<S, W> {
    /// Switches the reader on.
    pub fn new(secure: S, mut wiring: W, passes: Arc<dyn Passes>) -> Result<Self, Failure> {
        wiring.on().map_err(broken)?;
        Ok(Self { secure, wiring, passes, started: false, keyed: false, chip: None, library: None })
    }

    /// The result of the application, without a meaning yet.
    fn raw(&mut self, command: u32, block: &mut [u8]) -> Result<u32, Failure> {
        self.secure.command(command, block).map_err(broken)
    }

    fn command(&mut self, command: u32, len: usize, fill: impl FnOnce(&mut [u8])) -> Result<Vec<u8>, Failure> {
        let mut b = vec![0; len];
        fill(&mut b);
        match self.raw(command, &mut b)? {
            0 => Ok(b),
            e => Err(Failure::Broken(format!("command {command:#x}: error {e:#x} of the application"))),
        }
    }

    pub fn detect(&mut self) -> Result<Chip, Failure> {
        let mut tries = 4u32;
        loop {
            let last = match self.command(DETECT, 0x280, |b| put(b, 0x278, tries)) {
                Ok(b) => {
                    self.started = true;
                    let c = Chip {
                        kind: get(&b, 0x70),
                        series: get(&b, 0x74),
                        fingers: get(&b, 0x7c),
                        live: b[0x20d] != 0,
                        second: b[0x212] != 0,
                        palm: get(&b, 0x1ec) != 0,
                    };
                    self.chip = Some(c);
                    return Ok(c);
                }
                Err(e) => e,
            };
            tries -= 1;
            if tries == 0 {
                return Err(last);
            }
            self.wiring.reset().map_err(broken)?;
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn init(&mut self) -> Result<Matrix, Failure> {
        let mut b = self.command(INIT, 0x168, |_| {})?;
        let m = Matrix { rows: get(&b, 0x70), columns: get(&b, 0x74), factory_data: b[0x164] != 0, application: b[0x165] };
        // The factory data of this very chip is in there too.
        b.fill(0);
        Ok(m)
    }

    /// Hands the application one of its tables, in pieces.
    fn model(&mut self, whole: &[u8]) -> Result<(), Failure> {
        for (n, piece) in whole.chunks(PIECE_SIZE).enumerate() {
            self.command(PIECE, 0x7_d014, |b| {
                b[0x6c..0x6c + piece.len()].copy_from_slice(piece);
                b[0x7_d008] = n as u8;
                put(b, 0x7_d00c, whole.len() as u32);
                put(b, 0x7_d010, MODEL);
            })?;
        }
        Ok(())
    }

    /// Starts the algorithms.
    pub fn ready(&mut self) -> Result<(), Failure> {
        if let (Some(l), Some(c)) = (self.library.clone(), self.chip) {
            for m in crate::models::blocks(&l, &c).map_err(broken)? {
                self.model(&m)?;
            }
        }
        self.command(READY, 0x74, |_| {}).map(|_| ())
    }

    pub fn exit(&mut self) -> Result<(), Failure> {
        self.started = false;
        self.command(EXIT, 0x6c, |_| {}).map(|_| ())
    }

    /// Gives the application the key of the permissions. It signs with it too: what it found.
    pub fn key(&mut self) -> Result<(), Failure> {
        if self.keyed {
            return Ok(());
        }
        if let Some(mut k) = self.passes.key().map_err(broken)? {
            match self.raw(KEY, &mut k.0)? {
                0 => {}
                e => return Err(Failure::Broken(format!("key of the permissions: error {e:#x} of the application"))),
            }
        }
        self.keyed = true;
        Ok(())
    }

    /// Whose fingers count from now on.
    fn group(&mut self, person: u32) -> Result<(), Failure> {
        self.command(GROUP, 0x270, |b| {
            put(b, 0x6c, person);
            let path = format!("{FOLDER}/{person}");
            b[0x70..0x70 + path.len()].copy_from_slice(path.as_bytes());
        })
        .map(|_| ())
    }

    /// Has the application make a new number for the fingers of `person` and keep it: what it
    /// stores without a finger. Any old number is void, so only for a person without fingers.
    pub fn new_number(&mut self, person: u32) -> Result<[u8; 8], Failure> {
        self.group(person)?;
        let b = self.command(NEW_NUMBER, 0x80, |b| put(b, 0x78, person))?;
        Ok(number(&b))
    }

    /// The number the application knows for `person`: a random one if it has kept none.
    pub fn number(&mut self, person: u32) -> Result<[u8; 8], Failure> {
        self.group(person)?;
        self.command(NUMBER, 0x78, |_| {}).map(|b| number(&b))
    }

    /// Serves one interrupt.
    fn reading(&mut self, news: &mut dyn FnMut(News)) -> Result<Reading, Failure> {
        let mut b = vec![0; INTERRUPT_LEN];
        put(&mut b, 0x98, 1);
        put(&mut b, 0xa8, 0x200);
        // The kind of token the application fills in here is «fingerprint», big-endian.
        put(&mut b, 0x2c5, 2u32.swap_bytes());
        let mut out = Reading::Nothing;
        for _ in 0..32 {
            let result = self.raw(INTERRUPT, &mut b)?;
            let (what, step) = (get(&b, 0x6c), get(&b, 0x98));
            let bit = |n: u32| what >> n & 1 != 0;
            if bit(1) {
                news(News::Down);
            }
            if bit(7) && result != ONCE_MORE {
                out = Reading::Image { result, finger: get(&b, 0x84), left: get(&b, 0x88) & 0xffff };
            }
            if bit(2) {
                news(News::Up);
            }
            if bit(0x11) || bit(0x13) {
                self.wiring.off();
                return Err(Failure::Broken("the application asked to switch the reader off".into()));
            }
            if bit(0xb) || bit(0x10) || bit(0x12) {
                self.wiring.reset().map_err(broken)?;
            }
            match (result, step) {
                (ONCE_MORE, _) => put(&mut b, 0x98, 2),
                (0, 2 | 4 | 5) => {}
                (0, _) => break,
                _ if bit(7) => break,
                (e, _) => return Err(Failure::Broken(format!("interrupt: error {e:#x} of the application"))),
            }
        }
        b.fill(0);
        Ok(out)
    }

    /// Waits for the next image: the result, the finger and the readings left.
    fn image(&mut self, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<(u32, u32, u32), Failure> {
        loop {
            if stop.load(Ordering::Acquire) {
                let _ = self.command(CANCEL, 0x70, |_| {});
                return Err(Failure::Stopped);
            }
            if !self.wiring.interrupt(Duration::from_millis(200)).map_err(broken)? {
                continue;
            }
            if let Reading::Image { result, finger, left } = self.reading(news)? {
                return Ok((result, finger, left));
            }
        }
    }
}

fn hint(result: u32) -> Hint {
    match result {
        0x3f3 | 0x424 => Hint::Centre,
        0x3f5 => Hint::TooFast,
        // Too much of what is known already: not an early lift.
        0x415 => Hint::Lift,
        _ => Hint::Again,
    }
}

impl<S: Secure, W: Wiring> Sensor for Side<S, W> {
    fn verify(&mut self, person: u32, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<Option<u32>, Failure> {
        self.key()?;
        self.group(person)?;
        self.command(AUTHENTICATE, 0x80, |b| {
            put(b, 0x6c, person);
            put(b, 0x78, u32::MAX);
        })?;
        loop {
            match self.image(stop, news)? {
                (0, finger, _) if finger != 0 => return Ok(Some(finger)),
                (NO_MATCH | FAKE, ..) => return Ok(None),
                (e, ..) => news(News::Hint(hint(e))),
            }
        }
    }

    fn enroll(&mut self, person: u32, stop: &AtomicBool, news: &mut dyn FnMut(News)) -> Result<u32, Failure> {
        self.passes.available().map_err(Failure::Blocked)?;
        self.key()?;
        self.group(person)?;
        let b = self.command(PRE_ENROLL, 0x78, |_| {})?;
        let challenge = u64::from(get(&b, 0x70)) | u64::from(get(&b, 0x74)) << 32;
        // The password check writes to a storage that wears out: not for somebody who has gone.
        if stop.load(Ordering::Acquire) {
            let _ = self.command(POST_ENROLL, 0x6c, |_| {});
            return Err(Failure::Stopped);
        }
        let pass = self.passes.pass(challenge).map_err(Failure::Blocked)?;
        let mut b = vec![0; 0xbc];
        put(&mut b, 0x6c, person);
        b[0x76..0x76 + TOKEN_LEN].copy_from_slice(&pass);
        match self.raw(ENROLL, &mut b)? {
            0 => {}
            0x41f..=0x421 => return Err(Failure::Blocked("the secure world does not accept the permission to add a finger".into())),
            e => return Err(Failure::Broken(format!("adding a finger: error {e:#x} of the application"))),
        }
        let mut before = u32::MAX;
        let finger = loop {
            match self.image(stop, news)? {
                (0, finger, 0) if finger != 0 => break finger,
                (0, _, left) => {
                    if left < before {
                        news(News::Stage);
                    }
                    before = left;
                }
                (e, ..) => news(News::Hint(hint(e))),
            }
        };
        self.command(SAVE, 0x78, |b| {
            put(b, 0x6c, person);
            put(b, 0x70, finger);
        })?;
        let _ = self.command(POST_ENROLL, 0x6c, |_| {});
        Ok(finger)
    }

    fn remove(&mut self, person: u32, finger: u32) -> Result<(), Failure> {
        // 0 would mean all fingers.
        if finger == 0 {
            return Err(Failure::Broken("no such finger".into()));
        }
        self.group(person)?;
        self.command(REMOVE, 0xcc, |b| {
            put(b, 0x6c, person);
            put(b, 0x70, finger);
        })
        .map(|_| ())
    }
}

impl<S: Secure, W: Wiring> Drop for Side<S, W> {
    fn drop(&mut self) {
        if self.started {
            let _ = self.exit();
        }
        self.wiring.off();
    }
}

/// Offers the secure world the files of its applications, with a copy of the calibration.
pub(crate) fn serve_files(board: &Board, tee: &Arc<Tee>, files: Option<&(PathBuf, files::Log)>, step: &mut dyn FnMut(&str)) -> Result<Vec<Object>, Failure> {
    let Some((root, log)) = files else { return Ok(Vec::new()) };
    if let Some(folder) = board.calibration {
        let n = crate::calibration::copy(root, folder).map_err(|e| Failure::Broken(format!("calibration: {e}")))?;
        step(if n.is_some() { "calibration copied" } else { "calibration: our copy" });
    }
    let serving = vec![
        listen(tee, files::WHOLE, files::WHOLE_BLOCK, files::Whole::new(root, log.clone())).map_err(broken)?,
        listen(tee, files::OPENED, files::OPENED_BLOCK, files::Opened::new(root, log.clone())).map_err(broken)?,
    ];
    step(&format!("files for the application in {}", root.display()));
    Ok(serving)
}

/// The reader of a [`Board`] that has it in the power button.
pub struct SideReader {
    pub board: &'static Board,
    pub firmware: Option<PathBuf>,
    pub passes: Arc<dyn Passes>,
    /// Where the application may keep files, and what it does with them. None: it may not.
    pub files: Option<(PathBuf, files::Log)>,
}

impl SideReader {
    /// The reader switched on, with nothing asked of it yet. `step` hears what is done.
    pub fn start(&self, step: &mut dyn FnMut(&str)) -> Result<Side<Goodix, Lines>, Failure> {
        let others = crate::app::others();
        if !others.is_empty() {
            return Err(Failure::Broken(format!("the secure world is in use by {}", others.join(", "))));
        }
        // Without a place for files the algorithms are not started.
        let library = match (self.board.models, &self.files) {
            (Some(path), Some(_)) => {
                let l = crate::models::library(path).map_err(|e| Failure::Broken(format!("odm/{path}: {e}")))?;
                step(&format!("odm/{path} read from the factory partition, {} bytes", l.len()));
                Some(l)
            }
            _ => None,
        };
        let lines = Lines::open(self.board).map_err(broken)?;
        step("supply switch, reset and interrupt lines found");
        let tee = Tee::open().map_err(broken)?;
        step("QTEE answers");
        let serving = serve_files(self.board, &tee, self.files.as_ref(), step)?;
        let app = App::start(&tee, self.board.app, self.board.wide, || {
            let image = crate::image::find(self.firmware.as_deref(), self.board.app)?;
            step(&format!("application read, {} bytes", image.len()));
            Ok(image)
        })
        .map_err(broken)?;
        step("application runs");
        let mut side = Side::new(Goodix::new(app, serving).map_err(broken)?, lines, self.passes.clone())?;
        side.library = library;
        step("reader switched on and reset");
        Ok(side)
    }
}

impl Reader for SideReader {
    fn name(&self) -> String {
        self.board.reader.into()
    }

    fn place(&self) -> &'static str {
        "button"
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
        let mut s = self.start(&mut |_| {})?;
        s.detect()?;
        s.init()?;
        s.ready()?;
        Ok(Box::new(s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    type Step = (u32, u32, Box<dyn Fn(&mut [u8]) + Send>);

    /// Answers the commands it expects, in order.
    #[derive(Default)]
    struct Script {
        steps: VecDeque<Step>,
        seen: Arc<Mutex<Vec<u32>>>,
    }

    impl Script {
        fn then(mut self, command: u32, result: u32, f: impl Fn(&mut [u8]) + Send + 'static) -> Self {
            self.steps.push_back((command, result, Box::new(f)));
            self
        }
    }

    impl Secure for Script {
        fn command(&mut self, command: u32, block: &mut [u8]) -> Result<u32, TeeError> {
            self.seen.lock().unwrap().push(command);
            let Some((c, result, f)) = self.steps.pop_front() else {
                assert!(matches!(command, EXIT | CANCEL), "{command:#x} is not expected");
                return Ok(0);
            };
            assert_eq!(command, c);
            f(block);
            Ok(result)
        }
    }

    #[derive(Default, Clone)]
    struct Wires(Arc<Mutex<(bool, u32)>>);

    impl Wiring for Wires {
        fn on(&mut self) -> std::io::Result<()> {
            self.0.lock().unwrap().0 = true;
            Ok(())
        }
        fn off(&mut self) {
            self.0.lock().unwrap().0 = false;
        }
        fn reset(&mut self) -> std::io::Result<()> {
            self.0.lock().unwrap().1 += 1;
            Ok(())
        }
        fn interrupt(&mut self, _: Duration) -> std::io::Result<bool> {
            Ok(true)
        }
    }

    struct Signed;
    impl Passes for Signed {
        fn available(&self) -> Result<(), String> {
            Ok(())
        }
        fn key(&self) -> Result<Option<Secret>, String> {
            Ok(Some(Secret(vec![3; 0x100])))
        }
        fn pass(&self, challenge: u64) -> Result<[u8; TOKEN_LEN], String> {
            let mut p = [7; TOKEN_LEN];
            p[1..9].copy_from_slice(&challenge.to_le_bytes());
            Ok(p)
        }
    }

    fn side(s: Script, p: impl Passes + 'static) -> (Side<Script, Wires>, Wires, Arc<Mutex<Vec<u32>>>) {
        let (w, seen) = (Wires::default(), s.seen.clone());
        (Side::new(s, w.clone(), Arc::new(p)).unwrap(), w, seen)
    }

    fn irq(bits: &'static [u32], step: u32, finger: u32, left: u32) -> impl Fn(&mut [u8]) + Send {
        move |b| {
            put(b, 0x6c, bits.iter().fold(0, |n, b| n | 1 << b));
            put(b, 0x98, step);
            put(b, 0x84, finger);
            put(b, 0x88, left);
        }
    }

    #[test]
    fn a_table_goes_in_three_pieces() {
        let whole: Vec<u8> = (0..crate::models::TOTAL).map(|i| (i % 251) as u8).collect();
        let s = (0..3usize).fold(Script::default(), |s, n| {
            s.then(PIECE, 0, move |b| {
                let long = PIECE_SIZE.min(crate::models::TOTAL - n * PIECE_SIZE);
                assert_eq!((b.len(), usize::from(b[0x7_d008])), (0x7_d014, n));
                assert_eq!((get(b, 0x7_d00c), get(b, 0x7_d010)), (0x12_4ff4, MODEL));
                assert!(b[0x6c..0x6c + long].iter().enumerate().all(|(i, v)| usize::from(*v) == (n * PIECE_SIZE + i) % 251));
            })
        });
        let (mut s, _, seen) = side(s, NoPasses);
        s.model(&whole).unwrap();
        assert_eq!(*seen.lock().unwrap(), [PIECE; 3]);
        const { assert!(0x7_d014 <= BLOCK) };
    }

    #[test]
    fn request_layout() {
        let r = request(3, DETECT, 0x280);
        assert_eq!([get(&r, 0), get(&r, 8), get(&r, 0xc), get(&r, 0x20), get(&r, 0x24)], [0, 3, 1, 1000, 0x280]);
        assert_eq!(get(&request(4, KEY, 0x100), 0xc), 2);
    }

    #[test]
    fn detects_after_a_failed_try() {
        let s = Script::default()
            .then(DETECT, 0x426, |b| assert_eq!((b.len(), get(b, 0x278)), (0x280, 4)))
            .then(DETECT, 0, |b| {
                assert_eq!(get(b, 0x278), 3);
                put(b, 0x70, 0x31);
                put(b, 0x7c, 5);
                (b[0x20d], b[0x212]) = (1, 1);
            })
            .then(INIT, 0, |b| {
                put(b, 0x70, 120);
                put(b, 0x74, 30);
                b[0x164] = 1;
                b[0x165] = 9;
            });
        let (mut s, w, seen) = side(s, NoPasses);
        assert!(w.0.lock().unwrap().0);
        assert_eq!(s.detect().unwrap(), Chip { kind: 0x31, series: 0, fingers: 5, live: true, second: true, palm: false });
        assert_eq!(s.init().unwrap(), Matrix { rows: 120, columns: 30, factory_data: true, application: 9 });
        drop(s);
        assert_eq!(*w.0.lock().unwrap(), (false, 1));
        assert_eq!(*seen.lock().unwrap(), [DETECT, DETECT, INIT, EXIT]);
    }

    #[test]
    fn gives_up_and_switches_off() {
        let s = (0..4).fold(Script::default(), |s, _| s.then(DETECT, 0x426, |_| {}));
        let (mut s, w, seen) = side(s, NoPasses);
        assert!(matches!(s.detect(), Err(Failure::Broken(_))));
        drop(s);
        assert_eq!(*w.0.lock().unwrap(), (false, 3));
        assert_eq!(seen.lock().unwrap().len(), 4);
    }

    #[test]
    fn verifies() {
        let s = Script::default()
            .then(GROUP, 0, |_| {}).then(AUTHENTICATE, 0, |b| assert_eq!((get(b, 0x6c), get(b, 0x78)), (4, u32::MAX)))
            // Partly on the reader, then once more by itself, then the right finger.
            .then(INTERRUPT, 0, irq(&[1], 2, 0, 0))
            .then(INTERRUPT, 0x3f3, irq(&[7], 0, 0, 0))
            .then(INTERRUPT, ONCE_MORE, irq(&[7], 0, 0, 0))
            .then(INTERRUPT, 0, |b| {
                assert_eq!(get(b, 0x98), 2);
                irq(&[2, 7], 0, 77, 0)(b);
            });
        let mut news = Vec::new();
        let (mut s, ..) = side(s, NoPasses);
        assert_eq!(s.verify(4, &AtomicBool::new(false), &mut |n| news.push(n)), Ok(Some(77)));
        assert_eq!(news, [News::Down, News::Hint(Hint::Centre), News::Up]);
    }

    #[test]
    fn a_stranger_and_a_fake() {
        for e in [NO_MATCH, FAKE] {
            let s = Script::default().then(GROUP, 0, |_| {}).then(AUTHENTICATE, 0, |_| {}).then(INTERRUPT, e, irq(&[1, 7], 0, 77, 0));
            assert_eq!(side(s, NoPasses).0.verify(1, &AtomicBool::new(false), &mut |_| {}), Ok(None));
        }
        // Success without a finger is no success.
        let s = Script::default()
            .then(GROUP, 0, |_| {}).then(AUTHENTICATE, 0, |_| {})
            .then(INTERRUPT, 0, irq(&[7], 0, 0, 0))
            .then(INTERRUPT, NO_MATCH, irq(&[7], 0, 0, 0));
        assert_eq!(side(s, NoPasses).0.verify(1, &AtomicBool::new(false), &mut |_| {}), Ok(None));
    }

    #[test]
    fn stops() {
        let s = Script::default().then(GROUP, 0, |_| {}).then(AUTHENTICATE, 0, |_| {});
        let (mut s, _, seen) = side(s, NoPasses);
        assert_eq!(s.verify(1, &AtomicBool::new(true), &mut |_| {}), Err(Failure::Stopped));
        assert_eq!(*seen.lock().unwrap(), [GROUP, AUTHENTICATE, CANCEL]);
        // Adding: the password is not checked any more.
        let s = [KEY, GROUP, PRE_ENROLL, POST_ENROLL].into_iter().fold(Script::default(), |s, c| s.then(c, 0, |_| {}));
        assert_eq!(side(s, Signed).0.enroll(1, &AtomicBool::new(true), &mut |_| {}), Err(Failure::Stopped));
    }

    #[test]
    fn no_finger_without_a_permission() {
        let (mut s, _, seen) = side(Script::default(), NoPasses);
        assert!(matches!(s.enroll(1, &AtomicBool::new(false), &mut |_| {}), Err(Failure::Blocked(_))));
        assert!(seen.lock().unwrap().is_empty(), "nothing is even asked");
        // One the secure world does not like.
        let s = Script::default().then(KEY, 0, |_| {}).then(GROUP, 0, |_| {}).then(PRE_ENROLL, 0, |_| {}).then(ENROLL, 0x421, |_| {});
        assert!(matches!(side(s, Signed).0.enroll(1, &AtomicBool::new(false), &mut |_| {}), Err(Failure::Blocked(_))));
    }

    #[test]
    fn adds_a_finger() {
        let s = Script::default()
            .then(KEY, 0, |b| assert_eq!((b.len(), b[0]), (0x100, 3)))
            .then(GROUP, 0, |_| {}).then(PRE_ENROLL, 0, |b| put(b, 0x70, 0x1234))
            .then(ENROLL, 0, |b| {
                assert_eq!((b.len(), get(b, 0x6c), b[0x76]), (0xbc, 2, 7));
                assert_eq!(b[0x77..0x7b], 0x1234u32.to_le_bytes());
            })
            .then(INTERRUPT, 0, irq(&[7], 0, 9, 1))
            .then(INTERRUPT, 0x415, irq(&[7], 0, 9, 1))
            .then(INTERRUPT, 0, irq(&[7], 0, 9, 0))
            .then(SAVE, 0, |b| assert_eq!((get(b, 0x6c), get(b, 0x70)), (2, 9)))
            .then(POST_ENROLL, 0, |_| {});
        let mut news = Vec::new();
        assert_eq!(side(s, Signed).0.enroll(2, &AtomicBool::new(false), &mut |n| news.push(n)), Ok(9));
        assert_eq!(news, [News::Stage, News::Hint(Hint::Lift)]);
    }
}
