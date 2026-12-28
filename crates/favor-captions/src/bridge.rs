//! `favor-captions --bridge`: the page in Settings talks to this process. Settings runs as the
//! system; the models, the choices and the saved text are the person's, so is this process.
//! JSON, one object a line: orders come in, what the page shows goes out. It ends with its input.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use favor_captions::models::{self, MODELS};
use favor_captions::prefs::{self, CaptionsConfig};
use favor_captions::service::{self, Status, Trouble};
use favor_captions::{engine, page};
use favor_config::{tr, Settings};

/// What Whisper understands, of the languages of the system.
const SPOKEN: &str = " af ar az be bg bn bs ca cs da de el en es et fa fi fr gl he hi hr hu hy id is it ja ka kk ko lt lv mk ms nl no pl pt ro ru sk sl sq sr sv sw ta th tl tr uk ur uz vi zh ";

fn languages() -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str)> = Vec::new();
    for l in favor_ui::languages() {
        let base = l.code.split(['_', '-']).next().unwrap_or(l.code);
        let code = if base == "nb" { "no" } else { base };
        if SPOKEN.contains(&format!(" {code} ")) && !out.iter().any(|(c, _)| c == code) {
            out.push((code.to_string(), l.native));
        }
    }
    out
}

fn megabytes(b: u64) -> String {
    tr!("{} МБ", "{} MB", "{} МБ", b.div_ceil(1_000_000))
}

fn trouble_text(s: &Status) -> String {
    match s.trouble {
        Trouble::None => String::new(),
        Trouble::NoSound => tr!("Не удаётся получить звук компьютера. Попытки продолжаются.", "The sound of this computer cannot be taken. It is tried again and again.", "Не вдається отримати звук комп'ютера. Спроби тривають."),
        Trouble::Engine if s.detail.is_empty() => tr!("Модель речи больше не найдена.", "The speech model is not there any more.", "Модель мовлення більше не знайдено."),
        Trouble::Engine => tr!("Распознавание не работает: {}", "The recognition does not work: {}", "Розпізнавання не працює: {}", s.detail),
        Trouble::Slow => tr!(
            "Компьютер не успевает за речью, часть слов пропущена. Выберите модель быстрее.",
            "This computer cannot keep up with the speech, some words are left out. Choose a quicker model.",
            "Комп'ютер не встигає за мовленням, частину слів пропущено. Виберіть швидшу модель."
        ),
    }
}

/// Shown on the page; the rest is in the saved file.
const SEEN: usize = 40;

/// Starts the listening on its own, so it goes on when Settings are closed.
pub fn start(dir: &Path) -> bool {
    use std::os::unix::process::CommandExt;
    let Ok(me) = std::env::current_exe() else { return false };
    let mut c = Command::new(me);
    c.arg("--strip").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).process_group(0);
    let Ok(mut child) = c.spawn() else { return false };
    let until = Instant::now() + Duration::from_secs(5);
    let mut on = false;
    while !on && Instant::now() < until && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(50));
        on = service::status(dir).is_some();
    }
    std::thread::spawn(move || child.wait());
    on
}

fn documents(home: &Path) -> PathBuf {
    let text = std::fs::read_to_string(home.join(".config/user-dirs.dirs")).unwrap_or_default();
    let set = text.lines().find_map(|l| l.trim().strip_prefix("XDG_DOCUMENTS_DIR=\"$HOME/")?.strip_suffix('"')).filter(|d| !d.is_empty());
    home.join(set.unwrap_or("Documents"))
}

enum Event {
    Order(page::Order),
    /// Settings are closed.
    End,
    Progress(f32),
    Fetched(usize, Result<(), models::Problem>),
    Switched(bool),
    Status(Option<Status>),
    Saved(std::io::Result<PathBuf>),
}

struct Bridge {
    home: PathBuf,
    dir: PathBuf,
    prefs: CaptionsConfig,
    /// The choices changed and are not on the disk yet.
    unsaved: bool,
    languages: Vec<(String, &'static str)>,
    fetching: Option<(usize, f32, Arc<AtomicBool>)>,
    starting: bool,
    running: bool,
    /// The last answer of the listening, for saving after it was turned off.
    last: Option<Status>,
    trouble: String,
    note: String,
    message: String,
    tx: Sender<Event>,
}

impl Bridge {
    fn choices(&self) -> page::Choices {
        let c = &self.prefs;
        page::Choices {
            language: self.languages.iter().position(|(code, _)| *code == c.source_lang).map_or(0, |i| i + 1),
            to_english: c.translate_to_english,
            letters: c.font_size,
            density: c.opacity_pct,
            lines: c.max_lines,
            at_top: c.position == "top",
        }
    }

