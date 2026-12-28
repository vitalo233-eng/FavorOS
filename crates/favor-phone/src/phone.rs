//! The window with calls gone by, people and the keypad.

use std::cell::RefCell;

use favor_cell::contacts::{self, Book, Contact, Kind};
use favor_cell::{number, Answer, Ask, End, Failure, News, PastCall, Reply, Sim, State};
use favor_config::i18n::pick;
use favor_config::tr;

use super::*;
use view::Help;

#[derive(Default)]
struct Page {
    state: Option<State>,
    book: Book,
    past: Vec<PastCall>,
    /// The calls behind each line of the list.
    lines: Vec<Vec<u64>>,
    /// The person on the sheet.
    person: Contact,
    /// People of a file that wait for a yes.
    file: String,
}

thread_local! {
    static PAGE: RefCell<Page> = RefCell::default();
}

fn page<T>(f: impl FnOnce(&mut Page) -> T) -> T {
    PAGE.with(|p| f(&mut p.borrow_mut()))
}

pub fn window(settings: &Settings, arg: &str) -> Result<(), Failed> {
    // A file is read here: the window that runs already may stand in another folder.
    let arg = match std::fs::canonicalize(arg) {
        Ok(p) if !arg.is_empty() => p.to_string_lossy().into_owned(),
        _ => arg.to_string(),
    };
    let first = favor_ui::single::start(&run_dir(), "favor-phone", arg.as_bytes());
    if matches!(first, favor_ui::single::Start::Handed) {
        return Ok(());
    }
    favor_ui::prefer_software_renderer();
    let ui = PhoneWindow::new()?;
    favor_ui::init_app("favor-phone", &settings.locale.language);
    let t = ui.global::<Theme>();
    t.set_dark(settings.appearance.dark);
    t.set_accent(favor_ui::accent_color(settings.appearance.accent));
    t.set_animations(settings.appearance.animations);
    favor_ui::apply_accessibility!(t, settings);
    favor_ui::follow_settings!(ui, Theme);
    {
        let weak = ui.as_weak();
        favor_ui::on_back(move || {
            let Some(ui) = weak.upgrade() else { return false };
            let inside = ui.get_sheet() != PhoneSheet::None;
            if inside {
                close(&ui);
            }
            inside
        });
    }
    page(|p| p.book = Book::load(&contacts()));
    show_people(&ui);
    wire(&ui);
    ui.set_page(2);
    follow(&ui, heard);
    opened(&ui, &arg);
    if let favor_ui::single::Start::First(l, lock) = first {
        let weak = ui.as_weak();
        favor_ui::single::listen(l, move |m| {
            let m = String::from_utf8_lossy(&m).into_owned();
            let _ = weak.upgrade_in_event_loop(move |ui| opened(&ui, &m));
        });
        ui.run()?;
        drop(lock);
    } else {
        ui.run()?;
    }
    Ok(())
}

/// What the program was started with: a number to look at (never dialed by itself) or a file.
fn opened(ui: &PhoneWindow, arg: &str) {
    if arg.is_empty() {
        return;
    }
    if arg == "--calls" {
        ui.set_page(0);
        seen(ui);
    } else if arg == "--unlock" {
        ui.set_page(2);
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let s = favor_cell::state();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if let Ok(State { sim: sim @ (Sim::Pin { .. } | Sim::Puk { .. }), .. }) = s {
                    ask_pin(&ui, sim);
                }
            });
        });
    } else if let Some(n) = number_in(arg) {
        ui.set_page(2);
        typed(ui, n);
    } else if let Ok(text) = std::fs::read_to_string(arg) {
        let n = contacts::parse(&text).len();
        if n == 0 {
            return note(ui, Err(pick("В этом файле нет контактов", "There are no contacts in this file", "У цьому файлі немає контактів")));
        }
        page(|p| p.file = text);
        ui.set_take_count(n as i32);
        ui.set_sheet(PhoneSheet::Take);
    }
}

pub(crate) fn note(ui: &PhoneWindow, r: Result<&str, &str>) {
    ui.set_note_bad(r.is_err());
    ui.set_note(r.unwrap_or_else(|e| e).into());
}

