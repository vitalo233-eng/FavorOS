//! Work with the files themselves. The window may run with the rights of the system, the files
//! belong to a person: they are read and written by a child process with that person's rights.

use crate::{pack, place};
use favor_config::tr;
use favor_fileops::fsops;
use favor_fileops::xbel::{file_uri_to_path, path_to_file_uri};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// Argument of the child; the program must answer to it by calling [`serve`].
pub const JOB: &str = "--job";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    /// One zip in the folder.
    Pack,
    /// Copies in the folder.
    Copy,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Done {
    pub made: Vec<PathBuf>,
    /// What did not work, a line for each file.
    pub problems: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Stopped {
    Cancelled,
    Failed(String),
}

/// Ends the job; half-made files are removed by it.
#[derive(Clone, Default)]
pub struct Stopper(Arc<Mutex<Option<ChildStdin>>>);

impl Stopper {
    pub fn stop(&self) {
        if let Ok(mut s) = self.0.lock() {
            s.take();
        }
    }
}

/// Waits for the end: call it from a thread. `percent` is told how far it is.
pub fn run(job: Job, dir: &Path, paths: &[PathBuf], stop: &Stopper, percent: impl FnMut(u8)) -> Result<Done, Stopped> {
    let me = std::env::current_exe().map_err(|e| Stopped::Failed(e.to_string()))?;
    let mut c = Command::new(me);
    c.args([JOB, if job == Job::Pack { "pack" } else { "copy" }, favor_config::i18n::lang()]);
    favor_fileops::unpriv::as_session_user(&mut c);
    talk(c, dir, paths, stop, percent)
}

fn talk(mut c: Command, dir: &Path, paths: &[PathBuf], stop: &Stopper, mut percent: impl FnMut(u8)) -> Result<Done, Stopped> {
    let failed = |e: std::io::Error| Stopped::Failed(e.to_string());
    let mut child = c.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(failed)?;
    if let Some(mut i) = child.stdin.take() {
        let list: String = std::iter::once(dir).chain(paths.iter().map(PathBuf::as_path)).map(|p| path_to_file_uri(p) + "\n").collect();
        i.write_all(format!("{list}\n").as_bytes()).map_err(failed)?;
        // Kept open: closing it tells the child to stop.
        if let Ok(mut s) = stop.0.lock() {
            *s = Some(i);
        }
    }
    let mut done = Done::default();
    let mut end = None;
    for line in BufReader::new(child.stdout.take().into_iter().next().ok_or(Stopped::Cancelled)?).lines().map_while(Result::ok) {
        let (word, rest) = line.split_once(' ').unwrap_or((&line, ""));
        match word {
            "%" => percent(rest.parse().unwrap_or(0)),
            "made" => done.made.extend(file_uri_to_path(rest)),
            "problem" => done.problems.push(rest.into()),
            "failed" => end = Some(Err(Stopped::Failed(rest.into()))),
            "cancelled" => end = Some(Err(Stopped::Cancelled)),
            "done" => end = Some(Ok(())),
            _ => {}
        }
    }
    stop.stop();
    let _ = child.wait();
    match end {
        Some(Ok(())) => Ok(done),
        Some(Err(e)) => Err(e),
        None => Err(Stopped::Failed(tr!("работа прервалась", "the work broke off", "робота перервалася"))),
    }
}

/// The child: `args` are those after [`JOB`].
pub fn serve(args: &[String]) {
    favor_config::i18n::set_lang(args.get(1).map_or("en", String::as_str));
    let mut stdin = BufReader::new(std::io::stdin());
    let mut list = Vec::new();
    let mut line = String::new();
    while stdin.read_line(&mut line).is_ok_and(|n| n > 1) {
        list.extend(file_uri_to_path(line.trim_end()));
        line.clear();
    }
    let stopped = Arc::new(AtomicBool::new(false));
    let told = stopped.clone();
    std::thread::spawn(move || {
        let _ = stdin.read_to_end(&mut Vec::new());
        told.store(true, Relaxed);
    });
    let Some((dir, paths)) = list.split_first() else { return say("failed", "") };
    let total = paths.iter().map(|p| fsops::tree_size(p)).sum::<u64>().max(1);
    let (mut read, mut told) = (0u64, 0);
    let mut moved = |n: u64| {
        read += n;
        let p = (read.min(total) as u128 * 100 / total as u128) as u64;
        if p > told {
            told = p;
            say("%", &p.to_string());
        }
        !stopped.load(Relaxed)
    };
    let r = match args.first().map(String::as_str) {
        Some("pack") => pack_into(dir, paths, &mut moved),
        Some("copy") => copy_into(dir, paths, &mut moved),
        _ => Err("?".into()),
    };
    match r {
        _ if stopped.load(Relaxed) && r.is_err() => say("cancelled", ""),
        Ok(d) => {
            d.made.iter().for_each(|p| say("made", &path_to_file_uri(p)));
            d.problems.iter().for_each(|p| say("problem", p));
            say("done", "");
        }
        Err(e) => say("failed", &e),
    }
}

fn say(word: &str, rest: &str) {
    // The window may be gone; the work ends by itself then.
    let _ = writeln!(std::io::stdout(), "{word} {}", rest.replace('\n', " "));
}

fn pack_into(dir: &Path, paths: &[PathBuf], moved: &mut dyn FnMut(u64) -> bool) -> Result<Done, String> {
    let name = match paths {
        [one] => {
            let n = one.file_name().unwrap_or_default().to_string_lossy();
            let stem = if one.is_dir() { &*n } else { n.rsplit_once('.').map_or(&*n, |(s, _)| if s.is_empty() { &*n } else { s }) };
            stem.chars().take(80).collect()
        }
        _ => tr!("Файлы", "Files", "Файли"),
    };
    let tmp = dir.join(format!(".favor-pack-{}.tmp", std::process::id()));
    let f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|e| format!("{}: {e}", dir.display()))?;
    let clean = |e: String| {
        let _ = std::fs::remove_file(&tmp);
        e
    };
    let (n, problems) = pack::zip(paths, f, moved).map_err(|e| clean(e.to_string()))?;
    if n == 0 {
        return Err(clean(problems.join("; ")));
    }
    for _ in 0..100 {
        let to = fsops::unique_name(dir, &format!("{name}.zip"));
        match place::rename_new(&tmp, &to) {
            Ok(()) => return Ok(Done { made: vec![to], problems }),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(clean(e.to_string())),
        }
    }
    Err(clean(std::io::Error::from(std::io::ErrorKind::AlreadyExists).to_string()))
}

