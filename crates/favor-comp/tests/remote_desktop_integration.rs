use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

use smithay::{
    backend::renderer::pixman::PixmanRenderer,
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
    remote::REMOTE_FRAME_INTERVAL,
    state::{Backend, FavorState},
};
use favor_remote::vnc_des_encrypt_challenge;
use favor_shell::lock::hash_password;

const OUTPUT_NAME: &str = "Virtual-Remote-1";

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct HeadlessBackend;

impl Backend for HeadlessBackend {
    const HAS_RELATIVE_MOTION: bool = true;
    const HAS_GESTURES: bool = true;

    fn seat_name(&self) -> String {
        String::from("seat-headless-remote")
    }
    fn reset_buffers(&mut self, _output: &Output) {}
    fn early_import(&mut self, _surface: &WlSurface) {}
    fn update_led_state(&mut self, _led_state: LedState) {}
}

struct Harness {
    evloop: EventLoop<'static, FavorState<HeadlessBackend>>,
    state: FavorState<HeadlessBackend>,
    output: Output,
    renderer: PixmanRenderer,
    captured_frames: usize,
    tmp_root: PathBuf,
}

impl Harness {
    fn new(name: &str, phys_w: i32, phys_h: i32, scale: f64, password: Option<&str>) -> Self {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp_root = std::env::temp_dir().join(format!(
            "favor-comp-remote-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_root);
        std::fs::create_dir_all(tmp_root.join("system")).expect("create system dir");

        if let Some(pw) = password {
            let hash = hash_password(pw);
            let toml = format!("user_name = \"RemoteUser\"\npassword_hash = \"{hash}\"\n");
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
        state.wm.settings.session.auto_login = true;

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
                model: "HeadlessRemote".into(),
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
            model: "HeadlessRemote".to_string(),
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

        let logical_w = ((phys_w as f64) / scale).round().max(1.0) as u32;
        state
            .enable_headless_shell(logical_w, scale as f32)
            .expect("enable headless shell");
        state.on_shell_settings_changed();
        state.sync_remote_output_size();

        let renderer = PixmanRenderer::new().expect("pixman");
        Self {
            evloop,
            state,
            output,
            renderer,
            captured_frames: 0,
            tmp_root,
        }
    }

    fn pump(&mut self, ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            let _ = self
                .evloop
                .dispatch(Some(Duration::from_millis(5)), &mut self.state);
            if self.state.remote.needs_immediate_capture()
                && self
                    .state
                    .capture_remote_frame_with_renderer(&mut self.renderer, &self.output, false)
            {
                self.captured_frames += 1;
            }
        }
    }

    fn wait_until<F: FnMut(&mut Self) -> bool>(&mut self, timeout: Duration, mut pred: F) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let _ = self
                .evloop
                .dispatch(Some(Duration::from_millis(5)), &mut self.state);
            self.state.shell_tick_animations();
            if self.state.remote.needs_immediate_capture()
                && self
                    .state
                    .capture_remote_frame_with_renderer(&mut self.renderer, &self.output, false)
            {
                self.captured_frames += 1;
            }
            if pred(self) {
                return true;
            }
        }
        false
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.tmp_root);
    }
}

fn rfb_handshake(cli: &mut TcpStream, password: Option<&str>) -> (u16, u16) {
    cli.set_read_timeout(Some(Duration::from_secs(3)))
        .expect("set_read_timeout");
    cli.set_write_timeout(Some(Duration::from_secs(3)))
        .expect("set_write_timeout");

    let mut ver = [0u8; 12];
    cli.read_exact(&mut ver).expect("read RFB version");
    assert_eq!(&ver, b"RFB 003.008\n");
    cli.write_all(b"RFB 003.008\n").expect("write RFB version");

    let mut sec = [0u8; 2];
    cli.read_exact(&mut sec).expect("read security types");
    match password {
        Some(pw) => {
            assert_eq!(sec, [1, 2]);
            cli.write_all(&[2u8]).expect("choose VNC auth");
            let mut chal = [0u8; 16];
            cli.read_exact(&mut chal).expect("read challenge");
            let resp = vnc_des_encrypt_challenge(pw, &chal);
            cli.write_all(&resp).expect("write DES response");
        }
        None => {
            assert_eq!(sec, [1, 1]);
            cli.write_all(&[1u8]).expect("choose None auth");
        }
    }

    let mut res = [0u8; 4];
    cli.read_exact(&mut res).expect("read SecurityResult");
    assert_eq!(u32::from_be_bytes(res), 0);

    cli.write_all(&[1u8]).expect("write ClientInit");
    let mut si = [0u8; 24];
    cli.read_exact(&mut si).expect("read ServerInit");
    let w = u16::from_be_bytes([si[0], si[1]]);
    let h = u16::from_be_bytes([si[2], si[3]]);
    let name_len = u32::from_be_bytes([si[20], si[21], si[22], si[23]]) as usize;
    let mut name = vec![0u8; name_len];
    cli.read_exact(&mut name).expect("read server name");
    (w, h)
}

