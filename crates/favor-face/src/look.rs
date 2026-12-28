//! From what single pictures say to one word about a person: theirs, not theirs, only a picture.

use crate::engine::Hint;
use std::time::Duration;

/// How near a face must be to those kept. Among a million pairs of strangers none came nearer
/// than 0.523; how it was measured is told in `tasks/88-face.md`.
pub const NEAR: f32 = 0.55;
/// Below this it is somebody else.
pub const FAR: f32 = 0.38;
/// How surely a face must be live.
pub const LIVE: f32 = 0.97;
pub const OPEN: f32 = 0.5;
/// How far a head may be turned away and still look at the screen.
pub const TURN: f32 = 0.35;

/// So many pictures in a row must show a live face with open eyes...
const AGREE: usize = 5;
/// ...and in so many of them it must be asked whose it is. That takes the longest.
const ASKED: usize = 2;
/// The very faces that were asked about must be live themselves: a photo of the person followed by
/// a live stranger is nobody.
const LIVE_ITSELF: f32 = 0.9;
/// Pictures older than this are forgotten.
const ROW: Duration = Duration::from_millis(2500);
/// A stranger is called so after this many answers...
const STRANGE: u32 = 5;
/// ...and not sooner than this.
const PATIENCE: Duration = Duration::from_millis(1200);

/// One picture.
#[derive(Debug, Clone, Copy)]
pub enum Glance {
    Nobody,
    Unfit(Hint),
    Clear { live: f32, open: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Word {
    Nobody,
    Looking(Option<Hint>),
    Right,
    /// A clear face of somebody else.
    Wrong,
}

/// How a look without a clear word ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Nobody,
    /// The face was theirs, but it was not seen that it is live.
    NotLive,
    Unsure,
}

struct Shot {
    number: u32,
    time: Duration,
    live: f32,
    /// How near it was to those kept, when that was asked.
    near: Option<f32>,
}

/// One look of a few seconds.
#[derive(Default)]
pub struct Look {
    /// The last faces without a break.
    row: Vec<Shot>,
    /// Pictures so far.
    count: u32,
    asked: u32,
    strange: u32,
    since: Option<Duration>,
    theirs: u32,
    met: bool,
}

impl Look {
    /// The number of the last picture: it goes with a question whose face it is, and comes back
    /// with the answer.
    pub fn number(&self) -> u32 {
        self.count
    }

    pub fn next(&mut self, g: Glance, now: Duration) -> Word {
        self.met |= !matches!(g, Glance::Nobody);
        self.count += 1;
        match g {
            Glance::Nobody => {
                self.row.clear();
                Word::Nobody
            }
            Glance::Unfit(h) => {
                self.row.clear();
                Word::Looking(Some(h))
            }
            // Whose eyes are closed is not asked at all: the person may be asleep.
            Glance::Clear { open, .. } if open < OPEN => {
                self.row.clear();
                Word::Looking(Some(Hint::Eyes))
            }
            Glance::Clear { live, .. } => {
                self.since.get_or_insert(now);
                self.row.retain(|s| now.saturating_sub(s.time) <= ROW);
                self.row.push(Shot { number: self.count, time: now, live, near: None });
                self.word(now)
            }
        }
    }

    /// How near the face of picture `number` was to those kept. An answer about a face that has
    /// left since is worth nothing.
    pub fn answer(&mut self, near: f32, number: u32, now: Duration) -> Word {
        self.asked += 1;
        self.strange += (near < FAR) as u32;
        self.theirs += (near >= NEAR) as u32;
        if let Some(s) = self.row.iter_mut().find(|s| s.number == number) {
            s.near = Some(near);
        }
        self.word(now)
    }

    fn word(&self, now: Duration) -> Word {
        // From the last answers back: all of them near, all faces between them live.
        let told: Vec<(usize, &Shot, f32)> = self.row.iter().enumerate().filter_map(|(i, s)| Some((i, s, s.near?))).collect();
        if let Some(last) = told.len().checked_sub(ASKED).map(|n| &told[n..]) {
            let theirs = last.iter().all(|(_, s, near)| *near >= NEAR && s.live >= LIVE_ITSELF);
            // With five pictures at least, of which one may be newer than the last answer.
            let from = last[0].0.min(self.row.len().saturating_sub(AGREE));
            let row = &self.row[from..];
            let live = row.iter().map(|s| s.live).sum::<f32>() / row.len() as f32;
            if theirs && row.len() >= AGREE && live >= LIVE {
                return Word::Right;
            }
        }
        // Nearly every answer must be about a stranger: a hand before the face of the right
        // person must not use up a try.
        let long = self.since.is_some_and(|s| now.saturating_sub(s) >= PATIENCE);
        if self.asked >= STRANGE && long && self.strange * 10 >= self.asked * 9 {
            return Word::Wrong;
        }
        Word::Looking(None)
    }

