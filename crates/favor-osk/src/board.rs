//! What a finger on the keys does: taps, long presses, the space bar that moves the text cursor,
//! backspace pulled to the left, capitals at the beginning of a sentence.

use std::cell::RefCell;
use std::rc::{Rc, Weak as RcWeak};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};

use crate::emoji::Emoji;
use crate::layouts::{self, Labels, Look};
use crate::{KeyCap, Osk};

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
    /// It did its work when it went down.
    Done,
}

struct Press {
    cap: KeyCap,
    /// Left edge, top and width of the key.
    place: (f32, f32, f32),
    from: f32,
    how: How,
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
            })
        });
        ui.set_tools(ModelRc::new(VecModel::from(layouts::tools())));
        let b = board.clone();
        ui.on_key_down(move |cap, x, y, w, at, _| b.borrow_mut().down(cap, (x, y, w), at));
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
            b.text(&t);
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
        self.show(self.page);
    }

    /// The field that is typed into, and whether a sentence begins there.
    pub fn set_field(&mut self, field: Field, sentence: bool) {
        if field != self.field {
            self.field = field;
            self.spaced = None;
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
        (self.say)(&line);
        if self.mods != [false; 3] {
            self.set_mods([false; 3]);
        }
        self.spaced = None;
    }

    fn text(&mut self, text: &str) {
        (self.say)(&format!("type {text}"));
        self.spaced = None;
        self.last = text.chars().last().unwrap_or(' ');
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

    pub fn down(&mut self, cap: KeyCap, place: (f32, f32, f32), at: f32) {
        self.timer.stop();
        let mut how = How::Tap;
        (self.say)(match cap.kind {
            layouts::LETTER | layouts::SYMBOL => "feel key",
            _ => "feel big-key",
        });
        match cap.kind {
            layouts::LETTER | layouts::SYMBOL => {
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_bubble(self.face(&cap));
                    ui.set_bubble_x(place.0 + place.2 / 2.0);
                    ui.set_bubble_y(place.1);
                }
                if !cap.alts.is_empty() {
                    self.after(LONG_PRESS, Board::offer);
                }
            }
            layouts::SHIFT => {
                let now = Instant::now();
                let twice = self.shift_tapped.replace(now).is_some_and(|t| now.duration_since(t) < DOUBLE_TAP);
                let next = if twice && self.shift != 2 { 2 } else { i32::from(self.shift == 0) };
                self.set_shift(next, false);
                how = How::Done;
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
        self.press = Some(Press { cap, place, from: at, how });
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
            How::Tap if p.cap.kind == layouts::SPACE && by.abs() > STEER_SLOP => {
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
                for _ in 0..more.abs() {
                    (self.say)(&format!("key {}", if more > 0 { RIGHT } else { LEFT }));
                }
            }
            How::Pull(done) => {
                let steps = (1.0 - by / WORD_STEP).max(0.0) as i32;
                let more = (steps - *done).max(0);
                *done = steps.max(*done);
                for _ in 0..more {
                    (self.say)(&format!("key {} ctrl", layouts::BACKSPACE));
                }
            }
            _ => {}
        }
    }

    pub fn up(&mut self) {
        self.timer.stop();
        let Some(p) = self.press.take() else { return };
        self.quiet();
        match (p.how, p.cap.kind) {
            (How::Alts { items, at, .. }, _) => {
                self.text(&items[at]);
                self.typed(p.cap.kind);
            }
            (How::Tap, layouts::LETTER) => {
                self.last = 'a';
                let code = p.cap.code;
                self.key(code, true);
                self.typed(layouts::LETTER);
            }
            (How::Tap, layouts::SYMBOL) => {
                self.text(&p.cap.label);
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
        self.press = None;
        self.quiet();
    }

    fn quiet(&mut self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_bubble("".into());
            ui.set_steering(false);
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
            (self.say)(&format!("key {SPACE}"));
            self.last = ' ';
            self.spaced = None;
            if self.shift == 0 {
                self.set_shift(1, true);
            }
        } else {
            let after_word = self.last.is_alphanumeric() && self.mods == [false; 3];
            self.key(SPACE, false);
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

        fn said(&self) -> String {
            self.said.borrow_mut().drain(..).collect::<Vec<_>>().join("; ")
        }

        fn picture(&self, name: &str) {
            let Some(dir) = std::env::var_os("FAVOR_PREVIEW_DIR") else { return };
            self.wait(250);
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
        h.ui.global::<crate::Theme>().set_dark(false);
        h.size(1280.0);
        h.layout("de");
        h.board.borrow_mut().show(layouts::LETTERS);
        h.picture("light");
    }
}
