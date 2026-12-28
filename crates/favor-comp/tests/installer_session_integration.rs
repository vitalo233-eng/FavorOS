use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use smithay::{
    backend::renderer::pixman::PixmanRenderer,
    input::keyboard::LedState,
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale as OutputScale, Subpixel},
    reexports::{
        calloop::{channel, EventLoop},
        wayland_server::{protocol::wl_surface::WlSurface, Display},
    },
    utils::{Point, Rectangle, Size, Transform},
};

use favor_comp::{
    builtin_shell::{ShellLayerId, BUILTIN_TOP_BAR_HEIGHT},
    display::{DisplayMode, OutputInfo},
    frame_stats::BackendKind,
    state::{Backend, FavorState},
    supervisor::spawn_installer_supervisor,
};

const OUTPUT_NAME: &str = "Virtual-1";
const PHYS_W: i32 = 1280;
const PHYS_H: i32 = 720;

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

struct TestHarness {
    event_loop: EventLoop<'static, FavorState<HeadlessBackend>>,
    state: FavorState<HeadlessBackend>,
    output: Output,
    renderer: PixmanRenderer,
    temp_root: PathBuf,
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.temp_root);
    }
}

impl TestHarness {
    fn new(label: &str) -> Self {
        let temp_root = std::env::temp_dir().join(format!(
            "favor-installer-test-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_root);
        std::fs::create_dir_all(temp_root.join("system")).expect("create system dir");
        std::env::set_var("FAVOR_ROOT", &temp_root);
        std::env::set_var("XDG_CONFIG_HOME", temp_root.join("xdg_config"));

        let event_loop = EventLoop::try_new().expect("create event loop");
        let display = Display::new().expect("create display");
        let mut state = FavorState::init_headless(
            display,
            event_loop.handle(),
            HeadlessBackend,
            BackendKind::Pixman,
        );

        let output = Output::new(
            OUTPUT_NAME.to_string(),
            PhysicalProperties {
                size: (320, 180).into(),
                subpixel: Subpixel::Unknown,
                make: "FavorOS".into(),
                model: "Virtual".into(),
            },
        );
        let mode = OutputMode {
            size: (PHYS_W, PHYS_H).into(),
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
        state.display_state.upsert(OutputInfo {
            name: OUTPUT_NAME.to_string(),
            make: "FavorOS".to_string(),
            model: "Virtual".to_string(),
            physical_mm: (320, 180),
            enabled: true,
            primary: true,
            current: Some(DisplayMode {
                width: PHYS_W as u32,
                height: PHYS_H as u32,
                refresh_mhz: 60_000,
                preferred: true,
            }),
            modes: vec![DisplayMode {
                width: PHYS_W as u32,
                height: PHYS_H as u32,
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
            .enable_headless_shell(PHYS_W as u32, 1.0)
            .expect("enable headless shell");
        let renderer = PixmanRenderer::new().expect("pixman renderer");

        Self {
            event_loop,
            state,
            output,
            renderer,
            temp_root,
        }
    }
}

#[test]
fn installer_mode_hides_shell_and_transitions_cleanly_to_desktop() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = TestHarness::new("transition");
    let out_geo = Rectangle::from_size(Size::from((PHYS_W, PHYS_H)));

    h.state.enter_installer_mode();
    assert!(h.state.is_installer_mode());
    assert_eq!(h.state.wm.top_panel_height, 0);
    assert_eq!(h.state.work_area_for_output(&h.output), out_geo);

    // Prepare render in installer mode: TopBar, Dock, Desktop, Overview stay hidden.
    h.state.prepare_shell_render(&h.output, &mut h.renderer);
    let primary = h.state.shell_primary_output_name();
    assert!(h
        .state
        .builtin_shell
        .render_element_for_output(&h.output, primary.as_deref(), &mut h.renderer)
        .is_none());
    assert!(h
        .state
        .builtin_shell
        .render_dock_element(&h.output, primary.as_deref(), &mut h.renderer)
        .is_none());
    assert!(h
        .state
        .builtin_shell
        .render_desktop_element(&h.output, primary.as_deref(), &mut h.renderer)
        .is_none());

    // Overview & popovers & lock screen are blocked in installer mode.
    h.state.open_overview(0);
    assert!(!h.state.builtin_shell.is_overview_open());
    h.state.open_control_center();
    assert!(!h.state.builtin_shell.is_control_center_open());
    h.state.lock_builtin_session();
    assert!(!h.state.is_session_locked());

    // Pointer hits on top bar and dock areas pass through in installer mode.
    assert!(h
        .state
        .shell_layer_under(&h.output, out_geo, Point::from((640.0, 10.0)))
        .is_none());
    assert!(h
        .state
        .shell_layer_under(&h.output, out_geo, Point::from((640.0, 700.0)))
        .is_none());

    // Transition to normal desktop (as triggered by `favor-install` exiting with code 3).
    h.state.exit_installer_mode();
    assert!(!h.state.is_installer_mode());
    assert_eq!(h.state.wm.top_panel_height, BUILTIN_TOP_BAR_HEIGHT);
    let normal_work = h.state.work_area_for_output(&h.output);
    assert!(normal_work.loc.y >= BUILTIN_TOP_BAR_HEIGHT);
    assert!(normal_work.size.h < PHYS_H);

    // Next render brings up TopBar, Dock, Desktop and re-enables interactive shell layers.
    h.state.prepare_shell_render(&h.output, &mut h.renderer);
    assert!(h
        .state
        .builtin_shell
        .render_element_for_output(&h.output, primary.as_deref(), &mut h.renderer)
        .is_some());
    assert!(h
        .state
        .builtin_shell
        .render_dock_element(&h.output, primary.as_deref(), &mut h.renderer)
        .is_some());
    assert!(h
        .state
        .builtin_shell
        .render_desktop_element(&h.output, primary.as_deref(), &mut h.renderer)
        .is_some());
    assert_eq!(
        h.state
            .shell_layer_under(&h.output, out_geo, Point::from((640.0, 10.0)))
            .map(|(l, _)| l),
        Some(ShellLayerId::TopBar)
    );
}

#[test]
fn installer_supervisor_exit_code_3_triggers_desktop_transition() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut h = TestHarness::new("supervisor-exit-3");
    h.state.enter_installer_mode();

    let (tx, rx) = channel::channel::<()>();
    h.event_loop
        .handle()
        .insert_source(rx, |evt, _, data| {
            if let channel::Event::Msg(()) = evt {
                data.exit_installer_mode();
            }
        })
        .expect("insert channel");

    let running = Arc::new(AtomicBool::new(true));
    spawn_installer_supervisor(
        "/bin/sh -c 'exit 3'".to_string(),
        "favor-test-0".to_string(),
        running.clone(),
        tx,
    );

    // Wait up to 3 seconds for the child to exit with code 3 and trigger `exit_installer_mode`.
    for _ in 0..60 {
        h.event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut h.state)
            .expect("dispatch");
        if !h.state.is_installer_mode() {
            break;
        }
    }
    running.store(false, Ordering::SeqCst);

    assert!(
        !h.state.is_installer_mode(),
        "exit code 3 from installer must transition compositor to normal desktop session"
    );
    assert_eq!(h.state.wm.top_panel_height, BUILTIN_TOP_BAR_HEIGHT);
}
