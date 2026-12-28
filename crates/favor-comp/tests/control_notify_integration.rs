use std::{path::PathBuf, time::Duration};

use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, ButtonState, Device, DeviceCapability, Event, InputBackend,
            InputEvent, KeyState, KeyboardKeyEvent, PointerButtonEvent, PointerMotionAbsoluteEvent,
            TouchDownEvent, TouchEvent, TouchSlot, TouchUpEvent, UnusedEvent,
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
    sys_monitor::NotifyClientEvent,
};
use favor_shell::{control::SystemStatus, notify::NotifyNote};

const OUTPUT_NAME: &str = "Virtual-1";
const PHYS_W: i32 = 1280;
const PHYS_H: i32 = 720;
const BTN_LEFT: u32 = 0x110;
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
impl TouchEvent<MockInputBackend> for MockAbsMotion {
    fn slot(&self) -> TouchSlot {
        Some(0).into()
    }
}
impl TouchDownEvent<MockInputBackend> for MockAbsMotion {}
impl TouchUpEvent<MockInputBackend> for MockAbsMotion {}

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
    type TouchDownEvent = MockAbsMotion;
    type TouchUpEvent = MockAbsMotion;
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
    _evloop: EventLoop<'static, FavorState<HeadlessBackend>>,
    state: FavorState<HeadlessBackend>,
    output: Output,
    renderer: PixmanRenderer,
    time_ms: u64,
    tmp_root: PathBuf,
}

impl Harness {
    fn new(name: &str) -> Self {
        Self::new_with_size(name, PHYS_W, PHYS_H)
    }

