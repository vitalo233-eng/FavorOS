use std::{
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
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
    display::{DisplayMode, OutputInfo},
    frame_stats::BackendKind,
    render::{capture_targets_for_output, output_elements, output_elements_for_capture},
    screenshot::{RecordTarget, ScreenshotRenderer},
    state::{Backend, FavorState},
};
use favor_record::StopReason;

const OUTPUT_NAME: &str = "Virtual-1";
const BTN_LEFT: u32 = 0x110;
const KEY_ESC: u32 = 1;
const KEY_R: u32 = 19;
const KEY_ENTER: u32 = 28;
const KEY_LEFTCTRL: u32 = 29;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_LEFTALT: u32 = 56;
const KEY_PRINT: u32 = 99;
const KEY_DOWN: u32 = 108;

/// Guards process-wide `HOME` / `FAVOR_ROOT` / `XDG_CONFIG_HOME` mutations across parallel tests.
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
        matches!(capability, DeviceCapability::Pointer | DeviceCapability::Keyboard)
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
    home_dir: PathBuf,
}

impl Harness {
    fn new(name: &str, phys_w: i32, phys_h: i32, scale: f64, animations: bool) -> Self {
        let tmp_root = std::env::temp_dir().join(format!(
            "favor-comp-shot-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);
        let home_dir = tmp_root.join("home");
        let xdg_cfg = home_dir.join(".config");
        std::fs::create_dir_all(tmp_root.join("system")).expect("create system dir");
        std::fs::create_dir_all(&xdg_cfg).expect("create xdg config dir");
        std::env::set_var("FAVOR_ROOT", &tmp_root);
        std::env::set_var("HOME", &home_dir);
        std::env::set_var("XDG_CONFIG_HOME", &xdg_cfg);

        let evloop = EventLoop::<FavorState<HeadlessBackend>>::try_new().expect("evloop");
        let display = Display::<FavorState<HeadlessBackend>>::new().expect("display");
        let mut state = FavorState::init_headless(
            display,
            evloop.handle(),
            HeadlessBackend,
            BackendKind::Pixman,
        );
        state.wm.settings.appearance.animations = animations;
        state.wm.settings.locale.language = "ru".to_string();

        let mode = OutputMode {
            size: (phys_w, phys_h).into(),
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
            Some(OutputScale::Fractional(scale)),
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
                width: phys_w as u32,
                height: phys_h as u32,
                refresh_mhz: 60_000,
                preferred: true,
            }),
            modes: vec![DisplayMode {
                width: phys_w as u32,
                height: phys_h as u32,
                refresh_mhz: 60_000,
                preferred: true,
            }],
            scale,
            transform: "normal".to_string(),
            position: (0, 0),
            explicit_position: None,
            vrr_capable: false,
            vrr: false,
        });
        let logical_w = (f64::from(phys_w) / scale).round().max(1.0) as u32;
        state
            .enable_headless_shell(logical_w, scale as f32)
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
            home_dir,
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

