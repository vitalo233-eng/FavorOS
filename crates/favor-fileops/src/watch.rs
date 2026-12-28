//! Folder watcher on Linux `inotify`, the way GIO's local file monitor (which Nautilus uses)
//! works: the thread sleeps until the kernel reports something, never on a timer. One watch per
//! folder shown (every tab), with the same event mask as GIO (`inotify-path.c`).
//!
//! * Files added, removed or renamed are reported 100 ms after the first event (a burst comes as
//!   one); while such changes keep coming (`cp -r`, an unpacked archive) the pause grows by
//!   250 ms per report up to 2 s and drops back after a quiet second — Nautilus's view throttle.
//! * A file only written to is reported at most every 800 ms (GIO's rate limit for "changed").
//! * The folder itself deleted, moved away or unmounted: [`WatchEvent::Gone`] at once, so the
//!   window can go up to a folder that still exists (Nautilus does the same).
//! * A full kernel queue (`IN_Q_OVERFLOW`) — events were lost: every folder is re-read.

use std::collections::HashMap;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

/// What happened to a watched folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// Something in it was added, removed, renamed or changed.
    Changed(PathBuf),
    /// The folder is no longer there (deleted, moved, its drive unmounted).
    Gone(PathBuf),
}

const FIRST_DELAY: Duration = Duration::from_millis(100);
const DELAY_STEP: Duration = Duration::from_millis(250);
const MAX_DELAY: Duration = Duration::from_millis(2000);
const QUIET: Duration = Duration::from_millis(1000);
const RATE_LIMIT: Duration = Duration::from_millis(800);

/// Events that change which files a folder lists.
const STRUCTURE: u32 = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO;

/// Same as GIO's `IN_DIR_MASK`, for folders only.
const MASK: u32 = libc::IN_MODIFY
    | libc::IN_ATTRIB
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_DELETE
    | libc::IN_CREATE
    | libc::IN_DELETE_SELF
    | libc::IN_UNMOUNT
    | libc::IN_MOVE_SELF
    | libc::IN_CLOSE_WRITE
    | libc::IN_ONLYDIR;

const SELF_GONE: u32 = libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_UNMOUNT | libc::IN_IGNORED;

enum Cmd {
    Watch(Vec<PathBuf>),
    Stop,
}

pub struct DirWatcher {
    tx: Sender<Cmd>,
    /// eventfd that wakes the thread for a command (it otherwise sleeps in poll).
    wake: libc::c_int,
    /// The set last sent: asking for the same folders again costs nothing.
    last: std::sync::Mutex<Vec<PathBuf>>,
}

impl DirWatcher {
    pub fn new<F>(on_event: F) -> Self
    where
        F: Fn(WatchEvent) + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<Cmd>();
        // SAFETY: eventfd with valid flags; the thread owns and closes it.
        let wake = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        let _ = std::thread::Builder::new().name("files-watch".into()).spawn(move || run_loop(rx, wake, on_event));
        Self { tx, wake, last: Default::default() }
    }

    /// Watches exactly these folders (the ones shown); the others are dropped.
    pub fn watch_set(&self, dirs: Vec<PathBuf>) {
        if let Ok(mut last) = self.last.lock() {
            if *last == dirs {
                return;
            }
            *last = dirs.clone();
        }
        let _ = self.tx.send(Cmd::Watch(dirs));
        self.poke();
    }

    /// Watches one folder (or none).
    pub fn watch(&self, dir: Option<PathBuf>) {
        self.watch_set(dir.into_iter().collect());
    }

    fn poke(&self) {
        if self.wake >= 0 {
            let one: u64 = 1;
            // SAFETY: writing 8 bytes to the eventfd.
            unsafe { libc::write(self.wake, (&one as *const u64).cast(), 8) };
        }
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        self.poke();
    }
}

struct Watched {
    path: PathBuf,
    /// When the pending change is reported.
    due: Option<Instant>,
    last_report: Option<Instant>,
    /// Pause before the next report of added/removed files.
    delay: Duration,
}

impl Watched {
    fn new(path: PathBuf) -> Self {
        Self { path, due: None, last_report: None, delay: FIRST_DELAY }
    }

    fn busy(&self, now: Instant) -> bool {
        self.last_report.is_some_and(|t| now.duration_since(t) < QUIET)
    }

    fn mark(&mut self, now: Instant, structure: bool) {
        if !self.busy(now) {
            self.delay = FIRST_DELAY;
        }
        let mut due = now + self.delay;
        if !structure {
            due = due.max(self.last_report.map(|t| t + RATE_LIMIT).unwrap_or(now));
        }
        self.due = Some(self.due.map_or(due, |d| d.min(due)));
    }

    fn report(&mut self, now: Instant) {
        self.delay = if self.busy(now) { (self.delay + DELAY_STEP).min(MAX_DELAY) } else { FIRST_DELAY };
        self.due = None;
        self.last_report = Some(now);
    }
}

fn add_watch(fd: libc::c_int, path: &Path) -> Option<libc::c_int> {
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: valid inotify fd and NUL-terminated path.
    let wd = unsafe { libc::inotify_add_watch(fd, c.as_ptr(), MASK) };
    (wd >= 0).then_some(wd)
}

/// (wd, mask) of each record in a buffer read from inotify.
pub fn parse_events(buf: &[u8]) -> Vec<(i32, u32)> {
    let head = std::mem::size_of::<libc::inotify_event>();
    let word = |o: usize| buf[o..o + 4].try_into().map(u32::from_ne_bytes).unwrap_or(0);
    let mut out = Vec::new();
    let mut off = 0;
    while off + head <= buf.len() {
        out.push((word(off) as i32, word(off + 4)));
        off += head + word(off + 12) as usize;
    }
    out
}

