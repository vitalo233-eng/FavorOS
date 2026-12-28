//! Settings → Keyboard: the shortcuts programs asked for, that work in any window. The desktop
//! portal keeps the list and tells the programs of what is changed here.

use crate::{ProgramKeyRow, SettingsWindow};
use favor_config::open_request::{record_keys, KeyAnswer};
use favor_config::program_keys::{self, ProgramKey};
use favor_input::{Combo, Shortcuts};
use slint::{ComponentHandle, ModelRc, VecModel};

fn rows(keys: &[ProgramKey], lang: &str, system: &Shortcuts) -> Vec<ProgramKeyRow> {
    let menu = if keys.is_empty() { Vec::new() } else { crate::installed::scan(lang) };
    keys.iter()
        .map(|k| {
            let e = menu.iter().find(|e| !k.program.is_empty() && e.id == k.program);
            let same = |o: &&ProgramKey| !k.combo.is_empty() && o.combo == k.combo && (o.program != k.program || o.id != k.id);
            ProgramKeyRow {
                program: k.program.as_str().into(),
                id: k.id.as_str().into(),
                name: e.map_or(k.program.as_str(), |e| e.name.as_str()).into(),
                icon: e.and_then(|e| crate::installed::load_icon(&crate::installed::find_icon(&e.icon)?)).unwrap_or_default(),
                title: k.title.as_str().into(),
                combo: k.combo.replace('+', " + ").into(),
                used: Combo::parse(&k.combo).is_some_and(|c| system.lookup(c).is_some()),
                twice: keys.iter().any(|o| same(&o)),
            }
        })
        .collect()
}

/// Reads the list anew: a program may have asked for more meanwhile.
pub fn show(ui: &SettingsWindow) {
    if !program_keys::path().exists() {
        return;
    }
    let root = favor_config::favor_root();
    let lang = favor_config::Settings::load(&root).locale.language;
    let list = rows(&program_keys::load(), &lang, &Shortcuts::load(&root));
    ui.set_program_keys(ModelRc::new(VecModel::from(list)));
}

/// The list itself is read when its page is opened.
pub fn wire(ui: &SettingsWindow) {
    let weak = ui.as_weak();
    ui.on_program_key_record(move |program, id| {
        let (weak, program, id) = (weak.clone(), program.to_string(), id.to_string());
        std::thread::spawn(move || {
            record_keys(|answer| {
                let (program, id) = (program.clone(), id.clone());
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    // A click on another one has taken over.
                    if ui.get_program_key_recording() != format!("{program}\t{id}") {
                        return;
                    }
                    let combo = match answer {
                        KeyAnswer::So(text) => return ui.set_program_key_so_far(text.replace('+', " + ").into()),
                        KeyAnswer::Keys { combo, .. } => Some(combo),
                        KeyAnswer::Clear => Some(String::new()),
                        KeyAnswer::Cancel => None,
                    };
                    ui.set_program_key_recording(Default::default());
                    let Some(combo) = combo else { return };
                    let mut all = program_keys::load();
                    all.iter_mut().filter(|k| k.program == program && k.id == id).for_each(|k| k.combo = combo.clone());
                    if let Err(e) = program_keys::save(&all) {
                        eprintln!("favor-settings: shortcuts are not saved: {e}");
                    }
                    show(&ui);
                });
            });
        });
    });
    let weak = ui.as_weak();
    ui.on_program_key_forget(move |program, id| {
        let mut all = program_keys::load();
        all.retain(|k| k.program != program.as_str() || k.id != id.as_str());
        if let Err(e) = program_keys::save(&all) {
            eprintln!("favor-settings: shortcuts are not saved: {e}");
        }
        if let Some(ui) = weak.upgrade() {
            show(&ui);
        }
    });
}

/// Examples for pictures of the page.
pub fn demo_data(ui: &SettingsWindow) {
    let key = |program: &str, id: &str, combo: &str, title: &str| ProgramKey {
        program: program.into(),
        id: id.into(),
        combo: combo.into(),
        title: title.into(),
    };
    let keys = [key("Discord", "a", "Mouse4", "Push to talk"), key("OBS Studio", "b", "Super+L", "Start recording"), key("OBS Studio", "c", "", "Save replay")];
    ui.set_program_keys(ModelRc::new(VecModel::from(rows(&keys, "en", &Shortcuts::default()))));
}
