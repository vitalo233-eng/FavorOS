//! Settings → Power: the battery, its health, where charging stops, what drains it. What needs
//! rights is done by the service `favor-power --service`.

use std::cell::OnceCell;
use std::path::Path;
use std::sync::mpsc::{channel, Sender};
use std::time::Duration;

use favor_config::{tr, PowerProfile};
use favor_power::hw::{Battery, LimitKind, Sys};
use favor_power::{ask, usage, Failure, Request, State, LIMITS};
use favor_sys::power::{kept_at_limit, weak_source, BatteryState};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::watched::Watched;
use crate::{BatteryUi, BusyProgram, SettingsWindow};

const MEASURE: Duration = Duration::from_secs(2);
const PROGRAMS: usize = 6;

fn on(ui: &SettingsWindow) -> BatteryUi<'_> {
    ui.global::<BatteryUi>()
}

fn duration(min: u32) -> String {
    let (h, m) = (min / 60, min % 60);
    match (h, m) {
        (0, m) => tr!("{} мин", "{} min", "{} хв", m),
        (h, 0) => tr!("{} ч", "{} h", "{} год", h),
        (h, m) => tr!("{} ч {} мин", "{} h {} min", "{} год {} хв", h, m),
    }
}

fn state_text(b: &Battery, on_ac: bool, limit: Option<u8>, long_life: bool) -> String {
    let kept = kept_at_limit(b.percent, limit, long_life);
    match b.state {
        BatteryState::Charging => tr!("Заряжается", "Charging", "Заряджається"),
        BatteryState::Full => tr!("Заряжена полностью", "Fully charged", "Заряджена повністю"),
        s if weak_source(s, b.percent, on_ac, kept) => tr!(
            "Подключено, но источник слабый: батарея понемногу садится",
            "Plugged in, but the source is weak: the battery is slowly draining",
            "Підключено, але джерело слабке: батарея потроху сідає"
        ),
        BatteryState::Discharging if !on_ac => tr!("Работает от аккумулятора", "On battery", "Працює від акумулятора"),
        _ if on_ac && kept && limit.is_some_and(|l| l < 100) => {
            tr!("Зарядное подключено, заряд держится на {}%", "Plugged in, kept at {}%", "Зарядне підключено, заряд тримається на {}%", limit.unwrap_or(100))
        }
        _ if on_ac => tr!("Зарядное подключено, не заряжается", "Plugged in, not charging", "Зарядне підключено, не заряджається"),
        _ => tr!("Работает от аккумулятора", "On battery", "Працює від акумулятора"),
    }
}

fn show_battery(ui: &SettingsWindow, b: Option<&Battery>, on_ac: bool, limit: Option<u8>, long_life: bool) {
    on(ui).set_has_battery(b.is_some());
    let Some(b) = b else { return };
    on(ui).set_percent(b.percent.into());
    on(ui).set_charging(b.state == BatteryState::Charging);
    on(ui).set_plugged(on_ac);
    on(ui).set_state_text(state_text(b, on_ac, limit, long_life).into());
    on(ui).set_time_text(
        match (b.state, b.minutes) {
            (BatteryState::Discharging, Some(m)) => tr!("Хватит примерно на {}", "About {} left", "Вистачить приблизно на {}", duration(m)),
            (BatteryState::Charging, Some(m)) => tr!("Зарядится примерно через {}", "Charged in about {}", "Зарядиться приблизно за {}", duration(m)),
            _ => String::new(),
        }
        .into(),
    );
    on(ui).set_watts(b.watts.map(|w| tr!("{} Вт", "{} W", "{} Вт", format!("{w:.1}"))).unwrap_or_default().into());
    on(ui).set_health(b.health.map(|h| format!("{h}%")).unwrap_or_default().into());
    on(ui).set_cycles(b.cycles.map(|c| c.to_string()).unwrap_or_default().into());
}

