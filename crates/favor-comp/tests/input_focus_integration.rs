use std::{
    collections::HashMap,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::Arc,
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
    output::{Mode as OutputMode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{protocol::wl_surface::WlSurface, Display},
    },
    utils::{Logical, Point, Transform},
    wayland::seat::WaylandFocus,
};

use favor_comp::{
    frame_stats::BackendKind,
    render::{output_elements, OutputRenderElements},
    state::{Backend, ClientState, FavorState},
    wm::{SnapZone, WindowSnapState},
};

const OUTPUT_NAME: &str = "headless-1";
const OUTPUT_W: i32 = 1280;
const OUTPUT_H: i32 = 800;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const KEY_LEFTMETA: u32 = 125;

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

/// Minimal Wayland wire message encoder (host endianness, 32-bit word aligned).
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

const ID_DISPLAY: u32 = 1;

#[derive(Debug, Default)]
struct ClientEvents {
    pointer_enters: Vec<(u32, u32)>,        // (serial, surface_id)
    pointer_leaves: Vec<(u32, u32)>,        // (serial, surface_id)
    pointer_buttons: Vec<(u32, u32, u32)>,  // (serial, button, state)
    keyboard_enters: Vec<(u32, u32)>,       // (serial, surface_id)
    keyboard_leaves: Vec<(u32, u32)>,       // (serial, surface_id)
    toplevel_configures: Vec<Vec<u32>>,     // xdg_toplevel.configure states arrays
    toplevel_configure_sizes: Vec<(i32, i32)>, // xdg_toplevel.configure (width, height)
    xdg_surface_configures: Vec<u32>,       // xdg_surface.configure serials
    pings: Vec<u32>,                        // xdg_wm_base.ping serials
    popup_configures: Vec<(i32, i32, i32, i32)>, // xdg_popup.configure (x, y, width, height)
}

struct TestClient {
    sock: UnixStream,
    buf: Vec<u8>,
    next_id: u32,
    registry_id: u32,
    compositor_id: u32,
    seat_id: u32,
    xdg_wm_base_id: u32,
    single_pixel_mgr_id: u32,
    viewporter_id: u32,
    pointer_id: u32,
    keyboard_id: u32,
    surface_id: u32,
    viewport_obj_id: Option<u32>,
    xdg_surface_id: u32,
    xdg_toplevel_id: u32,
    popup_id: u32,
    globals: HashMap<String, (u32, u32)>,
    events: ClientEvents,
    /// Every event: object, opcode, arguments.
    raw: Vec<(u32, u16, Vec<u8>)>,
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
            seat_id: 0,
            xdg_wm_base_id: 0,
            single_pixel_mgr_id: 0,
            viewporter_id: 0,
            pointer_id: 0,
            keyboard_id: 0,
            surface_id: 0,
            viewport_obj_id: None,
            xdg_surface_id: 0,
            xdg_toplevel_id: 0,
            popup_id: 0,
            globals: HashMap::new(),
            events: ClientEvents::default(),
            raw: Vec::new(),
        };

        // wl_display.get_registry
        client.registry_id = client.alloc_id();
        write_wl_msg(&mut client.sock, ID_DISPLAY, 1, &[client.registry_id]);
        client.roundtrip(event_loop, state);

        // Bind core globals using sequential object IDs.
        client.compositor_id = client.bind_global("wl_compositor", 5);
        client.seat_id = client.bind_global("wl_seat", 7);
        client.xdg_wm_base_id = client.bind_global("xdg_wm_base", 5);
        client.single_pixel_mgr_id = client.bind_global("wp_single_pixel_buffer_manager_v1", 1);
        client.viewporter_id = client.bind_global("wp_viewporter", 1);

        // Acquire wl_pointer (opcode 0) and wl_keyboard (opcode 1) on wl_seat.
        client.pointer_id = client.alloc_id();
        client.keyboard_id = client.alloc_id();
        write_wl_msg(&mut client.sock, client.seat_id, 0, &[client.pointer_id]);
        write_wl_msg(&mut client.sock, client.seat_id, 1, &[client.keyboard_id]);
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

    fn create_toplevel_initial_commit(
        &mut self,
        event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>,
        state: &mut FavorState<HeadlessBackend>,
    ) {
        self.surface_id = self.alloc_id();
        self.xdg_surface_id = self.alloc_id();
        self.xdg_toplevel_id = self.alloc_id();
        // wl_compositor.create_surface
        write_wl_msg(&mut self.sock, self.compositor_id, 0, &[self.surface_id]);
        // xdg_wm_base.get_xdg_surface -> opcode 2
        write_wl_msg(
            &mut self.sock,
            self.xdg_wm_base_id,
            2,
            &[self.xdg_surface_id, self.surface_id],
        );
        // xdg_surface.get_toplevel -> opcode 1
        write_wl_msg(
            &mut self.sock,
            self.xdg_surface_id,
            1,
            &[self.xdg_toplevel_id],
        );
        // Initial empty wl_surface.commit() -> opcode 6
        write_wl_msg(&mut self.sock, self.surface_id, 6, &[]);
        self.roundtrip(event_loop, state);
    }

    fn commit_buffer(
        &mut self,
        width: i32,
        height: i32,
        event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>,
        state: &mut FavorState<HeadlessBackend>,
    ) {
        if let Some(&serial) = self.events.xdg_surface_configures.last() {
            // xdg_surface.ack_configure(serial) -> opcode 4
            write_wl_msg(&mut self.sock, self.xdg_surface_id, 4, &[serial]);
        }
        let buf_id = self.alloc_id();
        // wp_single_pixel_buffer_manager_v1.create_u32_rgba_buffer -> opcode 1
        write_wl_msg(
            &mut self.sock,
            self.single_pixel_mgr_id,
            1,
            &[buf_id, 0x3333_3333, 0x5555_5555, 0x8888_8888, u32::MAX],
        );
        let viewport_id = match self.viewport_obj_id {
            Some(id) => id,
            None => {
                let id = self.alloc_id();
                // wp_viewporter.get_viewport -> opcode 1
                write_wl_msg(
                    &mut self.sock,
                    self.viewporter_id,
                    1,
                    &[id, self.surface_id],
                );
                self.viewport_obj_id = Some(id);
                id
            }
        };
        // wp_viewport.set_destination(width, height) -> opcode 2
        write_wl_msg(&mut self.sock, viewport_id, 2, &[width as u32, height as u32]);
        // wl_surface.attach(buf_id, 0, 0) -> opcode 1
        write_wl_msg(&mut self.sock, self.surface_id, 1, &[buf_id, 0, 0]);
        // wl_surface.commit() -> opcode 6
        write_wl_msg(&mut self.sock, self.surface_id, 6, &[]);
        self.roundtrip(event_loop, state);
    }

    fn commit_frame(
        &mut self,
        event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>,
        state: &mut FavorState<HeadlessBackend>,
    ) {
        write_wl_msg(&mut self.sock, self.surface_id, 6, &[]);
        self.roundtrip(event_loop, state);
    }

    /// The program asks to minimize its window.
    fn set_fullscreen(&mut self) {
        write_wl_msg(&mut self.sock, self.xdg_toplevel_id, 11, &[0]);
    }

    fn set_minimized(&mut self) {
        write_wl_msg(&mut self.sock, self.xdg_toplevel_id, 13, &[]);
    }

    fn send_toplevel_move(
        &mut self,
        serial: u32,
        event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>,
        state: &mut FavorState<HeadlessBackend>,
    ) {
        // xdg_toplevel.move(seat, serial) -> opcode 5
        write_wl_msg(&mut self.sock, self.xdg_toplevel_id, 5, &[self.seat_id, serial]);
        self.roundtrip(event_loop, state);
    }

    fn clear_events(&mut self) {
        self.events.pointer_enters.clear();
        self.events.pointer_leaves.clear();
        self.events.pointer_buttons.clear();
        self.events.keyboard_enters.clear();
        self.events.keyboard_leaves.clear();
        self.events.toplevel_configures.clear();
        self.events.toplevel_configure_sizes.clear();
    }

    fn roundtrip(
        &mut self,
        event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>,
        state: &mut FavorState<HeadlessBackend>,
    ) {
        let sync_id = self.alloc_id();
        write_wl_msg(&mut self.sock, ID_DISPLAY, 0, &[sync_id]);

        let mut done = false;
        for _ in 0..32 {
            event_loop
                .dispatch(Some(Duration::from_millis(2)), state)
                .expect("dispatch event loop");
            state.space.refresh();
            state.display_handle.flush_clients().expect("flush clients");
            if self.drain_events(Some(sync_id)) {
                done = true;
                break;
            }
        }
        assert!(done, "Wayland roundtrip sync_id={sync_id} timed out");
    }

    fn drain_events(&mut self, wait_sync_id: Option<u32>) -> bool {
        let mut chunk = [0u8; 8192];
        loop {
            match self.sock.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("read from client socket failed: {err}"),
            }
        }

        let mut sync_done = false;
        let mut cursor = 0usize;
        while self.buf.len().saturating_sub(cursor) >= 8 {
            let obj_id = u32::from_ne_bytes(self.buf[cursor..cursor + 4].try_into().unwrap());
            let word1 = u32::from_ne_bytes(self.buf[cursor + 4..cursor + 8].try_into().unwrap());
            let opcode = (word1 & 0xFFFF) as u16;
            let size = (word1 >> 16) as usize;
            if size < 8 || self.buf.len().saturating_sub(cursor) < size {
                break;
            }
            let payload = &self.buf[cursor + 8..cursor + size];
            cursor += size;
            self.raw.push((obj_id, opcode, payload.to_vec()));

            if wait_sync_id == Some(obj_id) && opcode == 0 {
                sync_done = true;
            } else if obj_id == self.registry_id && opcode == 0 && payload.len() >= 12 {
                let name = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                let str_len = u32::from_ne_bytes(payload[4..8].try_into().unwrap()) as usize;
                let padded = (str_len + 3) & !3;
                if 8 + padded + 4 <= payload.len() && str_len > 0 {
                    let iface = String::from_utf8_lossy(&payload[8..8 + str_len - 1]).into_owned();
                    let version =
                        u32::from_ne_bytes(payload[8 + padded..8 + padded + 4].try_into().unwrap());
                    self.globals.insert(iface, (name, version));
                }
            } else if obj_id == self.pointer_id {
                match opcode {
                    // enter(serial, surface, x, y)
                    0 if payload.len() >= 8 => {
                        let serial = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                        let surf = u32::from_ne_bytes(payload[4..8].try_into().unwrap());
                        self.events.pointer_enters.push((serial, surf));
                    }
                    // leave(serial, surface)
                    1 if payload.len() >= 8 => {
                        let serial = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                        let surf = u32::from_ne_bytes(payload[4..8].try_into().unwrap());
                        self.events.pointer_leaves.push((serial, surf));
                    }
                    // button(serial, time, button, state)
                    3 if payload.len() >= 16 => {
                        let serial = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                        let button = u32::from_ne_bytes(payload[8..12].try_into().unwrap());
                        let state = u32::from_ne_bytes(payload[12..16].try_into().unwrap());
                        self.events.pointer_buttons.push((serial, button, state));
                    }
                    _ => {}
                }
            } else if obj_id == self.keyboard_id {
                match opcode {
                    // enter(serial, surface, keys_array)
                    1 if payload.len() >= 8 => {
                        let serial = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                        let surf = u32::from_ne_bytes(payload[4..8].try_into().unwrap());
                        self.events.keyboard_enters.push((serial, surf));
                    }
                    // leave(serial, surface)
                    2 if payload.len() >= 8 => {
                        let serial = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                        let surf = u32::from_ne_bytes(payload[4..8].try_into().unwrap());
                        self.events.keyboard_leaves.push((serial, surf));
                    }
                    _ => {}
                }
            } else if obj_id == self.xdg_toplevel_id && opcode == 0 && payload.len() >= 12 {
                // configure(width: i32, height: i32, states: array)
                let width = i32::from_ne_bytes(payload[0..4].try_into().unwrap());
                let height = i32::from_ne_bytes(payload[4..8].try_into().unwrap());
                let arr_bytes = u32::from_ne_bytes(payload[8..12].try_into().unwrap()) as usize;
                let mut states = Vec::new();
                if 12 + arr_bytes <= payload.len() {
                    let (chunks, _) = payload[12..12 + arr_bytes].as_chunks::<4>();
                    for &chunk in chunks {
                        states.push(u32::from_ne_bytes(chunk));
                    }
                }
                self.events.toplevel_configures.push(states);
                self.events.toplevel_configure_sizes.push((width, height));
            } else if obj_id == self.xdg_wm_base_id && opcode == 0 && payload.len() >= 4 {
                self.events.pings.push(u32::from_ne_bytes(payload[0..4].try_into().unwrap()));
            } else if self.popup_id != 0 && obj_id == self.popup_id && opcode == 0 && payload.len() >= 16 {
                let v = |i: usize| i32::from_ne_bytes(payload[i * 4..i * 4 + 4].try_into().unwrap());
                self.events.popup_configures.push((v(0), v(1), v(2), v(3)));
            } else if obj_id == self.xdg_surface_id && opcode == 0 && payload.len() >= 4 {
                let serial = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                self.events.xdg_surface_configures.push(serial);
            }
        }
        self.buf.drain(..cursor);
        sync_done
    }
}

