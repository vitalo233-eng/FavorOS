//! Words that a finger may have meant.
//!
//! A port of the search of LatinIME, the keyboard of Android (packages/inputmethods/LatinIME,
//! `Suggest.java`, `suggest.cpp`, `typing_weighting.h`, `typing_scoring.h`, `typing_traversal.h`):
//! Copyright (C) 2011-2014 The Android Open Source Project, Apache License 2.0.
//!
//! All words are walked through at once, letter by letter. A way costs something for a key next to
//! the one that was hit, a letter too few or too many, two that changed places, a space left out,
//! and for how rare the word is.

use std::collections::VecDeque;
use std::io::Read;

const MATCH_LENGTH: f32 = 0.1524;
const PROXIMITY: f32 = 0.0694;
const FIRST_CHAR_PROXIMITY: f32 = 0.072;
const FIRST_PROXIMITY: f32 = 0.07788;
const INTENTIONAL_OMISSION: f32 = 0.1;
const OMISSION: f32 = 0.467;
const OMISSION_SAME_CHAR: f32 = 0.345;
const OMISSION_FIRST_CHAR: f32 = 0.5256;
const INSERTION: f32 = 0.7248;
const TERMINAL_INSERTION: f32 = 0.8128;
const INSERTION_SAME_CHAR: f32 = 0.5508;
const INSERTION_PROXIMITY_CHAR: f32 = 0.674;
const INSERTION_FIRST_CHAR: f32 = 0.639;
const TRANSPOSITION: f32 = 0.5608;
const SPACE_OMISSION: f32 = 0.1;
const SUBSTITUTION: f32 = 0.3806;
const LATER_WORD_UPPERCASE: f32 = 0.3224;
const LANGUAGE: f32 = 1.1214;
const FIRST_COMPLETION: f32 = 0.4836;
const COMPLETION: f32 = 0.00624;
const PROXIMITY_TERMINAL: f32 = 0.0683;
const EDIT_TERMINAL: f32 = 0.0362;
const MULTI_WORD_TERMINAL: f32 = 0.3482;
/// Ways followed at a time, for one letter and for more.
const WAYS: (usize, usize) = (310, 170);
const RESULTS: usize = 18;
/// Corrected at a space from here on: "Modest", the default of Android.
const CORRECT_FROM: f32 = 0.185;
const LONGEST: usize = 48;

const WRONG_CASE: u16 = 1;
const MISSING_ACCENT: u16 = 2;
/// An accent was typed on purpose, and the word has none.
const EXPLICIT_ACCENT: u16 = 4;
const WRONG_ACCENT: u16 = 8;
const LEFT_OUT: u16 = 0x20;
const EDIT: u16 = 0x40;
const NEAR: u16 = 0x80;
const MORE: u16 = 0x100;
const NEW_WORD: u16 = 0x200;

/// Letters with a sign and the letters without it.
const BASE: &str = "ßsàaáaâaãaäaåaçcèeéeêeëeìiíiîiïiñnòoóoôoõoöoøoùuúuûuüuýyÿyāaăaąaćcĉcċcčcďdđdēeĕeėeęeěeĝgğgġgģgĥhĩiīiĭiįiıIĳiĵjķkĺlļlľlŀlłlńnņnňnŉʼōoŏoőoŕrŗrřrśsŝsşsšsţtťtũuūuŭuůuűuųuŵwŷyźzżzžzſsơoưuǆdǉlǌnǎaǐiǒoǔuǖuǘuǚuǜuǟaǡaǣæǧgǩkǫoǭoǯʒǰjǳdǵgǹnǻaǽæǿoȁaȃaȅeȇeȉiȋiȍoȏoȑrȓrȕuȗușsțtȟhȧaȩeȫoȭoȯoȱoȳyʰhʱɦʲjʳrʴɹʵɻʶʁʷwʸyˠɣˡlˢsˣxˤʕΐϊάαέεήηίιΰϋϊιϋυόούυώωϐβϑθϕφϖπϰκϱρϲςϵεъьѐеёеѓгїіќкѝиўуѷѵӂжӑаӓаӗеӛәӝжӟзӣиӥиӧоӫөӭэӯуӱуӳуӵчӹы";

