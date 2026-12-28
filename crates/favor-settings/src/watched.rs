//! Work that goes on only while its page is open.

use std::sync::atomic::{AtomicBool, Ordering};

pub struct Watched {
    open: AtomicBool,
    runs: AtomicBool,
}

impl Watched {
    pub const fn new() -> Self {
        Self { open: AtomicBool::new(false), runs: AtomicBool::new(false) }
    }

    /// The page came (`here`) or went. `round` does one step on a thread of its own, its pause
    /// included, and says `false` when the window is gone.
    pub fn shown(&'static self, here: bool, mut round: impl FnMut() -> bool + Send + 'static) {
        self.open.store(here, Ordering::SeqCst);
        if !here || self.runs.swap(true, Ordering::SeqCst) {
            return;
        }
        std::thread::spawn(move || loop {
            while self.open.load(Ordering::SeqCst) {
                if !round() {
                    return;
                }
            }
            self.runs.store(false, Ordering::SeqCst);
            // Opened again between the two lines above?
            if !self.open.load(Ordering::SeqCst) || self.runs.swap(true, Ordering::SeqCst) {
                return;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    #[test]
    fn stops_with_the_page_and_starts_again() {
        static W: Watched = Watched::new();
        let (tx, rx) = channel();
        let round = |tx: std::sync::mpsc::Sender<()>| {
            move || {
                std::thread::sleep(Duration::from_millis(2));
                tx.send(()).is_ok()
            }
        };
        W.shown(true, round(tx.clone()));
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        W.shown(false, round(tx.clone()));
        while rx.recv_timeout(Duration::from_millis(300)).is_ok() {}
        W.shown(true, round(tx.clone()));
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        W.shown(false, round(tx));
    }
}
