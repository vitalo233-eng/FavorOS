//! Settings → Display: colours of the whole screen for eyes that need it.

use favor_config::{vision::Weak, Settings};
use slint::ComponentHandle;

use crate::{SettingsWindow, VisionUi};

pub fn load_config(ui: &SettingsWindow, s: &Settings) {
    let (p, v) = (ui.global::<VisionUi>(), &s.display.vision);
    p.set_dim(v.dim);
    p.set_dim_strength(v.dim_strength as f32);
    p.set_invert(v.invert);
    p.set_correct(v.correct);
    p.set_weak(Weak::ALL.iter().position(|w| *w == v.weak).unwrap_or(0) as i32);
    p.set_correct_strength(v.correct_strength as f32);
}

pub fn store_config(ui: &SettingsWindow, s: &mut Settings) {
    let (p, v) = (ui.global::<VisionUi>(), &mut s.display.vision);
    v.dim = p.get_dim();
    v.dim_strength = (p.get_dim_strength().round() as u32).clamp(25, 90);
    v.invert = p.get_invert();
    v.correct = p.get_correct();
    v.weak = Weak::ALL[p.get_weak().clamp(0, 3) as usize];
    v.correct_strength = (p.get_correct_strength().round() as u32).clamp(1, 10);
}