    /// Runs the capture pipeline for pending screenshot targets on `OUTPUT_NAME` and completes
    /// them (flash, clipboard copy, notification banner).
    fn execute_pending_screenshots(&mut self) -> Vec<favor_comp::screenshot::CaptureResult> {
        self.state.prepare_shell_render(&self.output, &mut self.renderer);
        let targets = self.state.screenshots.targets_for_output(OUTPUT_NAME);
        if targets.is_empty() {
            return Vec::new();
        }
        let primary = self.state.shell_primary_output_name();
        let (elements, clear_color) = output_elements_for_capture(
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
        let results = capture_targets_for_output(
            &mut self.renderer,
            &self.output,
            &self.state.space,
            &self.state.wm,
            &self.state.session_lock,
            &self.state.builtin_shell,
            primary.as_deref(),
            &mut self.state.background,
            &mut self.state.shader_cache,
            false,
            &elements,
            clear_color,
            &targets,
        );
        self.state.complete_screenshot_output(OUTPUT_NAME, &results);
        assert!(!self.state.screenshots.has_pending_for_output(OUTPUT_NAME), "it is not taken a second time");
        // The file is written meanwhile; the desktop hears of it.
        for _ in 0..500 {
            if !self.state.screenshots.has_any_pending() {
                break;
            }
            self.evloop.dispatch(Some(Duration::from_millis(10)), &mut self.state).expect("dispatch");
        }
        assert!(!self.state.screenshots.has_any_pending());
        results
    }

    fn move_pointer(&mut self, x: f64, y: f64) {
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
    }

    fn drag_left(&mut self, x0: f64, y0: f64, x1: f64, y1: f64) {
        self.move_pointer(x0, y0);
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
        self.move_pointer((x0 + x1) * 0.5, (y0 + y1) * 0.5);
        self.move_pointer(x1, y1);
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

    fn key_down(&mut self, code: u32) {
        self.time_ms += 16;
        self.state.process_input_event_windowed::<MockInputBackend>(
            InputEvent::Keyboard {
                event: MockKey {
                    code,
                    state: KeyState::Pressed,
                    time_us: self.time_ms * 1000,
                },
            },
            OUTPUT_NAME,
        );
    }

    fn key_up(&mut self, code: u32) {
        self.time_ms += 16;
        self.state.process_input_event_windowed::<MockInputBackend>(
            InputEvent::Keyboard {
                event: MockKey {
                    code,
                    state: KeyState::Released,
                    time_us: self.time_ms * 1000,
                },
            },
            OUTPUT_NAME,
        );
    }

    fn press_key(&mut self, code: u32) {
        self.key_down(code);
        self.key_up(code);
        self.render_frame();
    }

    fn press_combo(&mut self, mods: &[u32], key: u32) {
        for &m in mods {
            self.key_down(m);
        }
        self.key_down(key);
        self.key_up(key);
        for &m in mods.iter().rev() {
            self.key_up(m);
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
fn screenshot_ui_region_capture_at_fractional_scale_saves_png_clipboard_flash_and_banner() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Physical 1600x900 at 1.25x fractional scale => logical 1280x720.
    let mut h = Harness::new("region-125", 1600, 900, 1.25, true);

    assert!(!h.state.builtin_shell.is_screenshot_ui_open());
    assert!(!h.state.builtin_shell.clipboard_has_png());

    // Print opens the interactive Screenshot UI overlay.
    h.press_key(KEY_PRINT);
    assert!(
        h.state.builtin_shell.is_screenshot_ui_open(),
        "Print must open Screenshot UI"
    );

    // Drag a new region (100, 80) -> (500, 380) => logical 400x300.
    h.drag_left(100.0, 80.0, 500.0, 380.0);

    // Enter confirms capture.
    h.press_key(KEY_ENTER);
    assert!(
        !h.state.builtin_shell.is_screenshot_ui_open(),
        "Screenshot UI must close immediately before capture"
    );
    assert_eq!(
        h.state.wm.settings.screenshot.last_region,
        Some([100, 80, 400, 300]),
        "last selected region must be persisted"
    );
    assert!(
        h.state.screenshots.has_pending_for_output(OUTPUT_NAME),
        "capture request must be queued for the output"
    );

    // Execute compositor capture pass (excluding Screenshot UI and flash).
    let results = h.execute_pending_screenshots();
    assert_eq!(results.len(), 1);
    let (ref saved_path, ref res) = results[0];
    assert!(res.is_ok(), "capture failed: {res:?}");
    assert!(saved_path.exists(), "PNG file must exist on disk");

    // Verify localized directory and GNOME-style Russian filename.
    let expected_dir = h.home_dir.join("Изображения").join("Снимки экрана");
    assert_eq!(saved_path.parent(), Some(expected_dir.as_path()));
    let fname = saved_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    assert!(
        fname.starts_with("Снимок экрана от ") && fname.ends_with(".png"),
        "unexpected screenshot filename: {fname}"
    );

    // Verify exact physical dimensions: 400 * 1.25 = 500, 300 * 1.25 = 375.
    let img = image::open(saved_path).expect("decode saved PNG");
    assert_eq!(img.width(), 500);
    assert_eq!(img.height(), 375);

    // Verify capture flash started and finishes after 150 ms.
    assert!(
        h.state.builtin_shell.is_screenshot_flash_active(),
        "capture flash should start when animations are enabled"
    );
    let now: Duration = h.state.clock.now().into();
    h.state
        .shell_tick_animations_at(now + Duration::from_millis(200));
    assert!(
        !h.state.builtin_shell.is_screenshot_flash_active(),
        "capture flash must complete after ~120 ms"
    );

    // Verify Wayland clipboard selection has image/png bytes.
    assert!(
        h.state.builtin_shell.clipboard_has_png(),
        "clipboard must contain image/png after capture"
    );

    // Verify localized notification banner with thumbnail and Open / Edit / Show in folder / Copy actions.
    assert!(h.state.builtin_shell.has_visible_banners());
    let history = h.state.builtin_shell.notification_history();
    assert_eq!(history.items().len(), 1);
    let note = &history.items()[0];
    assert_eq!(note.summary, "Снимок экрана сохранён");
    assert_eq!(note.icon, saved_path.to_string_lossy());
    let action_keys: Vec<&str> = note.actions.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(action_keys, vec!["open", "edit", "folder", "copy"]);
}

#[test]
fn shortcuts_shift_print_escape_and_record_toggle_work() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new("shortcuts", 1280, 720, 1.0, false);

    // Print opens UI, Esc cancels without queuing any capture.
    h.press_key(KEY_PRINT);
    assert!(h.state.builtin_shell.is_screenshot_ui_open());
    h.press_key(KEY_ESC);
    assert!(!h.state.builtin_shell.is_screenshot_ui_open());
    assert!(!h.state.screenshots.has_any_pending());

    // Shift+Print captures full screen immediately without opening the Screenshot UI.
    h.press_combo(&[KEY_LEFTSHIFT], KEY_PRINT);
    assert!(!h.state.builtin_shell.is_screenshot_ui_open());
    assert!(h.state.screenshots.has_pending_for_output(OUTPUT_NAME));
    let results = h.execute_pending_screenshots();
    assert_eq!(results.len(), 1);
    let (ref full_path, ref res) = results[0];
    assert!(res.is_ok(), "full-screen capture failed: {res:?}");
    let img = image::open(full_path).expect("decode full PNG");
    assert_eq!((img.width(), img.height()), (1280, 720));
    assert!(h.state.builtin_shell.clipboard_has_png());
    // Animations disabled => flash must not activate.
    assert!(!h.state.builtin_shell.is_screenshot_flash_active());

    // Ctrl+Shift+Alt+R starts screen recording and updates TopBar indicator; pressing again stops it.
    assert!(!h.state.recording.is_active());
    h.press_combo(&[KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_LEFTALT], KEY_R);
    assert!(
        h.state.recording.is_active(),
        "Ctrl+Shift+Alt+R must start screen recording"
    );

    h.press_combo(&[KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_LEFTALT], KEY_R);
    assert!(
        !h.state.recording.is_active(),
        "second Ctrl+Shift+Alt+R must stop screen recording"
    );
}

/// Two monitors: the overlay opens on the one with the pointer, a click on the other or an arrow
/// key moves it there, and the capture is of the monitor it is on.
#[test]
fn overlay_moves_between_monitors_and_captures_the_one_it_is_on() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new("two-monitors", 1280, 720, 1.0, false);
    let second = Output::new(
        "Virtual-2".to_string(),
        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "FavorOS".into(), model: "Headless".into() },
    );
    let mode = OutputMode { size: (1920, 1080).into(), refresh: 60_000 };
    second.change_current_state(Some(mode), Some(Transform::Normal), Some(OutputScale::Integer(1)), Some((1280, 0).into()));
    h.state.space.map_output(&second, (1280, 0));

    let size = |h: &Harness| h.state.builtin_shell.screenshot_ui().expect("overlay").physical_size();
    h.move_pointer(100.0, 100.0);
    h.press_key(KEY_PRINT);
    assert_eq!(h.state.builtin_shell.screenshot_geo().loc.x, 0);
    assert_eq!(size(&h), (1280, 720));

    h.state.select_screenshot_output_at((2000.0, 500.0).into());
    h.render_frame();
    assert_eq!(h.state.builtin_shell.screenshot_geo().loc.x, 1280);
    assert_eq!(size(&h), (1920, 1080));
    let under = |h: &Harness, x: f64| h.state.surface_under((x, 300.0).into()).map(|(_, origin)| origin.x);
    assert_eq!(under(&h, 2000.0), Some(1280.0));
    assert_eq!(under(&h, 200.0), None);

    h.press_key(KEY_ENTER);
    assert!(h.state.screenshots.has_pending_for_output("Virtual-2"));
    assert!(!h.state.screenshots.has_pending_for_output(OUTPUT_NAME));

    h.press_key(KEY_PRINT);
    assert_eq!(h.state.builtin_shell.screenshot_geo().loc.x, 0);
    h.press_key(KEY_DOWN);
    assert_eq!(h.state.builtin_shell.screenshot_geo().loc.x, 1280);
    // The monitor the overlay is on was unplugged.
    h.state.space.unmap_output(&second);
    h.state.refresh_desktop_screens();
    assert_eq!(h.state.builtin_shell.screenshot_geo().loc.x, 0);
    assert_eq!(size(&h), (1280, 720));
}

/// Three layouts and Alt+Shift: taps while Alt is held go on through the layouts, the next
/// switch after letting go returns to the layout used before (GNOME).
#[test]
fn layout_shortcut_returns_to_the_previous_layout() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new("layouts", 1280, 720, 1.0, false);
    h.state.wm.input_config.layouts = vec!["us".into(), "ru".into(), "ua".into()];
    h.state.wm.input_config.switch = "alt_shift".into();
    h.state.reload_xkb_keymap();
    let _ = h.state.switch_layout_index(0);
    let layout = |h: &Harness| h.state.active_layout_index;

