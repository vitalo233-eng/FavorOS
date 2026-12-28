//! Pure-Rust RFB 3.8 (VNC) server and `xrdp` loopback bridge for FavorOS.
//!
//! Streams composited framebuffer snapshots over TCP without X11:
//! - Loopback session bridge on `127.0.0.1:5910` (enabled when VNC or RDP is enabled) with
//!   RFC 6143 VNC DES challenge/response authentication. The public VNC port and the xrdp
//!   bridge port belong to `favor-remoted`, which connects here.
//! - Decodes remote pointer movement, button clicks, scroll wheel, and X11 KeySyms into
//!   evdev-based [`RemoteInputEvent`] values.

use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const RDP_BRIDGE_PORT: u16 = 5901;
/// Loopback port of the local desktop's own RFB server. Only the remote session manager
/// (`favor-remoted`, which owns the public VNC port and the xrdp bridge port) connects here,
/// with the token in [`MAIN_TOKEN_PATH`] as the VNC password.
pub const SESSION_BRIDGE_PORT: u16 = 5910;
/// Directory of the remote session manager's runtime files (root only).
pub const RUN_DIR: &str = "/run/favor-remote";
pub const MAIN_TOKEN_PATH: &str = "/run/favor-remote/main.token";

/// Random 8-character password for a loopback session bridge.
pub fn new_token() -> String {
    const ABC: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let raw = generate_challenge_16();
    raw.iter().take(8).map(|b| ABC[*b as usize % ABC.len()] as char).collect()
}

/// Token of the local desktop's bridge: from `FAVOR_REMOTE_BRIDGE_TOKEN` (a remote session),
/// or a fresh one written to [`MAIN_TOKEN_PATH`] (mode 0600).
fn bridge_token() -> String {
    if let Ok(t) = std::env::var("FAVOR_REMOTE_BRIDGE_TOKEN") {
        if !t.is_empty() {
            return t;
        }
    }
    let t = new_token();
    let _ = fs::create_dir_all(RUN_DIR);
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let _ = fs::set_permissions(RUN_DIR, fs::Permissions::from_mode(0o700));
    let tmp = format!("{MAIN_TOKEN_PATH}.tmp");
    if let Ok(mut f) = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp) {
        let _ = f.write_all(t.as_bytes());
        let _ = fs::rename(&tmp, MAIN_TOKEN_PATH);
    }
    t
}

/// Port of this compositor's bridge: `FAVOR_REMOTE_BRIDGE_PORT` (a remote session) or
/// [`SESSION_BRIDGE_PORT`].
pub fn bridge_port() -> u16 {
    std::env::var("FAVOR_REMOTE_BRIDGE_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(SESSION_BRIDGE_PORT)
}

// Linux evdev button codes (`linux/input-event-codes.h`).
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;

// Linux evdev key codes used by `keysym_to_evdev`.
const KEY_TAB: u16 = 15;
const KEY_LEFTCTRL: u16 = 29;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_LEFTALT: u16 = 56;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_RIGHTALT: u16 = 100;
const KEY_UP: u16 = 103;
const KEY_LEFT: u16 = 105;
const KEY_RIGHT: u16 = 106;
const KEY_DOWN: u16 = 108;
const KEY_LEFTMETA: u16 = 125;
const KEY_RIGHTMETA: u16 = 126;

const RFB_ENCODING_RAW: i32 = 0;
const RFB_PSEUDO_DESKTOP_SIZE: i32 = -223;
const CONFIG_POLL_INTERVAL: Duration = Duration::from_millis(800);
const INITIAL_FRAME_WAIT: Duration = Duration::from_millis(300);
const INCREMENTAL_FRAME_WAIT: Duration = Duration::from_millis(32);

/// Remote pointer/keyboard event decoded from RFB client messages.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RemoteInputEvent {
    Key { code: u32, pressed: bool },
    PointerMotion { x: f64, y: f64 },
    PointerButton { button: u32, pressed: bool },
    PointerScroll { delta_y: f64 },
}

/// Asynchronous lifecycle/input notifications emitted by [`RemoteDesktopHost`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostEvent {
    ClientConnected,
    ClientDisconnected,
    InputReady,
    /// A client waits for a newer picture, for the first time since the last one.
    PictureAsked,
}

/// Callback invoked from VNC worker threads to wake an event-driven compositor loop.
pub type HostNotifier = Arc<dyn Fn(HostEvent) + Send + Sync>;

/// Subset of `favor-remote.toml` relevant to the VNC server and `xrdp` loopback bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteVncConfig {
    pub vnc_enabled: bool,
    pub vnc_port: u16,
    pub vnc_password: String,
    pub vnc_view_only: bool,
    pub rdp_enabled: bool,
    pub rdp_password: String,
}

impl Default for RemoteVncConfig {
    fn default() -> Self {
        Self {
            vnc_enabled: false,
            vnc_port: 5900,
            vnc_password: String::new(),
            vnc_view_only: false,
            rdp_enabled: false,
            rdp_password: String::new(),
        }
    }
}

impl RemoteVncConfig {
    pub fn load_from_path(path: &Path) -> Self {
        let mut cfg = Self::default();
        let Ok(raw) = fs::read_to_string(path) else {
            return cfg;
        };
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim().trim_matches('"');
            match key {
                "vnc_enabled" => cfg.vnc_enabled = val == "true",
                "vnc_port" => {
                    if let Ok(p) = val.parse::<u16>() {
                        if p >= 1024 {
                            cfg.vnc_port = p;
                        }
                    }
                }
                "vnc_password" => cfg.vnc_password = val.to_string(),
                "vnc_view_only" => cfg.vnc_view_only = val == "true",
                "rdp_enabled" => cfg.rdp_enabled = val == "true",
                "rdp_password" => cfg.rdp_password = val.to_string(),
                _ => {}
            }
        }
        cfg
    }

    pub fn any_enabled(&self) -> bool {
        self.vnc_enabled || self.rdp_enabled
    }
}

/// Immutable XRGB8888 (`0xFFRRGGBB`) framebuffer snapshot shared with VNC client threads.
#[derive(Clone)]
pub struct FrameSnapshot {
    pub width: u32,
    pub height: u32,
    pub generation: u64,
    pub pixels: Vec<u32>,
}

/// Converts packed `[R, G, B, A]` bytes (e.g. `Fourcc::Abgr8888` offscreen readback) into
/// `0xFFRRGGBB` pixels expected by [`RemoteDesktopHost::publish_frame`].
pub fn rgba_to_xrgb_u32(rgba: &[u8]) -> Vec<u32> {
    let mut out = Vec::with_capacity(rgba.len() / 4);
    for px in rgba.as_chunks::<4>().0 {
        let r = u32::from(px[0]);
        let g = u32::from(px[1]);
        let b = u32::from(px[2]);
        out.push(0xFF00_0000 | (r << 16) | (g << 8) | b);
    }
    out
}

struct SharedVncState {
    frame: Mutex<Arc<FrameSnapshot>>,
    frame_cv: Condvar,
    frame_gen: AtomicU64,
    /// A client waits for a newer picture. Between its requests none has to be made.
    asked: AtomicBool,
    /// The screen has changed since the last picture was made.
    stale: AtomicBool,
    inputs: Mutex<Vec<RemoteInputEvent>>,
    public_clients: AtomicUsize,
    bridge_clients: AtomicUsize,
    notifier: Option<HostNotifier>,
}

impl SharedVncState {
    fn notify(&self, event: HostEvent) {
        if let Some(cb) = &self.notifier {
            cb(event);
        }
    }

