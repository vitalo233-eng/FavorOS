//! `favor-ps`: PowerShell for the input line of the Terminal (config/bash/favor-windows.bash).
//!
//! One PowerShell (under Wine) per tab, started at the first command and kept, so that variables,
//! functions and the folder persist. A keeper process owns it and its pseudo-terminal and leaves
//! with the shell of the tab; `favor-ps run` is an ordinary foreground program: it takes the
//! pseudo-terminal from the keeper, sends the command, and passes keys and output through.
//!
//! Files in `$XDG_RUNTIME_DIR/favor-ps/<shell pid>`: `sock` (keeper), `req` and `done` (pipes to and
//! from os-builder/powershell/favor-host.ps1), `in.N` and `out.N` (data of a Linux pipeline),
//! `state` (folder and variables for bash).

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode};

const HOST: &str = r"Z:\usr\share\favoros\powershell\favor-host.ps1";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 || args[1] != "run" {
        eprintln!("usage: favor-ps run SHELL_PID TEXT");
        return ExitCode::from(2);
    }
    let Ok(shell) = args[2].parse::<i32>() else { return ExitCode::from(2) };
    match run(shell, &args[3]) {
        Ok(rc) => ExitCode::from(exit_byte(rc)),
        Err(e) => {
            eprintln!("PowerShell: {e}");
            ExitCode::from(127)
        }
    }
}

/// Windows exit codes have 32 bits; what is not zero must not become zero.
fn exit_byte(rc: i64) -> u8 {
    match (rc & 0xff) as u8 {
        0 if rc != 0 => 1,
        b => b,
    }
}

// ---- Text of the protocol ------------------------------------------------------------------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { B64[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

fn unb64(text: &str) -> Vec<u8> {
    let (mut out, mut n, mut bits) = (Vec::new(), 0u32, 0);
    for v in text.bytes().filter_map(|b| B64.iter().position(|&x| x == b)) {
        n = n << 6 | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((n >> bits) as u8);
        }
    }
    out
}

/// Variables that mean something else on the other side (the same list is in favor-host.ps1).
fn own_variable(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "PATH", "PATHEXT", "PSMODULEPATH", "USERPROFILE", "TEMP", "TMP", "TMPDIR", "PWD", "OLDPWD", "SHLVL", "_", "LANG",
        "LS_COLORS", "COLORTERM", "COLUMNS", "LINES", "DISPLAY", "SHELL", "USER", "LOGNAME", "PS0", "PS1", "PS2", "PS3", "PS4",
    ];
    const STARTS: &[&str] =
        &["HOME", "LC_", "TERM", "WINE", "FAVOR_", "LD_", "XDG_", "DBUS_", "WAYLAND_", "BASH", "HIST", "PROMPT", "POWERSHELL_"];
    let up = name.to_ascii_uppercase();
    let plain = up.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && !up.starts_with(|c: char| c.is_ascii_digit());
    !plain || NAMES.contains(&up.as_str()) || STARTS.iter().any(|s| up.starts_with(s))
}

fn environment() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| !own_variable(k))
        .collect()
}

// ---- Folders --------------------------------------------------------------------------------

fn prefix() -> PathBuf {
    std::env::var_os("WINEPREFIX").map(PathBuf::from).unwrap_or_else(|| "/var/lib/favoros/wineprefix".into())
}

/// Drives of the prefix, `H:` (home folders) left out: Linux folders are `Z:` here, so that
/// `/etc/hosts` means the same file in both halves of a line.
fn drives(prefix: &Path) -> Vec<(char, PathBuf)> {
    ('c'..='y')
        .filter_map(|l| Some((l, fs::canonicalize(prefix.join(format!("dosdevices/{l}:"))).ok()?)))
        .filter(|(_, p)| p != Path::new("/home") && p.is_dir())
        .collect()
}

