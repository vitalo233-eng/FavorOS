use std::{
    collections::HashMap,
    fs,
    io::{self, BufWriter, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use image::{
    codecs::png::{CompressionType, FilterType, PngEncoder},
    ExtendedColorType, ImageEncoder,
};
use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, ButtonState, Device, DeviceCapability, Event, InputBackend, InputEvent,
            PointerButtonEvent, PointerMotionAbsoluteEvent, TouchDownEvent, TouchEvent, TouchMotionEvent, TouchSlot,
            TouchUpEvent, UnusedEvent,
        },
        renderer::pixman::PixmanRenderer,
    },
    input::keyboard::LedState,
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale as OutputScale, Subpixel},
    reexports::{
        calloop::EventLoop,
        wayland_server::{protocol::wl_surface::WlSurface, Display},
    },
    utils::{Logical, Point, Rectangle, Scale, Size, Transform},
};

use favor_comp::{
    anim::{
        aspect_cover_scale, evaluate_close_transform, evaluate_crossfade, genie_content_alpha,
        genie_shadow_alpha, genie_shadow_rect, genie_uniforms, sample_genie_uv, GenieParams,
        WindowAnim,
    },
    decorations::{HEADER_BAR_HEIGHT, WINDOW_CORNER_RADIUS},
    display::{DisplayMode, OutputInfo},
    frame_stats::BackendKind,
    render::{output_elements, prepare_window_snapshots},
    screenshot::ScreenshotRenderer,
    state::{Backend, ClientState, FavorState},
    wm::{SnapZone, WindowSnapState},
};
use favor_config::{DockPosition, DockVisibility, MinimizeStyle};
use favor_shell::titlebar::{render_titlebar_rgba, TitleBarButton, TitleBarParams};

const OUTPUT_NAME: &str = "Virtual-1";
const OUTPUT_W: i32 = 1280;
const OUTPUT_H: i32 = 800;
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
    /// A KDE frame object that insists on our title bar as GTK3 does, and the answers it got.
    kde_frame: u32,
    kde_answers: Vec<u32>,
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
            kde_frame: 0,
            kde_answers: Vec::new(),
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
    ) {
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
        // xdg_toplevel.set_title -> opcode 2, set_app_id -> opcode 3
        let title_payload = encode_wl_string(title);
        write_wl_msg(&mut self.sock, self.xdg_toplevel_id, 2, &title_payload);
        let app_payload = encode_wl_string(app_id);
        write_wl_msg(&mut self.sock, self.xdg_toplevel_id, 3, &app_payload);
        // Initial empty commit
        write_wl_msg(&mut self.sock, self.surface_id, 6, &[]);
        self.roundtrip(event_loop, state);

        self.commit_buffer(width, height, event_loop, state);
    }

    fn commit_buffer(
        &mut self,
        width: i32,
        height: i32,
        event_loop: &mut EventLoop<'static, FavorState<HeadlessBackend>>,
        state: &mut FavorState<HeadlessBackend>,
    ) {
        if let Some(serial) = self.last_configure_serial.take() {
            write_wl_msg(&mut self.sock, self.xdg_surface_id, 4, &[serial]);
        }
        let buf_id = self.alloc_id();
        write_wl_msg(
            &mut self.sock,
            self.single_pixel_mgr_id,
            1,
            &[buf_id, 0x2626_2626, 0x2c2c_2c2c, 0x3838_3838, u32::MAX],
        );
        let viewport_id = match self.viewport_obj_id {
            Some(id) => id,
            None => {
                let id = self.alloc_id();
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
        write_wl_msg(&mut self.sock, viewport_id, 2, &[width as u32, height as u32]);
        write_wl_msg(&mut self.sock, self.surface_id, 1, &[buf_id, 0, 0]);
        write_wl_msg(&mut self.sock, self.surface_id, 6, &[]);
        self.roundtrip(event_loop, state);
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
            state
                .display_handle
                .flush_clients()
                .expect("flush_clients");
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
                        let iface = String::from_utf8_lossy(&payload[8..8 + str_len - 1]).into_owned();
                        let ver = u32::from_ne_bytes(
                            payload[8 + padded..12 + padded].try_into().unwrap(),
                        );
                        self.globals.insert(iface, (name, ver));
                    }
                } else if obj == self.xdg_surface_id && opcode == 0 && payload.len() >= 4 {
                    let serial = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                    self.last_configure_serial = Some(serial);
                } else if self.kde_frame != 0 && obj == self.kde_frame && opcode == 0 && payload.len() >= 4 {
                    let mode = u32::from_ne_bytes(payload[0..4].try_into().unwrap());
                    self.kde_answers.push(mode);
                    if mode != 2 {
                        write_wl_msg(&mut self.sock, obj, 1, &[2]);
                    }
                }
            }
            if done {
                return;
            }
        }
        panic!("roundtrip timed out");
    }
}

struct TestHarness {
    event_loop: EventLoop<'static, FavorState<HeadlessBackend>>,
    state: FavorState<HeadlessBackend>,
    output: Output,
    renderer: PixmanRenderer,
}

impl TestHarness {
    fn new(animations: bool, dock_pos: DockPosition, dark: bool) -> Self {
        let event_loop: EventLoop<'static, FavorState<HeadlessBackend>> =
            EventLoop::try_new().expect("EventLoop::try_new");
        let display: Display<FavorState<HeadlessBackend>> =
            Display::new().expect("Display::new");
        let mut state = FavorState::init_headless(
            display,
            event_loop.handle(),
            HeadlessBackend,
            BackendKind::Pixman,
        );
        state.wm.settings.appearance.animations = animations;
        state.wm.settings.desktop.gestures_shown = true;
        // What a test saves never reaches the settings of this computer.
        state.wm.config_root = std::env::temp_dir().join(format!("favor-anim-test-{}", std::process::id()));
        state.wm.settings.appearance.dark = dark;
        state.wm.settings.appearance.minimize_style = MinimizeStyle::Genie;
        state.wm.settings.dock.position = dock_pos;
        state.wm.settings.dock.visibility = DockVisibility::default();

        let output = Output::new(
            OUTPUT_NAME.to_string(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "FavorOS".into(),
                model: "AnimTest".into(),
            },
        );
        let mode = OutputMode {
            size: (OUTPUT_W, OUTPUT_H).into(),
            refresh: 60_000,
        };
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(OutputScale::Integer(1)),
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        state.space.map_output(&output, (0, 0));
        let disp_mode = DisplayMode {
            width: OUTPUT_W as u32,
            height: OUTPUT_H as u32,
            refresh_mhz: 60_000,
            preferred: true,
        };
        state.display_state.upsert(OutputInfo {
            name: OUTPUT_NAME.to_string(),
            make: "FavorOS".to_string(),
            model: "AnimTest".to_string(),
            physical_mm: (0, 0),
            enabled: true,
            primary: true,
            current: Some(disp_mode),
            modes: vec![disp_mode],
            scale: 1.0,
            transform: "normal".to_string(),
            position: (0, 0),
            explicit_position: None,
            vrr: false,
            vrr_capable: false,
        });
        state
            .enable_headless_shell(OUTPUT_W as u32, 1.0)
            .expect("enable headless built-in shell");
        state.on_shell_settings_changed();
        state.relayout_outputs();
        let now: Duration = state.clock.now().into();
        state
            .background
            .apply_appearance(&state.wm.settings.appearance.clone(), now);

        let renderer = PixmanRenderer::new().expect("PixmanRenderer::new");
        Self {
            event_loop,
            state,
            output,
            renderer,
        }
    }

    fn pump(&mut self) {
        self.event_loop
            .dispatch(Some(Duration::from_millis(2)), &mut self.state)
            .expect("dispatch");
        self.state
            .display_handle
            .flush_clients()
            .expect("flush_clients");
    }
}

#[test]
fn disabled_animations_complete_immediately_and_leave_zero_redraws() {
    let mut h = TestHarness::new(false, DockPosition::Bottom, true);
    let mut client = TestClient::connect(&mut h.event_loop, &mut h.state);
    client.create_and_map(
        "favor-files",
        "Files",
        680,
        460,
        &mut h.event_loop,
        &mut h.state,
    );

    let win_id = h.state.wm.windows[0].id;
    assert!(h.state.wm.window_by_id(win_id).unwrap().anim.is_none());
    assert!(!h.state.wm.has_active_animations());

    // Minimize -> instant, no animation, no dock pulse.
    h.state.wm_minimize_window(win_id).expect("minimize");
    assert!(h.state.wm.window_by_id(win_id).unwrap().minimized);
    assert!(h.state.wm.window_by_id(win_id).unwrap().anim.is_none());
    assert!(!h.state.wm.has_active_animations());

    // Unminimize -> instant.
    h.state.wm_unminimize_window(win_id).expect("unminimize");
    assert!(!h.state.wm.window_by_id(win_id).unwrap().minimized);
    assert!(h.state.wm.window_by_id(win_id).unwrap().anim.is_none());
    assert!(!h.state.wm.has_active_animations());

    // Maximize -> instant.
    h.state.wm_maximize_window(win_id).expect("maximize");
    assert_eq!(
        h.state.wm.window_by_id(win_id).unwrap().snap_state,
        WindowSnapState::Maximized
    );
    assert!(h.state.wm.window_by_id(win_id).unwrap().anim.is_none());
    assert!(!h.state.wm.has_active_animations());

    // Unsnap for drag -> instant.
    let _ = h.state.wm_unsnap_for_drag(win_id, Point::from((500.0, 50.0)));
    assert_eq!(
        h.state.wm.window_by_id(win_id).unwrap().snap_state,
        WindowSnapState::Floating
    );
    assert!(h.state.wm.window_by_id(win_id).unwrap().anim.is_none());

    // Snap left & restore -> instant.
    h.state.wm_snap_window(win_id, SnapZone::Left).expect("snap left");
    assert!(h.state.wm.window_by_id(win_id).unwrap().anim.is_none());
    h.state.wm_restore_window(win_id).expect("restore");
    assert!(h.state.wm.window_by_id(win_id).unwrap().anim.is_none());

    // Close -> instant, zero closing entries.
    h.state.wm_close_window(win_id).expect("close");
    drop(client);
    h.pump();
    h.state.wm_cleanup_dead_windows();
    assert!(h.state.wm.closing.is_empty());
    assert!(!h.state.wm.has_active_animations());
}

#[test]
fn window_closes_when_no_frame_is_drawn() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    let mut client = TestClient::connect(&mut h.event_loop, &mut h.state);
    client.create_and_map("favor-files", "Files", 680, 460, &mut h.event_loop, &mut h.state);
    let win_id = h.state.wm.windows[0].id;

    // The display is off: no frame follows the request.
    h.state.wm_close_window(win_id).expect("close");
    assert!(h.state.wm.window_by_id(win_id).unwrap().close_after_snapshot);
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while h.state.wm.window_by_id(win_id).unwrap().close_after_snapshot {
        assert!(std::time::Instant::now() < until, "the close request never went out");
        h.event_loop.dispatch(Some(Duration::from_millis(20)), &mut h.state).expect("dispatch");
    }
    let w = h.state.wm.window_by_id(win_id).unwrap();
    assert!(!w.pending_close_snapshot && !w.needs_snapshot);
}

#[test]
fn interruptible_wm_actions_dock_launch_drag_unsnap_and_close_settle_cleanly() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);

    // 1. Open from dock: record a dock launch and verify the new window animates from the icon.
    let launch_now: Duration = h.state.clock.now().into();
    let dock_origin = Point::from((640.0, 760.0));
    h.state.wm.record_dock_launch(
        "favor-files".to_string(),
        "favor-files".to_string(),
        dock_origin,
        launch_now,
    );

    let mut client = TestClient::connect(&mut h.event_loop, &mut h.state);
    client.create_and_map(
        "favor-files",
        "Files",
        700,
        480,
        &mut h.event_loop,
        &mut h.state,
    );
    let win_id = h.state.wm.windows[0].id;
    let (open_start, target_rect) = {
        let entry = h.state.wm.window_by_id(win_id).unwrap();
        assert!(matches!(entry.anim, Some(WindowAnim::Open { .. })));
        (entry.visual_transform(), entry.frame_rect())
    };
    let start_cx = open_start.rect.loc.x + open_start.rect.size.w * 0.5;
    let start_cy = open_start.rect.loc.y + open_start.rect.size.h * 0.5;
    let target_cy = target_rect.loc.y as f64 + target_rect.size.h as f64 * 0.5;
    // Start position pulled clearly toward the bottom dock icon.
    assert!(
        start_cy > target_cy + 10.0,
        "dock-launched window should emerge from below toward center (start_cy={start_cy}, target_cy={target_cy}, start_cx={start_cx})"
    );

    // Advance open animation to completion -> zero lingering redraws.
    let mut t: Duration = h.state.clock.now().into();
    for _ in 0..80 {
        t += Duration::from_millis(16);
        h.state.advance_animations_for_output(t, &h.output);
    }
    assert!(
        h.state.wm.window_by_id(win_id).unwrap().anim.is_none(),
        "open animation must settle cleanly"
    );
    assert!(!h.state.wm.has_active_animations());

    // 2. Minimize with Genie, prepare software snapshot, interrupt mid-way with unminimize.
    h.state.wm_minimize_window(win_id).expect("minimize");
    {
        let entry = h.state.wm.window_by_id(win_id).unwrap();
        assert!(entry.minimized);
        assert!(entry.needs_snapshot);
        assert!(entry.anim.as_ref().unwrap().genie_params().is_some());
    }
    let scale = Scale::from(1.0);
    prepare_window_snapshots(
        &mut h.renderer,
        &mut h.state.wm,
        &mut h.state.shader_cache,
        scale,
    );
    assert!(!h.state.wm.window_by_id(win_id).unwrap().needs_snapshot);

    // Advance ~144 ms into minimize from its real start clock.
    let mut t_min: Duration = h.state.clock.now().into();
    for _ in 0..9 {
        t_min += Duration::from_millis(16);
        h.state.advance_animations_for_output(t_min, &h.output);
    }
    let before_interrupt = h.state.wm.window_by_id(win_id).unwrap().visual_transform();
    let genie_p_before = h
        .state
        .wm
        .window_by_id(win_id)
        .unwrap()
        .anim
        .as_ref()
        .unwrap()
        .genie_params()
        .unwrap()
        .progress;
    assert!(genie_p_before > 0.1 && genie_p_before < 0.9);

    // Interrupt mid-minimize with unminimize: must reverse seamlessly without jump!
    h.state.wm_unminimize_window(win_id).expect("unminimize");
    let after_interrupt = h.state.wm.window_by_id(win_id).unwrap().visual_transform();
    let genie_p_after = h
        .state
        .wm
        .window_by_id(win_id)
        .unwrap()
        .anim
        .as_ref()
        .unwrap()
        .genie_params()
        .unwrap()
        .progress;
    assert!(
        (genie_p_before - genie_p_after).abs() < 0.05,
        "genie progress jumped on interrupt: {genie_p_before} -> {genie_p_after}"
    );
    assert!(
        (before_interrupt.rect.loc.x - after_interrupt.rect.loc.x).abs() < 15.0
            && (before_interrupt.rect.loc.y - after_interrupt.rect.loc.y).abs() < 15.0,
        "visual rect jumped on minimize->unminimize interrupt"
    );

    // Finish unminimize.
    let mut t_unmin: Duration = h.state.clock.now().into();
    for _ in 0..40 {
        t_unmin += Duration::from_millis(16);
        h.state.advance_animations_for_output(t_unmin, &h.output);
    }
    assert!(h.state.wm.window_by_id(win_id).unwrap().anim.is_none());

    // 3. Maximize with crossfade + roundness/shadow morph, then commit resized buffer.
    h.state.wm_maximize_window(win_id).expect("maximize");
    {
        let entry = h.state.wm.window_by_id(win_id).unwrap();
        assert!(entry.needs_snapshot);
        let cf = entry
            .anim
            .as_ref()
            .unwrap()
            .crossfade_weights()
            .expect("maximize uses crossfade");
        assert!((cf.old_alpha + cf.new_alpha - 1.0).abs() < 1e-6);
    }
    prepare_window_snapshots(
        &mut h.renderer,
        &mut h.state.wm,
        &mut h.state.shader_cache,
        scale,
    );
    client.roundtrip(&mut h.event_loop, &mut h.state);
    let work_area = h.state.work_area_for_output(&h.output);
    client.commit_buffer(
        work_area.size.w,
        (work_area.size.h - HEADER_BAR_HEIGHT).max(1),
        &mut h.event_loop,
        &mut h.state,
    );
    let mut t_max: Duration = h.state.clock.now().into();
    for _ in 0..80 {
        t_max += Duration::from_millis(16);
        h.state.advance_animations_for_output(t_max, &h.output);
    }
    assert!(h.state.wm.window_by_id(win_id).unwrap().anim.is_none());

    // 4. Drag-unsnap maximized window: starts smoothly from maximized rect and glides under pointer.
    let unsnap_loc = h
        .state
        .wm_unsnap_for_drag(win_id, Point::from((640.0, 48.0)))
        .expect("unsnap_for_drag returns restored location");
    assert_eq!(
        h.state.wm.window_by_id(win_id).unwrap().snap_state,
        WindowSnapState::Floating
    );
    let drag_start_eval = {
        let entry = h.state.wm.window_by_id(win_id).unwrap();
        assert!(entry.anim.is_some(), "drag-unsnap must animate smoothly");
        entry.visual_transform()
    };
    // Starts at maximized width, not instantly snapped to restored width.
    assert!(drag_start_eval.rect.size.w > 900.0);
    // Simulate pointer moving while unsnap spring is still running.
    if let Some(entry) = h.state.wm.window_by_id_mut(win_id) {
        if let Some(anim) = entry.anim.as_mut() {
            anim.update_drag_target_loc(Point::from((unsnap_loc.x + 120, unsnap_loc.y + 40)));
        }
    }
    let after_drag_update = h.state.wm.window_by_id(win_id).unwrap().visual_transform();
    // The window is carried with the pointer at once (it must not trail behind it), by exactly
    // the pointer's movement — no jump to the end of the unsnap glide.
    let (dx, dy) = (
        after_drag_update.rect.loc.x - drag_start_eval.rect.loc.x,
        after_drag_update.rect.loc.y - drag_start_eval.rect.loc.y,
    );
    assert!(
        (dx - 120.0).abs() < 1e-6 && (dy - 40.0).abs() < 1e-6,
        "a drag carries the window by the pointer's movement, got ({dx}, {dy})"
    );
    // The size keeps settling: still wider than the restored window.
    assert!(after_drag_update.rect.size.w > 900.0);

    // 5. Close window: snapshot captured before client disconnects, close animation settles to zero.
    h.state.wm_close_window(win_id).expect("close");
    assert!(h.state.wm.window_by_id(win_id).unwrap().needs_snapshot);
    prepare_window_snapshots(
        &mut h.renderer,
        &mut h.state.wm,
        &mut h.state.shader_cache,
        scale,
    );
    assert!(h.state.shader_cache.window_snapshot(win_id).is_some());

    drop(client);
    // On a busy computer the end of the client is not seen in the first moment.
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while h.state.wm.closing.is_empty() && std::time::Instant::now() < until {
        h.pump();
        h.state.wm_cleanup_dead_windows();
    }
    assert_eq!(h.state.wm.closing.len(), 1);
    let close_id = h.state.wm.closing[0].id;
    prepare_window_snapshots(
        &mut h.renderer,
        &mut h.state.wm,
        &mut h.state.shader_cache,
        scale,
    );
    assert!(
        h.state.shader_cache.closing_snapshot(close_id).is_some(),
        "pre-close snapshot must transfer to closing window"
    );

    // Advance until close finishes -> zero lingering redraws.
    let mut t_close: Duration = h.state.clock.now().into();
    for _ in 0..25 {
        t_close += Duration::from_millis(16);
        h.state.advance_animations_for_output(t_close, &h.output);
    }
    assert!(h.state.wm.closing.is_empty());
    assert!(!h.state.wm.has_active_animations());
}

// ---------------------------------------------------------------------------
// Offscreen dark-theme animation frame snapshots -> docs/anim/*.png
// ---------------------------------------------------------------------------

/// Lets the compositor draw `frames` frames, 16 ms each; `seen` looks at the window after each.
fn run_frames(h: &mut TestHarness, from: Duration, frames: u32, mut seen: impl FnMut(&FavorState<HeadlessBackend>)) -> Duration {
    let mut t = from;
    for _ in 0..frames {
        t += Duration::from_millis(16);
        h.state.advance_animations_for_output(t, &h.output);
        prepare_window_snapshots(&mut h.renderer, &mut h.state.wm, &mut h.state.shader_cache, Scale::from(1.0));
        seen(&h.state);
    }
    t
}

/// Firefox asks for our title bar while it keeps its own, and GTK3 repeats the request after each
/// answer it does not like: they talked tens of thousands of times a second.
#[test]
fn a_refused_title_bar_is_not_argued_about_without_end() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    for (app, answers, ours) in [("org.mozilla.firefox", vec![1], false), ("org.gnome.Clocks", vec![2], true)] {
        let mut a = TestClient::connect(&mut h.event_loop, &mut h.state);
        a.create_and_map(app, "Window", 700, 420, &mut h.event_loop, &mut h.state);
        let id = h.state.wm.windows.last().unwrap().id;
        let manager = a.bind_global("org_kde_kwin_server_decoration_manager", 1);
        // A new frame object of the same window is answered too.
        for _ in 0..2 {
            a.kde_frame = a.alloc_id();
            a.kde_answers.clear();
            let frame = a.kde_frame;
            write_wl_msg(&mut a.sock, manager, 0, &[frame, a.surface_id]);
            write_wl_msg(&mut a.sock, frame, 1, &[2]);
            for _ in 0..10 {
                a.roundtrip(&mut h.event_loop, &mut h.state);
            }
            assert_eq!(a.kde_answers, answers, "{app}");
        }
        a.commit_buffer(700, 420, &mut h.event_loop, &mut h.state);
        assert_eq!(h.state.wm.window_by_id(id).unwrap().window.is_ssd(), ours, "{app}");
    }
}

#[test]
fn tablet_mode_takes_every_window_smoothly_and_gives_each_its_place_back() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    let mut a = TestClient::connect(&mut h.event_loop, &mut h.state);
    a.create_and_map("favor-files", "Files", 700, 420, &mut h.event_loop, &mut h.state);
    let mut b = TestClient::connect(&mut h.event_loop, &mut h.state);
    b.create_and_map("org.gnome.Clocks", "Clocks", 500, 400, &mut h.event_loop, &mut h.state);
    let ids: Vec<u64> = h.state.wm.windows.iter().map(|w| w.id).collect();
    // The first one asks for our title bar.
    let manager = a.bind_global("zxdg_decoration_manager_v1", 1);
    let decoration = a.alloc_id();
    write_wl_msg(&mut a.sock, manager, 1, &[decoration, a.xdg_toplevel_id]);
    write_wl_msg(&mut a.sock, decoration, 1, &[2]);
    a.roundtrip(&mut h.event_loop, &mut h.state);
    a.commit_buffer(700, 420, &mut h.event_loop, &mut h.state);
    assert!(h.state.wm.window_by_id(ids[0]).unwrap().window.is_ssd());
    let now: Duration = h.state.clock.now().into();
    run_frames(&mut h, now, 80, |_| {});
    h.state.wm_snap_window(ids[1], SnapZone::Left).expect("snap");
    b.commit_buffer(640, 600, &mut h.event_loop, &mut h.state);
    let now: Duration = h.state.clock.now().into();
    run_frames(&mut h, now, 80, |_| {});
    let before: Vec<_> = ids.iter().map(|id| {
        let w = h.state.wm.window_by_id(*id).unwrap();
        (w.snap_state, w.frame_rect())
    }).collect();

    let work = h.state.work_area_for_output(&h.output);
    h.state.wm.settings.desktop.tablet_mode = true;
    h.state.on_shell_settings_changed();
    assert!(h.state.has_active_animations());
    let full = h.state.work_area_for_output(&h.output);
    assert!(full.size.h > work.size.h, "the dock leaves its room to the programs");
    // No window jumps: from one frame to the next it moves a little.
    let start: Duration = h.state.clock.now().into();
    let mut last: HashMap<u64, Rectangle<f64, Logical>> = HashMap::new();
    let mut waves = 0;
    let look = |state: &FavorState<HeadlessBackend>, last: &mut HashMap<u64, Rectangle<f64, Logical>>| {
        for id in &ids {
            let r = state.wm.window_by_id(*id).unwrap().visual_transform().rect;
            if let Some(p) = last.insert(*id, r) {
                let step = (r.loc.x - p.loc.x).abs().max((r.loc.y - p.loc.y).abs()).max((r.size.w - p.size.w).abs()).max((r.size.h - p.size.h).abs());
                assert!(step < 190.0, "window {id} jumped by {step}: {p:?} -> {r:?}");
            }
        }
    };
    let mut count = |s: &FavorState<HeadlessBackend>| waves += usize::from(s.wm.tablet_wave.as_ref().is_some_and(|(_, on)| !on.is_empty()));
    // The programs answer with their new size while the windows are on their way.
    let t = run_frames(&mut h, start, 14, |s| {
        count(s);
        look(s, &mut last);
    });
    a.commit_buffer(full.size.w, full.size.h, &mut h.event_loop, &mut h.state);
    b.commit_buffer(full.size.w, full.size.h, &mut h.event_loop, &mut h.state);
    run_frames(&mut h, t, 106, |s| {
        count(s);
        look(s, &mut last);
    });
    assert!((40..50).contains(&waves), "the light crosses the screen once: {waves} frames");
    assert_eq!(h.state.wm.tablet_zoom, 1.0, "the wallpaper is as it was");
    assert!(!h.state.has_active_animations(), "nothing is drawn at rest");
    for id in &ids {
        let w = h.state.wm.window_by_id(*id).unwrap();
        assert!(!w.window.is_ssd(), "no title bar");
        assert_eq!((w.snap_state, w.frame_rect()), (WindowSnapState::Maximized, full));
        // The person cannot leave it by accident.
        h.state.wm_restore_window(*id).unwrap();
        assert_eq!(h.state.wm.window_by_id(*id).unwrap().snap_state, WindowSnapState::Maximized);
    }

    // A window opened now fills the screen from its first frame.
    let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
    c.create_and_map("org.mozilla.firefox", "Firefox", 800, 500, &mut h.event_loop, &mut h.state);
    let new = h.state.wm.windows.iter().map(|w| w.id).find(|id| !ids.contains(id)).unwrap();
    assert!(!h.state.wm.window_by_id(new).unwrap().placed, "it waits for the full size");
    c.commit_buffer(full.size.w, full.size.h, &mut h.event_loop, &mut h.state);
    let w = h.state.wm.window_by_id(new).unwrap();
    assert!(w.placed);
    assert_eq!(w.frame_rect(), full);

    // Back: every window where it was, the new one at the size it wanted.
    let now: Duration = h.state.clock.now().into();
    run_frames(&mut h, now, 80, |_| {});
    h.state.wm.settings.desktop.tablet_mode = false;
    h.state.on_shell_settings_changed();
    let start: Duration = h.state.clock.now().into();
    last.clear();
    let t = run_frames(&mut h, start, 16, |s| look(s, &mut last));
    a.commit_buffer(700, 420, &mut h.event_loop, &mut h.state);
    b.commit_buffer(before[1].1.size.w, before[1].1.size.h, &mut h.event_loop, &mut h.state);
    c.commit_buffer(800, 500, &mut h.event_loop, &mut h.state);
    run_frames(&mut h, t, 104, |s| look(s, &mut last));
    for (id, (snap, rect)) in ids.iter().zip(&before) {
        let w = h.state.wm.window_by_id(*id).unwrap();
        assert_eq!((w.snap_state, w.location), (*snap, rect.loc), "window {id}");
    }
    assert_eq!(h.state.wm.window_by_id(ids[0]).unwrap().frame_rect(), before[0].1);
    assert!(h.state.wm.window_by_id(ids[0]).unwrap().window.is_ssd());
    let w = h.state.wm.window_by_id(new).unwrap();
    assert_eq!((w.snap_state, w.frame_rect().size), (WindowSnapState::Floating, Size::from((800, 500))));
}

/// Changed one's mind on the way: everything turns round from where it is.
#[test]
fn the_change_to_tablet_mode_turns_round_without_a_jump() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    let mut a = TestClient::connect(&mut h.event_loop, &mut h.state);
    a.create_and_map("favor-files", "Files", 700, 420, &mut h.event_loop, &mut h.state);
    let mut b = TestClient::connect(&mut h.event_loop, &mut h.state);
    b.create_and_map("org.gnome.Clocks", "Clocks", 500, 400, &mut h.event_loop, &mut h.state);
    let now: Duration = h.state.clock.now().into();
    run_frames(&mut h, now, 80, |_| {});
    let ids: Vec<u64> = h.state.wm.windows.iter().map(|w| w.id).collect();
    let rects = |s: &FavorState<HeadlessBackend>| ids.iter().map(|id| s.wm.window_by_id(*id).unwrap().visual_transform().rect).collect::<Vec<_>>();
    let rest = rects(&h.state);
    let mut last = (rest.clone(), None::<favor_comp::tablet_mode::WaveSample>);
    let wave_of = |s: &FavorState<HeadlessBackend>| s.wm.tablet_wave.as_ref().and_then(|(_, on)| on.first().map(|(_, w)| *w));
    let mut shown = now;
    for (i, frames) in [9u32, 6, 11, 120].into_iter().enumerate() {
        // The frames ran ahead of the clock the turn is made by, or behind it: they meet first.
        while Duration::from(h.state.clock.now()) < shown {
            std::thread::sleep(Duration::from_millis(1));
        }
        let now: Duration = h.state.clock.now().into();
        run_frames(&mut h, now, 1, |s| last = (rects(s), wave_of(s)));
        h.state.wm.settings.desktop.tablet_mode = i % 2 == 0;
        h.state.on_shell_settings_changed();
        let now: Duration = h.state.clock.now().into();
        shown = run_frames(&mut h, now, frames, |s| {
            let r = rects(s);
            for (r, p) in r.iter().zip(&last.0) {
                let step = (r.loc - p.loc).x.abs().max((r.loc - p.loc).y.abs()).max((r.size.w - p.size.w).abs()).max((r.size.h - p.size.h).abs());
                assert!(step < 190.0, "turn {i}: {p:?} -> {r:?}");
            }
            let wave = wave_of(s);
            if let (Some(w), Some(p)) = (wave, last.1) {
                assert!((w.radius - p.radius).abs() < 0.35 && (w.alpha - p.alpha).abs() < 0.5, "turn {i}: {p:?} -> {w:?}");
            }
            last = (r, wave);
        });
    }
    assert_eq!(rects(&h.state), rest, "all is as it was");
    assert!(!h.state.has_active_animations());
}

/// A touch screen and a mouse of the tests.
struct Hands;

#[derive(PartialEq, Eq, Hash)]
struct HandsDevice;

impl Device for HandsDevice {
    fn id(&self) -> String {
        "hands".into()
    }
    fn name(&self) -> String {
        "Hands".into()
    }
    fn has_capability(&self, c: DeviceCapability) -> bool {
        matches!(c, DeviceCapability::Pointer | DeviceCapability::Touch)
    }
    fn usb_id(&self) -> Option<(u32, u32)> {
        None
    }
    fn syspath(&self) -> Option<PathBuf> {
        None
    }
}

struct HandEvent {
    x: f64,
    y: f64,
    pressed: bool,
    ms: u64,
    finger: u32,
}

impl Event<Hands> for HandEvent {
    fn time(&self) -> u64 {
        self.ms * 1000
    }
    fn device(&self) -> HandsDevice {
        HandsDevice
    }
}
impl AbsolutePositionEvent<Hands> for HandEvent {
    fn x(&self) -> f64 {
        self.x
    }
    fn y(&self) -> f64 {
        self.y
    }
    fn x_transformed(&self, _: i32) -> f64 {
        self.x
    }
    fn y_transformed(&self, _: i32) -> f64 {
        self.y
    }
}
impl PointerMotionAbsoluteEvent<Hands> for HandEvent {}
impl PointerButtonEvent<Hands> for HandEvent {
    fn button_code(&self) -> u32 {
        0x110
    }
    fn state(&self) -> ButtonState {
        if self.pressed { ButtonState::Pressed } else { ButtonState::Released }
    }
}
impl TouchEvent<Hands> for HandEvent {
    fn slot(&self) -> TouchSlot {
        Some(self.finger).into()
    }
}
impl TouchDownEvent<Hands> for HandEvent {}
impl TouchMotionEvent<Hands> for HandEvent {}
impl TouchUpEvent<Hands> for HandEvent {}

impl InputBackend for Hands {
    type Device = HandsDevice;
    type KeyboardKeyEvent = UnusedEvent;
    type PointerAxisEvent = UnusedEvent;
    type PointerButtonEvent = HandEvent;
    type PointerMotionEvent = UnusedEvent;
    type PointerMotionAbsoluteEvent = HandEvent;
    type GestureSwipeBeginEvent = UnusedEvent;
    type GestureSwipeUpdateEvent = UnusedEvent;
    type GestureSwipeEndEvent = UnusedEvent;
    type GesturePinchBeginEvent = UnusedEvent;
    type GesturePinchUpdateEvent = UnusedEvent;
    type GesturePinchEndEvent = UnusedEvent;
    type GestureHoldBeginEvent = UnusedEvent;
    type GestureHoldEndEvent = UnusedEvent;
    type TouchDownEvent = HandEvent;
    type TouchUpEvent = HandEvent;
    type TouchMotionEvent = HandEvent;
    type TouchCancelEvent = UnusedEvent;
    type TouchFrameEvent = UnusedEvent;
    type TabletToolAxisEvent = UnusedEvent;
    type TabletToolProximityEvent = UnusedEvent;
    type TabletToolTipEvent = UnusedEvent;
    type TabletToolButtonEvent = UnusedEvent;
    type SwitchToggleEvent = UnusedEvent;
    type SpecialEvent = UnusedEvent;
}

/// One gesture: down at `from`, then through `points` (x, y, ms), frames drawn on the way.
struct Hand {
    mouse: bool,
    t: Duration,
}

impl Hand {
    fn send(&self, h: &mut TestHarness, x: f64, y: f64, what: u8) {
        self.send_as(h, 0, x, y, what);
    }

    fn send_as(&self, h: &mut TestHarness, finger: u32, x: f64, y: f64, what: u8) {
        let e = HandEvent { x, y, pressed: what == 0, ms: self.t.as_millis() as u64, finger };
        h.state.process_input_event_windowed::<Hands>(match (self.mouse, what) {
            (true, 1) => InputEvent::PointerMotionAbsolute { event: e },
            (true, _) => InputEvent::PointerButton { event: e },
            (false, 0) => InputEvent::TouchDown { event: e },
            (false, 1) => InputEvent::TouchMotion { event: e },
            (false, _) => InputEvent::TouchUp { event: e },
        }, OUTPUT_NAME);
    }

    fn swipe(&mut self, h: &mut TestHarness, from: (f64, f64), points: &[(f64, f64, u32)], lift: bool, mut seen: impl FnMut(&FavorState<HeadlessBackend>)) {
        if self.mouse {
            self.send(h, from.0, from.1, 1);
        }
        self.send(h, from.0, from.1, 0);
        let mut at = from;
        for (x, y, ms) in points {
            let n = (ms / 8).max(1);
            for i in 1..=n {
                self.t += Duration::from_millis(8);
                let k = f64::from(i) / f64::from(n);
                if (*x, *y) != at {
                    self.send(h, at.0 + (x - at.0) * k, at.1 + (y - at.1) * k, 1);
                }
                if i % 2 == 0 {
                    h.state.advance_animations_for_output(self.t, &h.output);
                    seen(&h.state);
                }
            }
            at = (*x, *y);
        }
        if lift {
            self.send(h, at.0, at.1, 2);
        }
    }

    /// The same finger goes on.
    fn swipe_on(&mut self, h: &mut TestHarness, mut at: (f64, f64), points: &[(f64, f64, u32)]) {
        for (x, y, ms) in points {
            let n = (ms / 16).max(1);
            for i in 1..=n {
                self.t += Duration::from_millis(16);
                let k = f64::from(i) / f64::from(n);
                if (*x, *y) != at {
                    self.send(h, at.0 + (x - at.0) * k, at.1 + (y - at.1) * k, 1);
                }
                h.state.advance_animations_for_output(self.t, &h.output);
            }
            at = (*x, *y);
        }
    }

    fn rest(&mut self, h: &mut TestHarness, frames: u32, mut seen: impl FnMut(&FavorState<HeadlessBackend>)) {
        for _ in 0..frames {
            self.t += Duration::from_millis(16);
            h.state.advance_animations_for_output(self.t, &h.output);
            prepare_window_snapshots(&mut h.renderer, &mut h.state.wm, &mut h.state.shader_cache, Scale::from(1.0));
            seen(&h.state);
        }
    }
}

fn tablet_with_three_windows() -> (TestHarness, Vec<TestClient>, Vec<u64>) {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    h.state.wm.settings.desktop.tablet_mode = true;
    h.state.on_shell_settings_changed();
    let work = h.state.work_area_for_output(&h.output);
    let mut clients = Vec::new();
    let mut ids = Vec::new();
    for app in ["one", "two", "three"] {
        let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
        c.create_and_map(app, app, 700, 420, &mut h.event_loop, &mut h.state);
        c.commit_buffer(work.size.w, work.size.h, &mut h.event_loop, &mut h.state);
        ids.push(h.state.wm.active_window_id.expect("focused"));
        clients.push(c);
    }
    (h, clients, ids)
}

impl TestHarness {
    /// The client went away: the server learns it.
    fn dispatch_until_gone(&mut self, id: u64) {
        for _ in 0..50 {
            self.event_loop.dispatch(Some(Duration::from_millis(2)), &mut self.state).expect("dispatch");
            self.state.display_handle.flush_clients().expect("flush");
            self.state.wm_cleanup_dead_windows();
            if self.state.wm.window_by_id(id).is_none() {
                return;
            }
        }
        panic!("the window is still there");
    }
}

