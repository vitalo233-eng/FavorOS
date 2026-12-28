//! How large everything is drawn: the text, and all elements together (icons, rows, buttons and
//! their text). Per cent of the usual size, one pair for the mouse and one for tablet mode.

use serde::{Deserialize, Serialize};

use crate::Settings;

/// What the sliders offer, in per cent.
pub const ELEMENTS: std::ops::RangeInclusive<u32> = 80..=130;
pub const TEXT: std::ops::RangeInclusive<u32> = 80..=150;
/// «Large text» of the systems before the sliders.
const LARGE_TEXT: u32 = 120;

/// `None`: not chosen, the usual size. Flat keys: `Settings::save` merges key by key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Sizes {
    pub elements: Option<u32>,
    pub text: Option<u32>,
    pub tablet_elements: Option<u32>,
    pub tablet_text: Option<u32>,
}

fn within(value: u32, range: std::ops::RangeInclusive<u32>) -> u32 {
    value.clamp(*range.start(), *range.end())
}

impl Settings {
    /// The size of all elements with a mouse or in tablet mode, per cent.
    pub fn elements_percent(&self, tablet: bool) -> u32 {
        let s = &self.sizes;
        within(if tablet { s.tablet_elements } else { s.elements }.unwrap_or(100), ELEMENTS)
    }

    /// The size of the text over that of the elements, per cent.
    pub fn text_percent(&self, tablet: bool) -> u32 {
        let s = &self.sizes;
        let usual = if self.accessibility.large_text { LARGE_TEXT } else { 100 };
        within(if tablet { s.tablet_text } else { s.text }.unwrap_or(usual), TEXT)
    }

    pub fn set_elements_percent(&mut self, tablet: bool, value: u32) {
        let v = Some(within(value, ELEMENTS)).filter(|v| *v != 100);
        if tablet {
            self.sizes.tablet_elements = v;
        } else {
            self.sizes.elements = v;
        }
    }

    pub fn set_text_percent(&mut self, tablet: bool, value: u32) {
        // «Large text» stood for both modes: the other one keeps its size.
        self.sizes.text = Some(self.text_percent(false));
        self.sizes.tablet_text = Some(self.text_percent(true));
        let v = Some(within(value, TEXT));
        if tablet {
            self.sizes.tablet_text = v;
        } else {
            self.sizes.text = v;
        }
        // An older system reads only this one.
        self.accessibility.large_text = self.text_percent(self.desktop.tablet_mode) >= LARGE_TEXT;
    }

    /// `Theme.text-scale` of what is shown now.
    pub fn text_scale(&self) -> f32 {
        self.text_percent(self.desktop.tablet_mode) as f32 / 100.0
    }

    /// How much larger than usual the elements are now, their text with them.
    pub fn elements_scale(&self) -> f32 {
        self.elements_percent(self.desktop.tablet_mode) as f32 / 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_file_reads_as_before() {
        let s = Settings::from_toml("[accessibility]\nlarge_text = true\n");
        assert_eq!((s.text_percent(false), s.text_percent(true)), (120, 120));
        assert_eq!((s.elements_percent(false), s.elements_percent(true)), (100, 100));
        let s = Settings::from_toml("[dock]\nicon_size = 48\n");
        assert_eq!((s.text_scale(), s.elements_scale()), (1.0, 1.0));
    }

    #[test]
    fn each_mode_has_its_own_sizes() {
        let mut s = Settings::from_toml("[accessibility]\nlarge_text = true\n");
        s.desktop.tablet_mode = false;
        s.set_text_percent(false, 100);
        s.set_elements_percent(true, 115);
        assert_eq!((s.text_percent(false), s.text_percent(true)), (100, 120));
        assert_eq!((s.elements_percent(false), s.elements_percent(true)), (100, 115));
        assert!(!s.accessibility.large_text);
        let read = Settings::from_toml(&s.to_toml());
        assert_eq!(read.sizes, s.sizes);
        s.desktop.tablet_mode = true;
        assert_eq!((s.text_scale(), s.elements_scale()), (1.2, 1.15));
    }

    #[test]
    fn what_a_hand_wrote_stays_usable() {
        let s = Settings::from_toml("[sizes]\nelements = 900\ntext = 1\n");
        assert_eq!((s.elements_percent(false), s.text_percent(false)), (130, 80));
    }

    #[test]
    fn a_reset_is_saved_over_a_choice() {
        let root = std::env::temp_dir().join(format!("favor-sizes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut s = Settings::load(&root);
        s.set_elements_percent(false, 125);
        assert!(s.save(&root).is_ok());
        let mut s = Settings::load(&root);
        assert_eq!(s.elements_percent(false), 125);
        s.set_elements_percent(false, 100);
        assert!(s.save(&root).is_ok());
        assert_eq!(Settings::load(&root).elements_percent(false), 100);
        let _ = std::fs::remove_dir_all(&root);
    }
}