pub(crate) fn lower(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

pub(crate) fn base(c: char) -> char {
    let c = lower(c);
    if (c as u32) < 0xc0 {
        return c;
    }
    static MAP: std::sync::OnceLock<std::collections::HashMap<char, char>> = std::sync::OnceLock::new();
    let map = MAP.get_or_init(|| {
        let all: Vec<char> = BASE.chars().collect();
        all.chunks_exact(2).map(|p| (p[0], p[1])).collect()
    });
    map.get(&c).copied().unwrap_or(c)
}

pub(crate) fn may_be_left_out(c: char) -> bool {
    matches!(c, '\'' | '-')
}

/// One letter that was typed, and where the finger was.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub ch: char,
    pub at: Option<(f32, f32)>,
}

/// The letters of the keyboard: their middles, all in one unit.
#[derive(Debug, Clone, Default)]
pub struct Keys {
    pub keys: Vec<(char, f32, f32)>,
    pub width: f32,
    pub height: f32,
}

impl Keys {
    /// Keys are about square on the devices of Android; a wide board counts as such.
    pub(crate) fn tall(&self) -> f32 {
        (self.width.max(1.0) / self.height.max(1.0)).max(1.0)
    }

    fn place(&self, c: char) -> Option<(f32, f32)> {
        self.keys.iter().find(|k| k.0 == c).map(|k| (k.1, k.2))
    }
}

/// A typed letter as the search sees it.
struct Hit {
    ch: char,
    base: char,
    /// Keys within reach of the finger.
    near: Vec<char>,
    /// How far each key is, squared, in widths of a key.
    far: Vec<(char, f32)>,
    own_key: bool,
}

impl Hit {
    fn new(p: &Point, keys: &Keys) -> Self {
        let low = lower(p.ch);
        let own = keys.place(low);
        let at = p.at.or(own).or_else(|| keys.place(base(p.ch)));
        let w = keys.width.max(1.0);
        let tall = keys.tall();
        let (mut near, mut far) = (Vec::new(), Vec::new());
        if let Some((x, y)) = at {
            for &(c, kx, ky) in &keys.keys {
                let (dx, dy) = ((x - kx).abs() / w, (y - ky).abs() * tall / w);
                far.push((c, (dx * dx + dy * dy).min(1.0)));
                let (ex, ey) = ((dx - 0.5).max(0.0), (dy - keys.height * tall / w / 2.0).max(0.0));
                if own.is_some() && ex * ex + ey * ey < 1.44 * 0.25 {
                    near.push(c);
                }
            }
        }
        Self { ch: p.ch, base: base(p.ch), near, far, own_key: own.is_some() }
    }

    /// The letter or a key beside it.
    fn is_near(&self, c: char) -> bool {
        self.base == base(c) || self.near.contains(&lower(c)) || self.near.contains(&base(c))
    }

    fn distance(&self, c: char) -> f32 {
        if self.far.is_empty() || may_be_left_out(c) {
            return 0.0;
        }
        let of = |c: char| self.far.iter().find(|f| f.0 == c).map(|f| f.1);
        let own = (lower(c) == lower(self.ch)).then(|| of(lower(c))).flatten();
        own.or_else(|| of(base(c))).unwrap_or(1.0)
    }

