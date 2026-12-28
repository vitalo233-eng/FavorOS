//! Settings → Accessibility → Live captions. The work is done by `favor-captions --bridge`, which
//! runs as the person: the models, the choices and the saved text are theirs.

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, Stdio};

use favor_captions::page::{Choices, Model, News, Order, View};
use favor_config::tr;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{CaptionModel, CaptionsUi, SettingsWindow};

pub const PAGE: i32 = 31;

thread_local! {
    static WORKER: RefCell<Option<ChildStdin>> = const { RefCell::new(None) };
}

fn on(ui: &SettingsWindow) -> CaptionsUi<'_> {
    ui.global::<CaptionsUi>()
}

fn order(o: &Order) {
    WORKER.with(|w| {
        let mut w = w.borrow_mut();
        let sent = w.as_mut().is_some_and(|w| serde_json::to_string(o).is_ok_and(|l| writeln!(w, "{l}").is_ok()));
        if !sent {
            *w = None;
        }
    });
}

fn show(ui: &SettingsWindow, v: View) {
    let p = on(ui);
    p.set_engine(v.engine);
    p.set_ready(v.ready);
    p.set_starting(v.starting);
    if !v.starting {
        p.set_running(v.running);
    }
    p.set_can_translate(v.can_translate);
    p.set_note(v.note.into());
    p.set_message(v.message.into());
    p.set_trouble(v.trouble.into());
    p.set_has_heard(!v.heard.is_empty());
    p.set_heard(v.heard.into());
    let models: Vec<CaptionModel> =
        v.models.into_iter().enumerate().map(|(i, m)| CaptionModel { kind: i as i32, size: m.size.into(), present: m.present, chosen: m.chosen, progress: m.progress }).collect();
    p.set_models(ModelRc::new(VecModel::from(models)));
}

fn hello(ui: &SettingsWindow, licence: String, languages: Vec<String>, c: &Choices) {
    let p = on(ui);
    p.set_licence(licence.into());
    p.set_languages(ModelRc::new(VecModel::from(languages.into_iter().map(SharedString::from).collect::<Vec<_>>())));
    p.set_language(c.language as i32);
    p.set_to_english(c.to_english);
    p.set_letters(c.letters.into());
    p.set_density(c.density.into());
    p.set_lines(c.lines.into());
    p.set_at_top(c.at_top);
}

fn failed(ui: &SettingsWindow) {
    on(ui).set_message(tr!("Не удалось запустить: {}", "Could not start: {}", "Не вдалося запустити: {}", tr!("Живые субтитры", "Live captions", "Живі субтитри")).into());
}

/// The worker lives from the first look at the page until Settings are closed, so a model goes on
/// being fetched while other pages are open.
pub fn shown(ui: &SettingsWindow, page: i32) {
    if page != PAGE || WORKER.with(|w| w.borrow().is_some()) {
        return;
    }
    let child = favor_fileops::apps::user_command(&["favor-captions", "--bridge"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn();
    let Ok(mut child) = child else { return failed(ui) };
    let (Some(to), Some(from)) = (child.stdin.take(), child.stdout.take()) else { return failed(ui) };
    WORKER.with(|w| *w.borrow_mut() = Some(to));
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let mut heard = false;
        for l in BufReader::new(from).lines().map_while(Result::ok) {
            let Ok(news) = serde_json::from_str::<News>(&l) else { continue };
            heard = true;
            let sent = weak.upgrade_in_event_loop(move |ui| match news {
                News::Hello { licence, languages, choices } => hello(&ui, licence, languages, &choices),
                News::View(v) => show(&ui, v),
            });
            if sent.is_err() {
                break;
            }
        }
        let _ = child.wait();
        if !heard {
            let _ = weak.upgrade_in_event_loop(|ui| failed(&ui));
        }
    });
}

/// Its texts come in the language it was started with.
pub fn relabel(ui: &SettingsWindow) {
    if WORKER.with(|w| w.borrow_mut().take()).is_some() {
        shown(ui, ui.get_section());
    }
}

pub fn wire(ui: &SettingsWindow) {
    let index = |make: fn(usize) -> Order| {
        move |i: i32| {
            if let Ok(i) = usize::try_from(i) {
                order(&make(i));
            }
        }
    };
    let p = on(ui);
    p.on_turn(|v| order(&Order::Turn(v)));
    p.on_fetch(index(Order::Fetch));
    p.on_use_model(index(Order::Use));
    p.on_remove_model(index(Order::Remove));
    p.on_stop_fetching(|| order(&Order::Stop));
    p.on_save(|| order(&Order::Save));
    let weak = ui.as_weak();
    p.on_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        let p = on(&ui);
        order(&Order::Choose(Choices {
            language: p.get_language().max(0) as usize,
            to_english: p.get_to_english(),
            letters: p.get_letters().round() as u8,
            density: p.get_density().round() as u8,
            lines: p.get_lines().clamp(1, 5) as u8,
            at_top: p.get_at_top(),
        }));
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    let model = |size: &str, present, chosen, progress| Model { size: size.into(), present, chosen, progress };
    hello(ui, "OpenAI Whisper, MIT".into(), vec![tr!("Определять самому", "Find out by itself", "Визначати самостійно")], &Choices { language: 0, to_english: false, letters: 20, density: 78, lines: 3, at_top: false });
    show(
        ui,
        View {
            engine: true,
            ready: true,
            running: true,
            starting: false,
            can_translate: true,
            note: String::new(),
            message: String::new(),
            trouble: String::new(),
            heard: "Добрий вечір, це новини.\nСьогодні говоримо про нову версію системи.".into(),
            models: vec![model("60 MB", true, false, -1.0), model("191 MB", true, true, -1.0), model("575 MB", false, false, 0.42)],
        },
    );
}
