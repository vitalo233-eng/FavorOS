//! Listening in the background: the sound, the recognizer and the socket the window asks at.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::prefs::CaptionsConfig;
use crate::speech::{Cutter, Piece, FRAME, RATE};
use crate::{engine, models};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    pub from_ms: u64,
    pub to_ms: u64,
    pub text: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Trouble {
    #[default]
    None,
    /// The sound of the computer cannot be taken.
    NoSound,
    /// The recognizer fails.
    Engine,
    /// It cannot keep up; some speech was left out.
    Slow,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub trouble: Trouble,
    pub detail: String,
    /// All since it was turned on.
    pub lines: Vec<Line>,
}

/// More would only be a lecture nobody exports.
const KEPT: usize = 5000;
/// Pieces that may wait for the recognizer.
const WAITING: usize = 3;

/// A folder of this person in memory, for the socket and the sound.
pub fn runtime_dir() -> io::Result<PathBuf> {
    // SAFETY: getuid is always safe.
    let uid = unsafe { libc::getuid() };
    let base = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| Path::new(d).is_dir()).map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    let dir = base.join(format!("favor-captions-{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    // In /tmp somebody else could have made it.
    let m = fs::symlink_metadata(&dir)?;
    if !m.is_dir() || m.uid() != uid || m.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(dir)
}

fn socket(dir: &Path) -> PathBuf {
    dir.join("socket")
}

fn ask(dir: &Path, what: &str) -> io::Result<String> {
    let mut s = UnixStream::connect(socket(dir))?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    writeln!(s, "{what}")?;
    let mut out = String::new();
    s.read_to_string(&mut out)?;
    Ok(out)
}

/// `None` when captions are off.
pub fn status(dir: &Path) -> Option<Status> {
    serde_json::from_str(&ask(dir, "status").ok()?).ok()
}

pub fn stop(dir: &Path) -> bool {
    ask(dir, "stop").is_ok()
}

#[derive(Default)]
pub struct Shared {
    pub status: Mutex<Status>,
    pub stop: AtomicBool,
    /// Pieces for the recognizer.
    queue: Mutex<VecDeque<Piece>>,
    more: Condvar,
}

impl Shared {
    fn trouble(&self, t: Trouble, detail: String) {
        let mut s = self.status.lock().unwrap();
        (s.trouble, s.detail) = (t, detail);
    }

    fn offer(&self, p: Piece) {
        let mut q = self.queue.lock().unwrap();
        // Captions far behind the picture help nobody: the oldest is left out.
        if q.len() >= WAITING {
            q.pop_front();
            self.trouble(Trouble::Slow, String::new());
        }
        q.push_back(p);
        self.more.notify_one();
    }
}

/// Answers the window; `Err` when captions are on already.
pub fn listen(dir: &Path, shared: Arc<Shared>, wake: impl Fn() + Send + 'static) -> io::Result<()> {
    let path = socket(dir);
    if UnixStream::connect(&path).is_ok() {
        return Err(io::ErrorKind::AddrInUse.into());
    }
    let _ = fs::remove_file(&path);
    let l = UnixListener::bind(&path)?;
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
            let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
            let mut line = String::new();
            if BufReader::new((&s).take(64)).read_line(&mut line).is_err() {
                continue;
            }
            match line.trim() {
                "status" => {
                    let text = serde_json::to_string(&*shared.status.lock().unwrap()).unwrap_or_default();
                    let _ = (&s).write_all(text.as_bytes());
                }
                "stop" => {
                    shared.stop.store(true, Ordering::Relaxed);
                    shared.more.notify_all();
                    wake();
                }
                _ => {}
            }
        }
    });
    Ok(())
}

/// The sound the computer plays, as text would hear it.
fn recorder() -> Command {
    let mut c = Command::new("pw-cat");
    c.args(["--record", "--raw", "--format", "s16", "--rate", &RATE.to_string(), "--channels", "1", "--latency", "100ms"])
        .args(["-P", "{ stream.capture.sink = true node.name = favor-captions }", "-"]);
    c
}

