//! Keyboard page: XKB layouts (`input.conf`), layout switch shortcut (`favor.toml`),
//! and system shortcuts (`shortcuts.conf`).
//! The compositor watches all three files via inotify and applies changes live.

use crate::xkbcat::{self, Layout};
use crate::{KbChoice, KbKey, LayoutItem, SettingsWindow, ShortcutItem};
use favor_config::layout_shortcut::{self, LayoutSwitchShortcut, PRESET_LAYOUT_SWITCHES};
use favor_config::Settings;
use favor_input::{shortcuts, Combo, InputConfig, Shortcuts};
use slint::Model;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

const CUSTOM_SWITCH_INDEX: i32 = PRESET_LAYOUT_SWITCHES.len() as i32;
const CAPS: [&str; 3] = ["caps", "ctrl", "none"];
const COMPOSE: [&str; 6] = ["none", "ralt", "rwin", "menu", "rctrl", "caps"];

thread_local! {
    static CATALOG: Vec<Layout> = xkbcat::catalog();
    /// Layout whose variants the add-dialog shows; `shown` = rows currently listed.
    static DIALOG: RefCell<(String, Vec<(String, String)>)> = const { RefCell::new((String::new(), Vec::new())) };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ModFlags {
    ctrl: bool,
    alt: bool,
    shift: bool,
    sup: bool,
}

impl ModFlags {
    fn count(self) -> u8 {
        u8::from(self.ctrl) + u8::from(self.alt) + u8::from(self.shift) + u8::from(self.sup)
    }

    fn union(self, other: Self) -> Self {
        Self {
            ctrl: self.ctrl || other.ctrl,
            alt: self.alt || other.alt,
            shift: self.shift || other.shift,
            sup: self.sup || other.sup,
        }
    }

    fn preview(self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.sup {
            parts.push("Super");
        }
        if parts.is_empty() {
            return String::new();
        }
        if parts.len() == 1 {
            format!("{} + …", parts[0])
        } else {
            parts.join(" + ")
        }
    }
}

/// Identifies a Slint modifier key event text (`\u{0010}`..`\u{0018}`).
fn modifier_from_text(text: &str) -> Option<ModFlags> {
    match text {
        "\u{0010}" | "\u{0015}" => Some(ModFlags { shift: true, ..Default::default() }),
        "\u{0011}" | "\u{0016}" => Some(ModFlags { ctrl: true, ..Default::default() }),
        "\u{0012}" | "\u{0013}" => Some(ModFlags { alt: true, ..Default::default() }),
        "\u{0017}" | "\u{0018}" => Some(ModFlags { sup: true, ..Default::default() }),
        _ => None,
    }
}

/// Outcome of feeding a key press/release into [`KeyRecorder`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum RecordOutcome {
    /// Still waiting for more keys; update live preview text.
    Waiting(String),
    /// User pressed Escape to cancel recording.
    Cancel,
    /// User pressed Backspace to unbind the shortcut.
    Clear,
    /// Recorded a validated layout-switching shortcut (modifier-only or key combo).
    CommitLayout(LayoutSwitchShortcut),
    /// Recorded a standard system shortcut combo.
    CommitSystem(Combo),
}

/// Captures key presses and releases for both system shortcuts and the custom
/// layout-switch shortcut (including Windows-style modifier-only chords on release).
#[derive(Debug, Default)]
struct KeyRecorder {
    held: ModFlags,
    peak: ModFlags,
}

impl KeyRecorder {
    fn reset(&mut self) {
        self.held = ModFlags::default();
        self.peak = ModFlags::default();
    }

