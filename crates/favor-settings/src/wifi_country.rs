//! Network page → country of Wi-Fi: the one of the time zone, or one chosen by hand. Stored in
//! `favor.toml [network]`; favor-init tells the kernel.

use std::cell::RefCell;
use std::rc::Rc;

use favor_config::Settings;
use favor_sys::wifi_country;
use favor_ui::countries;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::SettingsWindow;

fn automatic(ui: &SettingsWindow, lang: &str) -> SharedString {
    match wifi_country::of_zone(&ui.get_timezone_id()) {
        Some(c) => ui.invoke_t_country_by_zone(countries::name(&c, lang).into()),
        None => ui.get_t_country_unknown(),
    }
}

/// Whether an adapter turned the rules of the country down: then the common ones apply.
pub fn refresh_rules(ui: &SettingsWindow) {
    ui.set_wifi_country_refused(wifi_country::refused().is_some());
}

pub fn relabel(ui: &SettingsWindow, lang: &str) {
    refresh_rules(ui);
    let chosen = Settings::load(&favor_config::favor_root()).network.wifi_country;
    ui.set_wifi_country(if chosen.is_empty() { automatic(ui, lang) } else { countries::name(&chosen, lang).into() });
}

pub fn wire(ui: &SettingsWindow) {
    // Codes behind the rows shown; "" is the first one, by the time zone.
    let shown: Rc<RefCell<Vec<&'static str>>> = Rc::default();
    relabel(ui, favor_config::i18n::lang());
    let (weak, rows) = (ui.as_weak(), shown.clone());
    ui.on_wifi_country_query(move |q| {
        let Some(ui) = weak.upgrade() else { return };
        let lang = favor_config::i18n::lang();
        let mut codes = Vec::new();
        let mut names: Vec<SharedString> = Vec::new();
        if q.trim().is_empty() {
            codes.push("");
            names.push(automatic(&ui, lang));
        }
        for (code, name) in countries::find(&q, lang) {
            codes.push(code);
            names.push(name.into());
        }
        *rows.borrow_mut() = codes;
        ui.set_wifi_countries(ModelRc::new(VecModel::from(names)));
    });
    let weak = ui.as_weak();
    ui.on_wifi_country_picked(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(code) = usize::try_from(row).ok().and_then(|r| shown.borrow().get(r).copied()) else { return };
        let root = favor_config::favor_root();
        let mut s = Settings::load(&root);
        s.network.wifi_country = code.into();
        if let Err(e) = s.save(&root) {
            ui.set_wifi_message(e.to_string().into());
        }
        relabel(&ui, favor_config::i18n::lang());
    });
}
