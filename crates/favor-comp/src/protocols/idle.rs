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
pub(crate) struct Backlight {
    dir: std::path::PathBuf,
    pub(crate) raw: u64,
    pub(crate) max: u64,
}

impl Backlight {
    pub(crate) fn now() -> Option<Self> {
        let dir = std::fs::read_dir("/sys/class/backlight").ok()?.flatten().next()?.path();
        let number = |f: &str| std::fs::read_to_string(dir.join(f)).ok()?.trim().parse().ok();
        let (raw, max) = (number("brightness")?, number("max_brightness")?);
        Some(Self { dir, raw, max })
    }

    pub(crate) fn write(&self, raw: u64) {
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
    /// Settings → Power: sleep after this long without input (battery or mains value).
    suspend_timer: Option<RegistrationToken>,
    suspend_min: u32,
    /// Running screen fade-out: its tick timer and the backlight level to come back to.
    fade_timer: Option<RegistrationToken>,
    pub(crate) fade_backlight: Option<Backlight>,
    /// Keyboard backlight level (and max) when the screen started going off; it fades with the
    /// screen and comes back with it.
    kbd_level: Option<(u32, u32)>,
    /// Last keyboard-light step sent during the fade (avoids re-sending the same level).
    kbd_fade_sent: Option<u32>,
    /// Quick settings → «Keep awake», until turned off or signed out.
    keep_awake: bool,
    /// Programs that asked over D-Bus.
    holds: Vec<favor_shell::notify::AwakeHold>,
    /// When the services were last told that the person is here.
    told_used_at: Option<std::time::Instant>,
    /// Off by order (lid closed): the resting clock does not come on.
    forced_dark: bool,
    /// The level to come back to after the light of the resting clock.
    pub(crate) rest_backlight: Option<Backlight>,
    woken_at: Option<std::time::Instant>,
}

/// How often programs that ask for the idle time learn that there was input.
const USED_NEWS_EVERY: Duration = Duration::from_secs(5);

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
            suspend_timer: None,
            suspend_min: 0,
            fade_timer: None,
            fade_backlight: None,
            kbd_level: None,
            kbd_fade_sent: None,
            keep_awake: false,
            holds: Vec::new(),
            told_used_at: None,
            forced_dark: false,
            rest_backlight: None,
            woken_at: None,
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

    /// Off by order, not for want of use.
    pub fn is_forced_dark(&self) -> bool {
        self.forced_dark
    }

