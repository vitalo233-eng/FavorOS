//! Keyboard page: XKB layouts (`input.conf`) and system shortcuts (`shortcuts.conf`).
//! The compositor watches both files and applies changes live.

use crate::{LayoutItem, SettingsWindow, ShortcutItem};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use wili_input::{shortcuts, Combo, InputConfig, Shortcuts};

/// XKB layout code and its native name.
const CATALOG: &[(&str, &str)] = &[
    ("us", "English (US)"),
    ("gb", "English (UK)"),
    ("ru", "Русская"),
    ("ua", "Українська"),
    ("by", "Беларуская"),
    ("kz", "Қазақша"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("it", "Italiano"),
    ("pl", "Polski"),
    ("cz", "Čeština"),
    ("tr", "Türkçe"),
    ("ge", "ქართული"),
    ("am", "Հայերեն"),
    ("az", "Azərbaycan"),
    ("uz", "Oʻzbek"),
    ("il", "עברית"),
    ("gr", "Ελληνικά"),
];
const SWITCH: [&str; 4] = ["alt_shift", "ctrl_shift", "win_space", "caps"];
const CAPS: [&str; 3] = ["caps", "ctrl", "none"];

fn name_of(code: &str) -> String {
    CATALOG.iter().find(|(c, _)| *c == code).map(|(_, n)| n.to_string()).unwrap_or_else(|| code.to_uppercase())
}

/// Physical key name for a typed character, so shortcuts recorded in the Russian or
/// Ukrainian layout bind the same physical keys as in the US layout.
fn key_from_text(text: &str) -> Option<&'static str> {
    const RU: &str = "йцукенгшщзфывапролдячсмить";
    const UA: &str = "йцукенгшщзфівапролдячсмить";
    const US: &str = "qwertyuiopasdfghjklzxcvbnm";
    let c = text.chars().next()?.to_lowercase().next()?;
    let idx = RU.chars().position(|x| x == c).or_else(|| UA.chars().position(|x| x == c));
    let latin = match idx {
        Some(i) => US.chars().nth(i)?,
        None => c,
    };
    let special = match text {
        "\u{1b}" => "Escape",
        "\t" => "Tab",
        " " => "Space",
        "\n" | "\r" => "Enter",
        "\u{8}" => "Backspace",
        "\u{7f}" => "Delete",
        // Slint private-use codes for navigation and function keys.
        "\u{f700}" => "Up",
        "\u{f701}" => "Down",
        "\u{f702}" => "Left",
        "\u{f703}" => "Right",
        "\u{f704}" => "F1",
        "\u{f705}" => "F2",
        "\u{f706}" => "F3",
        "\u{f707}" => "F4",
        "\u{f708}" => "F5",
        "\u{f709}" => "F6",
        "\u{f70a}" => "F7",
        "\u{f70b}" => "F8",
        "\u{f70c}" => "F9",
        "\u{f70d}" => "F10",
        "\u{f70e}" => "F11",
        "\u{f70f}" => "F12",
        "\u{f729}" => "Home",
        "\u{f72b}" => "End",
        "\u{f72c}" => "PageUp",
        "\u{f72d}" => "PageDown",
        _ => "",
    };
    if !special.is_empty() {
        return Some(special);
    }
    let up = latin.to_ascii_uppercase();
    shortcuts::key_code(&up.to_string()).and_then(shortcuts::key_name)
}

fn refresh(ui: &SettingsWindow, cfg: &InputConfig, sc: &Shortcuts) {
    let layouts: Vec<LayoutItem> = cfg.layouts.iter().map(|c| LayoutItem { code: c.as_str().into(), name: name_of(c).into() }).collect();
    ui.set_kb_layouts(ModelRc::new(VecModel::from(layouts)));
    let catalog: Vec<LayoutItem> = CATALOG
        .iter()
        .filter(|(c, _)| !cfg.layouts.iter().any(|l| l == c))
        .map(|(c, n)| LayoutItem { code: (*c).into(), name: (*n).into() })
        .collect();
    ui.set_kb_catalog(ModelRc::new(VecModel::from(catalog)));
    ui.set_kb_switch(SWITCH.iter().position(|m| *m == cfg.switch).unwrap_or(0) as i32);
    ui.set_kb_caps(CAPS.iter().position(|m| *m == cfg.caps).unwrap_or(0) as i32);
    let items: Vec<ShortcutItem> = sc
        .binds
        .iter()
        .map(|(a, c)| ShortcutItem { key: a.as_str().into(), combo: c.map(|c| c.to_string().replace('+', " + ")).unwrap_or_default().into() })
        .collect();
    ui.set_kb_shortcuts(ModelRc::new(VecModel::from(items)));
}

