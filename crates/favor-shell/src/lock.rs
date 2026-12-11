//! Built-in lock / login screen layer (`LockScreenWindow`):
//! password verification in a background thread via `favor_install::auth::verify_password`,
//! 5-failure / 30-second lockout throttle, shake animation on wrong password, and passwordless unlock.

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use slint::platform::software_renderer::{PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Image, LogicalPosition, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer, SharedString};
use smithay::backend::egl::{EGLContext, EGLDisplay};
use favor_config::Settings;
pub use favor_install::auth::hash_password;

use crate::clock;
use crate::control::{apply_system_status_to_shell_state, SystemStatus};
use crate::gl_layer::GlLayer;
use crate::platform::{
    evdev_button_to_slint, init_platform, with_prepared_adapter, xkb_keysym_to_slint_text,
    LayerWindowAdapter,
};
use crate::topbar::SoftwareFrame;
use crate::ui::{LockScreenWindow, LockUser, ShellState, Theme};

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
    fn new() -> Self {
        Self(Rc::new(slint::VecModel::default()))
    }

    fn model(&self) -> slint::ModelRc<SharedString> {
        slint::ModelRc::from(self.0.clone())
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

/// Duration of the horizontal shake animation after an incorrect password.
const SHAKE_DURATION: Duration = Duration::from_millis(380);
const SHAKE_AMPLITUDE_PX: f32 = 14.0;

/// Actions emitted by `LockScreenLayer` to the compositor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockAction {
    /// Credentials accepted (or unlocked without password).
    Unlocked,
    /// User clicked the bottom-right power icon on the lock screen.
    OpenPowerMenu,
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
    adapter: Rc<LayerWindowAdapter>,
    actions: Rc<RefCell<Vec<LockAction>>>,
    pending_submit: Rc<RefCell<Option<String>>>,
    pending_wake: Rc<Cell<bool>>,
    pending_pick: Rc<Cell<i32>>,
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
            component.on_power_menu(move || {
                q.borrow_mut().push(LockAction::OpenPowerMenu);
            });
        }

        let st = component.global::<ShellState>();
        apply_system_status_to_shell_state(&st, &SystemStatus::default());

        component
            .show()
            .map_err(|e| format!("LockScreenWindow::show failed: {e}"))?;
        adapter.sync_initial_geometry(output_w, output_h, scale);

        let glyphs = GlyphModel::new();
        component.set_clock_glyphs(glyphs.model());
        let mut layer = Self {
            glyphs,
            component,
            adapter,
            actions,
            pending_submit,
            pending_wake,
            pending_pick,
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
        };
        layer.apply_settings(settings, favor_root);
        Ok(layer)
    }

    /// Registers a thread-safe callback invoked immediately when background password verification
    /// completes so the compositor event loop wakes up without polling.
    pub fn set_auth_wakeup(&mut self, wakeup: Arc<dyn Fn() + Send + Sync>) {
        self.auth_wakeup = Some(wakeup);
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn needs_password(&self) -> bool {
        self.needs_password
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
        let changed = crate::apply_theme_to_global(&self.component.global::<Theme>(), theme);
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

        let _ = crate::apply_theme_to_global(
            &self.component.global::<Theme>(),
            crate::ShellTheme::from_settings(settings),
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

    /// Whether the session was signed into already (then only the current person is shown).
    pub fn set_signed_in(&mut self, signed_in: bool) {
        self.signed_in = signed_in;
    }

    /// Activates the lock screen, refreshing password config, clock, and lockout display.
    pub fn open(&mut self, favor_root: &Path, settings: &Settings, now: Duration) {
        self.open = true;
        self.checking = false;
        self.auth_seq = self.auth_seq.wrapping_add(1);
        self.auth_rx = None;
        self.shake_start = None;
        self.actions.borrow_mut().clear();
        *self.pending_submit.borrow_mut() = None;
        self.pending_wake.set(false);

        self.apply_settings(settings, favor_root);
        self.component.set_chosen(self.signed_in || self.accounts.len() <= 1);
        if self.selected != self.current {
            self.selected = self.current;
            self.show_selected();
        }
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
            self.checking = false;
            self.auth_seq = self.auth_seq.wrapping_add(1);
            self.auth_rx = None;
            self.shake_start = None;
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
        let hash_bg = hash.clone();
        let spawn_res = std::thread::Builder::new()
            .name("favor-lock-auth".to_string())
            .spawn(move || {
                let ok = favor_install::auth::verify_password(&pw_bg, &hash_bg);
                let _ = tx.send((seq, ok));
                if let Some(cb) = wakeup {
                    cb();
                }
            });
        if spawn_res.is_err() {
            // Fallback inline verification if thread spawn fails under extreme resource limits.
            let ok = favor_install::auth::verify_password(&password, &hash);
            self.checking = false;
            self.auth_rx = None;
            self.handle_auth_result(ok, now);
        }
    }

    fn handle_auth_result(&mut self, valid: bool, now: Duration) {
        self.checking = false;
        self.component.set_checking(false);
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
        let mut changed = false;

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
    }

    /// Handles a key event exclusively routed to the lock screen.
    pub fn on_key(&mut self, keysym: u32, utf8: Option<&str>, pressed: bool, now: Duration) {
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

    fn drain_internal_callbacks(&mut self, now: Duration) {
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
        self.open && (self.adapter.needs_redraw() || self.shake_start.is_some())
    }

    pub fn has_active_animations(&self) -> bool {
        self.open && (self.adapter.has_active_animations() || self.shake_start.is_some())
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
}
