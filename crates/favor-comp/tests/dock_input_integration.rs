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
            TouchDownEvent, TouchEvent, TouchMotionEvent, TouchSlot, TouchUpEvent, UnusedEvent,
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
    focus::PointerFocusTarget,
    frame_stats::BackendKind,
    render::output_elements,
    state::{Backend, FavorState},
};
use favor_config::DockPosition;

const OUTPUT_NAME: &str = "Virtual-1";
const PHYS_W: i32 = 1600;
const PHYS_H: i32 = 1000;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const KEY_ESC: u32 = 1;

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
        String::from("mock-pointer")
    }
    fn name(&self) -> String {
        String::from("Mock Pointer")
    }
    fn has_capability(&self, capability: DeviceCapability) -> bool {
        capability == DeviceCapability::Pointer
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
    evdev_code: u32,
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
        Keycode::new(self.evdev_code + 8)
    }
    fn state(&self) -> KeyState {
        self.state
    }
    fn count(&self) -> u32 {
        1
    }
}

struct MockTouch(MockAbsMotion);

impl Event<MockInputBackend> for MockTouch {
    fn time(&self) -> u64 {
        self.0.time_us
    }
    fn device(&self) -> MockDevice {
        MockDevice
    }
}

impl AbsolutePositionEvent<MockInputBackend> for MockTouch {
    fn x(&self) -> f64 {
        self.0.x
    }
    fn y(&self) -> f64 {
        self.0.y
    }
    fn x_transformed(&self, _width: i32) -> f64 {
        self.0.x
    }
    fn y_transformed(&self, _height: i32) -> f64 {
        self.0.y
    }
}

impl TouchEvent<MockInputBackend> for MockTouch {
    fn slot(&self) -> TouchSlot {
        Some(0).into()
    }
}

impl TouchDownEvent<MockInputBackend> for MockTouch {}
impl TouchMotionEvent<MockInputBackend> for MockTouch {}
impl TouchUpEvent<MockInputBackend> for MockTouch {}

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
    type TouchDownEvent = MockTouch;
    type TouchUpEvent = MockTouch;
    type TouchMotionEvent = MockTouch;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

type LaunchedCommands = Arc<Mutex<Vec<Vec<String>>>>;

fn setup_compositor(
    phys_w: i32,
    phys_h: i32,
    scale: f64,
    animations: bool,
) -> (
    EventLoop<'static, FavorState<HeadlessBackend>>,
    FavorState<HeadlessBackend>,
    Output,
    LaunchedCommands,
) {
    let event_loop = EventLoop::try_new().expect("create event loop");
    let display = Display::new().expect("create Wayland display");
    let mut state = FavorState::init_headless(
        display,
        event_loop.handle(),
        HeadlessBackend,
        BackendKind::Pixman,
    );
    state.wm.settings.appearance.animations = animations;

    let output = Output::new(
        OUTPUT_NAME.to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "FavorOS".into(),
            model: "Headless".into(),
        },
    );
    let mode = OutputMode {
        size: (phys_w, phys_h).into(),
        refresh: 60_000,
    };
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        Some(OutputScale::Fractional(scale)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));

    let disp_mode = DisplayMode {
        width: phys_w as u32,
        height: phys_h as u32,
        refresh_mhz: 60_000,
        preferred: true,
    };
    state.display_state.upsert(OutputInfo {
        name: OUTPUT_NAME.to_string(),
        make: "FavorOS".to_string(),
        model: "Headless".to_string(),
        physical_mm: (0, 0),
        enabled: true,
        primary: true,
        current: Some(disp_mode),
        modes: vec![disp_mode],
        scale,
        transform: "normal".to_string(),
        position: (0, 0),
        explicit_position: None,
        vrr_capable: false,
        vrr: false,
    });

    let logical_w = state
        .space
        .output_geometry(&output)
        .expect("output geometry")
        .size
        .w as u32;
    state
        .enable_headless_shell(logical_w, scale as f32)
        .expect("enable headless built-in shell");

    let launched = Arc::new(Mutex::new(Vec::new()));
    let captured = launched.clone();
    state.builtin_shell.set_command_launcher(move |argv| {
        captured
            .lock()
            .expect("lock launched commands")
            .push(argv.to_vec());
    });

    (event_loop, state, output, launched)
}

