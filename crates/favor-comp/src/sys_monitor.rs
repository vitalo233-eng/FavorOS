//! Background hardware/wireless monitor, session D-Bus bootstrap, power_supply inotify watcher,
//! and `favor-notifyd` Unix-socket client for the built-in FavorOS shell.

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::mem::MaybeUninit;
use std::os::unix::io::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use smithay::reexports::{
    calloop::channel as calloop_channel,
    rustix::fs::inotify,
};
use tracing::{debug, info, warn};
use favor_shell::control::{BtDeviceStatus, SystemStatus, WifiNetworkStatus};
use favor_shell::notify::{parse_server_line, NotifyNote, NotifyServerLine};

/// Minimum interval between periodic `wpctl` queries (task 10: at most once per 2 s).
const MIN_AUDIO_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Minimum interval between periodic network/Bluetooth subprocess queries.
const MIN_WIRELESS_POLL_INTERVAL: Duration = Duration::from_secs(4);
/// Reconnect interval when `favor-notifyd` is unavailable or restarted.
const NOTIFYD_RECONNECT_DELAY: Duration = Duration::from_millis(1500);

/// Returns `$XDG_RUNTIME_DIR/favor-notify.sock` (falling back to `/run/favor-notify.sock`),
/// matching `crates/favor-notifyd/src/main.rs`.
pub fn notify_socket_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run"))
        .join("favor-notify.sock")
}

/// Ensures a session D-Bus daemon is running on `$XDG_RUNTIME_DIR/bus` before launching clients,
/// and exports `DBUS_SESSION_BUS_ADDRESS` and `XDG_CURRENT_DESKTOP=favor` in the process env.
pub fn ensure_session_dbus() -> Option<String> {
    if std::env::var_os("XDG_CURRENT_DESKTOP").is_none() {
        std::env::set_var("XDG_CURRENT_DESKTOP", "favor");
        std::env::set_var("GNOME_DESKTOP_SESSION_ID", "this-is-deprecated");
    }
    if let Ok(existing) = std::env::var("DBUS_SESSION_BUS_ADDRESS") {
        if !existing.trim().is_empty() {
            return Some(existing);
        }
    }

    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/run"));
    let _ = fs::create_dir_all(&runtime_dir);
    let bus_path = runtime_dir.join("bus");
    let address = format!("unix:path={}", bus_path.display());

    // Already accepting connections?
    if UnixStream::connect(&bus_path).is_ok() {
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address);
        return Some(address);
    }

    // Remove stale socket file if present and launch `dbus-daemon --session --fork`.
    let _ = fs::remove_file(&bus_path);
    match Command::new("dbus-daemon")
        .args(["--session", &format!("--address={address}"), "--fork"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        Ok(status) if status.success() => {
            info!(address = %address, "Started session dbus-daemon");
            std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address);
            Some(address)
        }
        Ok(status) => {
            warn!(%status, address = %address, "dbus-daemon exited with non-zero status");
            None
        }
        Err(err) => {
            debug!(%err, "dbus-daemon unavailable; continuing without auto-started session bus");
            None
        }
    }
}

/// Commands sent from the compositor main thread to the background system hardware worker.
#[derive(Debug, Clone)]
pub enum SysCommand {
    RefreshAll,
    RefreshPeriodic,
    RefreshPower,
    SetVolume(f32),
    StepVolume { delta_pct: i32, show_osd: bool },
    ToggleMute { show_osd: bool },
    SetBrightness(f32),
    /// Brightness of one screen of `SystemStatus::displays` (0 is the built-in panel when the
    /// machine has one).
    SetDisplayBrightness(usize, f32),
    /// One step of the built-in screen towards the light around: written, nothing else is read.
    AutoBrightness(f32),
    StepBrightness { delta_pct: i32, show_osd: bool },
    ToggleWifi { lang: String },
    /// Scan nearby Wi-Fi networks in a background thread for the expandable quick-settings list.
    ScanWifi,
    /// Delivery of a completed background Wi-Fi scan back into worker state.
    WifiScanDone {
        networks: Vec<WifiNetworkStatus>,
        connected_ssid: Option<String>,
    },
    /// Connect to a Wi-Fi network in a background thread (empty password uses saved or open).
    ConnectWifi { ssid: String, password: String, lang: String },
    /// Delivery of a completed background Wi-Fi connect attempt.
    WifiConnectDone { ssid: String, ok: bool },
    ToggleBt { lang: String },
    /// Probe paired Bluetooth devices in a background thread for the expandable quick-settings list.
    RefreshBtDevices,
    /// Delivery of a completed paired Bluetooth device probe.
    BtDevicesDone { devices: Vec<BtDeviceStatus> },
    /// Connect or disconnect a paired Bluetooth device in a background thread.
    ToggleBtDevice { mac: String, connect: bool, lang: String },
    /// Delivery of a completed Bluetooth connect/disconnect operation.
    BtDeviceOpDone { devices: Vec<BtDeviceStatus> },
    ToggleAirplane { lang: String },
    /// Balanced → power saver → performance → balanced (only modes the machine supports).
    CyclePowerMode,
    /// 0 power saver, 1 balanced, 2 performance.
    SetPowerMode(u8),
    /// Make this PipeWire sink the default output.
    SetDefaultSink(u32),
    /// The mixer: volume (0..=100) of one program's streams.
    SetAppVolume { ids: Vec<u32>, volume: f32 },
    SetAppMute { ids: Vec<u32>, mute: bool },
    /// Connect the last used VPN, or disconnect the active one (on a helper thread).
    ToggleVpn { lang: String },
    ToggleHotspot,
    /// `true`: also look at the card and the connections anew.
    RefreshHotspot(bool),
    /// Re-read VPN state (sent by the helper thread when it is done).
    RefreshVpn,
    Shutdown,
}

/// Events delivered from the background system hardware worker back to the compositor via calloop.
#[derive(Debug, Clone)]
pub enum SysEvent {
    Status(SystemStatus),
    OsdVolume { volume: f32, muted: bool },
    OsdBrightness { brightness: f32 },
    TileError { app: String, title: String, body: String },
    /// The hotspot switched itself off or did not start.
    HotspotOff(favor_hotspot::Notice),
}

/// Handle to the background hardware/wireless worker thread.
pub struct SysWorkerHandle {
    tx: mpsc::Sender<SysCommand>,
    running: Arc<AtomicBool>,
}

impl std::fmt::Debug for SysWorkerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SysWorkerHandle").finish()
    }
}

impl SysWorkerHandle {
    /// Spawns the background hardware worker and returns `(handle, calloop_receiver)`.
    pub fn spawn(initial: SystemStatus) -> (Self, calloop_channel::Channel<SysEvent>) {
        let (cmd_tx, cmd_rx) = mpsc::channel::<SysCommand>();
        let (evt_tx, evt_rx) = calloop_channel::channel::<SysEvent>();
        let running = Arc::new(AtomicBool::new(true));
        let run_flag = running.clone();
        let self_tx = cmd_tx.clone();

        let builder = thread::Builder::new().name("favor-sys-worker".to_string());
        if let Err(err) = builder.spawn(move || {
            run_sys_worker(initial, cmd_rx, evt_tx, run_flag, self_tx);
        }) {
            warn!(%err, "Failed to spawn favor-sys-worker thread");
        }
        let usb_flag = running.clone();
        if let Err(err) = thread::Builder::new()
            .name("favor-usb-watch".to_string())
            .spawn(move || watch_usb_devices(&usb_flag))
        {
            warn!(%err, "Failed to spawn the USB watcher");
        }

        (
            Self {
                tx: cmd_tx,
                running,
            },
            evt_rx,
        )
    }

    pub fn send(&self, cmd: SysCommand) {
        let _ = self.tx.send(cmd);
    }
}

impl Drop for SysWorkerHandle {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        let _ = self.tx.send(SysCommand::Shutdown);
    }
}

/// Current power mode as 0 saver / 1 balanced / 2 performance (`None` without a backend).
fn probe_power_mode() -> Option<u8> {
    let (mode, backend, _) = favor_sys::power::probe_power_profile();
    if backend == favor_sys::power::PowerBackend::None {
        return None;
    }
    Some(match mode {
        favor_sys::power::PowerMode::PowerSaver => 0,
        favor_sys::power::PowerMode::Balanced => 1,
        favor_sys::power::PowerMode::Performance => 2,
    })
}

