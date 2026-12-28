//! Favor Game Bar (`favor-gamebar`): the gaming overlay opened with Win+G or a controller's
//! Xbox/Guide button.
//!
//! One instance runs per desktop session (started hidden by favor-init). The command line
//! client (`--toggle`, `--show`, `--hide`, `--status`, `--screenshot`, `--save-replay`) talks to
//! it over `$XDG_RUNTIME_DIR/favor-gamebar.sock`; games reach it through Wine for Xbox dialogs.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use favor_config::{favor_root, tr, Settings};
use favor_gamebar::accounts::{
    self, AccountCard, AccountCmd, AccountEvent, AchievementEntry, CardState, Enabled, FriendEntry, IncomingInvite,
    InviteQueue, InviteSession, PresenceState, ProviderKind,
};
use favor_gamebar::audio::{self, AudioCmd, AudioSnapshot};
use favor_gamebar::capture::{self, ReplayController};
use favor_gamebar::gamepad::{self, GamepadAction};
use favor_gamebar::ipc::{default_socket_path, send_request, spawn_ipc_server, GameBarRequest, GameBarResponse, IncomingIpcCommand};
use favor_gamebar::notify;
use favor_config::touch::{key_label, Kind, Preset};
use favor_gamebar::touch::{self, Editor, Keeper, Slot};
use favor_gamebar::telemetry::{TelemetrySampler, TelemetrySnapshot};
use favor_gamebar::wl::{self, CapturePurpose, Corner, Host};
use slint::{Model, ComponentHandle, ModelRc, SharedString, VecModel};
use wayland_client::{globals::registry_queue_init, Connection};

slint::include_modules!();

/// Seconds of load history on the Overview.
const HISTORY: usize = 60;
/// Tabs of the bar.
const TAB_COUNT: i32 = 5;
const TAB_XBOX: i32 = 3;
/// Keys as fingers: one more tab, over Android programs only.
const TAB_TOUCH: i32 = 5;
/// How long the close animation runs before the surface goes away.
const CLOSE_DELAY: Duration = Duration::from_millis(200);
/// Pause between hiding the bar and taking a screenshot (lets the compositor draw a frame
/// without the bar).
const SCREENSHOT_DELAY: Duration = Duration::from_millis(250);

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let sock = default_socket_path();

    // Command line client.
    let mut open_at_start = false;
    if let Some(flag) = args.get(1).map(String::as_str) {
        let req = match flag {
            "--toggle" => GameBarRequest::Toggle,
            "--show" => GameBarRequest::Show,
            "--hide" => GameBarRequest::Hide,
            "--status" => GameBarRequest::Status,
            "--screenshot" => GameBarRequest::TakeScreenshot,
            "--save-replay" => GameBarRequest::SaveReplay,
            "--daemon" => GameBarRequest::Status,
            other => {
                eprintln!("favor-gamebar: unknown option {other}");
                eprintln!("usage: favor-gamebar [--toggle|--show|--hide|--status|--screenshot|--save-replay]");
                std::process::exit(2);
            }
        };
        if flag != "--daemon" {
            match send_request(&sock, &req) {
                Ok(resp) => {
                    println!("{}", serde_json::to_string(&resp).unwrap_or_default());
                    let failed = matches!(resp, GameBarResponse::Error { .. });
                    std::process::exit(i32::from(failed));
                }
                // Not running (e.g. restarted after a crash): become the bar and open it.
                Err(_) if matches!(req, GameBarRequest::Toggle | GameBarRequest::Show) => open_at_start = true,
                Err(e) => {
                    eprintln!("favor-gamebar: {e}");
                    std::process::exit(1);
                }
            }
        }
    }

    // SAFETY: getuid has no preconditions.
    if unsafe { libc::getuid() } == 0 {
        eprintln!("favor-gamebar: refusing to run the bar as root (it belongs to the desktop user)");
        std::process::exit(1);
    }
    let Some(_lock) = single_instance_lock(&sock) else {
        // Another bar is starting or running: hand the request over to it.
        if open_at_start {
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(150));
                if send_request(&sock, &GameBarRequest::Show).is_ok() {
                    return;
                }
            }
        }
        return;
    };

    if let Err(e) = run(sock, open_at_start) {
        eprintln!("favor-gamebar: {e}");
        std::process::exit(1);
    }
}

/// `flock` on `<socket>.lock`: held for the life of the process.
fn single_instance_lock(sock: &Path) -> Option<std::fs::File> {
    let path = sock.with_extension("lock");
    let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path).ok()?;
    // SAFETY: flock on a descriptor we own.
    let ok = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    ok.then_some(file)
}

/// An eventfd the worker threads poke to wake the UI loop.
fn make_waker() -> Result<(Arc<OwnedFd>, Arc<dyn Fn() + Send + Sync>), String> {
    // SAFETY: eventfd returns a new descriptor or -1.
    let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: fd is a fresh descriptor we own.
    let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
    let w = fd.clone();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let one: u64 = 1;
        // SAFETY: writes 8 bytes from a valid u64 into our eventfd.
        unsafe {
            libc::write(w.as_raw_fd(), (&one as *const u64).cast(), 8);
        }
    });
    Ok((fd, wake))
}

fn drain_eventfd(fd: &OwnedFd) {
    let mut v: u64 = 0;
    // SAFETY: reads 8 bytes into a valid u64 from our non-blocking eventfd.
    unsafe {
        libc::read(fd.as_raw_fd(), (&mut v as *mut u64).cast(), 8);
    }
}

/// What a UI callback asks the main loop to do.
enum Action {
    Close,
    Tab(i32),
    HudPin(bool),
    Screenshot,
    ReplayEnabled(bool),
    ReplayLength(i32),
    SaveReplay,
    OpenPath(PathBuf),
    OpenFolder,
    Master(f32),
    Mic(bool),
    Stream(u32, f32),
    XboxSignIn,
    RefreshFriends,
    RefreshAchievements,
    AcceptInvite(String),
    DeclineInvite(String),
    Account(String),
    Touch(TouchAct),
    ModalButton(u32),
    ModalCancel,
    ModalSubmit,
    ModalToggle(String),
}

enum TouchAct {
    Enabled(bool),
    Hints(bool),
    Preset(i32),
    Speed(f32),
    Edit(bool),
    Add(i32),
    Pick(i32),
    Drag(i32, f32, f32),
    Drop,
    Ask(i32),
    RemoveKey(i32),
    Delete,
    Size(f32),
    SpeedOne(f32),
    Ms(f32),
    Way(f32, f32),
    Pad(i32),
    Clear,
}

/// A dialog a game is waiting on.
enum ModalReq {
    Message { reply: SyncSender<GameBarResponse>, title: String, body: String, buttons: Vec<String>, default: u32, cancel: Option<u32> },
    Text { reply: SyncSender<GameBarResponse>, title: String, body: String, default_text: String, max_len: u32 },
    Picker { reply: SyncSender<GameBarResponse>, prompt: String, candidates: Vec<String>, selected: Vec<String>, min: u32, max: u32 },
    Invite { reply: SyncSender<GameBarResponse>, session: InviteSession, selected: Vec<String>, sending: Option<u64> },
}

impl ModalReq {
    fn reply(&self) -> &SyncSender<GameBarResponse> {
        match self {
            Self::Message { reply, .. } | Self::Text { reply, .. } | Self::Picker { reply, .. } | Self::Invite { reply, .. } => reply,
        }
    }
}

struct Bar {
    ui: FavorGameBarWindow,
    hud: HudWindow,
    actions: Rc<RefCell<Vec<Action>>>,
    settings: Settings,
    watch: favor_config::Watcher,
    open: bool,
    hide_at: Option<Instant>,
    sampler: TelemetrySampler,
    last_sample: Option<Instant>,
    replay: ReplayController,
    capture_dir: PathBuf,
    screenshot_at: Option<Instant>,
    reopen_after_screenshot: bool,
    png_tx: Sender<Result<PathBuf, String>>,
    png_rx: Receiver<Result<PathBuf, String>>,
    banner_until: Option<Instant>,
    modals: VecDeque<ModalReq>,
    next_invite_id: u64,
    invites: InviteQueue,
    accepted: Vec<IncomingInvite>,
    friends: Vec<FriendEntry>,
    cards: Vec<AccountCard>,
    accounts: Sender<AccountCmd>,
    account_rx: Receiver<AccountEvent>,
    audio: Sender<AudioCmd>,
    audio_rx: Receiver<AudioSnapshot>,
    pad_grab: Arc<AtomicBool>,
    pad_enabled: Arc<AtomicBool>,
    pad_rx: Receiver<GamepadAction>,
    pad_choosing: Arc<AtomicBool>,
    touch: Editor,
    touch_items: Rc<VecModel<TouchItem>>,
    keeper: Keeper,
    last_audio_refresh: Option<Instant>,
    achievements_title: Option<String>,
    cpu_hist: VecDeque<f32>,
    gpu_hist: VecDeque<f32>,
    friends_at: Option<Instant>,
}

