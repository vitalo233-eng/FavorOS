//! `favor-face`: holds the camera and the models for one look and leaves. Started by the lock
//! screen and by Settings through `favor_bio::face`, which knows its words; stops when its input
//! ends. Pictures stay in the memory of this process and go nowhere but, while a face is being
//! added, to the round window of Settings.

use favor_bio::face;
use favor_face::camera::{find, find_infrared, Eye, Trouble};
use favor_face::detect::{Detector, Face};
use favor_face::engine::{has_models, lit, Engine, Hint, MODELS as FILES};
use favor_face::learn::{nearest, Learn, Step, PARTS};
use favor_face::look::{End, Glance, Look, Word, TURN};
use favor_face::pic::Pic;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

const MODELS: &str = "/usr/share/favoros/face";
/// Nobody has come before the camera.
const EMPTY: Duration = Duration::from_millis(3000);
/// The longest look.
const LONG: Duration = Duration::from_millis(6500);
/// Adding a face without any progress.
const IDLE: Duration = Duration::from_secs(45);
/// So long without a new part of the ring, a few parts will do.
const STIFF: Duration = Duration::from_secs(8);
const FEW: usize = 3;

/// Ends at once. The camera and the video card are at work in other threads: taking their libraries
/// down under them, as an ordinary end does, crashes.
fn exit(code: i32) -> ! {
    // SAFETY: nothing is left to be written; the kernel turns the camera off with the process.
    unsafe { libc::_exit(code) }
}

/// Reading faces takes every processor for as long as the window is open: the desktop goes first.
/// Threads started from this one follow it.
fn step_back() {
    // SAFETY: a plain call about this thread.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS as _, 0, 10);
    }
}

fn say(line: &str) {
    let mut o = std::io::stdout().lock();
    // Nobody listens any more.
    if writeln!(o, "{line}").and_then(|_| o.flush()).is_err() {
        exit(0);
    }
}

fn end(why: &str) -> ! {
    say(&format!("ended {why}"));
    exit(0)
}

fn word(h: Hint) -> &'static str {
    match h {
        Hint::Closer => "closer",
        Hint::Back => "back",
        Hint::Straight => "straight",
        Hint::Dark => "dark",
        Hint::Unclear => "unclear",
        Hint::Eyes => "eyes",
    }
}

/// No dumps of the memory with faces in it, and nothing started from here gets more rights.
fn keep_to_itself() {
    // SAFETY: plain calls about this process.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
        let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        libc::setrlimit(libc::RLIMIT_CORE, &none);
    }
}

fn watch_input() {
    std::thread::spawn(|| {
        let mut b = [0u8; 64];
        while std::io::stdin().read(&mut b).is_ok_and(|n| n > 0) {}
        // The kernel turns the camera off with the process.
        exit(0);
    });
}

fn models() -> PathBuf {
    // Only for tests: a program run by root starts with an empty environment.
    std::env::var_os("FAVOR_FACE_MODELS").map_or_else(|| MODELS.into(), PathBuf::from)
}

/// Pictures from the camera, or from a folder in tests.
enum Frames {
    Camera(Eye),
    Folder(std::vec::IntoIter<PathBuf>),
}

impl Frames {
    fn doubted(&self) -> bool {
        matches!(self, Self::Camera(e) if e.doubted)
    }

    fn turns(&self) -> bool {
        matches!(self, Self::Camera(e) if e.turns)
    }

    fn next(&mut self) -> Option<Pic> {
        match self {
            Self::Camera(e) => match e.next(Duration::from_millis(1500)) {
                Ok(p) => p,
                Err(Trouble::Busy) => end("busy"),
                Err(_) => end("failed"),
            },
            Self::Folder(f) => {
                std::thread::sleep(Duration::from_millis(60));
                let Some(p) = f.next() else { end("idle") };
                raw(&p)
            }
        }
    }
}

