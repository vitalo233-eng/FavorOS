//! What a finger on the keys does: taps, long presses, the space bar that moves the text cursor,
//! backspace pulled to the left, capitals at the beginning of a sentence.

use std::cell::RefCell;
use std::rc::{Rc, Weak as RcWeak};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::emoji::Emoji;
use crate::glide::{Stroke, Trail};
use crate::layouts::{self, Labels, Look};
use crate::typing::Typing;
use crate::words::{Keys, Point};
use crate::{KeyCap, Osk};

/// A stroke is read this often while it is drawn; its last word stays above the finger for a moment.
const READ: Duration = Duration::from_millis(100);
const LINGER: Duration = Duration::from_millis(200);
const TRAIL: Duration = Duration::from_millis(20);
/// So far past the edge of its key a finger is on another one; a wide board forgives more, and
/// there the finger that leaves its key types nothing (`config_key_hysteresis_distance`,
/// `config_key_selection_by_dragging_finger`).
const EDGE: f32 = 8.0;
const EDGE_WIDE: f32 = 40.0;
const WIDE: f32 = 600.0;
const LONG_PRESS: Duration = Duration::from_millis(320);
const REPEAT_AFTER: Duration = Duration::from_millis(420);
const REPEAT: Duration = Duration::from_millis(50);
const DOUBLE_TAP: Duration = Duration::from_millis(350);
/// A second space this soon after a word ends the sentence.
const SENTENCE: Duration = Duration::from_millis(700);
const STEER_SLOP: f32 = 14.0;
const STEER_STEP: f32 = 14.0;
const WORD_SLOP: f32 = 26.0;
const WORD_STEP: f32 = 42.0;

const LEFT: i32 = 105;
const RIGHT: i32 = 106;
const SPACE: i32 = 57;

/// What is typed into the text field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Field {
    Text,
    #[default]
    Plain,
    Number,
    Password,
    Terminal,
}

enum How {
    Tap,
    /// The letters behind the key are shown.
    Alts { items: Vec<String>, left: f32, cell: f32, at: usize, moved: bool },
    /// Space or backspace pulled sideways: so many steps so far.
    Pull(i32),
    /// A word is drawn over the letters.
    Glide,
    /// The finger has left the key and is on none.
    Away,
    /// It did its work when it went down.
    Done,
}

struct Press {
    cap: KeyCap,
    /// Left edge, top and width of the key.
    place: (f32, f32, f32),
    from: f32,
    down: f32,
    how: How,
    since: Instant,
    stroke: Option<Stroke>,
    /// The finger came to this key from another one.
    slid: bool,
}

pub struct Board {
    ui: Weak<Osk>,
    me: RcWeak<RefCell<Board>>,
    /// Lines for the compositor.
    say: Box<dyn FnMut(&str)>,
    pub labels: Labels,
    pub short: String,
    pub several: bool,
    width: f32,
    page: i32,
    field: Field,
    press: Option<Press>,
    timer: Timer,
    shift: i32,
    /// The capital was set because a sentence begins.
    shift_by_itself: bool,
    shift_tapped: Option<Instant>,
    mods: [bool; 3],
    /// The last thing typed was a space after a word.
    spaced: Option<Instant>,
    last: char,
    symbol_typed: bool,
    emoji: Option<Emoji>,
    typing: Typing,
    /// When a letter was tapped last.
    letter_at: Option<Instant>,
    /// Keys of the page with units across and rows, to find the one under a finger.
    laid: (Vec<KeyCap>, f32, i32),
    trail: Trail,
    trail_timer: Timer,
    /// When the word of a stroke was looked for.
    read_at: Option<Instant>,
}

const MODS: [(i32, &str); 3] = [(29, "ctrl"), (56, "alt"), (125, "super")];

impl Board {
    pub fn new(ui: &Osk, say: Box<dyn FnMut(&str)>) -> Rc<RefCell<Self>> {
        let board = Rc::new_cyclic(|me| {
            RefCell::new(Self {
                ui: ui.as_weak(),
                me: me.clone(),
                say,
                labels: Labels::english(),
                short: "us".into(),
                several: false,
                width: 1280.0,
                page: layouts::LETTERS,
                field: Field::Plain,
                press: None,
                timer: Timer::default(),
                shift: 0,
                shift_by_itself: false,
                shift_tapped: None,
                mods: [false; 3],
                spaced: None,
                last: ' ',
                symbol_typed: false,
                emoji: None,
                typing: Typing::default(),
                letter_at: None,
                laid: (Vec::new(), 10.0, 4),
                trail: Trail::default(),
                trail_timer: Timer::default(),
                read_at: None,
            })
        });
        ui.set_tools(ModelRc::new(VecModel::from(layouts::tools())));
        let b = board.clone();
        ui.on_key_down(move |cap, x, y, w, at, down| b.borrow_mut().down(cap, (x, y, w), (at, down)));
        let b = board.clone();
        ui.on_key_move(move |x, y| b.borrow_mut().moved(x, y));
        let b = board.clone();
        ui.on_key_up(move || b.borrow_mut().up());
        let b = board.clone();
        ui.on_key_cancel(move || b.borrow_mut().cancel());
        let b = board.clone();
        ui.on_set_page(move |p| b.borrow_mut().show(p));
        let b = board.clone();
        ui.on_put_away(move || (b.borrow_mut().say)("screen-keyboard hide"));
        let b = board.clone();
        ui.on_clipboard(move || (b.borrow_mut().say)("exec favor-clip"));
        let b = board.clone();
        ui.on_settings(move || (b.borrow_mut().say)("exec favor-settings --page accessibility"));
        let b = board.clone();
        ui.on_type_emoji(move |t| {
            let mut b = b.borrow_mut();
            b.ends_word(' ');
            b.text(&t);
            b.offer_words();
            crate::emoji::remember(&t);
        });
        let b = board.clone();
        ui.on_erase(move |on| {
            let mut b = b.borrow_mut();
            if on {
                b.key(layouts::BACKSPACE, false);
                b.repeat(layouts::BACKSPACE);
            } else {
                b.timer.stop();
            }
        });
        let b = board.clone();
        ui.on_suggest(move |i| b.borrow_mut().take(i));
        board.borrow_mut().show(layouts::LETTERS);
        board
    }

