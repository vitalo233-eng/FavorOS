// Based on Smithay's anvil example compositor (MIT License, see LICENSE-ANVIL).

#![warn(rust_2018_idioms)]

pub mod anim;
pub mod auto_update;
pub mod autostart;
pub mod background;
pub mod blur;
pub mod builtin_shell;
pub mod clip_history;
pub mod cursor;
pub mod decorations;
pub mod display;
pub mod drawing;
pub mod focus;
pub mod frame_stats;
pub mod gestures;
pub mod hot_corner_fx;
pub mod input_handler;
pub mod ipc;
pub mod launch_fx;
pub mod logging;
pub mod night_light;
pub mod protocols;
pub mod remote;
pub mod release_intro;
pub mod render;
pub mod screenshot;
pub mod shell;
pub mod speech;
pub mod sticky;
pub mod state;
pub mod supervisor;
pub mod sys_monitor;
pub mod theme_transition;
pub mod udev;
pub mod user_sessions;
pub mod watchdog;
pub mod headless;
pub mod winit;
pub mod wm;

pub use state::{Backend, ClientState, FavorState};
