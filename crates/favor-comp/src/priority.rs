//! CPU priority of the compositor.
//!
//! Input, the cursor and every frame go through the compositor's main thread. At the ordinary
//! priority a game that keeps all cores busy makes it wait for its turn: libinput reported events
//! handled 20 to 76 ms late and the pointer moved in jumps. The thread works for a millisecond or
//! two per frame, so it runs ahead of ordinary programs. Programs it starts do not inherit this.

use tracing::{info, warn};

/// Threads of the GL driver that a frame waits for: command submission and GL worker threads.
fn is_driver_thread(name: &str) -> bool {
    [":cs", ":gl", ":gdrv"].iter().any(|part| name.contains(part))
}

/// Raises the calling thread and the driver threads created so far.
pub fn raise_compositor() {
    let param = libc::sched_param { sched_priority: 1 };
    // SAFETY: plain system calls on this process's own threads with valid arguments.
    let rc = unsafe { libc::sched_setscheduler(0, libc::SCHED_RR | libc::SCHED_RESET_ON_FORK, &param) };
    if rc != 0 {
        warn!(err = %std::io::Error::last_os_error(), "Compositor stays at the ordinary priority");
        return;
    }
    let mut raised = 0;
    for task in std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten() {
        let name = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
        let Some(tid) = task.file_name().to_str().and_then(|t| t.parse::<i32>().ok()) else { continue };
        if is_driver_thread(&name) && raise_nice(tid, -15) {
            raised += 1;
        }
    }
    info!(driver_threads = raised, "Compositor runs ahead of ordinary programs");
}

/// Negative nice for one thread; its children start at the ordinary one.
fn raise_nice(tid: i32, nice: i32) -> bool {
    let param = libc::sched_param { sched_priority: 0 };
    // SAFETY: as above.
    unsafe {
        libc::sched_setscheduler(tid, libc::SCHED_OTHER | libc::SCHED_RESET_ON_FORK, &param) == 0
            && libc::setpriority(libc::PRIO_PROCESS as _, tid as libc::id_t, nice) == 0
    }
}

/// XWayland carries the input and the frames of X11 and Windows programs. Its sockets are made by
/// the compositor, so their credentials name the compositor itself: the child is looked up by name.
pub fn raise_xwayland() {
    let own = std::process::id();
    let child = std::fs::read_dir("/proc").into_iter().flatten().flatten().find_map(|entry| {
        let pid = entry.file_name().to_str()?.parse::<i32>().ok()?;
        let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
        is_child(&stat, "Xwayland", own).then_some(pid)
    });
    match child {
        Some(pid) if raise_nice(pid, -10) => info!(pid, "XWayland runs ahead of ordinary programs"),
        _ => warn!("XWayland stays at the ordinary priority"),
    }
}

/// Whether a `/proc/<pid>/stat` line is of the program `name` started by `parent`.
fn is_child(stat: &str, name: &str, parent: u32) -> bool {
    let Some((head, tail)) = stat.rsplit_once(')') else { return false };
    head.split_once('(').is_some_and(|(_, comm)| comm == name)
        && tail.split_whitespace().nth(1).and_then(|p| p.parse().ok()) == Some(parent)
}

#[cfg(test)]
mod tests {
    use super::{is_child, is_driver_thread};

    #[test]
    fn driver_threads() {
        assert!(is_driver_thread("favor-comp:cs0\n"));
        assert!(is_driver_thread("favor-co:gdrv0"));
        assert!(!is_driver_thread("favor-notify-su"));
        assert!(!is_driver_thread("favor-c:disk$0"));
    }

    #[test]
    fn xwayland_child() {
        assert!(is_child("9478 (Xwayland) S 9448 9448 1", "Xwayland", 9448));
        assert!(!is_child("9478 (Xwayland) S 1 9448 1", "Xwayland", 9448));
        assert!(!is_child("9448 (favor-comp) S 9448 1 1", "Xwayland", 9448));
    }
}