/// Fast, non-blocking pure-sysfs hardware probe (no subprocesses) used for initial shell state
/// so the very first frame never displays placeholder values.
/// Plug-in / plug-out sound. Shared by every path that notices a device (the USB list, input
/// devices), so one device makes one sound; a device with a built-in hub (several entries at
/// once) too.
pub fn device_sound(added: bool) {
    if crate::pocket::comes_and_goes_unheard() {
        return;
    }
    use std::sync::Mutex;
    static LAST: Mutex<[Option<Instant>; 2]> = Mutex::new([None, None]);
    let slot = usize::from(added);
    if let Ok(mut last) = LAST.lock() {
        if last[slot].is_some_and(|t| t.elapsed() < Duration::from_millis(1500)) {
            return;
        }
        last[slot] = Some(Instant::now());
    }
    use favor_config::sound::{event, play};
    play(if added { event::DEVICE_ADDED } else { event::DEVICE_REMOVED });
}

/// USB devices (`/sys/bus/usb/devices`, devices only — no interfaces, no root hubs).
fn usb_device_names() -> std::collections::BTreeSet<String> {
    fs::read_dir("/sys/bus/usb/devices")
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.contains(':') && !n.starts_with("usb"))
                .collect()
        })
        .unwrap_or_default()
}

/// Watches the USB device list (a cheap directory read every 0.7 s) and plays the plug-in /
/// plug-out sound for any device: flash drives, phones, printers — not only keyboards and mice.
/// What is there at start-up stays silent.
fn watch_usb_devices(running: &AtomicBool) {
    let mut known = usb_device_names();
    while running.load(Ordering::SeqCst) {
        let dark = crate::watchdog::SCREEN_DARK.load(Ordering::Relaxed);
        thread::sleep(Duration::from_millis(if dark { 3000 } else { 700 }));
        let now = usb_device_names();
        if now.iter().any(|n| !known.contains(n)) {
            device_sound(true);
        }
        if known.iter().any(|n| !now.contains(n)) {
            device_sound(false);
        }
        known = now;
    }
}

pub fn probe_sysfs_fast() -> SystemStatus {
    let mut status = SystemStatus::default();
    refresh_power_and_backlight(&mut status, &mut None);
    refresh_sysfs_network_and_radio(&mut status);
    status
}

