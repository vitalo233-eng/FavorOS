use std::{
    collections::HashMap,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::Arc,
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
    focus::PointerFocusTarget,
    frame_stats::BackendKind,
    render::output_elements,
    state::{Backend, ClientState, FavorState},
};
use favor_config::DockPosition;
use favor_shell::dock_preview::{
    DOCK_PREVIEW_HIDE_DELAY, DOCK_PREVIEW_SHOW_DELAY, SHADOW_PAD_TOP, SHADOW_PAD_X,
};

const OUTPUT_NAME: &str = "Virtual-1";
const PHYS_W: i32 = 1600;
const PHYS_H: i32 = 1000;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const KEY_ESC: u32 = 1;
const ID_DISPLAY: u32 = 1;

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

fn write_wl_msg(stream: &mut UnixStream, object_id: u32, opcode: u16, payload: &[u32]) {
    let total_bytes = (8 + payload.len() * 4) as u16;
    let size_and_op = ((total_bytes as u32) << 16) | (opcode as u32);
    let mut bytes = Vec::with_capacity(total_bytes as usize);
    bytes.extend_from_slice(&object_id.to_ne_bytes());
    bytes.extend_from_slice(&size_and_op.to_ne_bytes());
    for word in payload {
        bytes.extend_from_slice(&word.to_ne_bytes());
    }
    stream.write_all(&bytes).expect("write wayland message");
}

fn encode_wl_string(s: &str) -> Vec<u32> {
    let mut raw = s.as_bytes().to_vec();
    raw.push(0);
    let len = raw.len() as u32;
    while !raw.len().is_multiple_of(4) {
        raw.push(0);
    }
    let mut words = Vec::with_capacity(1 + raw.len() / 4);
    words.push(len);
    for chunk in raw.as_chunks::<4>().0 {
        words.push(u32::from_ne_bytes(*chunk));
    }
    words
}

struct TestClient {
    sock: UnixStream,
    buf: Vec<u8>,
    next_id: u32,
    registry_id: u32,
    compositor_id: u32,
    xdg_wm_base_id: u32,
    single_pixel_mgr_id: u32,
    viewporter_id: u32,
    surface_id: u32,
    viewport_obj_id: Option<u32>,
    xdg_surface_id: u32,
    xdg_toplevel_id: u32,
    globals: HashMap<String, (u32, u32)>,
    last_configure_serial: Option<u32>,
    close_received: bool,
}

impl TestClient {
    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn connect(
        event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>,
        state: &mut FavorState<HeadlessBackend>,
    ) -> Self {
        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        client_sock
            .set_nonblocking(true)
            .expect("set client socket nonblocking");
        state
            .display_handle
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert_client");

        let mut client = Self {
            sock: client_sock,
            buf: Vec::new(),
            next_id: 2,
            registry_id: 0,
            compositor_id: 0,
            xdg_wm_base_id: 0,
            single_pixel_mgr_id: 0,
            viewporter_id: 0,
            surface_id: 0,
            viewport_obj_id: None,
            xdg_surface_id: 0,
            xdg_toplevel_id: 0,
            globals: HashMap::new(),
            last_configure_serial: None,
            close_received: false,
        };

        client.registry_id = client.alloc_id();
        write_wl_msg(&mut client.sock, ID_DISPLAY, 1, &[client.registry_id]);
        client.roundtrip(event_loop, state);

        client.compositor_id = client.bind_global("wl_compositor", 5);
        client.xdg_wm_base_id = client.bind_global("xdg_wm_base", 5);
        client.single_pixel_mgr_id = client.bind_global("wp_single_pixel_buffer_manager_v1", 1);
        client.viewporter_id = client.bind_global("wp_viewporter", 1);
        client.roundtrip(event_loop, state);
        client
    }

    fn bind_global(&mut self, iface: &str, max_ver: u32) -> u32 {
        let &(name, ver) = self
            .globals
            .get(iface)
            .unwrap_or_else(|| panic!("global '{iface}' not advertised"));
        let new_id = self.alloc_id();
        let mut payload = vec![name];
        payload.extend(encode_wl_string(iface));
        payload.push(ver.min(max_ver));
        payload.push(new_id);
        write_wl_msg(&mut self.sock, self.registry_id, 0, &payload);
        new_id
    }

