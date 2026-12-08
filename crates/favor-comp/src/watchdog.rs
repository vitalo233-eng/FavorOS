//! Main-loop watchdog: a frozen compositor freezes the whole screen with no way out. If the
//! event loop makes no progress for `STALL` (a deadlock, a blocking call into a hung client),
//! the compositor aborts: favor-init restarts the session, and the core dump (core_pattern set
//! by favor-init) shows where it was stuck. `FAVOR_COMP_WATCHDOG=0` disables it (debuggers).

use std::sync::atomic::{AtomicU64, Ordering};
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
