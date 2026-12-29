use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, ButtonState, Device, DeviceCapability, Event, InputBackend,
            InputEvent, KeyState, KeyboardKeyEvent, PointerButtonEvent, PointerMotionAbsoluteEvent,
            UnusedEvent,
        },
        renderer::pixman::PixmanRenderer,
    },
    input::keyboard::{Keycode, LedState},
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale as OutputScale, Subpixel},
    reexports::{
        calloop::EventLoop,
        wayland_server::{protocol::wl_surface::WlSurface, Display},
    },
    utils::Transform,
};

use favor_comp::{
    builtin_shell::ShellLayerId,
    display::{DisplayMode, OutputInfo},
    frame_stats::BackendKind,
    render::output_elements,
    state::{Backend, FavorState},
};
use favor_shell::{lock::hash_password, power::PowerAction};

const OUTPUT_NAME: &str = "Virtual-1";
const PHYS_W: i32 = 1280;
const PHYS_H: i32 = 720;
const BTN_LEFT: u32 = 0x110;
const KEY_ESC: u32 = 1;
const KEY_1: u32 = 2;
const KEY_2: u32 = 3;
const KEY_ENTER: u32 = 28;
const KEY_L: u32 = 38;
const KEY_POWER: u32 = 116;
const KEY_LEFTMETA: u32 = 125;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct HeadlessBackend;

impl Backend for HeadlessBackend {
    const HAS_RELATIVE_MOTION: bool = true;
    const HAS_GESTURES: bool = true;

