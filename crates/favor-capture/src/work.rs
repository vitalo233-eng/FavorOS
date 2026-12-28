//! The thread that draws into the pixels: a large picture never holds the window up.

use favor_capture::{Canvas, Op};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::sync::mpsc::{channel, Sender};

pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;

enum Job {
    Show(Vec<Op>),
    Run(Box<dyn FnOnce(&Canvas) + Send>),
}

pub struct Worker(Sender<Job>);

impl Worker {
    /// `ready` is called in the thread with the picture and the number of marks on it.
    pub fn start(opened: Canvas, ready: impl Fn(&Canvas, usize) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let (mut now, mut done) = (opened.clone(), Vec::<Op>::new());
            let mut waiting = None;
            while let Some(job) = waiting.take().or_else(|| rx.recv().ok()) {
                match job {
                    Job::Show(mut ops) => {
                        // Only the last of several states is worth drawing.
                        while waiting.is_none() {
                            match rx.try_recv() {
                                Ok(Job::Show(later)) => ops = later,
                                Ok(other) => waiting = Some(other),
                                Err(_) => break,
                            }
                        }
                        if !ops.starts_with(&done) {
                            now = opened.clone();
                            done.clear();
                        }
                        ops[done.len()..].iter().for_each(|op| now.apply(op));
                        done = ops;
                        ready(&now, done.len());
                    }
                    Job::Run(f) => f(&now),
                }
            }
        });
        Self(tx)
    }

    pub fn show(&self, ops: Vec<Op>) {
        let _ = self.0.send(Job::Show(ops));
    }

    /// After everything asked for before.
    pub fn run(&self, f: impl FnOnce(&Canvas) + Send + 'static) {
        let _ = self.0.send(Job::Run(Box::new(f)));
    }
}

pub fn pixels(c: &Canvas) -> Pixels {
    let (w, h) = (c.visible().2, c.visible().3);
    let mut buf = Pixels::new(w, h);
    c.write_premultiplied(buf.make_mut_bytes());
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_gives_the_first_picture_back() {
        let img = image::RgbaImage::from_fn(40, 40, |x, y| image::Rgba([x as u8 * 6, y as u8 * 6, 0, 255]));
        let (tx, rx) = channel();
        let w = Worker::start(Canvas::new(&img).unwrap(), move |c, n| tx.send((c.picture(), n)).unwrap());
        let hide = Op::Hide { rect: (0.0, 0.0, 20.0, 20.0), seed: 5 };
        w.show(vec![hide.clone()]);
        let (a, n) = rx.recv().unwrap();
        assert!(n == 1 && a != img);
        w.show(vec![]);
        assert_eq!(rx.recv().unwrap(), (img, 0));
        w.show(vec![hide]);
        let (tx, saved) = channel();
        w.run(move |c| tx.send(c.picture()).unwrap());
        assert_eq!(saved.recv().unwrap(), a, "what is saved has the marks asked for before");
    }
}