fn run_sys_worker(
    mut state: SystemStatus,
    rx: mpsc::Receiver<SysCommand>,
    tx: calloop_channel::Sender<SysEvent>,
    running: Arc<AtomicBool>,
    self_tx: mpsc::Sender<SysCommand>,
) {
    let vpn_busy: Arc<std::sync::Mutex<Option<String>>> = Arc::default();
    let mut hotspot = HotspotWatch::default();
    let wifi_scan_busy = Arc::new(AtomicBool::new(false));
    let wifi_connect_busy = Arc::new(AtomicBool::new(false));
    let bt_scan_busy = Arc::new(AtomicBool::new(false));
    let bt_op_busy = Arc::new(AtomicBool::new(false));
    let mut backlight_path: Option<PathBuf> = None;
    // External monitors' brightness over DDC/CI (probed on its own thread, it is slow).
    favor_sys::ddc::start();
    // Initial full probe right at startup.
    refresh_power_and_backlight(&mut state, &mut backlight_path);
    refresh_audio(&mut state);
    refresh_network_and_bt(&mut state);
    let mut last_audio_poll = Instant::now();
    let mut last_wireless_poll = Instant::now();
    let _ = tx.send(SysEvent::Status(state.clone()));

    while running.load(Ordering::SeqCst) {
        let Ok(first_cmd) = rx.recv() else {
            break;
        };

        // Drain queued commands and coalesce rapid SetVolume / SetBrightness drags.
        let mut batch = vec![first_cmd];
        while let Ok(more) = rx.try_recv() {
            batch.push(more);
        }

        let mut latest_vol: Option<f32> = None;
        let mut latest_bright: Option<f32> = None;
        let mut filtered = Vec::with_capacity(batch.len());
        for cmd in batch {
            match cmd {
                SysCommand::SetVolume(v) => latest_vol = Some(v),
                // A dragged mixer slider: only its last value counts.
                SysCommand::SetAppVolume { ids, volume } => {
                    filtered.retain(|c| !matches!(c, SysCommand::SetAppVolume { ids: i, .. } if *i == ids));
                    filtered.push(SysCommand::SetAppVolume { ids, volume });
                }
                SysCommand::SetBrightness(b) => latest_bright = Some(b),
                SysCommand::Shutdown => return,
                other => filtered.push(other),
            }
        }
        if let Some(v) = latest_vol {
            filtered.push(SysCommand::SetVolume(v));
        }
        if let Some(b) = latest_bright {
            filtered.push(SysCommand::SetBrightness(b));
        }

        for cmd in filtered {
            let prev = state.clone();
            match cmd {
                SysCommand::Shutdown => return,
                SysCommand::SetAppVolume { ids, volume } => {
                    favor_sys::audio::set_streams_volume(&ids, volume);
                    for s in state.streams.iter_mut().filter(|s| ids.contains(&s.id)) {
                        s.volume = volume;
                    }
                    if volume > 0.0 && state.streams.iter().any(|s| ids.contains(&s.id) && s.muted) {
                        favor_sys::audio::set_streams_mute(&ids, false);
                        for s in state.streams.iter_mut().filter(|s| ids.contains(&s.id)) {
                            s.muted = false;
                        }
                    }
                }
                SysCommand::SetAppMute { ids, mute } => {
                    favor_sys::audio::set_streams_mute(&ids, mute);
                    for s in state.streams.iter_mut().filter(|s| ids.contains(&s.id)) {
                        s.muted = mute;
                    }
                }
                SysCommand::SetDefaultSink(id) => {
                    if !favor_sys::audio::select_output(id) {
                        warn!(id, "Failed to switch the default audio output");
                    }
                    refresh_audio(&mut state);
                }
                SysCommand::RefreshVpn => refresh_vpn(&mut state, &vpn_busy),
                SysCommand::ToggleVpn { lang } => {
                    toggle_vpn(&vpn_busy, &self_tx, &tx, lang);
                    refresh_vpn(&mut state, &vpn_busy);
                }
                SysCommand::RefreshHotspot(anew) => {
                    hotspot.refresh(&mut state, &tx, if anew { favor_hotspot::Request::State } else { favor_hotspot::Request::Glance });
                }
                SysCommand::ToggleHotspot => {
                    use favor_hotspot::Request;
                    let on = state.hotspot.as_ref().is_some_and(|h| h.state != 0);
                    hotspot.refresh(&mut state, &tx, if on { Request::Off } else { Request::On });
                    // It takes seconds to start and to stop.
                    let later = self_tx.clone();
                    let _ = thread::Builder::new().name("favor-hotspot".into()).spawn(move || {
                        for _ in 0..12 {
                            thread::sleep(Duration::from_millis(700));
                            if later.send(SysCommand::RefreshHotspot(false)).is_err() {
                                return;
                            }
                        }
                    });
                }
                SysCommand::CyclePowerMode => {
                    let (cur, backend, choices) = favor_sys::power::probe_power_profile();
                    if backend != favor_sys::power::PowerBackend::None {
                        use favor_sys::power::PowerMode::*;
                        let order = [Balanced, PowerSaver, Performance];
                        let i = order.iter().position(|m| *m == cur).unwrap_or(0);
                        let next = (1..=3).map(|k| order[(i + k) % 3]).find(|m| choices.contains(m)).unwrap_or(cur);
                        if let Err(err) = favor_sys::power::set_power_mode(next) {
                            warn!(%err, "Failed to switch power mode");
                        }
                    }
                    state.power_mode = probe_power_mode();
                }
                SysCommand::SetPowerMode(m) => {
                    use favor_sys::power::PowerMode::*;
                    let mode = [PowerSaver, Balanced, Performance][usize::from(m.min(2))];
                    if let Err(err) = favor_sys::power::set_power_mode(mode) {
                        warn!(%err, "Failed to switch power mode");
                    }
                    state.power_mode = probe_power_mode();
                }
                SysCommand::RefreshAll => {
                    state.power_mode = probe_power_mode();
                    refresh_vpn(&mut state, &vpn_busy);
                    hotspot.refresh(&mut state, &tx, favor_hotspot::Request::Glance);
                    refresh_power_and_backlight(&mut state, &mut backlight_path);
                    refresh_audio(&mut state);
                    refresh_network_and_bt(&mut state);
                    last_audio_poll = Instant::now();
                    last_wireless_poll = Instant::now();
                }
                SysCommand::RefreshPeriodic => {
                    refresh_power_and_backlight(&mut state, &mut backlight_path);
                    let now = Instant::now();
                    if now.duration_since(last_audio_poll) >= MIN_AUDIO_POLL_INTERVAL {
                        refresh_audio(&mut state);
                        last_audio_poll = now;
                    }
                    if now.duration_since(last_wireless_poll) >= MIN_WIRELESS_POLL_INTERVAL {
                        refresh_vpn(&mut state, &vpn_busy);
                        hotspot.refresh(&mut state, &tx, favor_hotspot::Request::Glance);
                        refresh_network_and_bt(&mut state);
                        last_wireless_poll = now;
                    }
                }
                SysCommand::RefreshPower => {
                    refresh_power_and_backlight(&mut state, &mut backlight_path);
                }
                SysCommand::SetVolume(pct) => {
                    let clamped = pct.clamp(0.0, 100.0);
                    favor_sys::hardware::set_pipewire_volume(clamped);
                    state.volume = clamped;
                    if clamped > 0.0 && state.muted {
                        let _ = Command::new("wpctl")
                            .args(["set-mute", "@DEFAULT_AUDIO_SINK@", "0"])
                            .output();
                        state.muted = false;
                    }
                    refresh_audio(&mut state);
                    last_audio_poll = Instant::now();
                }
                SysCommand::StepVolume { delta_pct, show_osd } => {
                    let step_arg = if delta_pct >= 0 {
                        format!("{}%+", delta_pct.unsigned_abs())
                    } else {
                        format!("{}%-", delta_pct.unsigned_abs())
                    };
                    let mut args = vec!["set-volume"];
                    if delta_pct >= 0 {
                        args.push("-l");
                        args.push("1.0");
                    }
                    args.push("@DEFAULT_AUDIO_SINK@");
                    args.push(&step_arg);
                    let _ = Command::new("wpctl").args(&args).output();
                    if let Some((vol, muted)) = favor_sys::hardware::read_pipewire_volume() {
                        state.volume = vol;
                        state.muted = muted;
                    } else {
                        state.volume = (state.volume + delta_pct as f32).clamp(0.0, 100.0);
                    }
                    last_audio_poll = Instant::now();
                    if show_osd {
                        let _ = tx.send(SysEvent::OsdVolume {
                            volume: state.volume,
                            muted: state.muted,
                        });
                    }
                }
                SysCommand::ToggleMute { show_osd } => {
                    favor_sys::hardware::toggle_pipewire_mute();
                    if let Some((vol, muted)) = favor_sys::hardware::read_pipewire_volume() {
                        state.volume = vol;
                        state.muted = muted;
                    } else {
                        state.muted = !state.muted;
                    }
                    last_audio_poll = Instant::now();
                    if show_osd {
                        let _ = tx.send(SysEvent::OsdVolume {
                            volume: state.volume,
                            muted: state.muted,
                        });
                    }
                }
                SysCommand::SetBrightness(pct) => {
                    if backlight_path.is_none() {
                        refresh_power_and_backlight(&mut state, &mut backlight_path);
                    }
                    let clamped = pct.clamp(5.0, 100.0);
                    if favor_sys::hardware::write_backlight(backlight_path.as_deref(), clamped) {
                        state.brightness = clamped;
                    }
                    // The same slider drives the monitors (a laptop's external ones too).
                    if !favor_sys::ddc::monitors().is_empty() {
                        favor_sys::ddc::set_brightness_async(clamped);
                        state.brightness = clamped;
                    }
                    refresh_power_and_backlight(&mut state, &mut backlight_path);
                }
                SysCommand::SetDisplayBrightness(index, pct) => {
                    let clamped = pct.clamp(5.0, 100.0);
                    let builtin = backlight_path.is_some();
                    if builtin && index == 0 {
                        if favor_sys::hardware::write_backlight(backlight_path.as_deref(), clamped) {
                            state.brightness = clamped;
                        }
                    } else {
                        favor_sys::ddc::set_monitor_brightness_async(index - usize::from(builtin), clamped);
                    }
                    refresh_power_and_backlight(&mut state, &mut backlight_path);
                }
                SysCommand::AutoBrightness(pct) => {
                    if backlight_path.is_none() {
                        refresh_power_and_backlight(&mut state, &mut backlight_path);
                    }
                    if backlight_path.is_some() && favor_sys::hardware::write_backlight(backlight_path.as_deref(), pct) {
                        state.brightness = pct;
                        if let Some(d) = state.displays.first_mut() {
                            d.1 = pct;
                        }
                    }
                }
                SysCommand::StepBrightness { delta_pct, show_osd } => {
                    if backlight_path.is_none() {
                        refresh_power_and_backlight(&mut state, &mut backlight_path);
                    }
                    let ddc = !favor_sys::ddc::monitors().is_empty();
                    if let Some(ref path) = backlight_path {
                        if let Ok(new_pct) = step_backlight_dir(path, delta_pct) {
                            state.has_backlight = true;
                            state.brightness = new_pct;
                            if ddc {
                                favor_sys::ddc::set_brightness_async(new_pct);
                            }
                            if show_osd {
                                let _ = tx.send(SysEvent::OsdBrightness {
                                    brightness: state.brightness,
                                });
                            }
                        }
                    } else if ddc {
                        let new_pct = (state.brightness + delta_pct as f32).clamp(5.0, 100.0);
                        favor_sys::ddc::set_brightness_async(new_pct);
                        state.has_backlight = true;
                        state.brightness = new_pct;
                        if show_osd {
                            let _ = tx.send(SysEvent::OsdBrightness { brightness: new_pct });
                        }
                    }
                }
                SysCommand::ToggleWifi { lang } => {
                    let target_on = !state.wifi_on;
                    if let Err(msg) = toggle_wifi_backend(target_on, &lang) {
                        let _ = tx.send(SysEvent::TileError {
                            app: "Wi-Fi".to_string(),
                            title: localized_tile_error_title("wifi", &lang),
                            body: msg,
                        });
                    }
                    if !target_on {
                        state.wifi_networks.clear();
                        state.wifi_scanning = false;
                        state.wifi_connecting_ssid = None;
                    }
                    refresh_network_and_bt(&mut state);
                    last_wireless_poll = Instant::now();
                }
                SysCommand::ScanWifi => {
                    if !state.has_wifi || !state.wifi_on {
                        state.wifi_scanning = false;
                        state.wifi_networks.clear();
                    } else if !wifi_scan_busy.swap(true, Ordering::AcqRel) {
                        state.wifi_scanning = true;
                        let busy = wifi_scan_busy.clone();
                        let self_tx_bg = self_tx.clone();
                        let spawn = thread::Builder::new()
                            .name("favor-wifi-scan".into())
                            .spawn(move || {
                                let (connected_ssid, raw_nets) = favor_sys::wireless::scan_wifi_only();
                                let saved = favor_sys::wireless::saved_wifi_ssids();
                                let networks: Vec<WifiNetworkStatus> = raw_nets
                                    .into_iter()
                                    .filter(|n| !n.ssid.is_empty())
                                    .map(|n| WifiNetworkStatus {
                                        saved: saved.iter().any(|s| s == &n.ssid),
                                        signal_bars: favor_sys::wireless::signal_pct_to_bars(n.signal_pct),
                                        secured: n.secured,
                                        connected: n.connected,
                                        connecting: false,
                                        ssid: n.ssid,
                                    })
                                    .collect();
                                busy.store(false, Ordering::Release);
                                let _ = self_tx_bg.send(SysCommand::WifiScanDone {
                                    networks,
                                    connected_ssid,
                                });
                            });
                        if spawn.is_err() {
                            wifi_scan_busy.store(false, Ordering::Release);
                            state.wifi_scanning = false;
                        }
                    }
                }
                SysCommand::WifiScanDone {
                    mut networks,
                    connected_ssid,
                } => {
                    state.wifi_scanning = false;
                    if state.wifi_on {
                        for n in &mut networks {
                            n.connecting = state.wifi_connecting_ssid.as_deref() == Some(n.ssid.as_str());
                        }
                        if let Some(active) = connected_ssid {
                            if let Some(found) = networks.iter().find(|n| n.ssid == active) {
                                state.wifi_signal = found.signal_bars;
                            }
                            state.wifi_ssid = active;
                        }
                        state.wifi_networks = networks;
                    } else {
                        state.wifi_networks.clear();
                    }
                }
                SysCommand::ConnectWifi { ssid, password, lang } => {
                    if state.has_wifi && state.wifi_on && !wifi_connect_busy.swap(true, Ordering::AcqRel) {
                        state.wifi_connecting_ssid = Some(ssid.clone());
                        for n in &mut state.wifi_networks {
                            n.connecting = n.ssid == ssid;
                        }
                        let busy = wifi_connect_busy.clone();
                        let self_tx_bg = self_tx.clone();
                        let tx_bg = tx.clone();
                        let spawn = thread::Builder::new()
                            .name("favor-wifi-connect".into())
                            .spawn(move || {
                                let res = favor_sys::wireless::connect_wifi_network(&ssid, &password);
                                let ok = match res {
                                    Ok(_) => true,
                                    Err(msg) => {
                                        let _ = tx_bg.send(SysEvent::TileError {
                                            app: "Wi-Fi".to_string(),
                                            title: localized_tile_error_title("wifi", &lang),
                                            body: format!("{ssid}: {msg}"),
                                        });
                                        false
                                    }
                                };
                                busy.store(false, Ordering::Release);
                                let _ = self_tx_bg.send(SysCommand::WifiConnectDone { ssid, ok });
                            });
                        if spawn.is_err() {
                            wifi_connect_busy.store(false, Ordering::Release);
                            state.wifi_connecting_ssid = None;
                            for n in &mut state.wifi_networks {
                                n.connecting = false;
                            }
                        }
                    }
                }
                SysCommand::WifiConnectDone { ssid, ok } => {
                    state.wifi_connecting_ssid = None;
                    refresh_network_and_bt(&mut state);
                    for n in &mut state.wifi_networks {
                        n.connecting = false;
                        if ok {
                            n.connected = n.ssid == ssid;
                            if n.ssid == ssid {
                                n.saved = true;
                            }
                        }
                    }
                    state.wifi_networks.sort_by_key(|n| (!n.connected, std::cmp::Reverse(n.signal_bars), n.ssid.clone()));
                    last_wireless_poll = Instant::now();
                }
                SysCommand::ToggleBt { lang } => {
                    let target_on = !state.bt_on;
                    if let Err(msg) = toggle_bluetooth_backend(target_on, &lang) {
                        let _ = tx.send(SysEvent::TileError {
                            app: "Bluetooth".to_string(),
                            title: localized_tile_error_title("bt", &lang),
                            body: msg,
                        });
                    }
                    if !target_on {
                        state.bt_devices.clear();
                        state.bt_scanning = false;
                        state.bt_busy_mac = None;
                    }
                    refresh_network_and_bt(&mut state);
                    last_wireless_poll = Instant::now();
                }
                SysCommand::RefreshBtDevices => {
                    if !state.has_bt || !state.bt_on {
                        state.bt_scanning = false;
                        state.bt_devices.clear();
                    } else if !bt_scan_busy.swap(true, Ordering::AcqRel) {
                        state.bt_scanning = true;
                        let busy = bt_scan_busy.clone();
                        let self_tx_bg = self_tx.clone();
                        let spawn = thread::Builder::new()
                            .name("favor-bt-list".into())
                            .spawn(move || {
                                let devices = probe_bt_device_statuses();
                                busy.store(false, Ordering::Release);
                                let _ = self_tx_bg.send(SysCommand::BtDevicesDone { devices });
                            });
                        if spawn.is_err() {
                            bt_scan_busy.store(false, Ordering::Release);
                            state.bt_scanning = false;
                        }
                    }
                }
                SysCommand::BtDevicesDone { mut devices } => {
                    state.bt_scanning = false;
                    if state.bt_on {
                        for d in &mut devices {
                            d.busy = state.bt_busy_mac.as_deref() == Some(d.mac.as_str());
                        }
                        state.bt_device = devices
                            .iter()
                            .find(|d| d.connected)
                            .map(|d| d.name.clone())
                            .unwrap_or_default();
                        state.bt_devices = devices;
                    } else {
                        state.bt_devices.clear();
                    }
                }
                SysCommand::ToggleBtDevice { mac, connect, lang } => {
                    if state.has_bt && state.bt_on && !bt_op_busy.swap(true, Ordering::AcqRel) {
                        state.bt_busy_mac = Some(mac.clone());
                        for d in &mut state.bt_devices {
                            d.busy = d.mac == mac;
                        }
                        let busy = bt_op_busy.clone();
                        let self_tx_bg = self_tx.clone();
                        let tx_bg = tx.clone();
                        let spawn = thread::Builder::new()
                            .name("favor-bt-toggle".into())
                            .spawn(move || {
                                let res = if connect {
                                    favor_sys::wireless::connect_bluetooth_device(&mac)
                                } else {
                                    favor_sys::wireless::disconnect_bluetooth_device(&mac)
                                };
                                if let Err(msg) = res {
                                    let _ = tx_bg.send(SysEvent::TileError {
                                        app: "Bluetooth".to_string(),
                                        title: localized_tile_error_title("bt", &lang),
                                        body: msg,
                                    });
                                }
                                let devices = probe_bt_device_statuses();
                                busy.store(false, Ordering::Release);
                                let _ = self_tx_bg.send(SysCommand::BtDeviceOpDone { devices });
                            });
                        if spawn.is_err() {
                            bt_op_busy.store(false, Ordering::Release);
                            state.bt_busy_mac = None;
                            for d in &mut state.bt_devices {
                                d.busy = false;
                            }
                        }
                    }
                }
                SysCommand::BtDeviceOpDone { devices } => {
                    state.bt_busy_mac = None;
                    if state.bt_on {
                        state.bt_device = devices
                            .iter()
                            .find(|d| d.connected)
                            .map(|d| d.name.clone())
                            .unwrap_or_default();
                        state.bt_devices = devices;
                    } else {
                        state.bt_devices.clear();
                        state.bt_device.clear();
                    }
                    last_wireless_poll = Instant::now();
                }
                SysCommand::ToggleAirplane { lang } => {
                    let target_on = !state.airplane;
                    match toggle_airplane_backend(target_on, &lang) {
                        Ok(()) => {
                            state.airplane = target_on;
                        }
                        Err(msg) => {
                            let _ = tx.send(SysEvent::TileError {
                                app: localized_tile_error_title("airplane", &lang),
                                title: localized_tile_error_title("airplane", &lang),
                                body: msg,
                            });
                        }
                    }
                    refresh_network_and_bt(&mut state);
                    last_wireless_poll = Instant::now();
                }
            }

            if state != prev {
                let _ = tx.send(SysEvent::Status(state.clone()));
            }
        }
    }
}