fn copy_into(dir: &Path, paths: &[PathBuf], moved: &mut dyn FnMut(u64) -> bool) -> Result<Done, String> {
    let mut d = Done::default();
    for p in paths {
        if !moved(0) {
            return Err(String::new());
        }
        match fsops::paste_progress(p, dir, false, moved) {
            Ok(to) => d.made.push(to),
            Err(_) if !moved(0) => return Err(String::new()),
            Err(e) => d.problems.push(format!("{}: {e}", crate::shown_name(p))),
        }
    }
    if d.made.is_empty() && !d.problems.is_empty() { Err(d.problems.join("; ")) } else { Ok(d) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_and_copies_without_overwriting() {
        let d = tempfile::tempdir().unwrap();
        let (a, b, to) = (d.path().join("a.txt"), d.path().join("b"), d.path().join("to"));
        std::fs::create_dir_all(b.join("in")).unwrap();
        std::fs::create_dir(&to).unwrap();
        std::fs::write(&a, "a").unwrap();
        std::fs::write(b.join("in/c"), "c").unwrap();
        std::fs::write(to.join("a.txt"), "mine").unwrap();
        std::fs::write(to.join("a.zip"), "mine").unwrap();
        let go = &mut |_| true;
        let r = copy_into(&to, &[a.clone(), b.clone(), d.path().join("gone")], go).unwrap();
        assert_eq!((r.made.len(), r.problems.len()), (2, 1));
        assert_eq!(std::fs::read(to.join("b/in/c")).unwrap(), b"c", "folders come whole");
        assert_eq!(std::fs::read(to.join("a.txt")).unwrap(), b"mine");
        let r = pack_into(&to, std::slice::from_ref(&a), go).unwrap();
        assert_eq!(r.made, [to.join("a (2).zip")]);
        assert_eq!(std::fs::read(to.join("a.zip")).unwrap(), b"mine");
        // Stopped or impossible: nothing is left behind.
        let before = std::fs::read_dir(&to).unwrap().count();
        assert!(pack_into(&to, &[a.clone()], &mut |_| false).is_err());
        assert!(pack_into(&to, &[d.path().join("gone")], go).is_err());
        assert!(pack_into(&d.path().join("no"), &[a.clone()], go).is_err());
        assert_eq!(std::fs::read_dir(&to).unwrap().count(), before);
        assert!(a.exists() && b.exists());
    }

    #[test]
    fn hears_the_child() {
        let sh = |s: &str| {
            let mut c = Command::new("sh");
            c.args(["-c", s]);
            c
        };
        let mut seen = vec![];
        let r = talk(sh("read d; read p; echo '% 40'; echo \"made $p\"; echo 'problem x: no'; echo done"), Path::new("/"), &["/a b".into()], &Stopper::default(), |p| seen.push(p));
        assert_eq!(r, Ok(Done { made: vec!["/a b".into()], problems: vec!["x: no".into()] }));
        assert_eq!(seen, [40]);
        assert!(matches!(talk(sh("true"), Path::new("/"), &[], &Stopper::default(), |_| ()), Err(Stopped::Failed(_))));
        // Closing the pipe is what stops it.
        let stop = Stopper::default();
        let s = stop.clone();
        std::thread::spawn(move || {
            while s.0.lock().unwrap().is_none() {
                std::thread::yield_now();
            }
            s.stop();
        });
        assert_eq!(talk(sh("cat >/dev/null; echo cancelled"), Path::new("/"), &[], &stop, |_| ()), Err(Stopped::Cancelled));
    }
}
