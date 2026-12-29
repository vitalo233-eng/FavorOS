//! Built-in lock / login screen layer (`LockScreenWindow`):
//! password verification in a background thread via `favor_install::auth::verify_password`,
//! 5-failure / 30-second lockout throttle, shake animation on wrong password, and passwordless unlock.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::Duration;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Image, LogicalPosition, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer, SharedString};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::LockShortcut;
use favor_config::Settings;
pub use favor_install::auth::hash_password;

use crate::lock_code::LockCode;
use crate::clock;
use crate::control::{apply_system_status_to_shell_state, SystemStatus};
use crate::gl_layer::GlLayer;
use crate::notify::NotifyNote;
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, xkb_keysym_to_slint_text,
    LayerWindowAdapter,
};
use crate::topbar::SoftwareFrame;
use crate::ui::{Icons, LockNote, LockScreenWindow, LockUser, ShellState, Theme};

static CAMERA: OnceLock<bool> = OnceLock::new();

/// Somebody signs in at a distance: what this device has is not theirs.
fn is_remote() -> bool {
    std::env::var_os("FAVOR_REMOTE_GREETER").is_some()
}

/// For pictures of the lock screen.
pub fn pretend_camera() {
    let _ = CAMERA.set(true);
}

/// Maximum consecutive failed password attempts before a 30-second lockout pause.
pub const MAX_FAILED_ATTEMPTS: u32 = 5;
/// Lockout pause duration after `MAX_FAILED_ATTEMPTS` consecutive failures.
pub const LOCKOUT_DURATION: Duration = Duration::from_secs(30);
/// "14:05" → ["1","4",":","0","5"], ""; "2:05 PM" → ["2",":","0","5"], "PM".
pub fn clock_glyphs(time: &str) -> (Vec<String>, String) {
    let (digits, suffix) = time.split_once(' ').unwrap_or((time, ""));
    (digits.chars().map(String::from).collect(), suffix.to_string())
}

/// The clock glyph model, kept between updates so changed digits animate in place.
pub struct GlyphModel(Rc<slint::VecModel<SharedString>>);

impl GlyphModel {
    pub(crate) fn new() -> Self {
        Self(Rc::new(slint::VecModel::default()))
    }

    pub(crate) fn model(&self) -> slint::ModelRc<SharedString> {
        slint::ModelRc::from(self.0.clone())
    }

    /// A time in one row, "AM" or "PM" as its last piece.
    pub(crate) fn set_time(&self, time: &str) {
        let (mut glyphs, suffix) = clock_glyphs(time);
        if !suffix.is_empty() {
            glyphs.push(format!(" {suffix}"));
        }
        self.set_glyphs(&glyphs);
    }

    fn set_glyphs(&self, glyphs: &[String]) {
        use slint::Model;
        if self.0.row_count() != glyphs.len() {
            self.0.set_vec(glyphs.iter().map(|g| SharedString::from(g.as_str())).collect::<Vec<_>>());
            return;
        }
        for (i, g) in glyphs.iter().enumerate() {
            if self.0.row_data(i).as_deref() != Some(g.as_str()) {
                self.0.set_row_data(i, g.as_str().into());
            }
        }
    }
}

/// What a typed password or code is held against.
#[derive(Clone)]
struct Check {
    root: PathBuf,
    login: Option<String>,
    /// Of the password.
    hash: String,
    is_code: bool,
}

impl Check {
    fn passes(&self, typed: &str) -> bool {
        use favor_bio::code;
        let login = self.login.as_deref();
        let ok = if self.is_code {
            login.is_some_and(|l| code::check(&self.root, l, typed, favor_install::auth::verify_password))
        } else {
            favor_install::auth::verify_password(typed, &self.hash)
        };
        if let (true, Some(l)) = (ok, login) {
            if !self.is_code {
                code::password_typed(&self.root, l);
            }
            favor_bio::tries::password_typed(&self.root, l);
        }
        ok
    }
}

/// Duration of the horizontal shake animation after an incorrect password.
const SHAKE_DURATION: Duration = Duration::from_millis(380);
const SHAKE_AMPLITUDE_PX: f32 = 14.0;

/// What opens once somebody is let in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wish {
    Camera,
    VideoCamera,
    /// The program that plays, by its bus name.
    Player(String),
    /// A notification was tapped, or held for its card.
    Note { id: u32, held: bool },
}

/// A song that stands this long leaves the locked screen (`PAUSED_MEDIA_TIMEOUT` of SystemUI).
const PAUSED_FOR: Duration = Duration::from_secs(600);

/// Actions emitted by `LockScreenLayer` to the compositor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockAction {
    /// Credentials accepted (or unlocked without password).
    Unlocked,
    /// User clicked the bottom-right power icon on the lock screen.
    OpenPowerMenu,
    /// Two taps on an empty place in touch mode.
    TappedTwice,
    /// A shortcut in a corner; the camera waits as a [`Wish`].
    Shortcut(LockShortcut),
    /// The player: as [`crate::dock::DockAction::Player`]; "raise" comes once somebody is let in.
    Player { name: String, command: String },
    /// Another person signed in: the session restarts as them (`None` = the installer's account).
    SwitchUser(Option<String>),
}

/// Someone who can sign in from the lock screen.
#[derive(Debug, Clone, PartialEq)]
pub struct LockAccount {
    /// `None` = the installer's account (`favor-install.toml`).
    pub login: Option<String>,
    pub name: String,
    pub live: i32,
    pub hash: Option<String>,
    pub avatar_path: Option<PathBuf>,
    /// Signed in already: their desktop is running (locked) at this computer.
    pub signed: bool,
}

fn account_home_dir(
    favor_root: &Path,
    pw_entries: &[favor_config::users::PasswdEntry],
    login: &str,
    dir_hint: &str,
) -> Option<PathBuf> {
    if let Some(entry) = pw_entries.iter().find(|e| e.login == login) {
        let p = PathBuf::from(&entry.home);
        if p.is_dir() {
            return Some(p);
        }
    }
    let safe = favor_config::users::safe_path_component(dir_hint);
    if !safe.is_empty() {
        let p = favor_root.join("drive_c").join("Users").join(safe);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

/// Everyone who can sign in: the installer's account first, then the people added in Settings.
/// The current session's person shows the names from `settings` (they are theirs right now).
pub fn lock_accounts(settings: &Settings, favor_root: &Path) -> (Vec<LockAccount>, usize) {
    let current = favor_config::users::session_login(favor_root);
    let extras = favor_config::users::load(favor_root);
    let passwd = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let pw_entries = favor_config::users::parse_passwd(&passwd);
    let primary_login = favor_config::users::primary_login(favor_root);
    let install_raw = fs::read_to_string(install_config_path(favor_root)).unwrap_or_default();
    let install_login = parse_top_level_toml_string(&install_raw, "user").unwrap_or_default();

    let session_name = if !settings.session.user_name.trim().is_empty() {
        settings.session.user_name.trim().to_string()
    } else {
        load_install_user_name(favor_root).unwrap_or_else(|| "User".to_string())
    };
    let mut out = Vec::new();
    let (primary_name, primary_live) = if current.is_some() {
        favor_config::users::primary_stash(favor_root)
            .filter(|(n, _)| !n.trim().is_empty())
            .unwrap_or_else(|| (load_install_user_name(favor_root).unwrap_or_else(|| "User".into()), -1))
    } else {
        (session_name.clone(), settings.session.live_avatar)
    };
    let primary_home = account_home_dir(
        favor_root,
        &pw_entries,
        &primary_login,
        if install_login.trim().is_empty() { &primary_name } else { &install_login },
    );
    let primary_avatar = favor_config::users::resolve_avatar_path(
        favor_root,
        None,
        &primary_name,
        None,
        primary_home.as_deref(),
    );
    out.push(LockAccount {
        login: None,
        name: primary_name,
        live: primary_live,
        hash: load_password_hash(favor_root),
        avatar_path: primary_avatar,
        signed: favor_config::users::has_running_desktop(&primary_login),
    });
    let mut cur = 0;
    for a in extras {
        let is_cur = current.as_deref() == Some(a.login.as_str());
        if is_cur {
            cur = out.len();
        }
        let dir_hint = if !a.home_dir.trim().is_empty() {
            a.home_dir.as_str()
        } else {
            a.name.as_str()
        };
        let home = account_home_dir(favor_root, &pw_entries, &a.login, dir_hint);
        let acct_av = (!a.avatar.trim().is_empty()).then_some(a.avatar.as_str());
        let avatar_path = favor_config::users::resolve_avatar_path(
            favor_root,
            Some(&a.login),
            &a.name,
            acct_av,
            home.as_deref(),
        );
        // The remote sign-in screen lets in only accounts with a password.
        if std::env::var_os("FAVOR_REMOTE_GREETER").is_some() && a.password_hash.trim().is_empty() {
            continue;
        }
        out.push(LockAccount {
            name: if is_cur { session_name.clone() } else { a.name.clone() },
            live: if is_cur { settings.session.live_avatar } else { a.live_avatar },
            hash: (!a.password_hash.trim().is_empty()).then(|| a.password_hash.trim().to_string()),
            signed: favor_config::users::has_running_desktop(&a.login),
            login: Some(a.login),
            avatar_path,
        });
    }
    (out, cur)
}

/// Path to `<favor_root>/system/favor-install.toml`.
pub fn install_config_path(favor_root: &Path) -> PathBuf {
    favor_root.join("system").join("favor-install.toml")
}

/// Extracts a top-level string value `key = "..."` from a simple TOML file (ignoring table sections).
fn parse_top_level_toml_string(raw: &str, key: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            break;
        }
        let Some((lhs, rhs)) = trimmed.split_once('=') else {
            continue;
        };
        if lhs.trim() != key {
            continue;
        }
        let val = rhs.trim();
        if let Some(rest) = val.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = rest.chars();
            while let Some(c) = chars.next() {
                match c {
                    '"' => return Some(out),
                    '\\' => {
                        if let Some(esc) = chars.next() {
                            match esc {
                                'n' => out.push('\n'),
                                'r' => out.push('\r'),
                                't' => out.push('\t'),
                                '\\' => out.push('\\'),
                                '"' => out.push('"'),
                                other => out.push(other),
                            }
                        }
                    }
                    other => out.push(other),
                }
            }
            return Some(out);
        }
        if let Some(inner) = val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            return Some(inner.to_string());
        }
    }
    None
}

