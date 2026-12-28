//! The window with messages.

use std::cell::RefCell;

use favor_cell::contacts::Book;
use favor_cell::{number, Ask, Fate, Message, News, Reply, State};
use favor_config::i18n::pick;

use super::*;
use view::Help;

/// More of an old talk is not drawn.
const SHOWN: usize = 400;

#[derive(Default)]
struct Page {
    state: Option<State>,
    book: Book,
    all: Vec<Message>,
    /// The number of the talk that is open.
    open: Option<String>,
    /// The number picked for a new talk.
    to: Option<String>,
    turn: i32,
}

thread_local! {
    static PAGE: RefCell<Page> = RefCell::default();
}

fn page<T>(f: impl FnOnce(&mut Page) -> T) -> T {
    PAGE.with(|p| f(&mut p.borrow_mut()))
}

pub fn window(settings: &Settings, arg: &str) -> Result<(), Failed> {
    let first = favor_ui::single::start(&run_dir(), "favor-messages", arg.as_bytes());
    if matches!(first, favor_ui::single::Start::Handed) {
        return Ok(());
    }
    favor_ui::prefer_software_renderer();
    let ui = MessagesWindow::new()?;
    favor_ui::init_app("favor-messages", &settings.locale.language);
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
            if ui.get_asks_forget() {
                ui.set_asks_forget(false);
            } else if ui.get_opened() {
                back(&ui);
            } else {
                return false;
            }
            true
        });
    }
    page(|p| p.book = Book::load(&contacts()));
    wire(&ui);
    follow(&ui, heard);
    opened(&ui, arg);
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

fn opened(ui: &MessagesWindow, arg: &str) {
    if arg.is_empty() {
        return;
    }
    // A shop or a bank writes with a name in the place of a number.
    let to = number_in(arg).unwrap_or_else(|| arg.to_string());
    open(ui, &to);
}

fn note(ui: &MessagesWindow, r: Result<&str, &str>) {
    ui.set_note_bad(r.is_err());
    ui.set_note(r.unwrap_or_else(|e| e).into());
}

fn heard(ui: &MessagesWindow, n: Option<News>) {
    match n {
        None => {
            page(|p| p.state = None);
            state(ui);
        }
        Some(News::State(s)) => {
            let new = page(|p| p.state.replace(s).is_none());
            state(ui);
            if new {
                load(ui);
            }
        }
        Some(News::Message(_) | News::Changed) => load(ui),
        Some(News::Calls(_) | News::Missed(_)) => {}
    }
}

pub(crate) fn state(ui: &MessagesWindow) {
    let s = page(|p| p.state.clone());
    let (words, help) = view::trouble(s.as_ref());
    ui.set_trouble(words.into());
    ui.set_trouble_action(view::help(help).into());
    ui.set_can_call(s.is_some_and(|s| s.present && s.calls));
    weigh(ui);
}

fn load(ui: &MessagesWindow) {
    later(ui, Ask::Messages, |ui, a| {
        if let Ok(Reply::Messages(m)) = a {
            page(|p| p.all = m);
            show(ui);
        }
    });
}

fn talk(book: &Book, n: &str) -> Talk {
    let who = book.of(n);
    let name = who.map_or_else(|| view::number(n), |w| w.name.clone());
    Talk {
        number: n.into(),
        letters: view::letters(&name).into(),
        tone: view::tone(&name),
        line: if who.is_some() { view::number(n) } else { String::new() }.into(),
        name: name.into(),
        time: "".into(),
        unread: 0,
    }
}

fn text(m: &Message) -> String {
    if m.text.is_empty() { pick("Это сообщение нельзя показать (картинка или данные)", "This message cannot be shown (a picture or data)", "Це повідомлення не можна показати (зображення або дані)").into() } else { m.text.clone() }
}

