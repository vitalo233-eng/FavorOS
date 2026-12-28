//! Settings → Program environments: programs that are in several places at once (FavorOS,
//! Flathub, containers) and which of them starts. `favor-box` keeps the choice.

use crate::{SettingsWindow, VersionRow};
use favor_config::versions::place_name;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq)]
struct Row {
    id: String,
    title: String,
    icon: String,
    chosen: String,
    places: Vec<String>,
    commands: Vec<String>,
}

/// `favor-box choices --list`: id, title, icon, chosen place, places, commands.
fn parse(text: &str) -> Vec<Row> {
    let words = |s: &str| s.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect::<Vec<_>>();
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            let [id, title, icon, chosen, places, commands] = f[..] else { return None };
            Some(Row { id: id.into(), title: title.into(), icon: icon.into(), chosen: chosen.into(), places: words(places), commands: words(commands) })
        })
        .collect()
}

/// The commands under the title: the first few, then how many more.
fn commands_line(r: &Row, more: &str) -> String {
    let others: Vec<&str> = r.commands.iter().map(String::as_str).filter(|c| *c != r.title).collect();
    const SHOWN: usize = 4;
    let mut line = others.iter().take(SHOWN).copied().collect::<Vec<_>>().join(", ");
    if others.len() > SHOWN {
        line.push_str(&format!(" {}", more.replace("{}", &(others.len() - SHOWN).to_string())));
    }
    line
}

fn fill(ui: &SettingsWindow, rows: &[Row]) {
    let ask = ui.get_tr_version_ask();
    let more = ui.get_tr_version_more();
    let list: Vec<VersionRow> = rows
        .iter()
        .map(|r| {
            let picture = crate::installed::find_icon(&r.icon).and_then(|p| crate::installed::load_icon(&p));
            let items = std::iter::once(ask.clone()).chain(r.places.iter().map(|p| place_name(p).into()));
            VersionRow {
                id: r.id.as_str().into(),
                title: r.title.as_str().into(),
                subtitle: commands_line(r, &more).into(),
                picture: picture.unwrap_or_default(),
                items: ModelRc::new(VecModel::from(items.collect::<Vec<SharedString>>())),
                places: ModelRc::new(VecModel::from(r.places.iter().map(|p| p.as_str().into()).collect::<Vec<SharedString>>())),
                current: r.places.iter().position(|p| *p == r.chosen).map_or(0, |i| i as i32 + 1),
            }
        })
        .collect();
    ui.set_program_versions(ModelRc::new(VecModel::from(list)));
}

/// Reads the list anew, in the background.
pub fn show(ui: &SettingsWindow) {
    run(ui, vec!["choices".into(), "--list".into()]);
}

/// Runs `favor-box` with `args`, then shows the list as it is.
fn run(ui: &SettingsWindow, args: Vec<String>) {
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let call = |args: &[String]| Command::new("favor-box").args(args).stdin(Stdio::null()).stderr(Stdio::null()).output();
        let first = call(&args);
        let list = ["choices".to_string(), "--list".to_string()];
        let out = if args == list { first } else { call(&list) };
        let Ok(out) = out else { return };
        let rows = parse(&String::from_utf8_lossy(&out.stdout));
        let _ = weak.upgrade_in_event_loop(move |ui| fill(&ui, &rows));
    });
}

pub fn wire(ui: &SettingsWindow) {
    let weak = ui.as_weak();
    ui.on_program_version_chosen(move |row, item| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(r) = ui.get_program_versions().row_data(row as usize) else { return };
        let place = if item == 0 { Some("ask".into()) } else { r.places.row_data(item as usize - 1) };
        if let Some(place) = place {
            run(&ui, vec!["choose".into(), r.id.to_string(), place.to_string()]);
        }
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    fill(ui, &parse("gimp\tGIMP\torg.gimp.GIMP\tflatpak\tflatpak,ubuntu,arch\tgimp-3.0,gimptool\ngit\tgit\t\t\tsystem,ubuntu\tgit\npython3\tpython3\t\tfedora\tubuntu,fedora\tpython3,pip3,pydoc3,idle3,2to3,python3-config,pygettext3\n"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_of_the_list() {
        let r = parse("git\tgit\t\t\tsystem,ubuntu\tgit\nbroken\npython3\tpython3\t\tfedora\tubuntu,fedora\tpython3,a,b,c,d,e,f\n");
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].chosen.as_str(), r[0].places.len()), ("", 2));
        assert_eq!(commands_line(&r[0], "x"), "");
        assert_eq!(commands_line(&r[1], "and {} more"), "a, b, c, d and 2 more");
    }
}