/// A program put into a circle at the edge opens as a card, goes back when another window is used,
/// and returns to the whole screen.
#[test]
fn a_program_lives_in_a_circle() {
    let (mut h, mut clients, ids) = tablet_with_three_windows();
    let work = h.state.work_area_for_output(&h.output);
    let full = h.state.wm.window_by_id(ids[2]).unwrap().frame_rect();
    assert_eq!(full.size, work.size);
    let turn = |h: &mut TestHarness| {
        for _ in 0..10 {
            h.event_loop.dispatch(Some(Duration::from_millis(2)), &mut h.state).expect("dispatch");
            h.state.display_handle.flush_clients().expect("flush");
        }
    };
    h.state.wm_make_bubble(ids[2]);
    turn(&mut h);
    let w = h.state.wm.window_by_id(ids[2]).unwrap();
    assert!(w.minimized && !h.state.tablet_mode.holds(ids[2]));
    assert_eq!(h.state.wm.active_window_id, Some(ids[1]));
    // The row of programs does not have it.
    assert_eq!(h.state.wm.bubbles.list.len(), 1);

    h.state.wm_bubble_open(ids[2]);
    clients[2].commit_buffer(540, 600, &mut h.event_loop, &mut h.state);
    turn(&mut h);
    let w = h.state.wm.window_by_id(ids[2]).unwrap();
    assert!(!w.minimized && w.frame_rect().size.w < work.size.w, "{:?}", w.frame_rect());
    assert!(work.contains_rect(w.frame_rect()), "{:?} in {work:?}", w.frame_rect());
    assert_eq!(h.state.wm.active_window_id, Some(ids[2]));

    // Another program is used: the card goes back into the circle.
    let _ = h.state.wm_focus_window(ids[0]);
    turn(&mut h);
    assert_eq!(h.state.wm.bubbles.open, None);
    assert!(h.state.wm.window_by_id(ids[2]).unwrap().minimized);
    assert_eq!(h.state.wm.active_window_id, Some(ids[0]));

    // Two circles: the other one opens instead of the first.
    h.state.wm_make_bubble(ids[1]);
    turn(&mut h);
    let _ = h.state.wm_focus_window(ids[2]);
    turn(&mut h);
    assert_eq!(h.state.wm.bubbles.open, Some(ids[2]));
    h.state.wm_bubble_open(ids[1]);
    turn(&mut h);
    assert_eq!((h.state.wm.bubbles.open, h.state.wm.window_by_id(ids[2]).unwrap().minimized), (Some(ids[1]), true));

    // To the whole screen again.
    h.state.wm_bubble_return(ids[1]);
    turn(&mut h);
    assert!(h.state.tablet_mode.holds(ids[1]) && !h.state.wm.bubbles.has(ids[1]));
    assert_eq!(h.state.wm.active_window_id, Some(ids[1]));
    assert!(!h.state.wm.window_by_id(ids[1]).unwrap().sticky);

    // Its window is gone, so is the circle.
    drop(clients.remove(2));
    h.dispatch_until_gone(ids[2]);
    assert!(h.state.wm.bubbles.list.is_empty());
}

/// The circle under a finger: it is carried to the other edge, a touch opens it, one beside it
/// closes it, and in the circle at the bottom its program goes.
#[test]
fn a_circle_is_carried_opened_and_put_away() {
    for mouse in [false, true] {
        let (mut h, _clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        h.state.wm.settings.appearance.animations = false;
        let work = h.state.work_area_for_output(&h.output).to_f64();
        h.state.wm_make_bubble(ids[2]);
        let middle = |h: &TestHarness| {
            let b = &h.state.wm.bubbles.list[0];
            (b.x.target() + 30.0, b.y.target() + 30.0)
        };
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        let from = middle(&h);
        assert!(from.0 < 40.0);
        // Slowly over the middle: it stays on that side.
        let to = (work.loc.x + work.size.w - 80.0, 300.0);
        hand.swipe(&mut h, from, &[(to.0, to.1, 400), (to.0, to.1, 200)], true, |_| {});
        let there = middle(&h);
        assert!(there.0 > work.loc.x + work.size.w - 40.0, "{there:?}");
        assert_eq!(h.state.wm.bubbles.open, None);

        hand.swipe(&mut h, there, &[], true, |_| {});
        assert_eq!(h.state.wm.bubbles.open, Some(ids[2]));
        // Beside the card.
        let card = h.state.wm.window_by_id(ids[2]).unwrap().frame_rect().to_f64();
        let beside = (card.loc.x - 20.0, 560.0);
        assert!(card.loc.x > 60.0, "{card:?}");
        hand.swipe(&mut h, beside, &[], true, |_| {});
        h.event_loop.dispatch(Some(Duration::from_millis(2)), &mut h.state).expect("dispatch");
        assert!(!mouse || h.state.wm.active_window_id != Some(ids[2]), "the one behind was clicked");
        assert_eq!(h.state.wm.bubbles.open, None);
        assert!(h.state.wm.window_by_id(ids[2]).unwrap().minimized);

        let c = favor_comp::wm::pip::touch::circle_center(work.to_i32_round());
        let from = middle(&h);
        hand.swipe(&mut h, from, &[(c.x, c.y, 400), (c.x, c.y, 200)], true, |_| {});
        assert!(h.state.wm.bubbles.list.is_empty());
    }
}

/// A program started for it opens in a circle, also when it is slow; carried over a lower corner an
/// icon of the dock shows where the circle would stand.
#[test]
fn a_program_is_started_into_a_circle() {
    for tablet in [true, false] {
        let mut h = TestHarness::new(true, DockPosition::Bottom, true);
        h.state.wm.settings.desktop.tablet_mode = tablet;
        h.state.wm.settings.appearance.animations = false;
        h.state.on_shell_settings_changed();
        let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
        c.create_and_map("first", "first", 700, 420, &mut h.event_loop, &mut h.state);
        let first = h.state.wm.windows[0].id;
        h.state.wm_bubble_wait();
        let mut d = TestClient::connect(&mut h.event_loop, &mut h.state);
        d.create_and_map("second", "second", 700, 420, &mut h.event_loop, &mut h.state);
        let from = std::time::Instant::now();
        while h.state.wm.bubbles.open.is_none() {
            assert!(from.elapsed() < Duration::from_secs(3), "tablet {tablet}: never in a circle");
            h.pump();
        }
        let id = h.state.wm.bubbles.open.unwrap();
        assert_ne!(id, first, "the one that was there stays");
        assert_eq!(h.state.wm.bubbles.list.len(), 1);

        // The next one opens as usual.
        let mut e = TestClient::connect(&mut h.event_loop, &mut h.state);
        e.create_and_map("third", "third", 700, 420, &mut h.event_loop, &mut h.state);
        for _ in 0..5 {
            h.pump();
        }
        assert_eq!(h.state.wm.bubbles.list.len(), 1, "tablet {tablet}");

        // New notes of the program are seen on the closed circle, until it is opened.
        h.state.wm_bubble_close();
        let notes = |h: &mut TestHarness, n: u32| {
            h.state.builtin_shell.dock_mut().expect("the dock").set_badges([("second".to_string(), n)].into());
            h.state.bubble_heed_notes();
            h.state.wm.bubbles.list[0].note
        };
        assert!(notes(&mut h, 2), "tablet {tablet}");
        h.state.bubble_hint_at("third", OUTPUT_W as f32 - 40.0, OUTPUT_H as f32 - 150.0);
        look(&mut h, &format!("dot-{tablet}"));
        h.state.wm_bubble_open(id);
        assert!(!notes(&mut h, 2), "seen");
        h.state.wm_bubble_close();
        assert!(!notes(&mut h, 2), "still seen");
        assert!(notes(&mut h, 3), "one more came");
        h.state.wm_bubble_dismiss(id);
        assert!(h.state.wm.bubbles.list.is_empty());

        let (w, b) = (OUTPUT_W as f32, OUTPUT_H as f32);
        for (x, y, corner) in [(40.0, b - 150.0, Some(true)), (w - 40.0, b - 150.0, Some(false)), (w / 2.0, b - 150.0, None), (40.0, 60.0, None)] {
            h.state.bubble_hint_at("third", x, y);
            assert_eq!(h.state.wm.bubble_hint, corner, "tablet {tablet}: {x} {y}");
            assert_eq!(h.state.wm.bubble_hint_at.is_some(), corner.is_some());
        }
    }
}

/// A program that never draws in the size it is asked for is shown as it is, and soon; one that
/// answers is not seen before.
#[test]
fn a_window_that_does_not_answer_is_shown_all_the_same() {
    for tablet in [true, false] {
        for answers in [true, false] {
            let mut h = TestHarness::new(true, DockPosition::Bottom, true);
            h.state.wm.settings.desktop.tablet_mode = tablet;
            h.state.on_shell_settings_changed();
            let work = h.state.work_area_for_output(&h.output);
            // In tablet mode it is asked to grow, otherwise it is larger than the screen.
            let (w, ht) = if tablet { (700, 420) } else { (OUTPUT_W + 300, OUTPUT_H + 200) };
            let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
            c.create_and_map("still", "still", w, ht, &mut h.event_loop, &mut h.state);
            let id = h.state.wm.windows[0].id;
            let ready = |h: &TestHarness| h.state.wm.window_by_id(id).map(|w| (w.placed, w.not_ready())).expect("the window");
            assert_eq!(ready(&h), (false, true), "tablet {tablet}: hidden while it is asked");
            if answers {
                c.commit_buffer(work.size.w, work.size.h - 60, &mut h.event_loop, &mut h.state);
                assert_eq!(ready(&h), (true, false), "tablet {tablet}: shown with the answer");
                continue;
            }
            let from = std::time::Instant::now();
            while ready(&h) != (true, false) {
                assert!(from.elapsed() < Duration::from_secs(3), "tablet {tablet}: never shown");
                h.pump();
            }
            assert!(from.elapsed() > Duration::from_millis(250), "tablet {tablet}: it had time to answer");
            assert_eq!(smithay::desktop::space::SpaceElement::geometry(&h.state.wm.window_by_id(id).expect("the window").window).size, (w, ht).into());
            let seen = h.state.space.elements().any(|e| e.id() == id);
            assert!(seen, "tablet {tablet}: it is on the screen");
        }
    }
}

/// Nothing moves. Taking pictures wakes parts that run by the clock of the machine.
fn calm(h: &TestHarness) -> bool {
    let moving: Vec<_> = h.state.moving().filter(|(_, moves)| *moves).map(|(who, _)| who).collect();
    if !moving.is_empty() {
        let desk = h.state.builtin_shell.desktop().is_some_and(|d| d.has_active_animations());
        let dock = h.state.builtin_shell.dock().is_some_and(|d| d.has_active_animations());
        eprintln!("still moving: {moving:?}, desktop {desk}, dock {dock}");
    }
    std::env::var_os("FAVOR_PREVIEW_DIR").is_some() || moving.is_empty()
}

/// The same once the markup, which counts real time, has come to rest: it does so by itself.
fn comes_to_rest(h: &mut TestHarness) -> bool {
    for _ in 0..60 {
        if calm(h) {
            return true;
        }
        h.state.prepare_shell_render(&h.output, &mut h.renderer);
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// The whole screen as it is now, into `FAVOR_PREVIEW_DIR` (nothing without it).
fn look(h: &mut TestHarness, name: &str) {
    if let Some(dir) = std::env::var_os("FAVOR_PREVIEW_DIR") {
        let (w, hh, px) = picture(h);
        write_png(&PathBuf::from(dir).join(format!("{name}.png")), &RgbaCanvas::from_rgba(w, hh, px));
    }
}

fn picture(h: &mut TestHarness) -> (u32, u32, Vec<u8>) {
    let size = Size::from((OUTPUT_W, OUTPUT_H));
    h.state.background.prepare_render(&mut h.renderer, &mut h.state.shader_cache, OUTPUT_NAME, size);
    h.state.sync_shell_wm_state();
    // The dock and the panels run by the clock of the machine.
    for _ in 0..25 {
        h.state.shell_tick_animations_at(h.state.clock.now().into());
        h.state.prepare_shell_render(&h.output, &mut h.renderer);
        std::thread::sleep(Duration::from_millis(16));
    }
    let (elements, clear) = output_elements(
        &h.output,
        &h.state.space,
        &h.state.wm,
        &h.state.session_lock,
        &h.state.builtin_shell,
        Some(OUTPUT_NAME),
        std::iter::empty(),
        &mut h.state.background,
        &mut h.state.shader_cache,
        &mut h.renderer,
        false,
    );
    h.renderer.capture_output_rgba(&h.output, &elements, clear).expect("picture")
}

/// The same hand movements with a finger and with the mouse.
#[test]
fn gestures_of_tablet_mode_move_the_windows() {
    for mouse in [false, true] {
        let (mut h, _clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let full = h.state.work_area_for_output(&h.output);
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        assert!(calm(&h), "at rest");
        let rect = |s: &FavorState<HeadlessBackend>, id: u64| s.wm.window_by_id(id).unwrap().visual_transform().rect;
        let top = |s: &FavorState<HeadlessBackend>| s.wm.active_window_id;

        // Along the edge to the right: the window before this one; again: the one before that.
        for (n, want) in [(1, ids[1]), (2, ids[0])] {
            hand.swipe(&mut h, (500.0, 795.0), &[(700.0, 792.0, 120)], true, |_| {});
            assert_eq!(top(&h.state), Some(want), "switch {n}, mouse {mouse}");
            hand.rest(&mut h, 80, |_| {});
            assert_eq!(rect(&h.state, want), full.to_f64());
            assert!(calm(&h));
        }
        // To the left: forth again, in the same order.
        hand.swipe(&mut h, (700.0, 795.0), &[(500.0, 792.0, 120)], true, |_| {});
        assert_eq!(top(&h.state), Some(ids[1]));
        // Caught while it still moves: on to the newest one.
        hand.rest(&mut h, 3, |_| {});
        hand.swipe(&mut h, (700.0, 795.0), &[(500.0, 792.0, 120)], true, |_| {});
        assert_eq!(top(&h.state), Some(ids[2]));
        hand.rest(&mut h, 80, |_| {});

        // Up and back down: nothing changes; the window followed without a jump.
        let mut last = rect(&h.state, ids[2]);
        let mut smallest = last.size.w;
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 300), (640.0, 790.0, 200)], true, |s| {
            let r = rect(s, ids[2]);
            assert!((r.size.w - last.size.w).abs() < 80.0 && (r.loc.y - last.loc.y).abs() < 60.0, "{last:?} -> {r:?}");
            smallest = smallest.min(r.size.w);
            last = r;
        });
        assert!(smallest < 0.8 * f64::from(full.size.w), "it shrinks under the finger: {smallest}");
        hand.rest(&mut h, 80, |_| {});
        assert_eq!((top(&h.state), rect(&h.state, ids[2])), (Some(ids[2]), full.to_f64()));

        // Up with a pause: the open programs.
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 560.0, 250), (640.0, 560.0, 420)], true, |_| {});
        assert!(h.state.builtin_shell.is_overview_open());
        hand.rest(&mut h, 80, |_| {});
        look(&mut h, "recents");
        // "Back" closes them.
        hand.swipe(&mut h, (3.0, 400.0), &[(120.0, 402.0, 160)], true, |_| {});
        assert!(!h.state.builtin_shell.is_overview_open());
        hand.rest(&mut h, 80, |_| {});
        assert_eq!(rect(&h.state, ids[2]), full.to_f64());

        // Up at once: home. Caught on its way it comes back.
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 140)], true, |_| {});
        hand.rest(&mut h, 4, |_| {});
        let flying = rect(&h.state, ids[2]);
        hand.swipe(&mut h, (640.0, 795.0), &[(641.0, 783.0, 16)], false, |_| {});
        let caught = rect(&h.state, ids[2]);
        assert!((caught.loc.y - flying.loc.y).abs() < 60.0 && (caught.size.w - flying.size.w).abs() < 80.0, "{flying:?} -> {caught:?}");
        hand.send(&mut h, 641.0, 796.0, 1);
        hand.t += Duration::from_millis(60);
        hand.send(&mut h, 641.0, 796.0, 2);
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(rect(&h.state, ids[2]), full.to_f64(), "caught, mouse {mouse}");

        // And now home for good.
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 140)], true, |_| {});
        hand.rest(&mut h, 80, |_| {});
        assert!(h.state.wm.windows.iter().all(|w| w.minimized), "home, mouse {mouse}");
        assert!(calm(&h));

        // On the desktop, up: all programs. Down again by "back".
        hand.swipe(&mut h, (640.0, 400.0), &[(640.0, 150.0, 140)], true, |_| {});
        assert!(h.state.builtin_shell.is_overview_open(), "all programs, mouse {mouse}");
        hand.rest(&mut h, 80, |_| {});
        hand.swipe(&mut h, (1277.0, 400.0), &[(1150.0, 402.0, 160)], true, |_| {});
        hand.rest(&mut h, 80, |_| {});
        assert!(!h.state.builtin_shell.is_overview_visible());

        // From the top on the right: quick settings; on the left: notifications.
        hand.swipe(&mut h, (1000.0, 4.0), &[(1000.0, 200.0, 160)], true, |_| {});
        assert!(h.state.builtin_shell.is_control_center_open());
        hand.rest(&mut h, 40, |_| {});
        hand.swipe(&mut h, (3.0, 400.0), &[(120.0, 402.0, 160)], true, |_| {});
        hand.rest(&mut h, 40, |_| {});
        assert!(!h.state.builtin_shell.is_control_center_open());
        hand.swipe(&mut h, (200.0, 4.0), &[(200.0, 200.0, 160)], true, |_| {});
        assert!(h.state.builtin_shell.is_calendar_open());
        hand.rest(&mut h, 60, |_| {});

        // From below: it goes away with the finger, the desktop stays as it is.
        let place = |s: &FavorState<HeadlessBackend>, o: &Output| {
            s.builtin_shell.popover_glass_rects(o, Some(OUTPUT_NAME)).first().map(|(_, r, _)| (r.loc.y, r.loc.y + r.size.h))
        };
        let out = h.output.clone();
        let rest = place(&h.state, &out).expect("notifications are open");
        let mut last = rest.0;
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 650.0, 200)], true, |s| {
            let y = place(s, &out).unwrap().0;
            assert!(y <= last && last - y < 40.0, "{last} -> {y}");
            last = y;
        });
        assert!((last - (rest.0 - 145.0)).abs() < 8.0, "under the finger: {last}, from {}", rest.0);
        hand.rest(&mut h, 60, |_| {});
        assert!(!h.state.builtin_shell.is_calendar_visible() && calm(&h));

        // Drawn out slowly, the lower edge is under the finger; back up at once: it closes.
        hand.swipe(&mut h, (1000.0, 2.0), &[(1000.0, 240.0, 400)], false, |_| {});
        look(&mut h, "shade");
        let edge = place(&h.state, &out).unwrap().1;
        assert!((edge - 238.0).abs() < 4.0, "lower edge {edge}, mouse {mouse}");
        hand.send(&mut h, 1000.0, 240.0, 1);
        for y in [200.0, 150.0, 100.0] {
            hand.t += Duration::from_millis(12);
            hand.send(&mut h, 1000.0, y, 1);
        }
        hand.send(&mut h, 1000.0, 100.0, 2);
        hand.rest(&mut h, 60, |_| {});
        assert!(!h.state.builtin_shell.is_control_center_visible() && calm(&h));
    }
}

/// The dock leaves the screen to a program and comes when it is asked for; all programs are pulled
/// up from it, the open ones from the edge below it.
#[test]
fn a_program_has_the_whole_screen_and_the_menu_is_pulled_up() {
    for mouse in [false, true] {
        let (mut h, _clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        let out = h.output.clone();
        let dock = |s: &FavorState<HeadlessBackend>| s.builtin_shell.dock_glass_rect(&out, Some(OUTPUT_NAME)).map(|r| r.loc.y);
        let sheet = |s: &FavorState<HeadlessBackend>| {
            let all = s.builtin_shell.popover_glass_rects(&out, Some(OUTPUT_NAME));
            s.builtin_shell.is_sheet().then(|| all.first().map(|(_, r, _)| r.loc.y)).flatten()
        };
        let full = h.state.work_area_for_output(&h.output);
        assert_eq!(full.loc.y + full.size.h, OUTPUT_H, "windows reach the lower edge");
        assert_eq!(dock(&h.state), None, "no dock over a program");
        look(&mut h, "tablet-program");

        // A short way up brings the dock, the window stays. It goes by itself.
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 720.0, 200), (640.0, 720.0, 100)], true, |_| {});
        hand.rest(&mut h, 40, |_| {});
        assert!(dock(&h.state).is_some_and(|y| y < 740.0), "the dock is there: {:?}", dock(&h.state));
        assert_eq!(h.state.wm.active_window_id, Some(ids[2]));
        assert!(!h.state.builtin_shell.is_overview_visible());
        look(&mut h, "tablet-dock");
        hand.rest(&mut h, 400, |_| {});
        assert_eq!(dock(&h.state), None, "nobody touched it");
        assert!(calm(&h));

        // From the dock all programs come over the window, their edge follows the finger.
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 720.0, 200), (640.0, 720.0, 100)], true, |_| {});
        hand.rest(&mut h, 40, |_| {});
        let mut last = f64::from(OUTPUT_H);
        hand.swipe(&mut h, (640.0, 740.0), &[(640.0, 400.0, 300)], false, |s| {
            if let Some(y) = sheet(s) {
                assert!(y <= last && last - y < 60.0, "{last} -> {y}");
                last = y;
            }
        });
        assert!((380.0..460.0).contains(&last), "the edge is near the finger: {last}");
        look(&mut h, "tablet-menu-half");
        hand.send(&mut h, 640.0, 380.0, 1);
        hand.t += Duration::from_millis(12);
        hand.send(&mut h, 640.0, 340.0, 1);
        hand.send(&mut h, 640.0, 340.0, 2);
        hand.rest(&mut h, 80, |_| {});
        assert!(h.state.builtin_shell.is_sheet() && h.state.builtin_shell.is_overview_open());
        look(&mut h, "tablet-menu");
        // Down with it: it goes after the finger, and the program is in front again.
        let mut last = sheet(&h.state).unwrap();
        hand.swipe(&mut h, (640.0, 90.0), &[(640.0, 420.0, 250)], true, |s| {
            let y = sheet(s).unwrap_or(last);
            assert!(y >= last && y - last < 60.0, "{last} -> {y}");
            last = y;
        });
        assert!(last > 330.0, "{last}");
        hand.rest(&mut h, 80, |_| {});
        assert!(!h.state.builtin_shell.is_overview_visible());
        assert_eq!(h.state.wm.active_window_id, Some(ids[2]));

        // Home; there the dock stays. From the edge, after a pause, the open programs, not the menu.
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 480.0, 140)], true, |_| {});
        hand.rest(&mut h, 500, |_| {});
        assert!(h.state.wm.windows.iter().all(|w| w.minimized) && dock(&h.state).is_some());
        look(&mut h, "tablet-home");
        // Without a pause it is home already.
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 200)], true, |s| assert!(!s.builtin_shell.is_sheet()));
        hand.rest(&mut h, 80, |_| {});
        assert!(!h.state.builtin_shell.is_overview_open());
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 200), (640.0, 500.0, 400)], true, |s| assert!(!s.builtin_shell.is_sheet()));
        hand.rest(&mut h, 80, |_| {});
        assert!(h.state.builtin_shell.is_overview_open() && !h.state.builtin_shell.is_sheet());
        look(&mut h, "tablet-recents");
        // The latest one is in the middle; a flick brings the one before it.
        let middle = |s: &FavorState<HeadlessBackend>, id: u64| {
            let r = s.builtin_shell.overview_window_rect(id).unwrap();
            f64::from(r.x + r.w / 2.0)
        };
        assert!((middle(&h.state, ids[2]) - 640.0).abs() < 1.0);
        assert!(middle(&h.state, ids[1]) < 100.0);
        hand.swipe(&mut h, (500.0, 400.0), &[(700.0, 402.0, 100)], true, |_| {});
        hand.rest(&mut h, 90, |_| {});
        assert!((middle(&h.state, ids[1]) - 640.0).abs() < 1.0, "{}", middle(&h.state, ids[1]));
        look(&mut h, "tablet-recents-2");
        // A tap opens it.
        hand.send(&mut h, 640.0, 400.0, 0);
        hand.t += Duration::from_millis(60);
        hand.send(&mut h, 640.0, 400.0, 2);
        hand.rest(&mut h, 4, |_| {});
        let growing = h.state.wm.window_by_id(ids[1]).unwrap();
        assert!(!growing.minimized && growing.anim.is_none(), "it grows out of its card");
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(h.state.wm.active_window_id, Some(ids[1]));
        assert!(!h.state.builtin_shell.is_overview_visible() && dock(&h.state).is_none());
        assert!(calm(&h));

        // The dock that shall always be there is, and windows keep off it.
        h.state.wm.settings.dock.tablet_always = true;
        h.state.on_shell_settings_changed();
        hand.rest(&mut h, 120, |_| {});
        let full = h.state.work_area_for_output(&h.output);
        assert!(full.loc.y + full.size.h < OUTPUT_H && dock(&h.state).is_some());
        look(&mut h, "tablet-dock-always");
    }
}

/// Nothing is drawn while the dock only waits, and it still goes when its time is over.
#[test]
fn the_dock_over_a_program_waits_without_frames() {
    let (mut h, _clients, _) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 120, |_| {});
    hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 720.0, 200), (640.0, 720.0, 100)], true, |_| {});
    hand.rest(&mut h, 40, |_| {});
    assert!(comes_to_rest(&mut h), "it waits asleep");
    assert!(h.state.nav_wants_dock());
    let start = std::time::Instant::now();
    while h.state.nav_wants_dock() && start.elapsed() < Duration::from_secs(9) {
        h.event_loop.dispatch(Some(Duration::from_millis(50)), &mut h.state).expect("dispatch");
    }
    let waited = start.elapsed().as_secs_f32();
    assert!((3.0..8.0).contains(&waited), "{waited}");
}

/// The sheet of all programs: opened by its button, a program is carried from it to the dock, a
/// tap beside it closes it.
#[test]
fn a_program_is_carried_from_the_sheet_to_the_dock() {
    for mouse in [false, true] {
        let (mut h, _clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 480.0, 140)], true, |_| {});
        hand.rest(&mut h, 120, |_| {});
        let tap = |h: &mut TestHarness, hand: &mut Hand, x: f64, y: f64| {
            if hand.mouse {
                hand.send(h, x, y, 1);
            }
            hand.swipe(h, (x, y), &[(x, y, 60)], true, |_| {});
        };
        let out = h.output.clone();
        let dock = |s: &FavorState<HeadlessBackend>| s.builtin_shell.dock_glass_rect(&out, Some(OUTPUT_NAME)).map(|r| r.loc.y);
        let button = |h: &mut TestHarness| {
            h.state.sync_shell_wm_state();
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            let r = dock(&h.state).expect("the dock is there");
            let all = h.state.builtin_shell.dock_glass_rect(&h.output, Some(OUTPUT_NAME)).unwrap();
            (all.loc.x + 38.0, r + 38.0)
        };

        // Its button, from the open programs: they make room first.
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 200), (640.0, 500.0, 400)], true, |_| {});
        hand.rest(&mut h, 80, |_| {});
        assert!(h.state.builtin_shell.is_overview_open() && !h.state.builtin_shell.is_sheet());
        let (x, y) = button(&mut h);
        tap(&mut h, &mut hand, x, y);
        hand.rest(&mut h, 140, |_| {});
        assert!(h.state.builtin_shell.is_overview_open() && h.state.builtin_shell.is_sheet(), "mouse {mouse}");
        assert_eq!(dock(&h.state), None, "the sheet lies there");
        assert!(comes_to_rest(&mut h));

        // A tap beside it.
        tap(&mut h, &mut hand, 20.0 + 14.0, 400.0);
        hand.rest(&mut h, 80, |_| {});
        assert!(!h.state.builtin_shell.is_overview_visible());

        // Programs of its own, whatever this computer has.
        let data = h.state.wm.config_root().join("programs");
        std::fs::create_dir_all(data.join("applications")).unwrap();
        for i in 0..90 {
            let entry = format!("[Desktop Entry]\nType=Application\nName=Program {i:02}\nExec=p{i}\n");
            std::fs::write(data.join(format!("applications/p{i:02}.desktop")), entry).unwrap();
        }
        h.state.builtin_shell.overview_mut().unwrap().set_data_dirs(vec![data]);

        // Under a finger it scrolls and goes on by itself; it is pulled down only from its top.
        let (x, y) = button(&mut h);
        tap(&mut h, &mut hand, x, y);
        hand.rest(&mut h, 100, |_| {});
        let scroll = |s: &FavorState<HeadlessBackend>| s.builtin_shell.overview().unwrap().grid_scroll();
        hand.swipe(&mut h, (600.0, 600.0), &[(602.0, 480.0, 120)], true, |_| {});
        let thrown = scroll(&h.state);
        assert!(thrown > 80.0, "{thrown}");
        hand.rest(&mut h, 200, |_| {});
        let far = scroll(&h.state);
        assert!(far > thrown + 60.0 && comes_to_rest(&mut h), "{thrown} -> {far}");
        hand.swipe(&mut h, (600.0, 300.0), &[(600.0, 380.0, 250), (600.0, 380.0, 100)], true, |_| {});
        hand.rest(&mut h, 60, |_| {});
        assert!(scroll(&h.state) < far && h.state.builtin_shell.is_overview_open());
        hand.swipe(&mut h, (600.0, 200.0), &[(600.0, 700.0, 120)], true, |_| {});
        hand.rest(&mut h, 200, |_| {});
        assert!(h.state.builtin_shell.is_overview_open() && scroll(&h.state) == 0.0, "{}", scroll(&h.state));
        // The thumb at the edge: down to the last programs at once, and it is not "back".
        let end = h.state.builtin_shell.overview().unwrap().grid_scroll_end();
        let (r, top) = h.state.builtin_shell.overview().map(|o| (o.sheet_rect(), f64::from(o.sheet_head()))).unwrap();
        let edge = f64::from(r.x + r.w) - 8.0;
        hand.swipe(&mut h, (edge, top + 40.0), &[(edge - 6.0, 420.0, 200)], false, |_| {});
        let half = scroll(&h.state);
        assert!(half > end * 0.3 && half < end * 0.8, "{half} of {end}, mouse {mouse}");
        look(&mut h, "fast");
        hand.send(&mut h, edge - 60.0, 799.0, 1);
        hand.rest(&mut h, 1, |_| {});
        assert_eq!(scroll(&h.state), end);
        hand.send(&mut h, edge - 60.0, 799.0, 2);
        hand.rest(&mut h, 60, |_| {});
        assert!(scroll(&h.state) == end && h.state.builtin_shell.is_overview_open());
        h.state.builtin_shell.overview_mut().unwrap().set_grid_scroll(0.0);
        hand.swipe(&mut h, (600.0, 300.0), &[(600.0, 600.0, 150)], true, |_| {});
        hand.rest(&mut h, 80, |_| {});
        assert!(!h.state.builtin_shell.is_overview_visible(), "mouse {mouse}");

        // Held and carried down: the sheet makes room for the dock and the desktop.
        let (x, y) = button(&mut h);
        tap(&mut h, &mut hand, x, y);
        hand.rest(&mut h, 100, |_| {});
        let before = h.state.wm.settings.dock.pinned.len();
        hand.swipe(&mut h, (178.0, 198.0), &[(178.0, 198.0, 320), (400.0, 500.0, 250), (640.0, 748.0, 250), (641.0, 748.0, 300)], false, |_| {});
        assert!(h.state.builtin_shell.is_overview_app_dragging(), "mouse {mouse}");
        // The markup counts real time.
        for _ in 0..2 {
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            std::thread::sleep(Duration::from_millis(400));
        }
        h.state.prepare_shell_render(&h.output, &mut h.renderer);
        assert!(dock(&h.state).is_some_and(|y| y < 740.0), "{:?}", dock(&h.state));
        look(&mut h, "tablet-carry");
        hand.send(&mut h, 641.0, 748.0, 2);
        hand.rest(&mut h, 120, |_| {});
        assert_eq!(h.state.wm.settings.dock.pinned.len(), before + 1, "mouse {mouse}");
        assert!(!h.state.builtin_shell.is_overview_visible(), "the sheet does not come back");
        assert!(ids.iter().all(|id| h.state.wm.window_by_id(*id).unwrap().minimized));
    }
}

/// "Back" shows on the way what it is going to close.
#[test]
fn back_shows_what_it_closes() {
    for mouse in [false, true] {
        let (mut h, mut clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        let width = |s: &FavorState<HeadlessBackend>| s.wm.window_by_id(ids[2]).unwrap().visual_transform().rect.size.w;
        let full = width(&h.state);

        // A program that gets the key: nobody knows what it will do, it stands still.
        hand.swipe(&mut h, (3.0, 400.0), &[(300.0, 402.0, 160)], true, |s| assert_eq!(width(s), full));
        hand.rest(&mut h, 60, |_| {});

        // A dialog grows smaller under the finger; drawn back, it stays.
        h.state.wm.window_by_id_mut(ids[2]).unwrap().is_modal = true;
        let mut last = full;
        hand.swipe(&mut h, (3.0, 400.0), &[(300.0, 402.0, 200)], false, |s| {
            let w = width(s);
            assert!(w <= last && last - w < 40.0, "{last} -> {w}");
            last = w;
        });
        assert!(last < full * 0.93, "{last} of {full}");
        look(&mut h, "back-dialog");
        for x in [250.0, 200.0, 150.0, 100.0, 50.0, 10.0] {
            hand.t += Duration::from_millis(12);
            hand.send(&mut h, x, 402.0, 1);
        }
        hand.send(&mut h, 10.0, 402.0, 2);
        hand.rest(&mut h, 60, |_| {});
        assert_eq!(width(&h.state), full);
        assert!(calm(&h));

        // Done, but the program asks first: the dialog comes back by itself.
        hand.swipe(&mut h, (1277.0, 400.0), &[(1000.0, 402.0, 160)], true, |_| {});
        hand.rest(&mut h, 10, |_| {});
        assert!(width(&h.state) < full * 0.95, "{} of {full}, active {:?} {ids:?}", width(&h.state), h.state.wm.active_window_id);
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(width(&h.state), full);
        assert!(calm(&h));

        // Done and closed: it leaves from where it is.
        hand.swipe(&mut h, (3.0, 400.0), &[(300.0, 402.0, 160)], true, |_| {});
        drop(clients.pop());
        h.dispatch_until_gone(ids[2]);
        let closing = h.state.wm.closing.first().expect("it fades out").start_rect.size.w;
        assert!(closing < full * 0.97, "{closing} of {full}");
        hand.rest(&mut h, 90, |_| {});
        assert!(calm(&h));

        // Quick settings give way a little and then go up.
        hand.swipe(&mut h, (1000.0, 4.0), &[(1000.0, 200.0, 160)], true, |_| {});
        hand.rest(&mut h, 60, |_| {});
        hand.swipe(&mut h, (3.0, 400.0), &[(300.0, 402.0, 160)], true, |_| {});
        hand.rest(&mut h, 60, |_| {});
        assert!(!h.state.builtin_shell.is_control_center_visible() && calm(&h));
    }
}

/// A window grows dark softly behind a dialog that has to be answered first.
#[test]
fn a_window_behind_a_dialog_is_dimmed_softly() {
    let (mut h, mut clients, ids) = tablet_with_three_windows();
    let mut hand = Hand { mouse: true, t: h.state.clock.now().into() };
    hand.rest(&mut h, 120, |_| {});
    let shade = |s: &FavorState<HeadlessBackend>| s.wm.window_by_id(ids[1]).unwrap().shade.value();
    assert_eq!(shade(&h.state), 0.0);
    let dialog = h.state.wm.window_by_id_mut(ids[2]).unwrap();
    (dialog.attached_to, dialog.is_modal) = (Some(ids[1]), true);
    let mut last = 0.0;
    hand.rest(&mut h, 60, |s| {
        assert!(shade(s) >= last && shade(s) - last < 0.09, "{last} -> {}", shade(s));
        last = shade(s);
    });
    assert!((last - 0.26).abs() < 0.001 && calm(&h));
    look(&mut h, "dialog-shade");
    drop(clients.pop());
    h.dispatch_until_gone(ids[2]);
    hand.rest(&mut h, 60, |s| {
        assert!(shade(s) <= last && last - shade(s) < 0.09, "{last} -> {}", shade(s));
        last = shade(s);
    });
    assert!(last == 0.0 && calm(&h));
}

/// A slider of a program at the edge of the screen: the finger there is the program's.
#[test]
fn a_program_keeps_its_part_of_the_edge() {
    use smithay::wayland::{compositor::{RectangleKind, RegionAttributes}, seat::WaylandFocus};
    for mouse in [false, true] {
        let (mut h, _clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        h.state.wm.window_by_id_mut(ids[2]).unwrap().is_modal = true;
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        let surface = h.state.wm.window_by_id(ids[2]).unwrap().window.wl_surface().unwrap().into_owned();
        let top = h.state.wm.window_by_id(ids[2]).unwrap().visual_transform().rect.loc.y as i32;
        let part = Rectangle::new((0, 380 - top).into(), (60, 80).into());
        let width = |s: &FavorState<HeadlessBackend>| s.wm.window_by_id(ids[2]).unwrap().visual_transform().rect.size.w;
        let full = width(&h.state);
        // The way of "back" makes a dialog smaller; here nothing may move.
        let narrowest = |h: &mut TestHarness, hand: &mut Hand, y: f64| {
            let mut least = full;
            hand.swipe(h, (3.0, y), &[(300.0, y + 2.0, 200), (4.0, y, 200)], true, |s| least = least.min(width(s)));
            hand.rest(h, 90, |_| {});
            least
        };
        favor_comp::protocols::gesture_exclusion::exclude(&surface, Some(RegionAttributes { rects: vec![(RectangleKind::Add, part)] }));
        assert_eq!(narrowest(&mut h, &mut hand, 400.0), full, "mouse {mouse}");
        assert!(narrowest(&mut h, &mut hand, 500.0) < full * 0.97, "below it the edge is as ever, mouse {mouse}");
        favor_comp::protocols::gesture_exclusion::exclude(&surface, None);
        assert!(narrowest(&mut h, &mut hand, 400.0) < full * 0.97, "mouse {mouse}");
    }
}

/// More icons than fit: a thumb scrolls them from any part of them and by any arc, and neither
/// carries an icon away nor opens anything.
#[test]
fn a_thumb_scrolls_a_long_dock() {
    let (mut h, mut clients, _) = tablet_with_three_windows();
    for i in 0..24 {
        let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
        c.create_and_map(&format!("program{i}"), "p", 300, 200, &mut h.event_loop, &mut h.state);
        clients.push(c);
    }
    // Over a maximized window the dock is away.
    for id in h.state.wm.windows.iter().map(|w| w.id).collect::<Vec<_>>() {
        h.state.wm_minimize_window(id).expect("minimize");
    }
    h.state.wm.settings.dock.icon_size = 64;
    h.state.on_shell_settings_changed();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 120, |_| {});
    h.state.sync_shell_wm_state();
    hand.rest(&mut h, 60, |_| {});
    let glass = {
        let d = h.state.builtin_shell.dock().unwrap();
        assert!(d.overfull(), "{} icons fit", d.items().len());
        d.glass_rect()
    };
    let (top, low) = (f64::from(glass.y) + 12.0, f64::from(glass.y + glass.h) - 2.0);
    assert!(low > f64::from(OUTPUT_H) - 32.0, "the strip of the windows begins above {low}");
    let order = |h: &TestHarness| h.state.builtin_shell.dock().unwrap().items().iter().map(|i| i.id.clone()).collect::<Vec<_>>();
    let place = |h: &TestHarness| h.state.builtin_shell.dock().unwrap().scrolled_by();
    // From the end: where a dock that has just become too long stands depends on what came last.
    h.state.builtin_shell.dock_mut().unwrap().on_wheel(100.0, 0.0);
    hand.rest(&mut h, 120, |_| {});
    assert!(place(&h) > 100.0, "{}", place(&h));
    let (before, active) = (order(&h), h.state.wm.active_window_id);
    let windows = h.state.wm.windows.len();
    // Along; a thumb that starts upwards, downwards, slowly, after a rest.
    let ways: [&[(f64, f64, u32)]; 5] = [
        &[(-240.0, 0.0, 180)],
        &[(-12.0, -9.0, 24), (-240.0, -50.0, 180)],
        &[(-9.0, 11.0, 24), (-240.0, 14.0, 180)],
        &[(-14.0, -3.0, 200), (-240.0, -20.0, 500)],
        &[(0.0, 0.0, 380), (-8.0, 9.0, 40), (-240.0, 10.0, 220)],
    ];
    for y in [top, (top + low) / 2.0, low] {
        for way in ways {
            for side in [-1.0, 1.0] {
                let was = place(&h);
                let from = (640.0, y);
                let points: Vec<_> = way.iter().map(|(dx, dy, ms)| (from.0 + dx * side, (from.1 + dy).min(f64::from(OUTPUT_H) - 1.0), *ms)).collect();
                hand.swipe(&mut h, from, &points, true, |_| {});
                hand.rest(&mut h, 120, |_| {});
                let what = format!("from {y} by {way:?} to {side}");
                assert!((place(&h) - was) * side as f32 > 60.0, "{what}: {was} -> {}", place(&h));
                assert_eq!(order(&h), before, "{what}");
                assert_eq!((h.state.wm.active_window_id, h.state.wm.windows.len()), (active, windows), "{what}");
                assert!(!h.state.builtin_shell.is_overview_visible() && !h.state.builtin_shell.is_context_menu_open(), "{what}");
            }
        }
    }
    // Below the dock the strip is as ever, and straight up from an icon come all programs.
    hand.swipe(&mut h, (640.0, (top + low) / 2.0), &[(646.0, 300.0, 200)], true, |_| {});
    hand.rest(&mut h, 60, |_| {});
    assert!(h.state.builtin_shell.is_overview_visible());
}

/// A finger on the shell does what the left button does; resting it is the right button.
#[test]
fn a_finger_that_rests_opens_the_menu() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
    c.create_and_map("one", "one", 500, 300, &mut h.event_loop, &mut h.state);
    let id = h.state.wm.active_window_id.unwrap();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 60, |_| {});
    h.state.sync_shell_wm_state();
    let screen = Rectangle::from_size((OUTPUT_W, OUTPUT_H).into());
    let icon = h.state.dock_icon_rect_for_window(id, "one", screen).0;
    let icon = (icon.loc.x + icon.size.w / 2.0, icon.loc.y + icon.size.h / 2.0);

    // Held: the circle grows, then the menu of the icon opens and stays.
    hand.swipe(&mut h, icon, &[(icon.0, icon.1, 330)], false, |_| {});
    assert!(h.state.wm.finger_ring.as_ref().is_some_and(|r| r.grown.value() > 0.4));
    assert!(!h.state.builtin_shell.is_context_menu_open());
    look(&mut h, "hold");
    hand.swipe_on(&mut h, icon, &[(icon.0, icon.1, 300)]);
    assert!(h.state.builtin_shell.is_context_menu_open());
    look(&mut h, "hold-menu");
    hand.send(&mut h, icon.0, icon.1, 2);
    hand.rest(&mut h, 30, |_| {});
    assert!(h.state.builtin_shell.is_context_menu_open() && h.state.wm.finger_ring.is_none());
    assert!(!h.state.wm.window_by_id(id).unwrap().minimized, "the icon was not clicked");

    // A tap beside it closes it and does nothing else.
    hand.swipe(&mut h, (30.0, 300.0), &[(30.0, 300.0, 40)], true, |_| {});
    hand.rest(&mut h, 30, |_| {});
    assert!(!h.state.builtin_shell.is_context_menu_open());

    // The panels close the same way.
    h.state.open_control_center();
    hand.rest(&mut h, 40, |_| {});
    hand.swipe(&mut h, (30.0, 300.0), &[(30.0, 300.0, 40)], true, |_| {});
    hand.rest(&mut h, 60, |_| {});
    assert!(!h.state.builtin_shell.is_control_center_visible());

    // A finger that moves away in time opens nothing; a tap is a click.
    hand.swipe(&mut h, (60.0, 300.0), &[(60.0, 300.0, 250), (120.0, 360.0, 200), (120.0, 360.0, 500)], true, |_| {});
    assert!(!h.state.builtin_shell.is_context_menu_open());
    hand.swipe(&mut h, icon, &[(icon.0, icon.1, 40)], true, |_| {});
    hand.rest(&mut h, 60, |_| {});
    // The desktop had been tapped: the first tap on the icon brings the window up, the next away.
    assert_eq!(h.state.wm.active_window_id, Some(id));
    hand.swipe(&mut h, icon, &[(icon.0, icon.1, 40)], true, |_| {});
    hand.rest(&mut h, 60, |_| {});
    assert!(h.state.wm.window_by_id(id).unwrap().minimized, "a tap on the icon of the window in front");

    // The desktop has a menu too, and the arrow of the mouse is away until the mouse moves.
    hand.swipe(&mut h, (60.0, 300.0), &[(60.0, 300.0, 560)], true, |_| {});
    assert!(h.state.builtin_shell.is_context_menu_open());
    assert!(h.state.finger.active);
    Hand { mouse: true, t: hand.t }.send(&mut h, 70.0, 300.0, 1);
    assert!(!h.state.finger.active);
}

