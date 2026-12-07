use std::{convert::TryInto, process::Command, sync::atomic::Ordering};

use smithay::{
    backend::{
        input::{
            self, AbsolutePositionEvent, Axis, AxisSource, Device, DeviceCapability, Event,
            GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent as _,
            GestureSwipeUpdateEvent as _, InputBackend, InputEvent, KeyState, KeyboardKeyEvent,
            PointerAxisEvent, PointerButtonEvent, PointerMotionEvent, ProximityState,
            TabletToolButtonEvent, TabletToolEvent, TabletToolProximityEvent, TabletToolTipEvent,
            TabletToolTipState, TouchEvent,
        },
        renderer::DebugFlags,
        session::Session,
    },
    desktop::{layer_map_for_output, WindowSurfaceType},
    input::{
        keyboard::{keysyms as xkb, FilterResult, Keysym, ModifiersState},
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent,
            GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
            GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent,
            RelativeMotionEvent,
        },
        touch::{DownEvent, UpEvent},
    },
    output::{Output, Scale},
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1,
        wayland_server::{protocol::wl_pointer, DisplayHandle},
    },
    utils::{Logical, Point, Serial, Transform, SERIAL_COUNTER as SCOUNTER},
    wayland::{
        compositor::with_states,
        input_method::InputMethodSeat,
        keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitorSeat,
        pointer_constraints::{with_pointer_constraint, PointerConstraint},
        seat::WaylandFocus,
        shell::wlr_layer::{KeyboardInteractivity, Layer as WlrLayer, LayerSurfaceCachedState},
        tablet_manager::{TabletDescriptor, TabletSeatTrait},
    },
};
use tracing::{debug, error, info, warn};

use crate::{
    focus::PointerFocusTarget,
    shell::FullscreenSurface,
    state::Backend,
    udev::UdevData,
    wm::{cursor_for_resize_edge, SnapZone, WindowSnapState},
    WiliState,
};

const BTN_LEFT: u32 = 0x110;