fn inject_pointer_motion(state: &mut FavorState<HeadlessBackend>, x: f64, y: f64, time_ms: u64) {
    state.process_input_event_windowed::<MockInputBackend>(
        InputEvent::PointerMotionAbsolute {
            event: MockAbsMotion {
                x,
                y,
                time_us: time_ms * 1000,
            },
        },
        OUTPUT_NAME,
    );
}

fn inject_pointer_button(
    state: &mut FavorState<HeadlessBackend>,
    button: u32,
    pressed: bool,
    time_ms: u64,
) {
    state.process_input_event_windowed::<MockInputBackend>(
        InputEvent::PointerButton {
            event: MockButton {
                code: button,
                state: if pressed {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                },
                time_us: time_ms * 1000,
            },
        },
        OUTPUT_NAME,
    );
}

fn inject_key(state: &mut FavorState<HeadlessBackend>, evdev_code: u32, pressed: bool, time_ms: u64) {
    state.process_input_event_windowed::<MockInputBackend>(
        InputEvent::Keyboard {
            event: MockKey {
                evdev_code,
                state: if pressed {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                },
                time_us: time_ms * 1000,
            },
        },
        OUTPUT_NAME,
    );
}

/// One finger, with the time that passes; the desktop's clock runs along.
struct OneFinger<'a> {
    state: &'a mut FavorState<HeadlessBackend>,
    output: Output,
    pixman: PixmanRenderer,
    ms: u64,
}

impl OneFinger<'_> {
    fn touch(&self, x: f64, y: f64) -> MockTouch {
        MockTouch(MockAbsMotion { x, y, time_us: self.ms * 1000 })
    }

    fn down(&mut self, x: f64, y: f64) {
        let event = self.touch(x, y);
        self.state.process_input_event_windowed::<MockInputBackend>(InputEvent::TouchDown { event }, OUTPUT_NAME);
    }

    fn moves(&mut self, x: f64, y: f64) {
        self.waits(8);
        let event = self.touch(x, y);
        self.state.process_input_event_windowed::<MockInputBackend>(InputEvent::TouchMotion { event }, OUTPUT_NAME);
    }

    fn up(&mut self) {
        let event = self.touch(0.0, 0.0);
        self.state.process_input_event_windowed::<MockInputBackend>(InputEvent::TouchUp { event }, OUTPUT_NAME);
    }

    fn waits(&mut self, ms: u64) {
        for _ in 0..ms.div_ceil(8) {
            self.ms += 8;
            self.state.advance_animations_for_output(Duration::from_millis(self.ms), &self.output);
            self.state.prepare_shell_render(&self.output, &mut self.pixman);
        }
    }
}

/// Computes global logical coordinates for the center of dock item `idx` (at rest) and a matching
/// screen-edge coordinate (Fitts's law).
fn dock_item_points(
    state: &FavorState<HeadlessBackend>,
    pos: DockPosition,
    idx: usize,
) -> ((f64, f64), (f64, f64)) {
    let dock = state.builtin_shell.dock().expect("dock initialized");
    let wr = dock.window_rect();
    let count = dock.items().len().max(1) as f32;
    let icon = state.wm.settings.dock.icon_size.clamp(32, 72) as f32;
    let gap = 10.0_f32;
    let pad = 10.0_f32;
    let edge_margin = 10.0_f32;
    let base_span = count * icon + (count - 1.0) * gap;
    let slot_center = idx as f32 * (icon + gap) + icon * 0.5;

    match pos {
        DockPosition::Bottom => {
            let x = (wr.x + (wr.w - base_span) * 0.5 + slot_center) as f64;
            let y_mid = (wr.y + wr.h - edge_margin - pad - 6.0 - icon * 0.5) as f64;
            let y_edge = (wr.y + wr.h - 0.3) as f64;
            ((x, y_mid), (x, y_edge))
        }
        DockPosition::Left => {
            let y = (wr.y + (wr.h - base_span) * 0.5 + slot_center) as f64;
            let x_mid = (wr.x + edge_margin + pad + 6.0 + icon * 0.5) as f64;
            let x_edge = (wr.x + 0.3) as f64;
            ((x_mid, y), (x_edge, y))
        }
        DockPosition::Right => {
            let y = (wr.y + (wr.h - base_span) * 0.5 + slot_center) as f64;
            let x_mid = (wr.x + wr.w - edge_margin - pad - 6.0 - icon * 0.5) as f64;
            let x_edge = (wr.x + wr.w - 0.3) as f64;
            ((x_mid, y), (x_edge, y))
        }
    }
}