fn done(ui: &PhoneWindow, a: Answer) {
    if let Err(f) = a {
        note(ui, Err(view::failure(f)));
    }
}

fn close(ui: &PhoneWindow) {
    if ui.get_sheet() == PhoneSheet::Code && ui.get_code_asks() {
        later(ui, Ask::EndCode, |_, _| {});
    }
    ui.set_sheet(PhoneSheet::None);
    ui.set_pin("".into());
    ui.set_puk_text("".into());
    ui.set_pin_bad("".into());
}

fn heard(ui: &PhoneWindow, n: Option<News>) {
    match n {
        None => {
            page(|p| p.state = None);
            state(ui);
        }
        Some(News::State(s)) => {
            // The first word of a connection: the list may be another one by now.
            let new = page(|p| p.state.replace(s).is_none());
            state(ui);
            if new {
                history(ui);
            }
        }
        Some(News::Calls(c)) => ui.set_calling(c.iter().any(|c| c.stage != favor_cell::Stage::Over)),
        Some(News::Missed(_) | News::Changed) => history(ui),
        Some(News::Message(_)) => {}
    }
}

pub(crate) fn state(ui: &PhoneWindow) {
    let s = page(|p| p.state.clone());
    let (mut words, help) = view::trouble(s.as_ref());
    if words.is_empty() && s.as_ref().is_some_and(|s| !s.calls) {
        words = pick("Этот модем не умеет звонить", "This modem cannot make calls", "Цей модем не вміє дзвонити");
    }
    ui.set_trouble(words.into());
    ui.set_trouble_action(view::help(help).into());
    ui.set_can_call(s.is_some_and(|s| s.present && s.calls));
}

fn history(ui: &PhoneWindow) {
    later(ui, Ask::History, |ui, a| {
        if let Ok(Reply::History(h)) = a {
            page(|p| p.past = h);
            show_recents(ui);
            if ui.get_page() == 0 {
                seen(ui);
            }
        }
    });
}

/// The missed ones are looked at.
fn seen(ui: &PhoneWindow) {
    if ui.window().is_visible() && ui.get_missed() > 0 {
        later(ui, Ask::SeenCalls, |ui, _| ui.set_missed(0));
    }
}

/// The newest first; one after another with the same number make one line.
pub(crate) fn show_recents(ui: &PhoneWindow) {
    let (now, h24) = (now(), h24());
    let rows = page(|p| {
        let mut past: Vec<&PastCall> = p.past.iter().collect();
        past.sort_by_key(|c| std::cmp::Reverse(c.at));
        let (mut rows, mut lines): (Vec<Recent>, Vec<Vec<u64>>) = (Vec::new(), Vec::new());
        let mut last: Option<(&str, &str, String)> = None;
        for c in past {
            let kind = match c.end {
                End::Outgoing | End::Unanswered => "out",
                End::Incoming => "in",
                End::Missed => "missed",
                End::Refused => "refused",
            };
            let day = view::day(c.at, now);
            if let (Some((n, k, d)), Some(row), Some(ids)) = (&last, rows.last_mut(), lines.last_mut()) {
                if *n == c.number && *k == kind && *d == day {
                    ids.push(c.id);
                    row.fresh |= !c.seen;
                    continue;
                }
            }
            let who = p.book.of(&c.number);
            let title = who.map_or_else(|| shown(&c.number), |w| w.name.clone());
            let how = match c.end {
                End::Missed => pick("Пропущенный", "Missed", "Пропущений").into(),
                End::Refused => pick("Отклонённый", "Declined", "Відхилений").into(),
                End::Unanswered => pick("Без ответа", "No answer", "Без відповіді").into(),
                End::Outgoing | End::Incoming => view::length(c.length),
            };
            rows.push(Recent {
                letters: who.map(|w| view::letters(&w.name)).unwrap_or_default().into(),
                tone: view::tone(&title),
                // Isolated: next to an Arabic or Hebrew word the groups of digits would change places.
                line: if who.is_some() { format!("{how} · \u{2066}{}\u{2069}", view::number(&c.number)) } else { how }.into(),
                title: title.into(),
                time: view::time(c.at, h24).into(),
                kind: kind.into(),
                fresh: c.end == End::Missed && !c.seen,
                head: if last.as_ref().is_some_and(|l| l.2 == day) { String::new() } else { day.clone() }.into(),
            });
            lines.push(vec![c.id]);
            last = Some((&c.number, kind, day));
        }
        for (r, l) in rows.iter_mut().zip(&lines).filter(|(_, l)| l.len() > 1) {
            r.title = format!("{} ({})", r.title, l.len()).into();
        }
        p.lines = lines;
        rows
    });
    ui.set_missed(rows.iter().filter(|r| r.fresh).count() as i32);
    ui.set_recents(list(rows));
}