/// `P6` pictures of tests.
fn raw(p: &Path) -> Option<Pic> {
    let b = std::fs::read(p).ok()?;
    let head: Vec<&[u8]> = b.splitn(4, |c| *c == b'\n').collect();
    let [b"P6", size, b"255", rgb] = head[..] else { return None };
    let (w, h) = std::str::from_utf8(size).ok()?.split_once(' ')?;
    let (width, height) = (w.parse().ok()?, h.parse().ok()?);
    (rgb.len() == width * height * 3).then(|| Pic { width, height, rgb: rgb.to_vec() })
}

/// Where the time goes, in milliseconds since the start and in numbers only: with `FAVOR_FACE_TIMES` set.
fn note(what: impl FnOnce() -> String) {
    static START: std::sync::LazyLock<(Instant, bool)> = std::sync::LazyLock::new(|| (Instant::now(), std::env::var_os("FAVOR_FACE_TIMES").is_some()));
    if START.1 {
        eprintln!("{} {}", START.0.elapsed().as_millis(), what());
    }
}

/// Loads the models while the camera wakes: both take a moment.
fn begin(calm: bool) -> (Engine, Frames) {
    note(|| "start".into());
    if !calm {
        favor_face::haste::hurry();
    }
    let dir = models();
    let engine = std::thread::spawn(move || {
        if calm {
            step_back();
        }
        let e = Engine::load(&dir);
        note(|| "models".into());
        e
    });
    let frames = match std::env::var_os("FAVOR_FACE_PICTURES") {
        Some(d) => {
            let mut f: Vec<PathBuf> = std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect();
            f.sort();
            Frames::Folder(f.into_iter())
        }
        None => {
            let Some(c) = find() else { end("no-camera") };
            note(|| "camera found".into());
            Frames::Camera(match Eye::open(&c) {
                Ok(e) => e,
                Err(Trouble::Busy) => end("busy"),
                Err(Trouble::None) => end("no-camera"),
                Err(Trouble::Silent) => end("failed"),
            })
        }
    };
    say("open");
    match engine.join() {
        Ok(Ok(e)) => (e, frames),
        _ => end("failed"),
    }
}

/// The infrared camera beside the colour one: the light of its lamp must come back from a face too,
/// which a screen does not do. It only makes the look stricter.
struct Witness(Option<Arc<AtomicU64>>, Instant);

/// The lamp blinks: not every frame is lit.
const FRESH: u64 = 1000;

impl Witness {
    fn call() -> Self {
        let start = Instant::now();
        let Some(found) = find_infrared() else { return Self(None, start) };
        let when = Arc::new(AtomicU64::new(0));
        let w = when.clone();
        std::thread::spawn(move || {
            let (Ok(mut eye), Ok(find)) = (Eye::open(&found), Detector::load(&models().join(FILES[0].0))) else { return };
            while let Ok(p) = eye.next(Duration::from_millis(500)) {
                let Some(p) = p else { continue };
                if find.faces(&p, 0.7).is_ok_and(|f| f.first().is_some_and(|f| lit(&p, f))) {
                    w.store(start.elapsed().as_millis() as u64 + 1, Ordering::Release);
                }
            }
        });
        Self(Some(when), start)
    }

    fn agrees(&self) -> bool {
        self.0.as_ref().is_none_or(|w| {
            let at = w.load(Ordering::Acquire);
            at > 0 && (self.1.elapsed().as_millis() as u64).saturating_sub(at) < FRESH
        })
    }
}

/// Finds the face, also when the device is held on its side: the picture is turned until one is
/// found, a quarter a frame.
struct Finder {
    quarters: u32,
    last: Option<Face>,
}

enum Found {
    Nobody,
    /// `true`: it cannot be the face of the picture before.
    Face(Box<(Pic, Face)>, bool),
}

