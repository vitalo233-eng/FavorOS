use std::{convert::TryInto, process::{Command, Stdio}, sync::atomic::Ordering};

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
    desktop::{layer_map_for_output, space::SpaceElement, WindowSurfaceType},
    input::{
        keyboard::{keysyms as xkb, FilterResult, Keysym, ModifiersState},
        pointer::{
            AxisFrame, ButtonEvent, CursorIcon, GestureHoldBeginEvent, GestureHoldEndEvent,
            GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
            GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent,
            RelativeMotionEvent,
        },
        touch::{DownEvent, UpEvent},
    },
    output::Output,
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1,
        wayland_server::{protocol::wl_pointer, DisplayHandle},
    },
    utils::{Logical, Point, Serial, SERIAL_COUNTER as SCOUNTER},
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
    display::{OutputAction, OutputCommand},
    focus::PointerFocusTarget,
    gestures::{SwipeEndOutcome, SwipeUpdateOutcome},
    shell::FullscreenSurface,
    state::Backend,
    udev::UdevData,
    wm::{cursor_for_resize_edge, SnapZone, WindowSnapState},
    FavorState,
};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    fn process_common_key_action(&mut self, action: KeyAction) {
        if self.is_installer_mode() {
            match action {
                KeyAction::None
                | KeyAction::Quit
                | KeyAction::LayoutNext
                | KeyAction::ScreenshotUi
                | KeyAction::ScreenshotFull
                | KeyAction::ScreenshotWindow
                | KeyAction::ToggleRecord
                | KeyAction::VolumeUp
                | KeyAction::VolumeDown
                | KeyAction::VolumeMute
                | KeyAction::BrightnessUp
                | KeyAction::BrightnessDown
                | KeyAction::KbdBacklight(_)
                | KeyAction::PowerMenu => {}
                _ => return,
            }
        }
        match action {
            KeyAction::None => (),

            KeyAction::Quit => {
                info!("Quitting compositor.");
                self.running.store(false, Ordering::SeqCst);
            }

            KeyAction::Run(cmd) => {
                info!(cmd, "Starting program");
                // The same launcher as the dock and the menu: programs run as the person (a
                // Terminal opened by its shortcut was a root shell), with launch feedback.
                let argv: Vec<String> = if cmd.contains(char::is_whitespace) {
                    vec!["sh".into(), "-c".into(), cmd.clone()]
                } else {
                    vec![cmd.clone()]
                };
                self.spawn_shell_command(&argv);
            }

            KeyAction::TogglePreview | KeyAction::ToggleOverview => {
                self.toggle_overview(0);
            }

            KeyAction::OpenLauncher => {
                self.toggle_overview(1);
            }

            KeyAction::OverviewKey {
                keysym,
                utf8,
                pressed,
                ctrl,
                alt,
                logo,
            } => {
                self.shell_key(
                    crate::builtin_shell::ShellLayerId::Overview,
                    keysym,
                    utf8.as_deref(),
                    pressed,
                    ctrl,
                    alt,
                    logo,
                );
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

            KeyAction::WmCycleFocus { backward } => {
                self.open_or_step_window_switcher(backward);
            }

            KeyAction::WmShowDesktop => {
                self.wm_toggle_show_desktop();
            }

            KeyAction::ClipPanel(emoji) => {
                // A second press closes the open panel (toggle, like Win+V).
                let open: Vec<u64> = self
                    .wm
                    .windows
                    .iter()
                    .filter(|w| w.window.app_id_and_title().0 == "favor-clip")
                    .map(|w| w.id)
                    .collect();
                if !open.is_empty() {
                    for id in open {
                        let _ = self.wm_close_window(id);
                    }
                    return;
                }
                let _ = Command::new("favor-clip")
                    .arg(if emoji { "--emoji" } else { "--clipboard" })
                    .env("WAYLAND_DISPLAY", &self.socket_name)
                    .env("XDG_SESSION_TYPE", "wayland")
                    .stdin(Stdio::null())
                    .spawn()
                    .map(|c| self.track_child(c));
            }

            KeyAction::Magnifier(cmd) => {
                self.wm.magnifier.center = self.pointer.current_location();
                self.wm.magnifier_command(cmd);
                self.mark_dirty();
            }

            KeyAction::LayoutNext => {
                self.switch_layout_next();
            }

            KeyAction::ScreenshotUi => {
                self.open_screenshot_ui(
                    favor_shell::screenshot::CaptureMode::Region,
                    favor_shell::screenshot::CaptureKind::Screenshot,
                );
            }

            KeyAction::ScreenshotFull => {
                self.trigger_screenshot_full();
            }

            KeyAction::ScreenshotWindow => {
                self.trigger_screenshot_active_window();
            }

            KeyAction::ToggleRecord => {
                self.toggle_screen_recording();
            }

            KeyAction::VolumeUp => {
                self.handle_volume_step(5);
            }

            KeyAction::VolumeDown => {
                self.handle_volume_step(-5);
            }

            KeyAction::VolumeMute => {
                self.handle_volume_mute();
            }

            KeyAction::BrightnessUp => {
                self.handle_brightness_step(5);
            }

            KeyAction::BrightnessDown => {
                self.handle_brightness_step(-5);
            }

            KeyAction::KbdBacklight(dir) => {
                self.handle_kbd_backlight(dir);
            }

            KeyAction::Lock => {
                info!("Lock shortcut triggered, activating built-in lock screen");
                self.lock_builtin_session();
            }

            KeyAction::PowerMenu => {
                info!("Power shortcut triggered, toggling power menu");
                self.toggle_power_menu();
                crate::ipc::broadcast_event(self, "power-menu");
            }

            other => {
                warn!(?other, "Unhandled backend-specific key action");
            }
        }
    }

    fn keyboard_key_to_action<B: InputBackend>(&mut self, evt: B::KeyboardKeyEvent) -> KeyAction {
        if !self.wm.settings.accessibility.sticky_keys {
            if !self.sticky.is_idle() {
                let ops = self.sticky.reset();
                self.inject_sticky(ops, Event::time_msec(&evt));
            }
            return self.keyboard_key_to_action_inner::<B>(evt);
        }
        let code = evt.key_code().raw();
        let pressed = evt.state() == KeyState::Pressed;
        let time = Event::time_msec(&evt);
        let ops = self.sticky.before(code, pressed);
        self.inject_sticky(ops, time);
        let action = self.keyboard_key_to_action_inner::<B>(evt);
        let ops = self.sticky.after(code, pressed);
        self.inject_sticky(ops, time);
        action
    }

    /// Feeds synthetic modifier presses/releases for sticky keys straight to the keyboard
    /// (updates xkb state and the focused client, bypassing compositor shortcuts).
    fn inject_sticky(&mut self, ops: Vec<crate::sticky::Inject>, time: u32) {
        if ops.is_empty() {
            return;
        }
        let Some(keyboard) = self.seat.get_keyboard() else { return };
        for op in ops {
            let (code, st) = match op {
                crate::sticky::Inject::Press(c) => (c, KeyState::Pressed),
                crate::sticky::Inject::Release(c) => (c, KeyState::Released),
            };
            let serial = SCOUNTER.next_serial();
            keyboard.input::<(), _>(self, code.into(), st, serial, time, |_, _, _| FilterResult::Forward);
        }
    }

    /// Types `mods + code` (evdev codes) into the focused client: used by the on-screen keyboard.
    pub fn inject_chord(&mut self, code: u32, mods: &[u32]) {
        use crate::sticky::Inject;
        let time = self.clock.now().as_millis();
        let mut ops: Vec<Inject> = mods.iter().map(|m| Inject::Press(m + 8)).collect();
        ops.push(Inject::Press(code + 8));
        ops.push(Inject::Release(code + 8));
        ops.extend(mods.iter().rev().map(|m| Inject::Release(m + 8)));
        self.inject_sticky(ops, time);
    }

    fn keyboard_key_to_action_inner<B: InputBackend>(&mut self, evt: B::KeyboardKeyEvent) -> KeyAction {
        let keycode = evt.key_code();
        let state = evt.state();
        debug!(?keycode, ?state, "key");
        let serial = SCOUNTER.next_serial();
        let time = Event::time_msec(&evt);
        let mut suppressed_keys = self.suppressed_keys.clone();
        let Some(keyboard) = self.seat.get_keyboard() else {
            return KeyAction::None;
        };

        // While the session is locked via ext-session-lock-v1, route all keyboard events exclusively
        // to the external lock surface and block all compositor shortcuts.
        if self.session_lock.is_locked() {
            self.focus_lock_surface();
            keyboard.input::<(), _>(self, keycode, state, serial, time, |_, _, _| {
                FilterResult::Forward
            });
            self.sync_active_layout_and_broadcast();
            return KeyAction::None;
        }

        let evdev_raw = keycode.raw().saturating_sub(8) as u16;
        let active_layout_switch = resolve_layout_switch_shortcut(
            &self.wm.settings,
            &self.wm.input_config,
            &self.wm.shortcuts,
        );
        let caps_is_ctrl =
            self.wm.input_config.caps == "ctrl" && self.wm.input_config.switch != "caps";
        let swap_alt_win = self.wm.input_config.swap_alt_win;

        // Release intro on screen: it plays to the end; keys go nowhere meanwhile.
        if crate::release_intro::is_active() && state == KeyState::Pressed {
            suppressed_keys.push(keycode);
            self.suppressed_keys = suppressed_keys;
            return KeyAction::None;
        }

        // While the built-in LockScreen is active, route all keyboard events exclusively to it
        // (or to PowerMenu if opened on top of the lock screen) and block all desktop shortcuts,
        // except switching keyboard layout so the user can type their password in any layout.
        if self.builtin_shell.is_locked() {
            self.super_tap_pending = None;
            if matches!(
                lookup_fixed_hardware_key(evdev_raw),
                Some(KeyAction::PowerMenu)
            ) {
                if state == KeyState::Pressed {
                    self.toggle_power_menu();
                    crate::ipc::broadcast_event(self, "power-menu");
                }
                return KeyAction::None;
            }
            if active_layout_switch.is_some_and(|sc| sc.is_caps_lock())
                && self.wm.input_config.switch != "caps"
                && evdev_raw == favor_config::layout_shortcut::KEY_CAPSLOCK
            {
                let mods = keyboard.modifier_state();
                if state == KeyState::Pressed
                    && !mods.ctrl
                    && !mods.alt
                    && !mods.shift
                    && !mods.logo
                {
                    suppressed_keys.push(keycode);
                    self.suppressed_keys = suppressed_keys;
                    self.switch_layout_next();
                    return KeyAction::None;
                } else if state == KeyState::Released && suppressed_keys.contains(&keycode) {
                    suppressed_keys.retain(|k| *k != keycode);
                    self.suppressed_keys = suppressed_keys;
                    return KeyAction::None;
                }
            }
            let mut lock_layout_triggered = false;
            let translated = keyboard.input(self, keycode, state, serial, time, |_, mods, handle| {
                let evdev_code = keycode.raw().saturating_sub(8) as u16;
                if state == KeyState::Pressed
                    && lookup_layout_key_shortcut(active_layout_switch, *mods, evdev_code).is_some()
                {
                    lock_layout_triggered = true;
                    suppressed_keys.push(keycode);
                    return FilterResult::Intercept(None);
                }
                if state == KeyState::Released && suppressed_keys.contains(&keycode) {
                    suppressed_keys.retain(|k| *k != keycode);
                    return FilterResult::Intercept(None);
                }
                let sym = handle.modified_sym();
                let raw_utf8 = ::xkbcommon::xkb::keysym_to_utf8(sym);
                let utf8 = (!raw_utf8.is_empty()).then_some(raw_utf8);
                FilterResult::Intercept(Some((sym.raw(), utf8)))
            });
            self.suppressed_keys = suppressed_keys;
            let xkb_changed = self.sync_active_layout_and_broadcast();
            let mod_triggered = update_layout_switch_tracker(
                if xkb_changed { None } else { active_layout_switch },
                evdev_raw,
                state == KeyState::Pressed,
                caps_is_ctrl,
                swap_alt_win,
            );
            if xkb_changed {
                poison_layout_switch_tracker();
            } else if lock_layout_triggered || mod_triggered {
                self.switch_layout_next();
                return KeyAction::None;
            }
            if let Some(Some((keysym, utf8))) = translated {
                let target = if self.builtin_shell.is_power_menu_open() {
                    crate::builtin_shell::ShellLayerId::PowerMenu
                } else {
                    crate::builtin_shell::ShellLayerId::LockScreen
                };
                self.shell_key(
                    target,
                    keysym,
                    utf8.as_deref(),
                    state == KeyState::Pressed,
                    false,
                    false,
                    false,
                );
            }
            return KeyAction::None;
        }

        // While PowerMenu is open over the desktop, consume keyboard input (Esc / Power cancels).
        if self.builtin_shell.is_power_menu_open() {
            self.super_tap_pending = None;
            update_layout_switch_tracker(None, evdev_raw, state == KeyState::Pressed, caps_is_ctrl, swap_alt_win);
            poison_layout_switch_tracker();
            keyboard.input(self, keycode, state, serial, time, |_, _, _| {
                FilterResult::Intercept(())
            });
            if state == KeyState::Pressed
                && (evdev_raw == 1
                    || matches!(
                        lookup_fixed_hardware_key(evdev_raw),
                        Some(KeyAction::PowerMenu)
                    ))
            {
                self.close_power_menu();
            }
            self.sync_active_layout_and_broadcast();
            return KeyAction::None;
        }

        // While the built-in Screenshot/Record overlay is open, route all keyboard input to it
        // (Esc cancels, Enter/Space captures, Left/Right/Tab switch mode or window).
        if self.builtin_shell.is_screenshot_ui_open() {
            self.super_tap_pending = None;
            update_layout_switch_tracker(None, evdev_raw, state == KeyState::Pressed, caps_is_ctrl, swap_alt_win);
            poison_layout_switch_tracker();
            let translated = keyboard.input(self, keycode, state, serial, time, |_, mods, handle| {
                let sym = handle.modified_sym();
                let raw_utf8 = ::xkbcommon::xkb::keysym_to_utf8(sym);
                let utf8 = (!raw_utf8.is_empty()).then_some(raw_utf8);
                FilterResult::Intercept((sym.raw(), utf8, mods.ctrl, mods.alt, mods.logo))
            });
            self.sync_active_layout_and_broadcast();
            if let Some((keysym, utf8, ctrl, alt, logo)) = translated {
                self.shell_key(
                    crate::builtin_shell::ShellLayerId::Screenshot,
                    keysym,
                    utf8.as_deref(),
                    state == KeyState::Pressed,
                    ctrl,
                    alt,
                    logo,
                );
            }
            return KeyAction::None;
        }

        let is_super_key = matches!(
            evdev_raw,
            favor_input::shortcuts::KEY_LEFTMETA | favor_input::shortcuts::KEY_RIGHTMETA
        );

        // While the Alt+Tab window switcher is open, consume all keyboard input:
        // Tab / Shift+Tab / Left / Right step selection, Alt release or Enter confirms, Esc cancels.
        if self.builtin_shell.is_switcher_open() {
            self.super_tap_pending = None;
            update_layout_switch_tracker(None, evdev_raw, state == KeyState::Pressed, caps_is_ctrl, swap_alt_win);
            poison_layout_switch_tracker();
            keyboard.input(self, keycode, state, serial, time, |_, _, _| {
                FilterResult::Intercept(())
            });
            let mods = keyboard.modifier_state();
            // Check physical Shift keys in addition to XKB `mods.shift` because default
            // `grp:alt_shift_toggle` maps Alt+Shift to ISO_Next_Group without setting Shift.
            let shift_held = mods.shift
                || keyboard
                    .pressed_keys()
                    .iter()
                    .any(|k| matches!(k.raw().saturating_sub(8), 42 | 54));
            if state == KeyState::Released && matches!(evdev_raw, 56 | 100) {
                if !mods.alt {
                    self.confirm_window_switcher();
                }
            } else if state == KeyState::Pressed {
                match evdev_raw {
                    15 => self.open_or_step_window_switcher(shift_held),
                    105 => self.open_or_step_window_switcher(true),
                    106 => self.open_or_step_window_switcher(false),
                    1 => self.cancel_window_switcher(),
                    28 | 96 => self.confirm_window_switcher(),
                    _ => {}
                }
            }
            self.sync_active_layout_and_broadcast();
            return KeyAction::None;
        }

        // Dismiss an open shell context menu, dock preview, or control/calendar popover on Escape.
        if (self.builtin_shell.is_context_menu_open()
            || self.builtin_shell.is_dock_preview_open()
            || self.builtin_shell.is_control_center_open()
            || self.builtin_shell.is_calendar_open())
            && state == KeyState::Pressed
            && evdev_raw == 1
        {
            self.super_tap_pending = None;
            self.close_context_menu();
            self.close_dock_preview(true);
            self.close_control_center();
            self.close_calendar_popover();
            suppressed_keys.push(keycode);
            self.suppressed_keys = suppressed_keys;
            return KeyAction::None;
        }

        // Dismiss open Overview on Escape (or cancel an active overview card drag first).
        if self.builtin_shell.is_overview_open() && state == KeyState::Pressed && evdev_raw == 1 {
            self.super_tap_pending = None;
            if self.builtin_shell.is_overview_dragging() {
                self.shell_key(
                    crate::builtin_shell::ShellLayerId::Overview,
                    0xff1b,
                    None,
                    true,
                    false,
                    false,
                    false,
                );
            } else {
                self.close_overview(true);
            }
            suppressed_keys.push(keycode);
            self.suppressed_keys = suppressed_keys;
            return KeyAction::None;
        }

        // Cancel interactive region-screenshot selection on Escape.
        if self.wm.region_select.is_some() && state == KeyState::Pressed && evdev_raw == 1 {
            self.super_tap_pending = None;
            self.wm.region_select = None;
            self.wm.cursor_override = None;
            self.mark_dirty();
            suppressed_keys.push(keycode);
            self.suppressed_keys = suppressed_keys;
            return KeyAction::None;
        }

        // Track bare Super tap (press + release with no other keys or mouse buttons in between).
        let mut trigger_super_tap = false;
        if is_super_key {
            match state {
                KeyState::Pressed => {
                    let pre_mods = keyboard.modifier_state();
                    if !pre_mods.ctrl
                        && !pre_mods.alt
                        && !pre_mods.shift
                        && self.super_tap_pending.is_none()
                    {
                        self.super_tap_pending = Some(evdev_raw);
                    }
                }
                KeyState::Released => {
                    if self.super_tap_pending == Some(evdev_raw) {
                        self.super_tap_pending = None;
                        trigger_super_tap = true;
                    }
                }
            }
        } else if state == KeyState::Pressed {
            self.super_tap_pending = None;
        }

        // Hardware multimedia keys are always intercepted before forwarding to any client
        // or exclusive layer surface (except session-lock handled above).
        if let Some(hw_action) = lookup_fixed_hardware_key(evdev_raw) {
            if state == KeyState::Pressed {
                suppressed_keys.push(keycode);
                self.suppressed_keys = suppressed_keys;
                return hw_action;
            } else if suppressed_keys.contains(&keycode) {
                suppressed_keys.retain(|k| *k != keycode);
                self.suppressed_keys = suppressed_keys;
                return KeyAction::None;
            }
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
                    self.wm_set_active_id(None);
                    keyboard.set_focus(self, Some(surface.into()), serial);
                    keyboard.input::<(), _>(self, keycode, state, serial, time, |_, _, _| {
                        FilterResult::Forward
                    });
                    self.sync_active_layout_and_broadcast();
                    return KeyAction::None;
                }
            }
        }

        let inhibited = keyboard
            .current_focus()
            .and_then(|focus| focus.wl_surface().map(|s| s.into_owned()))
            .or_else(|| {
                self.wm_window_under(self.pointer.current_location())
                    .and_then(|(_, window)| window.wl_surface().map(|s| s.into_owned()))
            })
            .and_then(|surface| self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface))
            .map(|inhibitor| inhibitor.is_active())
            .unwrap_or(false);

        let shortcuts = self.wm.shortcuts.clone();
        let record_shortcut = self.wm.settings.screenshot.record_shortcut.clone();
        let overview_open = self.builtin_shell.is_overview_open();

        // Intercept bare CapsLock layout switch before `keyboard.input` when XKB is not handling
        // `grp:caps_toggle`, so XKB does not toggle the Caps Lock state.
        if !inhibited
            && active_layout_switch.is_some_and(|sc| sc.is_caps_lock())
            && self.wm.input_config.switch != "caps"
            && evdev_raw == favor_config::layout_shortcut::KEY_CAPSLOCK
        {
            let mods = keyboard.modifier_state();
            if state == KeyState::Pressed && !mods.ctrl && !mods.alt && !mods.shift && !mods.logo {
                poison_layout_switch_tracker();
                suppressed_keys.push(keycode);
                self.suppressed_keys = suppressed_keys;
                return KeyAction::LayoutNext;
            } else if state == KeyState::Released && suppressed_keys.contains(&keycode) {
                suppressed_keys.retain(|k| *k != keycode);
                self.suppressed_keys = suppressed_keys;
                return KeyAction::None;
            }
        }

        let phys_shift_held = keyboard
            .pressed_keys()
            .iter()
            .any(|k| matches!(k.raw().saturating_sub(8), 42 | 54));
        let phys_alt_held = keyboard
            .pressed_keys()
            .iter()
            .any(|k| matches!(k.raw().saturating_sub(8), 56 | 100));
        let phys_ctrl_held = keyboard
            .pressed_keys()
            .iter()
            .any(|k| matches!(k.raw().saturating_sub(8), 29 | 97));

        let action = keyboard
            .input(self, keycode, state, serial, time, |_, modifiers, handle| {
                let keysym = handle.modified_sym();
                let evdev_code = keycode.raw().saturating_sub(8) as u16;
                let mut eff_mods = *modifiers;
                if phys_shift_held && !eff_mods.shift {
                    eff_mods.shift = true;
                }
                if phys_alt_held && !eff_mods.alt {
                    eff_mods.alt = true;
                }
                if phys_ctrl_held && !eff_mods.ctrl {
                    eff_mods.ctrl = true;
                }

                debug!(
                    ?state,
                    mods = ?modifiers,
                    evdev = evdev_code,
                    keysym = ::xkbcommon::xkb::keysym_get_name(keysym),
                    "keysym"
                );

                if let KeyState::Pressed = state {
                    // Always intercept XF86 multimedia keys even when shortcuts are inhibited.
                    if let Some(mm) = lookup_multimedia_keysym(keysym) {
                        suppressed_keys.push(keycode);
                        return FilterResult::Intercept(mm);
                    }

                    if !inhibited {
                        // System shortcuts take precedence over a conflicting layout shortcut;
                        // legacy `layout_next` from `shortcuts.conf` is resolved via `active_layout_switch`.
                        let action = lookup_wm_shortcut(
                            &shortcuts,
                            &record_shortcut,
                            eff_mods,
                            evdev_code,
                        )
                        .filter(|a| !matches!(a, KeyAction::LayoutNext))
                        .or_else(|| process_keyboard_shortcut(eff_mods, keysym))
                        .or_else(|| {
                            lookup_layout_key_shortcut(active_layout_switch, eff_mods, evdev_code)
                        });

                        if let Some(act) = action {
                            suppressed_keys.push(keycode);
                            return FilterResult::Intercept(act);
                        }
                    }

                    if overview_open && !is_super_key {
                        let raw_utf8 = ::xkbcommon::xkb::keysym_to_utf8(keysym);
                        let utf8 = (!raw_utf8.is_empty()).then_some(raw_utf8);
                        suppressed_keys.push(keycode);
                        return FilterResult::Intercept(KeyAction::OverviewKey {
                            keysym: keysym.raw(),
                            utf8,
                            pressed: true,
                            ctrl: eff_mods.ctrl,
                            alt: eff_mods.alt,
                            logo: eff_mods.logo,
                        });
                    }

                    FilterResult::Forward
                } else {
                    let suppressed = suppressed_keys.contains(&keycode);
                    if suppressed {
                        suppressed_keys.retain(|k| *k != keycode);
                        if overview_open && !is_super_key {
                            let raw_utf8 = ::xkbcommon::xkb::keysym_to_utf8(keysym);
                            let utf8 = (!raw_utf8.is_empty()).then_some(raw_utf8);
                            return FilterResult::Intercept(KeyAction::OverviewKey {
                                keysym: keysym.raw(),
                                utf8,
                                pressed: false,
                                ctrl: eff_mods.ctrl,
                                alt: eff_mods.alt,
                                logo: eff_mods.logo,
                            });
                        }
                        FilterResult::Intercept(KeyAction::None)
                    } else {
                        FilterResult::Forward
                    }
                }
            })
            .unwrap_or(KeyAction::None);

        self.suppressed_keys = suppressed_keys;
        let layout_changed_by_xkb = self.sync_active_layout_and_broadcast();

        let modifier_layout_triggered = if inhibited {
            reset_layout_switch_tracker();
            false
        } else {
            let fired = update_layout_switch_tracker(
                if layout_changed_by_xkb {
                    None
                } else {
                    active_layout_switch
                },
                evdev_raw,
                state == KeyState::Pressed,
                caps_is_ctrl,
                swap_alt_win,
            );
            if layout_changed_by_xkb || !matches!(action, KeyAction::None) {
                poison_layout_switch_tracker();
                false
            } else {
                fired
            }
        };

        // Avoid double-switching if XKB's `grp:...` option already toggled the layout on this key.
        if matches!(action, KeyAction::LayoutNext) && layout_changed_by_xkb {
            return KeyAction::None;
        }
        if modifier_layout_triggered && matches!(action, KeyAction::None) {
            return KeyAction::LayoutNext;
        }
        if trigger_super_tap
            && !self.is_installer_mode()
            && matches!(action, KeyAction::None)
            && (!inhibited || self.builtin_shell.is_overview_open())
        {
            return KeyAction::ToggleOverview;
        }
        action
    }

    fn on_pointer_button<B: InputBackend>(&mut self, evt: B::PointerButtonEvent) {
        // Release intro on screen: clicks reach no window under it.
        if crate::release_intro::is_active() {
            return;
        }
        let button = evt.button_code();
        let state = wl_pointer::ButtonState::from(evt.state());
        let pointer_loc = self.pointer.current_location();
        if wl_pointer::ButtonState::Pressed == state {
            self.super_tap_pending = None;
            poison_layout_switch_tracker();
            // A context menu opened under a still pointer has not had its pointer focus or
            // position yet: settle both first, so the first click picks the item.
            if self.builtin_shell.is_context_menu_open() {
                self.refresh_pointer_focus();
            }
        }

        if self.session_lock.is_locked() {
            if wl_pointer::ButtonState::Pressed == state {
                self.update_keyboard_focus(pointer_loc, SCOUNTER.next_serial());
            }
            let Ok(button_state) = state.try_into() else {
                return;
            };
            let serial = SCOUNTER.next_serial();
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

        // Built-in LockScreen, modal PowerMenu, or Screenshot UI captures pointer clicks exclusively.
        if self.builtin_shell.is_locked()
            || self.builtin_shell.is_power_menu_open()
            || self.builtin_shell.is_screenshot_ui_open()
        {
            if self.builtin_shell.is_screenshot_ui_open()
                && !self.builtin_shell.is_locked()
                && !self.builtin_shell.is_power_menu_open()
            {
                let primary_geo = self
                    .primary_output()
                    .and_then(|o| self.space.output_geometry(&o));
                if primary_geo.is_some_and(|g| !g.to_f64().contains(pointer_loc)) {
                    if wl_pointer::ButtonState::Pressed == state {
                        self.select_screenshot_output_at(pointer_loc);
                    }
                    return;
                }
            }
            if wl_pointer::ButtonState::Pressed == state && !self.pointer.is_grabbed() {
                let under = self.surface_under(pointer_loc);
                let needs_enter =
                    self.pointer.current_focus().as_ref() != under.as_ref().map(|(t, _)| t);
                if needs_enter {
                    let pointer = self.pointer.clone();
                    pointer.motion(
                        self,
                        under,
                        &MotionEvent {
                            location: pointer_loc,
                            serial: SCOUNTER.next_serial(),
                            time: evt.time_msec(),
                        },
                    );
                    pointer.frame(self);
                }
            }
            let Ok(button_state) = state.try_into() else {
                return;
            };
            let serial = SCOUNTER.next_serial();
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

        // Interactive Shift+Print region selection captures clicks without forwarding to clients.
        if self.wm.region_select.is_some() {
            if button == BTN_RIGHT && state == wl_pointer::ButtonState::Pressed {
                self.wm.region_select = None;
                self.wm.cursor_override = None;
                self.mark_dirty();
            } else if button == BTN_LEFT {
                match state {
                    wl_pointer::ButtonState::Pressed => {
                        if let Some(sel) = self.wm.region_select.as_mut() {
                            sel.anchor = Some(pointer_loc);
                            sel.current = pointer_loc;
                        }
                        self.mark_dirty();
                    }
                    wl_pointer::ButtonState::Released => {
                        let finished_rect = self.wm.region_select.take().and_then(|mut sel| {
                            sel.current = pointer_loc;
                            sel.rect()
                        });
                        self.wm.cursor_override = None;
                        self.mark_dirty();
                        if let Some(rect) = finished_rect {
                            self.trigger_screenshot_region(rect);
                        }
                    }
                    _ => {}
                }
            }
            return;
        }

        // Pre-handle built-in shell context menu dismissal and active desktop drags.
        if self.shell_on_pointer_button_pre(
            button,
            wl_pointer::ButtonState::Pressed == state,
            pointer_loc,
        ) {
            if wl_pointer::ButtonState::Released == state && self.pointer.is_grabbed() {
                let pointer = self.pointer.clone();
                pointer.unset_grab(self, SCOUNTER.next_serial(), evt.time_msec());
            }
            self.mark_dirty();
            return;
        }

        if wl_pointer::ButtonState::Pressed == state && !self.pointer.is_grabbed() {
            // The Super key itself must be down, not just the modifier flag: a release that never
            // arrived (terminal switch, the VM host taking the key) would otherwise turn every
            // click into a window move.
            let super_held = self.seat.get_keyboard().is_some_and(|kb| {
                kb.modifier_state().logo
                    && kb.pressed_keys().iter().any(|k| matches!(k.raw(), 133 | 134))
            });

            // Super + Left-drag anywhere on a window moves it; Super + Right-drag resizes it,
            // without forwarding the button press to the client.
            if super_held
                && (button == BTN_LEFT || button == BTN_RIGHT)
                && !self.top_layer_or_fullscreen_covers(pointer_loc)
            {
                if let Some((id, window)) = self.wm_window_under(pointer_loc) {
                    let _ = self.wm_focus_window(id);
                    let Ok(button_state) = state.try_into() else {
                        return;
                    };
                    let serial = SCOUNTER.next_serial();
                    if button == BTN_LEFT {
                        self.start_compositor_move_grab(window, button, serial, pointer_loc);
                    } else {
                        let loc = self
                            .space
                            .element_location(&window)
                            .or_else(|| self.wm.window_by_id(id).map(|w| w.location))
                            .unwrap_or_default();
                        let size = window.geometry().size;
                        let rel_x = pointer_loc.x - loc.x as f64;
                        let rel_y = pointer_loc.y - loc.y as f64;
                        let mut edges = crate::shell::ResizeEdge::empty();
                        if rel_x < size.w as f64 * 0.5 {
                            edges |= crate::shell::ResizeEdge::LEFT;
                        } else {
                            edges |= crate::shell::ResizeEdge::RIGHT;
                        }
                        if rel_y < size.h as f64 * 0.5 {
                            edges |= crate::shell::ResizeEdge::TOP;
                        } else {
                            edges |= crate::shell::ResizeEdge::BOTTOM;
                        }
                        self.start_compositor_resize_grab(
                            window,
                            edges,
                            button,
                            serial,
                            pointer_loc,
                        );
                    }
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
            if button == BTN_LEFT {
                if let Some((window, id, edges)) = self.wm_resize_edge_under(pointer_loc) {
                    let _ = self.wm_focus_window(id);
                    let Ok(button_state) = state.try_into() else {
                        return;
                    };
                    let serial = SCOUNTER.next_serial();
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
        }

        if wl_pointer::ButtonState::Pressed == state {
            self.update_keyboard_focus(pointer_loc, SCOUNTER.next_serial());
            // Ensure pointer focus matches the topmost surface under the cursor (including a
            // newly activated/raised window) so the very first click always reaches the client.
            if !self.pointer.is_grabbed() {
                let under = self.surface_under(pointer_loc);
                let needs_enter =
                    self.pointer.current_focus().as_ref() != under.as_ref().map(|(t, _)| t);
                if needs_enter {
                    let pointer = self.pointer.clone();
                    pointer.motion(
                        self,
                        under,
                        &MotionEvent {
                            location: pointer_loc,
                            serial: SCOUNTER.next_serial(),
                            time: evt.time_msec(),
                        },
                    );
                    pointer.frame(self);
                }
            }
        }
        let Ok(button_state) = state.try_into() else {
            return;
        };
        let serial = SCOUNTER.next_serial();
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

    /// Re-evaluate the surface under the current pointer location and update pointer focus
    /// whenever layout or stacking changed (no-op while a pointer grab is active).
    pub fn refresh_pointer_focus(&mut self) {
        if self.pointer.is_grabbed() {
            return;
        }
        let pos = self.pointer.current_location();
        let under = self.surface_under(pos);
        let current = self.pointer.current_focus();
        if under.is_some() || current.is_some() {
            let pointer = self.pointer.clone();
            pointer.motion(
                self,
                under,
                &MotionEvent {
                    location: pos,
                    serial: SCOUNTER.next_serial(),
                    time: self.clock.now().as_millis(),
                },
            );
            pointer.frame(self);
        }
        self.update_hover_resize_cursor(pos);
    }

    fn top_layer_or_fullscreen_covers(&self, pos: Point<f64, Logical>) -> bool {
        let Some(output) = self.space.outputs().find(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|geometry| geometry.to_f64().contains(pos))
        }) else {
            return false;
        };
        let Some(output_geo) = self.space.output_geometry(output) else {
            return false;
        };
        if output
            .user_data()
            .get::<FullscreenSurface>()
            .and_then(|f| f.get())
            .is_some()
        {
            return true;
        }
        if self.shell_layer_under(output, output_geo, pos).is_some() {
            return true;
        }
        let layers = layer_map_for_output(output);
        layers
            .layer_under(WlrLayer::Overlay, pos - output_geo.loc.to_f64())
            .or_else(|| layers.layer_under(WlrLayer::Top, pos - output_geo.loc.to_f64()))
            .and_then(|layer| {
                let layer_loc = layers.layer_geometry(layer)?.loc;
                layer.surface_under(
                    pos - output_geo.loc.to_f64() - layer_loc.to_f64(),
                    WindowSurfaceType::ALL,
                )
            })
            .is_some()
    }

    fn update_hover_resize_cursor(&mut self, pos: Point<f64, Logical>) {
        if self.is_session_locked() || self.builtin_shell.is_power_menu_open() {
            if self.wm.cursor_override.take().is_some() {
                self.mark_dirty();
            }
            return;
        }
        if let Some(sel) = self.wm.region_select.as_mut() {
            sel.current = pos;
            self.wm.cursor_override = Some(CursorIcon::Crosshair);
            self.mark_dirty();
            return;
        }
        if self.pointer.is_grabbed() {
            return;
        }
        let new_override = if self.top_layer_or_fullscreen_covers(pos) {
            None
        } else {
            self.wm_resize_edge_under(pos)
                .and_then(|(_, _, edges)| cursor_for_resize_edge(edges))
        };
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
                            let _ = self.wm_focus_window(window.id());
                            return;
                        }
                    }

                    if self.shell_layer_under(output, output_geo, location).is_some() {
                        // Clicking the top panel does not steal window keyboard focus or pass through.
                        return;
                    }

                    let layers = layer_map_for_output(output);
                    if let Some(layer) = layers
                        .layer_under(WlrLayer::Overlay, location - output_geo.loc.to_f64())
                        .or_else(|| layers.layer_under(WlrLayer::Top, location - output_geo.loc.to_f64()))
                    {
                        if !layer.can_receive_keyboard_focus() {
                            // On-screen keyboard and other passive overlays: a click must not
                            // move keyboard focus away from the window being typed into.
                            if let Some(layer_geo) = layers.layer_geometry(layer) {
                                if layer
                                    .surface_under(
                                        location - output_geo.loc.to_f64() - layer_geo.loc.to_f64(),
                                        WindowSurfaceType::ALL,
                                    )
                                    .is_some()
                                {
                                    return;
                                }
                            }
                        }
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
                                    self.wm_set_active_id(None);
                                    keyboard.set_focus(self, Some(layer.into()), serial);
                                    return;
                                }
                            }
                        }
                    }
                }
            }

            if let Some((id, _)) = self.wm_window_under(location) {
                let _ = self.wm_focus_window(id);
                return;
            }

            if let Some(output) = output.as_ref() {
                if let Some(output_geo) = self.space.output_geometry(output) {
                    if self.shell_layer_under(output, output_geo, location).is_some() {
                        // Clicking the top panel does not steal window keyboard focus or pass through.
                        return;
                    }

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
                                    self.wm_set_active_id(None);
                                    keyboard.set_focus(self, Some(layer.into()), serial);
                                    return;
                                }
                            }
                        }
                    }
                    std::mem::drop(layers);

                    if let Some((shell_layer, _)) =
                        self.shell_desktop_layer_under(output, output_geo, location)
                    {
                        self.wm_set_active_id(None);
                        keyboard.set_focus(
                            self,
                            Some(crate::focus::KeyboardFocusTarget::ShellLayer(shell_layer)),
                            serial,
                        );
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
                .is_some_and(|geometry| geometry.to_f64().contains(pos))
        })?;
        let output_geo = self.space.output_geometry(output)?;

        if self.session_lock.is_locked() {
            return self.session_lock.surface_under(output, output_geo.loc);
        }

        if self.builtin_shell.is_locked() || self.builtin_shell.is_power_menu_open() {
            return self
                .shell_layer_under(output, output_geo, pos)
                .map(|(layer, origin)| (PointerFocusTarget::ShellLayer(layer), origin));
        }

        // The desktop's delete confirmation is modal above every window: clicks reach it (a click
        // beside the card cancels it, as on an empty desktop).
        if self.builtin_shell.is_desktop_confirm_open() {
            return self
                .shell_desktop_layer_under(output, output_geo, pos)
                .map(|(layer, origin)| (PointerFocusTarget::ShellLayer(layer), origin));
        }

        let layers = layer_map_for_output(output);

        if let Some((surface, loc)) = output
            .user_data()
            .get::<FullscreenSurface>()
            .and_then(|f| f.get())
            .and_then(|w| w.surface_under(pos - output_geo.loc.to_f64(), WindowSurfaceType::ALL))
        {
            return Some((surface, (loc + output_geo.loc).to_f64()));
        }

        if let Some(focus) = layers
            .layer_under(WlrLayer::Overlay, pos - output_geo.loc.to_f64())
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
                            (loc + layer_loc + output_geo.loc).to_f64(),
                        )
                    })
            })
        {
            return Some(focus);
        }

        if let Some((shell_layer, origin)) = self.shell_layer_under(output, output_geo, pos) {
            return Some((PointerFocusTarget::ShellLayer(shell_layer), origin));
        }

        if let Some(focus) = layers
            .layer_under(WlrLayer::Top, pos - output_geo.loc.to_f64())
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
                            (loc + layer_loc + output_geo.loc).to_f64(),
                        )
                    })
            })
        {
            return Some(focus);
        }

        // X11 menus and drop-downs sit above windows.
        for xs in self.wm.x11_overrides.iter().rev() {
            let geo = xs.geometry();
            if geo.to_f64().contains(pos) {
                return Some((PointerFocusTarget::X11Surface(xs.clone()), geo.loc.to_f64()));
            }
        }
        if let Some((_, _, target, origin)) = self.wm_surface_under(pos, output_geo) {
            return Some((target, origin));
        }

        if let Some(focus) = layers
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
                            (loc + layer_loc + output_geo.loc).to_f64(),
                        )
                    })
            })
        {
            return Some(focus);
        }

        drop(layers);
        self.shell_desktop_layer_under(output, output_geo, pos)
            .map(|(layer, origin)| (PointerFocusTarget::ShellLayer(layer), origin))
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

        // Scroll speed from Settings → Mouse and touchpad (wheels vs touchpads separately).
        let factor = match evt.source() {
            AxisSource::Finger | AxisSource::Continuous => self.wm.settings.pointer.touchpad_scroll_speed,
            _ => self.wm.settings.pointer.mouse_scroll_speed,
        }
        .clamp(0.25, 4.0);
        let horizontal_amount = horizontal_amount * factor;
        let vertical_amount = vertical_amount * factor;
        let horizontal_amount_discrete = horizontal_amount_discrete.map(|v| v * factor);
        let vertical_amount_discrete = vertical_amount_discrete.map(|v| v * factor);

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
                    if let Some(cur) = self.display_state.get(output_name).map(|o| o.scale) {
                        let next = (cur + 0.25).min(3.0);
                        let _ = self.apply_output_command(OutputCommand {
                            name: output_name.to_string(),
                            action: OutputAction::Scale(next),
                            try_secs: None,
                        });
                    }
                }

                KeyAction::ScaleDown => {
                    if let Some(cur) = self.display_state.get(output_name).map(|o| o.scale) {
                        let next = (cur - 0.25).max(1.0);
                        let _ = self.apply_output_command(OutputCommand {
                            name: output_name.to_string(),
                            action: OutputAction::Scale(next),
                            try_secs: None,
                        });
                    }
                }

                KeyAction::RotateOutput => {
                    if let Some(cur) = self.display_state.get(output_name).map(|o| o.transform.as_str()) {
                        let next = next_transform_name(cur).to_string();
                        let _ = self.apply_output_command(OutputCommand {
                            name: output_name.to_string(),
                            action: OutputAction::Transform(next),
                            try_secs: None,
                        });
                    }
                }

                action => match action {
                    KeyAction::VtSwitch(_) | KeyAction::Screen(_) | KeyAction::ToggleTint => {
                        warn!(?action, output_name, "Key action unsupported on windowed backend");
                    }
                    other => self.process_common_key_action(other),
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
            InputEvent::GestureSwipeBegin { event } => self.on_gesture_swipe_begin::<B>(event),
            InputEvent::GestureSwipeUpdate { event } => self.on_gesture_swipe_update::<B>(event),
            InputEvent::GestureSwipeEnd { event } => self.on_gesture_swipe_end::<B>(event),
            InputEvent::GesturePinchBegin { event } => self.on_gesture_pinch_begin::<B>(event),
            InputEvent::GesturePinchUpdate { event } => self.on_gesture_pinch_update::<B>(event),
            InputEvent::GesturePinchEnd { event } => self.on_gesture_pinch_end::<B>(event),
            InputEvent::GestureHoldBegin { event } => self.on_gesture_hold_begin::<B>(event),
            InputEvent::GestureHoldEnd { event } => self.on_gesture_hold_end::<B>(event),
            _ => (),
        }
    }

    fn should_intercept_swipe_gesture(&self, fingers: u32) -> bool {
        let cfg = &self.wm.settings.pointer;
        cfg.touchpad_gestures
            && cfg.gesture_fingers.matches(fingers)
            && !self.is_installer_mode()
            && !self.is_session_locked()
            && !self.builtin_shell.is_power_menu_open()
            && !self.builtin_shell.is_switcher_open()
            && self.wm.region_select.is_none()
            && !self.pointer.is_grabbed()
            && !self.builtin_shell.is_overview_dragging()
            && !self.builtin_shell.is_desktop_dragging()
    }

    pub fn cancel_active_swipe_gesture(&mut self) {
        if !self.swipe_gesture.is_active() {
            return;
        }
        let ws_count = self.wm.workspaces.count();
        match self.swipe_gesture.end(true, 0, ws_count) {
            Some(SwipeEndOutcome::OverviewCommit {
                target,
                progress_vel,
                apps_vel,
            }) => {
                self.finish_overview_gesture(target, progress_vel, apps_vel);
            }
            Some(SwipeEndOutcome::WorkspaceCommit {
                target_ws,
                velocity,
            }) => {
                self.wm_finish_workspace_gesture(target_ws, velocity);
            }
            _ => {}
        }
    }

    fn on_gesture_swipe_begin<B: InputBackend>(&mut self, evt: B::GestureSwipeBeginEvent) {
        let fingers = evt.fingers();
        if self.should_intercept_swipe_gesture(fingers) {
            self.swipe_gesture.begin(fingers, evt.time_msec());
            return;
        }
        let serial = SCOUNTER.next_serial();
        let pointer = self.pointer.clone();
        pointer.gesture_swipe_begin(
            self,
            &GestureSwipeBeginEvent {
                serial,
                time: evt.time_msec(),
                fingers,
            },
        );
    }

    fn on_gesture_swipe_update<B: InputBackend>(&mut self, evt: B::GestureSwipeUpdateEvent) {
        if self.swipe_gesture.is_active() {
            let delta = evt.delta();
            if let Some(outcome) = self.swipe_gesture.update(delta.x, delta.y, evt.time_msec()) {
                match outcome {
                    SwipeUpdateOutcome::Pending => {}
                    SwipeUpdateOutcome::LockVertical => {
                        if let Some((stage, p, ap)) = self.begin_overview_gesture() {
                            if let Some(SwipeUpdateOutcome::OverviewProgress {
                                progress,
                                apps_progress,
                            }) = self.swipe_gesture.lock_vertical(stage, p, ap)
                            {
                                self.update_overview_gesture(progress, apps_progress);
                            }
                        }
                    }
                    SwipeUpdateOutcome::LockHorizontal => {
                        let start_ws = self.wm.workspaces.active();
                        let start_pos = self.wm.workspaces.begin_gesture();
                        if let Some(SwipeUpdateOutcome::WorkspaceRawPos(raw_pos)) =
                            self.swipe_gesture.lock_horizontal(start_ws, start_pos)
                        {
                            self.wm.workspaces.update_gesture(raw_pos);
                            self.mark_dirty();
                        }
                    }
                    SwipeUpdateOutcome::OverviewProgress {
                        progress,
                        apps_progress,
                    } => {
                        self.update_overview_gesture(progress, apps_progress);
                    }
                    SwipeUpdateOutcome::WorkspaceRawPos(raw_pos) => {
                        self.wm.workspaces.update_gesture(raw_pos);
                        self.mark_dirty();
                    }
                }
            }
            return;
        }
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
        if self.swipe_gesture.is_active() {
            let mut ws_count = self.wm.workspaces.count();
            // Dynamic workspaces: swiping past the last one opens a new one when the current one
            // has windows (an empty last workspace is already the «new» one).
            let active = self.wm.workspaces.active();
            if ws_count < 9
                && !evt.cancelled()
                && self.swipe_gesture.pulls_past_last(evt.time_msec(), ws_count)
                && self.wm.windows.iter().any(|w| w.workspace == active)
            {
                ws_count += 1;
                self.wm.workspaces.set_count(ws_count);
            }
            match self
                .swipe_gesture
                .end(evt.cancelled(), evt.time_msec(), ws_count)
            {
                Some(SwipeEndOutcome::OverviewCommit {
                    target,
                    progress_vel,
                    apps_vel,
                }) => {
                    self.finish_overview_gesture(target, progress_vel, apps_vel);
                }
                Some(SwipeEndOutcome::WorkspaceCommit {
                    target_ws,
                    velocity,
                }) => {
                    self.wm_finish_workspace_gesture(target_ws, velocity);
                }
                _ => {}
            }
            return;
        }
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
        self.shell_on_global_pointer_motion(pos);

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
        self.super_tap_pending = None;
        reset_layout_switch_tracker();
        self.cancel_active_swipe_gesture();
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

impl FavorState<UdevData> {
    pub fn process_input_event<B: InputBackend>(&mut self, dh: &DisplayHandle, event: InputEvent<B>) {
        // Device sounds for keyboards / mice / tablets plugged in or out later (the start-up
        // enumeration stays silent).
        {
            static FIRST: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            let first = *FIRST.get_or_init(std::time::Instant::now);
            if first.elapsed() > std::time::Duration::from_secs(15) {
                match &event {
                    InputEvent::DeviceAdded { .. } => crate::sys_monitor::device_sound(true),
                    InputEvent::DeviceRemoved { .. } => crate::sys_monitor::device_sound(false),
                    _ => {}
                }
            }
        }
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
                        let name = output.name();
                        let scale = output.current_scale().fractional_scale();
                        let new_scale = (scale + 0.25).min(3.0);
                        let _ = self.apply_output_command(OutputCommand {
                            name,
                            action: OutputAction::Scale(new_scale),
                            try_secs: None,
                        });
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
                        let name = output.name();
                        let scale = output.current_scale().fractional_scale();
                        let new_scale = (scale - 0.25).max(1.0);
                        let _ = self.apply_output_command(OutputCommand {
                            name,
                            action: OutputAction::Scale(new_scale),
                            try_secs: None,
                        });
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
                        let name = output.name();
                        let cur = self
                            .display_state
                            .get(&name)
                            .map(|o| o.transform.as_str())
                            .unwrap_or("normal");
                        let next = next_transform_name(cur).to_string();
                        let _ = self.apply_output_command(OutputCommand {
                            name,
                            action: OutputAction::Transform(next),
                            try_secs: None,
                        });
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
            InputEvent::SwitchToggle { event } => {
                use smithay::backend::input::{Switch, SwitchState, SwitchToggleEvent};
                if event.switch() == Some(Switch::Lid) && event.state() == SwitchState::On {
                    self.on_lid_closed();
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
        if !self.is_session_locked()
            && !self.builtin_shell.is_power_menu_open()
            && !self.builtin_shell.is_screenshot_ui_open()
        {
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
        self.shell_on_global_pointer_motion_with_delta(pointer_location, Some(evt.delta_unaccel()));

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

        if !self.is_session_locked()
            && !self.builtin_shell.is_power_menu_open()
            && !self.builtin_shell.is_screenshot_ui_open()
        {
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
        self.shell_on_global_pointer_motion(pointer_location);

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
            self.shell_on_global_pointer_motion(pointer_location);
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
        if crate::release_intro::is_active() {
            return;
        }
        let Some(handle) = self.seat.get_touch() else {
            return;
        };
        let Some(touch_location) = self.touch_location_transformed(&evt) else {
            return;
        };

        self.update_keyboard_focus(touch_location, SCOUNTER.next_serial());

        let serial = SCOUNTER.next_serial();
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
        let geos: Vec<_> = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .collect();
        if geos.is_empty() {
            return pos;
        }
        if geos.iter().any(|g| g.to_f64().contains(pos)) {
            return pos;
        }
        // Snap to the closest point on the nearest output rectangle.
        let mut best = pos;
        let mut best_dist = f64::INFINITY;
        for g in geos {
            let min_x = g.loc.x as f64;
            let min_y = g.loc.y as f64;
            let max_x = (g.loc.x + g.size.w - 1).max(g.loc.x) as f64;
            let max_y = (g.loc.y + g.size.h - 1).max(g.loc.y) as f64;
            let cx = pos.x.clamp(min_x, max_x);
            let cy = pos.y.clamp(min_y, max_y);
            let dist = (pos.x - cx).powi(2) + (pos.y - cy).powi(2);
            if dist < best_dist {
                best_dist = dist;
                best = Point::from((cx, cy));
            }
        }
        best
    }
}

fn next_transform_name(current: &str) -> &'static str {
    match current {
        "normal" => "90",
        "90" => "180",
        "180" => "270",
        _ => "normal",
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
    ToggleOverview,
    OpenLauncher,
    OverviewKey {
        keysym: u32,
        utf8: Option<String>,
        pressed: bool,
        ctrl: bool,
        alt: bool,
        logo: bool,
    },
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
    WmCycleFocus { backward: bool },
    WmShowDesktop,
    Magnifier(crate::wm::MagnifierCommand),
    /// Clipboard history (`false`) or emoji (`true`) panel.
    ClipPanel(bool),
    LayoutNext,
    ScreenshotUi,
    ScreenshotFull,
    ScreenshotWindow,
    ToggleRecord,
    VolumeUp,
    VolumeDown,
    VolumeMute,
    BrightnessUp,
    BrightnessDown,
    /// Keyboard backlight keys: step up (`1`), down (`-1`), on/off (`0`).
    KbdBacklight(i32),
    Lock,
    PowerMenu,
    None,
}

fn lookup_fixed_hardware_key(evdev_code: u16) -> Option<KeyAction> {
    let action_name = favor_input::shortcuts::FIXED_KEYS
        .iter()
        .find(|&&(code, _)| code == evdev_code)
        .map(|&(_, name)| name)?;
    match action_name {
        "vol_mute" => Some(KeyAction::VolumeMute),
        "vol_down" => Some(KeyAction::VolumeDown),
        "vol_up" => Some(KeyAction::VolumeUp),
        "bright_down" => Some(KeyAction::BrightnessDown),
        "bright_up" => Some(KeyAction::BrightnessUp),
        "kbd_light_up" => Some(KeyAction::KbdBacklight(1)),
        "kbd_light_down" => Some(KeyAction::KbdBacklight(-1)),
        "kbd_light_toggle" => Some(KeyAction::KbdBacklight(0)),
        "power" => Some(KeyAction::PowerMenu),
        _ => None,
    }
}

fn lookup_multimedia_keysym(keysym: Keysym) -> Option<KeyAction> {
    match keysym.raw() {
        xkb::KEY_XF86AudioMute => Some(KeyAction::VolumeMute),
        xkb::KEY_XF86AudioLowerVolume => Some(KeyAction::VolumeDown),
        xkb::KEY_XF86AudioRaiseVolume => Some(KeyAction::VolumeUp),
        xkb::KEY_XF86MonBrightnessDown => Some(KeyAction::BrightnessDown),
        xkb::KEY_XF86MonBrightnessUp => Some(KeyAction::BrightnessUp),
        xkb::KEY_XF86KbdBrightnessUp => Some(KeyAction::KbdBacklight(1)),
        xkb::KEY_XF86KbdBrightnessDown => Some(KeyAction::KbdBacklight(-1)),
        xkb::KEY_XF86KbdLightOnOff => Some(KeyAction::KbdBacklight(0)),
        xkb::KEY_XF86PowerOff => Some(KeyAction::PowerMenu),
        _ => None,
    }
}

fn lookup_wm_shortcut(
    shortcuts: &favor_input::Shortcuts,
    record_shortcut: &str,
    modifiers: ModifiersState,
    evdev_code: u16,
) -> Option<KeyAction> {
    if evdev_code == 0 || favor_input::shortcuts::is_modifier(evdev_code) {
        return None;
    }

    let combo = favor_input::Combo {
        ctrl: modifiers.ctrl,
        alt: modifiers.alt,
        shift: modifiers.shift,
        sup: modifiers.logo,
        key: evdev_code,
    };

    // Screen recording toggle (default `Ctrl+Shift+Alt+R`, configurable in settings).
    let trimmed_rec = record_shortcut.trim();
    if !trimmed_rec.is_empty() && !trimmed_rec.eq_ignore_ascii_case("none") {
        if let Some(rec_combo) = favor_input::Combo::parse(trimmed_rec) {
            if rec_combo == combo {
                return Some(KeyAction::ToggleRecord);
            }
        }
    }

    // Immediate window and full-screen modifiers on Print (evdev 99) or the configured screenshot key.
    // Bare Print resolves via `shortcuts.lookup` to `ScreenshotUi`.
    let screenshot_key = shortcuts.get("screenshot").map(|c| c.key).unwrap_or(99);
    if evdev_code == screenshot_key && !modifiers.ctrl && !modifiers.logo {
        if modifiers.alt && !modifiers.shift {
            return Some(KeyAction::ScreenshotWindow);
        }
        if modifiers.shift && !modifiers.alt {
            return Some(KeyAction::ScreenshotFull);
        }
    }

    // Alt+Shift+Tab cycles backward in the window switcher (mirroring `switch_window` = Alt+Tab).
    if let Some(sw_combo) = shortcuts.get("switch_window") {
        if sw_combo.key == evdev_code
            && sw_combo.alt == modifiers.alt
            && sw_combo.ctrl == modifiers.ctrl
            && sw_combo.sup == modifiers.logo
            && !sw_combo.shift
            && modifiers.shift
        {
            return Some(KeyAction::WmCycleFocus { backward: true });
        }
    }

    match shortcuts.lookup(combo)? {
        "launcher" => Some(KeyAction::OpenLauncher),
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
        "switch_window" => Some(KeyAction::WmCycleFocus { backward: false }),
        "desktop" => Some(KeyAction::WmShowDesktop),
        "magnifier" => Some(KeyAction::Magnifier(crate::wm::MagnifierCommand::Toggle)),
        "clipboard" => Some(KeyAction::ClipPanel(false)),
        "emoji" => Some(KeyAction::ClipPanel(true)),
        "zoom_in" => Some(KeyAction::Magnifier(crate::wm::MagnifierCommand::ZoomIn)),
        "zoom_out" => Some(KeyAction::Magnifier(crate::wm::MagnifierCommand::ZoomOut)),
        "layout_next" => Some(KeyAction::LayoutNext),
        "screenshot" => Some(KeyAction::ScreenshotUi),
        "lock" => Some(KeyAction::Lock),
        "power" => Some(KeyAction::PowerMenu),
        "terminal" => Some(KeyAction::Run("favor-terminal".into())),
        "explorer" => Some(KeyAction::Run("favor-files".into())),
        "settings" => Some(KeyAction::Run("favor-settings".into())),
        _ => None,
    }
}

/// Compute the new raw backlight level given `current`, `max`, and a percentage delta.
pub fn adjust_backlight_value(current: u32, max: u32, delta_pct: i32) -> u32 {
    if max == 0 {
        return 0;
    }
    let min_val = ((max as f64) * 0.05).round().max(1.0) as u32;
    let step = ((max as f64) * (delta_pct.unsigned_abs() as f64 / 100.0))
        .round()
        .max(1.0) as i64;
    let signed_delta = if delta_pct >= 0 { step } else { -step };
    let candidate = (current as i64 + signed_delta).clamp(min_val as i64, max as i64);
    candidate as u32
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
        Some(KeyAction::Run("favor-terminal".into()))
    } else if modifiers.logo && modifiers.alt && (xkb::KEY_1..=xkb::KEY_9).contains(&keysym.raw()) {
        Some(KeyAction::Screen((keysym.raw() - xkb::KEY_1) as usize))
    } else if modifiers.ctrl && modifiers.shift && !modifiers.logo && keysym == Keysym::Escape {
        // Task manager, as on Windows. It raises an already open window itself.
        Some(KeyAction::Run("favor-monitor".into()))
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModifierKind {
    Ctrl,
    Alt,
    Shift,
    Super,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ModMask {
    ctrl: bool,
    alt: bool,
    shift: bool,
    sup: bool,
}

impl ModMask {
    fn from_shortcut(sc: favor_config::LayoutSwitchShortcut) -> Self {
        Self {
            ctrl: sc.ctrl,
            alt: sc.alt,
            shift: sc.shift,
            sup: sc.sup,
        }
    }

    fn is_subset_of(self, target: Self) -> bool {
        (!self.ctrl || target.ctrl)
            && (!self.alt || target.alt)
            && (!self.shift || target.shift)
            && (!self.sup || target.sup)
    }
}

fn modifier_kind_for_evdev(
    evdev: u16,
    caps_is_ctrl: bool,
    swap_alt_win: bool,
) -> Option<ModifierKind> {
    match evdev {
        29 | 97 => Some(ModifierKind::Ctrl),
        58 if caps_is_ctrl => Some(ModifierKind::Ctrl),
        42 | 54 => Some(ModifierKind::Shift),
        56 | 100 => Some(if swap_alt_win {
            ModifierKind::Super
        } else {
            ModifierKind::Alt
        }),
        125 | 126 => Some(if swap_alt_win {
            ModifierKind::Alt
        } else {
            ModifierKind::Super
        }),
        _ => None,
    }
}

/// Tracks modifier-only layout switch chords (e.g. `Alt+Shift`, `Ctrl+Shift`) so they
/// trigger on modifier release (Windows-style) and never fire when another key (such as
/// `Alt+Shift+Tab`) or a pointer button occurs during the hold.
#[derive(Debug, Default)]
pub(crate) struct LayoutSwitchTracker {
    pressed: Vec<(u16, ModifierKind)>,
    armed: bool,
    poisoned: bool,
}

impl LayoutSwitchTracker {
    fn held_mask(&self) -> ModMask {
        let mut mask = ModMask::default();
        for &(_, kind) in &self.pressed {
            match kind {
                ModifierKind::Ctrl => mask.ctrl = true,
                ModifierKind::Alt => mask.alt = true,
                ModifierKind::Shift => mask.shift = true,
                ModifierKind::Super => mask.sup = true,
            }
        }
        mask
    }

    pub(crate) fn poison(&mut self) {
        self.armed = false;
        if !self.pressed.is_empty() {
            self.poisoned = true;
        }
    }

    pub(crate) fn reset(&mut self) {
        self.pressed.clear();
        self.armed = false;
        self.poisoned = false;
    }

    /// Feeds one key event and returns `true` when a modifier-only layout switch should fire.
    pub(crate) fn on_key(
        &mut self,
        target: Option<favor_config::LayoutSwitchShortcut>,
        evdev: u16,
        pressed: bool,
        caps_is_ctrl: bool,
        swap_alt_win: bool,
    ) -> bool {
        let target_mask = target
            .filter(|sc| sc.is_modifier_only())
            .map(ModMask::from_shortcut);

        if let Some(kind) = modifier_kind_for_evdev(evdev, caps_is_ctrl, swap_alt_win) {
            if pressed {
                if self.pressed.iter().any(|&(c, _)| c == evdev) {
                    return false;
                }
                self.pressed.push((evdev, kind));
                if let Some(tmask) = target_mask {
                    let held = self.held_mask();
                    if !held.is_subset_of(tmask) {
                        self.poisoned = true;
                        self.armed = false;
                    } else if !self.poisoned && held == tmask {
                        self.armed = true;
                    }
                } else {
                    self.armed = false;
                }
                false
            } else {
                let prev_mask = self.held_mask();
                self.pressed.retain(|&(c, _)| c != evdev);
                let new_mask = self.held_mask();

                let mut fire = false;
                if let Some(tmask) = target_mask {
                    if self.armed && !self.poisoned && prev_mask == tmask && new_mask != tmask {
                        fire = true;
                        self.armed = false;
                    }
                } else {
                    self.armed = false;
                }

                if self.pressed.is_empty() {
                    self.armed = false;
                    self.poisoned = false;
                }
                fire
            }
        } else {
            if pressed {
                self.poison();
            }
            false
        }
    }
}

thread_local! {
    static LAYOUT_SWITCH_TRACKER: std::cell::RefCell<LayoutSwitchTracker> =
        std::cell::RefCell::new(LayoutSwitchTracker::default());
}

fn update_layout_switch_tracker(
    target: Option<favor_config::LayoutSwitchShortcut>,
    evdev: u16,
    pressed: bool,
    caps_is_ctrl: bool,
    swap_alt_win: bool,
) -> bool {
    LAYOUT_SWITCH_TRACKER
        .with(|t| t.borrow_mut().on_key(target, evdev, pressed, caps_is_ctrl, swap_alt_win))
}

fn poison_layout_switch_tracker() {
    LAYOUT_SWITCH_TRACKER.with(|t| t.borrow_mut().poison());
}

fn reset_layout_switch_tracker() {
    LAYOUT_SWITCH_TRACKER.with(|t| t.borrow_mut().reset());
}

/// Resolves the active layout switching shortcut from `favor.toml` (`keyboard.layout_switch_shortcut`),
/// falling back to `shortcuts.conf` (`layout_next`) when `layout_switch_shortcut` is blank and
/// `input.conf` has `switch = custom`.
fn resolve_layout_switch_shortcut(
    settings: &favor_config::Settings,
    input_cfg: &favor_input::InputConfig,
    shortcuts: &favor_input::Shortcuts,
) -> Option<favor_config::LayoutSwitchShortcut> {
    let raw = settings.keyboard.layout_switch_shortcut.trim();
    if raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("off") {
        return None;
    }
    if let Some(sc) = favor_config::LayoutSwitchShortcut::parse(raw) {
        return Some(sc);
    }
    if raw.is_empty() && input_cfg.switch == "custom" {
        if let Some(c) = shortcuts.get("layout_next") {
            let sc = favor_config::LayoutSwitchShortcut {
                ctrl: c.ctrl,
                alt: c.alt,
                shift: c.shift,
                sup: c.sup,
                key: c.key,
            };
            if sc.is_valid() {
                return Some(sc);
            }
        }
    }
    None
}

/// Matches a key-based (non-modifier-only) layout switching shortcut on key press.
fn lookup_layout_key_shortcut(
    active: Option<favor_config::LayoutSwitchShortcut>,
    modifiers: ModifiersState,
    evdev_code: u16,
) -> Option<KeyAction> {
    let sc = active?;
    if sc.is_modifier_only() || sc.key == 0 || sc.key != evdev_code {
        return None;
    }
    if sc.ctrl == modifiers.ctrl
        && sc.alt == modifiers.alt
        && sc.shift == modifiers.shift
        && sc.sup == modifiers.logo
    {
        Some(KeyAction::LayoutNext)
    } else {
        None
    }
}

/// Checks whether a key-based layout switch shortcut conflicts with any active system shortcut.
/// Modifier-only shortcuts fire only on clean release without other keys, so they do not conflict
/// with key chords such as `Alt+Shift+Tab`.
#[cfg(test)]
fn layout_shortcut_conflicts_with_system(
    sc: favor_config::LayoutSwitchShortcut,
    shortcuts: &favor_input::Shortcuts,
    record_shortcut: &str,
) -> bool {
    if sc.is_modifier_only() || sc.key == 0 {
        return false;
    }
    let mods = ModifiersState {
        ctrl: sc.ctrl,
        alt: sc.alt,
        shift: sc.shift,
        logo: sc.sup,
        ..Default::default()
    };
    lookup_wm_shortcut(shortcuts, record_shortcut, mods, sc.key)
        .is_some_and(|act| !matches!(act, KeyAction::LayoutNext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backlight_step_clamps_between_min_and_max() {
        assert_eq!(adjust_backlight_value(500, 1000, 5), 550);
        assert_eq!(adjust_backlight_value(980, 1000, 5), 1000);
        assert_eq!(adjust_backlight_value(60, 1000, -5), 50);
        assert_eq!(adjust_backlight_value(50, 1000, -5), 50);
        assert_eq!(adjust_backlight_value(0, 0, 5), 0);
    }

    #[test]
    fn system_and_multimedia_shortcuts_resolve() {
        let shortcuts = favor_input::Shortcuts::default();
        let rec = "Ctrl+Shift+Alt+R";

        // Print -> Screenshot UI, Shift+Print -> full screenshot, Alt+Print -> active window,
        // Ctrl+Shift+Alt+R -> toggle screen recording
        assert!(matches!(
            lookup_wm_shortcut(&shortcuts, rec, ModifiersState::default(), 99),
            Some(KeyAction::ScreenshotUi)
        ));
        let alt_mod = ModifiersState { alt: true, ..Default::default() };
        assert!(matches!(
            lookup_wm_shortcut(&shortcuts, rec, alt_mod, 99),
            Some(KeyAction::ScreenshotWindow)
        ));
        let shift_mod = ModifiersState { shift: true, ..Default::default() };
        assert!(matches!(
            lookup_wm_shortcut(&shortcuts, rec, shift_mod, 99),
            Some(KeyAction::ScreenshotFull)
        ));
        let rec_mod = ModifiersState {
            ctrl: true,
            shift: true,
            alt: true,
            ..Default::default()
        };
        assert!(matches!(
            lookup_wm_shortcut(&shortcuts, rec, rec_mod, 19),
            Some(KeyAction::ToggleRecord)
        ));

        // Super+L -> lock, Super+Space -> layout_next
        let super_mod = ModifiersState { logo: true, ..Default::default() };
        assert!(matches!(
            lookup_wm_shortcut(&shortcuts, rec, super_mod, 38),
            Some(KeyAction::Lock)
        ));
        assert!(matches!(
            lookup_wm_shortcut(&shortcuts, rec, super_mod, 57),
            Some(KeyAction::LayoutNext)
        ));

        // Fixed hardware multimedia & power keys
        assert!(matches!(lookup_fixed_hardware_key(113), Some(KeyAction::VolumeMute)));
        assert!(matches!(lookup_fixed_hardware_key(114), Some(KeyAction::VolumeDown)));
        assert!(matches!(lookup_fixed_hardware_key(115), Some(KeyAction::VolumeUp)));
        assert!(matches!(lookup_fixed_hardware_key(224), Some(KeyAction::BrightnessDown)));
        assert!(matches!(lookup_fixed_hardware_key(225), Some(KeyAction::BrightnessUp)));
        assert!(matches!(lookup_fixed_hardware_key(116), Some(KeyAction::PowerMenu)));
    }

    #[test]
    fn modifier_only_layout_switch_triggers_on_release_and_ignores_alt_shift_tab() {
        let alt_shift = favor_config::LayoutSwitchShortcut::parse("Alt+Shift");
        let mut tracker = LayoutSwitchTracker::default();

        // Alt down, Shift down -> does NOT trigger on press.
        assert!(!tracker.on_key(alt_shift, 56, true, false, false));
        assert!(!tracker.on_key(alt_shift, 42, true, false, false));
        // Shift up -> triggers once on release.
        assert!(tracker.on_key(alt_shift, 42, false, false, false));
        // Alt up -> does NOT trigger a second time.
        assert!(!tracker.on_key(alt_shift, 56, false, false, false));

        // Reverse order: Shift down, Alt down, Alt up -> triggers once.
        assert!(!tracker.on_key(alt_shift, 42, true, false, false));
        assert!(!tracker.on_key(alt_shift, 56, true, false, false));
        assert!(tracker.on_key(alt_shift, 56, false, false, false));
        assert!(!tracker.on_key(alt_shift, 42, false, false, false));

        // Alt+Shift+Tab must NOT switch layouts on release.
        assert!(!tracker.on_key(alt_shift, 56, true, false, false));
        assert!(!tracker.on_key(alt_shift, 42, true, false, false));
        assert!(!tracker.on_key(alt_shift, 15, true, false, false)); // Tab down
        assert!(!tracker.on_key(alt_shift, 15, false, false, false)); // Tab up
        assert!(!tracker.on_key(alt_shift, 42, false, false, false)); // Shift up
        assert!(!tracker.on_key(alt_shift, 56, false, false, false)); // Alt up

        // Alt+Tab followed by Shift (reverse cycling in window switcher) must NOT switch layouts.
        assert!(!tracker.on_key(alt_shift, 56, true, false, false));
        assert!(!tracker.on_key(alt_shift, 15, true, false, false)); // Tab down
        assert!(!tracker.on_key(alt_shift, 15, false, false, false)); // Tab up
        assert!(!tracker.on_key(alt_shift, 42, true, false, false)); // Shift down
        assert!(!tracker.on_key(alt_shift, 42, false, false, false)); // Shift up
        assert!(!tracker.on_key(alt_shift, 56, false, false, false)); // Alt up

        // Extra modifier (Ctrl+Alt+Shift) must NOT trigger Alt+Shift.
        assert!(!tracker.on_key(alt_shift, 56, true, false, false));
        assert!(!tracker.on_key(alt_shift, 42, true, false, false));
        assert!(!tracker.on_key(alt_shift, 29, true, false, false)); // Ctrl down
        assert!(!tracker.on_key(alt_shift, 29, false, false, false));
        assert!(!tracker.on_key(alt_shift, 42, false, false, false));
        assert!(!tracker.on_key(alt_shift, 56, false, false, false));

        // After poisoned chords end cleanly, the next plain Alt+Shift works again.
        assert!(!tracker.on_key(alt_shift, 56, true, false, false));
        assert!(!tracker.on_key(alt_shift, 42, true, false, false));
        assert!(tracker.on_key(alt_shift, 42, false, false, false));
        assert!(!tracker.on_key(alt_shift, 56, false, false, false));
    }

    #[test]
    fn modifier_only_layout_switch_repeated_tap_and_pointer_cancel() {
        let ctrl_shift = favor_config::LayoutSwitchShortcut::parse("Ctrl+Shift");
        let mut tracker = LayoutSwitchTracker::default();

        // Hold Ctrl, tap Shift twice -> switches twice (cycling 3 layouts, Windows-style).
        assert!(!tracker.on_key(ctrl_shift, 29, true, false, false));
        assert!(!tracker.on_key(ctrl_shift, 42, true, false, false));
        assert!(tracker.on_key(ctrl_shift, 42, false, false, false));
        assert!(!tracker.on_key(ctrl_shift, 42, true, false, false));
        assert!(tracker.on_key(ctrl_shift, 42, false, false, false));
        assert!(!tracker.on_key(ctrl_shift, 29, false, false, false));

        // Pointer click during Ctrl+Shift cancels layout switch.
        assert!(!tracker.on_key(ctrl_shift, 29, true, false, false));
        assert!(!tracker.on_key(ctrl_shift, 42, true, false, false));
        tracker.poison();
        assert!(!tracker.on_key(ctrl_shift, 42, false, false, false));
        assert!(!tracker.on_key(ctrl_shift, 29, false, false, false));
    }

    #[test]
    fn key_based_layout_switch_and_conflict_checks() {
        let shortcuts = favor_input::Shortcuts::default();
        let rec = "Ctrl+Shift+Alt+R";

        let ctrl_space = favor_config::LayoutSwitchShortcut::parse("Ctrl+Space").unwrap();
        let ctrl_mod = ModifiersState { ctrl: true, ..Default::default() };
        assert!(matches!(
            lookup_layout_key_shortcut(Some(ctrl_space), ctrl_mod, 57),
            Some(KeyAction::LayoutNext)
        ));
        assert!(lookup_layout_key_shortcut(Some(ctrl_space), ModifiersState::default(), 57).is_none());
        assert!(!layout_shortcut_conflicts_with_system(ctrl_space, &shortcuts, rec));

        // Super+Space does not conflict with non-layout system shortcuts.
        let super_space = favor_config::LayoutSwitchShortcut::parse("Super+Space").unwrap();
        assert!(!layout_shortcut_conflicts_with_system(super_space, &shortcuts, rec));

        // Alt+Shift (modifier-only) does not conflict with Alt+Shift+Tab.
        let alt_shift = favor_config::LayoutSwitchShortcut::parse("Alt+Shift").unwrap();
        assert!(!layout_shortcut_conflicts_with_system(alt_shift, &shortcuts, rec));

        // Super+L conflicts with the Lock screen shortcut; Ctrl+Shift+Alt+R conflicts with recording.
        let super_l = favor_config::LayoutSwitchShortcut::parse("Super+L").unwrap();
        assert!(layout_shortcut_conflicts_with_system(super_l, &shortcuts, rec));
        let rec_sc = favor_config::LayoutSwitchShortcut::parse("Ctrl+Shift+Alt+R").unwrap();
        assert!(layout_shortcut_conflicts_with_system(rec_sc, &shortcuts, rec));
    }
}