fn shown(n: &str) -> String {
    if n.is_empty() { pick("Скрытый номер", "Hidden number", "Прихований номер").into() } else { view::number(n) }
}

fn row(c: &Contact) -> Person {
    Person {
        id: c.id.as_str().into(),
        letters: view::letters(&c.name).into(),
        tone: view::tone(&c.name),
        name: c.name.as_str().into(),
        line: c.phones.first().map(|p| view::number(&p.number)).unwrap_or_default().into(),
        starred: c.starred,
        head: "".into(),
    }
}

fn digits(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_digit() || *c == '+').collect()
}

fn fits(c: &Contact, words: &str) -> bool {
    let n = digits(words);
    let word = |w: &str| c.name.to_lowercase().split_whitespace().any(|p| p.starts_with(w));
    words.to_lowercase().split_whitespace().all(word) || (!n.is_empty() && c.phones.iter().any(|p| digits(&p.number).contains(&n)))
}

pub(crate) fn show_people(ui: &PhoneWindow) {
    let words = ui.get_looked_for().to_string();
    let rows = page(|p| {
        let mut rows: Vec<Person> = Vec::new();
        let mut put = |c: &Contact, head: &str, last: &mut String| {
            let mut r = row(c);
            if *last != head {
                r.head = head.into();
                *last = head.into();
            }
            rows.push(r);
        };
        let mut last = String::new();
        if words.trim().is_empty() {
            p.book.all.iter().filter(|c| c.starred).for_each(|c| put(c, pick("Избранные", "Favourites", "Обрані"), &mut last));
        }
        for c in p.book.all.iter().filter(|c| fits(c, &words)) {
            let first = c.name.chars().next().filter(|c| c.is_alphabetic()).map_or_else(|| "#".into(), |c| c.to_uppercase().to_string());
            put(c, &first, &mut last);
        }
        rows
    });
    ui.set_people(list(rows));
}

/// Names on the keys: 2 is ABC.
fn on_keys(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .filter_map(|c| {
            Some(match c {
                'a'..='c' => '2',
                'd'..='f' => '3',
                'g'..='i' => '4',
                'j'..='l' => '5',
                'm'..='o' => '6',
                'p'..='s' => '7',
                't'..='v' => '8',
                'w'..='z' => '9',
                '0'..='9' => c,
                _ => return None,
            })
        })
        .collect()
}

fn typed(ui: &PhoneWindow, n: String) {
    let guesses = page(|p| {
        let of = |c: &Contact| {
            let phone = c.phones.iter().find(|p| digits(&p.number).contains(&n)).or_else(|| c.phones.first().filter(|_| n.len() > 1 && c.name.split_whitespace().any(|w| on_keys(w).starts_with(&n))))?;
            Some(Person { line: view::number(&phone.number).into(), ..row(c) })
        };
        if n.len() < 2 { Vec::new() } else { p.book.all.iter().filter_map(of).take(2).collect() }
    });
    ui.set_guesses(list(guesses));
    ui.set_typed_shown(view::number(&n).into());
    ui.set_typed(n.into());
}

/// Dials, or asks the network when it is a code. The desktop shows the call.
fn dial(ui: &PhoneWindow, n: &str, sure: bool) {
    let Some(n) = number::clean(n) else { return note(ui, Err(view::failure(Failure::BadRequest))) };
    if number::is_code(&n) {
        return code(ui, n);
    }
    ui.set_calling(true);
    let help = n.clone();
    later(ui, Ask::Dial { number: n, sure }, move |ui, a| {
        // The news of the call comes by itself.
        match a {
            Ok(_) => typed(ui, String::new()),
            Err(f) => {
                ui.set_calling(false);
                if f == Failure::AskFirst {
                    ui.set_help_number(help.into());
                    ui.set_sheet(PhoneSheet::Help);
                } else {
                    note(ui, Err(view::failure(f)));
                }
            }
        }
    });
}

