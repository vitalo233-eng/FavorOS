//! Keyboard page: XKB layouts (`input.conf`) and system shortcuts (`shortcuts.conf`).
//! The compositor watches both files and applies changes live.

use crate::xkbcat::{self, Layout};
use crate::{KbChoice, KbKey, LayoutItem, SettingsWindow, ShortcutItem};
use slint::Model;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use favor_input::{shortcuts, Combo, InputConfig, Shortcuts};

const SWITCH: [&str; 11] = ["alt_shift", "ctrl_shift", "win_space", "caps", "alt_space", "ctrl_alt", "shifts", "rctrl", "ralt", "lwin", "custom"];
const CAPS: [&str; 3] = ["caps", "ctrl", "none"];
const COMPOSE: [&str; 6] = ["none", "ralt", "rwin", "menu", "rctrl", "caps"];

thread_local! {
    static CATALOG: Vec<Layout> = xkbcat::catalog();
    /// Layout whose variants the add-dialog shows; `shown` = rows currently listed.
    static DIALOG: std::cell::RefCell<(String, Vec<(String, String)>)> = const { std::cell::RefCell::new((String::new(), Vec::new())) };
}

fn lang(ui: &SettingsWindow) -> &'static str {
    favor_ui::language_code(ui.get_language())
}

fn name_of(ui: &SettingsWindow, code: &str, variant: &str) -> String {
    CATALOG.with(|c| xkbcat::display_name(c, code, variant, lang(ui)))
}