fn setup_headless_compositor() -> (
    EventLoop<'static, FavorState<HeadlessBackend>>,
    FavorState<HeadlessBackend>,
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
    // Keep animations deterministic in headless tests.
    state.wm.settings.appearance.animations = false;

    let mode = OutputMode {
        size: (OUTPUT_W, OUTPUT_H).into(),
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
    let _global = output.create_global::<FavorState<HeadlessBackend>>(&state.display_handle);
    output.change_current_state(Some(mode), Some(Transform::Normal), None, Some((0, 0).into()));
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));

    (event_loop, state, output)
}

fn inject_pointer_motion(
    state: &mut FavorState<HeadlessBackend>,
    x: f64,
    y: f64,
    time_ms: u64,
) {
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

fn inject_key(
    state: &mut FavorState<HeadlessBackend>,
    evdev_code: u32,
    pressed: bool,
    time_ms: u64,
) {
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

/// «Push to talk» of a program hears its keys in any window; a combination is the program's
/// alone, a bare key types as well.
#[test]
fn shortcuts_of_programs_work_in_any_window() {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let (mut program, theirs) = UnixStream::pair().unwrap();
    program.set_nonblocking(true).unwrap();
    // The system keeps Super+L, whoever asks for it.
    state.hotkeys.add(theirs, "F9\nCtrl+Alt+M\nSuper+L\nRightCtrl\n");
    let heard = |p: &mut UnixStream| {
        let mut buf = [0; 512];
        let n = p.read(&mut buf).unwrap_or(0);
        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
        text.lines().map(|l| l.split(' ').take(2).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>()
    };
    let (ctrl, alt, right_ctrl, m, f9) = (29, 56, 97, 50, 67);
    inject_key(&mut state, f9, true, 10);
    assert!(state.suppressed_keys.is_empty(), "the window gets a bare key too");
    inject_key(&mut state, f9, false, 20);
    assert_eq!(heard(&mut program), ["down 0", "up 0"]);
    for (key, down) in [(ctrl, true), (alt, true), (m, true)] {
        inject_key(&mut state, key, down, 30);
    }
    assert_eq!(state.suppressed_keys, [Keycode::new(m + 8)]);
    for key in [ctrl, alt, m] {
        inject_key(&mut state, key, false, 40);
    }
    assert!(state.suppressed_keys.is_empty());
    assert_eq!(heard(&mut program), ["down 1", "up 1"]);
    inject_key(&mut state, right_ctrl, true, 50);
    inject_key(&mut state, right_ctrl, false, 60);
    assert_eq!(heard(&mut program), ["down 3", "up 3"]);
    // Not over the lock screen, but what was held is let go.
    inject_key(&mut state, f9, true, 70);
    state.enable_headless_shell(1280, 1.0).unwrap();
    state.lock_builtin_session();
    assert!(state.is_session_locked());
    inject_key(&mut state, f9, false, 80);
    inject_key(&mut state, f9, true, 90);
    inject_key(&mut state, f9, false, 95);
    assert_eq!(heard(&mut program), ["down 0", "up 0"]);
}

/// A window lets the person choose keys: they go to it alone, until it has the answer.
#[test]
fn a_window_hears_the_keys_it_asked_for() {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let mut choose = |state: &mut FavorState<HeadlessBackend>, pid: i32, keys: &[(u32, bool)]| {
        let (mut window, theirs) = UnixStream::pair().unwrap();
        window.set_nonblocking(true).unwrap();
        state.record_hotkey(theirs, pid);
        for (key, down) in keys {
            inject_key(state, *key, *down, 10);
        }
        let mut buf = [0; 512];
        let n = window.read(&mut buf).unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).into_owned()
    };
    let me = std::process::id() as i32;
    let (logo, l, k) = (125, 38, 37);
    // Super+L is not carried out while keys are chosen.
    assert_eq!(choose(&mut state, me, &[(logo, true), (l, true), (l, false), (logo, false)]), "so Super+\nkeys Super+L\tused\n");
    assert!(!state.is_session_locked() && state.suppressed_keys.is_empty());
    assert_eq!(choose(&mut state, me, &[(29, true), (k, true), (k, false), (29, false)]), "so Ctrl+\nkeys Ctrl+K\n");
    // Another program's window is in front: nothing is told.
    assert_eq!(choose(&mut state, me + 1, &[(k, true), (k, false)]), "");
}

#[test]
fn overlapping_windows_top_gets_pointer_and_new_window_keeps_keyboard_focus() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();

    // Create and map window A (500x400).
    let mut client_a = TestClient::connect(&mut event_loop, &mut state);
    client_a.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client_a.commit_buffer(500, 400, &mut event_loop, &mut state);
    assert_eq!(state.wm.windows.len(), 1);
    let id_a = state.wm.windows[0].id;
    assert_eq!(state.wm.active_window_id, Some(id_a));

    // Create window B (500x400) overlapping A (cascaded +32, +32 on top of A).
    let mut client_b = TestClient::connect(&mut event_loop, &mut state);
    client_b.create_toplevel_initial_commit(&mut event_loop, &mut state);
    assert_eq!(state.wm.windows.len(), 2);
    let id_b = state.wm.windows[1].id;

    // Immediately after creation: B must be active, hold keyboard focus, and get Activated configure.
    assert_eq!(state.wm.active_window_id, Some(id_b));
    assert!(
        !client_b.events.keyboard_enters.is_empty(),
        "new window B must receive wl_keyboard.enter"
    );
    assert!(
        client_b.events.keyboard_leaves.is_empty(),
        "new window B must not immediately receive wl_keyboard.leave"
    );
    assert!(
        client_b
            .events
            .toplevel_configures
            .last()
            .is_some_and(|states| states.contains(&(xdg_toplevel::State::Activated as u32))),
        "new window B initial configure must contain Activated"
    );

    // Commit B's real buffer (triggers placement), then pump the loop and let A commit too.
    client_b.commit_buffer(500, 400, &mut event_loop, &mut state);
    client_a.commit_frame(&mut event_loop, &mut state);
    for _ in 0..8 {
        event_loop
            .dispatch(Some(Duration::from_millis(5)), &mut state)
            .expect("dispatch");
        state.space.refresh();
        state.display_handle.flush_clients().expect("flush");
    }
    client_b.drain_events(None);
    client_a.drain_events(None);

    // Verify B retained keyboard focus, Activated state, and IPC active_window_id.
    assert_eq!(state.wm.active_window_id, Some(id_b));
    assert!(
        client_b.events.keyboard_leaves.is_empty(),
        "window B lost keyboard focus after commit: {:?}",
        client_b.events.keyboard_leaves
    );
    let kb_focus_surface = state
        .seat
        .get_keyboard()
        .and_then(|kb| kb.current_focus())
        .and_then(|f| f.wl_surface().map(|s| s.into_owned()));
    let win_b_surface = state
        .wm
        .window_by_id(id_b)
        .and_then(|w| w.window.wl_surface().map(|s| s.into_owned()));
    assert_eq!(kb_focus_surface, win_b_surface);

    // Simulate a Space z-order desync (raise A above B in Space while B stays on top in wm.windows) —
    // unified WM hit-testing must STILL route pointer input to top rendered window B.
    let win_a = state.wm.window_by_id(id_a).unwrap().window.clone();
    state.space.raise_element(&win_a, false);
    let loc_a = state.wm.window_by_id(id_a).unwrap().location;
    let loc_b = state.wm.window_by_id(id_b).unwrap().location;
    let overlap_pt = Point::<f64, Logical>::from(((loc_b.x + 150) as f64, (loc_b.y + 150) as f64));
    assert!(
        overlap_pt.x >= loc_a.x as f64
            && overlap_pt.x < (loc_a.x + 500) as f64
            && overlap_pt.y >= loc_a.y as f64
            && overlap_pt.y < (loc_a.y + 400) as f64,
        "test point must lie in the overlap zone of A and B"
    );

    client_a.clear_events();
    client_b.clear_events();

    inject_pointer_motion(&mut state, overlap_pt.x, overlap_pt.y, 100);
    client_a.roundtrip(&mut event_loop, &mut state);
    client_b.roundtrip(&mut event_loop, &mut state);

    assert_eq!(
        client_b.events.pointer_enters.len(),
        1,
        "top window B must receive wl_pointer.enter in overlap zone"
    );
    assert!(
        client_b.events.pointer_leaves.is_empty(),
        "top window B must not spuriously receive wl_pointer.leave"
    );
    assert!(
        client_a.events.pointer_enters.is_empty(),
        "covered window A must not receive wl_pointer.enter in overlap zone"
    );

    // Click in overlap zone: B must receive press + release; A must receive zero button events.
    inject_pointer_button(&mut state, BTN_LEFT, true, 110);
    inject_pointer_button(&mut state, BTN_LEFT, false, 120);
    client_a.roundtrip(&mut event_loop, &mut state);
    client_b.roundtrip(&mut event_loop, &mut state);

    assert_eq!(
        client_b.events.pointer_buttons.len(),
        2,
        "top window B must receive button press and release"
    );
    assert_eq!(client_b.events.pointer_buttons[0].1, BTN_LEFT);
    assert_eq!(client_b.events.pointer_buttons[0].2, 1); // Pressed
    assert_eq!(client_b.events.pointer_buttons[1].2, 0); // Released
    assert!(
        client_a.events.pointer_buttons.is_empty(),
        "covered window A must not receive button events in overlap zone"
    );
}

#[test]
fn first_click_on_inactive_window_activates_and_delivers_button() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();

    let mut client_a = TestClient::connect(&mut event_loop, &mut state);
    client_a.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client_a.commit_buffer(500, 400, &mut event_loop, &mut state);
    let id_a = state.wm.windows[0].id;

    let mut client_b = TestClient::connect(&mut event_loop, &mut state);
    client_b.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client_b.commit_buffer(500, 400, &mut event_loop, &mut state);
    let id_b = state.wm.windows[1].id;
    assert_eq!(state.wm.active_window_id, Some(id_b));

    let loc_a = state.wm.window_by_id(id_a).unwrap().location;
    let loc_b = state.wm.window_by_id(id_b).unwrap().location;
    // Point inside A's exposed top-left strip (not covered by cascaded B).
    let exposed_a = Point::<f64, Logical>::from(((loc_a.x + 12) as f64, (loc_a.y + 12) as f64));
    assert!(
        exposed_a.x < loc_b.x as f64 && exposed_a.y < loc_b.y as f64,
        "click point must be on exposed region of inactive window A: loc_a={loc_a:?}, loc_b={loc_b:?}, exposed_a={exposed_a:?}"
    );

    client_a.clear_events();
    client_b.clear_events();

    // Hover over exposed region of inactive window A, then send the very first click.
    inject_pointer_motion(&mut state, exposed_a.x, exposed_a.y, 200);
    inject_pointer_button(&mut state, BTN_LEFT, true, 210);
    inject_pointer_button(&mut state, BTN_LEFT, false, 220);
    client_a.roundtrip(&mut event_loop, &mut state);
    client_b.roundtrip(&mut event_loop, &mut state);

    // Window A must now be active, hold keyboard focus, have Activated configure, AND have received the click.
    assert_eq!(state.wm.active_window_id, Some(id_a));
    assert!(
        !client_a.events.keyboard_enters.is_empty(),
        "inactive window A must receive wl_keyboard.enter on first click"
    );
    assert!(
        client_a
            .events
            .toplevel_configures
            .last()
            .is_some_and(|states| states.contains(&(xdg_toplevel::State::Activated as u32))),
        "inactive window A must receive Activated configure on first click"
    );
    assert!(
        !client_b.events.keyboard_leaves.is_empty(),
        "previous active window B must receive wl_keyboard.leave"
    );
    assert!(
        client_b
            .events
            .toplevel_configures
            .last()
            .is_some_and(|states| !states.contains(&(xdg_toplevel::State::Activated as u32))),
        "previous active window B must lose Activated"
    );
    assert_eq!(
        client_a.events.pointer_buttons.len(),
        2,
        "first click on inactive window A must reach client A"
    );
    assert_eq!(client_a.events.pointer_buttons[0].2, 1);
    assert_eq!(client_a.events.pointer_buttons[1].2, 0);
}

#[test]
fn workspace_isolation_prevents_other_workspace_windows_from_catching_input() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();

    let mut client_a = TestClient::connect(&mut event_loop, &mut state);
    client_a.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client_a.commit_buffer(500, 400, &mut event_loop, &mut state);
    let id_a = state.wm.windows[0].id;
    let loc_a = state.wm.window_by_id(id_a).unwrap().location;

    // Switch to empty workspace 2.
    state.wm_switch_workspace(2).expect("switch to workspace 2");
    client_a.roundtrip(&mut event_loop, &mut state);
    client_a.clear_events();

    inject_pointer_motion(&mut state, (loc_a.x + 100) as f64, (loc_a.y + 100) as f64, 300);
    inject_pointer_button(&mut state, BTN_LEFT, true, 310);
    inject_pointer_button(&mut state, BTN_LEFT, false, 320);
    client_a.roundtrip(&mut event_loop, &mut state);

    assert!(
        client_a.events.pointer_enters.is_empty(),
        "window on workspace 1 must not receive pointer enter while on workspace 2"
    );
    assert!(
        client_a.events.pointer_buttons.is_empty(),
        "window on workspace 1 must not receive pointer clicks while on workspace 2"
    );
}

