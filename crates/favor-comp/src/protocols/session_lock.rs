use std::collections::HashMap;

use smithay::{
    backend::renderer::Color32F,
    input::pointer::{CursorImageStatus, MotionEvent},
    output::Output,
    reexports::{
        wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1,
        wayland_server::{
            protocol::{wl_output::WlOutput, wl_surface::WlSurface},
            DisplayHandle, Resource,
        },
    },
    utils::{Logical, Point, Size, SERIAL_COUNTER as SCOUNTER},
    wayland::session_lock::{
        LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker,
    },
};
use tracing::{info, warn};

use crate::{
    focus::{KeyboardFocusTarget, PointerFocusTarget},
    protocols::security::{filter_for, ProtocolGlobal},
    state::{Backend, FavorState},
};

/// Solid dark color shown while locked whenever a lock surface is missing or the locker crashed.
pub const LOCK_FALLBACK_COLOR: Color32F = Color32F::new(0.04, 0.06, 0.11, 1.0);

/// Compositor session-lock state implementing `ext-session-lock-v1`.
///
/// Once locked, the session stays locked until the lock client explicitly sends
/// `unlock_and_destroy`. If the lock client crashes, the session remains locked with
/// `LOCK_FALLBACK_COLOR` and never reveals client windows.
#[derive(Debug)]
pub struct SessionLock {
    pub manager_state: SessionLockManagerState,
    locked: bool,
    active_lock: Option<ExtSessionLockV1>,
    pending_confirmation: Option<SessionLocker>,
    surfaces: HashMap<String, LockSurface>,
}

impl SessionLock {
    pub fn new<BackendData: Backend + 'static>(dh: &DisplayHandle) -> Self {
        let manager_state = SessionLockManagerState::new::<FavorState<BackendData>, _>(
            dh,
            filter_for(ProtocolGlobal::ExtSessionLock),
        );
        Self {
            manager_state,
            locked: false,
            active_lock: None,
            pending_confirmation: None,
            surfaces: HashMap::new(),
        }
    }

    /// Returns true whenever the session is locked (even if the lock client crashed).
    #[inline]
    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Confirm the pending `ext_session_lock_v1.locked` event once a locked frame is presented.
    pub fn confirm_lock(&mut self) {
        if let Some(locker) = self.pending_confirmation.take() {
            locker.lock();
        }
    }

    /// Returns the alive `LockSurface` for `output`, if any.
    pub fn surface_for_output(&self, output: &Output) -> Option<&LockSurface> {
        let surface = self.surfaces.get(&output.name())?;
        surface.alive().then_some(surface)
    }

    /// Returns any alive `LockSurface` (for fallback keyboard focus).
    pub fn any_alive_surface(&self) -> Option<LockSurface> {
        self.surfaces.values().find(|s| s.alive()).cloned()
    }

    /// Returns true if `wl_surface` belongs to an active lock surface.
    pub fn has_surface(&self, wl_surface: &WlSurface) -> bool {
        self.surfaces
            .values()
            .any(|s| s.alive() && s.wl_surface() == wl_surface)
    }

    /// Iterate over all alive lock surfaces.
    pub fn alive_surfaces(&self) -> impl Iterator<Item = &LockSurface> {
        self.surfaces.values().filter(|s| s.alive())
    }

    /// Remove dead lock surfaces (e.g. after locker crash) while keeping `locked == true`.
    pub fn prune_dead_surfaces(&mut self) -> bool {
        let before = self.surfaces.len();
        self.surfaces.retain(|_, s| s.alive());
        self.surfaces.len() != before
    }

    /// Re-configure lock surface size if an output's mode or scale changes while locked.
    pub fn reconfigure_output(&self, output: &Output) {
        if let Some(surface) = self.surface_for_output(output) {
            if let Some(size) = logical_output_size(output) {
                surface.with_pending_state(|state| {
                    state.size = Some(size);
                });
                surface.send_configure();
            }
        }
    }

    /// Hit-test the lock surface under `pos` while locked.
    pub fn surface_under(
        &self,
        output: &Output,
        output_loc: Point<i32, Logical>,
    ) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
        let lock_surface = self.surface_for_output(output)?;
        Some((
            PointerFocusTarget::from(lock_surface.wl_surface()),
            output_loc.to_f64(),
        ))
    }
}

