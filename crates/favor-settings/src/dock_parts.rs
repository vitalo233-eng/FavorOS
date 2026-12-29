//! Settings → Dock: what the end of the dock shows, in what order; docks of the other monitors.

use favor_config::players::{self, Known};
use favor_config::{dock_parts, Settings};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};

use crate::{DockPart, DockPartsUi, PlayerProgram, SettingsWindow};

fn show(p: &DockPartsUi<'_>, saved: &[String]) {
    let rows: Vec<DockPart> = dock_parts::parts(saved).into_iter().map(|(id, shown)| DockPart { id: id.into(), shown }).collect();
    // The rows stay as they are while nothing changed: one may be in the hand.
    if !p.get_parts().iter().eq(rows.iter().cloned()) {
        p.set_parts(ModelRc::new(VecModel::from(rows)));
    }
    p.set_player(player_row(p).is_some_and(|(_, r)| r.shown));
}

fn player_row(p: &DockPartsUi<'_>) -> Option<(usize, DockPart)> {
    p.get_parts().iter().enumerate().find(|(_, r)| r.id == "player")
}

/// The rows as they are kept in the settings.
fn saved(p: &DockPartsUi<'_>) -> Vec<String> {
    let rows: Vec<String> = p.get_parts().iter().map(|r| if r.shown { r.id.to_string() } else { format!("-{}", r.id) }).collect();
    dock_parts::saved(&dock_parts::parts(&rows))
}

/// Rows for the programs that played here, by name; one taken out stays in sight although its
/// program is forgotten.
fn programs(known: &[Known], hidden: &[String]) -> Vec<(String, bool)> {
    let mut rows: Vec<(String, bool)> = known.iter().map(|k| (k.name.clone(), !players::is_hidden(hidden, &k.name))).collect();
    for h in hidden {
        if !known.iter().any(|k| players::same(&k.name, h)) {
            rows.push((h.clone(), false));
        }
    }
    rows.sort_by_key(|(name, _)| name.to_lowercase());
    rows
}

fn show_programs(p: &DockPartsUi<'_>, known: &[Known], hidden: &[String]) {
    let old: Vec<PlayerProgram> = p.get_programs().iter().collect();
    let rows: Vec<PlayerProgram> = programs(known, hidden)
        .into_iter()
        .map(|(name, shown)| {
            let icon = old.iter().find(|o| o.name == name.as_str()).map(|o| o.icon.clone()).unwrap_or_default();
            PlayerProgram { name: name.into(), icon, shown }
        })
        .collect();
    if old != rows {
        p.set_programs(ModelRc::new(VecModel::from(rows)));
    }
}

/// The pictures come after: the menu is long to read.
fn load_icons(ui: &SettingsWindow, known: Vec<Known>) {
    let rows = ui.global::<DockPartsUi>().get_programs();
    if rows.iter().all(|r| r.icon.size().width > 0) {
        return;
    }
    let (weak, lang) = (ui.as_weak(), crate::extras::language());
    std::thread::spawn(move || {
        let menu = crate::installed::scan(&lang);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let rows = ui.global::<DockPartsUi>().get_programs();
            for (i, row) in rows.iter().enumerate() {
                let desktop = known.iter().find(|k| players::same(&k.name, &row.name)).map_or("", |k| k.desktop.as_str());
                let icon = crate::extras::program_icon(&row.name, desktop, &menu).unwrap_or_default();
                if icon.size().width > 0 {
                    rows.set_row_data(i, PlayerProgram { icon, ..row });
                }
            }
        });
    });
}

pub fn load_config(ui: &SettingsWindow, s: &Settings) {
    let p = ui.global::<DockPartsUi>();
    p.set_other_monitors(s.dock.other_monitors);
    show(&p, &s.dock.parts);
    let known = players::read(&players::file());
    show_programs(&p, &known, &s.dock.player_hidden);
    load_icons(ui, known);
}

pub fn store_config(ui: &SettingsWindow, s: &mut Settings) {
    let p = ui.global::<DockPartsUi>();
    s.dock.other_monitors = p.get_other_monitors();
    s.dock.parts = saved(&p);
    s.dock.player_hidden = p.get_programs().iter().filter(|r| !r.shown).map(|r| r.name.to_string()).collect();
}

pub fn wire(ui: &SettingsWindow) {
    let p = ui.global::<DockPartsUi>();
    let weak = ui.as_weak();
    p.on_program_shown(move |at, on| {
        let (Some(ui), Ok(at)) = (weak.upgrade(), usize::try_from(at)) else { return };
        let rows = ui.global::<DockPartsUi>().get_programs();
        if let Some(row) = rows.row_data(at) {
            rows.set_row_data(at, PlayerProgram { shown: on, ..row });
        }
    });
    let weak = ui.as_weak();
    p.on_moved(move |from, to| {
        let (Some(ui), Ok(from), Ok(to)) = (weak.upgrade(), usize::try_from(from), usize::try_from(to)) else { return };
        let p = ui.global::<DockPartsUi>();
        show(&p, &dock_parts::moved(&saved(&p), from, to));
    });
    let weak = ui.as_weak();
    p.on_shown(move |at, on| {
        let (Some(ui), Ok(at)) = (weak.upgrade(), usize::try_from(at)) else { return };
        let p = ui.global::<DockPartsUi>();
        let parts = p.get_parts();
        if let Some(row) = parts.row_data(at) {
            if row.id == "player" {
                p.set_player(on);
            }
            parts.set_row_data(at, DockPart { shown: on, ..row });
        }
    });
    let weak = ui.as_weak();
    p.on_player_shown(move |on| {
        let Some(ui) = weak.upgrade() else { return };
        let p = ui.global::<DockPartsUi>();
        if let Some((at, row)) = player_row(&p) {
            p.get_parts().set_row_data(at, DockPart { shown: on, ..row });
        }
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    let p = ui.global::<DockPartsUi>();
    p.set_other_monitors(true);
    show(&p, &dock_parts::shown(&[], 0, true));
    let row = |name: &str, shown| PlayerProgram { name: name.into(), icon: Image::default(), shown };
    p.set_programs(ModelRc::new(VecModel::from(vec![row("Favor Browser", false), row("Spotify", true), row("VLC media player", true)])));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_taken_out_stays_in_the_list() {
        let known = [Known { name: "Spotify".into(), ..Default::default() }, Known { name: "Mozilla Firefox".into(), ..Default::default() }];
        let rows = programs(&known, &["mozilla firefox".into(), "Gone".into()]);
        assert_eq!(rows, [("Gone".to_string(), false), ("Mozilla Firefox".to_string(), false), ("Spotify".to_string(), true)]);
    }
}
