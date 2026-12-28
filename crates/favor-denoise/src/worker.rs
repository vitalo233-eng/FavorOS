//! The thread the net works in, and the end of it the sound thread holds.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::{JoinHandle, Thread};
use std::time::Duration;

use df::tract::{DfParams, DfTract, RuntimeParams};
use ndarray::{ArrayView2, ArrayViewMut2};

use crate::meters::Board;
use crate::queue::Queue;

/// What the net takes at a time: 10 ms.
pub const HOP: usize = 480;
/// The net's own delay (its window and the two steps it looks ahead).
pub const NET_DELAY: usize = 3 * HOP;
/// A second and a third: far more than ever waits.
const ROOM: usize = 65_536;
/// Steps that may wait for the net. More means that this processor does not keep up: the
/// waiting sound goes past the net, for sound with noise is better than sound with holes.
const WAITING: usize = 5;
/// Kept ready from the beginning, for a thread that wakes a little late (samples).
const RESERVE: usize = HOP / 2;
/// How often it is looked whether less delay would do (samples).
const LOOK: usize = 5 * crate::RATE as usize;

const LOADING: u8 = 0;
const WORKS: u8 = 1;
const BROKEN: u8 = 2;

struct Shared {
    input: Queue,
    output: Queue,
    strength: AtomicU32,
    state: AtomicU8,
    stop: AtomicBool,
    past: AtomicU32,
}

pub struct Denoiser {
    shared: Arc<Shared>,
    wake: Thread,
    join: Option<JoinHandle<()>>,
    /// The least that lay ready after a block since the last look, and samples until the next one.
    spare: usize,
    until: usize,
    /// The first sound of the net has come.
    flows: bool,
    gaps: u32,
}

impl Denoiser {
    /// The net loads in its thread (up to half a second); until then the microphone is silent.
    /// `meters`: the file for the readings.
    pub fn new(model: PathBuf, meters: Option<PathBuf>) -> Option<Self> {
        let shared = Arc::new(Shared {
            input: Queue::new(ROOM),
            output: Queue::new(ROOM),
            strength: AtomicU32::new(1f32.to_bits()),
            state: AtomicU8::new(LOADING),
            stop: AtomicBool::new(false),
            past: AtomicU32::new(0),
        });
        let s = shared.clone();
        let join = std::thread::Builder::new().name("favor-denoise".into()).spawn(move || work(&s, model, meters)).ok()?;
        Some(Denoiser { shared, wake: join.thread().clone(), join: Some(join), spare: usize::MAX, until: LOOK, flows: false, gaps: 0 })
    }

    pub fn set_strength(&self, v: f32) {
        self.shared.strength.store(v.to_bits(), Ordering::Relaxed);
    }

    /// Loaded, or known not to load.
    pub fn is_ready(&self) -> bool {
        self.shared.state.load(Ordering::Acquire) != LOADING
    }

    /// Steps of 10 ms that went past the net because it did not keep up.
    pub fn went_past(&self) -> u32 {
        self.shared.past.load(Ordering::Relaxed)
    }

    /// Times the net was late and silence was put in.
    pub fn gaps(&self) -> u32 {
        self.gaps
    }

    /// One block of the sound thread, in place. The delay finds itself: what is not ready is
    /// silence once, and from then on there is that much more in reserve.
    pub fn run(&mut self, buf: &mut [f32]) {
        let s = &*self.shared;
        match s.state.load(Ordering::Acquire) {
            BROKEN => return,
            LOADING => return buf.fill(0.0),
            _ => {}
        }
        s.input.push(buf);
        self.wake.unpark();
        let n = buf.len();
        let ready = s.output.len();
        if !self.flows {
            if ready < n + RESERVE {
                return buf.fill(0.0);
            }
            self.flows = true;
        }
        if ready < n {
            // Silence first, then the sound: what comes next goes on from there.
            buf[..n - ready].fill(0.0);
            s.output.pop(&mut buf[n - ready..]);
            self.spare = 0;
            self.gaps += 1;
            return;
        }
        s.output.pop(buf);
        self.spare = self.spare.min(ready - n);
        self.until = self.until.saturating_sub(n);
        if self.until == 0 {
            // After a hitch more lies in reserve than is needed; it goes away in a pause.
            if self.spare > 2 * HOP {
                if buf.iter().any(|v| v.abs() > 1e-3) {
                    return;
                }
                s.output.drop_to(ready - n - (self.spare - HOP));
            }
            self.spare = usize::MAX;
            self.until = LOOK;
        }
    }
}

impl Drop for Denoiser {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        self.wake.unpark();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Before ordinary programs, after the sound itself. Without the right to it, as it is.
fn hurry() {
    // SAFETY: plain system calls on this thread.
    unsafe {
        let p = libc::sched_param { sched_priority: 20 };
        if libc::sched_setscheduler(0, libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK, &p) != 0 {
            libc::setpriority(libc::PRIO_PROCESS, libc::syscall(libc::SYS_gettid) as libc::id_t, -11);
        }
    }
}

fn load(model: PathBuf) -> Option<DfTract> {
    // The library panics on a model it does not understand.
    let net = std::panic::catch_unwind(|| DfTract::new(DfParams::new(model)?, &RuntimeParams::default_with_ch(1)));
    match net {
        Ok(Ok(n)) if n.hop_size == HOP && n.sr == crate::RATE as usize => Some(n),
        Ok(Ok(_)) => None,
        Ok(Err(e)) => {
            eprintln!("favor-denoise: {e:#}");
            None
        }
        Err(_) => None,
    }
}

fn work(s: &Shared, model: PathBuf, meters: Option<PathBuf>) {
    let Some(mut net) = load(model) else {
        s.state.store(BROKEN, Ordering::Release);
        return;
    };
    let board = meters.and_then(|p| Board::open(&p));
    hurry();
    s.state.store(WORKS, Ordering::Release);
    let mut strength = f32::NAN;
    // The sound as it came, as late as the net gives it.
    let mut late: VecDeque<f32> = std::iter::repeat_n(0.0, NET_DELAY).collect();
    let (mut x, mut y, mut dry) = ([0f32; HOP], [0f32; HOP], [0f32; HOP]);
    let mut gone = 0f32;
    while !s.stop.load(Ordering::Acquire) {
        if s.input.len() < HOP {
            std::thread::park_timeout(Duration::from_millis(200));
            continue;
        }
        let past = s.input.len() > WAITING * HOP;
        s.input.pop(&mut x);
        late.extend(x);
        dry.iter_mut().zip(late.drain(..HOP)).for_each(|(d, v)| *d = v);
        let want = f32::from_bits(s.strength.load(Ordering::Relaxed));
        if want != strength {
            strength = want;
            net.set_atten_lim(crate::limit_db(want).max(0.02));
        }
        let done = !past
            && match (ArrayView2::from_shape((1, HOP), &x), ArrayViewMut2::from_shape((1, HOP), &mut y)) {
                (Ok(a), Ok(b)) => net.process(a, b).is_ok(),
                _ => false,
            };
        if !done || y.iter().any(|v| !v.is_finite()) {
            s.past.fetch_add(1, Ordering::Relaxed);
            y = dry;
        }
        s.output.push(&y);
        if let Some(b) = &board {
            let level = |x: &[f32]| x.iter().map(|v| v * v).sum::<f32>() / HOP as f32 + 1e-10;
            let now = if level(&dry) < 1e-8 { 0.0 } else { (10.0 * (level(&y) / level(&dry)).log10()).clamp(-60.0, 0.0) };
            gone += (now - gone) * 0.2;
            b.write(&[gone]);
        }
    }
}
