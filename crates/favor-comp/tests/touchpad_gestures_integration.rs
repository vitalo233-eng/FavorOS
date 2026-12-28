use std::{path::PathBuf, time::Duration};

use smithay::{
    backend::input::{
        Device, DeviceCapability, Event, GestureBeginEvent, GestureEndEvent,
        GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent, InputBackend,
        InputEvent, UnusedEvent,
    },
    input::keyboard::LedState,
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
    gestures::{OVERVIEW_SWIPE_DISTANCE, WORKSPACE_SWIPE_DISTANCE},
    state::{Backend, FavorState},
    wm::workspace::WORKSPACE_RUBBER_BAND_LIMIT,
};
use favor_config::{ClickMethod, GestureFingers, Pointer};

const OUTPUT_NAME: &str = "eDP-1";
const PHYS_W: i32 = 1600;
const PHYS_H: i32 = 1000;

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
struct MockTouchpad;

impl Device for MockTouchpad {
    fn id(&self) -> String {
        String::from("mock-i2c-hid-touchpad")
    }
    fn name(&self) -> String {
        String::from("Lenovo Touchpad")
    }
    fn has_capability(&self, capability: DeviceCapability) -> bool {
        matches!(
            capability,
            DeviceCapability::Pointer | DeviceCapability::Gesture
        )
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }
    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

struct MockSwipeBegin {
    fingers: u32,
    time_us: u64,
}

impl Event<MockInputBackend> for MockSwipeBegin {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> MockTouchpad {
        MockTouchpad
    }
}

impl GestureBeginEvent<MockInputBackend> for MockSwipeBegin {
    fn fingers(&self) -> u32 {
        self.fingers
    }
}

impl GestureSwipeBeginEvent<MockInputBackend> for MockSwipeBegin {}

struct MockSwipeUpdate {
    dx: f64,
    dy: f64,
    time_us: u64,
}

impl Event<MockInputBackend> for MockSwipeUpdate {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> MockTouchpad {
        MockTouchpad
    }
}

impl GestureSwipeUpdateEvent<MockInputBackend> for MockSwipeUpdate {
    fn delta_x(&self) -> f64 {
        self.dx
    }
    fn delta_y(&self) -> f64 {
        self.dy
    }
}

struct MockSwipeEnd {
    cancelled: bool,
    time_us: u64,
}

impl Event<MockInputBackend> for MockSwipeEnd {
    fn time(&self) -> u64 {
        self.time_us
    }
    fn device(&self) -> MockTouchpad {
        MockTouchpad
    }
}

impl GestureEndEvent<MockInputBackend> for MockSwipeEnd {
    fn cancelled(&self) -> bool {
        self.cancelled
    }
}

impl GestureSwipeEndEvent<MockInputBackend> for MockSwipeEnd {}

struct MockInputBackend;

impl InputBackend for MockInputBackend {
    type Device = MockTouchpad;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = UnusedEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = UnusedEvent;
    type GestureSwipeBeginEvent = MockSwipeBegin;
    type GestureSwipeUpdateEvent = MockSwipeUpdate;
    type GestureSwipeEndEvent = MockSwipeEnd;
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

fn setup_compositor() -> (
    EventLoop<'static, FavorState<HeadlessBackend>>,
    FavorState<HeadlessBackend>,
    Output,
) {
    let event_loop = EventLoop::try_new().expect("create event loop");
    let display = Display::new().expect("create Wayland display");
    let mut state = FavorState::init_headless(
        display,
        event_loop.handle(),
        HeadlessBackend,
        BackendKind::Pixman,
    );
    state.wm.settings.appearance.animations = true;
    state.wm.settings.pointer = Pointer::default();
    state.wm.workspaces.set_count(4);

    let output = Output::new(
        OUTPUT_NAME.to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Lenovo".into(),
            model: "Panel".into(),
        },
    );
    let mode = OutputMode {
        size: (PHYS_W, PHYS_H).into(),
        refresh: 60_000,
    };
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        Some(OutputScale::Fractional(1.0)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));

