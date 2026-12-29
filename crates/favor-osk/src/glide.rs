//! A word drawn in one stroke over the letters.
//!
//! When a finger begins to glide is decided as in LatinIME (`GestureStrokeRecognitionPoints.java`,
//! `TypingTimeRecorder.java`), Copyright (C) 2013 The Android Open Source Project, Apache License
//! 2.0. How Android finds the word is not published; here every word of the list is a line from
//! letter to letter, and the one that lies nearest to the stroke wins, common words before rare ones.

use std::time::{Duration, Instant};

use crate::words::{base, lower, may_be_left_out, Found, Keys, Words};

/// Of a width of a key per second: faster than this the finger is on its way.
const FAST: f32 = 1.5;
const APART: f32 = 1.0 / 6.0;
/// After quick typing a glide has to prove itself: this much way and time at first, and less later.
const FROM: (f32, f32) = (6.0, 0.3);
const TO: (f32, f32) = (0.5, 0.02);
const DECAY: f32 = 0.45;
const QUICK: f32 = 0.5;

/// Way between two points that are looked at, in widths of a key.
const STEP: f32 = 0.3;
/// Off the line from letter to letter; past a letter; longer or shorter than the line; rare.
const OFF: f32 = 2.4;
const MISS: f32 = 1.5;
const LENGTH: f32 = 0.5;
const RARE: f32 = 9.0;
/// Further than this from a key it was not meant.
const REACH: f32 = 1.4;
const TOKENS: usize = 1500;
const RESULTS: usize = 8;

/// The way of one finger, in the window; seconds since it went down.
#[derive(Default)]
pub struct Stroke {
    pub points: Vec<(f32, f32, f32)>,
    width: f32,
    fast: Option<(f32, f32, f32)>,
    after_typing: bool,
}

impl Stroke {
    /// `since`: seconds since the last letter was tapped.
    pub fn begin(x: f32, y: f32, width: f32, since: f32) -> Self {
        Self { points: vec![(x, y, 0.0)], width: width.max(1.0), fast: None, after_typing: since < QUICK }
    }

    /// True from the moment on when this is a glide.
    pub fn moved(&mut self, x: f32, y: f32, t: f32) -> bool {
        let Some(&(lx, ly, lt)) = self.points.last() else { return false };
        let (way, time) = ((x - lx).hypot(y - ly), t - lt);
        if time > 0.0 && self.fast.is_none() && way > FAST * self.width * time {
            self.fast = Some((x, y, t));
        }
        if way > APART * self.width {
            self.points.push((x, y, t));
        }
        let (Some((fx, fy, ft)), Some(&(x, y, t))) = (self.fast, self.points.last()) else { return false };
        let since = t - ft;
        let k = if self.after_typing { (since / DECAY).clamp(0.0, 1.0) } else { 1.0 };
        let from = |a: f32, b: f32| a + (b - a) * k;
        since >= from(FROM.1, TO.1) && (x - fx).hypot(y - fy) >= from(FROM.0, TO.0) * self.width
    }

    /// The last point counts, however near.
    pub fn end(&mut self, x: f32, y: f32, t: f32) {
        if self.points.last().is_some_and(|p| (p.0, p.1) != (x, y)) {
            self.points.push((x, y, t));
        }
    }
}

/// The line behind the finger: ten wide and thinner with age, after a moment it fades
/// (`GestureTrailDrawingPoints.java` with the numbers of `config-common.xml`).
#[derive(Default)]
pub struct Trail {
    points: Vec<(f32, f32, Instant)>,
}

const WIDE: f32 = 10.0;
const THIN: f32 = 2.5;
const FADE_AFTER: f32 = 0.1;
const FADE: f32 = 0.8;

impl Trail {
    pub fn begin(&mut self, points: &[(f32, f32, f32)], since: Instant) {
        self.points = points.iter().map(|p| (p.0, p.1, since + Duration::from_secs_f32(p.2))).collect();
    }

