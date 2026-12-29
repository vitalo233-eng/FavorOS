//! The word that is being typed: what the strip offers for it, what a space makes of it, and how
//! that is taken back. The rules are those of `InputLogic.java` and `SuggestionStripLayoutHelper.java`
//! of LatinIME, Copyright (C) 2013 The Android Open Source Project, Apache License 2.0.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

use crate::glide::{self, Stroke};
use crate::words::{offer, Keys, Offer, Point, Words};

/// Words of one's own that are kept, the newest first.
const OWN: usize = 1000;

fn list_of(layout: &str) -> &str {
    match layout {
        "" | "us" => "en",
        "gb" => "en_GB",
        "ua" => "uk",
        "at" | "ch" => "de",
        "latam" => "es",
        "be" => "fr",
        "br" => "pt_BR",
        "cz" => "cs",
        "si" => "sl",
        "rs" => "sr",
        "gr" => "el",
        "il" => "he",
        "se" => "sv",
        "dk" => "da",
        s => s,
    }
}

fn folder() -> PathBuf {
    if cfg!(test) { concat!(env!("CARGO_MANIFEST_DIR"), "/words").into() } else { "/usr/share/favoros/words".into() }
}

fn own_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state/favor/keyboard-words"))
}

/// What was put in for a word, until the next key.
struct Corrected {
    typed: Vec<Point>,
    word: String,
    /// The space or the sign after it.
    by: char,
}

#[derive(Default)]
pub struct Typing {
    pub keys: Keys,
    lang: String,
    words: Option<Words>,
    coming: Option<Receiver<Option<Words>>>,
    own: Vec<String>,
    own_words: Option<Words>,
    show: bool,
    correct: bool,
    glide: bool,
    text: bool,
    word: Vec<Point>,
    /// The cursor stands in a word whose beginning is not known.
    lost: bool,
    offer: Offer,
    /// A word was taken from the strip or drawn: a letter after it begins a new one.
    taken: bool,
    /// The word was drawn in one stroke, and nothing has followed it.
    drawn: bool,
    corrected: Option<Corrected>,
    /// The word before the one space that was just typed.
    before: Option<Vec<Point>>,
}

fn string(word: &[Point]) -> String {
    word.iter().map(|p| p.ch).collect()
}

impl Typing {
    pub fn allow(&mut self, show: bool, correct: bool, glide: bool) {
        (self.show, self.correct, self.glide) = (show, correct, glide);
        self.load();
        self.moved(false);
    }

    pub fn speak(&mut self, layout: &str) {
        let lang = list_of(layout);
        if lang != self.lang {
            self.lang = lang.to_string();
            (self.words, self.coming) = (None, None);
            self.moved(false);
            self.load();
        }
    }

    pub fn in_text(&mut self, text: bool) {
        self.text = text;
        self.moved(false);
        self.load();
    }

    fn is_on(&self) -> bool {
        self.text && (self.show || self.correct || self.glide)
    }