/// Rows for the add dialog: languages (level 1) or variants of one layout (level 2).
fn fill_dialog(ui: &SettingsWindow, cfg: &InputConfig) {
    let level = ui.get_kb_dialog();
    let l = lang(ui);
    let rows: Vec<(String, String, String, String)> = CATALOG.with(|cat| {
        if level == 2 {
            let pick = DIALOG.with(|d| d.borrow().0.clone());
            cat.iter()
                .find(|x| x.code == pick)
                .map(|x| {
                    x.variants
                        .iter()
                        .filter(|v| !cfg.layouts.iter().zip(&cfg.variants).any(|(a, b)| *a == x.code && *b == v.code))
                        .map(|v| {
                            let name = xkbcat::display_name(cat, &x.code, &v.code, l);
                            let detail = if v.code.is_empty() { String::new() } else { v.desc.clone() };
                            (x.code.clone(), v.code.clone(), name, if detail == xkbcat::display_name(cat, &x.code, &v.code, l) { String::new() } else { detail })
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            xkbcat::search(cat, &ui.get_kb_query(), l)
                .into_iter()
                .map(|x| {
                    let name = xkbcat::layout_name(&x.code, &x.desc, l);
                    let detail = if name == x.desc { x.code.clone() } else { format!("{} · {}", x.desc, x.code) };
                    (x.code.clone(), String::new(), name, detail)
                })
                .collect()
        }
    });
    DIALOG.with(|d| d.borrow_mut().1 = rows.iter().map(|r| (r.0.clone(), r.1.clone())).collect());
    let items: Vec<KbChoice> = rows
        .into_iter()
        .map(|(layout, variant, name, detail)| KbChoice { layout: layout.into(), variant: variant.into(), name: name.into(), detail: detail.into() })
        .collect();
    ui.set_kb_choices(ModelRc::new(VecModel::from(items)));
}

fn show_preview(ui: &SettingsWindow, code: &str, variant: &str) {
    ui.set_kb_preview_name(name_of(ui, code, variant).into());
    let keys: Vec<KbKey> = xkbcat::key_labels(code, variant)
        .unwrap_or_default()
        .into_iter()
        .map(|(row, base, shift)| KbKey { row: row as i32, base: base.into(), shift: shift.into() })
        .collect();
    ui.set_kb_keys(ModelRc::new(VecModel::from(keys)));
    ui.set_kb_preview_open(true);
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
    let layouts: Vec<LayoutItem> = cfg
        .layouts
        .iter()
        .zip(cfg.variants.iter())
        .map(|(c, v)| LayoutItem { code: c.to_uppercase().into(), name: name_of(ui, c, v).into() })
        .collect();
    ui.set_kb_layouts(ModelRc::new(VecModel::from(layouts)));
    ui.set_kb_switch(SWITCH.iter().position(|m| *m == cfg.switch).unwrap_or(0) as i32);
    ui.set_kb_caps(CAPS.iter().position(|m| *m == cfg.caps).unwrap_or(0) as i32);
    ui.set_kb_compose(COMPOSE.iter().position(|m| *m == cfg.compose).unwrap_or(0) as i32);
    ui.set_kb_swap_alt_win(cfg.swap_alt_win);
    // The layout shortcut is set under "Layout switching" (as "your own combination"), not here.
    let items: Vec<ShortcutItem> = sc
        .binds
        .iter()
        .filter(|(a, _)| a.as_str() != "layout_next")
        .map(|(a, c)| ShortcutItem { key: a.as_str().into(), combo: c.map(|c| c.to_string().replace('+', " + ")).unwrap_or_default().into() })
        .collect();
    ui.set_kb_layout_combo(
        sc.binds
            .iter()
            .find(|(a, _)| a.as_str() == "layout_next")
            .and_then(|(_, c)| c.map(|c| c.to_string().replace('+', " + ")))
            .unwrap_or_default()
            .into(),
    );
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
    // Keyboard backlight (only laptops that have one): read now and kept in step with the
    // keyboard's own keys while the page is open.
    if let Some((cur, max)) = favor_sys::hardware::read_kbd_backlight() {
        ui.set_kb_light_max(max as f32);
        ui.set_kb_light(cur as f32);
        let weak = ui.as_weak();
        ui.on_kb_light_changed(move || {
            if let Some(ui) = weak.upgrade() {
                // In the background: the LED can take long to answer (embedded controller).
                favor_sys::hardware::set_kbd_backlight_async(ui.get_kb_light().round().max(0.0) as u32);
            }
        });
        // Polled off the UI thread (a read can hang on the embedded controller).
        let weak = ui.as_weak();
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(1000));
            let Some((cur, _)) = favor_sys::hardware::read_kbd_backlight() else { continue };
            let w = weak.clone();
            if slint::invoke_from_event_loop(move || {
                if let Some(ui) = w.upgrade() {
                    if (ui.get_kb_light().round() as u32) != cur {
                        ui.set_kb_light(cur as f32);
                    }
                }
            })
            .is_err()
            {
                return;
            }
        });
    }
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
    {
        let pick = Rc::new(std::cell::Cell::new(0usize));
        let pick2 = pick.clone();
        let run = make(Box::new(move |ui, cfg, _| {
            let Some((code, variant)) = DIALOG.with(|d| d.borrow().1.get(pick2.get()).cloned()) else { return };
            if cfg.layouts.len() < 4 && !cfg.layouts.iter().zip(&cfg.variants).any(|(a, b)| *a == code && *b == variant) {
                cfg.layouts.push(code);
                cfg.variants.push(variant);
            }
            ui.set_kb_dialog(0);
        }));
        ui.on_kb_add(move |i| {
            pick.set(i.max(0) as usize);
            run();
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_kb_search(move |_| {
            if let Some(ui) = weak.upgrade() {
                fill_dialog(&ui, &state.borrow().0);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_kb_open(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let Some((code, _)) = DIALOG.with(|d| d.borrow().1.get(i.max(0) as usize).cloned()) else { return };
            ui.set_kb_pick_name(name_of(&ui, &code, "").into());
            DIALOG.with(|d| d.borrow_mut().0 = code);
            ui.set_kb_selected(-1);
            ui.set_kb_dialog(2);
            fill_dialog(&ui, &state.borrow().0);
            // A layout without variants can be added straight away.
            if ui.get_kb_choices().row_count() == 1 {
                ui.set_kb_selected(0);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_kb_back(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_kb_dialog(1);
                fill_dialog(&ui, &state.borrow().0);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_kb_preview_choice(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some((code, variant)) = DIALOG.with(|d| d.borrow().1.get(i.max(0) as usize).cloned()) {
                show_preview(&ui, &code, &variant);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_kb_preview(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let st = state.borrow();
            if let (Some(c), Some(v)) = (st.0.layouts.get(i as usize), st.0.variants.get(i as usize)) {
                show_preview(&ui, c, v);
            }
        });
    }
    {
        let mv = Rc::new(std::cell::Cell::new((0usize, 0i32)));
        let mv2 = mv.clone();
        let run = make(Box::new(move |_, cfg, _| {
            let (i, d) = mv2.get();
            let j = i as i32 + d;
            if j >= 0 && (j as usize) < cfg.layouts.len() && i < cfg.layouts.len() {
                cfg.layouts.swap(i, j as usize);
                cfg.variants.swap(i, j as usize);
            }
        }));
        ui.on_kb_move(move |i, d| {
            mv.set((i.max(0) as usize, d));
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
        cfg.switch = SWITCH[ui.get_kb_switch().clamp(0, SWITCH.len() as i32 - 1) as usize].to_string();
        cfg.caps = CAPS[ui.get_kb_caps().clamp(0, 2) as usize].to_string();
        cfg.compose = COMPOSE[ui.get_kb_compose().clamp(0, 5) as usize].to_string();
        cfg.swap_alt_win = ui.get_kb_swap_alt_win();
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

/// Re-reads the layout list with names in the current UI language.
pub fn relabel(ui: &SettingsWindow, root: &Path) {
    refresh(ui, &InputConfig::load(root), &Shortcuts::load(root));
}