/// Loads the stored password hash (`favor-sha256:...` or legacy `favor-sha256:...`)
/// from `<favor_root>/system/favor-install.toml`. Returns `None` if absent or empty.
pub fn load_password_hash(favor_root: &Path) -> Option<String> {
    let raw = fs::read_to_string(install_config_path(favor_root)).ok()?;
    let hash = parse_top_level_toml_string(&raw, "password_hash")?;
    let trimmed = hash.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Loads the installed user display name from `favor-install.toml` (`display_name` first, then `user`).
pub fn load_install_user_name(favor_root: &Path) -> Option<String> {
    let raw = fs::read_to_string(install_config_path(favor_root)).ok()?;
    for key in ["display_name", "user"] {
        if let Some(val) = parse_top_level_toml_string(&raw, key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Returns `true` if the session should start on the lock/login screen according to
/// `Settings.session.auto_login` and whether a password is set in `favor-install.toml`.
pub fn should_lock_on_startup(settings: &Settings, favor_root: &Path) -> bool {
    !settings.session.auto_login && load_password_hash(favor_root).is_some()
}

/// Tracks consecutive failed password attempts and enforces a 30-second pause after 5 failures.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LockThrottle {
    failed_attempts: u32,
    lockout_until: Option<Duration>,
}

impl LockThrottle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn failed_attempts(&self) -> u32 {
        self.failed_attempts
    }

    /// Returns `true` if password attempts are currently paused.
    pub fn is_locked_out(&self, now: Duration) -> bool {
        self.lockout_until.is_some_and(|until| now < until)
    }

    /// Returns remaining lockout seconds (rounded up, `0` when unlocked), clearing expired lockouts.
    pub fn remaining_secs(&mut self, now: Duration) -> u32 {
        match self.lockout_until {
            Some(until) if now < until => {
                let rem_ms = until.saturating_sub(now).as_millis() as u64;
                rem_ms.div_ceil(1000) as u32
            }
            Some(_) => {
                self.lockout_until = None;
                self.failed_attempts = 0;
                0
            }
            None => 0,
        }
    }

    /// Duration until the displayed second count changes next, or `None` if not locked out.
    pub fn next_tick_delay(&mut self, now: Duration) -> Option<Duration> {
        let rem_secs = self.remaining_secs(now);
        if rem_secs == 0 {
            return None;
        }
        let until = self.lockout_until?;
        let rem = until.saturating_sub(now);
        let sub_ms = (rem.as_millis() % 1000) as u64;
        let wait_ms = if sub_ms == 0 { 1000 } else { sub_ms };
        Some(Duration::from_millis(wait_ms.max(20)))
    }

    /// Records a failed attempt; returns `true` if this failure triggered the 30-second lockout.
    pub fn record_failure(&mut self, now: Duration) -> bool {
        let _ = self.remaining_secs(now);
        self.failed_attempts = self.failed_attempts.saturating_add(1);
        if self.failed_attempts >= MAX_FAILED_ATTEMPTS {
            self.lockout_until = Some(now + LOCKOUT_DURATION);
            true
        } else {
            false
        }
    }

    /// Resets failures and lockout state after successful authentication.
    pub fn record_success(&mut self) {
        self.failed_attempts = 0;
        self.lockout_until = None;
    }
}

/// Embedded Slint `LockScreenWindow` layer supporting GPU (FemtoVG) and software rendering.
pub struct LockScreenLayer {
    component: LockScreenWindow,
    glyphs: GlyphModel,
    notes: Rc<slint::VecModel<LockNote>>,
    /// The programs the rows of `notes` are about.
    note_keys: Vec<String>,
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<LockAction>>>,
    pending_submit: Rc<RefCell<Option<String>>>,
    pending_wake: Rc<Cell<bool>>,
    pending_pick: Rc<Cell<i32>>,
    /// The camera or the player was asked for: it opens once somebody is let in.
    wish: Rc<RefCell<Option<Wish>>>,
    /// The notes behind the rows.
    note_ids: Rc<RefCell<Vec<u32>>>,
    /// Locked down: until the password neither a finger nor a face lets in.
    locked_down: bool,
    player: Option<crate::tray::Player>,
    player_wanted: bool,
    /// Since when the song stands.
    paused: Option<std::time::SystemTime>,
    /// A shortcut answered a finger.
    felt: Rc<Cell<bool>>,
    accounts: Vec<LockAccount>,
    current: usize,
    selected: usize,
    /// Someone signed in already in this session: locking again shows just them.
    signed_in: bool,
    account_avatars: Vec<Option<Image>>,
    open: bool,
    needs_password: bool,
    stored_hash: Option<String>,
    checking: bool,
    auth_seq: u64,
    auth_rx: Option<mpsc::Receiver<(u64, bool)>>,
    auth_wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
    throttle: LockThrottle,
    shake_start: Option<Duration>,
    animations_enabled: bool,
    output_w: u32,
    output_h: u32,
    scale: f32,
    last_pointer: Cell<LogicalPosition>,
    pointer_inside: Cell<bool>,
    sw_buf: Vec<PremultipliedRgbaColor>,
    sw_rgba: Vec<u8>,
    bio: crate::lock_bio::LockBio,
    /// It was a finger that let in.
    by_finger: bool,
    code: crate::lock_code::LockCode,
    face: crate::lock_face::LockFace,
    root: PathBuf,
}

impl LockScreenLayer {
    pub fn new_gl(
        display: &EGLDisplay,
        share: &EGLContext,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let output_w = output_w.max(1);
        let output_h = output_h.max(1);
        let scale = sanitize_scale(scale);
        let pw = ((output_w as f32) * scale).round().max(1.0) as u32;
        let ph = ((output_h as f32) * scale).round().max(1.0) as u32;
        let gl = GlLayer::new(display, share, pw, ph)?;
        let adapter = LayerWindowAdapter::new_gl(gl, scale)?;
        Self::finish_init(adapter, output_w, output_h, scale, favor_root, settings)
    }

    pub fn new_software(
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        init_platform()?;
        let output_w = output_w.max(1);
        let output_h = output_h.max(1);
        let scale = sanitize_scale(scale);
        let adapter = LayerWindowAdapter::new_software(
            output_w,
            output_h,
            scale,
            RepaintBufferType::ReusedBuffer,
        );
        Self::finish_init(adapter, output_w, output_h, scale, favor_root, settings)
    }

    fn finish_init(
        adapter: Rc<LayerWindowAdapter>,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &Settings,
    ) -> Result<Self, String> {
        adapter.keep_clipboard_out();
        let component = with_prepared_adapter(adapter.clone(), LockScreenWindow::new)
            .map_err(|e| format!("LockScreenWindow::new failed: {e}"))?;

        let actions = Rc::new(RefCell::new(Vec::new()));
        let pending_submit = Rc::new(RefCell::new(None));
        let pending_wake = Rc::new(Cell::new(false));
        let pending_pick = Rc::new(Cell::new(-1));
        {
            let slot = pending_pick.clone();
            component.on_pick_user(move |i| slot.set(i));
        }
        let note_ids: Rc<RefCell<Vec<u32>>> = Rc::default();
        let (wish, felt) = (Rc::new(RefCell::new(None)), Rc::new(Cell::new(false)));
        {
            let (camera, player, felt) = (wish.clone(), wish.clone(), felt.clone());
            let (q, commands) = (actions.clone(), actions.clone());
            component.on_camera(move |film| *camera.borrow_mut() = Some(if film { Wish::VideoCamera } else { Wish::Camera }));
            component.on_felt(move || felt.set(true));
            let (note, ids) = (wish.clone(), note_ids.clone());
            component.on_note_wanted(move |i, held| {
                *note.borrow_mut() = usize::try_from(i).ok().and_then(|i| ids.borrow().get(i).copied()).map(|id| Wish::Note { id, held });
            });
            component.on_corner(move |what| q.borrow_mut().push(LockAction::Shortcut(LockShortcut::at(what))));
            crate::tray::on_player_command(&component.global::<ShellState>(), component.as_weak(), move |name, command| {
                if command == "raise" {
                    *player.borrow_mut() = Some(Wish::Player(name));
                } else {
                    commands.borrow_mut().push(LockAction::Player { name, command });
                }
            });
        }

        {
            let slot = pending_submit.clone();
            component.on_submit(move |pw| {
                *slot.borrow_mut() = Some(pw.to_string());
            });
        }
        {
            let flag = pending_wake.clone();
            component.on_wake(move || {
                flag.set(true);
            });
        }
        {
            let q = actions.clone();
            component.on_tapped_twice(move || q.borrow_mut().push(LockAction::TappedTwice));
        }
        {
            let q = actions.clone();
            component.on_power_menu(move || {
                q.borrow_mut().push(LockAction::OpenPowerMenu);
            });
        }

        let st = component.global::<ShellState>();
        apply_system_status_to_shell_state(&st, &SystemStatus::default());

        component
            .show()
            .map_err(|e| format!("LockScreenWindow::show failed: {e}"))?;
        adapter.scale_with_elements();
        adapter.sync_initial_geometry(output_w, output_h, scale);

        let glyphs = GlyphModel::new();
        component.set_clock_glyphs(glyphs.model());
        let notes = Rc::new(slint::VecModel::default());
        component.set_notes(notes.clone().into());
        let mut layer = Self {
            glyphs,
            notes,
            note_keys: Vec::new(),
            component,
            adapter,
            actions,
            pending_submit,
            pending_wake,
            pending_pick,
            wish,
            note_ids,
            locked_down: false,
            player: None,
            player_wanted: true,
            paused: None,
            felt,
            accounts: Vec::new(),
            current: 0,
            selected: 0,
            signed_in: false,
            account_avatars: Vec::new(),
            open: false,
            needs_password: false,
            stored_hash: None,
            checking: false,
            auth_seq: 0,
            auth_rx: None,
            auth_wakeup: None,
            throttle: LockThrottle::new(),
            shake_start: None,
            animations_enabled: settings.appearance.animations,
            output_w,
            output_h,
            scale,
            last_pointer: Cell::new(LogicalPosition::new(0.0, 0.0)),
            pointer_inside: Cell::new(false),
            sw_buf: Vec::new(),
            sw_rgba: Vec::new(),
            bio: Default::default(),
            by_finger: false,
            code: Default::default(),
            face: Default::default(),
            root: favor_root.to_path_buf(),
        };
        layer.code.wire(&layer.component);
        layer.apply_settings(settings, favor_root);
        Ok(layer)
    }

    /// Registers a thread-safe callback invoked immediately when background password verification
    /// completes so the compositor event loop wakes up without polling.
    pub fn set_auth_wakeup(&mut self, wakeup: Arc<dyn Fn() + Send + Sync>) {
        self.auth_wakeup = Some(wakeup);
    }

    /// Whether this desktop may use the fingerprint reader and the camera: only the one on the
    /// screen does.
    pub fn set_reader_on(&mut self, on: bool) {
        self.face.set_on(on);
        if self.bio.set_on(on) {
            self.follow_bio();
        }
    }

    pub fn finger_look(&self) -> crate::lock_bio::FingerLook {
        if self.open { self.bio.look(&self.component) } else { Default::default() }
    }

    /// Whether it was a finger that let in just now. Said once.
    pub fn take_by_finger(&mut self) -> bool {
        std::mem::take(&mut self.by_finger)
    }

    /// The screens are dark: the right finger lets in at once.
    pub fn set_dark(&mut self, dark: bool) {
        self.bio.set_dark(dark);
    }

    /// The screens went on or off. With the screens dark the camera is off, and what is lit again is
    /// the person alone, unless the password has been begun.
    pub fn set_lit(&mut self, lit: bool, now: Duration) {
        if !lit && self.component.get_password().is_empty() && !self.checking {
            self.component.set_unlock_stage(0.0);
            self.wish.take();
        }
        self.component.set_lit(lit);
        self.refresh_player();
        let wanted = self.component.get_unlock_stage() > 0.5;
        self.face.set_lit(&self.component, lit, wanted, now, self.auth_wakeup.clone());
        self.adapter.request_redraw_now();
    }

    /// The way in is open and somebody touched the screen or a key: a look, but not while the
    /// password is typed.
    fn look_for_face(&mut self, now: Duration) {
        if self.open && !self.locked_down && self.component.get_unlock_stage() > 0.5 && self.component.get_password().is_empty() && !self.checking {
            self.face.look(&self.component, now, self.auth_wakeup.clone());
        }
    }

    /// The account name of the picked person.
    fn selected_login(&self) -> Option<String> {
        let a = self.accounts.get(self.selected)?;
        Some(a.login.clone().unwrap_or_else(|| favor_config::users::primary_login(&self.root)))
    }

    /// Listens to the reader for the picked person: only someone with a password has fingers.
    fn follow_bio(&mut self) {
        let who = (self.open && self.needs_password && !self.locked_down && self.component.get_chosen()).then(|| self.selected_login()).flatten();
        self.code.follow(&self.component, &self.root, who.as_deref());
        self.face.follow(&self.component, &self.root, who.clone());
        self.bio.follow(&self.component, &self.root, who, self.auth_wakeup.clone());
    }

    /// "Lockdown" of the power menu (`STRONG_AUTH_REQUIRED_AFTER_USER_LOCKDOWN`): until somebody is
    /// let in by the password, the PIN or the pattern. Without one there is nothing to ask for.
    pub fn lock_down(&mut self) {
        if !self.open || !self.needs_password {
            return;
        }
        self.locked_down = true;
        self.component.set_locked_down(true);
        // Whoever listens now stops at once.
        self.bio.stop(&self.component);
        self.face.stop(&self.component);
        self.follow_bio();
        self.refresh_player();
    }

    /// Nothing of the person's is shown either: no notes, no song.
    pub fn is_locked_down(&self) -> bool {
        self.locked_down
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The middle of the clock from above and the height of its digits.
    pub fn clock_place(&self) -> (f32, f32) {
        {
            let k = crate::elements();
            (self.component.get_clock_y() * k, self.component.get_clock_size() * k)
        }
    }

    /// The first key of the PIN or the first cell of the pattern: its corner and its side.
    #[cfg(test)]
    fn pad_place(&self) -> (f32, f32, f32) {
        (self.component.get_pad_x(), self.component.get_pad_y(), self.component.get_pad_side())
    }

    pub fn needs_password(&self) -> bool {
        self.needs_password
    }

    /// The password is asked for: something to type with is needed.
    pub fn wants_keys(&self) -> bool {
        self.open && self.needs_password && self.component.get_unlock_stage() > 0.5 && self.component.get_chosen() && !self.is_coded()
    }

    /// A PIN or a pattern is asked for now: it brings keys of its own.
    fn is_coded(&self) -> bool {
        self.needs_password && LockCode::way(&self.component) != crate::ui::LockWay::Password
    }

    /// A finger has reached a key of the PIN or a dot of the pattern.
    pub fn take_felt(&self) -> bool {
        self.code.take_felt() | self.felt.replace(false)
    }

    /// Back to the clock, as after a movement down.
    pub fn fold(&mut self) {
        self.wish.take();
        self.component.set_unlock_stage(0.0);
        self.adapter.request_redraw_now();
    }

    /// The camera is wanted, by the power button: the way in opens for it, as from its corner.
    pub fn ask_for_camera(&mut self) {
        *self.wish.borrow_mut() = Some(Wish::Camera);
        self.component.invoke_open_up();
        self.adapter.request_redraw_now();
    }

    /// What is to open now that somebody is let in. Said once.
    pub fn take_wish(&self) -> Option<Wish> {
        self.wish.take()
    }

    /// The program that plays now; none closes the player.
    pub fn set_player(&mut self, player: Option<&crate::tray::Player>) {
        self.player = player.filter(|_| !is_remote()).cloned();
        self.paused = match &self.player {
            Some(p) if !p.playing => self.paused.or(Some(std::time::SystemTime::now())),
            _ => None,
        };
        self.refresh_player();
    }

    /// Shows the player as it is by now; it moves only while somebody can see it.
    fn refresh_player(&mut self) {
        let st = self.component.global::<ShellState>();
        crate::tray::show_player(&st, self.player.as_ref());
        self.component.set_has_player(self.shows_player());
        st.set_player_seen(self.open && self.component.get_lit() && self.component.get_has_player() && self.component.global::<Theme>().get_touch());
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    fn shows_player(&self) -> bool {
        let old = self.paused.is_some_and(|t| t.elapsed().is_ok_and(|d| d > PAUSED_FOR));
        self.player_wanted && self.player.is_some() && !old && !self.locked_down
    }

    /// There is a camera for the shortcut. Asking takes a moment: another thread does, once.
    fn look_for_camera(&mut self) {
        static ASKED: AtomicBool = AtomicBool::new(false);
        if is_remote() {
            return;
        }
        let has = CAMERA.get().copied();
        if let Some(has) = has.filter(|h| *h != self.component.get_has_camera()) {
            self.component.set_has_camera(has);
            self.adapter.request_redraw_now();
        }
        let Some(wakeup) = self.auth_wakeup.clone().filter(|_| has.is_none()) else { return };
        if !ASKED.swap(true, Ordering::Relaxed) {
            std::thread::spawn(move || {
                let _ = CAMERA.set(favor_bio::face::has_camera());
                wakeup();
            });
        }
    }

    /// Used with a finger, and the height the keyboard on the screen takes.
    pub fn set_touch(&mut self, finger: bool, keyboard: f32) {
        let keyboard = keyboard / crate::elements();
        if self.component.get_finger() != finger || self.component.get_keyboard() != keyboard {
            self.component.set_finger(finger);
            self.component.set_keyboard(keyboard);
            self.adapter.request_redraw_now();
        }
    }

    pub fn unlock_stage(&self) -> f32 {
        self.component.get_unlock_stage()
    }

    pub fn is_checking(&self) -> bool {
        self.checking
    }

    pub fn is_wrong(&self) -> bool {
        self.component.get_wrong()
    }

    pub fn failed_attempts(&self) -> u32 {
        self.throttle.failed_attempts()
    }

    pub fn lockout_remaining_secs(&mut self, now: Duration) -> u32 {
        self.throttle.remaining_secs(now)
    }

    pub fn next_lockout_tick_delay(&mut self, now: Duration) -> Option<Duration> {
        if !self.open {
            return None;
        }
        self.throttle.next_tick_delay(now)
    }

    pub fn physical_size(&self) -> (u32, u32) {
        self.adapter.physical_size()
    }

    pub fn resize(&mut self, output_w: u32, output_h: u32, scale: f32) -> bool {
        let output_w = output_w.max(1);
        let output_h = output_h.max(1);
        let scale = sanitize_scale(scale);
        let changed = self
            .adapter
            .set_logical_size_and_scale(output_w, output_h, scale);
        self.output_w = output_w;
        self.output_h = output_h;
        self.scale = self.adapter.scale_factor();
        changed
    }

    /// Applies dark mode, accent colour, and animation settings through the shared helper.
    pub fn apply_theme(&mut self, theme: crate::ShellTheme) -> bool {
        self.animations_enabled = theme.animations;
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme.scaled_whole());
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// Current `Theme.accent` colour applied to this layer as `[r, g, b]`.
    pub fn theme_accent_rgb(&self) -> [u8; 3] {
        crate::theme_accent_rgb(&self.component.global::<Theme>())
    }

    pub fn apply_settings(&mut self, settings: &Settings, favor_root: &Path) {
        favor_ui::apply_language(&settings.locale.language);
        self.animations_enabled = settings.appearance.animations;
        let corner = |s: LockShortcut| if is_remote() { 0 } else { s.index() };
        self.component.set_left_corner(corner(settings.desktop.lock_left));
        self.component.set_right_corner(corner(settings.desktop.lock_right));
        self.player_wanted = settings.desktop.lock_player;
        self.component.set_taps_twice(settings.desktop.tablet_mode && settings.wake.desktop_tap != favor_config::wake::DesktopTap::Nothing);

        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings).scaled_whole(),
        );

        let (accounts, current) = lock_accounts(settings, favor_root);
        self.account_avatars = accounts
            .iter()
            .map(|a| a.avatar_path.as_deref().and_then(load_avatar_from_path))
            .collect();
        if accounts != self.accounts || current != self.current {
            // Everyone picks themselves from the cards; a single person is picked already.
            self.component.set_picker(true);
            self.component.set_chosen(self.signed_in || accounts.len() <= 1);
            self.accounts = accounts;
            self.current = current;
            self.selected = current;
        }
        self.show_selected();
        self.refresh_player();
        self.follow_bio();
        self.update_clock(settings);
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    /// Shows the picked person's name, picture and password field.
    fn show_selected(&mut self) {
        let Some(a) = self.accounts.get(self.selected).cloned() else { return };
        if self.component.get_user_name().as_str() != a.name {
            self.component.set_user_name(SharedString::from(a.name.as_str()));
        }
        let still = self.account_avatars.get(self.selected).and_then(|o| o.clone());
        self.component.set_avatar(still.unwrap_or_default());
        self.component.set_live_avatar(a.live.clamp(-1, 9));
        let rows: Vec<LockUser> = self
            .accounts
            .iter()
            .enumerate()
            .map(|(i, a)| LockUser {
                name: a.name.as_str().into(),
                initial: a.name.trim().chars().next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_else(|| "?".into()).into(),
                avatar: self.account_avatars.get(i).and_then(|o| o.clone()).unwrap_or_default(),
                live: a.live.clamp(-1, 9),
                selected: i == self.selected,
                signed: a.signed,
            })
            .collect();
        self.component.set_users(slint::ModelRc::new(slint::VecModel::from(rows)));
        self.stored_hash = a.hash;
        self.needs_password = self.stored_hash.is_some();
        if self.component.get_needs_password() != self.needs_password {
            self.component.set_needs_password(self.needs_password);
        }
    }

    /// The person whose session the lock screen unlocks into (a different one restarts the session).
    fn unlocked_action(&self) -> LockAction {
        if self.selected == self.current {
            LockAction::Unlocked
        } else {
            LockAction::SwitchUser(self.accounts.get(self.selected).and_then(|a| a.login.clone()))
        }
    }

    pub fn reload_password_hash(&mut self, favor_root: &Path) {
        self.stored_hash = load_password_hash(favor_root);
        self.needs_password = self.stored_hash.is_some();
        if self.component.get_needs_password() != self.needs_password {
            self.component.set_needs_password(self.needs_password);
        }
    }

    pub fn apply_system_status(&mut self, status: &SystemStatus) -> bool {
        let st = self.component.global::<ShellState>();
        let mut changed = apply_system_status_to_shell_state(&st, status);
        let bat = status.battery.map(|b| i32::from(b.min(100))).unwrap_or(-1);
        let torch = status.torch.is_some() && !is_remote();
        if self.component.get_has_torch() != torch {
            self.component.set_has_torch(torch);
            changed = true;
        }
        let silent = status.ring == favor_config::Ring::Silent;
        if (self.component.get_dnd(), self.component.get_silent()) != (status.dnd, silent) {
            self.component.set_dnd(status.dnd);
            self.component.set_silent(silent);
            changed = true;
        }
        if self.component.get_battery() != bat {
            self.component.set_battery(bat);
            changed = true;
        }
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    pub fn update_layout(&mut self, layout_short: &str) -> bool {
        let upper = layout_short.to_ascii_uppercase();
        let st = self.component.global::<ShellState>();
        if st.get_layout().as_str() != upper {
            st.set_layout(SharedString::from(upper));
            if self.open {
                self.adapter.request_redraw_now();
            }
            true
        } else {
            false
        }
    }

    pub fn update_clock(&mut self, settings: &Settings) -> bool {
        let dt = clock::now(&settings.locale.timezone);
        let time_str = clock::time_text(&dt, settings.panel.clock_24h, false);
        // "Вторник, 8 декабря": capitalised, as on the macOS lock screen.
        let date_str = {
            let d = clock::long_date(&dt, &settings.locale.language);
            let mut c = d.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        };
        let mut changed = false;
        if self.component.get_has_player() && !self.shows_player() {
            self.refresh_player();
        }
        if self.component.get_clock().as_str() != time_str {
            let (glyphs, suffix) = clock_glyphs(&time_str);
            self.glyphs.set_glyphs(&glyphs);
            self.component.set_clock_suffix(SharedString::from(suffix));
            self.component.set_clock(SharedString::from(time_str));
            changed = true;
        }
        if self.component.get_long_date().as_str() != date_str {
            self.component.set_long_date(SharedString::from(date_str));
            changed = true;
        }
        if changed && self.open {
            self.adapter.request_redraw_now();
        }
        changed
    }

    /// How many programs' notes fit between the clock and the person.
    fn notes_room(&self) -> usize {
        let h = self.output_h as f32 / crate::elements();
        let w = self.output_w as f32 / crate::elements();
        let touch = self.component.global::<Theme>().get_touch();
        // With a note on the screen the clock is small (`clock-small`), but not beside the person.
        let aside = h < 520.0 && w > h * 1.4;
        let clock = if touch && !aside { 86.0 } else { (h * 0.19).clamp(88.0, 196.0) };
        let room = h - 196.0 - (h * 0.12).max(96.0) - (h * 0.07 + 30.0 + clock * 1.16);
        let player = if touch && self.component.get_has_player() { if room < 176.0 { 136.0 } else { 184.0 } } else { 0.0 };
        (((room - player) / if touch { 72.0 } else { 62.0 }) as usize).min(5)
    }

    /// The notes that came while the screen is locked, oldest first; `full` shows their text.
    pub fn set_notes(&mut self, notes: &[&NotifyNote], full: bool, clock_24h: bool, favor_root: &Path) {
        // One row for a program: its newest note and how many more there are.
        let mut rows: Vec<(String, &NotifyNote, i32)> = Vec::new();
        for n in notes.iter().rev() {
            match rows.iter_mut().find(|(app, _, _)| *app == n.app) {
                Some(row) => row.2 += 1,
                None => rows.push((n.app.clone(), n, 0)),
            }
        }
        let all = rows.len();
        let room = self.notes_room();
        rows.truncate(if all > room { room.saturating_sub(1) } else { all });
        let dirs = if rows.is_empty() { Vec::new() } else { crate::apps::data_dirs(&favor_root.join("flatpak")) };
        let mut cache = HashMap::new();
        let icons = self.component.global::<Icons>();
        self.component.set_notes_more(if rows.is_empty() { 0 } else { (all - rows.len()) as i32 });
        *self.note_ids.borrow_mut() = rows.iter().map(|r| r.1.id).collect();
        let keys: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
        for i in (0..self.note_keys.len()).rev().filter(|&i| !keys.contains(&self.note_keys[i])).collect::<Vec<_>>() {
            self.note_keys.remove(i);
            self.notes.remove(i);
        }
        for (i, (app, note, more)) in rows.into_iter().enumerate() {
            let mut notice = crate::control::build_slint_notice(note, &dirs, &mut cache, &icons, clock_24h);
            // A person waits for an answer to it: it says what it wants with short notes too.
            let full = full || (note.urgency == 2 && note.desktop == "favor-support");
            if !full {
                notice.title = app.as_str().into();
                notice.body = favor_config::tr!("Новых уведомлений: {}", "New notifications: {}", "Нових сповіщень: {}", more + 1).into();
                notice.picture = Image::default();
            }
            let row = LockNote { notice, more: if full { more } else { 0 } };
            // Rows keep their elements: only a program that was not there comes in.
            if self.note_keys.get(i) == Some(&app) {
                slint::Model::set_row_data(&*self.notes, i, row);
                continue;
            }
            if let Some(at) = self.note_keys.iter().position(|k| *k == app) {
                self.note_keys.remove(at);
                self.notes.remove(at);
            }
            self.note_keys.insert(i, app);
            self.notes.insert(i, row);
        }
        if self.open {
            self.adapter.request_redraw_now();
        }
    }

    /// Titles and texts of the notes on the screen.
    pub fn shown_notes(&self) -> Vec<(String, String)> {
        slint::Model::iter(&*self.notes).map(|n| (n.notice.title.to_string(), n.notice.body.to_string())).collect()
    }

    /// Whether the session was signed into already (then only the current person is shown).
    pub fn set_signed_in(&mut self, signed_in: bool) {
        self.signed_in = signed_in;
    }

    /// Activates the lock screen, refreshing password config, clock, and lockout display.
    pub fn open(&mut self, favor_root: &Path, settings: &Settings, now: Duration) {
        self.open = true;
        self.wish.take();
        self.component.set_lit(true);
        self.refresh_player();
        self.by_finger = false;
        self.checking = false;
        self.auth_seq = self.auth_seq.wrapping_add(1);
        self.auth_rx = None;
        self.shake_start = None;
        self.root = favor_root.to_path_buf();
        self.bio.stop(&self.component);
        self.face.stop(&self.component);
        self.actions.borrow_mut().clear();
        *self.pending_submit.borrow_mut() = None;
        self.pending_wake.set(false);

        self.apply_settings(settings, favor_root);
        self.component.set_chosen(self.signed_in || self.accounts.len() <= 1);
        if self.selected != self.current {
            self.selected = self.current;
            self.show_selected();
        }
        self.follow_bio();
        self.code.start(&self.component);
        self.component.invoke_clear_password();
        self.component.set_checking(false);
        self.component.set_wrong(false);
        self.component.set_shake_x(0.0);
        self.component.set_unlock_stage(0.0);
        let rem = self.throttle.remaining_secs(now) as i32;
        self.component.set_lockout_seconds(rem);
        self.adapter.request_redraw_now();
    }

    /// Closes the lock screen and clears any sensitive text.
    pub fn close(&mut self) {
        if self.open {
            self.open = false;
            self.locked_down = false;
            self.component.set_locked_down(false);
            self.bio.stop(&self.component);
            self.face.stop(&self.component);
            self.checking = false;
            self.auth_seq = self.auth_seq.wrapping_add(1);
            self.auth_rx = None;
            self.shake_start = None;
            self.code.start(&self.component);
            self.component.invoke_clear_password();
            self.component.set_checking(false);
            self.component.set_wrong(false);
            self.component.set_shake_x(0.0);
            self.component.set_unlock_stage(0.0);
            self.on_pointer_leave();
            self.actions.borrow_mut().clear();
            *self.pending_submit.borrow_mut() = None;
            self.pending_wake.set(false);
        }
    }

    /// Submits `password` for verification in a background thread.
    pub fn submit_password(&mut self, password: String, now: Duration) {
        self.submit(password, false, now);
    }

    fn submit(&mut self, password: String, is_code: bool, now: Duration) {
        if !self.open || self.checking {
            return;
        }
        let rem = self.throttle.remaining_secs(now) as i32;
        if rem > 0 {
            self.component.set_lockout_seconds(rem);
            self.adapter.request_redraw_now();
            return;
        }
        let Some(hash) = self.stored_hash.clone() else {
            if std::env::var_os("FAVOR_REMOTE_GREETER").is_some() {
                // Remote sign-in: an account without a password is never let in.
                self.handle_auth_result(false, now);
                return;
            }
            self.throttle.record_success();
            let a = self.unlocked_action();
            self.actions.borrow_mut().push(a);
            return;
        };

        let check = Check { root: self.root.clone(), login: self.selected_login(), hash, is_code };
        self.auth_seq = self.auth_seq.wrapping_add(1);
        let seq = self.auth_seq;
        let (tx, rx) = mpsc::channel();
        self.auth_rx = Some(rx);
        self.checking = true;
        self.component.set_checking(true);
        self.component.set_wrong(false);
        self.component.set_lockout_seconds(0);
        self.adapter.request_redraw_now();

        let wakeup = self.auth_wakeup.clone();
        let pw_bg = password.clone();
        let check_bg = check.clone();
        let spawn_res = std::thread::Builder::new()
            .name("favor-lock-auth".to_string())
            .spawn(move || {
                let ok = check_bg.passes(&pw_bg);
                let _ = tx.send((seq, ok));
                if let Some(cb) = wakeup {
                    cb();
                }
            });
        if spawn_res.is_err() {
            // Fallback inline verification if thread spawn fails under extreme resource limits.
            let ok = check.passes(&password);
            self.checking = false;
            self.auth_rx = None;
            self.handle_auth_result(ok, now);
        }
    }

    fn handle_auth_result(&mut self, valid: bool, now: Duration) {
        self.checking = false;
        self.component.set_checking(false);
        self.code.clear(&self.component);
        if !valid {
            // It may have been the last try with a code.
            let login = self.selected_login();
            self.code.follow(&self.component, &self.root, login.as_deref());
        }
        if valid {
            self.throttle.record_success();
            self.component.set_wrong(false);
            self.component.set_lockout_seconds(0);
            self.component.invoke_clear_password();
            self.shake_start = None;
            self.component.set_shake_x(0.0);
            let a = self.unlocked_action();
            self.actions.borrow_mut().push(a);
        } else {
            let locked_out = self.throttle.record_failure(now);
            let rem = self.throttle.remaining_secs(now) as i32;
            self.component.invoke_clear_password();
            self.component.set_wrong(true);
            self.component.set_lockout_seconds(rem);
            if self.animations_enabled {
                self.shake_start = Some(now);
            } else {
                self.shake_start = None;
                self.component.set_shake_x(0.0);
            }
            if !locked_out {
                self.component.invoke_focus_password();
            }
        }
        self.adapter.request_redraw_now();
    }

    /// Advances background auth result handling, shake animation, and lockout countdown.
    /// Returns `true` if visual state changed.
    pub fn tick(&mut self, now: Duration) -> bool {
        if !self.open {
            return false;
        }
        let mut changed = !self.actions.borrow().is_empty();
        self.look_for_camera();
        // The way in was closed again: the camera is not wanted any more.
        if self.component.get_unlock_stage() < 0.5 && !self.pending_wake.get() && self.actions.borrow().is_empty() {
            self.wish.take();
        }
        // A shortcut was held long enough: the way in opens without the finger being lifted.
        if self.pending_wake.get() {
            self.drain_internal_callbacks(now);
            changed = true;
        }

        // 1. Poll background password check result.
        let mut completed: Option<bool> = None;
        if let Some(ref rx) = self.auth_rx {
            match rx.try_recv() {
                Ok((seq, ok)) if seq == self.auth_seq => {
                    completed = Some(ok);
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    completed = Some(false);
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(ok) = completed {
            self.auth_rx = None;
            self.handle_auth_result(ok, now);
            changed = true;
        }
        let (moved, let_in) = self.bio.tick(&self.component, now, self.animations_enabled);
        if moved {
            self.adapter.request_redraw_now();
            changed = true;
        }
        let (seen, known, used_up) = self.face.tick(&self.component, now, self.animations_enabled);
        if seen {
            self.adapter.request_redraw_now();
            changed = true;
        }
        if used_up {
            // The tries are shared: the finger is not enough any more either.
            self.bio.stop(&self.component);
            self.follow_bio();
        }
        if (let_in || known) && self.needs_password && !self.locked_down {
            self.by_finger = let_in;
            self.throttle.record_success();
            let a = self.unlocked_action();
            self.actions.borrow_mut().push(a);
            changed = true;
        }

        // 2. Update lockout countdown.
        let prev_lockout = self.component.get_lockout_seconds();
        let rem = self.throttle.remaining_secs(now) as i32;
        if rem != prev_lockout {
            self.component.set_lockout_seconds(rem);
            if rem == 0 {
                self.component.set_wrong(false);
                if self.component.get_unlock_stage() > 0.5 && self.needs_password {
                    self.component.invoke_focus_password();
                }
            }
            self.adapter.request_redraw_now();
            changed = true;
        }

        // 3. Advance horizontal shake animation after a wrong password.
        if let Some(start) = self.shake_start {
            let elapsed = now.saturating_sub(start);
            if elapsed >= SHAKE_DURATION {
                self.shake_start = None;
                if self.component.get_shake_x().abs() > 0.01 {
                    self.component.set_shake_x(0.0);
                    self.adapter.request_redraw_now();
                    changed = true;
                }
            } else {
                let t = elapsed.as_secs_f32() / SHAKE_DURATION.as_secs_f32();
                let damping = (-t * 4.5).exp();
                let offset = SHAKE_AMPLITUDE_PX * damping * (t * std::f32::consts::TAU * 3.5).sin();
                self.component.set_shake_x(offset);
                self.adapter.request_redraw_now();
                changed = true;
            }
        }

        changed
    }

    pub fn on_pointer_motion(&self, local_x: f32, local_y: f32) {
        if !self.open {
            return;
        }
        let pos = LogicalPosition::new(local_x, local_y);
        self.last_pointer.set(pos);
        self.pointer_inside.set(true);
        let _ = self
            .adapter
            .dispatch_event(WindowEvent::PointerMoved { position: pos });
    }

    pub fn on_pointer_leave(&self) {
        if self.pointer_inside.replace(false) {
            let _ = self.adapter.dispatch_event(WindowEvent::PointerExited);
        }
    }

    pub fn on_pointer_button(&mut self, evdev_button: u32, pressed: bool, now: Duration) {
        if !self.open {
            return;
        }
        let position = self.last_pointer.get();
        let button = evdev_button_to_slint(evdev_button);
        let event = if pressed {
            WindowEvent::PointerPressed { position, button }
        } else {
            WindowEvent::PointerReleased { position, button }
        };
        let _ = self.adapter.dispatch_event(event);
        self.drain_internal_callbacks(now);
        // Another person may have been picked, or nobody again.
        self.follow_bio();
        // Let go as well: that is when a movement up opens the way in.
        self.look_for_face(now);
    }

    /// Handles a key event exclusively routed to the lock screen.
    pub fn on_key(&mut self, keysym: u32, utf8: Option<&str>, pressed: bool, now: Duration) {
        self.key(keysym, utf8, pressed, now);
        if pressed && !is_modifier_or_lock_keysym(keysym) {
            self.look_for_face(now);
        }
    }

    fn key(&mut self, keysym: u32, utf8: Option<&str>, pressed: bool, now: Duration) {
        if !self.open {
            return;
        }
        if is_modifier_or_lock_keysym(keysym) {
            return;
        }

        if !pressed {
            if self.needs_password {
                if let Some(text) = xkb_keysym_to_slint_text(keysym, utf8) {
                    let _ = self
                        .adapter
                        .dispatch_event(WindowEvent::KeyReleased { text });
                }
            }
            return;
        }

        // Passwordless mode: any non-modifier keypress unlocks immediately.
        if !self.needs_password {
            let a = self.unlocked_action();
            self.actions.borrow_mut().push(a);
            return;
        }

        // Digits go to the PIN, on the clock too; letters mean the password.
        if keysym != 0xff1b && self.is_coded() {
            self.component.set_unlock_stage(1.0);
            self.adapter.request_redraw_now();
            if LockCode::way(&self.component) == crate::ui::LockWay::Pin && self.code.press(keysym) {
                self.take_code(now);
                return;
            }
            if utf8.is_none_or(|s| s.trim().is_empty() || s.chars().any(char::is_control)) {
                return;
            }
            self.component.global::<crate::ui::LockCode>().set_by_password(true);
            self.code.clear(&self.component);
        }

        // Escape clears typed password or slides the login box back down to the clock view.
        if keysym == 0xff1b {
            if !self.component.get_password().is_empty() {
                self.component.invoke_clear_password();
                self.component.set_wrong(false);
                self.adapter.request_redraw_now();
            } else if self.component.get_unlock_stage() > 0.5 {
                self.component.set_unlock_stage(0.0);
                self.component.set_wrong(false);
                self.adapter.request_redraw_now();
            }
            return;
        }

        // First keypress reveals the password field (slide-up animation) and focuses it.
        if self.component.get_unlock_stage() < 0.5 {
            self.component.set_unlock_stage(1.0);
            self.component.invoke_focus_password();
            self.adapter.request_redraw_now();
            // If the user started typing their password immediately, don't drop the first char.
            let is_printable = utf8.is_some_and(|s| {
                !s.is_empty() && !s.chars().all(|c| c.is_control() || c == ' ')
            });
            if is_printable && self.throttle.remaining_secs(now) == 0 && !self.checking {
                if let Some(text) = xkb_keysym_to_slint_text(keysym, utf8) {
                    let _ = self
                        .adapter
                        .dispatch_event(WindowEvent::KeyPressed { text });
                }
            }
            return;
        }

        if self.checking || self.throttle.remaining_secs(now) > 0 {
            return;
        }

        // Clear previous error styling once the user starts typing a new attempt.
        if self.component.get_wrong() && keysym != 0xff0d && keysym != 0xff8d {
            self.component.set_wrong(false);
            self.adapter.request_redraw_now();
        }

        self.component.invoke_focus_password();
        if let Some(text) = xkb_keysym_to_slint_text(keysym, utf8) {
            let _ = self
                .adapter
                .dispatch_event(WindowEvent::KeyPressed { text });
        }
        self.drain_internal_callbacks(now);
    }

    /// What was pressed or drawn for a code.
    fn take_code(&mut self, now: Duration) {
        if self.checking || self.throttle.remaining_secs(now) > 0 {
            self.code.clear(&self.component);
            return;
        }
        if self.component.get_wrong() && self.code.is_waiting() {
            self.component.set_wrong(false);
        }
        if let Some(typed) = self.code.take(&self.component) {
            self.submit(typed, true, now);
        }
        self.adapter.request_redraw_now();
    }

    fn drain_internal_callbacks(&mut self, now: Duration) {
        if self.is_coded() {
            self.take_code(now);
        }
        let pick = self.pending_pick.replace(-1);
        if pick >= 0 && (pick as usize) < self.accounts.len() && !self.checking {
            self.selected = pick as usize;
            self.show_selected();
            self.component.invoke_clear_password();
            self.component.set_wrong(false);
            self.component.set_unlock_stage(1.0);
            if self.needs_password {
                self.component.invoke_focus_password();
            }
            self.adapter.request_redraw_now();
            return;
        }
        if self.pending_wake.replace(false) {
            if !self.needs_password {
                let a = self.unlocked_action();
                self.actions.borrow_mut().push(a);
                return;
            }
            self.component.set_unlock_stage(1.0);
            self.component.invoke_focus_password();
            self.adapter.request_redraw_now();
        }
        let submitted = self.pending_submit.borrow_mut().take();
        if let Some(pw) = submitted {
            self.submit_password(pw, now);
        }
    }

    pub fn take_actions(&self) -> Vec<LockAction> {
        std::mem::take(&mut *self.actions.borrow_mut())
    }

    pub fn needs_redraw(&self) -> bool {
        self.open && (self.adapter.needs_redraw() || self.pending_wake.get() || !self.actions.borrow().is_empty() || self.shake_start.is_some() || self.bio.is_letting_in() || self.face.is_letting_in())
    }

    pub fn has_active_animations(&self) -> bool {
        self.open && (self.adapter.has_active_animations() || self.shake_start.is_some() || self.bio.is_letting_in() || self.face.is_letting_in())
    }

    pub fn force_redraw(&self) {
        self.adapter.request_redraw_now();
    }

    pub fn gl_layer(&self) -> Option<&Rc<GlLayer>> {
        self.adapter.gl_layer()
    }

    pub fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
        if !self.open {
            return Ok(None);
        }
        self.adapter.render_gl_if_needed()
    }

    pub fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        if !self.open {
            return None;
        }
        let (phys_w, phys_h) = self.adapter.physical_size();
        let pixel_count = (phys_w as usize).saturating_mul(phys_h as usize);
        if self.sw_buf.len() != pixel_count {
            self.sw_buf.clear();
            self.sw_buf
                .resize(pixel_count, PremultipliedRgbaColor::default());
        }
        let damage = self
            .adapter
            .render_software_if_needed(&mut self.sw_buf, phys_w as usize)?;

        self.sw_rgba.clear();
        self.sw_rgba.reserve(pixel_count * 4);
        for px in &self.sw_buf {
            self.sw_rgba.push(px.red);
            self.sw_rgba.push(px.green);
            self.sw_rgba.push(px.blue);
            self.sw_rgba.push(px.alpha);
        }
        Some(SoftwareFrame {
            width: phys_w,
            height: phys_h,
            rgba: &self.sw_rgba,
            damage,
        })
    }
}

fn is_modifier_or_lock_keysym(keysym: u32) -> bool {
    matches!(
        keysym,
        0xffe1..=0xffee // Shift, Control, Caps_Lock, Shift_Lock, Meta, Alt, Super, Hyper
            | 0xff7f    // Num_Lock
            | 0xff14    // Scroll_Lock
            | 0xff7e    // Mode_switch
            | 0xfe01..=0xfe13 // ISO_Lock, ISO_Level*, ISO_Next_Group, etc.
    )
}

fn load_avatar_from_path(path: &Path) -> Option<Image> {
    let bytes = fs::read(path).ok()?;
    let dyn_img = image::load_from_memory(&bytes).ok()?;
    let rgba = dyn_img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let _ = Rgb8Pixel::new(0, 0, 0);
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), w, h);
    Some(Image::from_rgba8(buf))
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.1 {
        scale.clamp(0.5, 4.0)
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_glyphs_split_digits_and_suffix() {
        assert_eq!(clock_glyphs("14:05"), (vec!["1".into(), "4".into(), ":".into(), "0".into(), "5".into()], String::new()));
        assert_eq!(clock_glyphs("2:05 PM").1, "PM");
        assert_eq!(clock_glyphs("2:05 PM").0.len(), 4);
        let m = GlyphModel::new();
        m.set_glyphs(&clock_glyphs("14:05").0);
        m.set_glyphs(&clock_glyphs("14:06").0);
        use slint::Model;
        assert_eq!(m.0.row_data(4).unwrap(), "6");
        assert_eq!(m.0.row_count(), 5);
    }

    #[test]
    fn throttle_pauses_30_seconds_after_five_failures() {
        let mut t = LockThrottle::new();
        let t0 = Duration::from_secs(100);
        for i in 0..4 {
            assert!(!t.record_failure(t0 + Duration::from_secs(i)));
            assert!(!t.is_locked_out(t0 + Duration::from_secs(i)));
            assert_eq!(t.remaining_secs(t0 + Duration::from_secs(i)), 0);
        }
        // 5th consecutive failure triggers 30s lockout.
        let t5 = t0 + Duration::from_secs(4);
        assert!(t.record_failure(t5));
        assert!(t.is_locked_out(t5));
        assert_eq!(t.remaining_secs(t5), 30);
        assert_eq!(t.remaining_secs(t5 + Duration::from_secs(10)), 20);
        assert_eq!(t.remaining_secs(t5 + Duration::from_millis(29_100)), 1);

        // Once 30s elapses, lockout clears and counter resets.
        assert!(!t.is_locked_out(t5 + Duration::from_secs(30)));
        assert_eq!(t.remaining_secs(t5 + Duration::from_secs(30)), 0);
        assert_eq!(t.failed_attempts(), 0);
    }

    #[test]
    fn loads_password_hash_and_evaluates_auto_login_policy() {
        let dir = std::env::temp_dir().join(format!("favor-lock-cfg-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("system")).expect("create system dir");

        let mut settings = Settings::default();
        settings.session.auto_login = false;

        // No install config -> no password -> desktop immediately.
        assert_eq!(load_password_hash(&dir), None);
        assert!(!should_lock_on_startup(&settings, &dir));

        // Empty password_hash -> no password -> desktop immediately.
        fs::write(
            install_config_path(&dir),
            "user = \"Alex\"\npassword_hash = \"\"\n",
        )
        .expect("write empty hash");
        assert_eq!(load_password_hash(&dir), None);
        assert!(!should_lock_on_startup(&settings, &dir));

        // Non-empty password_hash + auto_login=false -> start on lock/login screen.
        let hash = favor_install::auth::hash_password("Secret123");
        fs::write(
            install_config_path(&dir),
            format!("user = \"Alex\"\npassword_hash = \"{hash}\"\n\n[storage]\nraid_level = \"Single\"\n"),
        )
        .expect("write hash");
        assert_eq!(load_password_hash(&dir).as_deref(), Some(hash.as_str()));
        assert!(should_lock_on_startup(&settings, &dir));

        // Non-empty password_hash + auto_login=true -> skip login screen on startup.
        settings.session.auto_login = true;
        assert!(!should_lock_on_startup(&settings, &dir));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_layer_background_auth_lockout_and_passwordless_unlock() {
        let dir = std::env::temp_dir().join(format!("favor-lock-layer-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("system")).expect("create system dir");

        let mut settings = Settings::default();
        settings.appearance.animations = false;

        // 1. Passwordless mode: any key unlocks immediately.
        let mut layer =
            LockScreenLayer::new_software(1280, 720, 1.0, &dir, &settings).expect("create lock");
        layer.open(&dir, &settings, Duration::from_secs(10));
        assert!(layer.is_open());
        assert!(!layer.needs_password());
        layer.on_key(0x0061, Some("a"), true, Duration::from_secs(10));
        assert_eq!(layer.take_actions(), vec![LockAction::Unlocked]);
        layer.close();

        // 2. Password mode: wrong attempts increment & lock out after 5, valid password unlocks.
        let hash = favor_install::auth::hash_password("Pass2026!");
        fs::write(
            install_config_path(&dir),
            format!("user = \"Tester\"\npassword_hash = \"{hash}\"\n"),
        )
        .expect("write install toml");

        let base = Duration::from_secs(50);
        layer.open(&dir, &settings, base);
        assert!(layer.needs_password());
        assert_eq!(layer.unlock_stage(), 0.0);

        // First keypress transitions unlock_stage -> 1.0 (does not unlock yet).
        layer.on_key(0x0020, Some(" "), true, base);
        assert!(layer.unlock_stage() > 0.9);
        assert!(layer.take_actions().is_empty());

        for attempt in 0..5u64 {
            let now = base + Duration::from_secs(attempt);
            layer.submit_password("WrongPass".to_string(), now);
            assert!(layer.is_checking());
            for _ in 0..200 {
                if layer.tick(now) && !layer.is_checking() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(!layer.is_checking());
            assert!(layer.is_wrong());
            assert!(layer.take_actions().is_empty());
        }

        // Now locked out for 30 s — even the correct password is ignored during lockout.
        let during = base + Duration::from_secs(10);
        assert!(layer.lockout_remaining_secs(during) >= 20);
        layer.submit_password("Pass2026!".to_string(), during);
        assert!(!layer.is_checking());
        assert!(layer.take_actions().is_empty());

        // After 30 s expires, the correct password succeeds in background thread.
        let after = base + Duration::from_secs(40);
        layer.tick(after);
        assert_eq!(layer.lockout_remaining_secs(after), 0);
        layer.submit_password("Pass2026!".to_string(), after);
        for _ in 0..200 {
            if layer.tick(after) && !layer.is_checking() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(layer.take_actions(), vec![LockAction::Unlocked]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_accounts_reads_display_name_and_per_user_avatars() {
        let dir = std::env::temp_dir().join(format!("favor-lock-avatars-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("system")).expect("system");
        fs::write(
            install_config_path(&dir),
            "user = \"alex\"\ndisplay_name = \"Алексей\"\n",
        )
        .expect("install toml");

        // Primary user has legacy avatar; anna has her own per-user avatar; ivan has none.
        let primary_av = dir.join("system").join("avatar.png");
        fs::write(&primary_av, b"primary").expect("primary av");
        let anna_av = favor_config::users::user_avatar_path(&dir, "anna");
        fs::create_dir_all(anna_av.parent().expect("parent")).expect("anna dir");
        fs::write(&anna_av, b"anna").expect("anna av");

        favor_config::users::save(
            &dir,
            &[
                favor_config::users::Account {
                    login: "anna".into(),
                    name: "Анна".into(),
                    uid: 1001,
                    admin: true,
                    password_hash: String::new(),
                    linux_hash: String::new(),
                    live_avatar: -1,
                    avatar: anna_av.to_string_lossy().into_owned(),
                    home_dir: "Анна".into(),
                },
                favor_config::users::Account {
                    login: "ivan".into(),
                    name: "Иван".into(),
                    uid: 1002,
                    admin: false,
                    password_hash: String::new(),
                    linux_hash: String::new(),
                    live_avatar: -1,
                    avatar: String::new(),
                    home_dir: "Иван".into(),
                },
            ],
        )
        .expect("save users");

        let mut settings = Settings::default();
        settings.session.user_name = String::new();
        settings.session.live_avatar = -1;

        let (accounts, cur) = lock_accounts(&settings, &dir);
        assert_eq!(cur, 0);
        assert_eq!(accounts.len(), 3);
        assert_eq!(accounts[0].name, "Алексей");
        assert_eq!(accounts[0].avatar_path.as_deref(), Some(primary_av.as_path()));
        assert_eq!(accounts[1].name, "Анна");
        assert_eq!(accounts[1].avatar_path.as_deref(), Some(anna_av.as_path()));
        // Ivan must NOT inherit the primary user's legacy system/avatar.png.
        assert_eq!(accounts[2].name, "Иван");
        assert_eq!(accounts[2].avatar_path, None);

        let _ = fs::remove_dir_all(&dir);
    }

    /// A lock screen of someone with a password and a finger, and what the reader says.
    fn with_finger(dir: &Path, w: u32, h: u32, settings: &Settings) -> (LockScreenLayer, mpsc::Sender<favor_bio::Event>) {
        let _ = fs::remove_dir_all(dir);
        fs::create_dir_all(dir.join("system")).unwrap();
        let hash = favor_install::auth::hash_password("Pass2026!");
        fs::write(install_config_path(dir), format!("user = \"anna\"\ndisplay_name = \"Анна\"\npassword_hash = \"{hash}\"\n")).unwrap();
        let mut layer = LockScreenLayer::new_software(w, h, 1.0, dir, settings).unwrap();
        layer.open(dir, settings, Duration::ZERO);
        let tx = layer.bio.pretend();
        (layer, tx)
    }

    #[test]
    fn a_finger_unlocks_and_never_after_the_lock_is_gone() {
        use favor_bio::Event;
        let dir = std::env::temp_dir().join(format!("favor-lock-finger-test-{}", std::process::id()));
        let settings = Settings::default();
        let at = Duration::from_millis;
        let (mut layer, tx) = with_finger(&dir, 1280, 720, &settings);
        for e in [Event::Waiting, Event::Reading, Event::Wrong] {
            tx.send(e).unwrap();
        }
        assert!(layer.tick(at(0)));
        assert_eq!(layer.finger_look(), crate::lock_bio::FingerLook::Wrong);
        assert!(layer.take_actions().is_empty());
        tx.send(Event::Right).unwrap();
        layer.tick(at(100));
        assert!(layer.take_actions().is_empty(), "the tick is seen first");
        assert!(layer.has_active_animations());
        layer.tick(at(400));
        assert_eq!(layer.take_actions(), [LockAction::Unlocked]);
        assert!(layer.take_by_finger() && !layer.take_by_finger());
        layer.tick(at(500));
        assert!(layer.take_actions().is_empty());

        // With the screens dark there is nothing to show.
        let tx = layer.bio.pretend();
        layer.set_dark(true);
        tx.send(Event::Right).unwrap();
        layer.tick(at(600));
        assert_eq!(layer.take_actions(), [LockAction::Unlocked]);

        // The lock went away meanwhile: a late finger opens nothing.
        let tx = layer.bio.pretend();
        layer.close();
        assert!(tx.send(Event::Right).is_err());
        layer.open(&dir, &settings, at(700));
        layer.tick(at(800));
        assert!(layer.take_actions().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_down_only_the_password_lets_in() {
        use favor_bio::Event;
        let dir = std::env::temp_dir().join(format!("favor-lock-down-test-{}", std::process::id()));
        let settings = Settings::default();
        let at = Duration::from_millis;
        let (mut layer, tx) = with_finger(&dir, 1280, 720, &settings);
        layer.lock_down();
        assert!(tx.send(Event::Right).is_err(), "nobody listens to the reader");
        // Whatever a reader still says; locked once more it is the same.
        for again in [false, true] {
            if again {
                layer.open(&dir, &settings, at(50));
            }
            let tx = layer.bio.pretend();
            tx.send(Event::Right).unwrap();
            for t in [100, 500, 900] {
                layer.tick(at(t));
            }
            assert!(layer.is_locked_down() && layer.take_actions().is_empty());
        }
        layer.submit_password("Pass2026!".into(), at(1000));
        let mut done = Vec::new();
        for i in 0..500 {
            std::thread::sleep(at(10));
            layer.tick(at(1000 + i * 10));
            done.extend(layer.take_actions());
            if !done.is_empty() {
                break;
            }
        }
        assert_eq!(done, [LockAction::Unlocked]);
        layer.close();
        layer.open(&dir, &settings, at(9000));
        assert!(!layer.is_locked_down());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_password_after_too_many_wrong_fingers() {
        let dir = std::env::temp_dir().join(format!("favor-lock-first-test-{}", std::process::id()));
        let settings = Settings::default();
        let (mut layer, _) = with_finger(&dir, 1280, 720, &settings);
        let mut p = favor_bio::Policy::default();
        let login = favor_config::users::primary_login(&dir);
        p.users.entry(login.clone()).or_default().fingerprint.add("right-thumb", "a");
        p.save(&dir).unwrap();
        let note = |l: &LockScreenLayer| l.component.global::<crate::ui::LockBio>().get_note();
        for _ in 0..5 {
            favor_bio::tries::wrong(&dir, &login);
        }
        layer.set_reader_on(true);
        assert_eq!(note(&layer), crate::ui::BioNote::UsedUp);
        layer.submit_password("Pass2026!".into(), Duration::ZERO);
        while layer.is_checking() {
            layer.tick(Duration::ZERO);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(layer.take_actions(), [LockAction::Unlocked]);
        assert_eq!(favor_bio::tries::password_first(&dir, &login), None);
        for _ in 0..5 {
            favor_bio::tries::wrong(&dir, &login);
        }
        layer.open(&dir, &settings, Duration::ZERO);
        assert_eq!(note(&layer), crate::ui::BioNote::UsedUp);
        layer.set_reader_on(false);
        assert_eq!(note(&layer), crate::ui::BioNote::None);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The same person with a face that is kept, who has typed the password since the start.
    fn with_face(dir: &Path, settings: &Settings) -> LockScreenLayer {
        let (mut layer, _) = with_finger(dir, 1280, 720, settings);
        let login = favor_config::users::primary_login(dir);
        let mut p = favor_bio::Policy::default();
        p.users.entry(login.clone()).or_default().face.add(1, "a");
        p.save(dir).unwrap();
        favor_bio::face::keep(dir, &login, 1, &[vec![1.0, 0.0]]).unwrap();
        favor_bio::tries::password_typed(dir, &login);
        layer.close();
        layer.set_reader_on(true);
        layer.open(dir, settings, Duration::ZERO);
        layer
    }

    #[test]
    fn the_camera_is_on_only_while_the_screen_is_lit_and_wanted() {
        let dir = std::env::temp_dir().join(format!("favor-lock-camera-test-{}", std::process::id()));
        let settings = Settings::default();
        let at = Duration::from_secs;
        let mut layer = with_face(&dir, &settings);
        assert!(!layer.face.is_looking(), "locked by hand: whoever did it is still there");
        layer.set_lit(false, at(1));
        layer.set_lit(true, at(2));
        assert!(!layer.face.is_looking(), "only the person is shown");
        layer.set_lit(false, at(2));
        layer.on_key(0x20, Some(" "), true, at(2));
        assert!(!layer.face.is_looking(), "dark");
        layer.set_lit(true, at(3));
        assert!(layer.face.is_looking(), "the way in is open");
        layer.set_lit(false, at(4));
        assert!(!layer.face.is_looking());
        assert_eq!(layer.unlock_stage(), 0.0, "folded in the dark");
        layer.set_lit(true, at(5));
        layer.set_reader_on(false);
        assert!(!layer.face.is_looking(), "another desktop is on the screen");
        layer.set_reader_on(true);
        layer.on_key(0x20, Some(" "), true, at(6));
        assert!(layer.face.is_looking(), "a key");
        layer.close();
        assert!(!layer.face.is_looking());
        // Without a password since the start there is no look at all.
        fs::remove_dir_all(dir.join("system")).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_face_unlocks_and_never_after_the_lock_or_the_light_is_gone() {
        use favor_bio::face::FaceEvent;
        let dir = std::env::temp_dir().join(format!("favor-lock-face-test-{}", std::process::id()));
        let settings = Settings::default();
        let at = Duration::from_millis;
        let mut layer = with_face(&dir, &settings);
        let tx = layer.face.pretend();
        tx.send(FaceEvent::Seen(None)).unwrap();
        tx.send(FaceEvent::Right).unwrap();
        layer.tick(at(0));
        assert!(layer.take_actions().is_empty(), "the tick is seen first");
        layer.tick(at(300));
        assert_eq!(layer.take_actions(), [LockAction::Unlocked]);

        for gone in [LockScreenLayer::close as fn(&mut LockScreenLayer), |l| l.set_lit(false, Duration::from_secs(1))] {
            layer.open(&dir, &settings, at(400));
            layer.set_lit(true, at(400));
            let tx = layer.face.pretend();
            tx.send(FaceEvent::Right).unwrap();
            layer.tick(at(500));
            gone(&mut layer);
            assert!(tx.send(FaceEvent::Right).is_err());
            layer.tick(at(2000));
            assert!(layer.take_actions().is_empty());
        }
        let _ = fs::remove_dir_all(&dir);
    }

    fn wait(layer: &mut LockScreenLayer, now: Duration) {
        while layer.is_checking() {
            layer.tick(now);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_pin_or_a_pattern_in_place_of_the_password() {
        use crate::ui::LockWay;
        use favor_bio::code::{self, Kind};
        let dir = std::env::temp_dir().join(format!("favor-lock-code-test-{}", std::process::id()));
        let settings = Settings::default();
        let (mut layer, _) = with_finger(&dir, 1280, 800, &settings);
        let login = favor_config::users::primary_login(&dir);
        let hash = |s: &str| favor_install::auth::hash_password(s);
        let mut at = Duration::ZERO;
        let typed = |layer: &mut LockScreenLayer, keys: &str, at: Duration| {
            for c in keys.chars() {
                layer.on_key(if c == '\n' { 0xff0d } else { c as u32 }, Some(&c.to_string()), true, at);
            }
            wait(layer, at);
        };
        code::set(&dir, &login, Kind::Pin, "2580", hash).unwrap();
        layer.open(&dir, &settings, at);
        assert_eq!(LockCode::way(&layer.component), LockWay::Pin);
        // From the clock at once, the first digit counts too.
        typed(&mut layer, "258", at);
        assert!(!layer.wants_keys(), "the keyboard on the screen is not needed");
        typed(&mut layer, "\n", at);
        assert!(layer.take_actions().is_empty() && !layer.is_wrong());
        // The last digit lets in by itself.
        typed(&mut layer, "0", at);
        assert_eq!(layer.take_actions(), [LockAction::Unlocked]);

        code::set(&dir, &login, Kind::Pin, "123456", hash).unwrap();
        layer.open(&dir, &settings, at);
        typed(&mut layer, "123456", at);
        assert_eq!(layer.take_actions(), [LockAction::Unlocked]);

        // The password is never taken for a code, nor a code for the password.
        layer.submit_password("123456".into(), at);
        wait(&mut layer, at);
        assert!(layer.take_actions().is_empty() && layer.is_wrong());

        // Letters mean the password.
        layer.open(&dir, &settings, at);
        typed(&mut layer, "Pass2026!\n", at);
        assert_eq!(layer.take_actions(), [LockAction::Unlocked]);

        code::set(&dir, &login, Kind::Pattern, "14789", hash).unwrap();
        layer.open(&dir, &settings, at);
        layer.component.set_unlock_stage(1.0);
        layer.component.global::<crate::ui::LockCode>().invoke_drawn("14789".into());
        layer.drain_internal_callbacks(at);
        wait(&mut layer, at);
        assert_eq!(layer.take_actions(), [LockAction::Unlocked]);

        // Ten wrong ones, with a pause after each five.
        for _ in 0..code::MAX {
            layer.component.global::<crate::ui::LockCode>().invoke_drawn("1236".into());
            layer.drain_internal_callbacks(at);
            wait(&mut layer, at);
            assert!(layer.take_actions().is_empty());
            at += Duration::from_secs(31);
            layer.tick(at);
        }
        assert_eq!(LockCode::way(&layer.component), LockWay::Password);
        assert!(!Check { root: dir.clone(), login: Some(login.clone()), hash: String::new(), is_code: true }.passes("14789"));
        layer.submit_password("Pass2026!".into(), at);
        wait(&mut layer, at);
        assert_eq!(layer.take_actions(), [LockAction::Unlocked]);
        layer.open(&dir, &settings, at);
        assert_eq!(LockCode::way(&layer.component), LockWay::Pattern);
        let _ = fs::remove_dir_all(&dir);
    }

    /// One tap opens the way in, two put the screen to rest, if that is chosen in Settings.
    #[test]
    fn two_taps_put_it_to_rest() {
        let dir = std::env::temp_dir().join(format!("favor-lock-taps-test-{}", std::process::id()));
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.desktop.tablet_mode = true;
        for wanted in [false, true] {
            settings.wake.desktop_tap = if wanted { favor_config::wake::DesktopTap::Screen } else { Default::default() };
            let (mut layer, _) = with_finger(&dir, 400, 860, &settings);
            layer.open(&dir, &settings, Duration::ZERO);
            layer.force_redraw();
            let _ = layer.render_software_if_needed();
            let tap = |layer: &mut LockScreenLayer| {
                layer.on_pointer_motion(200.0, 300.0);
                layer.on_pointer_button(0x110, true, Duration::ZERO);
                layer.on_pointer_button(0x110, false, Duration::ZERO);
                layer.tick(Duration::ZERO);
            };
            let wait = |layer: &mut LockScreenLayer, ms| {
                std::thread::sleep(Duration::from_millis(ms));
                slint::platform::update_timers_and_animations();
                layer.tick(Duration::ZERO);
            };
            tap(&mut layer);
            assert_eq!(layer.unlock_stage() > 0.5, !wanted);
            if !wanted {
                continue;
            }
            wait(&mut layer, 80);
            tap(&mut layer);
            assert_eq!(layer.take_actions(), [LockAction::TappedTwice]);
            wait(&mut layer, 400);
            assert!(layer.unlock_stage() < 0.5, "the first tap is spent");
            tap(&mut layer);
            wait(&mut layer, 400);
            assert!(layer.unlock_stage() > 0.5 && layer.take_actions().is_empty());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The clock is small beside notes or a song in touch mode, and large again after them.
    #[test]
    fn the_clock_makes_room_for_notes() {
        let dir = std::env::temp_dir().join(format!("favor-lock-clock-test-{}", std::process::id()));
        let note = NotifyNote { id: 7, app: "Mail".into(), summary: "Hello".into(), ..Default::default() };
        for touch in [true, false] {
            let mut settings = Settings::default();
            settings.desktop.tablet_mode = touch;
            for (w, h) in [(432, 960), (1280, 800), (960, 432)] {
                let (mut layer, _) = with_finger(&dir, w, h, &settings);
                layer.open(&dir, &settings, Duration::ZERO);
                let settle = |layer: &mut LockScreenLayer| {
                    for _ in 0..60 {
                        slint::platform::update_timers_and_animations();
                        let _ = layer.render_software_if_needed();
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    layer.clock_place().1
                };
                let large = settle(&mut layer);
                layer.set_notes(&[&note], true, true, &dir);
                let small = settle(&mut layer);
                if touch && h > 500 {
                    assert!(large > small && (small - 86.0).abs() < 0.5, "{w}x{h}: {large} {small}");
                } else {
                    assert_eq!(large, small, "{w}x{h}, touch {touch}");
                }
                layer.set_notes(&[], true, true, &dir);
                assert_eq!(settle(&mut layer), large, "{w}x{h}, touch {touch}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With short notes only a request of remote help says what it is: somebody waits for the answer.
    #[test]
    fn a_request_of_help_is_told_whole() {
        let dir = std::env::temp_dir().join(format!("favor-lock-help-test-{}", std::process::id()));
        let settings = Settings::default();
        let (mut layer, _) = with_finger(&dir, 1280, 800, &settings);
        layer.open(&dir, &settings, Duration::ZERO);
        let mail = NotifyNote { id: 7, app: "Mail".into(), summary: "Secret".into(), urgency: 2, ..Default::default() };
        let help = NotifyNote { id: 8, app: "Support".into(), summary: "FavorOS asks".into(), desktop: "favor-support".into(), urgency: 2, ..Default::default() };
        layer.set_notes(&[&mail, &help], false, true, &dir);
        let titles: Vec<String> = slint::Model::iter(&*layer.notes).map(|n| n.notice.title.to_string()).collect();
        assert_eq!(titles, ["FavorOS asks", "Mail"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A note asks who it is and then opens; held, its card does. A movement up from it is only that.
    #[test]
    fn a_note_waits_for_its_person() {
        let dir = std::env::temp_dir().join(format!("favor-lock-note-test-{}", std::process::id()));
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.desktop.tablet_mode = true;
        let note = |id: u32, app: &str| NotifyNote { id, app: app.into(), summary: "Hello".into(), ..Default::default() };
        let (a, b, c) = (note(7, "Mail"), note(8, "Chat"), note(9, "Chat"));
        let (mut layer, _) = with_finger(&dir, 400, 860, &settings);
        layer.open(&dir, &settings, Duration::ZERO);
        layer.set_notes(&[&a, &b, &c], true, true, &dir);
        layer.force_redraw();
        let _ = layer.render_software_if_needed();
        let press = |layer: &mut LockScreenLayer, y: f32, ms: u64, up: f32| {
            layer.fold();
            layer.on_pointer_motion(200.0, y);
            layer.on_pointer_button(0x110, true, Duration::ZERO);
            if ms > 0 {
                for _ in 0..ms / 10 {
                    slint::platform::update_timers_and_animations();
                    std::thread::sleep(Duration::from_millis(10));
                }
                slint::platform::update_timers_and_animations();
            }
            for i in 1..=10 {
                if up > 0.0 {
                    layer.on_pointer_motion(200.0, y - up * i as f32 / 10.0);
                }
            }
            layer.on_pointer_button(0x110, false, Duration::ZERO);
            layer.tick(Duration::ZERO);
            layer.take_wish()
        };
        // Where the rows are: the newest program first.
        let mut seen: Vec<(f32, u32)> = Vec::new();
        for y in (150..700).step_by(10) {
            if let Some(Wish::Note { id, held }) = press(&mut layer, y as f32, 0, 0.0) {
                assert!(!held && layer.unlock_stage() > 0.5);
                seen.push((y as f32, id));
            }
        }
        let ids: Vec<u32> = seen.iter().map(|s| s.1).collect();
        assert!(ids.starts_with(&[9]) && ids.ends_with(&[7]) && !ids.contains(&8), "{ids:?}");
        let at = seen[2].0;
        assert_eq!(press(&mut layer, at, 700, 0.0), Some(Wish::Note { id: 9, held: true }));
        assert!(layer.unlock_stage() > 0.5);
        assert_eq!(press(&mut layer, at, 0, 120.0), None);
        assert!(layer.unlock_stage() > 0.5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The lamp and the camera in the corners: a finger holds them, a tap only says so.
    #[test]
    fn the_shortcuts_are_held() {
        let dir = std::env::temp_dir().join(format!("favor-lock-corner-test-{}", std::process::id()));
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.desktop.tablet_mode = true;
        for (w, h) in [(400, 860), (860, 400), (1280, 800)] {
            let (mut layer, _) = with_finger(&dir, w, h, &settings);
            layer.component.set_has_torch(true);
            layer.component.set_has_camera(true);
            layer.set_touch(true, 0.0);
            layer.open(&dir, &settings, Duration::ZERO);
            layer.force_redraw();
            let _ = layer.render_software_if_needed();
            let y = layer.component.get_corner_y() + 24.0;
            let press = |layer: &mut LockScreenLayer, x: f32, ms: u64| {
                layer.on_pointer_motion(x, y);
                layer.on_pointer_button(0x110, true, Duration::ZERO);
                std::thread::sleep(Duration::from_millis(ms));
                slint::platform::update_timers_and_animations();
                layer.tick(Duration::ZERO);
                let done = layer.take_actions();
                layer.on_pointer_button(0x110, false, Duration::ZERO);
                done
            };
            assert_eq!(press(&mut layer, 40.0, 30), [], "{w}x{h}");
            assert!(layer.take_felt() && layer.unlock_stage() < 0.5, "{w}x{h}");
            assert_eq!(press(&mut layer, 40.0, 430), [LockAction::Shortcut(LockShortcut::Flashlight)], "{w}x{h}");
            assert!(layer.unlock_stage() < 0.5 && layer.take_wish().is_none());
            // The camera asks who it is first.
            assert_eq!(press(&mut layer, w as f32 - 40.0, 430), [], "{w}x{h}");
            assert!(layer.unlock_stage() > 0.5 && *layer.wish.borrow() == Some(Wish::Camera), "{w}x{h}");
            layer.fold();
            assert!(layer.take_wish().is_none());
            // Others were chosen in Settings, and none.
            settings.desktop.lock_left = LockShortcut::Mute;
            settings.desktop.lock_right = LockShortcut::DoNotDisturb;
            layer.apply_settings(&settings, &dir);
            assert_eq!(press(&mut layer, 40.0, 430), [LockAction::Shortcut(LockShortcut::Mute)], "{w}x{h}");
            assert_eq!(press(&mut layer, w as f32 - 40.0, 430), [LockAction::Shortcut(LockShortcut::DoNotDisturb)], "{w}x{h}");
            settings.desktop.lock_left = LockShortcut::None;
            layer.apply_settings(&settings, &dir);
            assert_eq!(press(&mut layer, 40.0, 430), [], "{w}x{h}");
            // A press beside everything opens the way in.
            assert!(layer.unlock_stage() > 0.5, "{w}x{h}");
            layer.fold();
            // The camera for a film asks as well, and says what for.
            settings.desktop.lock_right = LockShortcut::VideoCamera;
            layer.apply_settings(&settings, &dir);
            assert_eq!(press(&mut layer, w as f32 - 40.0, 430), [], "{w}x{h}");
            assert!(layer.unlock_stage() > 0.5 && *layer.wish.borrow() == Some(Wish::VideoCamera), "{w}x{h}");
            layer.fold();
            settings.desktop.lock_left = LockShortcut::Flashlight;
            settings.desktop.lock_right = LockShortcut::Camera;
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// The player on the locked screen: its buttons work at once, the program waits for the way in.
    #[test]
    fn the_player_answers_on_the_locked_screen() {
        let dir = std::env::temp_dir().join(format!("favor-lock-player-test-{}", std::process::id()));
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        settings.desktop.tablet_mode = true;
        for (w, h) in [(400u32, 860u32), (860, 400), (1280, 800)] {
            let (mut layer, _) = with_finger(&dir, w, h, &settings);
            let song = crate::tray::Player::sample();
            layer.set_player(Some(&song));
            layer.open(&dir, &settings, Duration::ZERO);
            layer.force_redraw();
            let _ = layer.render_software_if_needed();
            // Every place of the screen, until the button of the card is found.
            let mut told = Vec::new();
            let x0 = if h < 520 { w as f32 * 0.27 } else { w as f32 / 2.0 };
            let tap = |layer: &mut LockScreenLayer, x: f32, y: f32| {
                layer.on_pointer_motion(x, y);
                layer.on_pointer_button(0x110, true, Duration::ZERO);
                layer.on_pointer_button(0x110, false, Duration::ZERO);
                layer.tick(Duration::ZERO);
                layer.take_actions()
            };
            let mut at = 0.0;
            for y in (150..h as i32 - 50).step_by(12) {
                for dx in [100.0, 120.0, 140.0, 160.0] {
                    layer.fold();
                    let done = tap(&mut layer, x0 + dx, y as f32);
                    if done.contains(&LockAction::Player { name: song.name.clone(), command: "toggle".into() }) {
                        at = y as f32;
                        told = done;
                        break;
                    }
                }
                if !told.is_empty() {
                    break;
                }
            }
            assert_eq!(told.len(), 1, "{w}x{h}: the button that stops the song");
            // The card itself asks who it is first.
            layer.fold();
            let _ = tap(&mut layer, x0 - 100.0, at - 16.0);
            assert!(layer.unlock_stage() > 0.5, "{w}x{h}");
            assert_eq!(layer.take_wish(), Some(Wish::Player(song.name.clone())), "{w}x{h}");
            // A movement up that begins on it opens the way in and nothing else.
            layer.fold();
            layer.on_pointer_motion(x0 - 100.0, at);
            layer.on_pointer_button(0x110, true, Duration::ZERO);
            for i in 1..12 {
                layer.on_pointer_motion(x0 - 100.0, at - 10.0 * i as f32);
            }
            layer.on_pointer_button(0x110, false, Duration::ZERO);
            layer.tick(Duration::ZERO);
            assert!(layer.unlock_stage() > 0.5 && layer.take_wish().is_none(), "{w}x{h}");
            // A song that stands for long goes.
            layer.fold();
            layer.set_player(Some(&crate::tray::Player { playing: false, ..song.clone() }));
            assert!(layer.component.get_has_player());
            layer.paused = layer.paused.map(|t| t - PAUSED_FOR - Duration::from_secs(1));
            layer.update_clock(&settings);
            assert!(!layer.component.get_has_player());
            layer.set_player(Some(&song));
            assert!(layer.component.get_has_player());
            settings.desktop.lock_player = false;
            layer.apply_settings(&settings, &dir);
            assert!(!layer.component.get_has_player());
            settings.desktop.lock_player = true;
            layer.apply_settings(&settings, &dir);
            assert!(layer.component.get_has_player());
            layer.set_player(None);
            assert!(!layer.component.get_has_player());
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// A finger on the keys and over the dots themselves.
    #[test]
    fn the_keys_and_the_dots_answer_a_finger() {
        use favor_bio::code::{self, Kind};
        let dir = std::env::temp_dir().join(format!("favor-lock-pad-test-{}", std::process::id()));
        let mut settings = Settings::default();
        settings.appearance.animations = false;
        for (w, h) in [(1280, 800), (400, 860), (860, 400), (1520, 952)] {
            let (mut layer, _) = with_finger(&dir, w, h, &settings);
            let login = favor_config::users::primary_login(&dir);
            for kind in [Kind::Pin, Kind::Pattern] {
                code::set(&dir, &login, kind, "1478", |s| favor_install::auth::hash_password(s)).unwrap();
                layer.open(&dir, &settings, Duration::ZERO);
                layer.component.set_unlock_stage(1.0);
                slint::platform::update_timers_and_animations();
                layer.force_redraw();
                let _ = layer.render_software_if_needed();
                let (x, y, side) = layer.pad_place();
                let gap = if kind == Kind::Pin { 14.0 } else { 0.0 };
                assert!(y >= 0.0 && y + 3.0 * (side + gap) <= h as f32, "{w}x{h}: {y} {side}");
                let middle = |i: u32| (x + (i % 3) as f32 * (side + gap) + side / 2.0, y + (i / 3) as f32 * (side + gap) + side / 2.0);
                for (n, i) in [0, 3, 6, 7].into_iter().enumerate() {
                    let (px, py) = middle(i);
                    layer.on_pointer_motion(px, py);
                    if kind == Kind::Pin {
                        layer.on_pointer_button(0x110, true, Duration::ZERO);
                        layer.on_pointer_button(0x110, false, Duration::ZERO);
                    } else if n == 0 {
                        layer.on_pointer_button(0x110, true, Duration::ZERO);
                    }
                    assert!(layer.take_felt(), "{w}x{h} {kind:?} {i}");
                }
                if kind == Kind::Pattern {
                    layer.on_pointer_button(0x110, false, Duration::ZERO);
                }
                wait(&mut layer, Duration::ZERO);
                assert_eq!(layer.take_actions(), [LockAction::Unlocked], "{w}x{h} {kind:?}");
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// `FAVOR_PREVIEW_DIR=… cargo test … -- --ignored code_pictures`: to look at.
    #[test]
    #[ignore]
    fn code_pictures() {
        use favor_bio::code::{self, Kind};
        let out = PathBuf::from(std::env::var("FAVOR_PREVIEW_DIR").expect("FAVOR_PREVIEW_DIR"));
        let ru = std::env::var("FAVOR_PREVIEW_LANG").unwrap_or_else(|_| "en".into());
        for (dark, w, h, size) in [(true, 1520, 952, "wide"), (false, 952, 1520, "tall"), (true, 432, 960, "phone"), (true, 960, 432, "low")] {
            let mut settings = Settings::default();
            settings.appearance.dark = dark;
            settings.locale.language = ru.clone();
            let dir = std::env::temp_dir().join(format!("favor-lock-code-shots-{}", std::process::id()));
            let (mut layer, _) = with_finger(&dir, w, h, &settings);
            let login = favor_config::users::primary_login(&dir);
            for (kind, name) in [(Kind::Pin, "pin"), (Kind::Pattern, "pattern"), (Kind::Pattern, "wrong")] {
                code::set(&dir, &login, kind, "1478", |s| favor_install::auth::hash_password(s)).unwrap();
                layer.open(&dir, &settings, Duration::ZERO);
                layer.component.set_unlock_stage(1.0);
                let show = |layer: &mut LockScreenLayer, ms: u64| {
                    let until = std::time::Instant::now() + Duration::from_millis(ms);
                    while std::time::Instant::now() < until {
                        slint::platform::update_timers_and_animations();
                        layer.force_redraw();
                        let _ = layer.render_software_if_needed();
                        std::thread::sleep(Duration::from_millis(8));
                    }
                };
                show(&mut layer, 700);
                let (x, y, side) = layer.pad_place();
                if kind == Kind::Pin {
                    for c in "258".chars() {
                        layer.on_key(c as u32, None, true, Duration::ZERO);
                    }
                    layer.on_pointer_motion(x + side * 1.5 + 14.0, y + side * 1.5 + 14.0);
                    show(&mut layer, 300);
                    layer.on_pointer_button(0x110, true, Duration::ZERO);
                    show(&mut layer, 60);
                } else {
                    for (n, (c, r)) in [(0.5, 0.5), (1.5, 1.5), (1.5, 2.5), (2.5, 1.5), (2.7, 0.9)].into_iter().enumerate() {
                        layer.on_pointer_motion(x + side * c, y + side * r);
                        if n == 0 {
                            layer.on_pointer_button(0x110, true, Duration::ZERO);
                        }
                    }
                    show(&mut layer, 400);
                    if name == "wrong" {
                        layer.on_pointer_button(0x110, false, Duration::ZERO);
                        while layer.is_checking() {
                            layer.tick(Duration::ZERO);
                        }
                        show(&mut layer, 250);
                    }
                }
                layer.force_redraw();
                let f = layer.render_software_if_needed().unwrap();
                let mut img = image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap();
                let back = if dark { [30u32, 48, 84] } else { [150, 180, 220] };
                for p in img.pixels_mut() {
                    let a = 255 - u32::from(p.0[3]);
                    for (c, b) in p.0.iter_mut().zip(back) {
                        *c = (u32::from(*c) + b * a / 255).min(255) as u8;
                    }
                    p.0[3] = 255;
                }
                img.save(out.join(format!("code-{size}-{name}.png"))).unwrap();
                layer.on_pointer_button(0x110, false, Duration::ZERO);
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }

    fn face_steps(name: &str) -> Vec<favor_bio::face::FaceEvent> {
        use favor_bio::face::{FaceEvent, FaceHint};
        match name {
            "1-waiting" => vec![FaceEvent::Open],
            "2-reading" => vec![FaceEvent::Seen(None)],
            "3-hint" => vec![FaceEvent::Seen(Some(FaceHint::Closer))],
            _ => vec![],
        }
    }

    /// `FAVOR_PREVIEW_DIR=… cargo test … -- --ignored opening_pictures`: how the way in unfolds.
    #[test]
    #[ignore]
    fn opening_pictures() {
        let out = PathBuf::from(std::env::var("FAVOR_PREVIEW_DIR").expect("FAVOR_PREVIEW_DIR"));
        for (dark, w, h, size, keyboard) in [(true, 1600, 1068, "pad", 420.0), (false, 1920, 1080, "desk", 0.0), (true, 432, 960, "phone", 330.0)] {
            let mut settings = Settings::default();
            settings.appearance.dark = dark;
            settings.locale.language = "ru".into();
            let dir = std::env::temp_dir().join(format!("favor-lock-open-shots-{}", std::process::id()));
            let (mut layer, tx) = with_finger(&dir, w, h, &settings);
            layer.set_touch(keyboard > 0.0, 0.0);
            tx.send(favor_bio::Event::Waiting).unwrap();
            layer.tick(Duration::ZERO);
            let mut begun = std::time::Instant::now();
            for (name, at) in [("0", 700), ("1", 60), ("2", 130), ("3", 210), ("4", 320), ("5", 900)] {
                if name == "1" {
                    layer.on_key(0x20, Some(" "), true, Duration::ZERO);
                    layer.set_touch(keyboard > 0.0, keyboard);
                    begun = std::time::Instant::now();
                }
                while begun.elapsed() < Duration::from_millis(at) {
                    slint::platform::update_timers_and_animations();
                    std::thread::sleep(Duration::from_millis(4));
                }
                layer.force_redraw();
                let f = layer.render_software_if_needed().unwrap();
                let mut img = image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap();
                let back = if dark { [30u32, 48, 84] } else { [150, 180, 220] };
                for p in img.pixels_mut() {
                    let a = 255 - u32::from(p.0[3]);
                    for (c, b) in p.0.iter_mut().zip(back) {
                        *c = (u32::from(*c) + b * a / 255).min(255) as u8;
                    }
                    p.0[3] = 255;
                }
                img.save(out.join(format!("open-{size}-{name}.png"))).unwrap();
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }

    /// `FAVOR_PREVIEW_DIR=… cargo test … -- --ignored finger_pictures`: to look at.
    #[test]
    #[ignore]
    fn finger_pictures() {
        use favor_bio::{BioError, Event, Hint};
        let out = PathBuf::from(std::env::var("FAVOR_PREVIEW_DIR").expect("FAVOR_PREVIEW_DIR"));
        for (dark, w, h, size) in [(true, 1280, 800, "desk"), (false, 1280, 800, "desk"), (true, 432, 960, "phone"), (false, 432, 960, "phone")] {
            let mut settings = Settings::default();
            settings.appearance.dark = dark;
            settings.locale.language = "en".into();
            let dir = std::env::temp_dir().join(format!("favor-lock-shots-{}", std::process::id()));
            let (mut layer, tx) = with_finger(&dir, w, h, &settings);
            let faces = std::env::var_os("FAVOR_PREVIEW_FACE").map(|_| layer.face.pretend());
            let mut now = Duration::ZERO;
            let steps = [
                ("1-waiting", Event::Waiting, 400),
                ("2-reading", Event::Reading, 180),
                ("3-hint", Event::Again(Hint::Centre), 300),
                ("4-wrong", Event::Wrong, 90),
                ("5-used-up", Event::Ended(BioError::PasswordFirst(favor_bio::PasswordFirst::TriesUsedUp)), 400),
                ("6-right", Event::Right, 160),
            ];
            for (name, event, wait) in steps {
                if name == "3-hint" {
                    layer.on_key(0x20, Some(" "), true, now);
                }
                tx.send(event).unwrap();
                layer.tick(now);
                if let Some(f) = &faces {
                    for e in face_steps(name) {
                        f.send(e).unwrap();
                    }
                    layer.tick(now);
                }
                let until = std::time::Instant::now() + Duration::from_millis(wait);
                while std::time::Instant::now() < until {
                    slint::platform::update_timers_and_animations();
                    layer.force_redraw();
                    let _ = layer.render_software_if_needed();
                    std::thread::sleep(Duration::from_millis(8));
                }
                now += Duration::from_millis(1);
                layer.force_redraw();
                let f = layer.render_software_if_needed().unwrap();
                let mut img = image::RgbaImage::from_raw(f.width, f.height, f.rgba.to_vec()).unwrap();
                let back = if dark { [30u32, 48, 84] } else { [150, 180, 220] };
                for p in img.pixels_mut() {
                    let a = 255 - u32::from(p.0[3]);
                    for (c, b) in p.0.iter_mut().zip(back) {
                        *c = (u32::from(*c) + b * a / 255).min(255) as u8;
                    }
                    p.0[3] = 255;
                }
                img.save(out.join(format!("lock-{size}-{}-{name}.png", if dark { "dark" } else { "light" }))).unwrap();
            }
            let _ = fs::remove_dir_all(&dir);
        }
    }
}
