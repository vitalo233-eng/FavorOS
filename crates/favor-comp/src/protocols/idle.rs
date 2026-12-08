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
                data.idle.screen_off = true;
                info!(
                    minutes = data.idle.screen_off_min,
                    "Compositor idle timeout reached, turning displays off"
                );
                data.backend_data.set_dpms(false);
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
    /// Notify idle protocols and reset compositor idle timers on any user input.
    pub fn notify_user_activity(&mut self) {
        self.idle.notifier.notify_activity(&self.seat);

        if self.idle.screen_off {
            self.idle.screen_off = false;
            info!("User activity detected, waking displays");
            self.backend_data.set_dpms(true);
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
        }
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