    fn view(&self) -> page::View {
        let now = models::current(&self.home, &self.prefs.model_path);
        let used = now.as_deref().and_then(models::known);
        let engine = engine::find().is_some();
        let lines = self.last.as_ref().map(|s| &s.lines[..]).unwrap_or_default();
        page::View {
            engine,
            ready: engine && now.is_some(),
            running: self.running,
            starting: self.starting,
            can_translate: used.is_none_or(|i| MODELS[i].translates),
            note: self.note.clone(),
            message: self.message.clone(),
            trouble: self.trouble.clone(),
            heard: lines[lines.len().saturating_sub(SEEN)..].iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n"),
            models: MODELS
                .iter()
                .enumerate()
                .map(|(i, m)| page::Model {
                    size: megabytes(m.size),
                    present: models::present(&self.home, m),
                    chosen: used == Some(i),
                    progress: self.fetching.as_ref().filter(|f| f.0 == i).map_or(-1.0, |f| f.1),
                })
                .collect(),
        }
    }

    fn write_down(&mut self) {
        self.unsaved = false;
        self.message = if prefs::save(&self.home, &self.prefs).is_err() {
            tr!("Не удалось сохранить: диск заполнен или недоступен для записи.", "This could not be saved: the disk is full or cannot be written.", "Не вдалося зберегти: диск заповнений або недоступний для запису.")
        } else {
            String::new()
        };
    }

    fn use_model(&mut self, i: usize) {
        self.prefs.model_path = models::folder(&self.home).join(MODELS[i].file).to_string_lossy().into_owned();
        self.write_down();
    }