fn refresh_power_and_backlight(status: &mut SystemStatus, backlight_path: &mut Option<PathBuf>) {
    if let Some(bat) = favor_sys::hardware::read_battery() {
        status.battery = Some(bat.percent);
        status.charging = bat.charging;
        status.plugged = bat.plugged;
        status.weak_source = weak_for_a_while(bat.weak_source);
        status.battery_minutes = smoothed_battery_minutes(bat.charging);
    } else {
        status.battery = None;
        status.charging = false;
        status.plugged = false;
        status.weak_source = false;
        status.battery_minutes = None;
    }
    status.tablet_battery = read_wireless_tablet_battery();
    status.kbd_light = favor_sys::hardware::read_kbd_backlight();
    status.torch = favor_sys::torch::torch();
    status.torch_level = favor_sys::torch::level();

    if let Some((pct, path)) = favor_sys::hardware::read_backlight() {
        status.has_backlight = path.is_some();
        status.brightness = pct;
        *backlight_path = path;
    } else {
        status.has_backlight = false;
        *backlight_path = None;
    }
    // A desktop PC: the brightness slider drives the monitors over DDC/CI.
    let monitors = favor_sys::ddc::levels();
    if backlight_path.is_none() {
        if let Some((_, pct)) = monitors.first() {
            status.has_backlight = true;
            status.brightness = pct.clamp(5.0, 100.0);
        }
    }
    // Every screen with its own slider (shown when there are two or more).
    status.displays.clear();
    if backlight_path.is_some() {
        let name = favor_config::i18n::pick("Встроенный экран", "Built-in display", "Вбудований екран");
        status.displays.push((name.to_string(), status.brightness));
    }
    status.displays.extend(monitors);
}

/// Scans `/sys/class/power_supply/*` for a connected wireless / Bluetooth graphics tablet battery
/// (`scope == "Device"` whose `model_name` or sysfs name matches known drawing tablet vendors/keywords).
pub fn read_wireless_tablet_battery() -> Option<(String, u8, bool)> {
    read_wireless_tablet_battery_in(std::path::Path::new("/sys/class/power_supply"))
}

fn read_wireless_tablet_battery_in(dir: &std::path::Path) -> Option<(String, u8, bool)> {
    const KEYWORDS: &[&str] = &[
        "wacom", "intuos", "cintiq", "huion", "xp-pen", "xppen", "ugee", "gaomon", "xencelabs",
        "waltop", "veikk", "parblo", "pen tablet", "pen display", "stylus",
    ];
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        let scope = std::fs::read_to_string(p.join("scope")).unwrap_or_default();
        if !scope.trim().eq_ignore_ascii_case("device") {
            continue;
        }
        let model = std::fs::read_to_string(p.join("model_name"))
            .unwrap_or_default()
            .trim()
            .to_string();
        let fname = entry.file_name().to_string_lossy().to_string();
        let combined = format!("{} {}", model.to_ascii_lowercase(), fname.to_ascii_lowercase());
        if !KEYWORDS.iter().any(|k| combined.contains(k)) {
            continue;
        }
        if let Ok(cap) = std::fs::read_to_string(p.join("capacity")) {
            if let Ok(pct) = cap.trim().parse::<u8>() {
                let label = if !model.is_empty() { model } else { fname };
                // On the cable it is filling up: nothing to warn about.
                let status = std::fs::read_to_string(p.join("status")).unwrap_or_default();
                let charging = matches!(status.trim(), "Charging" | "Full");
                return Some((label, pct.min(100), charging));
            }
        }
    }
    None
}