    fn create_and_map(
        &mut self,
        app_id: &str,
        title: &str,
        width: i32,
        height: i32,
        event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>,
        state: &mut FavorState<HeadlessBackend>,
    ) -> u64 {
        let before: Vec<u64> = state.wm.windows.iter().map(|w| w.id).collect();
        self.surface_id = self.alloc_id();
        self.xdg_surface_id = self.alloc_id();
        self.xdg_toplevel_id = self.alloc_id();
        write_wl_msg(&mut self.sock, self.compositor_id, 0, &[self.surface_id]);
        write_wl_msg(
            &mut self.sock,
            self.xdg_wm_base_id,
            2,
            &[self.xdg_surface_id, self.surface_id],
        );
        write_wl_msg(
            &mut self.sock,
            self.xdg_surface_id,
            1,
            &[self.xdg_toplevel_id],
        );
        let title_payload = encode_wl_string(title);
        write_wl_msg(&mut self.sock, self.xdg_toplevel_id, 2, &title_payload);
        let app_payload = encode_wl_string(app_id);
        write_wl_msg(&mut self.sock, self.xdg_toplevel_id, 3, &app_payload);
        write_wl_msg(&mut self.sock, self.surface_id, 6, &[]);
        self.roundtrip(event_loop, state);

        if let Some(serial) = self.last_configure_serial.take() {
            write_wl_msg(&mut self.sock, self.xdg_surface_id, 4, &[serial]);
        }
        let buf_id = self.alloc_id();
        write_wl_msg(
            &mut self.sock,
            self.single_pixel_mgr_id,
            1,
            &[buf_id, 0x3030_3030, 0x4848_4848, 0x7070_7070, u32::MAX],
        );
        let viewport_id = self.alloc_id();
        write_wl_msg(&mut self.sock, self.viewporter_id, 1, &[viewport_id, self.surface_id]);
        self.viewport_obj_id = Some(viewport_id);
        write_wl_msg(&mut self.sock, viewport_id, 2, &[width as u32, height as u32]);
        write_wl_msg(&mut self.sock, self.surface_id, 1, &[buf_id, 0, 0]);
        write_wl_msg(&mut self.sock, self.surface_id, 6, &[]);
        self.roundtrip(event_loop, state);

        state
            .wm
            .windows
            .iter()
            .find(|w| !before.contains(&w.id))
            .expect("new window registered in WM")
            .id
    }