fn run(sock: PathBuf, open_at_start: bool) -> Result<(), String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("Wayland: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Host>(&conn).map_err(|e| format!("Wayland: {e}"))?;
    let qh = queue.handle();
    let (overlay_window, hud_window) = wl::install_platform()?;
    let ui = FavorGameBarWindow::new().map_err(|e| e.to_string())?;
    let hud = HudWindow::new().map_err(|e| e.to_string())?;
    let mut host = Host::new(&globals, &qh, overlay_window, hud_window)?;

    let root = favor_root();
    let settings = load_settings();
    favor_ui::init_app("favor-gamebar", &settings.locale.language);
    favor_config::i18n::set_lang(&settings.locale.language);

    let (wake_fd, wake) = make_waker()?;
    let (ipc_tx, ipc_rx) = mpsc::channel::<IncomingIpcCommand>();
    spawn_ipc_server(sock, ipc_tx, wake.clone())?;

    let (acc_tx, account_rx) = mpsc::channel();
    let accounts = accounts::spawn_worker(enabled_of(&settings), acc_tx, wake.clone());
    let (aud_tx, audio_rx) = mpsc::channel();
    let audio = audio::spawn(aud_tx, wake.clone());

    let (pad_tx, pad_rx) = mpsc::channel();
    let pad_grab = Arc::new(AtomicBool::new(false));
    let pad_enabled = Arc::new(AtomicBool::new(settings.gaming.gamebar_enabled && settings.gaming.gamepad_guide_opens));
    let pad_choosing = Arc::new(AtomicBool::new(false));
    gamepad::spawn_gamepad_listener(pad_tx, pad_grab.clone(), pad_enabled.clone(), pad_choosing.clone(), wake.clone());

    let (png_tx, png_rx) = mpsc::channel();
    let actions = Rc::new(RefCell::new(Vec::new()));
    wire(&ui, &actions);
    ui.set_screencopy_available(host.screencopy_available());

    let touch_items = Rc::new(VecModel::default());
    ui.set_touch_items(touch_items.clone().into());

    let mut bar = Bar {
        replay: ReplayController::new(settings.gaming.replay_seconds, settings.gaming.replay_fps),
        capture_dir: capture::resolve_capture_dir(&settings.gaming),
        ui,
        hud,
        actions,
        watch: favor_config::Watcher::new(&root),
        settings,
        open: false,
        hide_at: None,
        sampler: TelemetrySampler::new(),
        last_sample: None,
        screenshot_at: None,
        reopen_after_screenshot: false,
        png_tx,
        png_rx,
        banner_until: None,
        modals: VecDeque::new(),
        next_invite_id: 1,
        invites: InviteQueue::default(),
        accepted: Vec::new(),
        friends: Vec::new(),
        cards: Vec::new(),
        accounts,
        account_rx,
        audio,
        audio_rx,
        pad_grab,
        pad_enabled,
        pad_rx,
        pad_choosing,
        touch: Editor::default(),
        touch_items,
        keeper: Keeper::new(wake.clone()),
        last_audio_refresh: None,
        achievements_title: None,
        cpu_hist: VecDeque::with_capacity(HISTORY),
        gpu_hist: VecDeque::with_capacity(HISTORY),
        friends_at: None,
    };
    bar.apply_settings();
    bar.replay.set_enabled(bar.settings.gaming.replay_enabled && host.screencopy_available());
    if open_at_start {
        bar.set_open(true);
    }

    let wl_fd = conn.backend().poll_fd().as_raw_fd();
    loop {
        queue.dispatch_pending(&mut host).map_err(|e| e.to_string())?;
        drain_eventfd(&wake_fd);
        bar.tick(&mut host, &qh, &ipc_rx);
        slint::platform::update_timers_and_animations();
        host.draw(&qh);
        conn.flush().map_err(|e| e.to_string())?;

        let mut timeout = slint::platform::duration_until_next_timer_update().unwrap_or(Duration::from_secs(1));
        if host.has_active_animations() || bar.hide_at.is_some() || bar.screenshot_at.is_some() {
            timeout = timeout.min(Duration::from_millis(16));
        }
        if let Some(due) = bar.replay.next_frame_due() {
            timeout = timeout.min(due.saturating_duration_since(Instant::now()));
        }
        if bar.open || host.hud.is_mapped() {
            timeout = timeout.min(Duration::from_millis(1000));
        } else {
            timeout = timeout.min(Duration::from_secs(5));
        }
        let mut fds = [
            libc::pollfd { fd: wl_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        let Some(guard) = queue.prepare_read() else { continue };
        // SAFETY: poll(2) on two valid descriptors.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout.as_millis().min(5000) as i32) };
        if n > 0 && fds[0].revents & libc::POLLIN != 0 {
            guard.read().map_err(|e| format!("Wayland: {e}"))?;
        } else {
            drop(guard);
        }
        if fds[0].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            return Err("Wayland connection closed".into());
        }
    }
}

fn enabled_of(s: &Settings) -> Enabled {
    Enabled { xbox: s.gaming.xbox_enabled, discord: s.gaming.discord_enabled, steam: s.gaming.steam_enabled }
}

fn corner_of(s: &Settings) -> Corner {
    match s.gaming.hud_corner {
        favor_config::HudCorner::TopLeft => Corner::TopLeft,
        favor_config::HudCorner::TopRight => Corner::TopRight,
        favor_config::HudCorner::BottomLeft => Corner::BottomLeft,
        favor_config::HudCorner::BottomRight => Corner::BottomRight,
    }
}

fn hud_preset(s: &Settings) -> i32 {
    match s.gaming.hud_preset {
        favor_config::HudPreset::Strip => 0,
        favor_config::HudPreset::Compact => 1,
        favor_config::HudPreset::Detailed => 2,
    }
}

fn hud_size(preset: i32) -> (u32, u32) {
    match preset {
        0 => (400, 36),
        2 => (230, 150),
        _ => (200, 108),
    }
}

fn replay_length_idx(seconds: u32) -> i32 {
    match seconds {
        0..=20 => 0,
        21..=45 => 1,
        _ => 2,
    }
}

/// Connects every UI callback to the action queue.
fn wire(ui: &FavorGameBarWindow, actions: &Rc<RefCell<Vec<Action>>>) {
    macro_rules! on {
        ($cb:ident, |$($a:ident: $t:ty),*| $act:expr) => {{
            let q = actions.clone();
            ui.$cb(move |$($a: $t),*| q.borrow_mut().push($act));
        }};
    }
    on!(on_close_requested, | | Action::Close);
    on!(on_tab_changed, |t: i32| Action::Tab(t));
    on!(on_toggle_hud_pin, |v: bool| Action::HudPin(v));
    on!(on_take_screenshot, | | Action::Screenshot);
    on!(on_toggle_replay, |v: bool| Action::ReplayEnabled(v));
    on!(on_replay_length_changed, |i: i32| Action::ReplayLength(i));
    on!(on_save_replay, | | Action::SaveReplay);
    on!(on_open_capture, |p: SharedString| Action::OpenPath(PathBuf::from(p.as_str())));
    on!(on_open_capture_folder, | | Action::OpenFolder);
    on!(on_master_volume_changed, |v: f32| Action::Master(v));
    on!(on_toggle_mic_mute, |m: bool| Action::Mic(m));
    on!(on_stream_volume_changed, |id: i32, v: f32| Action::Stream(id as u32, v));
    on!(on_xbox_sign_in, | | Action::XboxSignIn);
    on!(on_refresh_friends, | | Action::RefreshFriends);
    on!(on_refresh_achievements, | | Action::RefreshAchievements);
    on!(on_accept_invite, |id: SharedString| Action::AcceptInvite(id.to_string()));
    on!(on_decline_invite, |id: SharedString| Action::DeclineInvite(id.to_string()));
    on!(on_account_action, |p: SharedString| Action::Account(p.to_string()));
    macro_rules! touch {
        ($($cb:ident($($a:ident: $t:ty),*) => $act:expr;)*) => { $(on!($cb, |$($a: $t),*| Action::Touch($act));)* };
    }
    touch! {
        on_touch_toggled(v: bool) => TouchAct::Enabled(v);
        on_touch_hints_toggled(v: bool) => TouchAct::Hints(v);
        on_touch_preset(i: i32) => TouchAct::Preset(i);
        on_touch_speed_changed(v: f32) => TouchAct::Speed(v);
        on_touch_edit(v: bool) => TouchAct::Edit(v);
        on_touch_add(k: i32) => TouchAct::Add(k);
        on_touch_pick(i: i32) => TouchAct::Pick(i);
        on_touch_drag(i: i32, x: f32, y: f32) => TouchAct::Drag(i, x, y);
        on_touch_drop() => TouchAct::Drop;
        on_touch_ask(w: i32) => TouchAct::Ask(w);
        on_touch_key_removed(i: i32) => TouchAct::RemoveKey(i);
        on_touch_delete() => TouchAct::Delete;
        on_touch_size(v: f32) => TouchAct::Size(v);
        on_touch_speed_one(v: f32) => TouchAct::SpeedOne(v);
        on_touch_ms(v: f32) => TouchAct::Ms(v);
        on_touch_way(x: f32, y: f32) => TouchAct::Way(x, y);
        on_touch_pad(i: i32) => TouchAct::Pad(i);
        on_touch_clear() => TouchAct::Clear;
    }
    on!(on_modal_button, |i: i32| Action::ModalButton(i.max(0) as u32));
    on!(on_modal_cancel, | | Action::ModalCancel);
    on!(on_modal_submit, | | Action::ModalSubmit);
    on!(on_modal_toggle_player, |id: SharedString| Action::ModalToggle(id.to_string()));
}

fn ok_status(bar: &Bar, message: Option<String>) -> GameBarResponse {
    GameBarResponse::Ok {
        visible: bar.open,
        hud_pinned: bar.settings.gaming.hud_pinned,
        replay_active: bar.replay.is_active(),
        message,
    }
}

fn percent(v: Option<u32>) -> String {
    v.map(|p| format!("{p}%")).unwrap_or_else(|| "—".into())
}

fn gib(mb: u64) -> String {
    format!("{:.1}", mb as f64 / 1024.0)
}

/// Local "HH:MM" and a short date ("15.12").
fn clock_text() -> (String, String) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as libc::time_t;
    // SAFETY: localtime_r writes only into the provided struct.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&secs, &mut tm);
        tm
    };
    let days = [
        tr!("вс", "Sun", "нд"),
        tr!("пн", "Mon", "пн"),
        tr!("вт", "Tue", "вт"),
        tr!("ср", "Wed", "ср"),
        tr!("чт", "Thu", "чт"),
        tr!("пт", "Fri", "пт"),
        tr!("сб", "Sat", "сб"),
    ];
    let day = days.get(tm.tm_wday as usize).cloned().unwrap_or_default();
    (format!("{:02}:{:02}", tm.tm_hour, tm.tm_min), format!("{day}, {:02}.{:02}", tm.tm_mday, tm.tm_mon + 1))
}