    pub fn resize(&mut self, width: f32) {
        if self.width != width {
            self.width = width;
            self.show(self.page);
        }
    }

    pub fn set_layout(&mut self, labels: Labels, short: &str, several: bool) {
        (self.labels, self.short, self.several) = (labels, short.to_string(), several);
        self.typing.speak(short);
        self.offer_words();
        self.show(self.page);
    }

    /// The field that is typed into, and whether a sentence begins there.
    pub fn set_field(&mut self, field: Field, sentence: bool) {
        if field != self.field {
            self.field = field;
            self.spaced = None;
            self.last = ' ';
            self.typing.in_text(field == Field::Text);
            self.offer_words();
            self.show(if field == Field::Number { layouts::NUMBERS } else { layouts::LETTERS });
        }
        if sentence && self.shift == 0 {
            self.set_shift(1, true);
        } else if !sentence && self.shift == 1 && self.shift_by_itself {
            self.set_shift(0, false);
        }
    }

    pub fn show(&mut self, page: i32) {
        let Some(ui) = self.ui.upgrade() else { return };
        // The keys are made anew: what was held is let go.
        self.cancel();
        self.page = page;
        self.symbol_typed = false;
        let look = Look { labels: &self.labels, short: &self.short, several: self.several, width: self.width };
        ui.set_wide(look.wide());
        if page == layouts::EMOJI {
            self.emoji.get_or_insert_with(Emoji::load).show(&ui, self.width - 10.0);
        } else {
            let p = look.page(page);
            ui.set_units(p.units);
            ui.set_rows(p.rows);
            if page == layouts::LETTERS {
                self.typing.keys = self.places(&p.keys, p.units, p.rows);
            }
            self.laid = (p.keys.clone(), p.units, p.rows);
            ui.set_keys(ModelRc::new(VecModel::from(p.keys)));
        }
        ui.set_language(layouts::language(&self.short).into());
        ui.set_page(page);
    }