fn to_windows(path: &Path, drives: &[(char, PathBuf)]) -> String {
    let best = drives
        .iter()
        .filter_map(|(l, root)| Some((*l, path.strip_prefix(root).ok()?, root.as_os_str().len())))
        .max_by_key(|x| x.2);
    let (letter, rest) = best.map_or(('z', path.strip_prefix("/").unwrap_or(path)), |(l, rest, _)| (l, rest));
    format!("{}:\\{}", letter.to_ascii_uppercase(), rest.to_string_lossy().replace('/', "\\"))
}

/// `C:\WINDOWS\System32` as the folder of Linux, whatever the case of its letters.
fn to_linux(path: &str, drives: &[(char, PathBuf)]) -> Option<PathBuf> {
    let (letter, rest) = path.split_once(':')?;
    let letter = letter.chars().next()?.to_ascii_lowercase();
    let mut at = match drives.iter().find(|d| d.0 == letter) {
        Some((_, root)) => root.clone(),
        None if letter == 'z' => "/".into(),
        None if letter == 'h' => "/home".into(),
        None => return None,
    };
    for part in Path::new(&rest.replace('\\', "/")).components() {
        let Component::Normal(part) = part else { continue };
        let exact = at.join(part);
        if exact.exists() {
            at = exact;
            continue;
        }
        let want = part.to_string_lossy().to_lowercase();
        at = fs::read_dir(&at).ok()?.flatten().find(|e| e.file_name().to_string_lossy().to_lowercase() == want)?.path();
    }
    Some(at)
}

fn same_folder(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

// ---- Small system calls -----------------------------------------------------------------------

fn check(ret: i32) -> std::io::Result<i32> {
    if ret < 0 { Err(std::io::Error::last_os_error()) } else { Ok(ret) }
}

fn mkfifo(path: &Path) -> std::io::Result<()> {
    let _ = fs::remove_file(path);
    let c = CString::new(path.as_os_str().as_bytes())?;
    check(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }).map(drop)
}

fn is_tty(fd: RawFd) -> bool {
    unsafe { libc::isatty(fd) == 1 }
}

fn poll(fds: &mut [libc::pollfd], timeout: i32) -> std::io::Result<i32> {
    match check(unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout) }) {
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => Ok(0),
        r => r,
    }
}

fn pollfd(fd: RawFd) -> libc::pollfd {
    libc::pollfd { fd, events: libc::POLLIN, revents: 0 }
}

fn copy_size(from: RawFd, to: RawFd) {
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(from, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 {
            libc::ioctl(to, libc::TIOCSWINSZ, &ws);
        }
    }
}

/// One byte with an open file.
fn send_fd(sock: &UnixStream, fd: RawFd) -> std::io::Result<()> {
    unsafe {
        let mut byte = *b"O";
        let mut iov = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
        let mut space = [0u64; 4];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = space.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(4) as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN(4) as _;
        libc::CMSG_DATA(c).cast::<RawFd>().write_unaligned(fd);
        check(libc::sendmsg(sock.as_raw_fd(), &msg, libc::MSG_NOSIGNAL) as i32).map(drop)
    }
}

/// The pseudo-terminal of the tab's PowerShell; `None` when it is busy with another command.
fn receive_fd(sock: &UnixStream) -> std::io::Result<Option<File>> {
    unsafe {
        let mut byte = [0u8];
        let mut iov = libc::iovec { iov_base: byte.as_mut_ptr().cast(), iov_len: 1 };
        let mut space = [0u64; 4];
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = space.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of_val(&space) as _;
        let n = check(libc::recvmsg(sock.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) as i32)?;
        let c = libc::CMSG_FIRSTHDR(&msg);
        if n == 1 && byte[0] == b'O' && !c.is_null() && (*c).cmsg_type == libc::SCM_RIGHTS {
            return Ok(Some(File::from_raw_fd(libc::CMSG_DATA(c).cast::<RawFd>().read_unaligned())));
        }
        if n == 1 && byte[0] == b'B' { Ok(None) } else { Err(std::io::ErrorKind::ConnectionReset.into()) }
    }
}

