//! A face before the camera, through the program `favor-face`: it holds the camera and the models
//! for a few seconds and leaves. It says one word a line; what it saw never comes here.
//!
//! What is kept of a face are rows of numbers, one file for each appearance:
//! `<root>/system/faces/<login>/<id>`, readable by root only.
//!
//! A face lets nobody do more than unlock the screen: [`look`] is the only question there is.
//! Wrong faces share the count of [`crate::tries`] with wrong fingers. A face that is right but
//! was not seen to be live (a photo, or bad light) uses up no try, but after [`PICTURES`] of them
//! in a row the camera stays off until the person came in another way.

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::policy::{is_plain, write_private, write_private_bytes, Policy};
use crate::tries::{self, PasswordFirst};

pub const FACES: &str = "system/faces";
pub const PROGRAM: &str = "/usr/bin/favor-face";
/// So many faces in a row that looked like a picture.
pub const PICTURES: u32 = 3;

/// The first bytes of a file; the last one is the version of the models.
const MARK: &[u8; 8] = b"FVFACE\0\x01";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaceHint {
    Closer,
    Back,
    Straight,
    Dark,
    Unclear,
    Eyes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaceError {
    NoCamera,
    /// Another program holds the camera.
    Busy,
    /// Cameras are turned off in the settings.
    Off,
    /// Nothing to compare with.
    NoFace,
    PasswordFirst(PasswordFirst),
    /// Adding: nobody came, or the head did not move.
    Idle,
    /// Adding: a picture of a face, or bad light.
    NotLive,
    Failed,
}

/// Rows and columns of the live picture while a face is added.
pub const VIEW: usize = 240;
/// Parts of the ring while a face is added.
pub const PARTS: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FaceEvent {
    /// The camera is on.
    Open,
    /// A face is seen; what keeps it from being recognised.
    Seen(Option<FaceHint>),
    /// Nobody is before the camera.
    Nobody,
    /// The person. The look is over.
    Right,
    /// Somebody else, and one try less. The look is over.
    Wrong,
    /// The look is over: nobody came, or it was not clear who; no try is used up.
    Nothing,
    /// The right face, but it may be a picture. The look is over.
    Picture,
    /// Adding: the head goes round now, and these parts of the ring are filled.
    Round([bool; PARTS]),
    /// Adding: another person came; it starts again.
    Another,
    /// Adding: the live picture, [`VIEW`] squared, red green blue.
    View(Vec<u8>),
    /// Adding: the face is kept.
    Added,
    Ended(FaceError),
}

impl FaceEvent {
    /// The camera is off after this one.
    pub fn is_last(&self) -> bool {
        matches!(self, Self::Right | Self::Wrong | Self::Nothing | Self::Picture | Self::Added | Self::Ended(_))
    }
}

fn dir(root: &Path, login: &str) -> Option<PathBuf> {
    is_plain(login).then(|| root.join(FACES).join(login))
}

fn file(root: &Path, login: &str, id: u32) -> Option<PathBuf> {
    Some(dir(root, login)?.join(id.to_string()))
}

/// Keeps an appearance: rows of numbers of one length.
pub fn keep(root: &Path, login: &str, id: u32, rows: &[Vec<f32>]) -> std::io::Result<()> {
    let bad = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
    let path = file(root, login, id).ok_or_else(bad)?;
    let long = rows.first().map_or(0, Vec::len);
    if long == 0 || rows.iter().any(|r| r.len() != long) {
        return Err(bad());
    }
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path.parent().ok_or_else(bad)?)?;
    let mut b = MARK.to_vec();
    b.extend((long as u32).to_le_bytes());
    b.extend(rows.iter().flatten().flat_map(|x| x.to_le_bytes()));
    write_private_bytes(&path, &b)
}

/// All rows kept of a person. A damaged or foreign file gives nothing.
pub fn kept(root: &Path, login: &str) -> Vec<Vec<f32>> {
    let one = |id: u32| -> Option<Vec<Vec<f32>>> {
        let b = fs::read(file(root, login, id)?).ok()?;
        let rest = b.strip_prefix(MARK)?;
        let (long, rest) = rest.split_first_chunk::<4>()?;
        let long = u32::from_le_bytes(*long) as usize;
        if long == 0 || long > 4096 || rest.is_empty() || rest.len() % (long * 4) != 0 {
            return None;
        }
        let all: Vec<f32> = rest.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        all.iter().all(|x| x.is_finite()).then(|| all.chunks(long).map(<[f32]>::to_vec).collect())
    };
    Policy::load(root).person(login).face.looks.iter().filter_map(|l| one(l.id)).flatten().collect()
}

pub fn remove(root: &Path, login: &str, id: u32) {
    if let Some(p) = file(root, login, id) {
        let _ = fs::remove_file(p);
    }
}

