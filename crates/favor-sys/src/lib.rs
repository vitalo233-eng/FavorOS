//! FavorOS system actions shared by Settings and the shell (moved from the old favor-shell):
//! audio/backlight/battery, Wi-Fi and Bluetooth, system snapshot, remote access (SSH/RDP/VNC)
//! and GitHub-release updates. All functions are blocking: call them off the UI thread.

pub mod audio;
pub mod gpu;
pub mod hardware;
pub mod image;
pub mod netconfig;
pub mod netplaces;
pub mod power;
pub mod printers;
pub mod remote;
pub mod sysinfo;
pub mod timesync;
pub mod updater;
pub mod usb;
pub mod net_taps;
pub mod printer_queues;
pub mod serial_links;
pub mod usb_drivers;
pub mod usb_mode;
pub mod vpn;
pub mod wireless;
