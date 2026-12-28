//! `favor-nfc`: the window that reads and writes NFC tags; with words behind it, a command
//! (`cli.rs`). The adapter belongs to the service `favor-nfcd`.

mod cli;
mod history;
mod shots;
mod view;

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use favor_config::i18n::pick;
use favor_config::{tr, Settings};
use favor_nfcore::content::{self, Contact, Content, WifiKind};
use favor_nfcore::{ndef, text, News, Say, Speaker, State, Tag, Trouble};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

slint::include_modules!();

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let settings = Settings::load(&favor_config::favor_root());
    favor_config::i18n::set_lang(&settings.locale.language);
    let done = match args.first().map(String::as_str) {
        None => window(&settings),
        Some("--screenshots") => shots::render(args.get(1).map_or(".", String::as_str)),
        Some(_) => return cli::run(&args),
    };
    if let Err(e) = done {
        eprintln!("favor-nfc: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// What was asked for and waits for a tag.
enum Job {
    Write(Vec<u8>),
    /// The tag it was read from has to leave first.
    Copy(Vec<u8>),
}

#[derive(Default)]
struct Page {
    say: Option<Speaker>,
    tag: Option<Tag>,
    /// The tag is in the field.
    here: bool,
    shown: Vec<Content>,
    job: Option<Job>,
    /// The tag that is asked about.
    over: Option<String>,
    past: Vec<history::Entry>,
}

thread_local! {
    static PAGE: RefCell<Page> = RefCell::default();
}

fn page<T>(f: impl FnOnce(&mut Page) -> T) -> T {
    PAGE.with(|p| f(&mut p.borrow_mut()))
}

fn say(what: &Say) {
    page(|p| {
        if p.say.as_mut().is_some_and(|s| s.say(what).is_err()) {
            p.say = None;
        }
    });
}

fn window(settings: &Settings) -> Result<(), Box<dyn std::error::Error>> {
    let run = std::env::var_os("XDG_RUNTIME_DIR").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    // The shell brings the window of the first one to the front.
    let first = favor_ui::single::start(&run, "favor-nfc", b"");
    if matches!(first, favor_ui::single::Start::Handed) {
        return Ok(());
    }
    favor_ui::prefer_software_renderer();
    let ui = NfcWindow::new()?;
    favor_ui::init_app("favor-nfc", &settings.locale.language);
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
            if ui.get_sheet() != Sheet::None {
                close_sheet(&ui);
            } else if ui.get_found() && ui.get_page() == 0 {
                again(&ui);
            } else {
                return false;
            }
            true
        });
    }
    page(|p| p.past = history::load(&history::file()));
    show_past(&ui);
    wire(&ui);
    follow(&ui);
    if let favor_ui::single::Start::First(l, lock) = first {
        favor_ui::single::listen(l, |_| {});
        ui.run()?;
        drop(lock);
    } else {
        ui.run()?;
    }
    Ok(())
}

/// Stays with the service as long as the window is open.
fn follow(ui: &NfcWindow) {
    let weak = ui.as_weak();
    std::thread::spawn(move || loop {
        if let Ok((mut hear, speaker)) = favor_nfcore::follow(false) {
            let _ = weak.upgrade_in_event_loop(move |_| page(|p| p.say = Some(speaker)));
            while let Some(n) = hear.next() {
                if weak.upgrade_in_event_loop(move |ui| heard(&ui, n)).is_err() {
                    return;
                }
            }
        }
        let gone = weak.upgrade_in_event_loop(|ui| {
            page(|p| (p.say, p.here) = (None, false));
            ui.set_radio(Radio::LookingForService);
        });
        if gone.is_err() {
            return;
        }
        std::thread::sleep(Duration::from_secs(2));
    });
}

fn radio(s: State) -> Radio {
    match s {
        State { present: false, .. } => Radio::Absent,
        State { on: false, .. } => Radio::Off,
        State { trouble: true, .. } => Radio::Trouble,
        State { looking: true, .. } => Radio::Ready,
        _ => Radio::Idle,
    }
}