    /// Costs less in the middle of a key.
    fn sweet(&self, c: char) -> f32 {
        let x = self.distance(c);
        if x < 0.25 { 0.24 * x / 0.25 } else { (0.24 * (1.0 - x) + 1.2 * (x - 0.25)) / 0.75 }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Leaf {
    pub(crate) ch: char,
    children: u32,
    pub(crate) count: u16,
    /// 0-255; -1: no word ends here.
    pub(crate) freq: i16,
    pub(crate) rude: bool,
}

/// The words of one language, as a tree of letters.
pub struct Words {
    pub(crate) tree: Vec<Leaf>,
    /// A left out space costs so much more.
    apart: f32,
}

struct Word {
    from: usize,
    to: usize,
    freq: u8,
    rude: bool,
}

impl Words {
    /// `lang`.gz as `tools/osk_words.py` writes it.
    pub fn read(packed: &[u8], lang: &str) -> Option<Self> {
        let mut data = Vec::new();
        flate2::read::GzDecoder::new(packed).read_to_end(&mut data).ok()?;
        let (mut chars, mut words) = (Vec::with_capacity(data.len()), Vec::new());
        let mut last: (usize, usize) = (0, 0);
        let mut rest = &data[..];
        while rest.len() > 2 {
            let (same, freq) = (usize::from(rest[0] & 127), rest[1]);
            let rude = rest[0] & 128 != 0;
            let end = 2 + rest[2..].iter().position(|b| *b == b'\n')?;
            let from = chars.len();
            if last.0 + same > last.1 {
                return None;
            }
            chars.extend_from_within(last.0..last.0 + same);
            chars.extend(std::str::from_utf8(&rest[2..end]).ok()?.chars());
            last = (from, chars.len());
            words.push(Word { from, to: chars.len(), freq, rude });
            rest = &rest[end + 1..];
        }
        Some(Self::tree(&chars, &words, if lang == "ru" { 2.0 } else { 1.0 }))
    }

    /// Words of the person, as frequent as any that are typed daily.
    pub fn own(list: &[String]) -> Self {
        let mut list: Vec<Vec<char>> = list.iter().map(|w| w.chars().collect()).collect();
        list.sort();
        list.dedup();
        let (mut chars, mut words) = (Vec::new(), Vec::new());
        for w in list {
            words.push(Word { from: chars.len(), to: chars.len() + w.len(), freq: 160, rude: false });
            chars.extend(w);
        }
        Self::tree(&chars, &words, 1.0)
    }

    fn tree(chars: &[char], words: &[Word], apart: f32) -> Self {
        let mut tree = vec![Leaf { ch: '\0', children: 0, count: 0, freq: -1, rude: false }];
        let mut todo = VecDeque::from([(0usize, 0..words.len(), 0usize)]);
        while let Some((leaf, mut range, depth)) = todo.pop_front() {
            while range.start < range.end && words[range.start].to - words[range.start].from == depth {
                (tree[leaf].freq, tree[leaf].rude) = (i16::from(words[range.start].freq), words[range.start].rude);
                range.start += 1;
            }
            tree[leaf].children = tree.len() as u32;
            while range.start < range.end {
                let ch = chars[words[range.start].from + depth];
                let end = range.start + words[range.clone()].partition_point(|w| chars[w.from + depth] == ch);
                todo.push_back((tree.len(), range.start..end, depth + 1));
                tree.push(Leaf { ch, children: 0, count: 0, freq: -1, rude: false });
                tree[leaf].count += 1;
                range.start = end;
            }
        }
        Self { tree, apart }
    }

    pub(crate) fn children(&self, leaf: u32) -> std::ops::Range<u32> {
        let l = &self.tree[leaf as usize];
        l.children..l.children + u32::from(l.count)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub text: String,
    /// 1 and more: just as typed.
    pub score: f32,
    /// It may take the place of what was typed.
    fits: bool,
}

impl Found {
    pub(crate) fn drawn(text: String, score: f32) -> Self {
        Self { text, score, fits: true }
    }
}

/// How far one way has come.
#[derive(Clone, Copy)]
struct Way {
    leaf: u32,
    /// The way before this letter, to read the word back.
    from: u32,
    ch: char,
    input: u16,
    len: u16,
    total: u16,
    /// Length of the word before, when there is one.
    before: u16,
    several: bool,
    capital: bool,
    rude: bool,
    edits: u8,
    nears: u8,
    more: u8,
    errors: u16,
    spatial: f32,
    language: f32,
}

impl Way {
    fn cost(&self) -> f32 {
        self.spatial + self.language
    }
    fn exact(&self) -> bool {
        self.errors & !(WRONG_CASE | MISSING_ACCENT) == 0
    }
    fn add(&mut self, spatial: f32, errors: u16, forward: u16) {
        self.spatial += spatial;
        self.errors |= errors;
        self.edits += u8::from(errors & EDIT != 0);
        self.nears += u8::from(errors & NEAR != 0);
        self.more += u8::from(errors & MORE != 0);
        self.input += forward;
    }
    fn better(&self, other: &Self) -> std::cmp::Ordering {
        other.exact().cmp(&self.exact()).then(self.cost().total_cmp(&other.cost())).then(self.len.cmp(&other.len)).then(self.leaf.cmp(&other.leaf))
    }
}

struct Search<'a> {
    words: &'a Words,
    hits: Vec<Hit>,
    ways: Vec<Way>,
    next: Vec<Way>,
    ends: Vec<Way>,
}

impl Search<'_> {
    fn keep(&mut self, w: Way) -> u32 {
        self.ways.push(w);
        self.ways.len() as u32 - 1
    }

    fn child(&self, from: u32, leaf: u32) -> Way {
        let (w, ch) = (self.ways[from as usize], self.words.tree[leaf as usize].ch);
        Way { leaf, from, ch, len: w.len + 1, total: w.total + 1, capital: if w.len == 0 { ch.is_uppercase() } else { w.capital }, ..w }
    }

    fn matched(&self, w: &Way) -> (f32, u16) {
        let hit = &self.hits[usize::from(w.input)];
        let near = hit.base != base(w.ch);
        let mut cost = MATCH_LENGTH * hit.sweet(w.ch);
        if near {
            cost += if w.input == 0 { FIRST_CHAR_PROXIMITY } else { PROXIMITY };
            cost += if w.nears == 0 { FIRST_PROXIMITY } else { 0.0 };
        }
        if w.len == 2 && w.several && w.capital {
            cost += LATER_WORD_UPPERCASE;
        }
        let errors = if near {
            NEAR
        } else if hit.ch == w.ch {
            0
        } else {
            let case = if lower(hit.ch) == lower(w.ch) || hit.ch.is_uppercase() != w.ch.is_uppercase() { WRONG_CASE } else { 0 };
            if lower(hit.ch) == lower(w.ch) {
                case
            } else if lower(hit.ch) == hit.base {
                case | MISSING_ACCENT
            } else if hit.own_key {
                case | WRONG_ACCENT
            } else {
                case | EXPLICIT_ACCENT
            }
        };
        (cost, errors)
    }

    /// The letter that was typed, or one more than there are.
    fn follow(&mut self, mut w: Way) {
        let typed = self.hits.len() as u16;
        if w.input >= typed {
            w.add(if w.input == typed { FIRST_COMPLETION } else { COMPLETION }, MORE, 1);
        } else {
            let (cost, errors) = self.matched(&w);
            w.add(cost, errors, 1);
        }
        self.grown(w);
    }

    /// What the word costs for being rare; none for two single letters in a row.
    fn rarity(&self, w: &Way) -> Option<f32> {
        let freq = self.words.tree[w.leaf as usize].freq;
        (freq >= 0 && !(w.several && w.before == 1 && w.len == 1)).then(|| (255 - freq) as f32 / 255.0 * LANGUAGE)
    }

    fn grown(&mut self, w: Way) {
        let typed = self.hits.len() as u16;
        let leaf = self.words.tree[w.leaf as usize];
        let rarity = self.rarity(&w);
        if let Some(rarity) = rarity.filter(|_| u16::from(w.edits) + u16::from(w.more) < w.len) {
            let mut end = w;
            if w.input < typed {
                end.add(TERMINAL_INSERTION * f32::from(typed - w.input), EDIT, 0);
            }
            end.language += rarity;
            end.rude |= leaf.rude;
            end.spatial += if end.several { MULTI_WORD_TERMINAL } else { 0.0 } + if end.nears > 0 { PROXIMITY_TERMINAL } else { 0.0 } + if end.edits > 0 { EDIT_TERMINAL } else { 0.0 };
            self.ends.push(end);
        }
        if let Some(rarity) = rarity.filter(|_| w.input < typed) {
            if leaf.freq >= if w.len < 4 && w.capital { 120 } else { 40 } && !leaf.rude {
                let from = self.keep(w);
                let mut new = Way { leaf: 0, from, ch: ' ', len: 0, total: w.total + 1, before: w.len, several: true, capital: false, ..w };
                new.add(SPACE_OMISSION * self.words.apart, NEW_WORD, 0);
                new.language += rarity;
                self.next.push(new);
            }
        }
        if leaf.count > 0 && !(w.several && w.input >= typed) {
            self.next.push(w);
        }
    }

    fn round(&mut self, now: Way, round: u16) {
        let typed = self.hits.len() as u16;
        if usize::from(now.total) > LONGEST - 3 {
            return;
        }
        let ahead = now.input + 1 < typed;
        let at = self.keep(now);
        if ahead && now.input + 1 == round {
            // It waited for one more letter: two changed places, or one too many.
            let (here, then) = (usize::from(now.input), usize::from(now.input) + 1);
            for a in self.words.children(now.leaf) {
                let first = self.child(at, a);
                if self.hits[then].is_near(first.ch) {
                    let mut kept = None;
                    for b in self.words.children(a) {
                        if !self.hits[here].is_near(self.words.tree[b as usize].ch) {
                            continue;
                        }
                        let kept = *kept.get_or_insert_with(|| self.keep(first));
                        let mut w = self.child(kept, b);
                        let far = self.hits[then].distance(first.ch) + self.hits[here].distance(w.ch);
                        w.add(TRANSPOSITION + far * MATCH_LENGTH, EDIT, 2);
                        self.grown(w);
                    }
                }
                if lower(self.hits[then].ch) == lower(first.ch) {
                    let (hit, mut w) = (self.hits[here].ch, first);
                    let beside = (here > 0 && self.hits[here - 1].is_near(hit)) || self.hits[then].is_near(hit);
                    let mut cost = if w.len == 1 { INSERTION_FIRST_CHAR } else { 0.0 };
                    cost += if hit == w.ch { INSERTION_SAME_CHAR } else if beside { INSERTION_PROXIMITY_CHAR } else { INSERTION };
                    w.add(cost + self.hits[then].distance(w.ch) * MATCH_LENGTH, EDIT, 2);
                    self.grown(w);
                }
            }
            return;
        }
        let edits = now.spatial / f32::from(now.input + 1) < 0.095;
        for c in self.words.children(now.leaf) {
            let child = self.child(at, c);
            if now.input >= typed {
                self.follow(child);
                continue;
            }
            let hit = &self.hits[usize::from(now.input)];
            let (near, same) = (hit.is_near(child.ch), hit.base == base(child.ch));
            if (edits || may_be_left_out(child.ch)) && (may_be_left_out(now.ch) || !same) {
                // A letter was left out: only where the next one fits.
                let mut kept = None;
                for d in self.words.children(c) {
                    if !self.hits[usize::from(now.input)].is_near(self.words.tree[d as usize].ch) {
                        continue;
                    }
                    let kept = *kept.get_or_insert_with(|| self.keep(child));
                    let mut w = self.child(kept, d);
                    let (cost, error) = match child.ch {
                        '\'' => (0.0, LEFT_OUT),
                        '-' => (INTENTIONAL_OMISSION, LEFT_OUT),
                        _ if w.len == 2 => (OMISSION_FIRST_CHAR, EDIT),
                        c if c == w.ch => (OMISSION_SAME_CHAR, EDIT),
                        _ => (OMISSION, EDIT),
                    };
                    w.add(cost, error, 0);
                    self.follow(w);
                }
            }
            if near {
                self.follow(child);
            } else if edits {
                let (cost, _) = self.matched(&child);
                let mut w = child;
                w.add(SUBSTITUTION + cost, EDIT, 1);
                self.grown(w);
            }
        }
        if edits && ahead {
            self.next.push(now);
        }
    }

    fn text(&self, end: &Way) -> String {
        let mut out = vec![end.ch];
        let mut from = end.from;
        while from != u32::MAX {
            let w = &self.ways[from as usize];
            if w.ch != '\0' {
                out.push(w.ch);
            }
            from = w.from;
        }
        out.iter().rev().collect()
    }
}

/// The best of `all`, best first.
fn best(all: &mut Vec<Way>, most: usize) {
    if all.len() > most {
        all.select_nth_unstable_by(most, Way::better);
        all.truncate(most);
    }
    all.sort_by(Way::better);
}

impl Words {
    pub fn find(&self, typed: &[Point], keys: &Keys) -> Vec<Found> {
        if typed.is_empty() || typed.len() > LONGEST - 4 || self.tree.len() < 2 {
            return Vec::new();
        }
        let hits: Vec<Hit> = typed.iter().map(|p| Hit::new(p, keys)).collect();
        let most = if hits.len() == 1 { WAYS.0 } else { WAYS.1 };
        let n = hits.len() as u16;
        let start = Way { leaf: 0, from: u32::MAX, ch: '\0', input: 0, len: 0, total: 0, before: 0, several: false, capital: false, rude: false, edits: 0, nears: 0, more: 0, errors: 0, spatial: 0.0, language: 0.0 };
        let mut s = Search { words: self, hits, ways: Vec::new(), next: vec![start], ends: Vec::new() };
        let mut round = 0;
        while !s.next.is_empty() {
            let mut now = std::mem::take(&mut s.next);
            best(&mut now, most);
            for w in now {
                s.round(w, round);
            }
            round = (round + 1).min(n);
            if s.ends.len() > 4 * RESULTS {
                best(&mut s.ends, RESULTS);
            }
        }
        let mut ends = std::mem::take(&mut s.ends);
        best(&mut ends, RESULTS);
        let force = n >= 16 && ends.first().is_some_and(|e| e.several);
        let limit = LANGUAGE + f32::from(n) * 0.1;
        let mut found: Vec<Found> = Vec::new();
        for e in ends.iter().filter(|e| !e.rude || e.exact()) {
            let mut score = 1.0 - e.cost() / limit;
            if force && e.several {
                score += 1.0;
            }
            let never = self.tree[e.leaf as usize].freq == 0;
            if if never { e.errors == 0 } else { e.exact() } {
                score += 1.1;
                score -= if e.errors & WRONG_CASE != 0 { 0.01 } else { 0.0 } + if e.errors & MISSING_ACCENT != 0 { 0.02 } else { 0.0 };
            }
            let text = s.text(e);
            if !found.iter().any(|f| f.text == text) {
                found.push(Found { text, score, fits: e.errors & EXPLICIT_ACCENT == 0 });
            }
        }
        found.sort_by(|a, b| b.score.total_cmp(&a.score));
        found
    }
}

/// Letters to change, add, leave out or swap to make `b` of `a`.
fn edits(a: &[char], b: &[char]) -> usize {
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for i in 0..=a.len() {
        for j in 0..=b.len() {
            d[i][j] = if i == 0 || j == 0 {
                i + j
            } else {
                let same = |i: usize, j: usize| base(a[i]) == base(b[j]);
                let mut v = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + usize::from(!same(i - 1, j - 1)));
                if i > 1 && j > 1 && same(i - 1, j - 2) && same(i - 2, j - 1) {
                    v = v.min(d[i - 2][j - 2] + 1);
                }
                v
            };
        }
    }
    d[a.len()][b.len()]
}