/// A browser tab torn off is a window under the pointer in the middle of its drag, moves with it
/// and stays where it is let go, though no program took what was dragged.
#[test]
fn a_torn_off_tab_moves_with_the_drag() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let first = state.wm.windows[0].id;
    let loc = state.wm.window_by_id(first).unwrap().location;
    let devices = client.bind_global("wl_data_device_manager", 3);
    let drags = client.bind_global("xdg_toplevel_drag_manager_v1", 1);
    let (device, source, drag) = (client.alloc_id(), client.alloc_id(), client.alloc_id());
    write_wl_msg(&mut client.sock, devices, 1, &[device, client.seat_id]);
    write_wl_msg(&mut client.sock, devices, 0, &[source]);
    write_wl_msg(&mut client.sock, source, 0, &encode_wl_string("chromium/x-tab"));
    write_wl_msg(&mut client.sock, source, 2, &[2]);
    write_wl_msg(&mut client.sock, drags, 1, &[drag, source]);
    client.clear_events();
    let (x, y) = (f64::from(loc.x + 100), f64::from(loc.y + 20));
    inject_pointer_motion(&mut state, x, y, 400);
    inject_pointer_button(&mut state, BTN_LEFT, true, 410);
    client.roundtrip(&mut event_loop, &mut state);
    let press = client.events.pointer_buttons[0].0;
    let origin = client.surface_id;
    write_wl_msg(&mut client.sock, device, 0, &[source, origin, 0, press]);
    client.roundtrip(&mut event_loop, &mut state);
    assert!(state.pointer.is_grabbed());
    inject_pointer_motion(&mut state, x, y + 60.0, 420);

    // The tab leaves its strip: a new window, attached before it is shown.
    client.viewport_obj_id = None;
    client.events.xdg_surface_configures.clear();
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    write_wl_msg(&mut client.sock, drag, 1, &[client.xdg_toplevel_id, 40, 12]);
    client.commit_buffer(300, 200, &mut event_loop, &mut state);
    let torn = state.wm.windows.last().unwrap().id;
    assert_ne!(torn, first);
    let bar = if state.wm.window_by_id(torn).unwrap().window.is_ssd() { 38 } else { 0 };
    let held = |x: f64, y: f64| Point::from((x as i32 - 40, y as i32 - 12 - bar));
    let at = |state: &FavorState<HeadlessBackend>| state.wm.window_by_id(torn).unwrap().location;
    assert_eq!(at(&state), held(x, y + 60.0));
    // It follows, and what is below it is what the drag is over.
    inject_pointer_motion(&mut state, x + 90.0, y + 110.0, 430);
    assert_eq!(at(&state), held(x + 90.0, y + 110.0));
    let over = state.wm_window_under((x + 90.0, y + 110.0).into()).map(|(id, _)| id);
    assert_eq!(over, Some(first));

    client.raw.clear();
    inject_pointer_button(&mut state, BTN_LEFT, false, 440);
    client.roundtrip(&mut event_loop, &mut state);
    client.roundtrip(&mut event_loop, &mut state);
    // Performed and finished, not cancelled: a browser puts the tab back on cancel.
    let told: Vec<u16> = client.raw.iter().filter(|(o, _, _)| *o == source).map(|(_, op, _)| *op).collect();
    assert!(told.contains(&3) && told.contains(&4) && !told.contains(&2), "{told:?}");
    assert_eq!(at(&state), held(x + 90.0, y + 110.0));
    assert_eq!(state.wm.active_window_id, Some(torn));
    let over = state.wm_window_under((x + 90.0, y + 110.0).into()).map(|(id, _)| id);
    assert_eq!(over, Some(torn));
}

/// The dialog of the portal opens over the window it was asked for and stays above it.
#[test]
fn a_portal_dialog_belongs_to_the_window_that_asked() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(700, 500, &mut event_loop, &mut state);
    let first = state.wm.windows[0].id;
    let exporter = client.bind_global("zxdg_exporter_v2", 1);
    let exported = client.alloc_id();
    write_wl_msg(&mut client.sock, exporter, 1, &[exported, client.surface_id]);
    client.roundtrip(&mut event_loop, &mut state);
    let told = client.raw.iter().find(|(o, _, _)| *o == exported).unwrap();
    let handle = String::from_utf8_lossy(&told.2[4..]).trim_end_matches('\0').to_string();
    let (_, warp) = (client.bind_global("xdg_system_bell_v1", 1), client.bind_global("wp_pointer_warp_v1", 1));
    let surface = client.surface_id;

    // The pointer goes where the program asks, within its window and only with the right serial.
    let loc = state.wm.window_by_id(first).unwrap().location;
    client.clear_events();
    inject_pointer_motion(&mut state, f64::from(loc.x + 100), f64::from(loc.y + 100), 300);
    client.roundtrip(&mut event_loop, &mut state);
    let enter = client.events.pointer_enters.last().unwrap().0;
    let before = state.pointer.current_location();
    let fixed = |v: i32| (v * 256) as u32;
    write_wl_msg(&mut client.sock, warp, 1, &[surface, client.pointer_id, fixed(150), fixed(90), enter + 1]);
    write_wl_msg(&mut client.sock, warp, 1, &[surface, client.pointer_id, fixed(1500), fixed(90), enter]);
    client.roundtrip(&mut event_loop, &mut state);
    assert_eq!(state.pointer.current_location(), before);
    write_wl_msg(&mut client.sock, warp, 1, &[surface, client.pointer_id, fixed(150), fixed(90), enter]);
    client.roundtrip(&mut event_loop, &mut state);
    assert_eq!(state.pointer.current_location().x, f64::from(loc.x + 150));

    let pid = std::process::id();
    state.dialog_of_program(pid, "wayland:nobody");
    state.dialog_of_program(pid, &format!("wayland:{handle}"));
    client.viewport_obj_id = None;
    client.events.xdg_surface_configures.clear();
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(300, 200, &mut event_loop, &mut state);
    let dialog = state.wm.windows.last().unwrap().id;
    assert_eq!(state.wm.owner_of(dialog), Some(first));
    assert_eq!(state.wm.active_window_id, Some(dialog));
    let _ = state.wm_focus_window(first);
    assert_eq!(state.wm.windows.last().unwrap().id, dialog);
    // The next window of the process is an ordinary one.
    client.viewport_obj_id = None;
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    assert_eq!(state.wm.owner_of(state.wm.windows.last().unwrap().id), None);
}

#[test]
fn client_initiated_xdg_toplevel_move_drags_and_snaps_with_preview() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();

    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let win_id = state.wm.windows[0].id;
    let initial_loc = state.wm.window_by_id(win_id).unwrap().location;

    let grab_x = (initial_loc.x + 100) as f64;
    let grab_y = (initial_loc.y + 20) as f64;
    client.clear_events();

    // Hover and press left button inside client's tab bar area.
    inject_pointer_motion(&mut state, grab_x, grab_y, 400);
    inject_pointer_button(&mut state, BTN_LEFT, true, 410);
    client.roundtrip(&mut event_loop, &mut state);

    assert_eq!(client.events.pointer_buttons.len(), 1);
    let press_serial = client.events.pointer_buttons[0].0;

    // Client requests interactive xdg_toplevel.move with the button press serial.
    client.send_toplevel_move(press_serial, &mut event_loop, &mut state);
    assert!(
        state.pointer.is_grabbed(),
        "xdg_toplevel.move must install a pointer move grab"
    );

    // Drag by (+60, +40) in middle of screen: window location must follow without deadlocking.
    inject_pointer_motion(&mut state, grab_x + 60.0, grab_y + 40.0, 420);
    let moved_loc = state.wm.window_by_id(win_id).unwrap().location;
    assert_eq!(moved_loc, Point::from((initial_loc.x + 60, initial_loc.y + 40)));
    assert_eq!(state.wm.snap_preview.zone, None);

    // Drag to left edge (y=300 stays inside the 500x400 window after snapping to (0,0)):
    // snap preview must activate for SnapZone::Left.
    inject_pointer_motion(&mut state, 5.0, 300.0, 430);
    assert_eq!(state.wm.snap_preview.zone, Some(SnapZone::Left));

    // Release button: window snaps to Left, preview clears, grab ends, and pointer re-enters.
    client.clear_events();
    inject_pointer_button(&mut state, BTN_LEFT, false, 440);
    client.roundtrip(&mut event_loop, &mut state);

    assert!(!state.pointer.is_grabbed());
    assert_eq!(state.wm.snap_preview.zone, None);
    assert_eq!(
        state.wm.window_by_id(win_id).unwrap().snap_state,
        WindowSnapState::Snapped(SnapZone::Left)
    );
    assert_eq!(state.wm.window_by_id(win_id).unwrap().location, Point::from((0, 0)));
    assert!(
        !client.events.pointer_enters.is_empty(),
        "pointer focus should be restored after move grab ends"
    );
}

#[test]
fn topbar_reserves_exclusive_zone_consumes_input_and_switches_workspaces() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    state
        .enable_headless_shell(OUTPUT_W as u32, 1.0)
        .expect("enable headless built-in shell");

    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let win_id = state.wm.windows[0].id;

    // Maximized and snapped windows must start below the 34 px top panel.
    state.wm_maximize_window(win_id).expect("maximize window");
    let max_loc = state.wm.window_by_id(win_id).unwrap().location;
    assert_eq!(
        max_loc,
        Point::from((0, favor_comp::builtin_shell::BUILTIN_TOP_BAR_HEIGHT)),
        "maximized window must start beneath the top panel"
    );

    state
        .wm_snap_window(win_id, SnapZone::Left)
        .expect("snap left");
    let snap_loc = state.wm.window_by_id(win_id).unwrap().location;
    assert_eq!(
        snap_loc,
        Point::from((0, favor_comp::builtin_shell::BUILTIN_TOP_BAR_HEIGHT)),
        "snapped window must start beneath the top panel"
    );

    // Clicking on the top panel must NOT deliver pointer enter or button events to the client.
    client.clear_events();
    inject_pointer_motion(&mut state, 640.0, 17.0, 500);
    inject_pointer_button(&mut state, BTN_LEFT, true, 510);
    inject_pointer_button(&mut state, BTN_LEFT, false, 520);
    client.roundtrip(&mut event_loop, &mut state);

    assert!(
        client.events.pointer_enters.is_empty(),
        "client must not receive pointer enter while cursor is on top panel"
    );
    assert!(
        client.events.pointer_buttons.is_empty(),
        "client must not receive pointer clicks made on top panel"
    );

    // Clicking the second workspace dot on the top panel must switch to workspace 2
    // (workspaces are dynamic: give the panel a few dots first).
    state.wm.workspaces.set_count(4);
    state.sync_shell_wm_state();
    assert_eq!(state.wm.workspaces.active(), 1);
    inject_pointer_motion(&mut state, 50.0, 17.0, 530);
    inject_pointer_button(&mut state, BTN_LEFT, true, 540);
    inject_pointer_button(&mut state, BTN_LEFT, false, 550);
    assert_eq!(
        state.wm.workspaces.active(),
        2,
        "clicking workspace dot 2 on top panel must switch active workspace to 2"
    );
}

#[test]
fn scale_change_returns_floating_windows_inside_new_work_area() {
    let (mut event_loop, mut state, output) = setup_headless_compositor();
    state
        .enable_headless_shell(1920, 1.0)
        .expect("enable headless built-in shell");

    // Start at 1920x1080 scale 1.0.
    let mode_1080 = OutputMode {
        size: (1920, 1080).into(),
        refresh: 60_000,
    };
    output.change_current_state(
        Some(mode_1080),
        Some(Transform::Normal),
        Some(smithay::output::Scale::Fractional(1.0)),
        Some((0, 0).into()),
    );
    state.space.map_output(&output, (0, 0));

    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let win_id = state.wm.windows[0].id;
    let win = state.wm.window_by_id(win_id).unwrap().window.clone();

    // Place the floating window near bottom-right of 1920x1080 (outside 1280x720 at scale 1.5).
    let far_loc = Point::from((1380, 650));
    state.space.map_element(win, far_loc, false);
    state.wm.window_by_id_mut(win_id).unwrap().location = far_loc;

    // Switch output scale to 1.5 (logical screen shrinks from 1920x1080 to 1280x720).
    output.change_current_state(
        None,
        None,
        Some(smithay::output::Scale::Fractional(1.5)),
        None,
    );
    state.space.map_output(&output, (0, 0));
    state.wm_relayout_for_work_area_change(&output);

    let clamped = state.wm.window_by_id(win_id).unwrap().location;
    let work_area = state.work_area_for_output(&output);
    assert_eq!(work_area.loc, Point::from((0, 34)));
    assert!(
        clamped.x >= work_area.loc.x && clamped.x + 500 <= work_area.loc.x + work_area.size.w,
        "floating window X ({}) must be clamped inside scaled work area {:?}",
        clamped.x,
        work_area
    );
    assert!(
        clamped.y >= work_area.loc.y && clamped.y + 400 <= work_area.loc.y + work_area.size.h,
        "floating window Y ({}) must be clamped inside scaled work area {:?}",
        clamped.y,
        work_area
    );
}

