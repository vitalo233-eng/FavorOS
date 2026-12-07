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

use crate::state::{Backend, WiliState};

/// Default idle timeout before turning displays off (minutes) when not configured.
pub const DEFAULT_SCREEN_OFF_MIN: u32 = 10;

/// Combined idle-notify, idle-inhibit, and compositor screen-off DPMS timer state.
#[derive(Debug)]
pub struct IdleState<BackendData: Backend + 'static> {
    pub notifier: IdleNotifierState<WiliState<BackendData>>,
    pub _inhibit_manager: IdleInhibitManagerState,
    inhibitors: Vec<WlSurface>,
    effective_inhibited: bool,
    screen_off_min: u32,
    screen_off: bool,
    screen_off_timer: Option<RegistrationToken>,
}

impl<BackendData: Backend + 'static> IdleState<BackendData> {
    pub fn new(
        dh: &DisplayHandle,
        handle: &LoopHandle<'static, WiliState<BackendData>>,
        screen_off_min: u32,
    ) -> Self {
        let notifier = IdleNotifierState::new(dh, handle.clone());
        let inhibit_manager = IdleInhibitManagerState::new::<WiliState<BackendData>>(dh);
        let mut state = Self {
            notifier,
            _inhibit_manager: inhibit_manager,
            inhibitors: Vec::new(),
            effective_inhibited: false,
            screen_off_min,
            screen_off: false,
            screen_off_timer: None,
        };
        state.arm_screen_off_timer(handle);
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

    /// Update the configured screen-off timeout (minutes; 0 = disabled).
    pub fn set_screen_off_minutes(
        &mut self,
        minutes: u32,
        handle: &LoopHandle<'static, WiliState<BackendData>>,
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

    /// Cancel the current screen-off timer if armed.
    pub fn cancel_screen_off_timer(&mut self, handle: &LoopHandle<'static, WiliState<BackendData>>) {
        if let Some(token) = self.screen_off_timer.take() {
            handle.remove(token);
        }
    }

    /// Arm (or re-arm) the screen-off timer according to `screen_off_min` and inhibition state.
    pub fn arm_screen_off_timer(&mut self, handle: &LoopHandle<'static, WiliState<BackendData>>) {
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
}

impl<BackendData: Backend + 'static> WiliState<BackendData> {
    /// Notify idle protocols and reset the compositor screen-off timer on any user input.
    pub fn notify_user_activity(&mut self) {
        self.idle.notifier.notify_activity(&self.seat);

        if self.idle.screen_off {
            self.idle.screen_off = false;
            info!("User activity detected, waking displays");
            self.backend_data.set_dpms(true);
            self.mark_dirty();
        }

        let handle = self.handle.clone();
        self.idle.arm_screen_off_timer(&handle);
    }

    /// Re-evaluate active idle inhibitors, pruning dead surfaces and updating `ext-idle-notify`
    /// plus the compositor's screen-off timer.
    pub fn sync_idle_inhibitors(&mut self) {
        self.idle.inhibitors.retain(|surface| surface.alive());

        let active_ws = self.wm.workspaces.active();
        let locked = self.session_lock.is_locked();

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
                if self.idle.screen_off {
                    self.idle.screen_off = false;
                    self.backend_data.set_dpms(true);
                    self.mark_dirty();
                }
            } else {
                self.idle.arm_screen_off_timer(&handle);
            }
        }
    }
}

impl<BackendData: Backend + 'static> IdleNotifierHandler for WiliState<BackendData> {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle.notifier
    }
}

impl<BackendData: Backend + 'static> IdleInhibitHandler for WiliState<BackendData> {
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