    fn on_press(
        &mut self,
        action: &str,
        text: &str,
        ctrl: bool,
        alt: bool,
        shift: bool,
        meta: bool,
    ) -> RecordOutcome {
        let ev_mods = ModFlags { ctrl, alt, shift, sup: meta };
        if let Some(key_mod) = modifier_from_text(text) {
            self.held = self.held.union(ev_mods).union(key_mod);
            self.peak = self.peak.union(self.held);
            return RecordOutcome::Waiting(if action == "layout_next" {
                self.peak.preview()
            } else {
                String::new()
            });
        }

        let eff = self.held.union(ev_mods);
        let plain = eff.count() == 0;
        let Some(name) = key_from_text(text) else {
            return RecordOutcome::Waiting(if action == "layout_next" {
                self.peak.preview()
            } else {
                String::new()
            });
        };

        if name == "Escape" && plain {
            self.reset();
            return RecordOutcome::Cancel;
        }
        if name == "Backspace" && plain {
            self.reset();
            return RecordOutcome::Clear;
        }

        if action == "layout_next" {
            let Some(code) = layout_shortcut::key_code(name) else {
                return RecordOutcome::Waiting(self.peak.preview());
            };
            let sc = LayoutSwitchShortcut {
                ctrl: eff.ctrl,
                alt: eff.alt,
                shift: eff.shift,
                sup: eff.sup,
                key: code,
            };
            if sc.is_valid() {
                self.reset();
                return RecordOutcome::CommitLayout(sc);
            }
            return RecordOutcome::Waiting(self.peak.preview());
        }

        if let Some(code) = shortcuts::key_code(name) {
            let combo = Combo {
                ctrl: eff.ctrl,
                alt: eff.alt,
                shift: eff.shift,
                sup: eff.sup,
                key: code,
            };
            self.reset();
            return RecordOutcome::CommitSystem(combo);
        }
        RecordOutcome::Waiting(String::new())
    }

    fn on_release(
        &mut self,
        action: &str,
        text: &str,
        _ctrl: bool,
        _alt: bool,
        _shift: bool,
        _meta: bool,
    ) -> RecordOutcome {
        if action != "layout_next" {
            return RecordOutcome::Waiting(String::new());
        }
        let Some(key_mod) = modifier_from_text(text) else {
            return RecordOutcome::Waiting(self.peak.preview());
        };

        // Commit a modifier-only chord (e.g. Alt+Shift, Ctrl+Shift, Ctrl+Alt) on release.
        if self.peak.count() >= 2 {
            let sc = LayoutSwitchShortcut {
                ctrl: self.peak.ctrl,
                alt: self.peak.alt,
                shift: self.peak.shift,
                sup: self.peak.sup,
                key: 0,
            };
            self.reset();
            return RecordOutcome::CommitLayout(sc);
        }

        // Single modifier tap: clear it and keep waiting for a valid combination.
        if key_mod.ctrl {
            self.held.ctrl = false;
            self.peak.ctrl = false;
        }
        if key_mod.alt {
            self.held.alt = false;
            self.peak.alt = false;
        }
        if key_mod.shift {
            self.held.shift = false;
            self.peak.shift = false;
        }
        if key_mod.sup {
            self.held.sup = false;
            self.peak.sup = false;
        }
        RecordOutcome::Waiting(self.peak.preview())
    }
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
                        .filter(|v| {
                            !cfg.layouts
                                .iter()
                                .zip(&cfg.variants)
                                .any(|(a, b)| *a == x.code && *b == v.code)
                        })
                        .map(|v| {
                            let name = xkbcat::display_name(cat, &x.code, &v.code, l);
                            let detail = if v.code.is_empty() {
                                String::new()
                            } else {
                                v.desc.clone()
                            };
                            (
                                x.code.clone(),
                                v.code.clone(),
                                name,
                                if detail == xkbcat::display_name(cat, &x.code, &v.code, l) {
                                    String::new()
                                } else {
                                    detail
                                },
                            )
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            xkbcat::search(cat, &ui.get_kb_query(), l)
                .into_iter()
                .map(|x| {
                    let name = xkbcat::layout_name(&x.code, &x.desc, l);
                    let detail = if name == x.desc {
                        x.code.clone()
                    } else {
                        format!("{} · {}", x.desc, x.code)
                    };
                    (x.code.clone(), String::new(), name, detail)
                })
                .collect()
        }
    });
    DIALOG.with(|d| {
        d.borrow_mut().1 = rows.iter().map(|r| (r.0.clone(), r.1.clone())).collect()
    });
    let items: Vec<KbChoice> = rows
        .into_iter()
        .map(|(layout, variant, name, detail)| KbChoice {
            layout: layout.into(),
            variant: variant.into(),
            name: name.into(),
            detail: detail.into(),
        })
        .collect();
    ui.set_kb_choices(ModelRc::new(VecModel::from(items)));
}