#[test]
fn super_drag_moves_with_lmb_resizes_with_rmb_and_snap_preview_draws_below_dragged_window() {
    let (mut event_loop, mut state, output) = setup_headless_compositor();

    // Window A (background) and Window B (foreground, e.g. a terminal with integrated buttons that
    // never sends xdg_toplevel.move itself).
    let mut client_a = TestClient::connect(&mut event_loop, &mut state);
    client_a.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client_a.commit_buffer(500, 400, &mut event_loop, &mut state);

    let mut client_b = TestClient::connect(&mut event_loop, &mut state);
    client_b.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client_b.commit_buffer(500, 400, &mut event_loop, &mut state);
    let id_b = state.wm.windows[1].id;
    let initial_loc = state.wm.window_by_id(id_b).unwrap().location;

    // 1. Hold Super + LMB anywhere inside window B (e.g. near tab bar / center) -> move grab.
    let grab_x = (initial_loc.x + 210) as f64;
    let grab_y = (initial_loc.y + 22) as f64;
    client_b.clear_events();

    inject_key(&mut state, KEY_LEFTMETA, true, 600);
    assert!(
        state
            .seat
            .get_keyboard()
            .is_some_and(|kb| kb.modifier_state().logo),
        "Super modifier must be active while KEY_LEFTMETA is held"
    );

    inject_pointer_motion(&mut state, grab_x, grab_y, 610);
    inject_pointer_button(&mut state, BTN_LEFT, true, 620);
    client_b.roundtrip(&mut event_loop, &mut state);

    assert!(
        state.pointer.is_grabbed(),
        "Super+LMB anywhere inside window must start compositor move grab"
    );
    assert!(
        client_b.events.pointer_buttons.is_empty(),
        "Super+LMB must be intercepted by compositor without forwarding click to client"
    );

    // Drag by (+70, +45): window B must move accordingly without client involvement.
    inject_pointer_motion(&mut state, grab_x + 70.0, grab_y + 45.0, 630);
    assert_eq!(
        state.wm.window_by_id(id_b).unwrap().location,
        Point::from((initial_loc.x + 70, initial_loc.y + 45))
    );

    // Drag to left edge to trigger snap preview.
    inject_pointer_motion(&mut state, 5.0, 300.0, 640);
    assert_eq!(state.wm.snap_preview.zone, Some(SnapZone::Left));
    assert_eq!(state.wm.snap_preview.window_id, Some(id_b));

    // Verify snap preview is rendered UNDER dragged window B and ABOVE background window A.
    let mut pixman = PixmanRenderer::new().expect("create PixmanRenderer");
    let (elements, _clear) = output_elements(
        &output,
        &state.space,
        &state.wm,
        &state.session_lock,
        &state.builtin_shell,
        None,
        std::iter::empty(),
        &mut state.background,
        &mut state.shader_cache,
        &mut pixman,
        false,
    );
    let surface_indices: Vec<usize> = elements
        .iter()
        .enumerate()
        .filter_map(|(i, el)| matches!(el, OutputRenderElements::RoundedSurface(_)).then_some(i))
        .collect();
    let preview_idx = elements
        .iter()
        .position(|el| smithay::backend::renderer::element::Element::id(el) == &state.wm.snap_preview.id)
        .expect("snap preview element must be present while dragging near snap edge");
    assert!(
        surface_indices.len() >= 2,
        "expected render elements for both dragged window B and background window A"
    );
    let dragged_win_idx = surface_indices[0];
    let other_win_idx = *surface_indices.last().unwrap();
    assert!(
        dragged_win_idx < preview_idx && preview_idx < other_win_idx,
        "snap preview (idx={preview_idx}) must draw UNDER dragged window (idx={dragged_win_idx}) and ABOVE other windows (idx={other_win_idx})"
    );

    // Release LMB -> snaps to Left, ends move grab.
    inject_pointer_button(&mut state, BTN_LEFT, false, 650);
    client_b.roundtrip(&mut event_loop, &mut state);
    assert!(!state.pointer.is_grabbed());
    assert_eq!(
        state.wm.window_by_id(id_b).unwrap().snap_state,
        WindowSnapState::Snapped(SnapZone::Left)
    );

    // Restore window B to floating so its geometry is 500x400 again, then test Super + RMB resize.
    state.wm_restore_window(id_b).expect("restore window B");
    client_b.commit_buffer(500, 400, &mut event_loop, &mut state);
    let float_loc = state.wm.window_by_id(id_b).unwrap().location;
    let resize_start_x = (float_loc.x + 380) as f64;
    let resize_start_y = (float_loc.y + 300) as f64;
    client_b.clear_events();

    // 2. Super + RMB inside window B (bottom-right quadrant) -> resize grab.
    inject_pointer_motion(&mut state, resize_start_x, resize_start_y, 700);
    inject_pointer_button(&mut state, BTN_RIGHT, true, 710);
    client_b.roundtrip(&mut event_loop, &mut state);

    assert!(
        state.pointer.is_grabbed(),
        "Super+RMB anywhere inside window must start compositor resize grab"
    );
    assert!(
        client_b.events.pointer_buttons.is_empty(),
        "Super+RMB must be intercepted by compositor without forwarding right-click to client"
    );

    // Drag (+80, +60): client B must receive Resizing configure with enlarged size (580x460).
    inject_pointer_motion(&mut state, resize_start_x + 80.0, resize_start_y + 60.0, 720);
    client_b.roundtrip(&mut event_loop, &mut state);

    assert!(
        client_b
            .events
            .toplevel_configures
            .last()
            .is_some_and(|states| states.contains(&(xdg_toplevel::State::Resizing as u32))),
        "Super+RMB drag must send xdg_toplevel.configure with State::Resizing"
    );
    assert_eq!(
        client_b.events.toplevel_configure_sizes.last().copied(),
        Some((580, 460)),
        "Super+RMB drag by (+80, +60) in bottom-right quadrant must request 580x460"
    );

    // Release RMB and Super -> resize grab ends and Resizing state clears.
    client_b.clear_events();
    inject_pointer_button(&mut state, BTN_RIGHT, false, 730);
    inject_key(&mut state, KEY_LEFTMETA, false, 740);
    client_b.roundtrip(&mut event_loop, &mut state);

    assert!(!state.pointer.is_grabbed());
    assert!(
        client_b
            .events
            .toplevel_configures
            .last()
            .is_some_and(|states| !states.contains(&(xdg_toplevel::State::Resizing as u32))),
        "releasing Super+RMB must clear State::Resizing"
    );
    assert!(
        !state
            .seat
            .get_keyboard()
            .is_some_and(|kb| kb.modifier_state().logo),
        "Super modifier must clear after releasing KEY_LEFTMETA"
    );
}

#[test]
fn dock_reserves_work_area_and_desktop_context_menu_and_dock_minimize_work() {
    let (mut event_loop, mut state, output) = setup_headless_compositor();
    state.wm.settings.appearance.animations = false;
    state
        .enable_headless_shell(OUTPUT_W as u32, 1.0)
        .expect("enable headless built-in shell");

    // 1. Work area reserves top bar (34px) AND bottom dock in Always/Intelligent modes.
    let work_always = state.work_area_for_output(&output);
    assert_eq!(work_always.loc.y, 34);
    assert!(
        work_always.size.h < OUTPUT_H - 34 - 50,
        "bottom dock must reserve exclusive space below maximized windows, got {work_always:?}"
    );

    // Switching dock to AutoHide removes the exclusive zone.
    state.wm.settings.dock.visibility = favor_config::DockVisibility::AutoHide;
    let work_auto = state.work_area_for_output(&output);
    assert_eq!(work_auto.size.h, OUTPUT_H - 34);

    // Restore Always visibility for dock interaction test.
    state.wm.settings.dock.visibility = favor_config::DockVisibility::Always;
    state.on_shell_settings_changed();

    // 2. Right-clicking empty desktop opens the shared ContextMenu; Escape closes it.
    inject_pointer_motion(&mut state, 500.0, 300.0, 800);
    inject_pointer_button(&mut state, BTN_RIGHT, true, 810);
    inject_pointer_button(&mut state, BTN_RIGHT, false, 820);
    assert!(
        state.builtin_shell.is_context_menu_open(),
        "right-clicking empty desktop must open ContextMenu"
    );
    // Escape (evdev 1) dismisses ContextMenu.
    inject_key(&mut state, 1, true, 830);
    inject_key(&mut state, 1, false, 840);
    assert!(
        !state.builtin_shell.is_context_menu_open(),
        "Escape must dismiss open ContextMenu"
    );

    // 3. Running window appears in dock; clicking its dock icon minimizes and restores it.
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(400, 300, &mut event_loop, &mut state);
    let win_id = state.wm.windows[0].id;
    state.sync_shell_wm_state();

    let dock_items = state
        .builtin_shell
        .dock()
        .expect("dock initialized")
        .items();
    let running_item = dock_items
        .iter()
        .find(|it| it.window_ids.contains(&win_id))
        .expect("running window must be represented in dock");
    assert!(running_item.running && running_item.focused);

    // Render with Pixman and verify all shell layers produce render elements cleanly.
    let mut pixman = PixmanRenderer::new().expect("create PixmanRenderer");
    state.prepare_shell_render(&output, &mut pixman);
    let (elements, _) = output_elements(
        &output,
        &state.space,
        &state.wm,
        &state.session_lock,
        &state.builtin_shell,
        None,
        std::iter::empty(),
        &mut state.background,
        &mut state.shader_cache,
        &mut pixman,
        false,
    );
    let memory_count = elements
        .iter()
        .filter(|e| matches!(e, OutputRenderElements::Memory(_)))
        .count();
    assert!(
        memory_count >= 3,
        "expected TopBar, Dock, and Desktop software elements (got {memory_count})"
    );
}

#[test]
fn overview_super_tap_hot_corner_drag_to_workspace_add_ws_and_idle() {
    let (mut event_loop, mut state, output) = setup_headless_compositor();
    state.wm.settings.appearance.animations = false;
    state
        .enable_headless_shell(OUTPUT_W as u32, 1.0)
        .expect("enable headless built-in shell");

    let mut client1 = TestClient::connect(&mut event_loop, &mut state);
    client1.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client1.commit_buffer(640, 420, &mut event_loop, &mut state);
    let win1_id = state.wm.windows[0].id;

    let mut client2 = TestClient::connect(&mut event_loop, &mut state);
    client2.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client2.commit_buffer(520, 380, &mut event_loop, &mut state);
    let win2_id = state.wm.windows[1].id;

    // 1. Bare Super tap opens Overview; second Super tap closes it.
    inject_key(&mut state, KEY_LEFTMETA, true, 100);
    inject_key(&mut state, KEY_LEFTMETA, false, 110);
    assert!(
        state.builtin_shell.is_overview_open(),
        "bare Super tap must open Overview"
    );
    assert_eq!(state.builtin_shell.overview().unwrap().mode(), 0);

    // Clicking empty space in Overview dismisses it.
    inject_pointer_motion(&mut state, 20.0, 500.0, 120);
    inject_pointer_button(&mut state, BTN_LEFT, true, 130);
    inject_pointer_button(&mut state, BTN_LEFT, false, 140);
    assert!(
        !state.builtin_shell.is_overview_open(),
        "clicking empty area must close Overview"
    );

    // Super+2 switches workspace without triggering Overview on Super release.
    inject_key(&mut state, KEY_LEFTMETA, true, 150);
    inject_key(&mut state, 3, true, 160); // evdev 3 = '2'
    inject_key(&mut state, 3, false, 170);
    inject_key(&mut state, KEY_LEFTMETA, false, 180);
    assert_eq!(state.wm.workspaces.active(), 2);
    assert!(
        !state.builtin_shell.is_overview_open(),
        "Super+2 chord must not trigger Overview on Super release"
    );
    state.wm_switch_workspace(1).expect("back to ws 1");

    // 2. Hot corner (top-left 1 px, 150 ms delay): leaving early cancels, dwelling opens Overview.
    inject_pointer_motion(&mut state, 0.0, 0.0, 190);
    inject_pointer_motion(&mut state, 40.0, 40.0, 200);
    // One dispatch returns at the first event of any kind: keep going for the whole time.
    let until = Instant::now() + Duration::from_millis(180);
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        let _ = event_loop.dispatch(Some(left), &mut state);
    }
    assert!(
        !state.builtin_shell.is_overview_open(),
        "leaving hot corner before 150 ms must cancel overview trigger"
    );

    inject_pointer_motion(&mut state, 0.0, 0.0, 210);
    let until = Instant::now() + Duration::from_millis(1000);
    while !state.builtin_shell.is_overview_open() && Instant::now() < until {
        let left = until.saturating_duration_since(Instant::now());
        let _ = event_loop.dispatch(Some(left), &mut state);
    }
    assert!(
        state.builtin_shell.is_overview_open(),
        "dwelling in top-left 1px hot corner for 150 ms must open Overview"
    );

    // 3. Offscreen workspace thumbnail capture + Overview render (TopBar, Dock, Overview,
    //    real window textures, and dimmed backdrop scrim all present).
    let mut pixman = PixmanRenderer::new().expect("create PixmanRenderer");
    let out_geo = state.space.output_geometry(&output).unwrap();
    let primary = state.shell_primary_output_name();
    state.builtin_shell.capture_pending_thumbnails(
        &output,
        out_geo,
        primary.as_deref(),
        &state.space,
        &state.wm,
        &mut state.background,
        &mut state.shader_cache,
        &mut pixman,
    );
    state.prepare_shell_render(&output, &mut pixman);
    let (elements, _) = output_elements(
        &output,
        &state.space,
        &state.wm,
        &state.session_lock,
        &state.builtin_shell,
        primary.as_deref(),
        std::iter::empty(),
        &mut state.background,
        &mut state.shader_cache,
        &mut pixman,
        false,
    );
    assert!(
        elements
            .iter()
            .any(|e| matches!(e, OutputRenderElements::RoundedSurface(_))),
        "Overview must render real window textures"
    );
    assert!(
        elements
            .iter()
            .any(|e| matches!(e, OutputRenderElements::Solid(_))),
        "Overview must render dimmed backdrop scrim underneath windows"
    );

    // 4. Dragging window 1 card onto Workspace 2 thumbnail moves window 1 to workspace 2.
    let r1 = state
        .builtin_shell
        .overview_window_rect(win1_id)
        .expect("win1 arranged rect");
    let ws_count = state.wm.workspaces.count() as usize;
    let (ws_thumbs, add_btn) = favor_shell::overview::workspace_strip_rects(OUTPUT_W as f32, ws_count);
    inject_pointer_motion(&mut state, (r1.x + r1.w * 0.5) as f64, (r1.y + r1.h * 0.5) as f64, 220);
    inject_pointer_button(&mut state, BTN_LEFT, true, 230);
    inject_pointer_motion(
        &mut state,
        (ws_thumbs[1].x + 30.0) as f64,
        (ws_thumbs[1].y + 30.0) as f64,
        240,
    );
    assert!(state.builtin_shell.is_overview_dragging());
    inject_pointer_button(&mut state, BTN_LEFT, false, 250);
    assert_eq!(
        state.wm.window_by_id(win1_id).unwrap().workspace,
        2,
        "dropping window card on workspace 2 thumbnail must move it to workspace 2"
    );
    assert_eq!(state.wm.window_by_id(win2_id).unwrap().workspace, 1);

    // 5. Clicking '+' adds a workspace (dynamic: nothing is written to the settings).
    let initial_ws = state.wm.workspaces.count();
    let add_r = add_btn.expect("'+' button must exist below 9 workspaces");
    inject_pointer_motion(
        &mut state,
        (add_r.x + add_r.w * 0.5) as f64,
        (add_r.y + add_r.h * 0.5) as f64,
        260,
    );
    inject_pointer_button(&mut state, BTN_LEFT, true, 270);
    inject_pointer_button(&mut state, BTN_LEFT, false, 280);
    assert_eq!(state.wm.workspaces.count(), initial_ws + 1);
    while state.wm.workspaces.count() < 9 {
        assert!(state.add_workspace_from_overview().is_some());
    }
    assert!(
        state.add_workspace_from_overview().is_none(),
        "workspaces must be capped at 9"
    );

    // 6. Typing in Overview immediately switches to Applications mode (`mode == 1`).
    inject_key(&mut state, 30, true, 290); // evdev 30 = 'a'
    inject_key(&mut state, 30, false, 300);
    assert_eq!(
        state.builtin_shell.overview().unwrap().mode(),
        1,
        "typing in Overview must switch to Applications mode"
    );
    assert_eq!(state.builtin_shell.overview().unwrap().query(), "a");

    // 7. Escape closes Overview and clears search focus; after transitions settle, idle is 0 frames.
    inject_key(&mut state, 1, true, 310);
    inject_key(&mut state, 1, false, 320);
    assert!(!state.builtin_shell.is_overview_open());
    let base_now: Duration = state.clock.now().into();
    for step in 1..=25 {
        state.advance_animations_for_output(base_now + Duration::from_millis(step * 16), &output);
    }
    state.prepare_shell_render(&output, &mut pixman);
    assert!(
        !state.has_active_animations(),
        "settled compositor must have 0 active animations in idle"
    );
    assert!(
        !state.builtin_shell.needs_redraw(),
        "idle shell layers must not request redraws"
    );
}

