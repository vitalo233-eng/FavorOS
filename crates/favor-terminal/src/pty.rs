//! Per-tab PTY session backed by `alacritty_terminal::tty` and `vte::ansi::Processor`.
//!
//! Runs a dedicated non-blocking `libc::poll` reader/writer thread with 1 MiB read chunks
//! (matching Alacritty throughput for large `cat` outputs), incremental OSC 7 working-directory
//! tracking, and `tcgetpgrp`-based foreground process detection (without reading `/proc`).

use crate::osc::Osc7Tracker;
use alacritty_terminal::event::{Event as TermEvent, EventListener, OnResize, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config as TermConfig, Term};
use alacritty_terminal::tty::{self, EventedPty, Options as PtyOptions, Shell};
use alacritty_terminal::vte::ansi::{CursorShape, CursorStyle, Processor, StdSyncHandler};
use std::collections::{HashMap, VecDeque};
use std::ffi::CStr;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Read chunk size (1 MiB) for high-throughput output (`cat 50MB`).
const READ_BUF_SIZE: usize = 1024 * 1024;
/// Maximum bytes parsed while holding the terminal lock before yielding to UI renders.
const MAX_LOCKED_READ: usize = 65_536;

/// Grid dimensions passed to `Term::new` and `Term::resize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridSize {
    pub cols: usize,
    pub lines: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.cols
    }
}

/// Events forwarded from a tab's terminal/PTY thread to the UI thread.
#[derive(Clone)]
pub enum TabEvent {
    Title(String),
    ResetTitle,
    Cwd(PathBuf),
    Bell,
    ClipboardStore(String),
    ColorRequest {
        index: usize,
        formatter: Arc<dyn Fn(alacritty_terminal::vte::ansi::Rgb) -> String + Sync + Send + 'static>,
    },
    /// The exit code, 128 + signal for a killed program.
    Exited(Option<i32>),
}

/// Messages sent from the UI thread to the PTY I/O thread.
enum PtyMsg {
    Input(Vec<u8>),
    Resize(WindowSize),
    Shutdown,
}

/// Listener wired into `alacritty_terminal::Term<TabListener>`.
#[derive(Clone)]
pub struct TabListener {
    tab_id: u64,
    ui_tx: Sender<(u64, TabEvent)>,
    pty_tx: Sender<PtyMsg>,
    wake_fd: Arc<WakePipeWriter>,
    wakeup_pending: Arc<AtomicBool>,
    on_wakeup: Arc<dyn Fn() + Send + Sync>,
}

impl EventListener for TabListener {
    fn send_event(&self, event: TermEvent) {
        match event {
            TermEvent::Wakeup => {
                if !self.wakeup_pending.swap(true, Ordering::AcqRel) {
                    (self.on_wakeup)();
                }
            }
            TermEvent::Title(t) => {
                let _ = self.ui_tx.send((self.tab_id, TabEvent::Title(t)));
                self.trigger_wakeup();
            }
            TermEvent::ResetTitle => {
                let _ = self.ui_tx.send((self.tab_id, TabEvent::ResetTitle));
                self.trigger_wakeup();
            }
            TermEvent::Bell => {
                let _ = self.ui_tx.send((self.tab_id, TabEvent::Bell));
                self.trigger_wakeup();
            }
            TermEvent::PtyWrite(text) => {
                let _ = self.pty_tx.send(PtyMsg::Input(text.into_bytes()));
                self.wake_fd.notify();
            }
            TermEvent::ClipboardStore(_, text) => {
                let _ = self.ui_tx.send((self.tab_id, TabEvent::ClipboardStore(text)));
                self.trigger_wakeup();
            }
            TermEvent::ColorRequest(index, formatter) => {
                let _ = self
                    .ui_tx
                    .send((self.tab_id, TabEvent::ColorRequest { index, formatter }));
                self.trigger_wakeup();
            }
            TermEvent::ChildExit(_) | TermEvent::Exit => {
                let _ = self.ui_tx.send((self.tab_id, TabEvent::Exited(None)));
                self.trigger_wakeup();
            }
            TermEvent::TextAreaSizeRequest(_)
            | TermEvent::ClipboardLoad(_, _)
            | TermEvent::MouseCursorDirty
            | TermEvent::CursorBlinkingChange => {}
        }
    }
}

