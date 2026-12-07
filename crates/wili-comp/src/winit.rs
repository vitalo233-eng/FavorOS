use std::{
    sync::{atomic::Ordering, Mutex},
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::dmabuf::Dmabuf,
        egl::EGLDevice,
        renderer::{
            damage::{Error as OutputDamageTrackerError, OutputDamageTracker},
            element::AsRenderElements,
            gles::GlesRenderer,
            ImportDma, ImportEgl, ImportMemWl,
        },
        winit::{self, WinitEvent, WinitGraphicsBackend},
        SwapBuffersError,
    },
    delegate_dmabuf,
    input::{
        keyboard::LedState,
        pointer::{CursorImageAttributes, CursorImageStatus},
    },
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::EventLoop,
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback,
        wayland_server::{protocol::wl_surface, Display},
    },
    utils::{IsAlive, Scale, Transform},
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
    drawing::PointerElement,
    frame_stats::BackendKind,
    render::{render_output, CustomRenderElements},
    state::{take_presentation_feedback, Backend, WiliState},
    supervisor::spawn_client_supervisor,
};

pub const OUTPUT_NAME: &str = "winit";

pub struct WinitData {
    backend: WinitGraphicsBackend<GlesRenderer>,
    damage_tracker: OutputDamageTracker,
    dmabuf_state: (DmabufState, DmabufGlobal, Option<DmabufFeedback>),
    pointer_element: PointerElement,
    full_redraw: u8,
}

impl DmabufHandler for WiliState<WinitData> {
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
            let _ = notifier.successful::<WiliState<WinitData>>();
        } else {
            notifier.failed();
        }
    }
}
delegate_dmabuf!(WiliState<WinitData>);

impl Backend for WinitData {
    fn seat_name(&self) -> String {
        String::from("winit")
    }
    fn reset_buffers(&mut self, _output: &Output) {
        self.full_redraw = 4;
    }
    fn early_import(&mut self, _surface: &wl_surface::WlSurface) {}
    fn update_led_state(&mut self, _led_state: LedState) {}
}

pub fn run_winit(socket_name: &str, exec_cmd: Option<String>) {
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
            make: "WiLi".into(),
            model: "Winit".into(),
        },
    );
    let _global = output.create_global::<WiliState<WinitData>>(&display.handle());
    output.change_current_state(Some(mode), Some(Transform::Flipped180), None, Some((0, 0).into()));
    output.set_preferred(mode);

    let render_node = EGLDevice::device_for_display(backend.renderer().egl_context().display())
        .and_then(|device| device.try_get_render_node());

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
        let dmabuf_global = dmabuf_state.create_global_with_default_feedback::<WiliState<WinitData>>(
            &display.handle(),
            &default_feedback,
        );
        (dmabuf_state, dmabuf_global, Some(default_feedback))
    } else {
        let dmabuf_formats = backend.renderer().dmabuf_formats();
        let mut dmabuf_state = DmabufState::new();
        let dmabuf_global =
            dmabuf_state.create_global::<WiliState<WinitData>>(&display.handle(), dmabuf_formats);
        (dmabuf_state, dmabuf_global, None)
    };

    if backend.renderer().bind_wl_display(&display.handle()).is_ok() {
        info!("EGL hardware acceleration enabled");
    }

    let data = WinitData {
        backend,
        damage_tracker: OutputDamageTracker::from_output(&output),
        dmabuf_state,
        pointer_element: PointerElement::default(),
        full_redraw: 1,
    };

    let mut state = WiliState::init(
        display,
        event_loop.handle(),
        data,
        socket_name,
        BackendKind::Winit,
    );
    state
        .shm_state
        .update_formats(state.backend_data.backend.renderer().shm_formats());
    state.space.map_output(&output, (0, 0));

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
                output_for_events.change_current_state(Some(mode), None, None, None);
                output_for_events.set_preferred(mode);
                crate::shell::fixup_positions(&mut state.space, state.pointer.current_location());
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

    if let Some(cmd) = exec_cmd {
        spawn_client_supervisor(cmd, state.socket_name.clone(), state.running.clone());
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

        let had_dead_windows = state.space.elements().any(|w| !w.alive());
        let had_dead_cursor = matches!(&state.cursor_status, CursorImageStatus::Surface(s) if !s.alive());
        if had_dead_cursor {
            state.cursor_status = CursorImageStatus::default_named();
        }
        state.space.refresh();
        state.popups.cleanup();
        if had_dead_windows || had_dead_cursor {
            state.mark_dirty();
        }

        if state.take_dirty() {
            render_winit(&mut state, &output);
        }

        if let Err(err) = display_handle.flush_clients() {
            warn!("Failed to flush Wayland clients: {err}");
        }
    }
}

fn render_winit(state: &mut WiliState<WinitData>, output: &Output) {
    let render_start = Instant::now();
    let now = state.clock.now();
    let frame_target = now
        + output
            .current_mode()
            .map(|mode| Duration::from_secs_f64(1_000f64 / mode.refresh as f64))
            .unwrap_or_default();
    state.pre_repaint(output, frame_target);

    if matches!(&state.cursor_status, CursorImageStatus::Surface(surface) if !surface.alive()) {
        state.cursor_status = CursorImageStatus::default_named();
    }
    let cursor_visible = !matches!(
        state.cursor_status,
        CursorImageStatus::Surface(_) | CursorImageStatus::Hidden
    );

    let scale = Scale::from(output.current_scale().fractional_scale());
    let cursor_hotspot = if let CursorImageStatus::Surface(ref surface) = state.cursor_status {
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
    let cursor_pos = state.pointer.current_location();

    state
        .backend_data
        .pointer_element
        .set_status(state.cursor_status.clone());
    state.backend_data.full_redraw = state.backend_data.full_redraw.saturating_sub(1);

    let age = if state.backend_data.full_redraw > 0 {
        0
    } else {
        state.backend_data.backend.buffer_age().unwrap_or(0)
    };

    let render_res = {
        let WinitData {
            backend,
            damage_tracker,
            pointer_element,
            ..
        } = &mut state.backend_data;
        let space = &state.space;
        let background = &state.background;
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

            render_output(
                output,
                space,
                elements,
                background,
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
            if has_rendered {
                state.record_frame(render_start.elapsed());
                let mut output_presentation_feedback =
                    take_presentation_feedback(output, &state.space, &states);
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
        }
        Err(SwapBuffersError::ContextLost(err)) => {
            error!("Critical rendering error: {}", err);
            state.running.store(false, Ordering::SeqCst);
        }
        Err(err) => warn!("Rendering error: {}", err),
    }
}
