//! `favor-terminal --script-child FILE`: the process between the terminal and a script opened by
//! a double click. It starts the script in its own folder and leaves with its exit code.
//!
//! When the window closes, console programs of the script end with it, programs with windows of
//! their own (a game started by `start.sh`) and the scripts waiting for them stay.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use favor_fileops::scripts;

static HANGUP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_hangup(_: libc::c_int) {
    HANGUP.store(true, Ordering::Relaxed);
}

/// Runs the script to its end; the result is the exit code (128 + signal when killed).
pub fn child(path: &Path) -> i32 {
    let Some(argv) = scripts::command(path) else {
        eprintln!("{}: not a script", path.display());
        return 127;
    };
    // The keys Ctrl+C and Ctrl+\ are for the script. There is no shell to bring back what Ctrl+Z
    // stops. The window closing is handled below, for each program apart.
    // SAFETY: plain signal set-up before any thread starts; the handler only stores a flag.
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGQUIT, libc::SIG_IGN);
        libc::signal(libc::SIGTSTP, libc::SIG_IGN);
        let mut act: libc::sigaction = std::mem::zeroed();
        act.sa_sigaction = on_hangup as *const () as usize;
        libc::sigaction(libc::SIGHUP, &act, std::ptr::null_mut());
        libc::sigaction(libc::SIGTERM, &act, std::ptr::null_mut());
    }
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).envs(scripts::environment(path));
    if let Some(dir) = path.parent().filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    // SAFETY: only signal(2) between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGQUIT, libc::SIG_DFL);
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            libc::signal(libc::SIGHUP, libc::SIG_IGN);
            Ok(())
        });
    }
    let started = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}: {e}", argv[0].to_string_lossy());
            return if e.kind() == std::io::ErrorKind::NotFound { 127 } else { 126 };
        }
    };
    let pid = started.id() as i32;
    let mut status = 0;
    loop {
        // SAFETY: waits for our own child; a signal interrupts the call.
        let r = unsafe { libc::waitpid(pid, &mut status, 0) };
        if r == pid {
            break;
        }
        if HANGUP.load(Ordering::Relaxed) {
            end_console_programs();
            return 129;
        }
        if r < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return 1;
        }
    }
    let status = std::process::ExitStatus::from_raw(status);
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

/// Does the process have a library of windows loaded? Such a program lives on its own.
fn has_windows(maps: &str) -> bool {
    ["/libwayland-client.so", "/libX11.so", "/libxcb.so", "/winex11.so", "/winewayland.so"].iter().any(|l| maps.contains(l))
}

/// Of the processes `(pid, parent, has windows)` those that end with the terminal window: all
/// but programs with windows and what waits for them.
fn to_end(list: &[(i32, i32, bool)], me: i32) -> Vec<i32> {
    let parent: HashMap<i32, i32> = list.iter().map(|&(p, pp, _)| (p, pp)).collect();
    let mut stay = HashSet::new();
    for &(p, _, w) in list {
        let mut at = w.then_some(p);
        while let Some(p) = at {
            if p == me || !stay.insert(p) {
                break;
            }
            at = parent.get(&p).copied();
        }
    }
    list.iter().map(|x| x.0).filter(|p| *p != me && !stay.contains(p)).collect()
}

/// Processes of this session.
fn session() -> Vec<(i32, i32, bool)> {
    // SAFETY: getsid of the calling process.
    let sid = unsafe { libc::getsid(0) };
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let pid: i32 = e.file_name().to_str()?.parse().ok()?;
            let stat = fs::read_to_string(e.path().join("stat")).ok()?;
            let mut f = stat.rsplit_once(") ")?.1.split(' ');
            let (state, ppid) = (f.next()?, f.next()?.parse().ok()?);
            let s: i32 = f.nth(1)?.parse().ok()?;
            (s == sid && state != "Z").then(|| (pid, ppid, fs::read_to_string(e.path().join("maps")).is_ok_and(|m| has_windows(&m))))
        })
        .collect()
}

fn end_console_programs() {
    let me = std::process::id() as i32;
    let list = to_end(&session(), me);
    let kill = |sig| {
        for p in &list {
            // SAFETY: signals to processes of our own session.
            unsafe { libc::kill(*p, sig) };
        }
    };
    kill(libc::SIGTERM);
    kill(libc::SIGCONT);
    let until = Instant::now() + Duration::from_millis(700);
    // SAFETY: signal 0 only asks whether the process is there.
    let alive = |p: &i32| unsafe { libc::kill(*p, 0) } == 0 && !fs::read_to_string(format!("/proc/{p}/stat")).is_ok_and(|s| s.contains(") Z "));
    while Instant::now() < until && list.iter().any(alive) {
        std::thread::sleep(Duration::from_millis(20));
    }
    for p in list.iter().filter(|p| alive(p)) {
        // SAFETY: as above.
        unsafe { libc::kill(*p, libc::SIGKILL) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_game_stays_with_the_script_that_waits_for_it() {
        // 10 = this process; 11 = start.sh; 12 = helper; 13 = game; 14 = its console child; 15 = log viewer
        let l = [(10, 1, false), (11, 10, false), (12, 11, false), (13, 11, true), (14, 13, false), (15, 1, false)];
        assert_eq!(to_end(&l, 10), [12, 14, 15]);
        let l = [(10, 1, false), (11, 10, false), (12, 11, false)];
        assert_eq!(to_end(&l, 10), [11, 12]);
    }
}