/// Tablet mode: an icon of the desktop is carried by a finger that rested on it first; a passing
/// one takes nothing along. A folder of programs opens in its place, "back" closes it.
#[test]
fn a_finger_carries_an_icon_after_resting_on_it() {
    for mouse in [false, true] {
        let mut h = TestHarness::new(true, DockPosition::Bottom, true);
        // A desktop of its own: the other tests see the common one.
        h.state.wm.settings.session.user_name = format!("carries-{mouse}");
        h.state.wm.settings.desktop.tablet_mode = true;
        h.state.on_shell_settings_changed();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 30, |_| {});
        let desk = h.state.builtin_shell.desktop_mut().unwrap();
        let dir = desk.desktop_path().to_path_buf();
        assert!(!dir.starts_with("/home/Sotiomake") && dir.to_string_lossy().contains("carries"), "{dir:?}");
        std::fs::create_dir_all(dir.join("Games")).unwrap();
        std::fs::write(dir.join("Games/one.desktop"), "[Desktop Entry]\nType=Application\nName=One\nExec=one\n").unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        desk.refresh_icons();
        let place = |h: &TestHarness, n: &str| {
            let p = h.state.builtin_shell.desktop().unwrap().placed().iter().find(|p| p.name == n).cloned().unwrap();
            (p.cell, (f64::from(p.x) + 45.0, f64::from(p.y) + 35.0))
        };
        hand.rest(&mut h, 30, |_| {});
        let (cell, at) = place(&h, "a.txt");
        let there = (at.0 + 400.0, at.1 + 6.0);

        // It passes.
        hand.swipe(&mut h, at, &[(there.0, there.1, 200)], true, |_| {});
        hand.rest(&mut h, 30, |_| {});
        assert_eq!(place(&h, "a.txt").0, cell, "mouse {mouse}");
        // Askew and short, and with a menu open: nothing stays pressed.
        hand.swipe(&mut h, at, &[(at.0 + 11.0, at.1 + 11.0, 60)], true, |_| {});
        hand.swipe(&mut h, (60.0, 500.0), &[(60.0, 500.0, 560)], true, |_| {});
        assert!(h.state.builtin_shell.is_context_menu_open(), "mouse {mouse}");
        hand.swipe(&mut h, (900.0, 500.0), &[(1000.0, 506.0, 150)], true, |_| {});
        hand.rest(&mut h, 30, |_| {});
        assert!(!h.state.builtin_shell.is_context_menu_open(), "mouse {mouse}");
        assert!(!h.state.pointer.is_grabbed() && !h.state.builtin_shell.is_desktop_dragging(), "mouse {mouse}");
        h.state.builtin_shell.desktop_mut().unwrap().set_shrinks(true);
        // It rests, then carries.
        hand.swipe(&mut h, at, &[(at.0, at.1, 560), (there.0, there.1, 300)], false, |_| {});
        assert!(h.state.builtin_shell.desktop().unwrap().is_dragging_icons(), "mouse {mouse}");
        // The page is smaller meanwhile, and as always when the icon lies down.
        let mid = f64::from(OUTPUT_W) / 2.0;
        std::thread::sleep(Duration::from_millis(160));
        hand.rest(&mut h, 3, |_| {});
        let under = |h: &TestHarness, x: f64| f64::from(h.state.builtin_shell.desktop().unwrap().under(x as f32, 300.0).0);
        assert!(under(&h, 48.0) < 1.0 && (under(&h, mid) - mid).abs() < 1.0, "mouse {mouse}");
        hand.send(&mut h, there.0, there.1, 2);
        hand.rest(&mut h, 2, |_| {});
        std::thread::sleep(Duration::from_millis(160));
        hand.rest(&mut h, 3, |_| {});
        assert_eq!(under(&h, 48.0), 48.0, "mouse {mouse}");
        hand.rest(&mut h, 60, |_| {});
        assert_ne!(place(&h, "a.txt").0, cell, "mouse {mouse}");
        assert!(!h.state.builtin_shell.is_context_menu_open());

        // Over the desktop it is removed; one tap brings it back.
        let from = place(&h, "a.txt").1;
        let was = place(&h, "a.txt").0;
        hand.swipe(&mut h, from, &[(from.0, from.1, 560), (from.0 + 60.0, from.1 + 40.0, 100)], false, |_| {});
        let r = h.state.builtin_shell.desktop().unwrap().target_rect(favor_shell::desktop::DropPlace::Remove).unwrap();
        let to = (f64::from(r.center().0), f64::from(r.center().1));
        hand.send(&mut h, to.0, to.1, 1);
        hand.send(&mut h, to.0, to.1, 2);
        h.state.builtin_shell.desktop_mut().unwrap().flush_background_ops();
        hand.rest(&mut h, 30, |_| {});
        assert!(!h.state.builtin_shell.desktop().unwrap().placed().iter().any(|p| p.name == "a.txt"), "mouse {mouse}");
        let undo = h.state.builtin_shell.desktop().unwrap().snack_rects().unwrap().1.center();
        let undo = (f64::from(undo.0), f64::from(undo.1));
        hand.swipe(&mut h, undo, &[(undo.0, undo.1, 40)], true, |_| {});
        h.state.builtin_shell.desktop_mut().unwrap().flush_background_ops();
        hand.rest(&mut h, 30, |_| {});
        assert_eq!(place(&h, "a.txt").0, was, "mouse {mouse}");

        // At the side a new page comes; a finger pulls the pages, home leads to the first one.
        let from = place(&h, "a.txt").1;
        hand.swipe(&mut h, from, &[(from.0, from.1, 560), (f64::from(OUTPUT_W) - 6.0, from.1, 300)], false, |_| {});
        hand.rest(&mut h, 40, |_| {});
        std::thread::sleep(Duration::from_millis(520));
        hand.rest(&mut h, 4, |_| {});
        std::thread::sleep(Duration::from_millis(800));
        hand.rest(&mut h, 4, |_| {});
        hand.send(&mut h, 640.0, 300.0, 1);
        hand.send(&mut h, 640.0, 300.0, 2);
        hand.rest(&mut h, 60, |_| {});
        assert_eq!(place(&h, "a.txt").0.col / 100, 1, "mouse {mouse}");
        let seen = |h: &TestHarness| (0.0..f64::from(OUTPUT_W)).contains(&place(h, "a.txt").1 .0);
        assert!(seen(&h), "mouse {mouse}");
        hand.swipe(&mut h, (400.0, 420.0), &[(700.0, 424.0, 120)], true, |_| {});
        assert!(!seen(&h), "mouse {mouse}");
        hand.swipe(&mut h, (700.0, 420.0), &[(400.0, 424.0, 120)], true, |_| {});
        assert!(seen(&h), "mouse {mouse}");
        assert!(!h.state.pointer.is_grabbed() && !h.state.builtin_shell.is_desktop_dragging());
        let low = f64::from(OUTPUT_H) - 3.0;
        hand.swipe(&mut h, (640.0, low), &[(640.0, low - 260.0, 120)], true, |_| {});
        hand.rest(&mut h, 60, |_| {});
        assert!(!seen(&h), "mouse {mouse}");
        assert!(!h.state.builtin_shell.is_overview_visible(), "mouse {mouse}");
        std::thread::sleep(Duration::from_millis(800));
        hand.rest(&mut h, 10, |_| {});

        let folder = place(&h, "Games").1;
        hand.swipe(&mut h, folder, &[(folder.0, folder.1, 40)], true, |_| {});
        hand.rest(&mut h, 30, |_| {});
        assert!(h.state.builtin_shell.desktop().unwrap().is_folder_open(), "mouse {mouse}");
        // Held, a program in it has its menu; a tap beside closes the menu and leaves the folder.
        std::thread::sleep(Duration::from_millis(320));
        hand.swipe(&mut h, folder, &[(folder.0, folder.1, 560)], true, |_| {});
        assert!(h.state.builtin_shell.is_context_menu_open(), "mouse {mouse}");
        hand.swipe(&mut h, (1000.0, 600.0), &[(1000.0, 600.0, 40)], true, |_| {});
        hand.rest(&mut h, 30, |_| {});
        assert!(!h.state.builtin_shell.is_context_menu_open(), "mouse {mouse}");
        assert!(h.state.builtin_shell.desktop().unwrap().is_folder_open(), "mouse {mouse}");
        h.state.nav_back_for_tests();
        assert!(!h.state.builtin_shell.desktop().unwrap().is_folder_open());
        // A full one has pages: a swipe over a program turns them, the desktop stays.
        hand.rest(&mut h, 30, |_| {});
        std::thread::sleep(Duration::from_millis(220));
        hand.rest(&mut h, 3, |_| {});
        for i in 0..30 {
            std::fs::write(dir.join(format!("Games/g{i:02}.desktop")), format!("[Desktop Entry]\nType=Application\nName=g{i:02}\nExec=g\n")).unwrap();
        }
        h.state.builtin_shell.desktop_mut().unwrap().refresh_icons();
        let folder = place(&h, "Games").1;
        hand.swipe(&mut h, folder, &[(folder.0, folder.1, 40)], true, |_| {});
        std::thread::sleep(Duration::from_millis(320));
        hand.rest(&mut h, 3, |_| {});
        let page = |h: &TestHarness| h.state.builtin_shell.desktop().unwrap().folder_page();
        assert_eq!(page(&h), Some(0), "mouse {mouse}");
        for to in [1, 0] {
            let way = if to == 1 { -160.0 } else { 160.0 };
            let from = (folder.0 + 90.0 - way / 2.0, folder.1 + 8.0);
            hand.swipe(&mut h, from, &[(from.0 + way, from.1 + 4.0, 120)], true, |_| {});
            hand.rest(&mut h, 60, |_| {});
            assert_eq!(page(&h), Some(to), "mouse {mouse}");
        }
        assert_eq!(h.state.builtin_shell.desktop().unwrap().page(), 0);
        h.state.builtin_shell.desktop_mut().unwrap().close_folder();
    }
}

/// An answer is typed right into the banner: the keys go there and come back to the window.
#[test]
fn an_answer_in_the_banner_takes_the_keys_and_gives_them_back() {
    use favor_comp::{builtin_shell::ShellLayerId, focus::KeyboardFocusTarget, sys_monitor::NotifyClientEvent};
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
    c.create_and_map("one", "one", 500, 300, &mut h.event_loop, &mut h.state);
    let id = h.state.wm.active_window_id.unwrap();
    let mut hand = Hand { mouse: true, t: h.state.clock.now().into() };
    let note = favor_shell::notify::NotifyNote {
        id: 7,
        app: "Chat".into(),
        summary: "Anna".into(),
        body: "Lunch at one?".into(),
        actions: vec![("inline-reply".into(), "Reply".into()), ("read".into(), "Mark as read".into())],
        time: 1_765_090_800,
        ..Default::default()
    };
    h.state.handle_notify_client_event(NotifyClientEvent::Show(note));
    // The banner comes in by the clock of the machine.
    let draw = |h: &mut TestHarness| {
        for _ in 0..30 {
            h.state.shell_tick_animations_at(h.state.clock.now().into());
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            std::thread::sleep(Duration::from_millis(16));
        }
    };
    draw(&mut h);
    let keys = |h: &TestHarness| h.state.seat.get_keyboard().unwrap().current_focus();
    let banner = Some(KeyboardFocusTarget::ShellLayer(ShellLayerId::Banner));
    let r = h.state.builtin_shell.banner().unwrap().hit_rect();
    let button = (f64::from(r.x) + 60.0, f64::from(r.y + r.h) - 30.0);
    hand.send(&mut h, button.0, button.1, 1);
    hand.swipe(&mut h, button, &[(button.0, button.1, 40)], true, |_| {});
    h.event_loop.dispatch(Some(Duration::from_millis(5)), &mut h.state).unwrap();
    assert_eq!(keys(&h), banner);
    draw(&mut h);
    look(&mut h, "reply");
    // It waits while the answer is written, wherever the pointer is.
    hand.send(&mut h, 60.0, 600.0, 1);
    assert!(h.state.builtin_shell.banner_queue().next_expiry(Duration::from_secs(1_000_000)).is_none());
    // A click on the window: the empty field closes, the banner goes in its time.
    let at = h.state.wm.window_by_id(id).unwrap().frame_rect();
    let at = (f64::from(at.loc.x + 40), f64::from(at.loc.y + at.size.h - 40));
    hand.send(&mut h, at.0, at.1, 1);
    hand.swipe(&mut h, at, &[(at.0, at.1, 40)], true, |_| {});
    for _ in 0..3 {
        h.event_loop.dispatch(Some(Duration::from_millis(5)), &mut h.state).unwrap();
        draw(&mut h);
    }
    assert!(matches!(keys(&h), Some(KeyboardFocusTarget::Window(_))));
    assert!(h.state.builtin_shell.banner_queue().next_expiry(Duration::ZERO).is_some());
    // The program takes its note back in the middle of an answer: the keys return.
    hand.send(&mut h, button.0, button.1, 1);
    hand.swipe(&mut h, button, &[(button.0, button.1, 40)], true, |_| {});
    h.event_loop.dispatch(Some(Duration::from_millis(5)), &mut h.state).unwrap();
    assert_eq!(keys(&h), banner);
    h.state.handle_notify_client_event(NotifyClientEvent::Close(7));
    assert!(matches!(keys(&h), Some(KeyboardFocusTarget::Window(_))));
    assert_eq!(h.state.wm.active_window_id, Some(id));
}

/// The buttons of a note are in the list as well, and an answer is typed there.
#[test]
fn an_answer_is_typed_in_the_list() {
    use favor_comp::{builtin_shell::ShellLayerId, focus::KeyboardFocusTarget, sys_monitor::NotifyClientEvent};
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
    c.create_and_map("one", "one", 500, 300, &mut h.event_loop, &mut h.state);
    let mut hand = Hand { mouse: true, t: h.state.clock.now().into() };
    let note = |id: u32, app: &str, title: &str, actions: &[(&str, &str)]| favor_shell::notify::NotifyNote {
        id,
        app: app.into(),
        summary: title.into(),
        body: "Lunch at one?".into(),
        actions: actions.iter().map(|(k, l)| (k.to_string(), l.to_string())).collect(),
        time: 1_765_090_800,
        ..Default::default()
    };
    let talk = [("default", "Open"), ("inline-reply", "Reply"), ("read", "Mark as read")];
    for n in [note(1, "Shop", "Sale", &[]), note(2, "Mail", "Boris", &talk), note(3, "Mail", "Vera", &talk), note(4, "Chat", "Anna", &talk)] {
        h.state.handle_notify_client_event(NotifyClientEvent::Show(n));
    }
    let draw = |h: &mut TestHarness, frames: u32| {
        for _ in 0..frames {
            h.event_loop.dispatch(Some(Duration::from_millis(1)), &mut h.state).unwrap();
            h.state.shell_tick_animations_at(h.state.clock.now().into());
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            std::thread::sleep(Duration::from_millis(15));
        }
    };
    h.state.open_calendar_popover();
    draw(&mut h, 30);
    look(&mut h, "list");
    let keys = |h: &TestHarness| h.state.seat.get_keyboard().unwrap().current_focus();
    let list = Some(KeyboardFocusTarget::ShellLayer(ShellLayerId::CalendarPopover));
    let r = h.state.builtin_shell.calendar().unwrap().panel_rect();
    // The newest note is the first card: its buttons are at the bottom of it.
    let button = (f64::from(r.x) + 130.0, f64::from(r.y) + 145.0);
    let press = |h: &mut TestHarness, hand: &mut Hand, at: (f64, f64)| {
        hand.send(h, at.0, at.1, 1);
        hand.swipe(h, at, &[(at.0, at.1, 40)], true, |_| {});
        draw(h, 25);
    };
    press(&mut h, &mut hand, button);
    assert_eq!(keys(&h), list);
    look(&mut h, "list-reply");
    // Escape closes the field first, the panel after.
    let escape = |h: &mut TestHarness| {
        for pressed in [true, false] {
            h.state.shell_key(ShellLayerId::CalendarPopover, 0xff1b, None, pressed, false, false, false);
        }
        draw(h, 25);
    };
    escape(&mut h);
    assert!(h.state.builtin_shell.is_calendar_open());
    assert!(matches!(keys(&h), Some(KeyboardFocusTarget::Window(_))));
    // The program takes the note back in the middle of an answer.
    press(&mut h, &mut hand, button);
    assert_eq!(keys(&h), list);
    h.state.handle_notify_client_event(NotifyClientEvent::Close(4));
    draw(&mut h, 40);
    assert!(matches!(keys(&h), Some(KeyboardFocusTarget::Window(_))));
    // Now a closed group leads: a click where the buttons were opens it, and they appear.
    look(&mut h, "list-group");
    press(&mut h, &mut hand, (button.0, f64::from(r.y) + 95.0));
    look(&mut h, "list-open");
    press(&mut h, &mut hand, button);
    assert_eq!(keys(&h), list);
    // The panel closes, the keys go back.
    h.state.close_calendar_popover();
    assert!(matches!(keys(&h), Some(KeyboardFocusTarget::Window(_))));
}

/// A held notification opens to what may be done with its program; one put to sleep goes when its
/// card closes and comes back in time as a new one (`NotificationGuts`, `NotificationSnooze`).
#[test]
fn a_held_notification_opens_and_one_put_to_sleep_comes_back() {
    use favor_comp::sys_monitor::NotifyClientEvent;
    use std::time::SystemTime;
    let (mut h, _clients, _ids) = tablet_with_three_windows();
    h.state.wm.settings.notifications.snooze = true;
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    let note = |id: u32, app: &str, text: &str| favor_shell::notify::NotifyNote { id, app: app.into(), summary: text.into(), body: "Lunch?".into(), time: 1_765_090_800, ..Default::default() };
    let come = |h: &mut TestHarness, n| h.state.handle_notify_client_event(NotifyClientEvent::Show(n));
    for (id, app) in [(1, "Shop"), (2, "Mail"), (3, "Chat")] {
        come(&mut h, note(id, app, app));
    }
    let draw = |h: &mut TestHarness, hand: &mut Hand, frames: u32| {
        for _ in 0..frames {
            h.event_loop.dispatch(Some(Duration::from_millis(1)), &mut h.state).unwrap();
            hand.rest(h, 1, |_| {});
            h.state.shell_tick_animations_at(h.state.clock.now().into());
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            std::thread::sleep(Duration::from_millis(15));
        }
    };
    let shown = |h: &TestHarness| h.state.builtin_shell.listed_notes();
    h.state.open_calendar_popover();
    draw(&mut h, &mut hand, 40);
    let r = h.state.builtin_shell.calendar().unwrap().panel_rect();
    let (x, y) = (f64::from(r.x), f64::from(r.y) + 54.0);
    let press = |h: &mut TestHarness, hand: &mut Hand, x: f64, y: f64| {
        hand.swipe(h, (x, y), &[(x, y, 40)], true, |_| {});
        draw(h, hand, 40);
    };
    let hold = |h: &mut TestHarness, hand: &mut Hand, x: f64, y: f64| {
        hand.send(h, x, y, 0);
        draw(h, hand, 50);
        hand.send(h, x, y, 2);
        draw(h, hand, 30);
    };
    // Held: «Silent», «Apply». The note itself was not opened.
    hold(&mut h, &mut hand, x + 120.0, y + 40.0);
    look(&mut h, "note-held");
    assert_eq!(shown(&h), [3, 2, 1]);
    press(&mut h, &mut hand, x + 120.0, y + 170.0);
    look(&mut h, "note-silent");
    let loud = |h: &TestHarness, app: &str| h.state.wm.settings.notifications.rule(app).sound;
    assert!(loud(&h, "Chat"), "not before it is applied");
    let h0 = h.state.builtin_shell.calendar().unwrap().panel_rect().h;
    press(&mut h, &mut hand, x + 316.0, y + 215.0);
    look(&mut h, "note-applied");
    assert!(!loud(&h, "Chat") && loud(&h, "Mail"), "{h0}");
    assert_eq!(shown(&h), [3, 2, 1]);
    // A tap elsewhere closes the card and changes nothing.
    hold(&mut h, &mut hand, x + 120.0, y + 40.0);
    press(&mut h, &mut hand, x + 120.0, y + 100.0);
    h.state.close_calendar_popover();
    draw(&mut h, &mut hand, 40);
    assert!(!loud(&h, "Chat"));
    // It stands last now, among those without a sound; with one again, first.
    let quiet = &mut h.state.wm.settings.notifications;
    (quiet.silent_apps, quiet.muted_apps) = (Vec::new(), Vec::new());

    // To sleep, and the list closes: it goes. A new text of it waits as well.
    h.state.open_calendar_popover();
    draw(&mut h, &mut hand, 40);
    press(&mut h, &mut hand, x + 344.0, y + 95.0);
    look(&mut h, "note-sleeps");
    assert_eq!(shown(&h), [3, 2, 1], "until the card closes it can be undone");
    h.state.close_calendar_popover();
    draw(&mut h, &mut hand, 40);
    assert_eq!(shown(&h), [2, 1]);
    come(&mut h, note(3, "Chat", "Changed"));
    h.state.handle_notify_client_event(NotifyClientEvent::History(vec![note(3, "Chat", "Changed"), note(2, "Mail", "Mail")]));
    assert_eq!(shown(&h), [2]);
    // A desktop that starts anew finds it asleep.
    let mut again = TestHarness::new(true, DockPosition::Bottom, true);
    let all = vec![note(3, "Chat", "Changed"), note(2, "Mail", "Mail")];
    again.state.handle_notify_client_event(NotifyClientEvent::History(all));
    assert_eq!(shown(&again), [2]);
    again.state.wake_snoozed(SystemTime::now() + Duration::from_secs(59 * 60));
    assert_eq!(shown(&again), [2]);
    drop(again);
    h.state.wake_snoozed(SystemTime::now() + Duration::from_secs(59 * 60));
    assert_eq!(shown(&h), [2]);
    h.state.wake_snoozed(SystemTime::now() + Duration::from_secs(61 * 60));
    assert_eq!(shown(&h), [3, 2]);
    // «Undo»: it stays. The banner has left: it would lie over the open list.
    assert!(!h.state.builtin_shell.banner_queue().visible().is_empty());
    h.state.open_calendar_popover();
    assert!(h.state.builtin_shell.banner_queue().visible().is_empty());
    draw(&mut h, &mut hand, 40);
    press(&mut h, &mut hand, x + 344.0, y + 95.0);
    press(&mut h, &mut hand, x + 340.0, y + 30.0);
    h.state.close_calendar_popover();
    draw(&mut h, &mut hand, 40);
    assert_eq!(shown(&h), [3, 2]);
    // The corner where a mouse finds the cross belongs to the note: a tap opens it, a resting
    // finger opens its card.
    h.state.open_calendar_popover();
    draw(&mut h, &mut hand, 40);
    hold(&mut h, &mut hand, x + 352.0, y + 24.0);
    assert_eq!(shown(&h), [3, 2]);
    h.state.close_calendar_popover();
    draw(&mut h, &mut hand, 40);
    // A banner opens the same way, stays while its card is open, and closes with a press beside it.
    let bar = |h: &TestHarness| h.state.builtin_shell.banner().unwrap().hit_rect();
    let up = |h: &TestHarness| h.state.builtin_shell.banner_queue().visible().iter().map(|b| b.note.id).collect::<Vec<_>>();
    come(&mut h, note(5, "News", "Paper"));
    draw(&mut h, &mut hand, 40);
    let b = bar(&h);
    hold(&mut h, &mut hand, f64::from(b.x) + 200.0, f64::from(b.y) + 30.0);
    look(&mut h, "banner-held");
    assert!(h.state.builtin_shell.banner_guts_open());
    let open = bar(&h);
    assert!(open.h > b.h + 100.0, "{} {}", open.h, b.h);
    assert_eq!(up(&h), [5]);
    press(&mut h, &mut hand, f64::from(b.x) + 200.0, f64::from(open.y + open.h) + 60.0);
    draw(&mut h, &mut hand, 20);
    look(&mut h, "banner-closed");
    assert!(!h.state.builtin_shell.banner_guts_open());
    assert!((bar(&h).h - b.h).abs() < 2.0, "{} {}", bar(&h).h, b.h);
    assert_eq!(up(&h), [5]);
    // «Turn off» and «Apply»: it goes, and so does what the program tells later.
    hold(&mut h, &mut hand, f64::from(b.x) + 200.0, f64::from(b.y) + 30.0);
    press(&mut h, &mut hand, f64::from(b.x) + 150.0, f64::from(b.y) + 233.0);
    look(&mut h, "banner-off");
    press(&mut h, &mut hand, f64::from(b.x + b.w) - 40.0, f64::from(b.y) + 36.0);
    press(&mut h, &mut hand, f64::from(b.x + b.w) - 50.0, f64::from(b.y) + 90.0);
    look(&mut h, "banner-gone");
    assert!(h.state.wm.settings.notifications.rule("News").off);
    assert!(up(&h).is_empty() && !h.state.builtin_shell.banner_guts_open());
    assert_eq!(shown(&h), [3, 2]);
    // Nothing more of a program.
    let rule = h.state.wm.settings.notifications.rule("Mail");
    h.state.wm.settings.notifications.set_rule("Mail", favor_config::NotifyRule { off: true, ..rule });
    come(&mut h, note(8, "Mail", "Letter"));
    assert_eq!(shown(&h), [3, 2]);
}

/// Programs may be quiet, important or kept off the lock screen, which shows what came meanwhile.
#[test]
fn notifications_follow_the_rules_of_their_programs() {
    use favor_comp::sys_monitor::NotifyClientEvent;
    use favor_config::LockNotes;
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    let mut next = 0;
    let mut show = |h: &mut TestHarness, app: &str, text: &str| {
        next += 1;
        let note = favor_shell::notify::NotifyNote {
            id: next,
            app: app.into(),
            summary: text.into(),
            body: "Lunch at one?".into(),
            time: 1_765_090_800,
            ..Default::default()
        };
        h.state.handle_notify_client_event(NotifyClientEvent::Show(note));
        next
    };
    let banners = |h: &TestHarness| h.state.builtin_shell.banner_queue().visible().iter().map(|b| b.note.id).collect::<Vec<_>>();
    let rule = h.state.wm.settings.notifications.rule("Chat");
    h.state.wm.settings.notifications.set_rule("Chat", favor_config::NotifyRule { important: true, ..rule });
    h.state.wm.settings.notifications.set_rule("Shop", favor_config::NotifyRule { banners: false, lock_screen: false, ..rule });
    show(&mut h, "Shop", "Sale");
    assert!(banners(&h).is_empty());
    h.state.handle_notify_client_event(NotifyClientEvent::Dnd(true));
    show(&mut h, "Mail", "Letter");
    assert!(banners(&h).is_empty());
    let important = show(&mut h, "chat", "Anna");
    assert_eq!(banners(&h), [important]);
    // The lock screen: only what came while it is up.
    h.state.lock_builtin_session();
    let rows = |h: &TestHarness| h.state.builtin_shell.lock_screen().unwrap().shown_notes();
    assert!(rows(&h).is_empty());
    let mail = show(&mut h, "Mail", "Letter");
    let anna = show(&mut h, "Chat", "Anna");
    show(&mut h, "Chat", "Boris");
    show(&mut h, "Shop", "Sale");
    let shown = |l: &[(&str, &str)]| l.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
    assert_eq!(rows(&h), shown(&[("Chat", "New notifications: 2"), ("Mail", "New notifications: 1")]));
    let draw = |h: &mut TestHarness| {
        for _ in 0..50 {
            h.state.shell_tick_animations_at(h.state.clock.now().into());
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            std::thread::sleep(Duration::from_millis(16));
        }
    };
    draw(&mut h);
    look(&mut h, "lock-names");
    h.state.wm.settings.notifications.lock_screen = LockNotes::Full;
    h.state.handle_notify_client_event(NotifyClientEvent::Close(anna));
    assert_eq!(rows(&h), shown(&[("Boris", "Lunch at one?"), ("Letter", "Lunch at one?")]));
    for app in ["Calendar", "Files", "Radio", "Weather"] {
        show(&mut h, app, app);
    }
    draw(&mut h);
    look(&mut h, "lock-full");
    h.state.handle_notify_client_event(NotifyClientEvent::Close(mail));
    h.state.wm.settings.notifications.lock_screen = LockNotes::Off;
    h.state.unlock_builtin_session();
    assert!(rows(&h).is_empty());
    h.state.lock_builtin_session();
    show(&mut h, "Mail", "Letter");
    assert!(rows(&h).is_empty());
}

/// A message or a missed call is on the lock screen like the note of any program, and says there
/// only what the person allows: codes of banks come in messages.
#[test]
fn messages_and_missed_calls_keep_the_rules_of_the_lock_screen() {
    use favor_config::LockNotes;
    let (mut h, _clients, _ids) = tablet_with_three_windows();
    h.state.wm.settings.locale.language = "en".into();
    let come = |h: &mut TestHarness| {
        h.state.message_came("+380440000001".into(), Some("Bank".into()), "Code 4821".into(), 1_765_090_800);
        h.state.missed_call("+380440000002".into(), Some("Anna".into()), 1_765_090_801);
    };
    let rows = |h: &TestHarness| h.state.builtin_shell.lock_screen().unwrap().shown_notes();
    let shown = |l: &[(&str, &str)]| l.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
    h.state.wm.settings.always_on.notifications = true;
    // With the desktop open they are banners, one at a time under a finger, and none of them waits
    // on the next lock screen.
    come(&mut h);
    assert_eq!(h.state.builtin_shell.banner_queue().visible().len(), 1);
    for (mode, expected) in [
        (LockNotes::Off, shown(&[])),
        (LockNotes::Names, shown(&[("Phone", "New notifications: 1"), ("Messages", "New notifications: 1")])),
        (LockNotes::Full, shown(&[("Missed call", "Anna"), ("Bank", "Code 4821")])),
    ] {
        h.state.wm.settings.notifications.lock_screen = mode;
        h.state.lock_builtin_session();
        assert!(rows(&h).is_empty(), "{mode:?}");
        come(&mut h);
        assert_eq!(rows(&h), expected, "{mode:?}");
        // The resting screen tells no more than the lock screen.
        let rest = h.state.always_on_view();
        assert_eq!(!rest.title.is_empty() || !rest.body.is_empty(), mode == LockNotes::Full, "{mode:?}");
        assert_eq!(rest.programs.is_empty(), mode == LockNotes::Off, "{mode:?}");
        h.state.unlock_builtin_session();
    }
    // One of the two programs is kept off the lock screen.
    let rule = h.state.wm.settings.notifications.rule("Messages");
    h.state.wm.settings.notifications.set_rule("Messages", favor_config::NotifyRule { lock_screen: false, ..rule });
    h.state.lock_builtin_session();
    come(&mut h);
    assert_eq!(rows(&h), shown(&[("Missed call", "Anna")]));
}

/// What is copied waits in the corner: a touch on it stays there, one beside it sends it away and
/// still reaches what is below. With a mouse there is no card.
#[test]
fn a_copy_waits_in_the_corner() {
    let (mut h, _clients, _ids) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    // The cards go by the clock of the machine.
    let draw = |h: &mut TestHarness, frames: u32| {
        for _ in 0..frames {
            h.state.shell_tick_animations_at(h.state.clock.now().into());
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            std::thread::sleep(Duration::from_millis(16));
        }
    };
    let copy = |h: &mut TestHarness, name: &str| {
        h.state.copy_files_to_clipboard(false, vec![format!("file:///home/a/{name}")]);
        h.pump();
        draw(h, 4);
    };
    copy(&mut h, "one.txt");
    assert!(h.state.builtin_shell.is_clip_card_shown() && !h.state.builtin_shell.is_clip_card_small());
    hand.swipe(&mut h, (64.0, 720.0), &[], true, |_| ());
    assert!(h.state.builtin_shell.is_clip_card_shown(), "files are not edited, and the card stays");
    hand.swipe(&mut h, (700.0, 300.0), &[], true, |_| ());
    assert!(!h.state.builtin_shell.is_clip_card_shown());
    // A new copy takes the place of the one that is going.
    copy(&mut h, "two.txt");
    assert!(h.state.builtin_shell.is_clip_card_shown());
    // A screenshot takes the corner.
    h.state.show_shot_card("/nowhere.png".into(), favor_comp::screenshot::Picture { width: 4, height: 4, rgba: vec![255; 64] }, OUTPUT_NAME, None);
    assert!(!h.state.builtin_shell.is_clip_card_shown());

    h.state.wm.settings.desktop.tablet_mode = false;
    draw(&mut h, 40);
    copy(&mut h, "three.txt");
    assert!(!h.state.builtin_shell.is_clip_card_shown());
}

