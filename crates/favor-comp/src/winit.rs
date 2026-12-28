use std::{
    path::Path,
    sync::{atomic::Ordering, Mutex},
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::{dmabuf::Dmabuf, Fourcc, Modifier},
        egl::EGLDevice,
        renderer::{
            damage::{Error as OutputDamageTrackerError, OutputDamageTracker},
            element::{memory::MemoryRenderBuffer, AsRenderElements},
            gles::GlesRenderer,
            ImportDma, ImportEgl, ImportMemWl,
        },
        winit::{self, WinitEvent, WinitGraphicsBackend},
        SwapBuffersError,
    },
    delegate_dmabuf,
    input::{
        keyboard::LedState,
        pointer::{CursorIcon, CursorImageAttributes, CursorImageStatus},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{
            channel,
            timer::{TimeoutAction, Timer},
            EventLoop, RegistrationToken,
        },
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback,
        wayland_server::{protocol::wl_surface, Display},
    },
    utils::{IsAlive, Point, Scale, Transform},
    wayland::{
        compositor,
        dmabuf::{
            DmabufFeedback, DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier,
        },
        presentation::Refresh,
    },
};
use tracing::{error, info, warn};

use crate::{
    display::{DisplayMode, OutputInfo},
    drawing::PointerElement,
    frame_stats::BackendKind,
    remote::RemoteCapturePlan,
    render::{
        capture_recording_frame, capture_targets_for_output, fulfill_screencopies,
        output_elements_for_capture, prepare_window_snapshots, render_output, CustomRenderElements,
    },
    screenshot::ScreenshotRenderer,
    state::{take_presentation_feedback, Backend, FavorState},
    supervisor::{spawn_client_supervisor, spawn_installer_supervisor},
};

pub const OUTPUT_NAME: &str = "winit";

pub struct WinitData {
    backend: WinitGraphicsBackend<GlesRenderer>,
    damage_tracker: OutputDamageTracker,
    dmabuf_state: (DmabufState, DmabufGlobal, Option<DmabufFeedback>),
    render_node_dev_id: Option<u64>,
    pointer_element: PointerElement,
    pointer_image: crate::cursor::Cursor,
    pointer_images: Vec<(xcursor::parser::Image, MemoryRenderBuffer)>,
    full_redraw: u8,
    anim_timer: Option<RegistrationToken>,
}

impl DmabufHandler for FavorState<WinitData> {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.backend_data.dmabuf_state.0
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        if self
            .backend_data
            .backend
            .renderer()
            .import_dmabuf(&dmabuf, None)
            .is_ok()
        {
            let _ = notifier.successful::<FavorState<WinitData>>();
        } else {
            notifier.failed();
        }
    }
}
delegate_dmabuf!(FavorState<WinitData>);

impl Backend for WinitData {
    fn seat_name(&self) -> String {
        String::from("winit")
    }
    fn reset_buffers(&mut self, _output: &Output) {
        self.full_redraw = 4;
    }
    fn early_import(&mut self, _surface: &wl_surface::WlSurface) {}
    fn update_led_state(&mut self, _led_state: LedState) {}
    fn compose_output_transform(&self, logical: Transform) -> Transform {
        match logical {
            Transform::Normal => Transform::Flipped180,
            Transform::_90 => Transform::Flipped270,
            Transform::_180 => Transform::Flipped,
            Transform::_270 => Transform::Flipped90,
            other => other,
        }
    }
    fn screencopy_dmabuf_device(&self) -> Option<u64> {
        self.render_node_dev_id
    }
    fn screencopy_dmabuf_formats(&self) -> Vec<(u32, Vec<u64>)> {
        if self.render_node_dev_id.is_none() {
            return Vec::new();
        }
        let mods = vec![u64::from(Modifier::Linear), u64::from(Modifier::Invalid)];
        vec![
            (Fourcc::Xrgb8888 as u32, mods.clone()),
            (Fourcc::Argb8888 as u32, mods.clone()),
            (Fourcc::Xbgr8888 as u32, mods.clone()),
            (Fourcc::Abgr8888 as u32, mods),
        ]
    }
}