fn show_preview(ui: &SettingsWindow, code: &str, variant: &str) {
    ui.set_kb_preview_name(name_of(ui, code, variant).into());
    let keys: Vec<KbKey> = xkbcat::key_labels(code, variant)
        .unwrap_or_default()
        .into_iter()
        .map(|(row, base, shift)| KbKey {
            row: row as i32,
            base: base.into(),
            shift: shift.into(),
        })
        .collect();
    ui.set_kb_keys(ModelRc::new(VecModel::from(keys)));
    ui.set_kb_preview_open(true);
}

/// The character the same key gives on the US layout (`я` → `z`).
pub(crate) fn latin_char(c: char) -> Option<char> {
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбюё";
    const UA: &str = "йцукенгшщзхїфівапролджєячсмитьбюґ";
    const US: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`";
    let c = c.to_lowercase().next()?;
    let at = |layout: &str| layout.chars().position(|x| x == c);
    match at(RU).or_else(|| at(UA)) {
        Some(i) => US.chars().nth(i),
        None => Some(c),
    }
}

/// Physical key name for a typed character, so shortcuts recorded in the Russian or
/// Ukrainian layout bind the same physical keys as in the US layout.
pub(crate) fn key_from_text(text: &str) -> Option<&'static str> {
    if modifier_from_text(text).is_some() {
        return None;
    }
    let special = match text {
        "\u{1b}" => "Escape",
        "\t" | "\u{0019}" => "Tab",
        " " => "Space",
        "\n" | "\r" => "Enter",
        "\u{8}" => "Backspace",
        "\u{7f}" => "Delete",
        "\u{0014}" => "CapsLock",
        // Slint private-use codes for navigation, lock, and function keys.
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
        "\u{f727}" => "Insert",
        "\u{f729}" => "Home",
        "\u{f72b}" => "End",
        "\u{f72c}" => "PageUp",
        "\u{f72d}" => "PageDown",
        "\u{f72f}" => "ScrollLock",
        "\u{f730}" => "Pause",
        "\u{f731}" => "Print",
        "\u{f735}" => "Menu",
        _ => "",
    };
    if !special.is_empty() {
        return Some(special);
    }

    let latin = latin_char(text.chars().next()?)?;
    let name_str = match latin {
        '-' | '_' => "Minus".to_string(),
        '=' | '+' => "Equal".to_string(),
        '[' | '{' => "BracketLeft".to_string(),
        ']' | '}' => "BracketRight".to_string(),
        ';' | ':' => "Semicolon".to_string(),
        '\'' | '"' => "Apostrophe".to_string(),
        '`' | '~' => "Grave".to_string(),
        '\\' | '|' => "Backslash".to_string(),
        ',' | '<' => "Comma".to_string(),
        '.' | '>' => "Period".to_string(),
        '/' | '?' => "Slash".to_string(),
        other => other.to_ascii_uppercase().to_string(),
    };
    layout_shortcut::key_code(&name_str).and_then(layout_shortcut::key_name)
}

/// Detects whether `sc` conflicts with any active system shortcut and returns a localized
/// warning string for the UI. Modifier-only shortcuts fire on clean release and therefore do not
/// conflict with key chords like `Alt+Shift+Tab`.
fn find_layout_conflict(
    sc: Option<LayoutSwitchShortcut>,
    shortcuts: &Shortcuts,
    record_shortcut: &str,
) -> String {
    let Some(sc) = sc else {
        return String::new();
    };
    if sc.is_modifier_only() || sc.key == 0 {
        return String::new();
    }

    let conflict_name = find_conflicting_action_name(sc, shortcuts, record_shortcut);
    let Some(name) = conflict_name else {
        return String::new();
    };
    let combo = sc.display_label();
    favor_config::tr!(
        "Конфликт с системным сочетанием «{}» ({}). Измените сочетание или освободите его в списке ниже.",
        "Conflicts with system shortcut «{}» ({}). Choose another shortcut or unbind it below.",
        "Конфлікт із системним поєднанням «{}» ({}). Змініть поєднання або звільніть його в списку нижче.",
        name,
        combo
    )
}