    fn snapshot(&self) -> Arc<FrameSnapshot> {
        self.frame
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Gives pictures of the screen to the connected clients, from any thread.
#[derive(Clone)]
pub struct FramePublisher(Arc<SharedVncState>);

impl FramePublisher {
    pub fn publish(&self, width: u32, height: u32, pixels: Vec<u32>) {
        if width == 0 || height == 0 || pixels.len() != width as usize * height as usize {
            return;
        }
        let generation = self.0.frame_gen.fetch_add(1, Ordering::Relaxed) + 1;
        *self.0.frame.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(FrameSnapshot { width, height, generation, pixels });
        self.0.asked.store(false, Ordering::Relaxed);
        self.0.frame_cv.notify_all();
    }
}

struct ActiveListener {
    local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl ActiveListener {
    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ActiveListener {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

/// Manages the hot-reloadable loopback session bridge (`127.0.0.1:5910`) of the desktop.
pub struct RemoteDesktopHost {
    config_path: Option<PathBuf>,
    status_path: Option<PathBuf>,
    shared: Arc<SharedVncState>,
    current_cfg: RemoteVncConfig,
    public_listener: Option<ActiveListener>,
    bridge_listener: Option<ActiveListener>,
    bridge_port: u16,
    /// Same bridge on `[::1]`: xrdp's VNC module resolves the loopback host to IPv6 first.
    bridge_listener_v6: Option<ActiveListener>,
    bridge_token: String,
    last_cfg_poll: Instant,
}

impl fmt::Debug for RemoteDesktopHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteDesktopHost")
            .field("config_path", &self.config_path)
            .field("public_addr", &self.public_addr())
            .field("bridge_addr", &self.bridge_addr())
            .field("clients", &self.client_count())
            .finish()
    }
}

impl RemoteDesktopHost {
    /// Starts a host using the default `FAVOR_ROOT` config path and `/run/favor-vnc.status`.
    pub fn start(width: u32, height: u32) -> Self {
        let favor_root = default_favor_root();
        let config_path = favor_root.join("system").join("favor-remote.toml");
        let status_path = default_status_path();
        Self::start_with_options(width, height, config_path, Some(status_path), bridge_port(), None)
    }

    /// Starts a host bound to explicit config/status paths, the port of the session bridge
    /// (0: any free one) and an optional event notifier.
    pub fn start_with_options(
        width: u32,
        height: u32,
        config_path: PathBuf,
        status_path: Option<PathBuf>,
        bridge_port: u16,
        notifier: Option<HostNotifier>,
    ) -> Self {
        let shared = build_shared_state(width, height, notifier);
        let mut host = Self {
            config_path: Some(config_path),
            status_path,
            shared,
            current_cfg: RemoteVncConfig::default(),
            public_listener: None,
            bridge_listener: None,
            bridge_port,
            bridge_listener_v6: None,
            bridge_token: bridge_token(),
            last_cfg_poll: Instant::now()
                .checked_sub(Duration::from_secs(5))
                .unwrap_or_else(Instant::now),
        };
        host.reload_config_now();
        host
    }

    /// Starts a standalone loopback VNC host on an OS-assigned free port (`127.0.0.1:0`),
    /// intended for integration tests.
    pub fn start_ephemeral(
        width: u32,
        height: u32,
        password: String,
        view_only: bool,
        notifier: Option<HostNotifier>,
    ) -> std::io::Result<(Self, SocketAddr)> {
        let shared = build_shared_state(width, height, notifier);
        let listener = spawn_rfb_listener(
            "127.0.0.1:0".to_string(),
            password.clone(),
            view_only,
            false,
            shared.clone(),
        )?;
        let addr = listener.local_addr;
        let cfg = RemoteVncConfig {
            vnc_enabled: true,
            vnc_port: addr.port(),
            vnc_password: password,
            vnc_view_only: view_only,
            rdp_enabled: false,
            rdp_password: String::new(),
        };
        let host = Self {
            config_path: None,
            status_path: None,
            shared,
            current_cfg: cfg,
            public_listener: Some(listener),
            bridge_listener: None,
            bridge_port: bridge_port(),
            bridge_listener_v6: None,
            bridge_token: bridge_token(),
            last_cfg_poll: Instant::now(),
        };
        Ok((host, addr))
    }

    pub fn has_clients(&self) -> bool {
        self.client_count() > 0
    }

    /// A client waits for a newer picture than the last one.
    pub fn picture_asked(&self) -> bool {
        self.shared.asked.load(Ordering::Relaxed)
    }

    /// The last picture is no longer what the screen shows: the next request waits for a new one.
    pub fn set_stale(&self, stale: bool) {
        self.shared.stale.store(stale, Ordering::Relaxed);
    }

    pub fn client_count(&self) -> usize {
        self.shared.public_clients.load(Ordering::Relaxed)
            + self.shared.bridge_clients.load(Ordering::Relaxed)
    }

    pub fn is_listening(&self) -> bool {
        self.public_listener.is_some() || self.bridge_listener.is_some()
    }

    pub fn public_addr(&self) -> Option<SocketAddr> {
        self.public_listener.as_ref().map(|l| l.local_addr)
    }

    pub fn bridge_addr(&self) -> Option<SocketAddr> {
        self.bridge_listener.as_ref().map(|l| l.local_addr)
    }

    pub fn config(&self) -> &RemoteVncConfig {
        &self.current_cfg
    }

    /// Updates advertised framebuffer dimensions before the first real frame is captured
    /// (or after an output resize while idle) without bumping the frame generation.
    pub fn set_dimensions(&self, width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        let mut guard = self.shared.frame.lock().unwrap_or_else(|e| e.into_inner());
        if guard.width == w && guard.height == h {
            return;
        }
        let gen = guard.generation;
        *guard = Arc::new(FrameSnapshot {
            width: w,
            height: h,
            generation: gen,
            pixels: vec![0xFF0B_1020; (w as usize) * (h as usize)],
        });
    }

    /// Publishes the latest composited XRGB8888 (`0xFFRRGGBB`) screen pixels to connected clients.
    pub fn publish_frame(&self, width: u32, height: u32, pixels: &[u32]) {
        if !self.has_clients() {
            return;
        }
        let expected = (width as usize).saturating_mul(height as usize);
        if width == 0 || height == 0 || pixels.len() < expected {
            return;
        }
        let next_gen = self.shared.frame_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let snap = Arc::new(FrameSnapshot {
            width,
            height,
            generation: next_gen,
            pixels: pixels[..expected].to_vec(),
        });
        let mut guard = self.shared.frame.lock().unwrap_or_else(|e| e.into_inner());
        *guard = snap;
        drop(guard);
        self.shared.asked.store(false, Ordering::Relaxed);
        self.shared.frame_cv.notify_all();
    }

    /// What publishes pictures from another thread.
    pub fn publisher(&self) -> FramePublisher {
        FramePublisher(self.shared.clone())
    }

    /// Converts RGBA8 (`[R, G, B, A]`) pixels and publishes them if at least one client is connected.
    pub fn publish_frame_rgba(&self, width: u32, height: u32, rgba: &[u8]) {
        if !self.has_clients() {
            return;
        }
        let expected_bytes = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        if width == 0 || height == 0 || rgba.len() < expected_bytes {
            return;
        }
        let pixels = rgba_to_xrgb_u32(&rgba[..expected_bytes]);
        self.publish_frame(width, height, &pixels);
    }

    /// Drains remote pointer and keyboard events queued by VNC/RDP client threads.
    pub fn drain_input_events(&self) -> Vec<RemoteInputEvent> {
        let mut guard = self.shared.inputs.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_empty() {
            Vec::new()
        } else {
            std::mem::take(&mut *guard)
        }
    }

    /// Periodically hot-reloads `favor-remote.toml` (throttled to 800 ms) and reconciles listeners.
    pub fn poll_config_reload(&mut self) {
        if self.last_cfg_poll.elapsed() < CONFIG_POLL_INTERVAL {
            return;
        }
        self.reload_config_now();
    }

    /// Immediately reloads `favor-remote.toml` and reconciles VNC / RDP bridge listeners.
    /// Returns `true` if the configuration changed.
    pub fn reload_config_now(&mut self) -> bool {
        self.last_cfg_poll = Instant::now();
        let Some(config_path) = self.config_path.clone() else {
            return false;
        };
        let next = RemoteVncConfig::load_from_path(&config_path);
        let changed = next != self.current_cfg;
        if changed {
            self.reconcile_listeners(&next);
            self.current_cfg = next;
        }
        self.write_status_file();
        changed
    }

    fn reconcile_listeners(&mut self, next: &RemoteVncConfig) {
        // The public VNC port and the xrdp bridge belong to `favor-remoted` (sign-in screen and
        // one session per user); the compositor serves its desktop only on a loopback port,
        // behind a token only that manager knows.
        if let Some(mut old) = self.public_listener.take() {
            old.stop_and_join();
        }
        if let Some(mut old) = self.bridge_listener_v6.take() {
            old.stop_and_join();
        }
        let want_bridge = next.rdp_enabled || next.vnc_enabled;
        if !want_bridge {
            if let Some(mut old) = self.bridge_listener.take() {
                old.stop_and_join();
            }
        }
        if want_bridge && self.bridge_listener.is_none() {
            let addr = format!("127.0.0.1:{}", self.bridge_port);
            match spawn_rfb_listener(addr.clone(), self.bridge_token.clone(), false, true, self.shared.clone()) {
                Ok(l) => self.bridge_listener = Some(l),
                Err(err) => eprintln!("[favor-remote] Failed to bind session bridge {addr}: {err}"),
            }
        }
    }

    /// Bridge-only host of a remote user session (`FAVOR_REMOTE_BRIDGE_PORT` /
    /// `FAVOR_REMOTE_BRIDGE_TOKEN`), without a config file.
    pub fn start_session_bridge(width: u32, height: u32, notifier: Option<HostNotifier>) -> Self {
        let shared = build_shared_state(width, height, notifier);
        let mut host = Self {
            config_path: None,
            status_path: None,
            shared,
            current_cfg: RemoteVncConfig::default(),
            public_listener: None,
            bridge_listener: None,
            bridge_port: bridge_port(),
            bridge_listener_v6: None,
            bridge_token: bridge_token(),
            last_cfg_poll: Instant::now(),
        };
        let cfg = RemoteVncConfig { rdp_enabled: true, ..RemoteVncConfig::default() };
        host.reconcile_listeners(&cfg);
        host.current_cfg = cfg;
        host
    }

    pub fn write_status_file(&self) {
        let Some(status_path) = &self.status_path else {
            return;
        };
        let body = format!(
            "vnc_listening = {}\nvnc_port = {}\nvnc_clients = {}\nrdp_bridge_listening = {}\nrdp_bridge_clients = {}\n",
            self.public_listener.is_some(),
            self.current_cfg.vnc_port,
            self.shared.public_clients.load(Ordering::Relaxed),
            self.bridge_listener.is_some(),
            self.shared.bridge_clients.load(Ordering::Relaxed),
        );
        let _ = fs::write(status_path, body);
    }
}

impl Drop for RemoteDesktopHost {
    fn drop(&mut self) {
        if let Some(mut l) = self.public_listener.take() {
            l.stop_and_join();
        }
        if let Some(mut l) = self.bridge_listener.take() {
            l.stop_and_join();
        }
        self.write_status_file();
    }
}

fn default_favor_root() -> PathBuf {
    std::env::var("FAVOR_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            if Path::new("/var/lib/favoros").is_dir() {
                PathBuf::from("/var/lib/favoros")
            } else {
                std::env::var("HOME")
                    .map(|h| PathBuf::from(h).join(".local/share/favoros"))
                    .unwrap_or_else(|_| PathBuf::from("/tmp/favoros"))
            }
        })
}

pub fn default_status_path() -> PathBuf {
    if Path::new("/run").is_dir() {
        PathBuf::from("/run/favor-vnc.status")
    } else {
        std::env::temp_dir().join("favor-vnc.status")
    }
}

fn build_shared_state(
    width: u32,
    height: u32,
    notifier: Option<HostNotifier>,
) -> Arc<SharedVncState> {
    let w = width.max(1);
    let h = height.max(1);
    let init_frame = Arc::new(FrameSnapshot {
        width: w,
        height: h,
        generation: 0,
        pixels: vec![0xFF0B_1020; (w as usize) * (h as usize)],
    });
    Arc::new(SharedVncState {
        frame: Mutex::new(init_frame),
        frame_cv: Condvar::new(),
        frame_gen: AtomicU64::new(0),
        asked: AtomicBool::new(false),
        stale: AtomicBool::new(false),
        inputs: Mutex::new(Vec::new()),
        public_clients: AtomicUsize::new(0),
        bridge_clients: AtomicUsize::new(0),
        notifier,
    })
}

struct ClientCounterGuard {
    shared: Arc<SharedVncState>,
    is_bridge: bool,
}

impl ClientCounterGuard {
    fn new(shared: Arc<SharedVncState>, is_bridge: bool) -> Self {
        let counter = if is_bridge {
            &shared.bridge_clients
        } else {
            &shared.public_clients
        };
        counter.fetch_add(1, Ordering::Relaxed);
        shared.notify(HostEvent::ClientConnected);
        Self { shared, is_bridge }
    }
}

impl Drop for ClientCounterGuard {
    fn drop(&mut self) {
        let counter = if self.is_bridge {
            &self.shared.bridge_clients
        } else {
            &self.shared.public_clients
        };
        counter.fetch_sub(1, Ordering::Relaxed);
        self.shared.notify(HostEvent::ClientDisconnected);
    }
}

fn spawn_rfb_listener(
    bind_addr: String,
    password: String,
    view_only: bool,
    is_bridge: bool,
    shared: Arc<SharedVncState>,
) -> std::io::Result<ActiveListener> {
    let listener = TcpListener::bind(&bind_addr)?;
    let local_addr = listener.local_addr()?;
    let _ = listener.set_nonblocking(true);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = stop.clone();
    let pw_bg = password.clone();

    let accept_thread = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _peer)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_nodelay(true);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(40)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    let sh = shared.clone();
                    let pw = pw_bg.clone();
                    let st = stop_bg.clone();
                    thread::spawn(move || {
                        let _guard = ClientCounterGuard::new(sh.clone(), is_bridge);
                        let _ = serve_rfb_client(stream, sh, &pw, view_only, &st);
                    });
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    });

    Ok(ActiveListener {
        local_addr,
        stop,
        accept_thread: Some(accept_thread),
    })
}