/// A program that reads nothing for a while under a fast mouse (a busy computer) stays connected.
#[test]
fn a_late_program_is_not_disconnected() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    let mut late = TestClient::connect(&mut event_loop, &mut state);
    late.create_toplevel_initial_commit(&mut event_loop, &mut state);
    late.commit_buffer(500, 400, &mut event_loop, &mut state);
    let at = state.space.element_location(&state.wm.windows[0].window.clone()).expect("the window is shown");
    late.raw.clear();
    for i in 0..40_000u32 {
        let (x, y) = (f64::from(at.x + 20 + (i % 200) as i32), f64::from(at.y + 100));
        inject_pointer_motion(&mut state, x, y, 1000 + u64::from(i / 8));
        if i % 8 == 0 {
            state.display_handle.flush_clients().expect("flush clients");
        }
    }
    late.roundtrip(&mut event_loop, &mut state);
    assert!(late.raw.len() > 40_000, "{} events", late.raw.len());
    assert_eq!(state.wm.windows.len(), 1);
}

/// Alt+Tab that ends on the window it began on: a program that saw Alt go down and up with nothing
/// in between would open its menu.
#[test]
fn alt_of_a_shortcut_is_not_a_lone_alt_for_the_program() {
    const ALT: u32 = 56;
    const CTRL: u32 = 29;
    const TAB: u32 = 15;
    const ESC: u32 = 1;
    const ENTER: u32 = 28;
    const X: u32 = 45;

    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    state.wm.settings.appearance.animations = false;
    state.enable_headless_shell(OUTPUT_W as u32, 1.0).expect("enable headless built-in shell");
    let mut a = TestClient::connect(&mut event_loop, &mut state);
    a.create_toplevel_initial_commit(&mut event_loop, &mut state);
    a.commit_buffer(500, 400, &mut event_loop, &mut state);
    let first = state.wm.windows[0].id;
    let mut time = 100;
    // Presses (true) and releases, then what the program saw of them. The keyboard leaving it lets go
    // of what is held, and coming back presses it again: so X11 programs see it (Xwayland).
    let mut keys = |client: &mut TestClient, event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>, state: &mut FavorState<HeadlessBackend>, keys: &[(u32, bool)]| {
        client.raw.clear();
        for (key, down) in keys {
            time += 10;
            inject_key(state, *key, *down, time);
        }
        client.roundtrip(event_loop, state);
        let word = |p: &[u8], at: usize| u32::from_ne_bytes(p[at..at + 4].try_into().unwrap());
        let (mut seen, mut held) = (Vec::new(), Vec::new());
        for (_, op, p) in client.raw.iter().filter(|(o, _, _)| *o == client.keyboard_id) {
            match op {
                1 => held = (0..word(p, 8) as usize / 4).map(|i| word(p, 12 + i * 4)).inspect(|k| seen.push((*k, true))).collect(),
                2 => seen.extend(held.drain(..).map(|k| (k, false))),
                3 if word(p, 12) == 1 => {
                    held.push(word(p, 8));
                    seen.push((word(p, 8), true));
                }
                3 => {
                    held.retain(|k| *k != word(p, 8));
                    seen.push((word(p, 8), false));
                }
                _ => {}
            }
        }
        assert!(held.is_empty(), "{held:?} stays down");
        seen
    };
    let between = [(ALT, true), (CTRL, true), (CTRL, false), (ALT, false)];

    // Let go of on the only window.
    assert_eq!(keys(&mut a, &mut event_loop, &mut state, &[(ALT, true), (TAB, true), (TAB, false), (ALT, false)]), between);
    assert!(!state.builtin_shell.is_switcher_open());
    // Given up with Escape, Alt let go of after it: the program has the keyboard back by then.
    let given_up = keys(&mut a, &mut event_loop, &mut state, &[(ALT, true), (TAB, true), (TAB, false), (TAB, true), (TAB, false), (ESC, true), (ESC, false), (ALT, false)]);
    assert_eq!(given_up, [between, between].concat());
    assert!(!state.builtin_shell.is_switcher_open());
    assert_eq!(state.wm.active_window_id, Some(first));

    // Alt alone, and Alt with a key of the program, are what they were.
    assert_eq!(keys(&mut a, &mut event_loop, &mut state, &[(ALT, true), (ALT, false)]), [(ALT, true), (ALT, false)]);
    let own = [(ALT, true), (X, true), (X, false), (ALT, false)];
    assert_eq!(keys(&mut a, &mut event_loop, &mut state, &own), own);

    // Another window is chosen with Enter while Alt is down: it is the one Alt comes up in.
    let mut b = TestClient::connect(&mut event_loop, &mut state);
    b.create_toplevel_initial_commit(&mut event_loop, &mut state);
    b.commit_buffer(500, 400, &mut event_loop, &mut state);
    state.wm_focus_window(first).expect("focus the first");
    b.roundtrip(&mut event_loop, &mut state);
    let told = keys(&mut b, &mut event_loop, &mut state, &[(ALT, true), (TAB, true), (TAB, false), (ENTER, true), (ENTER, false), (ALT, false)]);
    assert_ne!(state.wm.active_window_id, Some(first));
    assert_eq!(told, between);
}

/// What a program types of the events it gets, as GTK and Qt read them, and as Xwayland does (its
/// Shift, Alt and Ctrl come from the keys, only the layout from the compositor).
struct Typist {
    wayland: ::xkbcommon::xkb::State,
    keys: ::xkbcommon::xkb::State,
    x11: ::xkbcommon::xkb::State,
    /// Every key seen: code, down.
    seen: Vec<(u32, bool)>,
}

impl Typist {
    fn new(state: &FavorState<HeadlessBackend>) -> Self {
        use ::xkbcommon::xkb;
        let c = &state.wm.input_config;
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let map = xkb::Keymap::new_from_names(&context, "evdev", "", &c.layouts.join(","), &c.variants.join(","), Some(c.xkb_options()), xkb::KEYMAP_COMPILE_NO_FLAGS).unwrap();
        Self { wayland: xkb::State::new(&map), keys: xkb::State::new(&map), x11: xkb::State::new(&map), seen: Vec::new() }
    }

    /// Text of the keys pressed since the last call; both ways to read them agree.
    fn read(&mut self, client: &mut TestClient, event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>, state: &mut FavorState<HeadlessBackend>) -> String {
        use ::xkbcommon::xkb;
        client.roundtrip(event_loop, state);
        let word = |p: &[u8], at: usize| u32::from_ne_bytes(p[at * 4..at * 4 + 4].try_into().unwrap());
        let mut text = String::new();
        for (_, op, p) in std::mem::take(&mut client.raw).iter().filter(|(o, _, _)| *o == client.keyboard_id) {
            match op {
                3 => {
                    let (key, down) = (word(p, 2), word(p, 3) == 1);
                    self.seen.push((key, down));
                    self.keys.update_key((key + 8).into(), if down { xkb::KeyDirection::Down } else { xkb::KeyDirection::Up });
                    let (mods, group) = (self.keys.serialize_mods(xkb::STATE_MODS_DEPRESSED), self.wayland.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE));
                    self.x11.update_mask(mods, 0, self.keys.serialize_mods(xkb::STATE_MODS_LOCKED), 0, 0, group);
                    let typed = self.wayland.key_get_utf8((key + 8).into());
                    if down && !typed.is_empty() {
                        assert_eq!(typed, self.x11.key_get_utf8((key + 8).into()), "X11 and Wayland read key {key} alike");
                        text += &typed;
                    }
                }
                4 => {
                    self.wayland.update_mask(word(p, 1), word(p, 2), word(p, 3), 0, 0, word(p, 4));
                }
                _ => {}
            }
        }
        text
    }

    fn shift(&self) -> bool {
        use ::xkbcommon::xkb;
        self.wayland.mod_name_is_active(xkb::MOD_NAME_SHIFT, xkb::STATE_MODS_EFFECTIVE)
    }

    fn held(&self) -> u32 {
        self.wayland.serialize_mods(::xkbcommon::xkb::STATE_MODS_DEPRESSED)
    }
}

/// The layouts `us` and `ru`, switched with `input_conf` of `input.conf` and `chosen` of Settings.
fn two_layouts(state: &mut FavorState<HeadlessBackend>, input_conf: &str, chosen: &str) {
    let c = &mut state.wm.input_config;
    *c = Default::default();
    (c.layouts, c.variants) = (vec!["us".into(), "ru".into()], vec![String::new(), String::new()]);
    c.switch = input_conf.into();
    state.wm.settings.keyboard.layout_switch_shortcut = chosen.into();
    state.reload_xkb_keymap();
    state.switch_layout_index(0).unwrap();
}

/// Alt+Shift, Alt let go of, Shift still down: what is typed next is a capital of the new layout.
#[test]
fn shift_still_down_after_the_layout_switch_types_capitals() {
    const Q: u32 = 16;
    const X: u32 = 45;
    const CAPS: u32 = 58;
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    let mut c = TestClient::connect(&mut event_loop, &mut state);
    c.create_toplevel_initial_commit(&mut event_loop, &mut state);
    c.commit_buffer(500, 400, &mut event_loop, &mut state);
    let mut time = 100;
    let mut type_ = |c: &mut TestClient, who: &mut Typist, event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>, state: &mut FavorState<HeadlessBackend>, keys: &[(u32, bool)]| {
        for (key, down) in keys {
            time += 10;
            inject_key(state, *key, *down, time);
        }
        who.read(c, event_loop, state)
    };
    // As the installer writes it, as an older choice, and as Settings write it.
    for (input_conf, chosen, others) in [
        ("alt_shift", "Alt+Shift", [56, 100]),
        ("ctrl_shift", "Alt+Shift", [29, 97]),
        ("custom", "Alt+Shift", [56, 100]),
        ("custom", "Ctrl+Shift", [29, 97]),
    ] {
        for (shift, other) in [(42, others[0]), (42, others[1]), (54, others[0]), (54, others[1])] {
            let what = format!("{input_conf}, {chosen}: {shift} with {other}");
            two_layouts(&mut state, input_conf, chosen);
            c.roundtrip(&mut event_loop, &mut state);
            c.raw.clear();
            let mut who = Typist::new(&state);
            macro_rules! t { ($($k:expr),*) => { type_(&mut c, &mut who, &mut event_loop, &mut state, &[$($k),*]) } }

            // The other key first, then Shift first.
            for order in [[(other, true), (shift, true)], [(shift, true), (other, true)]] {
                assert_eq!(t!(order[0], order[1], (other, false)), "", "{what}");
                assert_eq!(state.active_layout_index, 1, "{what}");
                assert!(who.shift(), "{what}: Shift is still down");
                assert_eq!(t!((Q, true), (Q, false), (Q, true), (Q, false)), "ЙЙ", "{what}");
                // Back and forth, Shift never let go of.
                assert_eq!(t!((other, true), (other, false), (Q, true), (Q, false)), "Q", "{what}");
                assert_eq!(t!((other, true), (other, false), (Q, true), (Q, false)), "Й", "{what}");
                assert_eq!(t!((shift, false), (Q, true), (Q, false)), "й", "{what}: Shift does not stay");
                assert_eq!(who.held(), 0, "{what}");
                // A clean Shift works, and the whole chord let go of either way switches once.
                assert_eq!(t!((shift, true), (Q, true), (Q, false), (shift, false)), "Й", "{what}");
                assert_eq!(t!(order[0], order[1], (shift, false), (other, false), (Q, true), (Q, false)), "q", "{what}");
                assert_eq!(who.held(), 0, "{what}");
                assert_eq!(state.active_layout_index, 0, "{what}");
            }

            // A shortcut of the program with both keys is no switch and arrives whole.
            who.seen.clear();
            let own = [(other, true), (shift, true), (X, true), (X, false), (other, false), (shift, false)];
            type_(&mut c, &mut who, &mut event_loop, &mut state, &own);
            assert_eq!(who.seen, own, "{what}");
            assert_eq!(state.active_layout_index, 0, "{what}");

            // Caps Lock turns the capitals round, and outlives the switch.
            t!((CAPS, true), (CAPS, false));
            assert_eq!(t!((other, true), (shift, true), (other, false), (Q, true), (Q, false), (shift, false), (Q, true), (Q, false)), "йЙ", "{what}");
            t!((CAPS, true), (CAPS, false));
            assert_eq!(t!((Q, true), (Q, false)), "й", "{what}");
        }
    }
}

