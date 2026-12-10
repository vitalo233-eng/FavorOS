//! Shared file-system operations, clipboard, undo/redo, archives, application associations,
//! freedesktop thumbnail cache, Finder tags, and inotify watcher shared between
//! `favor-files` (Explorer) and `favor-shell` / `favor-comp` (Desktop).

pub mod apps;
pub mod archive;
pub mod clipboard;
pub mod fsops;
pub mod icons;
pub mod ops;
pub mod store;
pub mod thumbs;
pub mod undo;
pub mod watch;
pub mod xbel;