pub fn run_winit(socket_name: &str, exec_cmd: Option<String>, installer_mode: bool) {
    let mut event_loop = EventLoop::try_new().expect("Failed to create event loop");
    let display = Display::new().expect("Failed to create Wayland display");
    let mut display_handle = display.handle();

    let (mut backend, winit) = match winit::init::<GlesRenderer>() {
        Ok(ret) => ret,
        Err(err) => {
            error!("Failed to initialize Winit backend: {}", err);
            return;
        }
    };
    let size = backend.window_size();

    let mode = Mode {
        size,
        refresh: 60_000,
    };
    let output = Output::new(
        OUTPUT_NAME.to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "FavorOS".into(),
            model: "Winit".into(),
        },
    );
    let _global = output.create_global::<FavorState<WinitData>>(&display.handle());
    output.change_current_state(Some(mode), Some(Transform::Flipped180), None, Some((0, 0).into()));
    output.set_preferred(mode);

    let render_node = EGLDevice::device_for_display(backend.renderer().egl_context().display())
        .and_then(|device| device.try_get_render_node());

    let render_node_dev_id = render_node
        .as_ref()
        .ok()
        .and_then(|n| *n)
        .map(|node| node.dev_id());

    let dmabuf_default_feedback = match render_node {
        Ok(Some(node)) => {
            let dmabuf_formats = backend.renderer().dmabuf_formats();
            DmabufFeedbackBuilder::new(node.dev_id(), dmabuf_formats)
                .build()
                .ok()
        }
        Ok(None) => {
            warn!("Failed to query render node, dmabuf will use v3");
            None
        }
        Err(err) => {
            warn!(?err, "Failed to query EGL device for display, dmabuf will use v3");
            None
        }
    };

    let dmabuf_state = if let Some(default_feedback) = dmabuf_default_feedback {
        let mut dmabuf_state = DmabufState::new();
        let dmabuf_global = dmabuf_state.create_global_with_default_feedback::<FavorState<WinitData>>(
            &display.handle(),
            &default_feedback,
        );
        (dmabuf_state, dmabuf_global, Some(default_feedback))
    } else {
        let dmabuf_formats = backend.renderer().dmabuf_formats();
        let mut dmabuf_state = DmabufState::new();
        let dmabuf_global =
            dmabuf_state.create_global::<FavorState<WinitData>>(&display.handle(), dmabuf_formats);
        (dmabuf_state, dmabuf_global, None)
    };

    if backend.renderer().bind_wl_display(&display.handle()).is_ok() {
        info!("EGL hardware acceleration enabled");
    }

    let data = WinitData {
        backend,
        damage_tracker: OutputDamageTracker::from_output(&output),
        dmabuf_state,
        render_node_dev_id,
        pointer_element: PointerElement::default(),
        pointer_image: crate::cursor::Cursor::load(),
        pointer_images: Vec::new(),
        full_redraw: 1,
        anim_timer: None,
    };

    let mut state = FavorState::init_with_mode(
        display,
        event_loop.handle(),
        data,
        socket_name,
        BackendKind::Winit,
        installer_mode,
    );
    state
        .shm_state
        .update_formats(state.backend_data.backend.renderer().shm_formats());
    state.space.map_output(&output, (0, 0));
    let winit_mode = DisplayMode {
        width: size.w.max(1) as u32,
        height: size.h.max(1) as u32,
        refresh_mhz: 60_000,
        preferred: true,
    };
    state.display_state.upsert(OutputInfo {
        name: OUTPUT_NAME.to_string(),
        make: "FavorOS".to_string(),
        model: "Winit".to_string(),
        physical_mm: (0, 0),
        enabled: true,
        primary: true,
        current: Some(winit_mode),
        modes: vec![winit_mode],
        scale: 1.0,
        transform: "normal".to_string(),
        position: (0, 0),
        explicit_position: None,
        vrr_capable: false,
        vrr: false,
    });
    state.sync_remote_output_size();

    let output_for_events = output.clone();
    event_loop
        .handle()
        .insert_source(winit, move |event, _, state| match event {
            WinitEvent::Resized { size, .. } => {
                state.space.map_output(&output_for_events, (0, 0));
                let mode = Mode {
                    size,
                    refresh: 60_000,
                };
                if let Some(old_mode) = output_for_events.current_mode() {
                    if old_mode != mode {
                        output_for_events.delete_mode(old_mode);
                    }
                }
                output_for_events.change_current_state(Some(mode), None, None, None);
                output_for_events.set_preferred(mode);
                let dm = DisplayMode {
                    width: size.w.max(1) as u32,
                    height: size.h.max(1) as u32,
                    refresh_mhz: 60_000,
                    preferred: true,
                };
                if let Some(info) = state.display_state.get_mut(OUTPUT_NAME) {
                    info.current = Some(dm);
                    info.modes = vec![dm];
                }
                state.session_lock.reconfigure_output(&output_for_events);
                state.wm_relayout_for_work_area_change(&output_for_events);
                state.wm.sync_locations_from_space(&state.space);
                state.sync_space_stack_order();
                state.sync_remote_output_size();
                state.backend_data.full_redraw = 4;
                state.mark_dirty();
            }
            WinitEvent::Input(event) => state.process_input_event_windowed(event, OUTPUT_NAME),
            WinitEvent::Focus(false) => state.release_all_keys(),
            WinitEvent::CloseRequested => state.running.store(false, Ordering::SeqCst),
            WinitEvent::Redraw => {
                state.backend_data.full_redraw = state.backend_data.full_redraw.max(1);
                state.mark_dirty();
            }
            WinitEvent::Focus(true) => {}
        })
        .expect("Failed to register winit event source");

    if installer_mode {
        let installer_cmd = exec_cmd.unwrap_or_else(|| {
            if Path::new("/usr/bin/favor-install").exists() {
                "/usr/bin/favor-install".to_string()
            } else {
                "favor-install".to_string()
            }
        });
        let (tx, rx) = channel::channel::<()>();
        if let Err(err) = event_loop.handle().insert_source(rx, |evt, _, data| {
            if let channel::Event::Msg(()) = evt {
                data.exit_installer_mode();
            }
        }) {
            warn!(%err, "Failed to register installer transition channel");
        }
        spawn_installer_supervisor(installer_cmd, state.socket_name.clone(), state.running.clone(), tx);
    } else {
        if let Some(cmd) = exec_cmd {
            spawn_client_supervisor(cmd, state.socket_name.clone(), state.running.clone());
        }
        state.run_autostart_once();
    }

    info!("Winit backend initialized, starting event loop");

    // Draw initial background frame before entering idle wait.
    if state.take_dirty() {
        render_winit(&mut state, &output);
    }
    if let Err(err) = display_handle.flush_clients() {
        warn!("Failed to flush Wayland clients: {err}");
    }

    while state.running.load(Ordering::SeqCst) {
        if let Err(err) = event_loop.dispatch(None, &mut state) {
            error!("Event loop error: {err}");
            state.running.store(false, Ordering::SeqCst);
            break;
        }

        let had_dead_windows = state.wm_cleanup_dead_windows();
        let had_dead_lock = state.session_lock.prune_dead_surfaces();
        let had_dead_cursor = matches!(&state.cursor_status, CursorImageStatus::Surface(s) if !s.alive());
        if had_dead_cursor {
            state.cursor_status = CursorImageStatus::default_named();
        }
        state.sync_idle_inhibitors();
        state.space.refresh();
        state.popups.cleanup();
        state.osk_update();
        if had_dead_windows || had_dead_cursor || had_dead_lock {
            state.mark_dirty();
        }

        state.reap_children();
        state.check_recording_health();
        if state.take_dirty()
            || state.screenshots.has_any_pending()
            || state.screencopy.has_immediate_pending()
            || state.remote.needs_immediate_capture()
            || state.recording.needs_immediate_capture()
        {
            render_winit(&mut state, &output);
        }

        if let Err(err) = display_handle.flush_clients() {
            warn!("Failed to flush Wayland clients: {err}");
        }
    }
}