/// Slot of a pinned app as the dock shows it: pinned apps without a .desktop entry on this
/// machine (Firefox from snap) are hidden, so the index in the settings may differ.
fn pinned_index(state: &FavorState<HeadlessBackend>, app: &str) -> usize {
    let dock = state.builtin_shell.dock().expect("dock");
    dock.items().iter().position(|i| i.id == app).unwrap_or_else(|| panic!("{app} not in the dock"))
}

#[test]
fn dock_bottom_hover_magnification_launch_and_context_menu_at_1600x1000() {
    let (_event_loop, mut state, output, launched) = setup_compositor(PHYS_W, PHYS_H, 1.0, true);
    let mut pixman = PixmanRenderer::new().expect("create PixmanRenderer");
    state.prepare_shell_render(&output, &mut pixman);

    // Pointer on desktop: not hovering dock.
    inject_pointer_motion(&mut state, 400.0, 400.0, 10);
    assert_eq!(state.builtin_shell.dock().unwrap().hovered_app_id(), None);

    let ((files_x, files_y), (edge_x, edge_y)) =
        dock_item_points(&state, DockPosition::Bottom, pinned_index(&state, "favor-files"));
    let ((term_x, term_y), _) = dock_item_points(&state, DockPosition::Bottom, pinned_index(&state, "favor-terminal"));

    // 1. Move pointer over "favor-files" on dock: surface_under hits Dock, hovered icon updates,
    // and magnification animation/redraw becomes active.
    assert!(matches!(
        state.surface_under((files_x, files_y).into()),
        Some((PointerFocusTarget::ShellLayer(ShellLayerId::Dock), _))
    ));
    inject_pointer_motion(&mut state, files_x, files_y, 20);
    assert_eq!(
        state.builtin_shell.dock().unwrap().hovered_app_id().as_deref(),
        Some("favor-files")
    );
    assert!(
        state.builtin_shell.dock().unwrap().needs_redraw()
            || state.builtin_shell.dock().unwrap().has_active_animations(),
        "hovering dock icon must trigger magnification redraw/animation"
    );

    // Render frame through Pixman to confirm software dock updates cleanly.
    state.prepare_shell_render(&output, &mut pixman);
    let (elements, _) = output_elements(
        &output,
        &state.space,
        &state.wm,
        &state.session_lock,
        &state.builtin_shell,
        Some(OUTPUT_NAME),
        std::iter::empty(),
        &mut state.background,
        &mut state.shader_cache,
        &mut pixman,
        false,
    );
    assert!(!elements.is_empty());

    // 2. Move pointer across dock to the Terminal: hovered icon must change.
    inject_pointer_motion(&mut state, term_x, term_y, 40);
    assert_eq!(
        state.builtin_shell.dock().unwrap().hovered_app_id().as_deref(),
        Some("favor-terminal")
    );

    // 3. Move to the very bottom screen edge (y = 999.7, Fitts's law) over "favor-files", let the
    // 90 ms magnification transition settle, and LMB-click: must hit Dock (despite fractional
    // rounding near 1000.0) and launch favor-files.
    inject_pointer_motion(&mut state, edge_x, edge_y, 60);
    std::thread::sleep(Duration::from_millis(110));
    state.shell_tick_animations();
    inject_pointer_motion(&mut state, edge_x, edge_y, 170);
    assert_eq!(
        state.builtin_shell.dock().unwrap().hovered_app_id().as_deref(),
        Some("favor-files")
    );
    inject_pointer_button(&mut state, BTN_LEFT, true, 180);
    inject_pointer_button(&mut state, BTN_LEFT, false, 190);
    assert_eq!(
        *launched.lock().unwrap(),
        vec![vec!["favor-files".to_string()]],
        "clicking favor-files in dock must invoke launcher"
    );
    assert!(
        state.builtin_shell.dock().unwrap().is_bouncing(),
        "launching an app from dock must start launch bounce when animations are enabled"
    );

    // 4. Right-clicking "favor-files" opens the dock icon context menu; Escape closes it.
    inject_pointer_motion(&mut state, files_x, files_y, 200);
    inject_pointer_button(&mut state, BTN_RIGHT, true, 210);
    inject_pointer_button(&mut state, BTN_RIGHT, false, 220);
    assert!(
        state.builtin_shell.is_context_menu_open(),
        "RMB on dock icon must open icon context menu"
    );
    inject_key(&mut state, KEY_ESC, true, 230);
    inject_key(&mut state, KEY_ESC, false, 240);
    assert!(
        !state.builtin_shell.is_context_menu_open(),
        "Escape must close dock icon context menu"
    );

    // The wheel pressed on the icon starts the program once more.
    inject_pointer_motion(&mut state, files_x, files_y, 242);
    inject_pointer_button(&mut state, BTN_MIDDLE, true, 244);
    assert_eq!(launched.lock().unwrap().len(), 1);
    inject_pointer_button(&mut state, BTN_MIDDLE, false, 246);
    assert_eq!(*launched.lock().unwrap(), vec![vec!["favor-files".to_string()]; 2]);

    // 5. Moving back to desktop clears dock hover state.
    inject_pointer_motion(&mut state, 400.0, 400.0, 250);
    assert_eq!(state.builtin_shell.dock().unwrap().hovered_app_id(), None);
}