// ---- The keeper -------------------------------------------------------------------------------

fn wine() -> Command {
    let mut c = Command::new(std::env::var_os("FAVOR_WINE").unwrap_or_else(|| "/opt/favoros/runtime/bin/wine".into()));
    c.env("WINEPREFIX", prefix())
        .env("FAVOR_OEM_UTF8", "1")
        .env("FAVOR_UNIX_DRIVE", "1")
        .env("POWERSHELL_TELEMETRY_OPTOUT", "1")
        .env("POWERSHELL_UPDATECHECK", "Off");
    if std::env::var_os("WINEDEBUG").is_none() {
        c.env("WINEDEBUG", "-all");
    }
    c
}

/// Leaves the terminal of the caller and serves until the shell or PowerShell ends.
fn start_keeper(dir: &Path, shell: i32) -> std::io::Result<()> {
    let sock = dir.join("sock");
    let _ = fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock)?;
    for f in ["req", "done"] {
        mkfifo(&dir.join(f))?;
    }
    match check(unsafe { libc::fork() })? {
        0 => {}
        child => {
            unsafe { libc::waitpid(child, std::ptr::null_mut(), 0) };
            return Ok(());
        }
    }
    // The keeper: no code of the caller runs in this process any more.
    let code = unsafe {
        libc::setsid();
        if libc::fork() != 0 {
            libc::_exit(0);
        }
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
        for fd in 0..3 {
            libc::dup2(null, fd);
        }
        i32::from(keep(dir, shell, listener).is_err())
    };
    let _ = fs::remove_dir_all(dir);
    unsafe { libc::_exit(code) }
}

fn keep(dir: &Path, shell: i32, listener: UnixListener) -> std::io::Result<()> {
    // Held open: the ends of the pipes come and go with every command.
    let _hold: Vec<File> =
        ["req", "done"].iter().map(|f| OpenOptions::new().read(true).write(true).open(dir.join(f))).collect::<Result<_, _>>()?;
    let (mut master, mut slave) = (0, 0);
    let mut size = libc::winsize { ws_row: 25, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
    check(unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) })?;
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };

    // Keys wait silently until a command asks for them; Ctrl+C still is a signal.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        libc::tcgetattr(slave.as_raw_fd(), &mut t);
        libc::cfmakeraw(&mut t);
        t.c_lflag |= libc::ISIG;
        t.c_oflag |= libc::OPOST | libc::ONLCR;
        libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &t);
    }

    let mut child = None;
    let shell_fd = unsafe { libc::syscall(libc::SYS_pidfd_open, shell, 0) } as RawFd;
    let mut client: Option<UnixStream> = None;
    loop {
        let child_fd = child.as_ref().map_or(-1, |c: &(std::process::Child, OwnedFd)| c.1.as_raw_fd());
        let mut fds =
            [pollfd(listener.as_raw_fd()), pollfd(child_fd), pollfd(shell_fd), pollfd(client.as_ref().map_or(-1, |c| c.as_raw_fd()))];
        poll(&mut fds, -1)?;
        if fds[1].revents != 0 {
            let status = child.as_mut().and_then(|c| c.0.wait().ok()).and_then(|s| s.code()).unwrap_or(1);
            if let Some(mut c) = client {
                let _ = c.write_all(&[status as u8]);
            }
            return Ok(());
        }
        if fds[2].revents != 0 {
            break;
        }
        if fds[3].revents != 0 {
            // `F`: the command is over. Without it the program was killed in the middle of one.
            let mut b = [0u8];
            if !matches!(client.take().map(|mut c| c.read(&mut b)), Some(Ok(1))) {
                break;
            }
        }
        if fds[0].revents != 0 {
            let (mut c, _) = listener.accept()?;
            if client.is_some() {
                let _ = c.write_all(b"B");
                continue;
            }
            if child.is_none() {
                // Its first command gives the size of the window.
                let tty = slave.as_raw_fd();
                let mut cmd = wine();
                cmd.args([PWSH, "-NoLogo", "-NoProfile", "-NoExit", "-File"])
                    .arg(std::env::var_os("FAVOR_PS_HOST").unwrap_or_else(|| HOST.into()))
                    .env("FAVOR_PS_DIR", dir)
                    .stdin(slave.try_clone()?)
                    .stdout(slave.try_clone()?)
                    .stderr(slave.try_clone()?);
                unsafe {
                    cmd.pre_exec(move || {
                        libc::setsid();
                        check(libc::ioctl(tty, libc::TIOCSCTTY, 0)).map(drop)
                    });
                }
                let sized = OpenOptions::new().read(true).custom_flags(libc::O_NOCTTY).open(dir.join("tty"));
                if let Ok(t) = sized {
                    copy_size(t.as_raw_fd(), master.as_raw_fd());
                }
                let p = cmd.spawn()?;
                let fd = check(unsafe { libc::syscall(libc::SYS_pidfd_open, p.id() as i32, 0) } as i32)?;
                child = Some((p, unsafe { OwnedFd::from_raw_fd(fd) }));
            }
            if send_fd(&c, master.as_raw_fd()).is_ok() {
                client = Some(c);
            }
        }
    }
    if let Some((mut p, _)) = child {
        let _ = p.kill();
        let _ = p.wait();
    }
    Ok(())
}