    fn new_with_size(name: &str, phys_w: i32, phys_h: i32) -> Self {
        let tmp_root = std::env::temp_dir().join(format!(
            "favor-comp-ctrl-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(tmp_root.join("system")).expect("create system dir");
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
            scale: 1.0,
            transform: "normal".to_string(),
            position: (0, 0),
            explicit_position: None,
            vrr_capable: false,
            vrr: false,
        });
        state
            .enable_headless_shell(phys_w as u32, 1.0)
            .expect("enable headless shell");
        state.on_shell_settings_changed();

        let renderer = PixmanRenderer::new().expect("pixman");
        let mut h = Self {
            _evloop: evloop,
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

    fn tap(&mut self, x: f64, y: f64) {
        for down in [true, false] {
            self.time_ms += 40;
            let event = MockAbsMotion { x, y, time_us: self.time_ms * 1000 };
            self.state.process_input_event_windowed::<MockInputBackend>(
                if down { InputEvent::TouchDown { event } } else { InputEvent::TouchUp { event } },
                OUTPUT_NAME,
            );
        }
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

    fn press_key(&mut self, code: u32) {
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
        self.render_frame();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp_root);
    }
}

#[test]
fn popovers_open_close_on_outside_click_and_escape() {
    let mut h = Harness::new("popovers");

    // Default headless status has NO battery and NO Wi-Fi (never placeholder 76% / Home-5G).
    assert_eq!(h.state.builtin_shell.system_status().battery, None);
    assert!(!h.state.builtin_shell.system_status().has_wifi);

    // Apply wired Ethernet status (typical VM without Wi-Fi or battery).
    let st = SystemStatus {
        ethernet_connected: true,
        ethernet_name: "eth0".to_string(),
        ..Default::default()
    };
    h.state.apply_shell_system_status(st);
    h.render_frame();

    // Click top-right indicators to open ControlCenter.
    let ctrl_rect = h.state.builtin_shell.top_bar().unwrap().control_button_rect();
    h.click((ctrl_rect.x + ctrl_rect.w * 0.5) as f64, 17.0);
    assert!(h.state.builtin_shell.is_control_center_open());
    assert!(!h.state.builtin_shell.is_calendar_open());

    // Hit-test inside ControlCenter resolves to ShellLayerId::ControlCenter.
    let cc_rect = h.state.builtin_shell.control_center().unwrap().panel_rect();
    let hit = h.state.shell_layer_under(
        &h.output,
        h.state.space.output_geometry(&h.output).unwrap(),
        ((cc_rect.x + 20.0) as f64, (cc_rect.y + 20.0) as f64).into(),
    );
    assert_eq!(hit.map(|(id, _)| id), Some(ShellLayerId::ControlCenter));

    // Clicking outside closes ControlCenter.
    h.click(120.0, 300.0);
    assert!(!h.state.builtin_shell.is_control_center_open());

    // Clicking top-center clock opens CalendarPopover.
    h.click(PHYS_W as f64 * 0.5, 17.0);
    assert!(h.state.builtin_shell.is_calendar_open());
    assert!(!h.state.builtin_shell.is_control_center_open());

    // Pressing Escape dismisses CalendarPopover.
    h.press_key(KEY_ESC);
    assert!(!h.state.builtin_shell.is_calendar_open());
}

#[test]
fn notifications_show_banners_populate_history_and_respect_dnd() {
    let mut h = Harness::new("notify");

    let note1 = NotifyNote {
        id: 10,
        app: "notify-send".into(),
        icon: String::new(),
        summary: "Test Title".into(),
        body: "Test Body".into(),
        actions: vec![("open".into(), "Open".into())],
        urgency: 1,
        timeout_ms: 5000,
        time: 1_765_090_800,
        sound: String::new(),
        ..NotifyNote::default()
    };
    h.state
        .handle_notify_client_event(NotifyClientEvent::Show(note1));
    h.render_frame();

    assert!(h.state.builtin_shell.has_visible_banners());
    assert_eq!(h.state.builtin_shell.notification_history().unread(), 1);
    assert_eq!(h.state.builtin_shell.notification_history().items().len(), 1);

    // Opening calendar clears unread badge.
    h.state.open_calendar_popover();
    assert_eq!(h.state.builtin_shell.notification_history().unread(), 0);
    h.state.close_calendar_popover();

    // Critical notification stays even when DND turns on; normal banner is hidden.
    let crit = NotifyNote {
        id: 11,
        app: "System".into(),
        icon: "dialog-error".into(),
        summary: "Critical".into(),
        body: "Urgent message".into(),
        actions: vec![],
        urgency: 2,
        timeout_ms: -1,
        time: 1_765_090_805,
        sound: String::new(),
        ..NotifyNote::default()
    };
    h.state
        .handle_notify_client_event(NotifyClientEvent::Show(crit));
    assert_eq!(h.state.builtin_shell.banner_queue().visible().len(), 2);

    h.state
        .handle_notify_client_event(NotifyClientEvent::Dnd(true));
    assert_eq!(h.state.builtin_shell.banner_queue().visible().len(), 1);
    assert_eq!(h.state.builtin_shell.banner_queue().visible()[0].note.id, 11);

    // Hardware volume step shows OSD.
    h.state.handle_volume_step(5);
    assert!(h.state.builtin_shell.is_osd_visible());
    assert!(h.state.builtin_shell.system_status().volume > 50.0);

    // Clicking the critical banner dismisses/invokes it.
    h.render_frame();
    let bn_x = PHYS_W as f64 - 180.0;
    let bn_y = 74.0;
    h.click(bn_x, bn_y);
    assert!(!h.state.builtin_shell.has_visible_banners());
    let _ = Duration::from_secs(1);
}

#[test]
fn a_device_that_shares_its_internet_does_not_fall_asleep_by_itself() {
    let mut h = Harness::new_with_size("hotspot-awake", 1280, 800);
    let p = &mut h.state.wm.settings.power;
    (p.suspend_ac_min, p.suspend_battery_min) = (10, 10);
    let hotspot = |state| SystemStatus {
        hotspot: Some(favor_shell::control::HotspotStatus { state, ..Default::default() }),
        ..Default::default()
    };
    h.state.apply_shell_system_status(hotspot(0));
    assert_eq!(h.state.idle_sleep_minutes(), 10);
    h.state.apply_shell_system_status(hotspot(2));
    assert_eq!((h.state.idle_sleep_minutes(), h.state.idle.suspend_minutes()), (0, 0));
    // It switched itself off with nobody at the device: sleep is counted from here.
    h.state.apply_shell_system_status(hotspot(0));
    assert_eq!((h.state.idle_sleep_minutes(), h.state.idle.suspend_minutes()), (10, 10));
}

#[test]
fn topbar_1600_clock_and_control_hit_testing_and_missing_adapter_tiles() {
    let mut h = Harness::new_with_size("topbar-1600", 1600, 1000);

    // Typical VM without Wi-Fi / Bluetooth adapters, connected over Ethernet.
    let st = SystemStatus {
        has_wifi: false,
        has_bt: false,
        ethernet_connected: true,
        ethernet_name: "eth0".to_string(),
        ..Default::default()
    };
    h.state.apply_shell_system_status(st);
    if let Some(bar) = h.state.builtin_shell.top_bar_mut() {
        bar.update_wm_state(0, 4, "Files", "EN");
    }
    h.render_frame();

    let bar = h.state.builtin_shell.top_bar().unwrap();
    let cal_rect = bar.clock_button_rect();
    let ctrl_rect = bar.control_button_rect();
    let pwr_rect = bar.power_button_rect();

    // Clock must sit strictly in the middle of 1600 px width; indicators stay on the right edge.
    let cal_mid = cal_rect.x + cal_rect.w * 0.5;
    assert!(
        (cal_mid - 800.0).abs() <= 4.0,
        "clock center expected near 800 px, got {cal_mid} (rect={}..{})",
        cal_rect.x,
        cal_rect.x + cal_rect.w
    );
    assert!(
        ctrl_rect.x > 1300.0,
        "control indicators must stay on the right side, got {}",
        ctrl_rect.x
    );
    assert!(
        pwr_rect.x >= ctrl_rect.x + ctrl_rect.w,
        "power button ({}) must sit to the right of indicators ({} + {})",
        pwr_rect.x,
        ctrl_rect.x,
        ctrl_rect.w
    );

    // Clicking the middle of the clock opens CalendarPopover (and NOT ControlCenter).
    h.click(cal_mid as f64, 17.0);
    assert!(
        h.state.builtin_shell.is_calendar_open(),
        "clicking middle of clock must open CalendarPopover"
    );
    assert!(!h.state.builtin_shell.is_control_center_open());
    h.press_key(KEY_ESC);
    assert!(!h.state.builtin_shell.is_calendar_open());

    // Regression check: clicking x=880 in the empty TopBar area must NOT open ControlCenter.
    h.click(880.0, 17.0);
    assert!(
        !h.state.builtin_shell.is_control_center_open(),
        "clicking x=880 must not trigger ControlCenter"
    );

    // Clicking the indicator cluster opens ControlCenter (and NOT CalendarPopover).
    h.click((ctrl_rect.x + ctrl_rect.w * 0.5) as f64, 17.0);
    assert!(
        h.state.builtin_shell.is_control_center_open(),
        "clicking TopBar indicators must open ControlCenter"
    );
    assert!(!h.state.builtin_shell.is_calendar_open());

    // Clicking disabled Wi-Fi / Bluetooth tiles (no adapter present) must keep them inactive.
    let cc_rect = h.state.builtin_shell.control_center().unwrap().panel_rect();
    h.click((cc_rect.x + 80.0) as f64, (cc_rect.y + 42.0) as f64);
    h.click((cc_rect.x + 240.0) as f64, (cc_rect.y + 42.0) as f64);
    assert!(!h.state.builtin_shell.system_status().has_wifi);
    assert!(!h.state.builtin_shell.system_status().wifi_on);
    assert!(!h.state.builtin_shell.system_status().has_bt);
    assert!(!h.state.builtin_shell.system_status().bt_on);
    h.press_key(KEY_ESC);
    assert!(!h.state.builtin_shell.is_control_center_open());

    // Clicking the TopBar power button opens PowerMenu.
    h.click((pwr_rect.x + pwr_rect.w * 0.5) as f64, 17.0);
    assert!(
        h.state.builtin_shell.is_power_menu_open(),
        "clicking TopBar power button must open PowerMenu"
    );
    h.press_key(KEY_ESC);
    assert!(!h.state.builtin_shell.is_power_menu_open());
}

#[test]
fn passing_lasting_and_running_notes() {
    let mut h = Harness::new("notify-kinds");
    let note = |id: u32| NotifyNote { id, app: "App".into(), summary: "S".into(), time: 1_765_090_800, ..NotifyNote::default() };
    let show = |h: &mut Harness, n: NotifyNote| h.state.handle_notify_client_event(NotifyClientEvent::Show(n));

    // Only a banner: nothing is kept, and a click closes it.
    show(&mut h, NotifyNote { transient: true, ..note(1) });
    h.render_frame();
    assert!(h.state.builtin_shell.has_visible_banners());
    assert!(h.state.builtin_shell.notification_history().items().is_empty());
    let (x, y) = (PHYS_W as f64 - 180.0, 74.0);
    h.click(x, y);
    assert!(!h.state.builtin_shell.has_visible_banners());

    // A player's note stays in the list after its button.
    show(&mut h, NotifyNote { resident: true, ..note(2) });
    h.render_frame();
    h.click(x, y);
    assert!(!h.state.builtin_shell.has_visible_banners());
    assert!(h.state.builtin_shell.notification_history().contains(2));

    // The banner of a copy was closed: it runs on in the list and comes back when it is done.
    let copy = |value: i32| NotifyNote { value, ..note(3) };
    show(&mut h, copy(10));
    assert!(h.state.builtin_shell.has_visible_banners());
    h.state.handle_notify_client_event(NotifyClientEvent::Close(3));
    show(&mut h, copy(10));
    h.state.handle_notify_client_event(NotifyClientEvent::Dnd(true));
    h.state.handle_notify_client_event(NotifyClientEvent::Dnd(false));
    assert!(!h.state.builtin_shell.has_visible_banners());
    show(&mut h, copy(60));
    assert!(!h.state.builtin_shell.has_visible_banners());
    assert_eq!(h.state.builtin_shell.notification_history().get(3).map(|n| n.value), Some(60));
    show(&mut h, copy(100));
    assert!(h.state.builtin_shell.has_visible_banners());
}

/// What a press in the panel starts runs when the pointer is free: the change of the mode asks where
/// it is. A lifted finger takes the pointer off the panel at once, which is a second locked moment.
#[test]
fn tablet_mode_is_chosen_from_the_panel_by_a_press() {
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut h = Harness::new_with_size("tablet-tile", 1520, 1000);
        h.state.seat.add_touch();
        h.state.wm.settings.panel.quick_tiles = vec!["modes".into()];
        h.state.on_shell_settings_changed();
        for (on, finger) in [(true, false), (false, false), (true, true), (false, true)] {
            let press = if finger { Harness::tap } else { Harness::click };
            let r = h.state.builtin_shell.top_bar().unwrap().control_button_rect();
            press(&mut h, (r.x + r.w * 0.5) as f64, 17.0);
            assert!(h.state.builtin_shell.is_control_center_open());
            let p = h.state.builtin_shell.control_center().unwrap().panel_rect();
            press(&mut h, (p.x + 64.0) as f64, (p.y + 44.0) as f64);
            assert_eq!(h.state.wm.settings.desktop.tablet_mode, on);
        }
        let _ = done.send(());
    });
    match wait.recv_timeout(Duration::from_secs(40)) {
        Ok(()) => {}
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("the desktop hangs"),
        Err(e) => panic!("{e}"),
    }
}