/// "Capture more" scrolls the program, joins what it saw and leaves the program where it was.
#[test]
fn a_program_is_scrolled_for_a_long_picture() {
    use favor_comp::screenshot::Shot;
    let (mut h, _clients, ids) = tablet_with_three_windows();
    let size = h.state.wm.window_by_id(ids[2]).unwrap().frame_rect().size;
    let (w, high) = (size.w as usize, size.h as usize);
    // A head of 50 rows and below it lines of a text; the wheel goes two pixels for one.
    let line = |y: i32, x: usize| -> u8 {
        let n = y.div_euclid(24) as u32;
        let ink = (x as u32 / 11).wrapping_mul(2_654_435_761).wrapping_add(n.wrapping_mul(40_503)).wrapping_mul(n | 1) >> 9;
        if y.rem_euclid(24) > 6 && x > 60 && x < w - 60 && ink % 3 == 0 { 30 } else { 240 }
    };
    let head = |y: usize, x: usize| if (y / 9 + x / 21) % 3 == 0 { 90 } else { 170 };
    // At the start: in the middle, at the upper end, and a text that ends soon on both sides.
    for (up, down, slow) in [(9000.0f32, 9000.0f32, false), (0.0, 9000.0, true), (130.0, 170.0, false)] {
        h.state.builtin_shell.long_shot_made = None;
        let before = h.state.pointer.current_location();
        h.state.begin_long_shot(ids[2], OUTPUT_NAME, "/nowhere/shot.png".into());
        let (mut at, mut wheel, mut shown, mut seen) = (0.0f32, 0.0f32, 0.0f32, 0);
        let t = std::time::Instant::now();
        while h.state.long_shot_wheel().is_some() {
            assert!(t.elapsed().as_secs() < 11, "it does not end");
            h.pump();
            let now = h.state.long_shot_wheel().unwrap_or(wheel);
            at = (at + (now - wheel) * 2.0).round().clamp(-up, down);
            wheel = now;
            if h.state.screenshots.has_pending_for_output(OUTPUT_NAME) {
                // One that glides there.
                shown = if slow && (at - shown).abs() > 3.0 { (shown + (at - shown) * 0.6).round() } else { at };
                let rgba = (0..high).flat_map(|y| (0..w).flat_map(move |x| {
                    let v = if y < 50 { head(y, x) } else { line(y as i32 - 50 + shown as i32, x) };
                    [v, v, v, 255]
                })).collect();
                seen += 1;
                h.state.complete_screenshot_output(OUTPUT_NAME, &[("favor-long-shot".into(), Ok(Shot::new(w as u32, high as u32, rgba)))]);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        eprintln!("DEBUG {seen} looks in {:?}", t.elapsed());
        assert_eq!(at, 0.0, "the program is where it was");
        assert_eq!(h.state.pointer.current_location(), before);
        while h.state.builtin_shell.long_shot_made.is_none() {
            assert!(t.elapsed().as_secs() < 14, "no picture");
            h.pump();
            std::thread::sleep(Duration::from_millis(5));
        }
        let path = h.state.builtin_shell.long_shot_made.clone().unwrap();
        let img = image::open(&path).unwrap().to_rgba8();
        let _ = std::fs::remove_file(&path);
        let page = high as f32 - 50.0;
        let want = (up + down + page).min(page * 3.0);
        assert!((img.height() as f32 - want).abs() < 30.0, "{} of {want}", img.height());
        assert_eq!(img.width() as usize, w);
        // Every row follows the one before it.
        let first = (-9000..9000).find(|n| (0..80).all(|y| (0..w).step_by(7).all(|x| img.get_pixel(x as u32, y as u32).0[0] == line(n + y, x)))).expect("a part of the text");
        assert!((0..img.height() as i32).all(|y| (0..w).step_by(7).all(|x| img.get_pixel(x as u32, y as u32).0[0] == line(first + y, x))));
        for _ in 0..40 {
            h.pump();
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}

/// A pinned program stays in view until the finger goes up from the edge and is held.
#[test]
fn a_pinned_program_stays_until_it_is_let_go() {
    use favor_comp::window_menu::WindowCommand;
    for mouse in [false, true] {
        let (mut h, mut clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        let up = |hand: &mut Hand, h: &mut TestHarness, held: bool| {
            let end = if held { vec![(640.0, 560.0, 250), (640.0, 560.0, 620)] } else { vec![(640.0, 500.0, 140)] };
            hand.swipe(h, (640.0, 795.0), &end, true, |_| {});
            hand.rest(h, 60, |_| {});
        };
        // The card comes and goes by the clock of the machine.
        let wait = |h: &mut TestHarness| {
            for _ in 0..30 {
                h.pump();
                h.state.prepare_shell_render(&h.output, &mut h.renderer);
                std::thread::sleep(Duration::from_millis(12));
            }
        };
        let answer = |hand: &mut Hand, h: &mut TestHarness, x: i32| {
            wait(h);
            hand.rest(h, 40, |_| {});
            let card = h.state.builtin_shell.tour_rect().expect("the card asks");
            let at = (f64::from(card.loc.x + x), f64::from(card.loc.y + 222));
            hand.swipe(h, at, &[(at.0, at.1, 60)], true, |_| {});
            hand.rest(h, 60, |_| {});
            wait(h);
        };

        // It is off until it is turned on.
        h.state.run_window_command(ids[1], &WindowCommand::Pin);
        assert_eq!(h.state.pinned.asks(), None);
        h.state.wm.settings.desktop.app_pinning = true;
        h.state.wm.settings.desktop.pin_locks = false;
        h.state.run_window_command(ids[1], &WindowCommand::Pin);
        assert_eq!((h.state.pinned.asks(), h.state.wm.active_window_id), (Some(ids[1]), Some(ids[1])));
        look(&mut h, "pin-asks");
        answer(&mut hand, &mut h, 310);
        assert!(!h.state.pinned.is_on() && h.state.builtin_shell.tour_rect().is_none(), "no thanks");
        h.state.run_window_command(ids[1], &WindowCommand::Pin);
        answer(&mut hand, &mut h, 440);
        assert_eq!(h.state.pinned.window(), Some(ids[1]));

        // Nothing leads away.
        let work = h.state.work_area_for_output(&h.output);
        up(&mut hand, &mut h, false);
        hand.swipe(&mut h, (500.0, 795.0), &[(800.0, 792.0, 120)], true, |_| {});
        hand.swipe(&mut h, (1000.0, 4.0), &[(1000.0, 300.0, 160)], true, |_| {});
        hand.rest(&mut h, 60, |_| {});
        h.state.open_control_center();
        h.state.open_calendar_popover();
        h.state.toggle_overview(1);
        h.state.wm_toggle_show_desktop();
        let _ = h.state.wm_switch_workspace(2);
        let _ = h.state.wm_minimize_window(ids[1]);
        let _ = h.state.wm_focus_window(ids[0]);
        let mut other = TestClient::connect(&mut h.event_loop, &mut h.state);
        other.create_and_map("other", "other", 700, 420, &mut h.event_loop, &mut h.state);
        other.commit_buffer(work.size.w, work.size.h, &mut h.event_loop, &mut h.state);
        hand.rest(&mut h, 60, |_| {});
        let shell = &h.state.builtin_shell;
        assert!(!shell.is_control_center_open() && !shell.is_calendar_open() && !shell.is_overview_open());
        assert_eq!((h.state.wm.active_window_id, h.state.wm.workspaces.active()), (Some(ids[1]), 1));
        assert!(!h.state.wm.window_by_id(ids[1]).unwrap().minimized);
        assert_eq!(h.state.wm.top_window_on_workspace(1), Some(ids[1]), "the new one waits below");
        look(&mut h, "pin-says");

        // Another window of the same program may come.
        let mut again = TestClient::connect(&mut h.event_loop, &mut h.state);
        again.create_and_map("two", "two again", 700, 420, &mut h.event_loop, &mut h.state);
        again.commit_buffer(work.size.w, work.size.h, &mut h.event_loop, &mut h.state);
        assert_ne!(h.state.wm.active_window_id, Some(ids[1]));
        let _ = h.state.wm_focus_window(ids[1]);

        up(&mut hand, &mut h, true);
        assert!(!h.state.pinned.is_on());
        assert!(!h.state.is_session_locked() && !h.state.builtin_shell.is_overview_open(), "the same swipe does no more");
        assert_eq!(h.state.wm.active_window_id, Some(ids[1]));

        // With the lock, and when the program goes away by itself.
        h.state.wm.settings.desktop.pin_locks = true;
        h.state.run_window_command(ids[0], &WindowCommand::Pin);
        answer(&mut hand, &mut h, 440);
        assert_eq!(h.state.pinned.window(), Some(ids[0]));
        drop(clients.remove(0));
        h.dispatch_until_gone(ids[0]);
        hand.rest(&mut h, 20, |_| {});
        assert!(!h.state.pinned.is_on() && h.state.is_session_locked());
    }
}

/// From the desktop the open programs stay when they have been seen, also when the finger was
/// lifted on its way (ticket 70); a short flick and a finger that comes back leave the desktop.
#[test]
fn the_open_programs_pulled_from_the_desktop_stay() {
    for mouse in [false, true] {
        for (way, stays) in [
            // Slowly up and off without a pause.
            (vec![(640.0, 500.0, 900)], true),
            // Up at once, then on and on until it is lifted.
            (vec![(640.0, 440.0, 200), (640.0, 230.0, 360)], true),
            (vec![(640.0, 560.0, 250), (640.0, 560.0, 420)], true),
            (vec![(640.0, 500.0, 140)], false),
            (vec![(640.0, 720.0, 300)], false),
            (vec![(640.0, 440.0, 200), (640.0, 440.0, 300), (640.0, 780.0, 200)], false),
        ] {
            let (mut h, _clients, _) = tablet_with_three_windows();
            h.state.seat.add_touch();
            let mut hand = Hand { mouse, t: h.state.clock.now().into() };
            hand.rest(&mut h, 60, |_| {});
            hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 140)], true, |_| {});
            hand.rest(&mut h, 90, |_| {});
            assert!(!h.state.builtin_shell.is_overview_open(), "the desktop");
            hand.swipe(&mut h, (640.0, 795.0), &way, true, |_| {});
            hand.rest(&mut h, 60, |_| {});
            assert_eq!(h.state.builtin_shell.is_overview_open(), stays, "mouse {mouse}: {way:?}");
            assert!(!h.state.builtin_shell.is_sheet());
        }
    }
}

/// The gestures are taught once: each is made on the real screen and the next one comes.
#[test]
fn the_gestures_are_taught_once() {
    use favor_comp::tour::TourStep;
    for mouse in [false, true] {
        let (mut h, _clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        assert_eq!(h.state.tour.asks(), None, "they were shown before");
        h.state.wm.settings.desktop.gestures_shown = false;
        h.state.show_tour().unwrap();
        hand.rest(&mut h, 3, |_| {});
        assert_eq!(h.state.tour.asks(), Some(TourStep::Recents));
        look(&mut h, "tour-1");

        // Another gesture than the one asked for works, and the card waits on.
        hand.swipe(&mut h, (1000.0, 4.0), &[(1000.0, 200.0, 160)], true, |_| {});
        assert!(h.state.builtin_shell.is_control_center_open());
        assert_eq!(h.state.tour.asks(), Some(TourStep::Recents));
        hand.rest(&mut h, 40, |_| {});
        hand.swipe(&mut h, (3.0, 400.0), &[(120.0, 402.0, 160)], true, |_| {});
        hand.rest(&mut h, 40, |_| {});

        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 560.0, 250), (640.0, 560.0, 420)], true, |_| {});
        assert_eq!(h.state.tour.asks(), None, "it was right");
        look(&mut h, "tour-right");
        hand.rest(&mut h, 80, |_| {});
        assert_eq!(h.state.tour.asks(), Some(TourStep::Back));
        assert!(h.state.builtin_shell.is_overview_open(), "there is something to go back from");
        hand.swipe(&mut h, (3.0, 400.0), &[(120.0, 402.0, 160)], true, |_| {});
        hand.rest(&mut h, 80, |_| {});
        assert_eq!(h.state.tour.asks(), Some(TourStep::Switch));
        hand.swipe(&mut h, (500.0, 795.0), &[(700.0, 792.0, 120)], true, |_| {});
        assert_eq!(h.state.wm.active_window_id, Some(ids[1]));
        hand.rest(&mut h, 80, |_| {});
        assert_eq!(h.state.tour.asks(), Some(TourStep::Home));
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 140)], true, |_| {});
        hand.rest(&mut h, 80, |_| {});
        assert_eq!(h.state.tour.asks(), Some(TourStep::Menu));
        look(&mut h, "tour-menu");
        hand.swipe(&mut h, (640.0, 740.0), &[(640.0, 400.0, 200)], true, |_| {});
        assert!(h.state.builtin_shell.is_sheet());
        hand.rest(&mut h, 100, |_| {});
        assert!(!h.state.builtin_shell.is_overview_open(), "it makes room for the next one");
        assert_eq!(h.state.tour.asks(), Some(TourStep::Shade));
        hand.swipe(&mut h, (1000.0, 4.0), &[(1000.0, 200.0, 160)], true, |_| {});
        assert!(h.state.builtin_shell.is_control_center_open());
        hand.rest(&mut h, 100, |_| {});
        assert!(!h.state.builtin_shell.is_control_center_open(), "the dock is needed now");
        assert_eq!(h.state.tour.asks(), Some(TourStep::Hold));

        // Resting works for the mouse as well.
        h.state.sync_shell_wm_state();
        let screen = Rectangle::from_size((OUTPUT_W, OUTPUT_H).into());
        let icon = h.state.dock_icon_rect_for_window(ids[1], "two", screen).0;
        let icon = (icon.loc.x + icon.size.w / 2.0, icon.loc.y + icon.size.h / 2.0);
        if mouse {
            hand.send(&mut h, icon.0, icon.1, 1);
        }
        hand.swipe(&mut h, icon, &[(icon.0, icon.1, 620)], false, |_| {});
        assert!(h.state.builtin_shell.is_context_menu_open(), "mouse {mouse}");
        look(&mut h, "tour-hold");
        hand.send(&mut h, icon.0, icon.1, 2);
        assert!(h.state.builtin_shell.is_context_menu_open(), "the release does nothing, mouse {mouse}");
        hand.rest(&mut h, 100, |_| {});
        assert_eq!(h.state.tour.asks(), Some(TourStep::Done));
        assert!(!h.state.wm.settings.desktop.gestures_shown);

        // "Done": it goes and does not come again.
        h.state.shell_tick_animations_at(h.state.clock.now().into());
        h.state.prepare_shell_render(&h.output, &mut h.renderer);
        let card = h.state.builtin_shell.tour_rect().expect("the card is shown");
        let button = (f64::from(card.loc.x + 440), f64::from(card.loc.y + 220));
        if mouse {
            hand.send(&mut h, button.0, button.1, 1);
        }
        hand.swipe(&mut h, button, &[(button.0, button.1, 40)], true, |_| {});
        assert!(h.state.wm.settings.desktop.gestures_shown, "mouse {mouse}");
        hand.rest(&mut h, 30, |_| {});
        h.state.prepare_shell_render(&h.output, &mut h.renderer);
        assert!(h.state.builtin_shell.tour_rect().is_none() && !h.state.tour.is_active());
        for on in [false, true] {
            h.state.wm.settings.desktop.tablet_mode = on;
            h.state.on_shell_settings_changed();
            hand.rest(&mut h, 200, |_| {});
        }
        assert_eq!(h.state.tour.asks(), None);
    }
}

/// Turned on for the first time, tablet mode begins with them; turned off, they go.
#[test]
fn the_first_time_begins_with_the_gestures() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    h.state.wm.settings.desktop.gestures_shown = false;
    let mut hand = Hand { mouse: true, t: h.state.clock.now().into() };
    h.state.wm.settings.desktop.tablet_mode = true;
    h.state.on_shell_settings_changed();
    hand.rest(&mut h, 40, |_| {});
    assert_eq!(h.state.tour.asks(), None, "the change is seen first");
    hand.rest(&mut h, 200, |_| {});
    assert!(h.state.tour.asks().is_some());
    h.state.wm.settings.desktop.tablet_mode = false;
    h.state.on_shell_settings_changed();
    hand.rest(&mut h, 120, |_| {});
    assert!(h.state.tour.asks().is_none() && !h.state.tour.is_active());
    assert!(!h.state.wm.settings.desktop.gestures_shown, "not learnt yet");
}

/// The mouse at an edge: a click and a scroll bar still belong to the program.
#[test]
fn clicks_and_scroll_bars_at_the_edge_reach_the_program() {
    let (mut h, _clients, ids) = tablet_with_three_windows();
    let mut hand = Hand { mouse: true, t: h.state.clock.now().into() };
    hand.rest(&mut h, 120, |_| {});
    // Along the edge: the press waited for a moment, then the program has it.
    hand.swipe(&mut h, (1275.0, 300.0), &[(1275.0, 500.0, 200)], false, |_| {});
    assert!(h.state.pointer.is_grabbed(), "the program holds the scroll bar");
    hand.send(&mut h, 1275.0, 500.0, 2);
    assert!(!h.state.pointer.is_grabbed());
    // A press that rests.
    hand.swipe(&mut h, (5.0, 300.0), &[(5.0, 300.0, 400)], false, |_| {});
    assert!(h.state.pointer.is_grabbed(), "a long press");
    hand.send(&mut h, 5.0, 300.0, 2);
    // A click passes through whole.
    hand.swipe(&mut h, (5.0, 300.0), &[(5.0, 300.0, 40)], true, |_| {});
    assert!(!h.state.pointer.is_grabbed() && !h.state.tablet_nav.is_active());
    assert_eq!(h.state.wm.active_window_id, Some(ids[2]));
}

/// Two programs side by side: the divider, the pair as one page, and the end of it.
#[test]
fn two_programs_share_the_screen_of_tablet_mode() {
    for mouse in [false, true] {
        let (mut h, mut clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        let full = h.state.work_area_for_output(&h.output);
        let place = |s: &FavorState<HeadlessBackend>, id: u64| {
            s.wm_layout_rect(&s.wm.window_by_id(id).unwrap().window.clone()).unwrap()
        };
        // Every program draws itself at the size it was given.
        let answer = |h: &mut TestHarness, clients: &mut Vec<TestClient>| {
            for (c, id) in clients.iter_mut().zip(&ids) {
                if h.state.wm.window_by_id(*id).is_some() {
                    let r = place(&h.state, *id).size;
                    c.commit_buffer(r.w, r.h, &mut h.event_loop, &mut h.state);
                }
            }
        };

        // The newest goes to the left, the one seen before it to the right.
        h.state.wm_snap_window(ids[2], favor_comp::wm::SnapZone::Left).unwrap();
        answer(&mut h, &mut clients);
        hand.rest(&mut h, 90, |_| {});
        let (a, b) = (place(&h.state, ids[2]), place(&h.state, ids[1]));
        assert_eq!((a.loc, b.loc.x + b.size.w), (full.loc, full.loc.x + full.size.w));
        assert!((a.size.w - b.size.w).abs() <= 1 && b.loc.x - a.size.w == 14, "{a:?} {b:?}");
        assert_eq!(place(&h.state, ids[0]), full);
        assert!(calm(&h) && h.state.wm.divider.is_some());
        assert_eq!(h.state.wm.covered, [ids[0]], "between them one sees the wallpaper");
        look(&mut h, "split");

        // The divider follows the hand and rests at two thirds.
        let mid = (f64::from(a.size.w) + 7.0, 400.0);
        hand.swipe(&mut h, mid, &[(840.0, 410.0, 400), (840.0, 410.0, 120)], false, |_| {});
        let d = h.state.wm.divider.clone().unwrap();
        assert!(d.held && (f64::from(d.area.loc.x) - 837.0).abs() < 8.0, "{d:?}");
        look(&mut h, "split-drag");
        hand.send(&mut h, 840.0, 410.0, 2);
        answer(&mut h, &mut clients);
        hand.rest(&mut h, 90, |_| {});
        let a = place(&h.state, ids[2]);
        assert_eq!(a.size.w, ((1280.0 - 14.0) * 2.0 / 3.0f64).round() as i32);
        assert!(calm(&h));
        // Two taps on it: they change places and keep their sizes. One tap does nothing.
        let tap = |h: &mut TestHarness, hand: &mut Hand, x: i32| hand.swipe(h, (f64::from(x) + 7.0, 400.0), &[(f64::from(x) + 7.0, 400.0, 50)], true, |_| {});
        let b = place(&h.state, ids[1]);
        tap(&mut h, &mut hand, a.size.w);
        hand.rest(&mut h, 60, |_| {});
        assert_eq!((place(&h.state, ids[2]), place(&h.state, ids[1])), (a, b));
        for (left, right, at) in [(ids[1], ids[2], a.size.w), (ids[2], ids[1], b.size.w)] {
            tap(&mut h, &mut hand, at);
            tap(&mut h, &mut hand, at);
            answer(&mut h, &mut clients);
            hand.rest(&mut h, 90, |_| {});
            let (l, r) = (place(&h.state, left), place(&h.state, right));
            assert_eq!((l.loc, r.loc.x + r.size.w), (full.loc, full.loc.x + full.size.w));
            assert!((place(&h.state, ids[2]).size.w - a.size.w).abs() <= 1 && r.loc.x - l.size.w == 14, "{l:?} {r:?}");
            assert!(calm(&h));
        }

        // Home and back: together.
        let shown = |s: &FavorState<HeadlessBackend>| ids.iter().map(|id| !s.wm.window_by_id(*id).unwrap().minimized).collect::<Vec<_>>();
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 140)], true, |_| {});
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(shown(&h.state), [false; 3]);
        h.state.wm_focus_window(ids[1]).unwrap();
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(shown(&h.state), [false, true, true]);
        assert_eq!(place(&h.state, ids[2]), a);

        // Along the edge: the third program, and back to both.
        hand.swipe(&mut h, (500.0, 795.0), &[(700.0, 792.0, 120)], true, |_| {});
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(h.state.wm.active_window_id, Some(ids[0]));
        assert!(h.state.wm.divider.is_none(), "covered");
        hand.swipe(&mut h, (700.0, 795.0), &[(500.0, 792.0, 120)], true, |_| {});
        hand.rest(&mut h, 90, |_| {});
        assert!(h.state.wm.divider.is_some());
        assert!([ids[1], ids[2]].contains(&h.state.wm.active_window_id.unwrap()));
        assert!(calm(&h));

        // Drawn to the edge: the small one goes to the dock, the other one has the screen.
        let x = f64::from(a.size.w) + 7.0;
        hand.swipe(&mut h, (x, 400.0), &[(1240.0, 400.0, 250)], true, |_| {});
        answer(&mut h, &mut clients);
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(place(&h.state, ids[2]), full);
        assert!(h.state.wm.window_by_id(ids[1]).unwrap().minimized && h.state.wm.divider.is_none());
        assert!(calm(&h));

        // Closed: the other one has the screen. The mode ends: the pair stands side by side.
        h.state.wm_snap_window(ids[0], favor_comp::wm::SnapZone::Right).unwrap();
        hand.rest(&mut h, 60, |_| {});
        assert!(h.state.wm.divider.is_some());
        h.state.set_tablet_mode(false);
        hand.rest(&mut h, 120, |_| {});
        assert!(h.state.wm.divider.is_none());
        let half = favor_comp::wm::snap_rect(favor_comp::wm::SnapZone::Right, h.state.work_area_for_output(&h.output));
        assert_eq!(place(&h.state, ids[0]), half);
    }
}

/// A card of the open programs carried to a side takes that half.
#[test]
fn a_card_carried_to_a_side_shares_the_screen() {
    for mouse in [false, true] {
        let (mut h, _clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        h.state.open_overview(0);
        hand.rest(&mut h, 80, |_| {});
        // The one before the last, lifted by holding it.
        hand.swipe(&mut h, (500.0, 400.0), &[(700.0, 402.0, 100)], true, |_| {});
        hand.rest(&mut h, 90, |_| {});
        let card = h.state.builtin_shell.overview_window_rect(ids[1]).unwrap();
        let at = (f64::from(card.x + card.w / 2.0), f64::from(card.y + card.h / 2.0));
        hand.swipe(&mut h, at, &[(at.0, at.1, 420), (1100.0, 420.0, 200), (1200.0, 420.0, 200), (1200.0, 421.0, 200)], false, |_| {});
        let hint = h.state.wm.half_hint.clone().expect("the half lights up");
        assert!(!hint.first && hint.area.loc.x > 600);
        look(&mut h, "carry");
        hand.send(&mut h, 1200.0, 421.0, 2);
        hand.rest(&mut h, 120, |_| {});
        assert!(!h.state.builtin_shell.is_overview_visible() && h.state.wm.half_hint.is_none());
        let half = |id: u64| h.state.wm_layout_rect(&h.state.wm.window_by_id(id).unwrap().window.clone()).unwrap();
        // Beside the program that was seen before.
        assert!(half(ids[1]).loc.x > 600 && half(ids[2]).loc.x == 0 && half(ids[2]).size.w < 640, "mouse {mouse}");
        assert_eq!(h.state.wm.active_window_id, Some(ids[1]));
        assert!(calm(&h));
    }
}

/// An icon of the dock carried to a side, and room kept for a program that is being started.
#[test]
fn a_dock_icon_carried_to_a_side_shares_the_screen() {
    for mouse in [false, true] {
        let (mut h, mut clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        h.state.sync_shell_wm_state();
        let full = h.state.work_area_for_output(&h.output);
        let screen = Rectangle::from_size((OUTPUT_W, OUTPUT_H).into());
        // Over a program the dock comes first.
        hand.swipe(&mut h, (1200.0, 795.0), &[(1200.0, 720.0, 200), (1200.0, 720.0, 100)], true, |_| {});
        hand.rest(&mut h, 40, |_| {});
        let icon = h.state.dock_icon_rect_for_window(ids[0], "one", screen).0;
        let from = (icon.loc.x + icon.size.w / 2.0, icon.loc.y + icon.size.h / 2.0);
        // Held first: a quick swipe up from the dock is the menu.
        hand.swipe(&mut h, from, &[(from.0, from.1, 420), (from.0, 600.0, 200), (200.0, 400.0, 250), (200.0, 401.0, 200)], false, |_| {});
        assert!(h.state.wm.half_hint.as_ref().is_some_and(|i| i.first), "mouse {mouse}: the half lights up");
        look(&mut h, "carry-icon");
        hand.send(&mut h, 200.0, 401.0, 2);
        hand.rest(&mut h, 120, |_| {});
        let place = |s: &FavorState<HeadlessBackend>, id: u64| {
            s.wm_layout_rect(&s.wm.window_by_id(id).unwrap().window.clone()).unwrap()
        };
        assert!(h.state.wm.half_hint.is_none());
        assert_eq!(place(&h.state, ids[0]).loc, full.loc);
        assert!(place(&h.state, ids[2]).loc.x > 600, "mouse {mouse}");
        assert!(calm(&h));

        // The second half waits for a program being started and the program takes it.
        h.state.tablet_split_wait(false);
        hand.rest(&mut h, 60, |_| {});
        assert_eq!(place(&h.state, ids[2]), full);
        let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
        c.create_and_map("four", "four", 700, 420, &mut h.event_loop, &mut h.state);
        let four = h.state.wm.active_window_id.unwrap();
        hand.rest(&mut h, 90, |_| {});
        assert!(place(&h.state, four).loc.x > 600 && place(&h.state, ids[0]).size.w < 640);
        assert!(h.state.wm.divider.is_some());
        assert!(calm(&h));

        // The programs take the size of their halves, as live ones do.
        let half = place(&h.state, four).size;
        clients[0].commit_buffer(half.w, half.h, &mut h.event_loop, &mut h.state);
        c.commit_buffer(half.w, half.h, &mut h.event_loop, &mut h.state);
        hand.rest(&mut h, 60, |_| {});
        // Between the halves is nothing, not the program that lies behind the pair.
        let gap = h.state.wm_window_under((640.0, 400.0).into()).map(|(id, _)| id);
        assert!(gap.is_none(), "{gap:?}");
        assert_eq!(h.state.wm_window_under((300.0, 400.0).into()).map(|(id, _)| id), Some(ids[0]));
        // Home: both to one place in the middle over the dock, gone before they are there.
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 140)], true, |_| {});
        let of = |s: &FavorState<HeadlessBackend>, id: u64| s.wm.window_by_id(id).unwrap().visual_transform();
        let apart = |s: &FavorState<HeadlessBackend>| {
            let (a, b) = (of(s, ids[0]).rect, of(s, four).rect);
            ((a.loc.x + a.size.w / 2.0) - (b.loc.x + b.size.w / 2.0)).abs()
        };
        let (mut before, mut faint) = (apart(&h.state), 1.0f32);
        hand.rest(&mut h, 60, |s| {
            if !s.wm.window_by_id(four).unwrap().minimized {
                assert!(apart(s) <= before + 1.0, "mouse {mouse}: they come together");
                before = apart(s);
                faint = of(s, four).alpha;
            }
        });
        assert!(before < 60.0 && faint < 0.05, "mouse {mouse}: {before} {faint}");
        hand.rest(&mut h, 60, |_| {});
        assert!([ids[0], four].iter().all(|id| h.state.wm.window_by_id(*id).unwrap().minimized) && calm(&h));
        clients.push(c);
    }
}

/// Fullscreen: the first swipe brings the bar and the dock out, the second one acts.
#[test]
fn a_fullscreen_program_keeps_its_edges_for_the_first_swipe() {
    let (mut h, _clients, ids) = tablet_with_three_windows();
    let mut hand = Hand { mouse: true, t: h.state.clock.now().into() };
    let id = ids[2];
    let window = h.state.wm.window_by_id(id).unwrap().window.clone();
    let on = h.output.clone();
    h.state.wm_place_fullscreen(&window, &on);
    let out = h.output.clone();
    hand.rest(&mut h, 120, |_| {});
    let full = |h: &TestHarness| h.state.active_fullscreen_on_output(&out).is_some();
    let bars = |h: &TestHarness| h.state.builtin_shell.is_peeking(&out, Some(OUTPUT_NAME));
    assert!(full(&h) && !bars(&h) && calm(&h));

    hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 140)], true, |_| {});
    hand.rest(&mut h, 40, |_| {});
    assert!(full(&h) && bars(&h), "nothing but the bars");
    look(&mut h, "peek");
    let dock = h.state.builtin_shell.dock_glass_rect(&out, Some(OUTPUT_NAME)).unwrap();
    let on_dock = Point::from((dock.loc.x + dock.size.w / 2.0, dock.loc.y + dock.size.h / 2.0));
    assert!(matches!(h.state.surface_under(on_dock), Some((favor_comp::focus::PointerFocusTarget::ShellLayer(_), _))));
    // Left alone they go away by themselves.
    hand.send(&mut h, 640.0, 300.0, 1);
    hand.rest(&mut h, 280, |_| {});
    assert!(full(&h) && !bars(&h) && calm(&h));

    // Twice in a row: home.
    for _ in 0..2 {
        hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 140)], true, |_| {});
        hand.rest(&mut h, 12, |_| {});
    }
    hand.rest(&mut h, 90, |_| {});
    assert!(h.state.wm.window_by_id(id).unwrap().minimized);
    assert!(!bars(&h) && calm(&h));
}

/// Without tablet mode the edges belong to the programs, as before.
#[test]
fn no_gestures_outside_tablet_mode() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
    c.create_and_map("one", "one", 700, 420, &mut h.event_loop, &mut h.state);
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 80, |_| {});
    hand.swipe(&mut h, (640.0, 795.0), &[(640.0, 500.0, 140)], true, |_| {});
    hand.rest(&mut h, 80, |_| {});
    assert!(h.state.wm.windows.iter().all(|w| !w.minimized && w.anim.is_none()));
}

struct RgbaCanvas {
    w: u32,
    h: u32,
    data: Vec<u8>, // straight RGBA8
}