/// Draws the talks and the open one.
pub(crate) fn show(ui: &MessagesWindow) {
    let (now, h24) = (now(), h24());
    let (talks, bubbles, unread) = page(|p| {
        let mut all: Vec<&Message> = p.all.iter().collect();
        all.sort_by_key(|m| (m.at, m.id));
        let mut talks: Vec<Talk> = Vec::new();
        for m in all.iter().rev() {
            let i = talks.iter().position(|t| number::same(&t.number, &m.number)).unwrap_or_else(|| {
                let start = if m.fate == Fate::Received { "" } else { pick("Вы: ", "You: ", "Ви: ") };
                let line = format!("{start}{}", text(m).replace('\n', " "));
                talks.push(Talk { line: line.into(), time: view::when(m.at, now, h24).into(), ..talk(&p.book, &m.number) });
                talks.len() - 1
            });
            talks[i].unread += i32::from(m.fate == Fate::Received && !m.read);
        }
        let mut bubbles: Vec<Bubble> = Vec::new();
        let mut unread = false;
        if let Some(n) = &p.open {
            let mine: Vec<&&Message> = all.iter().filter(|m| number::same(&m.number, n)).collect();
            let mut last = String::new();
            for m in &mine[mine.len().saturating_sub(SHOWN)..] {
                let own = m.fate != Fate::Received;
                unread |= !own && !m.read;
                let day = view::day(m.at, now);
                let head = if day == last { String::new() } else { day.clone() };
                if let Some(b) = bubbles.last_mut() {
                    b.more = b.own == own && head.is_empty();
                }
                last = day;
                bubbles.push(Bubble {
                    id: m.id.to_string().into(),
                    text: text(m).into(),
                    time: view::time(m.at, h24).into(),
                    own,
                    fate: match m.fate {
                        Fate::Received => "",
                        Fate::Sending => "sending",
                        Fate::Sent => "sent",
                        Fate::Failed => "failed",
                    }
                    .into(),
                    head: head.into(),
                    more: false,
                });
            }
        }
        (talks, bubbles, unread)
    });
    let grew = bubbles.last().map(|b| b.id.clone()) != all(&ui.get_bubbles()).last().map(|b| b.id.clone());
    ui.set_talks(list(talks));
    ui.set_bubbles(list(bubbles));
    if grew {
        to_end(ui);
    }
    // Read is what the person has before them.
    if unread && ui.window().is_visible() {
        if let Some(number) = page(|p| p.open.clone()) {
            later(ui, Ask::Read { number }, |_, _| {});
        }
    }
}

fn to_end(ui: &MessagesWindow) {
    ui.set_turn(page(|p| {
        p.turn += 1;
        p.turn
    }));
}

pub(crate) fn open(ui: &MessagesWindow, n: &str) {
    page(|p| p.open = Some(n.to_string()));
    ui.set_talk(page(|p| talk(&p.book, n)));
    ui.set_fresh(false);
    ui.set_text("".into());
    ui.set_opened(true);
    ui.set_bubbles(list(vec![]));
    show(ui);
    to_end(ui);
    weigh(ui);
}

fn back(ui: &MessagesWindow) {
    page(|p| (p.open, p.to) = (None, None));
    ui.set_opened(false);
    ui.set_fresh(false);
}

/// Whether it can be sent, and how many SMS it makes.
fn weigh(ui: &MessagesWindow) {
    let t = ui.get_text();
    let (n, left) = view::parts(&t);
    ui.set_parts(if t.is_empty() || (n == 1 && left > 20) { String::new() } else if n == 1 { left.to_string() } else { format!("{left} · {n} SMS") }.into());
    let to = if ui.get_fresh() { receiver(ui).is_some() } else { page(|p| p.open.as_deref().is_some_and(|n| number::clean(n).is_some())) };
    let ready = page(|p| p.state.as_ref().is_some_and(|s| s.present));
    ui.set_can_send(to && ready && !t.trim().is_empty());
}

fn receiver(ui: &MessagesWindow) -> Option<String> {
    page(|p| p.to.clone()).or_else(|| number::clean(&ui.get_to()))
}

