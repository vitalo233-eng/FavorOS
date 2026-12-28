//! `favor-fingerprint`            the service, for as long as somebody uses it
//! `favor-fingerprint present`    whether this device has such a reader and it is of use
//! `favor-fingerprint probe [--image DIR]`  starts the reader once, says what it is and switches it
//!                                off; reads no finger and stores nothing
//!
//! For the first try on a new device, step by step. Every one shows what the secure world asked
//! of its storage (RPMB) and the count of writes to it before and after. With `--write` the
//! secure world may write there while it sets or checks a password, and at no other time; what is
//! written there cannot be undone. Passwords come from the standard input.
//!
//! `… keymaster version`          the version of the key application
//! `… finger key`                 hands the key of the permissions to the reader; stores nothing
//! `… finger ready`               the same with the files of the reader, in our own folder
//! `… finger picture`             compares lit pictures without a finger, for a reader under the screen
//! `… finger storage LOGIN`       whether the reader finds again what it stored; needs no finger
//! `… calibration FOLDER`         copies the factory calibration from `persist`, once
//! `… password places LOGIN`      how many places for passwords are taken; writes nothing
//! `… password rehearse LOGIN`    what setting one would write first; it is refused
//! `… password set LOGIN --write`       sets the password of the account in the secure world
//! `… password check LOGIN --write`     gets a permission for it and shows its parts
//! `… finger rehearse LOGIN --write`    all of it up to the finger, then calls it off
//! `… finger add LOGIN NAME --write`    adds a finger, `right-index-finger`…
//! `… finger check LOGIN`         looks for a finger of the account
//! `… finger remove LOGIN NAME`

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use favor_fingerprint::pass::{self, Gatekeeper, World};
use favor_fingerprint::prints::{Print, Prints};
use favor_fingerprint::sensor::{Failure, Hint, News, Reader};
use favor_fingerprint::service::Service;
use favor_fingerprint::screen::ScreenReader;
use favor_fingerprint::side::{NoPasses, Passes, SideReader};
use favor_fingerprint::{app, board, calibration, files, rpmb, tee};

const PRINTS: &str = "/var/lib/fprint/secure-world.toml";
/// As `fprintd`.
const IDLE: Duration = Duration::from_secs(30);

type Files = Option<(PathBuf, files::Log)>;

/// The reader of the kind the device has.
fn reader_of(board: &'static board::Board, passes: Arc<dyn Passes>, files: Files) -> Box<dyn Reader> {
    match &board.spot {
        Some(spot) => Box::new(ScreenReader { board, spot, firmware: None, passes, files }),
        None => Box::new(SideReader { board, firmware: None, passes, files }),
    }
}

/// The reader as the service uses it.
fn reader() -> Option<Box<dyn Reader>> {
    let board = board::this()?;
    let passes: Arc<dyn Passes> = if board.tried { Arc::new(Gatekeeper::new(Path::new(pass::FOLDER))) } else { Arc::new(NoPasses) };
    Some(reader_of(board, passes, Some((pass::FOLDER.into(), files::Log::default()))))
}

/// Of use: a finger can be added, or one is known.
fn present() -> Result<(), String> {
    let r = reader().ok_or("this device has no known reader")?;
    match r.can_enroll() {
        Err(why) if Prints::load(Path::new(PRINTS)).map_err(|e| e.to_string())?.is_empty() => Err(why),
        _ => Ok(()),
    }
}

fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let r = reader().ok_or("this device has no known reader")?;
    Service::start(r, PRINTS.into(), 0)?.wait(IDLE);
    Ok(())
}

fn probe(firmware: Option<PathBuf>) -> Result<(), Failure> {
    let board = board::this().ok_or_else(|| Failure::Broken("this device has no known reader".into()))?;
    println!("board: {}, application {}", board.compatible, board.app);
    println!("storage for the secure world: none, any request to store is refused");
    if let Some(spot) = &board.spot {
        drop(ScreenReader { board, spot, firmware, passes: Arc::new(NoPasses), files: None }.start(&mut |step| println!("ok: {step}"))?);
        println!("ok: application unloaded");
        return Ok(());
    }
    let r = SideReader { board, firmware, passes: Arc::new(NoPasses), files: None };
    let mut s = r.start(&mut |step| println!("ok: {step}"))?;
    let c = s.detect()?;
    println!("ok: chip kind {:#x}, series {:#x}, up to {} fingers", c.kind, c.series, c.fingers);
    let m = s.init()?;
    println!(
        "ok: init, {} x {} points, factory data {}, application version {:#x}",
        m.rows,
        m.columns,
        if m.factory_data { "valid" } else { "not valid" },
        m.application
    );
    s.exit()?;
    println!("ok: closed");
    drop(s);
    println!("ok: application unloaded, reader switched off");
    Ok(())
}