    /// The list is read aside, while the keyboard is still on its way.
    fn load(&mut self) {
        if !self.is_on() || self.words.is_some() || self.coming.is_some() || self.lang.contains(['/', '.']) {
            return;
        }
        let (send, receive) = channel();
        let (path, lang) = (folder().join(format!("{}.gz", self.lang)), self.lang.clone());
        std::thread::spawn(move || {
            let _ = send.send(std::fs::read(path).ok().and_then(|p| Words::read(&p, &lang)));
        });
        self.coming = Some(receive);
        if self.own_words.is_none() {
            self.own = own_path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| t.lines().map(String::from).collect()).unwrap_or_default();
            self.own_words = Some(Words::own(&self.own));
        }
    }

    /// The person insists on this word: it is known from now on.
    fn learn(&mut self, word: String) {
        if word.chars().count() < 2 || self.own.contains(&word) {
            return;
        }
        self.own.insert(0, word);
        self.own.truncate(OWN);
        self.own_words = Some(Words::own(&self.own));
        let Some(path) = own_path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path) {
            let _ = f.write_all((self.own.join("\n") + "\n").as_bytes());
        }
    }

    fn receive(&mut self) {
        if let Some(words) = self.coming.as_ref().and_then(|c| c.try_recv().ok()) {
            (self.words, self.coming) = (words, None);
        }
    }

    pub fn can_draw(&mut self) -> bool {
        self.receive();
        self.text && self.glide && self.words.is_some()
    }

    /// A stroke begins: the word before it is over. A single letter is put right, since those are
    /// tapped even by who draws all other words; a longer one was tapped because no list has it.
    pub fn begins_stroke(&mut self) -> Option<String> {
        let line = if self.word.len() == 1 { self.ended(' ') } else { None };
        self.moved(false);
        line
    }

    /// The stroke so far: the word it stands for and others beside it, with `shift` as on the keys.
    pub fn draw(&mut self, stroke: &Stroke, shift: i32) -> Option<String> {
        self.moved(false);
        let mut found: Vec<_> = self.words.iter().chain(&self.own_words).flat_map(|w| glide::find(w, &stroke.points, &self.keys)).collect();
        found.sort_by(|a, b| b.score.total_cmp(&a.score));
        let mut words: Vec<String> = Vec::new();
        for f in found {
            let mut chars = f.text.chars();
            let word = match (shift, chars.next()) {
                (1, Some(c)) => c.to_uppercase().chain(chars).collect(),
                (2, _) => f.text.to_uppercase(),
                _ => f.text,
            };
            if !words.contains(&word) {
                words.push(word);
            }
        }
        if words.is_empty() {
            return None;
        }
        let first = words.remove(0);
        self.word = first.chars().map(|ch| Point { ch, at: None }).collect();
        self.offer = Offer { words, correct: false };
        (self.drawn, self.taken) = (true, true);
        Some(first)
    }

    pub fn is_drawn(&self) -> bool {
        self.drawn
    }

    /// Backspace right after a stroke: the whole word goes.
    pub fn undraw(&mut self) -> Option<String> {
        let line = self.drawn.then(|| format!("word-erase {}", string(&self.word)));
        if line.is_some() {
            self.moved(false);
        }
        line
    }

    fn look(&mut self) {
        self.drawn = false;
        self.offer = Offer::default();
        if !self.is_on() || self.lost || self.word.is_empty() {
            return;
        }
        self.receive();
        // Without a list of the language nothing says what a slip is.
        let Some(words) = &self.words else { return };
        let lists: Vec<&Words> = std::iter::once(words).chain(&self.own_words).collect();
        self.offer = offer(&self.word, &self.keys, &lists);
        self.offer.correct &= self.correct;
    }

    /// Whether `c` goes on with the word.
    pub fn belongs(&self, c: char) -> bool {
        c.is_alphabetic() || (matches!(c, '\'' | '’' | '-') && !self.word.is_empty())
    }

    pub fn wants_space(&mut self, before: &str) -> bool {
        let wants = std::mem::take(&mut self.taken) && !before.starts_with(['\'', '’', '-']);
        if wants {
            self.word.clear();
        }
        wants
    }

    pub fn typed(&mut self, p: Point) {
        (self.taken, self.corrected, self.before) = (false, None, None);
        if !self.lost {
            self.word.push(p);
        }
        self.look();
    }

    pub fn erased(&mut self) {
        self.corrected = None;
        self.taken = false;
        if self.word.pop().is_none() {
            // Back over the space to the word before it, or into one that is not known.
            match self.before.take() {
                Some(word) => self.word = word,
                None => self.lost = true,
            }
        } else if self.word.is_empty() {
            self.before = None;
        }
        self.look();
    }

    /// The cursor is somewhere else; `inside`: maybe in the middle of a word.
    pub fn moved(&mut self, inside: bool) {
        self.word.clear();
        (self.lost, self.taken, self.corrected, self.before) = (inside, false, None, None);
        self.look();
    }

    /// The word is over. What to tell the compositor when it is corrected.
    pub fn ended(&mut self, by: char) -> Option<String> {
        let word = std::mem::take(&mut self.word);
        let offer = std::mem::take(&mut self.offer);
        (self.lost, self.taken, self.drawn, self.corrected, self.before) = (false, false, false, None, None);
        if offer.correct {
            let new = offer.words[0].clone();
            let line = format!("word {}\t{new}", string(&word));
            self.corrected = Some(Corrected { typed: word, word: new, by });
            return Some(line);
        }
        if by == ' ' && !word.is_empty() {
            self.before = Some(word);
        }
        None
    }

    pub fn can_undo(&self) -> bool {
        self.corrected.is_some()
    }

    /// Backspace right after a correction: the word as it was typed, which is not touched again.
    pub fn undo(&mut self) -> Option<String> {
        let c = self.corrected.take()?;
        let typed = string(&c.typed);
        let line = format!("word-back {}\t{typed}\t{}", c.word, c.by as u32);
        if c.by == ' ' {
            self.before = Some(c.typed);
        }
        self.learn(typed);
        Some(line)
    }

    pub fn corrects(&self) -> bool {
        self.offer.correct
    }

    /// Three places. In the middle what a space will leave: the word as typed, or its correction,
    /// and then what was typed is on the left.
    pub fn strip(&self) -> Vec<String> {
        if !self.show || (self.offer.words.is_empty()) {
            return Vec::new();
        }
        let typed = string(&self.word);
        let get = |i: usize| self.offer.words.get(i).cloned().unwrap_or_default();
        if self.offer.correct { vec![typed, get(0), get(1)] } else { vec![get(0), typed, get(1)] }
    }

    /// A word of the strip takes the place of the typed one.
    pub fn take(&mut self, i: usize) -> Option<String> {
        let new = self.strip().get(i).filter(|w| !w.is_empty())?.clone();
        let typed = string(&self.word);
        self.moved(false);
        self.taken = true;
        if new == typed {
            self.learn(typed);
            return None;
        }
        Some(format!("word {typed}\t{new}"))
    }
}