fn heard(ui: &NfcWindow, n: News) {
    match n {
        News::State(s) => ui.set_radio(radio(s)),
        News::Tag(t) => {
            page(|p| p.here = true);
            if ui.get_sheet() == Sheet::None {
                favor_config::feel("tap");
                found(ui, t, true);
                ui.set_page(0);
            }
        }
        News::Gone => {
            let copy = page(|p| {
                p.here = false;
                match p.job.take() {
                    Some(Job::Copy(m)) => {
                        p.job = Some(Job::Write(m.clone()));
                        Some(m)
                    }
                    j => {
                        p.job = j;
                        None
                    }
                }
            });
            if let Some(message) = copy {
                ui.set_sheet_title(pick("Теперь другую метку", "Now the other tag", "Тепер іншу мітку").into());
                say(&Say::Write { message, over: None });
            }
        }
        News::Occupied(t) => {
            let names: Vec<String> = t.contents().iter().map(view::title).filter(|n| !n.is_empty()).take(3).collect();
            page(|p| (p.here, p.over) = (true, Some(t.token.clone())));
            ui.set_sheet_title(names.join(" · ").into());
            ui.set_sheet_bad("".into());
            ui.set_sheet(Sheet::Occupied);
        }
        News::Written(t) => {
            page(|p| (p.here, p.job, p.over) = (true, None, None));
            favor_config::feel("toggle");
            let names: Vec<String> = t.contents().iter().map(view::title).collect();
            ui.set_sheet_title(names.join(" · ").into());
            ui.set_sheet_bad("".into());
            ui.set_sheet(Sheet::Done);
            found(ui, t, false);
        }
        News::Locked(t) => {
            page(|p| p.here = true);
            favor_config::feel("toggle");
            ui.set_sheet_bad("".into());
            ui.set_sheet(Sheet::Locked);
            found(ui, t, false);
        }
        News::Failed(t) => {
            let words = text::trouble(t);
            match ui.get_sheet() {
                Sheet::None => note(ui, Err(words.into())),
                // It is asked for only once.
                Sheet::Hold if page(|p| p.job.is_none()) => {
                    ui.set_sheet(Sheet::None);
                    let other = t == Trouble::Unable;
                    note(ui, Err(if other { pick("Это не та метка. Поднесите ту, которую читали.", "This is not the same tag. Hold the one that was read.", "Це не та мітка. Піднесіть ту, яку читали.") } else { words }.into()));
                }
                Sheet::Occupied => {
                    ui.set_sheet_bad(words.into());
                    ui.set_sheet(Sheet::Hold);
                }
                _ => ui.set_sheet_bad(words.into()),
            }
        }
    }
}

fn note(ui: &NfcWindow, r: Result<String, String>) {
    ui.set_note_bad(r.is_err());
    ui.set_note(r.unwrap_or_else(|e| e).into());
}

fn rows(contents: &[Content], raw: &[String]) -> ModelRc<RecordRow> {
    let of = |(i, c): (usize, &Content)| {
        let r = view::row(c);
        RecordRow {
            kind: r.kind.into(),
            title: r.title.into(),
            line: r.line.into(),
            warning: r.warning.into(),
            action: r.action.into(),
            can_copy: !r.copy.is_empty(),
            raw: raw.get(i).map(SharedString::from).unwrap_or_default(),
        }
    };
    ModelRc::new(VecModel::from(contents.iter().enumerate().map(of).collect::<Vec<_>>()))
}

/// Shows what is on a tag; `new`: it goes into the history.
fn found(ui: &NfcWindow, t: Tag, new: bool) {
    let contents = t.contents();
    ui.set_tag(TagCard {
        title: view::tag_title(&t).into(),
        line: view::tag_line(&t).into(),
        room: t.room as i32,
        used: t.message.len() as i32,
        writable: t.writable,
        lockable: t.lockable,
        remembered: false,
    });
    ui.set_records(rows(&contents, &view::raw(&t.message)));
    ui.set_raw(false);
    ui.set_found(true);
    if new && !contents.is_empty() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        match history::add(&history::file(), now, &contents) {
            Ok(all) => page(|p| p.past = all),
            Err(e) => eprintln!("favor-nfc: history: {e}"),
        }
        show_past(ui);
    }
    page(|p| (p.shown, p.tag) = (contents, Some(t)));
}

fn again(ui: &NfcWindow) {
    ui.set_found(false);
    page(|p| (p.shown, p.tag) = (Vec::new(), None));
}

fn show_past(ui: &NfcWindow) {
    let lang = favor_config::i18n::lang().to_string();
    let h24 = Settings::load(&favor_config::favor_root()).panel.clock_24h;
    let rows: Vec<PastRow> = page(|p| {
        p.past
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let at = favor_ui::clock::from_unix(e.at as libc::time_t);
                let first = e.contents.first();
                PastRow {
                    id: i as i32,
                    kind: first.map_or("other", view::kind).into(),
                    title: first.map(view::title).unwrap_or_default().into(),
                    line: format!("{} · {}", favor_ui::clock::short_date(&at, &lang), favor_ui::clock::time_text(&at, h24, false)).into(),
                }
            })
            .collect()
    });
    ui.set_past(ModelRc::new(VecModel::from(rows)));
}

fn hold(ui: &NfcWindow, title: &str) {
    ui.set_sheet_title(title.into());
    ui.set_sheet_line("".into());
    ui.set_sheet_bad("".into());
    ui.set_sheet(Sheet::Hold);
}

