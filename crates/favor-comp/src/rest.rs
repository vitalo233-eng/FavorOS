//! The way between the interface and the clock on a resting screen: the interface goes into black,
//! the clock moves from its place on the lock screen to its own, the light goes along. It can turn
//! round at any moment and goes on from where it is.

use std::time::{Duration, Instant};

pub const DARKENS: Duration = Duration::from_millis(340);
pub const LIGHTS_UP: Duration = Duration::from_millis(280);
/// A new light (the sensor): slow enough not to be noticed.
pub const FOLLOWS: Duration = Duration::from_millis(1200);
const SHORTEST: f32 = 0.4;
/// The clock is drawn before anything moves, but not waited for longer than this.
const FIRST_FRAME: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Look {
    /// Black over the interface.
    pub veil: f32,
    /// How much is seen of the clock; less than 1 at rest where the screen has no light to lower.
    pub clock: f32,
    /// 0 the place on the lock screen, 1 its own.
    pub settled: f32,
    /// The backlight as the kernel counts it.
    pub light: f32,
}

#[derive(Debug, Clone, Copy)]
struct Going {
    from: Look,
    to: Look,
    asked: Instant,
    began: Option<Instant>,
    length: Duration,
}

#[derive(Debug, Default)]
pub struct Rest {
    at: Look,
    going: Option<Going>,
    /// The way is over: nothing but the clock is drawn.
    pub alone: bool,
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Going {
    fn part(&self) -> f32 {
        let begins = self.began.unwrap_or(self.asked + FIRST_FRAME);
        (Instant::now().saturating_duration_since(begins).as_secs_f32() / self.length.as_secs_f32().max(0.001)).min(1.0)
    }

    fn look(&self, t: f32) -> Look {
        let mix = |a: f32, b: f32, k: f32| a + (b - a) * k;
        // The clock comes a little after the dark and leaves a little before the light.
        let clock = if self.to.clock > self.from.clock { smooth((t - 0.12) / 0.8) } else { smooth(t / 0.7) };
        Look {
            veil: mix(self.from.veil, self.to.veil, smooth(t / 0.9)),
            clock: mix(self.from.clock, self.to.clock, clock),
            settled: mix(self.from.settled, self.to.settled, 1.0 - (1.0 - t).powi(3)),
            light: mix(self.from.light, self.to.light, smooth(t)),
        }
    }
}

impl Rest {
    pub fn look(&self) -> Look {
        self.going.map_or(self.at, |g| g.look(g.part()))
    }

    /// Where it is going, or stands.
    pub fn target(&self) -> Look {
        self.going.map_or(self.at, |g| g.to)
    }

    pub fn is_going(&self) -> bool {
        self.going.is_some()
    }

    /// Something other than the light changes.
    pub fn moves_picture(&self) -> bool {
        self.going.is_some_and(|g| Look { light: 0.0, ..g.from } != Look { light: 0.0, ..g.to })
    }

    pub fn is_over(&self) -> bool {
        self.going.is_none_or(|g| g.part() >= 1.0)
    }

    /// The screen has already got darker by itself.
    pub fn goes_on_from(&mut self, veil: f32, light: f32) {
        let at = self.look();
        self.stand(Look { veil: at.veil.max(veil), light, ..at });
    }

    pub fn stand(&mut self, look: Look) {
        (self.at, self.going) = (look, None);
    }

    /// Off to `to` from the look of this moment; a part of the way takes a part of the time.
    pub fn go(&mut self, to: Look, length: Duration) {
        let from = self.look();
        let far = (to.settled - from.settled).abs().max((to.veil - from.veil).abs());
        let share = if far > 0.0 { far.clamp(SHORTEST, 1.0) } else { 1.0 };
        self.going = Some(Going { from, to, asked: Instant::now(), began: None, length: length.mul_f32(share) });
    }

    /// The clock is drawn, the movement begins.
    pub fn begin(&mut self) {
        if let Some(g) = self.going.as_mut() {
            g.began.get_or_insert_with(Instant::now);
        }
    }

