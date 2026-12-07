use std::{
    collections::HashMap,
    os::unix::io::OwnedFd,
    process::Child,
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

use tracing::{info, warn};

use smithay::{
    backend::{
        input::TabletToolDescriptor,
        renderer::element::{
            default_primary_scanout_output_compare, utils::select_dmabuf_feedback, RenderElementStates,
        },
    },
    delegate_compositor, delegate_content_type, delegate_cursor_shape, delegate_data_control,
    delegate_data_device, delegate_foreign_toplevel_list, delegate_fractional_scale,
    delegate_idle_inhibit, delegate_idle_notify, delegate_input_method_manager,
    delegate_keyboard_shortcuts_inhibit, delegate_layer_shell, delegate_output,
    delegate_pointer_constraints, delegate_pointer_gestures, delegate_presentation,
    delegate_primary_selection, delegate_relative_pointer, delegate_seat,
    delegate_security_context, delegate_session_lock, delegate_shm, delegate_tablet_manager,
    delegate_text_input_manager, delegate_viewporter, delegate_virtual_keyboard_manager,
    delegate_xdg_decoration, delegate_xdg_shell, delegate_xdg_toplevel_icon,
    desktop::{
        space::SpaceElement,
        utils::{
            send_frames_surface_tree, surface_presentation_feedback_flags_from_states,
            surface_primary_scanout_output, take_presentation_feedback_surface_tree,
            update_surface_primary_scanout_output, with_surfaces_surface_tree,
            OutputPresentationFeedback,
        },
        PopupKind, PopupManager, Space,
    },
    input::{
        keyboard::{Keycode, LedState, XkbConfig},
        pointer::{CursorImageStatus, CursorImageSurfaceData, PointerHandle},
        Seat, SeatHandler, SeatState,
    },
    output::Output,
    reexports::{
        calloop::{
            generic::Generic,
            timer::{TimeoutAction, Timer},
            Interest, LoopHandle, Mode, PostAction,
        },
        wayland_protocols::xdg::decoration::{
            self as xdg_decoration, zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        },
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::{wl_data_source::WlDataSource, wl_surface::WlSurface},
            Client, Display, DisplayHandle, Resource,
        },
    },
    utils::{Clock, Logical, Monotonic, Point, Rectangle, Time},
    wayland::{
        commit_timing::{CommitTimerBarrierStateUserData, CommitTimingManagerState},
        compositor::{get_parent, with_states, CompositorClientState, CompositorHandler, CompositorState},
        content_type::ContentTypeState,
        cursor_shape::CursorShapeManagerState,
        dmabuf::DmabufFeedback,
        fifo::{FifoBarrierCachedState, FifoManagerState},
        fractional_scale::{with_fractional_scale, FractionalScaleHandler, FractionalScaleManagerState},
        input_method::{InputMethodHandler, InputMethodManagerState, PopupSurface},
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
        },
        output::{OutputHandler, OutputManagerState},
        pointer_constraints::{with_pointer_constraint, PointerConstraintsHandler, PointerConstraintsState},
        pointer_gestures::PointerGesturesState,
        presentation::PresentationState,
        relative_pointer::RelativePointerManagerState,
        seat::WaylandFocus,
        security_context::SecurityContext,
        selection::{
            data_device::{
                set_data_device_focus, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
                ServerDndGrabHandler,
            },
            primary_selection::{set_primary_focus, PrimarySelectionHandler, PrimarySelectionState},
            wlr_data_control::{DataControlHandler, DataControlState},
            SelectionHandler,
        },
        shell::{
            wlr_layer::WlrLayerShellState,
            xdg::{
                decoration::{XdgDecorationHandler, XdgDecorationState},
                ToplevelSurface, XdgShellState,
            },
        },
        shm::{ShmHandler, ShmState},
        single_pixel_buffer::SinglePixelBufferState,
        socket::ListeningSocketSource,
        tablet_manager::{TabletManagerState, TabletSeatHandler},
        text_input::TextInputManagerState,
        viewporter::ViewporterState,
        virtual_keyboard::VirtualKeyboardManagerState,
        xdg_foreign::XdgForeignState,
        xdg_toplevel_icon::XdgToplevelIconManager,
    },
};

use crate::{
    background::BackgroundGradient,
    decorations::HEADER_BAR_HEIGHT,
    focus::{KeyboardFocusTarget, PointerFocusTarget},
    frame_stats::{BackendKind, FrameStats},
    ipc::{self, IpcState},
    protocols::{
        cursor_shape::init_cursor_shape,
        foreign_toplevel::ForeignToplevelState,
        idle::IdleState,
        layer_shell::init_layer_shell,
        screencopy::ScreencopyState,
        security::{filter_for, init_security_context, ProtocolGlobal},
        session_lock::SessionLock,
        xdg_extras::{
            init_content_type, init_xdg_toplevel_icon, ActivationState, XdgDialogState,
        },
    },
    render::ShaderCache,
    screenshot::{CaptureResult, ScreenshotQueue},
    shell::WindowElement,
    wm::WmState,
};