type Done = Result<(), Box<dyn std::error::Error>>;

fn ok(step: &str) {
    println!("{}{step}", if step.starts_with(' ') { "" } else { "ok: " });
}

fn show(before: u32, seen: &rpmb::Record) -> Done {
    let s = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
    println!("requests of the secure world to RPMB: {} read, {} written, {} refused", s.reads, s.writes, s.refused);
    s.log.iter().for_each(|l| println!("  {l}"));
    let after = rpmb::write_counter(&mut rpmb::Ufs::open()?)?;
    println!("write counter of RPMB: {before} before, {after} after");
    Ok(())
}

fn alone() -> Done {
    let others = app::others();
    if others.is_empty() { Ok(()) } else { Err(format!("the secure world is in use by {}", others.join(", ")).into()) }
}

fn keymaster_version() -> Done {
    alone()?;
    let before = rpmb::write_counter(&mut rpmb::Ufs::open()?)?;
    let tee = tee::Tee::open()?;
    ok("QTEE answers");
    let w = World::open(&tee, &mut ok);
    if let Ok(w) = &w {
        show(before, &w.seen)?;
    } else {
        println!("write counter of RPMB: {before} before, {} after", rpmb::write_counter(&mut rpmb::Ufs::open()?)?);
    }
    w.map(|_| ()).map_err(Into::into)
}

/// The key of the permissions, from the key application to the reader. It is encrypted for the
/// application of the reader, so that has to run. `files`: with its files in reach, and with its
/// algorithms started, as for adding a finger. RPMB is not offered at all.
fn finger_key(files: bool) -> Done {
    let before = rpmb::write_counter(&mut rpmb::Ufs::open()?)?;
    let done = shown(|gate, board, log| {
        let kept = files.then(|| (pass::FOLDER.into(), log.clone()));
        if let Some(spot) = &board.spot {
            drop(ScreenReader { board, spot, firmware: None, passes: gate.clone(), files: kept }.start(&mut ok)?);
            ok("key of the permissions received from keymaster64 and accepted by the application of the reader");
            return Ok(());
        }
        let r = SideReader { board, firmware: None, passes: gate.clone(), files: kept };
        let mut s = r.start(&mut ok)?;
        let c = s.detect()?;
        s.init()?;
        ok("reader answers");
        if files {
            println!("needs the table of living fingers: {}, of palms: {}", c.live, c.palm);
            s.ready()?;
            ok("algorithms of the reader started");
        }
        s.key()?;
        ok("key of the permissions received from keymaster64 and accepted by the application of the reader");
        s.exit()?;
        Ok(())
    });
    println!("write counter of RPMB: {before} before, {} after", rpmb::write_counter(&mut rpmb::Ufs::open()?)?);
    done
}

/// The light, the calibration and the algorithm of a reader under the screen. Somebody has to
/// have switched the screen on.
fn finger_picture() -> Done {
    shown(|gate, board, log| {
        let spot = board.spot.as_ref().ok_or("only for a reader under the screen")?;
        let files = Some((pass::FOLDER.into(), log.clone()));
        let mut s = ScreenReader { board, spot, firmware: None, passes: gate.clone(), files }.start(&mut ok)?;
        // A number no account gets.
        for _ in 0..3 {
            let t = std::time::Instant::now();
            let e = s.trial(u32::MAX)?;
            println!("picture compared: answer {e}, {} ms", t.elapsed().as_millis());
        }
        Ok(())
    })
}