#[derive(Clone, Copy)]
struct ClientPixelFormat {
    bpp: u8,
    big_endian: bool,
    red_max: u16,
    green_max: u16,
    blue_max: u16,
    red_shift: u8,
    green_shift: u8,
    blue_shift: u8,
}

impl Default for ClientPixelFormat {
    fn default() -> Self {
        Self {
            bpp: 32,
            big_endian: false,
            red_max: 255,
            green_max: 255,
            blue_max: 255,
            red_shift: 16,
            green_shift: 8,
            blue_shift: 0,
        }
    }
}

fn wait_for_frame(
    shared: &SharedVncState,
    prev_gen: u64,
    max_wait: Duration,
    stop: &AtomicBool,
) -> Arc<FrameSnapshot> {
    if !shared.asked.swap(true, Ordering::Relaxed) {
        shared.notify(HostEvent::PictureAsked);
    }
    let deadline = Instant::now() + max_wait;
    let mut guard = shared.frame.lock().unwrap_or_else(|e| e.into_inner());
    while guard.generation == prev_gen && !stop.load(Ordering::Relaxed) {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        let step = remaining.min(Duration::from_millis(40));
        let (next_guard, _) = shared
            .frame_cv
            .wait_timeout(guard, step)
            .unwrap_or_else(|e| e.into_inner());
        guard = next_guard;
    }
    guard.clone()
}