    let disp_mode = DisplayMode {
        width: PHYS_W as u32,
        height: PHYS_H as u32,
        refresh_mhz: 60_000,
        preferred: true,
    };
    state.display_state.upsert(OutputInfo {
        name: OUTPUT_NAME.to_string(),
        make: "Lenovo".to_string(),
        model: "Panel".to_string(),
        physical_mm: (0, 0),
        enabled: true,
        primary: true,
        current: Some(disp_mode),
        modes: vec![disp_mode],
        scale: 1.0,
        transform: "normal".to_string(),
        position: (0, 0),
        explicit_position: None,
        vrr_capable: false,
        vrr: false,
    });

    state
        .enable_headless_shell(PHYS_W as u32, 1.0)
        .expect("enable headless built-in shell");

    (event_loop, state, output)
}

fn swipe_begin(state: &mut FavorState<HeadlessBackend>, fingers: u32, time_ms: u64) {
    state.process_input_event_windowed::<MockInputBackend>(
        InputEvent::GestureSwipeBegin {
            event: MockSwipeBegin {
                fingers,
                time_us: time_ms * 1000,
            },
        },
        OUTPUT_NAME,
    );
}

fn swipe_update(state: &mut FavorState<HeadlessBackend>, dx: f64, dy: f64, time_ms: u64) {
    state.process_input_event_windowed::<MockInputBackend>(
        InputEvent::GestureSwipeUpdate {
            event: MockSwipeUpdate {
                dx,
                dy,
                time_us: time_ms * 1000,
            },
        },
        OUTPUT_NAME,
    );
}

fn swipe_end(state: &mut FavorState<HeadlessBackend>, cancelled: bool, time_ms: u64) {
    state.process_input_event_windowed::<MockInputBackend>(
        InputEvent::GestureSwipeEnd {
            event: MockSwipeEnd {
                cancelled,
                time_us: time_ms * 1000,
            },
        },
        OUTPUT_NAME,
    );
}

fn settle_springs(state: &mut FavorState<HeadlessBackend>, start_ms: u64) -> u64 {
    let mut now_ms = start_ms;
    for _ in 0..80 {
        now_ms += 16;
        state.advance_animations(Duration::from_millis(now_ms));
        if !state.wm.workspaces.is_animating()
            && !state.builtin_shell.has_active_animations()
        {
            break;
        }
    }
    now_ms
}