fn code(ui: &PhoneWindow, code: String) {
    ui.set_code_waits(true);
    ui.set_code_asks(false);
    ui.set_code_answer("".into());
    ui.set_sheet(PhoneSheet::Code);
    later(ui, Ask::Code { code }, |ui, a| {
        ui.set_code_waits(false);
        match a {
            Ok(Reply::Said { text, asks }) => {
                ui.set_code_asks(asks);
                ui.set_code_text(text.into());
            }
            Ok(_) => close(ui),
            Err(f) => ui.set_code_text(view::failure(f).into()),
        }
    });
}

fn kind(k: Kind) -> &'static str {
    match k {
        Kind::Mobile => pick("Мобильный", "Mobile", "Мобільний"),
        Kind::Home => pick("Домашний", "Home", "Домашній"),
        Kind::Work => pick("Рабочий", "Work", "Робочий"),
        Kind::Other => pick("Другой", "Other", "Інший"),
    }
}

/// The sheet of a person, or of a number nobody has.
fn show(ui: &PhoneWindow, c: Contact, line: String) {
    let known = !c.id.is_empty();
    let mut r = row(&c);
    r.line = line.into();
    ui.set_person(r);
    ui.set_known(known);
    ui.set_numbers(list(c.phones.iter().map(|p| Number { number: view::number(&p.number).into(), kind: if known { kind(p.kind) } else { "" }.into() }).collect()));
    ui.set_mail(c.mails.join(", ").into());
    ui.set_about(c.note.as_str().into());
    page(|p| p.person = c);
    ui.set_sheet(PhoneSheet::Person);
}

fn numbers(c: &Contact) -> ModelRc<Number> {
    list(c.phones.iter().map(|p| Number { number: p.number.as_str().into(), kind: kind(p.kind).into() }).collect())
}

fn edit(ui: &PhoneWindow, c: Contact) {
    ui.set_known(!c.id.is_empty());
    ui.set_edit_name(c.name.as_str().into());
    ui.set_edit_mail(c.mails.first().map(String::as_str).unwrap_or_default().into());
    ui.set_edit_note(c.note.as_str().into());
    ui.set_edit_numbers(numbers(&c));
    page(|p| p.person = c);
    ui.set_sheet(PhoneSheet::Edit);
}

fn save(ui: &PhoneWindow) -> bool {
    let r = page(|p| p.book.save(&contacts()));
    if let Err(e) = &r {
        eprintln!("favor-phone: contacts: {e}");
        note(ui, Err(view::failure(Failure::NotSaved)));
    }
    show_people(ui);
    show_recents(ui);
    r.is_ok()
}

