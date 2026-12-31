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
/// How far the eyes must be open. Measured in `tasks/88-face.md`.
pub const OPEN: f32 = 0.16;
/// Eyes that stay closed this long are spoken about: a blink is over sooner, and so is a mistake.
pub const BLINK: Duration = Duration::from_millis(700);
/// How far a head may be turned away and still look at the screen.
pub const TURN: f32 = 0.35;

/// So many pictures in a row must show a live face with open eyes...
const AGREE: usize = 5;
/// ...over at least so long: a quick device sees many pictures that are nearly the same...
const SPAN: Duration = Duration::from_millis(400);
/// ...and in so many of them it must be asked whose it is. That takes the longest.
const ASKED: usize = 2;
/// The very faces that were asked about must be live themselves: a photo of the person followed by
/// a live stranger is nobody.
const LIVE_ITSELF: f32 = 0.9;
/// Who is not sure at once is looked at longer: over so long...
const LONG: Duration = Duration::from_millis(1800);
/// ...with so many pictures...
const MANY: usize = 8;
/// ...the odds of a live face, all pictures together, must be e to this power.
const ODDS: f32 = 2.6;
/// The same for a camera whose pictures of living people the models doubt: pictures on paper and on
/// screens stay out, more of those that are cut out get in. The numbers are in `tasks/88-face.md`.
const SOFT: f32 = 1.8;
/// Bad pictures or closed eyes for so long: all over again.
const BREAK: Duration = Duration::from_millis(100);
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
    /// Since when the eyes are closed.
    closed: Option<Duration>,
    /// Since when the pictures are no good.
    unfit: Option<Duration>,
    /// See [`SOFT`].
    soft: bool,
}

impl Look {
    /// `doubted`: living people are often taken for pictures on this camera.
    pub fn new(doubted: bool) -> Self {
        Self { soft: doubted, ..Self::default() }
    }

    /// The number of the last picture: it goes with a question whose face it is, and comes back
    /// with the answer.
    pub fn number(&self) -> u32 {
        self.count
    }