impl RgbaCanvas {
    fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            data: vec![0u8; (w as usize) * (h as usize) * 4],
        }
    }

    fn from_rgba(w: u32, h: u32, data: Vec<u8>) -> Self {
        assert_eq!(data.len(), (w as usize) * (h as usize) * 4);
        Self { w, h, data }
    }

    fn clone_canvas(&self) -> Self {
        Self {
            w: self.w,
            h: self.h,
            data: self.data.clone(),
        }
    }

    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, sr: f32, sg: f32, sb: f32, sa: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || sa <= 0.001 {
            return;
        }
        let idx = ((y as u32 * self.w + x as u32) * 4) as usize;
        let dr = self.data[idx] as f32 / 255.0;
        let dg = self.data[idx + 1] as f32 / 255.0;
        let db = self.data[idx + 2] as f32 / 255.0;
        let da = self.data[idx + 3] as f32 / 255.0;

        let out_a = sa + da * (1.0 - sa);
        if out_a <= 1e-5 {
            return;
        }
        let or = (sr * sa + dr * da * (1.0 - sa)) / out_a;
        let og = (sg * sa + dg * da * (1.0 - sa)) / out_a;
        let ob = (sb * sa + db * da * (1.0 - sa)) / out_a;
        self.data[idx] = (or.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.data[idx + 1] = (og.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.data[idx + 2] = (ob.clamp(0.0, 1.0) * 255.0).round() as u8;
        self.data[idx + 3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
    }

    fn sample_bilinear(&self, u: f32, v: f32) -> [f32; 4] {
        let fx = (u.clamp(0.0, 1.0) * (self.w.saturating_sub(1)) as f32).clamp(0.0, (self.w - 1) as f32);
        let fy = (v.clamp(0.0, 1.0) * (self.h.saturating_sub(1)) as f32).clamp(0.0, (self.h - 1) as f32);
        let x0 = fx.floor() as u32;
        let y0 = fy.floor() as u32;
        let x1 = (x0 + 1).min(self.w - 1);
        let y1 = (y0 + 1).min(self.h - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let load = |x: u32, y: u32| -> [f32; 4] {
            let i = ((y * self.w + x) * 4) as usize;
            let a = self.data[i + 3] as f32 / 255.0;
            // Premultiply for halo-free bilinear filtering along rounded edges.
            [
                (self.data[i] as f32 / 255.0) * a,
                (self.data[i + 1] as f32 / 255.0) * a,
                (self.data[i + 2] as f32 / 255.0) * a,
                a,
            ]
        };
        let c00 = load(x0, y0);
        let c10 = load(x1, y0);
        let c01 = load(x0, y1);
        let c11 = load(x1, y1);
        let mut out = [0.0f32; 4];
        for k in 0..4 {
            let top = c00[k] + (c10[k] - c00[k]) * tx;
            let bot = c01[k] + (c11[k] - c01[k]) * tx;
            out[k] = top + (bot - top) * ty;
        }
        if out[3] > 1e-4 {
            [out[0] / out[3], out[1] / out[3], out[2] / out[3], out[3]]
        } else {
            [0.0, 0.0, 0.0, 0.0]
        }
    }

    fn fill_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        rgba: [f32; 4],
    ) {
        let x0 = (x.floor() as i32 - 1).max(0);
        let y0 = (y.floor() as i32 - 1).max(0);
        let x1 = ((x + w).ceil() as i32 + 1).min(self.w as i32);
        let y1 = ((y + h).ceil() as i32 + 1).min(self.h as i32);
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hx = w * 0.5;
        let hy = h * 0.5;
        let rad = r.min(hx).min(hy).max(0.0);
        for py in y0..y1 {
            for px in x0..x1 {
                let d = sd_rounded_box(px as f32 + 0.5 - cx, py as f32 + 0.5 - cy, hx, hy, rad);
                let cov = 1.0 - smoothstep_f32(-0.75, 0.75, d);
                if cov > 0.001 {
                    self.blend_px(px, py, rgba[0], rgba[1], rgba[2], rgba[3] * cov);
                }
            }
        }
    }
}

fn smoothstep_f32(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn sd_rounded_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let out_len = qx.max(0.0).hypot(qy.max(0.0));
    let in_dist = qx.max(qy).min(0.0);
    out_len + in_dist - r
}

fn draw_soft_shadow(
    dst: &mut RgbaCanvas,
    rect: Rectangle<f64, Logical>,
    radius: f32,
    alpha: f32,
) {
    if alpha <= 0.004 {
        return;
    }
    let pad = 42.0_f32;
    let rx = rect.loc.x as f32;
    let ry = rect.loc.y as f32;
    let rw = rect.size.w as f32;
    let rh = rect.size.h as f32;
    let cx = rx + rw * 0.5;
    let cy = ry + rh * 0.5;
    let hx = rw * 0.5;
    let hy = rh * 0.5;
    let r = radius.min(hx).min(hy).max(0.0);

    let x0 = ((rx - pad).floor() as i32).max(0);
    let y0 = ((ry - pad).floor() as i32).max(0);
    let x1 = ((rx + rw + pad).ceil() as i32).min(dst.w as i32);
    let y1 = ((ry + rh + pad).ceil() as i32).min(dst.h as i32);
    for py in y0..y1 {
        let p_y = py as f32 + 0.5;
        for px in x0..x1 {
            let p_x = px as f32 + 0.5;
            let d_win = sd_rounded_box(p_x - cx, p_y - cy, hx, hy, r);
            let outside = smoothstep_f32(-1.0, 1.0, d_win);
            if outside <= 0.001 {
                continue;
            }
            let d_key = sd_rounded_box(p_x - cx, p_y - (cy + 10.0), hx, hy, r).max(0.0);
            let d_amb = d_win.max(0.0);
            let key = (-d_key * d_key / (2.0 * 14.0 * 14.0)).exp() * 0.42;
            let amb = (-d_amb * d_amb / (2.0 * 24.0 * 24.0)).exp() * 0.24;
            let a = (key + amb).clamp(0.0, 1.0) * outside * alpha;
            if a > 0.002 {
                dst.blend_px(px, py, 0.0, 0.0, 0.0, a);
            }
        }
    }
}

/// Build a crisp dark-theme FavorOS application window image using the real Slint headerbar
/// (`render_titlebar_rgba`) and a styled dark content surface (sidebar, toolbar, cards, code lines).
fn render_dark_demo_window(width: u32, height: u32, title: &str, maximized: bool, radius: f32) -> RgbaCanvas {
    let mut win = RgbaCanvas::new(width, height);
    let hh = HEADER_BAR_HEIGHT as u32;

    // 1. Dark window background & subtle 1px border.
    win.fill_rounded_rect(
        0.0,
        0.0,
        width as f32,
        height as f32,
        radius,
        [0.106, 0.118, 0.145, 1.0],
    );

    // 2. Real FavorOS dark SSD headerbar from favor-shell.
    let (_hw, _hh, header_rgba) = render_titlebar_rgba(&TitleBarParams {
        one_size: false,
        width,
        height: hh,
        scale: 1.0,
        title,
        active: true,
        maximized,
        rounded: radius > 1.0,
        hovered: TitleBarButton::None,
        pressed: TitleBarButton::None,
        dark: true,
        accent_rgb: [0x38, 0x8B, 0xFD],
    })
    .expect("render titlebar");
    for y in 0..hh.min(height) {
        for x in 0..width {
            let si = ((y * width + x) * 4) as usize;
            let sa = header_rgba[si + 3] as f32 / 255.0;
            if sa > 0.001 {
                win.blend_px(
                    x as i32,
                    y as i32,
                    header_rgba[si] as f32 / 255.0,
                    header_rgba[si + 1] as f32 / 255.0,
                    header_rgba[si + 2] as f32 / 255.0,
                    sa,
                );
            }
        }
    }

    // Divider below headerbar.
    win.fill_rounded_rect(0.0, hh as f32, width as f32, 1.0, 0.0, [1.0, 1.0, 1.0, 0.08]);

    let body_y = hh as f32 + 1.0;
    let body_h = (height as f32 - body_y).max(1.0);
    let sidebar_w = if maximized { 230.0 } else { 172.0 };

    // 3. Left sidebar panel.
    win.fill_rounded_rect(
        10.0,
        body_y + 10.0,
        sidebar_w - 16.0,
        body_h - 20.0,
        10.0,
        [0.137, 0.153, 0.188, 1.0],
    );
    // Sidebar active item pill (accent blue) + secondary items.
    win.fill_rounded_rect(
        20.0,
        body_y + 24.0,
        sidebar_w - 36.0,
        32.0,
        8.0,
        [0.220, 0.545, 0.992, 0.28],
    );
    win.fill_rounded_rect(30.0, body_y + 35.0, 74.0, 10.0, 5.0, [0.55, 0.78, 1.0, 0.92]);
    for i in 0..5 {
        let iy = body_y + 70.0 + i as f32 * 36.0;
        if iy + 20.0 < height as f32 - 20.0 {
            win.fill_rounded_rect(30.0, iy, 14.0, 14.0, 4.0, [0.46, 0.52, 0.64, 0.65]);
            win.fill_rounded_rect(
                52.0,
                iy + 2.0,
                58.0 + ((i * 19) % 44) as f32,
                10.0,
                5.0,
                [0.62, 0.67, 0.76, 0.55],
            );
        }
    }

    // 4. Main content area: toolbar bar + rich dark cards / grid.
    let main_x = sidebar_w + 14.0;
    let main_w = (width as f32 - main_x - 18.0).max(40.0);
    // Breadcrumb / search bar.
    win.fill_rounded_rect(main_x, body_y + 12.0, main_w * 0.58, 30.0, 8.0, [0.16, 0.18, 0.22, 1.0]);
    win.fill_rounded_rect(
        main_x + 12.0,
        body_y + 22.0,
        main_w * 0.28,
        10.0,
        5.0,
        [0.72, 0.77, 0.86, 0.7],
    );
    win.fill_rounded_rect(
        main_x + main_w - 92.0,
        body_y + 12.0,
        92.0,
        30.0,
        8.0,
        [0.220, 0.545, 0.992, 0.90],
    );

    // Content cards grid (3 columns floating, 4 columns maximized so crossfade looks distinct).
    let cols = if maximized { 4 } else { 3 };
    let gap = 14.0;
    let card_w = (main_w - gap * (cols as f32 - 1.0)) / cols as f32;
    let card_h = if maximized { 132.0 } else { 104.0 };
    let card_accents = [
        [0.22, 0.55, 0.99, 0.88],
        [0.48, 0.36, 0.98, 0.88],
        [0.18, 0.75, 0.72, 0.88],
        [0.95, 0.58, 0.26, 0.88],
    ];
    let rows = if maximized { 4 } else { 3 };
    for r in 0..rows {
        let cy = body_y + 58.0 + r as f32 * (card_h + gap);
        if cy + card_h > height as f32 - 14.0 {
            break;
        }
        for c in 0..cols {
            let cx = main_x + c as f32 * (card_w + gap);
            win.fill_rounded_rect(cx, cy, card_w, card_h, 10.0, [0.153, 0.169, 0.208, 1.0]);
            // Folder/thumbnail badge inside card.
            let accent = card_accents[(r * cols + c) % card_accents.len()];
            win.fill_rounded_rect(cx + 14.0, cy + 14.0, 40.0, 32.0, 7.0, accent);
            // Text bars.
            win.fill_rounded_rect(
                cx + 14.0,
                cy + card_h - 36.0,
                card_w * 0.62,
                10.0,
                5.0,
                [0.84, 0.88, 0.95, 0.82],
            );
            win.fill_rounded_rect(
                cx + 14.0,
                cy + card_h - 19.0,
                card_w * 0.40,
                8.0,
                4.0,
                [0.54, 0.60, 0.70, 0.65],
            );
        }
    }

    // 5. Mask outer rounded corners cleanly.
    if radius > 0.5 {
        let cx = width as f32 * 0.5;
        let cy = height as f32 * 0.5;
        let hx = width as f32 * 0.5;
        let hy = height as f32 * 0.5;
        for y in 0..height {
            for x in 0..width {
                let d = sd_rounded_box(x as f32 + 0.5 - cx, y as f32 + 0.5 - cy, hx, hy, radius);
                let mask = 1.0 - smoothstep_f32(-0.75, 0.75, d);
                let idx = ((y * width + x) * 4) as usize;
                win.data[idx + 3] = ((win.data[idx + 3] as f32) * mask).round() as u8;
            }
        }
    }

    win
}

fn composite_genie(
    dst: &mut RgbaCanvas,
    win_img: &RgbaCanvas,
    params: &GenieParams,
) {
    let sh_alpha = genie_shadow_alpha(params.progress);
    if sh_alpha > 0.004 {
        let sh_rect = genie_shadow_rect(params);
        draw_soft_shadow(dst, sh_rect, WINDOW_CORNER_RADIUS, sh_alpha);
    }

    let uniforms = genie_uniforms(params);
    let content_alpha = genie_content_alpha(params.progress);
    if content_alpha <= 0.004 {
        return;
    }
    let bbox = uniforms.bbox;
    let x0 = (bbox.loc.x.floor() as i32).max(0);
    let y0 = (bbox.loc.y.floor() as i32).max(0);
    let x1 = ((bbox.loc.x + bbox.size.w).ceil() as i32).min(dst.w as i32);
    let y1 = ((bbox.loc.y + bbox.size.h).ceil() as i32).min(dst.h as i32);

    for py in y0..y1 {
        let ly = py as f64 + 0.5;
        for px in x0..x1 {
            let lx = px as f64 + 0.5;
            if let Some((tu, tv, edge_mask)) = sample_genie_uv(params, lx, ly, 1.0) {
                let c = win_img.sample_bilinear(tu as f32, tv as f32);
                let a = c[3] * edge_mask * content_alpha;
                if a > 0.002 {
                    dst.blend_px(px, py, c[0], c[1], c[2], a);
                }
            }
        }
    }
}

fn composite_scaled_rect(
    dst: &mut RgbaCanvas,
    src: &RgbaCanvas,
    rect: Rectangle<f64, Logical>,
    radius: f32,
    alpha: f32,
    aspect_cover: bool,
) {
    if alpha <= 0.004 {
        return;
    }
    let rx = rect.loc.x as f32;
    let ry = rect.loc.y as f32;
    let rw = rect.size.w.max(1.0) as f32;
    let rh = rect.size.h.max(1.0) as f32;
    let cx = rx + rw * 0.5;
    let cy = ry + rh * 0.5;
    let hx = rw * 0.5;
    let hy = rh * 0.5;
    let r = radius.min(hx).min(hy).max(0.0);

    let (u_max, v_max) = if aspect_cover {
        let s = aspect_cover_scale(
            Size::from((src.w as f64, src.h as f64)),
            Size::from((rw as f64, rh as f64)),
        ) as f32;
        (
            (rw / (src.w as f32 * s)).clamp(0.01, 1.0),
            (rh / (src.h as f32 * s)).clamp(0.01, 1.0),
        )
    } else {
        (1.0, 1.0)
    };

    let x0 = (rx.floor() as i32).max(0);
    let y0 = (ry.floor() as i32).max(0);
    let x1 = ((rx + rw).ceil() as i32).min(dst.w as i32);
    let y1 = ((ry + rh).ceil() as i32).min(dst.h as i32);
    for py in y0..y1 {
        let v = ((py as f32 + 0.5 - ry) / rh).clamp(0.0, 1.0) * v_max;
        for px in x0..x1 {
            let u = ((px as f32 + 0.5 - rx) / rw).clamp(0.0, 1.0) * u_max;
            let mask = if r > 0.5 {
                let d = sd_rounded_box(px as f32 + 0.5 - cx, py as f32 + 0.5 - cy, hx, hy, r);
                1.0 - smoothstep_f32(-0.75, 0.75, d)
            } else {
                1.0
            };
            if mask <= 0.001 {
                continue;
            }
            let c = src.sample_bilinear(u, v);
            let a = c[3] * mask * alpha;
            if a > 0.002 {
                dst.blend_px(px, py, c[0], c[1], c[2], a);
            }
        }
    }
}

fn write_png(path: &Path, canvas: &RgbaCanvas) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create snapshot parent dir");
    }
    let file = fs::File::create(path).expect("create snapshot png");
    let encoder = PngEncoder::new_with_quality(
        BufWriter::new(file),
        CompressionType::Fast,
        FilterType::Adaptive,
    );
    encoder
        .write_image(&canvas.data, canvas.w, canvas.h, ExtendedColorType::Rgba8)
        .expect("encode snapshot png");
}

#[test]
fn render_dark_animation_snapshots() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);

    // Prepare real dark-theme wallpaper + TopBar + Dock rendered via PixmanRenderer.
    let phys_size = Size::from((OUTPUT_W, OUTPUT_H));
    h.state.background.prepare_render(
        &mut h.renderer,
        &mut h.state.shader_cache,
        OUTPUT_NAME,
        phys_size,
    );
    h.state.sync_shell_wm_state();
    h.state.prepare_shell_render(&h.output, &mut h.renderer);

    // Pick a real icon rectangle on the rendered bottom dock (Files / first dock slot).
    let icon_rect = h
        .state
        .dock_icon_center_for_app("favor-files")
        .map(|c| {
            Rectangle::new(
                Point::from((c.x - 24.0, c.y - 24.0)),
                Size::from((48.0, 48.0)),
            )
        })
        .unwrap_or_else(|| {
            Rectangle::new(Point::from((596.0, 738.0)), Size::from((48.0, 48.0)))
        });

    let (elements, clear_color) = output_elements(
        &h.output,
        &h.state.space,
        &h.state.wm,
        &h.state.session_lock,
        &h.state.builtin_shell,
        Some(OUTPUT_NAME),
        std::iter::empty(),
        &mut h.state.background,
        &mut h.state.shader_cache,
        &mut h.renderer,
        false,
    );
    let (bg_w, bg_h, bg_rgba) = h
        .renderer
        .capture_output_rgba(&h.output, &elements, clear_color)
        .expect("capture dark desktop offscreen");
    let desktop_bg = RgbaCanvas::from_rgba(bg_w, bg_h, bg_rgba);
    assert_eq!((desktop_bg.w, desktop_bg.h), (OUTPUT_W as u32, OUTPUT_H as u32));

    let float_rect: Rectangle<f64, Logical> =
        Rectangle::new(Point::from((280.0, 118.0)), Size::from((720.0, 490.0)));
    let max_rect: Rectangle<f64, Logical> =
        Rectangle::new(Point::from((0.0, 28.0)), Size::from((1280.0, 772.0)));

    let float_win = render_dark_demo_window(
        float_rect.size.w as u32,
        float_rect.size.h as u32,
        "Files — Documents",
        false,
        WINDOW_CORNER_RADIUS,
    );
    let max_win = render_dark_demo_window(
        max_rect.size.w as u32,
        max_rect.size.h as u32,
        "Files — Documents",
        true,
        0.0,
    );

    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("docs/anim");

    // 1..3. Genie minimize at 0.25, 0.50, 0.75.
    let mut genie_frames = Vec::new();
    for (label, p) in [("genie-25.png", 0.25_f64), ("genie-50.png", 0.50_f64), ("genie-75.png", 0.75_f64)] {
        let mut frame = desktop_bg.clone_canvas();
        let params = GenieParams {
            window_rect: float_rect,
            icon_rect,
            dock_edge: DockPosition::Bottom,
            progress: p,
        };
        composite_genie(&mut frame, &float_win, &params);
        let path = out_dir.join(label);
        write_png(&path, &frame);
        assert!(fs::metadata(&path).unwrap().len() > 10_000, "{label} should be a rich PNG");
        genie_frames.push(frame.data);
    }
    assert_ne!(genie_frames[0], genie_frames[1]);
    assert_ne!(genie_frames[1], genie_frames[2]);
    assert_ne!(genie_frames[0], desktop_bg.data);

    // 4. Close animation at t = 0.50.
    let close_t = evaluate_close_transform(float_rect, 1.0, 1.0, 0.50);
    let mut close_frame = desktop_bg.clone_canvas();
    draw_soft_shadow(
        &mut close_frame,
        close_t.rect,
        WINDOW_CORNER_RADIUS * 0.94,
        close_t.shadow_alpha,
    );
    composite_scaled_rect(
        &mut close_frame,
        &float_win,
        close_t.rect,
        WINDOW_CORNER_RADIUS * 0.94,
        close_t.alpha,
        false,
    );
    let close_path = out_dir.join("close-50.png");
    write_png(&close_path, &close_frame);
    assert!(fs::metadata(&close_path).unwrap().len() > 10_000);
    assert_ne!(close_frame.data, desktop_bg.data);

    // 5. Maximize crossfade at t = 0.50 (old snapshot dissolves over aspect-preserved new buffer,
    //    with the SSD headerbar rendered at the exact live width just like render.rs).
    let mid_rect = Rectangle::new(
        Point::from((
            float_rect.loc.x + (max_rect.loc.x - float_rect.loc.x) * 0.50,
            float_rect.loc.y + (max_rect.loc.y - float_rect.loc.y) * 0.50,
        )),
        Size::from((
            float_rect.size.w + (max_rect.size.w - float_rect.size.w) * 0.50,
            float_rect.size.h + (max_rect.size.h - float_rect.size.h) * 0.50,
        )),
    );
    let cf = evaluate_crossfade(0.50);
    assert!((cf.old_alpha + cf.new_alpha - 1.0).abs() < 1e-6);
    let mid_radius = WINDOW_CORNER_RADIUS * 0.50;
    let mut max_frame = desktop_bg.clone_canvas();
    draw_soft_shadow(&mut max_frame, mid_rect, mid_radius, 0.50);
    // Back-to-front on software canvas: aspect-preserved new maximized content behind at full
    // opacity + exact-width headerbar, then old floating snapshot on top at `old_alpha`.
    let hh = HEADER_BAR_HEIGHT as f64;
    let mid_body_rect = Rectangle::new(
        Point::from((mid_rect.loc.x, mid_rect.loc.y + hh)),
        Size::from((mid_rect.size.w, (mid_rect.size.h - hh).max(1.0))),
    );
    let max_body_src = RgbaCanvas::from_rgba(
        max_win.w,
        max_win.h - HEADER_BAR_HEIGHT as u32,
        max_win.data[(HEADER_BAR_HEIGHT as usize * max_win.w as usize * 4)..].to_vec(),
    );
    composite_scaled_rect(&mut max_frame, &max_body_src, mid_body_rect, 0.0, 1.0, true);
    let mid_w_u32 = mid_rect.size.w.round().max(1.0) as u32;
    let (_hw, _hh, mid_hdr_rgba) = render_titlebar_rgba(&TitleBarParams {
        one_size: false,
        width: mid_w_u32,
        height: HEADER_BAR_HEIGHT as u32,
        scale: 1.0,
        title: "Files — Documents",
        active: true,
        maximized: true,
        rounded: false,
        hovered: TitleBarButton::None,
        pressed: TitleBarButton::None,
        dark: true,
        accent_rgb: [0x38, 0x8B, 0xFD],
    })
    .expect("render mid headerbar");
    let mid_hdr_canvas = RgbaCanvas::from_rgba(mid_w_u32, HEADER_BAR_HEIGHT as u32, mid_hdr_rgba);
    let mid_hdr_rect = Rectangle::new(mid_rect.loc, Size::from((mid_rect.size.w, hh)));
    composite_scaled_rect(&mut max_frame, &mid_hdr_canvas, mid_hdr_rect, 0.0, 1.0, false);
    // Re-apply smooth outer rounded clip on the composite before old snapshot dissolves on top.
    composite_scaled_rect(
        &mut max_frame,
        &float_win,
        mid_rect,
        mid_radius,
        cf.old_alpha,
        false,
    );
    let max_path = out_dir.join("maximize-50.png");
    write_png(&max_path, &max_frame);
    assert!(fs::metadata(&max_path).unwrap().len() > 10_000);
    assert_ne!(max_frame.data, desktop_bg.data);
}

/// Any window as a small picture in a corner: it flies there and back without a jump, is moved by
/// hand, stays above a fullscreen program, and its program gets none of the input meanwhile.
#[test]
fn a_window_becomes_a_picture_in_a_corner() {
    use favor_comp::wm::{pip::PipPart, WindowLayer};
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    let mut clients = Vec::new();
    let mut ids = Vec::new();
    for (app, w, hh) in [("work", 900, 520), ("film", 800, 450)] {
        let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
        c.create_and_map(app, app, w, hh, &mut h.event_loop, &mut h.state);
        ids.push(h.state.wm.active_window_id.expect("focused"));
        clients.push(c);
    }
    let (work, film) = (ids[0], ids[1]);
    let mut hand = Hand { mouse: true, t: h.state.clock.now().into() };
    hand.rest(&mut h, 60, |_| {});
    let area = h.state.work_area_for_output(&h.output);
    let before = h.state.wm.window_by_id(film).unwrap().frame_rect();
    let had_bar = h.state.wm.window_by_id(film).unwrap().window.is_ssd();
    let vis = |s: &FavorState<HeadlessBackend>| s.wm_window_transform(s.wm.window_by_id(film).unwrap()).rect;

    // Nothing moves further in one frame than a window at full speed does.
    let mut last = vis(&h.state);
    let mut smooth = |s: &FavorState<HeadlessBackend>| {
        let r = vis(s);
        let step = (r.loc.x - last.loc.x).abs().max((r.loc.y - last.loc.y).abs()).max((r.size.w - last.size.w).abs());
        assert!(step < 130.0, "a jump of {step}: {last:?} -> {r:?}");
        last = r;
    };
    h.state.wm_make_pip(film);
    hand.rest(&mut h, 90, &mut smooth);
    let small = h.state.wm.window_by_id(film).unwrap().frame_rect();
    assert_eq!(vis(&h.state), small.to_f64());
    assert!(small.size.w < 360 && area.contains_rect(small), "{small:?}");
    assert!((area.loc.x + area.size.w - small.loc.x - small.size.w) == 16 && (area.loc.y + area.size.h - small.loc.y - small.size.h) == 16);
    assert!((f64::from(small.size.w) / f64::from(small.size.h) - 800.0 / 450.0).abs() < 0.03, "the film alone, without its title bar: {small:?}");
    assert_eq!(h.state.wm.active_window_id, Some(work), "the keyboard goes on to the window below");
    assert!(h.state.wm.is_sticky(film) && h.state.wm.layer_of(film) == WindowLayer::Above && calm(&h));
    look(&mut h, "pip");

    // Under the pointer it shows its buttons; the program hears nothing.
    let middle = |r: Rectangle<i32, Logical>| (f64::from(r.loc.x + r.size.w / 2), f64::from(r.loc.y + r.size.h / 2));
    let (x, y) = middle(small);
    hand.send(&mut h, x, y, 1);
    h.pump();
    hand.rest(&mut h, 30, |_| {});
    let pip = |h: &TestHarness| h.state.wm.window_by_id(film).unwrap().pip.as_ref().map(|p| (p.shown.value(), p.over));
    assert_eq!(pip(&h), Some((1.0, Some(PipPart::Back))));
    assert!(matches!(h.state.surface_under((x, y).into()), Some((favor_comp::focus::PointerFocusTarget::Ssd(_), _))));
    look(&mut h, "pip-buttons");

    // Carried to another corner, it settles there.
    let (x, y) = (f64::from(small.loc.x + 24), f64::from(small.loc.y + small.size.h - 24));
    hand.send(&mut h, x, y, 1);
    hand.send(&mut h, x, y, 0);
    h.pump();
    assert!(h.state.pointer.is_grabbed());
    for i in 1..=20 {
        hand.send(&mut h, x - f64::from(i) * 30.0, y - f64::from(i) * 22.0, 1);
        hand.rest(&mut h, 1, |_| {});
    }
    assert_eq!(h.state.wm.snap_preview.zone, None, "a picture does not tile");
    std::thread::sleep(Duration::from_millis(100));
    hand.send(&mut h, x - 600.0, y - 440.0, 2);
    h.pump();
    hand.rest(&mut h, 90, |_| {});
    let there = h.state.wm.window_by_id(film).unwrap().frame_rect();
    assert_eq!(there.loc, Point::from((area.loc.x + 16, area.loc.y + 16)));
    assert_eq!(h.state.wm.active_window_id, Some(work));

    h.state.wm_toggle_pip();
    hand.rest(&mut h, 90, |_| {});
    let back = h.state.wm.window_by_id(film).unwrap();
    assert_eq!((back.frame_rect(), back.window.is_ssd(), back.layer, back.sticky), (before, had_bar, WindowLayer::Normal, false));
    assert!(back.pip.is_none() && h.state.wm.active_window_id == Some(film) && calm(&h));

    // Over a fullscreen program: that one stays fullscreen, the picture is seen and touched.
    h.state.wm_make_pip(film);
    hand.rest(&mut h, 90, |_| {});
    let full = h.state.wm.window_by_id(work).unwrap().window.clone();
    let out = h.output.clone();
    h.state.wm_place_fullscreen(&full, &out);
    clients[0].commit_buffer(OUTPUT_W, OUTPUT_H, &mut h.event_loop, &mut h.state);
    assert_eq!(h.state.active_fullscreen_on_output(&out), Some(full.clone()));
    let small = h.state.wm.window_by_id(film).unwrap().frame_rect();
    let (x, y) = middle(small);
    assert!(matches!(h.state.surface_under((x, y).into()), Some((favor_comp::focus::PointerFocusTarget::Ssd(_), _))));
    assert!(matches!(h.state.surface_under((200.0, 300.0).into()), Some((favor_comp::focus::PointerFocusTarget::WlSurface(_), _))));
    look(&mut h, "pip-over-fullscreen");

    // "Back" on it: a window again, in use.
    hand.send(&mut h, x, y, 1);
    hand.send(&mut h, x, y, 0);
    h.pump();
    hand.send(&mut h, x, y, 2);
    h.pump();
    hand.rest(&mut h, 90, |_| {});
    assert_eq!(h.state.wm.active_window_id, Some(film));
    assert!(pip(&h).is_none() && h.state.wm.window_by_id(film).unwrap().frame_rect() == before);

    // The fullscreen program itself becomes a picture and fills the screen again afterwards.
    let _ = h.state.wm_focus_window(work);
    h.state.wm_make_pip(work);
    hand.rest(&mut h, 90, |_| {});
    assert!(h.state.active_fullscreen_on_output(&out).is_none());
    let r = h.state.wm.window_by_id(work).unwrap().frame_rect();
    assert!(area.contains_rect(r) && r.size.w < 360, "{r:?}");
    let _ = h.state.wm_focus_window(work);
    hand.rest(&mut h, 90, |_| {});
    assert_eq!(h.state.active_fullscreen_on_output(&out), Some(full));
}

/// The same picture in touch mode, as on Android: at an edge at any height, its size by two taps
/// and two fingers, behind the edge and back, and closed over the circle at the bottom.
#[test]
fn a_finger_leads_the_picture() {
    let (mut h, _clients, ids) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let film = ids[2];
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 60, |_| {});
    let area = h.state.work_area_for_output(&h.output);
    h.state.wm_make_pip(film);
    hand.rest(&mut h, 90, |_| {});
    let rect = |h: &TestHarness| h.state.wm.window_by_id(film).unwrap().frame_rect();
    let shown = |h: &TestHarness| h.state.wm.window_by_id(film).unwrap().pip.as_ref().unwrap().shown.target() > 0.5;
    let middle = |r: Rectangle<i32, Logical>| (f64::from(r.loc.x + r.size.w / 2), f64::from(r.loc.y + r.size.h / 2));
    let first = rect(&h);
    let short = area.size.w.min(area.size.h) - 32;
    assert!((area.loc.x + area.size.w - first.loc.x - first.size.w, area.loc.y + area.size.h - first.loc.y - first.size.h) == (16, 16), "{first:?}");
    assert!(first.size.w > short * 4 / 10 && first.size.w < short * 7 / 10, "{first:?} of {short}");
    let tap = |h: &mut TestHarness, hand: &mut Hand, (x, y): (f64, f64)| {
        hand.send(h, x, y, 0);
        h.pump();
        hand.t += Duration::from_millis(40);
        hand.send(h, x, y, 2);
        h.pump();
    };
    // A tap shows the buttons once no second one follows.
    let at = middle(first);
    tap(&mut h, &mut hand, at);
    assert!(!shown(&h));
    std::thread::sleep(Duration::from_millis(330));
    h.pump();
    assert!(shown(&h));
    hand.rest(&mut h, 40, |_| {});
    look(&mut h, "pip-finger-buttons");
    // Beside the buttons: they go. Then two taps make it as large as it gets, and small again.
    hand.t += Duration::from_secs(1);
    let beside = (at.0 - f64::from(first.size.w) * 0.35, at.1);
    tap(&mut h, &mut hand, beside);
    assert!(!shown(&h));
    hand.rest(&mut h, 40, |_| {});
    for large in [true, false] {
        hand.t += Duration::from_secs(1);
        for _ in 0..2 {
            tap(&mut h, &mut hand, at);
            hand.t += Duration::from_millis(80);
        }
        hand.rest(&mut h, 90, |_| {});
        let now = rect(&h);
        assert_eq!((now.size.w > first.size.w + 40, now == first), (large, !large), "{now:?}");
        assert!(area.contains_rect(now) && !shown(&h));
    }
    std::thread::sleep(Duration::from_millis(330));
    h.pump();
    assert!(!shown(&h), "two taps are not one");

    // Carried to the left it stays at the height where it was let go; the circle came and went.
    let carry = |h: &mut TestHarness, hand: &mut Hand, from: (f64, f64), to: (f64, f64), hold: bool| {
        hand.send(h, from.0, from.1, 0);
        h.pump();
        for i in 1..=20 {
            let k = f64::from(i) / 20.0;
            hand.send(h, from.0 + (to.0 - from.0) * k, from.1 + (to.1 - from.1) * k, 1);
            hand.rest(h, 1, |_| {});
        }
        if hold {
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let up = (260.0, 240.0);
    carry(&mut h, &mut hand, at, up, true);
    hand.rest(&mut h, 40, |_| {});
    assert_eq!(h.state.wm.window_by_id(film).unwrap().pip.as_ref().unwrap().circle.value(), 1.0);
    look(&mut h, "pip-finger-drag");
    hand.send(&mut h, up.0, up.1, 2);
    h.pump();
    hand.rest(&mut h, 90, |_| {});
    let left = rect(&h);
    assert_eq!(left.loc.x, area.loc.x + 16);
    assert!((middle(left).1 - middle(first).1 - (up.1 - at.1)).abs() < 3.0, "{left:?}");
    assert!(calm(&h));

    // More than half over the edge: a strip is left; a tap brings it back.
    let from = (f64::from(left.loc.x + left.size.w - 30), middle(left).1);
    let out = (from.0 - f64::from(left.size.w) * 0.8, from.1);
    carry(&mut h, &mut hand, from, (out.0, out.1), true);
    hand.send(&mut h, out.0, out.1, 2);
    h.pump();
    hand.rest(&mut h, 90, |_| {});
    let hidden = rect(&h);
    assert_eq!(hidden.loc.x + hidden.size.w, 32, "{hidden:?}");
    look(&mut h, "pip-finger-hidden");
    hand.t += Duration::from_secs(1);
    tap(&mut h, &mut hand, (28.0, from.1));
    hand.rest(&mut h, 90, |_| {});
    assert_eq!(rect(&h), left);

    // Two fingers make it larger, and it goes on standing at its edge.
    hand.t += Duration::from_secs(1);
    let (x, y) = middle(left);
    hand.send_as(&mut h, 0, x - 40.0, y, 0);
    h.pump();
    hand.send_as(&mut h, 1, x + 40.0, y, 0);
    h.pump();
    for i in 1..=10 {
        hand.send_as(&mut h, 1, x + 40.0 + f64::from(i) * 2.0, y, 1);
        hand.rest(&mut h, 1, |_| {});
    }
    hand.send_as(&mut h, 1, x + 60.0, y, 2);
    hand.send_as(&mut h, 0, x - 40.0, y, 2);
    h.pump();
    hand.rest(&mut h, 90, |_| {});
    let larger = rect(&h);
    assert!((f64::from(larger.size.w) / f64::from(left.size.w) - 1.25).abs() < 0.03 && larger.loc.x == left.loc.x, "{larger:?}");

    // Into the circle: small in it, and let go it closes; this program does not, so it returns.
    let c = favor_comp::wm::pip::touch::circle_center(area);
    carry(&mut h, &mut hand, middle(larger), (c.x + 60.0, c.y - 30.0), true);
    hand.rest(&mut h, 60, |_| {});
    let caught = rect(&h);
    assert!(caught.size.w <= 82 && (middle(caught).0 - c.x).abs() < 2.0 && (middle(caught).1 - c.y).abs() < 2.0, "{caught:?}");
    look(&mut h, "pip-finger-circle");
    hand.send(&mut h, c.x + 60.0, c.y - 30.0, 2);
    h.pump();
    assert!(h.state.wm.window_by_id(film).is_none_or(|w| w.pending_close_snapshot), "it is asked to close");
    hand.rest(&mut h, 60, |_| {});
    std::thread::sleep(Duration::from_millis(1050));
    h.pump();
    hand.rest(&mut h, 90, |_| {});
    if h.state.wm.window_by_id(film).is_some() {
        assert_eq!(rect(&h).size, larger.size);
        assert!(calm(&h));
    }
}

/// The keyboard lies over the sheet of programs: a finger on its keys types, the sheet under them
/// is neither pulled nor pressed.
#[test]
fn keys_over_the_sheet_are_the_keyboards() {
    let (mut h, _clients, _ids) = tablet_with_three_windows();
    let _k = keyboard_client(&mut h);
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 120, |_| {});
    h.state.open_overview(1);
    hand.rest(&mut h, 120, |_| {});
    assert!(h.state.builtin_shell.is_sheet());
    h.state.osk_call(Some(true));
    h.state.osk_update();
    hand.rest(&mut h, 60, |_| {});
    assert!(h.state.osk.is_shown());
    let keys = |s: &FavorState<HeadlessBackend>| match s.surface_under((640.0, 700.0).into()) {
        Some((favor_comp::focus::PointerFocusTarget::WlSurface(s), _)) => favor_comp::render::is_own_osk(&s),
        _ => false,
    };
    assert!(keys(&h.state));
    let progress = h.state.builtin_shell.overview_progress();
    hand.swipe(&mut h, (640.0, 560.0), &[(640.0, 760.0, 120)], true, |s| {
        assert_eq!(s.builtin_shell.overview_progress(), progress);
    });
    hand.rest(&mut h, 60, |_| {});
    assert!(h.state.builtin_shell.is_sheet() && h.state.builtin_shell.is_overview_open());
    // Above the keys it is the sheet's again.
    hand.swipe(&mut h, (640.0, 150.0), &[(640.0, 480.0, 120)], true, |_| {});
    hand.rest(&mut h, 80, |_| {});
    assert!(!h.state.builtin_shell.is_overview_visible());
}

/// The on-screen keyboard as on a phone: a finger on a text field brings it up, the window rises
/// just enough, leaving the field takes it away.
#[test]
fn the_keyboard_comes_to_the_text_field() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    h.state.wm.settings.desktop.tablet_mode = true;
    h.state.on_shell_settings_changed();
    let work = h.state.work_area_for_output(&h.output);
    let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
    let (ti_mgr, seat) = (c.bind_global("zwp_text_input_manager_v3", 1), c.bind_global("wl_seat", 5));
    let input = c.alloc_id();
    write_wl_msg(&mut c.sock, ti_mgr, 1, &[input, seat]);
    c.create_and_map("chat", "chat", 700, 420, &mut h.event_loop, &mut h.state);
    c.commit_buffer(work.size.w, work.size.h, &mut h.event_loop, &mut h.state);
    let id = h.state.wm.active_window_id.unwrap();

    let _k = keyboard_client(&mut h);

    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 60, |_| {});
    let win = |s: &FavorState<HeadlessBackend>| s.wm_window_transform(s.wm.window_by_id(id).unwrap()).rect.loc.y;
    let rest = win(&h.state);
    let bottom = Point::from((640.0, 780.0));
    let on_keys = |h: &TestHarness| match h.state.surface_under(bottom) {
        Some((favor_comp::focus::PointerFocusTarget::WlSurface(s), _)) => favor_comp::render::is_own_osk(&s),
        _ => false,
    };
    assert!(!h.state.osk.is_shown() && !on_keys(&h) && calm(&h), "put away it is not in the way");
    look(&mut h, "osk-away");

    // A text field that has the keys by itself, as in a window that has just opened: nothing.
    let field = |c: &mut TestClient, h: &mut TestHarness, y: i32| {
        write_wl_msg(&mut c.sock, input, 1, &[]);
        write_wl_msg(&mut c.sock, input, 6, &[100, y as u32, 1, 20]);
        write_wl_msg(&mut c.sock, input, 7, &[]);
        c.roundtrip(&mut h.event_loop, &mut h.state);
        h.state.osk_update();
    };
    field(&mut c, &mut h, 560);
    assert!(!h.state.osk.is_shown());

    // Touched: it comes, and the window goes up with it, without a jump.
    let y = f64::from(work.loc.y) + 570.0;
    hand.send(&mut h, 200.0, y, 0);
    hand.send(&mut h, 200.0, y, 2);
    h.state.osk_update();
    assert!(h.state.osk.is_shown());
    let mut last = rest;
    hand.rest(&mut h, 60, |s| {
        let now = win(s);
        assert!(now <= last + 0.5 && last - now < 40.0, "{last} -> {now}");
        last = now;
    });
    let caret = win(&h.state) + 580.0;
    assert!((OUTPUT_H - 300) as f64 - caret >= 27.0, "the cursor at {caret} is in sight");
    assert!(on_keys(&h) && calm(&h));
    assert_eq!(h.state.wm.active_window_id, Some(id));
    // What is touched is what is seen.
    let (_, at) = h.state.surface_under((200.0, 300.0).into()).unwrap();
    assert_eq!(at.y, win(&h.state));
    look(&mut h, "osk");

    // A field at the top needs no room.
    field(&mut c, &mut h, 40);
    hand.rest(&mut h, 60, |_| {});
    assert!((win(&h.state) - rest).abs() < 0.01 && h.state.osk.is_shown());

    // "Back" puts it away before anything else.
    hand.swipe(&mut h, (2.0, 300.0), &[(90.0, 300.0, 120)], true, |_| {});
    h.state.osk_update();
    hand.rest(&mut h, 60, |_| {});
    assert!(!h.state.osk.is_shown() && !on_keys(&h) && calm(&h));

    // Touched again it is back; it leaves with the field.
    hand.send(&mut h, 200.0, f64::from(work.loc.y) + 50.0, 0);
    hand.send(&mut h, 200.0, f64::from(work.loc.y) + 50.0, 2);
    h.state.osk_update();
    assert!(h.state.osk.is_shown());
    write_wl_msg(&mut c.sock, input, 2, &[]);
    write_wl_msg(&mut c.sock, input, 7, &[]);
    c.roundtrip(&mut h.event_loop, &mut h.state);
    h.state.osk_update();
    assert!(!h.state.osk.is_shown());
    hand.rest(&mut h, 60, |_| {});

    // The one that stays takes its place from the windows.
    h.state.wm.settings.accessibility.screen_keyboard = true;
    h.state.sync_screen_keyboard();
    let less = h.state.work_area_for_output(&h.output);
    assert_eq!(less.loc.y + less.size.h, OUTPUT_H - 300);
    h.state.osk_call(Some(false));
    assert_eq!(h.state.work_area_for_output(&h.output), work);
}

/// A program of X11 or Wine never says where text is typed: its pointer does. And what the keys
/// type gets to fields of the shell and of programs, letters that no layout has as well.
#[test]
fn the_keyboard_comes_to_programs_that_say_nothing() {
    use smithay::input::{pointer::{CursorIcon, CursorImageStatus}, SeatHandler};
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    h.state.wm.settings.desktop.tablet_mode = true;
    h.state.on_shell_settings_changed();
    let work = h.state.work_area_for_output(&h.output);
    let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
    c.create_and_map("old", "old", 700, 420, &mut h.event_loop, &mut h.state);
    c.commit_buffer(work.size.w, work.size.h, &mut h.event_loop, &mut h.state);
    let id = h.state.wm.active_window_id.unwrap();
    let _k = keyboard_client(&mut h);
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 60, |_| {});

    let low = f64::from(work.loc.y) + 560.0;
    let tap = |hand: &mut Hand, h: &mut TestHarness, y: f64, over: CursorIcon| {
        let at = (300.0, y);
        hand.send(h, at.0, at.1, 0);
        hand.send(h, at.0, at.1, 2);
        h.state.osk_update();
        assert_eq!(h.state.pointer.current_location(), at.into(), "the program is asked with the pointer");
        let seat = h.state.seat.clone();
        h.state.cursor_image(&seat, CursorImageStatus::Named(over));
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(50));
            h.state.osk_update();
        }
    };
    tap(&mut hand, &mut h, low, CursorIcon::Pointer);
    assert!(!h.state.osk.is_shown(), "a button");
    tap(&mut hand, &mut h, low, CursorIcon::Text);
    assert!(h.state.osk.is_shown(), "a text field");
    hand.rest(&mut h, 60, |_| {});
    let win = h.state.wm_window_transform(h.state.wm.window_by_id(id).unwrap()).rect.loc.y;
    assert!(win + 560.0 < f64::from(OUTPUT_H - 300), "the field is in sight");
    tap(&mut hand, &mut h, 200.0, CursorIcon::Default);
    assert!(!h.state.osk.is_shown(), "it leaves with the field");

    // A slow program: the picture of the field is still there when something else is tapped.
    tap(&mut hand, &mut h, 200.0, CursorIcon::Text);
    assert!(h.state.osk.is_shown());
    hand.send(&mut h, 300.0, 260.0, 0);
    hand.send(&mut h, 300.0, 260.0, 2);
    for _ in 0..4 {
        h.state.osk_update();
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(h.state.osk.is_shown(), "nothing is known yet");
    let seat = h.state.seat.clone();
    h.state.cursor_image(&seat, CursorImageStatus::Named(CursorIcon::Pointer));
    h.state.osk_update();
    assert!(h.state.osk.is_shown(), "one picture between two others");
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(50));
        h.state.osk_update();
    }
    assert!(!h.state.osk.is_shown(), "it was a button after all");

    // The search of the overview.
    h.state.toggle_overview(1);
    hand.rest(&mut h, 60, |_| {});
    h.state.type_text("a");
    h.state.inject_chord(48, &[]);
    h.state.type_text("é");
    assert_eq!(h.state.builtin_shell.overview().unwrap().query(), "abé");
    // A word gives way to another, and only the letters that differ.
    h.state.osk_replace("abé", "abc", false);
    assert_eq!(h.state.builtin_shell.overview().unwrap().query(), "abc");
}

