use std::time::Duration;

use smithay::{
    desktop::{layer_map_for_output, WindowSurfaceType},
    reexports::{
        calloop::{
            timer::{TimeoutAction, Timer},
            LoopHandle, RegistrationToken,
        },
        wayland_server::{protocol::wl_surface::WlSurface, DisplayHandle},
    },
    utils::IsAlive,
    wayland::{
        compositor::get_parent,
        idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState},
        idle_notify::{IdleNotifierHandler, IdleNotifierState},
    },
};
use tracing::{debug, info, warn};

use crate::state::{Backend, FavorState};

/// Default idle timeout before turning displays off (minutes) when not configured.
pub const DEFAULT_SCREEN_OFF_MIN: u32 = 10;

/// How long the screen fades out (darkening overlay + lowering backlight) before it goes off.
const SCREEN_FADE_DURATION: Duration = Duration::from_millis(3000);
const SCREEN_FADE_TICK: Duration = Duration::from_millis(33);
/// The backlight goes down to this share of its level while the screen fades.
const SCREEN_FADE_BACKLIGHT_FLOOR: f32 = 0.25;

/// Darkening over all outputs while the screen fades out (`0` none … `1` black), read by the
/// renderer. Stored as `f32` bits.
static SCREEN_FADE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Current screen fade-out amount (see [`SCREEN_FADE`]).
pub fn screen_fade() -> f32 {
    f32::from_bits(SCREEN_FADE.load(std::sync::atomic::Ordering::Relaxed))
}

fn set_screen_fade(v: f32) {
    SCREEN_FADE.store(v.clamp(0.0, 1.0).to_bits(), std::sync::atomic::Ordering::Relaxed);
}

/// The panel backlight as raw sysfs values, so the original level comes back exactly.
#[derive(Debug, Clone)]
struct Backlight {
    dir: std::path::PathBuf,
    raw: u64,
}

impl Backlight {
    fn now() -> Option<Self> {
        let dir = std::fs::read_dir("/sys/class/backlight").ok()?.flatten().next()?.path();
        let raw = std::fs::read_to_string(dir.join("brightness")).ok()?.trim().parse().ok()?;
        Some(Self { dir, raw })
    }

    fn write(&self, raw: u64) {
        let _ = std::fs::write(self.dir.join("brightness"), raw.to_string());
    }
}

/// Combined idle-notify, idle-inhibit, idle session-lock, and compositor screen-off DPMS timer state.
#[derive(Debug)]
pub struct IdleState<BackendData: Backend + 'static> {
    pub notifier: IdleNotifierState<FavorState<BackendData>>,
    pub _inhibit_manager: IdleInhibitManagerState,
    inhibitors: Vec<WlSurface>,
    effective_inhibited: bool,
    screen_off_min: u32,
    screen_off: bool,
    screen_off_timer: Option<RegistrationToken>,
    lock_after_min: u32,
    lock_timer: Option<RegistrationToken>,
    /// Running screen fade-out: its tick timer and the backlight level to come back to.
    fade_timer: Option<RegistrationToken>,
    fade_backlight: Option<Backlight>,
    /// Keyboard backlight level (and max) when the screen started going off; it fades with the
    /// screen and comes back with it.
    kbd_level: Option<(u32, u32)>,
    /// Last keyboard-light step sent during the fade (avoids re-sending the same level).
    kbd_fade_sent: Option<u32>,
}