fn rfb_request_full_frame(cli: &mut TcpStream, w: u16, h: u16) -> Vec<u8> {
    let mut req = [0u8; 10];
    req[0] = 3; // FramebufferUpdateRequest
    req[1] = 0; // non-incremental (full frame)
    req[6..8].copy_from_slice(&w.to_be_bytes());
    req[8..10].copy_from_slice(&h.to_be_bytes());
    cli.write_all(&req).expect("write FramebufferUpdateRequest");

    let mut hdr = [0u8; 4];
    cli.read_exact(&mut hdr).expect("read FramebufferUpdate hdr");
    assert_eq!(hdr[0], 0);
    let rects = u16::from_be_bytes([hdr[2], hdr[3]]);
    assert_eq!(rects, 1);

    let mut rhdr = [0u8; 12];
    cli.read_exact(&mut rhdr).expect("read rect header");
    let rw = u16::from_be_bytes([rhdr[4], rhdr[5]]);
    let rh = u16::from_be_bytes([rhdr[6], rhdr[7]]);
    let encoding = i32::from_be_bytes([rhdr[8], rhdr[9], rhdr[10], rhdr[11]]);
    assert_eq!((rw, rh), (w, h));
    assert_eq!(encoding, 0); // Raw

    let mut pixels = vec![0u8; (w as usize) * (h as usize) * 4];
    cli.read_exact(&mut pixels).expect("read raw pixels");
    pixels
}

fn rfb_send_pointer(cli: &mut TcpStream, mask: u8, x: u16, y: u16) {
    let mut msg = [0u8; 6];
    msg[0] = 5; // PointerEvent
    msg[1] = mask;
    msg[2..4].copy_from_slice(&x.to_be_bytes());
    msg[4..6].copy_from_slice(&y.to_be_bytes());
    cli.write_all(&msg).expect("write PointerEvent");
}

fn rfb_send_key(cli: &mut TcpStream, keysym: u32, pressed: bool) {
    let mut msg = [0u8; 8];
    msg[0] = 4; // KeyEvent
    msg[1] = u8::from(pressed);
    msg[4..8].copy_from_slice(&keysym.to_be_bytes());
    cli.write_all(&msg).expect("write KeyEvent");
}

