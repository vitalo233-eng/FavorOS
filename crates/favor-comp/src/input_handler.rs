use std::{convert::TryInto, process::{Command, Stdio}, sync::atomic::Ordering};

use smithay::{
    backend::{
        input::{
            self, AbsolutePositionEvent, Axis, AxisSource, Device, DeviceCapability, Event,
            GestureBeginEvent, GestureEndEvent, GesturePinchUpdateEvent as _,
            GestureSwipeUpdateEvent as _, InputBackend, InputEvent, KeyState, KeyboardKeyEvent,
            PointerAxisEvent, PointerButtonEvent, PointerMotionEvent, ProximityState,
            TabletToolButtonEvent, TabletToolEvent, TabletToolProximityEvent, TabletToolTipEvent,
            TabletToolTipState, TouchEvent, TouchSlot,
        },
        session::Session,
    },
    desktop::{layer_map_for_output, space::SpaceElement, WindowSurfaceType},
    input::{
        keyboard::{keysyms as xkb, FilterResult, KeyboardHandle, Keycode, Keysym, ModifiersState},
        pointer::{
            AxisFrame, ButtonEvent, CursorIcon, GestureHoldBeginEvent, GestureHoldEndEvent,
            GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent,
            GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, MotionEvent,
            RelativeMotionEvent,
        },
        touch::{DownEvent, UpEvent},
    },
    output::Output,
    reexports::wayland_server::{protocol::wl_pointer, DisplayHandle},
    utils::{Logical, Point, Serial, SERIAL_COUNTER as SCOUNTER},
    wayland::{
        compositor::with_states,
        input_method::InputMethodSeat,
        keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitorSeat,
        pointer_constraints::{with_pointer_constraint, PointerConstraint},
        seat::WaylandFocus,
        shell::wlr_layer::{KeyboardInteractivity, Layer as WlrLayer, LayerSurfaceCachedState},
        tablet_manager::{TabletDescriptor, TabletSeatTrait, TabletToolHandle},
    },
};
use tracing::{debug, error, info, warn};

use crate::{
    display::{OutputAction, OutputCommand},
    focus::{KeyboardFocusTarget, PointerFocusTarget},
    gestures::{SwipeEndOutcome, SwipeUpdateOutcome},
    state::Backend,
    udev::UdevData,
    wm::{cursor_for_resize_edge, SnapZone, WindowSnapState},
    FavorState,
};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
/// The pen's lower and upper side buttons.
pub(crate) const BTN_STYLUS: u32 = 0x14b;
pub(crate) const BTN_STYLUS2: u32 = 0x14c;
pub(crate) const BTN_STYLUS3: u32 = 0x149;

