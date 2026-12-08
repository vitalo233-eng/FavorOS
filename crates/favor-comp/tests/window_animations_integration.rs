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
    backend::renderer::pixman::PixmanRenderer,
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
    assert!(
        (drag_start_eval.rect.loc.x - after_drag_update.rect.loc.x).abs() < 1e-6,
        "updating drag target must not teleport current visual position"
    );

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
    h.pump();
    h.state.wm_cleanup_dead_windows();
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
