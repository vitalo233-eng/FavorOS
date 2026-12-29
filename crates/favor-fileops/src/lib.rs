//! Shared file-system operations, clipboard, undo/redo, archives, application associations,
//! freedesktop thumbnail cache, Finder tags, and inotify watcher shared between
//! `favor-files` (Explorer) and `favor-shell` / `favor-comp` (Desktop).

pub mod apps;
pub mod archive;
pub mod clipboard;
pub mod drives;
pub mod firmware;
pub mod fsops;
pub mod icons;
pub mod ops;
pub mod remember;
pub mod scripts;
pub mod store;
pub mod thumbs;
pub mod trust;
pub mod trust_apps;
pub mod undo;
pub mod unpriv;
pub mod watch;
pub mod winmenu;
pub mod winreg;
pub mod xbel;