fn find_conflicting_action_name(
    sc: LayoutSwitchShortcut,
    shortcuts: &Shortcuts,
    record_shortcut: &str,
) -> Option<String> {
    // 1. User-configurable system shortcuts (`shortcuts.conf`), excluding legacy `layout_next`.
    for (action, bound) in &shortcuts.binds {
        if action == "layout_next" {
            continue;
        }
        let Some(c) = bound else { continue };
        if c.ctrl == sc.ctrl
            && c.alt == sc.alt
            && c.shift == sc.shift
            && c.sup == sc.sup
            && c.key == sc.key
        {
            return Some(
                shortcuts::action_label(action)
                    .unwrap_or(action.as_str())
                    .to_string(),
            );
        }
    }

    // 2. Screen recording toggle shortcut (`favor.toml [screenshot]`).
    if let Some(rec) = LayoutSwitchShortcut::parse(record_shortcut) {
        if rec == sc {
            return Some(
                favor_config::i18n::pick("Запись экрана", "Screen recording", "Запис екрана")
                    .to_string(),
            );
        }
    }

    // 3. Built-in compositor chords (`Alt+Shift+Tab`, `Alt+Print`, `Shift+Print`, `Super+Q`,
    //    `Ctrl+Alt+Backspace`, `Super+Enter`).
    if let Some(sw) = shortcuts.get("switch_window") {
        if !sw.shift
            && sc.shift
            && sc.ctrl == sw.ctrl
            && sc.alt == sw.alt
            && sc.sup == sw.sup
            && sc.key == sw.key
        {
            return Some(
                favor_config::i18n::pick(
                    "Переключить окно (назад)",
                    "Switch window (backward)",
                    "Перемкнути вікно (назад)",
                )
                .to_string(),
            );
        }
    }
    let screenshot_key = shortcuts.get("screenshot").map(|c| c.key).unwrap_or(99);
    if sc.key == screenshot_key && !sc.ctrl && !sc.sup {
        if sc.alt && !sc.shift {
            return Some(
                favor_config::i18n::pick("Снимок окна", "Window screenshot", "Знімок вікна")
                    .to_string(),
            );
        }
        if sc.shift && !sc.alt {
            return Some(
                favor_config::i18n::pick(
                    "Снимок всего экрана",
                    "Full screenshot",
                    "Знімок усього екрана",
                )
                .to_string(),
            );
        }
    }
    if (sc.ctrl && sc.alt && !sc.shift && !sc.sup && sc.key == 14)
        || (!sc.ctrl && !sc.alt && !sc.shift && sc.sup && sc.key == 16)
    {
        return Some(
            favor_config::i18n::pick("Завершить сеанс", "Quit session", "Завершити сеанс")
                .to_string(),
        );
    }
    if !sc.ctrl && !sc.alt && !sc.shift && sc.sup && sc.key == 28 {
        return Some(
            favor_config::i18n::pick("Терминал", "Terminal", "Термінал").to_string(),
        );
    }

    None
}

/// Resolves the initial layout switch shortcut from `favor.toml` with migration from legacy
/// `input.conf` / `shortcuts.conf` when upgrading.
fn initial_layout_shortcut(
    settings: &Settings,
    cfg: &InputConfig,
    sc: &Shortcuts,
) -> Option<LayoutSwitchShortcut> {
    let raw = settings.keyboard.layout_switch_shortcut.trim();
    if raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("off") {
        return None;
    }
    // Migrate non-default legacy `input.conf` choice if `favor.toml` still holds the default.
    if cfg.switch != "custom"
        && cfg.switch != "alt_shift"
        && raw == favor_config::DEFAULT_LAYOUT_SWITCH
    {
        if let Some(migrated) = LayoutSwitchShortcut::from_legacy_switch(&cfg.switch) {
            return Some(migrated);
        }
    }
    if let Some(parsed) = LayoutSwitchShortcut::parse(raw) {
        return Some(parsed);
    }
    if cfg.switch == "custom" {
        if let Some(c) = sc.get("layout_next") {
            let migrated = LayoutSwitchShortcut {
                ctrl: c.ctrl,
                alt: c.alt,
                shift: c.shift,
                sup: c.sup,
                key: c.key,
            };
            if migrated.is_valid() {
                return Some(migrated);
            }
        }
    }
    None
}