/// The search of the programs under a finger: a rest selects a word instead of opening a menu, the
/// handles and the toolbar lie over the programs, and what is copied is in the clipboard.
#[test]
fn a_finger_selects_text_in_the_search_of_programs() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    h.state.wm.settings.desktop.tablet_mode = true;
    h.state.on_shell_settings_changed();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    h.state.toggle_overview(1);
    hand.rest(&mut h, 90, |_| {});
    // The caret tells where the field is.
    h.state.type_text("a");
    hand.rest(&mut h, 10, |_| {});
    let caret = || favor_shell::platform::text_field().expect("the search has the keys").map(f64::from);
    let pass = |hand: &mut Hand, h: &mut TestHarness, ms: u64| {
        for _ in 0..ms / 25 {
            std::thread::sleep(Duration::from_millis(25));
            favor_shell::platform::update_timers_and_animations();
            hand.rest(h, 3, |_| {});
        }
    };
    let hold = |hand: &mut Hand, h: &mut TestHarness| {
        let [x, y, line] = caret();
        let at = (x - 6.0, y + line / 2.0);
        hand.send(h, at.0, at.1, 0);
        pass(hand, h, 550);
        hand.send(h, at.0, at.1, 2);
        pass(hand, h, 250);
        assert!(!h.state.builtin_shell.is_context_menu_open());
        at
    };
    let query = |h: &TestHarness| h.state.builtin_shell.overview().unwrap().query().to_string();
    h.state.type_text(" mail");
    hand.rest(&mut h, 10, |_| {});
    hold(&mut hand, &mut h);
    h.state.type_text("z");
    assert_eq!(query(&h), "a z", "the word was selected, and typing puts something in its place");

    // One word alone: Cut and Copy, side by side over it.
    for _ in 0..3 {
        h.state.inject_chord(14, &[]);
    }
    h.state.type_text("mail");
    pass(&mut hand, &mut h, 100);
    assert_eq!(query(&h), "mail");
    let [x, y, _] = caret();
    hold(&mut hand, &mut h);
    let bar = (x - 10.0, y - 8.0 - 24.0);
    hand.send(&mut h, bar.0, bar.1, 0);
    hand.send(&mut h, bar.0, bar.1, 2);
    pass(&mut hand, &mut h, 100);
    let copied = || h.state.clip_history.lock().unwrap().entries().first().map(|e| e.id);
    let copied = copied().and_then(|id| h.state.clip_history.lock().unwrap().content(id)).map(|(_, text)| text);
    assert_eq!(copied.as_deref(), Some(b"mail".as_slice()));

    // A finger that goes on from the search pulls the sheet, and the text stays as it was.
    let [x, y, line] = caret();
    hand.send(&mut h, x - 6.0, y + line / 2.0, 0);
    for i in 1..=30 {
        hand.t += Duration::from_millis(8);
        hand.send(&mut h, x - 6.0, y + line / 2.0 + f64::from(i) * 14.0, 1);
        hand.rest(&mut h, 1, |_| {});
    }
    hand.send(&mut h, x - 6.0, y + line / 2.0 + 420.0, 2);
    pass(&mut hand, &mut h, 500);
    assert!(!h.state.builtin_shell.is_overview_open(), "the sheet is pulled away");
    assert!(!favor_shell::platform::finger_is_on_text());
}

/// The on-screen keyboard itself: a layer surface at the bottom, 300 high.
fn keyboard_client(h: &mut TestHarness) -> TestClient {
    h.state.osk.adopt(std::process::id());
    let mut k = TestClient::connect(&mut h.event_loop, &mut h.state);
    let shell = k.bind_global("zwlr_layer_shell_v1", 4);
    let (surface, layer) = (k.alloc_id(), k.alloc_id());
    write_wl_msg(&mut k.sock, k.compositor_id, 0, &[surface]);
    let mut m = vec![layer, surface, 0, 3];
    m.extend(encode_wl_string("favor-osk"));
    write_wl_msg(&mut k.sock, shell, 0, &m);
    write_wl_msg(&mut k.sock, layer, 0, &[0, 300]);
    write_wl_msg(&mut k.sock, layer, 1, &[2 | 4 | 8]);
    write_wl_msg(&mut k.sock, layer, 2, &[(-1i32) as u32]);
    write_wl_msg(&mut k.sock, surface, 6, &[]);
    (k.surface_id, k.xdg_surface_id) = (surface, layer);
    k.roundtrip(&mut h.event_loop, &mut h.state);
    let serial = k.last_configure_serial.take().expect("layer configured");
    write_wl_msg(&mut k.sock, layer, 6, &[serial]);
    k.commit_buffer(OUTPUT_W, 300, &mut h.event_loop, &mut h.state);
    h.state.osk_update();
    k
}

/// The lock screen under a finger: it follows, falls back when let go early, and once open the
/// keyboard comes and the field stands above it.
#[test]
fn the_lock_screen_is_pulled_up() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    let root = h.state.wm.config_root().to_path_buf();
    std::fs::create_dir_all(root.join("system")).unwrap();
    let hash = favor_shell::lock::hash_password("1212");
    std::fs::write(root.join("system/favor-install.toml"), format!("user_name = \"Ann\"\npassword_hash = \"{hash}\"\n")).unwrap();
    h.state.wm.settings.desktop.tablet_mode = true;
    h.state.on_shell_settings_changed();
    let _k = keyboard_client(&mut h);
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    h.state.lock_builtin_session();
    hand.rest(&mut h, 90, |_| {});
    look(&mut h, "lock-rest");
    assert!(!h.state.osk.is_shown());

    // A little and back.
    hand.send(&mut h, 640.0, 760.0, 0);
    hand.send(&mut h, 640.0, 740.0, 1);
    hand.send(&mut h, 640.0, 722.0, 1);
    hand.send(&mut h, 640.0, 722.0, 2);
    h.state.osk_update();
    hand.rest(&mut h, 60, |_| {});
    assert!(!h.state.osk.is_shown());

    // All the way.
    hand.send(&mut h, 640.0, 760.0, 0);
    for i in 1..12 {
        hand.send(&mut h, 640.0, 760.0 - f64::from(i) * 12.0, 1);
        hand.rest(&mut h, 1, |_| {});
    }
    look(&mut h, "lock-pull");
    hand.send(&mut h, 640.0, 616.0, 2);
    h.state.osk_update();
    assert!(h.state.osk.is_shown(), "something to type with");
    hand.rest(&mut h, 90, |_| {});
    look(&mut h, "lock-open");

    // Down again: the clock, and the keyboard is gone.
    hand.swipe(&mut h, (640.0, 60.0), &[(640.0, 200.0, 160)], true, |_| {});
    h.state.osk_update();
    assert!(!h.state.osk.is_shown());
    hand.rest(&mut h, 90, |_| {});

    // A real keyboard needs none on the screen; the hide key goes back to the clock.
    hand.swipe(&mut h, (640.0, 760.0), &[(640.0, 600.0, 160)], true, |_| {});
    h.state.osk_update();
    assert!(h.state.osk.is_shown());
    h.state.osk_call(Some(false));
    assert!(!h.state.osk.is_shown() && h.state.is_session_locked());
}

/// Fingers on a touchpad do in tablet mode what one finger does at the edges.
#[test]
fn a_touchpad_does_the_gestures_of_tablet_mode() {
    let (mut h, _clients, ids) = tablet_with_three_windows();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 60, |_| {});
    fn pad(hand: &mut Hand, h: &mut TestHarness, fingers: u32, by: (f64, f64), rest: u32) {
        assert!(h.state.nav_pad_begin(fingers));
        for _ in 0..12 {
            hand.t += Duration::from_millis(8);
            h.state.nav_pad_motion((by.0 / 12.0, by.1 / 12.0).into(), hand.t.as_millis() as u32);
            h.state.advance_animations_for_output(hand.t, &h.output);
        }
        hand.rest(h, rest, |_| {});
        assert!(h.state.nav_pad_end(false, hand.t.as_millis() as u32));
        hand.rest(h, 90, |_| {});
    }
    let top = *ids.last().unwrap();
    assert_eq!(h.state.wm.active_window_id, Some(top));
    // Four sideways: the program before, and back again.
    pad(&mut hand, &mut h, 4, (170.0, 0.0), 0);
    let other = h.state.wm.active_window_id;
    assert!(other.is_some() && other != Some(top), "{other:?}");
    pad(&mut hand, &mut h, 4, (-170.0, 0.0), 0);
    assert_eq!(h.state.wm.active_window_id, Some(top));
    // Up and hold: the open programs; three sideways is "back".
    pad(&mut hand, &mut h, 3, (0.0, -120.0), 30);
    assert!(h.state.builtin_shell.is_overview_open());
    pad(&mut hand, &mut h, 3, (120.0, 0.0), 0);
    assert!(!h.state.builtin_shell.is_overview_open());
    // Up at once: the desktop.
    pad(&mut hand, &mut h, 3, (0.0, -160.0), 0);
    assert!(h.state.wm.windows.iter().all(|w| w.minimized));
    // Two fingers scroll, and outside the mode the desktop has its own swipes.
    assert!(!h.state.nav_pad_begin(2));
    h.state.wm.settings.desktop.tablet_mode = false;
    h.state.sync_tablet_mode();
    assert!(!h.state.nav_pad_begin(3));
}

/// The keyboard is taken off: a question, tablet mode, and back when the keyboard is there again.
#[test]
fn a_detached_keyboard_asks_for_tablet_mode() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    h.state.wm.settings.desktop.tablet_auto = favor_config::TabletAuto::Ask;
    let mut hand = Hand { mouse: true, t: h.state.clock.now().into() };
    h.state.posture_settled(false);
    h.state.posture_settled(true);
    hand.rest(&mut h, 60, |_| {});
    assert!(h.state.builtin_shell.is_banner_showing() && !h.state.wm.settings.desktop.tablet_mode);
    look(&mut h, "posture");
    // Back before it was answered: the question goes.
    h.state.posture_settled(false);
    hand.rest(&mut h, 90, |_| {});
    assert!(!h.state.builtin_shell.has_visible_banners());

    h.state.wm.settings.desktop.tablet_auto = favor_config::TabletAuto::Always;
    h.state.posture_settled(true);
    assert!(h.state.wm.settings.desktop.tablet_mode);
    h.state.posture_settled(false);
    assert!(!h.state.wm.settings.desktop.tablet_mode);
    // Turned on by hand it has nothing to do with the keyboard.
    h.state.set_tablet_mode(true);
    h.state.posture_settled(true);
    h.state.posture_settled(false);
    assert!(h.state.wm.settings.desktop.tablet_mode);
}

/// Touch mode at 20 percent: saving power is offered, once, and the charger takes the question away.
#[test]
fn saving_power_is_offered_when_little_charge_is_left() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    h.state.wm.settings.desktop.tablet_mode = true;
    h.state.on_shell_settings_changed();
    let root = h.state.wm.config_root().to_path_buf();
    let mut hand = Hand { mouse: true, t: h.state.clock.now().into() };
    let mut go = |h: &mut TestHarness, plugged: bool, left: u8| {
        h.state.battery_for_tests(plugged, left);
        hand.rest(h, 60, |_| {});
        h.state.builtin_shell.has_visible_banners()
    };
    // It begins by itself: no question (`isScheduledByPercentage`).
    assert!(!go(&mut h, false, 21) && !go(&mut h, false, 20));
    let c = favor_config::power_tuning::PowerTuningConfig { low_battery_saver: false, ..Default::default() };
    c.save(&root).unwrap();
    assert!(!go(&mut h, false, 21) && go(&mut h, false, 20));
    look(&mut h, "saver");
    assert!(!go(&mut h, true, 20));
}

/// A television is switched off and on: its windows return to it, a moved one stays.
#[test]
fn windows_return_with_their_monitor() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, false);
    let mut clients = Vec::new();
    let mut ids = Vec::new();
    for app in ["one", "two", "three"] {
        let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
        c.create_and_map(app, app, 700, 420, &mut h.event_loop, &mut h.state);
        ids.push(h.state.wm.active_window_id.expect("focused"));
        clients.push(c);
    }
    let main = h.state.space.outputs().next().cloned().unwrap();
    let width = h.state.space.output_geometry(&main).unwrap().size.w;
    let screen = |name: &str| {
        let o = Output::new(
            name.to_string(),
            PhysicalProperties { size: (600, 340).into(), subpixel: Subpixel::Unknown, make: "LG".into(), model: "TV".into() },
        );
        let mode = OutputMode { size: (1600, 900).into(), refresh: 60_000 };
        o.change_current_state(Some(mode), Some(Transform::Normal), None, None);
        o.set_preferred(mode);
        o
    };
    let tv = screen("HDMI-A-1");
    h.state.space.map_output(&tv, (width, 0));
    for id in &ids {
        h.state.wm_move_window_to_output(*id, &tv);
    }
    h.state.wm_snap_window(ids[1], SnapZone::Left).unwrap();
    let place = |h: &TestHarness, id: u64| {
        let w = h.state.wm.window_by_id(id).unwrap();
        (w.location, w.snap_state)
    };
    let before: Vec<_> = ids.iter().map(|i| place(&h, *i)).collect();
    assert!(before.iter().all(|(l, _)| l.x >= width), "{before:?}");

    let gone = |h: &mut TestHarness, tv: &Output| {
        let geo = h.state.space.output_geometry(tv).unwrap();
        h.state.wm_remember_screen(tv);
        h.state.space.unmap_output(tv);
        h.state.relayout_outputs();
        h.state.wm_relocate_windows_from_output(geo, &main);
        h.state.wm_note_shelter();
    };
    gone(&mut h, &tv);
    assert!(ids.iter().all(|i| place(&h, *i).0.x < width));
    assert_eq!(place(&h, ids[1]).1, WindowSnapState::Snapped(SnapZone::Left));
    // The person puts the third one elsewhere: it stays there.
    let mine = Point::from((37, 91));
    let w = h.state.wm.window_by_id_mut(ids[2]).unwrap();
    w.location = mine;
    let window = w.window.clone();
    h.state.space.map_element(window, mine, false);

    // Back on another connector, as after a dock.
    let tv = screen("HDMI-A-2");
    h.state.space.map_output(&tv, (width, 0));
    h.state.relayout_outputs();
    assert_eq!(place(&h, ids[0]), before[0]);
    assert_eq!(place(&h, ids[1]), before[1]);
    assert_eq!(place(&h, ids[2]).0, mine);
    // Nothing is left to return a second time.
    assert!(h.state.wm.windows.iter().all(|w| w.away.is_none()));
}

/// A second monitor of the same size, to the right of the first.
fn monitor_beside(h: &mut TestHarness) -> Output {
    let o = Output::new(
        "headless-2".to_string(),
        PhysicalProperties { size: (600, 340).into(), subpixel: Subpixel::Unknown, make: "LG".into(), model: "Beside".into() },
    );
    let mode = OutputMode { size: (OUTPUT_W, OUTPUT_H).into(), refresh: 60_000 };
    o.change_current_state(Some(mode), Some(Transform::Normal), None, Some((OUTPUT_W, 0).into()));
    o.set_preferred(mode);
    h.state.space.map_output(&o, (OUTPUT_W, 0));
    let known = h.state.display_state.outputs[0].clone();
    h.state.display_state.upsert(OutputInfo { name: o.name(), primary: false, position: (OUTPUT_W, 0), ..known });
    o
}

/// Which monitors `id` fills: never two of them.
fn filled(h: &TestHarness, id: u64) -> Vec<String> {
    let mut names: Vec<String> = h
        .state
        .space
        .outputs()
        .filter(|o| h.state.active_fullscreen_on_output(o).is_some_and(|w| w.id() == id))
        .map(|o| o.name())
        .collect();
    names.sort();
    names
}

/// A game that fills one monitor is carried to the other one: with the mouse, from the menu, by
/// the keys. It leaves the first monitor and comes back there from fullscreen to nothing.
#[test]
fn a_fullscreen_window_goes_to_another_monitor() {
    for animations in [false, true] {
        let mut h = TestHarness::new(animations, DockPosition::Bottom, false);
        let first = h.output.clone();
        let second = monitor_beside(&mut h);
        let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
        c.create_and_map("game", "game", 700, 420, &mut h.event_loop, &mut h.state);
        let id = h.state.wm.active_window_id.unwrap();
        let mut hand = Hand { mouse: true, t: h.state.clock.now().into() };
        hand.rest(&mut h, 60, |_| {});
        let before = h.state.wm.window_by_id(id).unwrap().frame_rect();

        // xdg_toplevel.set_fullscreen, on no monitor in particular.
        write_wl_msg(&mut c.sock, c.xdg_toplevel_id, 11, &[0]);
        c.roundtrip(&mut h.event_loop, &mut h.state);
        c.commit_buffer(OUTPUT_W, OUTPUT_H, &mut h.event_loop, &mut h.state);
        hand.rest(&mut h, 60, |_| {});
        assert_eq!(filled(&h, id), [first.name()]);

        // The menu of the window, the overview.
        h.state.wm_move_window_to_output(id, &second);
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(filled(&h, id), [second.name()], "it left the first one");
        let there = Rectangle::new((OUTPUT_W, 0).into(), (OUTPUT_W, OUTPUT_H).into());
        assert_eq!(h.state.wm.window_by_id(id).unwrap().frame_rect(), there);
        assert!(!matches!(h.state.surface_under((300.0, 300.0).into()), Some((favor_comp::focus::PointerFocusTarget::WlSurface(_), _))));

        // The keys: round to the first.
        h.state.wm_move_to_next_output(id);
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(filled(&h, id), [first.name()]);

        // Super and the mouse: it follows the pointer over the border, and back.
        let window = h.state.wm.window_by_id(id).unwrap().window.clone();
        hand.send(&mut h, 600.0, 300.0, 1);
        hand.send(&mut h, 600.0, 300.0, 0);
        h.state.start_compositor_move_grab(window, 0x110, smithay::utils::SERIAL_COUNTER.next_serial(), (600.0, 300.0).into());
        hand.send(&mut h, 640.0, 310.0, 1);
        assert_eq!(filled(&h, id), [first.name()], "it does not come loose on its monitor");
        hand.send(&mut h, f64::from(OUTPUT_W) + 40.0, 320.0, 1);
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(filled(&h, id), [second.name()]);
        hand.send(&mut h, f64::from(OUTPUT_W) + 40.0, 320.0, 2);
        assert!(!h.state.pointer.is_grabbed());

        // Out of fullscreen: a window of its size on the monitor it is on now.
        write_wl_msg(&mut c.sock, c.xdg_toplevel_id, 12, &[]);
        c.roundtrip(&mut h.event_loop, &mut h.state);
        c.commit_buffer(before.size.w, 420, &mut h.event_loop, &mut h.state);
        hand.rest(&mut h, 60, |_| {});
        assert!(filled(&h, id).is_empty());
        assert!(there.contains_rect(h.state.wm.window_by_id(id).unwrap().frame_rect()));

        // Its monitor goes: it fills the one that stays, and returns with its own.
        write_wl_msg(&mut c.sock, c.xdg_toplevel_id, 11, &[0]);
        c.roundtrip(&mut h.event_loop, &mut h.state);
        c.commit_buffer(OUTPUT_W, OUTPUT_H, &mut h.event_loop, &mut h.state);
        hand.rest(&mut h, 60, |_| {});
        assert_eq!(filled(&h, id), [second.name()]);
        h.state.wm_remember_screen(&second);
        h.state.space.unmap_output(&second);
        h.state.relayout_outputs();
        h.state.wm_relocate_windows_from_output(there, &first);
        h.state.wm_note_shelter();
        assert_eq!(filled(&h, id), [first.name()]);
        assert_eq!(h.state.wm.window_by_id(id).unwrap().location, Point::from((0, 0)));
        h.state.space.map_output(&second, (OUTPUT_W, 0));
        h.state.relayout_outputs();
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(filled(&h, id), [second.name()]);
        assert_eq!(h.state.wm.window_by_id(id).unwrap().frame_rect(), there);
    }
}

/// Two fullscreen programs on one monitor: the one under the other fills it again when the upper
/// one goes away.
#[test]
fn the_fullscreen_window_below_fills_the_monitor_again() {
    let mut h = TestHarness::new(false, DockPosition::Bottom, false);
    let second = monitor_beside(&mut h);
    let first = h.output.clone();
    let mut ids = Vec::new();
    let mut clients = Vec::new();
    for app in ["game", "film"] {
        let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
        c.create_and_map(app, app, 700, 420, &mut h.event_loop, &mut h.state);
        ids.push(h.state.wm.active_window_id.unwrap());
        write_wl_msg(&mut c.sock, c.xdg_toplevel_id, 11, &[0]);
        c.roundtrip(&mut h.event_loop, &mut h.state);
        c.commit_buffer(OUTPUT_W, OUTPUT_H, &mut h.event_loop, &mut h.state);
        clients.push(c);
    }
    assert_eq!((filled(&h, ids[0]).len(), filled(&h, ids[1])), (0, vec![first.name()]));
    h.state.wm_move_window_to_output(ids[1], &second);
    assert_eq!((filled(&h, ids[0]), filled(&h, ids[1])), (vec![first.name()], vec![second.name()]));
    h.state.wm_move_window_to_output(ids[0], &second);
    h.state.wm_focus_window(ids[0]).unwrap();
    assert_eq!((filled(&h, ids[0]), filled(&h, ids[1]).len()), (vec![second.name()], 0));
    h.state.wm_minimize_window(ids[0]).unwrap();
    assert_eq!(filled(&h, ids[1]), [second.name()]);
}

/// The arrow of an edge goes when the window under the resting pointer moves away from it.
#[test]
fn the_resize_arrow_goes_with_the_edge() {
    let mut h = TestHarness::new(false, DockPosition::Bottom, false);
    let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
    c.create_and_map("game", "Game", 600, 400, &mut h.event_loop, &mut h.state);
    let id = h.state.wm.active_window_id.unwrap();
    let r = h.state.wm.window_by_id(id).unwrap().frame_rect();
    let edge = Point::<f64, Logical>::from(((r.loc.x + r.size.w + 3) as f64, (r.loc.y + r.size.h / 2) as f64));
    let turn = |h: &mut TestHarness| {
        for _ in 0..4 {
            h.state.sync_x11_windows();
            h.event_loop.dispatch(Some(Duration::from_millis(1)), &mut h.state).unwrap();
        }
    };
    let pointer = h.state.pointer.clone();
    pointer.set_location(edge);
    h.state.refresh_pointer_focus();
    assert!(h.state.wm.cursor_override.is_some(), "at the edge");
    // The program grows by itself: the pointer is in the middle of it.
    c.commit_buffer(1000, 500, &mut h.event_loop, &mut h.state);
    turn(&mut h);
    assert!(h.state.wm.cursor_override.is_none(), "not at an edge any more");
}

/// A dialog of one size neither fills the screen nor half of it; the same window without that
/// limit does. What the program itself asks for is done.
#[test]
fn a_window_of_one_size_keeps_it() {
    let mut h = TestHarness::new(false, DockPosition::Bottom, false);
    let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
    c.create_and_map("dialog", "Welcome", 600, 400, &mut h.event_loop, &mut h.state);
    let id = h.state.wm.active_window_id.unwrap();
    let floating = h.state.wm.window_by_id(id).unwrap().frame_rect();
    let mut limit = |h: &mut TestHarness, w: u32, height: u32| {
        write_wl_msg(&mut c.sock, c.xdg_toplevel_id, 7, &[w, height]);
        write_wl_msg(&mut c.sock, c.xdg_toplevel_id, 8, &[w, height]);
        c.commit_buffer(600, 400, &mut h.event_loop, &mut h.state);
    };
    limit(&mut h, 600, 400);
    h.state.wm_maximize_window(id).unwrap();
    h.state.wm_toggle_maximize(id).unwrap();
    h.state.wm_snap_window(id, SnapZone::Left).unwrap();
    let w = h.state.wm.window_by_id(id).unwrap();
    assert_eq!((w.snap_state, w.frame_rect()), (WindowSnapState::Floating, floating));
    let edge = Point::from(((floating.loc.x + floating.size.w + 3) as f64, (floating.loc.y + 50) as f64));
    assert!(h.state.wm_resize_edge_under(edge).is_none(), "no edge to pull");
    limit(&mut h, 0, 0);
    assert!(h.state.wm_resize_edge_under(edge).is_some());
    h.state.wm_toggle_maximize(id).unwrap();
    assert_eq!(h.state.wm.window_by_id(id).unwrap().snap_state, WindowSnapState::Maximized);
}

/// The bottom edge of a window that lies under the dock is not pulled through the dock: the press
/// is the dock's. Beside the dock and above it the edges are where they were.
#[test]
fn an_edge_under_the_dock_is_not_pulled_through_it() {
    let mut h = TestHarness::new(false, DockPosition::Bottom, false);
    let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
    c.create_and_map("under", "Under", 900, 500, &mut h.event_loop, &mut h.state);
    let id = h.state.wm.active_window_id.unwrap();
    let panel = h.state.builtin_shell.dock().unwrap().glass_rect();
    let (mx, my) = (f64::from(panel.x + panel.w * 0.5), f64::from(panel.y + panel.h * 0.5));
    // Its bottom edge along the middle of the dock.
    let mut rect = h.state.wm.window_by_id(id).unwrap().frame_rect();
    rect.loc = Point::from((mx as i32 - rect.size.w / 2, my as i32 - rect.size.h));
    h.state.wm.window_by_id_mut(id).unwrap().location = rect.loc;
    let window = h.state.wm.window_by_id(id).unwrap().window.clone();
    h.state.space.map_element(window, rect.loc, false);
    let rect = h.state.wm.window_by_id(id).unwrap().frame_rect();
    assert_eq!(rect.loc.y + rect.size.h, my as i32);
    assert!(h.state.wm_resize_edge_under(Point::from((mx, my))).is_none(), "the dock lies there");
    assert!(h.state.wm_resize_edge_near(Point::from((mx, my)), 12).is_none(), "for a finger too");
    let side = Point::from((f64::from(rect.loc.x) - 2.0, f64::from(rect.loc.y + 60)));
    assert!(h.state.wm_resize_edge_under(side).is_some(), "its side is free");

    let mut hand = Hand { mouse: true, t: Duration::from_millis(1000) };
    for (x, y, what) in [(mx, my, 1), (mx, my, 0), (mx, my - 40.0, 1), (mx, my - 90.0, 1), (mx, my - 90.0, 2)] {
        hand.t += Duration::from_millis(30);
        hand.send(&mut h, x, y, what);
        h.pump();
    }
    assert_eq!(h.state.wm.window_by_id(id).unwrap().frame_rect(), rect, "the window was not pulled");
}

/// The clipboard between X11 programs and the desktop (WinBox): a program reads what was copied
/// while it was not in front, asks for several kinds in a row, and its picture can be pasted.
#[test]
fn the_clipboard_crosses_between_x11_and_the_desktop() {
    use smithay::{
        reexports::x11rb::{
            connection::Connection,
            protocol::{
                xfixes::{ConnectionExt as _, SelectionEventMask},
                xproto::{
                    AtomEnum, ConnectionExt, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent, WindowClass,
                    SELECTION_NOTIFY_EVENT,
                },
                Event,
            },
            rust_connection::RustConnection,
            wrapper::ConnectionExt as _,
        },
        wayland::selection::SelectionTarget,
    };
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc::{channel, TryRecvError};
    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!("no Xwayland here");
        return;
    }
    let mut h = TestHarness::new(false, DockPosition::Bottom, false);
    let _g = h.output.create_global::<FavorState<HeadlessBackend>>(&h.state.display_handle);
    h.state.start_xwayland();
    fn turn(h: &mut TestHarness, ms: u64) {
        let until = std::time::Instant::now() + Duration::from_millis(ms);
        while std::time::Instant::now() < until {
            h.event_loop.dispatch(Some(Duration::from_millis(2)), &mut h.state).unwrap();
            h.state.sync_x11_windows();
            h.state.display_handle.flush_clients().unwrap();
        }
    }
    for _ in 0..200 {
        turn(&mut h, 50);
        if h.state.xdisplay.is_some() {
            break;
        }
    }
    let display = format!(":{}", h.state.xdisplay.expect("XWayland is ready"));
    let picture: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
    let theirs = picture.clone();
    // The program: says its window, then every clipboard it heard of as the answers it got, and
    // owns the clipboard with a picture once told to.
    let (say, heard) = channel::<Result<u32, Vec<Option<String>>>>();
    let (order, orders) = channel::<()>();
    let program = std::thread::spawn(move || {
        let (conn, screen) = RustConnection::connect(Some(&display)).unwrap();
        let root = conn.setup().roots[screen].root;
        let atom = |n: &str| conn.intern_atom(false, n.as_bytes()).unwrap().reply().unwrap().atom;
        let (clipboard, targets, utf8, text, png, prop) =
            (atom("CLIPBOARD"), atom("TARGETS"), atom("UTF8_STRING"), atom("TEXT"), atom("image/png"), atom("PASTED"));
        conn.xfixes_query_version(5, 0).unwrap().reply().unwrap();
        let win = conn.generate_id().unwrap();
        conn.create_window(24, win, root, 0, 0, 400, 300, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().background_pixel(0x334455)).unwrap();
        conn.xfixes_select_selection_input(win, clipboard, SelectionEventMask::SET_SELECTION_OWNER).unwrap();
        conn.map_window(win).unwrap();
        conn.flush().unwrap();
        say.send(Ok(win)).unwrap();
        loop {
            match orders.try_recv() {
                Ok(()) => {
                    conn.set_selection_owner(win, clipboard, 0u32).unwrap();
                    conn.flush().unwrap();
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => return,
            }
            let Some(event) = conn.poll_for_event().unwrap() else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            match event {
                Event::XfixesSelectionNotify(n) if n.owner != win => {
                    // As Qt: kind after kind, each as soon as the one before is answered.
                    let mut got = Vec::new();
                    for kind in [targets, utf8, text, utf8] {
                        conn.convert_selection(win, clipboard, kind, prop, 0u32).unwrap();
                        conn.flush().unwrap();
                        let given = loop {
                            if let Event::SelectionNotify(n) = conn.wait_for_event().unwrap() {
                                break n.property != 0;
                            }
                        };
                        let value = conn.get_property(true, win, prop, AtomEnum::ANY, 0, 1 << 20).unwrap().reply().unwrap().value;
                        let value = if kind == targets { String::new() } else { String::from_utf8(value).unwrap() };
                        got.push(given.then_some(value));
                    }
                    say.send(Err(got)).unwrap();
                }
                Event::SelectionRequest(r) => {
                    if r.target == targets {
                        conn.change_property32(PropMode::REPLACE, r.requestor, r.property, AtomEnum::ATOM, &[targets, png]).unwrap();
                    } else {
                        conn.change_property8(PropMode::REPLACE, r.requestor, r.property, r.target, &theirs).unwrap();
                    }
                    let answer = SelectionNotifyEvent {
                        response_type: SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        time: r.time,
                        requestor: r.requestor,
                        selection: r.selection,
                        target: r.target,
                        property: r.property,
                    };
                    conn.send_event(false, r.requestor, EventMask::NO_EVENT, answer).unwrap();
                    conn.flush().unwrap();
                }
                _ => {}
            }
        }
    });
    let next = |h: &mut TestHarness| {
        for _ in 0..400 {
            if let Ok(said) = heard.try_recv() {
                return said;
            }
            turn(h, 25);
        }
        panic!("the program is silent");
    };
    let win = next(&mut h).unwrap();
    let mut id = None;
    for _ in 0..400 {
        id = h.state.wm.windows.iter().find(|w| w.window.0.x11_surface().is_some_and(|x| x.window_id() == win)).map(|w| w.id);
        if id.is_some() && h.state.wm.active_window_id == id {
            break;
        }
        turn(&mut h, 25);
    }
    let id = id.expect("the window was opened");
    let keyboard = h.state.seat.get_keyboard().unwrap();
    let all = |t: &str| vec![Some(String::new()), Some(t.to_string()), Some(t.to_string()), Some(t.to_string())];

    // In front: every question is answered.
    turn(&mut h, 200);
    h.state.copy_text_to_clipboard("one".into());
    assert_eq!(next(&mut h).unwrap_err(), all("one"));

    // Copied while it was behind: refused, then offered anew when it is in front again.
    keyboard.set_focus(&mut h.state, None, smithay::utils::SERIAL_COUNTER.next_serial());
    turn(&mut h, 100);
    h.state.copy_text_to_clipboard("two".into());
    assert_eq!(next(&mut h).unwrap_err(), vec![None; 4]);
    h.state.wm_focus_window(id).unwrap();
    assert_eq!(next(&mut h).unwrap_err(), all("two"));
    // Told once: nothing was refused since.
    keyboard.set_focus(&mut h.state, None, smithay::utils::SERIAL_COUNTER.next_serial());
    h.state.wm_focus_window(id).unwrap();
    turn(&mut h, 300);
    assert!(heard.try_recv().is_err());

    // Its picture goes out.
    order.send(()).unwrap();
    turn(&mut h, 500);
    let (mut ours, far) = UnixStream::pair().unwrap();
    ours.set_nonblocking(true).unwrap();
    far.set_nonblocking(true).unwrap();
    let handle = h.state.handle.clone();
    h.state.xwm.as_mut().unwrap().send_selection(SelectionTarget::Clipboard, "image/png".into(), far.into(), handle).expect("the picture is given");
    let mut got = Vec::new();
    for _ in 0..200 {
        turn(&mut h, 10);
        let mut part = [0; 8192];
        match ours.read(&mut part) {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(&part[..n]),
            Err(_) => {}
        }
    }
    assert!(got == picture, "{} bytes came", got.len());
    drop(order);
    program.join().unwrap();
}