/// How much further from a window's edge than the pointer a finger may land and still take it.
const FINGER_EDGE_SLACK: i32 = 8;

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Remembers a press for [`FavorState::last_press`].
    pub(crate) fn note_press(&mut self, serial: smithay::utils::Serial, button: u32, pen: bool) {
        let location = self.pointer.current_location();
        let start = smithay::input::pointer::GrabStartData { focus: self.surface_under(location), button, location };
        self.last_press = Some(crate::state::LastPress { serial, start, pen });
    }

    fn process_common_key_action(&mut self, action: KeyAction) {
        if self.is_installer_mode() {
            match action {
                // No Quit: ending the session mid-installation leaves a half-written disk.
                KeyAction::None
                | KeyAction::LayoutNext
                | KeyAction::ScreenshotUi
                | KeyAction::ScreenshotFull
                | KeyAction::ScreenshotWindow
                | KeyAction::ToggleRecord
                | KeyAction::EndHelp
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
        // As Android with a pinned program: sound, light, pictures of the screen, the lock and the
        // power button are left.
        if self.pinned.is_on() {
            match action {
                KeyAction::None
                | KeyAction::VtSwitch(_)
                | KeyAction::LayoutNext
                | KeyAction::RotateOutput
                | KeyAction::Magnifier(_)
                | KeyAction::ScreenshotUi
                | KeyAction::ScreenshotFull
                | KeyAction::ScreenshotWindow
                | KeyAction::ToggleRecord
                | KeyAction::EndHelp
                | KeyAction::VolumeUp
                | KeyAction::VolumeDown
                | KeyAction::VolumeMute
                | KeyAction::BrightnessUp
                | KeyAction::BrightnessDown
                | KeyAction::KbdBacklight(_)
                | KeyAction::Lock
                | KeyAction::PowerMenu => {}
                _ if self.pin_refuses() => return,
                _ => {}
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

            KeyAction::ToggleOverview => {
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

            KeyAction::WmPip => self.wm_toggle_pip(),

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

            KeyAction::WmSnapZone(zone) => {
                if let Some(id) = self.wm.active_window_id {
                    let cur = self.wm.window_by_id(id).map(|w| w.snap_state);
                    if cur == Some(WindowSnapState::Snapped(zone)) {
                        let _ = self.wm_restore_window(id);
                    } else {
                        let _ = self.wm_snap_window(id, zone);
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

            KeyAction::WmMoveMonitor => {
                if let Some(id) = self.wm.active_window_id {
                    self.wm_move_to_next_output(id);
                    self.pointer_follows_to_fullscreen();
                }
            }

            KeyAction::WmMenu => {
                if self.builtin_shell.is_context_menu_open() {
                    self.close_context_menu();
                } else if let Some(id) = self.wm.active_window_id {
                    self.open_window_menu(id, None);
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
                self.layout_shortcut_step();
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

            KeyAction::EndHelp => {
                self.end_link_input();
                self.stop_remote_help();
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

            KeyAction::ControlCenter => {
                self.toggle_control_center();
            }

            other => {
                warn!(?other, "Unhandled backend-specific key action");
            }
        }
    }

    fn keyboard_key_to_action<B: InputBackend>(&mut self, evt: B::KeyboardKeyEvent) -> KeyAction {
        let released = evt.state() == KeyState::Released;
        let (key, time) = (evt.key_code(), Event::time_msec(&evt));
        let evdev = key.raw().saturating_sub(8) as u16;
        if self.pen_button_key(u32::from(evdev), evt.state(), time) {
            return KeyAction::None;
        }
        let walked = self.layout_walk.as_ref().map(|(_, step)| *step);
        if released {
            // Alt pressed while Shift was down is a lone Alt for a Windows program too.
            if self.alt_spent.is_none() && layout_switch_ends_on_lone_alt(evdev) {
                self.alt_spent = Some(false);
            }
            self.alt_comes_up(key, time);
        }
        let action = self.keyboard_key_to_action_sticky::<B>(evt);
        if !released {
            self.alt_is_spent(key, time);
            // Typing with Shift still down: the layout reached is in use, the next switch goes back.
            if walked.is_some()
                && walked == self.layout_walk.as_ref().map(|(_, step)| *step)
                && !matches!(action, KeyAction::LayoutNext)
                && modifier_kind_for_evdev(evdev, false, false).is_none()
            {
                self.layout_osd_keys_released();
                self.layout_shortcut_released();
            }
        }
        // The layout indicator leaves when the last key of the shortcut comes up.
        if released && self.seat.get_keyboard().is_some_and(|k| k.pressed_keys().is_empty()) {
            self.layout_osd_keys_released();
            self.layout_shortcut_released();
        }
        action
    }

    /// Alt pressed and let go with nothing in between opens the menu of a Windows program, of
    /// Firefox and of Qt. Windows itself knows of the key a shortcut took meanwhile (Alt+Tab, also
    /// one that ends where it began); a program here sees only Alt go down and up. So it is shown a
    /// key in between: Ctrl, which does nothing alone and which Wine knows in every layout.
    fn alt_is_spent(&mut self, key: Keycode, time: u32) {
        let Some(keyboard) = self.seat.get_keyboard() else { return };
        if self.is_alt(key) || keyboard.is_forwarded(key) || !keyboard.modifier_state().alt {
            return;
        }
        // Tab after Tab: told once.
        if self.alt_spent != Some(true) {
            self.alt_spent = Some(self.show_key_between(&keyboard, time));
        }
    }

    /// The keyboard was the switcher's meanwhile, and the window that gets it back, or another one,
    /// gets Alt as a held key and lets go of it now.
    fn alt_comes_up(&mut self, key: Keycode, time: u32) {
        if self.is_alt(key) && self.alt_spent.take() == Some(false) {
            if let Some(keyboard) = self.seat.get_keyboard() {
                self.show_key_between(&keyboard, time);
            }
        }
    }

    fn is_alt(&self, key: Keycode) -> bool {
        let c = &self.wm.input_config;
        let caps_is_ctrl = c.caps == "ctrl" && c.switch != "caps";
        modifier_kind_for_evdev(key.raw().saturating_sub(8) as u16, caps_is_ctrl, c.swap_alt_win) == Some(ModifierKind::Alt)
    }

    /// Whether a program has the keyboard and Alt, and so was shown the key.
    fn show_key_between(&mut self, keyboard: &KeyboardHandle<Self>, time: u32) -> bool {
        const LEFT_CTRL: u32 = 29 + 8;
        const RIGHT_CTRL: u32 = 97 + 8;
        let alt_reached = [56u32, 100, 125, 126].into_iter().map(|c| Keycode::new(c + 8)).any(|c| self.is_alt(c) && keyboard.is_forwarded(c));
        if !alt_reached || keyboard.current_focus().is_none_or(|f| matches!(f, KeyboardFocusTarget::ShellLayer(_))) {
            return false;
        }
        // With Ctrl down Alt is not alone anyway, and letting go of it is the person's.
        if keyboard.is_forwarded(LEFT_CTRL.into()) || keyboard.is_forwarded(RIGHT_CTRL.into()) {
            return true;
        }
        for state in [KeyState::Pressed, KeyState::Released] {
            keyboard.input_forward(self, LEFT_CTRL.into(), state, SCOUNTER.next_serial(), time, false);
        }
        true
    }

    fn keyboard_key_to_action_sticky<B: InputBackend>(&mut self, evt: B::KeyboardKeyEvent) -> KeyAction {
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

    /// Types `mods + code` (evdev codes) into the focused client (or the built-in lock screen when
    /// locked): the on-screen keyboard and tablet pad actions (ring / strip ticks).
    pub fn inject_chord(&mut self, code: u32, mods: &[u32]) {
        use crate::sticky::Inject;
        let time = self.clock.now().as_millis();
        let mut ops: Vec<Inject> = mods.iter().map(|m| Inject::Press(m + 8)).collect();
        ops.push(Inject::Press(code + 8));
        ops.push(Inject::Release(code + 8));
        ops.extend(mods.iter().rev().map(|m| Inject::Release(m + 8)));
        if self.builtin_shell.is_locked() {
            let Some(keyboard) = self.seat.get_keyboard() else { return };
            let target = if self.builtin_shell.is_power_menu_open() {
                crate::builtin_shell::ShellLayerId::PowerMenu
            } else {
                crate::builtin_shell::ShellLayerId::LockScreen
            };
            for op in ops {
                let (kc, st) = match op {
                    Inject::Press(c) => (c, KeyState::Pressed),
                    Inject::Release(c) => (c, KeyState::Released),
                };
                let serial = SCOUNTER.next_serial();
                let translated = keyboard.input(self, kc.into(), st, serial, time, |_, _, handle| {
                    let sym = handle.modified_sym();
                    let raw_utf8 = ::xkbcommon::xkb::keysym_to_utf8(sym);
                    let utf8 = (!raw_utf8.is_empty()).then_some(raw_utf8);
                    FilterResult::Intercept((sym.raw(), utf8))
                });
                if let Some((keysym, utf8)) = translated {
                    self.shell_key(
                        target,
                        keysym,
                        utf8.as_deref(),
                        st == KeyState::Pressed,
                        false,
                        false,
                        false,
                    );
                }
            }
            return;
        }
        self.inject_sticky(ops, time);
    }

    /// Presses and holds `mods + code` (evdev codes): used by held stylus / TabletPad ExpressKeys
    /// (e.g. holding `Space` to pan or `Alt` for eyedropper).
    pub fn inject_chord_press(&mut self, code: u32, mods: &[u32]) {
        use crate::sticky::Inject;
        let time = self.clock.now().as_millis();
        let mut ops: Vec<Inject> = mods.iter().map(|m| Inject::Press(m + 8)).collect();
        ops.push(Inject::Press(code + 8));
        self.inject_sticky(ops, time);
    }

    /// Releases a previously held `mods + code` chord in reverse order.
    pub fn inject_chord_release(&mut self, code: u32, mods: &[u32]) {
        use crate::sticky::Inject;
        let time = self.clock.now().as_millis();
        let mut ops: Vec<Inject> = vec![Inject::Release(code + 8)];
        ops.extend(mods.iter().rev().map(|m| Inject::Release(m + 8)));
        self.inject_sticky(ops, time);
    }

    /// X11 programs see every key, like global hotkeys on Windows: Discord push-to-talk, OBS
    /// and game overlays work while another window has the focus or they are minimised. The key
    /// goes to Xwayland's keyboard without focus (Xwayland feeds it to the X server: passive
    /// grabs, XRecord and the key map see it; no window gets it as typing). Only while a Wayland
    /// window or nothing has the focus: an X11 window in focus already gets the key itself.
    ///
    /// A mirrored press is always followed by its release, wherever the focus went meanwhile:
    /// a Super tap on the desktop opens the launcher, which takes the focus before the release,
    /// and the X server kept Super held, so every click in a Wine program became Win+click (the
    /// Xbox app and Wine menus did nothing). A release while an X11 window has the focus goes
    /// too: a shortcut may take the release of a press that window got. X ignores a second release.
    fn mirror_key_to_xwayland(
        &mut self,
        keyboard: &smithay::input::keyboard::KeyboardHandle<FavorState<BackendData>>,
        keycode: smithay::input::keyboard::Keycode,
        state: KeyState,
        serial: smithay::utils::Serial,
        time: u32,
    ) {
        use smithay::reexports::wayland_server::protocol::wl_keyboard::KeyState as WlKeyState;
        let Some(client) = self.xwayland_client.clone() else { return };
        let raw = keycode.raw().saturating_sub(8);
        let mirrored = state == KeyState::Released && self.xwayland_mirrored_keys.remove(&raw);
        let send = mirrored || {
            // Never while either lock screen is up (the password would reach every X11 program),
            // nor while the shell itself, a layer surface or a popup has the keyboard: those are
            // where passwords and private text are typed (Wi-Fi, sign-in, search).
            !self.is_session_locked()
                && match keyboard.current_focus() {
                    None => true,
                    Some(crate::focus::KeyboardFocusTarget::Window(w)) => {
                        w.x11_surface().is_none() || state == KeyState::Released
                    }
                    // The desktop itself takes no text (but a file name being renamed): a click
                    // on it must not silence push-to-talk.
                    Some(crate::focus::KeyboardFocusTarget::ShellLayer(
                        crate::builtin_shell::ShellLayerId::Desktop,
                    )) => !self.builtin_shell.desktop().is_some_and(|d| d.is_renaming()),
                    Some(_) => false,
                }
        };
        if !send {
            return;
        }
        let st = match state {
            KeyState::Pressed => {
                self.xwayland_mirrored_keys.insert(raw);
                WlKeyState::Pressed
            }
            KeyState::Released => WlKeyState::Released,
        };
        for kbd in keyboard.client_keyboards(&client) {
            kbd.key(serial.into(), time, raw, st);
        }
    }

    /// Lock screens and panels of programs get every key; of the shortcuts only the modifiers that
    /// switch the layout work there, so a password can be typed in any layout.
    fn layout_chord_only(&mut self, keyboard: &KeyboardHandle<Self>, keycode: Keycode, state: KeyState) -> KeyAction {
        let changed = self.sync_active_layout_and_broadcast();
        let target = resolve_layout_switch_shortcut(&self.wm.settings, &self.wm.input_config, &self.wm.shortcuts);
        let c = &self.wm.input_config;
        let fired = update_layout_switch_tracker(
            keyboard,
            target.filter(|_| !changed),
            keycode.raw().saturating_sub(8) as u16,
            state == KeyState::Pressed,
            c.caps == "ctrl" && c.switch != "caps",
            c.swap_alt_win,
        );
        if fired { KeyAction::LayoutNext } else { KeyAction::None }
    }

    fn keyboard_key_to_action_inner<B: InputBackend>(&mut self, evt: B::KeyboardKeyEvent) -> KeyAction {
        let keycode = evt.key_code();
        let state = evt.state();
        debug!(?keycode, ?state, "key");
        if state == KeyState::Pressed {
            self.osk_real_key(keycode.raw().saturating_sub(8));
        }
        let serial = SCOUNTER.next_serial();
        let time = Event::time_msec(&evt);
        let mut suppressed_keys = self.suppressed_keys.clone();
        let Some(keyboard) = self.seat.get_keyboard() else {
            return KeyAction::None;
        };
        self.mirror_key_to_xwayland(&keyboard, keycode, state, serial, time);
        if state == KeyState::Released {
            self.hotkey_up(keycode.raw().saturating_sub(8) as u16, time);
        }

        // While the session is locked via ext-session-lock-v1, route all keyboard events exclusively
        // to the external lock surface and block all compositor shortcuts.
        if self.session_lock.is_locked() {
            self.focus_lock_surface();
            keyboard.input::<(), _>(self, keycode, state, serial, time, |_, _, _| {
                FilterResult::Forward
            });
            return self.layout_chord_only(&keyboard, keycode, state);
        }

        let evdev_raw = keycode.raw().saturating_sub(8) as u16;
        // Without a keyboard at hand the power button is what puts the screen to rest.
        if self.tablet_mode.is_on() && matches!(lookup_fixed_hardware_key(evdev_raw), Some(KeyAction::PowerMenu)) {
            keyboard.input(self, keycode, state, serial, time, |_, _, _| FilterResult::Intercept(()));
            self.power_button(state == KeyState::Pressed);
            return KeyAction::None;
        }
        if self.tablet_mode.is_on() {
            if let Some(key @ (KeyAction::VolumeUp | KeyAction::VolumeDown)) = lookup_fixed_hardware_key(evdev_raw) {
                keyboard.input(self, keycode, state, serial, time, |_, _, _| FilterResult::Intercept(()));
                self.volume_button(matches!(key, KeyAction::VolumeUp), state == KeyState::Pressed);
                return KeyAction::None;
            }
        }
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

        // A call that rings is silenced by any of the buttons on the side; over a call that takes
        // the screen the other keys mean nothing.
        let volume = matches!(evdev_raw, 113..=115);
        if self.calls.rings() && volume || self.builtin_shell.is_call_full() && !self.builtin_shell.is_power_menu_open() && !volume && lookup_fixed_hardware_key(evdev_raw).is_none() {
            keyboard.input(self, keycode, state, serial, time, |_, _, _| FilterResult::Intercept(()));
            if state == KeyState::Pressed {
                self.call_key(evdev_raw);
            }
            return KeyAction::None;
        }

        // The volume keys work on the lock screen too: a call is mostly answered from there.
        if volume && self.builtin_shell.is_locked() && !self.builtin_shell.is_power_menu_open() {
            keyboard.input(self, keycode, state, serial, time, |_, _, _| FilterResult::Intercept(()));
            let action = lookup_fixed_hardware_key(evdev_raw).filter(|_| state == KeyState::Pressed);
            return action.unwrap_or(KeyAction::None);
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
                    self.layout_shortcut_step();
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
                &keyboard,
                if xkb_changed { None } else { active_layout_switch },
                evdev_raw,
                state == KeyState::Pressed,
                caps_is_ctrl,
                swap_alt_win,
            );
            if xkb_changed {
                poison_layout_switch_tracker();
            } else if lock_layout_triggered || mod_triggered {
                // The lock screen still learns that the modifier came up (no stuck Shift there).
                self.layout_shortcut_step();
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
            update_layout_switch_tracker(&keyboard, None, evdev_raw, state == KeyState::Pressed, caps_is_ctrl, swap_alt_win);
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
            update_layout_switch_tracker(&keyboard, None, evdev_raw, state == KeyState::Pressed, caps_is_ctrl, swap_alt_win);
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

        // A window in front lets the person choose a combination: it is told, nobody else hears.
        if self.hotkey_record_key(evdev_raw, state == KeyState::Pressed) {
            self.super_tap_pending = None;
            poison_layout_switch_tracker();
            keyboard.input(self, keycode, state, serial, time, |_, _, _| FilterResult::Intercept(()));
            if state == KeyState::Pressed {
                suppressed_keys.push(keycode);
            } else {
                suppressed_keys.retain(|k| *k != keycode);
            }
            self.suppressed_keys = suppressed_keys;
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
            update_layout_switch_tracker(&keyboard, None, evdev_raw, state == KeyState::Pressed, caps_is_ctrl, swap_alt_win);
            poison_layout_switch_tracker();
            // The Escape or Enter that ends it comes up when a program has the keyboard again.
            suppressed_keys.retain(|k| *k != keycode);
            if state == KeyState::Pressed {
                suppressed_keys.push(keycode);
            }
            self.suppressed_keys = suppressed_keys;
            keyboard.input(self, keycode, state, serial, time, |_, _, _| {
                FilterResult::Intercept(())
            });
            let mods = keyboard.modifier_state();
            // The Shift keys themselves too: an XKB option may make another key of one of them.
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

        // The pen calibration takes Escape and Enter; nothing else is typed under it.
        if self.is_calibrating_pen() && state == KeyState::Pressed && !matches!(evdev_raw, 113..=115 | 224 | 225) {
            match evdev_raw {
                1 => self.end_pen_calibration(false),
                28 | 96 => self.calibration_confirm(),
                _ => {}
            }
            self.super_tap_pending = None;
            suppressed_keys.push(keycode);
            self.suppressed_keys = suppressed_keys;
            return KeyAction::None;
        }

        // Dismiss an open shell context menu, tablet radial menu, dock preview, or control/calendar popover on Escape.
        if (self.builtin_shell.is_context_menu_open()
            || self.builtin_shell.is_radial_menu_open()
            || self.builtin_shell.is_dock_preview_open()
            || self.builtin_shell.is_control_center_open()
            || self.builtin_shell.is_calendar_open()
            || self.builtin_shell.is_record_panel_open())
            && state == KeyState::Pressed
            && evdev_raw == 1
            && !self.builtin_shell.is_answering_in_list()
        {
            self.super_tap_pending = None;
            self.close_context_menu();
            self.close_tablet_radial_menu();
            self.close_dock_preview(true);
            self.close_control_center();
            self.close_calendar_popover();
            self.leave_record_panel();
            suppressed_keys.push(keycode);
            self.suppressed_keys = suppressed_keys;
            return KeyAction::None;
        }

        if self.builtin_shell.is_context_menu_open() && state == KeyState::Pressed {
            use favor_shell::context_menu::MenuKey;
            let key = match evdev_raw {
                103 => Some(MenuKey::Up),
                108 => Some(MenuKey::Down),
                105 => Some(MenuKey::Left),
                106 => Some(MenuKey::Right),
                102 => Some(MenuKey::Home),
                107 => Some(MenuKey::End),
                28 | 57 | 96 => Some(MenuKey::Enter),
                _ => None,
            };
            if let Some(key) = key {
                self.super_tap_pending = None;
                self.context_menu_key(key);
                suppressed_keys.push(keycode);
                self.suppressed_keys = suppressed_keys;
                return KeyAction::None;
            }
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

        if self.wm.keyboard_drag.is_some() {
            let slow = keyboard.modifier_state().ctrl;
            if self.keyboard_drag_key(evdev_raw.into(), state, slow) {
                self.super_tap_pending = None;
                suppressed_keys.push(keycode);
                self.suppressed_keys = suppressed_keys;
                return KeyAction::None;
            }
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
                    return self.layout_chord_only(&keyboard, keycode, state);
                }
            }
        }

        let target = keyboard
            .current_focus()
            .and_then(|focus| focus.wl_surface().map(|s| s.into_owned()))
            .or_else(|| {
                self.wm_window_under(self.pointer.current_location())
                    .and_then(|(_, window)| window.wl_surface().map(|s| s.into_owned()))
            });
        if self.key_capture.is_some_and(|(_, at)| at.elapsed() > std::time::Duration::from_secs(60)) {
            self.key_capture = None;
        }
        // A program recording a key combination gets every key while it has the keyboard.
        let capturing = self.key_capture.is_some_and(|(pid, _)| {
            target
                .as_ref()
                .and_then(|s| smithay::reexports::wayland_server::Resource::client(s))
                .and_then(|c| c.get_credentials(&self.display_handle).ok())
                .is_some_and(|c| c.pid as u32 == pid)
        });
        let inhibited = capturing
            || self.x11_has_keyboard(&keyboard)
            || target
                .and_then(|surface| self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface))
                .map(|inhibitor| inhibitor.is_active())
                .unwrap_or(false);

        let shortcuts = self.wm.shortcuts.clone();
        let record_shortcut = self.wm.settings.screenshot.record_shortcut.clone();
        // Favor Game Bar's shortcut (Settings → Games, `Super+G` by default).
        let gamebar_combo = self
            .wm
            .settings
            .gaming
            .gamebar_enabled
            .then(|| {
                let h = self.wm.settings.gaming.hotkey.trim();
                favor_input::Combo::parse(if h.is_empty() { "Super+G" } else { h })
            })
            .flatten();
        let overview_open = self.builtin_shell.is_overview_open();
        let helping = self.is_remote_help_active() || self.remote.link.is_some();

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
            .input(self, keycode, state, serial, time, |shell, modifiers, handle| {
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
                    // Ctrl+Alt+Esc ends remote help whatever is on the screen.
                    if helping && evdev_code == 1 && eff_mods.ctrl && eff_mods.alt {
                        suppressed_keys.push(keycode);
                        return FilterResult::Intercept(KeyAction::EndHelp);
                    }
                    // Always intercept XF86 multimedia keys even when shortcuts are inhibited.
                    if let Some(mm) = lookup_multimedia_keysym(keysym) {
                        suppressed_keys.push(keycode);
                        return FilterResult::Intercept(mm);
                    }

                    if !inhibited
                        && evdev_code != 0
                        && gamebar_combo.is_some_and(|c| {
                            c == favor_input::Combo {
                                ctrl: eff_mods.ctrl,
                                alt: eff_mods.alt,
                                shift: eff_mods.shift,
                                sup: eff_mods.logo,
                                key: evdev_code,
                            }
                        })
                    {
                        suppressed_keys.push(keycode);
                        return FilterResult::Intercept(KeyAction::Run("favor-gamebar --toggle".into()));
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

                    // A program's own shortcut, whatever window is in front. A game or a remote
                    // desktop that takes every key keeps it as well.
                    if !capturing
                        && shell.hotkey_down(eff_mods.ctrl, eff_mods.alt, eff_mods.shift, eff_mods.logo, evdev_code, time)
                        && !inhibited
                    {
                        suppressed_keys.push(keycode);
                        return FilterResult::Intercept(KeyAction::None);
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

        if state == KeyState::Pressed && matches!(action, KeyAction::None) && !overview_open {
            if let Some(id) = self.wm.active_window_id {
                self.wm_check_alive(id, false);
            }
        }

        // With the app menu or the overview open every key goes to it, modifiers too. A bare
        // modifier is still no shortcut of its own: Alt+Shift and the like keep switching the
        // layout there.
        let modifier_key = matches!(u32::from(evdev_raw), 29 | 97 | 42 | 54 | 56 | 100 | 125 | 126);
        let plain_key = matches!(action, KeyAction::None)
            || (modifier_key && matches!(action, KeyAction::OverviewKey { .. }));
        // The system's own chord also works in programs that take every shortcut (games, a remote
        // desktop): it takes no key away from them. A chosen one is theirs.
        let chord_allowed = !inhibited || (!capturing && legacy_layout_chord(&self.wm.input_config).is_some());
        let modifier_layout_triggered = if !chord_allowed {
            reset_layout_switch_tracker();
            false
        } else {
            let fired = update_layout_switch_tracker(
                &keyboard,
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
            if layout_changed_by_xkb || !plain_key {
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
        if modifier_layout_triggered && plain_key {
            // The menu still learns that the modifier went down or up (no stuck Shift there).
            if let KeyAction::OverviewKey { keysym, utf8, pressed, ctrl, alt, logo } = &action {
                self.shell_key(
                    crate::builtin_shell::ShellLayerId::Overview,
                    *keysym,
                    utf8.as_deref(),
                    *pressed,
                    *ctrl,
                    *alt,
                    *logo,
                );
            }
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

    /// The wheel and the side buttons may be shortcuts of programs. The window under the pointer
    /// gets them too.
    fn hotkey_button(&mut self, button: u32, state: wl_pointer::ButtonState, time: u32) {
        let Some(code) = u16::try_from(button).ok().filter(|b| (0x112..=0x116).contains(b)) else { return };
        if state != wl_pointer::ButtonState::Pressed {
            self.hotkey_up(code, time);
        } else if !self.is_session_locked() && !self.hotkey_record_key(code, true) {
            let m = self.seat.get_keyboard().map(|k| k.modifier_state()).unwrap_or_default();
            self.hotkey_down(m.ctrl, m.alt, m.shift, m.logo, code, time);
        }
    }

    /// Mouse buttons other than left/right (wheel click, side buttons) reach X11 programs like
    /// keys do (see [`Self::mirror_key_to_xwayland`]): push-to-talk on a mouse button. Xwayland
    /// without pointer focus delivers them to the root window, so no X11 window is clicked.
    fn mirror_button_to_xwayland(&mut self, button: u32, state: wl_pointer::ButtonState, time: u32) {
        const BTN_LEFT: u32 = 0x110;
        const BTN_RIGHT: u32 = 0x111;
        if button == BTN_LEFT || button == BTN_RIGHT {
            return;
        }
        let Some(client) = self.xwayland_client.clone() else { return };
        // As for keys: a mirrored press is always released in X.
        let pressed = state == wl_pointer::ButtonState::Pressed;
        let mirrored = !pressed && self.xwayland_mirrored_buttons.remove(&button);
        if !mirrored {
            if !pressed || self.is_session_locked() {
                return;
            }
            if let Some(crate::focus::PointerFocusTarget::X11Surface(_)) = self.pointer.current_focus() {
                return;
            }
            self.xwayland_mirrored_buttons.insert(button);
        }
        let serial = SCOUNTER.next_serial();
        for ptr in self.pointer.client_pointers(&client) {
            ptr.button(serial.into(), time, button, state);
        }
    }

    fn on_pointer_button<B: InputBackend>(&mut self, evt: B::PointerButtonEvent) {
        let (button, state, time) = (evt.button_code(), wl_pointer::ButtonState::from(evt.state()), evt.time_msec());
        if state == wl_pointer::ButtonState::Pressed {
            self.mouse_held.insert(button);
        } else {
            self.mouse_held.remove(&button);
        }
        if self.wheel_drag_button(button, state == wl_pointer::ButtonState::Pressed, time) {
            self.mirror_button_to_xwayland(button, state, time);
            self.hotkey_button(button, state, time);
            return;
        }
        self.pointer_button_input(button, state, time);
    }

    /// A button of the mouse, or of a pen standing in for one: the same path for both, so the
    /// pen clicks panels, title bars and programs that know nothing of tablets.
    pub(crate) fn pointer_button_input(&mut self, button: u32, state: wl_pointer::ButtonState, time_msec: u32) {
        self.pointer_button_goes(button, state, time_msec);
        // The shell may take a release for itself (the end of a drag). A button that counted as held
        // after that would keep the pointer grabbed for good from the next press of another one.
        if state == wl_pointer::ButtonState::Released && self.pointer.forget_button(button) {
            self.let_go_of_pointer(time_msec);
        }
    }

    /// Ends a grab that waits for the release of a button when none is held.
    fn let_go_of_pointer(&mut self, time: u32) {
        let pointer = self.pointer.clone();
        if pointer.is_grabbed() && pointer.current_pressed().is_empty() {
            pointer.unset_grab(self, SCOUNTER.next_serial(), time);
        }
    }

    /// The first finger comes down: what still counts as held, though no mouse and no pen holds
    /// it, was left by an earlier one.
    pub(crate) fn forget_lost_buttons(&mut self, time: u32) {
        if !self.mouse_held.is_empty() || !self.pen_buttons.is_empty() || !self.tablet_rt.held_mouse_buttons.is_empty() {
            return;
        }
        let lost = self.pointer.current_pressed();
        if lost.is_empty() {
            return;
        }
        tracing::warn!(?lost, "buttons nobody holds are let go");
        for button in lost {
            self.pointer.forget_button(button);
        }
        self.let_go_of_pointer(time);
    }

    fn pointer_button_goes(&mut self, button: u32, state: wl_pointer::ButtonState, time_msec: u32) {
        // Release intro on screen: clicks reach no window under it.
        if crate::release_intro::is_active() {
            return;
        }
        let pointer_loc = self.pointer.current_location();
        let pressed = state == wl_pointer::ButtonState::Pressed;
        if button == BTN_LEFT
            && if pressed { !self.pointer.is_grabbed() && self.bubble_down(crate::tablet_nav::Source::Mouse, pointer_loc, time_msec) } else { self.bubble_up(crate::tablet_nav::Source::Mouse, time_msec) }
        {
            return;
        }
        if button == BTN_RIGHT && pressed && !self.pointer.is_grabbed() && self.bubble_asked(pointer_loc) {
            return;
        }
        if button == BTN_LEFT && state == wl_pointer::ButtonState::Pressed {
            self.clip_card_pressed(pointer_loc);
            self.banner_guts_pressed(pointer_loc);
            self.osk_tap_down(pointer_loc, true);
        } else if button == BTN_LEFT {
            self.osk_tap_moved(pointer_loc);
            self.osk_tap_up();
        }
        if button == BTN_LEFT
            && self.nav_mouse_button(wl_pointer::ButtonState::Pressed == state, pointer_loc, time_msec)
        {
            return;
        }
        if wl_pointer::ButtonState::Pressed == state {
            if self.is_calibrating_pen() {
                self.calibration_click(pointer_loc);
                return;
            }
            if self.builtin_shell.is_radial_menu_open() {
                self.confirm_tablet_radial_menu(true);
                return;
            }
            self.super_tap_pending = None;
            poison_layout_switch_tracker();
            // A context menu opened under a still pointer has not had its pointer focus or
            // position yet: settle both first, so the first click picks the item.
            if self.builtin_shell.is_context_menu_open() {
                self.refresh_pointer_focus();
            }
        }

        self.mirror_button_to_xwayland(button, state, time_msec);
        self.hotkey_button(button, state, time_msec);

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
                    time: time_msec,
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
            || self.builtin_shell.is_call_full()
        {
            if self.builtin_shell.is_screenshot_ui_open()
                && !self.builtin_shell.is_locked()
                && !self.builtin_shell.is_power_menu_open()
            {
                let geo = self.builtin_shell.screenshot_geo();
                if !geo.to_f64().contains(pointer_loc) && !self.builtin_shell.is_screenshot_dragging() {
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
                            time: time_msec,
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
                    time: time_msec,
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
                pointer.unset_grab(self, SCOUNTER.next_serial(), time_msec);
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
            // A window that fills its monitor is carried to another one.
            if super_held && button == BTN_LEFT && self.space.outputs().nth(1).is_some() {
                let full = self
                    .space
                    .output_under(pointer_loc)
                    .next()
                    .filter(|o| self.space.output_geometry(o).is_some())
                    .and_then(|o| Some((self.active_fullscreen_on_output(o)?, self.space.output_geometry(o)?)))
                    .filter(|(w, geo)| self.wm_surface_over(w.id(), pointer_loc, *geo).is_none());
                if let Some((window, _)) = full {
                    self.start_compositor_move_grab(window, button, SCOUNTER.next_serial(), pointer_loc);
                    return;
                }
            }
            if super_held
                && (button == BTN_LEFT || button == BTN_RIGHT)
                && !self.top_layer_or_fullscreen_covers(pointer_loc)
            {
                if let Some((id, window)) = self.wm_window_under(pointer_loc).filter(|(id, _)| !self.wm_is_pip(*id)) {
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
                            time: time_msec,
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
                            time: time_msec,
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
                            time: time_msec,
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
        if wl_pointer::ButtonState::Pressed == state {
            self.note_press(serial, button, false);
        }
        pointer.button(
            self,
            &ButtonEvent {
                button,
                state: button_state,
                serial,
                time: time_msec,
            },
        );
        pointer.frame(self);
        if wl_pointer::ButtonState::Pressed == state {
            if let Some(id) = self.wm.active_window_id {
                if self.wm_window_under(pointer_loc).is_some_and(|(under, _)| under == id) {
                    self.wm_check_alive(id, false);
                }
            }
        }
        self.mark_dirty();
    }

    /// Re-evaluate the surface under the current pointer location and update pointer focus
    /// whenever layout or stacking changed (no-op while a pointer grab is active).
    pub fn refresh_pointer_focus(&mut self) {
        if self.pointer.is_grabbed() {
            return;
        }
        let pos = self.pointer.current_location();
        // Fingers are used: nothing lies under the arrow, it is not there.
        let under = self.surface_under(pos).filter(|_| !self.finger.is_away());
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
            let under = self.surface_under(pos).filter(|_| !self.finger.is_away() && !self.window_is_dragged());
            self.give_pointer_to_holder(under, pos);
        }
        self.update_hover_resize_cursor(pos);
    }

    /// Starts the hold of the pointer that the program under it has asked for.
    fn give_pointer_to_holder(&mut self, under: Option<(PointerFocusTarget, Point<f64, Logical>)>, at: Point<f64, Logical>) {
        if self.is_session_locked()
            || self.builtin_shell.is_power_menu_open()
            || self.builtin_shell.is_screenshot_ui_open()
            || self.builtin_shell.is_call_full()
            || self.builtin_shell.is_overview_open()
            || self.builtin_shell.is_switcher_open()
        {
            return;
        }
        let Some((surface, origin)) = under.and_then(|(target, loc)| Some((target.wl_surface()?.into_owned(), loc))) else {
            return;
        };
        if !self.may_hold_pointer(&surface) {
            return;
        }
        let pointer = self.pointer.clone();
        with_pointer_constraint(&surface, &pointer, |constraint| match constraint {
            Some(constraint) if !constraint.is_active() => {
                let point = (at - origin).to_i32_round();
                if constraint.region().is_none_or(|region| region.contains(point)) {
                    constraint.activate();
                }
            }
            _ => {}
        });
    }

    /// Only the window in use, its dialogs and what is not a window at all may hold the pointer: a
    /// game the user has left with the keyboard does not keep the mouse.
    pub fn may_hold_pointer(&self, surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) -> bool {
        let mut root = surface.clone();
        while let Some(parent) = smithay::wayland::compositor::get_parent(&root) {
            root = parent;
        }
        let Some(window) = self.wm.window_for_surface(&root) else { return true };
        window.window.0.x11_surface().is_some_and(|x| x.is_override_redirect())
            || self.wm.active_window_id.is_some_and(|active| self.wm.root_owner_of(active) == self.wm.root_owner_of(window.id))
    }

    /// The window in use has changed: the one left lets the pointer go. A window is also chosen by a
    /// click, inside the dispatch of the pointer: touching the pointer there would wait for itself
    /// forever, so it happens right after.
    pub(crate) fn take_pointer_from_holder(&self) {
        self.handle.insert_idle(|state| state.pointer_leaves_holder());
    }

    fn pointer_leaves_holder(&mut self) {
        let pointer = self.pointer.clone();
        let Some(surface) = pointer.current_focus().and_then(|f| f.wl_surface().map(|s| s.into_owned())) else { return };
        if self.may_hold_pointer(&surface) {
            return;
        }
        with_pointer_constraint(&surface, &pointer, |constraint| {
            if let Some(constraint) = constraint.filter(|c| c.is_active()) {
                constraint.deactivate();
            }
        });
    }

    /// After the keyboard chose a window: when it fills another monitor than the one with the
    /// pointer, the pointer goes there too. A game that holds the mouse gets it at once, and a click
    /// does not land in what is on the monitor left.
    /// Like above, once the current event is over.
    pub(crate) fn pointer_follows_to_fullscreen(&self) {
        self.handle.insert_idle(|state| state.pointer_goes_to_fullscreen());
    }

    fn pointer_goes_to_fullscreen(&mut self) {
        if self.is_session_locked() || self.finger.is_away() || self.pointer.is_grabbed() {
            return;
        }
        let Some(frame) = self
            .wm
            .active_window_id
            .and_then(|id| self.wm.window_by_id(id))
            .filter(|w| !w.minimized)
            .map(|w| (w.window.clone(), w.fullscreen_on.is_some()))
        else {
            return;
        };
        let monitor = self.output_geometry_for_window(&frame.0);
        if !frame.1 && self.space.element_geometry(&frame.0) != Some(monitor) {
            return;
        }
        if monitor.to_f64().contains(self.pointer.current_location()) {
            return;
        }
        let at = (monitor.loc + monitor.size.downscale(2).to_point()).to_f64();
        let under = self.surface_under(at);
        let pointer = self.pointer.clone();
        let event = MotionEvent { location: at, serial: SCOUNTER.next_serial(), time: self.clock.now().as_millis() };
        pointer.motion(self, under, &event);
        pointer.frame(self);
        self.update_hover_resize_cursor(at);
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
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
        if let Some(full) = self.active_fullscreen_on_output(output) {
            return self.wm_surface_over(full.id(), pos, output_geo).is_none();
        }
        if self.shell_layer_under(output, output_geo, pos).is_some() {
            return true;
        }
        let layers = layer_map_for_output(output);
        crate::osk::layer_under(&layers, WlrLayer::Overlay, pos - output_geo.loc.to_f64())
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

    pub(crate) fn update_hover_resize_cursor(&mut self, pos: Point<f64, Logical>) {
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

    pub(crate) fn update_keyboard_focus(&mut self, location: Point<f64, Logical>, serial: Serial) {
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
                    let bars = matches!(
                        self.surface_under(location),
                        Some((PointerFocusTarget::ShellLayer(crate::builtin_shell::ShellLayerId::TopBar | crate::builtin_shell::ShellLayerId::Dock | crate::builtin_shell::ShellLayerId::Tour | crate::builtin_shell::ShellLayerId::ShotCard | crate::builtin_shell::ShellLayerId::ClipCard | crate::builtin_shell::ShellLayerId::PenCard | crate::builtin_shell::ShellLayerId::RecordPanel | crate::builtin_shell::ShellLayerId::SoundSheet), _))
                    );
                    if let Some(window) = self.active_fullscreen_on_output(output).filter(|_| !bars) {
                        // Overlay layers and X11 popups sit above fullscreen; any other click
                        // on a fullscreen monitor stays on the fullscreen window so clicks on
                        // black bars of a lower-resolution game never focus hidden windows or
                        // the desktop underneath (which makes SDL minimize the game).
                        let layers = layer_map_for_output(output);
                        let hit_overlay = crate::osk::layer_under(&layers, WlrLayer::Overlay, location - output_geo.loc.to_f64())
                            .and_then(|layer| {
                                let layer_geo = layers.layer_geometry(layer)?;
                                layer
                                    .surface_under(
                                        location - output_geo.loc.to_f64() - layer_geo.loc.to_f64(),
                                        WindowSurfaceType::ALL,
                                    )
                                    .map(|_| (layer.clone(), layer.can_receive_keyboard_focus()))
                            });
                        std::mem::drop(layers);
                        let hit_x11_override = self
                            .wm
                            .x11_overrides
                            .iter()
                            .any(|xs| xs.wl_surface().is_some() && xs.geometry().to_f64().contains(location));
                        match fullscreen_output_click_focus(
                            hit_overlay.as_ref().map(|(_, wants_kb)| *wants_kb),
                            hit_x11_override,
                        ) {
                            FullscreenClickFocus::FocusOverlay => {
                                if let Some((layer, _)) = hit_overlay {
                                    self.wm_set_active_id(None);
                                    keyboard.set_focus(self, Some(layer.into()), serial);
                                }
                            }
                            FullscreenClickFocus::KeepCurrent => {}
                            FullscreenClickFocus::FocusFullscreen => {
                                // A window kept above it; a picture takes no keys.
                                let over = self.wm_surface_over(window.id(), location, output_geo).map(|(id, ..)| id);
                                if !over.is_some_and(|id| self.wm_is_pip(id)) {
                                    let _ = self.wm_focus_window(over.unwrap_or(window.id()));
                                }
                            }
                        }
                        return;
                    }

                    if self.shell_layer_under(output, output_geo, location).is_some() {
                        // Clicking the top panel does not steal window keyboard focus or pass through.
                        return;
                    }

                    let layers = layer_map_for_output(output);
                    if let Some(layer) = crate::osk::layer_under(&layers, WlrLayer::Overlay, location - output_geo.loc.to_f64())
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

            // Clicking inside an X11 dropdown/menu/popup must NOT steal or clear keyboard focus,
            // otherwise the toolkit receives FocusOut and dismisses the menu before handling the click.
            // Ignore InputOnly helper windows (e.g. Wine's cursor-clip window) that have no wl_surface.
            if self
                .wm
                .x11_overrides
                .iter()
                .any(|xs| xs.wl_surface().is_some() && xs.geometry().to_f64().contains(location))
            {
                return;
            }

            if let Some((id, _)) = self.wm_window_under(location) {
                if !self.wm_is_pip(id) {
                    let _ = self.wm_focus_window(id);
                }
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

        if self.builtin_shell.is_locked()
            || self.builtin_shell.is_power_menu_open()
            || self.builtin_shell.is_screenshot_ui_open()
            || self.builtin_shell.is_call_full()
        {
            // Allow taps/clicks on the on-screen keyboard (`favor-osk`) above the LockScreen
            // so touchscreen tablets can type their password without an external keyboard.
            if self.builtin_shell.is_locked() && !self.builtin_shell.is_power_menu_open() && !self.builtin_shell.is_call_full() {
                let layers = layer_map_for_output(output);
                if let Some(focus) = crate::osk::layer_under(&layers, WlrLayer::Overlay, pos - output_geo.loc.to_f64())
                    .filter(|layer| layer.namespace() == "favor-osk" && crate::render::is_own_osk(layer.wl_surface()))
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
            }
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

        // Drawn above a fullscreen window as well, so it takes the pointer before one.
        if let Some(focus) = crate::osk::layer_under(&layers, WlrLayer::Overlay, pos - output_geo.loc.to_f64())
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

        // X11 menus/dropdowns sit above fullscreen and normal windows alike.
        // Skip InputOnly override-redirect helpers (such as Wine's clip_window) that have no
        // Wayland surface; returning them would swallow pointer motion and clicks as a no-op.
        for xs in self.wm.x11_overrides.iter().rev() {
            if xs.wl_surface().is_none() {
                continue;
            }
            let geo = xs.geometry();
            if geo.to_f64().contains(pos) {
                return Some((PointerFocusTarget::X11Surface(xs.clone()), geo.loc.to_f64()));
            }
        }

        // The bar and the dock that came out over a fullscreen window.
        if self.builtin_shell.is_peeking(output, self.shell_primary_output_name().as_deref()) {
            if let Some((layer, origin)) = self
                .shell_layer_under(output, output_geo, pos)
                .filter(|(l, _)| matches!(l, crate::builtin_shell::ShellLayerId::TopBar | crate::builtin_shell::ShellLayerId::Dock))
            {
                return Some((PointerFocusTarget::ShellLayer(layer), origin));
            }
        }

        // The card of a pen comes over everything.
        if let Some((layer, origin)) = self.shell_layer_under(output, output_geo, pos).filter(|(l, _)| matches!(l, crate::builtin_shell::ShellLayerId::PenCard)) {
            return Some((PointerFocusTarget::ShellLayer(layer), origin));
        }

        let full = self.active_fullscreen_on_output(output);
        if let Some((_, _, target, origin)) = full.as_ref().and_then(|w| self.wm_surface_over(w.id(), pos, output_geo)) {
            return Some((target, origin));
        }
        // Beside a picture smaller than the monitor there is nothing: what is hidden under a
        // fullscreen program never gets the pointer.
        if let Some(window) = full {
            // Risen for the on-screen keyboard.
            let at = output_geo.loc.to_f64() - Point::from((0.0, self.wm.window_by_id(window.id()).map_or(0.0, |w| w.lift)));
            return window
                .surface_under(pos - at, WindowSurfaceType::ALL)
                .map(|(surface, loc)| (surface, loc.to_f64() + at));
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
            if xs.wl_surface().is_none() {
                continue;
            }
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
        self.process_input_event_windowed_inner(event, output_name);
        // Shell actions from this event, now that no pointer or keyboard lock is held.
        self.run_queued_shell_actions();
    }

    fn process_input_event_windowed_inner<B: InputBackend>(&mut self, event: InputEvent<B>, output_name: &str) {
        if !matches!(
            event,
            InputEvent::DeviceAdded { .. } | InputEvent::DeviceRemoved { .. }
        ) {
            if self.rest_takes(&event) || self.long_shot_keeps(&event) {
                return;
            }
            self.notify_user_activity();
            if self.hands_take(&event, self.remote.draining, Some(output_name)) {
                return;
            }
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
                    KeyAction::VtSwitch(_) | KeyAction::Screen(_) => {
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
            InputEvent::TouchDown { event } => self.on_touch_down::<B>(event),
            InputEvent::TouchUp { event } => self.on_touch_up::<B>(event),
            InputEvent::TouchMotion { event } => self.on_touch_motion::<B>(event),
            InputEvent::TouchFrame { event } => self.on_touch_frame::<B>(event),
            InputEvent::TouchCancel { event } => self.on_touch_cancel::<B>(event),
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
            && !self.builtin_shell.is_call_full()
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
        if self.nav_pad_begin(fingers) {
            return;
        }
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
        if self.nav_pad_motion(evt.delta(), evt.time_msec()) {
            return;
        }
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
        if self.nav_pad_end(evt.cancelled(), evt.time_msec()) {
            return;
        }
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

    /// How the program under the pointer holds it now. A game that holds the pointer in its window
    /// gives it back while that window is carried: held inside, the window would never reach
    /// another monitor.
    fn pointer_hold(&self, under: Option<&(PointerFocusTarget, Point<f64, Logical>)>, at: Point<f64, Logical>) -> Option<PointerHold> {
        if self.window_is_dragged()
            || self.is_session_locked()
            || self.builtin_shell.is_power_menu_open()
            || self.builtin_shell.is_screenshot_ui_open()
            || self.builtin_shell.is_call_full()
            || self.builtin_shell.is_overview_open()
            || self.builtin_shell.is_switcher_open()
        {
            return None;
        }
        let (target, origin) = under?;
        let surface = target.wl_surface()?;
        if !self.may_hold_pointer(&surface) {
            return None;
        }
        with_pointer_constraint(&surface, &self.pointer, |constraint| {
            let constraint = constraint.filter(|c| c.is_active())?;
            if !constraint.region().is_none_or(|region| region.contains((at - *origin).to_i32_round())) {
                return None;
            }
            Some(match &*constraint {
                PointerConstraint::Locked(_) => PointerHold::Locked,
                PointerConstraint::Confined(confine) => PointerHold::Confined(confine.region().cloned()),
            })
        })
    }

    /// A device that says where the pointer is and not how far it went (a remote desktop, a virtual
    /// machine, a graphics tablet) goes to `pos`. The program that holds the pointer hears how far
    /// that is from the place before. Returns true when the pointer stays where it is.
    fn absolute_pointer_held(&mut self, pos: Point<f64, Logical>, utime: u64) -> bool {
        let before = self.absolute_at.replace(pos);
        let pointer = self.pointer.clone();
        let at = pointer.current_location();
        let under = self.surface_under(at);
        let Some(hold) = self.pointer_hold(under.as_ref(), at) else { return false };
        match hold {
            PointerHold::Locked => {
                let delta = before.map(|before| pos - before).unwrap_or_default();
                if delta != Point::default() {
                    pointer.relative_motion(self, under, &RelativeMotionEvent { delta, delta_unaccel: delta, utime });
                    pointer.frame(self);
                }
                true
            }
            hold => {
                let new_under = self.surface_under(pos);
                hold.stops(under.as_ref(), new_under.as_ref(), pos)
            }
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

        self.mouse_is_used();
        let pos = evt.position_transformed(output_geo.size) + output_geo.loc.to_f64();
        if self.absolute_pointer_held(pos, evt.time()) || self.nav_mouse_motion(pos, evt.time_msec()) {
            return;
        }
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
        if !self.window_is_dragged() {
            let under = self.surface_under(pos);
            self.give_pointer_to_holder(under, pos);
        }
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

    pub(crate) fn clamp_coords(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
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

impl FavorState<UdevData> {
    pub fn process_input_event<B: InputBackend>(&mut self, dh: &DisplayHandle, event: InputEvent<B>) {
        self.process_input_event_inner(dh, event);
        // Shell actions from this event, now that no pointer or keyboard lock is held.
        self.run_queued_shell_actions();
    }

    fn process_input_event_inner<B: InputBackend>(&mut self, dh: &DisplayHandle, event: InputEvent<B>) {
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
            if self.rest_takes(&event) || self.long_shot_keeps(&event) {
                return;
            }
            self.notify_user_activity();
            if self.hands_take(&event, false, None) {
                return;
            }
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
                self.pointing_device_added(device.has_capability(DeviceCapability::Touch), device.has_capability(DeviceCapability::Pointer));
                if device.has_capability(DeviceCapability::Touch) && self.seat.get_touch().is_none() {
                    self.seat.add_touch();
                    self.osk_tell();
                }
                if device.has_capability(DeviceCapability::Keyboard) || device.has_capability(DeviceCapability::Touch) {
                    self.posture_changes();
                }
            }
            InputEvent::DeviceRemoved { device } if device.has_capability(DeviceCapability::Keyboard) => self.posture_changes(),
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
                if event.switch() == Some(Switch::Lid) {
                    self.always_on.lid_closed = event.state() == SwitchState::On;
                    if self.always_on.lid_closed {
                        self.on_lid_closed();
                    }
                } else if event.switch() == Some(Switch::TabletMode) {
                    self.posture_switch(event.state() == SwitchState::On);
                }
            }
            _ => {}
        }
    }

    fn on_pointer_move<B: InputBackend>(&mut self, _dh: &DisplayHandle, evt: B::PointerMotionEvent) {
        self.mouse_is_used();
        // Mouse took over: immediately switch back from stylus reticle to normal mouse cursor.
        self.tablet_rt.stylus_cursor_active = false;
        self.tablet_rt.tool_cursor_status = None;
        if self.wheel_drag_motion(|at| at + evt.delta()) {
            return;
        }
        let mut pointer_location = self.pointer.current_location();
        let serial = SCOUNTER.next_serial();

        let pointer = self.pointer.clone();
        let under = self.surface_under(pointer_location);

        let hold = self.pointer_hold(under.as_ref(), pointer_location);
        let pointer_locked = matches!(hold, Some(PointerHold::Locked));
        let pointer_confined = matches!(hold, Some(PointerHold::Confined(_)));
        let dragged = self.window_is_dragged();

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
        if self.nav_mouse_motion(pointer_location, evt.time_msec()) {
            return;
        }
        if self.builtin_shell.is_radial_menu_open() {
            self.update_tablet_radial_pointer(pointer_location);
        }
        if self.is_calibrating_pen() {
            self.calibration_hover(pointer_location);
        }
        // A program that holds the pointer in its window: the edges of the screen stay silent.
        if !pointer_confined {
            self.shell_on_global_pointer_motion_with_delta(pointer_location, Some(evt.delta_unaccel()));
        }

        let new_under = self.surface_under(pointer_location);

        if hold.is_some_and(|hold| hold.stops(under.as_ref(), new_under.as_ref(), pointer_location)) {
            pointer.frame(self);
            return;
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

        if !dragged {
            self.give_pointer_to_holder(new_under, pointer_location);
        }
    }

    fn on_pointer_move_absolute<B: InputBackend>(
        &mut self,
        _dh: &DisplayHandle,
        evt: B::PointerMotionAbsoluteEvent,
    ) {
        self.mouse_is_used();
        self.tablet_rt.stylus_cursor_active = false;
        self.tablet_rt.tool_cursor_status = None;
        let serial = SCOUNTER.next_serial();

        // An absolute device (tablet, touch screen, virtual machine pointer) spans the box around
        // every display, wherever the displays stand.
        let Some(bbox) = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .reduce(|a, b| a.merge(b))
        else {
            return;
        };
        let (max_x, max_y) = (bbox.size.w, bbox.size.h);

        let mut pointer_location: Point<f64, Logical> =
            (evt.x_transformed(max_x), evt.y_transformed(max_y)).into();
        pointer_location += bbox.loc.to_f64();
        pointer_location = self.clamp_coords(pointer_location);
        if self.wheel_drag_motion(|_| pointer_location) {
            return;
        }
        if self.absolute_pointer_held(pointer_location, evt.time())
            || self.nav_mouse_motion(pointer_location, evt.time_msec())
        {
            return;
        }
        self.shell_on_global_pointer_motion(pointer_location);
        if self.builtin_shell.is_radial_menu_open() {
            self.update_tablet_radial_pointer(pointer_location);
        }
        if self.is_calibrating_pen() {
            self.calibration_hover(pointer_location);
        }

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
        if !self.window_is_dragged() {
            let under = self.surface_under(pointer_location);
            self.give_pointer_to_holder(under, pointer_location);
        }
    }

    fn on_tablet_tool_axis<B: InputBackend>(&mut self, evt: B::TabletToolAxisEvent) {
        let dev = evt.device();
        let dev_id = dev.id();
        let dev_name = dev.name();
        if !self.tablet_rt.device_names.contains_key(&dev_id) {
            self.tablet_rt.register_device(dev_id.clone(), &dev_name, None);
        }

        const R: i32 = 1 << 20;
        let (fx, fy) = (evt.x_transformed(R) / R as f64, evt.y_transformed(R) / R as f64);
        let Some((pointer_location, transform)) =
            self.map_tablet_coords(&dev_id, fx, fy, evt.x(), evt.y())
        else {
            return;
        };

        let profile = self.effective_tablet_profile(&dev_id);
        let transform_q = crate::tablet::transform_quarters_cw(transform);

        // Update live telemetry snapshot for Settings Pen Test Pad & activate stylus cursor.
        self.tablet_rt.stylus_cursor_active = true;
        self.tablet_rt.live.in_proximity = true;
        self.tablet_rt.live.tool_type = crate::tablet::tool_type_label(evt.tool().tool_type);
        self.tablet_rt.live.device_name = favor_config::normalize_tablet_name(&dev_name);
        (self.tablet_rt.live.x, self.tablet_rt.live.y) = profile.oriented(fx, fy);
        self.tablet_rt.live.relative = profile.relative_mode;
        self.tablet_rt.live.active_app = self.focused_tablet_app_id().unwrap_or_default();

        if self.is_calibrating_pen() {
            self.calibration_pen_motion(&dev_id, fx, fy);
            return;
        }
        self.shell_on_global_pointer_motion(pointer_location);
        if self.builtin_shell.is_radial_menu_open() {
            self.update_tablet_radial_pointer(pointer_location);
        }
        if self.pen_buttons.contains(&BTN_LEFT) && self.nav_mouse_motion(pointer_location, evt.time_msec()) {
            return;
        }
        if self.tablet_rt.tip_is_finger {
            if evt.pressure_has_changed() {
                self.tablet_rt.live.raw_pressure = evt.pressure();
                self.tablet_rt.live.pressure = profile.pressure_curve(evt.pressure());
            }
            if evt.tilt_has_changed() {
                let (tx, ty) = evt.tilt();
                (self.tablet_rt.live.tilt_x, self.tablet_rt.live.tilt_y) = profile.rotate_tilt(tx, ty, transform_q);
            }
            self.touch_motion_at(PEN_SLOT.into(), self.one_hand.pen_on_glass(pointer_location), evt.time_msec());
            self.pen_touch_frame();
            return;
        }
        let as_finger = self.pen_is_finger(&dev_id, pointer_location);
        let pointer = self.pointer.clone();
        let under = self.surface_under(pointer_location);
        let tablet_seat = self.seat.tablet_seat();
        let tablet = tablet_seat.get_tablet(&TabletDescriptor::from(&dev));
        let tool = tablet_seat.get_tool(&evt.tool());

        // Per the Wayland tablet-v2 spec, a surface whose client listens to zwp_tablet_v2
        // (including XWayland / Wine Wintab, Krita, GIMP, Inkscape, Blender) must not receive
        // competing wl_pointer::motion events while the pen is in proximity, while we still
        // update `pointer.current_location()` so cursor rendering and shell tracking follow the pen.
        let tablet_consumes = matches!(
            (&tablet, &tool, &under),
            (Some(_), Some(t), Some((f, _)))
                if !as_finger && f.wl_surface().is_some_and(|s| t.client_listens(&s))
        );
        let pointer_under = if tablet_consumes { None } else { under.clone() };
        self.set_tool_focus(under.as_ref().and_then(|(f, _)| f.wl_surface().map(|s| s.into_owned())));

        pointer.motion(
            self,
            pointer_under,
            &MotionEvent {
                location: pointer_location,
                serial: SCOUNTER.next_serial(),
                time: evt.time_msec(),
            },
        );

        if let (Some(tablet), Some(tool)) = (tablet, tool) {
            if evt.pressure_has_changed() {
                let raw_p = evt.pressure();
                let mapped_p = profile.pressure_curve(raw_p);
                self.tablet_rt.live.raw_pressure = raw_p;
                self.tablet_rt.live.pressure = mapped_p;
                tool.pressure(mapped_p);
            }
            if evt.distance_has_changed() {
                tool.distance(evt.distance());
            }
            if evt.tilt_has_changed() {
                let (tx, ty) = evt.tilt();
                let (rtx, rty) = profile.rotate_tilt(tx, ty, transform_q);
                self.tablet_rt.live.tilt_x = rtx;
                self.tablet_rt.live.tilt_y = rty;
                tool.tilt((rtx, rty));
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
                under.filter(|_| !as_finger).and_then(|(f, loc)| f.wl_surface().map(|s| (s.into_owned(), loc))),
                &tablet,
                SCOUNTER.next_serial(),
                evt.time_msec(),
            );
        }

        pointer.frame(self);
        self.mark_dirty();
    }

    fn on_tablet_tool_proximity<B: InputBackend>(
        &mut self,
        dh: &DisplayHandle,
        evt: B::TabletToolProximityEvent,
    ) {
        let dev = evt.device();
        let dev_id = dev.id();
        let dev_name = dev.name();
        if !self.tablet_rt.device_names.contains_key(&dev_id) {
            self.tablet_rt.register_device(dev_id.clone(), &dev_name, None);
        }

        if evt.state() == ProximityState::Out {
            self.tablet_rt.relative_last.remove(&dev_id);
            self.tablet_rt.smoothed_pos.remove(&dev_id);
            self.tablet_rt.stylus_cursor_active = false;
            self.tablet_rt.tool_cursor_status = None;
            self.tablet_rt.tool_focus = None;
            self.tablet_rt.tip_swallowed = false;
            self.tablet_rt.live.in_proximity = false;
            self.tablet_rt.tool_near = None;
            self.tablet_rt.live.tip_down = false;
            self.tablet_rt.live.pressure = 0.0;
            self.tablet_rt.live.raw_pressure = 0.0;
            if std::mem::take(&mut self.tablet_rt.tip_is_finger) {
                self.touch_up_at(PEN_SLOT.into(), evt.time_msec());
                self.pen_touch_frame();
            }
            // Release any held fallback mouse buttons or remapped stylus chords/buttons.
            for b in std::mem::take(&mut self.pen_buttons) {
                self.pointer_button_input(b, wl_pointer::ButtonState::Released, evt.time_msec());
            }
            self.release_tablet_held_prefix(&format!("stylus:{dev_id}:"), evt.time_msec());
            self.calibration_pen_out();
            if let Some(tool) = self.seat.tablet_seat().get_tool(&evt.tool()) {
                tool.proximity_out(evt.time_msec());
            }
            self.mark_dirty();
            return;
        }

        const R: i32 = 1 << 20;
        let (fx, fy) = (evt.x_transformed(R) / R as f64, evt.y_transformed(R) / R as f64);
        let Some((pointer_location, _)) =
            self.map_tablet_coords(&dev_id, fx, fy, evt.x(), evt.y())
        else {
            return;
        };

        self.tablet_rt.smoothed_pos.remove(&dev_id);
        self.tablet_rt.stylus_cursor_active = true;
        let tool_desc = evt.tool();
        self.tablet_rt.tool_near = Some((dev_id.clone(), tool_desc.clone()));
        self.tablet_rt.live.in_proximity = true;
        self.tablet_rt.live.tool_type = crate::tablet::tool_type_label(tool_desc.tool_type);
        self.tablet_rt.live.device_name = favor_config::normalize_tablet_name(&dev_name);
        let prof = self.effective_tablet_profile(&dev_id);
        (self.tablet_rt.live.x, self.tablet_rt.live.y) = prof.oriented(fx, fy);
        self.tablet_rt.live.relative = prof.relative_mode;
        self.tablet_rt.live.active_app = self.focused_tablet_app_id().unwrap_or_default();
        if self.over_touch_screen(pointer_location) {
            self.pen_came();
        }
        // Palm rejection: cancel any active palm/finger touch as soon as the stylus enters proximity.
        if prof.palm_rejection && self.over_touch_screen(pointer_location) {
            if let Some(touch) = self.seat.get_touch() {
                touch.cancel(self);
            }
        }

        let tablet_seat = self.seat.tablet_seat();
        tablet_seat.add_tool::<Self>(self, dh, &tool_desc);
        if self.is_calibrating_pen() {
            self.calibration_pen_motion(&dev_id, fx, fy);
            return;
        }

        let as_finger = self.pen_is_finger(&dev_id, pointer_location);
        let pointer = self.pointer.clone();
        let under = self.surface_under(pointer_location);
        let tablet = tablet_seat.get_tablet(&TabletDescriptor::from(&dev));
        let tool = tablet_seat.get_tool(&tool_desc);

        let tablet_consumes = matches!(
            (&tablet, &tool, &under),
            (Some(_), Some(t), Some((f, _)))
                if !as_finger && f.wl_surface().is_some_and(|s| t.client_listens(&s))
        );
        let pointer_under = if tablet_consumes { None } else { under.clone() };
        self.set_tool_focus(under.as_ref().and_then(|(f, _)| f.wl_surface().map(|s| s.into_owned())));

        pointer.motion(
            self,
            pointer_under,
            &MotionEvent {
                location: pointer_location,
                serial: SCOUNTER.next_serial(),
                time: evt.time_msec(),
            },
        );
        pointer.frame(self);
        self.mark_dirty();

        if let (Some(under), Some(tablet), Some(tool)) = (
            under.filter(|_| !as_finger).and_then(|(f, loc)| f.wl_surface().map(|s| (s.into_owned(), loc))),
            tablet,
            tool,
        ) {
            tool.proximity_in(pointer_location, under, &tablet, SCOUNTER.next_serial(), evt.time_msec());
        }
    }

    fn on_tablet_tool_tip<B: InputBackend>(&mut self, evt: B::TabletToolTipEvent) {
        let tool = self.seat.tablet_seat().get_tool(&evt.tool());
        let loc = self.pointer.current_location();
        let time = evt.time_msec();
        match evt.tip_state() {
            TabletToolTipState::Down => {
                self.tablet_rt.live.tip_down = true;
                if self.is_calibrating_pen() {
                    self.tablet_rt.tip_swallowed = true;
                    const R: i32 = 1 << 20;
                    let (fx, fy) = (evt.x_transformed(R) / R as f64, evt.y_transformed(R) / R as f64);
                    self.calibration_pen_down(&evt.device().id(), fx, fy);
                    return;
                }
                if self.builtin_shell.is_radial_menu_open() {
                    self.tablet_rt.tip_swallowed = true;
                    self.confirm_tablet_radial_menu(true);
                    self.mark_dirty();
                    return;
                }
                if self.one_hand_pen_beside() {
                    self.tablet_rt.tip_swallowed = true;
                    return;
                }
                self.tablet_rt.tip_swallowed = false;
                if self.over_touch_screen(loc) {
                    self.pen_pressed_glass(loc);
                }
                if self.pen_is_finger(&evt.device().id(), loc) {
                    if self.seat.get_touch().is_none() {
                        self.seat.add_touch();
                    }
                    self.tablet_rt.tip_is_finger = true;
                    self.touch_down_at(PEN_SLOT.into(), self.one_hand.pen_on_glass(loc), time);
                    self.pen_touch_frame();
                    return;
                }
                match tool.filter(|t| self.pen_speaks_tablet(t, loc) && !self.nav_wants_pen(loc)) {
                    Some(tool) => {
                        let serial = SCOUNTER.next_serial();
                        self.note_press(serial, BTN_LEFT, true);
                        tool.tip_down(serial, time);
                        self.update_keyboard_focus(loc, serial);
                    }
                    // Panels, title bars and programs that know nothing of tablets: a mouse click.
                    None => self.pen_press(BTN_LEFT, time),
                }
            }
            TabletToolTipState::Up => {
                self.tablet_rt.live.tip_down = false;
                self.tablet_rt.live.pressure = 0.0;
                self.tablet_rt.live.raw_pressure = 0.0;
                if std::mem::take(&mut self.tablet_rt.tip_swallowed) {
                    self.calibration_pen_up();
                    self.mark_dirty();
                    return;
                }
                if std::mem::take(&mut self.tablet_rt.tip_is_finger) {
                    self.touch_up_at(PEN_SLOT.into(), time);
                    self.pen_touch_frame();
                } else if self.pen_buttons.contains(&BTN_LEFT) {
                    self.pen_release(BTN_LEFT, time);
                } else if let Some(tool) = tool {
                    tool.tip_up(time);
                    if std::mem::take(&mut self.pen_drag) {
                        self.end_window_drag();
                    }
                }
                self.last_press = None;
            }
        }
        self.mark_dirty();
    }

    fn on_tablet_button<B: InputBackend>(&mut self, evt: B::TabletToolButtonEvent) {
        let tool = self.seat.tablet_seat().get_tool(&evt.tool());
        let pressed = evt.button_state() == smithay::backend::input::ButtonState::Pressed;
        self.pen_button(&evt.device().id(), tool, evt.button(), pressed, evt.time_msec());
    }

    // Tablet coordinate mapping (active area, rotation, output transform, relative mode) now
    // lives in `crate::tablet::FavorState::map_tablet_coords`.

}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub(crate) fn pen_button(&mut self, dev_id: &str, tool: Option<TabletToolHandle>, button: u32, pressed: bool, time: u32) {
        let loc = self.pointer.current_location();
        if pressed && self.is_calibrating_pen() {
            return;
        }

        // Check user-configured remapping for stylus barrel buttons (1=lower, 2=upper, 3=third).
        let stylus_slot = match button {
            BTN_STYLUS => Some(1u32),
            BTN_STYLUS2 => Some(2u32),
            BTN_STYLUS3 => Some(3u32),
            _ => None,
        };
        if let Some(slot_num) = stylus_slot {
            let action = self.effective_tablet_profile(dev_id).stylus_button_action(slot_num);
            let slot_key = format!("stylus:{dev_id}:{slot_num}");
            if self.execute_tablet_action(&slot_key, dev_id, action, pressed, time) {
                self.mark_dirty();
                return;
            }
        }

        // Default behavior: pass to tablet-aware client, or map to right/middle mouse in fallback.
        let mouse = match button {
            BTN_STYLUS => BTN_RIGHT,
            BTN_STYLUS2 => BTN_MIDDLE,
            b => b,
        };
        if !pressed && self.pen_buttons.contains(&mouse) {
            self.pen_release(mouse, time);
        } else if let Some(tool) = tool.filter(|t| self.pen_speaks_tablet(t, loc)) {
            tool.button(button, if pressed { smithay::backend::input::ButtonState::Pressed } else { smithay::backend::input::ButtonState::Released }, SCOUNTER.next_serial(), time);
        } else if pressed {
            self.pen_press(mouse, time);
        }
        self.mark_dirty();
    }

    /// Whether the program under the pen listens to tablets (else it gets the pen as a mouse).
    fn pen_speaks_tablet(&self, tool: &TabletToolHandle, loc: Point<f64, Logical>) -> bool {
        self.surface_under(loc)
            .and_then(|(f, _)| f.wl_surface().map(|s| s.into_owned()))
            .is_some_and(|s| tool.client_listens(&s))
    }

    fn pen_press(&mut self, button: u32, time: u32) {
        if !self.pen_buttons.contains(&button) {
            self.pen_buttons.push(button);
            self.pointer_button_input(button, wl_pointer::ButtonState::Pressed, time);
        }
    }

    fn pen_release(&mut self, button: u32, time: u32) {
        self.pen_buttons.retain(|b| *b != button);
        self.pointer_button_input(button, wl_pointer::ButtonState::Released, time);
    }

    pub(crate) fn touch_location_transformed<B: InputBackend, E: AbsolutePositionEvent<B>>(
        &self,
        evt: &E,
    ) -> Option<Point<f64, Logical>> {
        let output = self.touch_output()?;

        let output_geometry = self.space.output_geometry(output)?;
        let transform = output.current_transform();
        let size = transform.invert().transform_size(output_geometry.size);
        Some(
            transform.transform_point_in(evt.position_transformed(size), &size.to_f64())
                + output_geometry.loc.to_f64(),
        )
    }

    fn on_touch_down<B: InputBackend>(&mut self, evt: B::TouchDownEvent) {
        if crate::release_intro::is_active() || self.should_reject_palm_touch() {
            return;
        }
        let Some(touch_location) = self.touch_location_transformed(&evt) else {
            return;
        };
        self.touch_down_at(evt.slot(), touch_location, evt.time_msec());
    }

    /// A finger comes down, or a pen that acts as one.
    fn touch_down_at(&mut self, slot: TouchSlot, touch_location: Point<f64, Logical>, time: u32) {
        self.feel_touch();
        self.spot_touched(slot, touch_location);
        self.finger_lies(slot, time);
        let Some(handle) = self.seat.get_touch() else {
            return;
        };

        if self.is_calibrating_pen() {
            self.calibration_click(touch_location);
            return;
        }
        let Some(touch_location) = self.one_hand_down(slot, touch_location) else { return };
        if self.spot_takes(slot, touch_location) {
            return;
        }
        if !handle.is_grabbed() && self.bubble_down(crate::tablet_nav::Source::Finger(slot), touch_location, time) {
            return;
        }
        self.clip_card_pressed(touch_location);
        self.banner_guts_pressed(touch_location);
        self.osk_tap_down(touch_location, false);
        if !handle.is_grabbed() && self.nav_touch_down(slot, touch_location, time) {
            return;
        }
        if !handle.is_grabbed() && self.finger_down(slot, touch_location, time) {
            return;
        }
        // A finger beside the edge of a window takes that edge; the program is not told.
        let edge = (!handle.is_grabbed() && !self.pointer.is_grabbed() && !self.is_session_locked())
            .then(|| self.wm_resize_edge_near(touch_location, FINGER_EDGE_SLACK))
            .flatten()
            .filter(|_| !self.top_layer_or_fullscreen_covers(touch_location));
        if edge.is_none() {
            self.update_keyboard_focus(touch_location, SCOUNTER.next_serial());
        }

        // The mouse or the hovering pen goes before the finger comes: told afterwards, a program
        // takes it for the end of the touch.
        self.finger_leaves(time);
        let serial = SCOUNTER.next_serial();
        let under = self.surface_under(touch_location).filter(|_| edge.is_none());
        if let Some((window, _, edges)) = edge {
            self.start_touch_resize_grab(window, edges, slot, serial, touch_location);
        }
        handle.down(
            self,
            under,
            &DownEvent {
                slot,
                location: touch_location,
                serial,
                time,
            },
        );
        self.mark_dirty();
    }

    fn on_touch_up<B: InputBackend>(&mut self, evt: B::TouchUpEvent) {
        self.touch_up_at(evt.slot(), evt.time_msec());
    }

    pub(crate) fn touch_up_at(&mut self, slot: TouchSlot, time: u32) {
        self.feel_touch();
        self.spot_lifted(Some(slot));
        self.finger_lifts(slot);
        if self.one_hand_up(slot) {
            return;
        }
        if self.spot_lets_go(slot) {
            return;
        }
        if self.bubble_up(crate::tablet_nav::Source::Finger(slot), time) {
            return;
        }
        self.osk_tap_up();
        if self.nav_touch_up(slot, time) {
            return;
        }
        if self.finger_up(slot, time) {
            return;
        }
        let Some(handle) = self.seat.get_touch() else {
            return;
        };
        let serial = SCOUNTER.next_serial();
        handle.up(
            self,
            &UpEvent {
                slot,
                serial,
                time,
            },
        );
        self.mark_dirty();
    }

    fn on_touch_motion<B: InputBackend>(&mut self, evt: B::TouchMotionEvent) {
        if self.should_reject_palm_touch() {
            return;
        }
        let Some(touch_location) = self.touch_location_transformed(&evt) else {
            return;
        };
        self.touch_motion_at(evt.slot(), touch_location, evt.time_msec());
    }

    fn touch_motion_at(&mut self, slot: TouchSlot, touch_location: Point<f64, Logical>, time: u32) {
        self.feel_touch();
        self.spot_touched(slot, touch_location);
        let Some(handle) = self.seat.get_touch() else {
            return;
        };

        let Some(touch_location) = self.one_hand_motion(slot, touch_location, time) else { return };
        if self.spot_holds(slot) {
            return;
        }
        if self.bubble_motion(crate::tablet_nav::Source::Finger(slot), touch_location, time) {
            return;
        }
        self.osk_tap_moved(touch_location);
        if self.nav_touch_motion(slot, touch_location, time) {
            return;
        }
        if self.finger_motion(slot, touch_location, time) {
            return;
        }

        let under = self.surface_under(touch_location);
        handle.motion(
            self,
            under,
            &smithay::input::touch::MotionEvent {
                slot,
                location: touch_location,
                time,
            },
        );
        self.mark_dirty();
    }

    fn pen_touch_frame(&mut self) {
        if let Some(handle) = self.seat.get_touch() {
            handle.frame(self);
        }
        self.mark_dirty();
    }

    fn on_touch_frame<B: InputBackend>(&mut self, _evt: B::TouchFrameEvent) {
        let Some(handle) = self.seat.get_touch() else {
            return;
        };
        handle.frame(self);
    }

    fn on_touch_cancel<B: InputBackend>(&mut self, _evt: B::TouchCancelEvent) {
        self.spot_lifted(None);
        self.no_finger_lies();
        self.builtin_shell.finger_light.fingers.clear();
        self.nav_cancel();
        self.bubble_cancel();
        self.one_hand_cancel();
        self.finger_cancel(self.clock.now().as_millis());
        let Some(handle) = self.seat.get_touch() else {
            return;
        };
        handle.cancel(self);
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

/// The touch point of a pen that acts as a finger; panels number their own from 0.
const PEN_SLOT: Option<u32> = Some(0x50);

/// How a program holds the pointer.
enum PointerHold {
    /// It stays where it is, only its movements are told.
    Locked,
    /// It does not leave the window, or this part of it.
    Confined(Option<smithay::wayland::compositor::RegionAttributes>),
}

impl PointerHold {
    /// May the pointer not go from the window it is `over` to `at`, where `next` lies?
    fn stops(
        &self,
        over: Option<&(PointerFocusTarget, Point<f64, Logical>)>,
        next: Option<&(PointerFocusTarget, Point<f64, Logical>)>,
        at: Point<f64, Logical>,
    ) -> bool {
        let PointerHold::Confined(region) = self else { return true };
        let Some((target, origin)) = over else { return false };
        next.and_then(|(next, _)| next.wl_surface()) != target.wl_surface()
            || region.as_ref().is_some_and(|region| !region.contains((at - *origin).to_i32_round()))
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
    WmMaximize,
    WmRestoreOrMinimize,
    /// The window becomes a small picture in a corner, or comes back.
    WmPip,
    WmSnapLeft,
    WmSnapRight,
    WmSnapZone(SnapZone),
    WmWorkspace(u32),
    WmWorkspaceRel(i32),
    WmMoveWorkspaceRel(i32),
    WmMoveMonitor,
    WmClose,
    WmMenu,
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
    /// Ends remote help.
    EndHelp,
    VolumeUp,
    VolumeDown,
    VolumeMute,
    BrightnessUp,
    BrightnessDown,
    /// Keyboard backlight keys: step up (`1`), down (`-1`), on/off (`0`).
    KbdBacklight(i32),
    Lock,
    PowerMenu,
    /// Quick settings with the notification list.
    ControlCenter,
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
        "pip" => Some(KeyAction::WmPip),
        "snap_left" => Some(KeyAction::WmSnapLeft),
        "snap_right" => Some(KeyAction::WmSnapRight),
        "third_left" => Some(KeyAction::WmSnapZone(SnapZone::LeftThird)),
        "third_middle" => Some(KeyAction::WmSnapZone(SnapZone::CenterThird)),
        "third_right" => Some(KeyAction::WmSnapZone(SnapZone::RightThird)),
        "two_thirds_left" => Some(KeyAction::WmSnapZone(SnapZone::LeftTwoThirds)),
        "ws_1" => Some(KeyAction::WmWorkspace(1)),
        "ws_2" => Some(KeyAction::WmWorkspace(2)),
        "ws_3" => Some(KeyAction::WmWorkspace(3)),
        "ws_4" => Some(KeyAction::WmWorkspace(4)),
        "ws_prev" => Some(KeyAction::WmWorkspaceRel(-1)),
        "ws_next" => Some(KeyAction::WmWorkspaceRel(1)),
        "move_ws_prev" => Some(KeyAction::WmMoveWorkspaceRel(-1)),
        "move_ws_next" => Some(KeyAction::WmMoveWorkspaceRel(1)),
        "move_monitor" => Some(KeyAction::WmMoveMonitor),
        "close" => Some(KeyAction::WmClose),
        "switch_window" => Some(KeyAction::WmCycleFocus { backward: false }),
        "window_menu" => Some(KeyAction::WmMenu),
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
        "taskmgr" => Some(KeyAction::Run("favor-monitor".into())),
        "search" => Some(KeyAction::Run("favor-spotlight".into())),
        "note" => Some(KeyAction::Run("favor-notes --quick".into())),
        "shelf" => Some(KeyAction::Run("favor-shelf".into())),
        "vault" => Some(KeyAction::Run("favor-vault".into())),
        "profiles" => Some(KeyAction::Run("favor-settings --page profiles".into())),
        "overview" => Some(KeyAction::ToggleOverview),
        // No separate Run box: the app search runs programs and commands.
        "run" => Some(KeyAction::OpenLauncher),
        "notifications" => Some(KeyAction::ControlCenter),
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
    // Ends the session (unsaved work is lost): only the deliberate three-key chord, not Super+Q.
    if modifiers.ctrl && modifiers.alt && keysym == Keysym::BackSpace {
        Some(KeyAction::Quit)
    } else if (xkb::KEY_XF86Switch_VT_1..=xkb::KEY_XF86Switch_VT_12).contains(&keysym.raw()) {
        Some(KeyAction::VtSwitch(
            (keysym.raw() - xkb::KEY_XF86Switch_VT_1 + 1) as i32,
        ))
    } else if modifiers.logo && keysym == Keysym::Return {
        Some(KeyAction::Run("favor-terminal".into()))
    } else if modifiers.logo && modifiers.alt && (xkb::KEY_1..=xkb::KEY_9).contains(&keysym.raw()) {
        Some(KeyAction::Screen((keysym.raw() - xkb::KEY_1) as usize))
    } else if modifiers.logo && modifiers.shift && !modifiers.ctrl && !modifiers.alt && keysym == Keysym::S {
        // The habit of Windows.
        Some(KeyAction::ScreenshotUi)
    } else if modifiers.logo && modifiers.shift && keysym == Keysym::M {
        Some(KeyAction::ScaleDown)
    } else if modifiers.logo && modifiers.shift && keysym == Keysym::P {
        Some(KeyAction::ScaleUp)
    } else if modifiers.logo && modifiers.shift && keysym == Keysym::R {
        Some(KeyAction::RotateOutput)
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

    /// Forgets keys that came up where nobody told the tracker (a call over the screen).
    fn keep_held(&mut self, held: impl Fn(u16) -> bool) {
        self.pressed.retain(|&(c, _)| held(c));
        if self.pressed.is_empty() {
            self.armed = false;
            self.poisoned = false;
        }
    }

    /// Letting go of this key switches the layout, and Alt was the last to go down.
    fn ends_on_lone_alt(&self, evdev: u16) -> bool {
        self.armed
            && !self.poisoned
            && self.pressed.iter().any(|&(c, _)| c == evdev)
            && self.pressed.last().is_some_and(|&(_, kind)| kind == ModifierKind::Alt)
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
            // Capitals typed with only Shift down leave it free to switch the layout next.
            if pressed && self.pressed.iter().any(|&(_, kind)| kind != ModifierKind::Shift) {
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

fn update_layout_switch_tracker<D: smithay::input::SeatHandler + 'static>(
    keyboard: &KeyboardHandle<D>,
    target: Option<favor_config::LayoutSwitchShortcut>,
    evdev: u16,
    pressed: bool,
    caps_is_ctrl: bool,
    swap_alt_win: bool,
) -> bool {
    let held = keyboard.pressed_keys();
    LAYOUT_SWITCH_TRACKER.with(|t| {
        let mut t = t.borrow_mut();
        t.keep_held(|c| c == evdev || held.contains(&Keycode::new(u32::from(c) + 8)));
        t.on_key(target, evdev, pressed, caps_is_ctrl, swap_alt_win)
    })
}

fn layout_switch_ends_on_lone_alt(evdev: u16) -> bool {
    LAYOUT_SWITCH_TRACKER.with(|t| t.borrow().ends_on_lone_alt(evdev))
}

fn poison_layout_switch_tracker() {
    LAYOUT_SWITCH_TRACKER.with(|t| t.borrow_mut().poison());
}

fn reset_layout_switch_tracker() {
    LAYOUT_SWITCH_TRACKER.with(|t| t.borrow_mut().reset());
}

/// The modifiers `input.conf` switches layouts with (`alt_shift`, as the installer writes it).
fn legacy_layout_chord(input_cfg: &favor_input::InputConfig) -> Option<favor_config::LayoutSwitchShortcut> {
    favor_config::LayoutSwitchShortcut::from_legacy_switch(&input_cfg.switch).filter(|sc| sc.is_modifier_only())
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
    // A choice in `input.conf` counts while `favor.toml` holds none of its own, as in Settings.
    if raw.is_empty() || raw == favor_config::DEFAULT_LAYOUT_SWITCH {
        if let Some(sc) = legacy_layout_chord(input_cfg) {
            return Some(sc);
        }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FullscreenClickFocus {
    FocusOverlay,
    KeepCurrent,
    FocusFullscreen,
}

fn fullscreen_output_click_focus(
    hit_overlay: Option<bool>,
    hit_x11_override: bool,
) -> FullscreenClickFocus {
    match hit_overlay {
        Some(true) => FullscreenClickFocus::FocusOverlay,
        Some(false) => FullscreenClickFocus::KeepCurrent,
        None if hit_x11_override => FullscreenClickFocus::KeepCurrent,
        None => FullscreenClickFocus::FocusFullscreen,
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
    fn layout_switch_after_capitals_and_with_lost_releases() {
        let alt_shift = favor_config::LayoutSwitchShortcut::parse("Alt+Shift");
        let mut tracker = LayoutSwitchTracker::default();

        // A capital typed, Shift kept down, Alt tapped.
        assert!(!tracker.on_key(alt_shift, 42, true, false, false));
        assert!(!tracker.on_key(alt_shift, 16, true, false, false));
        assert!(!tracker.on_key(alt_shift, 16, false, false, false));
        assert!(!tracker.on_key(alt_shift, 56, true, false, false));
        assert!(tracker.ends_on_lone_alt(56) && tracker.ends_on_lone_alt(42) && !tracker.ends_on_lone_alt(16));
        assert!(tracker.on_key(alt_shift, 56, false, false, false));
        assert!(!tracker.on_key(alt_shift, 42, false, false, false));

        // Alt came up unseen: Shift alone afterwards switches nothing.
        assert!(!tracker.on_key(alt_shift, 56, true, false, false));
        tracker.keep_held(|c| c == 42);
        assert!(!tracker.on_key(alt_shift, 42, true, false, false));
        assert!(!tracker.on_key(alt_shift, 42, false, false, false));
    }

    #[test]
    fn the_layout_shortcut_is_the_one_settings_show() {
        let mut settings = favor_config::Settings::default();
        let shortcuts = favor_input::Shortcuts::default();
        let mut resolve = |chosen: &str, switch: &str| {
            settings.keyboard.layout_switch_shortcut = chosen.into();
            let input = favor_input::InputConfig { switch: switch.into(), ..Default::default() };
            resolve_layout_switch_shortcut(&settings, &input, &shortcuts).map(|s| s.render())
        };
        assert_eq!(resolve("Alt+Shift", "alt_shift").as_deref(), Some("Alt+Shift"));
        assert_eq!(resolve("Alt+Shift", "ctrl_shift").as_deref(), Some("Ctrl+Shift"));
        assert_eq!(resolve("", "alt_shift").as_deref(), Some("Alt+Shift"));
        assert_eq!(resolve("Ctrl+Space", "alt_shift").as_deref(), Some("Ctrl+Space"));
        assert_eq!(resolve("Alt+Shift", "custom").as_deref(), Some("Alt+Shift"));
        assert_eq!(resolve("none", "alt_shift"), None);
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

    #[test]
    fn fullscreen_output_click_keeps_focus_on_fullscreen_window() {
        // Click on black bars / outside a smaller fullscreen surface stays on the fullscreen window.
        assert_eq!(fullscreen_output_click_focus(None, false), FullscreenClickFocus::FocusFullscreen);
        // X11 popup or passive overlay above fullscreen does not steal focus.
        assert_eq!(fullscreen_output_click_focus(None, true), FullscreenClickFocus::KeepCurrent);
        assert_eq!(fullscreen_output_click_focus(Some(false), false), FullscreenClickFocus::KeepCurrent);
        // Interactive overlay above fullscreen (e.g. game bar) can take focus.
        assert_eq!(fullscreen_output_click_focus(Some(true), false), FullscreenClickFocus::FocusOverlay);
    }
}