fn serve_rfb_client(
    mut stream: TcpStream,
    shared: Arc<SharedVncState>,
    password: &str,
    view_only: bool,
    stop: &AtomicBool,
) -> std::io::Result<()> {
    // 1. RFB 3.8 version handshake.
    stream.write_all(b"RFB 003.008\n")?;
    let mut ver_buf = [0u8; 12];
    read_exact_blocking(&mut stream, &mut ver_buf, stop)?;
    if !ver_buf.starts_with(b"RFB ") {
        return Ok(());
    }

    // 2. Security negotiation (1 = None, 2 = VNC Auth DES).
    let use_auth = !password.is_empty();
    let sec_type: u8 = if use_auth { 2 } else { 1 };
    // RFB 3.3 (xrdp's VNC module): the server picks the type as a u32, with no list, no
    // choice from the client and no SecurityResult for type None.
    let legacy = &ver_buf[..11] == b"RFB 003.003";
    if legacy {
        stream.write_all(&(sec_type as u32).to_be_bytes())?;
    } else {
        stream.write_all(&[1u8, sec_type])?;
        let mut chosen = [0u8; 1];
        read_exact_blocking(&mut stream, &mut chosen, stop)?;
        if chosen[0] != sec_type {
            stream.write_all(&1u32.to_be_bytes())?;
            return Ok(());
        }
    }

    if use_auth {
        let challenge = generate_challenge_16();
        stream.write_all(&challenge)?;
        let mut response = [0u8; 16];
        read_exact_blocking(&mut stream, &mut response, stop)?;
        let expected = vnc_des_encrypt_challenge(password, &challenge);
        if response != expected {
            stream.write_all(&1u32.to_be_bytes())?;
            if legacy {
                return Ok(());
            }
            let msg = b"Authentication failed";
            stream.write_all(&(msg.len() as u32).to_be_bytes())?;
            stream.write_all(msg)?;
            return Ok(());
        }
    }
    // SecurityResult = OK (0).
    if use_auth || !legacy {
        stream.write_all(&0u32.to_be_bytes())?;
    }

    // 3. ClientInit (1-byte shared flag).
    let mut shared_flag = [0u8; 1];
    read_exact_blocking(&mut stream, &mut shared_flag, stop)?;

    // 4. ServerInit.
    let snap = shared.snapshot();
    let mut advertised_dims = (snap.width, snap.height);
    let name = b"FavorOS Desktop";
    let mut init = Vec::with_capacity(24 + name.len());
    init.extend_from_slice(&(snap.width as u16).to_be_bytes());
    init.extend_from_slice(&(snap.height as u16).to_be_bytes());
    // PixelFormat (16 bytes): 32bpp, depth 24, little-endian, true-color, XRGB8888.
    init.push(32); // bits-per-pixel
    init.push(24); // depth
    init.push(0); // big-endian = false
    init.push(1); // true-color = true
    init.extend_from_slice(&255u16.to_be_bytes()); // red-max
    init.extend_from_slice(&255u16.to_be_bytes()); // green-max
    init.extend_from_slice(&255u16.to_be_bytes()); // blue-max
    init.push(16); // red-shift
    init.push(8); // green-shift
    init.push(0); // blue-shift
    init.extend_from_slice(&[0u8; 3]); // padding
    init.extend_from_slice(&(name.len() as u32).to_be_bytes());
    init.extend_from_slice(name);
    stream.write_all(&init)?;

    let mut pf = ClientPixelFormat::default();
    let mut supports_desktop_size = false;
    let mut prev_pixels: Vec<u32> = Vec::new();
    let mut prev_dims: (u32, u32) = (0, 0);
    let mut prev_gen: u64 = u64::MAX;
    let mut prev_buttons: u8 = 0;

    // 5. RFB Client -> Server message loop.
    while !stop.load(Ordering::Relaxed) {
        let mut msg_type = [0u8; 1];
        match stream.read(&mut msg_type) {
            Ok(0) => break,
            Ok(_) => {}
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }

        match msg_type[0] {
            0 => {
                // SetPixelFormat (3 pad + 16 pixel format).
                let mut buf = [0u8; 19];
                read_exact_blocking(&mut stream, &mut buf, stop)?;
                pf = ClientPixelFormat {
                    bpp: buf[3],
                    big_endian: buf[5] != 0,
                    red_max: u16::from_be_bytes([buf[7], buf[8]]),
                    green_max: u16::from_be_bytes([buf[9], buf[10]]),
                    blue_max: u16::from_be_bytes([buf[11], buf[12]]),
                    red_shift: buf[13],
                    green_shift: buf[14],
                    blue_shift: buf[15],
                };
            }
            2 => {
                // SetEncodings (1 pad + 2 count + count * 4).
                let mut hdr = [0u8; 3];
                read_exact_blocking(&mut stream, &mut hdr, stop)?;
                let count = u16::from_be_bytes([hdr[1], hdr[2]]) as usize;
                let mut encs = vec![0u8; count * 4];
                read_exact_blocking(&mut stream, &mut encs, stop)?;
                supports_desktop_size = encs.as_chunks::<4>().0.iter().any(|chunk| {
                    i32::from_be_bytes(*chunk) == RFB_PSEUDO_DESKTOP_SIZE
                });
            }
            3 => {
                // FramebufferUpdateRequest (1 incremental, 2 x, 2 y, 2 w, 2 h).
                let mut req = [0u8; 9];
                read_exact_blocking(&mut stream, &mut req, stop)?;
                let incremental = req[0] != 0;
                let rx = u16::from_be_bytes([req[1], req[2]]) as u32;
                let ry = u16::from_be_bytes([req[3], req[4]]) as u32;
                let rw = u16::from_be_bytes([req[5], req[6]]) as u32;
                let rh = u16::from_be_bytes([req[7], req[8]]) as u32;

                let made = shared.frame_gen.load(Ordering::Relaxed);
                let cur = if made == 0 && !incremental || shared.stale.load(Ordering::Relaxed) {
                    // Wait briefly for the compositor's first real captured frame, or for one of
                    // the screen as it is now.
                    wait_for_frame(&shared, made, INITIAL_FRAME_WAIT, stop)
                } else if incremental && shared.frame_gen.load(Ordering::Relaxed) == prev_gen {
                    wait_for_frame(&shared, prev_gen, INCREMENTAL_FRAME_WAIT, stop)
                } else {
                    shared.snapshot()
                };

                if supports_desktop_size && (cur.width, cur.height) != advertised_dims {
                    send_desktop_size_update(&mut stream, cur.width, cur.height)?;
                    advertised_dims = (cur.width, cur.height);
                    prev_dims = (0, 0);
                }

                let dims_changed = (cur.width, cur.height) != prev_dims
                    || prev_pixels.len() != cur.pixels.len();
                let rects = if !incremental || dims_changed {
                    let x0 = rx.min(cur.width);
                    let y0 = ry.min(cur.height);
                    let w = rw.min(cur.width.saturating_sub(x0));
                    let h = rh.min(cur.height.saturating_sub(y0));
                    if w > 0 && h > 0 {
                        vec![(x0, y0, w, h)]
                    } else {
                        Vec::new()
                    }
                } else {
                    compute_dirty_tiles(&prev_pixels, &cur.pixels, cur.width, cur.height, 64)
                };

                if !rects.is_empty() {
                    send_framebuffer_update(&mut stream, &cur, &rects, pf)?;
                    prev_pixels = cur.pixels.clone();
                    prev_dims = (cur.width, cur.height);
                } else {
                    // Send empty 0-rect update so client stays responsive.
                    stream.write_all(&[0u8, 0, 0, 0])?;
                }
                // Also of a picture that looks as the last one: it is not compared again.
                prev_gen = cur.generation;
            }
            4 => {
                // KeyEvent (1 down, 2 pad, 4 keysym).
                let mut buf = [0u8; 7];
                read_exact_blocking(&mut stream, &mut buf, stop)?;
                if !view_only {
                    let pressed = buf[0] != 0;
                    let keysym = u32::from_be_bytes([buf[3], buf[4], buf[5], buf[6]]);
                    if let Some(keycode) = keysym_to_evdev(keysym) {
                        {
                            let mut q = shared.inputs.lock().unwrap_or_else(|e| e.into_inner());
                            q.push(RemoteInputEvent::Key {
                                code: keycode,
                                pressed,
                            });
                        }
                        shared.notify(HostEvent::InputReady);
                    }
                }
            }
            5 => {
                // PointerEvent (1 button-mask, 2 x, 2 y).
                let mut buf = [0u8; 5];
                read_exact_blocking(&mut stream, &mut buf, stop)?;
                if !view_only {
                    let mask = buf[0];
                    let x = u16::from_be_bytes([buf[1], buf[2]]) as f64;
                    let y = u16::from_be_bytes([buf[3], buf[4]]) as f64;
                    {
                        let mut q = shared.inputs.lock().unwrap_or_else(|e| e.into_inner());
                        q.push(RemoteInputEvent::PointerMotion { x, y });
                        let changed = mask ^ prev_buttons;
                        if (changed & 0x01) != 0 {
                            q.push(RemoteInputEvent::PointerButton {
                                button: BTN_LEFT,
                                pressed: (mask & 0x01) != 0,
                            });
                        }
                        if (changed & 0x02) != 0 {
                            q.push(RemoteInputEvent::PointerButton {
                                button: BTN_MIDDLE,
                                pressed: (mask & 0x02) != 0,
                            });
                        }
                        if (changed & 0x04) != 0 {
                            q.push(RemoteInputEvent::PointerButton {
                                button: BTN_RIGHT,
                                pressed: (mask & 0x04) != 0,
                            });
                        }
                        // Button 4 = wheel up, Button 5 = wheel down.
                        if (mask & 0x08) != 0 && (prev_buttons & 0x08) == 0 {
                            q.push(RemoteInputEvent::PointerScroll { delta_y: -24.0 });
                        }
                        if (mask & 0x10) != 0 && (prev_buttons & 0x10) == 0 {
                            q.push(RemoteInputEvent::PointerScroll { delta_y: 24.0 });
                        }
                    }
                    prev_buttons = mask;
                    shared.notify(HostEvent::InputReady);
                }
            }
            6 => {
                // ClientCutText (3 pad + 4 len + payload).
                let mut hdr = [0u8; 7];
                read_exact_blocking(&mut stream, &mut hdr, stop)?;
                let len = u32::from_be_bytes([hdr[3], hdr[4], hdr[5], hdr[6]]).min(262_144) as usize;
                let mut discard = vec![0u8; len];
                read_exact_blocking(&mut stream, &mut discard, stop)?;
            }
            _ => break,
        }
    }

    Ok(())
}

