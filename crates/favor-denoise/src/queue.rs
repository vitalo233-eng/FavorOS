//! Samples from one thread to another without waiting.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

pub struct Queue {
    data: Box<[AtomicU32]>,
    /// Samples ever written and ever read; only the writer moves the one, only the reader the other.
    written: AtomicUsize,
    read: AtomicUsize,
}

impl Queue {
    /// `size` must be a power of two.
    pub fn new(size: usize) -> Self {
        assert!(size.is_power_of_two());
        Queue { data: (0..size).map(|_| AtomicU32::new(0)).collect(), written: AtomicUsize::new(0), read: AtomicUsize::new(0) }
    }

    pub fn len(&self) -> usize {
        self.written.load(Ordering::Acquire).wrapping_sub(self.read.load(Ordering::Acquire))
    }

    /// Puts what fits; the number of samples taken.
    pub fn push(&self, x: &[f32]) -> usize {
        let w = self.written.load(Ordering::Relaxed);
        let free = self.data.len() - w.wrapping_sub(self.read.load(Ordering::Acquire));
        let n = x.len().min(free);
        for (i, v) in x[..n].iter().enumerate() {
            self.data[w.wrapping_add(i) & (self.data.len() - 1)].store(v.to_bits(), Ordering::Relaxed);
        }
        self.written.store(w.wrapping_add(n), Ordering::Release);
        n
    }

    /// Fills the beginning of `out` with what there is; the number of samples given.
    pub fn pop(&self, out: &mut [f32]) -> usize {
        let r = self.read.load(Ordering::Relaxed);
        let n = out.len().min(self.written.load(Ordering::Acquire).wrapping_sub(r));
        for (i, v) in out[..n].iter_mut().enumerate() {
            *v = f32::from_bits(self.data[r.wrapping_add(i) & (self.data.len() - 1)].load(Ordering::Relaxed));
        }
        self.read.store(r.wrapping_add(n), Ordering::Release);
        n
    }

    /// Forgets the oldest samples, all but `keep`. Only for the reader.
    pub fn drop_to(&self, keep: usize) {
        let w = self.written.load(Ordering::Acquire);
        if w.wrapping_sub(self.read.load(Ordering::Relaxed)) > keep {
            self.read.store(w.wrapping_sub(keep), Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_come_in_order_and_none_is_lost() {
        let q = std::sync::Arc::new(Queue::new(1024));
        let w = q.clone();
        let t = std::thread::spawn(move || {
            let all: Vec<f32> = (0..200_000).map(|i| i as f32).collect();
            let mut at = 0;
            while at < all.len() {
                at += w.push(&all[at..(at + 700).min(all.len())]);
                std::thread::yield_now();
            }
        });
        let mut next = 0;
        let mut b = [0.0; 480];
        while next < 200_000 {
            let n = q.pop(&mut b);
            for v in &b[..n] {
                assert_eq!(*v, next as f32);
                next += 1;
            }
        }
        t.join().unwrap();
        assert_eq!(q.len(), 0);
        q.push(&[1.0, 2.0, 3.0]);
        q.drop_to(1);
        assert_eq!((q.pop(&mut b), b[0]), (1, 3.0));
    }
}