    fn fetch(&mut self, i: usize) {
        if self.fetching.is_some() {
            self.message = tr!("Одна модель уже загружается.", "One model is being fetched already.", "Одна модель уже завантажується.");
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        self.fetching = Some((i, 0.0, stop.clone()));
        self.message.clear();
        let (tx, home, m) = (self.tx.clone(), self.home.clone(), MODELS[i]);
        std::thread::spawn(move || {
            let mut last = 0;
            let r = models::fetch(&home, &m, &stop, |n| {
                let share = n * 100 / m.size;
                if share != last {
                    last = share;
                    let _ = tx.send(Event::Progress(share as f32 / 100.0));
                }
            });
            let _ = tx.send(Event::Fetched(i, r));
        });
    }

    fn order(&mut self, o: page::Order) {
        use page::Order::*;
        match o {
            Turn(on) => {
                self.starting = true;
                self.message.clear();
                self.note.clear();
                let (tx, d) = (self.tx.clone(), self.dir.clone());
                std::thread::spawn(move || {
                    let well = if on { start(&d) } else { service::stop(&d) || service::status(&d).is_none() };
                    let _ = tx.send(Event::Switched(well));
                    let _ = tx.send(Event::Status(service::status(&d)));
                });
            }
            Fetch(i) if i < MODELS.len() => self.fetch(i),
            Use(i) if i < MODELS.len() => self.use_model(i),
            Remove(i) if i < MODELS.len() => {
                if let Err(e) = models::remove(&self.home, &MODELS[i]) {
                    self.message = tr!("Модель не удалось удалить: {}", "The model could not be removed: {}", "Модель не вдалося видалити: {}", e);
                }
            }
            Fetch(_) | Use(_) | Remove(_) => {}
            Stop => {
                if let Some((_, _, stop)) = &self.fetching {
                    stop.store(true, Ordering::Relaxed);
                }
            }
            Choose(c) => {
                let p = &mut self.prefs;
                p.source_lang = c.language.checked_sub(1).and_then(|i| self.languages.get(i)).map_or("auto".to_string(), |l| l.0.clone());
                p.translate_to_english = c.to_english;
                p.font_size = c.letters.clamp(14, 48);
                p.opacity_pct = c.density.clamp(25, 95);
                p.max_lines = c.lines.clamp(1, 5);
                p.position = if c.at_top { "top" } else { "bottom" }.into();
                self.unsaved = true;
            }
            Save => {
                let Some(lines) = self.last.as_ref().map(|s| s.lines.clone()).filter(|l| !l.is_empty()) else { return };
                let t = favor_ui::clock::now("");
                let name = format!("{} {:04}-{:02}-{:02}", tr!("Субтитры", "Captions", "Субтитри"), t.year, t.month, t.day);
                let (tx, to) = (self.tx.clone(), documents(&self.home));
                std::thread::spawn(move || tx.send(Event::Saved(service::save_srt(&to, &name, &lines))));
            }
        }
    }

    fn take(&mut self, e: Event) {
        match e {
            Event::Order(o) => self.order(o),
            Event::Progress(share) => {
                if let Some(f) = &mut self.fetching {
                    f.1 = share;
                }
            }
            Event::Fetched(i, r) => {
                self.fetching = None;
                if r.is_ok() {
                    self.use_model(i);
                }
                self.message = match r {
                    Ok(()) => return,
                    Err(models::Problem::Stopped) => String::new(),
                Err(models::Problem::NoSpace) => tr!("На диске не хватает места для модели.", "There is not enough space on the disk for the model.", "На диску не вистачає місця для моделі."),
                    Err(models::Problem::NotFetched) => tr!("Модель не загрузилась. Проверьте подключение к интернету.", "The model could not be fetched. Check the internet connection.", "Модель не завантажилася. Перевірте підключення до інтернету."),
                    Err(models::Problem::Wrong) => tr!("Пришёл не тот файл, он удалён. Попробуйте позже.", "The file that came is not the right one and was removed. Try again later.", "Надійшов не той файл, його видалено. Спробуйте пізніше."),
                    Err(models::Problem::Disk(e)) => tr!("Модель не удалось сохранить: {}", "The model could not be saved: {}", "Модель не вдалося зберегти: {}", e),
                };
            }
            Event::Switched(well) => {
                self.starting = false;
                if !well {
                    self.message = tr!("Не удалось переключить субтитры.", "The captions could not be turned on or off.", "Не вдалося перемкнути субтитри.");
                }
            }
            Event::Status(s) => {
                self.running = s.is_some();
                self.trouble = s.as_ref().map(trouble_text).unwrap_or_default();
                // After turning off the text stays, so it can still be saved.
                self.last = s.or(self.last.take());
            }
            Event::Saved(Ok(p)) => {
                self.message.clear();
                self.note = tr!("Сохранено: {}", "Saved: {}", "Збережено: {}", p.display());
            }
            Event::Saved(Err(e)) => self.message = tr!("Не удалось сохранить: {}", "This could not be saved: {}", "Не вдалося зберегти: {}", e),
            Event::End => {}
        }
    }
}

fn say(m: &page::News) -> bool {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(&mut out, m).is_ok() && out.write_all(b"\n").is_ok() && out.flush().is_ok()
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let home = favor_config::user_home();
    let dir = service::runtime_dir()?;
    let (tx, rx) = channel();
    let t = tx.clone();
    std::thread::spawn(move || {
        for l in std::io::stdin().lock().lines() {
            let Ok(l) = l else { break };
            match serde_json::from_str(&l) {
                Ok(o) => drop(t.send(Event::Order(o))),
                Err(e) => eprintln!("favor-captions: {e}"),
            }
        }
        let _ = t.send(Event::End);
    });
    let (t, d) = (tx.clone(), dir.clone());
    std::thread::spawn(move || {
        let mut before = None;
        loop {
            let now = service::status(&d);
            if before.as_ref() != Some(&now) {
                before = Some(now.clone());
                if t.send(Event::Status(now)).is_err() {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
    let prefs = prefs::load(&home, &Settings::load(&favor_config::favor_root()).captions);
    let mut b = Bridge {
        home,
        dir,
        prefs,
        unsaved: false,
        languages: languages(),
        fetching: None,
        starting: false,
        running: false,
        last: None,
        trouble: String::new(),
        note: String::new(),
        message: String::new(),
        tx,
    };
    let names = std::iter::once(tr!("Определять самому", "Find out by itself", "Визначати самостійно")).chain(b.languages.iter().map(|(_, n)| n.to_string())).collect();
    say(&page::News::Hello { licence: models::LICENCE.into(), languages: names, choices: b.choices() });
    let mut shown = None;
    loop {
        let view = b.view();
        if shown.as_ref() != Some(&view) {
            if !say(&page::News::View(view.clone())) {
                break;
            }
            shown = Some(view);
        }
        // A slider moves through many values: the last one is written.
        match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(Event::End) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(e) => b.take(e),
            Err(RecvTimeoutError::Timeout) if b.unsaved => b.write_down(),
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    if b.unsaved {
        b.write_down();
    }
    if let Some((_, _, stop)) = &b.fetching {
        stop.store(true, Ordering::Relaxed);
        // The thread removes the half of the file.
        std::thread::sleep(Duration::from_millis(400));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_are_offered_once() {
        let l = languages();
        assert!(l.len() > 25);
        for code in ["uk", "ru", "en", "de", "zh", "pt"] {
            assert_eq!(l.iter().filter(|(c, _)| c == code).count(), 1, "{code}");
        }
    }

    #[test]
    fn a_transcript_goes_into_the_documents() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(documents(t.path()), t.path().join("Documents"));
        std::fs::create_dir_all(t.path().join(".config")).unwrap();
        std::fs::write(t.path().join(".config/user-dirs.dirs"), "XDG_DOCUMENTS_DIR=\"$HOME/Мои документы\"\n").unwrap();
        assert_eq!(documents(t.path()), t.path().join("Мои документы"));
    }
}