impl TabListener {
    fn trigger_wakeup(&self) {
        if !self.wakeup_pending.swap(true, Ordering::AcqRel) {
            (self.on_wakeup)();
        }
    }
}

struct WakePipeWriter {
    fd: RawFd,
}

impl WakePipeWriter {
    fn notify(&self) {
        if self.fd < 0 {
            return;
        }
        let byte: [u8; 1] = [1];
        // SAFETY: `self.fd` is a valid non-blocking pipe write descriptor owned until Drop.
        let _ = unsafe { libc::write(self.fd, byte.as_ptr() as *const libc::c_void, 1) };
    }
}

impl Drop for WakePipeWriter {
    fn drop(&mut self) {
        if self.fd < 0 {
            return;
        }
        // SAFETY: `self.fd` is owned exclusively by this struct.
        unsafe {
            libc::close(self.fd);
        }
    }
}

struct WakePipeReader {
    fd: RawFd,
}

impl WakePipeReader {
    fn drain(&self) {
        let mut buf = [0u8; 64];
        loop {
            // SAFETY: `self.fd` is a valid non-blocking pipe read descriptor.
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
            if n <= 0 {
                break;
            }
        }
    }
}

impl Drop for WakePipeReader {
    fn drop(&mut self) {
        // SAFETY: `self.fd` is owned exclusively by this struct.
        unsafe {
            libc::close(self.fd);
        }
    }
}

