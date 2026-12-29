//! What the cards say. Everything comes from the computer; a card without data says so.

use std::path::PathBuf;

use favor_config::tr;
use favor_ui::clock;

use crate::{collect_batteries, collect_system_pulse, cpu_percent, cpu_temperature, parse_cpu_times, WidgetsConfig};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Line {
    pub title: String,
    pub detail: String,
    pub value: String,
    /// -1: no bar.
    pub percent: i32,
    /// 0 normal, 1 good, 2 bad.
    pub tone: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Card {
    pub kind: &'static str,
    pub title: String,
    pub big: String,
    pub note: String,
    pub bars: Vec<i32>,
    pub percent: i32,
    pub lines: Vec<Line>,
    pub empty: String,
}

impl Card {
    fn new(kind: &'static str, title: String) -> Self {
        Self { kind, title, big: String::new(), note: String::new(), bars: Vec::new(), percent: -1, lines: Vec::new(), empty: String::new() }
    }
}

/// Newest notes, read off the window's thread.
pub type NotesSlot = std::sync::Arc<std::sync::Mutex<Option<Vec<(String, String)>>>>;

pub fn read_notes() -> Vec<(String, String)> {
    let lib = favor_notes::Library::scan(&favor_notes::notes_dir(), None);
    lib.notes.iter().filter(|n| !n.is_empty()).take(4).map(|n| (n.display_title(), n.preview.clone())).collect()
}

pub fn spawn_notes_read(slot: &NotesSlot) {
    let slot = slot.clone();
    std::thread::spawn(move || {
        let notes = read_notes();
        if let Ok(mut g) = slot.lock() {
            *g = Some(notes);
        }
    });
}

pub const SLOTS: usize = 30;

pub struct Sampler {
    pub cfg: WidgetsConfig,
    pub notes: Vec<(String, String)>,
    pub power_dir: PathBuf,
    pub sys_dir: PathBuf,
    pub stat: PathBuf,
    prev: Option<(u64, u64)>,
    history: Vec<u8>,
    last_slow: i64,
    agenda: Card,
    batteries: Card,
}

impl Sampler {
    pub fn new(cfg: WidgetsConfig) -> Self {
        Self {
            cfg,
            notes: Vec::new(),
            power_dir: PathBuf::from("/sys/class/power_supply"),
            sys_dir: PathBuf::from("/sys"),
            stat: PathBuf::from("/proc/stat"),
            prev: None,
            history: Vec::new(),
            last_slow: i64::MIN,
            agenda: Card::new("agenda", String::new()),
            batteries: Card::new("batteries", String::new()),
        }
    }

    /// One look at the processor: the use since the last look is added to the graph.
    pub fn sample_cpu(&mut self) {
        let Some(now) = std::fs::read_to_string(&self.stat).ok().and_then(|s| parse_cpu_times(&s)) else { return };
        if let Some(p) = self.prev.and_then(|before| cpu_percent(before, now)) {
            self.history.push(p);
            if self.history.len() > SLOTS {
                self.history.remove(0);
            }
        }
        self.prev = Some(now);
    }

    pub fn have_cpu_history(&self) -> bool {
        !self.history.is_empty()
    }

    fn slow(&mut self, now: i64) {
        let lang = favor_config::i18n::lang();
        let h24 = favor_config::Settings::load(&favor_config::favor_root()).panel.clock_24h;
        let (day, _) = favor_calendar::local_at(now, "");
        let mut agenda = Card::new("agenda", tr!("Сегодня в календаре", "Today in Calendar", "Сьогодні в календарі"));
        let path = favor_calendar::CalendarStore::default_path();
        match favor_calendar::CalendarStore::load(&path, Some(&favor_calendar::CalendarStore::legacy_path(&favor_config::favor_root()))) {
            Ok(s) => {
                for o in s.on_day(day).into_iter().take(5) {
                    let value = if o.all_day { tr!("Весь день", "All day", "Увесь день") } else { clock_text(o.start_min, h24) };
                    agenda.lines.push(Line { title: o.title, detail: o.location, value, percent: -1, tone: 0 });
                }
                agenda.empty = tr!("Сегодня ничего не запланировано.", "Nothing planned for today.", "На сьогодні нічого не заплановано.");
            }
            Err(e) => agenda.empty = tr!("Календарь не прочитан: {}", "Calendar could not be read: {}", "Календар не прочитано: {}", e),
        }
        self.agenda = agenda;

        let mut bat = Card::new("batteries", tr!("Батареи", "Batteries", "Батареї"));
        for b in collect_batteries(&self.power_dir) {
            let value = if b.charging { format!("{}%  {}", b.percent, tr!("заряжается", "charging", "заряджається")) } else { format!("{}%", b.percent) };
            let tone = if b.charging { 1 } else if b.percent <= 20 { 2 } else { 0 };
            bat.lines.push(Line { title: b.name, detail: String::new(), value, percent: b.percent as i32, tone });
        }
        bat.empty = tr!("Батарей нет: компьютер работает от сети.", "No batteries: this computer runs on mains power.", "Батарей немає: комп'ютер працює від мережі.");
        self.batteries = bat;
        let _ = lang;
    }

    /// The cards that are switched on. The slow ones (events, batteries) are read again every 30 s.
    pub fn build(&mut self, now: i64) -> Vec<Card> {
        if self.last_slow == i64::MIN || now - self.last_slow >= 30 || now < self.last_slow {
            self.last_slow = now;
            self.slow(now);
        }
        let lang = favor_config::i18n::lang();
        let h24 = favor_config::Settings::load(&favor_config::favor_root()).panel.clock_24h;
        let mut out = Vec::new();
        if self.cfg.show_clock {
            let (day, minutes) = favor_calendar::local_at(now, "");
            let t = clock::DateTime { year: day.y, month: day.m, day: day.d, weekday: day.weekday(), hour: minutes / 60, minute: minutes % 60, second: 0 };
            let mut c = Card::new("clock", tr!("Сейчас", "Now", "Зараз"));
            c.big = clock::time_text(&t, h24, false);
            c.note = clock::full_date(&t, lang);
            out.push(c);
        }
        if self.cfg.show_agenda {
            out.push(self.agenda.clone());
        }
        if self.cfg.show_system_pulse {
            let mut c = Card::new("system", tr!("Система", "System", "Система"));
            match self.history.last() {
                Some(p) => {
                    c.big = tr!("Процессор {}%", "Processor {}%", "Процесор {}%", p);
                    c.bars = self.history.iter().map(|v| *v as i32).collect();
                }
                None => c.big = tr!("Процессор…", "Processor…", "Процесор…"),
            }
            let m = collect_system_pulse();
            c.lines.push(Line {
                title: tr!("Память: {} из {} ГБ", "Memory: {} of {} GB", "Пам'ять: {} з {} ГБ", favor_config::i18n::decimal(f64::from(m.mem_used_gb)), favor_config::i18n::decimal(f64::from(m.mem_total_gb))),
                detail: String::new(),
                value: format!("{}%", m.mem_pct),
                percent: m.mem_pct as i32,
                tone: if m.mem_pct > 90 { 2 } else { 0 },
            });
            if let Some(t) = cpu_temperature(&self.sys_dir) {
                c.note = tr!("Температура процессора: {:.0} °C", "Processor temperature: {:.0} °C", "Температура процесора: {:.0} °C", t);
            }
            out.push(c);
        }
        if self.cfg.show_batteries {
            out.push(self.batteries.clone());
        }
        if self.cfg.show_notes {
            let mut c = Card::new("notes", tr!("Заметки", "Notes", "Нотатки"));
            for (t, d) in &self.notes {
                c.lines.push(Line { title: t.clone(), detail: d.clone(), value: String::new(), percent: -1, tone: 0 });
            }
            c.empty = tr!("Заметок пока нет.", "No notes yet.", "Нотаток ще немає.");
            out.push(c);
        }
        out
    }
}

/// The cards for another program: `card`, kind, words when empty; then `row`, title, detail, value,
/// percent for each line of it.
pub fn said(cards: &[Card]) -> String {
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    let mut out = String::new();
    for c in cards {
        out += &format!("card\t{}\t{}\n", c.kind, clean(&c.empty));
        for l in &c.lines {
            out += &format!("row\t{}\t{}\t{}\t{}\n", clean(&l.title), clean(&l.detail), clean(&l.value), l.percent);
        }
    }
    out
}

fn clock_text(minutes: u32, h24: bool) -> String {
    let t = clock::DateTime { year: 2000, month: 1, day: 1, weekday: 5, hour: minutes / 60, minute: minutes % 60, second: 0 };
    clock::time_text(&t, h24, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_follow_the_switches_and_say_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = WidgetsConfig::default();
        cfg.show_agenda = false;
        let mut s = Sampler::new(cfg);
        s.power_dir = dir.path().join("none");
        s.sys_dir = dir.path().to_path_buf();
        let stat = dir.path().join("stat");
        s.stat = stat.clone();
        std::fs::write(&stat, "cpu  100 0 100 700 100 0 0 0\n").unwrap();
        s.sample_cpu();
        assert!(!s.have_cpu_history(), "one sample is not a use");
        std::fs::write(&stat, "cpu  200 0 200 750 100 0 0 0\n").unwrap();
        s.sample_cpu();
        assert!(s.have_cpu_history());
        let cards = s.build(1_800_000_000);
        let kinds: Vec<_> = cards.iter().map(|c| c.kind).collect();
        assert_eq!(kinds, vec!["clock", "system", "batteries", "notes"]);
        let sys = &cards[1];
        assert!(sys.big.contains("80"), "{}", sys.big);
        assert_eq!(sys.note, "", "no sensor, no temperature");
        assert!(cards[2].lines.is_empty() && !cards[2].empty.is_empty());
        // The same minute and numbers give the same cards, so nothing is redrawn.
        assert_eq!(s.build(1_800_000_001)[0], cards[0]);
    }

    #[test]
    fn words_for_the_shell_keep_their_lines() {
        let mut c = Card::new("notes", "Notes".into());
        c.empty = "No notes yet.".into();
        c.lines.push(Line { title: "Milk\tand\nbread".into(), detail: String::new(), value: "8:00".into(), percent: -1, tone: 0 });
        assert_eq!(said(&[c]), "card\tnotes\tNo notes yet.\nrow\tMilk and bread\t\t8:00\t-1\n");
    }

    #[test]
    fn twelve_hour_times() {
        assert_eq!(clock_text(13 * 60 + 5, true), "13:05");
        assert!(clock_text(13 * 60 + 5, false).contains("PM") || clock_text(13 * 60 + 5, false).contains("1:05"));
    }
}