/// Shift, then Alt tapped: a Windows program would open its menu, so it is shown a key in between.
#[test]
fn alt_of_the_layout_switch_opens_no_menu() {
    const ALT: u32 = 56;
    const CTRL: u32 = 29;
    const SHIFT: u32 = 42;
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    let mut c = TestClient::connect(&mut event_loop, &mut state);
    c.create_toplevel_initial_commit(&mut event_loop, &mut state);
    c.commit_buffer(500, 400, &mut event_loop, &mut state);
    two_layouts(&mut state, "alt_shift", "Alt+Shift");
    c.roundtrip(&mut event_loop, &mut state);
    let mut time = 100;
    let mut seen = |state: &mut FavorState<HeadlessBackend>, keys: &[(u32, bool)]| {
        c.raw.clear();
        let mut who = Typist::new(state);
        for (key, down) in keys {
            time += 10;
            inject_key(state, *key, *down, time);
        }
        who.read(&mut c, &mut event_loop, state);
        assert_eq!(who.held(), 0);
        who.seen
    };
    let (a, s) = ((ALT, true), (SHIFT, true));
    let (a_up, s_up) = ((ALT, false), (SHIFT, false));
    let between = [(CTRL, true), (CTRL, false)];
    assert_eq!(seen(&mut state, &[s, a, a_up, s_up]), [s, a, between[0], between[1], a_up, s_up]);
    assert_eq!(seen(&mut state, &[s, a, s_up, a_up]), [s, a, s_up, between[0], between[1], a_up]);
    // Shift itself is the key in between.
    assert_eq!(seen(&mut state, &[a, s, s_up, a_up]), [a, s, s_up, a_up]);
    assert_eq!(seen(&mut state, &[a, s, a_up, s_up]), [a, s, a_up, s_up]);
    assert_eq!(state.active_layout_index, 0, "four switches");
    // Alt alone still opens the menu.
    assert_eq!(seen(&mut state, &[a, a_up]), [a, a_up]);
}

/// The search of the shell, a program that takes every shortcut, and a lock screen of its own.
#[test]
fn the_layout_switch_works_where_keys_go_elsewhere() {
    const ALT: u32 = 56;
    const SHIFT: u32 = 42;
    const Q: u32 = 16;
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    state.enable_headless_shell(OUTPUT_W as u32, 1.0).expect("enable headless built-in shell");
    let mut time = 100;
    let mut keys = |state: &mut FavorState<HeadlessBackend>, keys: &[(u32, bool)]| {
        for (key, down) in keys {
            time += 10;
            inject_key(state, *key, *down, time);
        }
    };
    let switch = [(ALT, true), (SHIFT, true), (ALT, false), (SHIFT, false)];
    for input_conf in ["alt_shift", "custom"] {
        two_layouts(&mut state, input_conf, "Alt+Shift");
        state.toggle_overview(1);
        keys(&mut state, &[(ALT, true), (SHIFT, true), (ALT, false), (Q, true), (Q, false), (SHIFT, false), (Q, true), (Q, false)]);
        assert_eq!(state.builtin_shell.overview().unwrap().query(), "Йй", "{input_conf}");
        state.close_overview(true);
    }

    let mut c = TestClient::connect(&mut event_loop, &mut state);
    c.create_toplevel_initial_commit(&mut event_loop, &mut state);
    c.commit_buffer(500, 400, &mut event_loop, &mut state);
    let manager = c.bind_global("zwp_keyboard_shortcuts_inhibit_manager_v1", 1);
    let inhibitor = c.alloc_id();
    write_wl_msg(&mut c.sock, manager, 1, &[inhibitor, c.surface_id, c.seat_id]);
    c.roundtrip(&mut event_loop, &mut state);
    two_layouts(&mut state, "alt_shift", "Alt+Shift");
    keys(&mut state, &switch);
    assert_eq!(state.active_layout_index, 1, "the system's own works in games");
    two_layouts(&mut state, "custom", "Alt+Shift");
    keys(&mut state, &switch);
    assert_eq!(state.active_layout_index, 0, "a chosen one is the program's there");
    write_wl_msg(&mut c.sock, inhibitor, 0, &[]);
    c.roundtrip(&mut event_loop, &mut state);

    let manager = c.bind_global("ext_session_lock_manager_v1", 1);
    let lock = c.alloc_id();
    write_wl_msg(&mut c.sock, manager, 1, &[lock]);
    c.roundtrip(&mut event_loop, &mut state);
    assert!(state.session_lock.is_locked());
    keys(&mut state, &switch);
    assert_eq!(state.active_layout_index, 1, "a password in any layout");
}

#[test]
fn alt_tab_switches_windows_across_workspaces_in_mru_order_and_supports_click() {
    const KEY_LEFTALT: u32 = 56;
    const KEY_LEFTSHIFT: u32 = 42;
    const KEY_TAB: u32 = 15;

    let (mut event_loop, mut state, output) = setup_headless_compositor();
    state.wm.settings.appearance.animations = false;
    state
        .enable_headless_shell(OUTPUT_W as u32, 1.0)
        .expect("enable headless built-in shell");

    // Create 3 windows: W1 on ws 1, W2 on ws 2, W3 on ws 1 (most recent).
    let mut c1 = TestClient::connect(&mut event_loop, &mut state);
    c1.create_toplevel_initial_commit(&mut event_loop, &mut state);
    c1.commit_buffer(500, 400, &mut event_loop, &mut state);
    let w1 = state.wm.windows[0].id;

    state.wm_switch_workspace(2).expect("switch to ws 2");
    let mut c2 = TestClient::connect(&mut event_loop, &mut state);
    c2.create_toplevel_initial_commit(&mut event_loop, &mut state);
    c2.commit_buffer(500, 400, &mut event_loop, &mut state);
    let w2 = state.wm.windows[1].id;

    state.wm_switch_workspace(1).expect("switch to ws 1");
    let mut c3 = TestClient::connect(&mut event_loop, &mut state);
    c3.create_toplevel_initial_commit(&mut event_loop, &mut state);
    c3.commit_buffer(500, 400, &mut event_loop, &mut state);
    let w3 = state.wm.windows[2].id;
    assert_eq!(state.wm.active_window_id, Some(w3));

    // MRU order: [w3, w1 (focused on ws1 switch), w2] or [w3, w2, w1] — focus w2 then w3 to fix MRU = [w3, w2, w1].
    state.wm_focus_window(w2).expect("focus w2");
    state.wm_focus_window(w3).expect("focus w3");
    assert_eq!(state.wm.workspaces.active(), 1);
    assert_eq!(state.wm.active_window_id, Some(w3));

    // 1. Alt+Tab opens switcher with MRU [w3, w2, w1] and highlights index 1 (w2 on workspace 2).
    inject_key(&mut state, KEY_LEFTALT, true, 100);
    inject_key(&mut state, KEY_TAB, true, 110);
    inject_key(&mut state, KEY_TAB, false, 120);
    assert!(state.builtin_shell.is_switcher_open());
    assert_eq!(
        state.builtin_shell.switcher().unwrap().selected_window_id(),
        Some(w2)
    );

    // Capture offscreen window thumbnails with Pixman and render switcher.
    let mut pixman = PixmanRenderer::new().expect("create PixmanRenderer");
    let out_geo = state.space.output_geometry(&output).unwrap();
    let primary = state.shell_primary_output_name();
    state.builtin_shell.capture_pending_thumbnails(
        &output,
        out_geo,
        primary.as_deref(),
        &state.space,
        &state.wm,
        &mut state.background,
        &mut state.shader_cache,
        &mut pixman,
    );
    state.prepare_shell_render(&output, &mut pixman);

    // Step forward with Tab -> w1, then backward with Shift+Tab -> w2.
    inject_key(&mut state, KEY_TAB, true, 130);
    inject_key(&mut state, KEY_TAB, false, 140);
    assert_eq!(
        state.builtin_shell.switcher().unwrap().selected_window_id(),
        Some(w1)
    );
    inject_key(&mut state, KEY_LEFTSHIFT, true, 150);
    inject_key(&mut state, KEY_TAB, true, 160);
    inject_key(&mut state, KEY_TAB, false, 170);
    inject_key(&mut state, KEY_LEFTSHIFT, false, 180);
    assert_eq!(
        state.builtin_shell.switcher().unwrap().selected_window_id(),
        Some(w2)
    );

    // Releasing Alt confirms switcher -> switches to workspace 2 and focuses w2!
    inject_key(&mut state, KEY_LEFTALT, false, 190);
    assert!(!state.builtin_shell.is_switcher_open());
    assert_eq!(state.wm.workspaces.active(), 2);
    assert_eq!(state.wm.active_window_id, Some(w2));

    // 2. Alt+Tab then click third card (w1 on workspace 1) activates w1 via `picked`.
    inject_key(&mut state, KEY_LEFTALT, true, 200);
    inject_key(&mut state, KEY_TAB, true, 210);
    inject_key(&mut state, KEY_TAB, false, 220);
    assert!(state.builtin_shell.is_switcher_open());
    let card_rect = state.builtin_shell.switcher().unwrap().card_rect();
    // Third card center: card_rect.x + 20 + 2 * (200 + 14) + 100
    let click_x = (card_rect.x + 20.0 + 2.0 * 214.0 + 100.0) as f64;
    let click_y = (card_rect.y + 100.0) as f64;
    inject_pointer_motion(&mut state, click_x, click_y, 230);
    inject_pointer_button(&mut state, BTN_LEFT, true, 240);
    inject_pointer_button(&mut state, BTN_LEFT, false, 250);
    inject_key(&mut state, KEY_LEFTALT, false, 260);

    assert!(!state.builtin_shell.is_switcher_open());
    assert_eq!(state.wm.workspaces.active(), 1);
    assert_eq!(state.wm.active_window_id, Some(w1));

    // 3. A window kept above the others lies on top but was not used last: the order goes by use.
    state.wm_set_layer(w3, favor_comp::wm::WindowLayer::Above);
    assert_eq!(state.wm.windows.last().map(|w| w.id), Some(w3));
    inject_key(&mut state, KEY_LEFTALT, true, 270);
    inject_key(&mut state, KEY_TAB, true, 280);
    inject_key(&mut state, KEY_TAB, false, 290);
    assert_eq!(state.builtin_shell.switcher().unwrap().selected_window_id(), Some(w2));
    inject_key(&mut state, KEY_LEFTALT, false, 300);
    assert_eq!(state.wm.active_window_id, Some(w2));

    // 4. A fullscreen game goes away by itself when the user leaves it: the next Alt+Tab returns to
    // it. A window the user minimized waits at the end.
    state.wm_set_layer(w3, favor_comp::wm::WindowLayer::Normal);
    state.wm_focus_window(w3).unwrap();
    state.wm_focus_window(w1).unwrap();
    c3.set_minimized();
    c3.roundtrip(&mut event_loop, &mut state);
    let away = |s: &FavorState<HeadlessBackend>, id| s.wm.window_by_id(id).unwrap().minimized;
    assert!(away(&state, w3) && state.wm.active_window_id == Some(w1));
    let mut time = 310;
    let mut alt_tab = |state: &mut FavorState<HeadlessBackend>| {
        for (key, down) in [(KEY_LEFTALT, true), (KEY_TAB, true), (KEY_TAB, false), (KEY_LEFTALT, false)] {
            inject_key(state, key, down, time);
            time += 10;
        }
        state.wm.active_window_id
    };
    assert_eq!(alt_tab(&mut state), Some(w3));
    assert!(!away(&state, w3));
    state.wm_focus_window(w1).unwrap();
    state.wm_minimize_window(w3).unwrap();
    assert_eq!(alt_tab(&mut state), Some(w2));
}

