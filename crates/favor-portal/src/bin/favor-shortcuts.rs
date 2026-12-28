//! A program wants keys that work in any window: the person chooses them here.
//! `favor-shortcuts --program NAME (--key ID TITLE COMBO)…`; exit 0 with `ID<TAB>COMBO` lines
//! when they agreed, exit 1 when not.

use favor_config::open_request::{record_keys, KeyAnswer};
use favor_input::shortcuts::Shortcuts;
use favor_input::Combo;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::Cell;
use std::rc::Rc;

slint::include_modules!();

fn parse(args: impl Iterator<Item = String>) -> (String, Vec<(String, String, String)>) {
    let (mut program, mut keys, mut it) = (String::new(), Vec::new(), args);
    while let Some(a) = it.next() {
        let mut next = || it.next().unwrap_or_default();
        match a.as_str() {
            "--program" => program = next(),
            "--key" => keys.push((next(), next(), next())),
            _ => {}
        }
    }
    (program, keys)
}

/// `Ctrl + Alt + M`, as in Settings.
fn label(combo: &str) -> slint::SharedString {
    combo.replace('+', " + ").into()
}

/// Marks what cannot work: keys of the system, or of two shortcuts at once.
fn check(rows: &VecModel<KeyRow>, system: &Shortcuts) {
    let all: Vec<KeyRow> = rows.iter().collect();
    for (i, row) in all.iter().enumerate() {
        let used = Combo::parse(&row.combo).is_some_and(|c| system.lookup(c).is_some()) || row.used_by_shell;
        let twice = !row.combo.is_empty() && all.iter().enumerate().any(|(n, r)| n != i && r.combo == row.combo);
        let trouble = if used { 1 } else if twice { 2 } else { 0 };
        if trouble != row.trouble {
            rows.set_row_data(i, KeyRow { trouble, ..row.clone() });
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    favor_ui::prefer_software_renderer();
    let (program, keys) = parse(std::env::args().skip(1));
    let root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&root);
    let system = Rc::new(Shortcuts::load(&root));
    let ui = ShortcutsWindow::new()?;
    favor_ui::init_app("favor-shortcuts", &settings.locale.language);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_dark(settings.appearance.dark);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.global::<Theme>().set_animations(settings.appearance.animations);
    ui.set_program(program.as_str().into());
    let rows: Vec<KeyRow> = keys
        .iter()
        .map(|(_, title, combo)| KeyRow { title: title.as_str().into(), combo: combo.as_str().into(), label: label(combo), trouble: 0, used_by_shell: false })
        .collect();
    let rows = Rc::new(VecModel::from(rows));
    check(&rows, &system);
    ui.set_rows(ModelRc::from(rows.clone()));
    {
        let weak = ui.as_weak();
        ui.on_record(move |row| {
            let weak = weak.clone();
            std::thread::spawn(move || {
                record_keys(|answer| {
                    let _ = weak.upgrade_in_event_loop(move |ui| match answer {
                        // A click on another row has taken over.
                        _ if ui.get_recording() != row => {}
                        KeyAnswer::So(text) => ui.set_so_far(label(&text)),
                        KeyAnswer::Keys { combo, used } => ui.invoke_chosen(row, combo.into(), used),
                        KeyAnswer::Clear => ui.invoke_chosen(row, "".into(), false),
                        KeyAnswer::Cancel => ui.set_recording(-1),
                    });
                });
            });
        });
    }
    {
        let (weak, rows, system) = (ui.as_weak(), rows.clone(), system.clone());
        ui.on_chosen(move |row, combo, used| {
            if let Some(ui) = weak.upgrade() {
                ui.set_recording(-1);
            }
            if let Some(old) = rows.row_data(row as usize) {
                rows.set_row_data(row as usize, KeyRow { label: label(&combo), combo, used_by_shell: used, ..old });
            }
            check(&rows, &system);
        });
    }
    let agreed = Rc::new(Cell::new(false));
    let (a, w) = (agreed.clone(), ui.as_weak());
    ui.on_answer(move |yes| {
        a.set(yes);
        if let Some(ui) = w.upgrade() {
            let _ = ui.hide();
        }
    });
    ui.run()?;
    if !agreed.get() {
        std::process::exit(1);
    }
    for ((id, _, _), row) in keys.iter().zip(rows.iter()) {
        // Keys of the system stay the system's.
        println!("{id}\t{}", if row.trouble == 1 { "" } else { row.combo.as_str() });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_the_system_and_of_two_at_once_are_marked() {
        let args = ["--program", "Chat", "--key", "a", "Talk", "Super+L", "--key", "b", "Mute", "F9", "--key", "c", "Deafen", "F9", "--key", "d", "Off", ""];
        let (program, keys) = parse(args.iter().map(|s| s.to_string()));
        assert_eq!((program.as_str(), keys.len()), ("Chat", 4));
        let row = |k: &(String, String, String)| KeyRow { combo: k.2.as_str().into(), ..KeyRow::default() };
        let rows = VecModel::from(keys.iter().map(row).collect::<Vec<_>>());
        check(&rows, &Shortcuts::default());
        assert_eq!(rows.iter().map(|r| r.trouble).collect::<Vec<_>>(), [1, 2, 2, 0]);
    }
}