    fn set_shift(&mut self, state: i32, by_itself: bool) {
        self.shift = state;
        self.shift_by_itself = by_itself;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_shift_state(state);
        }
    }

    fn set_mods(&mut self, mods: [bool; 3]) {
        self.mods = mods;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_ctrl(mods[0]);
            ui.set_alt(mods[1]);
            ui.set_super(mods[2]);
        }
    }

    /// A key of the computer with what is held. Capitals that are meant for letters only (caps
    /// lock, the beginning of a sentence) leave the other keys alone.
    fn key(&mut self, code: i32, letter: bool) {
        let mut line = format!("key {code}");
        let by_hand = self.shift == 1 && !self.shift_by_itself;
        if by_hand && code != SPACE || letter && self.shift > 0 && self.mods == [false; 3] {
            line.push_str(" shift");
        }
        for (on, (_, name)) in self.mods.iter().zip(MODS) {
            if *on {
                line.push(' ');
                line.push_str(name);
            }
        }
        let plain = self.mods == [false; 3];
        (self.say)(&line);
        if self.mods != [false; 3] {
            self.set_mods([false; 3]);
        }
        self.spaced = None;
        if !letter && code != SPACE {
            if code == layouts::BACKSPACE && plain {
                self.typing.erased();
            } else {
                self.typing.moved(code == layouts::BACKSPACE);
            }
            self.offer_words();
        }
    }

    /// The strip shows what the word may become.
    fn offer_words(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let strip: Vec<SharedString> = self.typing.strip().iter().map(SharedString::from).collect();
        if ui.get_suggestions().iter().ne(strip.iter().cloned()) {
            ui.set_suggestions(ModelRc::new(VecModel::from(strip)));
        }
        ui.set_corrects(self.typing.corrects());
    }

    /// One of the offered words was touched.
    fn take(&mut self, i: i32) {
        (self.say)("feel key");
        if let Some(line) = self.typing.take(i as usize) {
            (self.say)(&line);
        }
        self.last = 'a';
        self.spaced = None;
        self.offer_words();
    }

    /// The finger or the mouse has put the text cursor elsewhere.
    pub fn cursor_moved(&mut self) {
        self.typing.moved(false);
        self.last = ' ';
        self.offer_words();
    }

    pub fn set_words(&mut self, show: bool, correct: bool, glide: bool) {
        self.typing.allow(show, correct, glide);
        self.offer_words();
    }

    /// Middles of the letters, as the window has them.
    fn places(&self, keys: &[KeyCap], units: f32, rows: i32) -> Keys {
        let unit = (self.width - 10.0) / units;
        let height = (crate::PANEL_H as f32 - 46.0 - 8.0) / rows as f32;
        let letters = keys.iter().filter(|k| k.kind == layouts::LETTER);
        Keys {
            width: unit,
            height,
            keys: letters.filter_map(|k| Some((k.label.chars().next()?, 5.0 + (k.x + k.w / 2.0) * unit, 46.0 + (k.row as f32 + 0.5) * height))).collect(),
        }
    }

    /// A letter goes to the program; before it a space, if a word was just taken from the strip.
    fn letter(&mut self, text: &str, at: Option<(f32, f32)>) {
        if self.typing.wants_space(text) {
            (self.say)(&format!("key {SPACE}"));
        }
        for ch in text.chars() {
            self.typing.typed(Point { ch, at });
        }
    }

    /// A word ends: a slip in it is put right first.
    fn ends_word(&mut self, by: char) {
        if let Some(line) = self.typing.ended(by) {
            (self.say)(&line);
        }
    }

    fn text(&mut self, text: &str) {
        (self.say)(&format!("type {text}"));
        self.spaced = None;
        self.last = text.chars().last().unwrap_or(' ');
    }

    /// A letter or a sign that no key of the layout has.
    fn put(&mut self, text: &str, at: Option<(f32, f32)>) {
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) if self.typing.belongs(c) => self.letter(text, at),
            (Some(c), None) if "()[]{}*&<>+=|.,;:!?/_\"…".contains(c) => self.ends_word(c),
            _ => self.typing.moved(true),
        }
        self.text(text);
        self.offer_words();
    }

    fn after(&mut self, wait: Duration, what: fn(&mut Board)) {
        let me = self.me.clone();
        self.timer.start(TimerMode::SingleShot, wait, move || {
            if let Some(b) = me.upgrade() {
                what(&mut b.borrow_mut());
            }
        });
    }

    fn repeat(&mut self, code: i32) {
        let me = self.me.clone();
        self.timer.start(TimerMode::SingleShot, REPEAT_AFTER, move || {
            let Some(b) = me.upgrade() else { return };
            let again = me.clone();
            b.borrow_mut().timer.start(TimerMode::Repeated, REPEAT, move || {
                if let Some(b) = again.upgrade() {
                    b.borrow_mut().key(code, false);
                }
            });
        });
    }

    fn face(&self, cap: &KeyCap) -> SharedString {
        if cap.kind == layouts::LETTER && self.shift > 0 { cap.shift.clone() } else { cap.label.clone() }
    }

    pub fn down(&mut self, cap: KeyCap, place: (f32, f32, f32), at: (f32, f32)) {
        self.timer.stop();
        let mut how = How::Tap;
        (self.say)(match cap.kind {
            layouts::LETTER | layouts::SYMBOL => "feel key",
            _ => "feel big-key",
        });
        match cap.kind {
            layouts::LETTER | layouts::SYMBOL => {
                self.lit(&cap, place);
            }
            layouts::SHIFT => {
                let now = Instant::now();
                let twice = self.shift_tapped.replace(now).is_some_and(|t| now.duration_since(t) < DOUBLE_TAP);
                let next = if twice && self.shift != 2 { 2 } else { i32::from(self.shift == 0) };
                self.set_shift(next, false);
                how = How::Done;
            }
            layouts::ACTION if cap.code == layouts::BACKSPACE && self.mods == [false; 3] && self.typing.can_undo() => {
                // Just corrected, and that was not wanted.
                if let Some(line) = self.typing.undo() {
                    (self.say)(&line);
                }
                self.last = ' ';
                self.spaced = None;
                self.offer_words();
                self.repeat(cap.code);
            }
            layouts::ACTION if cap.code == layouts::BACKSPACE && self.mods == [false; 3] && self.typing.is_drawn() => {
                if let Some(line) = self.typing.undraw() {
                    (self.say)(&line);
                }
                self.last = ' ';
                self.offer_words();
                self.repeat(cap.code);
            }
            layouts::ACTION => {
                self.key(cap.code, false);
                if !matches!(cap.code, layouts::ENTER | 1) {
                    self.repeat(cap.code);
                }
                if cap.code != layouts::BACKSPACE {
                    how = How::Done;
                }
            }
            layouts::MODIFIER => {
                let mut mods = self.mods;
                if let Some(i) = MODS.iter().position(|(code, _)| *code == cap.code) {
                    mods[i] = !mods[i];
                }
                self.set_mods(mods);
                how = How::Done;
            }
            layouts::PAGE => {
                self.press = None;
                return self.show(cap.code);
            }
            _ => {}
        }
        let draws = cap.kind == layouts::LETTER && self.page == layouts::LETTERS && self.mods == [false; 3] && self.typing.can_draw();
        let stroke = draws.then(|| {
            let since = self.letter_at.map_or(f32::MAX, |t| t.elapsed().as_secs_f32());
            Stroke::begin(at.0, at.1, self.typing.keys.width, since)
        });
        self.press = Some(Press { cap, place, from: at.0, down: at.1, how, since: Instant::now(), stroke, slid: false });
    }

    /// The letter stands above the finger, and what is behind it comes if the finger rests.
    fn lit(&mut self, cap: &KeyCap, place: (f32, f32, f32)) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_bubble(self.face(cap));
            ui.set_bubble_x(place.0 + place.2 / 2.0);
            ui.set_bubble_y(place.1);
        }
        if !cap.alts.is_empty() {
            self.after(LONG_PRESS, Board::offer);
        }
    }

    /// Left, top, width and height of a key in the window.
    fn frame(&self, k: &KeyCap) -> (f32, f32, f32, f32) {
        let (unit, row) = ((self.width - 10.0) / self.laid.1, (crate::PANEL_H as f32 - 46.0 - 8.0) / self.laid.2 as f32);
        (5.0 + k.x * unit, 46.0 + k.row as f32 * row, k.w * unit, row)
    }

    /// A finger that slides from a letter types the one it is lifted from.
    fn slides(&mut self, x: f32, y: f32) {
        let wide = self.width >= WIDE;
        let Some(p) = self.press.as_ref() else { return };
        let away = matches!(p.how, How::Away);
        if !(away && !wide || matches!(p.how, How::Tap) && (p.slid || matches!(p.cap.kind, layouts::LETTER | layouts::SYMBOL))) {
            return;
        }
        let past = |f: (f32, f32, f32, f32)| (f.0 - x).max(x - f.0 - f.2).max(0.0).hypot((f.1 - y).max(y - f.1 - f.3).max(0.0));
        if !away && past(self.frame(&p.cap)) < if wide { EDGE_WIDE } else { EDGE } {
            return;
        }
        let drawing = p.stroke.is_some();
        let next = self.laid.0.iter().find(|k| past(self.frame(k)) == 0.0 && matches!(k.kind, layouts::LETTER | layouts::SYMBOL | layouts::SPACE)).filter(|_| !wide).cloned();
        if away && next.is_none() {
            return;
        }
        self.timer.stop();
        self.quiet();
        if wide && drawing {
            return;
        }
        let place = next.as_ref().map(|k| self.frame(k));
        if let Some(p) = self.press.as_mut() {
            p.how = if next.is_some() { How::Tap } else { How::Away };
            (p.from, p.down, p.slid) = (x, y, true);
            if let (Some(k), Some(f)) = (&next, place) {
                (p.cap, p.place) = (k.clone(), (f.0, f.1, f.2));
            }
        }
        if let (Some(k), Some(f)) = (next, place) {
            (self.say)("feel key");
            if k.kind != layouts::SPACE {
                self.lit(&k, (f.0, f.1, f.2));
            }
        }
    }

    /// The finger goes over the letters. True when it draws a word.
    fn draws(&mut self, x: f32, y: f32) -> bool {
        let Some(p) = self.press.as_mut() else { return false };
        let Some(s) = p.stroke.as_mut().filter(|_| matches!(p.how, How::Tap | How::Glide)) else { return false };
        let begins = s.moved(x, y, p.since.elapsed().as_secs_f32());
        if matches!(p.how, How::Tap) {
            if !begins {
                return false;
            }
            p.how = How::Glide;
            self.trail.begin(&s.points, p.since);
            self.timer.stop();
            self.quiet();
            if let Some(line) = self.typing.begins_stroke() {
                (self.say)(&line);
            }
            self.offer_words();
            self.read_at = Some(Instant::now());
            // After the end of a sentence the space comes by itself, and so does the capital.
            if self.shift == 0 && matches!(self.last, '.' | '!' | '?' | '…') {
                self.set_shift(1, true);
            }
            if let Some(ui) = self.ui.upgrade() {
                ui.set_gliding(true);
            }
            self.show_trail();
        }
        self.trail.push(x, y);
        if self.read_at.is_none_or(|t| t.elapsed() >= READ) {
            self.read_at = Some(Instant::now());
            let word = self.press.as_ref().and_then(|p| p.stroke.as_ref()).and_then(|s| self.typing.draw(s, self.shift));
            if let (Some(ui), Some(word)) = (self.ui.upgrade(), word) {
                ui.set_drawn(word.into());
            }
            self.offer_words();
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_drawn_x(x);
            ui.set_drawn_y(y);
        }
        true
    }

    /// The finger is up: the word is typed.
    fn drew(&mut self, mut stroke: Stroke, since: Instant) {
        if let Some((x, y)) = self.trail.last() {
            stroke.end(x, y, since.elapsed().as_secs_f32());
        }
        self.letter_at = None;
        let word = self.typing.draw(&stroke, self.shift);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_gliding(false);
            ui.set_drawn(word.as_deref().unwrap_or_default().into());
        }
        self.after(LINGER, Board::quiet);
        if let Some(word) = word {
            let near = self.last.is_alphanumeric() || ".,;:!?)]}&…".contains(self.last);
            (self.say)(&format!("word-new {} {word}", i32::from(near)));
            self.last = 'a';
            self.spaced = None;
            self.typed(layouts::LETTER);
        }
        self.offer_words();
    }

    /// The line behind the finger, until nothing of it is left.
    fn show_trail(&mut self) {
        let me = self.me.clone();
        self.trail_timer.start(TimerMode::Repeated, TRAIL, move || {
            let Some(b) = me.upgrade() else { return };
            let mut b = b.borrow_mut();
            let Some(ui) = b.ui.upgrade() else { return };
            let accent = ui.global::<crate::Theme>().get_accent();
            let size = (b.width, crate::PANEL_H as f32);
            match b.trail.picture(ui.window().scale_factor(), accent, size) {
                Some((x, y, w, h, image)) => {
                    ui.set_trail_x(x);
                    ui.set_trail_y(y);
                    ui.set_trail_w(w);
                    ui.set_trail_h(h);
                    ui.set_trail(image);
                }
                None => {
                    ui.set_trail_w(0.0);
                    ui.set_trail(slint::Image::default());
                    if !ui.get_gliding() {
                        b.trail_timer.stop();
                    }
                }
            }
        });
    }

    /// The finger rests: what else the key can type.
    fn offer(&mut self) {
        let capital = self.shift > 0;
        let (width, Some(p)) = (self.width, self.press.as_mut()) else { return };
        let mut items: Vec<String> = p.cap.alts.split(' ').map(|a| if capital && p.cap.kind == layouts::LETTER { a.to_uppercase() } else { a.to_string() }).collect();
        let cell = 48.0f32.min((width - 20.0) / items.len() as f32);
        let all = cell * items.len() as f32;
        let middle = p.place.0 + p.place.2 / 2.0;
        // The first one is under the finger; at the right edge they go to the left from it.
        let right = middle - cell / 2.0 + all > width - 10.0;
        if right {
            items.reverse();
        }
        let left = if right { middle + cell / 2.0 - all } else { middle - cell / 2.0 }.clamp(10.0, (width - 10.0 - all).max(10.0));
        let at = if right { items.len() - 1 } else { 0 };
        if let Some(ui) = self.ui.upgrade() {
            ui.set_alts_cell(cell);
            ui.set_alts_x(left);
            ui.set_alts_y(p.place.1);
            ui.set_alts_at(at as i32);
            ui.set_alts(ModelRc::new(VecModel::from(items.iter().map(SharedString::from).collect::<Vec<_>>())));
        }
        p.how = How::Alts { items, left, cell, at, moved: false };
    }

    pub fn moved(&mut self, x: f32, _y: f32) {
        if self.draws(x, _y) {
            return;
        }
        self.slides(x, _y);
        let Some(p) = self.press.as_mut() else { return };
        let by = x - p.from;
        match &mut p.how {
            How::Alts { items, left, cell, at, moved } => {
                *moved |= by.abs() > 10.0;
                if *moved {
                    *at = (((x - *left) / *cell).floor().max(0.0) as usize).min(items.len() - 1);
                    if let Some(ui) = self.ui.upgrade() {
                        ui.set_alts_at(*at as i32);
                    }
                }
            }
            How::Tap if p.cap.kind == layouts::SPACE && !p.slid && by.abs() > STEER_SLOP => {
                p.how = How::Pull(0);
                p.from += STEER_SLOP * by.signum();
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_steering(true);
                }
            }
            How::Tap if p.cap.code == layouts::BACKSPACE && p.cap.kind == layouts::ACTION && by < -WORD_SLOP => {
                self.timer.stop();
                p.how = How::Pull(0);
                p.from -= WORD_SLOP;
                self.moved(x, _y);
            }
            How::Pull(done) if p.cap.kind == layouts::SPACE => {
                let steps = (by / STEER_STEP).trunc() as i32;
                let more = steps - *done;
                *done = steps;
                self.typing.moved(false);
                for _ in 0..more.abs() {
                    (self.say)(&format!("key {}", if more > 0 { RIGHT } else { LEFT }));
                }
                self.offer_words();
            }
            How::Pull(done) => {
                let steps = (1.0 - by / WORD_STEP).max(0.0) as i32;
                let more = (steps - *done).max(0);
                *done = steps.max(*done);
                if more > 0 {
                    self.typing.moved(false);
                }
                for _ in 0..more {
                    (self.say)(&format!("key {} ctrl", layouts::BACKSPACE));
                }
                self.offer_words();
            }
            _ => {}
        }
    }

    pub fn up(&mut self) {
        self.timer.stop();
        let Some(p) = self.press.take() else { return };
        self.quiet();
        match (p.how, p.cap.kind) {
            (How::Glide, _) => {
                if let Some(stroke) = p.stroke {
                    self.drew(stroke, p.since);
                }
            }
            (How::Alts { items, at, .. }, _) => {
                self.put(&items[at], None);
                self.typed(p.cap.kind);
            }
            (How::Tap, layouts::LETTER) => {
                self.last = 'a';
                let code = p.cap.code;
                if self.mods == [false; 3] {
                    self.letter(&self.face(&p.cap), Some((p.from, p.down)));
                } else {
                    self.typing.moved(true);
                }
                self.key(code, true);
                self.letter_at = Some(Instant::now());
                self.offer_words();
                self.typed(layouts::LETTER);
            }
            (How::Tap, layouts::SYMBOL) => {
                self.put(&p.cap.label, None);
                self.typed(layouts::SYMBOL);
            }
            (How::Tap, layouts::SPACE) => self.space(),
            (How::Tap, layouts::LANGUAGE) => (self.say)("layout next"),
            (How::Tap, layouts::HIDE) => (self.say)("screen-keyboard hide"),
            _ => {}
        }
    }

    pub fn cancel(&mut self) {
        self.timer.stop();
        if self.press.take().is_some_and(|p| matches!(p.how, How::Glide)) {
            self.typing.moved(false);
            self.offer_words();
        }
        self.quiet();
    }

    fn quiet(&mut self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_bubble("".into());
            ui.set_steering(false);
            ui.set_gliding(false);
            ui.set_drawn("".into());
            if ui.get_alts().row_count() > 0 {
                ui.set_alts(ModelRc::default());
            }
        }
    }

    /// A capital is for one letter; a symbol was looked for on its page.
    fn typed(&mut self, kind: i32) {
        if kind == layouts::LETTER && self.shift == 1 {
            self.set_shift(0, false);
        }
        self.symbol_typed |= kind == layouts::SYMBOL;
    }

    fn space(&mut self) {
        let now = Instant::now();
        let ends = self.field == Field::Text && self.spaced.is_some_and(|t| now.duration_since(t) < SENTENCE);
        if ends {
            // Two spaces after a word: the sentence ends.
            (self.say)(&format!("key {}", layouts::BACKSPACE));
            (self.say)("type .");
            self.typing.moved(false);
            (self.say)(&format!("key {SPACE}"));
            self.last = ' ';
            self.spaced = None;
            if self.shift == 0 {
                self.set_shift(1, true);
            }
        } else {
            let after_word = self.last.is_alphanumeric() && self.mods == [false; 3];
            if self.mods == [false; 3] {
                self.ends_word(' ');
            } else {
                self.typing.moved(true);
            }
            self.key(SPACE, false);
            self.offer_words();
            if self.field == Field::Text && self.shift == 0 && matches!(self.last, '.' | '!' | '?' | '…') {
                self.set_shift(1, true);
            }
            self.last = ' ';
            self.spaced = after_word.then_some(now);
        }
        if self.symbol_typed && matches!(self.page, layouts::SYMBOLS | layouts::MORE) {
            self.show(layouts::LETTERS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::{LogicalPosition, Rgb8Pixel};

    struct Hand {
        ui: Osk,
        board: Rc<RefCell<Board>>,
        window: Rc<MinimalSoftwareWindow>,
        said: Rc<RefCell<Vec<String>>>,
        size: (f32, f32),
    }

    impl Hand {
        fn new() -> Self {
            let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            slint::platform::set_platform(Box::new(crate::OskPlatform { window: window.clone(), start: Instant::now() })).unwrap();
            let ui = Osk::new().unwrap();
            let said = Rc::new(RefCell::new(Vec::new()));
            let to = said.clone();
            let board = Board::new(
                &ui,
                Box::new(move |l| {
                    // How a key feels is said for every touch.
                    if !l.starts_with("feel ") {
                        to.borrow_mut().push(l.to_string());
                    }
                }),
            );
            ui.show().unwrap();
            let mut hand = Self { ui, board, window, said, size: (0.0, 0.0) };
            hand.size(1920.0);
            hand
        }

        fn size(&mut self, width: f32) {
            self.size = (width, crate::PANEL_H as f32);
            self.window.set_size(slint::LogicalSize::new(self.size.0, self.size.1));
            self.board.borrow_mut().resize(width);
        }

        fn layout(&mut self, short: &str) {
            self.board.borrow_mut().set_layout(crate::layouts::tests::labels(short), short, true);
        }

        /// Middle of the key with this label or icon.
        fn at(&self, what: &str) -> LogicalPosition {
            let k = self.ui.get_keys().iter().find(|k| k.label == what || k.icon == what || (what == " " && k.kind == layouts::SPACE)).unwrap_or_else(|| panic!("no {what}"));
            let unit = (self.size.0 - 10.0) / self.ui.get_units();
            let row = (self.size.1 - 46.0 - 8.0) / self.ui.get_rows() as f32;
            LogicalPosition::new(5.0 + (k.x + k.w / 2.0) * unit, 46.0 + (k.row as f32 + 0.5) * row)
        }

        fn down(&self, position: LogicalPosition) {
            self.window.dispatch_event(WindowEvent::PointerMoved { position });
            self.window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        }

        fn up(&self, position: LogicalPosition) {
            self.window.dispatch_event(WindowEvent::PointerMoved { position });
            self.window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        }

        fn wait(&self, ms: u64) {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
                slint::platform::update_timers_and_animations();
            }
        }

        fn tap(&self, what: &str) {
            let at = self.at(what);
            self.down(at);
            self.up(at);
        }

        /// Over the letters of a word without letting go.
        fn draw(&self, word: &str, shot: bool) {
            let at: Vec<LogicalPosition> = word.chars().map(|c| self.at(&c.to_string())).collect();
            self.down(at[0]);
            let mut last = at[0];
            for p in &at[1..] {
                for i in 1..=8 {
                    let k = i as f32 / 8.0;
                    last = LogicalPosition::new(p.x * k + (1.0 - k) * (last.x), p.y * k + (1.0 - k) * last.y);
                    self.window.dispatch_event(WindowEvent::PointerMoved { position: last });
                    self.wait(8);
                }
            }
            if shot {
                self.wait(120);
                self.window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(last.x + 1.0, last.y) });
                self.shot("phone-stroke");
            }
            self.up(last);
        }

        fn said(&self) -> String {
            self.said.borrow_mut().drain(..).collect::<Vec<_>>().join("; ")
        }

        fn picture(&self, name: &str) {
            if std::env::var_os("FAVOR_PREVIEW_DIR").is_none() {
                return;
            }
            self.wait(250);
            self.shot(name);
        }

        fn shot(&self, name: &str) {
            let Some(dir) = std::env::var_os("FAVOR_PREVIEW_DIR") else { return };
            self.wait(25);
            let (w, h) = (self.size.0 as u32, self.size.1 as u32);
            let mut pixels = vec![Rgb8Pixel::default(); (w * h) as usize];
            self.window.request_redraw();
            self.window.draw_if_needed(|r| {
                r.render(&mut pixels, w as usize);
            });
            let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            image::save_buffer(std::path::Path::new(&dir).join(format!("{name}.png")), &bytes, w, h, image::ColorType::Rgb8).unwrap();
        }
    }

    /// One test: Slint has one platform for the process.
    #[test]
    fn a_finger_types() {
        let mut h = Hand::new();
        h.layout("us");
        h.picture("us");
        h.tap("q");
        assert_eq!(h.said(), "key 16");
        h.tap("shift");
        h.tap("q");
        h.tap("w");
        assert_eq!(h.said(), "key 16 shift; key 17", "a capital is for one letter");
        h.wait(400);
        h.tap("shift");
        h.tap("shift");
        h.tap("q");
        h.tap("w");
        h.tap("enter");
        assert_eq!(h.said(), "key 16 shift; key 17 shift; key 28", "caps lock is for letters");
        h.wait(400);
        h.tap("shift");

        // Let go without sliding: the digit. Slid to the right: the next letter.
        let e = h.at("e");
        h.down(e);
        h.wait(360);
        h.picture("us-long");
        h.up(e);
        assert_eq!(h.said(), "type 3");
        h.down(e);
        h.wait(360);
        h.up(LogicalPosition::new(e.x + 50.0, e.y));
        assert_eq!(h.said(), "type è");

        // Along the space bar the cursor goes.
        let space = h.at(" ");
        h.down(space);
        h.window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(space.x + 45.0, space.y) });
        h.up(LogicalPosition::new(space.x + 45.0, space.y));
        assert_eq!(h.said(), "key 106; key 106");

        // From backspace to the left: word after word.
        let erase = h.at("backspace");
        h.down(erase);
        h.window.dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(erase.x - 75.0, erase.y) });
        h.up(LogicalPosition::new(erase.x - 75.0, erase.y));
        assert_eq!(h.said(), "key 14; key 14 ctrl; key 14 ctrl");
        h.down(erase);
        h.wait(600);
        h.up(erase);
        assert!(h.said().matches("key 14").count() >= 3, "held it goes on");

        // Sentences: a capital first, two spaces end it.
        h.board.borrow_mut().set_field(Field::Text, true);
        h.tap("h");
        h.tap("i");
        h.tap(" ");
        h.tap(" ");
        h.tap("y");
        assert_eq!(h.said(), "key 35 shift; key 23; key 57; key 14; type .; key 57; key 21 shift");
        h.board.borrow_mut().set_field(Field::Plain, false);
        h.tap("h");
        h.tap(" ");
        h.tap(" ");
        assert_eq!(h.said(), "key 35; key 57; key 57", "an address is left alone");

        // Symbols, and back to the letters after a space.
        h.tap("?123");
        h.picture("symbols");
        h.tap("@");
        h.tap(" ");
        assert_eq!(h.said(), "type @; key 57");
        assert_eq!(h.ui.get_page(), layouts::LETTERS);
        h.tap("?123");
        h.tap("=\\<");
        h.picture("more");
        h.board.borrow_mut().set_field(Field::Number, false);
        h.picture("numbers");
        h.tap("7");
        assert_eq!(h.said(), "type 7");
        h.board.borrow_mut().set_field(Field::Plain, false);

        h.tap("globe");
        assert_eq!(h.said(), "layout next");
        h.layout("ua");
        h.picture("ua");
        h.tap("і");
        assert_eq!(h.said(), "key 31");
        h.board.borrow_mut().show(layouts::EMOJI);
        h.picture("emoji");
        h.board.borrow_mut().show(layouts::LETTERS);
        h.ui.set_tools_open(true);
        h.layout("ru");
        h.picture("ru-tools");
        h.size(400.0);
        h.picture("phone-tools");
        h.ui.set_tools_open(false);
        h.picture("phone");
        h.board.borrow_mut().show(layouts::EMOJI);
        h.picture("phone-emoji");
        h.board.borrow_mut().show(layouts::SYMBOLS);
        h.picture("phone-symbols");
        // Words: the strip offers them, a space puts a slip right, backspace takes that back.
        h.layout("us");
        h.size(400.0);
        h.board.borrow_mut().set_words(true, true, true);
        h.board.borrow_mut().set_field(Field::Text, false);
        h.wait(300);
        let strip = |h: &Hand| h.ui.get_suggestions().iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for c in ["t", "h", "s", "i"] {
            h.tap(c);
        }
        assert_eq!((strip(&h)[0].as_str(), strip(&h)[1].as_str(), h.ui.get_corrects()), ("thsi", "this", true));
        h.picture("phone-words");
        h.said();
        h.tap(" ");
        assert_eq!(h.said(), "word thsi\tthis; key 57");
        assert!(strip(&h).is_empty());
        h.tap("backspace");
        assert_eq!(h.said(), "word-back this\tthsi\t32");
        h.tap("backspace");
        assert_eq!(h.said(), "key 14");
        assert!(!h.ui.get_corrects(), "the person has insisted on it");
        h.tap(" ");
        assert_eq!(h.said(), "key 57");

        // One of the words is touched: the next letter begins a new word.
        for c in ["k", "e", "y", "b"] {
            h.tap(c);
        }
        h.said();
        let i = strip(&h).iter().position(|w| w == "keyboard").unwrap();
        assert_eq!(strip(&h)[1], "keyb", "nothing is corrected: what was typed stays in the middle");
        h.picture("phone-offer");
        let place = LogicalPosition::new(48.0 + (400.0 - 96.0) * (i as f32 + 0.5) / 3.0, 23.0);
        h.down(place);
        h.up(place);
        assert_eq!(h.said(), "word keyb\tkeyboard");
        h.tap("a");
        assert_eq!(h.said(), "key 57; key 30");
        // A word in one stroke, and one after it: a space comes between them.
        h.wait(550);
        h.board.borrow_mut().cursor_moved();
        h.said();
        h.draw("hello", false);
        assert_eq!(h.said(), "word-new 0 hello");
        assert_eq!(strip(&h)[1], "hello");
        h.draw("world", true);
        assert_eq!(h.said(), "word-new 1 world");
        h.tap("backspace");
        assert_eq!(h.said(), "word-erase world", "it goes as it came");
        h.draw("world", false);
        h.tap("a");
        assert_eq!(h.said(), "word-new 0 world; key 57; key 30");
        h.tap(" ");
        // The sentence ends: the next one has a capital.
        h.tap(".");
        h.wait(550);
        h.said();
        h.draw("this", false);
        assert_eq!(h.said(), "word-new 1 This");
        h.wait(1200);
        assert_eq!((h.ui.get_trail_w(), h.ui.get_drawn().as_str()), (0.0, ""), "the line is gone");
        // Where words are not known a finger only slides from key to key.
        h.board.borrow_mut().set_field(Field::Password, false);
        h.draw("hello", false);
        assert_eq!(h.said(), "key 24", "the letter it was lifted from");
        let (a, up) = (h.at("a"), h.at("shift"));
        h.down(a);
        h.up(LogicalPosition::new(a.x, a.y + 30.0));
        assert_eq!(h.said(), "key 30", "a little past the edge is still this key");
        h.down(a);
        h.up(up);
        assert_eq!(h.said(), "", "and there no letter is");
        h.size(1280.0);
        let a = h.at("a");
        h.down(a);
        h.up(h.at("k"));
        assert_eq!(h.said(), "", "a wide board drops it");
        h.size(400.0);
        h.board.borrow_mut().set_field(Field::Text, false);

        // Moved, into a word: nothing is known of it.
        h.board.borrow_mut().cursor_moved();
        assert!(strip(&h).is_empty());
        h.tap("backspace");
        h.tap("a");
        assert!(strip(&h).is_empty());
        h.tap(" ");
        h.board.borrow_mut().set_field(Field::Password, false);
        for c in ["t", "h", "s", "i", " "] {
            h.tap(c);
        }
        assert!(strip(&h).is_empty(), "a password is no word");
        assert!(!h.said().contains("word"));
        h.board.borrow_mut().set_field(Field::Text, false);
        h.layout("ru");
        h.size(1280.0);
        h.wait(300);
        for c in ["п", "р", "е", "в", "е", "т"] {
            h.tap(c);
        }
        assert_eq!(strip(&h)[..2], ["привет".to_string(), "превет".to_string()]);
        h.picture("words");
        h.board.borrow_mut().set_field(Field::Plain, false);
        h.ui.global::<crate::Theme>().set_dark(false);
        h.size(1280.0);
        h.layout("de");
        h.board.borrow_mut().show(layouts::LETTERS);
        h.picture("light");
    }
}
