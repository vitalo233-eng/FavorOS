//! Choosing the second program of a pair in the row of recent windows: the first one waits at the
//! edge of the screen, the row goes on, a line says what to do.
//!
//! Ported from the Android Open Source Project (Apache License 2.0), Launcher3
//! `RecentsView.createInitialSplitSelectAnimation`, `PortraitPagedViewHandler`,
//! `PhoneOverviewToSplitTimings`, `TabletOverviewToSplitTimings`.

use std::time::Instant;

use crate::overview::Rect;

/// `split_placeholder_size`, `split_placeholder_inset`.
const SIZE: f32 = 72.0;
const INSET: f32 = 16.0;

/// Where the first program waits. The most of it lies beyond the edge, so that only the inner
/// corners are seen round.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub rect: Rect,
    pub first: bool,
    pub upright: bool,
    /// How much of the screen it takes.
    pub seen: f32,
}

pub fn place((w, h): (f32, f32), bar: f32) -> Place {
    let phone = w.min(h) < 600.0;
    if h > w {
        let seen = SIZE + (bar - INSET).max(0.0);
        let tall = h / 2.0 * (w - 2.0 * INSET) / w;
        return Place { rect: Rect::new(INSET, seen - tall, w - 2.0 * INSET, tall), first: true, upright: true, seen };
    }
    let wide = w / 2.0 * (h - 2.0 * INSET) / h;
    // On a large screen it goes to the right, where the hand is.
    let x = if phone { SIZE - wide } else { w - SIZE };
    Place { rect: Rect::new(x, INSET, wide, h - 2.0 * INSET), first: phone, upright: false, seen: SIZE }
}

/// `EMPHASIZED` of Android: slow, then quick, then very slow.
fn emphasized(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let bez = |t: f32, a: f32, b: f32, c: f32, d: f32| {
        let u = 1.0 - t;
        a * u * u * u + 3.0 * b * t * u * u + 3.0 * c * t * t * u + d * t * t * t
    };
    // M 0,0 C 0.05,0 0.133333,0.06 0.166666,0.4 C 0.208333,0.82 0.25,1 1,1
    let (px, py) = if x < 0.166_666 {
        ([0.0, 0.05, 0.133_333, 0.166_666], [0.0, 0.0, 0.06, 0.4])
    } else {
        ([0.166_666, 0.208_333, 0.25, 1.0], [0.4, 0.82, 1.0, 1.0])
    };
    let (mut low, mut high) = (0.0f32, 1.0f32);
    for _ in 0..18 {
        let t = (low + high) / 2.0;
        if bez(t, px[0], px[1], px[2], px[3]) < x { low = t } else { high = t }
    }
    let t = (low + high) / 2.0;
    bez(t, py[0], py[1], py[2], py[3])
}

fn part(ms: f32, from: f32, to: f32) -> f32 {
    ((ms - from) / (to - from)).clamp(0.0, 1.0)
}

pub fn between(a: Rect, b: Rect, k: f32) -> Rect {
    let l = |a: f32, b: f32| a + (b - a) * k;
    Rect::new(l(a.x, b.x), l(a.y, b.y), l(a.w, b.w), l(a.h, b.h))
}

/// How it looks on its way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub rect: Rect,
    /// Of the picture of the window; the cover comes as it goes.
    pub picture: f32,
    pub icon: f32,
    pub words: f32,
    pub unfold: f32,
    pub done: bool,
}

#[derive(Debug, Clone)]
pub struct Staged {
    pub id: u64,
    /// Its place in the row, for when it comes back.
    pub index: usize,
    pub from: Rect,
    pub since: Instant,
    /// The second one is chosen: where the first one goes while the overview closes.
    pub to: Option<Rect>,
}

impl Staged {
    /// `closing`: `1.0` in the overview, `0.0` when it is gone.
    pub fn look(&self, place: Place, ms: f32, closing: f32) -> Look {
        let k = if place.upright {
            emphasized(ms / 333.0)
        } else {
            let left = 1.0 - (ms / 417.0).clamp(0.0, 1.0);
            1.0 - left * left
        };
        let icon = if place.upright { part(ms, 83.0, 167.0) } else { part(ms, 167.0, 250.0) };
        let mut look = Look {
            rect: between(self.from, place.rect, k),
            picture: 1.0 - part(ms, 0.0, 133.0),
            icon,
            words: part(ms, 167.0, 250.0),
            unfold: 0.1 + 0.9 * (1.0 - (1.0 - part(ms, 167.0, 500.0)).powi(4)),
            done: ms >= 500.0,
        };
        let away = 1.0 - closing.clamp(0.0, 1.0);
        if away > 0.0 {
            if let Some(to) = self.to {
                look.rect = between(look.rect, to, away);
            }
            // The program itself comes back from under the cover.
            look.picture = look.picture.max(away);
            look.icon *= 1.0 - away;
            look.words *= (1.0 - away * 5.0).max(0.0);
        }
        look
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_waits_above_on_a_phone_and_at_the_right_on_a_tablet() {
        let p = place((411.0, 915.0), 34.0);
        assert!(p.first && p.upright && p.seen == 90.0);
        assert!((p.rect.y + p.rect.h - 90.0).abs() < 0.01 && p.rect.x == 16.0 && p.rect.y < 0.0);
        let p = place((1280.0, 800.0), 34.0);
        assert!(!p.first && !p.upright && p.rect.x == 1208.0 && p.rect.x + p.rect.w > 1280.0);
        let p = place((915.0, 411.0), 34.0);
        assert!(p.first && (p.rect.x + p.rect.w - 72.0).abs() < 0.01);
    }

    #[test]
    fn the_card_goes_to_the_edge_and_from_there_to_its_half() {
        let from = Rect::new(80.0, 200.0, 250.0, 500.0);
        let half = Rect::new(0.0, 34.0, 411.0, 400.0);
        let mut s = Staged { id: 1, index: 0, from, since: Instant::now(), to: None };
        let p = place((411.0, 915.0), 34.0);
        let l = s.look(p, 0.0, 1.0);
        assert!((l.rect.y - 200.0).abs() < 0.5 && l.picture == 1.0 && l.words == 0.0);
        let l = s.look(p, 600.0, 1.0);
        assert!((l.rect.y - p.rect.y).abs() < 0.5 && l.picture == 0.0 && l.icon == 1.0 && l.words == 1.0 && l.done);
        s.to = Some(half);
        let l = s.look(p, 600.0, 0.0);
        assert!((l.rect.h - 400.0).abs() < 0.5 && l.picture == 1.0 && l.icon == 0.0);
        assert!(emphasized(0.0) < 0.01 && emphasized(1.0) > 0.99 && (emphasized(0.1667) - 0.4).abs() < 0.02);
    }
}