pub fn failure_text(f: Failure) -> String {
    match f {
        Failure::NoService => tr!(
            "Служба питания не отвечает, поэтому настройки аккумулятора сейчас не показаны.",
            "The power service does not answer, so the battery settings are not shown now.",
            "Служба живлення не відповідає, тому налаштування акумулятора зараз не показані."
        ),
        Failure::Denied => tr!(
            "Менять это может только тот, кто сейчас вошёл в систему.",
            "Only the person signed in now can change this.",
            "Змінювати це може лише той, хто зараз увійшов у систему."
        ),
        Failure::Refused => tr!(
            "Этот компьютер не принял такое ограничение. Осталось прежнее.",
            "This computer did not accept that limit. The one before stays.",
            "Цей комп'ютер не прийняв такого обмеження. Залишилося попереднє."
        ),
        Failure::Unsupported | Failure::BadRequest | Failure::TooLow => tr!(
            "Этот компьютер так не умеет.",
            "This computer cannot do that.",
            "Цей комп'ютер так не вміє."
        ),
        Failure::NotSaved => tr!(
            "Не удалось сохранить настройку: диск недоступен для записи или заполнен.",
            "The setting could not be saved: the disk is full or cannot be written.",
            "Не вдалося зберегти налаштування: диск заповнений або недоступний для запису."
        ),
    }
}

fn show_state(ui: &SettingsWindow, s: &State) {
    on(ui).set_service(true);
    on(ui).set_limit_kind(match s.limit_kind {
        LimitKind::None => 0,
        LimitKind::Percent => 1,
        LimitKind::Switch => 2,
    });
    let at = LIMITS.iter().position(|l| Some(*l) == s.limit);
    // Outside the control: none of the three is marked.
    on(ui).set_limit_index(at.map_or(-9, |i| i as i32));
    on(ui).set_limit_text(match s.limit {
        Some(l) if at.is_none() => tr!("Сейчас {}%", "Now {}%", "Зараз {}%", l).into(),
        _ => Default::default(),
    });
    on(ui).set_protects(s.protects);
    on(ui).set_modes(s.modes);
    on(ui).set_on_battery(match (s.config.auto_ac_battery_switch, s.config.battery_profile) {
        (false, _) => 0,
        (true, PowerProfile::PowerSaver) => 1,
        (true, PowerProfile::Balanced) => 2,
        (true, PowerProfile::Performance) => 3,
    });
    on(ui).set_low_saver(s.config.low_battery_saver);
}

fn show_programs(ui: &SettingsWindow, list: Vec<(String, u8)>) {
    let rows: Vec<BusyProgram> = list.into_iter().map(|(n, s)| BusyProgram { name: n.into(), share: s.into() }).collect();
    on(ui).set_measuring(false);
    on(ui).set_programs(ModelRc::new(VecModel::from(rows)));
}

/// Requests go out one after another, away from the window's thread; the answer is shown whole,
/// so a switch the service did not turn goes back.
fn requests(ui: &SettingsWindow) -> Sender<Request> {
    let (tx, rx) = channel::<Request>();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let mut last: Option<State> = None;
        for req in rx {
            let answer = ask(&req);
            if req == Request::State && answer.is_ok() && answer.as_ref().ok() == last.as_ref() {
                continue;
            }
            if let Ok(s) = &answer {
                last = Some(s.clone());
            } else if matches!(answer, Err(Failure::NoService)) {
                last = None;
            }
            let shown = last.clone();
            let quiet = req == Request::State;
            let sent = weak.upgrade_in_event_loop(move |ui| match answer {
                Ok(s) => {
                    show_state(&ui, &s);
                    if !quiet || !on(&ui).get_service() {
                        on(&ui).set_message(Default::default());
                    }
                }
                Err(f) => {
                    match &shown {
                        Some(s) => show_state(&ui, s),
                        None => on(&ui).set_service(false),
                    }
                    // A computer without a battery has nothing to set.
                    if on(&ui).get_has_battery() || !quiet {
                        on(&ui).set_message(failure_text(f).into());
                    }
                }
            });
            if sent.is_err() {
                return;
            }
        }
    });
    tx
}

thread_local! {
    static SERVICE: OnceCell<Sender<Request>> = const { OnceCell::new() };
}