#[derive(Debug, Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
    pub security_context: Option<SecurityContext>,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

#[derive(Debug)]
pub struct WiliState<BackendData: Backend + 'static> {
    pub backend_data: BackendData,
    pub socket_name: String,
    pub display_handle: DisplayHandle,
    pub running: Arc<AtomicBool>,
    pub handle: LoopHandle<'static, WiliState<BackendData>>,
    pub background: BackgroundGradient,
    pub shader_cache: ShaderCache,
    pub wm: WmState,
    pub frame_stats: FrameStats,
    pub ipc: IpcState,
    pub screenshots: ScreenshotQueue,
    spawned_children: Vec<Child>,
    dirty: bool,

    // Desktop state
    pub space: Space<WindowElement>,
    pub popups: PopupManager,

    // Wayland protocol states
    pub compositor_state: CompositorState,
    pub data_device_state: DataDeviceState,
    pub layer_shell_state: WlrLayerShellState,
    _output_manager_state: OutputManagerState,
    pub primary_selection_state: PrimarySelectionState,
    pub data_control_state: DataControlState,
    pub seat_state: SeatState<WiliState<BackendData>>,
    pub keyboard_shortcuts_inhibit_state: KeyboardShortcutsInhibitState,
    pub shm_state: ShmState,
    _viewporter_state: ViewporterState,
    pub activation_state: ActivationState,
    pub xdg_decoration_state: XdgDecorationState,
    pub xdg_shell_state: XdgShellState,
    pub xdg_dialog_state: XdgDialogState,
    _xdg_toplevel_icon_state: XdgToplevelIconManager,
    _content_type_state: ContentTypeState,
    _cursor_shape_state: CursorShapeManagerState,
    _presentation_state: PresentationState,
    _fractional_scale_manager_state: FractionalScaleManagerState,
    pub xdg_foreign_state: XdgForeignState,
    _single_pixel_buffer_state: SinglePixelBufferState,
    _fifo_manager_state: FifoManagerState,
    _commit_timing_manager_state: CommitTimingManagerState,
    pub idle: IdleState<BackendData>,
    pub session_lock: SessionLock,
    pub foreign_toplevels: ForeignToplevelState,
    pub screencopy: ScreencopyState,

    pub dnd_icon: Option<DndIcon>,

    // Input state
    pub suppressed_keys: Vec<Keycode>,
    pub cursor_status: CursorImageStatus,
    pub seat_name: String,
    pub seat: Seat<WiliState<BackendData>>,
    pub clock: Clock<Monotonic>,
    pub pointer: PointerHandle<WiliState<BackendData>>,

    pub show_window_preview: bool,
}

#[derive(Debug)]
pub struct DndIcon {
    pub surface: WlSurface,
    pub offset: Point<i32, Logical>,
}

delegate_compositor!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> DataDeviceHandler for WiliState<BackendData> {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl<BackendData: Backend> ClientDndGrabHandler for WiliState<BackendData> {
    fn started(&mut self, _source: Option<WlDataSource>, icon: Option<WlSurface>, _seat: Seat<Self>) {
        let offset = if let CursorImageStatus::Surface(ref surface) = self.cursor_status {
            with_states(surface, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .and_then(|attrs| attrs.lock().ok())
                    .map(|attrs| Point::from((-attrs.hotspot.x, -attrs.hotspot.y)))
                    .unwrap_or_default()
            })
        } else {
            (0, 0).into()
        };
        self.dnd_icon = icon.map(|surface| DndIcon { surface, offset });
        self.mark_dirty();
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        self.dnd_icon = None;
        self.mark_dirty();
    }
}

impl<BackendData: Backend> ServerDndGrabHandler for WiliState<BackendData> {
    fn send(&mut self, _mime_type: String, _fd: OwnedFd, _seat: Seat<Self>) {
        warn!("Server-side DnD grab send is not used");
    }
}
delegate_data_device!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> OutputHandler for WiliState<BackendData> {}
delegate_output!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> SelectionHandler for WiliState<BackendData> {
    type SelectionUserData = ();
}