    pub fn push(&mut self, x: f32, y: f32) {
        self.points.push((x, y, Instant::now()));
    }

    pub fn last(&self) -> Option<(f32, f32)> {
        self.points.last().map(|p| (p.0, p.1))
    }

    /// Where it is in the window (x, y, width, height), and how it looks.
    pub fn picture(&mut self, scale: f32, color: slint::Color, window: (f32, f32)) -> Option<(f32, f32, f32, f32, slint::Image)> {
        let now = Instant::now();
        let age = |t: Instant| now.saturating_duration_since(t).as_secs_f32();
        let old = self.points.iter().take_while(|p| age(p.2) >= FADE_AFTER + FADE).count();
        self.points.drain(..old);
        if self.points.len() < 2 {
            return None;
        }
        let edge = |f: fn(f32, f32) -> f32, start: f32, i: usize| self.points.iter().map(|p| if i == 0 { p.0 } else { p.1 }).fold(start, f);
        let (left, top) = ((edge(f32::min, f32::MAX, 0) - WIDE).floor().max(0.0), (edge(f32::min, f32::MAX, 1) - WIDE).floor().max(0.0));
        let (right, bottom) = ((edge(f32::max, 0.0, 0) + WIDE).ceil().min(window.0), (edge(f32::max, 0.0, 1) + WIDE).ceil().min(window.1));
        if right <= left || bottom <= top {
            return None;
        }
        let (w, h) = (((right - left) * scale).round() as usize, ((bottom - top) * scale).round() as usize);
        // What covers a point most counts: where pieces meet nothing shines through twice.
        let mut cover = vec![0u8; w * h];
        for s in self.points.windows(2) {
            let place = |p: &(f32, f32, Instant)| {
                let k = (age(p.2) / (FADE_AFTER + FADE)).min(1.0);
                ((p.0 - left) * scale, (p.1 - top) * scale, (WIDE - (WIDE - THIN) * k) / 2.0 * scale)
            };
            let (a, b) = (place(&s[0]), place(&s[1]));
            let alpha = 1.0 - ((age(s[1].2) - FADE_AFTER) / FADE).clamp(0.0, 1.0);
            let r = a.2.max(b.2) + 1.0;
            let span = |a: f32, b: f32, end: usize| ((a.min(b) - r).max(0.0) as usize, ((a.max(b) + r).max(0.0) as usize + 1).min(end));
            let ((x0, x1), (y0, y1)) = (span(a.0, b.0, w), span(a.1, b.1, h));
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let long = (dx * dx + dy * dy).max(1e-6);
            for y in y0..y1 {
                for x in x0..x1 {
                    let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
                    let k = ((px * dx + py * dy) / long).clamp(0.0, 1.0);
                    let off = (px - dx * k).hypot(py - dy * k);
                    let c = (a.2 + (b.2 - a.2) * k - off + 0.5).clamp(0.0, 1.0) * alpha;
                    let to = &mut cover[y * w + x];
                    *to = (*to).max((c * 255.0) as u8);
                }
            }
        }
        let mut pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w as u32, h as u32);
        for (p, c) in pixels.make_mut_slice().iter_mut().zip(&cover) {
            let of = |v: u8| (u16::from(v) * u16::from(*c) / 255) as u8;
            *p = slint::Rgba8Pixel { r: of(color.red()), g: of(color.green()), b: of(color.blue()), a: *c };
        }
        Some((left, top, right - left, bottom - top, slint::Image::from_rgba8_premultiplied(pixels)))
    }
}

/// On the way to the letter `leaf` from the one before it.
#[derive(Clone, Copy)]
struct Token {
    leaf: u32,
    from: u16,
    to: u16,
    /// Its place in the list of ways, to read the word back.
    way: u32,
    cost: f32,
}

struct Board {
    places: Vec<(f32, f32)>,
    keys: std::collections::HashMap<char, u16>,
}