impl<BackendData: Backend + 'static> WiliState<BackendData> {
    fn process_common_key_action(&mut self, action: KeyAction) {
        match action {
            KeyAction::None => (),

            KeyAction::Quit => {
                info!("Quitting compositor.");
                self.running.store(false, Ordering::SeqCst);
            }

            KeyAction::Run(cmd) => {
                info!(cmd, "Starting program");
                if let Err(e) = Command::new(&cmd)
                    .env("WAYLAND_DISPLAY", &self.socket_name)
                    .spawn()
                {
                    error!(cmd, err = %e, "Failed to start program");
                }
            }

            KeyAction::TogglePreview => {
                self.show_window_preview = !self.show_window_preview;
                self.mark_dirty();
            }

            KeyAction::ToggleDecorations => {
                for element in self.space.elements() {
                    #[allow(irrefutable_let_patterns)]
                    if let Some(toplevel) = element.0.toplevel() {
                        let mode_changed = toplevel.with_pending_state(|state| {
                            if let Some(current_mode) = state.decoration_mode {
                                let new_mode =
                                    if current_mode == zxdg_toplevel_decoration_v1::Mode::ClientSide {
                                        zxdg_toplevel_decoration_v1::Mode::ServerSide
                                    } else {
                                        zxdg_toplevel_decoration_v1::Mode::ClientSide
                                    };
                                state.decoration_mode = Some(new_mode);
                                true
                            } else {
                                false
                            }
                        });

                        if mode_changed && toplevel.is_initial_configure_sent() {
                            toplevel.send_pending_configure();
                        }
                    }
                }
                self.mark_dirty();
            }

            KeyAction::WmMaximize => {
                if let Some(id) = self.wm.active_window_id {
                    let _ = self.wm_maximize_window(id);
                }
            }

            KeyAction::WmRestoreOrMinimize => {
                if let Some(id) = self.wm.active_window_id {
                    let is_tiled = self
                        .wm
                        .window_by_id(id)
                        .is_some_and(|w| w.snap_state.is_tiled_or_maximized());
                    if is_tiled {
                        let _ = self.wm_restore_window(id);
                    } else {
                        let _ = self.wm_minimize_window(id);
                    }
                }
            }

            KeyAction::WmSnapLeft => {
                if let Some(id) = self.wm.active_window_id {
                    let cur = self.wm.window_by_id(id).map(|w| w.snap_state);
                    if cur == Some(WindowSnapState::Snapped(SnapZone::Right)) {
                        let _ = self.wm_restore_window(id);
                    } else {
                        let _ = self.wm_snap_window(id, SnapZone::Left);
                    }
                }
            }

            KeyAction::WmSnapRight => {
                if let Some(id) = self.wm.active_window_id {
                    let cur = self.wm.window_by_id(id).map(|w| w.snap_state);
                    if cur == Some(WindowSnapState::Snapped(SnapZone::Left)) {
                        let _ = self.wm_restore_window(id);
                    } else {
                        let _ = self.wm_snap_window(id, SnapZone::Right);
                    }
                }
            }

            KeyAction::WmWorkspace(ws) => {
                let _ = self.wm_switch_workspace(ws);
            }

            KeyAction::WmWorkspaceRel(delta) => {
                self.wm_switch_workspace_relative(delta);
            }

            KeyAction::WmMoveWorkspaceRel(delta) => {
                if let Some(id) = self.wm.active_window_id {
                    let current = self.wm.workspaces.active() as i32;
                    let count = self.wm.workspaces.count() as i32;
                    let target = (current + delta).clamp(1, count) as u32;
                    let _ = self.wm_move_window_to_workspace(id, target, true);
                }
            }

            KeyAction::WmClose => {
                if let Some(id) = self.wm.active_window_id {
                    let _ = self.wm_close_window(id);
                }
            }

            KeyAction::WmCycleFocus => {
                self.wm_cycle_focus();
            }

            other => {
                warn!(?other, "Unhandled backend-specific key action");
            }
        }
    }

    fn keyboard_key_to_action<B: InputBackend>(&mut self, evt: B::KeyboardKeyEvent) -> KeyAction {
        let keycode = evt.key_code();
        let state = evt.state();
        debug!(?keycode, ?state, "key");
        let serial = SCOUNTER.next_serial();
        let time = Event::time_msec(&evt);
        let mut suppressed_keys = self.suppressed_keys.clone();
        let Some(keyboard) = self.seat.get_keyboard() else {
            return KeyAction::None;
        };

        // While the session is locked, route all keyboard events exclusively to the lock surface
        // and block all compositor shortcuts.
        if self.session_lock.is_locked() {
            self.focus_lock_surface();
            keyboard.input::<(), _>(self, keycode, state, serial, time, |_, _, _| {
                FilterResult::Forward
            });
            return KeyAction::None;
        }

        for layer in self.layer_shell_state.layer_surfaces().rev() {
            let data = with_states(layer.wl_surface(), |states| {
                *states.cached_state.get::<LayerSurfaceCachedState>().current()
            });
            if data.keyboard_interactivity == KeyboardInteractivity::Exclusive
                && (data.layer == WlrLayer::Top || data.layer == WlrLayer::Overlay)
            {
                let surface = self.space.outputs().find_map(|o| {
                    let map = layer_map_for_output(o);
                    let found = map.layers().find(|l| l.layer_surface() == &layer).cloned();
                    std::mem::drop(map);
                    found
                });
                if let Some(surface) = surface {
                    keyboard.set_focus(self, Some(surface.into()), serial);
                    keyboard.input::<(), _>(self, keycode, state, serial, time, |_, _, _| {
                        FilterResult::Forward
                    });
                    return KeyAction::None;
                }
            }
        }

        let inhibited = self
            .space
            .element_under(self.pointer.current_location())
            .and_then(|(window, _)| {
                let surface = window.wl_surface()?;
                self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface)
            })
            .map(|inhibitor| inhibitor.is_active())
            .unwrap_or(false);

        if self.wm.reload_config_if_changed() {
            self.mark_dirty();
        }
        let shortcuts = self.wm.shortcuts.clone();

        let action = keyboard
            .input(self, keycode, state, serial, time, |_, modifiers, handle| {
                let keysym = handle.modified_sym();
                let evdev_code = keycode.raw().saturating_sub(8) as u16;

                debug!(
                    ?state,
                    mods = ?modifiers,
                    evdev = evdev_code,
                    keysym = ::xkbcommon::xkb::keysym_get_name(keysym),
                    "keysym"
                );

                if let KeyState::Pressed = state {
                    if !inhibited {
                        let action = lookup_wm_shortcut(&shortcuts, *modifiers, evdev_code)
                            .or_else(|| process_keyboard_shortcut(*modifiers, keysym));

                        if action.is_some() {
                            suppressed_keys.push(keycode);
                        }

                        action
                            .map(FilterResult::Intercept)
                            .unwrap_or(FilterResult::Forward)
                    } else {
                        FilterResult::Forward
                    }
                } else {
                    let suppressed = suppressed_keys.contains(&keycode);
                    if suppressed {
                        suppressed_keys.retain(|k| *k != keycode);
                        FilterResult::Intercept(KeyAction::None)
                    } else {
                        FilterResult::Forward
                    }
                }
            })
            .unwrap_or(KeyAction::None);

        self.suppressed_keys = suppressed_keys;
        action
    }

    fn on_pointer_button<B: InputBackend>(&mut self, evt: B::PointerButtonEvent) {
        let serial = SCOUNTER.next_serial();
        let button = evt.button_code();
        let state = wl_pointer::ButtonState::from(evt.state());
        let pointer_loc = self.pointer.current_location();

        if self.session_lock.is_locked() {
            if wl_pointer::ButtonState::Pressed == state {
                self.update_keyboard_focus(pointer_loc, serial);
            }
            let Ok(button_state) = state.try_into() else {
                return;
            };
            let pointer = self.pointer.clone();
            pointer.button(
                self,
                &ButtonEvent {
                    button,
                    state: button_state,
                    serial,
                    time: evt.time_msec(),
                },
            );
            pointer.frame(self);
            self.mark_dirty();
            return;
        }

        if wl_pointer::ButtonState::Pressed == state && button == BTN_LEFT && !self.pointer.is_grabbed() {
            let super_held = self
                .seat
                .get_keyboard()
                .is_some_and(|kb| kb.modifier_state().logo);

            // Super + Left-drag anywhere on a window moves it without forwarding the click.
            if super_held {
                if let Some((window, _)) = self.space.element_under(pointer_loc).map(|(w, p)| (w.clone(), p)) {
                    let _ = self.wm_focus_window(window.id());
                    let Ok(button_state) = state.try_into() else {
                        return;
                    };
                    self.start_compositor_move_grab(window, button, serial, pointer_loc);
                    let pointer = self.pointer.clone();
                    pointer.button(
                        self,
                        &ButtonEvent {
                            button,
                            state: button_state,
                            serial,
                            time: evt.time_msec(),
                        },
                    );
                    pointer.frame(self);
                    return;
                }
            }

            // 8 px edge/corner resize grab without forwarding the border click.
            if let Some((window, id, edges)) = self.wm_resize_edge_under(pointer_loc) {
                let _ = self.wm_focus_window(id);
                let Ok(button_state) = state.try_into() else {
                    return;
                };
                self.start_compositor_resize_grab(window, edges, button, serial, pointer_loc);
                let pointer = self.pointer.clone();
                pointer.button(
                    self,
                    &ButtonEvent {
                        button,
                        state: button_state,
                        serial,
                        time: evt.time_msec(),
                    },
                );
                pointer.frame(self);
                return;
            }
        }

        if wl_pointer::ButtonState::Pressed == state {
            self.update_keyboard_focus(pointer_loc, serial);
        }
        let Ok(button_state) = state.try_into() else {
            return;
        };
        let pointer = self.pointer.clone();
        pointer.button(
            self,
            &ButtonEvent {
                button,
                state: button_state,
                serial,
                time: evt.time_msec(),
            },
        );
        pointer.frame(self);
        self.mark_dirty();
    }

    fn update_hover_resize_cursor(&mut self, pos: Point<f64, Logical>) {
        if self.session_lock.is_locked() {
            if self.wm.cursor_override.take().is_some() {
                self.mark_dirty();
            }
            return;
        }
        if self.pointer.is_grabbed() {
            return;
        }
        let new_override = self
            .wm_resize_edge_under(pos)
            .and_then(|(_, _, edges)| cursor_for_resize_edge(edges));
        if self.wm.cursor_override != new_override {
            self.wm.cursor_override = new_override;
            self.mark_dirty();
        }
    }

    fn update_keyboard_focus(&mut self, location: Point<f64, Logical>, serial: Serial) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if self.session_lock.is_locked() {
            let target = self
                .space
                .output_under(location)
                .next()
                .and_then(|o| self.session_lock.surface_for_output(o).cloned())
                .or_else(|| self.session_lock.any_alive_surface())
                .map(crate::focus::KeyboardFocusTarget::LockSurface);
            keyboard.set_focus(self, target, serial);
            return;
        }
        let touch = self.seat.get_touch();
        let input_method = self.seat.input_method();

        if !self.pointer.is_grabbed()
            && (!keyboard.is_grabbed() || input_method.keyboard_grabbed())
            && !touch.map(|touch| touch.is_grabbed()).unwrap_or(false)
        {
            let output = self.space.output_under(location).next().cloned();
            if let Some(output) = output.as_ref() {
                if let Some(output_geo) = self.space.output_geometry(output) {
                    if let Some(window) = output
                        .user_data()
                        .get::<FullscreenSurface>()
                        .and_then(|f| f.get())
                    {
                        if window
                            .surface_under(location - output_geo.loc.to_f64(), WindowSurfaceType::ALL)
                            .is_some()
                        {
                            keyboard.set_focus(self, Some(window.into()), serial);
                            return;
                        }
                    }

                    let layers = layer_map_for_output(output);
                    if let Some(layer) = layers
                        .layer_under(WlrLayer::Overlay, location - output_geo.loc.to_f64())
                        .or_else(|| layers.layer_under(WlrLayer::Top, location - output_geo.loc.to_f64()))
                    {
                        if layer.can_receive_keyboard_focus() {
                            if let Some(layer_geo) = layers.layer_geometry(layer) {
                                if layer
                                    .surface_under(
                                        location - output_geo.loc.to_f64() - layer_geo.loc.to_f64(),
                                        WindowSurfaceType::ALL,
                                    )
                                    .is_some()
                                {
                                    let layer = layer.clone();
                                    std::mem::drop(layers);
                                    keyboard.set_focus(self, Some(layer.into()), serial);
                                    return;
                                }
                            }
                        }
                    }
                }
            }

            if let Some((window, _)) = self.space.element_under(location).map(|(w, p)| (w.clone(), p)) {
                let _ = self.wm_focus_window(window.id());
                return;
            }

            if let Some(output) = output.as_ref() {
                if let Some(output_geo) = self.space.output_geometry(output) {
                    let layers = layer_map_for_output(output);
                    if let Some(layer) = layers
                        .layer_under(WlrLayer::Bottom, location - output_geo.loc.to_f64())
                        .or_else(|| layers.layer_under(WlrLayer::Background, location - output_geo.loc.to_f64()))
                    {
                        if layer.can_receive_keyboard_focus() {
                            if let Some(layer_geo) = layers.layer_geometry(layer) {
                                if layer
                                    .surface_under(
                                        location - output_geo.loc.to_f64() - layer_geo.loc.to_f64(),
                                        WindowSurfaceType::ALL,
                                    )
                                    .is_some()
                                {
                                    let layer = layer.clone();
                                    std::mem::drop(layers);
                                    keyboard.set_focus(self, Some(layer.into()), serial);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn surface_under(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(PointerFocusTarget, Point<f64, Logical>)> {
        let output = self.space.outputs().find(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|geometry| geometry.contains(pos.to_i32_round()))
        })?;
        let output_geo = self.space.output_geometry(output)?;

        if self.session_lock.is_locked() {
            return self.session_lock.surface_under(output, output_geo.loc);
        }

        let layers = layer_map_for_output(output);

        let mut under = None;
        if let Some((surface, loc)) = output
            .user_data()
            .get::<FullscreenSurface>()
            .and_then(|f| f.get())
            .and_then(|w| w.surface_under(pos - output_geo.loc.to_f64(), WindowSurfaceType::ALL))
        {
            under = Some((surface, loc + output_geo.loc));
        } else if let Some(focus) = layers
            .layer_under(WlrLayer::Overlay, pos - output_geo.loc.to_f64())
            .or_else(|| layers.layer_under(WlrLayer::Top, pos - output_geo.loc.to_f64()))
            .and_then(|layer| {
                let layer_loc = layers.layer_geometry(layer)?.loc;
                layer
                    .surface_under(
                        pos - output_geo.loc.to_f64() - layer_loc.to_f64(),
                        WindowSurfaceType::ALL,
                    )
                    .map(|(surface, loc)| {
                        (
                            PointerFocusTarget::from(surface),
                            loc + layer_loc + output_geo.loc,
                        )
                    })
            })
        {
            under = Some(focus);
        } else if let Some(focus) = self.space.element_under(pos).and_then(|(window, loc)| {
            window
                .surface_under(pos - loc.to_f64(), WindowSurfaceType::ALL)
                .map(|(surface, surf_loc)| (surface, surf_loc + loc))
        }) {
            under = Some(focus);
        } else if let Some(focus) = layers
            .layer_under(WlrLayer::Bottom, pos - output_geo.loc.to_f64())
            .or_else(|| layers.layer_under(WlrLayer::Background, pos - output_geo.loc.to_f64()))
            .and_then(|layer| {
                let layer_loc = layers.layer_geometry(layer)?.loc;
                layer
                    .surface_under(
                        pos - output_geo.loc.to_f64() - layer_loc.to_f64(),
                        WindowSurfaceType::ALL,
                    )
                    .map(|(surface, loc)| {
                        (
                            PointerFocusTarget::from(surface),
                            loc + layer_loc + output_geo.loc,
                        )
                    })
            })
        {
            under = Some(focus);
        }
        under.map(|(s, l)| (s, l.to_f64()))
    }

    fn on_pointer_axis<B: InputBackend>(&mut self, evt: B::PointerAxisEvent) {
        let horizontal_amount = evt
            .amount(input::Axis::Horizontal)
            .unwrap_or_else(|| evt.amount_v120(input::Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.);
        let vertical_amount = evt
            .amount(input::Axis::Vertical)
            .unwrap_or_else(|| evt.amount_v120(input::Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.);
        let horizontal_amount_discrete = evt.amount_v120(input::Axis::Horizontal);
        let vertical_amount_discrete = evt.amount_v120(input::Axis::Vertical);

        let mut frame = AxisFrame::new(evt.time_msec()).source(evt.source());
        if horizontal_amount != 0.0 {
            frame = frame.relative_direction(Axis::Horizontal, evt.relative_direction(Axis::Horizontal));
            frame = frame.value(Axis::Horizontal, horizontal_amount);
            if let Some(discrete) = horizontal_amount_discrete {
                frame = frame.v120(Axis::Horizontal, discrete as i32);
            }
        }
        if vertical_amount != 0.0 {
            frame = frame.relative_direction(Axis::Vertical, evt.relative_direction(Axis::Vertical));
            frame = frame.value(Axis::Vertical, vertical_amount);
            if let Some(discrete) = vertical_amount_discrete {
                frame = frame.v120(Axis::Vertical, discrete as i32);
            }
        }
        if evt.source() == AxisSource::Finger {
            if evt.amount(Axis::Horizontal) == Some(0.0) {
                frame = frame.stop(Axis::Horizontal);
            }
            if evt.amount(Axis::Vertical) == Some(0.0) {
                frame = frame.stop(Axis::Vertical);
            }
        }
        let pointer = self.pointer.clone();
        pointer.axis(self, frame);
        pointer.frame(self);
    }

    pub fn process_input_event_windowed<B: InputBackend>(&mut self, event: InputEvent<B>, output_name: &str) {
        if !matches!(
            event,
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
        ) {
            self.notify_user_activity();
        }
        match event {
            InputEvent::Keyboard { event } => match self.keyboard_key_to_action::<B>(event) {
                KeyAction::ScaleUp => {
                    let output = self.space.outputs().find(|o| o.name() == output_name).cloned();
                    if let Some(output) = output {
                        let current_scale = output.current_scale().fractional_scale();
                        let new_scale = current_scale + 0.25;
                        output.change_current_state(None, None, Some(Scale::Fractional(new_scale)), None);
                        crate::shell::fixup_positions(&mut self.space, self.pointer.current_location());
                        self.backend_data.reset_buffers(&output);
                        self.mark_dirty();
                    }
                }

                KeyAction::ScaleDown => {
                    let output = self.space.outputs().find(|o| o.name() == output_name).cloned();
                    if let Some(output) = output {
                        let current_scale = output.current_scale().fractional_scale();
                        let new_scale = f64::max(1.0, current_scale - 0.25);
                        output.change_current_state(None, None, Some(Scale::Fractional(new_scale)), None);
                        crate::shell::fixup_positions(&mut self.space, self.pointer.current_location());
                        self.backend_data.reset_buffers(&output);
                        self.mark_dirty();
                    }
                }

                KeyAction::RotateOutput => {
                    let output = self.space.outputs().find(|o| o.name() == output_name).cloned();
                    if let Some(output) = output {
                        let current_transform = output.current_transform();
                        let new_transform = next_transform(current_transform);
                        info!(?current_transform, ?new_transform, output = ?output.name(), "changing output transform");
                        output.change_current_state(None, Some(new_transform), None, None);
                        crate::shell::fixup_positions(&mut self.space, self.pointer.current_location());
                        self.backend_data.reset_buffers(&output);
                        self.mark_dirty();
                    }
                }

                action => match action {
                    KeyAction::None
                    | KeyAction::Quit
                    | KeyAction::Run(_)
                    | KeyAction::TogglePreview
                    | KeyAction::ToggleDecorations
                    | KeyAction::WmMaximize
                    | KeyAction::WmRestoreOrMinimize
                    | KeyAction::WmSnapLeft
                    | KeyAction::WmSnapRight
                    | KeyAction::WmWorkspace(_)
                    | KeyAction::WmWorkspaceRel(_)
                    | KeyAction::WmMoveWorkspaceRel(_)
                    | KeyAction::WmClose
                    | KeyAction::WmCycleFocus => self.process_common_key_action(action),

                    _ => warn!(?action, output_name, "Key action unsupported on windowed backend"),
                },
            },

            InputEvent::PointerMotionAbsolute { event } => {
                let output = self.space.outputs().find(|o| o.name() == output_name).cloned();
                if let Some(output) = output {
                    self.on_pointer_move_absolute_windowed::<B>(event, &output);
                }
            }
            InputEvent::PointerButton { event } => self.on_pointer_button::<B>(event),
            InputEvent::PointerAxis { event } => self.on_pointer_axis::<B>(event),
            _ => (),
        }
    }

    fn on_pointer_move_absolute_windowed<B: InputBackend>(
        &mut self,
        evt: B::PointerMotionAbsoluteEvent,
        output: &Output,
    ) {
        let Some(output_geo) = self.space.output_geometry(output) else {
            return;
        };

        let pos = evt.position_transformed(output_geo.size) + output_geo.loc.to_f64();
        let serial = SCOUNTER.next_serial();

        let pointer = self.pointer.clone();
        let under = self.surface_under(pos);
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: pos,
                serial,
                time: evt.time_msec(),
            },
        );
        pointer.frame(self);
        self.update_hover_resize_cursor(pos);
        self.mark_dirty();
    }

    pub fn release_all_keys(&mut self) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        for keycode in keyboard.pressed_keys() {
            keyboard.input(
                self,
                keycode,
                KeyState::Released,
                SCOUNTER.next_serial(),
                0,
                |_, _, _| FilterResult::Forward::<bool>,
            );
        }
    }
}

impl WiliState<UdevData> {
    pub fn process_input_event<B: InputBackend>(&mut self, dh: &DisplayHandle, event: InputEvent<B>) {
        if !matches!(
            event,
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
        ) {
            self.notify_user_activity();
        }
        match event {
            InputEvent::Keyboard { event, .. } => match self.keyboard_key_to_action::<B>(event) {
                KeyAction::VtSwitch(vt) => {
                    info!(to = vt, "Switching VT");
                    if let Err(err) = self.backend_data.session.change_vt(vt) {
                        error!(vt, "Error switching VT: {}", err);
                    }
                }
                KeyAction::Screen(num) => {
                    let geometry = self
                        .space
                        .outputs()
                        .nth(num)
                        .and_then(|o| self.space.output_geometry(o));

                    if let Some(geometry) = geometry {
                        let x = geometry.loc.x as f64 + geometry.size.w as f64 / 2.0;
                        let y = geometry.size.h as f64 / 2.0;
                        let location = (x, y).into();
                        let pointer = self.pointer.clone();
                        let under = self.surface_under(location);
                        pointer.motion(
                            self,
                            under,
                            &MotionEvent {
                                location,
                                serial: SCOUNTER.next_serial(),
                                time: self.clock.now().as_millis(),
                            },
                        );
                        pointer.frame(self);
                        self.mark_dirty();
                    }
                }
                KeyAction::ScaleUp => {
                    let pos = self.pointer.current_location().to_i32_round();
                    let output = self
                        .space
                        .outputs()
                        .find(|o| self.space.output_geometry(o).is_some_and(|g| g.contains(pos)))
                        .cloned();

                    if let Some(output) = output {
                        if let Some(output_geo) = self.space.output_geometry(&output) {
                            let scale = output.current_scale().fractional_scale();
                            let new_scale = scale + 0.25;
                            output.change_current_state(None, None, Some(Scale::Fractional(new_scale)), None);

                            let rescale = scale / new_scale;
                            let output_location = output_geo.loc.to_f64();
                            let mut pointer_output_location = self.pointer.current_location() - output_location;
                            pointer_output_location.x *= rescale;
                            pointer_output_location.y *= rescale;
                            let pointer_location = output_location + pointer_output_location;

                            crate::shell::fixup_positions(&mut self.space, pointer_location);
                            let pointer = self.pointer.clone();
                            let under = self.surface_under(pointer_location);
                            pointer.motion(
                                self,
                                under,
                                &MotionEvent {
                                    location: pointer_location,
                                    serial: SCOUNTER.next_serial(),
                                    time: self.clock.now().as_millis(),
                                },
                            );
                            pointer.frame(self);
                            self.backend_data.reset_buffers(&output);
                            self.mark_dirty();
                        }
                    }
                }
                KeyAction::ScaleDown => {
                    let pos = self.pointer.current_location().to_i32_round();
                    let output = self
                        .space
                        .outputs()
                        .find(|o| self.space.output_geometry(o).is_some_and(|g| g.contains(pos)))
                        .cloned();

                    if let Some(output) = output {
                        if let Some(output_geo) = self.space.output_geometry(&output) {
                            let scale = output.current_scale().fractional_scale();
                            let new_scale = f64::max(1.0, scale - 0.25);
                            output.change_current_state(None, None, Some(Scale::Fractional(new_scale)), None);

                            let rescale = scale / new_scale;
                            let output_location = output_geo.loc.to_f64();
                            let mut pointer_output_location = self.pointer.current_location() - output_location;
                            pointer_output_location.x *= rescale;
                            pointer_output_location.y *= rescale;
                            let pointer_location = output_location + pointer_output_location;

                            crate::shell::fixup_positions(&mut self.space, pointer_location);
                            let pointer = self.pointer.clone();
                            let under = self.surface_under(pointer_location);
                            pointer.motion(
                                self,
                                under,
                                &MotionEvent {
                                    location: pointer_location,
                                    serial: SCOUNTER.next_serial(),
                                    time: self.clock.now().as_millis(),
                                },
                            );
                            pointer.frame(self);
                            self.backend_data.reset_buffers(&output);
                            self.mark_dirty();
                        }
                    }
                }
                KeyAction::RotateOutput => {
                    let pos = self.pointer.current_location().to_i32_round();
                    let output = self
                        .space
                        .outputs()
                        .find(|o| self.space.output_geometry(o).is_some_and(|g| g.contains(pos)))
                        .cloned();

                    if let Some(output) = output {
                        let new_transform = next_transform(output.current_transform());
                        output.change_current_state(None, Some(new_transform), None, None);
                        crate::shell::fixup_positions(&mut self.space, self.pointer.current_location());
                        self.backend_data.reset_buffers(&output);
                        self.mark_dirty();
                    }
                }
                KeyAction::ToggleTint => {
                    let mut debug_flags = self.backend_data.debug_flags();
                    debug_flags.toggle(DebugFlags::TINT);
                    self.backend_data.set_debug_flags(debug_flags);
                    self.mark_dirty();
                }

                action => self.process_common_key_action(action),
            },
            InputEvent::PointerMotion { event, .. } => self.on_pointer_move::<B>(dh, event),
            InputEvent::PointerMotionAbsolute { event, .. } => self.on_pointer_move_absolute::<B>(dh, event),
            InputEvent::PointerButton { event, .. } => self.on_pointer_button::<B>(event),
            InputEvent::PointerAxis { event, .. } => self.on_pointer_axis::<B>(event),
            InputEvent::TabletToolAxis { event, .. } => self.on_tablet_tool_axis::<B>(event),
            InputEvent::TabletToolProximity { event, .. } => self.on_tablet_tool_proximity::<B>(dh, event),
            InputEvent::TabletToolTip { event, .. } => self.on_tablet_tool_tip::<B>(event),
            InputEvent::TabletToolButton { event, .. } => self.on_tablet_button::<B>(event),
            InputEvent::GestureSwipeBegin { event, .. } => self.on_gesture_swipe_begin::<B>(event),
            InputEvent::GestureSwipeUpdate { event, .. } => self.on_gesture_swipe_update::<B>(event),
            InputEvent::GestureSwipeEnd { event, .. } => self.on_gesture_swipe_end::<B>(event),
            InputEvent::GesturePinchBegin { event, .. } => self.on_gesture_pinch_begin::<B>(event),
            InputEvent::GesturePinchUpdate { event, .. } => self.on_gesture_pinch_update::<B>(event),
            InputEvent::GesturePinchEnd { event, .. } => self.on_gesture_pinch_end::<B>(event),
            InputEvent::GestureHoldBegin { event, .. } => self.on_gesture_hold_begin::<B>(event),
            InputEvent::GestureHoldEnd { event, .. } => self.on_gesture_hold_end::<B>(event),

            InputEvent::TouchDown { event } => self.on_touch_down::<B>(event),
            InputEvent::TouchUp { event } => self.on_touch_up::<B>(event),
            InputEvent::TouchMotion { event } => self.on_touch_motion::<B>(event),
            InputEvent::TouchFrame { event } => self.on_touch_frame::<B>(event),
            InputEvent::TouchCancel { event } => self.on_touch_cancel::<B>(event),

            InputEvent::DeviceAdded { device } => {
                if device.has_capability(DeviceCapability::TabletTool) {
                    self.seat
                        .tablet_seat()
                        .add_tablet::<Self>(dh, &TabletDescriptor::from(&device));
                }
                if device.has_capability(DeviceCapability::Touch) && self.seat.get_touch().is_none() {
                    self.seat.add_touch();
                }
            }
            InputEvent::DeviceRemoved { device }
                if device.has_capability(DeviceCapability::TabletTool) =>
            {
                let tablet_seat = self.seat.tablet_seat();
                tablet_seat.remove_tablet(&TabletDescriptor::from(&device));
                if tablet_seat.count_tablets() == 0 {
                    tablet_seat.clear_tools();
                }
            }
            _ => {}
        }
    }

    fn on_pointer_move<B: InputBackend>(&mut self, _dh: &DisplayHandle, evt: B::PointerMotionEvent) {
        let mut pointer_location = self.pointer.current_location();
        let serial = SCOUNTER.next_serial();

        let pointer = self.pointer.clone();
        let under = self.surface_under(pointer_location);

        let mut pointer_locked = false;
        let mut pointer_confined = false;
        let mut confine_region = None;
        if !self.session_lock.is_locked() {
            if let Some((surface, surface_loc)) = under
                .as_ref()
                .and_then(|(target, l)| Some((target.wl_surface()?, l)))
            {
                with_pointer_constraint(&surface, &pointer, |constraint| match constraint {
                    Some(constraint) if constraint.is_active() => {
                        if !constraint.region().is_none_or(|x| {
                            x.contains((pointer_location - *surface_loc).to_i32_round())
                        }) {
                            return;
                        }
                        match &*constraint {
                            PointerConstraint::Locked(_) => {
                                pointer_locked = true;
                            }
                            PointerConstraint::Confined(confine) => {
                                pointer_confined = true;
                                confine_region = confine.region().cloned();
                            }
                        }
                    }
                    _ => {}
                });
            }
        }

        pointer.relative_motion(
            self,
            under.clone(),
            &RelativeMotionEvent {
                delta: evt.delta(),
                delta_unaccel: evt.delta_unaccel(),
                utime: evt.time(),
            },
        );

        if pointer_locked {
            pointer.frame(self);
            return;
        }

        pointer_location += evt.delta();
        pointer_location = self.clamp_coords(pointer_location);

        let new_under = self.surface_under(pointer_location);

        if pointer_confined {
            if let Some((surface, surface_loc)) = &under {
                if new_under.as_ref().and_then(|(under, _)| under.wl_surface()) != surface.wl_surface() {
                    pointer.frame(self);
                    return;
                }
                if let Some(region) = confine_region {
                    if !region.contains((pointer_location - *surface_loc).to_i32_round()) {
                        pointer.frame(self);
                        return;
                    }
                }
            }
        }

        pointer.motion(
            self,
            new_under.clone(),
            &MotionEvent {
                location: pointer_location,
                serial,
                time: evt.time_msec(),
            },
        );
        pointer.frame(self);
        self.update_hover_resize_cursor(pointer_location);
        self.mark_dirty();

        if !self.session_lock.is_locked() {
            if let Some((under, surface_location)) =
                new_under.and_then(|(target, loc)| Some((target.wl_surface()?.into_owned(), loc)))
            {
                with_pointer_constraint(&under, &pointer, |constraint| match constraint {
                    Some(constraint) if !constraint.is_active() => {
                        let point = (pointer_location - surface_location).to_i32_round();
                        if constraint.region().is_none_or(|region| region.contains(point)) {
                            constraint.activate();
                        }
                    }
                    _ => {}
                });
            }
        }
    }

    fn on_pointer_move_absolute<B: InputBackend>(
        &mut self,
        _dh: &DisplayHandle,
        evt: B::PointerMotionAbsoluteEvent,
    ) {
        let serial = SCOUNTER.next_serial();

        let max_x = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .fold(0, |acc, geo| acc + geo.size.w);

        let Some(max_y) = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .map(|geo| geo.size.h)
            .max()
        else {
            return;
        };

        let mut pointer_location = (evt.x_transformed(max_x), evt.y_transformed(max_y)).into();
        pointer_location = self.clamp_coords(pointer_location);

        let pointer = self.pointer.clone();
        let under = self.surface_under(pointer_location);

        pointer.motion(
            self,
            under,
            &MotionEvent {
                location: pointer_location,
                serial,
                time: evt.time_msec(),
            },
        );
        pointer.frame(self);
        self.update_hover_resize_cursor(pointer_location);
        self.mark_dirty();
    }

    fn on_tablet_tool_axis<B: InputBackend>(&mut self, evt: B::TabletToolAxisEvent) {
        let tablet_seat = self.seat.tablet_seat();

        if let Some(pointer_location) = self.touch_location_transformed(&evt) {
            let pointer = self.pointer.clone();
            let under = self.surface_under(pointer_location);
            let tablet = tablet_seat.get_tablet(&TabletDescriptor::from(&evt.device()));
            let tool = tablet_seat.get_tool(&evt.tool());

            pointer.motion(
                self,
                under.clone(),
                &MotionEvent {
                    location: pointer_location,
                    serial: SCOUNTER.next_serial(),
                    time: self.clock.now().as_millis(),
                },
            );

            if let (Some(tablet), Some(tool)) = (tablet, tool) {
                if evt.pressure_has_changed() {
                    tool.pressure(evt.pressure());
                }
                if evt.distance_has_changed() {
                    tool.distance(evt.distance());
                }
                if evt.tilt_has_changed() {
                    tool.tilt(evt.tilt());
                }
                if evt.slider_has_changed() {
                    tool.slider_position(evt.slider_position());
                }
                if evt.rotation_has_changed() {
                    tool.rotation(evt.rotation());
                }
                if evt.wheel_has_changed() {
                    tool.wheel(evt.wheel_delta(), evt.wheel_delta_discrete());
                }

                tool.motion(
                    pointer_location,
                    under.and_then(|(f, loc)| f.wl_surface().map(|s| (s.into_owned(), loc))),
                    &tablet,
                    SCOUNTER.next_serial(),
                    evt.time_msec(),
                );
            }

            pointer.frame(self);
            self.mark_dirty();
        }
    }

    fn on_tablet_tool_proximity<B: InputBackend>(
        &mut self,
        dh: &DisplayHandle,
        evt: B::TabletToolProximityEvent,
    ) {
        let tablet_seat = self.seat.tablet_seat();

        if let Some(pointer_location) = self.touch_location_transformed(&evt) {
            let tool = evt.tool();
            tablet_seat.add_tool::<Self>(self, dh, &tool);

            let pointer = self.pointer.clone();
            let under = self.surface_under(pointer_location);
            let tablet = tablet_seat.get_tablet(&TabletDescriptor::from(&evt.device()));
            let tool = tablet_seat.get_tool(&tool);

            pointer.motion(
                self,
                under.clone(),
                &MotionEvent {
                    location: pointer_location,
                    serial: SCOUNTER.next_serial(),
                    time: evt.time_msec(),
                },
            );
            pointer.frame(self);
            self.mark_dirty();

            if let (Some(under), Some(tablet), Some(tool)) = (
                under.and_then(|(f, loc)| f.wl_surface().map(|s| (s.into_owned(), loc))),
                tablet,
                tool,
            ) {
                match evt.state() {
                    ProximityState::In => tool.proximity_in(
                        pointer_location,
                        under,
                        &tablet,
                        SCOUNTER.next_serial(),
                        evt.time_msec(),
                    ),
                    ProximityState::Out => tool.proximity_out(evt.time_msec()),
                }
            }
        }
    }

    fn on_tablet_tool_tip<B: InputBackend>(&mut self, evt: B::TabletToolTipEvent) {
        let tool = self.seat.tablet_seat().get_tool(&evt.tool());

        if let Some(tool) = tool {
            match evt.tip_state() {
                TabletToolTipState::Down => {
                    let serial = SCOUNTER.next_serial();
                    tool.tip_down(serial, evt.time_msec());
                    self.update_keyboard_focus(self.pointer.current_location(), serial);
                }
                TabletToolTipState::Up => {
                    tool.tip_up(evt.time_msec());
                }
            }
            self.mark_dirty();
        }
    }

    fn on_tablet_button<B: InputBackend>(&mut self, evt: B::TabletToolButtonEvent) {
        let tool = self.seat.tablet_seat().get_tool(&evt.tool());

        if let Some(tool) = tool {
            tool.button(
                evt.button(),
                evt.button_state(),
                SCOUNTER.next_serial(),
                evt.time_msec(),
            );
        }
    }

    fn on_gesture_swipe_begin<B: InputBackend>(&mut self, evt: B::GestureSwipeBeginEvent) {
        let serial = SCOUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.gesture_swipe_begin(
            self,
            &GestureSwipeBeginEvent {
                serial,
                time: evt.time_msec(),
                fingers: evt.fingers(),
            },
        );
    }

    fn on_gesture_swipe_update<B: InputBackend>(&mut self, evt: B::GestureSwipeUpdateEvent) {
        let pointer = self.pointer.clone();
        pointer.gesture_swipe_update(
            self,
            &GestureSwipeUpdateEvent {
                time: evt.time_msec(),
                delta: evt.delta(),
            },
        );
    }

    fn on_gesture_swipe_end<B: InputBackend>(&mut self, evt: B::GestureSwipeEndEvent) {
        let serial = SCOUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.gesture_swipe_end(
            self,
            &GestureSwipeEndEvent {
                serial,
                time: evt.time_msec(),
                cancelled: evt.cancelled(),
            },
        );
    }

    fn on_gesture_pinch_begin<B: InputBackend>(&mut self, evt: B::GesturePinchBeginEvent) {
        let serial = SCOUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.gesture_pinch_begin(
            self,
            &GesturePinchBeginEvent {
                serial,
                time: evt.time_msec(),
                fingers: evt.fingers(),
            },
        );
    }

    fn on_gesture_pinch_update<B: InputBackend>(&mut self, evt: B::GesturePinchUpdateEvent) {
        let pointer = self.pointer.clone();
        pointer.gesture_pinch_update(
            self,
            &GesturePinchUpdateEvent {
                time: evt.time_msec(),
                delta: evt.delta(),
                scale: evt.scale(),
                rotation: evt.rotation(),
            },
        );
    }

    fn on_gesture_pinch_end<B: InputBackend>(&mut self, evt: B::GesturePinchEndEvent) {
        let serial = SCOUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.gesture_pinch_end(
            self,
            &GesturePinchEndEvent {
                serial,
                time: evt.time_msec(),
                cancelled: evt.cancelled(),
            },
        );
    }

    fn on_gesture_hold_begin<B: InputBackend>(&mut self, evt: B::GestureHoldBeginEvent) {
        let serial = SCOUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.gesture_hold_begin(
            self,
            &GestureHoldBeginEvent {
                serial,
                time: evt.time_msec(),
                fingers: evt.fingers(),
            },
        );
    }

    fn on_gesture_hold_end<B: InputBackend>(&mut self, evt: B::GestureHoldEndEvent) {
        let serial = SCOUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.gesture_hold_end(
            self,
            &GestureHoldEndEvent {
                serial,
                time: evt.time_msec(),
                cancelled: evt.cancelled(),
            },
        );
    }

    fn touch_location_transformed<B: InputBackend, E: AbsolutePositionEvent<B>>(
        &self,
        evt: &E,
    ) -> Option<Point<f64, Logical>> {
        let output = self
            .space
            .outputs()
            .find(|output| output.name().starts_with("eDP"))
            .or_else(|| self.space.outputs().next())?;

        let output_geometry = self.space.output_geometry(output)?;
        let transform = output.current_transform();
        let size = transform.invert().transform_size(output_geometry.size);
        Some(
            transform.transform_point_in(evt.position_transformed(size), &size.to_f64())
                + output_geometry.loc.to_f64(),
        )
    }

    fn on_touch_down<B: InputBackend>(&mut self, evt: B::TouchDownEvent) {
        let Some(handle) = self.seat.get_touch() else {
            return;
        };
        let Some(touch_location) = self.touch_location_transformed(&evt) else {
            return;
        };

        let serial = SCOUNTER.next_serial();
        self.update_keyboard_focus(touch_location, serial);

        let under = self.surface_under(touch_location);
        handle.down(
            self,
            under,
            &DownEvent {
                slot: evt.slot(),
                location: touch_location,
                serial,
                time: evt.time_msec(),
            },
        );
        self.mark_dirty();
    }

    fn on_touch_up<B: InputBackend>(&mut self, evt: B::TouchUpEvent) {
        let Some(handle) = self.seat.get_touch() else {
            return;
        };
        let serial = SCOUNTER.next_serial();
        handle.up(
            self,
            &UpEvent {
                slot: evt.slot(),
                serial,
                time: evt.time_msec(),
            },
        );
        self.mark_dirty();
    }

    fn on_touch_motion<B: InputBackend>(&mut self, evt: B::TouchMotionEvent) {
        let Some(handle) = self.seat.get_touch() else {
            return;
        };
        let Some(touch_location) = self.touch_location_transformed(&evt) else {
            return;
        };

        let under = self.surface_under(touch_location);
        handle.motion(
            self,
            under,
            &smithay::input::touch::MotionEvent {
                slot: evt.slot(),
                location: touch_location,
                time: evt.time_msec(),
            },
        );
        self.mark_dirty();
    }

    fn on_touch_frame<B: InputBackend>(&mut self, _evt: B::TouchFrameEvent) {
        let Some(handle) = self.seat.get_touch() else {
            return;
        };
        handle.frame(self);
    }

    fn on_touch_cancel<B: InputBackend>(&mut self, _evt: B::TouchCancelEvent) {
        let Some(handle) = self.seat.get_touch() else {
            return;
        };
        handle.cancel(self);
    }

    fn clamp_coords(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        if self.space.outputs().next().is_none() {
            return pos;
        }

        let (pos_x, pos_y) = pos.into();
        let max_x = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .fold(0, |acc, geo| acc + geo.size.w);
        let clamped_x = pos_x.clamp(0.0, max_x as f64);
        let max_y = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .find(|geo| geo.contains((clamped_x as i32, 0)))
            .map(|geo| geo.size.h);

        if let Some(max_y) = max_y {
            let clamped_y = pos_y.clamp(0.0, max_y as f64);
            (clamped_x, clamped_y).into()
        } else {
            (clamped_x, pos_y).into()
        }
    }
}

fn next_transform(current: Transform) -> Transform {
    match current {
        Transform::Normal => Transform::_90,
        Transform::_90 => Transform::_180,
        Transform::_180 => Transform::_270,
        Transform::_270 => Transform::Flipped,
        Transform::Flipped => Transform::Flipped90,
        Transform::Flipped90 => Transform::Flipped180,
        Transform::Flipped180 => Transform::Flipped270,
        Transform::Flipped270 => Transform::Normal,
    }
}

#[derive(Debug)]
enum KeyAction {
    Quit,
    VtSwitch(i32),
    Run(String),
    Screen(usize),
    ScaleUp,
    ScaleDown,
    TogglePreview,
    RotateOutput,
    ToggleTint,
    ToggleDecorations,
    WmMaximize,
    WmRestoreOrMinimize,
    WmSnapLeft,
    WmSnapRight,
    WmWorkspace(u32),
    WmWorkspaceRel(i32),
    WmMoveWorkspaceRel(i32),
    WmClose,
    WmCycleFocus,
    None,
}

fn lookup_wm_shortcut(
    shortcuts: &wili_input::Shortcuts,
    modifiers: ModifiersState,
    evdev_code: u16,
) -> Option<KeyAction> {
    if evdev_code == 0 || wili_input::shortcuts::is_modifier(evdev_code) {
        return None;
    }
    let combo = wili_input::Combo {
        ctrl: modifiers.ctrl,
        alt: modifiers.alt,
        shift: modifiers.shift,
        sup: modifiers.logo,
        key: evdev_code,
    };
    match shortcuts.lookup(combo)? {
        "maximize" => Some(KeyAction::WmMaximize),
        "restore" => Some(KeyAction::WmRestoreOrMinimize),
        "snap_left" => Some(KeyAction::WmSnapLeft),
        "snap_right" => Some(KeyAction::WmSnapRight),
        "ws_1" => Some(KeyAction::WmWorkspace(1)),
        "ws_2" => Some(KeyAction::WmWorkspace(2)),
        "ws_3" => Some(KeyAction::WmWorkspace(3)),
        "ws_4" => Some(KeyAction::WmWorkspace(4)),
        "ws_prev" => Some(KeyAction::WmWorkspaceRel(-1)),
        "ws_next" => Some(KeyAction::WmWorkspaceRel(1)),
        "move_ws_prev" => Some(KeyAction::WmMoveWorkspaceRel(-1)),
        "move_ws_next" => Some(KeyAction::WmMoveWorkspaceRel(1)),
        "close" => Some(KeyAction::WmClose),
        "switch_window" => Some(KeyAction::WmCycleFocus),
        _ => None,
    }
}

fn process_keyboard_shortcut(modifiers: ModifiersState, keysym: Keysym) -> Option<KeyAction> {
    if modifiers.ctrl && modifiers.alt && keysym == Keysym::BackSpace || modifiers.logo && keysym == Keysym::q
    {
        Some(KeyAction::Quit)
    } else if (xkb::KEY_XF86Switch_VT_1..=xkb::KEY_XF86Switch_VT_12).contains(&keysym.raw()) {
        Some(KeyAction::VtSwitch(
            (keysym.raw() - xkb::KEY_XF86Switch_VT_1 + 1) as i32,
        ))
    } else if modifiers.logo && keysym == Keysym::Return {
        Some(KeyAction::Run("wezterm-gui".into()))
    } else if modifiers.logo && modifiers.alt && (xkb::KEY_1..=xkb::KEY_9).contains(&keysym.raw()) {
        Some(KeyAction::Screen((keysym.raw() - xkb::KEY_1) as usize))
    } else if modifiers.logo && modifiers.shift && keysym == Keysym::M {
        Some(KeyAction::ScaleDown)
    } else if modifiers.logo && modifiers.shift && keysym == Keysym::P {
        Some(KeyAction::ScaleUp)
    } else if modifiers.logo && modifiers.shift && keysym == Keysym::W {
        Some(KeyAction::TogglePreview)
    } else if modifiers.logo && modifiers.shift && keysym == Keysym::R {
        Some(KeyAction::RotateOutput)
    } else if modifiers.logo && modifiers.shift && keysym == Keysym::T {
        Some(KeyAction::ToggleTint)
    } else if modifiers.logo && modifiers.shift && keysym == Keysym::D {
        Some(KeyAction::ToggleDecorations)
    } else {
        None
    }
}