#[test]
fn tcp_vnc_client_receives_frame_and_sends_scaled_click_and_hotkeys() {
    // Physical 1280x720 at scale 2.0 -> logical 640x360.
    let mut h = Harness::new("tcp-click", 1280, 720, 2.0, None);
    let addr = h
        .state
        .enable_remote_ephemeral("favor2026".to_string(), false)
        .expect("start ephemeral VNC host");

    // Connect TCP client so the compositor loop captures the initial frame.
    let mut cli = TcpStream::connect(addr).expect("connect VNC TCP");
    let (w, h_px) = rfb_handshake(&mut cli, Some("favor2026"));
    assert_eq!((w, h_px), (1280, 720));

    // ClientConnected wakes calloop and triggers the initial offscreen capture automatically.
    assert!(h.wait_until(Duration::from_secs(2), |h| {
        h.state.remote.has_clients() && h.captured_frames >= 1
    }));

    // Request full raw frame and verify dimensions and non-empty rendered content.
    let frame = rfb_request_full_frame(&mut cli, 1280, 720);
    assert_eq!(frame.len(), 1280 * 720 * 4);
    assert!(
        frame
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] != 0 || px[1] != 0 || px[2] != 0),
        "captured remote framebuffer should contain rendered desktop pixels"
    );

    // Click the top-right ControlCenter button in physical VNC coordinates (2x logical).
    let ctrl_rect = h
        .state
        .builtin_shell
        .top_bar()
        .expect("top bar initialized")
        .control_button_rect();
    let target_logical_x = f64::from(ctrl_rect.x + ctrl_rect.w * 0.5);
    let target_logical_y = 17.0_f64;
    let phys_x = (target_logical_x * 2.0).round() as u16;
    let phys_y = (target_logical_y * 2.0).round() as u16;

    assert!(!h.state.builtin_shell.is_control_center_open());
    rfb_send_pointer(&mut cli, 0x01, phys_x, phys_y);
    rfb_send_pointer(&mut cli, 0x00, phys_x, phys_y);

    let opened = h.wait_until(Duration::from_secs(2), |h| {
        h.state.builtin_shell.is_control_center_open()
    });
    assert!(opened, "remote TCP click should reach compositor and open ControlCenter");

    let ptr = h.state.pointer.current_location();
    assert!(
        (ptr.x - target_logical_x).abs() < 1.0 && (ptr.y - target_logical_y).abs() < 1.0,
        "remote pointer should scale physical ({phys_x}, {phys_y}) / 2.0 -> logical ({target_logical_x}, {target_logical_y}), got {ptr:?}"
    );

    // Send Escape over TCP to dismiss ControlCenter.
    rfb_send_key(&mut cli, 0xFF1B, true);
    rfb_send_key(&mut cli, 0xFF1B, false);
    assert!(
        h.wait_until(Duration::from_secs(2), |h| {
            !h.state.builtin_shell.is_control_center_open()
        }),
        "remote Escape key should dismiss ControlCenter"
    );

    // Send Super+2 hotkey over TCP -> switches active workspace from 1 to 2.
    assert_eq!(h.state.wm.workspaces.active(), 1);
    rfb_send_key(&mut cli, 0xFFEB, true); // Super_L
    rfb_send_key(&mut cli, u32::from(b'2'), true);
    rfb_send_key(&mut cli, u32::from(b'2'), false);
    rfb_send_key(&mut cli, 0xFFEB, false);
    assert!(
        h.wait_until(Duration::from_secs(2), |h| h.state.wm.workspaces.active() == 2),
        "remote Super+2 hotkey should switch workspace to 2"
    );

    drop(cli);
    assert!(h.wait_until(Duration::from_secs(2), |h| !h.state.remote.has_clients()));
}

#[test]
fn remote_client_sees_lock_screen_and_unlocks_with_password() {
    let mut h = Harness::new("tcp-lock", 640, 480, 1.0, Some("1212"));
    let addr = h
        .state
        .enable_remote_ephemeral(String::new(), false)
        .expect("start ephemeral VNC host");

    let mut cli = TcpStream::connect(addr).expect("connect VNC TCP");
    let (w, h_px) = rfb_handshake(&mut cli, None);
    assert_eq!((w, h_px), (640, 480));
    assert!(h.wait_until(Duration::from_secs(2), |h| {
        h.state.remote.has_clients() && h.captured_frames >= 1
    }));

    // Read unlocked desktop frame captured automatically on connect.
    let desktop_frame = rfb_request_full_frame(&mut cli, 640, 480);

    // Activate built-in lock screen. Nobody has asked yet, so no picture of it is made; the next
    // request gets one of the screen as it is then, not the last one made.
    h.state.lock_builtin_session();
    assert!(h.state.is_session_locked());
    std::thread::sleep(REMOTE_FRAME_INTERVAL + Duration::from_millis(15));
    assert!(!h
        .state
        .capture_remote_frame_with_renderer(&mut h.renderer, &h.output, true));
    let mut asks = cli.try_clone().unwrap();
    let reader = std::thread::spawn(move || rfb_request_full_frame(&mut asks, 640, 480));
    assert!(h.wait_until(Duration::from_secs(2), |_| reader.is_finished()));
    let lock_frame = reader.join().unwrap();

    assert_eq!(lock_frame.len(), desktop_frame.len());
    assert_ne!(
        lock_frame, desktop_frame,
        "remote framebuffer must render the lock screen instead of the desktop"
    );

    // Type password "1212" + Enter over TCP VNC KeyEvents to unlock.
    for ch in *b"1212" {
        rfb_send_key(&mut cli, u32::from(ch), true);
        rfb_send_key(&mut cli, u32::from(ch), false);
    }
    rfb_send_key(&mut cli, 0xFF0D, true); // Return
    rfb_send_key(&mut cli, 0xFF0D, false);

    let unlocked = h.wait_until(Duration::from_secs(3), |h| !h.state.is_session_locked());
    assert!(
        unlocked,
        "typing the correct password over remote VNC must unlock the session"
    );
    assert!(!h.state.builtin_shell.is_locked());

    drop(cli);
}