/// Runs `work` with the reader and shows what became of the storages, also when it failed.
fn shown(work: impl FnOnce(&Arc<Gatekeeper>, &'static board::Board, &files::Log) -> Done) -> Done {
    let board = board::this().ok_or("this device has no known reader")?;
    shown_gate(|gate| {
        let log = files::Log::default();
        let done = work(gate, board, &log);
        let l = log.lock().unwrap_or_else(|e| e.into_inner());
        println!("files of the secure world: {} requests", l.len());
        l.iter().for_each(|l| println!("  {l}"));
        done
    })
}

/// The same, with the reader as the service uses it.
fn shown_reader(work: impl FnOnce(&Arc<Gatekeeper>, &dyn Reader, &files::Log) -> Done) -> Done {
    shown(|g, board, log| work(g, &*reader_of(board, g.clone(), Some((pass::FOLDER.into(), log.clone()))), log))
}

/// The same for the password check, which needs no known reader.
fn shown_gate(work: impl FnOnce(&Arc<Gatekeeper>) -> Done) -> Done {
    alone()?;
    let gate = Arc::new(Gatekeeper::new(Path::new(pass::FOLDER)));
    let done = work(&gate);
    match gate.seen() {
        Some((before, seen)) => show(before, &seen)?,
        None => println!("RPMB was not offered to the secure world"),
    }
    done
}

fn calibration_copy(folder: &str) -> Done {
    match calibration::copy(Path::new(pass::FOLDER), folder)? {
        Some(n) => println!("ok: {n} files copied from persist, which was only read"),
        None => ok("there is a copy already; persist not opened"),
    }
    Ok(())
}

fn password_places(login: &str) -> Done {
    shown_gate(|g| {
        match g.places(login)? {
            Some((taken, all, ours)) => {
                println!("ok: {taken} of {all} places taken; this account has {}", if ours { "one: it stays the same" } else { "none yet" });
            }
            None => ok("the table is known; the places were counted at the first question since the start"),
        }
        Ok(())
    })
}

fn password_rehearse(login: &str) -> Done {
    shown_gate(|g| {
        if g.rehearse(login)? {
            ok("refused, nothing written; what was wanted is below");
            Ok(())
        } else {
            Err("a password was set without a writing".into())
        }
    })
}

fn password_set(login: &str) -> Done {
    let p = pass::read_password(std::io::stdin())?;
    shown_gate(|g| {
        if g.is_set(login)? {
            println!("a password was set before; it is replaced");
        }
        g.set(login, &p)?;
        ok("password set, handle kept");
        Ok(())
    })
}

fn password_check(login: &str) -> Done {
    let p = pass::read_password(std::io::stdin())?;
    shown_gate(|g| {
        let t = g.check(login, &p, 0x1122_3344_5566_7788)?;
        ok("password right, permission received");
        println!("version {}, for the right challenge: {}", t[0], t[1..9] == 0x1122_3344_5566_7788u64.to_le_bytes());
        println!("kind {} (1 is a password), signature there: {}", u32::from_be_bytes([t[25], t[26], t[27], t[28]]), t[37..] != [0; 32]);
        Ok(())
    })
}

/// Set after two minutes, so that the reader is always switched off in the end.
fn stop() -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(120));
        s.store(true, Ordering::Release);
    });
    stop
}

fn news(n: News) {
    match n {
        News::Down => println!("finger on the reader"),
        News::Up => println!("finger lifted"),
        News::Stage => println!("reading kept, once more"),
        News::Hint(Hint::Lift) => println!("not used: this part of the finger is known already, move it a little"),
        News::Hint(h) => println!("not used: {h:?}"),
    }
}

/// The files of the reader, without a finger and without RPMB: a number is stored, the
/// application unloaded and started again, and asked for the number.
fn finger_storage(login: &str) -> Done {
    let mut prints = Prints::load(Path::new(PRINTS))?;
    if !prints.of(login).is_empty() {
        return Err("this account has fingers already; the test would void their number".into());
    }
    let person = prints.person(login)?;
    shown(|g, board, log| {
        if board.spot.is_some() {
            return Err("only for a reader in the power button".into());
        }
        let r = SideReader { board, firmware: None, passes: g.clone(), files: Some((pass::FOLDER.into(), log.clone())) };
        let start = || -> Result<_, Failure> {
            let mut s = r.start(&mut |_| {})?;
            s.detect()?;
            s.init()?;
            s.ready()?;
            Ok(s)
        };
        let mut s = start()?;
        ok("reader ready");
        let stored = s.new_number(person)?;
        s.exit()?;
        drop(s);
        kept(log)?;
        ok("stored; application unloaded");
        let mut s = start()?;
        let found = s.number(person)?;
        s.exit()?;
        if found != stored {
            return Err("after a new start the application does not find what it stored".into());
        }
        ok("after a new start the application found what it stored: fingers can be kept");
        Ok(())
    })
}

/// An error if anything the reader stored was not kept.
fn kept(log: &files::Log) -> Result<(), Failure> {
    match log.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|l| l.starts_with(files::FAILED)) {
        Some(l) => Err(Failure::Broken(format!("the files of the reader: {l}"))),
        None => Ok(()),
    }
}

fn finger_add(login: &str, slot: &str) -> Done {
    let p = pass::read_password(std::io::stdin())?;
    let mut prints = Prints::load(Path::new(PRINTS))?;
    shown_reader(|g, r, log| {
        if !g.is_set(login)? {
            return Err("no password was set for this account: `password set` first".into());
        }
        g.prove(login, p);
        let person = prints.person(login)?;
        let mut s = r.open()?;
        // Better now than after the last touch.
        kept(log)?;
        ok("reader ready");
        let place = if r.place() == "screen" { "the reader under the screen" } else { "the power button" };
        println!("Put the finger on {place} for a second, lift it, and again, a little differently each time.");
        println!("About 20 times; two minutes at most.");
        let finger = s.enroll(person, &stop(), &mut news)?;
        prints.add(Print { login: login.into(), person, slot: slot.into(), finger })?;
        ok("finger added");
        Ok(())
    })
}