/// Minutes left (or until full), smoothed: the power draw jumps with every load spike, so the
/// estimate is an exponential average (reset when charging starts or stops), rounded to 5 min.
fn smoothed_battery_minutes(charging: bool) -> Option<u32> {
    use std::sync::Mutex;
    static AVG: Mutex<Option<(bool, f64)>> = Mutex::new(None);
    let raw = favor_sys::power::read_battery_details().and_then(|d| d.time_remaining_min);
    let mut avg = AVG.lock().ok()?;
    let Some(raw) = raw else {
        *avg = None;
        return None;
    };
    let value = match *avg {
        Some((c, v)) if c == charging => v * 0.8 + f64::from(raw) * 0.2,
        _ => f64::from(raw),
    };
    *avg = Some((charging, value));
    let rounded = ((value / 5.0).round() * 5.0) as u32;
    (rounded > 0).then_some(rounded)
}

/// The first seconds after the cable goes in the battery still says it falls.
fn weak_for_a_while(weak: bool) -> bool {
    use std::sync::Mutex;
    static SINCE: Mutex<Option<Instant>> = Mutex::new(None);
    let Ok(mut since) = SINCE.lock() else { return false };
    if !weak {
        *since = None;
        return false;
    }
    since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(8)
}

fn refresh_audio(status: &mut SystemStatus) {
    if let Some((vol, muted)) = favor_sys::hardware::read_pipewire_volume() {
        status.volume = vol;
        status.muted = muted;
    }
    let dump = favor_sys::audio::pw_dump();
    if let Some(a) = favor_sys::audio::read_wpctl_status() {
        // Monitors' HDMI/DP audio: named after the monitor, and listed even when the sound
        // card's current profile plays elsewhere (choosing one switches the profile).
        let mut st = favor_sys::audio::AudioState { sinks: a.sinks, sources: Vec::new() };
        if let Some(d) = &dump {
            favor_sys::audio::add_outputs(&mut st, favor_sys::audio::parse_pw_outputs(d));
        }
        status.sinks = st.sinks.iter().map(|d| (d.id, d.description.clone(), d.is_default)).collect();
    }
    status.streams = dump
        .as_ref()
        .map(favor_sys::audio::parse_streams)
        .unwrap_or_default()
        .into_iter()
        .map(|s| {
            let mut names = s.names.clone();
            names.extend(s.pid.into_iter().flat_map(process_names));
            names.dedup();
            favor_shell::control::StreamStatus { id: s.id, app: s.app, names, volume: s.volume_pct, muted: s.muted }
        })
        .collect();
}

/// Names of a running program to find its menu entry by: the Flatpak's id, the executable.
fn process_names(pid: u32) -> Vec<String> {
    let mut v = Vec::new();
    if let Ok(info) = fs::read_to_string(format!("/proc/{pid}/root/.flatpak-info")) {
        if let Some(n) = info.lines().find_map(|l| l.strip_prefix("name=")) {
            v.push(n.trim().to_string());
        }
    }
    if let Some(n) = fs::read_link(format!("/proc/{pid}/exe")).ok().and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned())) {
        v.push(n);
    }
    v
}

fn refresh_sysfs_network_and_radio(status: &mut SystemStatus) {
    let wifi_iface = favor_sys::wireless::detect_wifi_interface();
    status.has_wifi = wifi_iface.is_some();

    let (any_rfkill, all_rfkill_blocked, wlan_blocked) = read_rfkill_summary();
    if any_rfkill {
        status.airplane = all_rfkill_blocked;
    }

    if let Some(ref iface) = wifi_iface {
        let iface_up = iface_is_up(iface);
        status.wifi_on = !wlan_blocked && iface_up;
        if !status.wifi_on {
            status.wifi_ssid.clear();
            status.wifi_signal = 0;
            status.wifi_networks.clear();
            status.wifi_scanning = false;
            status.wifi_connecting_ssid = None;
        }
    } else {
        status.wifi_on = false;
        status.wifi_ssid.clear();
        status.wifi_signal = 0;
        status.wifi_networks.clear();
        status.wifi_scanning = false;
        status.wifi_connecting_ssid = None;
    }

    if let Some(eth_iface) = detect_connected_ethernet_sysfs() {
        status.ethernet_connected = true;
        status.ethernet_name = eth_iface;
    } else {
        status.ethernet_connected = false;
        status.ethernet_name.clear();
    }

    let has_bt = fs::read_dir("/sys/class/bluetooth")
        .ok()
        .is_some_and(|mut rd| rd.next().is_some());
    status.has_bt = has_bt;
    status.bt_on = has_bt && favor_sys::hardware::read_bluetooth_powered();
    if !status.bt_on {
        status.bt_device.clear();
        status.bt_devices.clear();
        status.bt_scanning = false;
        status.bt_busy_mac = None;
    }
}

fn probe_bt_device_statuses() -> Vec<BtDeviceStatus> {
    favor_sys::wireless::probe_paired_bluetooth_devices()
        .into_iter()
        .map(|d| BtDeviceStatus {
            mac: d.mac,
            name: d.name,
            icon: d.icon,
            connected: d.connected,
            battery: d.battery_pct,
            busy: false,
        })
        .collect()
}

fn refresh_network_and_bt(status: &mut SystemStatus) {
    refresh_sysfs_network_and_radio(status);

    if let Some(iface) = favor_sys::wireless::detect_wifi_interface() {
        if status.wifi_on {
            let (ssid, signal) = query_wifi_link(&iface);
            if let Some(ssid) = ssid {
                status.wifi_ssid = ssid;
                status.wifi_signal = signal;
            } else if !Path::new("/etc/favor-release").exists() {
                if let Some((nm_ssid, nm_sig)) = query_nmcli_active_wifi() {
                    status.wifi_ssid = nm_ssid;
                    status.wifi_signal = nm_sig;
                } else {
                    status.wifi_ssid.clear();
                    status.wifi_signal = 0;
                }
            } else {
                status.wifi_ssid.clear();
                status.wifi_signal = 0;
            }
        }
    }

    // Fallback to nmcli for wired ethernet on host desktops if sysfs didn't find one.
    if !status.ethernet_connected && !Path::new("/etc/favor-release").exists() {
        if let Some(active) = favor_sys::hardware::read_active_network() {
            if let Some(conn) = active.strip_prefix("Ethernet: ") {
                status.ethernet_connected = true;
                status.ethernet_name = conn.to_string();
            }
        }
    }

    if status.has_bt && status.bt_on {
        status.bt_device = query_connected_bt_device().unwrap_or_default();
    } else {
        status.bt_device.clear();
    }
}

/// Returns `(any_rfkill_present, all_blocked, wlan_blocked)`.
fn read_rfkill_summary() -> (bool, bool, bool) {
    let Ok(entries) = fs::read_dir("/sys/class/rfkill") else {
        return (false, false, false);
    };
    let mut any = false;
    let mut all_blocked = true;
    let mut wlan_blocked = false;
    for entry in entries.flatten() {
        let p = entry.path();
        let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
        let soft = fs::read_to_string(p.join("soft")).unwrap_or_default();
        let hard = fs::read_to_string(p.join("hard")).unwrap_or_default();
        let blocked = soft.trim() == "1" || hard.trim() == "1";
        any = true;
        if !blocked {
            all_blocked = false;
        }
        if kind.trim() == "wlan" && blocked {
            wlan_blocked = true;
        }
    }
    (any, any && all_blocked, wlan_blocked)
}

fn iface_is_up(iface: &str) -> bool {
    let flags_path = Path::new("/sys/class/net").join(iface).join("flags");
    if let Ok(raw) = fs::read_to_string(flags_path) {
        let s = raw.trim().trim_start_matches("0x");
        if let Ok(flags) = u32::from_str_radix(s, 16) {
            // IFF_UP = 0x1
            return (flags & 0x1) != 0;
        }
    }
    true
}

