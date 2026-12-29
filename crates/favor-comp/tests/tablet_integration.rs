//! Integration tests for FavorOS graphics tablet & pen display engine:
//! - Custom active area, aspect preservation, user rotation, and output transform (`Transform::_90`)
//! - Relative (mouse/trackpad) mode & speed scaling
//! - Per-device profiles overriding global `[tablet]` settings
//! - ExpressKeys (`handle_tablet_pad_button`), touch rings, touch strips, and pad keys
//! - `SwitchOutput` and `ToggleRelative` actions
//! - Live telemetry snapshot & IPC `tablet-state` / `tablet-list` JSON formatting

use smithay::{
    backend::input::ButtonState,
    input::keyboard::LedState,
    output::{Mode as OutputMode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        wayland_server::{protocol::wl_surface::WlSurface, Display},
    },
    utils::Transform,
};

use favor_comp::{
    frame_stats::BackendKind,
    ipc::{parse_command, IpcCommand},
    state::{Backend, FavorState},
};
use favor_config::TabletProfile;

struct HeadlessBackend;

impl Backend for HeadlessBackend {
    const HAS_RELATIVE_MOTION: bool = true;
    const HAS_GESTURES: bool = true;

    fn seat_name(&self) -> String {
        String::from("seat-tablet-test")
    }
    fn reset_buffers(&mut self, _output: &Output) {}
    fn early_import(&mut self, _surface: &WlSurface) {}
    fn update_led_state(&mut self, _led_state: LedState) {}
}

fn setup_two_outputs() -> (
    EventLoop<'static, FavorState<HeadlessBackend>>,
    FavorState<HeadlessBackend>,
    Output,
    Output,
) {
    let event_loop: EventLoop<'static, FavorState<HeadlessBackend>> =
        EventLoop::try_new().expect("create event loop");
    let display: Display<FavorState<HeadlessBackend>> =
        Display::new().expect("create wayland display");
    let mut state = FavorState::init_headless(
        display,
        event_loop.handle(),
        HeadlessBackend,
        BackendKind::Pixman,
    );
    state.wm.settings.appearance.animations = false;

    let mode1 = OutputMode { size: (1920, 1080).into(), refresh: 60_000 };
    let out1 = Output::new(
        "DP-1".to_string(),
        PhysicalProperties {
            size: (600, 340).into(),
            subpixel: Subpixel::Unknown,
            make: "LG".into(),
            model: "UltraGear".into(),
        },
    );
    let _g1 = out1.create_global::<FavorState<HeadlessBackend>>(&state.display_handle);
    out1.change_current_state(Some(mode1), Some(Transform::Normal), None, Some((0, 0).into()));
    out1.set_preferred(mode1);
    state.space.map_output(&out1, (0, 0));

    let mode2 = OutputMode { size: (1920, 1080).into(), refresh: 60_000 };
    let out2 = Output::new(
        "HDMI-A-1".to_string(),
        PhysicalProperties {
            size: (476, 268).into(),
            subpixel: Subpixel::Unknown,
            make: "XP-PEN".into(),
            model: "Artist 22R Pro".into(),
        },
    );
    let _g2 = out2.create_global::<FavorState<HeadlessBackend>>(&state.display_handle);
    out2.change_current_state(Some(mode2), Some(Transform::_90), None, Some((1920, 0).into()));
    out2.set_preferred(mode2);
    state.space.map_output(&out2, (1920, 0));

    (event_loop, state, out1, out2)
}

