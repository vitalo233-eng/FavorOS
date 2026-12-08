//! Linux `inotify` directory watcher on a background thread with debouncing
//! so file-system changes trigger flicker-free reloads.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

enum Cmd {
    Watch(Option<PathBuf>),
    Stop,
}

pub struct DirWatcher {
    tx: Sender<Cmd>,
}

impl DirWatcher {
    pub fn new<F>(on_change: F) -> Self
    where
        F: Fn() + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<Cmd>();
        std::thread::spawn(move || run_loop(rx, on_change));
        Self { tx }
    }

    pub fn watch(&self, dir: Option<PathBuf>) {
        let _ = self.tx.send(Cmd::Watch(dir));
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
    }
}

fn run_loop<F>(rx: mpsc::Receiver<Cmd>, on_change: F)
where
    F: Fn(),
{
    // SAFETY: inotify_init1 creates a new inotify fd with valid flags.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return;
    }

    let mut current_wd: Option<libc::c_int> = None;
    let mut dirty_since: Option<Instant> = None;
    let mut buf = [0u8; 4096];

    loop {
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Cmd::Stop => {
                    if let Some(wd) = current_wd.take() {
                        // SAFETY: valid inotify fd and watch descriptor.
                        unsafe { libc::inotify_rm_watch(fd, wd) };
                    }
                    // SAFETY: closes our owned inotify fd.
                    unsafe { libc::close(fd) };
                    return;
                }
                Cmd::Watch(dir) => {
                    if let Some(wd) = current_wd.take() {
                        // SAFETY: valid inotify fd and watch descriptor.
                        unsafe { libc::inotify_rm_watch(fd, wd) };
                    }
                    dirty_since = None;
                    if let Some(path) = dir {
                        if let Ok(c) = CString::new(path.as_os_str().as_bytes()) {
                            let mask = libc::IN_CREATE
                                | libc::IN_DELETE
                                | libc::IN_MOVED_FROM
                                | libc::IN_MOVED_TO
                                | libc::IN_CLOSE_WRITE
                                | libc::IN_ATTRIB
                                | libc::IN_DELETE_SELF;
                            // SAFETY: valid inotify fd and NUL-terminated path.
                            let wd = unsafe { libc::inotify_add_watch(fd, c.as_ptr(), mask) };
                            if wd >= 0 {
                                current_wd = Some(wd);
                            }
                        }
                    }
                }
            }
        }

        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout_ms = if dirty_since.is_some() { 40 } else { 150 };
        // SAFETY: polling our single stack-allocated pollfd for valid inotify fd.
        let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if ready > 0 && (pfd.revents & libc::POLLIN) != 0 {
            let mut got_event = false;
            loop {
                // SAFETY: reading into our owned stack buffer from valid non-blocking fd.
                let n = unsafe {
                    libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len())
                };
                if n <= 0 {
                    break;
                }
                got_event = true;
            }
            if got_event && dirty_since.is_none() {
                dirty_since = Some(Instant::now());
            }
        }

        if let Some(t) = dirty_since {
            if t.elapsed() >= Duration::from_millis(120) {
                dirty_since = None;
                on_change();
            }
        }
    }
}