/// Takes the sound until stopped. `heard` gets every new line.
pub fn run(shared: Arc<Shared>, home: PathBuf, temp: PathBuf, prefs: impl Fn() -> CaptionsConfig + Send + 'static, heard: impl Fn(&Line) + Send + 'static) {
    run_with(recorder, engine::find(), shared, home, temp, prefs, heard);
}

fn run_with(
    recorder: impl Fn() -> Command + Send + 'static,
    program: Option<PathBuf>,
    shared: Arc<Shared>,
    home: PathBuf,
    temp: PathBuf,
    prefs: impl Fn() -> CaptionsConfig + Send + 'static,
    heard: impl Fn(&Line) + Send + 'static,
) {
    let s = shared.clone();
    std::thread::spawn(move || {
        let mut cutter = Cutter::default();
        while !s.stop.load(Ordering::Relaxed) {
            let started = Instant::now();
            let child = recorder().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
            match child {
                Ok(mut child) => {
                    take(child.stdout.take(), &mut cutter, &s);
                    let _ = child.kill();
                    let _ = child.wait();
                }
                Err(e) => s.trouble(Trouble::NoSound, e.to_string()),
            }
            if s.stop.load(Ordering::Relaxed) {
                return;
            }
            // An output that was unplugged is no trouble, one that never works is.
            if started.elapsed() < Duration::from_secs(2) {
                s.trouble(Trouble::NoSound, String::new());
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    });
    std::thread::spawn(move || loop {
        let piece = {
            let mut q = shared.queue.lock().unwrap();
            loop {
                if shared.stop.load(Ordering::Relaxed) {
                    return;
                }
                match q.pop_front() {
                    Some(p) => break p,
                    None => q = shared.more.wait(q).unwrap(),
                }
            }
        };
        let c = prefs();
        let (Some(program), Some(model)) = (program.as_deref(), models::current(&home, &c.model_path)) else {
            shared.trouble(Trouble::Engine, String::new());
            continue;
        };
        let translates = models::known(&model).is_none_or(|i| models::MODELS[i].translates);
        let task = engine::Task { program, model: &model, language: &c.source_lang, to_english: c.translate_to_english && translates, temp: &temp };
        match engine::recognize(&task, &piece.samples) {
            Ok(text) => {
                let behind = shared.queue.lock().unwrap().len() > 1;
                if !behind {
                    shared.trouble(Trouble::None, String::new());
                }
                if text.is_empty() {
                    continue;
                }
                let ms = |frames: usize| (frames * FRAME * 1000 / RATE) as u64;
                let line = Line { from_ms: ms(piece.from), to_ms: ms(piece.to), text };
                heard(&line);
                let mut s = shared.status.lock().unwrap();
                s.lines.push(line);
                if s.lines.len() > KEPT {
                    s.lines.remove(0);
                }
            }
            Err(e) => shared.trouble(Trouble::Engine, e.to_string()),
        }
    });
}

fn take(out: Option<impl Read>, cutter: &mut Cutter, s: &Shared) {
    let Some(mut out) = out else { return };
    let mut bytes = [0u8; FRAME * 2 * 5];
    let mut pieces = Vec::new();
    while !s.stop.load(Ordering::Relaxed) && out.read_exact(&mut bytes).is_ok() {
        let samples: Vec<i16> = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        cutter.push(&samples, &mut pieces);
        pieces.drain(..).for_each(|p| s.offer(p));
    }
}

/// SubRip, which every player reads.
pub fn srt(lines: &[Line]) -> String {
    let at = |ms: u64| format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    lines.iter().enumerate().map(|(i, l)| format!("{}\n{} --> {}\n{}\n\n", i + 1, at(l.from_ms), at(l.to_ms), l.text.trim())).collect()
}

/// Under a name nobody has: "Captions 2026-12-23.srt", "Captions 2026-12-23 (2).srt".
pub fn save_srt(dir: &Path, name: &str, lines: &[Line]) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    for n in 1..1000 {
        let p = dir.join(if n == 1 { format!("{name}.srt") } else { format!("{name} ({n}).srt") });
        match fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(srt(lines).as_bytes()).and_then(|()| f.sync_all()) {
                    let _ = fs::remove_file(&p);
                    return Err(e);
                }
                return Ok(p);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::fake;

    fn until(what: impl Fn() -> bool) -> bool {
        (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            what()
        })
    }

    #[test]
    fn from_sound_to_text() {
        let t = tempfile::tempdir().unwrap();
        let sound = t.path().join("sound");
        let tone = |ms: usize, v: f32| (0..RATE * ms / 1000).map(move |i| ((i as f32 * 0.12).sin() * v * 32767.0) as i16);
        let samples: Vec<u8> = tone(500, 0.0).chain(tone(1500, 0.3)).chain(tone(1000, 0.0)).flat_map(|s| s.to_le_bytes()).collect();
        fs::write(&sound, samples).unwrap();
        let model = t.path().join("own.bin");
        fs::write(&model, "x").unwrap();
        let program = fake(t.path(), "echo ' Hello there. '");
        let shared = Arc::new(Shared::default());
        listen(t.path(), shared.clone(), || {}).unwrap();
        assert_eq!(listen(t.path(), shared.clone(), || {}).unwrap_err().kind(), io::ErrorKind::AddrInUse);
        let c = CaptionsConfig { model_path: model.to_string_lossy().into(), ..Default::default() };
        run_with(
            // Plays once, then stays silent, as an output does.
            move || {
                let mut c = Command::new("sh");
                c.args(["-c", "cat \"$0\"; sleep 60"]).arg(&sound);
                c
            },
            Some(program),
            shared,
            t.path().into(),
            t.path().into(),
            move || c.clone(),
            |_| {},
        );
        assert!(until(|| status(t.path()).is_some_and(|s| !s.lines.is_empty())));
        let s = status(t.path()).unwrap();
        assert_eq!((s.trouble, s.lines.len(), s.lines[0].text.as_str(), s.lines[0].from_ms), (Trouble::None, 1, "Hello there.", 300));
        assert!(stop(t.path()));
    }

    #[test]
    fn without_a_sound_server_or_a_model_it_says_so() {
        let t = tempfile::tempdir().unwrap();
        let shared = Arc::new(Shared::default());
        run_with(|| Command::new("/nonexistent"), None, shared.clone(), t.path().into(), t.path().into(), Default::default, |_| {});
        assert!(until(|| shared.status.lock().unwrap().trouble == Trouble::NoSound));
        shared.offer(Piece { from: 0, to: 1, samples: vec![0; 9] });
        assert!(until(|| shared.status.lock().unwrap().trouble != Trouble::NoSound));
        shared.stop.store(true, Ordering::Relaxed);
        assert!(status(t.path()).is_none());
    }

    #[test]
    fn late_speech_is_left_out_not_piled_up() {
        let s = Shared::default();
        (0..9).for_each(|i| s.offer(Piece { from: i, to: i, samples: vec![] }));
        assert_eq!(s.queue.lock().unwrap().iter().map(|p| p.from).collect::<Vec<_>>(), vec![6, 7, 8]);
        assert_eq!(s.status.lock().unwrap().trouble, Trouble::Slow);
    }

    #[test]
    fn a_transcript_replaces_nothing() {
        let t = tempfile::tempdir().unwrap();
        let l = [Line { from_ms: 1500, to_ms: 3_661_250, text: "Hi".into() }];
        let a = save_srt(t.path(), "Captions", &l).unwrap();
        let b = save_srt(t.path(), "Captions", &l).unwrap();
        assert_ne!(a, b);
        assert_eq!(fs::read_to_string(a).unwrap(), "1\n00:00:01,500 --> 01:01:01,250\nHi\n\n");
    }
}