fn read_exact_blocking(
    stream: &mut TcpStream,
    buf: &mut [u8],
    stop: &AtomicBool,
) -> std::io::Result<()> {
    let mut read_so_far = 0;
    while read_so_far < buf.len() {
        if stop.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "stopping",
            ));
        }
        match stream.read(&mut buf[read_so_far..]) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "eof",
                ))
            }
            Ok(n) => read_so_far += n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn compute_dirty_tiles(
    prev: &[u32],
    cur: &[u32],
    w: u32,
    h: u32,
    tile: u32,
) -> Vec<(u32, u32, u32, u32)> {
    let mut rects = Vec::new();
    let wu = w as usize;
    let total = wu.saturating_mul(h as usize);
    if prev.len() < total || cur.len() < total {
        return rects;
    }
    let mut ty = 0;
    while ty < h {
        let th = tile.min(h - ty);
        let mut tx = 0;
        while tx < w {
            let tw = tile.min(w - tx);
            let mut dirty = false;
            'check: for dy in 0..th {
                let row = ((ty + dy) as usize) * wu + tx as usize;
                let end = row + tw as usize;
                if prev[row..end] != cur[row..end] {
                    dirty = true;
                    break 'check;
                }
            }
            if dirty {
                rects.push((tx, ty, tw, th));
            }
            tx += tile;
        }
        ty += tile;
    }
    rects
}

fn send_desktop_size_update(stream: &mut TcpStream, width: u32, height: u32) -> std::io::Result<()> {
    let mut msg = [0u8; 16];
    msg[0] = 0; // FramebufferUpdate
    msg[1] = 0;
    msg[2..4].copy_from_slice(&1u16.to_be_bytes());
    msg[4..6].copy_from_slice(&0u16.to_be_bytes()); // x
    msg[6..8].copy_from_slice(&0u16.to_be_bytes()); // y
    msg[8..10].copy_from_slice(&(width as u16).to_be_bytes());
    msg[10..12].copy_from_slice(&(height as u16).to_be_bytes());
    msg[12..16].copy_from_slice(&RFB_PSEUDO_DESKTOP_SIZE.to_be_bytes());
    stream.write_all(&msg)
}

fn send_framebuffer_update(
    stream: &mut TcpStream,
    snap: &FrameSnapshot,
    rects: &[(u32, u32, u32, u32)],
    pf: ClientPixelFormat,
) -> std::io::Result<()> {
    let mut header = [0u8; 4];
    header[0] = 0; // FramebufferUpdate
    header[1] = 0;
    let count = rects.len().min(u16::MAX as usize) as u16;
    header[2..4].copy_from_slice(&count.to_be_bytes());
    stream.write_all(&header)?;

    let fast_xrgb32 = pf.bpp == 32
        && !pf.big_endian
        && pf.red_max == 255
        && pf.green_max == 255
        && pf.blue_max == 255
        && pf.red_shift == 16
        && pf.green_shift == 8
        && pf.blue_shift == 0;
    let bpp_bytes = (pf.bpp as usize / 8).max(1);
    let sw = snap.width as usize;

    let mut scratch: Vec<u8> = Vec::new();
    for &(rx, ry, rw, rh) in rects.iter().take(count as usize) {
        let mut rhdr = [0u8; 12];
        rhdr[0..2].copy_from_slice(&(rx as u16).to_be_bytes());
        rhdr[2..4].copy_from_slice(&(ry as u16).to_be_bytes());
        rhdr[4..6].copy_from_slice(&(rw as u16).to_be_bytes());
        rhdr[6..8].copy_from_slice(&(rh as u16).to_be_bytes());
        rhdr[8..12].copy_from_slice(&RFB_ENCODING_RAW.to_be_bytes());
        stream.write_all(&rhdr)?;

        let byte_len = (rw as usize) * (rh as usize) * bpp_bytes;
        scratch.clear();
        scratch.reserve(byte_len);

        if fast_xrgb32 {
            for dy in 0..rh as usize {
                let start = (ry as usize + dy) * sw + rx as usize;
                let end = start + rw as usize;
                if end <= snap.pixels.len() {
                    for &px in &snap.pixels[start..end] {
                        scratch.extend_from_slice(&px.to_le_bytes());
                    }
                }
            }
        } else {
            for dy in 0..rh as usize {
                let start = (ry as usize + dy) * sw + rx as usize;
                let end = start + rw as usize;
                if end > snap.pixels.len() {
                    continue;
                }
                for &px in &snap.pixels[start..end] {
                    let r = ((px >> 16) & 0xFF) * (pf.red_max as u32) / 255;
                    let g = ((px >> 8) & 0xFF) * (pf.green_max as u32) / 255;
                    let b = (px & 0xFF) * (pf.blue_max as u32) / 255;
                    let v = (r << pf.red_shift) | (g << pf.green_shift) | (b << pf.blue_shift);
                    match bpp_bytes {
                        4 => {
                            let bytes = if pf.big_endian {
                                v.to_be_bytes()
                            } else {
                                v.to_le_bytes()
                            };
                            scratch.extend_from_slice(&bytes);
                        }
                        2 => {
                            let v16 = v as u16;
                            let bytes = if pf.big_endian {
                                v16.to_be_bytes()
                            } else {
                                v16.to_le_bytes()
                            };
                            scratch.extend_from_slice(&bytes);
                        }
                        _ => scratch.push(v as u8),
                    }
                }
            }
        }
        stream.write_all(&scratch)?;
    }
    Ok(())
}