fn guesses(ui: &MessagesWindow) {
    let words = ui.get_to().to_lowercase();
    let rows = page(|p| {
        let of = |c: &favor_cell::contacts::Contact| {
            c.phones.iter().filter(|n| c.name.to_lowercase().contains(words.trim()) || n.number.contains(words.trim())).map(|n| Guess { letters: view::letters(&c.name).into(), tone: view::tone(&c.name), name: c.name.as_str().into(), number: view::number(&n.number).into() }).collect::<Vec<_>>()
        };
        if words.trim().is_empty() || p.to.is_some() { vec![] } else { p.book.all.iter().flat_map(of).take(4).collect() }
    });
    ui.set_guesses(list(rows));
}

fn send(ui: &MessagesWindow) {
    let text = ui.get_text().trim_end().to_string();
    let to = if ui.get_fresh() { receiver(ui) } else { page(|p| p.open.clone()) };
    let Some(to) = to.filter(|_| ui.get_can_send()) else { return };
    if ui.get_fresh() {
        page(|p| p.to = None);
        open(ui, &to);
    }
    ui.set_text("".into());
    weigh(ui);
    let kept = text.clone();
    later(ui, Ask::Send { to, text }, move |ui, a| {
        if let Err(f) = a {
            note(ui, Err(view::failure(f)));
            // Nothing that was typed is lost.
            if ui.get_text().is_empty() {
                ui.set_text(kept.into());
                weigh(ui);
            }
        }
        load(ui);
    });
}

fn wire(ui: &MessagesWindow) {
    macro_rules! on {
        ($name:ident, |$ui:ident $(, $a:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            ui.$name(move |$($a),*| { if let Some($ui) = weak.upgrade() { let $ui = &$ui; $body; } });
        }};
    }
    on!(on_leave, |ui| ui.hide().ok());
    on!(on_open, |ui, n| open(ui, &n));
    on!(on_back, |ui| back(ui));
    on!(on_start_new, |ui| {
        page(|p| (p.open, p.to) = (None, None));
        ui.set_to("".into());
        ui.set_text("".into());
        ui.set_bubbles(list(vec![]));
        ui.set_guesses(list(vec![]));
        ui.set_fresh(true);
        ui.set_opened(true);
        weigh(ui)
    });
    on!(on_to_edited, |ui| {
        page(|p| p.to = None);
        guesses(ui);
        weigh(ui)
    });
    on!(on_pick, |ui, n, name| {
        page(|p| p.to = number::clean(&n));
        ui.set_to(name);
        ui.set_guesses(list(vec![]));
        weigh(ui)
    });
    on!(on_edited, |ui| weigh(ui));
    on!(on_send, |ui| send(ui));
    on!(on_again, |ui, id| if let Ok(id) = id.parse() {
        later(ui, Ask::SendAgain { id }, |ui, a| {
            if let Err(f) = a {
                note(ui, Err(view::failure(f)));
            }
            load(ui);
        })
    });
    on!(on_copy, |ui, t| if copy(&t) {
        note(ui, Ok(pick("Скопировано", "Copied", "Скопійовано")))
    });
    on!(on_forget, |ui| {
        let ids = page(|p| p.open.as_ref().map(|n| p.all.iter().filter(|m| number::same(&m.number, n)).map(|m| m.id).collect::<Vec<_>>())).unwrap_or_default();
        back(ui);
        later(ui, Ask::ForgetMessages { ids }, |ui, a| {
            if let Err(f) = a {
                note(ui, Err(view::failure(f)));
            }
            load(ui);
        })
    });
    // The keypad shows it, the call is a press of its own.
    on!(on_call, |_ui| if let Some(n) = page(|p| p.open.clone()) {
        other(&[&n])
    });
    on!(on_trouble_act, |ui| {
        let Some(s) = page(|p| p.state.clone()) else { return };
        match view::trouble(Some(&s)).1 {
            Help::TurnOn => later(ui, Ask::Set(favor_cell::Settings { radio: true, ..s.settings }), |ui, a| {
                if let Err(f) = a {
                    note(ui, Err(view::failure(f)));
                }
            }),
            // The other window asks for the PIN.
            Help::Unlock => other(&["--unlock"]),
            Help::None => {}
        }
    });
}

/// Made-up content for pictures.
pub(crate) fn pretend(state: State, book: Book, all: Vec<Message>) {
    page(|p| (p.state, p.book, p.all) = (Some(state), book, all));
}