/// A click in the shell runs inside the dispatch of the pointer, which is locked then: a window
/// chosen by it must not touch the pointer before the click is over, or the desktop stands still.
#[test]
fn a_window_picked_with_the_mouse_does_not_stop_the_desktop() {
    let over = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = over.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(20));
        if !seen.load(std::sync::atomic::Ordering::Relaxed) {
            eprintln!("the desktop stands still after a click in the shell");
            std::process::exit(101);
        }
    });
    let mut pixman = PixmanRenderer::new().expect("create PixmanRenderer");
    let (mut event_loop, mut state, output) = setup_headless_compositor();
    state.wm.settings.appearance.animations = false;
    state.enable_headless_shell(OUTPUT_W as u32, 1.0).expect("enable headless built-in shell");
    let mut clients = Vec::new();
    for _ in 0..2 {
        let mut c = TestClient::connect(&mut event_loop, &mut state);
        c.create_toplevel_initial_commit(&mut event_loop, &mut state);
        c.commit_buffer(500, 400, &mut event_loop, &mut state);
        clients.push(c);
    }
    let (first, second) = (state.wm.windows[0].id, state.wm.windows[1].id);
    let mut time = 100;
    let mut click = |state: &mut FavorState<HeadlessBackend>, (x, y): (f64, f64)| {
        state.inject_pointer_at((x, y).into());
        inject_pointer_button(state, BTN_LEFT, true, time + 10);
        inject_pointer_button(state, BTN_LEFT, false, time + 20);
        time += 30;
    };
    let turn = |event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>, state: &mut FavorState<HeadlessBackend>| {
        for _ in 0..4 {
            let _ = event_loop.dispatch(Some(Duration::ZERO), state);
        }
    };

    // The overview of another monitor chooses inside the click itself.
    let other = add_second_output(&mut state);
    let other = state.space.output_geometry(&other).unwrap();
    state.wm_focus_window(first).unwrap();
    state.wm_move_to_next_output(first);
    for _ in 0..2 {
        state.wm_focus_window(second).unwrap();
        turn(&mut event_loop, &mut state);
        state.toggle_overview(0);
        state.prepare_shell_render(&output, &mut pixman);
        let card = state.builtin_shell.overview_side_rect(first).expect("a card on the other monitor");
        click(&mut state, (card.loc.x + card.size.w * 0.5, card.loc.y + card.size.h * 0.5));
        turn(&mut event_loop, &mut state);
        assert_eq!(state.wm.active_window_id, Some(first), "a click on a card of another monitor");
        assert!(!state.builtin_shell.is_overview_open());
    }

    // And from the row of Alt+Tab, to a window that fills another monitor: the pointer goes there.
    clients[0].set_fullscreen();
    clients[0].roundtrip(&mut event_loop, &mut state);
    state.wm_focus_window(second).unwrap();
    turn(&mut event_loop, &mut state);
    state.open_or_step_window_switcher(false);
    let card = state.builtin_shell.switcher().unwrap().card_rect();
    click(&mut state, (f64::from(card.x + 20.0 + 214.0 + 100.0), f64::from(card.y + 100.0)));
    turn(&mut event_loop, &mut state);
    assert_eq!(state.wm.active_window_id, Some(first), "a click in the row of windows");
    let at = state.pointer.current_location();
    assert!(other.to_f64().contains(at), "the pointer stayed behind at {at:?}, the monitor is {other:?}, fullscreen {}", state.wm.window_by_id(first).unwrap().fullscreen_on.is_some());
    over.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Nothing of the desktop shows through or takes input while the built-in lock screen is up: a
/// window that opens (an error dialog, a program started by a timer) is not drawn, does not get
/// the keyboard, and activating it does not move the focus. After unlocking it works normally.
#[test]
fn windows_stay_hidden_and_inputless_under_the_lock_screen() {
    let (mut event_loop, mut state, output) = setup_headless_compositor();
    state
        .enable_headless_shell(OUTPUT_W as u32, 1.0)
        .expect("enable headless built-in shell");
    state.lock_builtin_session();
    assert!(state.is_session_locked());

    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    assert_eq!(state.wm.windows.len(), 1);
    let id = state.wm.windows[0].id;

    let lock_focus = |state: &FavorState<HeadlessBackend>| {
        matches!(
            state.seat.get_keyboard().and_then(|kb| kb.current_focus()),
            Some(favor_comp::focus::KeyboardFocusTarget::ShellLayer(
                favor_comp::builtin_shell::ShellLayerId::LockScreen
            ))
        )
    };
    assert!(lock_focus(&state), "a window mapped under the lock screen must not take the keyboard");
    assert!(client.events.keyboard_enters.is_empty(), "the client must not get wl_keyboard.enter");

    // Activation (xdg-activation, dock, IPC) only raises it.
    let _ = state.wm_focus_window(id);
    assert!(lock_focus(&state), "activating a window must not move focus off the lock screen");

    // Not a single window surface in the frame.
    let mut pixman = PixmanRenderer::new().expect("create PixmanRenderer");
    let (elements, _) = output_elements(
        &output,
        &state.space,
        &state.wm,
        &state.session_lock,
        &state.builtin_shell,
        None,
        std::iter::empty(),
        &mut state.background,
        &mut state.shader_cache,
        &mut pixman,
        false,
    );
    assert!(
        !elements.iter().any(|e| matches!(
            e,
            OutputRenderElements::Window(_)
                | OutputRenderElements::RoundedSurface(_)
                | OutputRenderElements::Preview(_)
                | OutputRenderElements::Snapshot(_)
                | OutputRenderElements::ThemeReveal(_)
        )),
        "nothing of a window may be rendered over the lock screen"
    );

    // Unlocked: the window is back and can be focused.
    state.unlock_builtin_session();
    assert!(!state.is_session_locked());
    let _ = state.wm_focus_window(id);
    let focused = state
        .seat
        .get_keyboard()
        .and_then(|kb| kb.current_focus())
        .and_then(|f| f.wl_surface().map(|s| s.into_owned()));
    let window_surface = state.wm.window_by_id(id).and_then(|w| w.window.wl_surface().map(|s| s.into_owned()));
    assert_eq!(focused, window_surface, "after unlocking the window takes the keyboard again");
}

#[test]
fn leaving_fullscreen_returns_a_maximized_window_to_its_maximized_size() {
    // Firefox maximized -> video fullscreen -> back: the window must be maximized again (size
    // and place), not its old floating size while still drawing the "restore" button.
    let (mut event_loop, mut state, output) = setup_headless_compositor();
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let id = state.wm.windows[0].id;

    state.wm_maximize_window(id).expect("maximize");
    client.roundtrip(&mut event_loop, &mut state);
    let max_size = *client.events.toplevel_configure_sizes.last().expect("maximize configure");
    assert!(max_size.0 > 500 && max_size.1 > 400, "maximized size {max_size:?}");
    client.commit_buffer(max_size.0, max_size.1, &mut event_loop, &mut state);
    let max_loc = state.wm.window_by_id(id).unwrap().location;

    // xdg_toplevel.set_fullscreen(output: null) -> opcode 11
    write_wl_msg(&mut client.sock, client.xdg_toplevel_id, 11, &[0]);
    client.roundtrip(&mut event_loop, &mut state);
    assert_eq!(client.events.toplevel_configure_sizes.last(), Some(&(OUTPUT_W, OUTPUT_H)));
    client.commit_buffer(OUTPUT_W, OUTPUT_H, &mut event_loop, &mut state);
    assert_eq!(state.wm.window_by_id(id).unwrap().location, Point::from((0, 0)), "fullscreen covers the monitor");
    assert!(state.active_fullscreen_on_output(&output).is_some());

    // Super+Up while fullscreen must not shrink it.
    client.clear_events();
    state.wm_maximize_window(id).expect("maximize while fullscreen");
    client.roundtrip(&mut event_loop, &mut state);
    assert!(client
        .events
        .toplevel_configure_sizes
        .iter()
        .all(|s| *s == (OUTPUT_W, OUTPUT_H)), "{:?}", client.events.toplevel_configure_sizes);

    // xdg_toplevel.unset_fullscreen -> opcode 12
    client.clear_events();
    write_wl_msg(&mut client.sock, client.xdg_toplevel_id, 12, &[]);
    client.roundtrip(&mut event_loop, &mut state);
    assert_eq!(client.events.toplevel_configure_sizes.last(), Some(&max_size));
    let states = client.events.toplevel_configures.last().expect("configure states");
    assert!(states.contains(&(xdg_toplevel::State::Maximized as u32)));
    assert!(!states.contains(&(xdg_toplevel::State::Fullscreen as u32)));
    assert_eq!(state.wm.window_by_id(id).unwrap().location, max_loc);
}

#[test]
fn fullscreen_floating_window_returns_to_its_place_and_survives_focus_elsewhere() {
    let (mut event_loop, mut state, output) = setup_headless_compositor();
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let id = state.wm.windows[0].id;
    let win = state.wm.window_by_id(id).unwrap().window.clone();
    let spot = Point::from((300, 200));
    state.space.map_element(win, spot, false);
    state.wm.window_by_id_mut(id).unwrap().location = spot;

    write_wl_msg(&mut client.sock, client.xdg_toplevel_id, 11, &[0]);
    client.roundtrip(&mut event_loop, &mut state);
    client.commit_buffer(OUTPUT_W, OUTPUT_H, &mut event_loop, &mut state);
    assert_eq!(state.space.element_location(&state.wm.window_by_id(id).unwrap().window), Some(Point::from((0, 0))));

    // Keyboard focus going nowhere (another monitor, a panel) keeps the monitor fullscreen.
    state.wm.active_window_id = None;
    assert!(state.active_fullscreen_on_output(&output).is_some());

    write_wl_msg(&mut client.sock, client.xdg_toplevel_id, 12, &[]);
    client.roundtrip(&mut event_loop, &mut state);
    assert_eq!(state.wm.window_by_id(id).unwrap().location, spot, "back where it was");
}

fn move_window(state: &mut FavorState<HeadlessBackend>, id: u64, spot: (i32, i32)) {
    let win = state.wm.window_by_id(id).unwrap().window.clone();
    state.space.map_element(win, spot, false);
    state.wm.window_by_id_mut(id).unwrap().location = spot.into();
}

fn add_second_output(state: &mut FavorState<HeadlessBackend>) -> Output {
    let mode = OutputMode { size: (OUTPUT_W, OUTPUT_H).into(), refresh: 60_000 };
    let output = Output::new(
        "headless-2".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "FavorOS".into(),
            model: "Headless".into(),
        },
    );
    let _global = output.create_global::<FavorState<HeadlessBackend>>(&state.display_handle);
    output.change_current_state(Some(mode), Some(Transform::Normal), None, Some((OUTPUT_W, 0).into()));
    output.set_preferred(mode);
    state.space.map_output(&output, (OUTPUT_W, 0));
    output
}

#[test]
fn window_across_two_monitors_belongs_to_the_one_with_its_largest_part() {
    let (mut event_loop, mut state, output) = setup_headless_compositor();
    let second = add_second_output(&mut state);
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let id = state.wm.windows[0].id;
    let win = state.wm.window_by_id(id).unwrap().window.clone();

    move_window(&mut state, id, (OUTPUT_W - 300, 200));
    assert_eq!(state.wm_output_of_window(&win), Some(output.clone()));
    move_window(&mut state, id, (OUTPUT_W - 200, 200));
    assert_eq!(state.wm_output_of_window(&win), Some(second.clone()));

    // Minimized (nowhere on screen) it still belongs there, and maximizing uses that monitor.
    state.wm_minimize_window(id).expect("minimize");
    assert_eq!(state.wm_output_of_window(&win), Some(second.clone()));
    state.wm_unminimize_window(id).expect("unminimize");
    state.wm_maximize_window(id).expect("maximize");
    assert!(state.wm.window_by_id(id).unwrap().location.x >= OUTPUT_W, "maximized on the second monitor");

    // Dropped at an edge of the first monitor while most of it is still on the second.
    state.wm_restore_window(id).expect("restore");
    move_window(&mut state, id, (OUTPUT_W - 200, 200));
    let first_area = state.work_area_for_output(&output);
    state.wm_snap_window_in(id, SnapZone::Right, Some(first_area)).expect("snap");
    assert!(state.wm.window_by_id(id).unwrap().location.x < OUTPUT_W);
}

#[test]
fn menus_stay_clear_of_the_dock() {
    let (mut event_loop, mut state, output) = setup_headless_compositor();
    state
        .enable_headless_shell(OUTPUT_W as u32, 1.0)
        .expect("enable headless built-in shell");
    let area = state.work_area_for_output(&output);
    assert!(area.loc.y + area.size.h < OUTPUT_H, "the dock reserves space: {area:?}");
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let id = state.wm.windows[0].id;
    let spot = (100, area.loc.y + area.size.h - 400);
    move_window(&mut state, id, spot);

    // A 200x300 menu opening down from a button near the window's bottom, allowed to flip.
    let positioner = client.alloc_id();
    write_wl_msg(&mut client.sock, client.xdg_wm_base_id, 1, &[positioner]);
    write_wl_msg(&mut client.sock, positioner, 1, &[200, 300]);
    write_wl_msg(&mut client.sock, positioner, 2, &[10, 330, 80, 30]);
    write_wl_msg(&mut client.sock, positioner, 3, &[6]); // anchor bottom_left
    write_wl_msg(&mut client.sock, positioner, 4, &[8]); // gravity bottom_right
    write_wl_msg(&mut client.sock, positioner, 5, &[2 | 8]); // slide_y | flip_y
    let (surface, xdg_surface, popup) = (client.alloc_id(), client.alloc_id(), client.alloc_id());
    write_wl_msg(&mut client.sock, client.compositor_id, 0, &[surface]);
    write_wl_msg(&mut client.sock, client.xdg_wm_base_id, 2, &[xdg_surface, surface]);
    write_wl_msg(&mut client.sock, xdg_surface, 2, &[popup, client.xdg_surface_id, positioner]);
    client.popup_id = popup;
    write_wl_msg(&mut client.sock, surface, 6, &[]);
    client.roundtrip(&mut event_loop, &mut state);
    let &(_, y, _, h) = client.events.popup_configures.last().expect("popup configure");
    assert!(spot.1 + y + h <= area.loc.y + area.size.h, "menu ends at {} over the dock", spot.1 + y + h);
    assert_eq!(y, 30, "flipped above its button");
}