#[test]
fn dock_left_right_and_scale_1_5_handle_hover_click_and_context_menu() {
    let (mut event_loop, mut state, output, launched) = setup_compositor(PHYS_W, PHYS_H, 1.0, false);
    let mut pixman = PixmanRenderer::new().expect("create PixmanRenderer");
    state.prepare_shell_render(&output, &mut pixman);

    let scenarios = [
        (DockPosition::Left, 1.0_f64),
        (DockPosition::Right, 1.0_f64),
        (DockPosition::Bottom, 1.5_f64),
        (DockPosition::Left, 1.5_f64),
        (DockPosition::Right, 1.5_f64),
    ];

    let mut ts = 200u64;
    for (pos, scale) in scenarios {
        // Apply live output scale change (if changed) through `relayout_outputs`, verifying
        // shell geometry updates immediately before the next frame is rendered.
        if (output.current_scale().fractional_scale() - scale).abs() > 1e-4 {
            output.change_current_state(None, None, Some(OutputScale::Fractional(scale)), None);
            if let Some(info) = state.display_state.get_mut(OUTPUT_NAME) {
                info.scale = scale;
            }
            state.relayout_outputs();
        }

        // Switch dock position via live settings update.
        state.wm.settings.dock.position = pos;
        state.on_shell_settings_changed();
        event_loop
            .dispatch(Some(Duration::from_millis(1)), &mut state)
            .expect("dispatch idle focus refresh");

        launched.lock().unwrap().clear();

        let ((files_x, files_y), (edge_x, edge_y)) = dock_item_points(&state, pos, pinned_index(&state, "favor-files"));
        let ((term_x, term_y), _) = dock_item_points(&state, pos, pinned_index(&state, "favor-terminal"));

        // Hover item 1 ("favor-files") BEFORE prepare_shell_render to verify immediate geometry sync.
        ts += 10;
        inject_pointer_motion(&mut state, files_x, files_y, ts);
        assert_eq!(
            state.builtin_shell.dock().unwrap().hovered_app_id().as_deref(),
            Some("favor-files"),
            "hovering favor-files failed for pos={pos:?} scale={scale}"
        );

        // Move to item 3 (Terminal) and verify hover target changes.
        ts += 10;
        inject_pointer_motion(&mut state, term_x, term_y, ts);
        assert_eq!(
            state.builtin_shell.dock().unwrap().hovered_app_id().as_deref(),
            Some("favor-terminal"),
            "moving pointer to the Terminal failed for pos={pos:?} scale={scale}"
        );

        // Render with Pixman at the new position/scale, then click at the screen edge over favor-files.
        state.prepare_shell_render(&output, &mut pixman);
        ts += 10;
        inject_pointer_motion(&mut state, edge_x, edge_y, ts);
        assert_eq!(
            state.builtin_shell.dock().unwrap().hovered_app_id().as_deref(),
            Some("favor-files"),
            "edge hover over favor-files failed for pos={pos:?} scale={scale}"
        );
        ts += 10;
        inject_pointer_button(&mut state, BTN_LEFT, true, ts);
        ts += 10;
        inject_pointer_button(&mut state, BTN_LEFT, false, ts);
        assert_eq!(
            *launched.lock().unwrap(),
            vec![vec!["favor-files".to_string()]],
            "LMB launch failed for pos={pos:?} scale={scale}"
        );

        // RMB over favor-files opens the icon context menu.
        ts += 10;
        inject_pointer_motion(&mut state, files_x, files_y, ts);
        ts += 10;
        inject_pointer_button(&mut state, BTN_RIGHT, true, ts);
        ts += 10;
        inject_pointer_button(&mut state, BTN_RIGHT, false, ts);
        assert!(
            state.builtin_shell.is_context_menu_open(),
            "RMB context menu failed for pos={pos:?} scale={scale}"
        );

        // Dismiss menu with Escape and move pointer off the dock.
        ts += 10;
        inject_key(&mut state, KEY_ESC, true, ts);
        ts += 10;
        inject_key(&mut state, KEY_ESC, false, ts);
        assert!(!state.builtin_shell.is_context_menu_open());

        ts += 10;
        inject_pointer_motion(&mut state, 500.0, 300.0, ts);
        assert_eq!(state.builtin_shell.dock().unwrap().hovered_app_id(), None);
    }
}

