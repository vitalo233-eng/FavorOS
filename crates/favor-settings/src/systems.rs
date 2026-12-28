//! Settings → About: which of several systems on a tablet starts by itself. favor-init looks at
//! the systems and keeps the choice; the window only reads what it found and asks.

use std::time::{Duration, Instant};

use favor_sys::systems::{known, Systems};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{SettingsWindow, SystemsUi};

/// Read by favor-init; only administrators may write there.
const REQUEST: &str = "/run/favor-power/request";
/// The other partition may have to be mounted first.
const PATIENCE: Duration = Duration::from_secs(8);

fn show(ui: &SettingsWindow, systems: Option<&Systems>) {
    let g = ui.global::<SystemsUi>();
    let (card, inside) = (g.get_tr_card(), g.get_tr_inside());
    let all = systems.map(|s| s.all.as_slice()).unwrap_or_default();
    let names: Vec<SharedString> = all.iter().map(|s| if s.card { &card } else { &inside }.replace("{}", &s.name).into()).collect();
    g.set_names(ModelRc::new(VecModel::from(names)));
    g.set_first(systems.and_then(|s| s.all.iter().position(|x| x.partition == s.first)).map_or(0, |i| i as i32));
}

fn ask(partition: &str) -> bool {
    if std::fs::write(REQUEST, format!("start {partition}\n")).is_err() {
        return false;
    }
    let until = Instant::now() + PATIENCE;
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(150));
        if known().is_some_and(|s| s.first == partition) {
            return true;
        }
    }
    false
}

pub fn wire(ui: &SettingsWindow) {
    let g = ui.global::<SystemsUi>();
    show(ui, known().as_ref());
    let weak = ui.as_weak();
    g.on_choose(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(partition) = known().and_then(|s| s.all.get(i as usize).map(|x| x.partition.clone())) else { return };
        let g = ui.global::<SystemsUi>();
        g.set_failed(false);
        g.set_busy(true);
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let done = ask(&partition);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let g = ui.global::<SystemsUi>();
                g.set_busy(false);
                g.set_failed(!done);
                show(&ui, known().as_ref());
            });
        });
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    let system = |partition: &str, name: &str, card| favor_sys::systems::System { partition: partition.into(), name: name.into(), card };
    let all = vec![system("root", "Ubuntu 26.10", false), system("root-sd", "FavorOS", true)];
    show(ui, Some(&Systems { all, first: "root-sd".into() }));
}