pub fn forget(root: &Path, login: &str) {
    if let Some(d) = dir(root, login) {
        let _ = fs::remove_dir_all(d);
    }
}

fn pictures_path(root: &Path, login: &str) -> Option<PathBuf> {
    dir(root, login).filter(|d| d.is_dir()).map(|d| d.join("pictures"))
}

fn pictures(root: &Path, login: &str) -> u32 {
    match pictures_path(root, login).map(fs::read_to_string) {
        Some(Ok(t)) => t.trim().parse().unwrap_or(PICTURES),
        Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => PICTURES,
        _ => 0,
    }
}

/// The person came in: the camera may look again.
pub(crate) fn wake(root: &Path, login: &str) {
    if let Some(p) = pictures_path(root, login) {
        let _ = fs::remove_file(p);
    }
}

/// Whether the face of `login` is wanted at all.
pub fn is_on(root: &Path, login: &str) -> bool {
    let f = Policy::load(root).person(login).face;
    f.unlock && !f.looks.is_empty()
}

/// Whether the camera may look for `login` right now. Reads small files, never the camera.
pub fn ready(root: &Path, login: &str) -> bool {
    is_on(root, login) && tries::password_first(root, login).is_none() && pictures(root, login) < PICTURES
}

/// Whether this computer has a camera for it and the program with its models.
pub fn has_camera() -> bool {
    Command::new(PROGRAM).arg("cameras").stdin(Stdio::null()).stderr(Stdio::null()).output().is_ok_and(|o| o.status.success())
}

/// A running look. Dropped: the camera goes off, and nothing more is reported.
pub struct FaceSession {
    live: Arc<AtomicBool>,
    /// The program leaves when its input ends.
    input: Option<ChildStdin>,
}

impl Drop for FaceSession {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
        self.input = None;
    }
}

type Sink = Box<dyn FnMut(FaceEvent) + Send>;

fn hint(word: Option<&str>) -> Option<FaceHint> {
    Some(match word? {
        "closer" => FaceHint::Closer,
        "back" => FaceHint::Back,
        "straight" => FaceHint::Straight,
        "dark" => FaceHint::Dark,
        "unclear" => FaceHint::Unclear,
        "eyes" => FaceHint::Eyes,
        _ => return None,
    })
}

/// One line of the program, with the picture that follows it.
fn parse(line: &str, from: &mut impl Read) -> Option<FaceEvent> {
    let mut w = line.split_whitespace();
    Some(match w.next()? {
        "open" => FaceEvent::Open,
        "seen" => FaceEvent::Seen(hint(w.next())),
        "nobody" => FaceEvent::Nobody,
        "right" => FaceEvent::Right,
        "wrong" => FaceEvent::Wrong,
        "nothing" => FaceEvent::Nothing,
        "picture" => FaceEvent::Picture,
        "round" => {
            let bits: u32 = w.next()?.parse().ok()?;
            FaceEvent::Round(std::array::from_fn(|i| bits >> i & 1 == 1))
        }
        "another" => FaceEvent::Another,
        "view" => {
            let mut v = vec![0; VIEW * VIEW * 3];
            from.read_exact(&mut v).ok()?;
            FaceEvent::View(v)
        }
        "added" => FaceEvent::Added,
        "ended" => FaceEvent::Ended(match w.next()? {
            "no-camera" => FaceError::NoCamera,
            "busy" => FaceError::Busy,
            "off" => FaceError::Off,
            "no-face" => FaceError::NoFace,
            "idle" => FaceError::Idle,
            "not-live" => FaceError::NotLive,
            _ => FaceError::Failed,
        }),
        _ => return None,
    })
}