#[test]
fn a_long_rest_on_the_dock_does_not_leave_the_pointer_held() {
    let (_el, mut state, output, _launched) = setup_compositor(PHYS_W, PHYS_H, 1.0, false);
    // Not `set_tablet_mode`: that one saves the settings.
    state.wm.settings.desktop.tablet_mode = true;
    state.sync_tablet_mode();
    state.seat.add_touch();
    let mut f = OneFinger { state: &mut state, output, pixman: PixmanRenderer::new().expect("create PixmanRenderer"), ms: 1000 };
    f.waits(1000);
    // A tap on the desktop: the shell takes the release for itself.
    f.down(700.0, 400.0);
    f.waits(50);
    f.up();
    assert!(!f.state.pointer.is_grabbed());
    f.waits(300);
    // The finger rests on an icon and goes.
    let dock = f.state.builtin_shell.dock().expect("dock");
    let wr = dock.window_rect();
    let at = |x: f32, y: f32| dock.item_at_output_pos(x, y).is_some();
    let y = wr.y + wr.h * 0.6;
    let x = (wr.x as i32..(wr.x + wr.w) as i32).map(|x| x as f32).find(|x| at(*x, y) && at(x + 20.0, y)).expect("an icon") + 10.0;
    let dock = (f64::from(x), f64::from(y));
    for (what, (x, y)) in [("dock", dock), ("its edge", (dock.0, f64::from(PHYS_H) - 3.0)), ("desktop", (500.0, 300.0))] {
        f.down(x, y);
        f.waits(600);
        assert!(f.state.builtin_shell.is_context_menu_open(), "{what}: no menu after a rest");
        f.up();
        assert!(!f.state.pointer.is_grabbed(), "{what}: the pointer stays held");
        assert_eq!(f.state.pointer.current_pressed(), [] as [u32; 0], "{what}");
        f.waits(100);
        f.state.close_context_menu();
        f.waits(400);
    }
}

#[test]
fn the_next_finger_lets_go_of_what_an_earlier_one_left() {
    let (_el, mut state, output, _launched) = setup_compositor(PHYS_W, PHYS_H, 1.0, false);
    // Not `set_tablet_mode`: that one saves the settings.
    state.wm.settings.desktop.tablet_mode = true;
    state.sync_tablet_mode();
    state.seat.add_touch();
    let mut f = OneFinger { state: &mut state, output, pixman: PixmanRenderer::new().expect("create PixmanRenderer"), ms: 1000 };
    f.waits(1000);
    // A press whose end never came, from whatever reason.
    let pointer = f.state.pointer.clone();
    let under = Some((PointerFocusTarget::ShellLayer(ShellLayerId::Desktop), (0.0, 0.0).into()));
    pointer.motion(f.state, under, &smithay::input::pointer::MotionEvent { location: (500.0, 300.0).into(), serial: 1.into(), time: 0 });
    pointer.button(f.state, &smithay::input::pointer::ButtonEvent { button: BTN_RIGHT, state: ButtonState::Pressed, serial: 2.into(), time: 0 });
    assert!(pointer.is_grabbed());
    f.state.close_context_menu();
    f.waits(400);
    f.down(500.0, 300.0);
    f.waits(600);
    assert!(f.state.builtin_shell.is_context_menu_open(), "a rest opens the menu again");
    f.up();
    assert!(!f.state.pointer.is_grabbed());
}