fn push_hist(h: &mut VecDeque<f32>, v: f32) {
    if h.len() == HISTORY {
        h.pop_front();
    }
    h.push_back(v.clamp(0.0, 1.0));
}

/// Opens a file or folder with the desktop's default program.
fn open_path(path: &Path) {
    let _ = std::process::Command::new("xdg-open")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

impl Bar {
    fn enabled(&self) -> bool {
        self.settings.gaming.gamebar_enabled
    }

    /// Applies the current settings to the UI, HUD and workers.
    fn apply_settings(&mut self) {
        let s = &self.settings;
        favor_ui::apply_language(&s.locale.language);
        favor_config::i18n::set_lang(&s.locale.language);
        for theme in [self.ui.global::<Theme>(), self.hud.global::<Theme>()] {
            theme.set_dark(true);
            theme.set_accent(favor_ui::accent_color(s.appearance.accent));
            theme.set_animations(s.effective_gamebar_animations());
            favor_ui::apply_accessibility!(theme, s);
        }
        self.ui.set_animations_enabled(s.effective_gamebar_animations());
        self.ui.set_blur_enabled(s.effective_gamebar_blur());
        self.ui.set_hud_pinned(s.gaming.hud_pinned);
        self.ui.set_replay_length_idx(replay_length_idx(s.gaming.replay_seconds));
        self.replay.configure(s.gaming.replay_seconds, s.gaming.replay_fps);
        self.ui.set_replay_seconds(self.replay.window_seconds() as i32);
        self.ui.set_replay_enabled(s.gaming.replay_enabled);
        self.hud.set_preset(hud_preset(s));
        self.capture_dir = capture::resolve_capture_dir(&s.gaming);
        self.pad_enabled.store(s.gaming.gamebar_enabled && s.gaming.gamepad_guide_opens, Ordering::Relaxed);
        let _ = self.accounts.send(AccountCmd::SetEnabled(enabled_of(s)));
    }

    /// Saves a changed Gaming setting (the bar's own toggles mirror Settings → Gaming).
    fn save_gaming(&mut self, f: impl FnOnce(&mut favor_config::Gaming)) {
        let root = favor_root();
        let mut want = self.settings.gaming.clone();
        f(&mut want);
        let mut shared = Settings::load(&root);
        let base = shared.gaming.clone();
        shared.gaming.hud_pinned = want.hud_pinned;
        shared.gaming.replay_enabled = want.replay_enabled;
        shared.gaming.replay_seconds = want.replay_seconds;
        let ov_path = favor_gamebar::prefs::default_path();
        if shared.save(&root).is_ok() {
            if let Some(p) = &ov_path {
                let _ = favor_gamebar::prefs::store(p, &Default::default());
            }
            // Our own write must not count as an outside change.
            self.watch.changed();
        } else if let Some(p) = &ov_path {
            // Settings belong to root: remember the switch for this user.
            let _ = favor_gamebar::prefs::store(p, &favor_gamebar::prefs::Overrides::between(&base, &want));
        }
        self.settings.gaming = want;
    }

    fn set_open(&mut self, open: bool) {
        if open && !self.enabled() {
            return;
        }
        if open == self.open {
            return;
        }
        self.open = open;
        self.ui.set_overlay_open(open);
        self.pad_grab.store(open, Ordering::Relaxed);
        if open {
            self.hide_at = None;
            self.look_for_android();
            self.refresh_tiles();
            self.refresh_tab(self.ui.get_active_tab());
            // The Overview shows friends too: reload them when the list is a minute old.
            let stale = self.friends_at.map_or(true, |t| t.elapsed() >= Duration::from_secs(60));
            if stale && self.ui.get_active_tab() != TAB_XBOX {
                self.request_friends();
            } else {
                let _ = self.accounts.send(AccountCmd::Refresh { friends: false });
            }
        } else {
            self.touch.waits_for = None;
            self.hide_at = Some(Instant::now() + if self.settings.effective_gamebar_animations() { CLOSE_DELAY } else { Duration::ZERO });
        }
    }

    fn banner(&mut self, text: String) {
        self.ui.set_banner(text.into());
        self.banner_until = Some(Instant::now() + Duration::from_secs(5));
    }

    /// Loads what the visible tab shows.
    fn refresh_tab(&mut self, tab: i32) {
        match tab {
            1 => self.refresh_captures(),
            2 => {
                let _ = self.audio.send(AudioCmd::Refresh);
                self.last_audio_refresh = Some(Instant::now());
            }
            TAB_XBOX => {
                if self.ui.get_xbox_section() == 0 {
                    self.request_friends();
                } else {
                    self.request_achievements();
                }
            }
            _ => {}
        }
    }

    fn request_friends(&mut self) {
        self.ui.set_friends_loading(true);
        let _ = self.accounts.send(AccountCmd::Refresh { friends: true });
    }

    fn request_achievements(&mut self) {
        self.ui.set_achievements_loading(true);
        let title_id = self.achievements_title.clone();
        let _ = self.accounts.send(AccountCmd::Achievements { title_id });
    }

    fn refresh_captures(&mut self) {
        let items: Vec<CaptureItem> = capture::recent_captures(&self.capture_dir, 30)
            .into_iter()
            .map(|p| CaptureItem {
                name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default().into(),
                video: p.extension().is_some_and(|e| e == "mp4"),
                path: p.to_string_lossy().into_owned().into(),
            })
            .collect();
        self.ui.set_captures(ModelRc::new(VecModel::from(items)));
    }

    fn refresh_tiles(&mut self) {
        let s: TelemetrySnapshot = self.sampler.sample();
        self.last_sample = Some(Instant::now());
        push_hist(&mut self.cpu_hist, s.cpu_percent as f32 / 100.0);
        if let Some(g) = s.gpu_percent {
            push_hist(&mut self.gpu_hist, g as f32 / 100.0);
        }
        let level = |used: u64, total: u64| if total > 0 { used as f32 / total as f32 } else { -1.0 };
        let pct = |l: f32| if l < 0.0 { "—".to_string() } else { format!("{:.0}%", l * 100.0) };
        let ram_l = level(s.ram_used_mb, s.ram_total_mb);
        let (vram_l, vram_sub) = match (s.vram_used_mb, s.vram_total_mb) {
            (Some(u), Some(t)) if t > 0 => (level(u, t), format!("{} / {} {}", gib(u), gib(t), tr!("ГБ", "GB", "ГБ"))),
            _ => (-1.0, String::new()),
        };
        let gpu_l = s.gpu_percent.map(|p| p as f32 / 100.0).unwrap_or(-1.0);
        let gauges = vec![
            Gauge {
                label: tr!("ЦП", "CPU", "ЦП").into(),
                value: format!("{}%", s.cpu_percent).into(),
                sub: s.cpu_temp_c.map(|t| format!("{t} °C")).unwrap_or_default().into(),
                level: s.cpu_percent as f32 / 100.0,
            },
            Gauge {
                label: tr!("ГП", "GPU", "ГП").into(),
                value: pct(gpu_l).into(),
                sub: s.gpu_temp_c.map(|t| format!("{t} °C")).unwrap_or_default().into(),
                level: gpu_l,
            },
            Gauge {
                label: tr!("Память", "RAM", "Пам'ять").into(),
                value: pct(ram_l).into(),
                sub: format!("{} / {} {}", gib(s.ram_used_mb), gib(s.ram_total_mb), tr!("ГБ", "GB", "ГБ")).into(),
                level: ram_l,
            },
            Gauge { label: tr!("Видеопамять", "VRAM", "Відеопам'ять").into(), value: pct(vram_l).into(), sub: vram_sub.clone().into(), level: vram_l },
        ];
        if self.open {
            self.ui.set_gauges(ModelRc::new(VecModel::from(gauges)));
            self.ui.set_cpu_history(ModelRc::new(VecModel::from(self.cpu_hist.iter().copied().collect::<Vec<f32>>())));
            self.ui.set_gpu_history(ModelRc::new(VecModel::from(self.gpu_hist.iter().copied().collect::<Vec<f32>>())));
        }
        self.hud.set_cpu(format!("{}%", s.cpu_percent).into());
        self.hud.set_cpu_temp(s.cpu_temp_c.map(|t| format!("{t}°")).unwrap_or_default().into());
        self.hud.set_gpu(percent(s.gpu_percent).into());
        self.hud.set_gpu_temp(s.gpu_temp_c.map(|t| format!("{t}°")).unwrap_or_default().into());
        self.hud.set_ram(format!("{} GB", gib(s.ram_used_mb)).into());
        self.hud.set_vram(if vram_sub.is_empty() { "—".into() } else { vram_sub.into() });
        let (clock, date) = clock_text();
        self.hud.set_clock(clock.clone().into());
        self.ui.set_clock(clock.into());
        self.ui.set_date(date.into());
    }

    fn tick(&mut self, host: &mut Host, qh: &wayland_client::QueueHandle<Host>, ipc_rx: &Receiver<IncomingIpcCommand>) {
        if self.watch.changed() {
            let enabled_before = self.enabled();
            self.settings = load_settings();
            self.apply_settings();
            if !self.enabled() && enabled_before {
                self.set_open(false);
                self.cancel_all_modals();
            }
            let want_replay = self.settings.gaming.replay_enabled && host.screencopy_available() && self.enabled();
            if want_replay != self.replay.is_enabled() {
                self.replay.set_enabled(want_replay);
            }
        }

        let actions: Vec<Action> = std::mem::take(&mut *self.actions.borrow_mut());
        for a in actions {
            self.handle_action(a, host);
        }
        for code in std::mem::take(&mut host.chosen) {
            self.key_chosen(code);
        }
        if std::mem::take(&mut host.escape_pressed) {
            if self.ui.get_touch_editing() && self.modals.is_empty() {
                self.edit_touch(false);
            } else if !self.modals.is_empty() {
                self.modal_cancel();
            } else {
                self.set_open(false);
            }
        }
        if std::mem::take(&mut host.overlay_closed_by_compositor) {
            self.set_open(false);
        }
        while let Ok(a) = self.pad_rx.try_recv() {
            self.handle_pad(a);
        }
        while let Ok((package, answer)) = self.keeper.loaded.try_recv() {
            if self.touch.target.as_ref().is_none_or(|t| t.package != package) {
                continue;
            }
            match answer {
                Ok(l) => {
                    self.touch.layout = l;
                    self.touch.ready = true;
                    self.show_touch();
                }
                Err(e) => self.banner(tr!("Раскладка: {}", "Layout: {}", "Розкладка: {}", e)),
            }
        }
        while let Ok(cmd) = ipc_rx.try_recv() {
            self.handle_ipc(cmd, host);
        }
        while let Ok(ev) = self.account_rx.try_recv() {
            self.handle_account(ev);
        }
        while let Ok(snap) = self.audio_rx.try_recv() {
            self.ui.set_master_volume(f32::from(snap.state.master_volume_percent) / 100.0);
            self.ui.set_mic_muted(snap.state.mic_muted);
            let streams: Vec<StreamItem> = snap
                .streams
                .iter()
                .map(|s| StreamItem { id: s.id as i32, name: s.name.clone().into(), volume: s.volume })
                .collect();
            self.ui.set_streams(ModelRc::new(VecModel::from(streams)));
        }
        while let Ok(res) = self.png_rx.try_recv() {
            match res {
                Ok(path) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    notify::send_toast(&tr!("Скриншот сохранён", "Screenshot saved", "Знімок збережено"), &name);
                    self.banner(tr!("Скриншот сохранён: {}", "Screenshot saved: {}", "Знімок збережено: {}", name));
                    self.refresh_captures();
                }
                Err(e) => self.banner(tr!("Скриншот не сохранён: {}", "Screenshot not saved: {}", "Знімок не збережено: {}", e)),
            }
        }

        // Screenshot: wait until the bar is gone from the screen, then copy the output.
        if let Some(at) = self.screenshot_at {
            if Instant::now() >= at && !host.overlay.is_mapped() && !host.capture_in_flight(CapturePurpose::Screenshot) {
                self.screenshot_at = None;
                if !host.request_capture(CapturePurpose::Screenshot, qh) {
                    self.banner(tr!("Снимок экрана недоступен", "Screen capture is unavailable", "Знімок екрана недоступний"));
                }
            }
        }
        // Instant Replay frames.
        if let Some(due) = self.replay.next_frame_due() {
            if Instant::now() >= due && !host.capture_in_flight(CapturePurpose::Replay) {
                self.replay.mark_requested();
                host.request_capture(CapturePurpose::Replay, qh);
            }
        }
        for frame in std::mem::take(&mut host.captured) {
            match frame.purpose {
                CapturePurpose::Replay => self.replay.push_frame(frame.width, frame.height, frame.rgba),
                CapturePurpose::Screenshot => {
                    let path = capture::unique_path(&self.capture_dir, "favor-shot", "png");
                    let tx = self.png_tx.clone();
                    let _ = std::thread::Builder::new().name("gamebar-png".into()).spawn(move || {
                        let r = capture::write_png(&path, frame.width, frame.height, &frame.rgba).map(|()| path);
                        let _ = tx.send(r);
                    });
                    if self.reopen_after_screenshot {
                        self.reopen_after_screenshot = false;
                        self.set_open(true);
                    }
                }
            }
        }
        for purpose in std::mem::take(&mut host.capture_failed) {
            if purpose == CapturePurpose::Screenshot {
                self.banner(tr!("Снимок экрана не удался", "Screen capture failed", "Знімок екрана не вдався"));
                if std::mem::take(&mut self.reopen_after_screenshot) {
                    self.set_open(true);
                }
            }
        }

        let choosing = self.open && self.touch.waits_for.is_some();
        host.choosing = choosing;
        self.pad_choosing.store(choosing, Ordering::Relaxed);
        if let (true, Some(t)) = (self.open, &self.touch.target) {
            let (x, y, w, h) = t.place;
            self.ui.set_game_x((x - host.origin.0) as f32);
            self.ui.set_game_y((y - host.origin.1) as f32);
            self.ui.set_game_w(w as f32);
            self.ui.set_game_h(h as f32);
        }

        // Surfaces.
        if self.open {
            host.set_overlay_mapped(true, qh);
        } else if self.hide_at.is_some_and(|t| Instant::now() >= t) {
            self.hide_at = None;
            host.set_overlay_mapped(false, qh);
        }
        let preset = hud_preset(&self.settings);
        let hud_wanted = self.enabled() && self.settings.gaming.hud_pinned && !self.open && !host.overlay.is_mapped();
        host.set_hud(hud_wanted, corner_of(&self.settings), hud_size(preset), qh);

        // Periodic refresh while something is visible.
        let visible = self.open || host.hud.is_mapped();
        if visible && self.last_sample.map_or(true, |t| t.elapsed() >= Duration::from_secs(1)) {
            self.refresh_tiles();
        }
        if self.open {
            self.ui.set_replay_recording(self.replay.is_active());
            self.ui.set_replay_buffered(self.replay.buffered_seconds() as i32);
            self.ui.set_replay_error(self.replay.last_error().unwrap_or_default().into());
            if self.ui.get_active_tab() == 2 && self.last_audio_refresh.map_or(true, |t| t.elapsed() >= Duration::from_secs(3)) {
                let _ = self.audio.send(AudioCmd::Refresh);
                self.last_audio_refresh = Some(Instant::now());
            }
        }
        if self.banner_until.is_some_and(|t| Instant::now() >= t) {
            self.banner_until = None;
            self.ui.set_banner(SharedString::new());
        }
    }

    fn handle_action(&mut self, a: Action, host: &mut Host) {
        match a {
            Action::Close => self.set_open(false),
            Action::Tab(t) => self.refresh_tab(t),
            Action::Touch(a) => self.touch_action(a),
            Action::HudPin(v) => self.save_gaming(|g| g.hud_pinned = v),
            Action::Screenshot => self.start_screenshot(host),
            Action::ReplayEnabled(v) => {
                self.save_gaming(|g| g.replay_enabled = v);
                self.replay.set_enabled(v && host.screencopy_available());
            }
            Action::ReplayLength(i) => {
                let secs = [15, 30, 60][i.clamp(0, 2) as usize];
                self.save_gaming(|g| g.replay_seconds = secs);
                self.replay.configure(secs, self.settings.gaming.replay_fps);
                self.ui.set_replay_seconds(secs as i32);
            }
            Action::SaveReplay => {
                self.save_replay();
            }
            Action::OpenPath(p) => {
                open_path(&p);
                self.set_open(false);
            }
            Action::OpenFolder => {
                let _ = std::fs::create_dir_all(&self.capture_dir);
                open_path(&self.capture_dir.clone());
                self.set_open(false);
            }
            Action::Master(v) => {
                let _ = self.audio.send(AudioCmd::SetMaster(v));
            }
            Action::Mic(m) => {
                let _ = self.audio.send(AudioCmd::SetMic(m));
            }
            Action::Stream(id, v) => {
                let _ = self.audio.send(AudioCmd::SetStream(id, v));
            }
            Action::XboxSignIn => {
                let _ = self.accounts.send(AccountCmd::XboxSignIn);
            }
            Action::RefreshFriends => self.request_friends(),
            Action::RefreshAchievements => self.request_achievements(),
            Action::AcceptInvite(id) => {
                if let Some(inv) = self.invites.take(&id) {
                    self.banner(tr!(
                        "Приглашение в {} принято: игра получит его при подключении",
                        "Invite to {} accepted: the game receives it when it connects",
                        "Запрошення до {} прийнято: гра отримає його під час підключення",
                        inv.game_name
                    ));
                    self.accepted.push(inv);
                }
                self.sync_invites();
            }
            Action::DeclineInvite(id) => {
                let _ = self.invites.take(&id);
                self.sync_invites();
            }
            Action::Account(p) => match ProviderKind::parse(&p) {
                Some(ProviderKind::Xbox) => {
                    let _ = self.accounts.send(AccountCmd::XboxSignIn);
                }
                Some(kind) => {
                    let _ = self.accounts.send(AccountCmd::Open(kind));
                    self.set_open(false);
                }
                None => {}
            },
            Action::ModalButton(i) => self.modal_button(i),
            Action::ModalCancel => self.modal_cancel(),
            Action::ModalSubmit => self.modal_submit(),
            Action::ModalToggle(id) => self.modal_toggle(&id),
        }
    }

    fn handle_pad(&mut self, a: GamepadAction) {
        match a {
            GamepadAction::ToggleOverlay => {
                let open = !self.open;
                self.set_open(open);
            }
            _ if !self.open => {}
            GamepadAction::Button(code) => self.key_chosen(code),
            GamepadAction::Close if self.ui.get_touch_editing() => self.edit_touch(false),
            _ if self.ui.get_touch_editing() => {}
            GamepadAction::PrevTab | GamepadAction::NextTab if self.modals.is_empty() => {
                let count = TAB_COUNT + i32::from(self.ui.get_touch_available());
                let step = if a == GamepadAction::NextTab { 1 } else { count - 1 };
                let t = (self.ui.get_active_tab() + step) % count;
                self.ui.set_active_tab(t);
                self.refresh_tab(t);
            }
            GamepadAction::Close => {
                if self.modals.is_empty() {
                    self.set_open(false);
                } else {
                    self.modal_cancel();
                }
            }
            GamepadAction::Confirm if !self.modals.is_empty() => {
                if let Some(ModalReq::Message { default, .. }) = self.modals.front() {
                    let d = *default;
                    self.modal_button(d);
                } else {
                    self.modal_submit();
                }
            }
            _ => {}
        }
    }

    /// Asked when the bar opens: is an Android program under it?
    fn look_for_android(&mut self) {
        let target = touch::ask_front();
        let known = target.as_ref().map(|t| &t.package) == self.touch.target.as_ref().map(|t| &t.package);
        self.ui.set_touch_available(target.is_some());
        if let Some(t) = &target {
            self.ui.set_touch_game(t.name.clone().into());
            self.keeper.load(&t.package);
        } else if self.ui.get_active_tab() == TAB_TOUCH {
            self.ui.set_active_tab(0);
        }
        if known {
            self.touch.target = target;
        } else {
            self.touch = Editor { target, ..Default::default() };
            self.show_touch();
        }
        self.ui.set_touch_editing(false);
    }

    fn edit_touch(&mut self, on: bool) {
        self.touch.selected = None;
        self.touch.waits_for = None;
        self.ui.set_touch_editing(on);
        self.show_touch();
        // Done: straight back to the game, to try it.
        if !on {
            self.set_open(false);
        }
    }

    fn key_chosen(&mut self, code: u16) {
        if self.touch.waits_for.is_none() {
            return;
        }
        self.touch.chosen(code);
        self.save_touch();
        self.show_touch();
    }

    fn save_touch(&self) {
        if let (Some(t), true) = (&self.touch.target, self.touch.ready) {
            self.keeper.save(&t.package, &self.touch.layout);
        }
    }

    fn touch_action(&mut self, a: TouchAct) {
        if !self.touch.ready {
            return self.show_touch();
        }
        let e = &mut self.touch;
        let mut keep = true;
        match a {
            TouchAct::Enabled(v) => e.layout.enabled = v,
            TouchAct::Hints(v) => e.layout.hints = v,
            TouchAct::Speed(v) => e.set_speed(v),
            TouchAct::Preset(i) => {
                e.preset(Preset::ALL[i.clamp(0, 3) as usize]);
                self.ui.set_touch_editing(true);
            }
            TouchAct::Edit(on) => return self.edit_touch(on),
            TouchAct::Add(k) => e.add([Kind::Tap, Kind::Turbo, Kind::Swipe, Kind::Stick, Kind::Look][k.clamp(0, 4) as usize]),
            TouchAct::Pick(i) => {
                let new = usize::try_from(i).ok();
                if new != e.selected {
                    e.selected = new;
                    e.waits_for = None;
                }
                keep = false;
            }
            TouchAct::Drag(i, dx, dy) => {
                if let Some(c) = e.layout.controls.get_mut(i.max(0) as usize) {
                    c.x = (c.x + dx).clamp(0.0, 1.0);
                    c.y = (c.y + dy).clamp(0.0, 1.0);
                }
                keep = false;
            }
            TouchAct::Drop => {}
            TouchAct::Ask(w) => {
                e.waits_for = match w {
                    1 => Some(Slot::Key),
                    2..=5 => Some(Slot::Way(w as usize - 2)),
                    6 => Some(Slot::Mouse),
                    7 => Some(Slot::Pause),
                    _ => None,
                };
                keep = false;
            }
            TouchAct::RemoveKey(i) => {
                if let Some(c) = e.control().filter(|c| (i.max(0) as usize) < c.keys.len()) {
                    c.keys.remove(i.max(0) as usize);
                }
            }
            TouchAct::Delete => e.remove(),
            TouchAct::Clear => {
                e.layout.controls.clear();
                e.selected = None;
                e.waits_for = None;
            }
            TouchAct::Pad(i) => e.set_pad(i),
            TouchAct::Size(v) => e.control().into_iter().for_each(|c| c.r = v),
            TouchAct::SpeedOne(v) => e.control().into_iter().for_each(|c| c.speed = v),
            TouchAct::Ms(v) => e.control().into_iter().for_each(|c| c.ms = v as u32),
            TouchAct::Way(x, y) => e.control().into_iter().for_each(|c| (c.dx, c.dy) = (x, y)),
        }
        if keep {
            self.save_touch();
        }
        self.show_touch();
    }

    fn show_touch(&mut self) {
        let e = &self.touch;
        let ui = &self.ui;
        ui.set_touch_ready(e.ready);
        ui.set_touch_enabled(e.layout.enabled);
        ui.set_touch_hints(e.layout.hints);
        ui.set_touch_has_look(e.speed().is_some());
        ui.set_touch_speed(e.speed().unwrap_or(1.0));
        ui.set_touch_mouse_key(key_label(e.layout.mouse_key).into());
        ui.set_touch_pause_key(key_label(e.layout.pause_key).into());
        ui.set_touch_waits(match e.waits_for {
            None => 0,
            Some(Slot::Key) => 1,
            Some(Slot::Way(i)) => 2 + i as i32,
            Some(Slot::Mouse) => 6,
            Some(Slot::Pause) => 7,
        });
        let items = e.layout.controls.iter().enumerate().map(|(i, c)| TouchItem {
            kind: c.kind as i32,
            x: c.x,
            y: c.y,
            r: c.r,
            dx: c.dx,
            dy: c.dy,
            label: c.label().into(),
            selected: e.selected == Some(i),
        });
        // Rows keep their places: the one being dragged must not be made anew under the hand.
        for (i, it) in items.enumerate() {
            match self.touch_items.row_data(i) {
                Some(old) if old == it => {}
                Some(_) => self.touch_items.set_row_data(i, it),
                None => self.touch_items.push(it),
            }
        }
        while self.touch_items.row_count() > e.layout.controls.len() {
            self.touch_items.remove(self.touch_items.row_count() - 1);
        }
        if let Some(c) = e.selected.and_then(|i| e.layout.controls.get(i)) {
            ui.set_sel_kind(c.kind as i32);
            let keys: Vec<SharedString> = c.keys.iter().map(|k| if *k == 0 { "—".into() } else { key_label(*k).into() }).collect();
            ui.set_sel_keys(ModelRc::new(VecModel::from(keys)));
            ui.set_sel_size(c.r);
            ui.set_sel_speed(c.speed);
            ui.set_sel_ms(c.ms.max(1) as f32);
            ui.set_sel_dx(c.dx);
            ui.set_sel_dy(c.dy);
            ui.set_sel_pad(c.pad as i32);
            ui.set_touch_selected(e.selected.map_or(-1, |i| i as i32));
        } else {
            ui.set_touch_selected(-1);
        }
    }

    fn start_screenshot(&mut self, host: &Host) {
        if !host.screencopy_available() {
            self.banner(tr!("Снимок экрана недоступен", "Screen capture is unavailable", "Знімок екрана недоступний"));
            return;
        }
        // The bar itself must not be in the picture: hide it, shoot, show it again.
        if self.open {
            self.reopen_after_screenshot = true;
            self.open = false;
            self.ui.set_overlay_open(false);
            self.pad_grab.store(false, Ordering::Relaxed);
            self.hide_at = Some(Instant::now());
        }
        self.screenshot_at = Some(Instant::now() + SCREENSHOT_DELAY);
    }

    fn save_replay(&mut self) -> Option<PathBuf> {
        match self.replay.save_replay(&self.capture_dir) {
            Ok(s) => {
                let name = s.output_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let secs = s.duration_ms as f64 / 1000.0;
                notify::send_toast(&tr!("Клип сохранён", "Clip saved", "Кліп збережено"), &format!("{name} ({secs:.0} s)"));
                self.banner(tr!("Клип сохранён ({:.0} с): {}", "Clip saved ({:.0} s): {}", "Кліп збережено ({:.0} с): {}", secs, name));
                self.refresh_captures();
                Some(s.output_path)
            }
            Err(e) => {
                let msg = if e == "off" {
                    tr!("Мгновенный повтор выключен", "Instant Replay is off", "Миттєвий повтор вимкнено")
                } else {
                    tr!("Клип не сохранён: {}", "Clip not saved: {}", "Кліп не збережено: {}", e)
                };
                self.banner(msg.clone());
                if !self.open {
                    notify::send_toast("Favor Game Bar", &msg);
                }
                None
            }
        }
    }

    fn handle_ipc(&mut self, cmd: IncomingIpcCommand, host: &mut Host) {
        let IncomingIpcCommand { request, reply } = cmd;
        let disabled = || GameBarResponse::Error { message: "Favor Game Bar is turned off in Settings → Gaming".into() };
        let resp = match request {
            GameBarRequest::Toggle | GameBarRequest::Show if !self.enabled() => disabled(),
            GameBarRequest::Toggle => {
                let open = !self.open;
                self.set_open(open);
                ok_status(self, None)
            }
            GameBarRequest::Show => {
                self.set_open(true);
                ok_status(self, None)
            }
            GameBarRequest::Hide => {
                self.set_open(false);
                ok_status(self, None)
            }
            GameBarRequest::Status => ok_status(self, None),
            GameBarRequest::SetPinnedHud { pinned } => {
                self.save_gaming(|g| g.hud_pinned = pinned);
                self.ui.set_hud_pinned(pinned);
                ok_status(self, None)
            }
            GameBarRequest::TakeScreenshot => {
                if host.screencopy_available() {
                    self.start_screenshot(host);
                    ok_status(self, Some(self.capture_dir.display().to_string()))
                } else {
                    GameBarResponse::Error { message: "screen capture (wlr-screencopy) is unavailable".into() }
                }
            }
            GameBarRequest::SaveReplay => match self.save_replay() {
                Some(p) => ok_status(self, Some(p.display().to_string())),
                None => GameBarResponse::Error {
                    message: if self.replay.is_active() { "could not save the clip".into() } else { "Instant Replay is off".into() },
                },
            },
            GameBarRequest::ShowMessageDialog { title, content, buttons, default_button, cancel_button } => {
                let buttons: Vec<String> = buttons.into_iter().take_while(|b| !b.is_empty()).collect();
                let buttons = if buttons.is_empty() { vec!["OK".to_string()] } else { buttons };
                let last = buttons.len() as u32 - 1;
                self.push_modal(ModalReq::Message {
                    reply,
                    title,
                    body: content,
                    default: default_button.min(last),
                    cancel: cancel_button.map(|c| c.min(last)),
                    buttons,
                });
                return;
            }
            GameBarRequest::ShowTextEntry { title, description, default_text, max_length } => {
                self.push_modal(ModalReq::Text { reply, title, body: description, default_text, max_len: max_length });
                return;
            }
            GameBarRequest::ShowPlayerPicker { prompt_text, candidates, preselected, min_selection, max_selection } => {
                let max = if max_selection == 0 { candidates.len().max(1) as u32 } else { max_selection };
                self.push_modal(ModalReq::Picker { reply, prompt: prompt_text, candidates, selected: preselected, min: min_selection, max });
                return;
            }
            GameBarRequest::ShowSendGameInvite {
                title_id,
                service_config_id,
                session_template_name,
                session_id,
                invitation_text,
                custom_activation_context,
            } => {
                let session = InviteSession {
                    title_id: title_id.unwrap_or_default(),
                    service_config_id: service_config_id.unwrap_or_default(),
                    session_template_name: session_template_name.unwrap_or_default(),
                    session_id: session_id.unwrap_or_default(),
                    invitation_text: invitation_text.unwrap_or_default(),
                    custom_activation_context: custom_activation_context.unwrap_or_default(),
                };
                if !session.is_complete() {
                    GameBarResponse::Error { message: "the game named no multiplayer session".into() }
                } else {
                    self.push_modal(ModalReq::Invite { reply, session, selected: Vec::new(), sending: None });
                    self.request_friends();
                    return;
                }
            }
            GameBarRequest::ShowPlayerProfileCard { target_player_id } => {
                self.set_open(true);
                self.ui.set_active_tab(TAB_XBOX);
                self.ui.set_xbox_section(0);
                self.request_friends();
                let name = self.friend_name(&target_player_id);
                self.banner(tr!("Игрок: {}", "Player: {}", "Гравець: {}", name));
                ok_status(self, None)
            }
            GameBarRequest::ShowAchievements { title_id } => {
                self.achievements_title = Some(title_id).filter(|t| !t.is_empty() && t != "0");
                self.set_open(true);
                self.ui.set_active_tab(TAB_XBOX);
                self.ui.set_xbox_section(1);
                self.request_achievements();
                ok_status(self, None)
            }
            GameBarRequest::PushIncomingInvite { invite } => {
                notify::send_toast(
                    &tr!("Приглашение в {}", "Invite to {}", "Запрошення до {}", invite.game_name),
                    &tr!("{} приглашает вас. Откройте Game Bar (Win+G), чтобы ответить.", "{} invites you. Open Game Bar (Win+G) to answer.", "{} запрошує вас. Відкрийте Game Bar (Win+G), щоб відповісти.", invite.sender_name),
                );
                self.invites.push(invite);
                self.sync_invites();
                ok_status(self, None)
            }
            GameBarRequest::AcceptPendingInvite { invite_id } => {
                let pos = self.accepted.iter().position(|i| i.id == invite_id || i.invite_uri == invite_id);
                let taken = pos.map(|p| self.accepted.remove(p));
                ok_status(self, taken.map(|i| i.invite_uri))
            }
            // Only invites the player accepted in the bar go to games.
            GameBarRequest::PollPendingInvites => GameBarResponse::PendingInvites { invites: self.accepted.clone() },
        };
        let _ = reply.send(resp);
    }

    fn handle_account(&mut self, ev: AccountEvent) {
        match ev {
            AccountEvent::Cards(cards) => {
                self.cards = cards;
                let items: Vec<AccountCardData> = self
                    .cards
                    .iter()
                    .map(|c| AccountCardData {
                        provider: c.kind.as_str().into(),
                        title: c.kind.display_name().into(),
                        state: card_state(c.state),
                        name: c.name.clone().into(),
                        detail: c.detail.clone().into(),
                        running: c.running,
                    })
                    .collect();
                self.ui.set_accounts(ModelRc::new(VecModel::from(items)));
                match self.cards.iter().find(|c| c.kind == ProviderKind::Xbox) {
                    Some(x) => {
                        self.ui.set_xbox_state(card_state(x.state));
                        self.ui.set_xbox_gamertag(x.name.clone().into());
                        self.ui.set_xbox_error(x.detail.clone().into());
                    }
                    None => self.ui.set_xbox_state(3),
                }
            }
            AccountEvent::Friends(r) => {
                self.ui.set_friends_loading(false);
                self.friends_at = Some(Instant::now());
                match r {
                    Ok(f) => {
                        self.friends = f;
                        self.ui.set_friends_error(SharedString::new());
                    }
                    Err(e) => self.ui.set_friends_error(e.into()),
                }
                // Playing first, then online, away, offline.
                self.friends.sort_by_key(|f| (presence_rank(f.presence), f.display_name.to_lowercase()));
                let items: Vec<FriendItem> = self.friends.iter().map(|f| friend_item(f, false)).collect();
                let online = self.friends.iter().filter(|f| f.presence != PresenceState::Offline).count();
                self.ui.set_online_count(online as i32);
                self.ui.set_friends_preview(ModelRc::new(VecModel::from(items.iter().take(3).cloned().collect::<Vec<_>>())));
                self.ui.set_friends(ModelRc::new(VecModel::from(items)));
                self.sync_modal();
            }
            AccountEvent::Achievements(r) => {
                self.ui.set_achievements_loading(false);
                let scope = if self.achievements_title.is_some() {
                    tr!("Текущая игра", "Current game", "Поточна гра")
                } else {
                    tr!("Последние во всех играх", "Recent, all games", "Останні в усіх іграх")
                };
                self.ui.set_achievements_scope(scope.into());
                match r {
                    Ok(list) => {
                        self.ui.set_achievements_error(SharedString::new());
                        let items: Vec<AchievementItem> = list.iter().map(achievement_item).collect();
                        self.ui.set_achievements(ModelRc::new(VecModel::from(items)));
                    }
                    Err(e) => self.ui.set_achievements_error(e.into()),
                }
            }
            AccountEvent::InviteSent { id, result } => {
                let Some(ModalReq::Invite { sending, .. }) = self.modals.front_mut() else { return };
                if *sending != Some(id) {
                    return;
                }
                *sending = None;
                match result {
                    Ok(n) => {
                        self.banner(tr!("Отправлено приглашений: {}", "Invites sent: {}", "Надіслано запрошень: {}", n));
                        self.finish_modal(GameBarResponse::Ok { visible: true, hud_pinned: false, replay_active: false, message: Some(n.to_string()) });
                    }
                    Err(e) => {
                        self.banner(tr!("Приглашение не отправлено: {}", "Invite not sent: {}", "Запрошення не надіслано: {}", e));
                        self.sync_modal();
                    }
                }
            }
            AccountEvent::Notice(text) => self.banner(text),
        }
    }

    fn friend_name(&self, xuid: &str) -> String {
        self.friends.iter().find(|f| f.id == xuid).map(|f| f.display_name.clone()).unwrap_or_else(|| xuid.to_string())
    }

    fn sync_invites(&mut self) {
        let items: Vec<InviteItem> = self
            .invites
            .list()
            .iter()
            .map(|i| InviteItem { id: i.id.clone().into(), sender: i.sender_name.clone().into(), game: i.game_name.clone().into() })
            .collect();
        self.ui.set_invites(ModelRc::new(VecModel::from(items)));
    }

    // ---- Game dialogs ----

    fn push_modal(&mut self, m: ModalReq) {
        self.modals.push_back(m);
        self.set_open(true);
        if self.modals.len() == 1 {
            self.show_front_modal();
        }
    }

    /// Puts the first queued dialog on screen.
    fn show_front_modal(&mut self) {
        let Some(m) = self.modals.front() else {
            self.ui.set_modal_kind(0);
            return;
        };
        let (kind, title, body) = match m {
            ModalReq::Message { title, body, buttons, default, .. } => {
                let b: Vec<ModalButton> = buttons.iter().enumerate().map(|(i, t)| ModalButton { text: t.clone().into(), index: i as i32 }).collect();
                self.ui.set_modal_buttons(ModelRc::new(VecModel::from(b)));
                self.ui.set_modal_default(*default as i32);
                (1, title.clone(), body.clone())
            }
            ModalReq::Text { title, body, default_text, max_len, .. } => {
                self.ui.set_modal_text(default_text.clone().into());
                self.ui.set_modal_max_length(*max_len as i32);
                (2, title.clone(), body.clone())
            }
            ModalReq::Picker { prompt, .. } => (3, prompt.clone(), String::new()),
            ModalReq::Invite { .. } => (
                4,
                tr!("Пригласить друзей", "Invite friends", "Запросити друзів"),
                tr!("Выберите, кого пригласить в эту игру.", "Choose who to invite to this game.", "Оберіть, кого запросити до цієї гри."),
            ),
        };
        self.ui.set_modal_title(title.into());
        self.ui.set_modal_body(body.into());
        self.ui.set_modal_kind(kind);
        self.sync_modal();
    }

    /// Refreshes the picker list / busy state of the dialog on screen.
    fn sync_modal(&mut self) {
        let (players, min, max, busy): (Vec<FriendItem>, u32, u32, bool) = match self.modals.front() {
            Some(ModalReq::Picker { candidates, selected, min, max, .. }) => (
                candidates
                    .iter()
                    .map(|id| match self.friends.iter().find(|f| &f.id == id) {
                        Some(f) => friend_item(f, selected.contains(id)),
                        None => FriendItem {
                            id: id.clone().into(),
                            name: id.clone().into(),
                            initials: "?".into(),
                            hue: hue_of(id),
                            status_text: SharedString::new(),
                            presence: 3,
                            selected: selected.contains(id),
                        },
                    })
                    .collect(),
                *min,
                *max,
                false,
            ),
            Some(ModalReq::Invite { selected, sending, .. }) => {
                (self.friends.iter().map(|f| friend_item(f, selected.contains(&f.id))).collect(), 1, 16, sending.is_some())
            }
            _ => return,
        };
        let count = players.iter().filter(|p| p.selected).count() as i32;
        self.ui.set_modal_players(ModelRc::new(VecModel::from(players)));
        self.ui.set_modal_min(min as i32);
        self.ui.set_modal_max(max as i32);
        self.ui.set_modal_selected_count(count);
        self.ui.set_modal_busy(busy);
    }

    fn finish_modal(&mut self, resp: GameBarResponse) {
        if let Some(m) = self.modals.pop_front() {
            let _ = m.reply().send(resp);
        }
        self.show_front_modal();
    }

    fn modal_button(&mut self, i: u32) {
        if let Some(ModalReq::Message { buttons, .. }) = self.modals.front() {
            if (i as usize) < buttons.len() {
                self.finish_modal(GameBarResponse::DialogResult { button_index: i });
            }
        }
    }

    fn modal_cancel(&mut self) {
        let resp = match self.modals.front() {
            None => return,
            Some(ModalReq::Invite { sending: Some(_), .. }) => return,
            Some(ModalReq::Message { cancel: Some(c), .. }) => GameBarResponse::DialogResult { button_index: *c },
            Some(_) => GameBarResponse::Aborted,
        };
        self.finish_modal(resp);
    }

    fn modal_submit(&mut self) {
        let text = self.ui.get_modal_text().to_string();
        let next_id = self.next_invite_id;
        let mut send: Option<(Vec<String>, InviteSession)> = None;
        let resp = match self.modals.front_mut() {
            None => return,
            Some(ModalReq::Message { default, .. }) => GameBarResponse::DialogResult { button_index: *default },
            Some(ModalReq::Text { max_len, .. }) => {
                let t: String = if *max_len > 0 { text.chars().take(*max_len as usize).collect() } else { text };
                GameBarResponse::TextResult { text: t }
            }
            Some(ModalReq::Picker { selected, min, max, .. }) => {
                let n = selected.len() as u32;
                if n < (*min).max(1) || n > *max {
                    return;
                }
                GameBarResponse::Selection { selected_ids: selected.clone() }
            }
            Some(ModalReq::Invite { selected, session, sending, .. }) => {
                if selected.is_empty() || sending.is_some() {
                    return;
                }
                *sending = Some(next_id);
                send = Some((selected.clone(), session.clone()));
                GameBarResponse::Aborted // not sent: the dialog stays until Xbox Live answers
            }
        };
        if let Some((targets, session)) = send {
            self.next_invite_id += 1;
            let _ = self.accounts.send(AccountCmd::SendInvite { id: next_id, targets, session });
            self.sync_modal();
            return;
        }
        self.finish_modal(resp);
    }

    fn modal_toggle(&mut self, id: &str) {
        match self.modals.front_mut() {
            Some(ModalReq::Picker { selected, max, .. }) => {
                if let Some(p) = selected.iter().position(|s| s == id) {
                    selected.remove(p);
                } else if *max == 1 {
                    *selected = vec![id.to_string()];
                } else if (selected.len() as u32) < *max {
                    selected.push(id.to_string());
                }
            }
            Some(ModalReq::Invite { selected, sending: None, .. }) => {
                if let Some(p) = selected.iter().position(|s| s == id) {
                    selected.remove(p);
                } else if selected.len() < 16 {
                    selected.push(id.to_string());
                }
            }
            _ => return,
        }
        self.sync_modal();
    }

    fn cancel_all_modals(&mut self) {
        while let Some(m) = self.modals.pop_front() {
            let resp = match &m {
                ModalReq::Message { cancel: Some(c), .. } => GameBarResponse::DialogResult { button_index: *c },
                _ => GameBarResponse::Aborted,
            };
            let _ = m.reply().send(resp);
        }
        self.ui.set_modal_kind(0);
    }
}

