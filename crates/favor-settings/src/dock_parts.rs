//! Settings → Dock: what the end of the dock shows, in what order; docks of the other monitors.

use favor_config::{dock_parts, Settings};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::{DockPart, DockPartsUi, SettingsWindow};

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

pub fn load_config(ui: &SettingsWindow, s: &Settings) {
    let p = ui.global::<DockPartsUi>();
    p.set_other_monitors(s.dock.other_monitors);
    show(&p, &s.dock.parts);
}

pub fn store_config(ui: &SettingsWindow, s: &mut Settings) {
    let p = ui.global::<DockPartsUi>();
    s.dock.other_monitors = p.get_other_monitors();
    s.dock.parts = saved(&p);
}

pub fn wire(ui: &SettingsWindow) {
    let p = ui.global::<DockPartsUi>();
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
}