    h.press_combo(&[KEY_LEFTALT], KEY_LEFTSHIFT);
    assert_eq!(layout(&h), 1, "one tap: the next layout");
    h.press_combo(&[KEY_LEFTALT], KEY_LEFTSHIFT);
    assert_eq!(layout(&h), 0, "a new tap after letting go: back to the previous one");

    // Alt held, Shift tapped twice: on to the third layout.
    h.key_down(KEY_LEFTALT);
    h.key_down(KEY_LEFTSHIFT);
    h.key_up(KEY_LEFTSHIFT);
    h.key_down(KEY_LEFTSHIFT);
    h.key_up(KEY_LEFTSHIFT);
    h.key_up(KEY_LEFTALT);
    assert_eq!(layout(&h), 2);
    h.press_combo(&[KEY_LEFTALT], KEY_LEFTSHIFT);
    assert_eq!(layout(&h), 0, "back to the layout used before the third");
    h.press_combo(&[KEY_LEFTALT], KEY_LEFTSHIFT);
    assert_eq!(layout(&h), 2);
}

#[test]
fn screen_recording_end_to_end_produces_valid_h264_mp4_and_notification() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new("record-e2e", 640, 360, 1.0, false);
    h.state.wm.settings.screenshot.record_fps = 30;

    // Start recording the headless output through the real compositor recording API.
    h.state
        .start_screen_recording(
            RecordTarget::Output {
                output_name: OUTPUT_NAME.to_string(),
                crop: None,
            },
            false,
            None,
        )
        .expect("start screen recording");
    assert!(h.state.recording.is_active());
    assert!(h.state.recording.is_active_for_output(OUTPUT_NAME));

    // Render and submit 36 frames (~1.2 s at 30 fps) through the compositor renderer.
    let frame_step = Duration::from_nanos(1_000_000_000 / 30);
    let primary = h.state.shell_primary_output_name();
    let (elements, clear_color) = output_elements_for_capture(
        &h.output,
        &h.state.space,
        &h.state.wm,
        &h.state.session_lock,
        &h.state.builtin_shell,
        primary.as_deref(),
        std::iter::empty(),
        &mut h.state.background,
        &mut h.state.shader_cache,
        &mut h.renderer,
        false,
    );
    let (cap_w, cap_h, base_rgba) = h
        .renderer
        .capture_output_rgba(&h.output, &elements, clear_color)
        .expect("capture base frame");
    assert_eq!((cap_w, cap_h), (640, 360));

    let mut accepted = 0u32;
    for i in 0..36u32 {
        let mut frame_rgba = base_rgba.clone();
        // Paint a moving colored bar across the captured compositor buffer so H.264 encodes
        // non-trivial motion over time.
        let bar_x = ((i * 12) % (cap_w - 40)) as usize;
        for y in 40..100usize {
            let row = y * (cap_w as usize) * 4;
            for x in bar_x..(bar_x + 40) {
                let idx = row + x * 4;
                frame_rgba[idx] = ((i * 7) % 255) as u8;
                frame_rgba[idx + 1] = 180;
                frame_rgba[idx + 2] = 240;
                frame_rgba[idx + 3] = 255;
            }
        }
        let ts = frame_step * i;
        // Pace lightly so the bounded queue (capacity 8) never drops frames in the test.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !h.state.recording.submit_rgba_at(cap_w, cap_h, frame_rgba.clone(), ts) {
            if Instant::now() >= deadline {
                panic!("encoder worker stalled while accepting frame {i}");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        accepted += 1;
    }
    assert_eq!(accepted, 36);

    // Stop recording and verify the finalized MP4 file and completion notification.
    let summary = h
        .state
        .stop_screen_recording()
        .expect("expected RecordingSummary");
    assert!(!h.state.recording.is_active());
    assert_eq!(summary.reason, StopReason::UserRequested);
    assert!(
        summary.frames_written >= 30,
        "expected >= 30 encoded frames, got {}",
        summary.frames_written
    );
    assert!(summary.path.exists(), "MP4 file must exist on disk");

    // Verify localized Russian recordings path & filename.
    let expected_dir = h.home_dir.join("Видео").join("Записи экрана");
    assert_eq!(summary.path.parent(), Some(expected_dir.as_path()));
    let fname = summary
        .path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    assert!(
        fname.starts_with("Запись экрана от ") && fname.ends_with(".mp4"),
        "unexpected recording filename: {fname}"
    );

    // Inspect MP4 structure via mp4 reader helper: valid avc1 track, duration, sample count.
    let info = favor_record::inspect_mp4_file(&summary.path).expect("valid MP4 container");
    assert_eq!(info.codec_box, "avc1");
    assert_eq!((info.width, info.height), (640, 360));
    assert!(
        info.sample_count >= 30,
        "expected >= 30 MP4 samples, got {}",
        info.sample_count
    );
    assert!(
        info.duration >= Duration::from_millis(900),
        "expected >= 900 ms MP4 duration, got {:?}",
        info.duration
    );
    assert!(
        info.first_sample_is_sync,
        "first MP4 sample must be an IDR keyframe"
    );

    // Verify completion notification banner & history entry.
    assert!(h.state.builtin_shell.has_visible_banners());
    let history = h.state.builtin_shell.notification_history();
    assert_eq!(history.items().len(), 1);
    let note = &history.items()[0];
    assert_eq!(note.summary, "Запись экрана сохранена");
    let action_keys: Vec<&str> = note.actions.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(action_keys, vec!["open", "folder"]);
}