/// Shared settings with the bar's own switches on top (see `favor_gamebar::prefs`).
fn load_settings() -> Settings {
    let mut s = Settings::load(&favor_root());
    if let Some(p) = favor_gamebar::prefs::default_path() {
        favor_gamebar::prefs::apply_from(&p, &mut s.gaming);
    }
    s
}

fn card_state(s: CardState) -> i32 {
    match s {
        CardState::Connected => 0,
        CardState::Connecting => 1,
        CardState::Idle => 2,
        CardState::NotInstalled => 3,
        CardState::Error => 4,
    }
}

fn friend_item(f: &FriendEntry, selected: bool) -> FriendItem {
    let (presence, status) = match f.presence {
        PresenceState::InGame => (0, f.current_game.clone().unwrap_or_else(|| tr!("В игре", "In a game", "У грі"))),
        PresenceState::Online => (1, f.current_game.clone().unwrap_or_else(|| tr!("В сети", "Online", "У мережі"))),
        PresenceState::Away => (2, tr!("Отошёл", "Away", "Відійшов")),
        PresenceState::Offline => (3, tr!("Не в сети", "Offline", "Не в мережі")),
    };
    FriendItem {
        id: f.id.clone().into(),
        name: f.display_name.clone().into(),
        initials: initials(&f.display_name).into(),
        hue: hue_of(&f.id),
        status_text: status.into(),
        presence,
        selected,
    }
}