#[test]
fn per_device_profiles_custom_area_and_rotated_pen_display() {
    let (_el, mut state, _out1, _out2) = setup_two_outputs();

    // Register two external tablets: a desk Wacom and a rotated XP-Pen pen display.
    state.tablet_rt.register_device("dev-wacom".into(), "Wacom Intuos Pro M Pen", Some((224.0, 148.0)));
    state.tablet_aspects.insert("dev-wacom".into(), 224.0 / 148.0);
    state.tablet_rt.register_device("dev-xppen".into(), "XP-PEN Artist 22R Pro Pen", Some((476.0, 268.0)));
    state.tablet_aspects.insert("dev-xppen".into(), 476.0 / 268.0);

    // Wacom profile: bound to DP-1, custom active area (right half of tablet), keep_aspect = false.
    let mut wacom = TabletProfile::default();
    wacom.output = "DP-1".into();
    wacom.keep_aspect = false;
    wacom.area_x = 0.5;
    wacom.area_y = 0.0;
    wacom.area_w = 0.5;
    wacom.area_h = 1.0;
    state.wm.settings.tablet.devices.insert("Wacom Intuos Pro M".into(), wacom);

    // XP-Pen profile: bound to HDMI-A-1 (which has Transform::_90 -> logical 1080x1920 at x=1920).
    let mut xppen = TabletProfile::default();
    xppen.output = "HDMI-A-1".into();
    xppen.keep_aspect = true;
    state.wm.settings.tablet.devices.insert("XP-PEN Artist 22R Pro".into(), xppen);

    // Wacom at fx=0.5 (left edge of its custom area) -> x=0 on DP-1.
    let (pt_left, tr1) = state.map_tablet_coords("dev-wacom", 0.5, 0.5, 112.0, 74.0).unwrap();
    assert_eq!(tr1, Transform::Normal);
    assert!(pt_left.x.abs() < 1.0, "expected x≈0, got {}", pt_left.x);
    assert!((pt_left.y - 540.0).abs() < 1.0, "expected y≈540, got {}", pt_left.y);

    // Wacom at fx=1.0 (right edge of custom area) -> x=1919 (clamped) on DP-1.
    let (pt_right, _) = state.map_tablet_coords("dev-wacom", 1.0, 0.5, 224.0, 74.0).unwrap();
    assert!((pt_right.x - 1919.0).abs() <= 1.0, "expected x≈1919, got {}", pt_right.x);

    // XP-Pen on Transform::_90 output (1920x1080 rotated 90° -> logical 1080x1920 at x=1920..3000):
    // Center (0.5, 0.5) should land at center of HDMI-A-1: (1920 + 540, 960).
    let (pt_center, tr2) = state.map_tablet_coords("dev-xppen", 0.5, 0.5, 238.0, 134.0).unwrap();
    assert_eq!(tr2, Transform::_90);
    assert!((pt_center.x - (1920.0 + 540.0)).abs() < 2.0, "got x={}", pt_center.x);
    assert!((pt_center.y - 960.0).abs() < 2.0, "got y={}", pt_center.y);
}

#[test]
fn relative_mode_and_toggle_and_switch_output() {
    let (_el, mut state, _out1, _out2) = setup_two_outputs();
    state.tablet_rt.register_device("dev-huion".into(), "HUION Huion Tablet Pen", Some((254.0, 158.0)));
    state.wm.settings.tablet.output = "DP-1".into();
    state.wm.settings.tablet.relative_mode = false;
    state.wm.settings.tablet.relative_speed = 2.0;

    // Bind Pad Button 0 = toggle-relative, Pad Button 1 = switch-output.
    state.wm.settings.tablet.pad_buttons.insert("0".into(), "toggle-relative".into());
    state.wm.settings.tablet.pad_buttons.insert("1".into(), "switch-output".into());

    // First verify absolute mode puts pen at center of DP-1.
    let (p0, _) = state.map_tablet_coords("dev-huion", 0.5, 0.5, 100.0, 100.0).unwrap();
    assert!((p0.x - 960.0).abs() < 2.0);
    assert!((p0.y - 540.0).abs() < 2.0);

    // Press ExpressKey 0 to toggle relative mode.
    state.handle_tablet_pad_button("dev-huion", "HUION Huion Tablet Pad", 0, ButtonState::Pressed, 100);
    state.handle_tablet_pad_button("dev-huion", "HUION Huion Tablet Pad", 0, ButtonState::Released, 110);
    assert!(state.tablet_rt.live.relative);
    assert_eq!(state.tablet_rt.live.last_pad_button, Some(0));

    // In relative mode, first point sets anchor, second point moves by delta * 6.0 * speed.
    let (r1, _) = state.map_tablet_coords("dev-huion", 0.5, 0.5, 100.0, 100.0).unwrap();
    let (r2, _) = state.map_tablet_coords("dev-huion", 0.55, 0.55, 110.0, 105.0).unwrap();
    assert!((r2.x - (r1.x + 120.0)).abs() < 1.0, "expected dx=120 (10mm*6*2), got {}", r2.x - r1.x);
    assert!((r2.y - (r1.y + 60.0)).abs() < 1.0, "expected dy=60 (5mm*6*2), got {}", r2.y - r1.y);

    // Toggle back to absolute mode, then press ExpressKey 1 to cycle screen!
    state.handle_tablet_pad_button("dev-huion", "HUION Huion Tablet Pad", 0, ButtonState::Pressed, 120);
    assert!(!state.tablet_rt.live.relative);

    state.handle_tablet_pad_button("dev-huion", "HUION Huion Tablet Pad", 1, ButtonState::Pressed, 130);
    assert_eq!(state.tablet_rt.live.last_pad_button, Some(1));
    // Output cycled from DP-1 -> HDMI-A-1 (which starts at x=1920).
    let (cycled, tr) = state.map_tablet_coords("dev-huion", 0.5, 0.5, 100.0, 100.0).unwrap();
    assert_eq!(tr, Transform::_90);
    assert!(cycled.x >= 1920.0, "expected cycled to HDMI-A-1, got x={}", cycled.x);
}

