//! Settings → Appearance: the size of the text and of all elements, for the mouse and for tablet
//! mode. What is chosen is seen at once here, in the shell and in the open programs.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use favor_config::Settings;
use slint::ComponentHandle;

use crate::{SettingsWindow, SizesUi, Theme};

/// Shows the sizes of `mode` (0: the mouse, 1: tablet mode).
fn look(ui: &SettingsWindow, s: &Settings, mode: i32) {
    let p = ui.global::<SizesUi>();
    p.set_mode(mode);
    p.set_elements(s.elements_percent(mode == 1) as f32);
    p.set_text(s.text_percent(mode == 1) as f32);
    p.set_applied(s.elements_percent(s.desktop.tablet_mode) as f32);
}

pub fn show(ui: &SettingsWindow, s: &Settings) {
    let p = ui.global::<SizesUi>();
    p.set_tablet_now(s.desktop.tablet_mode);
    look(ui, s, i32::from(s.desktop.tablet_mode));
}

pub fn wire(ui: &SettingsWindow, settings: Rc<RefCell<Settings>>, root: PathBuf) {
    let p = ui.global::<SizesUi>();
    p.on_look({
        let (weak, settings) = (ui.as_weak(), settings.clone());
        move |mode| {
            if let Some(ui) = weak.upgrade() {
                look(&ui, &settings.borrow(), mode);
            }
        }
    });
    let weak = ui.as_weak();
    p.on_chosen(move |mode, elements, text| {
        let Some(ui) = weak.upgrade() else { return };
        let mut s = settings.borrow_mut();
        let tablet = mode == 1;
        s.set_elements_percent(tablet, elements.round() as u32);
        if s.text_percent(tablet) != text.round() as u32 {
            s.set_text_percent(tablet, text.round() as u32);
        }
        if let Err(e) = s.save(&root) {
            eprintln!("favor-settings: cannot save settings: {e}");
        }
        favor_ui::apply_accessibility!(ui.global::<Theme>(), &*s);
        look(&ui, &s, mode);
    });
}