fn wire(ui: &PhoneWindow) {
    macro_rules! on {
        ($name:ident, |$ui:ident $(, $a:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            ui.$name(move |$($a),*| { if let Some($ui) = weak.upgrade() { let $ui = &$ui; $body; } });
        }};
    }
    on!(on_leave, |ui| ui.hide().ok());
    on!(on_close_sheet, |ui| close(ui));
    on!(on_picked_page, |ui, i| if i == 0 { seen(ui) });
    on!(on_search, |ui, _t| show_people(ui));
    on!(on_key, |ui, k| {
        let mut n = ui.get_typed().to_string();
        n.push_str(&k);
        if k.chars().all(|c| c.is_ascii_digit() || "+*#".contains(c)) && (k != "+" || n.len() == 1) && n.len() <= 40 {
            typed(ui, n);
        }
    });
    on!(on_back_key, |ui| {
        let mut n = ui.get_typed().to_string();
        n.pop();
        typed(ui, n);
    });
    on!(on_clear_keys, |ui| typed(ui, String::new()));
    on!(on_dial, |ui| {
        let n = ui.get_typed().to_string();
        if n.is_empty() {
            // As phones do: the last number once more, first only shown.
            let last = page(|p| p.past.iter().filter(|c| matches!(c.end, End::Outgoing | End::Unanswered)).max_by_key(|c| c.at).map(|c| c.number.clone()));
            typed(ui, last.unwrap_or_default());
        } else if ui.get_can_call() && !ui.get_calling() {
            dial(ui, &n, false);
        }
    });
    on!(on_call_number, |ui, n| {
        close(ui);
        dial(ui, &n, false)
    });
    on!(on_help_yes, |ui| {
        close(ui);
        dial(ui, &ui.get_help_number(), true)
    });
    ui.on_write_number(|n| {
        if let Some(n) = number::clean(&n) {
            other(&["--messages", &n]);
        }
    });
    on!(on_open_recent, |ui, i| {
        let c = page(|p| {
            let id = p.lines.get(i as usize)?.first()?;
            let c = p.past.iter().find(|c| c.id == *id)?;
            let when = format!("{}, {}", view::day(c.at, now()), view::time(c.at, h24()));
            Some((p.book.of(&c.number).cloned().unwrap_or_else(|| Contact { name: shown(&c.number), phones: phones(&c.number), ..Contact::default() }), when))
        });
        if let Some((c, when)) = c {
            show(ui, c, when);
        }
    });
    on!(on_call_recent, |ui, i| {
        let n = page(|p| p.lines.get(i as usize).and_then(|l| p.past.iter().find(|c| Some(&c.id) == l.first())).map(|c| c.number.clone()));
        if let Some(n) = n.filter(|_| ui.get_can_call() && !ui.get_calling()) {
            dial(ui, &n, false);
        }
    });
    on!(on_clear_recents, |ui| {
        close(ui);
        let ids = page(|p| p.past.iter().map(|c| c.id).collect());
        later(ui, Ask::ForgetCalls { ids }, |ui, a| {
            done(ui, a);
            history(ui);
        });
    });
    on!(on_open_person, |ui, id| {
        if let Some(c) = page(|p| p.book.all.iter().find(|c| c.id == id.as_str()).cloned()) {
            show(ui, c, String::new());
        }
    });
    on!(on_new_person, |ui, n| {
        let mut c = Contact { phones: phones(&n), ..Contact::default() };
        if c.phones.is_empty() {
            c.phones.push(contacts::Phone::default());
        }
        edit(ui, c)
    });
    on!(on_edit, |ui| edit(ui, page(|p| p.person.clone())));
    on!(on_star, |ui| {
        let c = page(|p| {
            p.person.starred = !p.person.starred;
            p.book.put(p.person.clone());
            p.person.clone()
        });
        save(ui);
        show(ui, c, String::new())
    });
    on!(on_set_number, |_ui, i, n| page(|p| {
        if let Some(x) = p.person.phones.get_mut(i as usize) {
            x.number = n.to_string();
        }
    }));
    on!(on_next_kind, |ui, i| {
        page(|p| {
            if let Some(x) = p.person.phones.get_mut(i as usize) {
                x.kind = match x.kind {
                    Kind::Mobile => Kind::Home,
                    Kind::Home => Kind::Work,
                    Kind::Work => Kind::Other,
                    Kind::Other => Kind::Mobile,
                };
            }
        });
        ui.set_edit_numbers(page(|p| numbers(&p.person)))
    });
    on!(on_add_number, |ui| {
        page(|p| p.person.phones.push(contacts::Phone::default()));
        ui.set_edit_numbers(page(|p| numbers(&p.person)))
    });
    on!(on_save_person, |ui| {
        let (name, mail, about) = (ui.get_edit_name().trim().to_string(), ui.get_edit_mail().trim().to_string(), ui.get_edit_note().trim().to_string());
        page(|p| {
            let c = &mut p.person;
            c.phones.retain(|p| !p.number.trim().is_empty());
            (c.name, c.note) = (name, about);
            // The others are not shown and stay.
            if !c.mails.is_empty() {
                c.mails.remove(0);
            }
            if !mail.is_empty() {
                c.mails.insert(0, mail);
            }
            p.book.put(p.person.clone());
        });
        if save(ui) {
            close(ui);
        }
    });
    on!(on_delete_person, |ui| {
        page(|p| {
            let id = p.person.id.clone();
            p.book.remove(&id);
        });
        save(ui);
        close(ui)
    });
    on!(on_take_people, |ui| {
        let n = page(|p| {
            let text = std::mem::take(&mut p.file);
            p.book.take(&text)
        });
        if save(ui) {
            ui.set_page(1);
            let words = tr!("Добавлено контактов: {0}", "Contacts added: {0}", "Додано контактів: {0}", n);
            note(ui, Ok(&words));
        }
        close(ui)
    });
    on!(on_answer_code, |ui| code(ui, ui.get_code_answer().into()));
    on!(on_trouble_act, |ui| {
        let Some(s) = page(|p| p.state.clone()) else { return };
        match view::trouble(Some(&s)).1 {
            Help::TurnOn => later(ui, Ask::Set(favor_cell::Settings { radio: true, ..s.settings }), done),
            Help::Unlock => ask_pin(ui, s.sim),
            Help::None => {}
        }
    });
    on!(on_send_pin, |ui| {
        let (pin, puk) = (ui.get_pin().to_string(), ui.get_puk_text().trim().to_string());
        let what = if ui.get_puk() { Ask::Puk { puk, pin } } else { Ask::Pin { pin } };
        later(ui, what, |ui, a| match a {
            Ok(_) => close(ui),
            Err(f) => {
                ui.set_pin("".into());
                ui.set_pin_bad(if f == Failure::BadRequest { pick("PIN — от 4 до 8 цифр, PUK — 8 цифр", "A PIN has 4 to 8 digits, a PUK has 8", "PIN — від 4 до 8 цифр, PUK — 8 цифр") } else { view::failure(f) }.into());
                if let Ok(s) = favor_cell::state() {
                    tries(ui, s.sim);
                }
            }
        });
    });
}