/// Detects a connected wired Ethernet interface via `/sys/class/net` (fast pure sysfs).
pub fn detect_connected_ethernet_sysfs() -> Option<String> {
    let entries = fs::read_dir("/sys/class/net").ok()?;
    let mut candidates: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_physical_wired_name(&name) {
            continue;
        }
        let p = entry.path();
        if p.join("wireless").is_dir() || p.join("phy80211").exists() {
            continue;
        }
        // ARPHRD_ETHER == 1
        let dev_type = fs::read_to_string(p.join("type")).unwrap_or_default();
        if dev_type.trim() != "1" {
            continue;
        }
        let oper = fs::read_to_string(p.join("operstate")).unwrap_or_default();
        let carrier = fs::read_to_string(p.join("carrier")).unwrap_or_default();
        if carrier.trim() == "1" || oper.trim().eq_ignore_ascii_case("up") {
            candidates.push(name);
        }
    }
    candidates.sort();
    candidates.into_iter().next()
}

fn is_physical_wired_name(name: &str) -> bool {
    if name == "lo" {
        return false;
    }
    const VIRTUAL_PREFIXES: [&str; 11] = [
        "veth",
        "docker",
        "br-",
        "virbr",
        "tun",
        "tap",
        "wg",
        "tailscale",
        "dummy",
        "sit",
        "podman",
    ];
    !VIRTUAL_PREFIXES.iter().any(|p| name.starts_with(p))
}

fn query_wifi_link(iface: &str) -> (Option<String>, i32) {
    let Ok(out) = Command::new("iw").args(["dev", iface, "link"]).output() else {
        return (None, 0);
    };
    if !out.status.success() {
        return (None, 0);
    }
    parse_iw_link(&String::from_utf8_lossy(&out.stdout))
}

/// Parses `iw dev <iface> link` output into `(Option<ssid>, signal_bars 1..=3)`.
pub fn parse_iw_link(raw: &str) -> (Option<String>, i32) {
    let mut ssid: Option<String> = None;
    let mut bars: i32 = 3;
    for line in raw.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("SSID:") {
            let s = rest.trim();
            if !s.is_empty() {
                ssid = Some(s.to_string());
            }
        } else if let Some(rest) = t.strip_prefix("signal:") {
            if let Some(dbm_str) = rest.split_whitespace().next() {
                if let Ok(dbm) = dbm_str.parse::<f32>() {
                    bars = dbm_to_bars(dbm);
                }
            }
        }
    }
    if ssid.is_none() {
        (None, 0)
    } else {
        (ssid, bars)
    }
}

pub fn dbm_to_bars(dbm: f32) -> i32 {
    if dbm >= -58.0 {
        3
    } else if dbm >= -72.0 {
        2
    } else {
        1
    }
}

fn query_nmcli_active_wifi() -> Option<(String, i32)> {
    let out = Command::new("nmcli")
        .args(["-t", "-f", "ACTIVE,SSID,SIGNAL", "dev", "wifi", "list", "--rescan", "no"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let parts: Vec<&str> = line.splitn(3, ':').collect();
        if parts.len() == 3 && parts[0].trim() == "yes" && !parts[1].trim().is_empty() {
            let pct = parts[2].trim().parse::<u8>().unwrap_or(70);
            let bars = if pct >= 66 {
                3
            } else if pct >= 33 {
                2
            } else {
                1
            };
            return Some((parts[1].trim().to_string(), bars));
        }
    }
    None
}

fn query_connected_bt_device() -> Option<String> {
    if let Ok(out) = Command::new("bluetoothctl")
        .args(["devices", "Connected"])
        .output()
    {
        if out.status.success() {
            let devs = favor_sys::wireless::parse_bluetoothctl_devices(&String::from_utf8_lossy(
                &out.stdout,
            ));
            if let Some(first) = devs.into_iter().next() {
                return Some(first.name);
            }
        }
    }
    None
}

fn step_backlight_dir(dev_path: &Path, delta_pct: i32) -> Result<f32, String> {
    let cur: u32 = fs::read_to_string(dev_path.join("brightness"))
        .map_err(|e| e.to_string())?
        .trim()
        .parse()
        .map_err(|_| "invalid brightness".to_string())?;
    let max: u32 = fs::read_to_string(dev_path.join("max_brightness"))
        .map_err(|e| e.to_string())?
        .trim()
        .parse()
        .map_err(|_| "invalid max_brightness".to_string())?;
    if max == 0 {
        return Err("max_brightness is zero".to_string());
    }
    let next = crate::input_handler::adjust_backlight_value(cur, max, delta_pct);
    fs::write(dev_path.join("brightness"), next.to_string()).map_err(|e| e.to_string())?;
    Ok(((next as f32 / max as f32) * 100.0).clamp(5.0, 100.0))
}

fn toggle_wifi_backend(enable: bool, lang: &str) -> Result<(), String> {
    let Some(iface) = favor_sys::wireless::detect_wifi_interface() else {
        return Err(favor_config::i18n::pick_in(lang, "Wi-Fi адаптер не обнаружен", "No Wi-Fi adapter found", "Wi-Fi адаптер не знайдено").to_string());
    };

    if !Path::new("/etc/favor-release").exists() && Path::new("/usr/bin/nmcli").exists() {
        let arg = if enable { "on" } else { "off" };
        let out = Command::new("nmcli")
            .args(["radio", "wifi", arg])
            .output()
            .map_err(|e| format!("nmcli: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }

    let rf_arg = if enable { "unblock" } else { "block" };
    let rf_out = Command::new("rfkill")
        .args([rf_arg, "wifi"])
        .output()
        .map_err(|e| format!("rfkill: {e}"))?;
    if !rf_out.status.success() {
        let err = String::from_utf8_lossy(&rf_out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("rfkill {rf_arg} wifi failed")
        } else {
            err
        });
    }
    let link_arg = if enable { "up" } else { "down" };
    let _ = Command::new("ip")
        .args(["link", "set", &iface, link_arg])
        .output();
    Ok(())
}

fn toggle_bluetooth_backend(enable: bool, lang: &str) -> Result<(), String> {
    let has_bt = fs::read_dir("/sys/class/bluetooth")
        .ok()
        .is_some_and(|mut rd| rd.next().is_some());
    if !has_bt {
        return Err(favor_config::i18n::pick_in(lang, "Bluetooth адаптер не обнаружен", "No Bluetooth adapter found", "Bluetooth адаптер не знайдено").to_string());
    }
    favor_sys::wireless::set_bluetooth_power(enable).map(|_| ())
}

fn toggle_airplane_backend(enable: bool, lang: &str) -> Result<(), String> {
    let arg = if enable { "block" } else { "unblock" };
    let out = Command::new("rfkill")
        .args([arg, "all"])
        .output()
        .map_err(|e| format!("{}: {e}", favor_config::i18n::pick_in(lang, "Не удалось запустить rfkill", "Failed to run rfkill", "Не вдалося запустити rfkill")))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("rfkill {arg} all failed")
        } else {
            stderr
        })
    }
}

/// The connection the VPN tile acts on: the active one, else the last used, else the first.
fn vpn_target(list: &[favor_sys::vpn::VpnConnection]) -> Option<&favor_sys::vpn::VpnConnection> {
    let last = fs::read_to_string(favor_sys::vpn::vpn_dir(&favor_config::favor_root()).join(".last")).unwrap_or_default();
    list.iter()
        .find(|c| favor_sys::vpn::is_connected(c))
        .or_else(|| list.iter().find(|c| c.id == last.trim()))
        .or_else(|| list.first())
}

fn refresh_vpn(status: &mut SystemStatus, busy: &std::sync::Mutex<Option<String>>) {
    let list = favor_sys::vpn::list(&favor_config::favor_root());
    let busy = busy.lock().ok().and_then(|b| b.clone());
    status.vpn = vpn_target(&list).map(|c| {
        let st = if busy.as_deref() == Some(c.id.as_str()) {
            1
        } else if favor_sys::vpn::is_connected(c) {
            2
        } else {
            0
        };
        (c.name.clone(), st)
    });
}

fn toggle_vpn(
    busy: &Arc<std::sync::Mutex<Option<String>>>,
    self_tx: &mpsc::Sender<SysCommand>,
    tx: &calloop_channel::Sender<SysEvent>,
    lang: String,
) {
    let list = favor_sys::vpn::list(&favor_config::favor_root());
    let Some(c) = vpn_target(&list).cloned() else { return };
    {
        let Ok(mut b) = busy.lock() else { return };
        if b.is_some() {
            return; // already connecting/disconnecting
        }
        *b = Some(c.id.clone());
    }
    let (busy, self_tx, tx) = (busy.clone(), self_tx.clone(), tx.clone());
    let _ = thread::Builder::new().name("favor-vpn".into()).spawn(move || {
        let r = if favor_sys::vpn::is_connected(&c) {
            favor_sys::vpn::disconnect(&c)
        } else {
            let _ = fs::write(favor_sys::vpn::vpn_dir(&favor_config::favor_root()).join(".last"), &c.id);
            favor_sys::vpn::connect(&c)
        };
        if let Ok(mut b) = busy.lock() {
            *b = None;
        }
        if let Err(msg) = r {
            let _ = tx.send(SysEvent::TileError {
                app: "VPN".to_string(),
                title: localized_tile_error_title("vpn", &lang),
                body: format!("{}: {}", c.name, favor_sys::vpn::explain(&lang, &msg)),
            });
        }
        let _ = self_tx.send(SysCommand::RefreshVpn);
    });
}