#[test]
fn pad_ring_strip_and_ipc_json_commands() {
    let (_el, mut state, _out1, _out2) = setup_two_outputs();
    state.tablet_rt.register_device("dev-wacom".into(), "Wacom Intuos Pro M Pen", Some((224.0, 148.0)));
    state.wm.settings.tablet.pad_ring_cw = "key:Ctrl+=".into();
    state.wm.settings.tablet.pad_ring_ccw = "key:Ctrl+-".into();
    state.wm.settings.tablet.pad_strip_up = "key:]".into();
    state.wm.settings.tablet.pad_strip_down = "key:[".into();

    // Feed ring wraparound & strip events — should not panic and should keep live state valid.
    state.handle_tablet_pad_ring("dev-wacom", "Wacom Intuos Pro M Pad", 0, 350.0, 200);
    state.handle_tablet_pad_ring("dev-wacom", "Wacom Intuos Pro M Pad", 0, 15.0, 210);
    state.handle_tablet_pad_ring("dev-wacom", "Wacom Intuos Pro M Pad", 0, -1.0, 220);

    state.handle_tablet_pad_strip("dev-wacom", "Wacom Intuos Pro M Pad", 0, 0.5, 230);
    state.handle_tablet_pad_strip("dev-wacom", "Wacom Intuos Pro M Pad", 0, 0.3, 240);
    state.handle_tablet_pad_strip("dev-wacom", "Wacom Intuos Pro M Pad", 0, -1.0, 250);

    // Check IPC command parser & JSON serialization.
    assert_eq!(parse_command("tablet-state").unwrap(), IpcCommand::TabletState);
    assert_eq!(parse_command("tablet-list").unwrap(), IpcCommand::TabletList);

    let list_json = state.format_tablet_list();
    let list_val: serde_json::Value = serde_json::from_str(&list_json).expect("valid tablet-list JSON");
    let arr = list_val.as_array().expect("tablet-list array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], "Wacom Intuos Pro M");
    assert_eq!(arr[0]["width_mm"], 224.0);
    assert_eq!(arr[0]["height_mm"], 148.0);

    let state_json = state.tablet_rt.live.to_json_line();
    let state_val: serde_json::Value = serde_json::from_str(&state_json).expect("valid tablet-state JSON");
    assert_eq!(state_val["in_proximity"], false);
    assert!(state_val.get("pressure").is_some());
    assert!(state_val.get("tilt_x").is_some());
    assert!(state_val.get("ring_mode_name").is_some());
}

#[test]
fn smoothing_palm_rejection_calibration_and_ring_modes() {
    let (_el, mut state, _out1, _out2) = setup_two_outputs();
    state.tablet_rt.register_device("dev-pro".into(), "Wacom Cintiq Pro 16 Pen", Some((344.0, 194.0)));
    state.wm.settings.tablet.output = "DP-1".into();
    state.wm.settings.tablet.keep_aspect = false;
    state.wm.settings.tablet.smoothing = 0.8;
    state.wm.settings.tablet.palm_rejection = true;
    state.wm.settings.tablet.pad_buttons.insert("0".into(), "cycle_ring_mode".into());

    // EMA smoothing should dampen a sudden jump from 0.2 -> 0.8.
    let (p1, _) = state.map_tablet_coords("dev-pro", 0.2, 0.5, 0.0, 0.0).unwrap();
    let (p2, _) = state.map_tablet_coords("dev-pro", 0.8, 0.5, 0.0, 0.0).unwrap();
    assert!((p1.x - 1920.0 * 0.2).abs() < 2.0);
    assert!(p2.x > p1.x + 100.0 && p2.x < 1920.0 * 0.65, "expected smoothed jump, got p2.x={}", p2.x);

    // Palm rejection: active only when pen is in proximity & enabled.
    assert!(!state.should_reject_palm_touch());
    state.tablet_rt.live.in_proximity = true;
    state.tablet_rt.live.device_name = "Wacom Cintiq Pro 16".into();
    assert!(state.should_reject_palm_touch());
    state.wm.settings.tablet.palm_rejection = false;
    assert!(!state.should_reject_palm_touch());

    // Cycling ring mode via ExpressKey 0 advances Zoom -> Brush size -> Undo / Redo.
    state.handle_tablet_pad_button("dev-pro", "Wacom Cintiq Pro 16 Pad", 0, ButtonState::Pressed, 300);
    assert_eq!(state.tablet_rt.live.ring_mode_index, 1);
    assert_eq!(state.tablet_rt.live.ring_mode_name, "Brush size");
    state.handle_tablet_pad_button("dev-pro", "Wacom Cintiq Pro 16 Pad", 0, ButtonState::Pressed, 310);
    assert_eq!(state.tablet_rt.live.ring_mode_index, 2);
    assert_eq!(state.tablet_rt.live.ring_mode_name, "Undo / Redo");
}

#[test]
fn stylus_cursor_is_separate_from_mouse_and_generates_pen_and_eraser_images() {
    let (_el, mut state, _out1, _out2) = setup_two_outputs();
    state.tablet_rt.register_device("dev-wacom".into(), "Wacom Intuos S Pen", Some((152.0, 95.0)));

    // Initially mouse controls cursor (not stylus reticle).
    assert!(!state.should_draw_stylus_cursor());

    // Stylus enters proximity -> dedicated stylus reticle becomes active.
    state.tablet_rt.stylus_cursor_active = true;
    state.tablet_rt.live.device_name = "Wacom Intuos S".into();
    state.tablet_rt.live.tool_type = "pen";
    assert!(state.should_draw_stylus_cursor());

    // Disabling stylus_cursor in config reverts to normal cursor cleanly.
    state.wm.settings.tablet.stylus_cursor = false;
    assert!(!state.should_draw_stylus_cursor());
    state.wm.settings.tablet.stylus_cursor = true;
    assert!(state.should_draw_stylus_cursor());

    // Verify procedural stylus & eraser cursor renderer produces valid non-empty 32x32 centered RGBA.
    let mut cur = favor_comp::cursor::Cursor::load();
    let pen_hover = cur.get_stylus_image(false, false, [59, 130, 246], 1);
    let pen_down = cur.get_stylus_image(false, true, [59, 130, 246], 1);
    let eraser = cur.get_stylus_image(true, false, [59, 130, 246], 1);
    let pen_hidpi = cur.get_stylus_image(false, false, [59, 130, 246], 2);
    assert_eq!((pen_hover.width, pen_hover.height, pen_hover.xhot, pen_hover.yhot), (32, 32, 16, 16));
    assert_eq!((pen_hidpi.width, pen_hidpi.height, pen_hidpi.xhot, pen_hidpi.yhot), (64, 64, 32, 32));
    assert_ne!(pen_hover.pixels_rgba, pen_down.pixels_rgba);
    assert_ne!(pen_hover.pixels_rgba, eraser.pixels_rgba);
    assert!(pen_hover.pixels_rgba.iter().any(|&b| b > 0));
}

/// Touches the four marks with a pen that reports itself off, saves, and checks that the pen then
/// lands where it is aimed.
#[test]
fn calibration_corrects_a_rotated_pen_display_and_is_saved() {
    let (_el, mut state, _out1, _out2) = setup_two_outputs();
    let root = std::env::temp_dir().join(format!("favor-pen-cal-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    state.wm.config_root = root.clone();
    state.builtin_shell = favor_comp::builtin_shell::BuiltinShell::new_enabled();
    let name = "XP-PEN Artist 22R Pro";
    state.tablet_rt.register_device("pen".into(), "XP-PEN Artist 22R Pro Pen", Some((476.0, 268.0)));
    state.tablet_rt.register_device("desk".into(), "Wacom Intuos Pro M Pen", None);
    state.tablet_aspects.insert("pen".into(), 476.0 / 268.0);

    assert!(state.start_pen_calibration(name).is_err(), "no screen chosen for the pen");
    let prof = TabletProfile { output: "HDMI-A-1".into(), ..TabletProfile::default() };
    state.wm.settings.tablet.devices.insert(name.into(), prof);

    // The mapping is affine: three points give the tablet's report for any place of the screen.
    let mut at = |x, y| state.map_tablet_coords("pen", x, y, 0.0, 0.0).unwrap().0;
    let (o, ex, ey) = (at(0.3, 0.3), at(0.7, 0.3), at(0.3, 0.7));
    let (ux, uy, vx, vy) = (ex.x - o.x, ex.y - o.y, ey.x - o.x, ey.y - o.y);
    let det = ux * vy - vx * uy;
    let report = |x: f64, y: f64| {
        let (dx, dy) = (x - o.x, y - o.y);
        let (a, b) = ((dx * vy - vx * dy) / det, (ux * dy - dx * uy) / det);
        // The error of the display.
        ((0.3 + 0.4 * a) * 1.008 + 0.01, (0.3 + 0.4 * b) - 0.012)
    };

    assert!(matches!(parse_command("pen-connect"), Ok(IpcCommand::PenConnect)));
    assert!(matches!(parse_command("tablet-calibrate XP-PEN Artist"), Ok(IpcCommand::TabletCalibrate(n)) if n == "XP-PEN Artist"));
    state.start_pen_calibration(name).unwrap();
    assert!(state.is_calibrating_pen() && state.tablet_rt.live.to_json_line().contains("\"calibrating\":true"));
    let marks = favor_shell::pen_calibration::mark_points(1080.0, 1920.0);
    // Another tablet's pen does not take part.
    let (x, y) = report(1920.0 + marks[0].0 as f64, marks[0].1 as f64);
    state.calibration_pen_down("desk", x, y);
    state.calibration_pen_up();
    assert_eq!(state.pen_calibration.as_ref().unwrap().step(), 0);
    for (mx, my) in marks {
        let (x, y) = report(1920.0 + mx as f64, my as f64);
        state.calibration_pen_down("pen", x, y);
        state.calibration_pen_motion("pen", x + 0.0005, y);
        state.calibration_pen_up();
    }
    state.calibration_confirm();
    assert!(!state.is_calibrating_pen());

    let (x, y) = report(1920.0 + 700.0, 1200.0);
    let p = state.map_tablet_coords("pen", x, y, 0.0, 0.0).unwrap().0;
    assert!((p.x - 2620.0).hypot(p.y - 1200.0) < 2.0, "{p:?}");
    let saved = favor_config::Settings::load(&root);
    assert!(saved.tablet.devices[name].is_calibrated());
    assert!(!saved.tablet.as_profile().is_calibrated(), "only this display is corrected");

    // Cancelling keeps what was there; a lost tablet ends it.
    state.start_pen_calibration(name).unwrap();
    state.end_pen_calibration(false);
    assert!(state.wm.settings.tablet.devices[name].is_calibrated());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_pen_is_a_finger_or_a_mouse_as_chosen() {
    let (_el, mut state, _out1, _out2) = setup_two_outputs();
    state.tablet_rt.register_device("dev-pen".into(), "Some Built-in Pen", None);
    let at = (400.0, 300.0).into();
    assert!(!state.pen_is_finger("dev-pen", at), "a tablet on the desk starts as a mouse");
    state.tablet_rt.on_screen.insert("Some Built-in".into(), true);
    assert!(state.pen_is_finger("dev-pen", at), "a pen on the screen starts as a finger");
    state.wm.settings.tablet.finger = Some(false);
    assert!(!state.pen_is_finger("dev-pen", at));
    state.wm.settings.tablet.finger = Some(true);
    assert!(state.pen_is_finger("dev-pen", at));
    state.wm.settings.tablet.relative_mode = true;
    assert!(!state.pen_is_finger("dev-pen", at), "moved like a mouse it is one");
}

#[test]
fn a_press_told_from_afar_types_nothing_and_at_the_screen_does_what_was_chosen() {
    use favor_comp::pen_button::PenPress;
    use smithay::backend::input::{TabletToolCapabilities, TabletToolDescriptor, TabletToolType};
    let (_el, mut state, _out1, _out2) = setup_two_outputs();
    state.tablet_rt.register_device("dev-pen".into(), "Some Built-in Pen", None);
    state.wm.settings.tablet.stylus_buttons.insert("1".into(), "toggle_relative".into());
    let moved_as_mouse = |s: &FavorState<HeadlessBackend>| s.effective_tablet_profile("dev-pen").relative_mode;
    state.pen_pressed(PenPress::Once, 1);
    assert!(!moved_as_mouse(&state), "nothing plays and the pen is away");
    let pen = TabletToolDescriptor { tool_type: TabletToolType::Pen, hardware_serial: 1, hardware_id_wacom: 0, capabilities: TabletToolCapabilities::empty() };
    state.tablet_rt.tool_near = Some(("dev-pen".into(), pen));
    state.pen_pressed(PenPress::Twice, 2);
    assert!(!moved_as_mouse(&state), "the other button");
    state.pen_pressed(PenPress::Once, 3);
    assert!(moved_as_mouse(&state));
    assert!(state.tablet_rt.held_mouse_buttons.is_empty() && state.tablet_rt.held_chords.is_empty(), "nothing stays held");
    state.tablet_rt.unregister_device("dev-pen");
    assert!(state.tablet_rt.tool_near.is_none());
}