#[test]
fn overview_swipe_partial_progress_commit_three_stages_and_cancel() {
    let (_loop, mut state, _output) = setup_compositor();
    let mut t = 100u64;

    // 1. 3-finger swipe up 50% -> overview is partially open directly tracking fingers.
    swipe_begin(&mut state, 3, t);
    t += 20;
    swipe_update(&mut state, 0.0, -OVERVIEW_SWIPE_DISTANCE * 0.25, t);
    t += 20;
    swipe_update(&mut state, 0.0, -OVERVIEW_SWIPE_DISTANCE * 0.25, t);

    assert!(
        state.builtin_shell.is_overview_visible(),
        "overview must be visible at 50% swipe"
    );
    assert!(
        !state.builtin_shell.is_overview_open(),
        "overview must not snap open before release"
    );
    assert!(
        (state.builtin_shell.overview_progress() - 0.5).abs() < 0.02,
        "expected ~0.5 progress at 50% swipe, got {}",
        state.builtin_shell.overview_progress()
    );
    assert!(
        !state.builtin_shell.has_active_animations(),
        "1:1 finger tracking must not run a preset spring animation while fingers are down"
    );

    // 2. Release at 50% (>= 30% threshold) -> commits and springs smoothly to 1.0.
    t += 16;
    swipe_end(&mut state, false, t);
    assert!(state.builtin_shell.is_overview_open());
    assert!(
        state.builtin_shell.has_active_animations(),
        "spring settle animation must run after release"
    );
    t = settle_springs(&mut state, t);
    assert!((state.builtin_shell.overview_progress() - 1.0).abs() < 0.01);
    assert_eq!(state.builtin_shell.overview().map(|o| o.mode()), Some(0));

    // 3. From Overview, swipe up again 50% -> transitions 1:1 into Applications grid.
    t += 200;
    swipe_begin(&mut state, 3, t);
    t += 20;
    swipe_update(&mut state, 0.0, -OVERVIEW_SWIPE_DISTANCE * 0.50, t);
    assert!(
        (state.builtin_shell.overview_apps_progress() - 0.5).abs() < 0.02,
        "expected ~0.5 apps_progress mid-swipe, got {}",
        state.builtin_shell.overview_apps_progress()
    );
    t += 20;
    swipe_end(&mut state, false, t);
    t = settle_springs(&mut state, t);
    assert!(state.builtin_shell.is_overview_open());
    assert!((state.builtin_shell.overview_apps_progress() - 1.0).abs() < 0.01);
    assert_eq!(state.builtin_shell.overview().map(|o| o.mode()), Some(1));

    // 4. Swipe down from App Grid -> returns to Overview (Windows mode), not straight to Desktop.
    t += 200;
    swipe_begin(&mut state, 3, t);
    t += 20;
    swipe_update(&mut state, 0.0, OVERVIEW_SWIPE_DISTANCE * 0.60, t);
    t += 20;
    swipe_end(&mut state, false, t);
    t = settle_springs(&mut state, t);
    assert!(state.builtin_shell.is_overview_open());
    assert!((state.builtin_shell.overview_progress() - 1.0).abs() < 0.01);
    assert!(state.builtin_shell.overview_apps_progress() < 0.01);
    assert_eq!(state.builtin_shell.overview().map(|o| o.mode()), Some(0));

    // 5. Swipe down from Overview with `cancelled = true` -> springs back open.
    t += 200;
    swipe_begin(&mut state, 3, t);
    t += 20;
    swipe_update(&mut state, 0.0, OVERVIEW_SWIPE_DISTANCE * 0.60, t);
    assert!((state.builtin_shell.overview_progress() - 0.4).abs() < 0.02);
    t += 20;
    swipe_end(&mut state, true, t);
    t = settle_springs(&mut state, t);
    assert!(state.builtin_shell.is_overview_open());
    assert!((state.builtin_shell.overview_progress() - 1.0).abs() < 0.01);

    // 6. Swipe down from Overview (>= 30%) -> closes back to Desktop.
    t += 200;
    swipe_begin(&mut state, 3, t);
    t += 20;
    swipe_update(&mut state, 0.0, OVERVIEW_SWIPE_DISTANCE * 0.50, t);
    t += 20;
    swipe_end(&mut state, false, t);
    t = settle_springs(&mut state, t);
    assert!(!state.builtin_shell.is_overview_open());
    assert!(!state.builtin_shell.is_overview_visible());
    assert!(state.builtin_shell.overview_progress() < 0.01);

    // 7. Swipe up from Desktop with small slow move (20% < 30%) -> cancels back to Desktop.
    t += 200;
    swipe_begin(&mut state, 3, t);
    t += 120;
    swipe_update(&mut state, 0.0, -OVERVIEW_SWIPE_DISTANCE * 0.20, t);
    assert!((state.builtin_shell.overview_progress() - 0.20).abs() < 0.02);
    t += 120; // paused > 80ms so velocity = 0
    swipe_end(&mut state, false, t);
    let _ = settle_springs(&mut state, t);
    assert!(!state.builtin_shell.is_overview_open());
    assert!(!state.builtin_shell.is_overview_visible());
}