// ---- One command ------------------------------------------------------------------------------

/// The terminal passes keys as they are while a command runs; back to normal at the end.
struct Raw(libc::termios);

impl Raw {
    fn new() -> Option<Self> {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return None;
            }
            let old = t;
            libc::cfmakeraw(&mut t);
            (libc::tcsetattr(0, libc::TCSADRAIN, &t) == 0).then_some(Raw(old))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(0, libc::TCSADRAIN, &self.0) };
    }
}

/// Without the tab's PowerShell (it works for another part of the same line): one of its own.
fn alone(text: &str) -> std::io::Error {
    let piped = !is_tty(0);
    let text = if piped { format!("$input | {}", text.trim_start()) } else { text.to_owned() };
    wine().args([PWSH, "-NoLogo", "-NoProfile", "-Command", &text]).exec()
}

/// `favor-ps/<shell>` in the runtime folder. bash executes `state` from there: a folder that is a
/// link, belongs to somebody else or is open to others is refused.
fn own_folder(runtime: &Path, shell: i32) -> std::io::Result<PathBuf> {
    let base = runtime.join("favor-ps");
    let dir = base.join(shell.to_string());
    for d in [&base, &dir] {
        match fs::DirBuilder::new().mode(0o700).create(d) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let m = fs::symlink_metadata(d)?;
        if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0 {
            return Err(std::io::Error::other(format!("{} is not a private folder of this user", d.display())));
        }
    }
    Ok(dir)
}