    pub fn arrive(&mut self) {
        self.at = self.target();
        self.going = None;
    }
}

/// How bright the resting clock is, as a share of what the screen can do: its own setting, not a
/// part of the brightness before. `lux`: the light around, if it is to be followed.
pub fn brightness(percent: u32, lux: Option<f32>) -> f32 {
    let own = (percent.clamp(1, 100) as f32 / 100.0).powf(2.2);
    (own * lux.map_or(1.0, surroundings)).clamp(0.0, 1.0)
}

/// In the dark a third is enough, outside it takes three times as much.
fn surroundings(lux: f32) -> f32 {
    let at = (lux.clamp(0.0, 100_000.0) + 1.0).ln();
    let (dark, room, day) = (2.0f32.ln(), 61.0f32.ln(), 3000.0f32.ln());
    if at <= room {
        0.33 + 0.67 * ((at - dark) / (room - dark)).clamp(0.0, 1.0)
    } else {
        1.0 + 2.0 * ((at - room) / (day - room)).clamp(0.0, 1.0)
    }
}

/// The slowest mode with the size of `now`, if it is slower: `(width, height, millihertz)`.
pub fn slowest(now: (u16, u16, u32), modes: &[(u16, u16, u32)]) -> Option<usize> {
    modes
        .iter()
        .enumerate()
        .filter(|(_, m)| (m.0, m.1) == (now.0, now.1) && m.2 >= 1000 && m.2 + 1000 < now.2)
        .min_by_key(|(_, m)| m.2)
        .map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESTS: Look = Look { veil: 1.0, clock: 1.0, settled: 1.0, light: 50.0 };
    const LIT: Look = Look { veil: 0.0, clock: 0.0, settled: 0.0, light: 1000.0 };

    fn close(a: Look, b: Look) -> bool {
        (a.veil - b.veil).abs() < 0.05 && (a.clock - b.clock).abs() < 0.05 && (a.settled - b.settled).abs() < 0.05 && (a.light - b.light).abs() < 40.0
    }

    #[test]
    fn there_without_a_jump_or_a_flash() {
        let g = Going { from: LIT, to: RESTS, asked: Instant::now(), began: None, length: DARKENS };
        assert!(close(g.look(0.0), LIT) && close(g.look(1.0), RESTS));
        for i in 0..100 {
            let (a, b) = (g.look(i as f32 / 100.0), g.look((i + 1) as f32 / 100.0));
            assert!(b.veil >= a.veil && b.light <= a.light && b.settled >= a.settled && b.clock >= a.clock);
        }
    }

    #[test]
    fn turned_round_it_goes_on_from_where_it_is() {
        let mut r = Rest::default();
        r.stand(LIT);
        r.go(RESTS, Duration::from_millis(200));
        r.begin();
        std::thread::sleep(Duration::from_millis(60));
        let before = r.look();
        r.go(LIT, Duration::from_millis(200));
        assert!(close(before, r.look()), "{before:?} {:?}", r.look());
        assert!(!r.is_over());
        r.begin();
        std::thread::sleep(Duration::from_millis(220));
        assert!(r.is_over());
        r.arrive();
        assert_eq!(r.look(), LIT);
    }

    #[test]
    fn a_new_light_draws_nothing() {
        let mut r = Rest::default();
        r.stand(RESTS);
        r.go(Look { light: 80.0, ..RESTS }, FOLLOWS);
        assert!(r.is_going() && !r.moves_picture());
        r.go(LIT, LIGHTS_UP);
        assert!(r.moves_picture());
    }

    #[test]
    fn brightness_of_its_own() {
        assert!(brightness(5, None) < 0.01 && brightness(100, None) == 1.0);
        assert!((brightness(40, Some(60.0)) - brightness(40, None)).abs() < 0.01);
        assert!(brightness(40, Some(0.0)) < brightness(40, None) * 0.4);
        assert!(brightness(40, Some(20_000.0)) > brightness(40, None) * 2.5);
        assert_eq!(brightness(100, Some(20_000.0)), 1.0);
    }

    #[test]
    fn the_slowest_mode_of_the_same_size() {
        let modes = [(2560, 1440, 144_000), (2560, 1440, 59_951), (1920, 1080, 50_000), (2560, 1440, 0)];
        assert_eq!(slowest((2560, 1440, 144_000), &modes), Some(1));
        assert_eq!(slowest((2560, 1440, 60_000), &modes), None);
        assert_eq!(slowest((3840, 2160, 60_000), &modes), None);
    }
}