fn presence_rank(p: PresenceState) -> u8 {
    match p {
        PresenceState::InGame => 0,
        PresenceState::Online => 1,
        PresenceState::Away => 2,
        PresenceState::Offline => 3,
    }
}

/// Up to two letters for an avatar: first letters of two words, else the first two letters.
fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split(|c: char| c.is_whitespace() || c == '_' || c == '-' || c == '.').filter(|w| !w.is_empty()).collect();
    let s: String = if words.len() >= 2 {
        words.iter().take(2).filter_map(|w| w.chars().next()).collect()
    } else {
        name.chars().filter(|c| c.is_alphanumeric()).take(2).collect()
    };
    if s.is_empty() { "?".into() } else { s.to_uppercase() }
}

/// Stable avatar colour for a player.
fn hue_of(id: &str) -> i32 {
    (id.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(u32::from(b))) % 6) as i32
}

fn achievement_item(a: &AchievementEntry) -> AchievementItem {
    AchievementItem {
        name: a.name.clone().into(),
        description: a.description.clone().into(),
        game: a.title_name.clone().into(),
        unlocked: a.unlocked,
        progress: i32::from(a.progress_percent),
        gamerscore: a.gamerscore.unwrap_or(0) as i32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_initials() {
        assert_eq!(initials("NightOwl42"), "NI");
        assert_eq!(initials("dark_knight"), "DK");
        assert_eq!(initials("Марта Ш"), "МШ");
        assert_eq!(initials("__"), "?");
        assert_eq!(hue_of("2533274951336101"), hue_of("2533274951336101"));
    }
}

/// Pictures of the bar without a desktop, to look at after a change of the layout:
/// `FAVOR_SHOTS=/some/folder cargo test -p favor-gamebar --bin favor-gamebar pictures`.
#[cfg(test)]
mod pictures {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};

    struct Offscreen(Rc<MinimalSoftwareWindow>);
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    fn fill(ui: &FavorGameBarWindow) {
        let gauge = |label: &str, value: &str, sub: &str, level: f32| Gauge { label: label.into(), value: value.into(), sub: sub.into(), level };
        ui.set_gauges(ModelRc::from([gauge("CPU", "11%", "", 0.11), gauge("GPU", "—", "", 0.0), gauge("RAM", "78%", "5.2 / 6.7 GB", 0.78), gauge("VRAM", "42%", "3.1 / 8.0 GB", 0.42)]));
        ui.set_cpu_history(ModelRc::from([0.2f32; 60]));
        ui.set_clock("23:42".into());
        ui.set_date("Fri, 25.12".into());
        ui.set_streams(ModelRc::from([StreamItem { id: 1, name: "Firefox".into(), volume: 0.7 }, StreamItem { id: 2, name: "A player with a long name".into(), volume: 0.4 }]));
        ui.set_captures(ModelRc::from([CaptureItem { path: "a".into(), name: "Screenshot 2026-12-25 23-42-10.png".into(), video: false }]));
        ui.set_accounts(ModelRc::from(["xbox", "steam", "discord"].map(|p| AccountCardData { provider: p.into(), title: p.into(), state: 2, ..Default::default() })));
        ui.set_invites(ModelRc::from([InviteItem { id: "1".into(), sender: "Friend".into(), game: "A game".into() }]));
        ui.set_touch_available(true);
        ui.set_touch_ready(true);
        ui.set_touch_has_look(true);
        ui.set_touch_game("A game".into());
    }

    #[test]
    fn pictures() {
        let Some(out) = std::env::var_os("FAVOR_SHOTS").map(PathBuf::from) else { return };
        std::fs::create_dir_all(&out).unwrap();
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
        favor_ui::apply_language(&std::env::var("FAVOR_SHOTS_LANG").unwrap_or_else(|_| "en".into()));
        let ui = FavorGameBarWindow::new().unwrap();
        ui.set_animations_enabled(false);
        fill(&ui);
        ui.show().unwrap();
        ui.set_overlay_open(true);
        for (name, w, h) in [("phone", 432u32, 960u32), ("lying", 960, 432), ("tablet", 800, 1280), ("pc", 1600, 1000)] {
            window.set_size(slint::PhysicalSize::new(w, h));
            // The last picture is the editor of a layout.
            for tab in 0..7 {
                ui.set_active_tab(tab.min(5));
                ui.set_touch_editing(tab == 6);
                let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
                // The second frame has the layout that the first one asked for.
                for _ in 0..2 {
                    slint::platform::update_timers_and_animations();
                    window.request_redraw();
                    window.draw_if_needed(|r| {
                        r.render(&mut buf, w as usize);
                    });
                }
                let rgb: Vec<u8> = buf.iter().flat_map(|c| [c.red, c.green, c.blue]).collect();
                let mut e = png::Encoder::new(std::fs::File::create(out.join(format!("{name}-{tab}.png"))).unwrap(), w, h);
                e.set_color(png::ColorType::Rgb);
                e.set_depth(png::BitDepth::Eight);
                e.write_header().unwrap().write_image_data(&rgb).unwrap();
            }
        }
    }
}