fn run(shell: i32, text: &str) -> std::io::Result<i64> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| std::io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    let dir = own_folder(Path::new(&runtime), shell)?;
    let _ = fs::remove_file(dir.join("state"));

    let (tty_in, tty_out) = (is_tty(0), is_tty(1));
    let mut conn = match UnixStream::connect(dir.join("sock")) {
        Ok(c) => c,
        Err(_) => {
            let _ = fs::remove_file(dir.join("tty"));
            if let Ok(t) = fs::read_link("/proc/self/fd/2") {
                let _ = std::os::unix::fs::symlink(t, dir.join("tty"));
            }
            let _ = fs::remove_file(dir.join("env"));
            start_keeper(&dir, shell)?;
            UnixStream::connect(dir.join("sock"))?
        }
    };
    let Some(mut master) = receive_fd(&conn)? else { return Err(alone(text)) };
    copy_size(2, master.as_raw_fd());

    let id = std::process::id();
    let (in_path, out_path) = (dir.join(format!("in.{id}")), dir.join(format!("out.{id}")));
    let mut done = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(dir.join("done"))?;
    let mut old = Vec::new();
    let _ = done.read_to_end(&mut old); // left by a command that was killed

    let mut flags = String::from("-");
    let mut data_in = None;
    let mut data_out = None;
    if !tty_in && fs::read_link("/proc/self/fd/0").map_or(true, |p| p != Path::new("/dev/null")) {
        mkfifo(&in_path)?;
        data_in = Some(OpenOptions::new().read(true).write(true).open(&in_path)?);
        flags.push('i');
    }
    if !tty_out {
        mkfifo(&out_path)?;
        data_out = Some(OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(&out_path)?);
        flags.push('o');
    }

    let drives = drives(&prefix());
    let cwd = std::env::current_dir()?;
    let mut request = format!("N {id} {flags}\nC {}\n", b64(to_windows(&cwd, &drives).as_bytes()));
    let env = environment();
    let known: BTreeMap<String, String> = fs::read_to_string(dir.join("env")).map(|t| parse_env(&t)).unwrap_or_else(|_| env.clone());
    for (k, v) in &env {
        if known.get(k) != Some(v) {
            request += &format!("E {} {}\n", b64(k.as_bytes()), b64(v.as_bytes()));
        }
    }
    for k in known.keys().filter(|k| !env.contains_key(*k)) {
        request += &format!("E {}\n", b64(k.as_bytes()));
    }
    request += &format!("T {}\n", b64(text.as_bytes()));
    OpenOptions::new().write(true).open(dir.join("req"))?.write_all(request.as_bytes())?;

    let raw = (tty_in && tty_out && unsafe { libc::tcgetpgrp(0) == libc::getpgrp() }).then(Raw::new).flatten();
    // Window size, Ctrl+C of a pipeline (there the terminal stays in its normal mode), and the end.
    let signals = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in [libc::SIGWINCH, libc::SIGINT, libc::SIGPIPE] {
            libc::sigaddset(&mut set, s);
        }
        libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        File::from_raw_fd(check(libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK))?)
    };

    let mut session =
        Session { env: env.clone(), stdin_over: data_in.is_none(), ..Default::default() };
    let mut screen = if tty_out { unsafe { File::from_raw_fd(1) } } else { unsafe { File::from_raw_fd(2) } };
    let mut stdout = unsafe { File::from_raw_fd(1) };
    let mut stdin = unsafe { File::from_raw_fd(0) };
    let mut buf = vec![0u8; 65536];
    let mut out_open = data_out.is_some();
    let mut died = None;
    while session.rc.is_none() && died.is_none() {
        let keys = if raw.is_some() || (data_in.is_some() && !session.stdin_over) { 0 } else { -1 };
        let mut fds = [
            pollfd(master.as_raw_fd()),
            pollfd(done.as_raw_fd()),
            pollfd(signals.as_raw_fd()),
            pollfd(conn.as_raw_fd()),
            pollfd(keys),
            pollfd(data_out.as_ref().filter(|_| out_open).map_or(-1, |f| f.as_raw_fd())),
        ];
        poll(&mut fds, -1)?;
        if fds[0].revents & libc::POLLIN != 0 {
            let n = master.read(&mut buf)?;
            show(&mut screen, &buf[..n]);
        }
        if fds[5].revents & libc::POLLIN != 0 {
            pass_out(data_out.as_mut().unwrap(), &mut stdout, &mut master, &mut buf, &mut out_open);
        } else if fds[5].revents & libc::POLLHUP != 0 {
            out_open = false; // written and closed; `done` follows
        }
        if fds[1].revents & libc::POLLIN != 0 {
            let n = done.read(&mut buf).unwrap_or(0);
            session.feed(&buf[..n]);
        }
        if fds[2].revents != 0 {
            let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
            let bytes = unsafe { std::slice::from_raw_parts_mut((&raw mut info).cast::<u8>(), std::mem::size_of_val(&info)) };
            while (&signals).read(bytes).is_ok() {
                match info.ssi_signo as i32 {
                    libc::SIGWINCH => copy_size(2, master.as_raw_fd()),
                    libc::SIGINT => master.write_all(b"\x03")?,
                    _ => {}
                }
            }
        }
        if fds[4].revents != 0 {
            let n = stdin.read(&mut buf).unwrap_or(0);
            match &mut data_in {
                Some(_) if n == 0 => session.stdin_over = true,
                Some(f) => pass_in(f, &buf[..n], &done, &mut session, &conn, &mut master, &mut screen)?,
                None => master.write_all(&buf[..n])?,
            }
        }
        // The other side has the pipe open: closing ours is the end of the data.
        if session.stdin_over && session.opened {
            data_in = None;
        }
        if fds[3].revents != 0 {
            let mut b = [1u8];
            let _ = conn.read(&mut b);
            died = Some(i64::from(b[0]));
        }
    }
    // What the command printed is complete before its end is reported: take the rest.
    while poll(&mut [pollfd(master.as_raw_fd())], 0)? > 0 {
        match master.read(&mut buf) {
            Ok(n) if n > 0 => show(&mut screen, &buf[..n]),
            _ => break,
        }
    }
    if let Some(f) = &mut data_out {
        while out_open && poll(&mut [pollfd(f.as_raw_fd())], 0)? > 0 {
            let before = out_open;
            pass_out(f, &mut stdout, &mut master, &mut buf, &mut out_open);
            if before != out_open {
                break;
            }
        }
    }
    drop(raw);
    // The three standard files belong to the process, not to these.
    for f in [screen, stdout, stdin] {
        let _ = f.into_raw_fd();
    }
    let _ = fs::remove_file(in_path);
    let _ = fs::remove_file(out_path);
    if let Some(rc) = died {
        return Ok(rc);
    }
    session.typed.push_str(&unread_keys(&master));
    let _ = conn.write_all(b"F");
    session.save(&dir, &env, &cwd, &drives)?;
    Ok(session.rc.unwrap_or(1))
}