/// Between the icons is the dock itself, and so is the button of all programs: the menu switches whether it is always there, each mode
/// for itself (`TaskbarDividerPopupView`).
#[test]
fn a_rest_beside_the_icons_opens_the_menu_of_the_dock() {
    use favor_config::DockVisibility;
    use favor_shell::context_menu::MenuKey;
    let root = tempfile::tempdir().expect("a folder");
    let (_el, mut state, output, _launched) = setup_compositor(PHYS_W, PHYS_H, 1.0, false);
    state.wm.config_root = root.path().to_path_buf();
    state.seat.add_touch();
    let mut f = OneFinger { state: &mut state, output, pixman: PixmanRenderer::new().expect("create PixmanRenderer"), ms: 1000 };
    for tablet in [false, true] {
        f.state.wm.settings.desktop.tablet_mode = tablet;
        f.state.on_shell_settings_changed();
        f.waits(1000);
        for on_button in [false, true] {
            let shown = |f: &OneFinger| f.state.builtin_shell.dock().expect("dock").visibility() == DockVisibility::Always;
            let was = shown(&f);
            let r = f.state.builtin_shell.dock().expect("dock").resting_rect();
            let (x, y) = (f64::from(r.x) + if on_button || !tablet { 30.0 } else { 3.0 }, f64::from(r.y + r.h / 2.0));
            if tablet {
                f.down(x, y);
                f.waits(600);
                f.up();
            } else {
                f.ms += 10;
                inject_pointer_motion(f.state, x, y, f.ms);
                inject_pointer_button(f.state, BTN_RIGHT, true, f.ms + 5);
                inject_pointer_button(f.state, BTN_RIGHT, false, f.ms + 9);
            }
            assert!(f.state.builtin_shell.is_context_menu_open(), "tablet {tablet}");
            assert_eq!(shown(&f), was);
            let menu = f.state.builtin_shell.context_menu_rect().expect("the menu");
            assert!(menu.y + menu.h <= r.y, "tablet {tablet}: {menu:?} covers {r:?}");
            f.state.context_menu_key(MenuKey::Home);
            f.state.context_menu_key(MenuKey::Enter);
            f.state.run_queued_shell_actions();
            f.waits(400);
            assert!(!f.state.builtin_shell.is_context_menu_open());
            assert_eq!(shown(&f), !was, "tablet {tablet}");
        }
    }
}

/// A finger never lands quite still, and the icon grows and moves under it: that is a tap all the
/// same. An icon is carried only by a finger that rested on it first.
#[test]
fn a_tap_of_an_unsteady_finger_opens_from_the_dock() {
    let root = tempfile::tempdir().expect("a folder");
    let (_el, mut state, output, launched) = setup_compositor(PHYS_W, PHYS_H, 1.0, true);
    state.wm.config_root = root.path().to_path_buf();
    state.seat.add_touch();
    let mut f = OneFinger { state: &mut state, output, pixman: PixmanRenderer::new().expect("create PixmanRenderer"), ms: 1000 };
    f.waits(1500);
    let order = |f: &OneFinger| f.state.builtin_shell.dock().expect("dock").items().iter().map(|i| i.id.clone()).collect::<Vec<_>>();
    let was = order(&f);
    for (dx, dy) in [(0.0, 0.0), (3.0, 1.0), (-7.0, 4.0), (12.0, -6.0), (-14.0, -8.0)] {
        let dock = f.state.builtin_shell.dock().expect("dock");
        let idx = pinned_index(f.state, "favor-files");
        let id = dock.items()[idx].id.clone();
        let ((x, y), _) = dock_item_points(f.state, DockPosition::Bottom, idx);
        launched.lock().unwrap().clear();
        f.down(x, y);
        for i in 1..=10 {
            f.moves(x + dx * f64::from(i) / 10.0, y + dy * f64::from(i) / 10.0);
        }
        f.up();
        f.state.run_queued_shell_actions();
        assert_eq!(launched.lock().unwrap().len(), 1, "{id} from a finger that slipped by {dx}, {dy}");
        assert_eq!(order(&f), was);
        f.waits(1500);
    }
    // Drawn along without a rest: neither carried nor started.
    let idx = pinned_index(f.state, "favor-files");
    let ((x, y), _) = dock_item_points(f.state, DockPosition::Bottom, idx);
    launched.lock().unwrap().clear();
    f.down(x, y);
    for i in 1..=20 {
        f.moves(x + 8.0 * f64::from(i), y);
    }
    f.up();
    f.state.run_queued_shell_actions();
    assert!(launched.lock().unwrap().is_empty() && order(&f) == was);
    assert!(!f.state.pointer.is_grabbed());
}
