//! Language, date and time: the live clock, network time (status, sync now) and setting the
//! clock by hand.

use std::cell::RefCell;
use std::rc::Rc;

use favor_config::Settings;
use favor_sys::timesync;
use favor_ui::clock;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::SettingsWindow;

thread_local! {
    static TICK: slint::Timer = slint::Timer::default();
}


/// "Synchronized at 14:02 · pool.ntp.org", or why it is not.
fn status_text(st: Option<&timesync::Status>, lang: &str, h24: bool) -> (String, bool) {
    let Some(st) = st else {
        return (favor_config::i18n::pick_in(lang, "Ожидание сети", "Waiting for the network", "Очікування мережі").to_string(), false);
    };
    if st.ok {
        let at = clock::time_text(&clock::from_unix(st.at as libc::time_t), h24, false);
        let what = favor_config::i18n::pick_in(lang, "Сверено в", "Synchronized at", "Звірено о").to_string();
        (format!("{what} {at} · {}", st.server), true)
    } else {
        (favor_config::i18n::pick_in(lang, "Нет связи с серверами времени", "No connection to the time servers", "Немає зв'язку з серверами часу").to_string(), false)
    }
}

/// "Light theme from 7:42" — when the automatic theme changes next.
fn theme_schedule(ui: &SettingsWindow, lang: &str) -> String {
    let base = favor_config::i18n::pick_in(lang, "Светлая днём, тёмная после заката", "Light by day, dark after sunset", "Світла вдень, темна після заходу сонця").to_string();
    let Some((lat, lon)) = favor_ui::zones::coords(&ui.get_timezone_id()) else { return base };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let Some(next) = favor_config::sun::next_change(lat, lon, now) else { return base };
    let at = clock::time_text(&clock::from_unix(next as libc::time_t), ui.get_clock_24h(), false);
    if favor_config::sun::is_dark(lat, lon, now) {
        format!("{base} · {} {at}", favor_config::i18n::pick_in(lang, "светлая с", "light from", "світла з").to_string())
    } else {
        format!("{base} · {} {at}", favor_config::i18n::pick_in(lang, "тёмная с", "dark from", "темна з").to_string())
    }
}

fn tick(ui: &SettingsWindow, lang: &str) {
    if ui.get_section() == 0 || ui.get_theme_schedule().is_empty() {
        ui.set_theme_schedule(theme_schedule(ui, lang).into());
    }
    let now = clock::now(&ui.get_timezone_id());
    let h24 = ui.get_clock_24h();
    ui.set_now_time(clock::time_text(&now, h24, true).into());
    let mut date = clock::full_date(&now, lang);
    if let Some(c) = date.get(..1) {
        date = c.to_uppercase() + &date[1..];
    }
    ui.set_now_date(date.into());
    let st = timesync::Status::load(&timesync::status_file());
    let (text, ok) = if ui.get_auto_time() {
        status_text(st.as_ref(), lang, h24)
    } else {
        (favor_config::i18n::pick_in(lang, "Выключено: дата и время задаются ниже", "Off: the date and time are set below", "Вимкнено: дата і час задаються нижче").to_string(), false)
    };
    ui.set_ntp_status(text.into());
    ui.set_ntp_ok(ok);
}

/// Fills the date/time steppers with the current local time.
fn load_manual(ui: &SettingsWindow) {
    let (y, mo, d, h, mi, _) = timesync::local_now();
    ui.set_man_year(y);
    ui.set_man_month(mo as i32);
    ui.set_man_day(d as i32);
    ui.set_man_hour(h as i32);
    ui.set_man_minute(mi as i32);
    ui.set_time_error(SharedString::new());
}

pub fn relabel(ui: &SettingsWindow, lang: &str) {
    let months: Vec<SharedString> = clock::month_names(lang).into_iter().map(Into::into).collect();
    ui.set_month_names(ModelRc::new(VecModel::from(months)));
    tick(ui, lang);
}

pub fn wire(ui: &SettingsWindow, settings: Rc<RefCell<Settings>>) {
    let lang = settings.borrow().locale.language.clone();
    relabel(ui, &lang);
    load_manual(ui);
    {
        let (weak, s) = (ui.as_weak(), settings.clone());
        TICK.with(|t| {
            t.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), move || {
                if let Some(ui) = weak.upgrade() {
                    // Only the clock and appearance pages show live time data.
                    if ui.get_section() == 2 || ui.get_section() == 0 {
                        tick(&ui, &s.borrow().locale.language);
                    }
                }
            });
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_manual_mode(move || {
            if let Some(ui) = weak.upgrade() {
                load_manual(&ui);
            }
        });
    }
    {
        let (weak, s) = (ui.as_weak(), settings.clone());
        ui.on_sync_now(move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_ntp_busy() {
                return;
            }
            ui.set_ntp_busy(true);
            let weak = ui.as_weak();
            let lang = s.borrow().locale.language.clone();
            std::thread::spawn(move || {
                timesync::sync();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_ntp_busy(false);
                        tick(&ui, &lang);
                    }
                });
            });
        });
    }
    {
        let (weak, s) = (ui.as_weak(), settings);
        ui.on_set_time(move || {
            let Some(ui) = weak.upgrade() else { return };
            let lang = s.borrow().locale.language.clone();
            let t = timesync::local_to_unix(
                ui.get_man_year(),
                ui.get_man_month() as u32,
                ui.get_man_day() as u32,
                ui.get_man_hour() as u32,
                ui.get_man_minute() as u32,
                0,
            );
            let err = match t {
                None => favor_config::i18n::pick_in(&lang, "Такой даты не существует", "This date does not exist", "Такої дати не існує").to_string(),
                Some(t) => match timesync::set_clock(t as f64) {
                    Ok(()) => String::new(),
                    Err(e) => format!("{}: {e}", favor_config::i18n::pick_in(&lang, "Не удалось установить время", "Cannot set the clock", "Не вдалося встановити час").to_string()),
                },
            };
            ui.set_time_error(err.into());
            tick(&ui, &lang);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_lines() {
        let ok = timesync::Status { ok: true, at: 0, server: "pool.ntp.org".into(), ..Default::default() };
        let (t, good) = status_text(Some(&ok), "ru", true);
        assert!(good && t.starts_with("Сверено в ") && t.ends_with("· pool.ntp.org"), "{t}");
        let bad = timesync::Status { ok: false, ..Default::default() };
        assert_eq!(status_text(Some(&bad), "uk", true).0, "Немає зв'язку з серверами часу");
        assert!(!status_text(None, "en", true).1);
    }
}