fn close_sheet(ui: &NfcWindow) {
    ui.set_sheet(Sheet::None);
    page(|p| (p.job, p.over) = (None, None));
    say(&Say::Stop);
}

/// What the form says, or why it cannot be written.
fn written(ui: &NfcWindow) -> Result<Vec<u8>, content::Wrong> {
    let [a, b, c, d] = [ui.get_a(), ui.get_b(), ui.get_c(), ui.get_d()].map(|s| s.to_string());
    let some = |s: String| Some(s.trim().to_string()).filter(|s| !s.is_empty()).into_iter().collect();
    let what = match ui.get_kind().as_str() {
        "text" => Content::Text { text: a },
        "wifi" => Content::Wifi { name: a, password: b, kind: WifiKind::Personal },
        "contact" => Content::Contact(Contact { name: a, phones: some(b), mails: some(c), company: d.trim().into(), ..Contact::default() }),
        "phone" => Content::Phone { number: a },
        "mail" => Content::Mail { to: a, subject: b, text: c },
        "place" => Content::Place { lat: a, lon: b, name: c },
        _ => Content::Link { url: a, title: String::new() },
    };
    Ok(ndef::build(&[content::write(&what)?]))
}

fn weigh(ui: &NfcWindow) {
    let empty = ui.get_a().is_empty();
    let (size, wrong) = match written(ui) {
        _ if empty => (String::new(), String::new()),
        Ok(m) => (view::size(m.len()), String::new()),
        Err(w) => (String::new(), text::wrong(w).into()),
    };
    ui.set_size(size.into());
    ui.set_wrong(wrong.into());
}

fn copy(what: &str, secret: bool) -> bool {
    use std::io::Write;
    let mut c = Command::new("wl-copy");
    if secret {
        // The clipboard history leaves such things out.
        c.arg("--sensitive");
    }
    let Ok(mut child) = c.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else { return false };
    let written = child.stdin.take().is_some_and(|mut i| i.write_all(what.as_bytes()).is_ok());
    child.wait().is_ok_and(|s| s.success()) && written
}

/// `Documents/Contacts/Name.vcf`; one that is there already is not touched.
fn save_contact(c: &Contact) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let home = favor_config::user_home();
    let documents = favor_ui::picker::places(&home).into_iter().find(|(n, _)| *n == "documents").map_or_else(|| home.join("Documents"), |p| p.1);
    let dir = documents.join("Contacts");
    std::fs::create_dir_all(&dir)?;
    let name: String = c.name.chars().map(|c| if "/\\:*?\"<>|".contains(c) || c.is_control() { ' ' } else { c }).take(60).collect();
    let name = name.trim().trim_start_matches('.');
    let name = if name.is_empty() { "Contact" } else { name };
    for n in 1..100 {
        let f = dir.join(if n == 1 { format!("{name}.vcf") } else { format!("{name} ({n}).vcf") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&f) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
            Ok(mut o) => return o.write_all(content::vcard(c).as_bytes()).map(|()| f),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// The person pressed the button of a record.
fn act(ui: &NfcWindow, c: &Content) {
    match c {
        Content::Contact(p) => note(
            ui,
            match save_contact(p) {
                Ok(f) => Ok(tr!("Сохранено: {}", "Saved: {}", "Збережено: {}", f.display())),
                Err(e) => Err(tr!("Не удалось сохранить: {}", "Could not save: {}", "Не вдалося зберегти: {}", e)),
            },
        ),
        Content::Wifi { name, password, kind } if *kind != WifiKind::Unsupported => {
            note(ui, Ok(tr!("Подключаемся к «{}»…", "Joining “{}”…", "Підключаємося до «{}»…", name)));
            let (weak, name, password) = (ui.as_weak(), name.clone(), password.clone());
            std::thread::spawn(move || {
                let r = favor_sys::wireless::connect_wifi_network(&name, &password);
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    note(&ui, r.map(|_| tr!("Подключено к «{}»", "Joined “{}”", "Підключено до «{}»", name)));
                });
            });
        }
        c => {
            if let Some(l) = content::to_open(c) {
                std::thread::spawn(move || Command::new("xdg-open").arg(l).stdin(Stdio::null()).stdout(Stdio::null()).status());
            }
        }
    }
}