    /// The input being handled now has woken the screen.
    pub fn just_woken(&self) -> bool {
        self.woken_at.is_some_and(|t| t.elapsed() < Duration::from_millis(80))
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

    pub fn cancel_suspend_timer(&mut self, handle: &LoopHandle<'static, FavorState<BackendData>>) {
        if let Some(token) = self.suspend_timer.take() {
            handle.remove(token);
        }
    }

    /// Arm (or re-arm) automatic sleep after `minutes` without input (0 = never).
    pub fn suspend_minutes(&self) -> u32 {
        self.suspend_min
    }

    pub fn arm_suspend_timer(&mut self, handle: &LoopHandle<'static, FavorState<BackendData>>, minutes: u32) {
        self.cancel_suspend_timer(handle);
        self.suspend_min = minutes;
        if self.effective_inhibited || minutes == 0 {
            return;
        }
        let timer = Timer::from_duration(Duration::from_secs(u64::from(minutes) * 60));
        match handle.insert_source(timer, move |_, _, data| {
            data.idle.suspend_timer = None;
            data.sync_idle_inhibitors();
            if !data.idle.effective_inhibited {
                info!(minutes, "Idle sleep timeout reached, suspending");
                data.auto_suspend();
            }
            TimeoutAction::Drop
        }) {
            Ok(token) => self.suspend_timer = Some(token),
            Err(err) => warn!("Failed to arm the idle sleep timer: {err}"),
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
            // With the clock to come it only gets dim; the rest of the way goes with the clock.
            set_screen_fade(if data.always_on_wanted() { e * 0.55 } else { e });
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
        self.screen_dark_changed(true);
        self.idle.forced_dark = false;
        self.rest_begins();
        self.end_light_preview();
        if self.always_on_wanted() {
            let faded = self.idle.fade_backlight.take();
            let light = self.idle.rest_backlight.take().or(faded).or_else(Backlight::now);
            self.borrow_light(light);
            self.builtin_shell.rest.goes_on_from(screen_fade(), Backlight::now().map_or(0.0, |b| b.raw as f32));
            set_screen_fade(0.0);
            self.kbd_backlight_off();
            self.screen_darkens();
            return;
        }
        self.dark_at_once();
        self.kbd_backlight_off();
        if let Some(b) = self.idle.fade_backlight.take() {
            b.write(b.raw);
        }
        set_screen_fade(0.0);
    }

    /// The screen goes to rest at once (power button), with the clock when it is wanted.
    pub(crate) fn screen_to_rest(&mut self) {
        self.cancel_screen_fade();
        if !self.idle.screen_off {
            self.finish_screen_fade();
        }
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
            self.light_is_back();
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
        if self.idle.told_used_at.is_none_or(|t| t.elapsed() >= USED_NEWS_EVERY) {
            self.idle.told_used_at = Some(std::time::Instant::now());
            self.builtin_shell.tell_services(|c| c.used());
        }

        if self.idle.screen_off {
            self.wake_displays();
            info!("User activity detected, waking displays");
            self.restore_kbd_backlight();
            self.mark_dirty();
        }

        let handle = self.handle.clone();
        let locked = self.is_session_locked();
        self.idle.arm_screen_off_timer(&handle);
        self.idle.arm_lock_timer(&handle, locked);
        let sleep_min = self.idle_sleep_minutes();
        self.idle.arm_suspend_timer(&handle, sleep_min);
    }

    /// What looks around often rests while nobody sees the screen, and catches up at once.
    fn screen_dark_changed(&mut self, dark: bool) {
        crate::watchdog::SCREEN_DARK.store(dark, std::sync::atomic::Ordering::Relaxed);
        self.pocket_dark_changed(dark);
        self.nfc_watched();
        if !dark {
            self.sys_poll_now();
        }
    }

    fn wake_displays(&mut self) {
        self.idle.screen_off = false;
        self.screen_dark_changed(false);
        self.idle.forced_dark = false;
        self.idle.woken_at = Some(std::time::Instant::now());
        self.screen_lights_up();
    }

    /// Quick settings → «Keep awake».
    pub fn toggle_keep_awake(&mut self) {
        self.idle.keep_awake = !self.idle.keep_awake;
        self.awake_changed();
    }

    /// The programs that keep the screen on, or only the computer awake, have changed.
    pub fn set_awake_holds(&mut self, holds: Vec<favor_shell::notify::AwakeHold>) {
        self.idle.holds = holds;
        self.awake_changed();
    }

    pub(crate) fn awake_changed(&mut self) {
        self.sync_idle_inhibitors();
        // Held or let go of, sleep is counted anew from here.
        let handle = self.handle.clone();
        self.idle.cancel_suspend_timer(&handle);
        if !self.idle.effective_inhibited {
            let sleep_min = self.idle_sleep_minutes();
            self.idle.arm_suspend_timer(&handle, sleep_min);
        }
    }

    /// Settings → Power: minutes without input before sleep, on battery or on mains (a
    /// computer without a battery counts as on mains).
    pub fn idle_sleep_minutes(&self) -> u32 {
        // Asked to stay awake: also under the lock screen, where the screen itself may go off.
        // Others are online through this device while the hotspot is on, which ends by itself when
        // nobody is. Asleep, remote help would break off.
        if self.is_remote_help_active() || self.idle.keep_awake || !self.idle.holds.is_empty() || self.builtin_shell.shares_internet() {
            return 0;
        }
        // This runs on every input event, and the firmware of a phone takes its time to answer:
        // asked at most every 30 s, aside; until then the last answer counts.
        type Known = (Option<std::time::Instant>, Option<bool>);
        static ON_BATTERY: std::sync::Mutex<Known> = std::sync::Mutex::new((None, None));
        let on_battery = {
            let mut g = ON_BATTERY.lock().unwrap_or_else(|e| e.into_inner());
            if g.0.is_none_or(|t| t.elapsed() >= Duration::from_secs(30)) {
                g.0 = Some(std::time::Instant::now());
                std::thread::spawn(|| {
                    let v = favor_sys::power::read_battery_details().is_some() && !favor_sys::power::read_ac_online();
                    ON_BATTERY.lock().unwrap_or_else(|e| e.into_inner()).1 = Some(v);
                });
            }
            g.1.unwrap_or_else(|| {
                let st = self.builtin_shell.system_status();
                st.battery.is_some() && !st.charging
            })
        };
        let p = &self.wm.settings.power;
        if on_battery {
            p.suspend_battery_min
        } else {
            p.suspend_ac_min
        }
    }

    /// Triggers the idle DPMS screen-off timeout immediately (used by tests and power management).
    pub fn trigger_idle_screen_off(&mut self) {
        let handle = self.handle.clone();
        self.idle.cancel_screen_off_timer(&handle);
        self.sync_idle_inhibitors();
        if !self.idle.effective_inhibited && self.idle.screen_off_min > 0 && !self.idle.screen_off {
            self.finish_screen_fade();
        }
    }

    /// Turns the displays off now (lid closed with «Turn off screen»); input turns them on.
    pub fn screen_off_now(&mut self) {
        self.cancel_screen_fade();
        self.idle.screen_off = true;
        self.screen_dark_changed(true);
        self.idle.forced_dark = true;
        self.rest_begins();
        self.end_light_preview();
        self.dark_at_once();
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
        self.nfc_watched();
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
            && self.space.outputs().any(|o| self.wm.fullscreen_on(&o.name(), self.wm.workspaces.active()).is_some());
        // A call rings until it is answered or given up; nobody looks for the screen in the dark.
        let rings = self.calls.lights_up();
        let asked = rings || !locked && (self.idle.keep_awake || self.idle.holds.iter().any(|h| !h.sleep_only));
        let inhibited = inhibited || fullscreen || asked;
        self.show_who_keeps_awake();

        if inhibited != self.idle.effective_inhibited {
            self.idle.effective_inhibited = inhibited;
            self.idle.notifier.set_is_inhibited(inhibited);
            debug!(inhibited, "Updated effective idle inhibition state");

            let handle = self.handle.clone();
            if inhibited {
                self.idle.cancel_screen_off_timer(&handle);
                self.idle.cancel_lock_timer(&handle);
                self.idle.cancel_suspend_timer(&handle);
                if self.idle.screen_off {
                    self.wake_displays();
                    self.mark_dirty();
                }
            } else {
                self.idle.arm_screen_off_timer(&handle);
                self.idle.arm_lock_timer(&handle, locked);
                let sleep_min = self.idle_sleep_minutes();
                self.idle.arm_suspend_timer(&handle, sleep_min);
            }
        }
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Names the program on the «Keep awake» tile: one that asked over D-Bus, else the one whose
    /// window does it.
    pub(crate) fn show_who_keeps_awake(&mut self) {
        let asked = self.idle.holds.last().map(|h| h.app.clone()).or_else(|| {
            self.idle.inhibitors.iter().rev().find_map(|s| {
                let mut root = s.clone();
                while let Some(parent) = get_parent(&root) {
                    root = parent;
                }
                self.wm.window_for_surface(&root).map(|w| w.window.app_id_and_title().0)
            })
        });
        let by = asked.map(|app| self.program_title(&app)).unwrap_or_default();
        let on = self.idle.keep_awake;
        self.builtin_shell.set_keep_awake(on, &by);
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