struct KbState {
    input: InputConfig,
    shortcuts: Shortcuts,
    /// True while the user is editing a custom shortcut (even if its value matches a preset).
    custom_open: bool,
    recorder: KeyRecorder,
}

fn refresh(ui: &SettingsWindow, st: &KbState, settings: &Settings) {
    let cfg = &st.input;
    let sc = &st.shortcuts;
    let layouts: Vec<LayoutItem> = cfg
        .layouts
        .iter()
        .zip(cfg.variants.iter())
        .map(|(c, v)| LayoutItem {
            code: c.to_uppercase().into(),
            name: name_of(ui, c, v).into(),
        })
        .collect();
    ui.set_kb_layouts(ModelRc::new(VecModel::from(layouts)));

    let active_switch = LayoutSwitchShortcut::parse(&settings.keyboard.layout_switch_shortcut);
    let switch_idx = if st.custom_open {
        CUSTOM_SWITCH_INDEX
    } else {
        active_switch
            .and_then(|s| s.preset_index())
            .map(|i| i as i32)
            .unwrap_or(CUSTOM_SWITCH_INDEX)
    };
    ui.set_kb_switch(switch_idx);
    ui.set_kb_caps(CAPS.iter().position(|m| *m == cfg.caps).unwrap_or(0) as i32);
    ui.set_kb_compose(COMPOSE.iter().position(|m| *m == cfg.compose).unwrap_or(0) as i32);
    ui.set_kb_swap_alt_win(cfg.swap_alt_win);

    // The layout shortcut is set under "Layout switching", not duplicated in the table below.
    let items: Vec<ShortcutItem> = sc
        .binds
        .iter()
        .filter(|(a, _)| a.as_str() != "layout_next")
        .map(|(a, c)| ShortcutItem {
            key: a.as_str().into(),
            combo: c
                .map(|c| c.to_string().replace('+', " + "))
                .unwrap_or_default()
                .into(),
        })
        .collect();
    ui.set_kb_layout_combo(
        active_switch
            .map(|s| s.display_label())
            .unwrap_or_default()
            .into(),
    );
    ui.set_kb_layout_conflict(
        find_layout_conflict(active_switch, sc, &settings.screenshot.record_shortcut).into(),
    );
    ui.set_kb_shortcuts(ModelRc::new(VecModel::from(items)));
}

fn sync_switch_to_input_conf(cfg: &mut InputConfig, sc: Option<LayoutSwitchShortcut>) {
    // Use XKB `grp:caps_toggle` for bare Caps Lock (keeps Caps LED layout indication);
    // use `"custom"` for everything else so the compositor handles release-triggered
    // modifier chords cleanly without breaking Alt+Shift+Tab.
    cfg.switch = if sc.is_some_and(|s| s.is_caps_lock()) {
        "caps".to_string()
    } else {
        "custom".to_string()
    };
}

fn save(root: &Path, cfg: &InputConfig, sc: &Shortcuts, settings: &Settings) {
    let _ = std::fs::create_dir_all(root.join("system"));
    let _ = std::fs::write(InputConfig::path(root), cfg.serialize());
    let _ = std::fs::write(Shortcuts::path(root), sc.serialize());
    if let Err(e) = settings.save(root) {
        eprintln!("favor-settings: cannot save keyboard settings: {e}");
    }
}

/// One edit of the keyboard state from the page.
type Edit = dyn Fn(&SettingsWindow, &mut KbState, &mut Settings);

