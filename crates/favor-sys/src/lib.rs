//! FavorOS system actions shared by Settings and the shell (moved from the old favor-shell):
//! audio/backlight/battery, Wi-Fi and Bluetooth, system snapshot, remote access (SSH/RDP/VNC)
//! and GitHub-release updates. All functions are blocking: call them off the UI thread.

pub mod android_super;
pub mod audio;
pub mod board_kernel;
pub mod boot_args;
pub mod chunked_update;
pub mod cpu;
pub mod cpu_control;
pub mod ddc;
pub mod diskpeek;
pub mod extras;
pub mod fbdev;
pub mod gpu;
pub mod gpuctl;
pub mod hardware;
pub mod image;
pub mod image_trial;
pub mod netconfig;
pub mod netplaces;
pub mod power;
pub mod printers;
pub mod private_file;
pub mod remote;
pub mod sensor_hub;
pub mod sysinfo;
pub mod systems;
pub mod timesync;
pub mod torch;
pub mod updater;
pub mod usb;
pub mod net_taps;
pub mod maker_partition;
pub mod phone_boot;
pub mod printer_queues;
pub mod serial_links;
pub mod touch;
pub mod signing;
pub mod slot_mark;
pub mod usb_drivers;
pub mod usb_mode;
pub mod vpn;
pub mod weather;
pub mod wifi_country;
pub mod wifi_wake;
pub mod wireless;