#[test]
fn idle_without_clients_does_zero_captures_and_live_reload_stops_host() {
    let mut h = Harness::new("idle-zero", 320, 240, 1.0, None);

    // Pick a free TCP port for favor-remote.toml.
    let probe = TcpListener::bind("127.0.0.1:0").expect("bind probe");
    let port = probe.local_addr().expect("probe addr").port().max(1024);
    drop(probe);

    let cfg_path = h.tmp_root.join("system").join("favor-remote.toml");
    std::fs::write(
        &cfg_path,
        format!("vnc_enabled = true\nvnc_port = {port}\nrdp_enabled = false\n"),
    )
    .expect("write favor-remote.toml");

    // The usual port of the session bridge belongs to the desktop this test may run on.
    h.state.remote.bridge_port = 0;
    h.state.init_remote_desktop();
    assert!(h.state.remote.is_listening());
    let bridge = h.state.remote.bridge_addr().expect("the desktop's own server");
    assert!(bridge.ip().is_loopback());
    assert!(!h.state.remote.has_clients());

    // Without clients: zero captures even if damage is reported, and zero frames recorded in idle.
    assert!(!h
        .state
        .capture_remote_frame_with_renderer(&mut h.renderer, &h.output, true));
    h.pump(120);
    assert!(!h.state.remote.needs_immediate_capture());
    assert_eq!(h.state.frame_stats.snapshot().frames, 0);

    // Live reload disabling VNC shuts down the listener cleanly.
    std::fs::write(
        &cfg_path,
        format!("vnc_enabled = false\nvnc_port = {port}\nrdp_enabled = false\n"),
    )
    .expect("disable vnc in favor-remote.toml");
    h.state.reload_remote_config();
    assert!(!h.state.remote.is_listening());
    assert!(TcpStream::connect(bridge).is_err(), "the server is closed");
}

/// Remote help would break off in sleep: the device stays awake until it ends.
#[test]
fn a_device_that_is_helped_does_not_fall_asleep() {
    let mut h = Harness::new("tcp-help-awake", 1280, 720, 1.0, None);
    let p = &mut h.state.wm.settings.power;
    (p.suspend_ac_min, p.suspend_battery_min) = (10, 10);
    let minutes = |h: &Harness| (h.state.idle_sleep_minutes(), h.state.idle.suspend_minutes());
    h.state.start_remote_help("12345678", false, "Dev").expect("start");
    assert_eq!(minutes(&h), (0, 0));
    h.state.stop_remote_help();
    assert_eq!(minutes(&h), (10, 10), "counted anew from here");
}