fn wire(ui: &NfcWindow) {
    macro_rules! on {
        ($set:ident, |$ui:ident $(, $a:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            ui.$set(move |$($a),*| {
                let Some($ui) = weak.upgrade() else { return };
                $body
            });
        }};
    }
    on!(on_leave, |ui| drop(ui.hide()));
    on!(on_turn_on, |ui| {
        ui.set_radio(Radio::Idle);
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let r = favor_nfcore::set(true);
            let _ = weak.upgrade_in_event_loop(move |ui| match r {
                Ok(s) => ui.set_radio(radio(s)),
                Err(f) => note(&ui, Err(text::failure(f).into())),
            });
        });
    });
    on!(on_act, |ui, i| {
        if let Some(c) = page(|p| p.shown.get(i as usize).cloned()) {
            act(&ui, &c);
        }
    });
    on!(on_copy_record, |ui, i| {
        if let Some(r) = page(|p| p.shown.get(i as usize).map(view::row)) {
            let ok = copy(&r.copy, r.secret);
            note(&ui, if ok { Ok(pick("Скопировано", "Copied", "Скопійовано").into()) } else { Err(pick("Не удалось скопировать", "Could not copy", "Не вдалося скопіювати").into()) });
        }
    });
    on!(on_again, |ui| again(&ui));
    on!(on_copy_tag, |ui| {
        let Some((message, here)) = page(|p| p.tag.as_ref().map(|t| (t.message.clone(), p.here))) else { return };
        if here {
            hold(&ui, pick("Уберите эту метку, затем поднесите другую", "Take this tag away, then hold the other one", "Заберіть цю мітку, потім піднесіть іншу"));
            page(|p| p.job = Some(Job::Copy(message)));
        } else {
            hold(&ui, pick("Поднесите другую метку", "Hold the other tag", "Піднесіть іншу мітку"));
            page(|p| p.job = Some(Job::Write(message.clone())));
            say(&Say::Write { message, over: None });
        }
    });
    on!(on_erase, |ui| ui.set_sheet(Sheet::Erase));
    on!(on_lock, |ui| ui.set_sheet(Sheet::Lock));
    on!(on_forget, |ui| ui.set_sheet(Sheet::Forget));
    on!(on_sheet_close, |ui| close_sheet(&ui));
    on!(on_sheet_yes, |ui| {
        let token = page(|p| p.tag.as_ref().map(|t| t.token.clone()));
        match (ui.get_sheet(), token) {
            (Sheet::Occupied, _) => {
                let next = page(|p| match &p.job {
                    Some(Job::Write(m)) => Some((m.clone(), p.over.take())),
                    _ => None,
                });
                if let Some((message, over)) = next {
                    hold(&ui, "");
                    say(&Say::Write { message, over });
                }
            }
            (Sheet::Erase, Some(over)) => {
                let message = ndef::build(&[]);
                hold(&ui, "");
                page(|p| p.job = Some(Job::Write(message.clone())));
                say(&Say::Write { message, over: Some(over) });
            }
            (Sheet::Lock, Some(only)) => {
                hold(&ui, pick("Та же метка", "The same tag", "Та сама мітка"));
                page(|p| p.job = None);
                say(&Say::Lock { only });
            }
            (Sheet::Forget, _) => {
                if let Err(e) = history::clear(&history::file()) {
                    note(&ui, Err(e.to_string()));
                }
                page(|p| p.past = history::load(&history::file()));
                show_past(&ui);
                close_sheet(&ui);
            }
            _ => close_sheet(&ui),
        }
    });
    on!(on_pick_kind, |ui, kind| {
        [NfcWindow::set_a, NfcWindow::set_b, NfcWindow::set_c, NfcWindow::set_d].iter().for_each(|set| set(&ui, "".into()));
        weigh(&ui);
        if kind == "wifi" {
            // The network this device is in; its password is for the person to type.
            let weak = ui.as_weak();
            std::thread::spawn(move || {
                let name = favor_sys::wireless::detect_wifi_interface().and_then(|i| favor_sys::wireless::query_connected_ssid(&i));
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if let Some(n) = name.filter(|_| ui.get_kind() == "wifi" && ui.get_a().is_empty()) {
                        ui.set_a(n.into());
                    }
                });
            });
        }
    });
    on!(on_edited, |ui| weigh(&ui));
    on!(on_write, |ui| {
        if let Ok(message) = written(&ui) {
            hold(&ui, "");
            page(|p| p.job = Some(Job::Write(message.clone())));
            say(&Say::Write { message, over: None });
        }
    });
    on!(on_open_past, |ui, id| {
        let Some(e) = page(|p| p.past.get(id as usize).cloned()) else { return };
        ui.set_tag(TagCard { title: pick("Из истории", "From the history", "З історії").into(), remembered: true, ..TagCard::default() });
        ui.set_records(rows(&e.contents, &[]));
        page(|p| (p.shown, p.tag) = (e.contents, None));
        ui.set_raw(false);
        ui.set_found(true);
        ui.set_page(0);
    });
    on!(on_picked_page, |ui, _i| ui.set_note("".into()));
}
