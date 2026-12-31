//! Learning a face: straight ahead first, then the head goes round and a ring fills.

use crate::engine::{Hint, Seen};
use crate::who::near;

/// Parts of the ring, from the top clockwise as the person sees it in a mirror.
pub const PARTS: usize = 8;
/// So many of them are enough: a stiff neck must not keep anybody out.
const ENOUGH: usize = 6;
/// Pictures straight ahead.
const STRAIGHT: usize = 4;
/// All pictures must be of one person: straight ones by this much...
const SAME: f32 = 0.6;
/// ...and those with the head turned by this.
const TURNED: f32 = 0.5;
/// Whoever adds a face has given the password and is awake: only eyes that are closed for sure are
/// not taken. Whether the face is a live one is not asked here: the models doubt some people in some
/// light, and a flat picture gets no further than the first step, for its head does not turn...
const OPEN: f32 = 0.12;
/// ...and so many pictures of them in a row are spoken about.
const CLOSED: u32 = 6;
/// A stranger comes no nearer than this as a rule.
const OTHER: f32 = 0.25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Wants a look straight ahead.
    Straight(Option<Hint>),
    /// Wants the head to go round; `true`: this picture filled a part.
    Round(bool),
    Done,
    /// Another person has come before the camera: all over again.
    Another,
}

#[derive(Default)]
pub struct Learn {
    straight: Vec<Vec<f32>>,
    rest: (f32, f32),
    /// One row of numbers for each part of the ring.
    round: [Option<Vec<f32>>; PARTS],
    closed: u32,
}

fn mean(all: &[Vec<f32>]) -> Vec<f32> {
    let mut m = vec![0.0; all.first().map_or(0, Vec::len)];
    for v in all {
        m.iter_mut().zip(v).for_each(|(m, v)| *m += v);
    }
    let n = m.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
    m.iter_mut().for_each(|x| *x /= n);
    m
}

impl Learn {
    pub fn filled(&self) -> [bool; PARTS] {
        std::array::from_fn(|i| self.round[i].is_some())
    }

    pub fn is_round(&self) -> bool {
        self.straight.len() >= STRAIGHT
    }

    /// The part of the ring a head points to. A flat picture has none however it is turned: its
    /// nose stays where it is between the eyes and the mouth.
    fn part(&self, s: &Seen) -> Option<usize> {
        // To the person's right is to the right in a mirror and to the left in the picture.
        let x = -(s.face.turned() - self.rest.0) / 0.34;
        let y = (s.face.nodded() - self.rest.1) / 0.11;
        if x.hypot(y) < 0.75 {
            return None;
        }
        let round = x.atan2(-y).rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU;
        Some((round * PARTS as f32).round() as usize % PARTS)
    }

    pub fn next(&mut self, s: &Seen, who: impl FnOnce(&Seen) -> Result<Vec<f32>, String>) -> Result<Step, String> {
        if !self.is_round() {
            if s.face.turned().abs() > 0.22 {
                return Ok(Step::Straight(Some(Hint::Straight)));
            }
            if s.open < OPEN {
                self.closed += 1;
                return Ok(Step::Straight((self.closed >= CLOSED).then_some(Hint::Eyes)));
            }
            self.closed = 0;
            let v = who(s)?;
            if self.straight.iter().any(|o| near(o, &v) < SAME) {
                *self = Self::default();
                return Ok(Step::Another);
            }
            let n = self.straight.len() as f32;
            self.rest = ((self.rest.0 * n + s.face.turned()) / (n + 1.0), (self.rest.1 * n + s.face.nodded()) / (n + 1.0));
            self.straight.push(v);
            return Ok(if self.is_round() { Step::Round(false) } else { Step::Straight(None) });
        }
        let Some(p) = self.part(s).filter(|&p| self.round[p].is_none()) else { return Ok(Step::Round(false)) };
        let v = who(s)?;
        let like = near(&mean(&self.straight), &v);
        if like < OTHER {
            *self = Self::default();
            return Ok(Step::Another);
        }
        // Too far round to be of use: a little less will come.
        if like < TURNED {
            return Ok(Step::Round(false));
        }
        self.round[p] = Some(v);
        let done = self.round.iter().flatten().count() >= ENOUGH;
        Ok(if done { Step::Done } else { Step::Round(true) })
    }

    /// What is kept of the face.
    pub fn result(&self) -> Vec<Vec<f32>> {
        std::iter::once(mean(&self.straight)).chain(self.round.iter().flatten().cloned()).collect()
    }
}

/// How near a face is to those kept.
pub fn nearest(kept: &[Vec<f32>], v: &[f32]) -> f32 {
    kept.iter().filter(|k| k.len() == v.len()).map(|k| near(k, v)).fold(-1.0, f32::max)
}