impl<BackendData: Backend> PrimarySelectionHandler for WiliState<BackendData> {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}
delegate_primary_selection!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> DataControlHandler for WiliState<BackendData> {
    fn data_control_state(&self) -> &DataControlState {
        &self.data_control_state
    }
}
delegate_data_control!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> ShmHandler for WiliState<BackendData> {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}
delegate_shm!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> SeatHandler for WiliState<BackendData> {
    type KeyboardFocus = KeyboardFocusTarget;
    type PointerFocus = PointerFocusTarget;
    type TouchFocus = PointerFocusTarget;

    fn seat_state(&mut self) -> &mut SeatState<WiliState<BackendData>> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, target: Option<&KeyboardFocusTarget>) {
        let dh = &self.display_handle;
        let wl_surface = target.and_then(WaylandFocus::wl_surface);
        let focus = wl_surface.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, focus.clone());
        set_primary_focus(dh, seat, focus);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.mark_dirty();
    }

    fn led_state_changed(&mut self, _seat: &Seat<Self>, led_state: LedState) {
        self.backend_data.update_led_state(led_state)
    }
}
delegate_seat!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> TabletSeatHandler for WiliState<BackendData> {
    fn tablet_tool_image(&mut self, _tool: &TabletToolDescriptor, image: CursorImageStatus) {
        self.cursor_status = image;
        self.mark_dirty();
    }
}
delegate_tablet_manager!(@<BackendData: Backend + 'static> WiliState<BackendData>);

delegate_text_input_manager!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> InputMethodHandler for WiliState<BackendData> {
    fn new_popup(&mut self, surface: PopupSurface) {
        if let Err(err) = self.popups.track_popup(PopupKind::from(surface)) {
            warn!("Failed to track popup: {}", err);
        }
        self.mark_dirty();
    }

    fn popup_repositioned(&mut self, _: PopupSurface) {
        self.mark_dirty();
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        if let Some(parent) = surface.get_parent().map(|parent| parent.surface.clone()) {
            let _ = PopupManager::dismiss_popup(&parent, &PopupKind::from(surface));
            self.mark_dirty();
        }
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        self.space
            .elements()
            .find_map(|window| (window.wl_surface().as_deref() == Some(parent)).then(|| window.geometry()))
            .unwrap_or_default()
    }
}
delegate_input_method_manager!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> KeyboardShortcutsInhibitHandler for WiliState<BackendData> {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.keyboard_shortcuts_inhibit_state
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        inhibitor.activate();
    }
}
delegate_keyboard_shortcuts_inhibit!(@<BackendData: Backend + 'static> WiliState<BackendData>);

delegate_virtual_keyboard_manager!(@<BackendData: Backend + 'static> WiliState<BackendData>);
delegate_pointer_gestures!(@<BackendData: Backend + 'static> WiliState<BackendData>);
delegate_relative_pointer!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> PointerConstraintsHandler for WiliState<BackendData> {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        let Some(current_focus) = pointer.current_focus() else {
            return;
        };
        if current_focus.wl_surface().as_deref() == Some(surface) {
            with_pointer_constraint(surface, pointer, |constraint| {
                if let Some(constraint) = constraint {
                    constraint.activate();
                }
            });
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        location: Point<f64, Logical>,
    ) {
        if with_pointer_constraint(surface, pointer, |constraint| {
            constraint.is_some_and(|c| c.is_active())
        }) {
            let origin = self
                .space
                .elements()
                .find_map(|window| {
                    if window.wl_surface().as_deref() == Some(surface) {
                        let mut loc = self.space.element_location(window)?;
                        if window.is_ssd() {
                            loc.y += HEADER_BAR_HEIGHT;
                        }
                        Some(loc)
                    } else {
                        None
                    }
                })
                .unwrap_or_default()
                .to_f64();

            pointer.set_location(origin + location);
            self.mark_dirty();
        }
    }
}
delegate_pointer_constraints!(@<BackendData: Backend + 'static> WiliState<BackendData>);

delegate_viewporter!(@<BackendData: Backend + 'static> WiliState<BackendData>);
delegate_content_type!(@<BackendData: Backend + 'static> WiliState<BackendData>);
delegate_cursor_shape!(@<BackendData: Backend + 'static> WiliState<BackendData>);
delegate_idle_notify!(@<BackendData: Backend + 'static> WiliState<BackendData>);
delegate_idle_inhibit!(@<BackendData: Backend + 'static> WiliState<BackendData>);
delegate_session_lock!(@<BackendData: Backend + 'static> WiliState<BackendData>);
delegate_foreign_toplevel_list!(@<BackendData: Backend + 'static> WiliState<BackendData>);
delegate_xdg_toplevel_icon!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> XdgDecorationHandler for WiliState<BackendData> {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        use xdg_decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
        // Prefer server-side WiLi titlebars for clients that support xdg-decoration.
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(Mode::ServerSide);
        });
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        use xdg_decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;

        // Honor client-side requests (e.g. GTK CSD), otherwise prefer server-side.
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(match mode {
                DecorationMode::ClientSide => Mode::ClientSide,
                _ => Mode::ServerSide,
            });
        });

        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        use xdg_decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(Mode::ServerSide);
        });

        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
}
delegate_xdg_decoration!(@<BackendData: Backend + 'static> WiliState<BackendData>);

delegate_xdg_shell!(@<BackendData: Backend + 'static> WiliState<BackendData>);
delegate_layer_shell!(@<BackendData: Backend + 'static> WiliState<BackendData>);
delegate_presentation!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend> FractionalScaleHandler for WiliState<BackendData> {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        #[allow(clippy::redundant_clone)]
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }

        with_states(&surface, |states| {
            let primary_scanout_output = surface_primary_scanout_output(&surface, states)
                .or_else(|| {
                    if root != surface {
                        with_states(&root, |states| {
                            surface_primary_scanout_output(&root, states).or_else(|| {
                                self.window_for_surface(&root).and_then(|window| {
                                    self.space.outputs_for_element(&window).first().cloned()
                                })
                            })
                        })
                    } else {
                        self.window_for_surface(&root)
                            .and_then(|window| self.space.outputs_for_element(&window).first().cloned())
                    }
                })
                .or_else(|| self.space.outputs().next().cloned());
            if let Some(output) = primary_scanout_output {
                with_fractional_scale(states, |fractional_scale| {
                    fractional_scale.set_preferred_scale(output.current_scale().fractional_scale());
                });
            }
        });
    }
}
delegate_fractional_scale!(@<BackendData: Backend + 'static> WiliState<BackendData>);

delegate_security_context!(@<BackendData: Backend + 'static> WiliState<BackendData>);
smithay::delegate_xdg_foreign!(@<BackendData: Backend + 'static> WiliState<BackendData>);
smithay::delegate_single_pixel_buffer!(@<BackendData: Backend + 'static> WiliState<BackendData>);
smithay::delegate_fifo!(@<BackendData: Backend + 'static> WiliState<BackendData>);
smithay::delegate_commit_timing!(@<BackendData: Backend + 'static> WiliState<BackendData>);

impl<BackendData: Backend + 'static> WiliState<BackendData> {
    pub fn init(
        display: Display<WiliState<BackendData>>,
        handle: LoopHandle<'static, WiliState<BackendData>>,
        backend_data: BackendData,
        socket_name: &str,
        backend_kind: BackendKind,
    ) -> WiliState<BackendData> {
        let source = ListeningSocketSource::with_name(socket_name)
            .unwrap_or_else(|err| panic!("Failed to bind Wayland socket '{socket_name}': {err}"));
        let bound_socket_name = source.socket_name().to_string_lossy().into_owned();
        handle
            .insert_source(source, |client_stream, _, data| {
                if let Err(err) = data
                    .display_handle
                    .insert_client(client_stream, Arc::new(ClientState::default()))
                {
                    warn!("Error adding wayland client: {}", err);
                }
            })
            .expect("Failed to register Wayland listening socket source");
        info!(name = %bound_socket_name, "Listening on Wayland socket");

        let ipc = IpcState::start(&handle);
        Self::init_core(display, handle, backend_data, bound_socket_name, backend_kind, ipc)
    }

    /// Initialize `WiliState` without binding a filesystem Wayland socket or IPC socket,
    /// registering the exact same Wayland protocol globals for headless integration tests.
    pub fn init_headless(
        display: Display<WiliState<BackendData>>,
        handle: LoopHandle<'static, WiliState<BackendData>>,
        backend_data: BackendData,
        backend_kind: BackendKind,
    ) -> WiliState<BackendData> {
        Self::init_core(
            display,
            handle,
            backend_data,
            String::from("headless"),
            backend_kind,
            IpcState::disabled(),
        )
    }

    fn init_core(
        display: Display<WiliState<BackendData>>,
        handle: LoopHandle<'static, WiliState<BackendData>>,
        backend_data: BackendData,
        bound_socket_name: String,
        backend_kind: BackendKind,
        ipc: IpcState,
    ) -> WiliState<BackendData> {
        let dh = display.handle();
        let clock = Clock::new();

        handle
            .insert_source(
                Generic::new(display, Interest::READ, Mode::Level),
                |_, display, data| {
                    profiling::scope!("dispatch_clients");
                    // SAFETY: The display is owned by the event loop source and is never dropped here.
                    unsafe {
                        if let Err(err) = display.get_mut().dispatch_clients(data) {
                            warn!("Error dispatching Wayland clients: {err}");
                        }
                    }
                    Ok(PostAction::Continue)
                },
            )
            .expect("Failed to register Wayland server display source");

        let wm = WmState::new();

        // Initialize Wayland globals (privileged globals are filtered by wp_security_context_v1).
        let compositor_state = CompositorState::new::<Self>(&dh);
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let layer_shell_state = init_layer_shell::<BackendData>(&dh);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let primary_selection_state = PrimarySelectionState::new::<Self>(&dh);
        let data_control_state = DataControlState::new::<Self, _>(
            &dh,
            Some(&primary_selection_state),
            filter_for(ProtocolGlobal::WlrDataControl),
        );
        let mut seat_state = SeatState::new();
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let viewporter_state = ViewporterState::new::<Self>(&dh);
        let activation_state = ActivationState::new::<BackendData>(&dh);
        let xdg_decoration_state = XdgDecorationState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let xdg_dialog_state = XdgDialogState::new::<BackendData>(&dh);
        let xdg_toplevel_icon_state = init_xdg_toplevel_icon::<BackendData>(&dh);
        let content_type_state = init_content_type::<BackendData>(&dh);
        let cursor_shape_state = init_cursor_shape::<BackendData>(&dh);
        let presentation_state = PresentationState::new::<Self>(&dh, clock.id() as u32);
        let fractional_scale_manager_state = FractionalScaleManagerState::new::<Self>(&dh);
        let xdg_foreign_state = XdgForeignState::new::<Self>(&dh);
        let single_pixel_buffer_state = SinglePixelBufferState::new::<Self>(&dh);
        let fifo_manager_state = FifoManagerState::new::<Self>(&dh);
        let commit_timing_manager_state = CommitTimingManagerState::new::<Self>(&dh);
        let idle = IdleState::new(&dh, &handle, wm.settings.session.screen_off_min);
        let session_lock = SessionLock::new::<BackendData>(&dh);
        let foreign_toplevels = ForeignToplevelState::new::<BackendData>(&dh);
        let screencopy = ScreencopyState::new::<BackendData>(&dh);

        TextInputManagerState::new::<Self>(&dh);
        InputMethodManagerState::new::<Self, _>(&dh, filter_for(ProtocolGlobal::InputMethod));
        VirtualKeyboardManagerState::new::<Self, _>(
            &dh,
            filter_for(ProtocolGlobal::VirtualKeyboard),
        );
        if BackendData::HAS_RELATIVE_MOTION {
            RelativePointerManagerState::new::<Self>(&dh);
        }
        PointerConstraintsState::new::<Self>(&dh);
        if BackendData::HAS_GESTURES {
            PointerGesturesState::new::<Self>(&dh);
        }
        TabletManagerState::new::<Self>(&dh);
        init_security_context::<BackendData>(&dh);

        // Initialize seat and input devices
        let seat_name = backend_data.seat_name();
        let mut seat = seat_state.new_wl_seat(&dh, seat_name.clone());
        let pointer = seat.add_pointer();
        seat.add_keyboard(XkbConfig::default(), 200, 25)
            .expect("Failed to initialize XKB keyboard");

        let keyboard_shortcuts_inhibit_state = KeyboardShortcutsInhibitState::new::<Self>(&dh);

        WiliState {
            backend_data,
            display_handle: dh,
            socket_name: bound_socket_name,
            running: Arc::new(AtomicBool::new(true)),
            handle,
            background: BackgroundGradient::new(),
            shader_cache: ShaderCache::default(),
            wm,
            frame_stats: FrameStats::new(backend_kind),
            ipc,
            screenshots: ScreenshotQueue::default(),
            spawned_children: Vec::new(),
            dirty: true,
            space: Space::default(),
            popups: PopupManager::default(),
            compositor_state,
            data_device_state,
            layer_shell_state,
            _output_manager_state: output_manager_state,
            primary_selection_state,
            data_control_state,
            seat_state,
            keyboard_shortcuts_inhibit_state,
            shm_state,
            _viewporter_state: viewporter_state,
            activation_state,
            xdg_decoration_state,
            xdg_shell_state,
            xdg_dialog_state,
            _xdg_toplevel_icon_state: xdg_toplevel_icon_state,
            _content_type_state: content_type_state,
            _cursor_shape_state: cursor_shape_state,
            _presentation_state: presentation_state,
            _fractional_scale_manager_state: fractional_scale_manager_state,
            xdg_foreign_state,
            _single_pixel_buffer_state: single_pixel_buffer_state,
            _fifo_manager_state: fifo_manager_state,
            _commit_timing_manager_state: commit_timing_manager_state,
            idle,
            session_lock,
            foreign_toplevels,
            screencopy,
            dnd_icon: None,
            suppressed_keys: Vec::new(),
            cursor_status: CursorImageStatus::default_named(),
            seat_name,
            seat,
            pointer,
            clock,
            show_window_preview: false,
        }
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    pub fn effective_cursor_status(&self) -> CursorImageStatus {
        if let Some(icon) = self.wm.cursor_override {
            CursorImageStatus::Named(icon)
        } else {
            self.cursor_status.clone()
        }
    }

    pub fn has_active_animations(&self) -> bool {
        self.wm.has_active_animations()
    }

    pub fn advance_animations(&mut self, now: Duration) -> bool {
        let cfg = self.wm.reload_config_if_changed();
        if self.wm.settings.session.screen_off_min != self.idle.screen_off_minutes() {
            let handle = self.handle.clone();
            self.idle
                .set_screen_off_minutes(self.wm.settings.session.screen_off_min, &handle);
        }
        let anim = self.wm.advance_animations(now);
        cfg || anim
    }

    pub fn track_child(&mut self, child: Child) {
        self.spawned_children.push(child);
    }

    pub fn reap_children(&mut self) {
        self.spawned_children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    pub fn complete_screenshot_output(
        &mut self,
        output_name: &str,
        results: &[CaptureResult],
    ) {
        let completed = self.screenshots.record_output_results(output_name, results);
        for (client_id, response) in completed {
            ipc::send_response(self, client_id, &response);
        }
    }

    pub fn handle_output_disconnected(&mut self, output_name: &str) {
        let completed = self.screenshots.remove_output(output_name);
        for (client_id, response) in completed {
            ipc::send_response(self, client_id, &response);
        }
        self.screencopy.stop_output_sessions(output_name);
    }

    pub fn record_frame(&mut self, render_time: Duration) {
        if self.frame_stats.record_frame(render_time) {
            let timer = Timer::from_duration(Duration::from_secs(10));
            match self.handle.insert_source(timer, |_, _, data| {
                data.frame_stats.flush_window();
                TimeoutAction::Drop
            }) {
                Ok(token) => self.frame_stats.set_timer_token(token),
                Err(err) => warn!("Failed to arm frame stats timer: {err}"),
            }
        }
    }

    pub fn pre_repaint(&mut self, output: &Output, frame_target: impl Into<Time<Monotonic>>) {
        let frame_target = frame_target.into();

        #[allow(clippy::mutable_key_type)]
        let mut clients: HashMap<ClientId, Client> = HashMap::new();
        self.space.elements().for_each(|window| {
            window.with_surfaces(|surface, states| {
                if let Some(mut commit_timer_state) = states
                    .data_map
                    .get::<CommitTimerBarrierStateUserData>()
                    .and_then(|commit_timer| commit_timer.lock().ok())
                {
                    commit_timer_state.signal_until(frame_target);
                    if let Some(client) = surface.client() {
                        clients.insert(client.id(), client);
                    }
                }
            });
        });

        let map = smithay::desktop::layer_map_for_output(output);
        for layer_surface in map.layers() {
            layer_surface.with_surfaces(|surface, states| {
                if let Some(mut commit_timer_state) = states
                    .data_map
                    .get::<CommitTimerBarrierStateUserData>()
                    .and_then(|commit_timer| commit_timer.lock().ok())
                {
                    commit_timer_state.signal_until(frame_target);
                    if let Some(client) = surface.client() {
                        clients.insert(client.id(), client);
                    }
                }
            });
        }
        std::mem::drop(map);

        if let CursorImageStatus::Surface(ref surface) = self.cursor_status {
            with_surfaces_surface_tree(surface, |surface, states| {
                if let Some(mut commit_timer_state) = states
                    .data_map
                    .get::<CommitTimerBarrierStateUserData>()
                    .and_then(|commit_timer| commit_timer.lock().ok())
                {
                    commit_timer_state.signal_until(frame_target);
                    if let Some(client) = surface.client() {
                        clients.insert(client.id(), client);
                    }
                }
            });
        }

        if let Some(surface) = self.dnd_icon.as_ref().map(|icon| &icon.surface) {
            with_surfaces_surface_tree(surface, |surface, states| {
                if let Some(mut commit_timer_state) = states
                    .data_map
                    .get::<CommitTimerBarrierStateUserData>()
                    .and_then(|commit_timer| commit_timer.lock().ok())
                {
                    commit_timer_state.signal_until(frame_target);
                    if let Some(client) = surface.client() {
                        clients.insert(client.id(), client);
                    }
                }
            });
        }

        if let Some(lock_surface) = self.session_lock.surface_for_output(output) {
            with_surfaces_surface_tree(lock_surface.wl_surface(), |surface, states| {
                if let Some(mut commit_timer_state) = states
                    .data_map
                    .get::<CommitTimerBarrierStateUserData>()
                    .and_then(|commit_timer| commit_timer.lock().ok())
                {
                    commit_timer_state.signal_until(frame_target);
                    if let Some(client) = surface.client() {
                        clients.insert(client.id(), client);
                    }
                }
            });
        }

        let dh = self.display_handle.clone();
        for client in clients.into_values() {
            self.client_compositor_state(&client).blocker_cleared(self, &dh);
        }
    }

    pub fn post_repaint(
        &mut self,
        output: &Output,
        time: impl Into<Duration>,
        dmabuf_feedback: Option<SurfaceDmabufFeedback>,
        render_element_states: &RenderElementStates,
    ) {
        let time = time.into();
        let throttle = Some(Duration::from_secs(1));

        #[allow(clippy::mutable_key_type)]
        let mut clients: HashMap<ClientId, Client> = HashMap::new();

        self.space.elements().for_each(|window| {
            window.with_surfaces(|surface, states| {
                let primary_scanout_output = surface_primary_scanout_output(surface, states);

                if let Some(output) = primary_scanout_output.as_ref() {
                    with_fractional_scale(states, |fraction_scale| {
                        fraction_scale.set_preferred_scale(output.current_scale().fractional_scale());
                    });
                }

                if primary_scanout_output
                    .as_ref()
                    .map(|o| o == output)
                    .unwrap_or(true)
                {
                    let fifo_barrier = states
                        .cached_state
                        .get::<FifoBarrierCachedState>()
                        .current()
                        .barrier
                        .take();

                    if let Some(fifo_barrier) = fifo_barrier {
                        fifo_barrier.signal();
                        if let Some(client) = surface.client() {
                            clients.insert(client.id(), client);
                        }
                    }
                }
            });

            if self.space.outputs_for_element(window).contains(output) {
                window.send_frame(output, time, throttle, surface_primary_scanout_output);
                if let Some(dmabuf_feedback) = dmabuf_feedback.as_ref() {
                    window.send_dmabuf_feedback(output, surface_primary_scanout_output, |surface, _| {
                        select_dmabuf_feedback(
                            surface,
                            render_element_states,
                            &dmabuf_feedback.render_feedback,
                            &dmabuf_feedback.scanout_feedback,
                        )
                    });
                }
            }
        });

        let map = smithay::desktop::layer_map_for_output(output);
        for layer_surface in map.layers() {
            layer_surface.with_surfaces(|surface, states| {
                let primary_scanout_output = surface_primary_scanout_output(surface, states);

                if let Some(output) = primary_scanout_output.as_ref() {
                    with_fractional_scale(states, |fraction_scale| {
                        fraction_scale.set_preferred_scale(output.current_scale().fractional_scale());
                    });
                }

                if primary_scanout_output
                    .as_ref()
                    .map(|o| o == output)
                    .unwrap_or(true)
                {
                    let fifo_barrier = states
                        .cached_state
                        .get::<FifoBarrierCachedState>()
                        .current()
                        .barrier
                        .take();

                    if let Some(fifo_barrier) = fifo_barrier {
                        fifo_barrier.signal();
                        if let Some(client) = surface.client() {
                            clients.insert(client.id(), client);
                        }
                    }
                }
            });

            layer_surface.send_frame(output, time, throttle, surface_primary_scanout_output);
            if let Some(dmabuf_feedback) = dmabuf_feedback.as_ref() {
                layer_surface.send_dmabuf_feedback(output, surface_primary_scanout_output, |surface, _| {
                    select_dmabuf_feedback(
                        surface,
                        render_element_states,
                        &dmabuf_feedback.render_feedback,
                        &dmabuf_feedback.scanout_feedback,
                    )
                });
            }
        }
        std::mem::drop(map);

        if let CursorImageStatus::Surface(ref surface) = self.cursor_status {
            with_surfaces_surface_tree(surface, |surface, states| {
                let primary_scanout_output = surface_primary_scanout_output(surface, states);

                if let Some(output) = primary_scanout_output.as_ref() {
                    with_fractional_scale(states, |fraction_scale| {
                        fraction_scale.set_preferred_scale(output.current_scale().fractional_scale());
                    });
                }

                if primary_scanout_output
                    .as_ref()
                    .map(|o| o == output)
                    .unwrap_or(true)
                {
                    let fifo_barrier = states
                        .cached_state
                        .get::<FifoBarrierCachedState>()
                        .current()
                        .barrier
                        .take();

                    if let Some(fifo_barrier) = fifo_barrier {
                        fifo_barrier.signal();
                        if let Some(client) = surface.client() {
                            clients.insert(client.id(), client);
                        }
                    }
                }
            });
        }

        if let Some(surface) = self.dnd_icon.as_ref().map(|icon| &icon.surface) {
            with_surfaces_surface_tree(surface, |surface, states| {
                let primary_scanout_output = surface_primary_scanout_output(surface, states);

                if let Some(output) = primary_scanout_output.as_ref() {
                    with_fractional_scale(states, |fraction_scale| {
                        fraction_scale.set_preferred_scale(output.current_scale().fractional_scale());
                    });
                }

                if primary_scanout_output
                    .as_ref()
                    .map(|o| o == output)
                    .unwrap_or(true)
                {
                    let fifo_barrier = states
                        .cached_state
                        .get::<FifoBarrierCachedState>()
                        .current()
                        .barrier
                        .take();

                    if let Some(fifo_barrier) = fifo_barrier {
                        fifo_barrier.signal();
                        if let Some(client) = surface.client() {
                            clients.insert(client.id(), client);
                        }
                    }
                }
            });
        }

        if let Some(lock_surface) = self.session_lock.surface_for_output(output) {
            let wl = lock_surface.wl_surface();
            with_surfaces_surface_tree(wl, |surface, states| {
                let primary_scanout_output = surface_primary_scanout_output(surface, states);
                if let Some(out) = primary_scanout_output.as_ref() {
                    with_fractional_scale(states, |fraction_scale| {
                        fraction_scale.set_preferred_scale(out.current_scale().fractional_scale());
                    });
                }
                if primary_scanout_output
                    .as_ref()
                    .map(|o| o == output)
                    .unwrap_or(true)
                {
                    let fifo_barrier = states
                        .cached_state
                        .get::<FifoBarrierCachedState>()
                        .current()
                        .barrier
                        .take();
                    if let Some(fifo_barrier) = fifo_barrier {
                        fifo_barrier.signal();
                        if let Some(client) = surface.client() {
                            clients.insert(client.id(), client);
                        }
                    }
                }
            });
            send_frames_surface_tree(wl, output, time, throttle, surface_primary_scanout_output);
        }

        let dh = self.display_handle.clone();
        for client in clients.into_values() {
            self.client_compositor_state(&client).blocker_cleared(self, &dh);
        }
    }
}

pub fn update_primary_scanout_output(
    space: &Space<WindowElement>,
    output: &Output,
    dnd_icon: &Option<DndIcon>,
    cursor_status: &CursorImageStatus,
    lock_surface: Option<&WlSurface>,
    render_element_states: &RenderElementStates,
) {
    if let Some(surface) = lock_surface {
        with_surfaces_surface_tree(surface, |surface, states| {
            update_surface_primary_scanout_output(
                surface,
                output,
                states,
                render_element_states,
                default_primary_scanout_output_compare,
            );
        });
    }
    space.elements().for_each(|window| {
        window.with_surfaces(|surface, states| {
            update_surface_primary_scanout_output(
                surface,
                output,
                states,
                render_element_states,
                default_primary_scanout_output_compare,
            );
        });
    });
    let map = smithay::desktop::layer_map_for_output(output);
    for layer_surface in map.layers() {
        layer_surface.with_surfaces(|surface, states| {
            update_surface_primary_scanout_output(
                surface,
                output,
                states,
                render_element_states,
                default_primary_scanout_output_compare,
            );
        });
    }

    if let CursorImageStatus::Surface(ref surface) = cursor_status {
        with_surfaces_surface_tree(surface, |surface, states| {
            update_surface_primary_scanout_output(
                surface,
                output,
                states,
                render_element_states,
                default_primary_scanout_output_compare,
            );
        });
    }

    if let Some(surface) = dnd_icon.as_ref().map(|icon| &icon.surface) {
        with_surfaces_surface_tree(surface, |surface, states| {
            update_surface_primary_scanout_output(
                surface,
                output,
                states,
                render_element_states,
                default_primary_scanout_output_compare,
            );
        });
    }
}

#[derive(Debug, Clone)]
pub struct SurfaceDmabufFeedback {
    pub render_feedback: DmabufFeedback,
    pub scanout_feedback: DmabufFeedback,
}

#[profiling::function]
pub fn take_presentation_feedback(
    output: &Output,
    space: &Space<WindowElement>,
    lock_surface: Option<&WlSurface>,
    render_element_states: &RenderElementStates,
) -> OutputPresentationFeedback {
    let mut output_presentation_feedback = OutputPresentationFeedback::new(output);

    if let Some(surface) = lock_surface {
        take_presentation_feedback_surface_tree(
            surface,
            &mut output_presentation_feedback,
            surface_primary_scanout_output,
            |surface, _| surface_presentation_feedback_flags_from_states(surface, render_element_states),
        );
        return output_presentation_feedback;
    }

    space.elements().for_each(|window| {
        if space.outputs_for_element(window).contains(output) {
            window.take_presentation_feedback(
                &mut output_presentation_feedback,
                surface_primary_scanout_output,
                |surface, _| surface_presentation_feedback_flags_from_states(surface, render_element_states),
            );
        }
    });
    let map = smithay::desktop::layer_map_for_output(output);
    for layer_surface in map.layers() {
        layer_surface.take_presentation_feedback(
            &mut output_presentation_feedback,
            surface_primary_scanout_output,
            |surface, _| surface_presentation_feedback_flags_from_states(surface, render_element_states),
        );
    }

    output_presentation_feedback
}

pub trait Backend {
    const HAS_RELATIVE_MOTION: bool = false;
    const HAS_GESTURES: bool = false;
    fn seat_name(&self) -> String;
    fn reset_buffers(&mut self, output: &Output);
    fn early_import(&mut self, surface: &WlSurface);
    fn update_led_state(&mut self, led_state: LedState);
    fn screencopy_dmabuf_device(&self) -> Option<u64> {
        None
    }
    fn screencopy_dmabuf_formats(&self) -> Vec<(u32, Vec<u64>)> {
        Vec::new()
    }
    fn set_dpms(&mut self, _on: bool) {}
}