    pub fn next(&mut self, g: Glance, now: Duration) -> Word {
        self.met |= !matches!(g, Glance::Nobody);
        self.count += 1;
        let closed = if matches!(g, Glance::Clear { open, .. } if open < OPEN) { self.closed.or(Some(now)) } else { None };
        self.closed = closed;
        self.unfit = if matches!(g, Glance::Unfit(_)) { self.unfit.or(Some(now)) } else { None };
        let over = |since: Option<Duration>| since.is_some_and(|s| now.saturating_sub(s) >= BREAK);
        match g {
            Glance::Nobody => {
                self.row.clear();
                Word::Nobody
            }
            // A blurred picture between good ones does not count, a few in a row begin all over.
            Glance::Unfit(h) => {
                if over(self.unfit) {
                    self.row.clear();
                }
                Word::Looking(Some(h))
            }
            // Whose eyes are closed is not asked at all: the person may be asleep. One such picture
            // is a blink or a mistake: it does not count, a few in a row begin all over again.
            Glance::Clear { open, .. } if open < OPEN => {
                if over(self.closed) {
                    self.row.clear();
                }
                Word::Looking(closed.filter(|c| now.saturating_sub(*c) >= BLINK).map(|_| Hint::Eyes))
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
            let span = self.row.iter().rposition(|s| now.saturating_sub(s.time) >= SPAN);
            let from = last[0].0.min(self.row.len().saturating_sub(AGREE)).min(span.unwrap_or(0));
            let row = &self.row[from..];
            let live = row.iter().map(|s| s.live).sum::<f32>() / row.len() as f32;
            if theirs && span.is_some() && row.len() >= AGREE && live >= LIVE {
                return Word::Right;
            }
            let whole = self.row.len() >= MANY && now.saturating_sub(self.row[0].time) >= LONG;
            let odds = self.row.iter().map(|s| (s.live / (1.0 - s.live).max(1e-3)).max(1e-3).ln()).sum::<f32>() / self.row.len() as f32;
            // Whoever was seen in this time, it was always the same face.
            if whole && odds >= if self.soft { SOFT } else { ODDS } && told.iter().all(|t| t.2 >= NEAR) {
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

    const LIVE_ONE: Glance = Glance::Clear { live: 0.99, open: 0.3 };
    const MS: fn(u64) -> Duration = Duration::from_millis;

    /// Every picture with open eyes is followed by an answer, 200 ms apart.
    fn all(l: &mut Look, g: &[(Glance, f32)]) -> Vec<Word> {
        g.iter()
            .enumerate()
            .map(|(i, (g, near))| match l.next(*g, MS(200 * i as u64)) {
                Word::Looking(None) if matches!(g, Glance::Clear { open, .. } if *open >= OPEN) => l.answer(*near, l.number(), MS(200 * i as u64)),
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
        let photo = (Glance::Clear { live: 0.3, open: 0.3 }, 0.8);
        let stranger = (LIVE_ONE, 0.1);
        let w = all(&mut Look::default(), &[photo, photo, photo, stranger, stranger, stranger, stranger, photo, stranger]);
        assert!(!w.contains(&Word::Right), "a photo and then a live face");
    }

    #[test]
    fn a_doubtful_live_face_is_looked_at_longer() {
        let me = |live| (Glance::Clear { live, open: 0.3 }, 0.7);
        let w = all(&mut Look::default(), &[me(0.95); 13]);
        assert_eq!(w.iter().position(|w| *w == Word::Right), Some(9), "after 1.8 s");
        assert!(!all(&mut Look::default(), &[me(0.88); 30]).contains(&Word::Right));
        assert!(all(&mut Look::new(true), &[me(0.88); 30]).contains(&Word::Right), "a camera that is doubted");
        assert!(!all(&mut Look::new(true), &[me(0.8); 30]).contains(&Word::Right));
        assert!(!all(&mut Look::default(), &[me(0.99), me(0.2), me(0.99), me(0.3)].repeat(8)).contains(&Word::Right));
        let other = (Glance::Clear { live: 0.95, open: 0.3 }, 0.3);
        assert!(!all(&mut Look::default(), &[me(0.95), me(0.95), other, me(0.95), me(0.95)].repeat(5)).contains(&Word::Right), "two people by turns");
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
        assert_eq!(l.answer(0.8, l.number(), MS(540)), Word::Looking(None), "too short a look");
        assert_eq!(l.next(LIVE_ONE, MS(650)), Word::Right);
    }

    #[test]
    fn a_quick_camera_does_not_shorten_the_look() {
        // 30 pictures a second, every fourth answered.
        let first = |bad: std::ops::Range<u64>, g: Glance| {
            let mut l = Look::default();
            (0..60u64).find(|i| {
                let now = MS(i * 33);
                let w = l.next(if bad.contains(i) { g } else { LIVE_ONE }, now);
                w == Word::Right || i % 4 == 0 && !bad.contains(i) && l.answer(0.8, l.number(), now) == Word::Right
            })
        };
        let shut = Glance::Clear { live: 0.99, open: 0.05 };
        assert_eq!(first(0..0, shut), Some(13), "0.4 s");
        assert_eq!(first(5..7, shut), Some(13), "a mistake or two are forgiven");
        assert_eq!(first(5..10, shut), Some(23), "closed eyes begin it again");
        assert_eq!(first(5..10, Glance::Unfit(Hint::Unclear)), Some(23));
    }

    #[test]
    fn closed_eyes_and_a_photo_do_not_let_in() {
        let asleep = (Glance::Clear { live: 0.99, open: 0.05 }, 0.8);
        let mut l = Look::default();
        let w = all(&mut l, &[asleep; 20]);
        assert!(w[4..].iter().all(|w| *w == Word::Looking(Some(Hint::Eyes))));
        assert!(w[..4].iter().all(|w| *w == Word::Looking(None)), "not at the first picture");
        assert_eq!(l.end(), End::Unsure);
        let photo = (Glance::Clear { live: 0.4, open: 0.3 }, 0.8);
        let mut l = Look::default();
        assert!(all(&mut l, &[photo; 20]).iter().all(|w| *w == Word::Looking(None)));
        assert_eq!(l.end(), End::NotLive);
    }

    #[test]
    fn a_blink_is_forgiven_and_sleep_is_not() {
        let (me, shut) = ((LIVE_ONE, 0.7), (Glance::Clear { live: 0.99, open: 0.1 }, 0.7));
        let w = all(&mut Look::default(), &[me, me, shut, me, me, me]);
        assert_eq!(w.iter().position(|w| *w == Word::Right), Some(5), "five open ones, the blink does not count");
        assert!(!w.contains(&Word::Looking(Some(Hint::Eyes))));
        // A sleeper taken for awake now and then.
        let w = all(&mut Look::default(), &[me, me, shut, shut, me, me, shut, shut, me, me, me, shut, shut, me]);
        assert!(!w.contains(&Word::Right));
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
