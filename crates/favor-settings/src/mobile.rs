//! Settings → Network → Mobile network and NFC. `favor-celld` and `favor-nfcd` do the work; the
//! page asks them and shows what they said. Without a modem or an adapter there is nothing here.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use favor_cell::look::{help, trouble, Help};
use favor_cell::{ask, Ask, Failure, Generation, Network, Settings, State};
use favor_config::i18n::{pick, size};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{MobileUi, SettingsWindow};

const NET_PAGE: i32 = 4;
const EVERY: Duration = Duration::from_secs(2);

static ASKED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static SHOWN: RefCell<Option<(State, &'static str)>> = const { RefCell::new(None) };
}

fn failure(f: Failure) -> &'static str {
    match f {
        Failure::NoService => pick("Служба мобильной связи не запущена", "The mobile network service does not run", "Служба мобільного зв'язку не запущена"),
        Failure::Denied => pick("Не разрешено", "Not allowed", "Не дозволено"),
        Failure::NotSaved => pick("Не удалось сохранить", "Could not save", "Не вдалося зберегти"),
        _ => pick("Не получилось", "It did not work", "Не вийшло"),
    }
}

fn limit_name(g: Generation) -> &'static str {
    match g {
        Generation::None => pick("Автоматически", "Automatic", "Автоматично"),
        Generation::G5 => pick("До 5G", "Up to 5G", "До 5G"),
        Generation::G4 => pick("До 4G", "Up to 4G", "До 4G"),
        Generation::G3 => pick("До 3G", "Up to 3G", "До 3G"),
        Generation::G2 => pick("Только 2G", "2G only", "Лише 2G"),
    }
}

/// The newest one the modem has is what «Automatic» means.
fn limits(s: &State) -> Vec<Generation> {
    let mut v = vec![Generation::None];
    v.extend(s.limits.iter().skip(1));
    if !v.contains(&s.settings.limit) {
        v.push(s.settings.limit);
    }
    v
}

fn status(s: &State) -> String {
    let (words, _) = trouble(Some(s));
    if !words.is_empty() {
        return words.into();
    }
    let mut v = vec![s.generation.label().to_string()];
    if s.network == Network::Roaming {
        v.push(pick("роуминг", "roaming", "роумінг").into());
    }
    if s.online {
        v.push(pick("интернет через SIM-карту", "internet over the SIM card", "інтернет через SIM-картку").into());
    }
    v.retain(|w| !w.is_empty());
    if v.is_empty() { pick("Подключено", "Connected", "Підключено").into() } else { v.join(" · ") }
}

fn show(ui: &SettingsWindow, s: State) {
    let g = ui.global::<MobileUi>();
    let lang = favor_config::i18n::lang();
    let old = SHOWN.with(|o| o.borrow_mut().replace((s.clone(), lang)));
    g.set_shown(s.present);
    g.set_on(s.settings.radio);
    let helped = trouble(Some(&s)).1;
    g.set_ready(matches!(s.network, Network::Home | Network::Roaming));
    g.set_operator(s.operator.as_str().into());
    g.set_status(status(&s).into());
    g.set_bars(i32::from(s.bars));
    // The switch in the same row turns it on.
    g.set_action(if helped == Help::Unlock { help(helped) } else { "" }.into());
    g.set_internet(s.settings.internet);
    g.set_roaming(s.settings.roaming);
    let all = limits(&s);
    if old.as_ref().is_none_or(|(o, l)| *l != lang || limits(o) != all) {
        g.set_limits(ModelRc::new(VecModel::from(all.iter().map(|l| limit_name(*l).into()).collect::<Vec<SharedString>>())));
    }
    g.set_limit(all.iter().position(|l| *l == s.settings.limit).unwrap_or(0) as i32);
    g.set_apn(s.settings.apn.as_str().into());
    g.set_apn_user(s.settings.apn_user.as_str().into());
    g.set_apn_password(s.settings.apn_password.as_str().into());
    g.set_used(format!("↓ {} · ↑ {}", size(s.received), size(s.sent)).into());
}

fn show_nfc(ui: &SettingsWindow, a: favor_nfcore::Answer) {
    let g = ui.global::<MobileUi>();
    let Ok(s) = a else { return g.set_nfc_shown(false) };
    g.set_nfc_shown(s.present);
    g.set_nfc_on(s.on);
    g.set_nfc_status(
        if s.trouble {
            pick("Адаптер не запускается", "The adapter does not start", "Адаптер не запускається")
        } else {
            pick("Когда экран включён и разблокирован; ничего не открывается само", "While the screen is on and unlocked; nothing opens by itself", "Коли екран увімкнено й розблоковано; нічого не відкривається само")
        }
        .into(),
    );
}