/// Keys that nobody took from the pseudo-terminal.
fn unread_keys(master: &File) -> String {
    let mut name = [0 as libc::c_char; 64];
    let mut out = Vec::new();
    unsafe {
        if libc::ptsname_r(master.as_raw_fd(), name.as_mut_ptr(), name.len()) != 0 {
            return String::new();
        }
        let fd = libc::open(name.as_ptr(), libc::O_RDONLY | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC);
        if fd >= 0 {
            let _ = File::from_raw_fd(fd).take(4096).read_to_end(&mut out);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Output of PowerShell's console. Into a file or a pipe (errors of `Get-Item x 2>log`) without
/// the control sequences.
fn show(screen: &mut File, data: &[u8]) {
    let plain;
    let data = if is_tty(screen.as_raw_fd()) {
        data
    } else {
        plain = without_escapes(data);
        &plain
    };
    let _ = screen.write_all(data);
}

fn without_escapes(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        match (data[i], data.get(i + 1)) {
            (0x1b, Some(b'[')) => {
                i += 2;
                while i < data.len() && !(0x40..=0x7e).contains(&data[i]) {
                    i += 1;
                }
            }
            (0x1b, Some(b']')) => {
                while i < data.len() && data[i] != 7 {
                    i += 1;
                }
            }
            (b'\r', _) => {}
            (b, _) => out.push(b),
        }
        i += 1;
    }
    out
}

fn pass_out(from: &mut File, to: &mut File, master: &mut File, buf: &mut [u8], open: &mut bool) {
    match from.read(buf) {
        Ok(n) if n > 0 => {
            if to.write_all(&buf[..n]).is_err() {
                // `| head -1` has gone: stop the command as Ctrl+C does.
                *open = false;
                let _ = master.write_all(b"\x03");
            }
        }
        _ => *open = false,
    }
}

/// Data for the command; it may end (`Select-Object -First 1`) without reading all of it.
fn pass_in(
    to: &mut File, mut data: &[u8], mut done: &File, session: &mut Session, conn: &UnixStream, master: &mut File, screen: &mut File,
) -> std::io::Result<()> {
    unsafe { libc::fcntl(to.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    let mut buf = [0u8; 4096];
    while !data.is_empty() && session.rc.is_none() {
        let mut fds = [
            libc::pollfd { fd: to.as_raw_fd(), events: libc::POLLOUT, revents: 0 },
            pollfd(done.as_raw_fd()),
            pollfd(conn.as_raw_fd()),
            pollfd(master.as_raw_fd()),
        ];
        poll(&mut fds, -1)?;
        if fds[2].revents != 0 {
            return Ok(());
        }
        if fds[3].revents & libc::POLLIN != 0 {
            let n = master.read(&mut buf)?;
            show(screen, &buf[..n]);
        }
        if fds[1].revents & libc::POLLIN != 0 {
            let n = done.read(&mut buf).unwrap_or(0);
            session.feed(&buf[..n]);
        }
        if fds[0].revents & libc::POLLOUT != 0 {
            match to.write(data) {
                Ok(n) => data = &data[n..],
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

/// What PowerShell reports about a command.
#[derive(Default)]
struct Session {
    rc: Option<i64>,
    env: BTreeMap<String, String>,
    cwd: Option<String>,
    pending: Vec<u8>,
    opened: bool,
    stdin_over: bool,
    /// Functions and aliases made by the command.
    names: Vec<String>,
    /// Keys pressed while it ran that it did not read.
    typed: String,
}

impl Session {
    fn feed(&mut self, data: &[u8]) {
        self.pending.extend_from_slice(data);
        while let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(&self.pending[..end]).into_owned();
            self.pending.drain(..=end);
            let mut f = line.split(' ');
            let text = |t: Option<&str>| t.map(|t| String::from_utf8_lossy(&unb64(t)).into_owned());
            match f.next() {
                Some("I") => self.opened = true,
                Some("C") => self.cwd = text(f.next()),
                Some("K") => self.typed = text(f.next()).unwrap_or_default(),
                Some("F") => self.names.extend(text(f.next()).filter(|n| {
                    n.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) && !n.is_empty()
                })),
                Some("D") => self.rc = Some(f.next().and_then(|v| v.parse().ok()).unwrap_or(1)),
                Some("E") => {
                    if let Some(k) = text(f.next()).filter(|k| !own_variable(k)) {
                        match text(f.next()) {
                            Some(v) => self.env.insert(k, v),
                            None => self.env.remove(&k),
                        };
                    }
                }
                _ => {}
            }
        }
    }

    /// `state`: commands for bash, only when something changed. `env`: what both sides know now.
    fn save(&self, dir: &Path, before: &BTreeMap<String, String>, cwd: &Path, drives: &[(char, PathBuf)]) -> std::io::Result<()> {
        let mut state = String::new();
        if let Some(at) = self.cwd.as_deref().filter(|c| *c != to_windows(cwd, drives)).and_then(|c| to_linux(c, drives)) {
            // The same folder in other letters (`C:\WINDOWS`) is not a change.
            if !same_folder(&at, cwd) {
                state += &format!("builtin cd -- {}\n", shell_quote(&at.to_string_lossy()));
            }
        }
        for (k, v) in &self.env {
            if before.get(k) != Some(v) {
                state += &format!("export {k}={}\n", shell_quote(v));
            }
        }
        for k in before.keys().filter(|k| !self.env.contains_key(*k)) {
            state += &format!("unset -v {k}\n");
        }
        for n in &self.names {
            state += &format!("__fw_user[{}]=1\n", n.to_ascii_lowercase());
        }
        if !self.typed.is_empty() {
            state += &format!("__fw_typed={}\n", shell_quote(&self.typed));
        }
        if !state.is_empty() {
            fs::write(dir.join("state"), state)?;
        }
        let known: String = self.env.iter().map(|(k, v)| format!("{k} {}\n", b64(v.as_bytes()))).collect();
        fs::write(dir.join("env"), known)
    }
}

fn parse_env(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(k, v)| (k.to_owned(), String::from_utf8_lossy(&unb64(v)).into_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_both_ways() {
        for t in ["", "a", "ab", "abc", "привет, мир\n"] {
            assert_eq!(unb64(&b64(t.as_bytes())), t.as_bytes());
        }
        assert_eq!(b64(b"ab"), "YWI=");
    }

    #[test]
    fn folders_both_ways() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("drive_c/Program Files/Моя Игра")).unwrap();
        let d = vec![('c', root.join("drive_c"))];
        let game = root.join("drive_c/Program Files/Моя Игра");
        assert_eq!(to_windows(&game, &d), r"C:\Program Files\Моя Игра");
        assert_eq!(to_windows(Path::new("/etc/ssl"), &d), r"Z:\etc\ssl");
        assert_eq!(to_windows(Path::new("/"), &d), r"Z:\");
        assert_eq!(to_linux(r"c:\PROGRAM files\моя игра", &d), Some(game));
        assert_eq!(to_linux(r"Z:\etc", &d), Some("/etc".into()));
        assert_eq!(to_linux(r"Q:\x", &d), None);
    }

    #[test]
    fn what_goes_back_to_bash() {
        let t = tempfile::tempdir().unwrap();
        let before: BTreeMap<String, String> = [("KEEP".into(), "1".into()), ("GONE".into(), "x".into())].into();
        let mut s = Session { env: before.clone(), stdin_over: true, ..Default::default() };
        let mut lines = format!("I\nE {} {}\nE {}\n", b64(b"NEW"), b64("it's".as_bytes()), b64(b"GONE"));
        lines += &format!("E {} {}\nE {} {}\nC {}\nD 7\n", b64(b"Path"), b64(b"x"), b64(b"a;rm"), b64(b"x"), b64(br"Z:\etc"));
        lines.insert_str(0, &format!("F {}\nF {}\nK {}\n", b64(b"Sq"), b64(b"x]=$(id)"), b64(b"ls\r")));
        let (a, b) = lines.as_bytes().split_at(9);
        s.feed(a);
        assert_eq!(s.rc, None);
        s.feed(b);
        assert_eq!((s.rc, s.opened), (Some(7), true));
        s.save(t.path(), &before, Path::new("/tmp"), &[]).unwrap();
        assert_eq!(fs::read_to_string(t.path().join("state")).unwrap(), "builtin cd -- '/etc'\nexport NEW='it'\\''s'\nunset -v GONE\n__fw_user[sq]=1\n__fw_typed='ls\r'\n");
        assert_eq!(parse_env(&fs::read_to_string(t.path().join("env")).unwrap())["NEW"], "it's");
    }

    #[test]
    fn only_a_private_folder() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let t = tempfile::tempdir().unwrap();
        let dir = own_folder(t.path(), 7).unwrap();
        assert_eq!(fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        assert!(own_folder(t.path(), 7).is_ok());
        fs::set_permissions(t.path().join("favor-ps"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(own_folder(t.path(), 7).is_err());
        let other = tempfile::tempdir().unwrap();
        symlink(t.path(), other.path().join("favor-ps")).unwrap();
        assert!(own_folder(other.path(), 7).is_err());
    }

    #[test]
    fn exit_codes_and_plain_text() {
        assert_eq!((exit_byte(0), exit_byte(5), exit_byte(256), exit_byte(-1)), (0, 5, 1, 255));
        assert_eq!(without_escapes(b"\x1b]0;t\x07a\x1b[31mb\x1b[0m\r\n"), b"ab\n");
    }
}