    fn roundtrip(
        &mut self,
        event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>,
        state: &mut FavorState<HeadlessBackend>,
    ) {
        let sync_id = self.alloc_id();
        write_wl_msg(&mut self.sock, ID_DISPLAY, 0, &[sync_id]);
        for _ in 0..80 {
            event_loop
                .dispatch(Some(Duration::from_millis(1)), state)
                .expect("dispatch event_loop");
            state.display_handle.flush_clients().expect("flush_clients");
            let mut tmp = [0u8; 4096];
            loop {
                match self.sock.read(&mut tmp) {
                    Ok(0) => break,
                    Ok(n) => self.buf.extend_from_slice(&tmp[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("client socket read error: {e}"),
                }
            }
            let mut done = false;
            while self.buf.len() >= 8 {
                let obj = u32::from_ne_bytes(self.buf[0..4].try_into().unwrap());
                let size_op = u32::from_ne_bytes(self.buf[4..8].try_into().unwrap());
                let size = (size_op >> 16) as usize;
                let opcode = (size_op & 0xffff) as u16;
                if size < 8 || self.buf.len() < size {
                    break;
                }
                let payload = self.buf[8..size].to_vec();
                self.buf.drain(..size);
                if obj == sync_id && opcode == 0 {
                    done = true;
                } else if obj == self.registry_id && opcode == 0 && payload.len() >= 12 {
                    let name = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                    let str_len = u32::from_ne_bytes(payload[4..8].try_into().unwrap()) as usize;
                    let padded = (str_len + 3) & !3;
                    if payload.len() >= 8 + padded + 4 && str_len > 0 {
                        let iface =
                            String::from_utf8_lossy(&payload[8..8 + str_len - 1]).into_owned();
                        let ver = u32::from_ne_bytes(
                            payload[8 + padded..12 + padded].try_into().unwrap(),
                        );
                        self.globals.insert(iface, (name, ver));
                    }
                } else if obj == self.xdg_surface_id && opcode == 0 && payload.len() >= 4 {
                    let serial = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                    self.last_configure_serial = Some(serial);
                } else if obj == self.xdg_toplevel_id && opcode == 1 {
                    self.close_received = true;
                }
            }
            if done {
                return;
            }
        }
        panic!("roundtrip timed out");
    }
}

fn setup_compositor(
    animations: bool,
) -> (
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
    state.wm.settings.appearance.animations = animations;
    state.wm.settings.dock.window_previews = true;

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
        make: "FavorOS".to_string(),
        model: "Headless".to_string(),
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

fn dock_icon_center(state: &FavorState<HeadlessBackend>, app_id: &str) -> (f64, f64) {
    let r = state
        .builtin_shell
        .dock()
        .expect("dock")
        .icon_rect_for_app(app_id)
        .expect("icon rect for app");
    ((r.x + r.w * 0.5) as f64, (r.y + r.h * 0.5) as f64)
}

#[test]
fn dock_preview_hover_delay_slide_peek_select_close_and_minimized_snapshot() {
    let (mut event_loop, mut state, output) = setup_compositor(false);
    let mut pixman = PixmanRenderer::new().expect("create PixmanRenderer");

    // Spawn 2 terminal windows (one on ws 1, one minimized on ws 2) and 1 files window on ws 1.
    let mut term1 = TestClient::connect(&mut event_loop, &mut state);
    let term1_id = term1.create_and_map(
        "favor-terminal",
        "Term One",
        900,
        560,
        &mut event_loop,
        &mut state,
    );
    let mut term2 = TestClient::connect(&mut event_loop, &mut state);
    let term2_id = term2.create_and_map(
        "favor-terminal",
        "Term Two",
        800,
        500,
        &mut event_loop,
        &mut state,
    );
    let mut files = TestClient::connect(&mut event_loop, &mut state);
    let files_id = files.create_and_map(
        "favor-files",
        "Files — Home",
        1000,
        640,
        &mut event_loop,
        &mut state,
    );

    // Move term2 to workspace 2 and minimize it; capture its pre-minimize thumbnail snapshot.
    state
        .wm_move_window_to_workspace(term2_id, 2, false)
        .expect("move term2 to ws 2");
    state
        .wm_minimize_window(term2_id)
        .expect("minimize term2");
    let out_geo = state.space.output_geometry(&output).unwrap();
    state.builtin_shell.capture_pending_thumbnails(
        &output,
        out_geo,
        Some(OUTPUT_NAME),
        &state.space,
        &state.wm,
        &mut state.background,
        &mut state.shader_cache,
        &mut pixman,
    );
    assert!(
        state.builtin_shell.cached_minimized_thumb(term2_id).is_some(),
        "minimizing a window must capture and retain its last-frame thumbnail"
    );

    state.prepare_shell_render(&output, &mut pixman);

    // 1. Hover favor-terminal on dock -> stays closed before 350 ms, opens at >= 350 ms.
    let (tx, ty) = dock_icon_center(&state, "favor-terminal");
    let (fx, fy) = dock_icon_center(&state, "favor-files");
    inject_pointer_motion(&mut state, tx, ty, 10);
    assert!(!state.builtin_shell.is_dock_preview_open());

    let now: Duration = state.clock.now().into();
    state.shell_tick_animations_at(now + DOCK_PREVIEW_SHOW_DELAY - Duration::from_millis(10));
    assert!(!state.builtin_shell.is_dock_preview_open());

    state.shell_tick_animations_at(now + DOCK_PREVIEW_SHOW_DELAY + Duration::from_millis(5));
    assert!(state.builtin_shell.is_dock_preview_open());
    assert_eq!(
        state.builtin_shell.dock_preview().unwrap().app_id(),
        Some("favor-terminal")
    );
    assert_eq!(state.builtin_shell.dock_preview().unwrap().items().len(), 2);

    // Capture live thumbnails for visible preview cards and render through Pixman.
    assert!(state.builtin_shell.needs_thumbnail_capture());
    state.builtin_shell.capture_pending_thumbnails(
        &output,
        out_geo,
        Some(OUTPUT_NAME),
        &state.space,
        &state.wm,
        &mut state.background,
        &mut state.shader_cache,
        &mut pixman,
    );
    state.prepare_shell_render(&output, &mut pixman);

    // 2. Slide to favor-files while preview is open -> switches IMMEDIATELY without 350 ms delay!
    inject_pointer_motion(&mut state, fx, fy, 40);
    assert!(state.builtin_shell.is_dock_preview_open());
    assert_eq!(
        state.builtin_shell.dock_preview().unwrap().app_id(),
        Some("favor-files")
    );
    assert_eq!(
        state.builtin_shell.dock_preview().unwrap().items()[0].window_id,
        files_id
    );

    // Slide back to favor-terminal immediately.
    inject_pointer_motion(&mut state, tx, ty, 50);
    assert_eq!(
        state.builtin_shell.dock_preview().unwrap().app_id(),
        Some("favor-terminal")
    );
    state.prepare_shell_render(&output, &mut pixman);

    // 3. Move pointer onto card 1 (term2 — minimized on workspace 2): hits DockPreview and triggers Aero Peek.
    let (card1_center, card0_close) = {
        let dp = state.builtin_shell.dock_preview().unwrap();
        let wr = dp.window_rect();
        let c0 = &dp.layout().cards[0];
        let c1 = &dp.layout().cards[1];
        let x0 = wr.x + SHADOW_PAD_X + 12.0;
        let y0 = wr.y + SHADOW_PAD_TOP + 12.0;
        let x1 = x0 + c0.card_w + 10.0;
        (
            ((x1 + c1.card_w * 0.5) as f64, (y0 + c1.card_h * 0.6) as f64),
            ((x0 + c0.card_w - 8.0 - 10.0) as f64, (y0 + 8.0 + 12.0) as f64),
        )
    };
    assert!(matches!(
        state.surface_under(card1_center.into()),
        Some((PointerFocusTarget::ShellLayer(ShellLayerId::DockPreview), _))
    ));
    inject_pointer_motion(&mut state, card1_center.0, card1_center.1, 60);
    assert_eq!(
        state.builtin_shell.window_peek_state(),
        Some((term2_id, 1.0)),
        "hovering a preview card must activate Aero Peek for that window"
    );

    // Render output with Aero Peek active to verify compositor render path.
    let (elems, _) = output_elements(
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
    assert!(!elems.is_empty());

    // 4. Click card 1 -> activates term2 (switches to workspace 2, unminimizes it) and closes preview!
    inject_pointer_button(&mut state, BTN_LEFT, true, 70);
    inject_pointer_button(&mut state, BTN_LEFT, false, 80);
    assert!(!state.builtin_shell.is_dock_preview_open());
    assert_eq!(state.builtin_shell.window_peek_state(), None);
    assert_eq!(state.wm.workspaces.active(), 2);
    assert_eq!(state.wm.active_window_id, Some(term2_id));
    assert!(!state.wm.window_by_id(term2_id).unwrap().minimized);
    assert!(
        state.builtin_shell.cached_minimized_thumb(term2_id).is_none(),
        "unminimizing must clear cached pre-minimize thumbnail"
    );

    // 5. Clicking a multi-window dock icon when preview is closed opens the preview popover!
    inject_pointer_motion(&mut state, tx, ty, 100);
    inject_pointer_button(&mut state, BTN_LEFT, true, 110);
    inject_pointer_button(&mut state, BTN_LEFT, false, 120);
    assert!(
        state.builtin_shell.is_dock_preview_open(),
        "clicking a multi-window dock app must open its preview popover first"
    );
    state.prepare_shell_render(&output, &mut pixman);

    // 6. Click ✕ on card 0 (term1) -> sends xdg_toplevel.close to term1 client!
    inject_pointer_motion(&mut state, card0_close.0, card0_close.1, 130);
    inject_pointer_button(&mut state, BTN_LEFT, true, 140);
    inject_pointer_button(&mut state, BTN_LEFT, false, 150);
    term1.roundtrip(&mut event_loop, &mut state);
    assert!(
        term1.close_received,
        "clicking close button on preview card must send close to client"
    );

    // Middle-click card 1 (term2) -> sends xdg_toplevel.close to term2 client!
    inject_pointer_motion(&mut state, card1_center.0, card1_center.1, 160);
    inject_pointer_button(&mut state, BTN_MIDDLE, true, 170);
    inject_pointer_button(&mut state, BTN_MIDDLE, false, 180);
    term2.roundtrip(&mut event_loop, &mut state);
    assert!(
        term2.close_received,
        "middle-clicking a preview card must send close to client"
    );

    // 7. Escape closes the preview popover.
    inject_key(&mut state, KEY_ESC, true, 190);
    inject_key(&mut state, KEY_ESC, false, 200);
    assert!(!state.builtin_shell.is_dock_preview_open());

    // 8. Re-open via click, then click outside -> closes preview.
    inject_pointer_motion(&mut state, tx, ty, 210);
    inject_pointer_button(&mut state, BTN_LEFT, true, 220);
    inject_pointer_button(&mut state, BTN_LEFT, false, 230);
    assert!(state.builtin_shell.is_dock_preview_open());
    inject_pointer_motion(&mut state, 200.0, 200.0, 240);
    inject_pointer_button(&mut state, BTN_LEFT, true, 250);
    inject_pointer_button(&mut state, BTN_LEFT, false, 260);
    assert!(!state.builtin_shell.is_dock_preview_open());

    // 9. Open via hover, leave dock -> stays open during 250 ms grace period, then closes.
    inject_pointer_motion(&mut state, tx, ty, 270);
    let t_hover: Duration = state.clock.now().into();
    state.shell_tick_animations_at(t_hover + DOCK_PREVIEW_SHOW_DELAY + Duration::from_millis(5));
    assert!(state.builtin_shell.is_dock_preview_open());
    inject_pointer_motion(&mut state, 200.0, 200.0, 280);
    let t_leave: Duration = state.clock.now().into();
    state.shell_tick_animations_at(t_leave + Duration::from_millis(100));
    assert!(
        state.builtin_shell.is_dock_preview_open(),
        "preview must stay open during 250 ms hide grace delay"
    );
    state.shell_tick_animations_at(t_leave + DOCK_PREVIEW_HIDE_DELAY + Duration::from_millis(5));
    assert!(!state.builtin_shell.is_dock_preview_open());

    // 10. Right-clicking dock icon closes preview and opens context menu; disabling setting disables previews.
    inject_pointer_motion(&mut state, tx, ty, 300);
    inject_pointer_button(&mut state, BTN_LEFT, true, 310);
    inject_pointer_button(&mut state, BTN_LEFT, false, 320);
    assert!(state.builtin_shell.is_dock_preview_open());
    inject_pointer_button(&mut state, BTN_RIGHT, true, 330);
    inject_pointer_button(&mut state, BTN_RIGHT, false, 340);
    assert!(!state.builtin_shell.is_dock_preview_open());
    assert!(state.builtin_shell.is_context_menu_open());
    inject_key(&mut state, KEY_ESC, true, 350);
    inject_key(&mut state, KEY_ESC, false, 360);

    // Vertical Left dock opens preview vertically to the right of the dock.
    state.wm.settings.dock.position = DockPosition::Left;
    state.on_shell_settings_changed();
    let (ltx, lty) = dock_icon_center(&state, "favor-terminal");
    inject_pointer_motion(&mut state, ltx, lty, 370);
    inject_pointer_button(&mut state, BTN_LEFT, true, 380);
    inject_pointer_button(&mut state, BTN_LEFT, false, 390);
    assert!(state.builtin_shell.is_dock_preview_open());
    assert!(state.builtin_shell.dock_preview().unwrap().layout().vertical);

    // Turning off window_previews closes preview and prevents re-opening.
    state.wm.settings.dock.window_previews = false;
    state.on_shell_settings_changed();
    assert!(!state.builtin_shell.is_dock_preview_open());
    inject_pointer_motion(&mut state, ltx, lty, 400);
    let t_off: Duration = state.clock.now().into();
    state.shell_tick_animations_at(t_off + DOCK_PREVIEW_SHOW_DELAY + Duration::from_millis(50));
    assert!(!state.builtin_shell.is_dock_preview_open());
    let _ = term1_id;
}

/// Without previews one click brings a program with all its windows (ticket 73); the next click
/// goes to its next window.
#[test]
fn a_click_brings_all_windows_of_the_program_without_previews() {
    let (mut event_loop, mut state, output) = setup_compositor(false);
    let mut pixman = PixmanRenderer::new().expect("create PixmanRenderer");
    state.wm.settings.dock.window_previews = false;
    state.on_shell_settings_changed();
    let mut clients = Vec::new();
    let mut open = |app: &str, w: i32, h: i32| {
        let mut c = TestClient::connect(&mut event_loop, &mut state);
        let id = c.create_and_map(app, app, w, h, &mut event_loop, &mut state);
        clients.push(c);
        id
    };
    let (main, away, small, other) =
        (open("favor-terminal", 900, 560), open("favor-terminal", 700, 400), open("favor-terminal", 300, 400), open("favor-files", 1000, 640));
    state.wm_minimize_window(away).unwrap();
    state.wm_focus_window(other).unwrap();
    state.prepare_shell_render(&output, &mut pixman);
    let (x, y) = dock_icon_center(&state, "favor-terminal");
    let mut t = 10;
    let mut click = |state: &mut FavorState<HeadlessBackend>| {
        inject_pointer_motion(state, x, y, t);
        inject_pointer_button(state, BTN_LEFT, true, t + 10);
        inject_pointer_button(state, BTN_LEFT, false, t + 20);
        t += 1000;
    };
    let order = |s: &FavorState<HeadlessBackend>| s.wm.windows.iter().filter(|w| !w.minimized).map(|w| w.id).collect::<Vec<_>>();
    assert_eq!(order(&state), [main, small, other]);
    click(&mut state);
    assert_eq!(order(&state), [other, main, small], "both are above the other program");
    assert_eq!(state.wm.active_window_id, Some(small));
    assert!(state.wm.window_by_id(away).unwrap().minimized, "what was put away stays there");
    click(&mut state);
    assert_eq!(state.wm.active_window_id, Some(main));
    assert_eq!(order(&state), [other, small, main]);
}