#[test]
fn workspace_swipe_tracks_1to1_rubber_band_on_edges_and_works_in_overview() {
    let (_loop, mut state, _output) = setup_compositor();
    let mut t = 100u64;
    assert_eq!(state.wm.workspaces.active(), 1);

    // 1. At workspace 1 (left edge), swipe right -> rubber-band resistance < WORKSPACE_RUBBER_BAND_LIMIT.
    swipe_begin(&mut state, 3, t);
    t += 20;
    swipe_update(&mut state, WORKSPACE_SWIPE_DISTANCE * 1.5, 0.0, t);
    let edge_pos = state.wm.workspaces.position();
    assert!(
        edge_pos < 0.0 && edge_pos > -WORKSPACE_RUBBER_BAND_LIMIT,
        "expected rubber-band in (-{WORKSPACE_RUBBER_BAND_LIMIT}, 0), got {edge_pos}"
    );
    assert!(state.wm.workspaces.active_slide_dx(PHYS_W as f64) > 0.0);
    t += 20;
    swipe_end(&mut state, false, t);
    t = settle_springs(&mut state, t);
    assert_eq!(state.wm.workspaces.active(), 1);
    assert!(state.wm.workspaces.position().abs() < 0.01);

    // 2. Swipe left 50% -> strip tracks 1:1 to position 0.5, release springs to workspace 2.
    t += 200;
    swipe_begin(&mut state, 3, t);
    t += 20;
    swipe_update(&mut state, -WORKSPACE_SWIPE_DISTANCE * 0.50, 0.0, t);
    assert!((state.wm.workspaces.position() - 0.5).abs() < 0.02);
    assert!((state.wm.workspaces.active_slide_dx(PHYS_W as f64) + 0.5 * PHYS_W as f64).abs() < 20.0);
    t += 20;
    swipe_end(&mut state, false, t);
    t = settle_springs(&mut state, t);
    assert_eq!(state.wm.workspaces.active(), 2);
    assert!((state.wm.workspaces.position() - 1.0).abs() < 0.01);

    // 3. Fast flick left (< 30% distance, high velocity) -> switches to workspace 3.
    t += 200;
    swipe_begin(&mut state, 3, t);
    t += 12;
    swipe_update(&mut state, -WORKSPACE_SWIPE_DISTANCE * 0.18, 0.0, t);
    t += 8;
    swipe_end(&mut state, false, t);
    t = settle_springs(&mut state, t);
    assert_eq!(state.wm.workspaces.active(), 3);

    // 4. Switch to workspace 4 and test right-edge rubber-band.
    let _ = state.wm_switch_workspace(4);
    t = settle_springs(&mut state, t + 100);
    assert_eq!(state.wm.workspaces.active(), 4);
    swipe_begin(&mut state, 3, t);
    t += 20;
    swipe_update(&mut state, -WORKSPACE_SWIPE_DISTANCE * 1.5, 0.0, t);
    let right_pos = state.wm.workspaces.position();
    assert!(
        right_pos > 3.0 && right_pos < 3.0 + WORKSPACE_RUBBER_BAND_LIMIT,
        "expected right-edge rubber-band in (3.0, {}), got {right_pos}",
        3.0 + WORKSPACE_RUBBER_BAND_LIMIT
    );
    t += 20;
    swipe_end(&mut state, false, t);
    t = settle_springs(&mut state, t);
    assert_eq!(state.wm.workspaces.active(), 4);
    assert!((state.wm.workspaces.position() - 3.0).abs() < 0.01);

    // 5. Horizontal swipe also works while Overview is open.
    state.open_overview(0);
    t = settle_springs(&mut state, t + 100);
    assert!(state.builtin_shell.is_overview_open());

    swipe_begin(&mut state, 3, t);
    t += 20;
    swipe_update(&mut state, WORKSPACE_SWIPE_DISTANCE * 0.50, 0.0, t);
    assert!((state.wm.workspaces.position() - 2.5).abs() < 0.02);
    t += 20;
    swipe_end(&mut state, false, t);
    let _ = settle_springs(&mut state, t);
    assert!(state.builtin_shell.is_overview_open());
    assert_eq!(state.wm.workspaces.active(), 3);
}