/// Touch mode: the tile opens the bar, "Start" counts three seconds, the recording goes with what
/// was chosen, the chip opens the bar again and "Stop" ends it.
#[test]
fn under_a_finger_a_recording_is_chosen_counted_down_and_ended() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new("record-panel", 412, 916, 1.0, false);
    h.state.wm.settings.desktop.tablet_mode = true;
    h.state.on_shell_settings_changed();
    let frames = |h: &mut Harness, ms: u64| {
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until {
            h.evloop.dispatch(Some(Duration::from_millis(5)), &mut h.state).expect("dispatch");
            h.render_frame();
        }
    };
    let press = |h: &mut Harness, x: f64, y: f64| {
        h.drag_left(x, y, x, y);
        frames(h, 60);
    };
    frames(&mut h, 60);
    h.state.record_tile_pressed();
    frames(&mut h, 60);
    assert!(h.state.builtin_shell.is_record_panel_open() && !h.state.recording.is_active());
    // Beside the bar: away with it.
    press(&mut h, 200.0, 800.0);
    assert!(!h.state.builtin_shell.is_record_panel_open());

    h.state.record_tile_pressed();
    frames(&mut h, 60);
    // "Show touches", the third switch.
    press(&mut h, 200.0, 42.0 + 68.0 + 12.0 + 80.0 + 128.0 + 32.0);
    press(&mut h, 240.0, 74.0);
    assert!(!h.state.builtin_shell.is_record_panel_open() && !h.state.recording.is_active());
    // The tile takes it back while it is counted down.
    h.state.record_tile_pressed();
    frames(&mut h, 3200);
    assert!(!h.state.recording.is_active() && !h.state.builtin_shell.is_record_panel_open());

    h.state.record_tile_pressed();
    frames(&mut h, 60);
    press(&mut h, 200.0, 42.0 + 68.0 + 12.0 + 80.0 + 128.0 + 32.0);
    press(&mut h, 240.0, 74.0);
    frames(&mut h, 2400);
    assert!(!h.state.recording.is_active());
    frames(&mut h, 800);
    assert!(h.state.recording.is_active(), "it did not begin");
    assert!(h.state.wm.spots.wanted, "no touches");

    // The chip leads back to the bar, now with "Stop".
    h.state.record_chip_pressed();
    frames(&mut h, 60);
    assert!(h.state.builtin_shell.is_record_panel_open() && h.state.recording.is_active());
    press(&mut h, 270.0, 74.0);
    assert!(!h.state.recording.is_active() && !h.state.wm.spots.wanted && !h.state.builtin_shell.is_record_panel_open());
}

/// With a mouse a click on the tile records at once; the right button asks what to record first.
#[test]
fn with_a_mouse_the_right_button_asks_what_to_record() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = Harness::new("record-mouse", 1280, 800, 1.0, false);
    let frames = |h: &mut Harness, ms: u64| {
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until {
            h.evloop.dispatch(Some(Duration::from_millis(5)), &mut h.state).expect("dispatch");
            h.render_frame();
        }
    };
    frames(&mut h, 60);
    h.state.record_tile_held();
    frames(&mut h, 60);
    assert!(h.state.builtin_shell.is_record_panel_open() && !h.state.recording.is_active());
    // Beside it: away with it.
    h.drag_left(100.0, 700.0, 100.0, 700.0);
    frames(&mut h, 60);
    assert!(!h.state.builtin_shell.is_record_panel_open() && !h.state.recording.is_active());
    h.state.record_tile_pressed();
    frames(&mut h, 60);
    assert!(h.state.recording.is_active() && !h.state.builtin_shell.is_record_panel_open());
    h.state.record_tile_pressed();
    frames(&mut h, 60);
    assert!(!h.state.recording.is_active());
}