/// A game of X11 (SDL, Wine) on a real X server: a window that goes fullscreen, is carried to
/// another monitor, asks for the first one itself and leaves fullscreen.
#[test]
fn an_x11_game_goes_to_another_monitor() {
    use smithay::reexports::x11rb::{
        connection::Connection,
        protocol::xproto::{
            AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask, PropMode, WindowClass,
        },
        rust_connection::RustConnection,
        wrapper::ConnectionExt as _,
    };
    if !Path::new("/usr/bin/Xwayland").exists() {
        eprintln!("no Xwayland here");
        return;
    }
    let mut h = TestHarness::new(false, DockPosition::Bottom, false);
    let first = h.output.clone();
    let second = monitor_beside(&mut h);
    let there = Rectangle::new((OUTPUT_W, 0).into(), (OUTPUT_W, OUTPUT_H).into());
    let _g = (first.create_global::<FavorState<HeadlessBackend>>(&h.state.display_handle), second.create_global::<FavorState<HeadlessBackend>>(&h.state.display_handle));
    h.state.start_xwayland();
    fn turn(h: &mut TestHarness, ms: u64) {
        let until = std::time::Instant::now() + Duration::from_millis(ms);
        while std::time::Instant::now() < until {
            h.event_loop.dispatch(Some(Duration::from_millis(2)), &mut h.state).unwrap();
            h.state.sync_x11_windows();
            h.state.display_handle.flush_clients().unwrap();
        }
    }
    for _ in 0..100 {
        turn(&mut h, 50);
        if h.state.xdisplay.is_some() {
            break;
        }
    }
    let display = format!(":{}", h.state.xdisplay.expect("XWayland is ready"));
    // The game lives on its own thread: its questions wait for the answers of the desktop.
    let on_x = |h: &mut TestHarness, what: Box<dyn FnOnce(&RustConnection, u32) -> u32 + Send>| {
        let display = display.clone();
        let t = std::thread::spawn(move || {
            let (conn, screen) = RustConnection::connect(Some(&display)).unwrap();
            let root = conn.setup().roots[screen].root;
            conn.set_close_down_mode(smithay::reexports::x11rb::protocol::xproto::CloseDown::RETAIN_PERMANENT).unwrap();
            let r = what(&conn, root);
            conn.sync().unwrap();
            r
        });
        while !t.is_finished() {
            turn(h, 5);
        }
        turn(h, 150);
        t.join().unwrap()
    };
    // Closed, and gone from the desktop: the X server gives its number to the next window.
    let close = |h: &mut TestHarness, win: u32| {
        on_x(h, Box::new(move |conn, _| {
            conn.destroy_window(win).unwrap();
            0
        }));
        for _ in 0..200 {
            if !h.state.wm.windows.iter().any(|w| w.window.0.x11_surface().is_some_and(|x| x.window_id() == win || !x.alive())) {
                return;
            }
            turn(h, 25);
        }
        panic!("the window was not closed");
    };
    // The window that has just been opened, once the desktop has it: a busy computer takes longer.
    let opened = |h: &mut TestHarness, win: u32| -> u64 {
        for _ in 0..600 {
            let of = |w: &favor_comp::shell::WindowElement| w.0.x11_surface().is_some_and(|x| x.window_id() == win);
            // It gets its place with its first picture.
            let id = h.state.wm.windows.iter().find(|w| of(&w.window) && (w.placed || w.snap_state == WindowSnapState::Maximized)).map(|w| w.id);
            if let Some(id) = id.filter(|id| h.state.wm.active_window_id == Some(*id)) {
                turn(h, 150);
                return id;
            }
            turn(h, 25);
        }
        panic!("the window was not opened");
    };
    // Games open on the main monitor: the X server knows which one that is.
    let main = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    for want in [first.name(), second.name()] {
        for o in &mut h.state.display_state.outputs {
            o.primary = o.name == want;
        }
        turn(&mut h, 600);
        let out = main.clone();
        on_x(&mut h, Box::new(move |conn, root| {
            use smithay::reexports::x11rb::protocol::randr::ConnectionExt as _;
            let primary = conn.randr_get_output_primary(root).unwrap().reply().unwrap().output;
            *out.lock().unwrap() = if primary == 0 {
                "none".into()
            } else {
                String::from_utf8(conn.randr_get_output_info(primary, 0).unwrap().reply().unwrap().name).unwrap()
            };
            0
        }));
        assert_eq!(*main.lock().unwrap(), want);
    }
    for o in &mut h.state.display_state.outputs {
        o.primary = o.name == first.name();
    }
    turn(&mut h, 600);
    // A program that opens maximized (Krita) goes to the middle when it is made smaller.
    let win = on_x(&mut h, Box::new(move |conn, root| {
        let win = conn.generate_id().unwrap();
        conn.create_window(24, win, root, 0, 0, 800, 500, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().background_pixel(0x334455)).unwrap();
        let atom = |n: &[u8]| conn.intern_atom(false, n).unwrap().reply().unwrap().atom;
        let max = [atom(b"_NET_WM_STATE_MAXIMIZED_VERT"), atom(b"_NET_WM_STATE_MAXIMIZED_HORZ")];
        conn.change_property32(PropMode::REPLACE, win, atom(b"_NET_WM_STATE"), AtomEnum::ATOM, &max).unwrap();
        conn.map_window(win).unwrap();
        win
    }));
    let id = opened(&mut h, win);
    assert_eq!(h.state.wm.window_by_id(id).unwrap().snap_state, WindowSnapState::Maximized);
    h.state.wm_restore_window(id).unwrap();
    turn(&mut h, 200);
    let r = h.state.wm.window_by_id(id).unwrap().frame_rect();
    let on = h.state.space.output_geometry(&h.state.wm_output_of_window(&h.state.wm.window_by_id(id).unwrap().window).unwrap()).unwrap();
    assert_eq!(r.loc.x - on.loc.x, (on.size.w - r.size.w) / 2, "in the middle: {r:?} on {on:?}");
    close(&mut h, win);
    // A place that a program names is kept on the monitor it is on, wherever the pointer is; a window
    // centred on both monitors together goes to the middle of one.
    let pointer = h.state.pointer.clone();
    for (x, y, want) in [(400, 200, Some((400, 200))), (OUTPUT_W + 100, 220, Some((OUTPUT_W + 100, 220))), (OUTPUT_W - 300, 200, None)] {
        for monitor in [0, 1] {
            pointer.set_location(Point::from((f64::from(OUTPUT_W * monitor + 50), 300.0)));
            let win = on_x(&mut h, Box::new(move |conn, root| {
                let win = conn.generate_id().unwrap();
                conn.create_window(24, win, root, x as i16, y as i16, 600, 400, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().background_pixel(0x334455)).unwrap();
                let motif = conn.intern_atom(false, b"_MOTIF_WM_HINTS").unwrap().reply().unwrap().atom;
                conn.change_property32(PropMode::REPLACE, win, motif, motif, &[2, 0, 0, 0, 0]).unwrap();
                conn.map_window(win).unwrap();
                win
            }));
            turn(&mut h, 150);
            let id = opened(&mut h, win);
            let r = h.state.wm.window_by_id(id).unwrap().frame_rect();
            match want {
                Some(at) => assert_eq!((r.loc.x, r.loc.y), at, "pointer on monitor {monitor}"),
                None => assert_eq!(r.loc.x, OUTPUT_W * monitor + (OUTPUT_W - r.size.w) / 2, "in the middle, pointer on monitor {monitor}"),
            }
            close(&mut h, win);
        }
    }
    pointer.set_location(Point::from((50.0, 300.0)));
    // A program without a shortcut: the dock shows the picture of its window, also a later one.
    let picture = |colour: u32| -> Box<dyn FnOnce(&RustConnection, u32) -> u32 + Send> {
        Box::new(move |conn, root| {
            let icon = conn.intern_atom(false, b"_NET_WM_ICON").unwrap().reply().unwrap().atom;
            let old = conn.query_tree(root).unwrap().reply().unwrap().children.into_iter().find_map(|w| {
                conn.query_tree(w).unwrap().reply().unwrap().children.into_iter().chain([w]).find(|w| {
                    conn.get_property(false, *w, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64).unwrap().reply().is_ok_and(|p| p.value.starts_with(b"nolink"))
                })
            });
            let win = old.unwrap_or_else(|| {
                let win = conn.generate_id().unwrap();
                conn.create_window(24, win, root, 0, 0, 600, 400, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().background_pixel(0x334455)).unwrap();
                conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"nolink.exe\0nolink.exe\0").unwrap();
                win
            });
            conn.change_property32(PropMode::REPLACE, win, icon, AtomEnum::CARDINAL, &[1, 1, 0xff000000, 2, 1, colour, colour]).unwrap();
            conn.map_window(win).unwrap();
            win
        })
    };
    let mut last = 0;
    for (colour, want) in [(0xff10_2030, [0x10, 0x20, 0x30, 0xff]), (0xff40_5060, [0x40, 0x50, 0x60, 0xff])] {
        last = on_x(&mut h, picture(colour));
        turn(&mut h, 150);
        h.state.sync_shell_wm_state();
        let shown = h.state.builtin_shell.dock().unwrap().icon_picture("nolink.exe").expect("in the dock").to_rgba8().unwrap();
        assert_eq!((shown.width(), &shown.as_bytes()[..4]), (2, &want[..]));
    }
    close(&mut h, last);
    // The X server hands clicks to the topmost window of its own stack: a window that is minimized
    // or on another workspace must not lie over the one on the screen there.
    let open = |h: &mut TestHarness| {
        let win = on_x(h, Box::new(move |conn, root| {
            let win = conn.generate_id().unwrap();
            conn.create_window(24, win, root, 0, 0, 600, 400, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().background_pixel(0x334455)).unwrap();
            conn.map_window(win).unwrap();
            win
        }));
        turn(h, 150);
        let id = opened(h, win);
        (win, id)
    };
    let topmost = |h: &mut TestHarness, wins: [u32; 2]| {
        on_x(h, Box::new(move |conn, root| {
            let above = conn.query_tree(root).unwrap().reply().unwrap().children;
            let place = |w: u32| {
                above.iter().position(|top| *top == w || conn.query_tree(*top).unwrap().reply().unwrap().children.contains(&w)).unwrap()
            };
            wins.into_iter().max_by_key(|w| place(*w)).unwrap()
        }))
    };
    let (game, game_id) = open(&mut h);
    let (chat, chat_id) = open(&mut h);
    assert_eq!(topmost(&mut h, [game, chat]), chat);
    h.state.wm_minimize_window(chat_id).unwrap();
    assert_eq!(topmost(&mut h, [game, chat]), game, "a minimized window lies over the game");
    h.state.wm_unminimize_window(chat_id).unwrap();
    h.state.wm_focus_window(chat_id).unwrap();
    assert_eq!(topmost(&mut h, [game, chat]), chat);
    let here = h.state.wm.workspaces.active();
    h.state.wm_move_window_to_workspace(chat_id, here + 1, false).unwrap();
    turn(&mut h, 150);
    assert_eq!(topmost(&mut h, [game, chat]), game, "a window of another workspace lies over the game");
    h.state.wm_move_window_to_workspace(chat_id, here, false).unwrap();
    // A game in fullscreen that calls itself topmost gives way to the window the user goes to, and
    // stays below it when it leaves fullscreen because of that.
    let ask = |h: &mut TestHarness, on: bool| {
        on_x(h, Box::new(move |conn, root| {
            use smithay::reexports::x11rb::protocol::xproto::ClientMessageEvent;
            let atom = |name: &str| conn.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom;
            for state in ["_NET_WM_STATE_FULLSCREEN", "_NET_WM_STATE_ABOVE"] {
                let event = ClientMessageEvent::new(32, game, atom("_NET_WM_STATE"), [u32::from(on), atom(state), 0, 1, 0]);
                conn.send_event(false, root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, event).unwrap();
            }
            game
        }));
        turn(h, 150);
    };
    h.state.wm_focus_window(game_id).unwrap();
    ask(&mut h, true);
    assert_eq!(topmost(&mut h, [game, chat]), game);
    let game_layer = h.state.wm.window_by_id(game_id).map(|w| (w.layer, w.fullscreen_on.is_some()));
    assert_eq!(game_layer, Some((favor_comp::wm::WindowLayer::Above, true)));
    h.state.wm_focus_window(chat_id).unwrap();
    assert_eq!(topmost(&mut h, [game, chat]), chat, "the game hides the window the user went to");
    ask(&mut h, false);
    assert_eq!(h.state.wm.window_by_id(game_id).map(|w| w.layer), Some(favor_comp::wm::WindowLayer::Normal));
    assert_eq!(topmost(&mut h, [game, chat]), chat, "a game that left fullscreen came over the window in use");
    h.state.wm_focus_window(game_id).unwrap();
    assert_eq!(topmost(&mut h, [game, chat]), game);
    // A mouse that does not move says nothing, whatever happens to the windows: the X server would
    // make an absolute device event of it, and a game on SDL keeps the kind of the first event it sees.
    let at = h.state.wm.window_by_id(game_id).unwrap().frame_rect();
    pointer.set_location((at.loc + Point::from((100, 100))).to_f64());
    h.state.refresh_pointer_focus();
    turn(&mut h, 150);
    let watcher = display.clone();
    let (ready, started) = std::sync::mpsc::channel();
    let watch = std::thread::spawn(move || {
        use x11rb::{connection::Connection, protocol::{xinput::{self, ConnectionExt}, Event}, rust_connection::RustConnection};
        let (conn, screen) = RustConnection::connect(Some(&watcher)).unwrap();
        conn.xinput_xi_query_version(2, 2).unwrap().reply().unwrap();
        let mask = xinput::EventMask { deviceid: 1, mask: vec![xinput::XIEventMask::RAW_MOTION] };
        conn.xinput_xi_select_events(conn.setup().roots[screen].root, &[mask]).unwrap();
        conn.sync().unwrap();
        ready.send(()).unwrap();
        let until = std::time::Instant::now() + Duration::from_millis(700);
        let mut said = 0;
        while std::time::Instant::now() < until {
            match conn.poll_for_event().unwrap() {
                Some(Event::XinputRawMotion(_)) => said += 1,
                _ => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        said
    });
    while started.try_recv().is_err() {
        turn(&mut h, 5);
    }
    for _ in 0..3 {
        h.state.refresh_pointer_focus();
        turn(&mut h, 20);
    }
    while !watch.is_finished() {
        turn(&mut h, 5);
    }
    assert_eq!(watch.join().unwrap(), 0, "a still mouse moved for the X server");
    // A mouse that only knows places (a remote desktop, a virtual machine) is a relative one for the
    // X server too, and turns the view of a game that holds the pointer.
    let output = h.state.output_geometry_for_window(&h.state.wm.window_by_id(game_id).unwrap().window);
    let to = |h: &mut TestHarness, x: f64, y: f64| {
        h.state.inject_pointer_at(output.loc.to_f64() + Point::from((x, y)));
        turn(h, 15);
    };
    let centre = output.size.downscale(2);
    let (cx, cy) = (f64::from(centre.w), f64::from(centre.h));
    for step in 0..4 {
        to(&mut h, cx - 40.0 + 10.0 * f64::from(step), cy);
    }
    to(&mut h, cx, cy);
    let watcher = display.clone();
    let (ready, started) = std::sync::mpsc::channel();
    let (done, finish) = std::sync::mpsc::channel::<()>();
    let watch = std::thread::spawn(move || {
        use x11rb::{
            connection::Connection,
            protocol::{
                xinput::{self, ConnectionExt as _, DeviceClassData},
                xproto::{ConnectionExt as _, EventMask, GrabMode},
                Event,
            },
            rust_connection::RustConnection,
        };
        let (conn, screen) = RustConnection::connect(Some(&watcher)).unwrap();
        let root = conn.setup().roots[screen].root;
        conn.xinput_xi_query_version(2, 2).unwrap().reply().unwrap();
        let mask = xinput::EventMask { deviceid: 1, mask: vec![xinput::XIEventMask::RAW_MOTION] };
        conn.xinput_xi_select_events(root, &[mask]).unwrap();
        // The way of SDL and of Wine: a grab, no arrow, the pointer put back into the middle.
        let (pixmap, cursor) = (conn.generate_id().unwrap(), conn.generate_id().unwrap());
        conn.create_pixmap(1, pixmap, root, 1, 1).unwrap();
        let gc = conn.generate_id().unwrap();
        conn.create_gc(gc, pixmap, &Default::default()).unwrap();
        conn.poly_fill_rectangle(pixmap, gc, &[x11rb::protocol::xproto::Rectangle { x: 0, y: 0, width: 1, height: 1 }]).unwrap();
        conn.create_cursor(cursor, pixmap, pixmap, 0, 0, 0, 0, 0, 0, 0, 0).unwrap();
        conn.grab_pointer(true, game, EventMask::POINTER_MOTION, GrabMode::ASYNC, GrabMode::ASYNC, game, cursor, 0u32).unwrap().reply().unwrap();
        conn.warp_pointer(0u32, game, 0, 0, 0, 0, cx as i16, cy as i16).unwrap();
        conn.sync().unwrap();
        ready.send(()).unwrap();
        // The X server tells the holder of the grab twice, with the same time.
        let (mut turned, mut told) = (0.0, None);
        while finish.try_recv().is_err() {
            match conn.poll_for_event().unwrap() {
                Some(Event::XinputRawMotion(e)) if told != Some(e.time) => {
                    told = Some(e.time);
                    turned += e.axisvalues_raw.first().map_or(0.0, |v| f64::from(v.integral));
                }
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        let mouse = conn.xinput_xi_query_device(2u16).unwrap().reply().unwrap();
        let relative = mouse.infos[0].classes.iter().all(|c| match &c.data {
            DeviceClassData::Valuator(v) if v.number < 2 => v.mode == xinput::ValuatorMode::RELATIVE,
            _ => true,
        });
        (turned, relative)
    });
    while started.try_recv().is_err() {
        turn(&mut h, 5);
    }
    turn(&mut h, 200);
    let held_at = pointer.current_location();
    for step in 1..=10 {
        to(&mut h, cx + 20.0 * f64::from(step), cy);
    }
    turn(&mut h, 60);
    assert_eq!(pointer.current_location(), held_at, "a held pointer went away");
    done.send(()).unwrap();
    while !watch.is_finished() {
        turn(&mut h, 5);
    }
    assert_eq!(watch.join().unwrap(), (200.0, true), "how far the held mouse turned, and whether it is a relative one");
    // A game on each monitor. The keyboard goes to the game on the other one: the pointer goes with
    // it, else the game that holds the mouse gets none and a click lands in the game left behind.
    ask(&mut h, true);
    h.state.wm_focus_window(chat_id).unwrap();
    h.state.wm_move_to_next_output(chat_id);
    turn(&mut h, 150);
    let of = |h: &TestHarness, id: u64| h.state.output_geometry_for_window(&h.state.wm.window_by_id(id).unwrap().window);
    let (game_on, chat_on) = (of(&h, game_id), of(&h, chat_id));
    assert_ne!(game_on, chat_on);
    let at_chat = (chat_on.loc + chat_on.size.downscale(2).to_point()).to_f64();
    pointer.set_location(at_chat);
    h.state.refresh_pointer_focus();
    h.state.open_or_step_window_switcher(false);
    h.state.confirm_window_switcher();
    turn(&mut h, 150);
    assert_eq!(h.state.wm.active_window_id, Some(game_id));
    assert!(game_on.to_f64().contains(pointer.current_location()), "the pointer stayed on the other monitor");
    // An ordinary window does not pull the pointer.
    h.state.open_or_step_window_switcher(false);
    h.state.confirm_window_switcher();
    assert_eq!(h.state.wm.active_window_id, Some(chat_id));
    assert!(game_on.to_f64().contains(pointer.current_location()));
    // The game holds the pointer while it is in use, not after the user has gone elsewhere.
    ask(&mut h, false);
    h.state.wm_focus_window(game_id).unwrap();
    let at = h.state.wm.window_by_id(game_id).unwrap().frame_rect();
    pointer.set_location((at.loc + Point::from((100, 100))).to_f64());
    h.state.refresh_pointer_focus();
    turn(&mut h, 150);
    let holder = display.clone();
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let hold = std::thread::spawn(move || {
        let (conn, _) = RustConnection::connect(Some(&holder)).unwrap();
        use smithay::reexports::x11rb::protocol::xproto::{GrabMode, GrabStatus};
        let grab = conn.grab_pointer(true, game, EventMask::POINTER_MOTION, GrabMode::ASYNC, GrabMode::ASYNC, game, 0u32, 0u32);
        let status = grab.unwrap().reply().unwrap().status;
        wait.recv().unwrap();
        status == GrabStatus::SUCCESS
    });
    let held = |h: &TestHarness| {
        use smithay::wayland::{pointer_constraints::with_pointer_constraint, seat::WaylandFocus};
        let surface = h.state.pointer.current_focus().and_then(|f| f.wl_surface().map(|s| s.into_owned())).unwrap();
        let asked = with_pointer_constraint(&surface, &h.state.pointer, |c| c.is_some_and(|c| c.is_active()));
        (asked, h.state.may_hold_pointer(&surface))
    };
    turn(&mut h, 300);
    assert_eq!(held(&h), (true, true), "the game in use holds the pointer");
    h.state.wm_focus_window(chat_id).unwrap();
    turn(&mut h, 150);
    assert_eq!(held(&h), (false, false), "the game left behind keeps the pointer");
    h.state.wm_focus_window(game_id).unwrap();
    turn(&mut h, 150);
    assert!(held(&h).1, "the game may take the pointer again");
    done.send(()).unwrap();
    while !hold.is_finished() {
        turn(&mut h, 5);
    }
    assert!(hold.join().unwrap());
    for win in [game, chat] {
        close(&mut h, win);
    }
    turn(&mut h, 150);
    // No longer maximized: the program learns its size first, then that it is not maximized. Wine
    // takes the size at that moment for the ordinary one.
    let win = on_x(&mut h, Box::new(move |conn, root| {
        let win = conn.generate_id().unwrap();
        conn.create_window(24, win, root, 0, 0, 600, 400, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().background_pixel(0x334455)).unwrap();
        conn.map_window(win).unwrap();
        win
    }));
    turn(&mut h, 150);
    let id = opened(&mut h, win);
    h.state.wm_maximize_window(id).unwrap();
    turn(&mut h, 150);
    let watcher = display.clone();
    let (ready, started) = std::sync::mpsc::channel();
    let watch = std::thread::spawn(move || {
        use smithay::reexports::x11rb::protocol::{xproto::ChangeWindowAttributesAux, Event};
        let (conn, _) = RustConnection::connect(Some(&watcher)).unwrap();
        let state = conn.intern_atom(false, b"_NET_WM_STATE").unwrap().reply().unwrap().atom;
        let mask = EventMask::STRUCTURE_NOTIFY | EventMask::PROPERTY_CHANGE;
        conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().event_mask(mask)).unwrap();
        conn.sync().unwrap();
        ready.send(()).unwrap();
        let mut width = 0;
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < until {
            match conn.poll_for_event().unwrap() {
                Some(Event::ConfigureNotify(c)) => width = c.width,
                Some(Event::PropertyNotify(p)) if p.atom == state => return width,
                _ => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        panic!("the state did not change");
    });
    while started.try_recv().is_err() {
        turn(&mut h, 5);
    }
    h.state.wm_restore_window(id).unwrap();
    while !watch.is_finished() {
        turn(&mut h, 5);
    }
    assert_eq!(watch.join().unwrap(), 600, "the ordinary size is known before the state changes");
    close(&mut h, win);
    // Proton opens windows of one pixel while it starts: they take neither the keyboard nor a place
    // in the dock. Once such a window has a size (here a game of Steam), it is a window like others.
    let before = h.state.wm.active_window_id;
    let win = on_x(&mut h, Box::new(move |conn, root| {
        let win = conn.generate_id().unwrap();
        conn.create_window(24, win, root, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().background_pixel(0x334455)).unwrap();
        let game = conn.intern_atom(false, b"STEAM_GAME").unwrap().reply().unwrap().atom;
        conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"cs2\0cs2\0").unwrap();
        conn.change_property32(PropMode::REPLACE, win, game, AtomEnum::CARDINAL, &[730]).unwrap();
        conn.map_window(win).unwrap();
        win
    }));
    assert_eq!(h.state.wm.active_window_id, before);
    let shown = |h: &TestHarness| h.state.shell_window_summaries().iter().filter(|w| w.app_id == "steam_app_730").count();
    assert_eq!(shown(&h), 0);
    on_x(&mut h, Box::new(move |conn, _| {
        conn.configure_window(win, &ConfigureWindowAux::new().width(640).height(480)).unwrap();
        0
    }));
    assert_eq!(shown(&h), 1);
    assert_ne!(h.state.wm.active_window_id, before);
    close(&mut h, win);
    for frameless in [false, true] {
        let lost = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let count = lost.clone();
        let win = on_x(&mut h, Box::new(move |conn, root| {
            let win = conn.generate_id().unwrap();
            let size = if frameless { (OUTPUT_W as u16, OUTPUT_H as u16) } else { (800, 600) };
            conn.create_window(24, win, root, 0, 0, size.0, size.1, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new().background_pixel(0x334455).event_mask(EventMask::FOCUS_CHANGE)).unwrap();
            conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, b"cs2\0cs2\0").unwrap();
            if frameless {
                let motif = conn.intern_atom(false, b"_MOTIF_WM_HINTS").unwrap().reply().unwrap().atom;
                conn.change_property32(PropMode::REPLACE, win, motif, motif, &[2, 0, 0, 0, 0]).unwrap();
            }
            conn.map_window(win).unwrap();
            conn.flush().unwrap();
            let until = std::time::Instant::now() + Duration::from_millis(600);
            while std::time::Instant::now() < until {
                if let Some(smithay::reexports::x11rb::protocol::Event::FocusOut(_)) = conn.poll_for_event().unwrap() {
                    count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            win
        }));
        // On losing the focus a game minimizes itself.
        assert_eq!(lost.load(std::sync::atomic::Ordering::Relaxed), 0, "the new window keeps the focus");
        let id = h.state.wm.active_window_id.expect("the game is in use");
        let state = move |on: u32| -> Box<dyn FnOnce(&RustConnection, u32) -> u32 + Send> {
            Box::new(move |conn, root| {
                let atom = |n: &[u8]| conn.intern_atom(false, n).unwrap().reply().unwrap().atom;
                let (state, full) = (atom(b"_NET_WM_STATE"), atom(b"_NET_WM_STATE_FULLSCREEN"));
                let ev = ClientMessageEvent::new(32, win, state, [on, full, 0, 1, 0]);
                conn.send_event(false, root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev).unwrap();
                0
            })
        };
        let seen_by_x = |h: &mut TestHarness| {
            let r = std::sync::Arc::new(std::sync::Mutex::new((0, 0, 0, 0)));
            let out = r.clone();
            on_x(h, Box::new(move |conn, root| {
                let g = conn.get_geometry(win).unwrap().reply().unwrap();
                let at = conn.translate_coordinates(win, root, 0, 0).unwrap().reply().unwrap();
                *out.lock().unwrap() = (at.dst_x as i32, at.dst_y as i32, g.width as i32, g.height as i32);
                0
            }));
            let r = *r.lock().unwrap();
            r
        };
        if !frameless {
            on_x(&mut h, state(1));
        }
        assert_eq!(filled(&h, id), [first.name()], "frameless: {frameless}");
        let told = h.state.wm.window_by_id(id).unwrap().window.0.x11_surface().unwrap().is_fullscreen();
        assert_eq!(told, !frameless, "only a program that asked for fullscreen is told that it has it");
        h.state.wm_move_window_to_output(id, &second);
        turn(&mut h, 150);
        assert_eq!(filled(&h, id), [second.name()]);
        assert_eq!(seen_by_x(&mut h), (OUTPUT_W, 0, OUTPUT_W, OUTPUT_H), "the game knows where it is");
        assert_eq!(h.state.wm.window_by_id(id).unwrap().frame_rect(), there);

        // The overview borrows the keys: the game does not hear of it, or it would minimize itself.
        let has_focus = |h: &mut TestHarness| {
            on_x(h, Box::new(move |conn, _| u32::from(conn.get_input_focus().unwrap().reply().unwrap().focus == win))) == 1
        };
        assert!(has_focus(&mut h));
        h.state.open_overview(0);
        assert!(h.state.builtin_shell.is_overview_open());
        turn(&mut h, 50);
        assert!(has_focus(&mut h), "still with the game while the overview is open");
        assert!(h.state.active_fullscreen_on_output(&second).is_none(), "on every monitor the game gives way to the overview");
        assert!(h.state.builtin_shell.overview_on_side(id), "and lies there as a card");
        h.state.close_overview(true);
        assert!(has_focus(&mut h));
        assert_eq!(h.state.wm.active_window_id, Some(id));
        // From the overview to something that is no X11 window: now the focus is gone.
        h.state.open_overview(0);
        turn(&mut h, 50);
        let keyboard = h.state.seat.get_keyboard().unwrap();
        keyboard.set_focus(&mut h.state, None, smithay::utils::SERIAL_COUNTER.next_serial());
        turn(&mut h, 50);
        assert!(!has_focus(&mut h));
        h.state.close_overview(true);
        h.state.wm_focus_window(id).unwrap();
        turn(&mut h, 50);
        assert!(has_focus(&mut h));

        // Its own setting "monitor": it names the place.
        on_x(&mut h, Box::new(move |conn, _| {
            let to = ConfigureWindowAux::new().x(0).y(0).width(OUTPUT_W as u32).height(OUTPUT_H as u32);
            conn.configure_window(win, &to).unwrap();
            0
        }));
        assert_eq!(filled(&h, id), [first.name()]);
        assert_eq!(seen_by_x(&mut h), (0, 0, OUTPUT_W, OUTPUT_H));

        // Asked for once more, on the monitor it is on: nothing changes.
        on_x(&mut h, state(1));
        assert_eq!(filled(&h, id), [first.name()]);
        h.state.wm_move_window_to_output(id, &second);
        turn(&mut h, 150);
        on_x(&mut h, state(0));
        assert!(filled(&h, id).is_empty());
        let r = h.state.wm.window_by_id(id).unwrap().frame_rect();
        assert!(there.contains_rect(r), "a window on the second monitor: {r:?}");
        close(&mut h, win);
    }
}

/// Notifications under a finger do what they do on Android: thrown to either side they go, moved a
/// little they catch again, a banner goes up and away or down into the list.
#[test]
fn a_finger_throws_notifications_away_to_either_side() {
    use favor_comp::sys_monitor::NotifyClientEvent;
    let (mut h, _clients, _ids) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: Duration::from_secs(50) };
    let mut next = 0;
    let mut show = |h: &mut TestHarness, app: &str| {
        next += 1;
        let note = favor_shell::notify::NotifyNote {
            id: next,
            app: app.into(),
            summary: format!("Note {next}"),
            body: "Lunch at one?".into(),
            time: 1_765_090_800,
            urgency: 1,
            timeout_ms: -1,
            ..Default::default()
        };
        h.state.handle_notify_client_event(NotifyClientEvent::Show(note));
        next
    };
    // The panels run by the clock of the machine: so does this finger.
    let live = |h: &mut TestHarness, hand: &mut Hand, ms: u64| {
        for _ in 0..ms / 8 {
            std::thread::sleep(Duration::from_millis(8));
            hand.t += Duration::from_millis(8);
            h.state.shell_tick_animations_at(h.state.clock.now().into());
            h.state.advance_animations_for_output(hand.t, &h.output);
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            h.event_loop.dispatch(Some(Duration::ZERO), &mut h.state).expect("dispatch");
        }
    };
    let drag = |h: &mut TestHarness, hand: &mut Hand, from: (f64, f64), by: (f64, f64), ms: u64| {
        hand.send(h, from.0, from.1, 0);
        let n = ms / 8;
        for i in 1..=n {
            live(h, hand, 8);
            let k = i as f64 / n as f64;
            hand.send(h, from.0 + by.0 * k, from.1 + by.1 * k, 1);
        }
        hand.send(h, from.0 + by.0, from.1 + by.1, 2);
    };
    let banners = |h: &TestHarness| h.state.builtin_shell.banner_queue().visible().iter().map(|b| b.note.id).collect::<Vec<_>>();
    let listed = |h: &TestHarness, id: u32| h.state.builtin_shell.is_note_listed(id);
    let middle = |h: &TestHarness| {
        let r = h.state.builtin_shell.banner().unwrap().hit_rect();
        (f64::from(r.x + r.w / 2.0), f64::from(r.y + r.h.min(70.0) / 2.0))
    };

    // One banner at a time. A little aside: it comes back. A throw to the left: gone, and off the list.
    show(&mut h, "Mail");
    let id = show(&mut h, "Chat");
    assert_eq!(banners(&h), [id]);
    live(&mut h, &mut hand, 450);
    let at = middle(&h);
    drag(&mut h, &mut hand, at, (-50.0, 0.0), 400);
    live(&mut h, &mut hand, 300);
    assert_eq!(banners(&h), [id]);
    drag(&mut h, &mut hand, at, (-160.0, 4.0), 96);
    live(&mut h, &mut hand, 40);
    assert!(banners(&h).is_empty() && !listed(&h, id), "{:?} {}", banners(&h), listed(&h, id));
    live(&mut h, &mut hand, 600);

    // Up: away, but in the list, and its program is quiet for a while.
    let id = show(&mut h, "Chat");
    live(&mut h, &mut hand, 450);
    let at = middle(&h);
    drag(&mut h, &mut hand, at, (3.0, -50.0), 96);
    live(&mut h, &mut hand, 40);
    assert!(banners(&h).is_empty() && listed(&h, id));
    live(&mut h, &mut hand, 600);
    let quiet = show(&mut h, "Chat");
    assert!(banners(&h).is_empty() && listed(&h, quiet));

    // Down: the list comes after the finger.
    let id = show(&mut h, "Mail");
    live(&mut h, &mut hand, 450);
    let at = middle(&h);
    drag(&mut h, &mut hand, at, (3.0, 260.0), 240);
    live(&mut h, &mut hand, 700);
    assert!(h.state.builtin_shell.is_calendar_open() && banners(&h).is_empty() && listed(&h, id));

    // In the list: a slow short pull comes back, a throw to either side takes the card out.
    let r = h.state.builtin_shell.calendar().unwrap().panel_rect();
    let first = (f64::from(r.x) + 160.0, f64::from(r.y) + 110.0);
    look(&mut h, "notes-list");
    drag(&mut h, &mut hand, first, (60.0, 0.0), 480);
    live(&mut h, &mut hand, 400);
    assert!(listed(&h, id), "it caught again");
    drag(&mut h, &mut hand, first, (-150.0, 3.0), 96);
    live(&mut h, &mut hand, 40);
    look(&mut h, "notes-thrown");
    assert!(!listed(&h, id), "thrown to the left");
    live(&mut h, &mut hand, 700);
    // Pulled off slowly and let go of: it goes as well. Brought back to its place: it stays.
    drag(&mut h, &mut hand, first, (140.0, 0.0), 480);
    live(&mut h, &mut hand, 40);
    assert!(!listed(&h, quiet), "pulled off");
}

/// The volume of a touch device: an upright slider at the right edge that a finger moves. With a
/// mouse the indicator stays what it was.
#[test]
fn a_finger_moves_the_volume_at_the_edge() {
    use favor_shell::control::OsdKind;
    let (mut h, _clients, _ids) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: Duration::from_secs(50) };
    let mut live = |h: &mut TestHarness, ms: u64| {
        for _ in 0..ms / 8 {
            std::thread::sleep(Duration::from_millis(8));
            hand.t += Duration::from_millis(8);
            h.state.shell_tick_animations_at(h.state.clock.now().into());
            h.state.advance_animations_for_output(hand.t, &h.output);
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            h.event_loop.dispatch(Some(Duration::ZERO), &mut h.state).expect("dispatch");
        }
        hand.t
    };
    h.state.feeler.shakes = true;
    let osd = |h: &TestHarness| h.state.builtin_shell.osd().map(|o| (o.is_panel(), o.panel_rect())).unwrap();
    h.state.show_osd(OsdKind::Volume, 40.0, false);
    let t = live(&mut h, 400);
    let (panel, r) = osd(&h);
    assert!(panel && (r.x + r.w - 1268.0).abs() < 1.0 && (r.y + r.h / 2.0 - 400.0).abs() < 2.0, "{r:?}");
    look(&mut h, "volume-panel");

    // From the middle of the slider up to its end.
    let x = f64::from(r.x) + 20.0;
    let (middle, top) = (f64::from(r.y) + 58.0 + 127.0, f64::from(r.y) + 60.0);
    let finger = |t: Duration| Hand { mouse: false, t };
    finger(t).send(&mut h, x, middle, 0);
    let mut t = live(&mut h, 24);
    for i in 1..=20 {
        finger(t).send(&mut h, x, middle + (top - middle) * f64::from(i) / 20.0, 1);
        t = live(&mut h, 8);
        if i == 10 {
            let v = h.state.builtin_shell.system_status().volume;
            assert!((v - 75.0).abs() < 4.0, "{v}");
            look(&mut h, "volume-panel-held");
        }
    }
    finger(t).send(&mut h, x, top, 2);
    let t = live(&mut h, 40);
    assert!(h.state.builtin_shell.system_status().volume > 98.0);

    // The upper button opens the ring modes above it; the one picked is in use and they close.
    let button = (f64::from(r.x) + 30.0, f64::from(r.y) + 30.0);
    let mut tap = |h: &mut TestHarness, t: Duration, (x, y): (f64, f64)| {
        finger(t).send(h, x, y, 0);
        let t = live(h, 24);
        finger(t).send(h, x, y, 2);
        live(h, 700)
    };
    let t = tap(&mut h, t, button);
    look(&mut h, "volume-panel-rings");
    assert!((osd(&h).1.h - r.h - 104.0).abs() < 1.0, "room for two more: {:?}", osd(&h).1);
    let t = tap(&mut h, t, (button.0, button.1 - 52.0));
    assert_eq!(h.state.wm.settings.ring(), favor_config::Ring::Silent);
    assert_eq!(h.state.builtin_shell.system_status().ring, favor_config::Ring::Silent);
    assert!((osd(&h).1.h - r.h).abs() < 1.0, "closed again");
    look(&mut h, "volume-panel-silent");
    let t = tap(&mut h, t, button);
    let t = tap(&mut h, t, (button.0, button.1 - 52.0));
    assert_eq!(h.state.wm.settings.ring(), favor_config::Ring::Silent, "the one in use only closes it");
    // The lowest button opens the sheet with the output and the volumes; "back" closes it, and so
    // does a touch beside it.
    let t = tap(&mut h, t, (button.0, f64::from(r.y + r.h) - 30.0));
    assert!(h.state.builtin_shell.is_sound_sheet_open() && !h.state.builtin_shell.is_osd_visible());
    look(&mut h, "sound-sheet");
    h.state.nav_back_for_tests();
    assert!(!h.state.builtin_shell.is_sound_sheet_open());
    let t = tap(&mut h, t, (640.0, 600.0));
    h.state.open_sound_sheet();
    let t = tap(&mut h, t, (640.0, 780.0));
    assert!(h.state.builtin_shell.is_sound_sheet_open(), "on the sheet it stays");
    let t = tap(&mut h, t, (100.0, 200.0));
    assert!(!h.state.builtin_shell.is_sound_sheet_open());
    h.state.show_osd(OsdKind::Volume, 40.0, false);
    let _ = t;
    // Without tablet mode there is no button, and nothing is silent.
    h.state.wm.settings.desktop.tablet_mode = false;
    assert_eq!(h.state.wm.settings.ring(), favor_config::Ring::Sound);
    h.state.wm.settings.desktop.tablet_mode = true;
    // Three seconds after the last touch it goes.
    live(&mut h, 3300);
    assert!(!h.state.builtin_shell.is_osd_visible());

    // Brightness has no panel, and neither has the volume without tablet mode.
    h.state.show_osd(OsdKind::Brightness, 40.0, false);
    assert!(!osd(&h).0 && h.state.builtin_shell.is_osd_visible());
    h.state.wm.settings.desktop.tablet_mode = false;
    h.state.on_shell_settings_changed();
    live(&mut h, 600);
    h.state.show_osd(OsdKind::Volume, 40.0, false);
    assert!(!osd(&h).0 && h.state.builtin_shell.is_osd_visible());
}

/// The device is held another way and does not turn by itself: a button in the corner turns it.
#[test]
fn a_button_offers_to_turn_the_screen() {
    let (mut h, _clients, _ids) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let mut built_in = h.state.display_state.outputs[0].clone();
    built_in.name = "eDP-1".into();
    built_in.transform = "normal".into();
    built_in.enabled = true;
    h.state.display_state.outputs.push(built_in);
    let mut clock = Duration::from_secs(50);
    let mut live = |h: &mut TestHarness, ms: u64| {
        for _ in 0..ms / 8 {
            std::thread::sleep(Duration::from_millis(8));
            clock += Duration::from_millis(8);
            h.state.shell_tick_animations_at(h.state.clock.now().into());
            h.state.advance_animations_for_output(clock, &h.output);
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            h.event_loop.dispatch(Some(Duration::ZERO), &mut h.state).expect("dispatch");
        }
        clock
    };
    let offered = |h: &TestHarness| h.state.builtin_shell.osd().is_some_and(|o| o.is_turn());
    let held = |h: &mut TestHarness, edge: &str| {
        h.state.last_orientation = Some(edge.into());
        h.state.follow_orientation();
    };
    h.state.wm.settings.display.auto_rotate = Some(false);
    held(&mut h, "normal");
    assert!(!offered(&h));
    held(&mut h, "90");
    assert!(offered(&h));
    live(&mut h, 900);
    look(&mut h, "turn-button");
    // Back as it was: no need for it.
    held(&mut h, "normal");
    live(&mut h, 320);
    assert!(!offered(&h) && !h.state.builtin_shell.is_osd_visible());

    held(&mut h, "270");
    let t = live(&mut h, 400);
    let r = h.state.builtin_shell.osd().unwrap().panel_rect();
    let at = (f64::from(r.x + r.w / 2.0), f64::from(r.y + r.h / 2.0));
    assert!(at.0 < 100.0 && at.1 > 600.0, "the lower left corner: {r:?}");
    Hand { mouse: false, t }.send(&mut h, at.0, at.1, 0);
    let t = live(&mut h, 24);
    Hand { mouse: false, t }.send(&mut h, at.0, at.1, 2);
    live(&mut h, 64);
    let asked = h.state.rotation_transition.target_transform_for("eDP-1").map(str::to_string);
    let now = h.state.display_state.get("eDP-1").unwrap().transform.clone();
    assert!(asked.as_deref() == Some("270") || now == "270", "{asked:?} {now}");
    assert!(!offered(&h));
}

/// The chip above a card opens its menu; «Split the screen» lets the second program be chosen.
#[test]
fn the_chip_of_a_card_opens_its_menu() {
    use favor_comp::window_menu::WindowCommand;
    for mouse in [false, true] {
        let (mut h, _clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        h.state.open_overview(0);
        hand.rest(&mut h, 80, |_| {});
        let card = h.state.builtin_shell.overview_window_rect(ids[2]).unwrap();
        let chip = (f64::from(card.x + card.w / 2.0), f64::from(card.y) - 26.0);
        hand.swipe(&mut h, chip, &[(chip.0, chip.1, 60)], true, |_| {});
        hand.rest(&mut h, 60, |_| {});
        assert!(h.state.builtin_shell.is_context_menu_open(), "mouse {mouse}");
        assert!(h.state.builtin_shell.is_overview_visible());
        look(&mut h, "card-menu");
        h.state.close_context_menu();
        h.state.run_window_command(ids[1], &WindowCommand::Split);
        live_with(&mut h, &mut hand, 640);
        look(&mut h, "split-choose");
        // It waits at the right edge; the others are still to be chosen from.
        let rect = |h: &TestHarness, id| h.state.builtin_shell.overview_window_rect(id).unwrap();
        assert!(h.state.builtin_shell.is_overview_visible() && rect(&h, ids[1]).x > 1200.0, "{:?}", rect(&h, ids[1]));
        assert!(h.state.builtin_shell.overview_card_alpha(ids[1]) < 0.01);
        // "Back" puts it into the row again.
        h.state.nav_back_for_tests();
        live_with(&mut h, &mut hand, 900);
        assert!(h.state.builtin_shell.is_overview_visible() && rect(&h, ids[1]).x < 640.0);
        assert!(h.state.builtin_shell.overview_card_alpha(ids[1]) > 0.99);
        h.state.run_window_command(ids[1], &WindowCommand::Split);
        live_with(&mut h, &mut hand, 900);
        let other = rect(&h, ids[2]);
        let at = (f64::from(other.x + other.w / 2.0), f64::from(other.y + other.h / 2.0));
        hand.swipe(&mut h, at, &[(at.0, at.1, 40)], true, |_| {});
        live_with(&mut h, &mut hand, 900);
        hand.rest(&mut h, 120, |_| {});
        let half = |id: u64| h.state.wm_layout_rect(&h.state.wm.window_by_id(id).unwrap().window.clone()).unwrap();
        assert!(!h.state.builtin_shell.is_overview_visible());
        assert!(half(ids[1]).size.w < 640 && half(ids[1]).loc.x > 600 && half(ids[2]).loc.x == 0, "mouse {mouse}");
        assert!(calm(&h));
    }
}

/// Swiped home, a window turns into its icon on the way, and the icon lands on the one of the dock.
#[test]
fn the_icon_flies_home_with_its_window() {
    let (mut h, _clients, ids) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 120, |_| {});
    h.state.sync_shell_wm_state();
    h.state.prepare_shell_render(&h.output, &mut h.renderer);
    hand.swipe(&mut h, (640.0, 797.0), &[(640.0, 500.0, 120)], true, |_| {});
    let mut seen = Vec::new();
    for i in 0..90 {
        hand.rest(&mut h, 1, |_| {});
        let Some((_, place, alpha)) = h.state.wm.nav_draw.icon.clone() else { break };
        seen.push((place, alpha, h.state.wm.window_by_id(ids[2]).unwrap().visual_transform().alpha));
        if i == 7 {
            look(&mut h, "fly-home");
            // Its place in the dock is empty meanwhile.
            assert_ne!(h.state.builtin_shell.dock().unwrap().flying(), "");
        }
    }
    assert!(seen.len() > 10, "{}", seen.len());
    assert!(seen[0].1 < 0.4 && seen[0].2 > 0.9, "{:?}", seen[0]);
    let (place, alpha, window) = *seen.last().unwrap();
    assert!(alpha > 0.95 && window < 0.05);
    hand.rest(&mut h, 120, |_| {});
    let screen = Rectangle::from_size((OUTPUT_W, OUTPUT_H).into());
    let icon = h.state.dock_icon_rect_for_window(ids[2], "three", screen).0;
    assert!((place.loc.x - icon.loc.x).abs() < 14.0 && (place.size.w - icon.size.w).abs() < 14.0, "{place:?} {icon:?}");
    assert_eq!(h.state.builtin_shell.dock().unwrap().flying(), "");
    assert!(h.state.wm.nav_draw.icon.is_none() && h.state.wm.window_by_id(ids[2]).unwrap().minimized);
    assert!(calm(&h));
}

/// A program that lies on the desktop goes home into its icon there, and a tap on it brings the
/// same window back out of it.
#[test]
fn a_program_goes_home_to_its_icon_on_the_desktop() {
    for mouse in [false, true] {
        let (mut h, _clients, ids) = tablet_with_three_windows();
        h.state.wm.settings.session.user_name = format!("goes-home-{mouse}");
        h.state.on_shell_settings_changed();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 60, |_| {});
        let desk = h.state.builtin_shell.desktop_mut().unwrap();
        let dir = desk.desktop_path().to_path_buf();
        assert!(!dir.starts_with("/home/Sotiomake") && dir.to_string_lossy().contains("goes-home"), "{dir:?}");
        std::fs::create_dir_all(dir.join("Games")).unwrap();
        for (at, id) in [("three", "three"), ("Games/one", "one")] {
            std::fs::write(dir.join(format!("{at}.desktop")), format!("[Desktop Entry]\nType=Application\nName={id}\nExec={id}\n")).unwrap();
        }
        desk.refresh_icons();
        // The icons appear by the real clock.
        std::thread::sleep(Duration::from_millis(500));
        hand.rest(&mut h, 60, |_| {});
        h.state.sync_shell_wm_state();
        h.state.prepare_shell_render(&h.output, &mut h.renderer);
        let desk = h.state.builtin_shell.desktop().unwrap();
        let (icon, path) = desk.icon_of_program("three").unwrap();
        assert_eq!(path, Some(dir.join("three.desktop")));
        // One in a folder goes to the folder, which stays seen.
        let (folder, path) = desk.icon_of_program("one").unwrap();
        assert!(path.is_none() && folder != icon);
        assert!(desk.icon_of_program("two").is_none());

        hand.swipe(&mut h, (640.0, 797.0), &[(640.0, 500.0, 120)], true, |_| {});
        let mut last = None;
        for i in 0..90 {
            hand.rest(&mut h, 1, |_| {});
            let Some((_, place, _)) = h.state.wm.nav_draw.icon.clone() else { break };
            last = Some(place);
            if i == 12 {
                look(&mut h, "home-to-desktop");
                assert_eq!(h.state.builtin_shell.desktop().unwrap().flying(), Some(dir.join("three.desktop").as_path()));
                assert_eq!(h.state.builtin_shell.dock().unwrap().flying(), "");
            }
        }
        let place = last.expect("it flew");
        let near = |a: f64, b: f32| (a - f64::from(b)).abs() < 14.0;
        assert!(near(place.loc.x, icon.x) && near(place.loc.y, icon.y) && near(place.size.w, icon.w), "{place:?} {icon:?}");
        hand.rest(&mut h, 120, |_| {});
        assert!(h.state.builtin_shell.desktop().unwrap().flying().is_none());
        assert!(h.state.wm.window_by_id(ids[2]).unwrap().minimized);

        let (x, y) = icon.center();
        hand.swipe(&mut h, (f64::from(x), f64::from(y)), &[(f64::from(x), f64::from(y), 40)], true, |_| {});
        h.state.run_queued_shell_actions();
        // It starts as small as the icon and where that lies.
        let w = h.state.wm.window_by_id(ids[2]).unwrap();
        let at = w.visual_transform().rect;
        assert!(!w.minimized && at.size.w < 240.0, "mouse {mouse}: {at:?} {:?}", w.anim);
        assert!((at.loc.x + at.size.w / 2.0 - f64::from(x)).abs() < 30.0 && (at.loc.y + at.size.h / 2.0 - f64::from(y)).abs() < 30.0, "mouse {mouse}: {at:?} {icon:?}");
        hand.rest(&mut h, 120, |_| {});
        assert_eq!(h.state.wm.active_window_id, Some(ids[2]));
        assert!(h.state.wm.opens_from.is_none() && calm(&h));

        // The same from the list of all programs; one that does not run starts out of its icon.
        let data = h.state.wm.config_root().join(format!("goes-home-{mouse}"));
        std::fs::create_dir_all(data.join("applications")).unwrap();
        for id in ["three", "four"] {
            std::fs::write(data.join(format!("applications/{id}.desktop")), format!("[Desktop Entry]\nType=Application\nName={id}\nExec={id}\n")).unwrap();
        }
        let started = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let noted = started.clone();
        h.state.builtin_shell.set_command_launcher(move |argv| noted.borrow_mut().push(argv.join(" ")));
        for (id, running) in [("three", true), ("four", false)] {
            hand.swipe(&mut h, (640.0, 797.0), &[(640.0, 500.0, 120)], true, |_| {});
            hand.rest(&mut h, 120, |_| {});
            assert!(h.state.wm.window_by_id(ids[2]).unwrap().minimized);
            h.state.open_overview(1);
            h.state.builtin_shell.overview_mut().unwrap().set_data_dirs(vec![data.clone()]);
            hand.rest(&mut h, 120, |_| {});
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            let icon = h.state.builtin_shell.overview().unwrap().app_icon(id).expect(id);
            let (x, y) = icon.center();
            let (x, y) = (f64::from(x), f64::from(y));
            hand.swipe(&mut h, (x, y), &[(x, y, 40)], true, |_| {});
            h.state.run_queued_shell_actions();
            assert!(!h.state.builtin_shell.is_overview_open(), "{id}, mouse {mouse}");
            let w = h.state.wm.window_by_id(ids[2]).unwrap();
            assert_eq!(!w.minimized, running, "{id}, mouse {mouse}");
            let near = |a: f64, b: f64| (a - b).abs() < 30.0;
            if running {
                let at = w.visual_transform().rect;
                assert!(near(at.loc.x + at.size.w / 2.0, x) && near(at.loc.y + at.size.h / 2.0, y), "mouse {mouse}: {at:?} {icon:?}");
                assert!(started.borrow().is_empty(), "not once more");
            } else {
                assert_eq!(*started.borrow(), ["four"]);
                let from = h.state.wm.pending_dock_launches.last().expect("noted").origin;
                assert!(near(from.x, x) && near(from.y, y), "mouse {mouse}: {from:?} {icon:?}");
            }
            hand.rest(&mut h, 120, |_| {});
        }
    }
}

/// Swiped home, a film that plays over the whole screen goes on as a small picture, and stays when
/// another program goes home; one that is paused goes home itself.
#[test]
fn a_film_goes_on_in_a_corner() {
    for plays in [true, false] {
        let (mut h, mut clients, ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        let film = h.state.wm.window_by_id(ids[2]).unwrap().window.clone();
        let out = h.output.clone();
        h.state.wm_place_fullscreen(&film, &out);
        clients[2].commit_buffer(OUTPUT_W, OUTPUT_H, &mut h.event_loop, &mut h.state);
        hand.rest(&mut h, 90, |_| {});
        assert_eq!(h.state.active_fullscreen_on_output(&out), Some(film));
        h.state.show_player(Some(favor_shell::tray::Player { name: "org.mpris.MediaPlayer2.three".into(), playing: plays, ..Default::default() }));
        let vis = |s: &FavorState<HeadlessBackend>| s.wm_window_transform(s.wm.window_by_id(ids[2]).unwrap()).rect;
        // Over a fullscreen program the first swipe may only wake the edges.
        for _ in 0..2 {
            if h.state.wm.window_by_id(ids[2]).is_some_and(|w| w.pip.is_none() && !w.minimized) {
                hand.swipe(&mut h, (640.0, 797.0), &[(640.0, 500.0, 120)], true, |_| {});
                let before = vis(&h.state);
                hand.rest(&mut h, 1, |_| {});
                let after = vis(&h.state);
                assert!((before.size.w - after.size.w).abs() < 200.0, "a jump: {before:?} {after:?}");
                hand.rest(&mut h, 120, |_| {});
            }
        }
        let w = h.state.wm.window_by_id(ids[2]).unwrap();
        assert_eq!((w.pip.is_some(), w.minimized), (plays, !plays));
        assert!(ids[..2].iter().all(|id| h.state.wm.window_by_id(*id).unwrap().minimized), "the desktop is there");
        assert!(calm(&h));
        if !plays {
            continue;
        }
        look(&mut h, "film-home");
        let small = h.state.wm.window_by_id(ids[2]).unwrap().frame_rect();
        assert!(small.size.w < 700 && h.state.work_area_for_output(&out).contains_rect(small), "{small:?}");
        let dock = h.state.builtin_shell.dock().unwrap().resting_rect();
        assert!(small.loc.y + small.size.h <= dock.y as i32, "over the dock: {small:?} {dock:?}");
        // Another program comes and goes home: the picture stays.
        let _ = h.state.wm_focus_window(ids[0]);
        hand.rest(&mut h, 120, |_| {});
        assert!(h.state.wm.window_by_id(ids[2]).unwrap().frame_rect().loc.y > small.loc.y, "down to the edge over a program");
        hand.swipe(&mut h, (640.0, 797.0), &[(640.0, 500.0, 120)], true, |_| {});
        hand.rest(&mut h, 120, |_| {});
        assert!(h.state.wm.window_by_id(ids[0]).unwrap().minimized);
        assert_eq!(h.state.wm.window_by_id(ids[2]).unwrap().frame_rect(), small);
        let w = h.state.wm.window_by_id(ids[2]).unwrap();
        assert!(w.pip.is_some() && !w.minimized);
        // And it fills the screen again when asked for.
        let _ = h.state.wm_focus_window(ids[2]);
        hand.rest(&mut h, 120, |_| {});
        assert!(h.state.active_fullscreen_on_output(&out).is_some_and(|w| w.id() == ids[2]));
    }
}

/// Lets the time on the wall go by, with the desktop and `hand`.
fn live_with(h: &mut TestHarness, hand: &mut Hand, ms: u64) {
    for _ in 0..ms / 8 {
        std::thread::sleep(Duration::from_millis(8));
        hand.t += Duration::from_millis(8);
        h.state.shell_tick_animations_at(h.state.clock.now().into());
        h.state.advance_animations_for_output(hand.t, &h.output);
        h.state.prepare_shell_render(&h.output, &mut h.renderer);
    }
}

/// A card pulled down grows until it fills the screen; let go beyond the half it opens, before it
/// falls back into the row.
#[test]
fn a_card_pulled_down_opens_its_window() {
    let (mut h, _clients, ids) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 120, |_| {});
    h.state.open_overview(0);
    hand.rest(&mut h, 80, |_| {});
    // The neighbour comes to the middle and is pulled; first not far enough.
    let whole = h.state.wm.window_by_id(ids[2]).unwrap().frame_rect();
    let card = |h: &TestHarness| h.state.builtin_shell.overview_window_rect(ids[2]).unwrap();
    let was = card(&h);
    let at = (f64::from(was.x + was.w / 2.0), f64::from(was.y + was.h / 2.0));
    let way = f64::from(OUTPUT_H) - f64::from(was.y + was.h);
    hand.swipe(&mut h, at, &[(at.0, at.1 + way * 0.35, 200), (at.0, at.1 + way * 0.35, 200)], false, |_| {});
    let grown = card(&h);
    assert!(grown.w > was.w + 10.0, "{was:?} {grown:?}");
    look(&mut h, "card-pulled");
    // The cards go by the clock on the wall.
    live_with(&mut h, &mut hand, 100);
    hand.send(&mut h, at.0, at.1 + way * 0.35, 2);
    live_with(&mut h, &mut hand, 900);
    let back = card(&h);
    assert!((back.w - was.w).abs() < 0.5 && (back.y - was.y).abs() < 0.5, "{was:?} {back:?}");
    assert!(h.state.builtin_shell.is_overview_open());

    let mut last = was;
    hand.swipe(&mut h, at, &[(at.0, at.1 + way, 300), (at.0, at.1 + way, 200)], false, |s| {
        let now = s.builtin_shell.overview_window_rect(ids[2]).unwrap();
        assert!(now.w >= last.w - 0.5, "{last:?} {now:?}");
        last = now;
    });
    assert!((last.w - whole.size.w as f32).abs() < 2.0 && (last.y - whole.loc.y as f32).abs() < 2.0, "{last:?} {whole:?}");
    live_with(&mut h, &mut hand, 100);
    hand.send(&mut h, at.0, at.1 + way, 2);
    live_with(&mut h, &mut hand, 900);
    assert!(!h.state.builtin_shell.is_overview_visible());
    assert_eq!(h.state.wm.window_by_id(ids[2]).unwrap().visual_transform().rect, whole.to_f64());
    assert!(calm(&h));
}

/// Two fingers from the upper edge open the quick settings also on the side of the notifications.
#[test]
fn two_fingers_from_the_top_open_the_quick_settings() {
    let (mut h, _clients, _) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 120, |_| {});
    for two in [false, true] {
        hand.send(&mut h, 200.0, 2.0, 0);
        if two {
            hand.send_as(&mut h, 1, 300.0, 8.0, 0);
        }
        for i in 1..=20 {
            hand.t += Duration::from_millis(12);
            let y = 2.0 + f64::from(i) * 16.0;
            hand.send(&mut h, 200.0, y, 1);
            if two {
                hand.send_as(&mut h, 1, 300.0, y + 6.0, 1);
            }
        }
        if two {
            hand.send_as(&mut h, 1, 300.0, 328.0, 2);
        }
        hand.send(&mut h, 200.0, 322.0, 2);
        hand.rest(&mut h, 80, |_| {});
        let shell = &h.state.builtin_shell;
        assert_eq!((shell.is_control_center_open(), shell.is_calendar_open()), (two, !two));
        // Up again from below: it closes.
        hand.swipe(&mut h, (640.0, 797.0), &[(640.0, 500.0, 160)], true, |_| {});
        hand.rest(&mut h, 80, |_| {});
        let shell = &h.state.builtin_shell;
        assert!(!shell.is_control_center_open() && !shell.is_calendar_open() && calm(&h));
    }
}