/// What `favor-hotspot --service` says, and which of its notices were told already.
#[derive(Default)]
struct HotspotWatch {
    told: Option<u64>,
}

impl HotspotWatch {
    fn refresh(&mut self, status: &mut SystemStatus, tx: &calloop_channel::Sender<SysEvent>, req: favor_hotspot::Request) {
        // No service in the lists of older systems: no tile.
        let answer = favor_hotspot::ask(&req).ok();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if let Some(n) = answer.as_ref().and_then(|s| self.news(s.notice, now)) {
            let _ = tx.send(SysEvent::HotspotOff(n));
        }
        status.hotspot = answer.as_ref().and_then(favor_shell::control::HotspotStatus::of);
    }

    /// A notice not told yet. From before the desktop started only a fresh one counts.
    fn news(&mut self, notice: Option<favor_hotspot::Notice>, now: u64) -> Option<favor_hotspot::Notice> {
        let number = notice.map_or(0, |n| n.number);
        let told = self.told.replace(number);
        notice.filter(|n| match told {
            Some(t) => n.number > t,
            None => now.saturating_sub(n.number) < 120,
        })
    }
}

fn localized_tile_error_title(kind: &str, lang: &str) -> String {
    use favor_config::i18n::pick_in;
    match kind {
        "vpn" => pick_in(lang, "Не удалось подключить VPN", "VPN connection failed", "Не вдалося підключити VPN").to_string(),
        "wifi" => "Wi-Fi".to_string(),
        "bt" => "Bluetooth".to_string(),
        "airplane" => pick_in(lang, "Режим полёта", "Airplane mode", "Режим польоту").to_string(),
        _ => "FavorOS".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Power supply inotify watcher
// ---------------------------------------------------------------------------

/// Non-blocking inotify watcher on `/sys/class/power_supply` for event-driven battery updates.
pub struct PowerSupplyWatcher {
    fd: OwnedFd,
}

impl PowerSupplyWatcher {
    pub fn new() -> io::Result<Self> {
        let dir = Path::new("/sys/class/power_supply");
        if !dir.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "/sys/class/power_supply not found",
            ));
        }
        let fd = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC)
            .map_err(io::Error::from)?;
        let flags = inotify::WatchFlags::CREATE
            | inotify::WatchFlags::DELETE
            | inotify::WatchFlags::MODIFY
            | inotify::WatchFlags::ATTRIB;
        inotify::add_watch(&fd, dir, flags).map_err(io::Error::from)?;
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    let _ = inotify::add_watch(&fd, &p, flags);
                }
            }
        }
        Ok(Self { fd })
    }

    pub fn drain(&self) -> io::Result<bool> {
        let mut buf = [MaybeUninit::<u8>::uninit(); 2048];
        let mut any = false;
        loop {
            let mut reader = inotify::Reader::new(&self.fd, &mut buf);
            match reader.next() {
                Ok(_) => any = true,
                Err(err) => {
                    let io_err = io::Error::from(err);
                    if io_err.kind() == io::ErrorKind::WouldBlock {
                        return Ok(any);
                    }
                    if io_err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(io_err);
                }
            }
        }
    }
}

impl AsFd for PowerSupplyWatcher {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

// ---------------------------------------------------------------------------
// favor-notifyd Unix-socket client (subscribe + reconnect + async commands)
// ---------------------------------------------------------------------------

/// Events emitted by the `favor-notifyd` subscriber thread into calloop.
#[derive(Debug, Clone)]
pub enum NotifyClientEvent {
    History(Vec<NotifyNote>),
    Show(NotifyNote),
    Close(u32),
    Open(NotifyNote),
    Dnd(bool),
    Awake(Vec<favor_shell::notify::AwakeHold>),
    Lock,
    Activity,
}

/// Handle to the `favor-notifyd` subscriber & command threads.
pub struct NotifyClientHandle {
    cmd_tx: mpsc::Sender<String>,
    running: Arc<AtomicBool>,
}

impl std::fmt::Debug for NotifyClientHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotifyClientHandle").finish()
    }
}

impl NotifyClientHandle {
    /// Connects to `$XDG_RUNTIME_DIR/favor-notify.sock` in background threads with automatic
    /// reconnection if `favor-notifyd` restarts.
    pub fn spawn(sock_path: PathBuf, auto_launch_daemon: bool) -> (Self, calloop_channel::Channel<NotifyClientEvent>) {
        let (evt_tx, evt_rx) = calloop_channel::channel::<NotifyClientEvent>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<String>();
        let running = Arc::new(AtomicBool::new(true));

        // Subscriber / history sync thread.
        {
            let run_flag = running.clone();
            let path = sock_path.clone();
            let builder = thread::Builder::new().name("favor-notify-sub".to_string());
            if let Err(err) = builder.spawn(move || {
                run_notify_subscriber(path, auto_launch_daemon, evt_tx, run_flag);
            }) {
                warn!(%err, "Failed to spawn favor-notify-sub thread");
            }
        }

        // Command sender thread (non-blocking dismiss/action/clear/dnd).
        {
            let run_flag = running.clone();
            let path = sock_path;
            let builder = thread::Builder::new().name("favor-notify-cmd".to_string());
            if let Err(err) = builder.spawn(move || {
                run_notify_commander(path, cmd_rx, run_flag);
            }) {
                warn!(%err, "Failed to spawn favor-notify-cmd thread");
            }
        }

        (Self { cmd_tx, running }, evt_rx)
    }

    pub fn dismiss(&self, id: u32) {
        let _ = self.cmd_tx.send(format!("dismiss {id}"));
    }

    /// The screen was locked or unlocked: programs may want to know.
    pub fn locked(&self, on: bool) {
        let _ = self.cmd_tx.send(format!("locked {}", u8::from(on)));
    }

    /// The person is at the computer (sent now and then while they are).
    pub fn used(&self) {
        let _ = self.cmd_tx.send("used".to_string());
    }

    /// A banner-only note whose time is over.
    pub fn expire(&self, id: u32) {
        let _ = self.cmd_tx.send(format!("expire {id}"));
    }

    /// Passes the right to come to the front on to the program, then its action.
    pub fn action_with_token(&self, id: u32, key: &str, token: &str) {
        let _ = self.cmd_tx.send(format!("token {id} {token}"));
        self.action(id, key);
    }

    pub fn action(&self, id: u32, key: &str) {
        let clean = key.replace(['\n', '\r'], "");
        let key_arg = if clean.is_empty() { "default" } else { &clean };
        let _ = self.cmd_tx.send(format!("action {id} {key_arg}"));
    }

    /// An answer typed into the note.
    pub fn reply(&self, id: u32, text: &str) {
        let _ = self.cmd_tx.send(format!("reply {id} {}", text.replace(['\n', '\r'], " ").trim()));
    }

    pub fn clear(&self) {
        let _ = self.cmd_tx.send("clear".to_string());
    }

    pub fn set_dnd(&self, on: bool) {
        let _ = self
            .cmd_tx
            .send(if on { "dnd on".to_string() } else { "dnd off".to_string() });
    }
}

impl Drop for NotifyClientHandle {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
    }
}

fn run_notify_subscriber(
    sock_path: PathBuf,
    auto_launch_daemon: bool,
    tx: calloop_channel::Sender<NotifyClientEvent>,
    running: Arc<AtomicBool>,
) {
    let mut tried_launch = false;

    while running.load(Ordering::SeqCst) {
        match UnixStream::connect(&sock_path) {
            Ok(mut stream) => {
                info!(sock = %sock_path.display(), "Connected to favor-notifyd");
                if let Err(err) = handle_notify_connection(&mut stream, &tx, &running) {
                    debug!(%err, "favor-notifyd connection closed; will reconnect");
                }
            }
            Err(err) => {
                if auto_launch_daemon && !tried_launch {
                    tried_launch = true;
                    debug!(sock = %sock_path.display(), %err, "favor-notifyd socket not ready; attempting to launch favor-notifyd");
                    let _ = Command::new("favor-notifyd")
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn();
                    // Give favor-notifyd a short moment to bind its socket on first start.
                    sleep_interruptible(Duration::from_millis(250), &running);
                    continue;
                }
            }
        }
        sleep_interruptible(NOTIFYD_RECONNECT_DELAY, &running);
    }
}