/// Maps X11 KeySyms (RFB KeyEvent) to Linux evdev scancodes (`linux/input-event-codes.h`).
pub fn keysym_to_evdev(ks: u32) -> Option<u32> {
    if ks <= 0x7F {
        let code: u16 = match ks as u8 {
            b'1' | b'!' => 2,
            b'2' | b'@' => 3,
            b'3' | b'#' => 4,
            b'4' | b'$' => 5,
            b'5' | b'%' => 6,
            b'6' | b'^' => 7,
            b'7' | b'&' => 8,
            b'8' | b'*' => 9,
            b'9' | b'(' => 10,
            b'0' | b')' => 11,
            b'-' | b'_' => 12,
            b'=' | b'+' => 13,
            b'q' | b'Q' => 16,
            b'w' | b'W' => 17,
            b'e' | b'E' => 18,
            b'r' | b'R' => 19,
            b't' | b'T' => 20,
            b'y' | b'Y' => 21,
            b'u' | b'U' => 22,
            b'i' | b'I' => 23,
            b'o' | b'O' => 24,
            b'p' | b'P' => 25,
            b'[' | b'{' => 26,
            b']' | b'}' => 27,
            b'a' | b'A' => 30,
            b's' | b'S' => 31,
            b'd' | b'D' => 32,
            b'f' | b'F' => 33,
            b'g' | b'G' => 34,
            b'h' | b'H' => 35,
            b'j' | b'J' => 36,
            b'k' | b'K' => 37,
            b'l' | b'L' => 38,
            b';' | b':' => 39,
            b'\'' | b'"' => 40,
            b'`' | b'~' => 41,
            b'\\' | b'|' => 43,
            b'z' | b'Z' => 44,
            b'x' | b'X' => 45,
            b'c' | b'C' => 46,
            b'v' | b'V' => 47,
            b'b' | b'B' => 48,
            b'n' | b'N' => 49,
            b'm' | b'M' => 50,
            b',' | b'<' => 51,
            b'.' | b'>' => 52,
            b'/' | b'?' => 53,
            b' ' => 57,
            _ => return None,
        };
        return Some(code as u32);
    }

    let code: u16 = match ks {
        0xFF1B => 1,  // Escape
        0xFF08 => 14, // BackSpace
        0xFF09 => KEY_TAB,
        // Ukrainian letters: і, ї, є, ґ.
        0x06A6 | 0x06B6 => 31,
        0x06A7 | 0x06B7 => 27,
        0x06A4 | 0x06B4 => 40,
        0x06AD | 0x06BD => 43,
        0x06CA | 0x06EA => 16,
        0x06C3 | 0x06E3 => 17,
        0x06D5 | 0x06F5 => 18,
        0x06CB | 0x06EB => 19,
        0x06C5 | 0x06E5 => 20,
        0x06CE | 0x06EE => 21,
        0x06C7 | 0x06E7 => 22,
        0x06DB | 0x06FB => 23,
        0x06DD | 0x06FD => 24,
        0x06DA | 0x06FA => 25,
        0x06C8 | 0x06E8 => 26,
        0x06DF | 0x06FF => 27,
        0xFF0D | 0xFF8D => 28, // Return / KP_Enter
        0xFFE3 => KEY_LEFTCTRL,
        0x06C6 | 0x06E6 => 30,
        0x06D9 | 0x06F9 => 31,
        0x06D7 | 0x06F7 => 32,
        0x06C1 | 0x06E1 => 33,
        0x06D0 | 0x06F0 => 34,
        0x06D2 | 0x06F2 => 35,
        0x06CF | 0x06EF => 36,
        0x06CC | 0x06EC => 37,
        0x06C4 | 0x06E4 => 38,
        0x06D6 | 0x06F6 => 39,
        0x06DC | 0x06FC => 40,
        0xFFE1 => KEY_LEFTSHIFT,
        0x06D1 | 0x06F1 => 44,
        0x06DE | 0x06FE => 45,
        0x06D3 | 0x06F3 => 46,
        0x06CD | 0x06ED => 47,
        0x06C9 | 0x06E9 => 48,
        0x06D4 | 0x06F4 => 49,
        0x06D8 | 0x06F8 => 50,
        0x06C2 | 0x06E2 => 51,
        0x06C0 | 0x06E0 => 52,
        0xFFE2 => KEY_RIGHTSHIFT,
        0xFFE9 => KEY_LEFTALT,
        0xFFE5 => 58, // CapsLock
        0xFFBE..=0xFFC7 => (59 + (ks - 0xFFBE)) as u16, // F1..F10
        0xFFC8 => 87, // F11
        0xFFC9 => 88, // F12
        0xFFE4 => KEY_RIGHTCTRL,
        0xFF61 => 99, // Print / SysReq
        0xFFEA => KEY_RIGHTALT,
        0xFF50 => 102, // Home
        0xFF52 => KEY_UP,
        0xFF55 => 104, // Page_Up
        0xFF51 => KEY_LEFT,
        0xFF53 => KEY_RIGHT,
        0xFF57 => 107, // End
        0xFF54 => KEY_DOWN,
        0xFF56 => 109, // Page_Down
        0xFF63 => 110, // Insert
        0xFFFF => 111, // Delete
        0xFFEB => KEY_LEFTMETA,
        0xFFEC => KEY_RIGHTMETA,
        _ => return None,
    };
    Some(code as u32)
}

pub fn generate_challenge_16() -> [u8; 16] {
    let mut out = [0u8; 16];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        if f.read_exact(&mut out).is_ok() {
            return out;
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0xCAFE_BABE_1234_5678);
    out.copy_from_slice(&nanos.to_le_bytes());
    out
}

// ============================================================================
// Pure-Rust FIPS 46-3 DES + RFC 6143 VNC Challenge-Response Authentication
// ============================================================================

/// Encrypts a 16-byte RFB challenge using the RFC 6143 VNC password key
/// (up to 8 bytes, zero-padded, each byte bit-reversed per VNC spec, DES-ECB).
pub fn vnc_des_encrypt_challenge(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    let mut key = [0u8; 8];
    for (dst, &src) in key.iter_mut().zip(password.as_bytes().iter().take(8)) {
        *dst = src.reverse_bits();
    }
    let subkeys = des_key_schedule(u64::from_be_bytes(key));
    let mut c0 = [0u8; 8];
    let mut c1 = [0u8; 8];
    c0.copy_from_slice(&challenge[0..8]);
    c1.copy_from_slice(&challenge[8..16]);
    let b0 = des_encrypt_block(u64::from_be_bytes(c0), &subkeys);
    let b1 = des_encrypt_block(u64::from_be_bytes(c1), &subkeys);
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&b0.to_be_bytes());
    out[8..16].copy_from_slice(&b1.to_be_bytes());
    out
}

const DES_PC1: [u8; 56] = [
    57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3,
    60, 52, 44, 36, 63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37,
    29, 21, 13, 5, 28, 20, 12, 4,
];
const DES_PC2: [u8; 48] = [
    14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2, 41,
    52, 31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
];
const DES_SHIFTS: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const DES_IP: [u8; 64] = [
    58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6,
    64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3,
    61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
];
const DES_FP: [u8; 64] = [
    40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62, 30,
    37, 5, 45, 13, 53, 21, 61, 29, 36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27,
    34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25,
];
const DES_E: [u8; 48] = [
    32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17, 16, 17, 18,
    19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1,
];
const DES_P: [u8; 32] = [
    16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9, 19,
    13, 30, 6, 22, 11, 4, 25,
];
const DES_S: [[u8; 64]; 8] = [
    [
        14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6,
        12, 11, 9, 5, 3, 8, 4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4,
        9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13,
    ],
    [
        15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1,
        10, 6, 9, 11, 5, 0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13, 8, 10, 1, 3, 15,
        4, 2, 11, 6, 7, 12, 0, 5, 14, 9,
    ],
    [
        10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5,
        14, 12, 11, 15, 1, 13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6,
        9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12,
    ],
    [
        7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2,
        12, 1, 10, 14, 9, 10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 1,
        13, 8, 9, 4, 5, 11, 12, 7, 2, 14,
    ],
    [
        2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15,
        10, 3, 9, 8, 6, 4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14,
        2, 13, 6, 15, 0, 9, 10, 4, 5, 3,
    ],
    [
        12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13,
        14, 0, 11, 3, 8, 9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6, 4, 3, 2, 12, 9, 5,
        15, 10, 11, 14, 1, 7, 6, 0, 8, 13,
    ],
    [
        4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5,
        12, 2, 15, 8, 6, 1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4,
        10, 7, 9, 5, 0, 15, 14, 2, 3, 12,
    ],
    [
        13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6,
        11, 0, 14, 9, 2, 7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10,
        8, 13, 15, 12, 9, 0, 3, 5, 6, 11,
    ],
];