    /// The time is over.
    pub fn end(&self) -> End {
        if !self.met {
            End::Nobody
        } else if self.theirs >= ASKED as u32 {
            End::NotLive
        } else {
            End::Unsure
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIVE_ONE: Glance = Glance::Clear { live: 0.99, open: 0.9 };
    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// Every picture is followed by an answer, 200 ms apart.
    fn all(l: &mut Look, g: &[(Glance, f32)]) -> Vec<Word> {
        g.iter()
            .enumerate()
            .map(|(i, (g, near))| match l.next(*g, MS(200 * i as u64)) {
                Word::Looking(None) => l.answer(*near, l.number(), MS(200 * i as u64)),
                w => w,
            })
            .collect()
    }

    #[test]
    fn five_live_pictures_and_two_answers_let_in() {
        let me = (LIVE_ONE, 0.7);
        assert_eq!(all(&mut Look::default(), &[me; 5]).iter().position(|w| *w == Word::Right), Some(4));
        let away = (Glance::Nobody, 0.0);
        assert!(!all(&mut Look::default(), &[me, me, me, me, away, me, me, me, away, me, me, me, me]).contains(&Word::Right), "one after another");
        let photo = (Glance::Clear { live: 0.3, open: 0.9 }, 0.8);
        let stranger = (LIVE_ONE, 0.1);
        let w = all(&mut Look::default(), &[photo, photo, photo, stranger, stranger, stranger, stranger, photo, stranger]);
        assert!(!w.contains(&Word::Right), "a photo and then a live face");
    }

    #[test]
    fn an_answer_about_a_face_that_left_is_worth_nothing() {
        let mut l = Look::default();
        for i in 0..3 {
            l.next(LIVE_ONE, MS(i * 50));
        }
        let before = l.number();
        assert_eq!(l.answer(0.8, before, MS(200)), Word::Looking(None));
        l.next(Glance::Nobody, MS(210));
        for i in 5..10 {
            l.next(LIVE_ONE, MS(i * 50));
        }
        assert_eq!(l.answer(0.8, before, MS(500)), Word::Looking(None));
        assert_eq!(l.answer(0.8, l.number(), MS(510)), Word::Looking(None));
        assert_eq!(l.answer(0.8, l.number(), MS(520)), Word::Looking(None), "twice about one picture");
        l.next(LIVE_ONE, MS(530));
        assert_eq!(l.answer(0.8, l.number(), MS(540)), Word::Right);
    }

    #[test]
    fn closed_eyes_and_a_photo_do_not_let_in() {
        let asleep = (Glance::Clear { live: 0.99, open: 0.1 }, 0.8);
        let mut l = Look::default();
        assert!(all(&mut l, &[asleep; 20]).iter().all(|w| *w == Word::Looking(Some(Hint::Eyes))));
        assert_eq!(l.end(), End::Unsure);
        let photo = (Glance::Clear { live: 0.4, open: 0.9 }, 0.8);
        let mut l = Look::default();
        assert!(all(&mut l, &[photo; 20]).iter().all(|w| *w == Word::Looking(None)));
        assert_eq!(l.end(), End::NotLive);
    }

    #[test]
    fn only_a_clear_stranger_uses_up_a_try() {
        let stranger = (LIVE_ONE, 0.1);
        let w = all(&mut Look::default(), &[stranger; 9]);
        assert_eq!(w.iter().position(|w| *w == Word::Wrong), Some(6), "not at once");
        let mut l = Look::default();
        assert!(all(&mut l, &[(Glance::Nobody, 0.0); 30]).iter().all(|w| *w == Word::Nobody));
        assert_eq!(l.end(), End::Nobody);
        assert!(!all(&mut Look::default(), &[(Glance::Unfit(Hint::Dark), 0.0); 30]).contains(&Word::Wrong));
        // The right person half hidden by a hand.
        let hidden: Vec<_> = (0..30).map(|i| if i % 4 == 0 { (LIVE_ONE, 0.45) } else { stranger }).collect();
        assert!(!all(&mut Look::default(), &hidden).contains(&Word::Wrong));
    }

    #[test]
    fn nearly_is_not_enough() {
        let mut l = Look::default();
        assert!(!all(&mut l, &[(LIVE_ONE, NEAR - 0.01); 30]).contains(&Word::Right));
        assert_eq!(l.end(), End::Unsure);
        assert!(!all(&mut Look::default(), &[(LIVE_ONE, 0.9), (LIVE_ONE, 0.5)].repeat(9)).contains(&Word::Right));
    }
}