fn create_wake_pipe() -> std::io::Result<(WakePipeReader, Arc<WakePipeWriter>)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` is a valid 2-element array for `pipe2`.
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((
        WakePipeReader { fd: fds[0] },
        Arc::new(WakePipeWriter { fd: fds[1] }),
    ))
}

/// Resolves the default user shell per spec:
/// 1. User's shell from `/etc/passwd` (`getpwuid_r`), if executable;
/// 2. `/usr/bin/bash`, if executable;
/// 3. `/bin/sh`.
pub fn default_shell() -> String {
    if let Some(pw_shell) = passwd_shell() {
        if is_executable(&pw_shell) {
            return pw_shell;
        }
    }
    if let Ok(env_shell) = std::env::var("SHELL") {
        if !env_shell.is_empty() && is_executable(&env_shell) {
            return env_shell;
        }
    }
    if is_executable("/usr/bin/bash") {
        return "/usr/bin/bash".into();
    }
    "/bin/sh".into()
}

fn passwd_shell() -> Option<String> {
    passwd_entry().and_then(|(_, sh)| sh)
}

/// Returns the current user's home directory (`pw_dir`) from `/etc/passwd`.
pub fn passwd_home() -> Option<PathBuf> {
    passwd_entry().and_then(|(dir, _)| dir)
}

fn passwd_entry() -> Option<(Option<PathBuf>, Option<String>)> {
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buf = [0i8; 1024];
    let mut res: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: `getuid` and `getpwuid_r` are standard POSIX calls with valid stack buffers.
    let rc = unsafe {
        let uid = libc::getuid();
        libc::getpwuid_r(
            uid,
            pwd.as_mut_ptr(),
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            &mut res,
        )
    };
    if rc != 0 || res.is_null() {
        return None;
    }
    // SAFETY: `res` is non-null, so `pwd` was initialized by `getpwuid_r`.
    let pwd = unsafe { pwd.assume_init() };
    let home = if pwd.pw_dir.is_null() {
        None
    } else {
        // SAFETY: `pw_dir` points into `buf` and is NUL-terminated.
        unsafe { CStr::from_ptr(pwd.pw_dir) }
            .to_str()
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    };
    let shell = if pwd.pw_shell.is_null() {
        None
    } else {
        // SAFETY: `pw_shell` points into `buf` and is NUL-terminated.
        unsafe { CStr::from_ptr(pwd.pw_shell) }
            .to_str()
            .ok()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Some((home, shell))
}

/// Resolves the default starting directory when `--cwd` is not provided:
/// `$HOME` -> `/etc/passwd` home directory -> process current directory -> `/`.
pub fn default_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .or_else(|| passwd_home().filter(|p| p.is_dir()))
        .or_else(|| std::env::current_dir().ok().filter(|p| p.is_dir()))
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn is_executable(path: &str) -> bool {
    let p = Path::new(path);
    if !p.is_file() {
        return false;
    }
    let Ok(cpath) = std::ffi::CString::new(path) else {
        return false;
    };
    // SAFETY: `cpath` is a valid NUL-terminated path string.
    unsafe { libc::access(cpath.as_ptr(), libc::X_OK) == 0 }
}

pub struct ScriptTab {
    pub path: PathBuf,
    pub started: Instant,
    /// Exit code and time, once the script has ended.
    pub ended: Option<(i32, Duration)>,
}

/// A live terminal tab owning a `Term`, a PTY I/O thread, and metadata.
pub struct TerminalTab {
    pub id: u64,
    pub term: Arc<FairMutex<Term<TabListener>>>,
    pub title: Option<String>,
    pub cwd: PathBuf,
    pub exited: bool,
    /// A script opened by a double click runs here.
    pub script: Option<ScriptTab>,
    pub scroll_px_offset: f32,
    pty_tx: Sender<PtyMsg>,
    wake_writer: Arc<WakePipeWriter>,
    master_fd: Arc<AtomicI32>,
    shell_pid: u32,
    last_cols: usize,
    last_lines: usize,
    io_thread: Option<JoinHandle<()>>,
}

impl TerminalTab {
    /// Spawns a new PTY tab running `cmd` (or the default shell if `cmd` is `None`).
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        id: u64,
        cols: usize,
        lines: usize,
        cell_w: u16,
        cell_h: u16,
        scrollback: usize,
        cursor_shape: CursorShape,
        windows_commands: bool,
        cwd: PathBuf,
        cmd: Option<Vec<String>>,
        ui_tx: Sender<(u64, TabEvent)>,
        wakeup_pending: Arc<AtomicBool>,
        on_wakeup: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<Self> {
        let cols = cols.max(2);
        let lines = lines.max(1);
        let (wake_reader, wake_writer) = create_wake_pipe()?;
        let (pty_tx, pty_rx) = mpsc::channel();

        let listener = TabListener {
            tab_id: id,
            ui_tx: ui_tx.clone(),
            pty_tx: pty_tx.clone(),
            wake_fd: wake_writer.clone(),
            wakeup_pending: wakeup_pending.clone(),
            on_wakeup: on_wakeup.clone(),
        };

        let term_cfg = TermConfig {
            scrolling_history: scrollback,
            default_cursor_style: CursorStyle {
                shape: cursor_shape,
                blinking: false,
            },
            ..Default::default()
        };
        let mut term_inner = Term::new(
            term_cfg,
            &GridSize { cols, lines },
            listener.clone(),
        );
        term_inner.is_focused = true;
        let term = Arc::new(FairMutex::new(term_inner));

        let shell = match cmd {
            Some(args) if !args.is_empty() => Shell::new(args[0].clone(), args[1..].to_vec()),
            _ => Shell::new(default_shell(), Vec::new()),
        };

        let mut env = HashMap::new();
        env.insert("TERM".into(), "xterm-256color".into());
        env.insert("COLORTERM".into(), "truecolor".into());
        env.insert("TERM_PROGRAM".into(), "favor-terminal".into());
        // Read by /usr/share/favoros/bash/favor-windows.bash.
        env.insert("FAVOR_TERM_WINDOWS".into(), if windows_commands { "1" } else { "0" }.into());

        let pty_opts = PtyOptions {
            shell: Some(shell),
            working_directory: cwd.is_dir().then(|| cwd.clone()),
            drain_on_exit: true,
            env,
        };
        let win_size = WindowSize {
            num_lines: lines as u16,
            num_cols: cols as u16,
            cell_width: cell_w.max(1),
            cell_height: cell_h.max(1),
        };
        let pty = tty::new(&pty_opts, win_size, id)?;
        let shell_pid = pty.child().id();
        let master_fd = Arc::new(AtomicI32::new(pty.file().as_raw_fd()));

        let term_for_thread = term.clone();
        let master_fd_thread = master_fd.clone();
        let io_thread = std::thread::Builder::new()
            .name(format!("favor-pty-{id}"))
            .spawn(move || {
                run_pty_loop(
                    id,
                    pty,
                    term_for_thread,
                    pty_rx,
                    wake_reader,
                    ui_tx,
                    listener,
                    master_fd_thread,
                );
            })?;

        Ok(Self {
            id,
            term,
            title: None,
            cwd,
            exited: false,
            script: None,
            scroll_px_offset: 0.0,
            pty_tx,
            wake_writer,
            master_fd,
            shell_pid,
            last_cols: cols,
            last_lines: lines,
            io_thread: Some(io_thread),
        })
    }

    /// Sends raw bytes to the PTY.
    pub fn write(&self, data: Vec<u8>) {
        if self.exited || data.is_empty() {
            return;
        }
        let _ = self.pty_tx.send(PtyMsg::Input(data));
        self.wake_writer.notify();
    }

    /// Resizes both the `Term` grid and the kernel PTY winsize.
    pub fn resize(&mut self, cols: usize, lines: usize, cell_w: u16, cell_h: u16) {
        let cols = cols.max(2);
        let lines = lines.max(1);
        if cols == self.last_cols && lines == self.last_lines {
            return;
        }
        self.last_cols = cols;
        self.last_lines = lines;
        {
            let mut t = self.term.lock();
            t.resize(GridSize { cols, lines });
        }
        let _ = self.pty_tx.send(PtyMsg::Resize(WindowSize {
            num_lines: lines as u16,
            num_cols: cols as u16,
            cell_width: cell_w.max(1),
            cell_height: cell_h.max(1),
        }));
        self.wake_writer.notify();
    }

    /// Updates scrollback limit and default cursor shape live.
    pub fn apply_term_config(&self, scrollback: usize, shape: CursorShape) {
        let mut t = self.term.lock();
        t.set_options(TermConfig {
            scrolling_history: scrollback,
            default_cursor_style: CursorStyle {
                shape,
                blinking: false,
            },
            ..Default::default()
        });
    }

    /// Returns `true` when a foreground process other than the initial shell owns the PTY.
    ///
    /// Uses POSIX `tcgetpgrp` on the PTY master fd (zero `/proc` reads).
    pub fn has_foreground_process(&self) -> bool {
        if self.exited {
            return false;
        }
        if self.script.is_some() {
            return true;
        }
        let fd = self.master_fd.load(Ordering::Acquire);
        if fd < 0 {
            return false;
        }
        // SAFETY: `fd` is open while `master_fd >= 0` (cleared before `Pty` drops).
        let fg = unsafe { libc::tcgetpgrp(fd) };
        fg > 0 && fg as u32 != self.shell_pid
    }

    /// Display label for the tab bar: OSC 0/2 title, `~` for home, basename of OSC 7 cwd, or fallback.
    pub fn display_title(&self, fallback: &str) -> String {
        if let Some(ref t) = self.title {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Some(name) = self.script.as_ref().and_then(|s| s.path.file_name()) {
            return name.to_string_lossy().into_owned();
        }
        let home = default_home_dir();
        if self.cwd == home {
            return "~".to_string();
        }
        if let Some(name) = self.cwd.file_name().and_then(|n| n.to_str()) {
            if !name.is_empty() {
                return name.to_string();
            }
        }
        let full = self.cwd.to_string_lossy();
        if !full.is_empty() {
            return full.into_owned();
        }
        fallback.to_string()
    }

    /// Creates an in-memory tab without spawning a PTY child (for offscreen UI interaction tests).
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn new_test(
        id: u64,
        cols: usize,
        lines: usize,
        scrollback: usize,
        cwd: PathBuf,
        initial_stream: &[u8],
        ui_tx: Sender<(u64, TabEvent)>,
        wakeup_pending: Arc<AtomicBool>,
        on_wakeup: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let wake_writer = Arc::new(WakePipeWriter { fd: -1 });
        let (pty_tx, _pty_rx) = mpsc::channel();
        let listener = TabListener {
            tab_id: id,
            ui_tx,
            pty_tx: pty_tx.clone(),
            wake_fd: wake_writer.clone(),
            wakeup_pending,
            on_wakeup,
        };
        let term_cfg = TermConfig {
            scrolling_history: scrollback,
            ..Default::default()
        };
        let mut term = Term::new(term_cfg, &GridSize { cols: cols.max(2), lines: lines.max(1) }, listener);
        term.is_focused = true;
        if !initial_stream.is_empty() {
            let mut parser: Processor<StdSyncHandler> = Processor::new();
            parser.advance(&mut term, initial_stream);
        }
        Self {
            id,
            term: Arc::new(FairMutex::new(term)),
            title: None,
            cwd,
            exited: false,
            script: None,
            scroll_px_offset: 0.0,
            pty_tx,
            wake_writer,
            master_fd: Arc::new(AtomicI32::new(-1)),
            shell_pid: 0,
            last_cols: cols.max(2),
            last_lines: lines.max(1),
            io_thread: None,
        }
    }
}

impl Drop for TerminalTab {
    fn drop(&mut self) {
        let _ = self.pty_tx.send(PtyMsg::Shutdown);
        self.wake_writer.notify();
        if let Some(handle) = self.io_thread.take() {
            let _ = handle.join();
        }
    }
}

/// Readable once the process has ended.
fn pidfd(pid: u32) -> Option<OwnedFd> {
    // SAFETY: pidfd_open returns a new descriptor or an error.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) } as i32;
    // SAFETY: the descriptor is ours alone.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Exit code of the child; it stays a zombie for `Pty` to collect.
fn exit_code(pid: u32) -> Option<i32> {
    // The terminal may be let go a moment before the end.
    for _ in 0..100 {
        // SAFETY: a zeroed siginfo is valid, waitid fills it.
        let (r, info) = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let r = libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT | libc::WNOHANG);
            (r, info)
        };
        if r != 0 {
            return None;
        }
        // SAFETY: fields of a SIGCHLD siginfo.
        let (who, status) = unsafe { (info.si_pid(), info.si_status()) };
        if who != 0 {
            return Some(if info.si_code == libc::CLD_EXITED { status } else { 128 + status });
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn run_pty_loop(
    tab_id: u64,
    mut pty: tty::Pty,
    term: Arc<FairMutex<Term<TabListener>>>,
    pty_rx: Receiver<PtyMsg>,
    wake_reader: WakePipeReader,
    ui_tx: Sender<(u64, TabEvent)>,
    listener: TabListener,
    master_fd: Arc<AtomicI32>,
) {
    let mut parser: Processor<StdSyncHandler> = Processor::new();
    let mut osc7 = Osc7Tracker::new();
    let mut read_buf = vec![0u8; READ_BUF_SIZE];
    let mut write_queue: VecDeque<(Vec<u8>, usize)> = VecDeque::new();
    let pty_fd = pty.file().as_raw_fd();
    let child_fd = pidfd(pty.child().id());
    let mut gone: Option<Instant> = None;

    'io: loop {
        // Drain pending control/input messages from the UI thread.
        wake_reader.drain();
        while let Ok(msg) = pty_rx.try_recv() {
            match msg {
                PtyMsg::Input(bytes) => {
                    if !bytes.is_empty() {
                        write_queue.push_back((bytes, 0));
                    }
                }
                PtyMsg::Resize(ws) => {
                    pty.on_resize(ws);
                }
                PtyMsg::Shutdown => break 'io,
            }
        }

        // Flush queued writes to the non-blocking PTY master fd.
        while let Some((buf, off)) = write_queue.front_mut() {
            match pty.file().write(&buf[*off..]) {
                Ok(0) => break,
                Ok(n) => {
                    *off += n;
                    if *off >= buf.len() {
                        write_queue.pop_front();
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {
                    break;
                }
                Err(_) => break 'io,
            }
        }

        // Compute poll timeout for synchronized updates (?2026) if active.
        let timeout_ms: i32 = parser
            .sync_timeout()
            .sync_timeout()
            .map(|dl| {
                dl.saturating_duration_since(Instant::now())
                    .as_millis()
                    .clamp(1, 200) as i32
            })
            .unwrap_or(-1);
        let timeout_ms = if gone.is_some() { 0 } else { timeout_ms };

        let mut pty_events = libc::POLLIN;
        if !write_queue.is_empty() {
            pty_events |= libc::POLLOUT;
        }
        let mut fds = [
            libc::pollfd {
                fd: pty_fd,
                events: pty_events,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_reader.fd,
                events: libc::POLLIN,
                revents: 0,
            },
            // A program left in the background may hold the terminal open after its shell.
            libc::pollfd {
                fd: child_fd.as_ref().map_or(-1, |f| f.as_raw_fd()),
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        // SAFETY: `fds` holds two valid open file descriptors for the duration of `poll`.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            break 'io;
        }

        // Synchronized update timeout expired: flush buffered bytes.
        if rc == 0 && gone.is_none() {
            parser.stop_sync(&mut *term.lock());
            listener.send_event(TermEvent::Wakeup);
            continue;
        }

        // Read all available PTY output in large chunks, respecting FairMutex fairness.
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            let mut processed = 0usize;
            let mut unprocessed = 0usize;
            let _lease = term.lease();
            let mut locked = None;
            let mut eof = false;

            loop {
                match pty.file().read(&mut read_buf[unprocessed..]) {
                    Ok(0) => {
                        eof = true;
                        break;
                    }
                    Ok(n) => {
                        unprocessed += n;
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {
                        if unprocessed == 0 {
                            break;
                        }
                    }
                    Err(_) => {
                        eof = true;
                        break;
                    }
                }

                let t = match &mut locked {
                    Some(guard) => guard,
                    None => locked.insert(match term.try_lock_unfair() {
                        None if unprocessed >= READ_BUF_SIZE => term.lock_unfair(),
                        None => continue,
                        Some(guard) => guard,
                    }),
                };

                let slice = &read_buf[..unprocessed];
                if let Some(new_cwd) = osc7.feed(slice) {
                    let _ = ui_tx.send((tab_id, TabEvent::Cwd(new_cwd)));
                }
                parser.advance(&mut **t, slice);
                processed += unprocessed;
                unprocessed = 0;

                if processed >= MAX_LOCKED_READ {
                    break;
                }
            }

            // Flush any trailing bytes read before EOF/WouldBlock.
            if unprocessed > 0 {
                let mut t = locked.take().unwrap_or_else(|| term.lock_unfair());
                let slice = &read_buf[..unprocessed];
                if let Some(new_cwd) = osc7.feed(slice) {
                    let _ = ui_tx.send((tab_id, TabEvent::Cwd(new_cwd)));
                }
                parser.advance(&mut *t, slice);
                processed += unprocessed;
            }
            drop(locked);

            if processed > 0 && parser.sync_bytes_count() < processed {
                listener.send_event(TermEvent::Wakeup);
            }

            if eof {
                gone = Some(Instant::now());
            } else if gone.is_some_and(|t| processed >= MAX_LOCKED_READ && t.elapsed() < Duration::from_secs(2)) {
                continue;
            }
        }

        // What the program wrote before it ended has been read above by now.
        if gone.is_some() {
            let _ = ui_tx.send((tab_id, TabEvent::Exited(exit_code(pty.child().id()))));
            listener.trigger_wakeup();
            break 'io;
        }
        if fds[2].revents != 0 || pty.next_child_event().is_some() {
            gone = Some(Instant::now());
        }
    }

    // Clear master_fd before dropping `pty` so `tcgetpgrp` can never touch a closed fd.
    master_fd.store(-1, Ordering::Release);
}