fn permute(input: u64, table: &[u8], in_bits: u32) -> u64 {
    let mut out = 0u64;
    for &pos in table {
        out = (out << 1) | ((input >> (in_bits - pos as u32)) & 1);
    }
    out
}

fn des_key_schedule(key64: u64) -> [u64; 16] {
    let k56 = permute(key64, &DES_PC1, 64);
    let mut c = ((k56 >> 28) & 0x0FFF_FFFF) as u32;
    let mut d = (k56 & 0x0FFF_FFFF) as u32;
    let mut subkeys = [0u64; 16];
    for (subkey, &shift) in subkeys.iter_mut().zip(DES_SHIFTS.iter()) {
        c = ((c << shift) | (c >> (28 - shift))) & 0x0FFF_FFFF;
        d = ((d << shift) | (d >> (28 - shift))) & 0x0FFF_FFFF;
        let cd = ((c as u64) << 28) | (d as u64);
        *subkey = permute(cd, &DES_PC2, 56);
    }
    subkeys
}

fn des_feistel(r: u32, k48: u64) -> u32 {
    let expanded = permute(r as u64, &DES_E, 32) ^ k48;
    let mut s_out = 0u32;
    for (box_idx, sbox) in DES_S.iter().enumerate() {
        let shift = 42 - box_idx * 6;
        let b6 = ((expanded >> shift) & 0x3F) as usize;
        let row = ((b6 & 0x20) >> 4) | (b6 & 0x01);
        let col = (b6 >> 1) & 0x0F;
        let val = sbox[row * 16 + col] as u32;
        s_out = (s_out << 4) | val;
    }
    permute(s_out as u64, &DES_P, 32) as u32
}