fn run_loop<F>(rx: mpsc::Receiver<Cmd>, wake: libc::c_int, on_event: F)
where
    F: Fn(WatchEvent),
{
    // SAFETY: inotify_init1 with valid flags.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    let close_all = || {
        // SAFETY: closing the fds this thread owns.
        unsafe {
            if fd >= 0 {
                libc::close(fd);
            }
            if wake >= 0 {
                libc::close(wake);
            }
        }
    };
    if fd < 0 || wake < 0 {
        // No inotify (the per-user limit is reached): nothing to watch with.
        while let Ok(cmd) = rx.recv() {
            if matches!(cmd, Cmd::Stop) {
                break;
            }
        }
        close_all();
        return;
    }
    let mut watched: HashMap<i32, Watched> = HashMap::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Cmd::Stop => {
                    close_all();
                    return;
                }
                Cmd::Watch(dirs) => {
                    watched.retain(|&wd, w| {
                        let keep = dirs.contains(&w.path);
                        if !keep {
                            // SAFETY: valid inotify fd and wd.
                            unsafe { libc::inotify_rm_watch(fd, wd) };
                        }
                        keep
                    });
                    for d in dirs {
                        if watched.values().any(|w| w.path == d) {
                            continue;
                        }
                        if let Some(wd) = add_watch(fd, &d) {
                            watched.entry(wd).or_insert_with(|| Watched::new(d));
                        }
                    }
                }
            }
        }

        // Sleep until an event, a command or the next pending report.
        let now = Instant::now();
        let timeout = watched
            .values()
            .filter_map(|w| w.due)
            .min()
            .map(|d| d.saturating_duration_since(now).as_millis().min(60_000) as i32)
            .unwrap_or(-1);
        let mut pfds = [
            libc::pollfd { fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: polling our own pollfds.
        let ready = unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout) };
        if ready > 0 && pfds[1].revents & libc::POLLIN != 0 {
            let mut v = 0u64;
            // SAFETY: draining the eventfd counter.
            unsafe { libc::read(wake, (&mut v as *mut u64).cast(), 8) };
        }
        let now = Instant::now();
        if ready > 0 && pfds[0].revents & libc::POLLIN != 0 {
            loop {
                // SAFETY: reading into our buffer from the non-blocking inotify fd.
                let got = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
                if got <= 0 {
                    break;
                }
                for (wd, mask) in parse_events(&buf[..got as usize]) {
                    if mask & libc::IN_Q_OVERFLOW != 0 {
                        watched.values_mut().for_each(|w| w.mark(now, true));
                    } else if mask & SELF_GONE != 0 {
                        if let Some(w) = watched.remove(&wd) {
                            if mask & libc::IN_IGNORED == 0 {
                                // SAFETY: valid inotify fd and wd.
                                unsafe { libc::inotify_rm_watch(fd, wd) };
                            }
                            on_event(WatchEvent::Gone(w.path));
                        }
                    } else if let Some(w) = watched.get_mut(&wd) {
                        w.mark(now, mask & STRUCTURE != 0);
                    }
                }
            }
        }
        for w in watched.values_mut() {
            if w.due.is_some_and(|d| d <= now) {
                w.report(now);
                on_event(WatchEvent::Changed(w.path.clone()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn wait_for(events: &Arc<Mutex<Vec<WatchEvent>>>, pred: impl Fn(&[WatchEvent]) -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            if pred(&events.lock().unwrap()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn reports_changes_in_every_watched_folder_and_a_folder_gone() {
        let base = std::env::temp_dir().join(format!("favor-watch-{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let w = DirWatcher::new(move |e| sink.lock().unwrap().push(e));
        w.watch_set(vec![a.clone(), b.clone()]);
        std::thread::sleep(Duration::from_millis(100));

        // A burst in one folder comes as one change.
        for i in 0..20 {
            std::fs::create_dir(a.join(format!("d{i}"))).unwrap();
        }
        assert!(wait_for(&events, |e| e.contains(&WatchEvent::Changed(a.clone()))));
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(events.lock().unwrap().iter().filter(|e| **e == WatchEvent::Changed(a.clone())).count(), 1);

        // A removal right after is not held back by a rate limit.
        events.lock().unwrap().clear();
        std::fs::remove_dir(a.join("d0")).unwrap();
        std::thread::sleep(Duration::from_millis(250));
        assert!(events.lock().unwrap().contains(&WatchEvent::Changed(a.clone())));

        // The other folder (an inactive tab) is watched too.
        std::fs::write(b.join("f"), "x").unwrap();
        assert!(wait_for(&events, |e| e.contains(&WatchEvent::Changed(b.clone()))));

        // The folder itself removed.
        std::fs::remove_dir_all(&b).unwrap();
        assert!(wait_for(&events, |e| e.contains(&WatchEvent::Gone(b.clone()))));
        drop(w);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parses_event_records() {
        let mut buf = Vec::new();
        for (wd, mask, len) in [(1i32, libc::IN_CREATE, 16u32), (2, libc::IN_DELETE_SELF, 0)] {
            buf.extend_from_slice(&wd.to_ne_bytes());
            buf.extend_from_slice(&mask.to_ne_bytes());
            buf.extend_from_slice(&0u32.to_ne_bytes());
            buf.extend_from_slice(&len.to_ne_bytes());
            buf.extend(std::iter::repeat_n(0u8, len as usize));
        }
        assert_eq!(parse_events(&buf), vec![(1, libc::IN_CREATE), (2, libc::IN_DELETE_SELF)]);
    }
}