/// Everything of adding a finger up to the finger itself.
fn finger_rehearse(login: &str) -> Done {
    let p = pass::read_password(std::io::stdin())?;
    let person = Prints::load(Path::new(PRINTS))?.person(login)?;
    shown_reader(|g, r, _| {
        if !g.is_set(login)? {
            return Err("no password was set for this account: `password set` first".into());
        }
        g.prove(login, p);
        let mut s = r.open()?;
        ok("reader ready");
        match s.enroll(person, &AtomicBool::new(true), &mut news) {
            Err(Failure::Stopped) => {
                ok("permission accepted, adding of a finger begun and called off; all is ready for the finger");
                Ok(())
            }
            Err(e) => Err(e.into()),
            Ok(_) => Err("a finger was added without waiting for one".into()),
        }
    })
}

fn finger_check(login: &str) -> Done {
    let prints = Prints::load(Path::new(PRINTS))?.of(login);
    let person = prints.first().ok_or("no fingers of this account")?.person;
    shown_reader(|_, r, _| {
        let mut s = r.open()?;
        ok("reader ready; touch it");
        match s.verify(person, &stop(), &mut news)? {
            Some(f) => match prints.iter().find(|p| p.finger == f) {
                Some(p) => println!("MATCH: {}", p.slot),
                None => println!("a finger that is not in the list"),
            },
            None => println!("NO MATCH"),
        }
        Ok(())
    })
}

fn finger_remove(login: &str, slot: &str) -> Done {
    let mut prints = Prints::load(Path::new(PRINTS))?;
    let p = prints.of(login).into_iter().find(|p| p.slot == slot).ok_or("no such finger")?;
    shown_reader(|_, r, _| {
        r.open()?.remove(p.person, p.finger)?;
        prints.remove(&p)?;
        ok("finger removed");
        Ok(())
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = |r: Result<(), String>| match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("favor-fingerprint: {e}");
            ExitCode::FAILURE
        }
    };
    let firmware = match args[..] {
        [] => return done(serve().map_err(|e| e.to_string())),
        ["present"] => return done(present()),
        ["probe"] | ["keymaster", "version"] | ["finger", "key" | "ready" | "picture"] | ["calibration", _] | ["password", "places" | "rehearse", _] | ["finger", "check" | "storage", _] | ["finger", "remove", _, _] => None,
        ["password", "set" | "check", _, "--write"] | ["finger", "rehearse", _, "--write"] | ["finger", "add", _, _, "--write"] => None,
        ["password", "set" | "check", _] | ["finger", "rehearse", _] | ["finger", "add", _, _] => {
            eprintln!("favor-fingerprint: the secure world writes to its storage for this, and that cannot be undone. Allow it with --write");
            return ExitCode::from(2);
        }
        ["probe", "--image", dir] => Some(PathBuf::from(dir)),
        _ => {
            eprintln!("usage: favor-fingerprint [present | probe [--image DIR] | keymaster version | finger key|ready|picture | finger storage LOGIN | calibration FOLDER | password places|rehearse LOGIN | password set|check LOGIN --write | finger rehearse LOGIN --write | finger add LOGIN NAME --write | finger check LOGIN | finger remove LOGIN NAME]");
            return ExitCode::from(2);
        }
    };
    // SAFETY: geteuid is always safe. Only root sees who else uses the secure world.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("favor-fingerprint: needs root");
        return ExitCode::from(2);
    }
    let step = match args[..] {
        ["keymaster", "version"] => Some(keymaster_version()),
        ["finger", "key"] => Some(finger_key(false)),
        ["finger", "ready"] => Some(finger_key(true)),
        ["finger", "picture"] => Some(finger_picture()),
        ["calibration", folder] => Some(calibration_copy(folder)),
        ["password", "places", login] => Some(password_places(login)),
        ["password", "rehearse", login] => Some(password_rehearse(login)),
        ["password", "set", login, ..] => Some(password_set(login)),
        ["password", _, login, ..] => Some(password_check(login)),
        ["finger", "add", login, slot, ..] => Some(finger_add(login, slot)),
        ["finger", "rehearse", login, ..] => Some(finger_rehearse(login)),
        ["finger", "check", login] => Some(finger_check(login)),
        ["finger", "storage", login] => Some(finger_storage(login)),
        ["finger", _, login, slot] => Some(finger_remove(login, slot)),
        _ => None,
    };
    if let Some(r) = step {
        return match r {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                println!("failed: {e}");
                ExitCode::FAILURE
            }
        };
    }
    match probe(firmware) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            println!("failed: {e}");
            let others = app::others();
            if !others.is_empty() {
                println!("the secure world is open in: {}", others.join(", "));
            }
            ExitCode::FAILURE
        }
    }
}
