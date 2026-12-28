//! Main-loop watchdog: a frozen compositor freezes the whole screen with no way out. If the
//! event loop makes no progress for `STALL` (a deadlock, a blocking call into a hung client),
//! the compositor aborts: favor-init restarts the session, and the core dump (core_pattern set
//! by favor-init) shows where it was stuck. `FAVOR_COMP_WATCHDOG=0` disables it (debuggers).

use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// No progress for this long = hung.
const STALL: Duration = Duration::from_secs(20);
/// The loop bumps the counter at least this often (timer source), even when idle.
pub const BEAT: Duration = Duration::from_secs(1);

#[derive(Clone, Default)]
pub struct Heartbeat(Arc<AtomicU64>);

impl Heartbeat {
    pub fn beat(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// Starts the watchdog thread; returns the heartbeat the event loop must keep bumping.
pub fn start() -> Heartbeat {
    let hb = Heartbeat::default();
    if std::env::var("FAVOR_COMP_WATCHDOG").as_deref() == Ok("0") {
        return hb;
    }
    // Allow a core dump of this process for post-mortem debugging.
    let lim = libc::rlimit { rlim_cur: libc::RLIM_INFINITY, rlim_max: libc::RLIM_INFINITY };
    // SAFETY: valid pointer to a local struct.
    unsafe { libc::setrlimit(libc::RLIMIT_CORE, &lim) };
    start_hitch_monitor();
    let counter = hb.0.clone();
    let _ = std::thread::Builder::new().name("favor-watchdog".into()).spawn(move || {
        let mut last = counter.load(Ordering::Relaxed);
        let mut still = Duration::ZERO;
        let step = Duration::from_secs(2);
        loop {
            // CLOCK_MONOTONIC sleep: time spent in system suspend does not count.
            std::thread::sleep(step);
            let now = counter.load(Ordering::Relaxed);
            if now != last {
                last = now;
                still = Duration::ZERO;
                continue;
            }
            still += step;
            if still >= STALL {
                tracing::error!("event loop stalled for {}s: aborting so the session restarts", still.as_secs());
                eprintln!("[favor-comp] event loop stalled for {}s — abort (core dump for debugging)", still.as_secs());
                std::process::abort();
            }
        }
    });
    hb
}

/// The displays are off: nobody sees a hitch or hears a stick being plugged in, and the threads
/// that look around many times a second rest.
pub static SCREEN_DARK: AtomicBool = AtomicBool::new(false);

/// Short hitches of the event loop (input, cursor and frames wait while it is away), logged
/// with where the main thread was: in the kernel (`wchan`, e.g. waiting on the GPU) or running
/// our own code (`running`). Samples `/proc/self/task/<main>/wchan` every 4 ms, and less often
/// while nothing goes on, so as not to wake a resting processor.
fn start_hitch_monitor() {
    const SAMPLE: Duration = Duration::from_millis(4);
    const HITCH: Duration = Duration::from_millis(24);
    /// Idle samples (a second) after which it looks at every 20 ms only.
    const RESTING: u32 = 250;
    // SAFETY: getpid has no preconditions; the main thread's tid is the pid.
    let tid = unsafe { libc::getpid() };
    let wchan_path = format!("/proc/self/task/{tid}/wchan");
    let stat_path = format!("/proc/self/task/{tid}/stat");
    let stack_path = format!("/proc/self/task/{tid}/stack");
    // Kept open: opening a file of `/proc` costs more than reading it.
    let read = |file: &Option<std::fs::File>| {
        let mut buf = [0u8; 512];
        let n = file.as_ref().and_then(|f| f.read_at(&mut buf, 0).ok()).unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    };
    let _ = std::thread::Builder::new().name("favor-hitches".into()).spawn(move || {
        let (wchan_file, stat_file) = (std::fs::File::open(&wchan_path).ok(), std::fs::File::open(&stat_path).ok());
        let mut since: Option<std::time::Instant> = None;
        let mut seen: Vec<(String, u32)> = Vec::new();
        let mut stack = String::new();
        let mut last_log = std::time::Instant::now() - Duration::from_secs(10);
        let mut resting = 0u32;
        loop {
            if SCREEN_DARK.load(Ordering::Relaxed) {
                since = None;
                seen.clear();
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            std::thread::sleep(if resting < RESTING { SAMPLE } else { SAMPLE * 5 });
            let wchan = read(&wchan_file);
            // Idle: waiting for events.
            let idle = wchan.contains("epoll") || wchan.contains("ep_poll");
            if idle {
                resting = resting.saturating_add(1);
                if let Some(t) = since.take() {
                    let d = t.elapsed();
                    if d >= HITCH && last_log.elapsed() >= Duration::from_secs(1) {
                        last_log = std::time::Instant::now();
                        let what: Vec<String> = seen.iter().map(|(w, n)| format!("{w}x{n}")).collect();
                        tracing::warn!(ms = d.as_millis() as u64, at = %what.join(","), stack = %stack, "event loop hitch");
                    }
                    seen.clear();
                    stack.clear();
                }
                continue;
            }
            resting = 0;
            let state = read(&stat_file)
                .rsplit(')')
                .next()
                .and_then(|r| r.split_whitespace().next())
                .map(str::to_string)
                .unwrap_or_default();
            let w = if wchan.is_empty() || wchan == "0" || state == "R" { "running".to_string() } else { wchan };
            let started = *since.get_or_insert_with(std::time::Instant::now);
            // The kernel stack of the first long wait (where it blocks).
            if w != "running" && stack.is_empty() && started.elapsed() >= Duration::from_millis(12) {
                stack = std::fs::read_to_string(&stack_path)
                    .unwrap_or_default()
                    .lines()
                    .take(8)
                    .filter_map(|l| l.split_whitespace().nth(1))
                    .collect::<Vec<_>>()
                    .join("<");
            }
            match seen.iter_mut().find(|(x, _)| *x == w) {
                Some(e) => e.1 += 1,
                None => seen.push((w, 1)),
            }
        }
    });
}