#[test]
fn dialogs_open_over_their_window_and_follow_it() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    add_second_output(&mut state);
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let parent = state.wm.windows[0].id;
    let parent_toplevel = client.xdg_toplevel_id;
    let spot = (OUTPUT_W + 300, 200);
    move_window(&mut state, parent, spot);
    // The pointer is on the other monitor.
    inject_pointer_motion(&mut state, 50.0, 50.0, 1);

    client.viewport_obj_id = None;
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    // xdg_toplevel.set_parent -> opcode 1
    write_wl_msg(&mut client.sock, client.xdg_toplevel_id, 1, &[parent_toplevel]);
    client.commit_buffer(200, 100, &mut event_loop, &mut state);
    let dialog = state.wm.windows.iter().map(|w| w.id).find(|w| *w != parent).unwrap();
    assert_eq!(state.wm.owner_of(dialog), Some(parent));
    assert_eq!(
        state.wm.window_by_id(dialog).unwrap().location,
        Point::from((spot.0 + 150, spot.1 + 150)),
        "centred over its window"
    );
    assert_eq!(state.wm.active_window_id, Some(dialog));
    let dock = state.shell_window_summaries();
    assert_eq!(dock.len(), 1, "the dialog has no place of its own in the dock");
    assert!(dock[0].id == parent && dock[0].focused);

    // A third window covers them; minimizing the parent takes the dialog along.
    let mut other = TestClient::connect(&mut event_loop, &mut state);
    other.create_toplevel_initial_commit(&mut event_loop, &mut state);
    other.commit_buffer(300, 300, &mut event_loop, &mut state);
    let third = state.wm.active_window_id.expect("the new window is active");
    state.wm_minimize_window(parent).expect("minimize");
    assert!(state.wm.window_by_id(dialog).unwrap().minimized);
    state.wm_focus_window(parent).expect("focus");
    assert!(!state.wm.window_by_id(parent).unwrap().minimized);
    assert!(!state.wm.window_by_id(dialog).unwrap().minimized);

    // Raising the dialog raises its window right below it.
    state.wm_focus_window(third).expect("focus third");
    state.wm_focus_window(dialog).expect("focus dialog");
    let order: Vec<u64> = state.wm.windows.iter().map(|w| w.id).collect();
    assert_eq!(order, vec![third, parent, dialog]);

    // To another workspace they go together.
    state.wm_move_window_to_workspace(parent, 2, false).expect("move");
    assert_eq!(state.wm.window_by_id(dialog).unwrap().workspace, 2);
    state.wm_move_window_to_workspace(dialog, 1, false).expect("move back");
    assert_eq!(state.wm.window_by_id(parent).unwrap().workspace, 1);

    // Closing the dialog returns the keyboard to its window, not to the topmost one.
    state.wm_focus_window(dialog).expect("focus dialog");
    state.wm.raise_in_stack(third);
    write_wl_msg(&mut client.sock, client.xdg_toplevel_id, 0, &[]);
    write_wl_msg(&mut client.sock, client.xdg_surface_id, 0, &[]);
    client.roundtrip(&mut event_loop, &mut state);
    assert!(state.wm.window_by_id(dialog).is_none());
    assert_eq!(state.wm.active_window_id, Some(parent));
}

#[test]
fn attention_request_shows_in_the_dock_until_the_window_is_used() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    let mut a = TestClient::connect(&mut event_loop, &mut state);
    a.create_toplevel_initial_commit(&mut event_loop, &mut state);
    a.commit_buffer(400, 300, &mut event_loop, &mut state);
    let first = state.wm.active_window_id.unwrap();
    let mut b = TestClient::connect(&mut event_loop, &mut state);
    b.create_toplevel_initial_commit(&mut event_loop, &mut state);
    b.commit_buffer(400, 300, &mut event_loop, &mut state);
    let second = state.wm.active_window_id.unwrap();

    let urgent = |state: &FavorState<HeadlessBackend>, id: u64| {
        state.shell_window_summaries().iter().any(|w| w.id == id && w.urgent)
    };
    state.wm_set_demands_attention(second, true);
    assert!(!urgent(&state, second), "the window in use has the attention already");
    state.wm_set_demands_attention(first, true);
    assert!(urgent(&state, first));
    state.wm_focus_window(first).expect("focus");
    assert!(!urgent(&state, first));
}

#[test]
fn silent_program_is_reported_and_forgiven_when_it_answers() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    state.wm.alive.timeout = Duration::from_millis(20);
    // Stands for the person choosing "Wait" (exit code 1).
    state.wm.alive.dialog_program = "false".into();
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(400, 300, &mut event_loop, &mut state);
    let id = state.wm.active_window_id.unwrap();

    // Answering in time: nothing happens.
    state.wm_check_alive(id, true);
    client.roundtrip(&mut event_loop, &mut state);
    let serial = client.events.pings.pop().expect("ping");
    write_wl_msg(&mut client.sock, client.xdg_wm_base_id, 3, &[serial]);
    client.roundtrip(&mut event_loop, &mut state);
    let wait = |event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>,
                state: &mut FavorState<HeadlessBackend>,
                ms: u64| {
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until {
            event_loop.dispatch(Some(Duration::from_millis(5)), state).expect("dispatch");
        }
    };
    wait(&mut event_loop, &mut state, 400);
    assert!(!state.wm.alive.is_hung(id));

    // Silence: reported, the window stays after "Wait", and an answer clears it.
    state.wm_check_alive(id, true);
    wait(&mut event_loop, &mut state, 600);
    assert!(state.wm.alive.is_hung(id));
    assert!(state.wm.window_by_id(id).is_some());
    client.roundtrip(&mut event_loop, &mut state);
    let serial = client.events.pings.pop().expect("second ping");
    write_wl_msg(&mut client.sock, client.xdg_wm_base_id, 3, &[serial]);
    client.roundtrip(&mut event_loop, &mut state);
    assert!(!state.wm.alive.is_hung(id));
}

#[test]
fn fractional_scale_of_a_mapped_window_does_not_deadlock() {
    // The preferred scale depends on the window's monitor, found by the window's own size.
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(400, 300, &mut event_loop, &mut state);
    let manager = client.bind_global("wp_fractional_scale_manager_v1", 1);
    let scale = client.alloc_id();
    // get_fractional_scale(id, surface) -> opcode 1
    write_wl_msg(&mut client.sock, manager, 1, &[scale, client.surface_id]);
    client.roundtrip(&mut event_loop, &mut state);
}

const KEY_ESC: u32 = 1;
const KEY_ENTER: u32 = 28;
const KEY_RIGHT: u32 = 106;
const KEY_DOWN: u32 = 108;

fn tap_key(state: &mut FavorState<HeadlessBackend>, key: u32) {
    inject_key(state, key, true, 5000);
    inject_key(state, key, false, 5001);
}

#[test]
fn a_window_moves_and_resizes_with_the_arrow_keys() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let id = state.wm.windows[0].id;
    move_window(&mut state, id, (200, 200));

    state.start_keyboard_drag(id, false);
    tap_key(&mut state, KEY_RIGHT);
    tap_key(&mut state, KEY_DOWN);
    assert_eq!(state.wm.window_by_id(id).unwrap().location, (210, 210).into());
    tap_key(&mut state, KEY_ENTER);
    assert!(state.wm.keyboard_drag.is_none() && !state.pointer.is_grabbed());
    tap_key(&mut state, KEY_RIGHT);
    assert_eq!(state.wm.window_by_id(id).unwrap().location, (210, 210).into(), "Enter ended it");

    // Escape puts it back.
    state.start_keyboard_drag(id, false);
    tap_key(&mut state, KEY_RIGHT);
    tap_key(&mut state, KEY_ESC);
    assert_eq!(state.wm.window_by_id(id).unwrap().location, (210, 210).into());
    assert!(!state.pointer.is_grabbed());

    // A click ends a resize too.
    state.start_keyboard_drag(id, true);
    assert!(state.pointer.is_grabbed());
    inject_pointer_button(&mut state, BTN_LEFT, true, 6000);
    inject_pointer_button(&mut state, BTN_LEFT, false, 6010);
    assert!(state.wm.keyboard_drag.is_none() && !state.pointer.is_grabbed());
}

#[test]
fn window_menu_keeps_a_window_on_top_and_on_every_workspace() {
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    state.enable_headless_shell(OUTPUT_W as u32, 1.0).expect("enable headless built-in shell");
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let (first, second) = (state.wm.windows[0].id, state.wm.windows[1].id);

    // Minimize, Maximize, Move, Resize, Always on top.
    state.open_window_menu(first, None);
    assert!(state.builtin_shell.is_context_menu_open());
    for _ in 0..5 {
        tap_key(&mut state, KEY_DOWN);
    }
    tap_key(&mut state, KEY_ENTER);
    let _ = event_loop.dispatch(Some(Duration::from_millis(5)), &mut state);
    assert!(!state.builtin_shell.is_context_menu_open());
    state.wm_focus_window(second).expect("focus");
    assert_eq!(state.wm.windows.last().map(|w| w.id), Some(first), "it stays above the one in use");
    assert_eq!(state.wm.active_window_id, Some(second));

    state.wm_set_sticky(first, true);
    state.wm.workspaces.set_count(2);
    state.wm_switch_workspace(2).expect("switch");
    assert_eq!(state.wm.window_by_id(first).unwrap().workspace, 2);
    assert_eq!(state.wm.window_by_id(second).unwrap().workspace, 1);
    // Sent away by hand it stays there.
    state.wm_move_window_to_workspace(first, 1, false).expect("move");
    assert!(!state.wm.window_by_id(first).unwrap().sticky);
}

/// The right button on a titlebar drawn by the system once asked the pointer for its place while
/// the pointer was delivering that very click, and the whole desktop stopped.
#[test]
fn right_click_on_the_titlebar_opens_the_window_menu() {
    const BTN_RIGHT: u32 = 0x111;
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    state.enable_headless_shell(OUTPUT_W as u32, 1.0).expect("enable headless built-in shell");
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    state.wm.windows[0].window.set_ssd(true);
    let frame = state.wm.windows[0].frame_rect().to_f64();
    let (x, y) = (frame.loc.x + 200.0, frame.loc.y + 15.0);

    inject_pointer_motion(&mut state, x, y, 10);
    inject_pointer_button(&mut state, BTN_RIGHT, true, 20);
    inject_pointer_button(&mut state, BTN_RIGHT, false, 30);
    let _ = event_loop.dispatch(Some(Duration::from_millis(5)), &mut state);
    assert!(state.builtin_shell.is_context_menu_open());
    assert_eq!(state.pointer.current_location(), (x, y).into());
}

#[test]
fn a_finger_moves_a_maximized_window_like_the_mouse() {
    use smithay::input::touch::{DownEvent, MotionEvent, UpEvent};
    let (mut event_loop, mut state, _output) = setup_headless_compositor();
    let mut client = TestClient::connect(&mut event_loop, &mut state);
    client.create_toplevel_initial_commit(&mut event_loop, &mut state);
    client.commit_buffer(500, 400, &mut event_loop, &mut state);
    let id = state.wm.windows[0].id;
    let window = state.wm.windows[0].window.clone();
    state.wm_maximize_window(id).expect("maximize");

    let touch = state.seat.add_touch();
    let slot = smithay::backend::input::TouchSlot::from(Some(0));
    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
    let at = |x: f64, y: f64| Point::<f64, Logical>::from((x, y));
    let motion = |state: &mut FavorState<HeadlessBackend>, x, y| {
        touch.motion(state, None, &MotionEvent { slot, location: at(x, y), time: 2 });
        touch.frame(state);
    };
    state.start_touch_move_grab(window, slot, serial, at(600.0, 40.0));
    touch.down(&mut state, None, &DownEvent { slot, location: at(600.0, 40.0), serial, time: 1 });
    motion(&mut state, 602.0, 41.0);
    assert_eq!(state.wm.window_by_id(id).unwrap().snap_state, WindowSnapState::Maximized, "a touch alone changes nothing");
    motion(&mut state, 620.0, 90.0);
    motion(&mut state, 640.0, 200.0);
    assert_eq!(state.wm.window_by_id(id).unwrap().snap_state, WindowSnapState::Floating);
    // Dropped at the left edge it takes that half.
    motion(&mut state, 1.0, 400.0);
    assert_eq!(state.wm.snap_preview.zone, Some(SnapZone::Left));
    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
    touch.up(&mut state, &UpEvent { slot, serial, time: 9 });
    assert_eq!(state.wm.window_by_id(id).unwrap().snap_state, WindowSnapState::Snapped(SnapZone::Left));
    assert!(state.wm.snap_preview.zone.is_none() && !touch.is_grabbed());
}