impl Board {
    fn new(keys: &Keys) -> Self {
        let (w, tall) = (keys.width.max(1.0), keys.tall());
        Self {
            places: keys.keys.iter().map(|k| (k.1 / w, k.2 * tall / w)).collect(),
            keys: keys.keys.iter().enumerate().map(|(i, k)| (k.0, i as u16)).collect(),
        }
    }

    fn key(&self, c: char) -> Option<u16> {
        self.keys.get(&lower(c)).or_else(|| self.keys.get(&base(c))).copied()
    }
}

/// Points at even distances, in widths of a key.
fn even(points: &[(f32, f32, f32)], keys: &Keys) -> Vec<(f32, f32)> {
    let (w, tall) = (keys.width.max(1.0), keys.tall());
    let p: Vec<(f32, f32)> = points.iter().map(|p| (p.0 / w, p.1 * tall / w)).collect();
    let Some(&first) = p.first() else { return p };
    let mut out = vec![first];
    let mut left = STEP;
    for s in p.windows(2) {
        let (a, b) = (s[0], s[1]);
        let long = (b.0 - a.0).hypot(b.1 - a.1);
        let mut at = left;
        while at < long {
            out.push((a.0 + (b.0 - a.0) * at / long, a.1 + (b.1 - a.1) * at / long));
            at += STEP;
        }
        left = at - long;
    }
    let last = p[p.len() - 1];
    if out.last() != Some(&last) {
        out.push(last);
    }
    out
}

fn off_line(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let long = dx * dx + dy * dy;
    let k = if long > 0.0 { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / long).clamp(0.0, 1.0) } else { 0.0 };
    let (x, y) = (p.0 - a.0 - dx * k, p.1 - a.1 - dy * k);
    (x * x + y * y).min(4.0)
}