fn phones(n: &str) -> Vec<contacts::Phone> {
    if n.is_empty() { vec![] } else { vec![contacts::Phone { number: n.into(), kind: Kind::Mobile }] }
}

fn tries(ui: &PhoneWindow, sim: Sim) {
    let left = match sim {
        Sim::Pin { tries } | Sim::Puk { tries } => tries,
        _ => None,
    };
    ui.set_puk(matches!(sim, Sim::Puk { .. }));
    let why = if matches!(sim, Sim::Puk { .. }) { pick("PIN ввели неверно слишком много раз. PUK-код написан на карточке от SIM или его скажет оператор.", "A wrong PIN was entered too many times. The PUK is on the card the SIM came with, or the operator tells it.", "PIN неправильно ввели забагато разів. PUK-код є на картці від SIM або його скаже оператор.") } else { "" };
    ui.set_pin_line([why, &view::tries(left)].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ").into());
}

fn ask_pin(ui: &PhoneWindow, sim: Sim) {
    ui.set_pin("".into());
    ui.set_pin_bad("".into());
    tries(ui, sim);
    ui.set_sheet(PhoneSheet::Pin);
}

/// Made-up content for pictures.
pub(crate) fn pretend(state: State, book: Book, past: Vec<PastCall>) {
    page(|p| (p.state, p.book, p.past) = (Some(state), book, past));
}

pub(crate) fn pretend_open(ui: &PhoneWindow, what: PhoneSheet) {
    let c = page(|p| p.book.all.iter().find(|c| c.phones.len() > 1).cloned()).unwrap_or_default();
    match what {
        PhoneSheet::Person => show(ui, c, String::new()),
        PhoneSheet::Edit => edit(ui, c),
        PhoneSheet::Pin => ask_pin(ui, Sim::Pin { tries: Some(3) }),
        s => ui.set_sheet(s),
    }
}

pub(crate) fn pretend_typed(ui: &PhoneWindow, n: &str) {
    typed(ui, n.into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_are_found_by_word_and_number() {
        let c = Contact { name: "Леся Українка".into(), phones: phones("+380 44 000-00-01"), ..Contact::default() };
        assert!(fits(&c, "укр") && fits(&c, "леся у") && fits(&c, "4400") && fits(&c, ""));
        assert!(!fits(&c, "есся") && !fits(&c, "999"));
        assert_eq!(on_keys("Anna 5"), "26625");
    }
}