fn des_encrypt_block(block64: u64, subkeys: &[u64; 16]) -> u64 {
    let ip = permute(block64, &DES_IP, 64);
    let mut l = (ip >> 32) as u32;
    let mut r = ip as u32;
    for &k in subkeys {
        let next_r = l ^ des_feistel(r, k);
        l = r;
        r = next_r;
    }
    let pre = ((r as u64) << 32) | (l as u64);
    permute(pre, &DES_FP, 64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handshake_client(
        cli: &mut TcpStream,
        password: Option<&str>,
    ) -> (u16, u16, String) {
        let mut ver = [0u8; 12];
        cli.read_exact(&mut ver).unwrap();
        assert_eq!(&ver, b"RFB 003.008\n");
        cli.write_all(b"RFB 003.008\n").unwrap();

        let mut sec_hdr = [0u8; 2];
        cli.read_exact(&mut sec_hdr).unwrap();
        match password {
            Some(pw) => {
                assert_eq!(sec_hdr, [1, 2]);
                cli.write_all(&[2u8]).unwrap();
                let mut chal = [0u8; 16];
                cli.read_exact(&mut chal).unwrap();
                let resp = vnc_des_encrypt_challenge(pw, &chal);
                cli.write_all(&resp).unwrap();
            }
            None => {
                assert_eq!(sec_hdr, [1, 1]);
                cli.write_all(&[1u8]).unwrap();
            }
        }

        let mut sec_res = [0u8; 4];
        cli.read_exact(&mut sec_res).unwrap();
        assert_eq!(u32::from_be_bytes(sec_res), 0);

        cli.write_all(&[1u8]).unwrap(); // ClientInit (shared = 1)
        let mut si = [0u8; 24];
        cli.read_exact(&mut si).unwrap();
        let w = u16::from_be_bytes([si[0], si[1]]);
        let h = u16::from_be_bytes([si[2], si[3]]);
        let name_len = u32::from_be_bytes([si[20], si[21], si[22], si[23]]) as usize;
        let mut name = vec![0u8; name_len];
        cli.read_exact(&mut name).unwrap();
        (w, h, String::from_utf8(name).unwrap())
    }

    #[test]
    fn des_matches_nist_standard_vector_and_vnc_auth() {
        // FIPS 46-3 / NIST known answer test vector:
        // Key = 0x133457799BBCDFF1, Plain = 0x0123456789ABCDEF -> Cipher = 0x85E813540F0AB405
        let sk = des_key_schedule(0x1334_5779_9BBC_DFF1);
        let ct = des_encrypt_block(0x0123_4567_89AB_CDEF, &sk);
        assert_eq!(ct, 0x85E8_1354_0F0A_B405);

        let ch = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let r1 = vnc_des_encrypt_challenge("favor2026", &ch);
        let r2 = vnc_des_encrypt_challenge("favor2026", &ch);
        let r3 = vnc_des_encrypt_challenge("wrongpw!", &ch);
        assert_eq!(r1, r2);
        assert_ne!(r1, r3);
    }

    #[test]
    fn rfb_3_8_handshake_password_framebuffer_raw_and_input_over_tcp() {
        let (host, addr) =
            RemoteDesktopHost::start_ephemeral(8, 8, "testpw".to_string(), false, None).unwrap();

        let mut cli = TcpStream::connect(addr).unwrap();
        cli.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (w, h, name) = handshake_client(&mut cli, Some("testpw"));
        assert_eq!((w, h), (8, 8));
        assert_eq!(name, "FavorOS Desktop");
        assert!(host.has_clients());

        host.publish_frame(8, 8, &vec![0xFF11_44AA; 64]);

        // Request full 8x8 framebuffer update (non-incremental).
        cli.write_all(&[3, 0, 0, 0, 0, 0, 0, 8, 0, 8]).unwrap();
        let mut fbu = [0u8; 4 + 12 + 64 * 4];
        cli.read_exact(&mut fbu).unwrap();
        assert_eq!(fbu[0], 0); // FramebufferUpdate
        assert_eq!(u16::from_be_bytes([fbu[2], fbu[3]]), 1);
        assert_eq!(i32::from_be_bytes([fbu[12], fbu[13], fbu[14], fbu[15]]), 0); // Raw encoding
        let first_px = u32::from_le_bytes([fbu[16], fbu[17], fbu[18], fbu[19]]);
        assert_eq!(first_px, 0xFF11_44AA);

        // Inject PointerEvent (left button down + wheel down) and KeyEvent ('a' down).
        cli.write_all(&[5, 0x11, 0, 4, 0, 5]).unwrap();
        cli.write_all(&[4, 1, 0, 0, 0, 0, 0, b'a']).unwrap();

        let deadline = Instant::now() + Duration::from_secs(1);
        let mut collected = Vec::new();
        while Instant::now() < deadline && collected.len() < 4 {
            collected.extend(host.drain_input_events());
            if collected.len() >= 4 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        assert!(collected.contains(&RemoteInputEvent::PointerMotion { x: 4.0, y: 5.0 }));
        assert!(collected.contains(&RemoteInputEvent::PointerButton {
            button: BTN_LEFT,
            pressed: true,
        }));
        assert!(collected.contains(&RemoteInputEvent::PointerScroll { delta_y: 24.0 }));
        assert!(collected.contains(&RemoteInputEvent::Key {
            code: 30,
            pressed: true,
        }));

        drop(cli);
        drop(host);
    }

    /// A new picture that looks as the last one is looked at once, then the next one is waited for.
    #[test]
    fn a_picture_without_a_change_is_not_compared_again() {
        let (host, addr) =
            RemoteDesktopHost::start_ephemeral(8, 8, String::new(), false, None).unwrap();
        let mut cli = TcpStream::connect(addr).unwrap();
        cli.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        handshake_client(&mut cli, None);
        host.publish_frame(8, 8, &[7; 64]);
        cli.write_all(&[3, 0, 0, 0, 0, 0, 0, 8, 0, 8]).unwrap();
        cli.read_exact(&mut [0u8; 4 + 12 + 64 * 4]).unwrap();

        host.publish_frame(8, 8, &[7; 64]);
        assert!(!host.picture_asked());
        for _ in 0..2 {
            cli.write_all(&[3, 1, 0, 0, 0, 0, 0, 8, 0, 8]).unwrap();
            let mut empty = [9u8; 4];
            cli.read_exact(&mut empty).unwrap();
            assert_eq!(empty, [0; 4]);
        }
        assert!(host.picture_asked(), "the second request waits for a newer picture");
    }

    #[test]
    fn rfb_3_8_no_password_and_wrong_password_handling() {
        // 1. Security type None (empty password).
        let (host_open, addr_open) =
            RemoteDesktopHost::start_ephemeral(16, 12, String::new(), false, None).unwrap();
        let mut cli = TcpStream::connect(addr_open).unwrap();
        cli.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (w, h, _) = handshake_client(&mut cli, None);
        assert_eq!((w, h), (16, 12));
        drop(cli);
        drop(host_open);

        // 2. Wrong password must be rejected with SecurityResult = 1 and reason string.
        let (host_pw, addr_pw) =
            RemoteDesktopHost::start_ephemeral(16, 12, "secret12".to_string(), false, None)
                .unwrap();
        let mut cli = TcpStream::connect(addr_pw).unwrap();
        cli.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut ver = [0u8; 12];
        cli.read_exact(&mut ver).unwrap();
        cli.write_all(b"RFB 003.008\n").unwrap();
        let mut sec_hdr = [0u8; 2];
        cli.read_exact(&mut sec_hdr).unwrap();
        assert_eq!(sec_hdr, [1, 2]);
        cli.write_all(&[2u8]).unwrap();
        let mut chal = [0u8; 16];
        cli.read_exact(&mut chal).unwrap();
        let bad_resp = vnc_des_encrypt_challenge("wrongpw!", &chal);
        cli.write_all(&bad_resp).unwrap();

        let mut sec_res = [0u8; 4];
        cli.read_exact(&mut sec_res).unwrap();
        assert_eq!(u32::from_be_bytes(sec_res), 1);
        let mut msg_len_buf = [0u8; 4];
        cli.read_exact(&mut msg_len_buf).unwrap();
        let msg_len = u32::from_be_bytes(msg_len_buf) as usize;
        let mut msg = vec![0u8; msg_len];
        cli.read_exact(&mut msg).unwrap();
        assert_eq!(&msg, b"Authentication failed");
        drop(cli);
        drop(host_pw);
    }

    #[test]
    fn rfb_3_8_view_only_ignores_input_and_rgba_preserves_channels() {
        let (host, addr) =
            RemoteDesktopHost::start_ephemeral(4, 2, String::new(), true, None).unwrap();
        let mut cli = TcpStream::connect(addr).unwrap();
        cli.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let (w, h, _) = handshake_client(&mut cli, None);
        assert_eq!((w, h), (4, 2));

        // Red=[255,0,0,255], Green=[0,255,0,255], Blue=[0,0,255,255], White=[255,255,255,255]
        let rgba: Vec<u8> = [
            [255u8, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 255, 255],
            [16, 32, 48, 255],
            [16, 32, 48, 255],
            [16, 32, 48, 255],
            [16, 32, 48, 255],
        ]
        .into_iter()
        .flatten()
        .collect();
        host.publish_frame_rgba(4, 2, &rgba);

        cli.write_all(&[3, 0, 0, 0, 0, 0, 0, 4, 0, 2]).unwrap();
        let mut fbu = [0u8; 4 + 12 + 8 * 4];
        cli.read_exact(&mut fbu).unwrap();
        let px0 = u32::from_le_bytes([fbu[16], fbu[17], fbu[18], fbu[19]]);
        let px1 = u32::from_le_bytes([fbu[20], fbu[21], fbu[22], fbu[23]]);
        let px2 = u32::from_le_bytes([fbu[24], fbu[25], fbu[26], fbu[27]]);
        assert_eq!(px0, 0xFFFF_0000); // Red in XRGB8888
        assert_eq!(px1, 0xFF00_FF00); // Green in XRGB8888
        assert_eq!(px2, 0xFF00_00FF); // Blue in XRGB8888

        // Attempt pointer + key input in view-only mode; both must be dropped.
        cli.write_all(&[5, 1, 0, 2, 0, 1]).unwrap();
        cli.write_all(&[4, 1, 0, 0, 0, 0, 0, b'x']).unwrap();
        thread::sleep(Duration::from_millis(40));
        assert!(host.drain_input_events().is_empty());
        drop(cli);
        drop(host);
    }

    #[test]
    fn config_load_and_live_reload_reconciles_listeners() {
        let dir = std::env::temp_dir().join(format!("favor-remote-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("favor-remote.toml");
        let status_path = dir.join("favor-vnc.status");

        // A free port: the test must not depend on the default VNC port.
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = probe.local_addr().unwrap().port().max(1024);
        drop(probe);

        fs::write(
            &cfg_path,
            format!("vnc_enabled = false\nvnc_port = {port}\nrdp_enabled = false\n"),
        )
        .unwrap();

        let mut host = RemoteDesktopHost::start_with_options(
            640,
            480,
            cfg_path.clone(),
            Some(status_path.clone()),
            0,
            None,
        );
        assert!(!host.is_listening());

        // Enable VNC and reload live.
        fs::write(
            &cfg_path,
            format!(
                "vnc_enabled = true\nvnc_port = {port}\nvnc_password = \"abc\"\nvnc_view_only = true\nrdp_enabled = false\n"
            ),
        )
        .unwrap();
        assert!(host.reload_config_now());
        assert!(host.is_listening());
        // The public port belongs to `favor-remoted`; the host opens only the loopback bridge.
        assert_eq!(host.public_addr(), None);
        let bridge = host.bridge_addr().unwrap();
        assert!(bridge.ip().is_loopback());
        assert!(TcpStream::connect(bridge).is_ok());
        let status = fs::read_to_string(&status_path).unwrap();
        assert!(status.contains("vnc_listening = false"));
        assert!(status.contains("rdp_bridge_listening = true"));

        // Disable VNC and reload live.
        fs::write(
            &cfg_path,
            format!("vnc_enabled = false\nvnc_port = {port}\nrdp_enabled = false\n"),
        )
        .unwrap();
        assert!(host.reload_config_now());
        assert!(!host.is_listening());
        assert!(TcpStream::connect(bridge).is_err(), "the port is closed");
        let status2 = fs::read_to_string(&status_path).unwrap();
        assert!(status2.contains("rdp_bridge_listening = false"));

        drop(host);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keysym_to_evdev_maps_ascii_modifiers_navigation_and_cyrillic() {
        assert_eq!(keysym_to_evdev(u32::from(b'a')), Some(30));
        assert_eq!(keysym_to_evdev(u32::from(b'1')), Some(2));
        assert_eq!(keysym_to_evdev(0xFF0D), Some(28)); // Return
        assert_eq!(keysym_to_evdev(0xFF1B), Some(1)); // Escape
        assert_eq!(keysym_to_evdev(0xFF08), Some(14)); // BackSpace
        assert_eq!(keysym_to_evdev(0xFFEB), Some(125)); // Super_L
        assert_eq!(keysym_to_evdev(0xFFE1), Some(42)); // Shift_L
        assert_eq!(keysym_to_evdev(0xFF52), Some(103)); // Up
        assert_eq!(keysym_to_evdev(0xFFBE), Some(59)); // F1
        assert_eq!(keysym_to_evdev(0x06C6), Some(30)); // Cyrillic 'ф'
    }
}