/// Words the stroke may stand for, best first; 0 is a perfect score, less is worse.
pub fn find(words: &Words, points: &[(f32, f32, f32)], keys: &Keys) -> Vec<Found> {
    let line = even(points, keys);
    if line.len() < 2 || keys.keys.is_empty() {
        return Vec::new();
    }
    let long: f32 = line.windows(2).map(|s| (s[1].0 - s[0].0).hypot(s[1].1 - s[0].1)).sum();
    let board = Board::new(keys);
    let n = board.places.len();
    // The way back: letter and the entry before it.
    let mut ways: Vec<(char, u32)> = Vec::new();
    // Where the token of a leaf is in `now`, and the step it was put there.
    let mut place: Vec<(u32, u32)> = vec![(u32::MAX, 0); words.tree.len()];
    let mut now: Vec<Token> = Vec::new();
    let mut ends: Vec<(u32, f32, bool, i16)> = Vec::new();
    let mut off = vec![f32::NAN; n * n];

    // Letters that have no key stand in no one's way.
    fn enter(words: &Words, board: &Board, leaf: u32, from: Option<u16>, way: u32, cost: f32, ways: &mut Vec<(char, u32)>, out: &mut Vec<Token>) {
        for c in words.children(leaf) {
            let ch = words.tree[c as usize].ch;
            if may_be_left_out(ch) {
                ways.push((ch, way));
                let way = ways.len() as u32 - 1;
                enter(words, board, c, from, way, cost, ways, out);
            } else if let Some(to) = board.key(ch) {
                out.push(Token { leaf: c, from: from.unwrap_or(to), to, way, cost });
            }
        }
    }

    let mut fresh = Vec::new();
    enter(words, &board, 0, None, u32::MAX, 0.0, &mut ways, &mut fresh);
    let last = line.len() - 1;
    for (step, &p) in line.iter().enumerate() {
        let far: Vec<f32> = board.places.iter().map(|k| (p.0 - k.0).powi(2) + (p.1 - k.1).powi(2)).collect();
        off.fill(f32::NAN);
        let mark = step as u32;
        for (i, t) in now.iter_mut().enumerate() {
            let at = usize::from(t.from) * n + usize::from(t.to);
            if off[at].is_nan() {
                off[at] = off_line(p, board.places[usize::from(t.from)], board.places[usize::from(t.to)]) * OFF * STEP;
            }
            t.cost += off[at];
            place[t.leaf as usize] = (mark, i as u32);
        }
        if step == 0 {
            now = std::mem::take(&mut fresh);
            for (i, t) in now.iter().enumerate() {
                place[t.leaf as usize] = (mark, i as u32);
            }
        }
        let mut i = 0;
        while i < now.len() {
            let t = now[i];
            i += 1;
            let miss = far[usize::from(t.to)];
            if miss > REACH * REACH {
                continue;
            }
            let cost = t.cost + miss * MISS;
            let leaf = &words.tree[t.leaf as usize];
            if step == last && leaf.freq >= 0 {
                ways.push((leaf.ch, t.way));
                ends.push((ways.len() as u32 - 1, cost, leaf.rude, leaf.freq));
            }
            if leaf.count == 0 {
                continue;
            }
            let mut way = None;
            fresh.clear();
            enter(words, &board, t.leaf, Some(t.to), u32::MAX - 1, cost, &mut ways, &mut fresh);
            for mut f in fresh.drain(..) {
                let (at, index) = place[f.leaf as usize];
                let old = (at == mark).then_some(index as usize);
                if old.is_some_and(|o| now[o].cost <= f.cost) {
                    continue;
                }
                let own = *way.get_or_insert_with(|| {
                    ways.push((leaf.ch, t.way));
                    ways.len() as u32 - 1
                });
                if f.way == u32::MAX - 1 {
                    f.way = own;
                } else {
                    // An apostrophe between them: its way back leads here.
                    let mut w = f.way;
                    while ways[w as usize].1 != u32::MAX - 1 && ways[w as usize].1 != own {
                        w = ways[w as usize].1;
                    }
                    ways[w as usize].1 = own;
                }
                match old {
                    Some(o) => now[o] = f,
                    None => {
                        place[f.leaf as usize] = (mark, now.len() as u32);
                        now.push(f);
                    }
                }
            }
        }
        if now.len() > TOKENS {
            now.select_nth_unstable_by(TOKENS, |a, b| a.cost.total_cmp(&b.cost));
            now.truncate(TOKENS);
        }
    }

    let mut found: Vec<Found> = Vec::new();
    for (way, cost, rude, freq) in ends {
        if rude {
            continue;
        }
        let mut text = Vec::new();
        let mut w = way;
        while w != u32::MAX {
            text.push(ways[w as usize].0);
            w = ways[w as usize].1;
        }
        text.reverse();
        let places: Vec<(f32, f32)> = text.iter().filter_map(|c| board.key(*c)).map(|k| board.places[usize::from(k)]).collect();
        let ideal: f32 = places.windows(2).map(|s| (s[1].0 - s[0].0).hypot(s[1].1 - s[0].1)).sum();
        let score = -(cost + (ideal - long).abs() * LENGTH + (255 - freq) as f32 / 255.0 * RARE);
        found.push(Found::drawn(text.into_iter().collect(), score));
    }
    found.sort_by(|a, b| b.score.total_cmp(&a.score));
    found.truncate(RESULTS);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::words::tests::{keys, read};

    /// Even noise is enough here, and the same every time.
    struct Dice(u64);
    impl Dice {
        fn roll(&mut self) -> f32 {
            let mut sum = 0.0;
            for _ in 0..12 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                sum += (self.0 >> 40) as f32 / (1u64 << 24) as f32;
            }
            sum - 6.0
        }
    }

    /// A stroke through the letters as a hand draws it: it misses them and cuts the corners.
    pub fn draw(word: &str, k: &Keys, noise: f32, dice: &mut Dice) -> Option<Vec<(f32, f32, f32)>> {
        let mut at: Vec<(f32, f32)> = Vec::new();
        for c in word.chars().filter(|c| !may_be_left_out(*c)) {
            let p = k.keys.iter().find(|p| p.0 == lower(c)).or_else(|| k.keys.iter().find(|p| p.0 == base(c)))?;
            at.push((p.1 + dice.roll() * noise * k.width, p.2 + dice.roll() * noise * k.width));
        }
        let mut dense = Vec::new();
        for s in at.windows(2) {
            let n = ((s[1].0 - s[0].0).hypot(s[1].1 - s[0].1) / 4.0).ceil().max(1.0);
            dense.extend((0..n as usize).map(|i| (s[0].0 + (s[1].0 - s[0].0) * i as f32 / n, s[0].1 + (s[1].1 - s[0].1) * i as f32 / n)));
        }
        dense.push(*at.last()?);
        let round = 3usize;
        let smooth = (0..dense.len()).map(|i| {
            let r = round.min(i).min(dense.len() - 1 - i);
            let part = &dense[i - r..=i + r];
            let sum = part.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0, a.1 + p.1));
            (sum.0 / part.len() as f32, sum.1 / part.len() as f32, i as f32 * 0.008)
        });
        Some(smooth.collect())
    }

    #[test]
    fn strokes_are_read() {
        let boards = [
            ("en", keys(&["qwertyuiop", "asdfghjkl", "zxcvbnm"])),
            ("ru", keys(&["йцукенгшщзх", "фывапролджэ", "ячсмитьбю"])),
            ("uk", keys(&["йцукенгшщзхї", "фівапролджє", "ячсмитьбю"])),
        ];
        std::thread::scope(|s| {
            for (lang, k) in &boards {
                s.spawn(move || {
                    let words = read(lang);
                    let all = words.common(1200, 3);
                    let mut dice = Dice(88172645463325252);
                    let (mut first, mut three, mut of, mut slow) = (0, 0, 0, std::time::Duration::ZERO);
                    let mut bad = Vec::new();
                    for w in &all {
                        let Some(line) = draw(w, k, 0.22, &mut dice) else { continue };
                        let t = std::time::Instant::now();
                        let f = find(&words, &line, k);
                        slow = slow.max(t.elapsed());
                        of += 1;
                        let place = f.iter().position(|f| f.text == *w);
                        first += usize::from(place == Some(0));
                        three += usize::from(place.is_some_and(|p| p < 3));
                        if place != Some(0) && bad.len() < 14 {
                            bad.push(format!("{w}→{}", f.first().map_or("-", |f| &f.text)));
                        }
                    }
                    println!("{lang}: first {:.1}%, of three {:.1}%, of {of}; longest {slow:?}; {}", 100.0 * first as f32 / of as f32, 100.0 * three as f32 / of as f32, bad.join(" "));
                    assert!(first * 100 >= of * 80 && three * 100 >= of * 92, "{lang}");
                });
            }
        });
    }

    #[test]
    fn a_tap_is_no_glide() {
        // A finger that rolls on its key.
        let mut s = Stroke::begin(100.0, 50.0, 36.0, 9.0);
        assert!(!(1..20).any(|i| s.moved(100.0 + i as f32 * 0.3, 50.0, i as f32 * 0.008)));
        // Quickly to the side: a glide within a key and a half.
        let mut s = Stroke::begin(100.0, 50.0, 36.0, 9.0);
        let at = (1..40).find(|i| s.moved(100.0 + *i as f32 * 4.0, 50.0, *i as f32 * 0.008)).unwrap();
        assert!(at as f32 * 4.0 < 54.0, "{at}");
        // The same right after a letter was tapped is a slip.
        let mut s = Stroke::begin(100.0, 50.0, 36.0, 0.1);
        assert!(!(1..14).any(|i| s.moved(100.0 + i as f32 * 4.0, 50.0, i as f32 * 0.008)));
    }
}