fn save(root: &Path, cfg: &InputConfig, sc: &Shortcuts) {
    let _ = std::fs::create_dir_all(root.join("system"));
    let _ = std::fs::write(InputConfig::path(root), cfg.serialize());
    let _ = std::fs::write(Shortcuts::path(root), sc.serialize());
}

/// One edit of the keyboard state from the page.
type Edit = dyn Fn(&SettingsWindow, &mut InputConfig, &mut Shortcuts);

pub fn wire(ui: &SettingsWindow, root: &Path) {
    let root: PathBuf = root.to_path_buf();
    let state = Rc::new(std::cell::RefCell::new((InputConfig::load(&root), Shortcuts::load(&root))));
    {
        let st = state.borrow();
        refresh(ui, &st.0, &st.1);
    }
    let make = |f: Box<Edit>| {
        let weak = ui.as_weak();
        let state = state.clone();
        let root = root.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let (cfg, sc) = &mut *st;
            f(&ui, cfg, sc);
            save(&root, cfg, sc);
            refresh(&ui, cfg, sc);
        }
    };
    let add = Rc::new(std::cell::RefCell::new(String::new()));
    {
        let add2 = add.clone();
        let run = make(Box::new(move |_, cfg, _| {
            let code = add2.borrow().clone();
            if !code.is_empty() && cfg.layouts.len() < 4 && !cfg.layouts.contains(&code) {
                cfg.layouts.push(code);
                cfg.variants.push(String::new());
            }
        }));
        ui.on_kb_add_layout(move |code| {
            *add.borrow_mut() = code.to_string();
            run();
        });
    }
    {
        let idx = Rc::new(std::cell::Cell::new(0usize));
        let idx2 = idx.clone();
        let run = make(Box::new(move |_, cfg, _| {
            let i = idx2.get();
            if cfg.layouts.len() > 1 && i < cfg.layouts.len() {
                cfg.layouts.remove(i);
                if i < cfg.variants.len() {
                    cfg.variants.remove(i);
                }
            }
        }));
        ui.on_kb_remove_layout(move |i| {
            idx.set(i.max(0) as usize);
            run();
        });
    }
    ui.on_kb_modes_changed(make(Box::new(|ui, cfg, _| {
        cfg.switch = SWITCH[ui.get_kb_switch().clamp(0, 3) as usize].to_string();
        cfg.caps = CAPS[ui.get_kb_caps().clamp(0, 2) as usize].to_string();
    })));
    ui.on_kb_reset(make(Box::new(|_, _, sc| *sc = Shortcuts::default())));
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let root = root.clone();
        ui.on_kb_clear(move |action| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            st.1.set(action.as_str(), None);
            save(&root, &st.0, &st.1);
            refresh(&ui, &st.0, &st.1);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_kb_record(move |action, text, ctrl, alt, shift, meta| {
            let Some(ui) = weak.upgrade() else { return };
            let plain = !ctrl && !alt && !shift && !meta;
            let mut st = state.borrow_mut();
            match key_from_text(text.as_str()) {
                Some("Escape") if plain => {}
                Some("Backspace") if plain => st.1.set(action.as_str(), None),
                Some(name) => {
                    if let Some(code) = shortcuts::key_code(name) {
                        let combo = Combo { ctrl, alt, shift, sup: meta, key: code };
                        st.1.set(action.as_str(), Some(combo));
                    }
                }
                None => return, // modifier alone: keep waiting
            }
            ui.set_kb_recording(SharedString::new());
            save(&root, &st.0, &st.1);
            refresh(&ui, &st.0, &st.1);
        });
    }
}