/// Down over the free desktop comes the shade: notifications on the left, quick settings on the
/// right. A short way or a flick back leaves the desktop as it was.
#[test]
fn a_swipe_down_on_the_desktop_opens_the_shade() {
    for mouse in [false, true] {
        let mut h = TestHarness::new(true, DockPosition::Bottom, true);
        h.state.wm.settings.session.user_name = format!("shade-{mouse}");
        h.state.wm.settings.desktop.tablet_mode = true;
        h.state.on_shell_settings_changed();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse, t: h.state.clock.now().into() };
        hand.rest(&mut h, 60, |_| {});
        let open = |h: &TestHarness| (h.state.builtin_shell.is_calendar_open(), h.state.builtin_shell.is_control_center_open());
        for (x, want) in [(300.0, (true, false)), (1000.0, (false, true))] {
            hand.swipe(&mut h, (x, 300.0), &[(x + 8.0, 560.0, 200)], true, |_| {});
            hand.rest(&mut h, 80, |_| {});
            assert_eq!(open(&h), want, "mouse {mouse}");
            hand.swipe(&mut h, (640.0, 797.0), &[(640.0, 500.0, 160)], true, |_| {});
            hand.rest(&mut h, 80, |_| {});
            assert_eq!(open(&h), (false, false), "mouse {mouse}");
            hand.swipe(&mut h, (x, 300.0), &[(x, 420.0, 120), (x, 310.0, 60)], true, |_| {});
            hand.rest(&mut h, 80, |_| {});
            assert_eq!(open(&h), (false, false), "back, mouse {mouse}");
        }
        assert!(!h.state.builtin_shell.is_context_menu_open() && !h.state.pointer.is_grabbed());
        // A menu is open: the swipe only closes it.
        hand.swipe(&mut h, (300.0, 500.0), &[(300.0, 500.0, 560)], true, |_| {});
        assert!(h.state.builtin_shell.is_context_menu_open(), "mouse {mouse}");
        hand.swipe(&mut h, (900.0, 300.0), &[(900.0, 520.0, 160)], true, |_| {});
        hand.rest(&mut h, 60, |_| {});
        assert!(!h.state.builtin_shell.is_context_menu_open() && open(&h) == (false, false), "mouse {mouse}");
    }
}

/// The shade pulled over the sheet of all programs or over the open ones lies above it and has the finger.
#[test]
fn the_shade_comes_over_the_sheet() {
    for (mode, x, control) in [(1, 300.0, false), (1, 1000.0, true), (0, 300.0, false), (0, 1000.0, true)] {
        let (mut h, _clients, _ids) = tablet_with_three_windows();
        h.state.seat.add_touch();
        let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
        hand.rest(&mut h, 120, |_| {});
        h.state.open_overview(mode);
        hand.rest(&mut h, 120, |_| {});
        let before = picture(&mut h).2;
        hand.swipe(&mut h, (x, 2.0), &[(x, 520.0, 240)], true, |_| {});
        hand.rest(&mut h, 100, |_| {});
        look(&mut h, &format!("sheet-shade-{mode}-{control}"));
        let (w, _, after) = picture(&mut h);
        let shell = &h.state.builtin_shell;
        assert!(shell.is_overview_open() && shell.is_control_center_open() == control && shell.is_calendar_open() != control);
        let r = if control { shell.control_center().unwrap().panel_rect() } else { shell.calendar().unwrap().panel_rect() };
        // Its writing is seen at full strength, not through the sheet.
        let mut strong = 0;
        for y in r.y as usize..(r.y + r.h) as usize {
            for x in r.x as usize..(r.x + r.w) as usize {
                let i = (y * w as usize + x) * 4;
                strong += usize::from(after[i..i + 3].iter().zip(&before[i..i + 3]).all(|(a, b)| *a > b.saturating_add(110)));
            }
        }
        eprintln!("mode {mode} control {control}: {strong}");
        assert!(strong > 300, "mode {mode} control {control}: {strong} bright points came");
        let middle = (f64::from(r.x + r.w / 2.0), f64::from(r.y + r.h / 2.0));
        let has = h.state.surface_under(middle.into()).map(|(t, _)| format!("{t:?}")).unwrap_or_default();
        assert!(has.contains(if control { "ControlCenter" } else { "CalendarPopover" }), "{has}");
    }
}

/// A screenshot under a finger flies to the corner; it goes by a swipe, by "back" and by itself.
#[test]
fn a_screenshot_waits_in_the_corner_until_it_is_sent_away() {
    let (mut h, _clients, _ids) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: Duration::from_secs(1) };
    let geo = h.state.space.output_geometry(&h.output).unwrap();
    let (w, hh) = (geo.size.w as f64, geo.size.h as f64);
    let show = |h: &mut TestHarness| {
        let p = favor_comp::screenshot::Picture { width: 320, height: 200, rgba: vec![180; 320 * 200 * 4] };
        let name = h.output.name();
        h.state.show_shot_card("/nowhere.png".into(), p, &name, None);
    };
    show(&mut h);
    live_with(&mut h, &mut hand, 300);
    assert!(h.state.builtin_shell.is_shot_card_shown(), "it is on its way");
    live_with(&mut h, &mut hand, 700);
    look(&mut h, "shot-card");
    // By the side of the picture the windows get the finger as ever; on it, the card.
    let on = (90.0, hh - 150.0);
    assert!(h.state.surface_under((on.0, on.1).into()).is_some_and(|(t, _)| format!("{t:?}").contains("ShotCard")));
    assert!(!h.state.surface_under((w * 0.7, hh * 0.4).into()).is_some_and(|(t, _)| format!("{t:?}").contains("ShotCard")));
    hand.send(&mut h, on.0, on.1, 0);
    for i in 1..=10 {
        live_with(&mut h, &mut hand, 14);
        hand.send(&mut h, on.0 + 20.0 * i as f64, on.1, 1);
    }
    look(&mut h, "shot-card-pulled");
    hand.send(&mut h, on.0 + 200.0, on.1, 2);
    live_with(&mut h, &mut hand, 40);
    assert!(!h.state.builtin_shell.is_shot_card_shown(), "swiped away");
    live_with(&mut h, &mut hand, 700);

    let active = h.state.wm.active_window_id;
    show(&mut h);
    live_with(&mut h, &mut hand, 800);
    h.state.nav_back_for_tests();
    assert!(!h.state.builtin_shell.is_shot_card_shown(), "back sends it away");
    assert_eq!(h.state.wm.active_window_id, active);
    live_with(&mut h, &mut hand, 600);

    show(&mut h);
    live_with(&mut h, &mut hand, 5000);
    assert!(h.state.builtin_shell.is_shot_card_shown());
    live_with(&mut h, &mut hand, 1200);
    h.event_loop.dispatch(Some(Duration::from_millis(2)), &mut h.state).expect("dispatch");
    assert!(!h.state.builtin_shell.is_shot_card_shown(), "nobody touched it");
}

/// The second program of a pair may be touched in the dock; "Cancel" gives the first one back.
#[test]
fn the_second_program_comes_from_the_dock() {
    let (mut h, _clients, ids) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 120, |_| {});
    h.state.open_overview(0);
    live_with(&mut h, &mut hand, 700);
    h.state.tablet_stage(ids[2]);
    live_with(&mut h, &mut hand, 700);
    assert!(h.state.tablet_unstage(), "it was waiting");
    live_with(&mut h, &mut hand, 700);
    assert!(!h.state.tablet_unstage() && h.state.builtin_shell.is_overview_visible());
    h.state.tablet_stage(ids[2]);
    live_with(&mut h, &mut hand, 700);
    h.state.sync_shell_wm_state();
    let geo = h.state.space.output_geometry(&h.output).unwrap();
    let (icon, _) = h.state.builtin_shell.dock_icon_rect_for_window(ids[0], "one", geo, &h.state.wm.settings);
    let at = (icon.loc.x + icon.size.w / 2.0, icon.loc.y + icon.size.h / 2.0);
    hand.swipe(&mut h, at, &[(at.0, at.1, 40)], true, |_| {});
    live_with(&mut h, &mut hand, 900);
    hand.rest(&mut h, 120, |_| {});
    let half = |id: u64| h.state.wm_layout_rect(&h.state.wm.window_by_id(id).unwrap().window.clone()).unwrap();
    assert!(!h.state.builtin_shell.is_overview_visible());
    assert!(half(ids[2]).loc.x > 600 && half(ids[2]).size.w < 640, "{:?}", half(ids[2]));
    assert!(half(ids[0]).loc.x == 0 && half(ids[0]).size.w < 640, "{:?}", half(ids[0]));
}

/// A program takes sound: told about for a while, still seen after a short use; with a mouse the
/// panel shows exactly what is used now.
#[test]
fn the_microphone_is_told_about() {
    use favor_config::privacy::{Sensors, Usage};
    let (mut h, _clients, _ids) = tablet_with_three_windows();
    let on = Sensors { microphone: true, ..Default::default() };
    let uses = || vec![Usage { sensor: "microphone".into(), app: "Recorder".into(), program: "recorder".into() }];
    let shown = |h: &mut TestHarness| h.state.builtin_shell.top_bar_mut().unwrap().privacy_shown();
    h.state.privacy_for_tests(on, uses());
    assert_eq!(shown(&mut h), (on, 1));
    h.state.privacy_for_tests(Sensors::default(), Vec::new());
    assert_eq!(shown(&mut h), (on, 1), "held for five seconds");
    h.state.privacy_list_for_tests();
    assert!(h.state.builtin_shell.is_control_center_open());

    h.state.wm.settings.desktop.tablet_mode = false;
    h.state.sync_tablet_mode();
    h.state.privacy_for_tests(Sensors::default(), Vec::new());
    assert_eq!(shown(&mut h), (Sensors::default(), 1));
}

/// What touch mode learnt of a notification works with a mouse as well: the right button opens what
/// may be done with its program.
#[test]
fn the_right_button_opens_what_may_be_done_with_a_notification() {
    use favor_comp::sys_monitor::NotifyClientEvent;
    let (mut h, _clients, _ids) = tablet_with_three_windows();
    h.state.wm.settings.desktop.tablet_mode = false;
    h.state.wm.settings.notifications.snooze = true;
    h.state.sync_tablet_mode();
    h.state.on_shell_settings_changed();
    let note = favor_shell::notify::NotifyNote { id: 1, app: "Mail".into(), summary: "Anna".into(), body: "Lunch?".into(), time: 1_765_090_800, ..Default::default() };
    h.state.handle_notify_client_event(NotifyClientEvent::Show(note));
    let mut hand = Hand { mouse: true, t: h.state.clock.now().into() };
    h.state.open_calendar_popover();
    let mut draw = |h: &mut TestHarness| {
        for _ in 0..40 {
            h.event_loop.dispatch(Some(Duration::from_millis(1)), &mut h.state).unwrap();
            hand.rest(h, 1, |_| {});
            h.state.shell_tick_animations_at(h.state.clock.now().into());
            h.state.prepare_shell_render(&h.output, &mut h.renderer);
            std::thread::sleep(Duration::from_millis(15));
        }
    };
    draw(&mut h);
    let open = |h: &TestHarness| h.state.builtin_shell.calendar().unwrap().note_opened() > 0;
    assert!(!open(&h));
    let r = h.state.builtin_shell.calendar().unwrap().panel_rect();
    {
        let cal = h.state.builtin_shell.calendar_mut().unwrap();
        cal.on_pointer_motion(120.0, 94.0);
        cal.on_pointer_button(0x111, true);
        cal.on_pointer_button(0x111, false);
    }
    draw(&mut h);
    look(&mut h, "note-right-button");
    assert!(open(&h), "{r:?}");
    assert_eq!(h.state.builtin_shell.listed_notes(), [1], "it was not opened");
}

/// "Close this app" of the list closes the windows of the program that listens, and no others.
#[test]
fn a_program_that_listens_is_closed() {
    let (mut h, _clients, ids) = tablet_with_three_windows();
    let me = std::env::current_exe().unwrap().file_name().unwrap().to_string_lossy().into_owned();
    let asked = |h: &TestHarness| ids.iter().filter(|id| h.state.wm.window_by_id(**id).is_none_or(|w| w.pending_close_snapshot || w.close_after_snapshot)).count();
    h.state.close_privacy_app("somebody-else");
    assert_eq!(asked(&h), 0);
    h.state.close_privacy_app(&me);
    assert_eq!(asked(&h), 3, "all three belong to this test");
}

/// One-handed mode: down at the bottom edge the screen comes lower, fingers are counted back to the
/// picture, and it goes back by a swipe up, a tap above it, another program or by itself.
#[test]
fn the_screen_comes_down_to_the_thumb() {
    let mut h = TestHarness::new(true, DockPosition::Bottom, true);
    let mode = OutputMode { size: (480, 1000).into(), refresh: 60_000 };
    h.output.change_current_state(Some(mode), None, None, None);
    h.state.space.map_output(&h.output, (0, 0));
    h.state.wm.settings.desktop.tablet_mode = true;
    h.state.on_shell_settings_changed();
    let work = h.state.work_area_for_output(&h.output);
    let mut clients = Vec::new();
    for app in ["one", "two"] {
        let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
        c.create_and_map(app, app, 300, 420, &mut h.event_loop, &mut h.state);
        c.commit_buffer(work.size.w, work.size.h, &mut h.event_loop, &mut h.state);
        clients.push((c, h.state.wm.active_window_id.expect("focused")));
    }
    h.state.seat.add_touch();
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 120, |_| {});
    let pull = |hand: &mut Hand, h: &mut TestHarness| hand.swipe(h, (240.0, 970.0), &[(242.0, 996.0, 80)], true, |_| {});

    // Off until it is turned on.
    pull(&mut hand, &mut h);
    assert!(!h.state.one_hand.is_on());
    h.state.wm.settings.desktop.one_hand = true;
    pull(&mut hand, &mut h);
    assert!(h.state.one_hand.is_on() && h.state.one_hand.down() == 0.0);
    hand.rest(&mut h, 8, |_| {});
    let part = h.state.one_hand.down();
    assert!(part > 200.0 && part < 400.0, "{part}");
    hand.rest(&mut h, 40, |_| {});
    assert_eq!(h.state.one_hand.down(), 400.0);
    assert!(!h.state.one_hand.is_active(), "it stands and asks for no frames");

    // A finger at 500 touches what is at 100 of the picture.
    hand.send(&mut h, 200.0, 500.0, 0);
    let touch = h.state.seat.get_touch().unwrap();
    let at = touch.grab_start_data().map(|d| d.location);
    assert_eq!(at, Some((200.0, 100.0).into()));
    hand.send(&mut h, 200.0, 500.0, 2);
    assert!(h.state.one_hand.is_on());

    // So does a pen, which is told about by the pointer; above the picture it is a tap beside.
    let (at, _) = h.state.map_tablet_coords("pen", 0.5, 0.5, 0.0, 0.0).unwrap();
    assert_eq!(at, (240.0, 100.0).into());
    assert_eq!(h.state.one_hand.pen_on_glass(at), (240.0, 500.0).into());
    assert!(!h.state.one_hand_pen_beside() && h.state.one_hand.is_on());

    // Up from the bottom: back, and the program stays in front.
    hand.swipe(&mut h, (240.0, 990.0), &[(240.0, 900.0, 90)], true, |_| {});
    assert!(!h.state.one_hand.is_on());
    hand.rest(&mut h, 60, |_| {});
    assert_eq!((h.state.one_hand.down(), h.state.wm.active_window_id), (0.0, Some(clients[1].1)));

    // A tap above the picture.
    pull(&mut hand, &mut h);
    hand.rest(&mut h, 60, |_| {});
    hand.swipe(&mut h, (240.0, 200.0), &[(240.0, 200.0, 40)], true, |_| {});
    assert!(!h.state.one_hand.is_on());
    hand.rest(&mut h, 60, |_| {});
    assert_eq!(h.state.map_tablet_coords("pen", 0.5, 0.2, 0.0, 0.0).unwrap().0, (240.0, 200.0).into());
    pull(&mut hand, &mut h);
    hand.rest(&mut h, 60, |_| {});
    h.state.map_tablet_coords("pen", 0.5, 0.2, 0.0, 0.0).unwrap();
    assert!(h.state.one_hand_pen_beside() && !h.state.one_hand.is_on());
    hand.rest(&mut h, 60, |_| {});

    // Another program comes to the front.
    pull(&mut hand, &mut h);
    hand.rest(&mut h, 60, |_| {});
    let _ = h.state.wm_focus_window(clients[0].1);
    hand.rest(&mut h, 60, |_| {});
    assert_eq!((h.state.one_hand.is_on(), h.state.one_hand.down()), (false, 0.0));

    // The other choice: the notifications.
    h.state.wm.settings.desktop.one_hand_shade = true;
    pull(&mut hand, &mut h);
    assert!(!h.state.one_hand.is_on() && h.state.builtin_shell.is_calendar_open());
    h.state.close_calendar_popover();
    hand.rest(&mut h, 60, |_| {});
    h.state.wm.settings.desktop.one_hand_shade = false;

    // It is locked meanwhile.
    pull(&mut hand, &mut h);
    hand.rest(&mut h, 60, |_| {});
    assert!(h.state.one_hand.is_on());
    h.state.lock_builtin_session();
    hand.rest(&mut h, 60, |_| {});
    assert_eq!((h.state.one_hand.is_on(), h.state.one_hand.down()), (false, 0.0));
    pull(&mut hand, &mut h);
    assert!(!h.state.one_hand.is_on());
}

/// The face over a screen recording: it stands where a finger leaves it, a tap changes its shape,
/// two fingers its size, and it is no window among the others.
#[test]
fn the_face_over_a_recording_stands_where_it_is_put() {
    let (mut h, _clients, _ids) = tablet_with_three_windows();
    h.state.seat.add_touch();
    let active = h.state.wm.active_window_id;
    let mut c = TestClient::connect(&mut h.event_loop, &mut h.state);
    c.create_and_map("favor-selfie", "Camera", 480, 480, &mut h.event_loop, &mut h.state);
    let mut hand = Hand { mouse: false, t: h.state.clock.now().into() };
    hand.rest(&mut h, 90, |_| {});
    let face = h.state.wm.windows.iter().find(|w| w.window.app_id_and_title().0 == "favor-selfie").map(|w| w.id).expect("the face");
    let area = h.state.work_area_for_output(&h.output);
    let rect = |h: &TestHarness| h.state.wm.window_by_id(face).unwrap().frame_rect();
    let round = |h: &TestHarness| h.state.wm.window_by_id(face).unwrap().pip.as_ref().unwrap().selfie.as_ref().unwrap().corner();
    let middle = |r: Rectangle<i32, Logical>| (f64::from(r.loc.x) + f64::from(r.size.w) / 2.0, f64::from(r.loc.y) + f64::from(r.size.h) / 2.0);
    let first = rect(&h);
    assert!(area.contains_rect(first) && first.size.w == first.size.h && first.size.w < 480, "{first:?}");
    assert_eq!((h.state.wm.active_window_id, round(&h)), (active, 0.5));
    assert!(h.state.shell_window_summaries().iter().all(|w| w.id != face), "it is not in the dock");
    look(&mut h, "selfie-circle");

    let from = middle(first);
    let to = (from.0 - 230.0, from.1 - 170.0);
    hand.send(&mut h, from.0, from.1, 0);
    h.pump();
    for i in 1..=20 {
        let k = f64::from(i) / 20.0;
        hand.send(&mut h, from.0 + (to.0 - from.0) * k, from.1 + (to.1 - from.1) * k, 1);
        hand.rest(&mut h, 1, |_| {});
    }
    hand.send(&mut h, to.0, to.1, 2);
    h.pump();
    hand.rest(&mut h, 60, |_| {});
    let now = middle(rect(&h));
    assert!((now.0 - to.0).abs() < 30.0 && (now.1 - to.1).abs() < 30.0, "{now:?} {to:?}");
    let stands = rect(&h);

    hand.t += Duration::from_secs(1);
    hand.send(&mut h, now.0, now.1, 0);
    h.pump();
    hand.t += Duration::from_millis(40);
    hand.send(&mut h, now.0, now.1, 2);
    h.pump();
    hand.rest(&mut h, 60, |_| {});
    assert!((round(&h) - 0.22).abs() < 0.01 && rect(&h) == stands);
    look(&mut h, "selfie-square");

    hand.send_as(&mut h, 0, now.0 - 40.0, now.1, 0);
    h.pump();
    hand.send_as(&mut h, 1, now.0 + 40.0, now.1, 0);
    h.pump();
    for i in 1..=10 {
        hand.send_as(&mut h, 1, now.0 + 40.0 + f64::from(i) * 2.0, now.1, 1);
        hand.rest(&mut h, 1, |_| {});
    }
    hand.send_as(&mut h, 1, now.0 + 60.0, now.1, 2);
    hand.send_as(&mut h, 0, now.0 - 40.0, now.1, 2);
    h.pump();
    hand.rest(&mut h, 60, |_| {});
    let larger = rect(&h);
    assert!(larger.size.w > stands.size.w + 20 && (middle(larger).1 - now.1).abs() < 3.0, "{larger:?}");
    // Nothing turns it into an ordinary window.
    h.state.wm_pip_return(face);
    assert!(h.state.wm_is_pip(face));
}

/// One touch means nothing on a dark screen or on the resting clock, two taps light it.
#[test]
fn a_dark_screen_lights_from_two_taps_only() {
    let mut h = TestHarness::new(false, DockPosition::Bottom, true);
    let mut hand = Hand { mouse: false, t: Duration::from_secs(5) };
    let mut tap = |h: &mut TestHarness, pause: u64| {
        hand.t += Duration::from_millis(pause);
        hand.send(h, 300.0, 300.0, 0);
        hand.t += Duration::from_millis(60);
        hand.send(h, 302.0, 301.0, 1);
        hand.send(h, 302.0, 301.0, 2);
    };
    for by_order in [false, true] {
        if by_order {
            h.state.screen_off_now();
        } else {
            let handle = h.state.handle.clone();
            h.state.idle.set_screen_off_minutes(1, &handle);
            h.state.trigger_idle_screen_off();
        }
        assert!(h.state.idle.is_screen_off());
        tap(&mut h, 1000);
        assert!(h.state.idle.is_screen_off(), "one touch (by order: {by_order})");
        tap(&mut h, 1000);
        assert!(h.state.idle.is_screen_off(), "another one, much later");
        tap(&mut h, 120);
        assert!(!h.state.idle.is_screen_off() && h.state.idle.has_screen_off_timer(), "two taps, and it will go off again");
    }
}
