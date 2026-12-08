//! Input settings shared by `favor-comp` and the apps: keyboard layouts and system shortcuts.

pub mod layout;
pub mod shortcuts;

pub use layout::InputConfig;
pub use shortcuts::{Combo, Shortcuts, ACTIONS};