impl Finder {
    fn next(&mut self, e: &Engine, p: Pic, turns: bool) -> Result<Found, String> {
        let p = if self.quarters == 0 { p } else { p.turned(self.quarters) };
        let Some(f) = e.face(&p)? else {
            // A face that was here a moment ago has only blinked out: it is looked for where it was.
            if turns && self.last.is_none() {
                // Upside down is not a way to hold a device.
                self.quarters = match self.quarters {
                    0 => 1,
                    1 => 3,
                    _ => 0,
                };
            }
            self.last = None;
            return Ok(Found::Nobody);
        };
        let jumped = self.last.is_some_and(|l| {
            let (dx, dy) = (l.x + l.width / 2.0 - f.x - f.width / 2.0, l.y + l.height / 2.0 - f.y - f.height / 2.0);
            dx.hypot(dy) > f.width * 0.7 || !(0.6..1.7).contains(&(l.width / f.width))
        });
        self.last = Some(f);
        Ok(Found::Face(Box::new((p, f)), jumped))
    }
}

fn look(root: &Path, login: &str) -> Result<(), String> {
    let kept = face::kept(root, login);
    if kept.is_empty() {
        end("no-face");
    }
    let (engine, mut frames) = begin(false);
    let witness = if matches!(frames, Frames::Camera(_)) { Witness::call() } else { Witness(None, Instant::now()) };
    // Whose face it is takes the longest: that is asked in a thread, about one face at a time.
    let (ask, asked) = sync_channel::<(u32, Pic)>(1);
    let (tell, told) = channel();
    let reader = engine.reader();
    std::thread::spawn(move || {
        while let Ok((n, p)) = asked.recv() {
            let near = reader.read(&p).map(|v| nearest(&kept, &v));
            if tell.send((n, near)).is_err() {
                break;
            }
        }
    });
    let (mut look, mut finder) = (Look::new(frames.doubted()), Finder { quarters: 0, last: None });
    let start = Instant::now();
    let (mut seen, mut free, mut before) = (start, true, String::new());
    loop {
        let mut w = Word::Nobody;
        if let Some(p) = frames.next() {
            note(|| "frame".into());
            let g = match finder.next(&engine, p, frames.turns())? {
                Found::Nobody => Glance::Nobody,
                Found::Face(both, jumped) => {
                    let (p, f) = *both;
                    seen = Instant::now();
                    if jumped {
                        look.next(Glance::Nobody, start.elapsed());
                    }
                    match engine.see(&p, f, TURN)? {
                        Err(h) => Glance::Unfit(h),
                        Ok(s) => {
                            // One number ahead: `next` below gives this picture its own.
                            if free && s.open >= favor_face::look::OPEN && ask.try_send((look.number() + 1, s.upright)).is_ok() {
                                free = false;
                            }
                            Glance::Clear { live: if witness.agrees() { s.live } else { 0.0 }, open: s.open }
                        }
                    }
                }
            };
            note(|| format!("{g:?}"));
            w = look.next(g, start.elapsed());
        }
        loop {
            match told.try_recv() {
                Ok((n, near)) => {
                    free = true;
                    let near = near?;
                    note(|| format!("near {near:.2}"));
                    let a = look.answer(near, n, start.elapsed());
                    if matches!(a, Word::Right | Word::Wrong) {
                        w = a;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Err("no reader".into()),
            }
        }
        let line = match w {
            Word::Right => "right".into(),
            Word::Wrong => "wrong".into(),
            Word::Nobody => "nobody".into(),
            Word::Looking(h) => format!("seen {}", h.map_or("", word)),
        };
        if line != before {
            say(&line);
            before = line;
        }
        if matches!(w, Word::Right | Word::Wrong) {
            exit(0);
        }
        if start.elapsed() > LONG || seen.elapsed() > EMPTY {
            say(if look.end() == End::NotLive { "picture" } else { "nothing" });
            exit(0);
        }
    }
}

/// What the reading of one picture came to while a face is being added.
enum Told {
    /// A line for the window, and how the picture was turned with the place of the face in it.
    Line(String, Option<(u32, Place)>),
    Ended(&'static str),
    Done(Vec<Vec<f32>>),
}

/// The middle of a face and half the side of the square around it.
type Place = (f32, f32, f32);

/// The round window: it shows every frame, whatever the reading of the faces takes, and follows
/// the face softly.
#[derive(Default)]
struct Window {
    /// How the device is held. A guess of the search is not enough to turn the picture.
    quarters: u32,
    other: (u32, u32),
    to: Option<Place>,
    at: Option<Place>,
}

impl Window {
    /// Faces in a row that are turned another way.
    const SURE: u32 = 4;

    fn face(&mut self, quarters: u32, place: Place) {
        if quarters != self.quarters {
            self.other = (quarters, if self.other.0 == quarters { self.other.1 + 1 } else { 1 });
            if self.other.1 < Self::SURE {
                return;
            }
            (self.quarters, self.at) = (quarters, None);
        }
        self.other = (quarters, 0);
        self.to = Some(place);
    }

    fn show(&mut self, p: &Pic) -> Pic {
        let turned;
        let p = if self.quarters == 0 {
            p
        } else {
            turned = p.turned(self.quarters);
            &turned
        };
        let side = p.width.min(p.height) as f32 / 2.0;
        let (w, h) = (p.width as f32, p.height as f32);
        if let Some(to) = self.to {
            let a = self.at.unwrap_or((w / 2.0, h / 2.0, side));
            let step = |a: f32, to: f32| a + (to - a) * 0.12;
            self.at = Some((step(a.0, to.0), step(a.1, to.1), step(a.2, to.2)));
        }
        p.square(self.at, face::VIEW).mirrored()
    }
}

/// Reads pictures for as long as they come. This takes a phone many times longer than a frame lasts.
fn read_all(engine: &Engine, turns: bool, asked: &Receiver<Pic>, tell: &Sender<Told>) -> Result<(), String> {
    let (mut learn, mut finder) = (Learn::default(), Finder { quarters: 0, last: None });
    let (mut step, mut before) = (Instant::now(), String::new());
    while let Ok(p) = asked.recv() {
        let quarters = finder.quarters;
        let mut place = None;
        let line = match finder.next(engine, p, turns)? {
            Found::Nobody => "nobody".to_string(),
            Found::Face(both, _) => {
                let (p, f) = *both;
                let half = (f.height * 0.95).min(p.width.min(p.height) as f32 / 2.0);
                let within = |x: f32, side: usize| x.clamp(half, (side as f32 - half).max(half));
                place = Some((quarters, (within(f.x + f.width / 2.0, p.width), within(f.y + f.height / 2.0, p.height), half)));
                match engine.see(&p, f, 0.8)? {
                    Err(h) => format!("seen {}", word(h)),
                    Ok(s) => match learn.next(&s, |s| engine.who(s))? {
                        Step::Straight(h) => format!("seen {}", h.map_or("", word)),
                        Step::Round(new) => {
                            if new || before.starts_with("seen") {
                                step = Instant::now();
                            }
                            let bits = learn.filled().iter().enumerate().fold(0u32, |b, (i, f)| b | (*f as u32) << i);
                            format!("round {bits}")
                        }
                        Step::Another => "another".into(),
                        Step::Done => {
                            let _ = tell.send(Told::Done(learn.result()));
                            return Ok(());
                        }
                    },
                }
            }
        };
        before.clone_from(&line);
        if tell.send(Told::Line(line, place)).is_err() {
            return Ok(());
        }
        // Not every neck goes all the way round.
        if step.elapsed() > STIFF && learn.filled().iter().filter(|f| **f).count() >= FEW {
            let _ = tell.send(Told::Done(learn.result()));
            return Ok(());
        }
        if step.elapsed() > IDLE {
            let _ = tell.send(Told::Ended("idle"));
            return Ok(());
        }
    }
    Ok(())
}

fn learn(root: &Path, login: &str, id: u32) -> Result<(), String> {
    let (engine, mut frames) = begin(true);
    let turns = frames.turns();
    // Every picture of a test is read; of a camera, the newest whenever the last one is done.
    let every = matches!(frames, Frames::Folder(_));
    let (ask, asked) = sync_channel::<Pic>(1);
    let (tell, told) = channel();
    std::thread::spawn(move || {
        step_back();
        if read_all(&engine, turns, &asked, &tell).is_err() {
            let _ = tell.send(Told::Ended("failed"));
        }
    });
    let (mut window, mut before, mut seen) = (Window::default(), String::new(), Instant::now());
    loop {
        if let Some(p) = frames.next() {
            seen = Instant::now();
            view(&window.show(&p));
            if every {
                // The reader leaves only after its last word.
                let _ = ask.send(p);
            } else {
                let _ = ask.try_send(p);
            }
        } else if seen.elapsed() > IDLE {
            end("idle");
        }
        loop {
            let r = if every { told.recv().map_err(|_| TryRecvError::Disconnected) } else { told.try_recv() };
            match r {
                Ok(Told::Line(line, place)) => {
                    if let Some((quarters, place)) = place {
                        window.face(quarters, place);
                    }
                    if line != before {
                        say(&line);
                        before = line;
                    }
                }
                Ok(Told::Ended(why)) => end(why),
                Ok(Told::Done(looks)) => return done(root, login, id, &looks),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Err("no reader".into()),
            }
            if every {
                break;
            }
        }
    }
}

fn done(root: &Path, login: &str, id: u32, looks: &[Vec<f32>]) -> Result<(), String> {
    face::keep(root, login, id, looks).map_err(|e| e.to_string())?;
    say(&format!("round {}", (1 << PARTS) - 1));
    say("added");
    exit(0)
}

fn view(p: &Pic) {
    let mut o = std::io::stdout().lock();
    if o.write_all(b"view\n").and_then(|_| o.write_all(&p.rgb)).and_then(|_| o.flush()).is_err() {
        exit(0);
    }
}

fn main() {
    keep_to_itself();
    let a: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    if let ["cameras"] = a[..] {
        exit(if has_models(&models()) && find().is_some() { 0 } else { 1 });
    }
    watch_input();
    if favor_config::Settings::load(a.get(1).map_or(Path::new("/"), Path::new)).privacy.camera_kill_switch {
        end("off");
    }
    if !has_models(&models()) {
        end("failed");
    }
    let r = match a[..] {
        ["look", root, login] => look(Path::new(root), login),
        ["learn", root, login, id] => match id.parse() {
            Ok(id) => learn(Path::new(root), login, id),
            Err(_) => exit(2),
        },
        _ => {
            eprintln!("favor-face cameras | look ROOT LOGIN | learn ROOT LOGIN NUMBER");
            exit(2)
        }
    };
    if r.is_err() {
        end("failed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture() -> Pic {
        let mut p = Pic::new(480, 640);
        for (i, b) in p.rgb.iter_mut().enumerate() {
            *b = (i / 3 / 480 / 3) as u8;
        }
        p
    }

    #[test]
    fn a_guess_does_not_turn_the_window() {
        let (p, mut w) = (picture(), Window::default());
        let upright = w.show(&p).rgb;
        for _ in 0..Window::SURE - 1 {
            w.face(1, (300.0, 200.0, 100.0));
        }
        assert!(w.quarters == 0 && w.show(&p).rgb == upright, "a few faces on their side");
        w.face(0, (240.0, 320.0, 240.0));
        w.face(1, (300.0, 200.0, 100.0));
        assert_eq!(w.quarters, 0, "not in a row");
        for _ in 0..Window::SURE {
            w.face(1, (300.0, 200.0, 100.0));
        }
        assert_eq!(w.quarters, 1);
    }

    #[test]
    fn the_window_follows_a_face_softly() {
        let (p, mut w) = (picture(), Window::default());
        w.face(0, (200.0, 200.0, 100.0));
        w.show(&p);
        let first = w.at.unwrap();
        assert!(first.0 > 230.0 && first.2 > 200.0, "no jump: {first:?}");
        for _ in 0..60 {
            w.show(&p);
        }
        assert!((w.at.unwrap().2 - 100.0).abs() < 1.0);
    }
}