fn handle_notify_connection(
    stream: &mut UnixStream,
    tx: &calloop_channel::Sender<NotifyClientEvent>,
    running: &AtomicBool,
) -> io::Result<()> {
    let read_stream = stream.try_clone()?;
    let mut reader = BufReader::new(read_stream);

    // 1. Fetch current stored notification history.
    writeln!(stream, "list")?;
    stream.flush()?;
    let mut history = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "EOF during list"));
        }
        match parse_server_line(&line) {
            Ok(NotifyServerLine::Item(note)) => history.push(note),
            Ok(NotifyServerLine::End) => break,
            Ok(_) => {}
            Err(err) => debug!(%err, "Ignoring malformed notifyd list line"),
        }
    }
    let _ = tx.send(NotifyClientEvent::History(history));

    // 2. Subscribe to live notification stream.
    writeln!(stream, "subscribe")?;
    stream.flush()?;

    while running.load(Ordering::SeqCst) {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "notifyd closed stream"));
        }
        match parse_server_line(&line) {
            Ok(NotifyServerLine::Show(note)) => {
                let _ = tx.send(NotifyClientEvent::Show(note));
            }
            Ok(NotifyServerLine::Open(note)) => {
                let _ = tx.send(NotifyClientEvent::Open(note));
            }
            Ok(NotifyServerLine::Close(id)) => {
                let _ = tx.send(NotifyClientEvent::Close(id));
            }
            Ok(NotifyServerLine::Dnd(on)) => {
                let _ = tx.send(NotifyClientEvent::Dnd(on));
            }
            Ok(NotifyServerLine::Awake(holds)) => {
                let _ = tx.send(NotifyClientEvent::Awake(holds));
            }
            Ok(NotifyServerLine::Lock) => {
                let _ = tx.send(NotifyClientEvent::Lock);
            }
            Ok(NotifyServerLine::Activity) => {
                let _ = tx.send(NotifyClientEvent::Activity);
            }
            Ok(_) => {}
            Err(err) => debug!(%err, "Ignoring malformed notifyd stream line"),
        }
    }
    Ok(())
}

fn run_notify_commander(
    sock_path: PathBuf,
    rx: mpsc::Receiver<String>,
    running: Arc<AtomicBool>,
) {
    while running.load(Ordering::SeqCst) {
        let Ok(cmd) = rx.recv() else {
            break;
        };
        if let Ok(mut stream) = UnixStream::connect(&sock_path) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            if writeln!(stream, "{cmd}").is_ok() && stream.flush().is_ok() {
                let mut resp = String::new();
                let mut reader = BufReader::new(stream);
                let _ = reader.read_line(&mut resp);
            }
        }
    }
}

fn sleep_interruptible(duration: Duration, running: &AtomicBool) {
    let deadline = Instant::now() + duration;
    let step = Duration::from_millis(150);
    while running.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        thread::sleep((deadline - now).min(step));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hotspot_notice_is_told_once() {
        let n = |number| Some(favor_hotspot::Notice { number, why: favor_hotspot::Why::Failed, minutes: 0 });
        let mut w = HotspotWatch::default();
        assert!(w.news(n(1000), 5000).is_none(), "from long before the desktop started");
        assert!(w.news(n(1000), 5001).is_none());
        assert_eq!(w.news(n(5002), 5003), n(5002));
        assert!(w.news(n(5002), 5004).is_none());
        // The service does not answer for a while: nothing is told twice.
        assert!(HotspotWatch::default().news(None, 5).is_none());
        assert_eq!(HotspotWatch::default().news(n(4950), 5000), n(4950), "it could not start with the system");
    }

    #[test]
    fn reads_wireless_tablet_battery_from_sysfs() {
        let dir = tempfile::tempdir().unwrap();
        let dev = dir.path().join("wacom_battery_0");
        std::fs::create_dir(&dev).unwrap();
        std::fs::write(dev.join("scope"), "Device\n").unwrap();
        std::fs::write(dev.join("model_name"), "Wacom Intuos Pro M\n").unwrap();
        std::fs::write(dev.join("capacity"), "12\n").unwrap();
        // System battery should be ignored (scope != Device).
        let sys = dir.path().join("BAT0");
        std::fs::create_dir(&sys).unwrap();
        std::fs::write(sys.join("scope"), "System\n").unwrap();
        std::fs::write(sys.join("capacity"), "90\n").unwrap();

        assert_eq!(
            read_wireless_tablet_battery_in(dir.path()),
            Some(("Wacom Intuos Pro M".to_string(), 12, false))
        );
    }

    #[test]
    fn parses_iw_link_ssid_and_signal_bars() {
        let raw = "\
Connected to aa:bb:cc:dd:ee:ff (on wlan0)
\tSSID: FavorOS_Office_5G
\tfreq: 5180
\tsignal: -52 dBm
";
        assert_eq!(parse_iw_link(raw), (Some("FavorOS_Office_5G".to_string()), 3));
        assert_eq!(dbm_to_bars(-50.0), 3);
        assert_eq!(dbm_to_bars(-65.0), 2);
        assert_eq!(dbm_to_bars(-80.0), 1);
        assert_eq!(parse_iw_link("Not connected.\n"), (None, 0));
    }

    #[test]
    fn filters_virtual_network_interface_names() {
        assert!(is_physical_wired_name("eth0"));
        assert!(is_physical_wired_name("enp0s3"));
        assert!(is_physical_wired_name("ens18"));
        assert!(!is_physical_wired_name("lo"));
        assert!(!is_physical_wired_name("docker0"));
        assert!(!is_physical_wired_name("veth1234"));
        assert!(!is_physical_wired_name("virbr0"));
    }

    #[test]
    fn notify_client_roundtrips_over_unix_socket() {
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("favor-notify-client-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test dir");
        let sock = dir.join("favor-notify.sock");
        let listener = UnixListener::bind(&sock).expect("bind mock notifyd");

        let server_thread = thread::spawn(move || {
            let (mut s, _) = listener.accept().expect("accept subscriber");
            let mut r = BufReader::new(s.try_clone().expect("clone"));
            let mut line = String::new();
            r.read_line(&mut line).expect("read list");
            assert_eq!(line.trim(), "list");
            writeln!(
                s,
                "item {{\"id\":1,\"app\":\"Demo\",\"icon\":\"\",\"summary\":\"Hello\",\"body\":\"World\",\"actions\":[],\"urgency\":1,\"timeout_ms\":-1,\"time\":100}}"
            )
            .expect("write item");
            writeln!(s, "end").expect("write end");
            s.flush().expect("flush");

            line.clear();
            r.read_line(&mut line).expect("read subscribe");
            assert_eq!(line.trim(), "subscribe");
            writeln!(s, "dnd 0").expect("write dnd");
            writeln!(
                s,
                "show {{\"id\":2,\"app\":\"Notify\",\"icon\":\"\",\"summary\":\"Ping\",\"body\":\"Pong\",\"actions\":[[\"default\",\"Open\"]],\"urgency\":2,\"timeout_ms\":0,\"time\":101}}"
            )
            .expect("write show");
            s.flush().expect("flush");
            thread::sleep(Duration::from_millis(150));
        });

        let (handle, rx) = NotifyClientHandle::spawn(sock.clone(), false);
        let mut got_history = false;
        let mut got_show = false;
        let mut got_dnd = false;

        let mut evloop = smithay::reexports::calloop::EventLoop::<()>::try_new().expect("evloop");
        let events = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ev_clone = events.clone();
        evloop
            .handle()
            .insert_source(rx, move |evt, _, _| {
                if let calloop_channel::Event::Msg(m) = evt {
                    ev_clone.lock().expect("lock").push(m);
                }
            })
            .expect("insert channel");

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !(got_history && got_show && got_dnd) {
            let _ = evloop.dispatch(Some(Duration::from_millis(20)), &mut ());
            for ev in events.lock().expect("lock").iter() {
                match ev {
                    NotifyClientEvent::History(h) if h.len() == 1 && h[0].id == 1 => got_history = true,
                    NotifyClientEvent::Show(n) if n.id == 2 && n.urgency == 2 => got_show = true,
                    NotifyClientEvent::Dnd(false) => got_dnd = true,
                    _ => {}
                }
            }
        }

        drop(handle);
        let _ = server_thread.join();
        let _ = fs::remove_dir_all(&dir);

        assert!(got_history, "expected initial History event");
        assert!(got_dnd, "expected initial Dnd event");
        assert!(got_show, "expected live Show event");
    }
}