/// Measures while the page is looked at.
pub fn shown(ui: &SettingsWindow, page: i32) {
    static PAGE: Watched = Watched::new();
    let here = page == crate::power::POWER_PAGE;
    if here {
        let sys = Sys::default();
        show_battery(ui, sys.battery().as_ref(), sys.on_ac(), sys.limit(), sys.protects());
    }
    let ask_state = SERVICE.with(|s| s.get_or_init(|| requests(ui)).clone());
    let weak = ui.as_weak();
    let (sys, proc) = (Sys::default(), Path::new("/proc"));
    let mut before: Option<(std::time::Instant, usage::Sample)> = None;
    let mut turn = 0u32;
    PAGE.shown(here, move || {
        let (battery, on_ac, limit, long_life) = (sys.battery(), sys.on_ac(), sys.limit(), sys.protects());
        if weak.upgrade_in_event_loop(move |ui| show_battery(&ui, battery.as_ref(), on_ac, limit, long_life)).is_err() {
            return false;
        }
        if turn.is_multiple_of(3) && ask_state.send(Request::State).is_err() {
            return false;
        }
        turn = turn.wrapping_add(1);
        // The page was away: what was measured before says nothing about now.
        let old = before.take().filter(|b| b.0.elapsed() < MEASURE).map(|b| b.1).unwrap_or_else(|| usage::sample(proc));
        std::thread::sleep(MEASURE);
        let now = usage::sample(proc);
        let list = usage::busiest(&old, &now, PROGRAMS);
        before = Some((std::time::Instant::now(), now));
        weak.upgrade_in_event_loop(move |ui| show_programs(&ui, list)).is_ok()
    });
}

pub fn wire(ui: &SettingsWindow) {
    let tx = SERVICE.with(|s| s.get_or_init(|| requests(ui)).clone());
    let send = tx.clone();
    on(ui).on_limit_chosen(move |i| {
        let _ = send.send(Request::Limit(LIMITS[i.clamp(0, 2) as usize]));
    });
    let send = tx.clone();
    on(ui).on_protect_chosen(move |on| {
        let _ = send.send(Request::Limit(if on { 80 } else { 100 }));
    });
    let send = tx.clone();
    on(ui).on_on_battery_chosen(move |i| {
        let _ = send.send(Request::OnBattery(match i {
            1 => Some(PowerProfile::PowerSaver),
            2 => Some(PowerProfile::Balanced),
            3 => Some(PowerProfile::Performance),
            _ => None,
        }));
    });
    let send = tx.clone();
    on(ui).on_low_saver_chosen(move |on| {
        let _ = send.send(Request::LowSaver(on));
    });
    let weak = ui.as_weak();
    on(ui).on_open_monitor(move || {
        if std::process::Command::new("favor-monitor").spawn().map(|mut c| std::thread::spawn(move || c.wait())).is_err() {
            if let Some(ui) = weak.upgrade() {
                on(&ui).set_message(tr!("Не удалось открыть эту программу.", "That program could not be opened.", "Не вдалося відкрити цю програму.").into());
            }
        }
    });
}

pub fn demo_data(ui: &SettingsWindow) {
    let battery = Battery { percent: 68, state: BatteryState::Discharging, minutes: Some(222), watts: Some(11.4), health: Some(91), cycles: Some(214) };
    show_battery(ui, Some(&battery), false, Some(80), false);
    show_state(ui, &State { limit_kind: LimitKind::Percent, limit: Some(80), protects: true, modes: true, config: Default::default() });
    show_programs(ui, vec![("firefox".into(), 46), ("steam".into(), 21), ("favor-comp".into(), 12), ("telegram-desktop".into(), 5)]);
}

/// The cable is in and gives too little.
pub fn demo_weak(ui: &SettingsWindow) {
    let battery = Battery { percent: 42, state: BatteryState::Discharging, minutes: Some(510), watts: Some(2.1), health: Some(97), cycles: Some(31) };
    show_battery(ui, Some(&battery), true, None, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_weak_source_is_told_from_no_source_and_from_a_limit() {
        favor_config::i18n::set_lang("en");
        let text = |percent, state, on_ac, limit, long_life| {
            state_text(&Battery { percent, state, minutes: None, watts: None, health: None, cycles: None }, on_ac, limit, long_life)
        };
        let weak = "Plugged in, but the source is weak: the battery is slowly draining";
        assert_eq!(text(42, BatteryState::Discharging, true, None, false), weak);
        assert_eq!(text(42, BatteryState::Discharging, true, Some(80), false), weak);
        assert_eq!(text(42, BatteryState::Discharging, false, None, false), "On battery");
        assert_eq!(text(78, BatteryState::Discharging, true, Some(80), false), "Plugged in, kept at 80%");
        assert_eq!(text(58, BatteryState::Discharging, true, None, true), "Plugged in, not charging");
        assert_eq!(text(100, BatteryState::Discharging, true, None, false), "Plugged in, not charging");
    }
}