fn leave(mut child: Child) {
    for _ in 0..20 {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// `judge` sees every event before it is told and may change it.
fn run(mut c: Command, mut sink: Sink, mut judge: impl FnMut(FaceEvent) -> FaceEvent + Send + 'static) -> FaceSession {
    c.env_clear().env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin").current_dir("/");
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let live = Arc::new(AtomicBool::new(true));
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(_) => {
            sink(FaceEvent::Ended(FaceError::Failed));
            return FaceSession { live, input: None };
        }
    };
    let (input, output) = (child.stdin.take(), child.stdout.take());
    let on = live.clone();
    let _ = std::thread::Builder::new().name("favor-face".into()).spawn(move || {
        let mut from = BufReader::new(output.expect("piped"));
        let mut line = String::new();
        let mut last = false;
        while !last {
            line.clear();
            let e = match from.read_line(&mut line) {
                Ok(n) if n > 0 => match parse(&line, &mut from) {
                    Some(e) => e,
                    None => FaceEvent::Ended(FaceError::Failed),
                },
                _ => FaceEvent::Ended(FaceError::Failed),
            };
            // A look that was given up counts for nothing.
            if !on.load(Ordering::Acquire) {
                break;
            }
            let e = judge(e);
            last = e.is_last();
            sink(e);
        }
        drop(from);
        leave(child);
    });
    FaceSession { live, input }
}

fn refuse(mut sink: impl FnMut(FaceEvent), why: FaceError) -> FaceSession {
    sink(FaceEvent::Ended(why));
    FaceSession { live: Arc::new(AtomicBool::new(false)), input: None }
}

/// One look of a few seconds for `login`. Only for unlocking the screen.
pub fn look(root: &Path, login: &str, sink: impl FnMut(FaceEvent) + Send + 'static) -> FaceSession {
    look_with(Command::new(PROGRAM), root, login, sink)
}

/// The same with a program given, for tests.
#[doc(hidden)]
pub fn look_with(mut program: Command, root: &Path, login: &str, sink: impl FnMut(FaceEvent) + Send + 'static) -> FaceSession {
    if let Some(p) = tries::password_first(root, login) {
        return refuse(sink, FaceError::PasswordFirst(p));
    }
    if !ready(root, login) {
        return refuse(sink, FaceError::NoFace);
    }
    program.arg("look").arg(root).arg(login);
    let (root, login) = (root.to_path_buf(), login.to_string());
    run(program, Box::new(sink), move |e| match e {
        FaceEvent::Right => {
            // The last try may have been used up by a finger meanwhile.
            if let Some(p) = tries::password_first(&root, &login) {
                return FaceEvent::Ended(FaceError::PasswordFirst(p));
            }
            tries::right(&root, &login);
            FaceEvent::Right
        }
        FaceEvent::Wrong if tries::wrong(&root, &login) => FaceEvent::Ended(FaceError::PasswordFirst(PasswordFirst::TriesUsedUp)),
        FaceEvent::Picture => {
            if let Some(p) = pictures_path(&root, &login) {
                let _ = write_private(&p, &(pictures(&root, &login) + 1).to_string());
            }
            FaceEvent::Picture
        }
        // Words that belong to adding only.
        FaceEvent::Added | FaceEvent::Round(_) | FaceEvent::View(_) | FaceEvent::Another => FaceEvent::Ended(FaceError::Failed),
        e => e,
    })
}

/// Learns an appearance of `login` and keeps it as `id`. The caller has asked for the password.
pub fn learn(root: &Path, login: &str, id: u32, sink: impl FnMut(FaceEvent) + Send + 'static) -> FaceSession {
    learn_with(Command::new(PROGRAM), root, login, id, sink)
}

#[doc(hidden)]
pub fn learn_with(mut program: Command, root: &Path, login: &str, id: u32, sink: impl FnMut(FaceEvent) + Send + 'static) -> FaceSession {
    program.arg("learn").arg(root).arg(login).arg(id.to_string());
    run(program, Box::new(sink), |e| match e {
        FaceEvent::Right | FaceEvent::Wrong | FaceEvent::Nothing | FaceEvent::Picture => FaceEvent::Ended(FaceError::Failed),
        e => e,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;

    fn anna(t: &Path) {
        let mut p = Policy::default();
        p.users.entry("anna".into()).or_default().face.add(1, "Face 1");
        p.save(t).unwrap();
        keep(t, "anna", 1, &[vec![0.5; 4], vec![-0.5; 4]]).unwrap();
        tries::password_typed(t, "anna");
    }

    /// A program that says `words` whatever it is asked.
    fn says(words: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", &format!("printf '{words}'; exec cat"), "sh"]);
        c
    }

    fn told(t: &Path, words: &str) -> Vec<FaceEvent> {
        let (tx, rx) = mpsc::channel();
        let _s = look_with(says(words), t, "anna", move |e| {
            let _ = tx.send(e);
        });
        let mut all = Vec::new();
        while let Ok(e) = rx.recv_timeout(Duration::from_secs(5)) {
            let last = e.is_last();
            all.push(e);
            if last {
                break;
            }
        }
        all
    }

    #[test]
    fn a_face_is_kept_for_root_alone_and_goes_with_the_person() {
        let t = tempfile::tempdir().unwrap();
        anna(t.path());
        let f = file(t.path(), "anna", 1).unwrap();
        assert_eq!(kept(t.path(), "anna"), [vec![0.5; 4], vec![-0.5; 4]]);
        assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(f.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(kept(t.path(), "ivan").is_empty() && keep(t.path(), "../x", 1, &[vec![1.0]]).is_err());
        for bad in [&b"FVFACE\0\x02\x04\0\0\0"[..], b"FVFACE\0\x01\x04\0\0\0\0\0\0\x7f", b"", b"x"] {
            fs::write(&f, bad).unwrap();
            assert!(kept(t.path(), "anna").is_empty(), "{bad:?}");
        }
        crate::forget(t.path(), "anna").join().unwrap();
        assert!(!f.parent().unwrap().exists() && !is_on(t.path(), "anna"));
    }

    #[test]
    fn wrong_faces_and_fingers_share_five_tries() {
        let t = tempfile::tempdir().unwrap();
        anna(t.path());
        assert_eq!(told(t.path(), "open\\nseen dark\\nseen\\nright\\n"), [FaceEvent::Open, FaceEvent::Seen(Some(FaceHint::Dark)), FaceEvent::Seen(None), FaceEvent::Right]);
        for _ in 0..3 {
            tries::wrong(t.path(), "anna");
        }
        assert_eq!(told(t.path(), "open\\nwrong\\n").last(), Some(&FaceEvent::Wrong));
        // Nobody there and nothing clear costs nothing.
        assert_eq!(told(t.path(), "open\\nnobody\\nnothing\\n").last(), Some(&FaceEvent::Nothing));
        assert!(ready(t.path(), "anna"));
        let used = FaceEvent::Ended(FaceError::PasswordFirst(PasswordFirst::TriesUsedUp));
        assert_eq!(told(t.path(), "open\\nwrong\\n").last(), Some(&used));
        assert_eq!(told(t.path(), "right\\n"), [used], "the program is not even started");
        tries::password_typed(t.path(), "anna");
        assert_eq!(told(t.path(), "right\\n"), [FaceEvent::Right]);
    }

    #[test]
    fn after_a_few_photos_the_camera_stays_off() {
        let t = tempfile::tempdir().unwrap();
        anna(t.path());
        for _ in 0..PICTURES {
            assert!(ready(t.path(), "anna"));
            assert_eq!(told(t.path(), "picture\\n"), [FaceEvent::Picture]);
        }
        assert!(!ready(t.path(), "anna"));
        assert_eq!(tries::password_first(t.path(), "anna"), None, "a finger still works");
        tries::right(t.path(), "anna");
        assert!(ready(t.path(), "anna"));
    }

    #[test]
    fn the_password_comes_first_and_the_switch_counts() {
        let t = tempfile::tempdir().unwrap();
        anna(t.path());
        tries::forget(t.path(), "anna");
        assert_eq!(told(t.path(), "right\\n"), [FaceEvent::Ended(FaceError::PasswordFirst(PasswordFirst::AfterStart))]);
        tries::password_typed(t.path(), "anna");
        let mut p = Policy::load(t.path());
        p.users.get_mut("anna").unwrap().face.unlock = false;
        p.save(t.path()).unwrap();
        assert_eq!(told(t.path(), "right\\n"), [FaceEvent::Ended(FaceError::NoFace)]);
    }

    #[test]
    fn a_program_that_fails_or_talks_nonsense_lets_nobody_in() {
        let t = tempfile::tempdir().unwrap();
        anna(t.path());
        let failed = [FaceEvent::Ended(FaceError::Failed)];
        assert_eq!(told(t.path(), "hello\\nright\\n"), failed);
        assert_eq!(told(t.path(), "added\\nright\\n"), failed);
        let (tx, rx) = mpsc::channel();
        let mut c = Command::new("/bin/true");
        c.env("X", "");
        let _s = look_with(c, t.path(), "anna", move |e| {
            let _ = tx.send(e);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), failed[0]);
    }

    #[test]
    fn a_dropped_look_says_nothing_more_and_ends_the_program() {
        let t = tempfile::tempdir().unwrap();
        anna(t.path());
        let (tx, rx) = mpsc::channel();
        let left = t.path().join("left");
        let mut c = Command::new("/bin/sh");
        c.args(["-c", &format!("echo open; cat; echo wrong; touch {}", left.display()), "sh"]);
        let s = look_with(c, t.path(), "anna", move |e| {
            let _ = tx.send(e);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), FaceEvent::Open);
        drop(s);
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_err());
        for _ in 0..50 {
            if left.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(left.exists());
        assert!(!tries::wrong(t.path(), "anna"), "the late word was not counted");
    }

    #[test]
    fn a_picture_follows_its_line() {
        let mut v = std::io::Cursor::new(vec![7u8; VIEW * VIEW * 3]);
        assert_eq!(parse("view\n", &mut v), Some(FaceEvent::View(vec![7; VIEW * VIEW * 3])));
        assert_eq!(parse("view\n", &mut v), None);
        assert_eq!(parse("round 5\n", &mut v), Some(FaceEvent::Round([true, false, true, false, false, false, false, false])));
    }
}