fn render_winit(state: &mut FavorState<WinitData>, output: &Output) {
    if let Some(tok) = state.backend_data.anim_timer.take() {
        state.handle.remove(tok);
    }
    let render_start = Instant::now();
    let now = state.clock.now();
    let frame_target = now
        + output
            .current_mode()
            .map(|mode| Duration::from_secs_f64(1_000f64 / mode.refresh as f64))
            .unwrap_or_default();
    state.advance_animations_for_output(frame_target.into(), output);
    state.pre_repaint(output, frame_target);

    if matches!(&state.cursor_status, CursorImageStatus::Surface(surface) if !surface.alive()) {
        state.cursor_status = CursorImageStatus::default_named();
    }
    let effective_cursor = state.effective_cursor_status();
    let cursor_visible = !matches!(
        effective_cursor,
        CursorImageStatus::Surface(_) | CursorImageStatus::Hidden
    );

    let scale = Scale::from(output.current_scale().fractional_scale());
    let cursor_hotspot = if let CursorImageStatus::Surface(ref surface) = effective_cursor {
        compositor::with_states(surface, |states| {
            states
                .data_map
                .get::<Mutex<CursorImageAttributes>>()
                .and_then(|attrs| attrs.lock().ok())
                .map(|attrs| attrs.hotspot)
                .unwrap_or_default()
        })
    } else {
        (0, 0).into()
    };
    let cursor_pos = state.drawn_pointer_location();
    state.wm.magnifier.center = cursor_pos;

    state
        .backend_data
        .pointer_element
        .set_status(effective_cursor.clone());
    state.backend_data.full_redraw = state.backend_data.full_redraw.saturating_sub(1);

    let age = if state.backend_data.full_redraw > 0 {
        0
    } else {
        state.backend_data.backend.buffer_age().unwrap_or(0)
    };

    let primary_output_name = state.shell_primary_output_name();
    // Render dirty built-in Slint layers and offscreen thumbnails BEFORE `backend.bind()` so EGL
    // context/FBO switches cannot unbind the winit window surface.
    {
        let output_phys_size = output
            .current_mode()
            .map(|mode| output.current_transform().transform_size(mode.size))
            .unwrap_or_default();
        let output_name = output.name();
        prepare_window_snapshots(
            state.backend_data.backend.renderer(),
            &mut state.wm,
            &mut state.shader_cache,
            scale,
        );
        state.background.prepare_render(
            state.backend_data.backend.renderer(),
            &mut state.shader_cache,
            &output_name,
            output_phys_size,
        );
        let output_geo = state.space.output_geometry(output);
        if let Some(output_geo) = output_geo {
            state.builtin_shell.capture_pending_thumbnails(
                output,
                output_geo,
                primary_output_name.as_deref(),
                &state.space,
                &state.wm,
                &mut state.background,
                &mut state.shader_cache,
                state.backend_data.backend.renderer(),
            );
            let active_ws = state.wm.workspaces.active();
            let ws_count = state.wm.workspaces.count();
            let ws_slide_dx = state.wm.workspaces.active_slide_dx(output_geo.size.w as f64);
            let active_app = state.shell_active_app_label();
            let (_, layout_short) = state.current_layout_info();
            let windows = state.shell_window_summaries();
            let root = state.wm.config_root().to_path_buf();
            let now: Duration = state.clock.now().into();
            let params = crate::builtin_shell::ShellRenderParams {
                output,
                output_geo,
                primary_name: primary_output_name.as_deref(),
                favor_root: &root,
                settings: &state.wm.settings,
                active_ws,
                ws_count,
                ws_slide_dx,
                active_app: &active_app,
                layout_short: &layout_short,
                windows: &windows,
                now,
            };
            let just_created = state
                .builtin_shell
                .prepare_render(&params, state.backend_data.backend.renderer());
            if just_created {
                state.schedule_shell_clock_timer();
                state.ensure_desktop_inotify_watcher();
                state.sync_dock_visibility();
            }
            state.sync_shell_slint_timer();
        }
    }

    let render_res = {
        let WinitData {
            backend,
            damage_tracker,
            pointer_element,
            ..
        } = &mut state.backend_data;
        let space = &state.space;
        let wm = &state.wm;
        let session_lock = &state.session_lock;
        let builtin_shell = &state.builtin_shell;
        let background = &mut state.background;
        let shader_cache = &mut state.shader_cache;
        let dnd_icon = state.dnd_icon.as_ref();
        let show_window_preview = state.show_window_preview;

        let output_res = backend.bind().and_then(|(renderer, mut fb)| {
            let mut elements = Vec::<CustomRenderElements<GlesRenderer>>::new();

            elements.extend(
                pointer_element.render_elements(
                    renderer,
                    (cursor_pos - cursor_hotspot.to_f64())
                        .to_physical(scale)
                        .to_i32_round(),
                    scale,
                    1.0,
                ),
            );

            if crate::drawing::launch_fx_allowed(
                &effective_cursor,
                session_lock.is_locked() || builtin_shell.is_locked(),
            ) {
                crate::render::push_launch_fx_element(
                    &mut elements,
                    wm,
                    cursor_pos,
                    scale,
                    renderer,
                    shader_cache,
                );
            }

            if !session_lock.is_locked() {
                if let Some(icon) = dnd_icon {
                    let dnd_icon_pos = (cursor_pos + icon.offset.to_f64())
                        .to_physical(scale)
                        .to_i32_round();
                    if icon.surface.alive() {
                        elements.extend(AsRenderElements::<GlesRenderer>::render_elements(
                            &smithay::desktop::space::SurfaceTree::from_surface(&icon.surface),
                            renderer,
                            dnd_icon_pos,
                            scale,
                            1.0,
                        ));
                    }
                }
            }

            render_output(
                output,
                space,
                wm,
                session_lock,
                builtin_shell,
                primary_output_name.as_deref(),
                elements,
                background,
                shader_cache,
                renderer,
                &mut fb,
                damage_tracker,
                age,
                show_window_preview,
            )
            .map_err(|err| match err {
                OutputDamageTrackerError::Rendering(err) => err.into(),
                OutputDamageTrackerError::OutputNoMode(err) => SwapBuffersError::ContextLost(Box::new(err)),
            })
        });

        match output_res {
            Ok(render_output_result) => {
                let has_rendered = render_output_result.damage.is_some();
                if let Some(damage) = render_output_result.damage {
                    if let Err(err) = backend.submit(Some(damage)) {
                        warn!("Failed to submit buffer: {}", err);
                    }
                }
                backend.window().set_cursor_visible(cursor_visible);
                Ok((has_rendered, render_output_result.states))
            }
            Err(err) => Err(err),
        }
    };

    match render_res {
        Ok((has_rendered, states)) => {
            if state.session_lock.is_locked() {
                state.session_lock.confirm_lock();
            }
            if has_rendered {
                state.record_frame(render_start.elapsed());
                let lock_wl = state
                    .session_lock
                    .surface_for_output(output)
                    .map(|s| s.wl_surface());
                let mut output_presentation_feedback = take_presentation_feedback(
                    output,
                    &state.space,
                    lock_wl,
                    &state.wm.x11_overrides,
                    &states,
                );
                output_presentation_feedback.presented(
                    frame_target,
                    output
                        .current_mode()
                        .map(|mode| Refresh::fixed(Duration::from_secs_f64(1_000f64 / mode.refresh as f64)))
                        .unwrap_or(Refresh::Unknown),
                    0,
                    wp_presentation_feedback::Kind::Vsync,
                );
            }

            state.post_repaint(output, frame_target, None, &states);

            let output_name = output.name();
            let capture_targets = state.screenshots.targets_for_output(&output_name);
            let output_copies = state
                .screencopy
                .take_ready_for_output(&output_name, has_rendered);
            let toplevel_copies = state.screencopy.take_ready_toplevels(has_rendered);
            let remote_now = Instant::now();
            let remote_capture_now = match state.remote.plan_capture(has_rendered, remote_now) {
                RemoteCapturePlan::CaptureNow => true,
                RemoteCapturePlan::Defer(delay) => {
                    state.schedule_remote_throttle_timer(delay);
                    false
                }
                RemoteCapturePlan::Skip => false,
            };

            let recording_active_here = state.recording.is_active_for_output(&output_name);

            if !capture_targets.is_empty()
                || !output_copies.is_empty()
                || !toplevel_copies.is_empty()
                || remote_capture_now
                || recording_active_here
            {
                let named_icon = match effective_cursor {
                    CursorImageStatus::Named(icon) => icon,
                    _ => CursorIcon::Default,
                };
                let frame = state
                    .backend_data
                    .pointer_image
                    .get_image(named_icon, 1, state.clock.now().into());
                let default_cursor_hotspot = Point::from((frame.xhot as i32, frame.yhot as i32));
                let pointer_images = &mut state.backend_data.pointer_images;
                let pointer_buffer = pointer_images
                    .iter()
                    .find_map(|(img, buf)| (img == &frame).then(|| buf.clone()))
                    .unwrap_or_else(|| {
                        let buf = MemoryRenderBuffer::from_slice(
                            &frame.pixels_rgba,
                            Fourcc::Abgr8888,
                            (frame.width as i32, frame.height as i32),
                            1,
                            Transform::Normal,
                            None,
                        );
                        if pointer_images.len() >= 64 {
                            pointer_images.remove(0);
                        }
                        pointer_images.push((frame, buf.clone()));
                        buf
                    });

                let mut shot_pointer = PointerElement::default();
                shot_pointer.set_buffer(pointer_buffer);
                shot_pointer.set_status(effective_cursor.clone());

                let shot_hotspot = match effective_cursor {
                    CursorImageStatus::Surface(_) => cursor_hotspot,
                    CursorImageStatus::Named(_) => default_cursor_hotspot,
                    CursorImageStatus::Hidden => (0, 0).into(),
                };

                let renderer = state.backend_data.backend.renderer();
                let mut custom_elements = Vec::<CustomRenderElements<GlesRenderer>>::new();
                custom_elements.extend(shot_pointer.render_elements(
                    renderer,
                    (cursor_pos - shot_hotspot.to_f64())
                        .to_physical(scale)
                        .to_i32_round(),
                    scale,
                    1.0,
                ));
                if crate::drawing::launch_fx_allowed(
                    &effective_cursor,
                    state.session_lock.is_locked() || state.builtin_shell.is_locked(),
                ) {
                    crate::render::push_launch_fx_element(
                        &mut custom_elements,
                        &state.wm,
                        cursor_pos,
                        scale,
                        renderer,
                        &mut state.shader_cache,
                    );
                }
                if !state.session_lock.is_locked() {
                    if let Some(icon) = state.dnd_icon.as_ref() {
                        let dnd_icon_pos = (cursor_pos + icon.offset.to_f64())
                            .to_physical(scale)
                            .to_i32_round();
                        if icon.surface.alive() {
                            custom_elements.extend(AsRenderElements::<GlesRenderer>::render_elements(
                                &smithay::desktop::space::SurfaceTree::from_surface(&icon.surface),
                                renderer,
                                dnd_icon_pos,
                                scale,
                                1.0,
                            ));
                        }
                    }
                }

                let (elements, clear_color) = output_elements_for_capture(
                    output,
                    &state.space,
                    &state.wm,
                    &state.session_lock,
                    &state.builtin_shell,
                    primary_output_name.as_deref(),
                    custom_elements,
                    &mut state.background,
                    &mut state.shader_cache,
                    renderer,
                    state.show_window_preview,
                );
                let shot_results = if !capture_targets.is_empty() {
                    capture_targets_for_output(
                        renderer,
                        output,
                        &state.space,
                        &state.wm,
                        &state.session_lock,
                        &state.builtin_shell,
                        primary_output_name.as_deref(),
                        &mut state.background,
                        &mut state.shader_cache,
                        state.show_window_preview,
                        &elements,
                        clear_color,
                        &capture_targets,
                    )
                } else {
                    Vec::new()
                };
                if !output_copies.is_empty() || !toplevel_copies.is_empty() {
                    let pres_time: Duration = frame_target.into();
                    fulfill_screencopies(
                        renderer,
                        output,
                        &state.space,
                        &state.wm,
                        &state.session_lock,
                        &state.builtin_shell,
                        primary_output_name.as_deref(),
                        &mut state.background,
                        &mut state.shader_cache,
                        state.show_window_preview,
                        &elements,
                        clear_color,
                        output_copies,
                        toplevel_copies,
                        pres_time,
                    );
                }
                if remote_capture_now {
                    match renderer.capture_output_rgba(output, &elements, clear_color) {
                        Ok((width, height, rgba)) => {
                            state.remote.publish_rgba(width, height, &rgba, remote_now);
                        }
                        Err(err) => {
                            warn!(output = %output_name, %err, "Failed to capture remote desktop frame");
                            state.remote.clear_force_capture();
                        }
                    }
                }
                let record_defer = if recording_active_here {
                    capture_recording_frame(
                        renderer,
                        output,
                        &state.space,
                        &state.wm,
                        &state.session_lock,
                        &state.builtin_shell,
                        primary_output_name.as_deref(),
                        &mut state.background,
                        &mut state.shader_cache,
                        state.show_window_preview,
                        &elements,
                        clear_color,
                        &mut state.recording,
                        Instant::now(),
                    )
                } else {
                    None
                };
                if let Some(delay) = record_defer {
                    state.schedule_recording_frame_timer(delay);
                }
                if !shot_results.is_empty() {
                    state.complete_screenshot_output(&output_name, &shot_results);
                }
            }

            let frame_duration = output
                .current_mode()
                .map(|mode| Duration::from_secs_f64(1_000f64 / mode.refresh as f64))
                .unwrap_or_else(|| Duration::from_millis(16));
            let next_timer_delay = if state.has_active_animations() {
                Some(frame_duration)
            } else if state.needs_wallpaper_animation_for_output(output) {
                let refresh_mhz = output
                    .current_mode()
                    .map(|m| m.refresh.max(0) as u32)
                    .unwrap_or(60_000);
                if state.background.vblanks_per_frame(refresh_mhz) <= 1 {
                    Some(frame_duration)
                } else {
                    Some(
                        state
                            .background
                            .delay_until_next_live_frame(frame_target.into(), refresh_mhz)
                            .max(Duration::from_millis(1)),
                    )
                }
            } else {
                None
            };
            if let Some(delay) = next_timer_delay {
                if state.backend_data.anim_timer.is_none() {
                    if let Ok(token) = state
                        .handle
                        .insert_source(Timer::from_duration(delay), |_, _, data| {
                            data.backend_data.anim_timer = None;
                            data.mark_dirty();
                            TimeoutAction::Drop
                        })
                    {
                        state.backend_data.anim_timer = Some(token);
                    }
                }
            }
        }
        Err(SwapBuffersError::ContextLost(err)) => {
            error!("Critical rendering error: {}", err);
            state.running.store(false, Ordering::SeqCst);
        }
        Err(err) => warn!("Rendering error: {}", err),
    }
}