/// What the strip shows for a word that is being typed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Offer {
    /// Best first, without what was typed.
    pub words: Vec<String>,
    /// The first of them is put in at a space.
    pub correct: bool,
}

pub fn offer(typed: &[Point], keys: &Keys, lists: &[&Words]) -> Offer {
    let word: Vec<char> = typed.iter().map(|p| p.ch).collect();
    let text: String = word.iter().collect();
    let mut found: Vec<Found> = lists.iter().flat_map(|l| l.find(typed, keys)).collect();
    found.sort_by(|a, b| b.score.total_cmp(&a.score));
    let capitals = word.iter().filter(|c| c.is_uppercase()).count();
    let all = word.len() > 1 && capitals == word.len();
    let first = capitals == 1 && word[0].is_uppercase();
    for f in &mut found {
        if all {
            f.text = f.text.to_uppercase();
        } else if first {
            let mut c = f.text.chars();
            f.text = c.next().map(|a| a.to_uppercase().chain(c).collect()).unwrap_or_default();
        }
    }
    let known = found.iter().any(|f| f.text == text);
    let correct = word.len() > 1
        && !known
        && 2 * capitals <= word.len().max(2)
        && found.first().is_some_and(|f| {
            let to: Vec<char> = f.text.chars().collect();
            let far = edits(&word, &to);
            f.fits && far < to.len() && f.score * (1.0 - far as f32 / to.len() as f32) >= CORRECT_FROM
        });
    let mut words: Vec<String> = Vec::new();
    for f in found {
        if f.text != text && !words.contains(&f.text) {
            words.push(f.text);
        }
    }
    Offer { words, correct }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn keys(rows: &[&str]) -> Keys {
        let mut k = Keys { keys: Vec::new(), width: 36.0, height: 54.0 };
        for (r, row) in rows.iter().enumerate() {
            for (i, c) in row.chars().enumerate() {
                k.keys.push((c, 18.0 + r as f32 * 12.0 + i as f32 * 36.0, 27.0 + r as f32 * 54.0));
            }
        }
        k
    }

    impl Words {
        /// The most common words, for tests.
        pub(crate) fn common(&self, many: usize, long: usize) -> Vec<String> {
            let (mut all, mut todo) = (Vec::new(), vec![(0u32, String::new())]);
            while let Some((leaf, word)) = todo.pop() {
                let l = &self.tree[leaf as usize];
                if l.freq >= 0 && !l.rude && word.chars().count() >= long && word.chars().all(char::is_lowercase) {
                    all.push((l.freq, word.clone()));
                }
                todo.extend(self.children(leaf).map(|c| (c, format!("{word}{}", self.tree[c as usize].ch))));
            }
            all.sort_by(|a, b| b.cmp(a));
            all.into_iter().take(many).map(|w| w.1).collect()
        }
    }

    pub(crate) fn read(lang: &str) -> Words {
        let path = format!("{}/words/{lang}.gz", env!("CARGO_MANIFEST_DIR"));
        Words::read(&std::fs::read(path).unwrap(), lang).unwrap()
    }

    fn typed(t: &str) -> Vec<Point> {
        t.chars().map(|ch| Point { ch, at: None }).collect()
    }

    #[test]
    fn slips_of_the_finger_are_understood() {
        let en = (keys(&["qwertyuiop", "asdfghjkl", "zxcvbnm"]), read("en"));
        let ru = (keys(&["йцукенгшщзх", "фывапролджэ", "ячсмитьбю"]), read("ru"));
        let uk = (keys(&["йцукенгшщзхї", "фівапролджє", "ячсмитьбю"]), read("uk"));
        for (lang, from, to) in [
            (&en, "thsi", "this"),
            (&en, "teh", "the"),
            (&en, "keybosrd", "keyboard"),
            (&en, "Wirld", "World"),
            (&en, "dont", "don't"),
            (&ru, "спсаибо", "спасибо"),
            (&uk, "дякюу", "дякую"),
        ] {
            let o = offer(&typed(from), &lang.0, &[&lang.1]);
            println!("{from}: {} {:?}", o.correct, &o.words[..o.words.len().min(5)]);
            assert_eq!((o.words.first().map(String::as_str), o.correct), (Some(to), true), "{from}");
        }
        for (lang, word) in [(&en, "hello"), (&en, "sex"), (&ru, "привет"), (&ru, "Маша"), (&uk, "будинок"), (&en, "xkqzv"), (&ru, "щщщ")] {
            let o = offer(&typed(word), &lang.0, &[&lang.1]);
            println!("{word}: {} {:?}", o.correct, &o.words[..o.words.len().min(5)]);
            assert!(!o.correct, "{word} stays");
        }
        // Two slips are for the person to decide on.
        // So are letters far from each other.
        for (lang, from, to) in [(&en, "tommorow", "tomorrow"), (&ru, "превет", "привет"), (&ru, "Здраствуйте", "Здравствуйте"), (&uk, "привт", "привіт")] {
            let o = offer(&typed(from), &lang.0, &[&lang.1]);
            println!("{from}: {} {:?}", o.correct, &o.words[..o.words.len().min(5)]);
            assert_eq!(o.words[0], to);
        }
        // The beginning of a word is enough.
        for (lang, from, to) in [(&en, "keyb", "keyboard"), (&ru, "спаси", "спасибо"), (&uk, "дяку", "дякую")] {
            let o = offer(&typed(from), &lang.0, &[&lang.1]);
            assert!(o.words.iter().take(3).any(|w| w == to), "{from}: {:?}", o.words);
        }
        // A word of one's own is known from then on.
        let own = Words::own(&["Сотиомаке".into()]);
        assert!(!offer(&typed("Сотиомаке"), &ru.0, &[&ru.1, &own]).correct);
        assert_eq!(offer(&typed("сотио"), &ru.0, &[&ru.1, &own]).words[0], "Сотиомаке");
    }

    #[test]
    fn every_list_is_read_and_quickly_searched() {
        let board = keys(&["йцукенгшщзх", "фывапролджэ", "ячсмитьбю"]);
        for f in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/words")).unwrap() {
            let name = f.unwrap().file_name().into_string().unwrap();
            let Some(lang) = name.strip_suffix(".gz") else { continue };
            let t = std::time::Instant::now();
            let words = read(lang);
            let read = t.elapsed();
            assert!(words.tree.len() > 50_000, "{lang}");
            if lang == "ru" {
                for w in ["п", "предст", "достопримечательнасти"] {
                    let t = std::time::Instant::now();
                    let n = words.find(&typed(w), &board).len();
                    println!("{w}: {n} in {:?}", t.elapsed());
                }
            }
            println!("{lang}: {} letters, {read:?}", words.tree.len());
        }
    }
}