    fn seat_name(&self) -> String {
        String::from("seat-headless")
    }
    fn reset_buffers(&mut self, _output: &Output) {}
    fn early_import(&mut self, _surface: &WlSurface) {}
    fn update_led_state(&mut self, _led_state: LedState) {}
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct MockDevice;

impl Device for MockDevice {
    fn id(&self) -> String {
        String::from("mock-input")
    }
    fn name(&self) -> String {
        String::from("Mock Input")
    }
    fn has_capability(&self, capability: DeviceCapability) -> bool {
        matches!(
            capability,
            DeviceCapability::Pointer | DeviceCapability::Keyboard
        )
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }
    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

struct MockAbsMotion {
    x: f64,
    y: f64,
    time_us: u64,
}

impl Event<MockInputBackend> for MockAbsMotion {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> MockDevice {
        MockDevice
    }
}

impl AbsolutePositionEvent<MockInputBackend> for MockAbsMotion {
    fn x(&self) -> f64 {
        self.x
    }
    fn y(&self) -> f64 {
        self.y
    }
    fn x_transformed(&self, _width: i32) -> f64 {
        self.x
    }
    fn y_transformed(&self, _height: i32) -> f64 {
        self.y
    }
}

impl PointerMotionAbsoluteEvent<MockInputBackend> for MockAbsMotion {}

struct MockButton {
    code: u32,
    state: ButtonState,
    time_us: u64,
}

impl Event<MockInputBackend> for MockButton {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> MockDevice {
        MockDevice
    }
}

impl PointerButtonEvent<MockInputBackend> for MockButton {
    fn button_code(&self) -> u32 {
        self.code
    }
    fn state(&self) -> ButtonState {
        self.state
    }
}

struct MockKey {
    code: u32,
    state: KeyState,
    time_us: u64,
}

impl Event<MockInputBackend> for MockKey {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> MockDevice {
        MockDevice
    }
}

impl KeyboardKeyEvent<MockInputBackend> for MockKey {
    fn key_code(&self) -> Keycode {
        Keycode::from(self.code + 8)
    }
    fn state(&self) -> KeyState {
        self.state
    }
    fn count(&self) -> u32 {
        1
    }
}

struct MockInputBackend;

impl InputBackend for MockInputBackend {
    type Device = MockDevice;
    type KeyboardKeyEvent = MockKey;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = MockButton;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = MockAbsMotion;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type TouchDownEvent = UnusedEvent;
    type TouchUpEvent = UnusedEvent;
    type TouchMotionEvent = UnusedEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

struct Harness {
    evloop: EventLoop<'static, FavorState<HeadlessBackend>>,
    state: FavorState<HeadlessBackend>,
    output: Output,
    renderer: PixmanRenderer,
    time_ms: u64,
    tmp_root: PathBuf,
}

impl Harness {
    fn new(name: &str, password: Option<&str>, auto_login: bool) -> Self {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp_root = std::env::temp_dir().join(format!(
            "favor-comp-lock-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(tmp_root.join("system")).expect("create system dir");

        if let Some(pw) = password {
            let hash = hash_password(pw);
            let toml = format!(
                "user_name = \"TestUser\"\npassword_hash = \"{hash}\"\n"
            );
            std::fs::write(tmp_root.join("system").join("favor-install.toml"), toml)
                .expect("write favor-install.toml");
        }
        std::env::set_var("FAVOR_ROOT", &tmp_root);

        let evloop = EventLoop::<FavorState<HeadlessBackend>>::try_new().expect("evloop");
        let display = Display::<FavorState<HeadlessBackend>>::new().expect("display");
        let mut state = FavorState::init_headless(
            display,
            evloop.handle(),
            HeadlessBackend,
            BackendKind::Pixman,
        );
        state.wm.settings.appearance.animations = false;
        state.wm.settings.session.auto_login = auto_login;

        let mode = OutputMode {
            size: (PHYS_W, PHYS_H).into(),
            refresh: 60_000,
        };
        let output = Output::new(
            OUTPUT_NAME.to_string(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "FavorOS".into(),
                model: "Headless".into(),
            },
        );
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(OutputScale::Fractional(1.0)),
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        state.space.map_output(&output, (0, 0));
        state.display_state.upsert(OutputInfo {
            name: OUTPUT_NAME.to_string(),
            make: "FavorOS".to_string(),
            model: "Headless".to_string(),
            physical_mm: (0, 0),
            enabled: true,
            primary: true,
            current: Some(DisplayMode {
                width: PHYS_W as u32,
                height: PHYS_H as u32,
                refresh_mhz: 60_000,
                preferred: true,
            }),
            modes: vec![DisplayMode {
                width: PHYS_W as u32,
                height: PHYS_H as u32,
                refresh_mhz: 60_000,
                preferred: true,
            }],
            scale: 1.0,
            transform: "normal".to_string(),
            position: (0, 0),
            explicit_position: None,
            vrr_capable: false,
            vrr: false,
        });
        state
            .enable_headless_shell(PHYS_W as u32, 1.0)
            .expect("enable headless shell");
        state.on_shell_settings_changed();

        let renderer = PixmanRenderer::new().expect("pixman");
        let mut h = Self {
            evloop,
            state,
            output,
            renderer,
            time_ms: 100,
            tmp_root,
        };
        h.render_frame();
        h
    }

    fn render_frame(&mut self) {
        self.state.prepare_shell_render(&self.output, &mut self.renderer);
        let primary = self.state.shell_primary_output_name();
        let _ = output_elements(
            &self.output,
            &self.state.space,
            &self.state.wm,
            &self.state.session_lock,
            &self.state.builtin_shell,
            primary.as_deref(),
            std::iter::empty(),
            &mut self.state.background,
            &mut self.state.shader_cache,
            &mut self.renderer,
            false,
        );
    }

    fn click(&mut self, x: f64, y: f64) {
        self.time_ms += 16;
        self.state.process_input_event_windowed::<MockInputBackend>(
            InputEvent::PointerMotionAbsolute {
                event: MockAbsMotion {
                    x,
                    y,
                    time_us: self.time_ms * 1000,
                },
            },
            OUTPUT_NAME,
        );
        self.time_ms += 16;
        self.state.process_input_event_windowed::<MockInputBackend>(
            InputEvent::PointerButton {
                event: MockButton {
                    code: BTN_LEFT,
                    state: ButtonState::Pressed,
                    time_us: self.time_ms * 1000,
                },
            },
            OUTPUT_NAME,
        );
        self.time_ms += 16;
        self.state.process_input_event_windowed::<MockInputBackend>(
            InputEvent::PointerButton {
                event: MockButton {
                    code: BTN_LEFT,
                    state: ButtonState::Released,
                    time_us: self.time_ms * 1000,
                },
            },
            OUTPUT_NAME,
        );
        self.render_frame();
    }

    fn key(&mut self, code: u32, state: KeyState) {
        self.time_ms += 16;
        self.state.process_input_event_windowed::<MockInputBackend>(
            InputEvent::Keyboard {
                event: MockKey {
                    code,
                    state,
                    time_us: self.time_ms * 1000,
                },
            },
            OUTPUT_NAME,
        );
    }

    fn press_key(&mut self, code: u32) {
        self.key(code, KeyState::Pressed);
        self.key(code, KeyState::Released);
        self.render_frame();
    }

    fn press_combo(&mut self, modifier: u32, key: u32) {
        self.key(modifier, KeyState::Pressed);
        self.key(key, KeyState::Pressed);
        self.key(key, KeyState::Released);
        self.key(modifier, KeyState::Released);
        self.render_frame();
    }

    fn wait_auth_completion(&mut self) {
        for _ in 0..40 {
            let _ = self
                .evloop
                .dispatch(Some(Duration::from_millis(10)), &mut self.state);
            self.state.shell_tick_animations();
            let checking = self
                .state
                .builtin_shell
                .lock_screen()
                .is_some_and(|ls| ls.is_checking());
            if !checking {
                break;
            }
        }
        self.render_frame();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp_root);
    }
}

#[test]
fn startup_auto_login_policy_respects_password_and_setting() {
    // 1. Password set + auto_login = false -> starts locked (login screen).
    {
        let mut h = Harness::new("startup-locked", Some("pass1234"), false);
        assert!(!h.state.is_session_locked());
        h.state.apply_startup_lock_policy();
        assert!(h.state.is_session_locked());
        assert!(h.state.builtin_shell.is_locked());
        assert!(h.state.builtin_shell.lock_screen().unwrap().needs_password());
    }

    // 2. Password set + auto_login = true -> straight to desktop.
    {
        let mut h = Harness::new("startup-autologin", Some("pass1234"), true);
        h.state.apply_startup_lock_policy();
        assert!(!h.state.is_session_locked());
    }

    // 3. No password + auto_login = false -> straight to desktop.
    {
        let mut h = Harness::new("startup-nopw", None, false);
        h.state.apply_startup_lock_policy();
        assert!(!h.state.is_session_locked());
    }
}

#[test]
fn lock_screen_passwordless_super_l_and_unlock_on_key() {
    let mut h = Harness::new("nopw-super-l", None, true);
    assert!(!h.state.is_session_locked());

    // Super+L activates built-in LockScreen.
    h.press_combo(KEY_LEFTMETA, KEY_L);
    assert!(h.state.is_session_locked());
    assert!(h.state.builtin_shell.is_locked());

    // Hit-test resolves exclusively to LockScreen across the entire output.
    let geo = h.state.space.output_geometry(&h.output).unwrap();
    let hit = h.state.shell_layer_under(&h.output, geo, (640.0, 10.0).into());
    assert_eq!(hit.map(|(id, _)| id), Some(ShellLayerId::LockScreen));

    // Without a password, any key unlocks immediately.
    h.press_key(KEY_ENTER);
    assert!(!h.state.is_session_locked());
    assert!(!h.state.builtin_shell.is_locked());
}

#[test]
fn lock_screen_password_auth_wrong_attempts_lockout_and_exclusive_input() {
    let mut h = Harness::new("pw-auth", Some("1212"), true);
    h.press_combo(KEY_LEFTMETA, KEY_L);
    assert!(h.state.is_session_locked());

    // Exclusive input: desktop shortcuts (Super+2 switch workspace, bare Super overview)
    // and clicking top-right (where ControlCenter indicator sits) must have no effect.
    assert_eq!(h.state.wm.workspaces.active(), 1);
    h.press_combo(KEY_LEFTMETA, KEY_2);
    assert_eq!(h.state.wm.workspaces.active(), 1);
    h.press_key(KEY_LEFTMETA);
    assert!(!h.state.builtin_shell.is_overview_open());
    h.click(PHYS_W as f64 - 80.0, 17.0);
    assert!(!h.state.builtin_shell.is_control_center_open());
    assert!(h.state.is_session_locked());

    // Clicking on the clock stage transitions unlock_stage to password prompt.
    assert!(
        h.state.builtin_shell.lock_screen().unwrap().unlock_stage() > 0.5,
        "clicking LockScreen should reveal the password stage"
    );

    // Submit 5 wrong passwords via keyboard ("1111" + Enter) -> 5th triggers 30 s lockout.
    for attempt in 1..=5 {
        for _ in 0..4 {
            h.press_key(KEY_1);
        }
        h.press_key(KEY_ENTER);
        h.wait_auth_completion();
        assert!(h.state.is_session_locked());
        let ls = h.state.builtin_shell.lock_screen().unwrap();
        assert!(ls.is_wrong(), "attempt {attempt} should mark wrong=true");
        assert_eq!(ls.failed_attempts(), attempt);
    }

    let now: Duration = h.state.clock.now().into();
    let rem = h
        .state
        .builtin_shell
        .lock_screen_mut()
        .unwrap()
        .lockout_remaining_secs(now);
    assert!(
        (29..=30).contains(&rem),
        "expected ~30 s lockout, got {rem} s"
    );

    // During lockout, even typing the right password ("1212") must NOT unlock.
    h.press_key(KEY_1);
    h.press_key(KEY_2);
    h.press_key(KEY_1);
    h.press_key(KEY_2);
    h.press_key(KEY_ENTER);
    h.wait_auth_completion();
    assert!(h.state.is_session_locked());

    // After lockout expires (+31 s), submitting the right password unlocks cleanly.
    let future = now + Duration::from_secs(31);
    {
        let ls = h.state.builtin_shell.lock_screen_mut().unwrap();
        assert_eq!(ls.lockout_remaining_secs(future), 0);
        ls.tick(future);
        ls.on_key(0x0031, Some("1"), true, future);
        ls.on_key(0x0032, Some("2"), true, future);
        ls.on_key(0x0031, Some("1"), true, future);
        ls.on_key(0x0032, Some("2"), true, future);
        ls.on_key(0xff0d, None, true, future);
    }
    h.wait_auth_completion();
    assert!(!h.state.is_session_locked());
    assert!(!h.state.builtin_shell.is_locked());
}

/// Alt+Shift with Shift kept down, then the password: its first letter is a capital, the rest is not.
#[test]
fn lock_screen_password_after_a_layout_switch_with_shift_down() {
    const ALT: u32 = 56;
    const SHIFT: u32 = 42;
    const Q: u32 = 16;
    for (switch, first) in [("alt_shift", ALT), ("alt_shift", SHIFT), ("custom", ALT), ("custom", SHIFT)] {
        let mut h = Harness::new("pw-shift", Some("Ййй"), true);
        h.state.wm.input_config.layouts = vec!["us".into(), "ru".into()];
        h.state.wm.input_config.variants = vec![String::new(), String::new()];
        h.state.wm.input_config.switch = switch.into();
        h.state.reload_xkb_keymap();
        h.state.switch_layout_index(0).unwrap();
        h.press_combo(KEY_LEFTMETA, KEY_L);
        assert!(h.state.is_session_locked());
        h.key(first, KeyState::Pressed);
        h.key(if first == ALT { SHIFT } else { ALT }, KeyState::Pressed);
        h.key(ALT, KeyState::Released);
        h.press_key(Q);
        h.key(SHIFT, KeyState::Released);
        h.press_key(Q);
        h.press_key(Q);
        h.press_key(KEY_ENTER);
        h.wait_auth_completion();
        assert!(!h.state.is_session_locked(), "{switch}, {first} first");
    }
}

/// One press of the power button locks and darkens a phone, two quick ones open the camera.
#[test]
fn two_presses_of_the_power_button_ask_for_the_camera() {
    let mut h = Harness::new("power-twice", Some("1212"), true);
    h.state.set_tablet_mode(true);
    let wait = |h: &mut Harness, ms: u64| {
        let end = std::time::Instant::now() + Duration::from_millis(ms);
        while std::time::Instant::now() < end {
            let _ = h.evloop.dispatch(Some(Duration::from_millis(5)), &mut h.state);
        }
    };
    wait(&mut h, 400);
    h.press_key(KEY_POWER);
    h.press_key(KEY_POWER);
    wait(&mut h, 400);
    assert!(!h.state.is_session_locked() && !h.state.builtin_shell.is_power_menu_open());
    // Not quick enough, or once: the screen rests.
    h.press_key(KEY_POWER);
    assert!(!h.state.is_session_locked(), "there is time for the second press");
    wait(&mut h, 400);
    assert!(h.state.is_session_locked());
    let stage = |h: &Harness| h.state.builtin_shell.lock_screen().unwrap().unlock_stage();
    assert!(stage(&h) < 0.5);
    // Behind the lock screen the way in opens first. The first press wakes the screen.
    h.press_key(KEY_POWER);
    h.press_key(KEY_POWER);
    wait(&mut h, 400);
    assert!(h.state.is_session_locked() && stage(&h) > 0.5);
    h.state.unlock_builtin_session();
    // Turned off: the screen rests at once.
    h.state.wm.settings.desktop.power_camera = false;
    wait(&mut h, 400);
    h.press_key(KEY_POWER);
    assert!(h.state.is_session_locked());
}

/// The buttons at the edge of a phone: alone and held, and the power button together with each.
#[test]
fn the_buttons_at_the_edge_work_together() {
    use favor_config::{Hush, Ring};
    const KEY_VOLUME_DOWN: u32 = 114;
    const KEY_VOLUME_UP: u32 = 115;
    let mut h = Harness::new("side-keys", Some("1212"), true);
    h.state.set_tablet_mode(true);
    h.state.wm.settings.audio.system_sounds_enabled = false;
    let wait = |h: &mut Harness, ms: u64| {
        let end = std::time::Instant::now() + Duration::from_millis(ms);
        while std::time::Instant::now() < end {
            let _ = h.evloop.dispatch(Some(Duration::from_millis(5)), &mut h.state);
        }
    };
    let name = h.output.name();
    let volume = |h: &Harness| h.state.builtin_shell.system_status().volume;
    let calm = |h: &Harness| !h.state.is_session_locked() && !h.state.builtin_shell.is_power_menu_open();
    wait(&mut h, 400);
    h.press_key(KEY_VOLUME_DOWN);
    h.press_key(KEY_VOLUME_DOWN);
    h.press_key(KEY_VOLUME_DOWN);
    let low = volume(&h);
    h.press_key(KEY_VOLUME_UP);
    assert_eq!(volume(&h), low + 5.0, "a short press steps at once");
    h.press_key(KEY_VOLUME_DOWN);
    h.key(KEY_VOLUME_UP, KeyState::Pressed);
    wait(&mut h, 700);
    assert!(volume(&h) >= low + 15.0, "it goes on while it is held");
    h.key(KEY_VOLUME_UP, KeyState::Released);
    let was = volume(&h);
    wait(&mut h, 300);
    assert_eq!(volume(&h), was);

    // With the power button, whichever is first: quieter takes a picture.
    for keys in [[KEY_POWER, KEY_VOLUME_DOWN], [KEY_VOLUME_DOWN, KEY_POWER]] {
        assert!(!h.state.screenshots.has_pending_for_output(&name));
        h.key(keys[0], KeyState::Pressed);
        wait(&mut h, 40);
        h.key(keys[1], KeyState::Pressed);
        assert!(h.state.screenshots.has_pending_for_output(&name), "{keys:?}");
        wait(&mut h, 900);
        h.key(keys[0], KeyState::Released);
        h.key(keys[1], KeyState::Released);
        wait(&mut h, 400);
        assert!(calm(&h) && volume(&h) == was, "{keys:?}");
        h.state.screenshots = Default::default();
    }

    // Louder stops the ringing, if that is wanted; otherwise it is a step and the button rests.
    for (hush, ring) in [(Hush::Vibrate, Ring::Vibrate), (Hush::Mute, Ring::Silent)] {
        h.state.wm.settings.audio.ring = Ring::Sound;
        h.state.wm.settings.audio.hush = hush;
        h.key(KEY_VOLUME_UP, KeyState::Pressed);
        h.key(KEY_POWER, KeyState::Pressed);
        assert_eq!(h.state.wm.settings.audio.ring, ring);
        h.key(KEY_POWER, KeyState::Released);
        h.key(KEY_VOLUME_UP, KeyState::Released);
        wait(&mut h, 400);
        assert!(calm(&h) && volume(&h) == was);
    }
    h.state.wm.settings.audio.hush = Hush::Off;
    h.key(KEY_POWER, KeyState::Pressed);
    h.press_key(KEY_VOLUME_UP);
    h.key(KEY_POWER, KeyState::Released);
    wait(&mut h, 400);
    assert!(h.state.is_session_locked() && volume(&h) == was + 5.0);
}

#[test]
fn power_menu_xf86_power_escape_and_all_actions() {
    let mut h = Harness::new("power-menu", Some("1212"), true);
    let recorded = Arc::new(Mutex::new(Vec::<PowerAction>::new()));
    {
        let rec = recorded.clone();
        h.state.builtin_shell.set_power_action_hook(move |act| {
            rec.lock().unwrap().push(act);
        });
    }

    // XF86PowerOff opens PowerMenu; Esc cancels it.
    h.press_key(KEY_POWER);
    assert!(h.state.builtin_shell.is_power_menu_open());
    let geo = h.state.space.output_geometry(&h.output).unwrap();
    let hit = h.state.shell_layer_under(&h.output, geo, (100.0, 100.0).into());
    assert_eq!(hit.map(|(id, _)| id), Some(ShellLayerId::PowerMenu));

    h.press_key(KEY_ESC);
    assert!(!h.state.builtin_shell.is_power_menu_open());

    // Clicking empty backdrop cancels PowerMenu.
    h.press_key(KEY_POWER);
    assert!(h.state.builtin_shell.is_power_menu_open());
    h.click(24.0, 24.0);
    assert!(!h.state.builtin_shell.is_power_menu_open());

    // Sleep must lock the screen BEFORE suspending.
    h.press_key(KEY_POWER);
    assert!(h.state.builtin_shell.is_power_menu_open());
    h.state
        .builtin_shell
        .power_menu()
        .unwrap()
        .invoke_action(PowerAction::Sleep);
    h.state.drain_shell_actions();
    assert!(!h.state.builtin_shell.is_power_menu_open());
    assert!(
        h.state.is_session_locked(),
        "Sleep must lock the built-in LockScreen first"
    );

    // XF86PowerOff also opens PowerMenu on top of LockScreen; Esc returns to LockScreen.
    h.press_key(KEY_POWER);
    assert!(h.state.builtin_shell.is_power_menu_open());
    assert!(h.state.is_session_locked());
    h.press_key(KEY_ESC);
    assert!(!h.state.builtin_shell.is_power_menu_open());
    assert!(h.state.is_session_locked());

    // Unlock and test Lock, Logout, Restart, Shutdown callbacks.
    h.state.unlock_builtin_session();
    assert!(!h.state.is_session_locked());

    for act in [
        PowerAction::Lock,
        PowerAction::Logout,
        PowerAction::Restart,
        PowerAction::Shutdown,
    ] {
        if h.state.is_session_locked() {
            h.state.unlock_builtin_session();
        }
        h.state.open_power_menu();
        h.state
            .builtin_shell
            .power_menu()
            .unwrap()
            .invoke_action(act);
        h.state.drain_shell_actions();
        assert!(!h.state.builtin_shell.is_power_menu_open());
    }

    let got = recorded.lock().unwrap().clone();
    assert!(got.contains(&PowerAction::Sleep));
    assert!(got.contains(&PowerAction::Lock));
    assert!(got.contains(&PowerAction::Logout));
    assert!(got.contains(&PowerAction::Restart));
    assert!(got.contains(&PowerAction::Shutdown));
}

/// "Lockdown" of the power menu in touch mode: nothing of the person's on the locked screen.
#[test]
fn lockdown_hides_the_notes_until_the_password() {
    let mut h = Harness::new("lockdown", Some("1212"), true);
    h.state.set_tablet_mode(true);
    h.state.wm.settings.notifications.lock_screen = favor_config::LockNotes::Full;
    let down = |h: &Harness| h.state.builtin_shell.lock_screen().unwrap().is_locked_down();
    let notes = |h: &Harness| h.state.builtin_shell.lock_screen().unwrap().shown_notes().len();
    h.state.lock_builtin_session();
    h.state.missed_call("+380440000002".into(), Some("Anna".into()), 1_765_090_801);
    assert!(notes(&h) == 1 && !down(&h));
    h.state.open_power_menu();
    h.state.builtin_shell.power_menu().unwrap().invoke_action(PowerAction::Lockdown);
    h.state.drain_shell_actions();
    assert!(h.state.is_session_locked() && down(&h) && notes(&h) == 0);
    h.state.missed_call("+380440000003".into(), None, 1_765_090_802);
    h.state.lock_builtin_session();
    assert!(down(&h) && notes(&h) == 0);
    h.state.unlock_builtin_session();
    h.state.lock_builtin_session();
    assert!(!down(&h));
}

#[test]
fn idle_timers_auto_lock_and_dpms_screen_off_work_together() {
    let mut h = Harness::new("idle-timers", Some("1212"), true);
    h.state.wm.settings.session.lock_after_min = 5;
    h.state.wm.settings.session.screen_off_min = 10;
    let handle = h.state.handle.clone();
    h.state.idle.set_lock_after_minutes(5, &handle, false);
    h.state.idle.set_screen_off_minutes(10, &handle);

    assert!(h.state.idle.has_lock_timer());
    assert!(h.state.idle.has_screen_off_timer());
    assert!(!h.state.is_session_locked());
    assert!(!h.state.idle.is_screen_off());

    // Idle auto-lock triggers built-in LockScreen while DPMS timer remains armed.
    h.state.trigger_idle_lock();
    assert!(h.state.is_session_locked());
    assert!(!h.state.idle.is_screen_off());
    assert!(h.state.idle.has_screen_off_timer());

    // Idle screen-off turns outputs off via DPMS even while locked.
    h.state.trigger_idle_screen_off();
    assert!(h.state.idle.is_screen_off());
    assert!(h.state.is_session_locked());

    // User activity wakes DPMS back up without unlocking the session.
    h.state.notify_user_activity();
    assert!(!h.state.idle.is_screen_off());
    assert!(h.state.is_session_locked());
}

/// The mode is a setting: a restart, the lock screen and lost graphics leave it as it was.
#[test]
fn tablet_mode_stays_after_a_restart_and_behind_the_lock_screen() {
    let tmp_root = std::env::temp_dir().join(format!("favor-comp-lock-test-tablet-{}", std::process::id()));
    let evloop = EventLoop::<FavorState<HeadlessBackend>>::try_new().expect("evloop");
    let start = |on: bool| {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(tmp_root.join("system")).expect("create system dir");
        let mut saved = favor_config::Settings::default();
        saved.desktop.tablet_mode = on;
        saved.desktop.gestures_shown = true;
        saved.appearance.animations = false;
        saved.dock.icon_size = 48;
        saved.dock.visibility = favor_config::DockVisibility::AutoHide;
        saved.save(&tmp_root).expect("save settings");
        std::env::set_var("FAVOR_ROOT", &tmp_root);
        let display = Display::<FavorState<HeadlessBackend>>::new().expect("display");
        FavorState::init_headless(display, evloop.handle(), HeadlessBackend, BackendKind::Pixman)
    };
    let state = start(false);
    assert!(!state.tablet_mode.is_on());
    drop(state);

    let mut state = start(true);
    assert!(state.tablet_mode.is_on(), "on before anything changes the settings");
    let output = Output::new(
        OUTPUT_NAME.to_string(),
        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "FavorOS".into(), model: "Headless".into() },
    );
    let mode = OutputMode { size: (PHYS_W, PHYS_H).into(), refresh: 60_000 };
    output.change_current_state(Some(mode), Some(Transform::Normal), Some(OutputScale::Integer(1)), Some((0, 0).into()));
    state.space.map_output(&output, (0, 0));
    let mut renderer = PixmanRenderer::new().expect("pixman");
    let large = favor_config::Settings::tablet_dock_icon(48);
    // Twice: at the start, and when the graphics are lost and every part is made again.
    for _ in 0..2 {
        state.builtin_shell = favor_comp::builtin_shell::BuiltinShell::new_enabled();
        state.prepare_shell_render(&output, &mut renderer);
        let dock = state.builtin_shell.dock().expect("dock");
        assert_eq!(dock.icon_size(), large, "the dock is made for a finger");
        assert_eq!(dock.visibility(), favor_config::DockVisibility::Intelligent);
        state.lock_builtin_session();
        assert!(state.is_session_locked());
        state.prepare_shell_render(&output, &mut renderer);
        state.unlock_builtin_session();
        state.prepare_shell_render(&output, &mut renderer);
        assert!(!state.is_session_locked() && state.tablet_mode.is_on());
        assert_eq!(state.builtin_shell.dock().expect("dock").icon_size(), large);
    }
    let _ = std::fs::remove_dir_all(&tmp_root);
}
