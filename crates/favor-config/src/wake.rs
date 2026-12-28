//! What lights the screen and puts the device to sleep besides the power button.

use serde::{Deserialize, Serialize};

/// Two taps of a finger on an empty place of the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DesktopTap {
    #[default]
    Nothing,
    /// Lock and turn the screen off.
    Screen,
    /// Lock and sleep.
    Sleep,
}

impl DesktopTap {
    pub const ALL: [Self; 3] = [Self::Nothing, Self::Screen, Self::Sleep];
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wake {
    /// The device is picked up: the screen lights, also out of a sleep.
    pub on_lift: bool,
    /// Two taps on the dark screen light it, also out of a sleep.
    pub on_tap: bool,
    pub desktop_tap: DesktopTap,
}