#[test]
fn touchpad_defaults_four_finger_and_gesture_settings() {
    let def = Pointer::default();
    assert!(def.tap_to_click, "tap-to-click must be enabled by default");
    assert_eq!(
        def.click_method,
        ClickMethod::Clickfinger,
        "two-finger right click (clickfinger) must be default"
    );
    assert!(
        def.touchpad_natural_scroll,
        "natural scrolling must be enabled by default on touchpads"
    );
    assert!(
        !def.disable_while_typing,
        "the touchpad must keep working while typing by default (DWT is a setting)"
    );
    assert!(def.two_finger_scroll);
    assert!(def.touchpad_gestures, "touchpad gestures must be enabled by default");
    assert_eq!(
        def.gesture_fingers,
        GestureFingers::Both,
        "both 3- and 4-finger gestures must be enabled by default"
    );

    let (_loop, mut state, _output) = setup_compositor();
    let mut t = 100u64;

    // 4-finger swipe up works identically to 3-finger by default.
    swipe_begin(&mut state, 4, t);
    t += 20;
    swipe_update(&mut state, 0.0, -OVERVIEW_SWIPE_DISTANCE * 0.50, t);
    t += 20;
    swipe_end(&mut state, false, t);
    t = settle_springs(&mut state, t);
    assert!(state.builtin_shell.is_overview_open());

    // Close overview via 4-finger swipe down.
    t += 200;
    swipe_begin(&mut state, 4, t);
    t += 20;
    swipe_update(&mut state, 0.0, OVERVIEW_SWIPE_DISTANCE * 0.50, t);
    t += 20;
    swipe_end(&mut state, false, t);
    t = settle_springs(&mut state, t);
    assert!(!state.builtin_shell.is_overview_open());

    // Restricting to 3 fingers only ignores 4-finger swipes.
    state.wm.settings.pointer.gesture_fingers = GestureFingers::Three;
    t += 200;
    swipe_begin(&mut state, 4, t);
    t += 20;
    swipe_update(&mut state, 0.0, -OVERVIEW_SWIPE_DISTANCE * 0.60, t);
    t += 20;
    swipe_end(&mut state, false, t);
    assert!(!state.builtin_shell.is_overview_open());
    assert!(!state.builtin_shell.is_overview_visible());

    // Restricting to 4 fingers ignores 3-finger swipes, accepts 4-finger swipes.
    state.wm.settings.pointer.gesture_fingers = GestureFingers::Four;
    t += 200;
    swipe_begin(&mut state, 3, t);
    t += 20;
    swipe_update(&mut state, 0.0, -OVERVIEW_SWIPE_DISTANCE * 0.60, t);
    t += 20;
    swipe_end(&mut state, false, t);
    assert!(!state.builtin_shell.is_overview_open());

    t += 200;
    swipe_begin(&mut state, 4, t);
    t += 20;
    swipe_update(&mut state, 0.0, -OVERVIEW_SWIPE_DISTANCE * 0.60, t);
    t += 20;
    swipe_end(&mut state, false, t);
    t = settle_springs(&mut state, t);
    assert!(state.builtin_shell.is_overview_open());

    // Disabling gestures completely ignores both 3- and 4-finger swipes.
    state.close_overview(true);
    t = settle_springs(&mut state, t + 100);
    state.wm.settings.pointer.touchpad_gestures = false;
    state.wm.settings.pointer.gesture_fingers = GestureFingers::Both;
    swipe_begin(&mut state, 3, t);
    t += 20;
    swipe_update(&mut state, -WORKSPACE_SWIPE_DISTANCE * 0.80, 0.0, t);
    t += 20;
    swipe_end(&mut state, false, t);
    assert_eq!(state.wm.workspaces.active(), 1);
    assert!(!state.wm.workspaces.is_transitioning());
}