impl<BackendData: Backend + 'static> IdleState<BackendData> {
    pub fn new(
        dh: &DisplayHandle,
        handle: &LoopHandle<'static, FavorState<BackendData>>,
        screen_off_min: u32,
        lock_after_min: u32,
    ) -> Self {
        let notifier = IdleNotifierState::new(dh, handle.clone());
        let inhibit_manager = IdleInhibitManagerState::new::<FavorState<BackendData>>(dh);
        let mut state = Self {
            notifier,
            _inhibit_manager: inhibit_manager,
            inhibitors: Vec::new(),
            effective_inhibited: false,
            screen_off_min,
            screen_off: false,
            screen_off_timer: None,
            lock_after_min,
            lock_timer: None,
            fade_timer: None,
            fade_backlight: None,
            kbd_level: None,
            kbd_fade_sent: None,
        };
        state.arm_screen_off_timer(handle);
        state.arm_lock_timer(handle, false);
        state
    }

    /// Whether idle is currently inhibited by at least one live, visible inhibitor surface.
    pub fn is_inhibited(&self) -> bool {
        self.effective_inhibited
    }

    /// Whether the compositor has blanked/powered off outputs due to inactivity.
    pub fn is_screen_off(&self) -> bool {
        self.screen_off
    }

    /// Configured screen-off timeout in minutes (0 = disabled).
    pub fn screen_off_minutes(&self) -> u32 {
        self.screen_off_min
    }

    /// Configured auto-lock timeout in minutes (0 = disabled).
    pub fn lock_after_minutes(&self) -> u32 {
        self.lock_after_min
    }

    /// Update the configured screen-off timeout (minutes; 0 = disabled).
    pub fn set_screen_off_minutes(
        &mut self,
        minutes: u32,
        handle: &LoopHandle<'static, FavorState<BackendData>>,
    ) {
        if self.screen_off_min == minutes {
            return;
        }
        self.screen_off_min = minutes;
        if minutes == 0 {
            self.cancel_screen_off_timer(handle);
        } else if !self.screen_off && !self.effective_inhibited {
            self.arm_screen_off_timer(handle);
        }
    }

    /// Update the configured auto-lock timeout (minutes; 0 = disabled).
    pub fn set_lock_after_minutes(
        &mut self,
        minutes: u32,
        handle: &LoopHandle<'static, FavorState<BackendData>>,
        already_locked: bool,
    ) {
        if self.lock_after_min == minutes {
            return;
        }
        self.lock_after_min = minutes;
        if minutes == 0 {
            self.cancel_lock_timer(handle);
        } else if !already_locked && !self.effective_inhibited {
            self.arm_lock_timer(handle, already_locked);
        }
    }

    /// Cancel the current screen-off timer if armed.
    pub fn cancel_screen_off_timer(&mut self, handle: &LoopHandle<'static, FavorState<BackendData>>) {
        if let Some(token) = self.screen_off_timer.take() {
            handle.remove(token);
        }
    }

    /// Cancel the current auto-lock timer if armed.
    pub fn cancel_lock_timer(&mut self, handle: &LoopHandle<'static, FavorState<BackendData>>) {
        if let Some(token) = self.lock_timer.take() {
            handle.remove(token);
        }
    }

    /// Arm (or re-arm) the screen-off timer according to `screen_off_min` and inhibition state.
    pub fn arm_screen_off_timer(&mut self, handle: &LoopHandle<'static, FavorState<BackendData>>) {
        self.cancel_screen_off_timer(handle);
        if self.screen_off || self.effective_inhibited || self.screen_off_min == 0 {
            return;
        }

        let duration = Duration::from_secs(u64::from(self.screen_off_min) * 60);
        let timer = Timer::from_duration(duration);
        match handle.insert_source(timer, |_, _, data| {
            data.idle.screen_off_timer = None;
            data.sync_idle_inhibitors();
            if !data.idle.effective_inhibited && data.idle.screen_off_min > 0 {
                info!(
                    minutes = data.idle.screen_off_min,
                    "Compositor idle timeout reached, fading displays out"
                );
                data.start_screen_fade();
            }
            TimeoutAction::Drop
        }) {
            Ok(token) => self.screen_off_timer = Some(token),
            Err(err) => warn!("Failed to arm compositor screen-off timer: {err}"),
        }
    }

    /// Arm (or re-arm) the auto-lock timer according to `lock_after_min`, lock, and inhibition state.
    pub fn arm_lock_timer(
        &mut self,
        handle: &LoopHandle<'static, FavorState<BackendData>>,
        already_locked: bool,
    ) {
        self.cancel_lock_timer(handle);
        if already_locked || self.effective_inhibited || self.lock_after_min == 0 {
            return;
        }

        let duration = Duration::from_secs(u64::from(self.lock_after_min) * 60);
        let timer = Timer::from_duration(duration);
        match handle.insert_source(timer, |_, _, data| {
            data.idle.lock_timer = None;
            data.sync_idle_inhibitors();
            if !data.idle.effective_inhibited
                && data.idle.lock_after_min > 0
                && !data.is_session_locked()
            {
                info!(
                    minutes = data.idle.lock_after_min,
                    "Compositor idle lock timeout reached, locking session"
                );
                data.lock_builtin_session();
            }
            TimeoutAction::Drop
        }) {
            Ok(token) => self.lock_timer = Some(token),
            Err(err) => warn!("Failed to arm compositor auto-lock timer: {err}"),
        }
    }

    /// Returns `true` if a screen-off timer is currently armed.
    pub fn has_screen_off_timer(&self) -> bool {
        self.screen_off_timer.is_some()
    }

    /// Returns `true` if an auto-lock timer is currently armed.
    pub fn has_lock_timer(&self) -> bool {
        self.lock_timer.is_some()
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Fades the screen out (darkening + lower backlight, ~3 s), then turns the displays off.
    /// Any input meanwhile brings the screen straight back ([`Self::cancel_screen_fade`]).
    fn start_screen_fade(&mut self) {
        if self.idle.fade_timer.is_some() || self.idle.screen_off {
            return;
        }
        if !self.wm.animations_enabled() {
            self.finish_screen_fade();
            return;
        }
        self.idle.fade_backlight = Backlight::now();
        self.remember_kbd_backlight();
        let started = std::time::Instant::now();
        let timer = Timer::from_duration(SCREEN_FADE_TICK);
        match self.handle.insert_source(timer, move |_, _, data| {
            let t = (started.elapsed().as_secs_f32() / SCREEN_FADE_DURATION.as_secs_f32()).min(1.0);
            // Slow at first (a gentle dim), then into black.
            let e = t * t * (3.0 - 2.0 * t);
            set_screen_fade(e);
            if let Some(b) = data.idle.fade_backlight.as_ref() {
                let k = 1.0 - (1.0 - SCREEN_FADE_BACKLIGHT_FLOOR) * e;
                b.write(((b.raw as f32 * k).round() as u64).max(1));
            }
            // The keyboard light goes all the way down (in its own steps).
            // In the background (the LED can be slow to answer); only changed steps are sent.
            if let Some((level, _)) = data.idle.kbd_level {
                let want = (level as f32 * (1.0 - e)).round() as u32;
                if data.idle.kbd_fade_sent != Some(want) {
                    data.idle.kbd_fade_sent = Some(want);
                    favor_sys::hardware::set_kbd_backlight_async(want);
                }
            }
            data.mark_dirty();
            if t >= 1.0 {
                data.idle.fade_timer = None;
                data.finish_screen_fade();
                TimeoutAction::Drop
            } else {
                TimeoutAction::ToDuration(SCREEN_FADE_TICK)
            }
        }) {
            Ok(token) => self.idle.fade_timer = Some(token),
            Err(err) => {
                warn!("Failed to start the screen fade: {err}");
                self.finish_screen_fade();
            }
        }
    }

    /// End of the fade: displays off, then the backlight back to its level for the wake-up.
    fn finish_screen_fade(&mut self) {
        self.idle.screen_off = true;
        self.backend_data.set_dpms(false);
        self.kbd_backlight_off();
        if let Some(b) = self.idle.fade_backlight.take() {
            b.write(b.raw);
        }
        set_screen_fade(0.0);
    }

    /// Input during the fade: the screen comes back at once.
    fn cancel_screen_fade(&mut self) {
        if let Some(token) = self.idle.fade_timer.take() {
            self.handle.remove(token);
            if let Some(b) = self.idle.fade_backlight.take() {
                b.write(b.raw);
            }
            self.restore_kbd_backlight();
            set_screen_fade(0.0);
            self.mark_dirty();
        }
    }

    /// Notes the keyboard light's level before the screen goes off (once per screen-off).
    fn remember_kbd_backlight(&mut self) {
        if self.idle.kbd_level.is_none() {
            // Last level read by the status worker: reading the LED here could hang.
            self.idle.kbd_level = self.builtin_shell.system_status().kbd_light.filter(|(cur, _)| *cur > 0);
            self.idle.kbd_fade_sent = None;
        }
    }

    /// Screen off: the keyboard light off too (the fade already brought it down).
    fn kbd_backlight_off(&mut self) {
        self.remember_kbd_backlight();
        if self.idle.kbd_level.is_some() {
            favor_sys::hardware::set_kbd_backlight_async(0);
        }
    }

    /// Screen back: the keyboard light back at its level.
    fn restore_kbd_backlight(&mut self) {
        if let Some((level, _)) = self.idle.kbd_level.take() {
            favor_sys::hardware::set_kbd_backlight_async(level);
        }
    }

    /// Notify idle protocols and reset compositor idle timers on any user input.
    pub fn notify_user_activity(&mut self) {
        self.idle.notifier.notify_activity(&self.seat);
        self.cancel_screen_fade();

        if self.idle.screen_off {
            self.idle.screen_off = false;
            info!("User activity detected, waking displays");
            self.backend_data.set_dpms(true);
            self.restore_kbd_backlight();
            self.mark_dirty();
        }

        let handle = self.handle.clone();
        let locked = self.is_session_locked();
        self.idle.arm_screen_off_timer(&handle);
        self.idle.arm_lock_timer(&handle, locked);
    }

    /// Triggers the idle DPMS screen-off timeout immediately (used by tests and power management).
    pub fn trigger_idle_screen_off(&mut self) {
        let handle = self.handle.clone();
        self.idle.cancel_screen_off_timer(&handle);
        self.sync_idle_inhibitors();
        if !self.idle.effective_inhibited && self.idle.screen_off_min > 0 && !self.idle.screen_off {
            self.idle.screen_off = true;
            self.backend_data.set_dpms(false);
            self.kbd_backlight_off();
        }
    }

    /// Turns the displays off now (lid closed with «Turn off screen»); input turns them on.
    pub fn screen_off_now(&mut self) {
        self.cancel_screen_fade();
        self.idle.screen_off = true;
        self.backend_data.set_dpms(false);
        self.kbd_backlight_off();
    }

    /// Triggers the idle auto-lock timeout immediately (used by tests).
    pub fn trigger_idle_lock(&mut self) {
        let handle = self.handle.clone();
        self.idle.cancel_lock_timer(&handle);
        self.sync_idle_inhibitors();
        if !self.idle.effective_inhibited
            && self.idle.lock_after_min > 0
            && !self.is_session_locked()
        {
            self.lock_builtin_session();
        }
    }

    /// Re-evaluate active idle inhibitors, pruning dead surfaces and updating `ext-idle-notify`
    /// plus the compositor's screen-off and auto-lock timers.
    pub fn sync_idle_inhibitors(&mut self) {
        self.idle.inhibitors.retain(|surface| surface.alive());

        let active_ws = self.wm.workspaces.active();
        let locked = self.is_session_locked();

        let inhibited = self.idle.inhibitors.iter().any(|surface| {
            if !surface.alive() {
                return false;
            }
            if locked {
                // Only lock surfaces can inhibit while the session is locked.
                return self.session_lock.has_surface(surface);
            }

            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }

            if let Some(win) = self.wm.window_for_surface(&root) {
                return !win.minimized && win.workspace == active_ws && win.window.alive();
            }

            // Layer surfaces or standalone surfaces remain active as long as mapped or alive.
            let is_layer = self.space.outputs().any(|o| {
                let map = layer_map_for_output(o);
                map.layer_for_surface(&root, WindowSurfaceType::ALL).is_some()
            });
            is_layer || self.space.outputs().next().is_some()
        });

        // A fullscreen window (a game, a film) keeps the screen on and unlocked, as on other
        // systems: many games never ask (no idle-inhibit), and a lock over a fullscreen game
        // ended in a black screen after unlocking.
        let fullscreen = !locked
            && self.space.outputs().any(|o| {
                o.user_data()
                    .get::<crate::shell::FullscreenSurface>()
                    .and_then(|f| f.get())
                    .is_some_and(|w| w.alive())
            });
        let inhibited = inhibited || fullscreen;

        if inhibited != self.idle.effective_inhibited {
            self.idle.effective_inhibited = inhibited;
            self.idle.notifier.set_is_inhibited(inhibited);
            debug!(inhibited, "Updated effective idle inhibition state");

            let handle = self.handle.clone();
            if inhibited {
                self.idle.cancel_screen_off_timer(&handle);
                self.idle.cancel_lock_timer(&handle);
                if self.idle.screen_off {
                    self.idle.screen_off = false;
                    self.backend_data.set_dpms(true);
                    self.mark_dirty();
                }
            } else {
                self.idle.arm_screen_off_timer(&handle);
                self.idle.arm_lock_timer(&handle, locked);
            }
        }
    }
}

impl<BackendData: Backend + 'static> IdleNotifierHandler for FavorState<BackendData> {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle.notifier
    }
}

impl<BackendData: Backend + 'static> IdleInhibitHandler for FavorState<BackendData> {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle.inhibitors.push(surface);
        self.sync_idle_inhibitors();
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        if let Some(pos) = self.idle.inhibitors.iter().position(|s| s == &surface) {
            self.idle.inhibitors.remove(pos);
        }
        self.sync_idle_inhibitors();
    }
}