fn look(ui: &SettingsWindow) {
    if ASKED.swap(true, Ordering::SeqCst) {
        return;
    }
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let (mobile, nfc) = (favor_cell::state(), favor_nfcore::state());
        ASKED.store(false, Ordering::SeqCst);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            match mobile {
                Ok(s) => show(&ui, s),
                Err(_) => ui.global::<MobileUi>().set_shown(false),
            }
            show_nfc(&ui, nfc);
        });
    });
}

fn change(ui: &SettingsWindow, f: impl FnOnce(&mut Settings, &State)) {
    let Some((s, _)) = SHOWN.with(|o| o.borrow().clone()) else { return };
    let mut set = s.settings.clone();
    f(&mut set, &s);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let done = ask(&Ask::Set(set));
        let now = favor_cell::state();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let g = ui.global::<MobileUi>();
            match done {
                Ok(_) => {
                    g.set_message("".into());
                    g.set_editing(false);
                }
                Err(f) => g.set_message(failure(f).into()),
            }
            if let Ok(s) = now {
                show(&ui, s);
            }
        });
    });
}

fn open(program: &str) {
    if let Err(err) = std::process::Command::new(program).spawn() {
        eprintln!("[favor-settings] {program}: {err}");
    }
}

pub fn wire(ui: &SettingsWindow) {
    let g = ui.global::<MobileUi>();
    macro_rules! on {
        ($set:ident, |$ui:ident $(, $a:ident)*| $body:expr) => {{
            let weak = ui.as_weak();
            g.$set(move |$($a),*| {
                let Some($ui) = weak.upgrade() else { return };
                $body
            });
        }};
    }
    on!(on_toggle, |ui, v| change(&ui, |s, _| s.radio = v));
    on!(on_choose_internet, |ui, v| change(&ui, |s, _| s.internet = v));
    on!(on_choose_roaming, |ui, v| change(&ui, |s, _| s.roaming = v));
    on!(on_choose_limit, |ui, i| change(&ui, |s, now| s.limit = limits(now).get(i as usize).copied().unwrap_or_default()));
    on!(on_save_apn, |ui, name, user, password| change(&ui, |s, _| {
        (s.apn, s.apn_user, s.apn_password) = (name.trim().into(), user.trim().into(), password.into());
    }));
    g.on_act(|| open("favor-phone"));
    g.on_open_nfc(|| open("favor-nfc"));
    on!(on_toggle_nfc, |ui, v| {
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let a = favor_nfcore::set(v).or_else(|_| favor_nfcore::state());
            let _ = weak.upgrade_in_event_loop(move |ui| show_nfc(&ui, a));
        });
    });

    look(ui);
    let timer = Rc::new(slint::Timer::default());
    let keep = timer.clone();
    let weak = ui.as_weak();
    timer.start(slint::TimerMode::Repeated, EVERY, move || {
        let _ = &keep;
        if let Some(ui) = weak.upgrade().filter(|ui| ui.get_section() == NET_PAGE && ui.window().is_visible()) {
            look(&ui);
        }
    });
}

fn example() -> State {
    State {
        present: true,
        sim: favor_cell::Sim::Ready,
        network: Network::Home,
        operator: "Mobile".into(),
        generation: Generation::G5,
        bars: 3,
        calls: true,
        limits: vec![Generation::G5, Generation::G4, Generation::G3, Generation::G2],
        online: true,
        received: 1_342_177_280,
        sent: 96_468_992,
        ..State::default()
    }
}

pub fn demo_data(ui: &SettingsWindow) {
    show(ui, example());
    show_nfc(ui, Ok(favor_nfcore::State { present: true, on: true, looking: true, trouble: false }));
}

pub fn demo_locked(ui: &SettingsWindow) {
    demo_data(ui);
    show(ui, State { sim: favor_cell::Sim::Pin { tries: Some(3) }, network: Network::Off, operator: String::new(), bars: 0, online: false, ..example() });
    ui.global::<MobileUi>().set_editing(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_generation_is_automatic() {
        let mut s = example();
        assert_eq!(limits(&s), [Generation::None, Generation::G4, Generation::G3, Generation::G2]);
        s.settings.limit = Generation::G5;
        assert_eq!(limits(&s).last(), Some(&Generation::G5));
        s.limits.clear();
        s.settings.limit = Generation::None;
        assert_eq!(limits(&s).len(), 1);
    }

    #[test]
    fn a_trouble_comes_before_the_network() {
        let mut s = example();
        assert!(status(&s).starts_with("5G"));
        s.sim = favor_cell::Sim::Missing;
        assert_eq!(status(&s), trouble(Some(&s)).0);
    }
}