/// Remote help: the badge is shown while it goes on, Ctrl+Alt+Esc ends it and cuts the viewer off.
#[test]
fn remote_help_shows_a_badge_and_ends_by_shortcut() {
    let mut h = Harness::new("tcp-help", 1280, 720, 1.0, None);
    assert!(h.state.start_remote_help("short", false, "Dev").is_err());
    let addr = h.state.start_remote_help("12345678", false, "Dev").expect("start");
    assert!(h.state.is_remote_help_active());
    let mut cli = TcpStream::connect(addr).expect("connect");
    rfb_handshake(&mut cli, Some("12345678"));
    assert!(h.wait_until(Duration::from_secs(2), |h| h.state.remote.has_clients()));
    // A change of the remote desktop settings does not end it.
    h.state.reload_remote_config();
    assert!(h.state.remote.has_clients());
    for (k, down) in [(0xFFE3, true), (0xFFE9, true), (0xFF1B, true)] {
        rfb_send_key(&mut cli, k, down);
    }
    assert!(h.wait_until(Duration::from_secs(3), |h| !h.state.is_remote_help_active()));
    assert!(h.wait_until(Duration::from_secs(3), |h| !h.state.remote.has_clients()));
    assert!(TcpStream::connect(addr).is_err(), "the server is closed");

    // The viewer leaves: the badge goes too.
    let addr = h.state.start_remote_help("12345678", true, "Dev").expect("start");
    let mut cli = TcpStream::connect(addr).expect("connect");
    rfb_handshake(&mut cli, Some("12345678"));
    assert!(h.wait_until(Duration::from_secs(2), |h| h.state.remote.has_clients()));
    drop(cli);
    assert!(h.wait_until(Duration::from_secs(3), |h| !h.state.is_remote_help_active()));
}

/// The person and the administrator have an arrow each, and neither pulls the other's.
#[test]
fn remote_help_has_two_mice() {
    use favor_remote::RemoteInputEvent as Ev;
    let mut h = Harness::new("tcp-help-mice", 1280, 720, 1.0, None);
    let addr = h.state.start_remote_help("12345678", false, "Dev").expect("start");
    let mut cli = TcpStream::connect(addr).expect("connect");
    rfb_handshake(&mut cli, Some("12345678"));
    assert!(h.wait_until(Duration::from_secs(2), |h| h.state.remote.has_clients()));
    let at = |h: &Harness| { let p = h.state.pointer.current_location(); (p.x.round() as i32, p.y.round() as i32) };
    let pressed = |h: &Harness| h.state.pointer.current_pressed().len();
    let click = |h: &mut Harness, pressed| h.state.inject_remote(Ev::PointerButton { button: 0x110, pressed });

    // The person moves: the administrator's mouse does not pull the pointer away.
    h.state.inject_pointer_at((300.0, 300.0).into());
    rfb_send_pointer(&mut cli, 0, 700, 500);
    h.pump(100);
    assert_eq!(at(&h), (300, 300));
    // A click of the administrator lands where their arrow is.
    rfb_send_pointer(&mut cli, 1, 700, 500);
    assert!(h.wait_until(Duration::from_secs(2), |h| pressed(h) == 1));
    assert_eq!(at(&h), (700, 500));
    // They hold the button: a movement of the person does not break that, however long it takes.
    h.pump(600);
    h.state.inject_pointer_at((310.0, 320.0).into());
    assert_eq!((at(&h), pressed(&h)), ((700, 500), 1));
    // The person's press does: it lands at the person's arrow, and what was held is let go.
    click(&mut h, true);
    assert_eq!((at(&h), pressed(&h)), ((310, 320), 1));
    // The administrator's release comes late and releases nothing of the person's; nor does a press
    // of theirs go through while the person holds the button.
    rfb_send_pointer(&mut cli, 0, 710, 510);
    h.pump(100);
    assert_eq!((at(&h), pressed(&h)), ((310, 320), 1));
    rfb_send_pointer(&mut cli, 1, 710, 510);
    rfb_send_pointer(&mut cli, 0, 710, 510);
    h.pump(100);
    assert_eq!((at(&h), pressed(&h)), ((310, 320), 1));
    click(&mut h, false);
    assert_eq!(pressed(&h), 0);
    // At rest the pointer goes to whoever moves.
    h.pump(600);
    rfb_send_pointer(&mut cli, 1, 800, 400);
    assert!(h.wait_until(Duration::from_secs(2), |h| pressed(h) == 1));
    assert_eq!(at(&h), (800, 400));
    // The end: nothing stays pressed, the pointer is where the person left it.
    h.state.stop_remote_help();
    assert_eq!((at(&h), pressed(&h)), ((310, 320), 0));
}