pub fn wire(ui: &SettingsWindow, root: &Path, settings: Rc<RefCell<Settings>>) {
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
                favor_sys::hardware::set_kbd_backlight_async(
                    ui.get_kb_light().round().max(0.0) as u32,
                );
            }
        });
        // Polled off the UI thread (a read can hang on the embedded controller).
        let weak = ui.as_weak();
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(1000));
            let Some((cur, _)) = favor_sys::hardware::read_kbd_backlight() else {
                continue;
            };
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

    let input = InputConfig::load(&root);
    let sc = Shortcuts::load(&root);
    let init_switch = initial_layout_shortcut(&settings.borrow(), &input, &sc);
    {
        let mut s = settings.borrow_mut();
        s.keyboard.layout_switch_shortcut = init_switch
            .map(|x| x.render())
            .unwrap_or_else(|| "none".into());
    }
    let custom_open = init_switch.and_then(|s| s.preset_index()).is_none();
    let state = Rc::new(RefCell::new(KbState {
        input,
        shortcuts: sc,
        custom_open,
        recorder: KeyRecorder::default(),
    }));
    {
        refresh(ui, &state.borrow(), &settings.borrow());
    }

    let make = |f: Box<Edit>| {
        let weak = ui.as_weak();
        let state = state.clone();
        let settings = settings.clone();
        let root = root.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let mut s = settings.borrow_mut();
            f(&ui, &mut st, &mut s);
            save(&root, &st.input, &st.shortcuts, &s);
            refresh(&ui, &st, &s);
        }
    };

    {
        let pick = Rc::new(std::cell::Cell::new(0usize));
        let pick2 = pick.clone();
        let run = make(Box::new(move |ui, st, _| {
            let Some((code, variant)) =
                DIALOG.with(|d| d.borrow().1.get(pick2.get()).cloned())
            else {
                return;
            };
            if st.input.layouts.len() < 4
                && !st
                    .input
                    .layouts
                    .iter()
                    .zip(&st.input.variants)
                    .any(|(a, b)| *a == code && *b == variant)
            {
                st.input.layouts.push(code);
                st.input.variants.push(variant);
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
                fill_dialog(&ui, &state.borrow().input);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        ui.on_kb_open(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            let Some((code, _)) =
                DIALOG.with(|d| d.borrow().1.get(i.max(0) as usize).cloned())
            else {
                return;
            };
            ui.set_kb_pick_name(name_of(&ui, &code, "").into());
            DIALOG.with(|d| d.borrow_mut().0 = code);
            ui.set_kb_selected(-1);
            ui.set_kb_dialog(2);
            fill_dialog(&ui, &state.borrow().input);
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
                fill_dialog(&ui, &state.borrow().input);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_kb_preview_choice(move |i| {
            let Some(ui) = weak.upgrade() else { return };
            if let Some((code, variant)) =
                DIALOG.with(|d| d.borrow().1.get(i.max(0) as usize).cloned())
            {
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
            if let (Some(c), Some(v)) = (
                st.input.layouts.get(i as usize),
                st.input.variants.get(i as usize),
            ) {
                show_preview(&ui, c, v);
            }
        });
    }
    {
        let mv = Rc::new(std::cell::Cell::new((0usize, 0i32)));
        let mv2 = mv.clone();
        let run = make(Box::new(move |_, st, _| {
            let (i, d) = mv2.get();
            let j = i as i32 + d;
            if j >= 0 && (j as usize) < st.input.layouts.len() && i < st.input.layouts.len() {
                st.input.layouts.swap(i, j as usize);
                st.input.variants.swap(i, j as usize);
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
        let run = make(Box::new(move |_, st, _| {
            let i = idx2.get();
            if st.input.layouts.len() > 1 && i < st.input.layouts.len() {
                st.input.layouts.remove(i);
                if i < st.input.variants.len() {
                    st.input.variants.remove(i);
                }
            }
        }));
        ui.on_kb_remove_layout(move |i| {
            idx.set(i.max(0) as usize);
            run();
        });
    }
    ui.on_kb_modes_changed(make(Box::new(|ui, st, s| {
        let idx = ui.get_kb_switch().clamp(0, CUSTOM_SWITCH_INDEX);
        if idx < CUSTOM_SWITCH_INDEX {
            st.custom_open = false;
            st.recorder.reset();
            ui.set_kb_recording(SharedString::new());
            ui.set_kb_recording_preview(SharedString::new());
            let preset = PRESET_LAYOUT_SWITCHES[idx as usize];
            s.keyboard.layout_switch_shortcut = preset.to_string();
            let parsed = LayoutSwitchShortcut::parse(preset);
            sync_switch_to_input_conf(&mut st.input, parsed);
            st.shortcuts.set("layout_next", None);
        } else {
            st.custom_open = true;
            let parsed = LayoutSwitchShortcut::parse(&s.keyboard.layout_switch_shortcut);
            sync_switch_to_input_conf(&mut st.input, parsed);
            st.shortcuts.set("layout_next", None);
        }
        st.input.caps = CAPS[ui.get_kb_caps().clamp(0, 2) as usize].to_string();
        st.input.compose = COMPOSE[ui.get_kb_compose().clamp(0, 5) as usize].to_string();
        st.input.swap_alt_win = ui.get_kb_swap_alt_win();
    })));
    ui.on_kb_clear_layout(make(Box::new(|ui, st, s| {
        st.custom_open = true;
        st.recorder.reset();
        ui.set_kb_recording(SharedString::new());
        ui.set_kb_recording_preview(SharedString::new());
        s.keyboard.layout_switch_shortcut = "none".into();
        sync_switch_to_input_conf(&mut st.input, None);
        st.shortcuts.set("layout_next", None);
    })));
    ui.on_kb_reset(make(Box::new(|_, st, _| {
        st.shortcuts = Shortcuts::default();
        st.shortcuts.set("layout_next", None);
    })));
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let settings = settings.clone();
        let root = root.clone();
        ui.on_kb_clear(move |action| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let s = settings.borrow();
            st.shortcuts.set(action.as_str(), None);
            save(&root, &st.input, &st.shortcuts, &s);
            refresh(&ui, &st, &s);
        });
    }
    let apply_outcome = |ui: &SettingsWindow,
                         action: &str,
                         outcome: RecordOutcome,
                         st: &mut KbState,
                         s: &mut Settings,
                         root: &Path| {
        match outcome {
            RecordOutcome::Waiting(preview) => {
                ui.set_kb_recording_preview(preview.into());
                return;
            }
            RecordOutcome::Cancel => {}
            RecordOutcome::Clear => {
                if action == "layout_next" {
                    st.custom_open = true;
                    s.keyboard.layout_switch_shortcut = "none".into();
                    sync_switch_to_input_conf(&mut st.input, None);
                    st.shortcuts.set("layout_next", None);
                } else {
                    st.shortcuts.set(action, None);
                }
            }
            RecordOutcome::CommitLayout(sc) => {
                st.custom_open = true;
                s.keyboard.layout_switch_shortcut = sc.render();
                sync_switch_to_input_conf(&mut st.input, Some(sc));
                st.shortcuts.set("layout_next", None);
            }
            RecordOutcome::CommitSystem(combo) => {
                st.shortcuts.set(action, Some(combo));
            }
        }
        ui.set_kb_recording(SharedString::new());
        ui.set_kb_recording_preview(SharedString::new());
        save(root, &st.input, &st.shortcuts, s);
        refresh(ui, st, s);
    };
    ui.on_kb_capture(|on| {
        let line = if on { format!("capture-keys {}", std::process::id()) } else { "capture-keys off".to_string() };
        std::thread::spawn(move || comp_request(&line));
    });
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let settings = settings.clone();
        let root = root.clone();
        ui.on_kb_record(move |action, text, ctrl, alt, shift, meta| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let mut s = settings.borrow_mut();
            let outcome = st
                .recorder
                .on_press(action.as_str(), text.as_str(), ctrl, alt, shift, meta);
            apply_outcome(&ui, action.as_str(), outcome, &mut st, &mut s, &root);
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let settings = settings.clone();
        let root = root.clone();
        ui.on_kb_record_release(move |action, text, ctrl, alt, shift, meta| {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let mut s = settings.borrow_mut();
            let outcome = st
                .recorder
                .on_release(action.as_str(), text.as_str(), ctrl, alt, shift, meta);
            apply_outcome(&ui, action.as_str(), outcome, &mut st, &mut s, &root);
        });
    }
}

/// Re-reads the layout list and conflict labels in the current UI language.
pub fn relabel(ui: &SettingsWindow, root: &Path) {
    let settings = Settings::load(root);
    let input = InputConfig::load(root);
    let shortcuts = Shortcuts::load(root);
    let custom_open = ui.get_kb_switch() == CUSTOM_SWITCH_INDEX;
    let st = KbState {
        input,
        shortcuts,
        custom_open,
        recorder: KeyRecorder::default(),
    };
    refresh(ui, &st, &settings);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorder_captures_modifier_only_combo_on_release() {
        let mut rec = KeyRecorder::default();
        // Press Alt -> waiting with preview "Alt + …"
        assert_eq!(
            rec.on_press("layout_next", "\u{0012}", false, true, false, false),
            RecordOutcome::Waiting("Alt + …".into())
        );
        // Press Shift -> waiting with preview "Alt + Shift"
        assert_eq!(
            rec.on_press("layout_next", "\u{0010}", false, true, true, false),
            RecordOutcome::Waiting("Alt + Shift".into())
        );
        // Release Shift -> commits Alt+Shift!
        assert_eq!(
            rec.on_release("layout_next", "\u{0010}", false, true, false, false),
            RecordOutcome::CommitLayout(LayoutSwitchShortcut {
                alt: true,
                shift: true,
                ..Default::default()
            })
        );
    }

    #[test]
    fn recorder_captures_key_combo_capslock_and_rejects_single_modifier_or_plain_letter() {
        let mut rec = KeyRecorder::default();
        // Single modifier tap does not commit.
        assert_eq!(
            rec.on_press("layout_next", "\u{0010}", false, false, true, false),
            RecordOutcome::Waiting("Shift + …".into())
        );
        assert_eq!(
            rec.on_release("layout_next", "\u{0010}", false, false, false, false),
            RecordOutcome::Waiting(String::new())
        );
        // Plain letter is rejected (stays waiting).
        assert_eq!(
            rec.on_press("layout_next", "a", false, false, false, false),
            RecordOutcome::Waiting(String::new())
        );
        // Ctrl+Space commits on press.
        assert_eq!(
            rec.on_press("layout_next", " ", true, false, false, false),
            RecordOutcome::CommitLayout(LayoutSwitchShortcut {
                ctrl: true,
                key: layout_shortcut::KEY_SPACE,
                ..Default::default()
            })
        );
        // CapsLock commits on press.
        assert_eq!(
            rec.on_press("layout_next", "\u{0014}", false, false, false, false),
            RecordOutcome::CommitLayout(LayoutSwitchShortcut {
                key: layout_shortcut::KEY_CAPSLOCK,
                ..Default::default()
            })
        );
        // Escape cancels, Backspace clears.
        assert_eq!(
            rec.on_press("layout_next", "\u{1b}", false, false, false, false),
            RecordOutcome::Cancel
        );
        assert_eq!(
            rec.on_press("layout_next", "\u{8}", false, false, false, false),
            RecordOutcome::Clear
        );
    }

    #[test]
    fn conflict_detection_flags_system_shortcuts_but_not_modifier_only() {
        let sc = Shortcuts::default();
        let rec = "Ctrl+Shift+Alt+R";

        // Presets have no conflicts with default shortcuts.
        for preset in PRESET_LAYOUT_SWITCHES {
            let parsed = LayoutSwitchShortcut::parse(preset);
            assert!(
                find_layout_conflict(parsed, &sc, rec).is_empty(),
                "unexpected conflict for preset {preset}"
            );
        }

        // Exact conflict with Lock (Super+L), Terminal (Ctrl+Alt+T), Record, and Alt+Shift+Tab.
        assert!(!find_layout_conflict(LayoutSwitchShortcut::parse("Super+L"), &sc, rec).is_empty());
        assert!(!find_layout_conflict(LayoutSwitchShortcut::parse("Ctrl+Alt+T"), &sc, rec).is_empty());
        assert!(
            !find_layout_conflict(LayoutSwitchShortcut::parse("Ctrl+Shift+Alt+R"), &sc, rec)
                .is_empty()
        );
        assert!(
            !find_layout_conflict(LayoutSwitchShortcut::parse("Alt+Shift+Tab"), &sc, rec)
                .is_empty()
        );
    }
}

/// One line to the compositor's control socket; the reply is not needed.
fn comp_request(line: &str) {
    use std::io::{BufRead, BufReader, Write};
    let path = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|d| !d.trim().is_empty())
        .map(|d| std::path::PathBuf::from(d).join("favor-comp.sock"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| std::path::PathBuf::from("/run/favor-comp.sock"));
    let Ok(mut s) = std::os::unix::net::UnixStream::connect(path) else { return };
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(2)));
    if writeln!(s, "{line}").is_ok() {
        let _ = BufReader::new(s).read_line(&mut String::new());
    }
}