fn logical_output_size(output: &Output) -> Option<Size<u32, Logical>> {
    let mode = output.current_mode()?;
    let scale = output.current_scale().fractional_scale();
    let logical: Size<i32, Logical> = output
        .current_transform()
        .transform_size(mode.size)
        .to_f64()
        .to_logical(scale)
        .to_i32_round();
    Some(Size::from((logical.w.max(1) as u32, logical.h.max(1) as u32)))
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Focus the lock surface for the output under the pointer (or any alive lock surface),
    /// or clear keyboard focus if no lock surface is alive.
    pub fn focus_lock_surface(&mut self) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let target = self
            .space
            .output_under(self.pointer.current_location())
            .next()
            .and_then(|o| self.session_lock.surface_for_output(o).cloned())
            .or_else(|| self.session_lock.any_alive_surface())
            .map(KeyboardFocusTarget::LockSurface);
        keyboard.set_focus(self, target, SCOUNTER.next_serial());
    }
}

impl<BackendData: Backend + 'static> SessionLockHandler for FavorState<BackendData> {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock.manager_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if self.session_lock.locked {
            // If an existing locker is still alive, reject the duplicate lock request by
            // dropping `confirmation` (which emits `ext_session_lock_v1.finished`).
            let existing_alive = self
                .session_lock
                .active_lock
                .as_ref()
                .is_some_and(Resource::is_alive);
            if existing_alive {
                warn!("Rejecting duplicate session lock request while already locked");
                drop(confirmation);
                return;
            }
            // Previous locker crashed while locked: allow a recovery locker to take over.
            info!("Previous session locker died; accepting recovery locker");
            self.session_lock.surfaces.clear();
        }

        info!("Session locked via ext-session-lock-v1");
        self.session_lock.locked = true;
        self.session_lock.active_lock = Some(confirmation.ext_session_lock().clone());
        self.session_lock.surfaces.clear();

        // Revoke all input focus, grabs, and drag state from regular desktop clients.
        self.dnd_icon = None;
        self.wm.cursor_override = None;
        self.cursor_status = CursorImageStatus::default_named();

        let serial = SCOUNTER.next_serial();
        self.wm_set_active_id(None);
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.unset_grab(self);
            keyboard.set_focus(self, None, serial);
        }
        let pointer = self.pointer.clone();
        let loc = pointer.current_location();
        pointer.unset_grab(self, serial, self.clock.now().as_millis());
        pointer.motion(
            self,
            None,
            &MotionEvent {
                location: loc,
                serial,
                time: self.clock.now().as_millis(),
            },
        );
        pointer.frame(self);
        if let Some(touch) = self.seat.get_touch() {
            touch.unset_grab(self);
        }

        // If running headless (no outputs), confirm immediately; otherwise confirm once the
        // locked frame is rendered.
        if self.space.outputs().next().is_none() {
            confirmation.lock();
        } else {
            self.session_lock.pending_confirmation = Some(confirmation);
        }

        self.sync_idle_inhibitors();
        self.sync_wallpaper_lock_target();
        self.mark_dirty();
    }

    fn unlock(&mut self) {
        info!("Session unlocked via ext-session-lock-v1");
        self.session_lock.locked = false;
        self.session_lock.active_lock = None;
        self.session_lock.pending_confirmation = None;
        self.session_lock.surfaces.clear();

        self.wm_focus_top_on_active_workspace();
        self.sync_idle_inhibitors();
        self.sync_wallpaper_lock_target();
        self.mark_dirty();
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: WlOutput) {
        let Some(output) = Output::from_resource(&wl_output)
            .or_else(|| self.space.outputs().next().cloned())
        else {
            warn!("Ignoring lock surface without a matching output");
            return;
        };

        if let Some(size) = logical_output_size(&output) {
            surface.with_pending_state(|state| {
                state.size = Some(size);
            });
        }

        self.session_lock
            .surfaces
            .insert(output.name(), surface.clone());

        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(
                self,
                Some(KeyboardFocusTarget::LockSurface(surface)),
                SCOUNTER.next_serial(),
            );
        }

        self.mark_dirty();
    }
}
