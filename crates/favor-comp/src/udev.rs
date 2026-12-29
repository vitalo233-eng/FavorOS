use std::{
    collections::hash_map::HashMap,
    io,
    ops::Not,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Mutex, Once},
    time::{Duration, Instant},
};

use smithay::{
    backend::{
        allocator::{
            dmabuf::{AsDmabuf, Dmabuf},
            dumb::{DumbAllocator, DumbBuffer},
            format::FormatSet,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Allocator, Format, Fourcc, Modifier,
        },
        drm::{
            compositor::{FrameFlags, PrimaryPlaneElement, RenderFrameError},
            exporter::{gbm::GbmFramebufferExporter, ExportFramebuffer},
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
            CreateDrmNodeError, DrmAccessError, DrmDevice, DrmDeviceFd, DrmError, DrmEvent,
            DrmEventMetadata, DrmEventTime, DrmNode, DrmSurface, NodeType, VrrSupport,
        },
        egl::{self, context::ContextPriority, EGLDevice, EGLDisplay},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            damage::Error as OutputDamageTrackerError,
            element::{memory::MemoryRenderBuffer, AsRenderElements, RenderElementStates},
            gles::GlesRenderer,
            multigpu::{gbm::GbmGlesBackend, GpuManager, MultiRenderer},
            pixman::{PixmanError, PixmanRenderer},
            Bind, DebugFlags, ImportDma, ImportEgl, ImportMemWl, Renderer, Texture,
        },
        session::{
            libseat::{self, LibSeatSession},
            Event as SessionEvent, Session,
        },
        udev::{all_gpus, primary_gpu, UdevBackend, UdevEvent},
        SwapBuffersError,
    },
    delegate_dmabuf, delegate_drm_lease,
    desktop::{
        space::{Space, SurfaceTree},
        utils::OutputPresentationFeedback,
    },
    input::{
        keyboard::LedState,
        pointer::{CursorIcon, CursorImageAttributes, CursorImageStatus},
    },
    output::{Mode as WlMode, Output, PhysicalProperties, Scale as OutputScale},
    reexports::{
        calloop::{
            channel,
            generic::Generic,
            timer::{TimeoutAction, Timer},
            EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
        },
        drm::{
            control::{self, connector, crtc, Device, ModeTypeFlags},
            Device as _,
        },
        input::{DeviceCapability, Libinput},
        rustix::fs::OFlags,
        wayland_protocols::wp::{
            linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1,
            presentation_time::server::wp_presentation_feedback,
        },
        wayland_server::{backend::GlobalId, protocol::wl_surface, Display, DisplayHandle},
    },
    utils::{DeviceFd, IsAlive, Logical, Monotonic, Point, Scale, Time, Transform},
    wayland::{
        compositor,
        dmabuf::{DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        drm_lease::{
            DrmLease, DrmLeaseBuilder, DrmLeaseHandler, DrmLeaseRequest, DrmLeaseState, LeaseRejected,
        },
        drm_syncobj::{supports_syncobj_eventfd, DrmSyncobjHandler, DrmSyncobjState},
        presentation::Refresh,
    },
};
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};
use tracing::{debug, error, info, trace, warn};

#[path = "input_devices.rs"]
mod input_devices;

use crate::{
    background::WallpaperManager,
    builtin_shell::BuiltinShell,
    display::{
        auto_scale_for_dpi, find_saved_output_config, format_make_model, match_mode, parse_edid,
        parse_transform, sanitize_scale, select_default_mode_for_pen, transform_to_str, DisplayMode,
        OutputInfo,
    },
    drawing::PointerElement,
    frame_stats::BackendKind,
    protocols::{
        screencopy::{ScreencopyRenderer, ScreencopyState},
        session_lock::SessionLock,
    },
    remote::RemoteState,
    render::{
        build_theme_reveal_element, capture_recording_frame, capture_targets_for_output,
        fulfill_screencopies, output_elements, output_elements_for_capture, CustomRenderElements,
        OutputRenderElements, ShaderCache, FavorRenderer,
    },
    screenshot::{CaptureResult, CaptureTarget, RecordingState, ScreenshotRenderer},
    shell::{WindowElement, WindowRenderElement},
    state::{
        take_presentation_feedback, update_primary_scanout_output, Backend, DndIcon,
        SurfaceDmabufFeedback, FavorState,
    },
    supervisor::{spawn_client_supervisor, spawn_installer_supervisor},
    wm::WmState,
};

const SUPPORTED_FORMATS: &[Fourcc] = &[
    Fourcc::Abgr2101010,
    Fourcc::Argb2101010,
    Fourcc::Abgr8888,
    Fourcc::Argb8888,
];
const SUPPORTED_FORMATS_8BIT_ONLY: &[Fourcc] = &[Fourcc::Abgr8888, Fourcc::Argb8888];
const SUPPORTED_FORMATS_PIXMAN: &[Fourcc] = &[
    Fourcc::Argb8888,
    Fourcc::Xrgb8888,
    Fourcc::Abgr8888,
    Fourcc::Xbgr8888,
];

type GlesUdevRenderer<'a> = MultiRenderer<
    'a,
    'a,
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
    GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
>;

/// Cloneable wrapper around `DumbAllocator` for `DrmOutputManager` when running on Pixman.
#[derive(Debug, Clone)]
struct DumbAllocatorWrapper(DrmDeviceFd);

impl Allocator for DumbAllocatorWrapper {
    type Buffer = DumbBuffer;
    type Error = io::Error;

    fn create_buffer(
        &mut self,
        width: u32,
        height: u32,
        fourcc: Fourcc,
        modifiers: &[Modifier],
    ) -> Result<DumbBuffer, Self::Error> {
        DumbAllocator::new(self.0.clone()).create_buffer(width, height, fourcc, modifiers)
    }
}

#[derive(Debug, PartialEq)]
struct UdevOutputId {
    device_id: DrmNode,
    crtc: crtc::Handle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RenderState {
    Idle,
    Scheduled,
    WallpaperScheduled,
    WaitingForVBlank { dirty: bool },
}

enum RenderBackend {
    Gles {
        primary_gpu: DrmNode,
        gpus: GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>,
        syncobj_state: Option<DrmSyncobjState>,
    },
    Pixman {
        renderer: PixmanRenderer,
    },
}

enum OutputManager {
    Gbm {
        drm_output_manager: DrmOutputManager<
            GbmAllocator<DrmDeviceFd>,
            GbmFramebufferExporter<DrmDeviceFd>,
            Option<OutputPresentationFeedback>,
            DrmDeviceFd,
        >,
        render_node: Option<DrmNode>,
    },
    Dumb {
        drm_output_manager: DrmOutputManager<
            DumbAllocatorWrapper,
            DrmDeviceFd,
            Option<OutputPresentationFeedback>,
            DrmDeviceFd,
        >,
    },
}

impl OutputManager {
    fn device(&self) -> &DrmDevice {
        match self {
            OutputManager::Gbm {
                drm_output_manager, ..
            } => drm_output_manager.device(),
            OutputManager::Dumb { drm_output_manager } => drm_output_manager.device(),
        }
    }

    fn device_mut(&mut self) -> &mut DrmDevice {
        match self {
            OutputManager::Gbm {
                drm_output_manager, ..
            } => drm_output_manager.device_mut(),
            OutputManager::Dumb { drm_output_manager } => drm_output_manager.device_mut(),
        }
    }

    fn pause(&mut self) {
        match self {
            OutputManager::Gbm {
                drm_output_manager, ..
            } => drm_output_manager.pause(),
            OutputManager::Dumb { drm_output_manager } => drm_output_manager.pause(),
        }
    }

    fn activate(&mut self, disable_connectors: bool) -> Result<(), DrmError> {
        match self {
            OutputManager::Gbm {
                drm_output_manager, ..
            } => drm_output_manager.activate(disable_connectors),
            OutputManager::Dumb { drm_output_manager } => drm_output_manager.activate(disable_connectors),
        }
    }

    fn render_node(&self) -> Option<DrmNode> {
        match self {
            OutputManager::Gbm { render_node, .. } => *render_node,
            OutputManager::Dumb { .. } => None,
        }
    }
}

enum SurfaceOutput {
    Gbm(
        DrmOutput<
            GbmAllocator<DrmDeviceFd>,
            GbmFramebufferExporter<DrmDeviceFd>,
            Option<OutputPresentationFeedback>,
            DrmDeviceFd,
        >,
    ),
    Dumb(
        DrmOutput<
            DumbAllocatorWrapper,
            DrmDeviceFd,
            Option<OutputPresentationFeedback>,
            DrmDeviceFd,
        >,
    ),
}

impl SurfaceOutput {
    fn reset_buffers(&mut self) {
        match self {
            SurfaceOutput::Gbm(out) => out.reset_buffers(),
            SurfaceOutput::Dumb(out) => out.reset_buffers(),
        }
    }

    fn set_debug_flags(&mut self, flags: DebugFlags) {
        match self {
            SurfaceOutput::Gbm(out) => out.set_debug_flags(flags),
            SurfaceOutput::Dumb(out) => out.set_debug_flags(flags),
        }
    }

    fn frame_submitted(&mut self) -> Result<Option<Option<OutputPresentationFeedback>>, SwapBuffersError> {
        match self {
            SurfaceOutput::Gbm(out) => out.frame_submitted().map_err(Into::into),
            SurfaceOutput::Dumb(out) => out.frame_submitted().map_err(Into::into),
        }
    }

    fn clear(&mut self) -> Result<(), String> {
        match self {
            SurfaceOutput::Gbm(out) => out.with_compositor(|c| c.clear()).map_err(|e| e.to_string()),
            SurfaceOutput::Dumb(out) => out.with_compositor(|c| c.clear()).map_err(|e| e.to_string()),
        }
    }

    /// Goes to `mode` if that is not seen: `false` when it was left as it is.
    fn use_mode_unseen(&mut self, mode: control::Mode) -> bool {
        match self {
            SurfaceOutput::Gbm(out) => out.with_compositor(|c| {
                !c.vrr_enabled() && c.surface().mode_is_seamless(mode) && c.use_mode(mode).is_ok()
            }),
            SurfaceOutput::Dumb(out) => out.with_compositor(|c| {
                !c.vrr_enabled() && c.surface().mode_is_seamless(mode) && c.use_mode(mode).is_ok()
            }),
        }
    }

    fn mode_now(&self) -> control::Mode {
        match self {
            SurfaceOutput::Gbm(out) => out.with_compositor(|c| c.surface().pending_mode()),
            SurfaceOutput::Dumb(out) => out.with_compositor(|c| c.surface().pending_mode()),
        }
    }

    fn vrr_supported(&self, conn: connector::Handle) -> bool {
        match self {
            SurfaceOutput::Gbm(out) => out.with_compositor(|c| {
                matches!(
                    c.vrr_supported(conn),
                    Ok(VrrSupport::Supported | VrrSupport::RequiresModeset)
                )
            }),
            SurfaceOutput::Dumb(out) => out.with_compositor(|c| {
                matches!(
                    c.vrr_supported(conn),
                    Ok(VrrSupport::Supported | VrrSupport::RequiresModeset)
                )
            }),
        }
    }

    fn use_vrr(&mut self, vrr: bool) -> Result<(), String> {
        match self {
            SurfaceOutput::Gbm(out) => out
                .with_compositor(|c| c.use_vrr(vrr))
                .map_err(|e| e.to_string()),
            SurfaceOutput::Dumb(out) => out
                .with_compositor(|c| c.use_vrr(vrr))
                .map_err(|e| e.to_string()),
        }
    }
}

struct ConnectedOutput {
    node: DrmNode,
    #[allow(dead_code)]
    connector: connector::Handle,
    crtc: crtc::Handle,
    output: Output,
    drm_modes: Vec<smithay::reexports::drm::control::Mode>,
    enabled: bool,
}

pub struct UdevData {
    pub session: LibSeatSession,
    dh: DisplayHandle,
    dmabuf_state: DmabufState,
    _dmabuf_global: Option<DmabufGlobal>,
    render_backend: RenderBackend,
    backends: HashMap<DrmNode, BackendData>,
    connector_outputs: HashMap<String, ConnectedOutput>,
    pointer_images: Vec<(xcursor::parser::Image, MemoryRenderBuffer)>,
    pointer_element: PointerElement,
    pointer_image: crate::cursor::Cursor,
    debug_flags: DebugFlags,
    keyboards: Vec<smithay::reexports::input::Device>,
    pointer_devices: Vec<smithay::reexports::input::Device>,
    input_tracker: Option<input_devices::PathDeviceTracker>,
    dpms_off: bool,
    /// Modes to go back to after the slow ones of the resting clock.
    rest_modes: Vec<(DrmNode, crtc::Handle, control::Mode)>,
    /// How the screens mix colours, and whether their curves run from light to dark.
    colours: (favor_config::vision::Matrix, bool),
    panel_rests: bool,
}

impl UdevData {
    /// Turns all monitors on, or all but `keep` off (those are on).
    fn power_outputs(&mut self, on: bool, keep: &[String]) {
        let was_dark = std::mem::replace(&mut self.dpms_off, !on);
        let kept: Vec<(DrmNode, connector::Handle, crtc::Handle)> =
            keep.iter().filter_map(|n| self.connector_outputs.get(n)).map(|c| (c.node, c.connector, c.crtc)).collect();
        for (node, backend) in self.backends.iter_mut() {
            let drm_dev = backend.output_manager.device();
            let connectors: Vec<connector::Handle> =
                backend.drm_scanner.connectors().keys().copied().collect();
            for conn in connectors {
                let on = on || kept.iter().any(|(n, c, _)| n == node && *c == conn);
                let dpms_val: u64 = if on { 0 } else { 3 }; // DRM_MODE_DPMS_ON = 0, DRM_MODE_DPMS_OFF = 3
                if let Ok(props) = drm_dev.get_properties(conn) {
                    for &prop_handle in props.as_props_and_values().0 {
                        if let Ok(info) = drm_dev.get_property(prop_handle) {
                            if info.name().to_str() == Ok("DPMS") {
                                if let Err(err) = drm_dev.set_property(conn, prop_handle, dpms_val) {
                                    debug!(?conn, on, %err, "Failed to update connector DPMS property");
                                }
                                break;
                            }
                        }
                    }
                }
            }
            // Every monitor goes dark, not only the one whose frame was idle: an atomic
            // commit of a frame still in flight on another CRTC would turn it on again, so the
            // CRTCs themselves are switched off and their pending frames dropped.
            for (crtc, surface) in backend.surfaces.iter_mut() {
                if kept.iter().any(|(n, _, c)| n == node && c == crtc) {
                    // Its last frame may be on the way: the clock follows that one.
                    if was_dark {
                        surface.drm_output.reset_buffers();
                        surface.starts_anew();
                    }
                    continue;
                }
                if !on {
                    if let Err(err) = surface.drm_output.clear() {
                        debug!(%err, "Failed to switch a CRTC off");
                    }
                } else {
                    surface.drm_output.reset_buffers();
                }
                surface.starts_anew();
            }
        }
    }

    pub fn set_debug_flags(&mut self, flags: DebugFlags) {
        if self.debug_flags != flags {
            self.debug_flags = flags;
            if let RenderBackend::Pixman { renderer } = &mut self.render_backend {
                renderer.set_debug_flags(flags);
            }
            for backend in self.backends.values_mut() {
                for surface in backend.surfaces.values_mut() {
                    surface.drm_output.set_debug_flags(flags);
                }
            }
        }
    }

    pub fn debug_flags(&self) -> DebugFlags {
        self.debug_flags
    }
}

impl DmabufHandler for FavorState<UdevData> {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.backend_data.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        match &mut self.backend_data.render_backend {
            RenderBackend::Gles {
                primary_gpu, gpus, ..
            } => {
                if gpus
                    .single_renderer(primary_gpu)
                    .and_then(|mut renderer| renderer.import_dmabuf(&dmabuf, None))
                    .is_ok()
                {
                    dmabuf.set_node(*primary_gpu);
                    let _ = notifier.successful::<FavorState<UdevData>>();
                } else {
                    notifier.failed();
                }
            }
            RenderBackend::Pixman { .. } => {
                notifier.failed();
            }
        }
    }
}
delegate_dmabuf!(FavorState<UdevData>);

impl Backend for UdevData {
    const HAS_RELATIVE_MOTION: bool = true;
    const HAS_GESTURES: bool = true;

    fn seat_name(&self) -> String {
        self.session.seat()
    }

    fn reset_buffers(&mut self, output: &Output) {
        if let Some(id) = output.user_data().get::<UdevOutputId>() {
            if let Some(gpu) = self.backends.get_mut(&id.device_id) {
                if let Some(surface) = gpu.surfaces.get_mut(&id.crtc) {
                    surface.drm_output.reset_buffers();
                }
            }
        }
    }

    fn early_import(&mut self, surface: &wl_surface::WlSurface) {
        if let RenderBackend::Gles {
            primary_gpu, gpus, ..
        } = &mut self.render_backend
        {
            if let Err(err) = gpus.early_import(*primary_gpu, surface) {
                warn!("Early buffer import failed: {}", err);
            }
        }
    }

    fn update_led_state(&mut self, led_state: LedState) {
        for keyboard in self.keyboards.iter_mut() {
            keyboard.led_update(led_state.into());
        }
    }

    fn screencopy_dmabuf_device(&self) -> Option<u64> {
        match &self.render_backend {
            RenderBackend::Gles { primary_gpu, .. } => Some(primary_gpu.dev_id()),
            RenderBackend::Pixman { .. } => None,
        }
    }

    fn screencopy_dmabuf_formats(&self) -> Vec<(u32, Vec<u64>)> {
        match &self.render_backend {
            RenderBackend::Gles { .. } => {
                let mods = vec![u64::from(Modifier::Linear), u64::from(Modifier::Invalid)];
                vec![
                    (Fourcc::Xrgb8888 as u32, mods.clone()),
                    (Fourcc::Argb8888 as u32, mods.clone()),
                    (Fourcc::Xbgr8888 as u32, mods.clone()),
                    (Fourcc::Abgr8888 as u32, mods),
                ]
            }
            RenderBackend::Pixman { .. } => Vec::new(),
        }
    }

    fn set_color_gains(&mut self, gains: [f32; 3]) {
        let (matrix, inverted) = self.colours;
        for backend in self.backends.values_mut() {
            let crtcs: Vec<crtc::Handle> = backend.surfaces.keys().copied().collect();
            let drm_dev = backend.output_manager.device();
            for crtc in crtcs {
                let len = drm_dev.get_crtc(crtc).map(|c| c.gamma_length() as usize).unwrap_or(0);
                if len < 2 {
                    continue;
                }
                if let Some((prop, now)) = colour_matrix_of(drm_dev, crtc) {
                    // Untouched as long as nobody asks for it.
                    if matrix != favor_config::vision::SAME {
                        match drm_dev.create_property_blob(&crate::night_light::matrix_for_drm(&matrix)) {
                            Ok(blob) => {
                                if let Err(err) = drm_dev.set_property(crtc, prop, blob.into()) {
                                    debug!(?crtc, %err, "Failed to set the colour matrix");
                                }
                                // The screen holds it from now on.
                                if let control::property::Value::Blob(id) = blob {
                                    let _ = drm_dev.destroy_property_blob(id);
                                }
                            }
                            Err(err) => debug!(%err, "Failed to pass the colour matrix"),
                        }
                    } else if now != 0 {
                        if let Err(err) = drm_dev.set_property(crtc, prop, 0) {
                            debug!(?crtc, %err, "Failed to reset the colour matrix");
                        }
                    }
                }
                let [r, g, b] = gains.map(|gain| {
                    let mut ramp = crate::night_light::gamma_ramp(len, gain);
                    if inverted {
                        ramp.iter_mut().for_each(|v| *v = u16::MAX - *v);
                    }
                    ramp
                });
                if let Err(err) = drm_dev.set_gamma(crtc, &r, &g, &b) {
                    debug!(?crtc, %err, "Failed to set CRTC gamma for night light");
                }
            }
        }
    }

    fn set_colour_matrix(&mut self, matrix: favor_config::vision::Matrix, inverted: bool) {
        self.colours = if self.mixes_colours() { (matrix, inverted) } else { (favor_config::vision::SAME, inverted) };
    }

    fn mixes_colours(&self) -> bool {
        self.backends.values().all(|b| b.surfaces.keys().all(|c| colour_matrix_of(b.output_manager.device(), *c).is_some()))
    }

    fn set_dpms(&mut self, on: bool) {
        self.power_outputs(on, &[]);
    }

    fn set_dpms_keeping(&mut self, keep: &[String]) {
        self.power_outputs(false, keep);
    }

    fn rest_refresh(&mut self, outputs: &[String], low: bool) {
        if std::mem::replace(&mut self.panel_rests, low) != low {
            favor_config::board::slow_panel(low);
        }
        for (node, crtc, mode) in std::mem::take(&mut self.rest_modes) {
            let surface = self.backends.get_mut(&node).and_then(|b| b.surfaces.get_mut(&crtc));
            if surface.is_some_and(|s| !s.drm_output.use_mode_unseen(mode)) {
                warn!(?crtc, "The refresh rate from before the rest was not taken");
            }
        }
        if !low {
            return;
        }
        for name in outputs {
            let Some(conn) = self.connector_outputs.get(name) else { continue };
            let Some(surface) = self.backends.get_mut(&conn.node).and_then(|b| b.surfaces.get_mut(&conn.crtc)) else { continue };
            let numbers = |m: &control::Mode| (m.size().0, m.size().1, WlMode::from(*m).refresh.max(0) as u32);
            let now = surface.drm_output.mode_now();
            let modes: Vec<_> = conn.drm_modes.iter().map(numbers).collect();
            let Some(slow) = crate::rest::slowest(numbers(&now), &modes).map(|i| conn.drm_modes[i]) else { continue };
            let taken = surface.drm_output.use_mode_unseen(slow);
            info!(output = %name, millihertz = numbers(&slow).2, taken, "Refresh rate for the resting clock");
            if taken {
                self.rest_modes.push((conn.node, conn.crtc, now));
            }
        }
    }

    fn apply_output_mode(&mut self, output_name: &str, target: DisplayMode) -> Result<(), String> {
        let Some(conn) = self.connector_outputs.get(output_name) else {
            return Err(format!("unknown DRM output: {output_name}"));
        };
        let node = conn.node;
        let crtc = conn.crtc;
        let output = conn.output.clone();
        self.rest_modes.retain(|m| (m.0, m.1) != (node, crtc));

        let drm_mode = conn
            .drm_modes
            .iter()
            .copied()
            .filter(|m| {
                let (w, h) = m.size();
                u32::from(w) == target.width && u32::from(h) == target.height
            })
            .min_by_key(|m| (WlMode::from(*m).refresh as u32).abs_diff(target.refresh_mhz))
            .ok_or_else(|| {
                format!(
                    "DRM mode {}x{}@{:.2} not found on {output_name}",
                    target.width,
                    target.height,
                    target.refresh_mhz as f64 / 1000.0
                )
            })?;

        let old_wl_mode = output.current_mode();
        let new_wl_mode = WlMode::from(drm_mode);
        output.change_current_state(Some(new_wl_mode), None, None, None);

        let UdevData {
            render_backend,
            backends,
            ..
        } = self;

        let Some(device) = backends.get_mut(&node) else {
            output.change_current_state(old_wl_mode, None, None, None);
            return Err(format!("DRM device for {output_name} missing"));
        };
        let Some(surface) = device.surfaces.get_mut(&crtc) else {
            output.change_current_state(old_wl_mode, None, None, None);
            return Err(format!("DRM surface for {output_name} missing"));
        };

        let mode_res: Result<(), String> = match (&mut surface.drm_output, render_backend) {
            (
                SurfaceOutput::Gbm(drm_output),
                RenderBackend::Gles {
                    primary_gpu, gpus, ..
                },
            ) => {
                let target_render_node = surface.render_node.unwrap_or(*primary_gpu);
                match gpus.single_renderer(&target_render_node) {
                    Ok(mut renderer) => drm_output
                        .use_mode::<_, OutputRenderElements<
                            GlesUdevRenderer<'_>,
                            WindowRenderElement<GlesUdevRenderer<'_>>,
                        >>(drm_mode, &mut renderer, &DrmOutputRenderElements::default())
                        .map_err(|e| e.to_string()),
                    Err(err) => Err(err.to_string()),
                }
            }
            (SurfaceOutput::Dumb(drm_output), RenderBackend::Pixman { renderer }) => drm_output
                .use_mode::<_, OutputRenderElements<PixmanRenderer, WindowRenderElement<PixmanRenderer>>>(
                    drm_mode,
                    renderer,
                    &DrmOutputRenderElements::default(),
                )
                .map_err(|e| e.to_string()),
            _ => Err("mismatched DRM output and renderer backend".to_string()),
        };

        match mode_res {
            Ok(()) => {
                surface.drm_output.reset_buffers();
                surface.last_presentation_time = None;
                info!(
                    output = %output_name,
                    width = new_wl_mode.size.w,
                    height = new_wl_mode.size.h,
                    refresh_mhz = new_wl_mode.refresh,
                    "Applied DRM mode via atomic test+commit"
                );
                Ok(())
            }
            Err(err) => {
                warn!(
                    output = %output_name,
                    %err,
                    "DRM mode atomic test failed, rolling back output mode"
                );
                output.change_current_state(old_wl_mode, None, None, None);
                Err(format!("mode change rejected by DRM: {err}"))
            }
        }
    }

    fn set_output_enabled(&mut self, output_name: &str, enabled: bool) -> Result<Option<Output>, String> {
        let Some(conn) = self.connector_outputs.get_mut(output_name) else {
            return Err(format!("unknown DRM output: {output_name}"));
        };
        let node = conn.node;
        let crtc = conn.crtc;
        let output = conn.output.clone();

        let Some(device) = self.backends.get_mut(&node) else {
            return Err(format!("DRM device for {output_name} missing"));
        };
        let Some(surface) = device.surfaces.get_mut(&crtc) else {
            return Err(format!("DRM surface for {output_name} missing"));
        };

        if enabled {
            if surface.global.is_none() {
                surface.global = Some(output.create_global::<FavorState<UdevData>>(&self.dh));
            }
            surface.drm_output.reset_buffers();
            surface.starts_anew();
            conn.enabled = true;
            info!(output = %output_name, "Enabled DRM output");
            Ok(Some(output))
        } else {
            if let Some(global) = surface.global.take() {
                self.dh.remove_global::<FavorState<UdevData>>(global);
            }
            if let Err(err) = surface.drm_output.clear() {
                warn!(output = %output_name, %err, "Failed to clear DRM surface while disabling output");
            }
            surface.starts_anew();
            conn.enabled = false;
            info!(output = %output_name, "Disabled DRM output");
            Ok(Some(output))
        }
    }

    fn set_output_vrr(&mut self, output_name: &str, enabled: bool) -> Result<(), String> {
        let Some(conn) = self.connector_outputs.get(output_name) else {
            return Err(format!("unknown DRM output: {output_name}"));
        };
        let node = conn.node;
        let crtc = conn.crtc;
        let Some(surface) = self
            .backends
            .get_mut(&node)
            .and_then(|d| d.surfaces.get_mut(&crtc))
        else {
            return Err(format!("DRM surface for {output_name} missing"));
        };
        surface.drm_output.use_vrr(enabled)?;
        info!(output = %output_name, vrr = enabled, "Updated DRM VRR_ENABLED property");
        Ok(())
    }

    fn apply_pointer_config(&mut self, cfg: &favor_config::Pointer) {
        for dev in &mut self.pointer_devices {
            input_devices::configure_input_device(dev, cfg);
        }
        self.pointer_image.set_size(cfg.cursor_size);
    }
}


/// How often the compositor looks at favor-tray's files (icons, dock counters).
const TRAY_POLL: Duration = Duration::from_millis(150);
use favor_config::board::is_legion_y700;

pub fn run_udev(socket_name: &str, exec_cmd: Option<String>, installer_mode: bool) {
    let mut event_loop = EventLoop::try_new().expect("Failed to create event loop");
    let display = Display::new().expect("Failed to create Wayland display");
    let mut display_handle = display.handle();

    let (session, notifier) = match LibSeatSession::new() {
        Ok(ret) => ret,
        Err(err) => {
            error!("Could not initialize libseat session: {}", err);
            return;
        }
    };

    let udev_backend = match UdevBackend::new(session.seat()) {
        Ok(ret) => ret,
        Err(err) => {
            error!(error = ?err, "Failed to initialize udev backend");
            return;
        }
    };

    let initial_devices: Vec<(DrmNode, PathBuf)> = udev_backend
        .device_list()
        .filter_map(|(id, path)| DrmNode::from_dev_id(id).ok().map(|node| (node, path.to_path_buf())))
        .collect();

    let primary_gpu_node = find_primary_gpu(&session.seat(), &initial_devices);
    let (render_backend, backend_kind) = match primary_gpu_node {
        Some(primary_gpu) => match GpuManager::new(GbmGlesBackend::with_context_priority(ContextPriority::High)) {
            Ok(gpus) => {
                info!("Attempting GLES backend with primary GPU {}", primary_gpu);
                (
                    RenderBackend::Gles {
                        primary_gpu,
                        gpus,
                        syncobj_state: None,
                    },
                    BackendKind::Gles,
                )
            }
            Err(err) => {
                warn!("Failed to initialize GPU manager ({err}), falling back to Pixman");
                match PixmanRenderer::new() {
                    Ok(renderer) => (RenderBackend::Pixman { renderer }, BackendKind::Pixman),
                    Err(perr) => {
                        error!("Failed to initialize Pixman fallback renderer: {perr}");
                        return;
                    }
                }
            }
        },
        None => {
            warn!("No primary GPU detected, starting with Pixman software renderer");
            match PixmanRenderer::new() {
                Ok(renderer) => (RenderBackend::Pixman { renderer }, BackendKind::Pixman),
                Err(perr) => {
                    error!("Failed to initialize Pixman fallback renderer: {perr}");
                    return;
                }
            }
        }
    };

    let data = UdevData {
        dh: display_handle.clone(),
        dmabuf_state: DmabufState::new(),
        _dmabuf_global: None,
        render_backend,
        session,
        backends: HashMap::new(),
        connector_outputs: HashMap::new(),
        pointer_image: crate::cursor::Cursor::load(),
        pointer_images: Vec::new(),
        pointer_element: PointerElement::default(),
        debug_flags: DebugFlags::empty(),
        keyboards: Vec::new(),
        pointer_devices: Vec::new(),
        input_tracker: None,
        dpms_off: false,
        rest_modes: Vec::new(),
        colours: (favor_config::vision::SAME, false),
        panel_rests: false,
    };
    let mut state = FavorState::init_with_mode(
        display,
        event_loop.handle(),
        data,
        socket_name,
        backend_kind,
        installer_mode,
    );

    let mut libinput_context = if input_devices::has_udev_daemon() {
        info!(
            "Detected udev daemon at {}, using libinput udev backend",
            input_devices::UDEV_CONTROL_PATH
        );
        let mut ctx = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(
            state.backend_data.session.clone().into(),
        );
        if let Err(()) = ctx.udev_assign_seat(&state.seat_name) {
            error!("Failed to assign libinput seat '{}'", state.seat_name);
            return;
        }
        ctx
    } else {
        info!(
            "No udev daemon at {}, using libinput path backend on {}",
            input_devices::UDEV_CONTROL_PATH,
            input_devices::INPUT_DEV_DIR
        );
        let ctx = Libinput::new_from_path::<LibinputSessionInterface<LibSeatSession>>(
            state.backend_data.session.clone().into(),
        );
        let mut tracker = input_devices::PathDeviceTracker::new(
            ctx.clone(),
            PathBuf::from(input_devices::INPUT_DEV_DIR),
        );
        tracker.sync_directory(false);
        state.backend_data.input_tracker = Some(tracker);
        register_path_input_watcher(&event_loop.handle());
        ctx
    };
    let libinput_backend = LibinputInputBackend::new(libinput_context.clone());

    event_loop
        .handle()
        .insert_source(libinput_backend, move |mut event, _, data| {
            let dh = data.backend_data.dh.clone();
            if let InputEvent::DeviceAdded { device } = &mut event {
                input_devices::configure_input_device(device, &data.wm.settings.pointer);
                if device.has_capability(DeviceCapability::TabletTool)
                    || device.has_capability(DeviceCapability::TabletPad)
                {
                    let dev_id = smithay::backend::input::Device::id(device);
                    let dev_name = smithay::backend::input::Device::name(device);
                    let size_mm = device.size().filter(|(w, h)| *w > 0.0 && *h > 0.0);
                    data.tablet_rt.register_device(dev_id.clone(), &dev_name, size_mm);
                    data.builtin_shell.expect_radial_menu();
                    if let Some((w, h)) = size_mm {
                        data.tablet_aspects.insert(dev_id, w / h);
                    }
                }
                if device.has_capability(DeviceCapability::Pointer) {
                    data.backend_data.pointer_devices.push(device.clone());
                }
                if device.has_capability(DeviceCapability::Keyboard) {
                    if let Some(led_state) = data.seat.get_keyboard().map(|keyboard| keyboard.led_state()) {
                        device.led_update(led_state.into());
                    }
                    data.backend_data.keyboards.push(device.clone());
                }
            } else if let InputEvent::DeviceRemoved { ref device } = event {
                if device.has_capability(DeviceCapability::TabletTool)
                    || device.has_capability(DeviceCapability::TabletPad)
                {
                    let dev_id = smithay::backend::input::Device::id(device);
                    let now = data.clock.now().as_millis();
                    data.release_tablet_held_prefix(&format!("stylus:{dev_id}:"), now);
                    data.release_tablet_held_prefix(&format!("pad:{dev_id}:"), now);
                    data.tablet_rt.unregister_device(&dev_id);
                    data.tablet_aspects.remove(&dev_id);
                    if data.tablet_rt.device_names.is_empty() {
                        data.tablet_rt.stylus_cursor_active = false;
                        data.tablet_rt.tool_cursor_status = None;
                        data.tablet_rt.tip_swallowed = false;
                        data.tablet_rt.live.in_proximity = false;
                        data.tablet_rt.live.tip_down = false;
                        data.tablet_rt.live.pressure = 0.0;
                        data.tablet_rt.live.raw_pressure = 0.0;
                        data.close_tablet_radial_menu();
                    }
                }
                if device.has_capability(DeviceCapability::Pointer) {
                    data.backend_data.pointer_devices.retain(|item| item != device);
                }
                if device.has_capability(DeviceCapability::Keyboard) {
                    data.backend_data.keyboards.retain(|item| item != device);
                }
                if let Some(tracker) = data.backend_data.input_tracker.as_mut() {
                    tracker.on_device_removed(device);
                }
            } else if let InputEvent::Special(special) = event {
                use smithay::backend::libinput::LibinputSpecialEvent;
                data.notify_user_activity();
                match special {
                    LibinputSpecialEvent::TabletPadButton { device, button, state, time_usec, .. } => {
                        let dev_id = smithay::backend::input::Device::id(&device);
                        let dev_name = smithay::backend::input::Device::name(&device);
                        data.handle_tablet_pad_button(&dev_id, &dev_name, button, state, (time_usec / 1000) as u32);
                    }
                    LibinputSpecialEvent::TabletPadRing { device, number, position, time_usec, .. } => {
                        let dev_id = smithay::backend::input::Device::id(&device);
                        let dev_name = smithay::backend::input::Device::name(&device);
                        data.handle_tablet_pad_ring(&dev_id, &dev_name, number, position, (time_usec / 1000) as u32);
                    }
                    LibinputSpecialEvent::TabletPadStrip { device, number, position, time_usec, .. } => {
                        let dev_id = smithay::backend::input::Device::id(&device);
                        let dev_name = smithay::backend::input::Device::name(&device);
                        data.handle_tablet_pad_strip(&dev_id, &dev_name, number, position, (time_usec / 1000) as u32);
                    }
                    LibinputSpecialEvent::TabletPadKey { key, state, .. } => {
                        data.handle_tablet_pad_key(key, state);
                    }
                }
                return;
            }

            data.process_input_event(&dh, event)
        })
        .expect("Failed to register libinput event source");

    event_loop
        .handle()
        .insert_source(notifier, move |event, &mut (), data| match event {
            SessionEvent::PauseSession => {
                crate::user_sessions::on_paused();
                crate::user_sessions::set_switch_fade(1.0);
                if crate::user_sessions::EXIT_ON_PAUSE.load(std::sync::atomic::Ordering::Relaxed) {
                    data.running.store(false, std::sync::atomic::Ordering::SeqCst);
                }
                if let Some(tracker) = data.backend_data.input_tracker.as_mut() {
                    tracker.set_session_active(false);
                }
                libinput_context.suspend();
                info!("Pausing session");
                data.let_lock_use_reader(false);

                for backend in data.backend_data.backends.values_mut() {
                    backend.output_manager.pause();
                    backend.active_leases.clear();
                    if let Some(lease_global) = backend.leasing_global.as_mut() {
                        lease_global.suspend();
                    }
                    for surface in backend.surfaces.values_mut() {
                        if let Some(token) = surface.vblank_throttle_timer.take() {
                            data.handle.remove(token);
                        }
                        if let Some(token) = surface.repaint_timer.take() {
                            data.handle.remove(token);
                        }
                        surface.starts_anew();
                    }
                }
            }
            SessionEvent::ActivateSession => {
                info!("Resuming session");
                // The kernel may reset CRTC gamma while another VT owned the display.
                data.handle.insert_idle(|state| state.reapply_night_light());
                // Comes out of the user-switch black once the screen is ours again.
                data.handle.insert_idle(|state| {
                    state.release_stuck_keys();
                    state.let_lock_use_reader(true);
                    let asked = std::fs::remove_file(crate::user_sessions::SHOW_LIST_FILE).is_ok();
                    if crate::user_sessions::SHOW_LIST.swap(false, std::sync::atomic::Ordering::Relaxed) || asked {
                        state.reset_lock_screen(false);
                    }
                    let h = state.handle.clone();
                    let _ = h.insert_source(Timer::from_duration(Duration::from_millis(120)), |_, _, st| {
                        st.run_switch_fade(0.0, None);
                        TimeoutAction::Drop
                    });
                });

                if let Err(err) = libinput_context.resume() {
                    error!("Failed to resume libinput context: {:?}", err);
                }
                if let Some(tracker) = data.backend_data.input_tracker.as_mut() {
                    tracker.set_session_active(true);
                    tracker.sync_directory(true);
                }
                for backend in data.backend_data.backends.values_mut() {
                    if let Err(err) = backend.output_manager.activate(false) {
                        error!("Failed to activate DRM backend: {err}");
                    }
                    if let Some(lease_global) = backend.leasing_global.as_mut() {
                        lease_global.resume::<FavorState<UdevData>>();
                    }
                    for surface in backend.surfaces.values_mut() {
                        surface.drm_output.reset_buffers();
                        surface.starts_anew();
                    }
                }
                data.mark_dirty();
            }
        })
        .expect("Failed to register libseat session notifier");

    // Initialize primary DRM device first so display-only devices can fall back to it.
    let primary_device = primary_gpu_node.and_then(|gpu| {
        let primary_node = gpu.node_with_type(NodeType::Primary).and_then(Result::ok);
        initial_devices
            .iter()
            .find(|(node, _)| {
                primary_node.is_some_and(|p| *node == p) || *node == gpu
            })
            .cloned()
    });

    if let Some((node, ref path)) = primary_device {
        if let Err(err) = state.device_added(node, path) {
            error!("Failed to initialize primary DRM device {}: {err}", path.display());
        }
    }

    let primary_device_node = primary_device.as_ref().map(|(node, _)| *node);
    for (node, path) in &initial_devices {
        if Some(*node) == primary_device_node {
            continue;
        }
        if let Err(err) = state.device_added(*node, path) {
            error!("Skipping DRM device {}: {err}", path.display());
        }
    }

    if state.backend_data.backends.is_empty() {
        error!("No usable DRM devices found, exiting");
        return;
    }

    // Finalize SHM formats, EGL acceleration, dmabuf feedback, and syncobj protocol.
    state.finalize_render_backend(&display_handle);
    state.sync_remote_output_size();

    event_loop
        .handle()
        .insert_source(udev_backend, move |event, _, data| match event {
            UdevEvent::Added { device_id, path } => {
                if let Err(err) = DrmNode::from_dev_id(device_id)
                    .map_err(DeviceAddError::DrmNode)
                    .and_then(|node| data.device_added(node, &path))
                {
                    error!("Skipping hotplugged DRM device {device_id}: {err}");
                }
            }
            UdevEvent::Changed { device_id } => {
                if let Ok(node) = DrmNode::from_dev_id(device_id) {
                    data.device_changed(node);
                }
            }
            UdevEvent::Removed { device_id } => {
                if let Ok(node) = DrmNode::from_dev_id(device_id) {
                    data.device_removed(node);
                }
            }
        })
        .expect("Failed to register udev event source");

    // X11 programs: XWayland starts with the session, DISPLAY is exported for every client.
    state.start_xwayland();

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
                data.let_lock_use_reader(true);
            }
        }) {
            warn!(%err, "Failed to register installer transition channel");
        }
        let first_setup = installer_cmd.split_whitespace().any(|a| a == "--oobe");
        let wait = if first_setup { state.first_start_scene() } else { Duration::ZERO };
        let (socket, running) = (state.socket_name.clone(), state.running.clone());
        let mut start = Some((installer_cmd, socket, running, tx));
        let later = event_loop.handle().insert_source(Timer::from_duration(wait), move |_, _, _| {
            if let Some((cmd, socket, running, tx)) = start.take() {
                spawn_installer_supervisor(cmd, socket, running, tx);
            }
            TimeoutAction::Drop
        });
        if let Err(err) = later {
            error!("The setup cannot start: {err}");
        }
        // Touch and no keyboard: the installer has the one on the screen all the time, the first
        // setup is made for it to come and go with the fields.
        if favor_config::board::touch_without_keyboard() {
            state.wm.settings.accessibility.screen_keyboard = !first_setup;
        }
        state.sync_screen_keyboard();
    } else {
        if let Some(cmd) = exec_cmd {
            spawn_client_supervisor(cmd, state.socket_name.clone(), state.running.clone());
        }
        state.run_autostart_once();
        crate::user_sessions::ON_SCREEN.store(true, std::sync::atomic::Ordering::Relaxed);
        state.let_lock_use_reader(true);
        crate::user_sessions::register_self();
        if crate::state::STARTUP_LOCK.load(std::sync::atomic::Ordering::Relaxed) {
            crate::user_sessions::register_free();
        }
        state.sync_screen_keyboard();
        // A desktop started by a user switch comes in from black, like the one it replaced.
        if std::env::var_os("FAVOR_SESSION_VT").is_some() {
            crate::user_sessions::set_switch_fade(1.0);
            let _ = state.handle.insert_source(Timer::from_duration(Duration::from_millis(350)), |_, _, st| {
                st.run_switch_fade(0.0, None);
                TimeoutAction::Drop
            });
        }
    }

    state.sync_rotation_watch();
    state.always_on_starts();
    state.sync_auto_light();

    info!("Udev backend initialized, starting event loop");
    stop_boot_splash();
    crate::priority::raise_compositor();
    state.gpu_clock = crate::gpu_clock::GpuClock::start();
    let heartbeat = crate::watchdog::start();
    {
        let hb = heartbeat.clone();
        if let Err(err) = event_loop.handle().insert_source(Timer::from_duration(crate::watchdog::BEAT), move |_, _, data| {
            hb.beat();
            data.compact_workspaces_if_idle();
            data.apply_auto_theme();
            TimeoutAction::ToDuration(crate::watchdog::BEAT)
        }) {
            warn!("Watchdog timer: {err}");
        }
    }

    // Tray icons and dock counters: favor-tray writes them the moment a program changes them
    // (a microphone icon switched on in Discord); a stat of two files every 150 ms.
    if let Err(err) = event_loop.handle().insert_source(Timer::from_duration(TRAY_POLL), |_, _, data| {
        data.poll_tray();
        TimeoutAction::ToDuration(TRAY_POLL)
    }) {
        warn!("Tray timer: {err}");
    }

    // Render initial background frame on all connected outputs.
    state.dispatch_repaints();
    if let Err(err) = display_handle.flush_clients() {
        warn!("Failed to flush Wayland clients: {err}");
    }

    while state.running.load(Ordering::SeqCst) {
        if let Err(err) = event_loop.dispatch(None, &mut state) {
            error!("Event loop error: {err}");
            state.running.store(false, Ordering::SeqCst);
            break;
        }

        heartbeat.beat();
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
        state.refresh_desktop_screens();
        state.update_panel_touch();
        state.dispatch_repaints();

        if let Err(err) = display_handle.flush_clients() {
            warn!("Failed to flush Wayland clients: {err}");
        }
    }
}

fn register_path_input_watcher(handle: &LoopHandle<'static, FavorState<UdevData>>) {
    let dir = PathBuf::from(input_devices::INPUT_DEV_DIR);
    match input_devices::InotifyInputWatcher::new(dir) {
        Ok(watcher) => {
            info!(
                dir = input_devices::INPUT_DEV_DIR,
                "Watching input devices for hotplug via inotify"
            );
            let source = Generic::new(watcher, Interest::READ, Mode::Level);
            if let Err(err) = handle.insert_source(source, |_, watcher, data| {
                let events = match watcher.read_events() {
                    Ok(events) => events,
                    Err(err) => {
                        warn!(%err, "Error reading inotify input device events, switching to 2s polling");
                        register_polling_input_watcher(&data.handle);
                        return Ok(PostAction::Remove);
                    }
                };
                for event in events {
                    match event {
                        input_devices::WatchEvent::Created(path) => {
                            let outcome = data
                                .backend_data
                                .input_tracker
                                .as_mut()
                                .map(|tracker| tracker.add_path(&path, true));
                            if outcome == Some(input_devices::AddOutcome::Rejected) && path.exists() {
                                let retry_path = path.clone();
                                let timer = Timer::from_duration(input_devices::HOTPLUG_RETRY_DELAY);
                                if let Err(err) = data.handle.insert_source(timer, move |_, _, state| {
                                    if retry_path.exists() {
                                        if let Some(tracker) = state.backend_data.input_tracker.as_mut() {
                                            tracker.add_path(&retry_path, true);
                                        }
                                    }
                                    TimeoutAction::Drop
                                }) {
                                    debug!(
                                        path = %path.display(),
                                        %err,
                                        "Failed to schedule hotplug retry timer"
                                    );
                                }
                            }
                        }
                        input_devices::WatchEvent::AttributeChanged(path) => {
                            if let Some(tracker) = data.backend_data.input_tracker.as_mut() {
                                tracker.add_path(&path, true);
                            }
                        }
                        input_devices::WatchEvent::Removed(path) => {
                            if let Some(tracker) = data.backend_data.input_tracker.as_mut() {
                                tracker.remove_path(&path);
                            }
                        }
                        input_devices::WatchEvent::Rescan => {
                            if let Some(tracker) = data.backend_data.input_tracker.as_mut() {
                                tracker.sync_directory(false);
                            }
                        }
                    }
                }
                Ok(PostAction::Continue)
            }) {
                warn!("Failed to register inotify input watcher ({err}), falling back to 2s polling");
                register_polling_input_watcher(handle);
            }
        }
        Err(err) => {
            warn!(
                dir = input_devices::INPUT_DEV_DIR,
                %err,
                "Failed to initialize inotify on input directory, falling back to 2s polling"
            );
            register_polling_input_watcher(handle);
        }
    }
}

fn register_polling_input_watcher(handle: &LoopHandle<'static, FavorState<UdevData>>) {
    let timer = Timer::from_duration(input_devices::POLL_INTERVAL);
    if let Err(err) = handle.insert_source(timer, |_, _, data| {
        if let Some(tracker) = data.backend_data.input_tracker.as_mut() {
            tracker.sync_directory(false);
        }
        TimeoutAction::ToDuration(input_devices::POLL_INTERVAL)
    }) {
        error!("Failed to register polling input device timer: {err}");
    }
}

fn find_primary_gpu(seat: &str, devices: &[(DrmNode, PathBuf)]) -> Option<DrmNode> {
    if let Ok(var) = std::env::var("FAVOR_DRM_DEVICE") {
        if let Ok(node) = DrmNode::from_path(&var) {
            return Some(node);
        }
        warn!("Invalid FAVOR_DRM_DEVICE path '{}', falling back to auto-detection", var);
    }

    // Settings → Graphics → "Graphics card of the shell". The choice is on trial during its first
    // start: a marker file is removed once the session has run for a while; if it is still there,
    // that start did not work out and the choice is dropped.
    {
        let root = favor_config::favor_root();
        let marker = root.join("shell-gpu.pending");
        let mut settings = favor_config::Settings::load(&root);
        let pending = marker.exists();
        if pending && !settings.graphics.shell_gpu.is_empty() {
            warn!(card = %settings.graphics.shell_gpu, "The chosen shell graphics card did not start last time: back to automatic");
            settings.graphics.shell_gpu.clear();
            let _ = settings.save(&root);
        }
        let _ = std::fs::remove_file(&marker);
        let ids: Vec<String> = devices
            .iter()
            .map(|(node, _)| {
                let dev = node.dev_id();
                favor_config::gpu::drm_device_id(Path::new("/sys/dev/char"), libc::major(dev), libc::minor(dev)).unwrap_or_default()
            })
            .collect();
        if let Some(i) = favor_config::gpu::shell_choice(&settings.graphics, &ids, false) {
            let node = devices[i].0;
            let node = node.node_with_type(NodeType::Render).and_then(Result::ok).unwrap_or(node);
            info!(card = %ids[i], "Shell graphics card chosen in Settings");
            let _ = std::fs::write(&marker, &ids[i]);
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(45));
                let _ = std::fs::remove_file(&marker);
            });
            return Some(node);
        }
    }

    if let Ok(Some(path)) = primary_gpu(seat) {
        if let Ok(node) = DrmNode::from_path(&path) {
            if let Some(Ok(render)) = node.node_with_type(NodeType::Render) {
                return Some(render);
            }
            return Some(node);
        }
    }

    if let Ok(gpus) = all_gpus(seat) {
        for path in gpus {
            if let Ok(node) = DrmNode::from_path(&path) {
                return Some(node);
            }
        }
    }

    devices.first().map(|(node, _)| *node)
}

impl DrmLeaseHandler for FavorState<UdevData> {
    fn drm_lease_state(&mut self, node: DrmNode) -> &mut DrmLeaseState {
        self.backend_data
            .backends
            .get_mut(&node)
            .and_then(|b| b.leasing_global.as_mut())
            .expect("DRM lease state missing for registered node")
    }

    fn lease_request(
        &mut self,
        node: DrmNode,
        request: DrmLeaseRequest,
    ) -> Result<DrmLeaseBuilder, LeaseRejected> {
        let backend = self
            .backend_data
            .backends
            .get(&node)
            .ok_or_else(LeaseRejected::default)?;

        let drm_device = backend.output_manager.device();
        let mut builder = DrmLeaseBuilder::new(drm_device);
        for conn in request.connectors {
            if let Some((_, crtc)) = backend
                .non_desktop_connectors
                .iter()
                .find(|(handle, _)| *handle == conn)
            {
                builder.add_connector(conn);
                builder.add_crtc(*crtc);
                let planes = drm_device.planes(crtc).map_err(LeaseRejected::with_cause)?;
                let (primary_plane, primary_plane_claim) = planes
                    .primary
                    .iter()
                    .find_map(|plane| {
                        drm_device
                            .claim_plane(plane.handle, *crtc)
                            .map(|claim| (plane, claim))
                    })
                    .ok_or_else(LeaseRejected::default)?;
                builder.add_plane(primary_plane.handle, primary_plane_claim);
                if let Some((cursor, claim)) = planes.cursor.iter().find_map(|plane| {
                    drm_device
                        .claim_plane(plane.handle, *crtc)
                        .map(|claim| (plane, claim))
                }) {
                    builder.add_plane(cursor.handle, claim);
                }
            } else {
                warn!(?conn, "Lease requested for desktop connector, denying request");
                return Err(LeaseRejected::default());
            }
        }

        Ok(builder)
    }

    fn new_active_lease(&mut self, node: DrmNode, lease: DrmLease) {
        if let Some(backend) = self.backend_data.backends.get_mut(&node) {
            backend.active_leases.push(lease);
        }
    }

    fn lease_destroyed(&mut self, node: DrmNode, lease: u32) {
        if let Some(backend) = self.backend_data.backends.get_mut(&node) {
            backend.active_leases.retain(|l| l.id() != lease);
        }
    }
}
delegate_drm_lease!(FavorState<UdevData>);

impl DrmSyncobjHandler for FavorState<UdevData> {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        match &mut self.backend_data.render_backend {
            RenderBackend::Gles { syncobj_state, .. } => syncobj_state.as_mut(),
            RenderBackend::Pixman { .. } => None,
        }
    }
}
smithay::delegate_drm_syncobj!(FavorState<UdevData>);

struct SurfaceData {
    dh: DisplayHandle,
    device_id: DrmNode,
    render_node: Option<DrmNode>,
    global: Option<GlobalId>,
    drm_output: SurfaceOutput,
    disable_direct_scanout: bool,
    dmabuf_feedback: Option<SurfaceDmabufFeedback>,
    last_presentation_time: Option<Time<Monotonic>>,
    /// When the event of that refresh came.
    last_presentation_seen: Option<Time<Monotonic>>,
    vblank_throttle_timer: Option<RegistrationToken>,
    /// Smoothed CPU time of a frame on this output; sets how long after a vblank the next
    /// frame may wait before it has to start rendering.
    render_estimate: Duration,
    /// The frames on the way to the screen.
    ahead: crate::frame_ahead::FrameAhead,
    /// The layers at the bottom as one picture while something moves above them.
    still_ground: crate::still_ground::StillGround,
    /// Extra head start while frames miss their vblank because the GPU is busy with a game.
    gpu_margin: Duration,
    repaint_timer: Option<RegistrationToken>,
    render_state: RenderState,
}

impl SurfaceData {
    /// Whatever was on the way is lost: the screen was switched or taken away.
    fn starts_anew(&mut self) {
        self.ahead.forget();
        self.render_state = RenderState::Idle;
    }
}

impl Drop for SurfaceData {
    fn drop(&mut self) {
        if let Some(global) = self.global.take() {
            self.dh.remove_global::<FavorState<UdevData>>(global);
        }
    }
}

struct BackendData {
    surfaces: HashMap<crtc::Handle, SurfaceData>,
    non_desktop_connectors: Vec<(connector::Handle, crtc::Handle)>,
    leasing_global: Option<DrmLeaseState>,
    active_leases: Vec<DrmLease>,
    output_manager: OutputManager,
    drm_scanner: DrmScanner,
    registration_token: RegistrationToken,
}

#[derive(Debug, thiserror::Error)]
enum DeviceAddError {
    #[error("Failed to open device using libseat: {0}")]
    DeviceOpen(libseat::Error),
    #[error("Failed to initialize DRM device: {0}")]
    DrmDevice(DrmError),
    #[error("Failed to initialize GBM device: {0}")]
    GbmDevice(std::io::Error),
    #[error("Failed to access DRM node: {0}")]
    DrmNode(CreateDrmNodeError),
    #[error("Failed to initialize EGL/GLES on GPU: {0}")]
    AddNode(egl::Error),
    #[error("Device is software-rendered or has no render node")]
    NoRenderNode,
    #[error("Primary GPU is missing")]
    PrimaryGpuMissing,
    #[error("Failed to initialize Pixman fallback renderer: {0}")]
    Pixman(PixmanError),
}

fn pixman_render_formats(renderer: &PixmanRenderer) -> FormatSet {
    renderer
        .dmabuf_formats()
        .into_iter()
        .flat_map(|fmt| {
            [
                fmt,
                Format {
                    code: fmt.code,
                    modifier: Modifier::Invalid,
                },
            ]
        })
        .collect()
}

fn get_surface_dmabuf_feedback(
    primary_gpu: DrmNode,
    render_node: Option<DrmNode>,
    scanout_node: DrmNode,
    gpus: &mut GpuManager<GbmGlesBackend<GlesRenderer, DrmDeviceFd>>,
    surface: &DrmSurface,
) -> Option<SurfaceDmabufFeedback> {
    let primary_formats = gpus.single_renderer(&primary_gpu).ok()?.dmabuf_formats();
    let render_formats = if let Some(render_node) = render_node {
        gpus.single_renderer(&render_node).ok()?.dmabuf_formats()
    } else {
        FormatSet::default()
    };

    let all_render_formats = primary_formats
        .iter()
        .chain(render_formats.iter())
        .copied()
        .collect::<FormatSet>();

    let planes = surface.planes().clone();
    let planes_formats = surface
        .plane_info()
        .formats
        .iter()
        .copied()
        .chain(planes.overlay.into_iter().flat_map(|p| p.formats))
        .collect::<FormatSet>()
        .intersection(&all_render_formats)
        .copied()
        .collect::<FormatSet>();

    let builder = DmabufFeedbackBuilder::new(primary_gpu.dev_id(), primary_formats);
    let render_feedback = if let Some(render_node) = render_node {
        builder
            .clone()
            .add_preference_tranche(render_node.dev_id(), None, render_formats.clone())
            .build()
            .ok()?
    } else {
        builder.clone().build().ok()?
    };

    let scanout_feedback = builder
        .add_preference_tranche(
            surface.device_fd().dev_id().ok()?,
            Some(zwp_linux_dmabuf_feedback_v1::TrancheFlags::Scanout),
            planes_formats,
        )
        .add_preference_tranche(scanout_node.dev_id(), None, render_formats)
        .build()
        .ok()?;

    Some(SurfaceDmabufFeedback {
        render_feedback,
        scanout_feedback,
    })
}

impl FavorState<UdevData> {
    fn finalize_render_backend(&mut self, display_handle: &DisplayHandle) {
        match &mut self.backend_data.render_backend {
            RenderBackend::Gles {
                primary_gpu,
                gpus,
                syncobj_state,
            } => {
                let primary_gpu = *primary_gpu;
                match gpus.single_renderer(&primary_gpu) {
                    Ok(mut renderer) => {
                        self.shm_state.update_formats(renderer.shm_formats());

                        info!(?primary_gpu, "Initializing EGL hardware acceleration");
                        match renderer.bind_wl_display(display_handle) {
                            Ok(_) => info!("EGL hardware acceleration enabled"),
                            Err(err) => info!(?err, "EGL wl_display binding unavailable"),
                        }

                        let dmabuf_formats = renderer.dmabuf_formats();
                        if let Ok(default_feedback) =
                            DmabufFeedbackBuilder::new(primary_gpu.dev_id(), dmabuf_formats).build()
                        {
                            let global = self
                                .backend_data
                                .dmabuf_state
                                .create_global_with_default_feedback::<FavorState<UdevData>>(
                                    display_handle,
                                    &default_feedback,
                                );
                            self.backend_data._dmabuf_global = Some(global);
                        }
                    }
                    Err(err) => {
                        warn!("Failed to get primary GPU renderer during finalization: {err}");
                    }
                }

                for (node, backend_data) in self.backend_data.backends.iter_mut() {
                    for surface_data in backend_data.surfaces.values_mut() {
                        if let SurfaceOutput::Gbm(drm_output) = &surface_data.drm_output {
                            surface_data.dmabuf_feedback = surface_data.dmabuf_feedback.take().or_else(|| {
                                drm_output.with_compositor(|compositor| {
                                    get_surface_dmabuf_feedback(
                                        primary_gpu,
                                        surface_data.render_node,
                                        *node,
                                        gpus,
                                        compositor.surface(),
                                    )
                                })
                            });
                        }
                    }
                }

                if let Some(primary_node) = primary_gpu.node_with_type(NodeType::Primary).and_then(Result::ok)
                {
                    if let Some(backend) = self.backend_data.backends.get(&primary_node) {
                        let import_device = backend.output_manager.device().device_fd().clone();
                        if supports_syncobj_eventfd(&import_device) {
                            *syncobj_state =
                                Some(DrmSyncobjState::new::<FavorState<UdevData>>(display_handle, import_device));
                        }
                    }
                }
            }
            RenderBackend::Pixman { renderer } => {
                info!("Running on Pixman software renderer backend");
                self.shm_state.update_formats(renderer.shm_formats());
            }
        }
    }

    fn device_added(&mut self, node: DrmNode, path: &Path) -> Result<(), DeviceAddError> {
        let fd = self
            .backend_data
            .session
            .open(
                path,
                OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
            )
            .map_err(DeviceAddError::DeviceOpen)?;

        let fd = DrmDeviceFd::new(DeviceFd::from(fd));
        let (drm, notifier) = DrmDevice::new(fd.clone(), true).map_err(DeviceAddError::DrmDevice)?;

        let output_manager = self.create_output_manager(node, fd, drm)?;

        let registration_token = self
            .handle
            .insert_source(
                notifier,
                move |event, metadata, data: &mut FavorState<_>| match event {
                    DrmEvent::VBlank(crtc) => {
                        profiling::scope!("vblank", &format!("{crtc:?}"));
                        data.frame_finish(node, crtc, metadata);
                    }
                    DrmEvent::Error(error) => {
                        error!("{:?}", error);
                    }
                },
            )
            .expect("Failed to register DRM event source");

        self.backend_data.backends.insert(
            node,
            BackendData {
                registration_token,
                output_manager,
                drm_scanner: DrmScanner::new(),
                non_desktop_connectors: Vec::new(),
                surfaces: HashMap::new(),
                leasing_global: DrmLeaseState::new::<FavorState<UdevData>>(&self.display_handle, &node)
                    .inspect_err(|err| {
                        warn!(?err, "Failed to initialize DRM lease global for {}", node);
                    })
                    .ok(),
                active_leases: Vec::new(),
            },
        );

        self.device_changed(node);
        Ok(())
    }

    fn create_output_manager(
        &mut self,
        node: DrmNode,
        fd: DrmDeviceFd,
        drm: DrmDevice,
    ) -> Result<OutputManager, DeviceAddError> {
        let allow_pixman_fallback = self.backend_data.backends.is_empty();

        let gles_attempt = {
            let UdevData {
                render_backend,
                backends,
                ..
            } = &mut self.backend_data;

            if let RenderBackend::Gles {
                primary_gpu, gpus, ..
            } = render_backend
            {
                let prep: Result<_, DeviceAddError> = (|| {
                    let gbm = GbmDevice::new(fd.clone()).map_err(DeviceAddError::GbmDevice)?;

                    let render_node = (|| -> Result<DrmNode, DeviceAddError> {
                        // SAFETY: `gbm` is a valid GBM device and lives for the duration of EGLDisplay usage.
                        let display =
                            unsafe { EGLDisplay::new(gbm.clone()).map_err(DeviceAddError::AddNode)? };
                        let egl_device =
                            EGLDevice::device_for_display(&display).map_err(DeviceAddError::AddNode)?;

                        if egl_device.is_software() {
                            return Err(DeviceAddError::NoRenderNode);
                        }

                        let render_node = egl_device.try_get_render_node().ok().flatten().unwrap_or(node);
                        gpus.as_mut()
                            .add_node(render_node, gbm.clone())
                            .map_err(DeviceAddError::AddNode)?;

                        // Verify that an actual GLES renderer context can be created on this node.
                        let mut renderer = gpus
                            .single_renderer(&render_node)
                            .map_err(|_| DeviceAddError::NoRenderNode)?;
                        // Virtual adapters with 3D turned off still give OpenGL, computed by the
                        // processor: shaders and blur would take all of it.
                        let name = gl_renderer_name(renderer.as_mut());
                        if is_software_gl(&name) {
                            warn!("{node}: OpenGL is emulated by the processor ({name}), drawing without it");
                            return Err(DeviceAddError::NoRenderNode);
                        }

                        Ok(render_node)
                    })()
                    .inspect_err(|err| {
                        warn!(?err, "Failed to initialize GPU GLES node for {node}");
                    })
                    .ok();

                    let allocator = render_node
                        .is_some()
                        .then(|| {
                            GbmAllocator::new(
                                gbm.clone(),
                                GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
                            )
                        })
                        .or_else(|| {
                            backends
                                .get(primary_gpu)
                                .or_else(|| {
                                    backends.values().find(|backend| {
                                        backend.output_manager.render_node() == Some(*primary_gpu)
                                    })
                                })
                                .and_then(|backend| match &backend.output_manager {
                                    OutputManager::Gbm {
                                        drm_output_manager, ..
                                    } => Some(drm_output_manager.allocator().clone()),
                                    OutputManager::Dumb { .. } => None,
                                })
                        })
                        .ok_or(DeviceAddError::PrimaryGpuMissing)?;

                    let framebuffer_exporter = GbmFramebufferExporter::new(gbm.clone(), render_node);
                    let color_formats = if std::env::var("FAVOR_DISABLE_10BIT").is_ok() {
                        SUPPORTED_FORMATS_8BIT_ONLY
                    } else {
                        SUPPORTED_FORMATS
                    };

                    let target_node = render_node.unwrap_or(*primary_gpu);
                    let mut renderer = gpus
                        .single_renderer(&target_node)
                        .map_err(|_| DeviceAddError::PrimaryGpuMissing)?;
                    let render_formats = renderer
                        .as_mut()
                        .egl_context()
                        .dmabuf_render_formats()
                        .iter()
                        .filter(|format| render_node.is_some() || format.modifier == Modifier::Linear)
                        .copied()
                        .collect::<FormatSet>();

                    if let Some(rn) = render_node {
                        if allow_pixman_fallback {
                            *primary_gpu = rn;
                        }
                    }

                    Ok((gbm, render_node, allocator, framebuffer_exporter, color_formats, render_formats))
                })();

                Some(prep)
            } else {
                None
            }
        };

        if let Some(attempt) = gles_attempt {
            match attempt {
                Ok((gbm, render_node, allocator, framebuffer_exporter, color_formats, render_formats)) => {
                    let drm_output_manager = DrmOutputManager::new(
                        drm,
                        allocator,
                        framebuffer_exporter,
                        Some(gbm),
                        color_formats.iter().copied(),
                        render_formats,
                    );
                    return Ok(OutputManager::Gbm {
                        drm_output_manager,
                        render_node,
                    });
                }
                Err(err) if allow_pixman_fallback => {
                    warn!("GLES initialization failed ({err}), falling back to Pixman software renderer");
                    let renderer = PixmanRenderer::new().map_err(DeviceAddError::Pixman)?;
                    self.backend_data.render_backend = RenderBackend::Pixman { renderer };
                    self.frame_stats.set_backend(BackendKind::Pixman);
                    favor_shell::set_frost(false);
                    return self.create_dumb_output_manager(fd, drm);
                }
                Err(err) => return Err(err),
            }
        }

        self.create_dumb_output_manager(fd, drm)
    }

    fn create_dumb_output_manager(
        &self,
        fd: DrmDeviceFd,
        drm: DrmDevice,
    ) -> Result<OutputManager, DeviceAddError> {
        let RenderBackend::Pixman { renderer } = &self.backend_data.render_backend else {
            return Err(DeviceAddError::PrimaryGpuMissing);
        };
        let render_formats = pixman_render_formats(renderer);
        let drm_output_manager = DrmOutputManager::new(
            drm,
            DumbAllocatorWrapper(fd.clone()),
            fd,
            None,
            SUPPORTED_FORMATS_PIXMAN.iter().copied(),
            render_formats,
        );
        Ok(OutputManager::Dumb { drm_output_manager })
    }

    fn connector_connected(&mut self, node: DrmNode, connector: connector::Info, crtc: crtc::Handle) {
        // A new monitor starts with neutral gamma: apply night light once its CRTC exists.
        self.handle.insert_idle(|state| state.reapply_night_light());
        let Some(device) = self.backend_data.backends.get_mut(&node) else {
            return;
        };

        let output_name = format!("{}-{}", connector.interface().as_str(), connector.interface_id());
        info!(?crtc, "Setting up connector {}", output_name);

        let drm_device = device.output_manager.device();

        let non_desktop = drm_device
            .get_properties(connector.handle())
            .ok()
            .and_then(|props| {
                let (info, value) = props
                    .into_iter()
                    .filter_map(|(handle, value)| {
                        let info = drm_device.get_property(handle).ok()?;
                        Some((info, value))
                    })
                    .find(|(info, _)| info.name().to_str() == Ok("non-desktop"))?;

                info.value_type().convert_value(value).as_boolean()
            })
            .unwrap_or(false);

        let (make, model) = read_connector_edid(drm_device, connector.handle())
            .and_then(|blob| parse_edid(&blob))
            .unwrap_or_else(|| (String::from("Unknown"), String::from("Unknown")));

        let prop_vrr_capable = read_connector_vrr_capable(drm_device, connector.handle());

        if non_desktop {
            info!("Connector {} is non-desktop, setting up for leasing", output_name);
            device.non_desktop_connectors.push((connector.handle(), crtc));
            if let Some(lease_state) = device.leasing_global.as_mut() {
                lease_state.add_connector::<FavorState<UdevData>>(
                    connector.handle(),
                    output_name,
                    format!("{} {}", make, model),
                );
            }
            return;
        }

        let drm_modes: Vec<smithay::reexports::drm::control::Mode> = connector.modes().to_vec();
        if drm_modes.is_empty() {
            warn!("Connector {} has no available modes", output_name);
            return;
        }

        let display_modes: Vec<DisplayMode> = drm_modes
            .iter()
            .map(|&m| {
                let wl = WlMode::from(m);
                DisplayMode {
                    width: wl.size.w.max(1) as u32,
                    height: wl.size.h.max(1) as u32,
                    refresh_mhz: wl.refresh.max(0) as u32,
                    preferred: m.mode_type().contains(ModeTypeFlags::PREFERRED),
                }
            })
            .collect();

        let make_model = format_make_model(&make, &model);
        let saved_cfg = find_saved_output_config(&self.wm.settings.display, &output_name, &make_model).cloned();

        let default_mode = select_default_mode_for_pen(&display_modes, favor_config::board::pen_max_hz_of(&output_name))
            .unwrap_or(display_modes[0]);
        let chosen_mode = saved_cfg
            .as_ref()
            .and_then(|c| c.mode)
            .and_then(|(w, h, r)| match_mode(&display_modes, w, h, Some(r)))
            .unwrap_or(default_mode);

        let drm_mode = drm_modes
            .iter()
            .copied()
            .filter(|m| {
                let (w, h) = m.size();
                u32::from(w) == chosen_mode.width && u32::from(h) == chosen_mode.height
            })
            .min_by_key(|m| (WlMode::from(*m).refresh as u32).abs_diff(chosen_mode.refresh_mhz))
            .unwrap_or(drm_modes[0]);
        let wl_mode = WlMode::from(drm_mode);

        let preferred_drm_mode = drm_modes
            .iter()
            .copied()
            .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
            .unwrap_or(drm_mode);

        let (phys_w, phys_h) = connector.size().unwrap_or((0, 0));
        // Lenovo Legion Y700 (gen 3: 1600x2560, gen 5: 1904x3040) has a native portrait DSI
        // panel; default to landscape 270° + 2.0x HiDPI unless the user saved an explicit layout.
        let is_y700_panel = saved_cfg.is_none()
            && output_name.starts_with("DSI-")
            && chosen_mode.height > chosen_mode.width
            && is_legion_y700();
        let chosen_scale = saved_cfg
            .as_ref()
            .map(|c| sanitize_scale(c.scale))
            .unwrap_or_else(|| {
                if is_y700_panel {
                    2.0
                } else {
                    auto_scale_for_dpi(chosen_mode.width, chosen_mode.height, phys_w, phys_h)
                }
            });
        let chosen_transform = saved_cfg
            .as_ref()
            .and_then(|c| parse_transform(&c.transform))
            .unwrap_or(if is_y700_panel {
                Transform::_270
            } else {
                Transform::Normal
            });
        let chosen_transform_str = transform_to_str(chosen_transform).to_string();
        let explicit_position = saved_cfg.as_ref().and_then(|c| c.position);
        let want_primary = saved_cfg.as_ref().is_some_and(|c| c.primary);
        let start_enabled = saved_cfg
            .as_ref()
            .map(|c| c.enabled || self.display_state.enabled_count() == 0)
            .unwrap_or(true);
        let want_vrr = saved_cfg.as_ref().is_some_and(|c| c.vrr);

        let output = Output::new(
            output_name.clone(),
            PhysicalProperties {
                size: (phys_w as i32, phys_h as i32).into(),
                subpixel: connector.subpixel().into(),
                make: make.clone(),
                model: model.clone(),
            },
        );
        let global = output.create_global::<FavorState<UdevData>>(&self.display_handle);

        let x = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .fold(0, |acc, geo| acc + geo.size.w);
        let position = explicit_position.map(Point::from).unwrap_or_else(|| (x, 0).into());

        for &mode in &drm_modes {
            output.add_mode(WlMode::from(mode));
        }
        output.set_preferred(WlMode::from(preferred_drm_mode));
        output.change_current_state(
            Some(wl_mode),
            Some(chosen_transform),
            Some(OutputScale::Fractional(chosen_scale)),
            Some(position),
        );
        self.space.map_output(&output, position);

        output.user_data().insert_if_missing(|| UdevOutputId {
            crtc,
            device_id: node,
        });

        let driver = match drm_device.get_driver() {
            Ok(driver) => driver,
            Err(err) => {
                warn!("Failed to query DRM driver: {}", err);
                self.space.unmap_output(&output);
                self.display_handle.remove_global::<FavorState<UdevData>>(global);
                return;
            }
        };

        let mut planes = match drm_device.planes(&crtc) {
            Ok(planes) => planes,
            Err(err) => {
                warn!("Failed to query CRTC planes: {}", err);
                self.space.unmap_output(&output);
                self.display_handle.remove_global::<FavorState<UdevData>>(global);
                return;
            }
        };

        // Overlay planes can break atomic commits on NVIDIA drivers.
        if driver.name().to_string_lossy().to_lowercase().contains("nvidia")
            || driver
                .description()
                .to_string_lossy()
                .to_lowercase()
                .contains("nvidia")
        {
            planes.overlay = vec![];
        }

        let UdevData {
            render_backend,
            backends,
            debug_flags,
            ..
        } = &mut self.backend_data;

        let Some(device) = backends.get_mut(&node) else {
            self.space.unmap_output(&output);
            self.display_handle.remove_global::<FavorState<UdevData>>(global);
            return;
        };

        let (drm_output, dmabuf_feedback, render_node) = match (&mut device.output_manager, render_backend) {
            (
                OutputManager::Gbm {
                    drm_output_manager,
                    render_node,
                },
                RenderBackend::Gles {
                    primary_gpu, gpus, ..
                },
            ) => {
                let target_render_node = render_node.unwrap_or(*primary_gpu);
                let mut renderer = match gpus.single_renderer(&target_render_node) {
                    Ok(r) => r,
                    Err(err) => {
                        warn!("Failed to acquire GLES renderer for connector: {err}");
                        self.space.unmap_output(&output);
                        self.display_handle.remove_global::<FavorState<UdevData>>(global);
                        return;
                    }
                };
                let drm_output = match drm_output_manager.initialize_output::<_, OutputRenderElements<
                    GlesUdevRenderer<'_>,
                    WindowRenderElement<GlesUdevRenderer<'_>>,
                >>(
                    crtc,
                    drm_mode,
                    &[connector.handle()],
                    &output,
                    Some(planes),
                    &mut renderer,
                    &DrmOutputRenderElements::default(),
                ) {
                    Ok(drm_output) => drm_output,
                    Err(err) => {
                        warn!("Failed to initialize DRM output (GLES): {}", err);
                        self.space.unmap_output(&output);
                        self.display_handle.remove_global::<FavorState<UdevData>>(global);
                        return;
                    }
                };
                let dmabuf_feedback = drm_output.with_compositor(|compositor| {
                    compositor.set_debug_flags(*debug_flags);
                    get_surface_dmabuf_feedback(
                        *primary_gpu,
                        *render_node,
                        node,
                        gpus,
                        compositor.surface(),
                    )
                });
                (SurfaceOutput::Gbm(drm_output), dmabuf_feedback, *render_node)
            }
            (OutputManager::Dumb { drm_output_manager }, RenderBackend::Pixman { renderer }) => {
                let drm_output = match drm_output_manager.initialize_output::<_, OutputRenderElements<
                    PixmanRenderer,
                    WindowRenderElement<PixmanRenderer>,
                >>(
                    crtc,
                    drm_mode,
                    &[connector.handle()],
                    &output,
                    Some(planes),
                    renderer,
                    &DrmOutputRenderElements::default(),
                ) {
                    Ok(drm_output) => drm_output,
                    Err(err) => {
                        warn!("Failed to initialize DRM output (Pixman): {}", err);
                        self.space.unmap_output(&output);
                        self.display_handle.remove_global::<FavorState<UdevData>>(global);
                        return;
                    }
                };
                drm_output.with_compositor(|compositor| {
                    compositor.set_debug_flags(*debug_flags);
                });
                (SurfaceOutput::Dumb(drm_output), None, None)
            }
            _ => {
                warn!("Mismatched DRM output manager and render backend");
                self.space.unmap_output(&output);
                self.display_handle.remove_global::<FavorState<UdevData>>(global);
                return;
            }
        };

        let disable_direct_scanout = std::env::var("FAVOR_DISABLE_DIRECT_SCANOUT").is_ok();
        let vrr_capable = prop_vrr_capable || drm_output.vrr_supported(connector.handle());
        let mut drm_output = drm_output;
        let vrr_enabled = if want_vrr && vrr_capable {
            match drm_output.use_vrr(true) {
                Ok(()) => true,
                Err(err) => {
                    warn!(output = %output_name, %err, "Failed to enable VRR at connector setup");
                    false
                }
            }
        } else {
            false
        };

        let mut surface_global = Some(global);
        if !start_enabled {
            if let Some(g) = surface_global.take() {
                self.display_handle.remove_global::<FavorState<UdevData>>(g);
            }
            let _ = drm_output.clear();
            self.space.unmap_output(&output);
        }

        let surface = SurfaceData {
            dh: self.display_handle.clone(),
            device_id: node,
            render_node,
            global: surface_global,
            drm_output,
            disable_direct_scanout,
            dmabuf_feedback,
            last_presentation_time: None,
            last_presentation_seen: None,
            vblank_throttle_timer: None,
            render_estimate: Duration::from_millis(4),
            ahead: Default::default(),
            still_ground: Default::default(),
            gpu_margin: Duration::ZERO,
            repaint_timer: None,
            render_state: RenderState::Idle,
        };

        device.surfaces.insert(crtc, surface);
        self.backend_data.connector_outputs.insert(
            output_name.clone(),
            ConnectedOutput {
                node,
                connector: connector.handle(),
                crtc,
                output,
                drm_modes,
                enabled: start_enabled,
            },
        );
        self.display_state.upsert(OutputInfo {
            name: output_name,
            make,
            model,
            physical_mm: (phys_w, phys_h),
            enabled: start_enabled,
            primary: want_primary,
            current: Some(chosen_mode),
            modes: display_modes,
            scale: chosen_scale,
            transform: chosen_transform_str,
            position: (position.x, position.y),
            explicit_position,
            vrr_capable,
            vrr: vrr_enabled,
        });
        self.relayout_outputs();
        self.mark_dirty();
    }

    fn connector_disconnected(&mut self, node: DrmNode, connector: connector::Info, crtc: crtc::Handle) {
        let Some(device) = self.backend_data.backends.get_mut(&node) else {
            return;
        };

        if let Some(pos) = device
            .non_desktop_connectors
            .iter()
            .position(|(handle, _)| *handle == connector.handle())
        {
            device.non_desktop_connectors.remove(pos);
            if let Some(leasing_state) = device.leasing_global.as_mut() {
                leasing_state.withdraw_connector(connector.handle());
            }
        } else {
            if let Some(mut surface) = device.surfaces.remove(&crtc) {
                if let Some(token) = surface.vblank_throttle_timer.take() {
                    self.handle.remove(token);
                }
                if let Some(token) = surface.repaint_timer.take() {
                    self.handle.remove(token);
                }
            }

            let output_name = format!("{}-{}", connector.interface().as_str(), connector.interface_id());
            let output = self
                .space
                .outputs()
                .find(|o| {
                    o.user_data()
                        .get::<UdevOutputId>()
                        .map(|id| id.device_id == node && id.crtc == crtc)
                        .unwrap_or(false)
                })
                .cloned();

            let old_geo = output.as_ref().and_then(|o| self.space.output_geometry(o));
            let name = output.as_ref().map(Output::name).unwrap_or(output_name);

            if let Some(output) = output {
                self.wm_remember_screen(&output);
                self.space.unmap_output(&output);
            }
            self.backend_data.connector_outputs.remove(&name);
            self.display_state.remove(&name);
            self.handle_output_disconnected(&name);
            self.relayout_outputs();

            if let Some(old_geo) = old_geo {
                if let Some(target) = self.primary_output() {
                    self.wm_relocate_windows_from_output(old_geo, &target);
                }
            }
            self.wm_note_shelter();
        }

        let UdevData {
            render_backend,
            backends,
            ..
        } = &mut self.backend_data;

        if let Some(device) = backends.get_mut(&node) {
            match (&mut device.output_manager, render_backend) {
                (
                    OutputManager::Gbm {
                        drm_output_manager,
                        render_node,
                    },
                    RenderBackend::Gles {
                        primary_gpu, gpus, ..
                    },
                ) => {
                    let target_render_node = render_node.unwrap_or(*primary_gpu);
                    if let Ok(mut renderer) = gpus.single_renderer(&target_render_node) {
                        let _ = drm_output_manager.try_to_restore_modifiers::<_, OutputRenderElements<
                            GlesUdevRenderer<'_>,
                            WindowRenderElement<GlesUdevRenderer<'_>>,
                        >>(&mut renderer, &DrmOutputRenderElements::default());
                    }
                }
                (OutputManager::Dumb { drm_output_manager }, RenderBackend::Pixman { renderer }) => {
                    let _ = drm_output_manager.try_to_restore_modifiers::<_, OutputRenderElements<
                        PixmanRenderer,
                        WindowRenderElement<PixmanRenderer>,
                    >>(renderer, &DrmOutputRenderElements::default());
                }
                _ => {}
            }
        }

        self.mark_dirty();
    }

    fn device_changed(&mut self, node: DrmNode) {
        let Some(device) = self.backend_data.backends.get_mut(&node) else {
            return;
        };

        let scan_result = match device
            .drm_scanner
            .scan_connectors(device.output_manager.device())
        {
            Ok(scan_result) => scan_result,
            Err(err) => {
                warn!(?err, "Failed to scan connectors");
                return;
            }
        };

        for event in scan_result {
            match event {
                DrmScanEvent::Connected {
                    connector,
                    crtc: Some(crtc),
                } => {
                    self.connector_connected(node, connector, crtc);
                }
                DrmScanEvent::Disconnected {
                    connector,
                    crtc: Some(crtc),
                } => {
                    self.connector_disconnected(node, connector, crtc);
                }
                _ => {}
            }
        }

        self.relayout_outputs();
        self.mark_dirty();
    }

    fn device_removed(&mut self, node: DrmNode) {
        let Some(device) = self.backend_data.backends.get_mut(&node) else {
            return;
        };

        let crtcs: Vec<_> = device
            .drm_scanner
            .crtcs()
            .map(|(info, crtc)| (info.clone(), crtc))
            .collect();

        for (connector, crtc) in crtcs {
            self.connector_disconnected(node, connector, crtc);
        }

        debug!("Surfaces dropped for device {}", node);

        if let Some(mut backend_data) = self.backend_data.backends.remove(&node) {
            if let Some(mut leasing_global) = backend_data.leasing_global.take() {
                leasing_global.disable_global::<FavorState<UdevData>>();
            }

            if let (Some(render_node), RenderBackend::Gles { gpus, .. }) = (
                backend_data.output_manager.render_node(),
                &mut self.backend_data.render_backend,
            ) {
                gpus.as_mut().remove_node(&render_node);
            }

            self.handle.remove(backend_data.registration_token);
            debug!("Dropped DRM device {}", node);
        }

        self.relayout_outputs();
        self.mark_dirty();
    }

    /// Something moves: the frame after this one is needed too.
    fn wants_next_frame(&self) -> bool {
        if self.backend_data.dpms_off {
            self.builtin_shell.ambient_needs_frame()
        } else {
            self.has_active_animations()
        }
    }

    /// While the screen rests with the clock on: the only CRTCs that are lit.
    fn resting_crtcs(&self) -> Option<Vec<(DrmNode, crtc::Handle)>> {
        if !self.backend_data.dpms_off || !self.builtin_shell.is_ambient() {
            return None;
        }
        let primary = self.shell_primary_output_name();
        Some(
            self.space
                .outputs()
                .filter(|o| self.builtin_shell.is_panel_output(o, primary.as_deref()))
                .filter_map(|o| o.user_data().get::<UdevOutputId>().map(|id| (id.device_id, id.crtc)))
                .collect(),
        )
    }

    fn dispatch_repaints(&mut self) {
        let dirty = self.take_dirty();
        let pending_shots = self.screenshots.has_any_pending();
        let pending_copies = self.screencopy.has_immediate_pending();
        let pending_remote = self.remote.needs_immediate_capture();
        let pending_recording = self.recording.needs_immediate_capture();
        let animating = self.has_active_animations();
        if self.backend_data.dpms_off
            && !pending_shots
            && !pending_copies
            && !pending_remote
            && !pending_recording
            && !self.builtin_shell.ambient_needs_frame()
        {
            return;
        }
        let resting = self.resting_crtcs();
        if !dirty
            && !pending_shots
            && !pending_copies
            && !pending_remote
            && !pending_recording
            && !animating
        {
            return;
        }

        // Our own movement, not a window that draws: a game keeps its short way to the screen.
        let moves = self.wants_next_frame() || self.finger.is_down();
        let mut to_render = Vec::new();
        let mut timers_to_cancel = Vec::new();
        for (&node, backend) in self.backend_data.backends.iter_mut() {
            for (&crtc, surface) in backend.surfaces.iter_mut() {
                if surface.global.is_none() || resting.as_ref().is_some_and(|r| !r.contains(&(node, crtc))) {
                    continue;
                }
                match &mut surface.render_state {
                    RenderState::Idle => {
                        surface.render_state = RenderState::Scheduled;
                        to_render.push((node, crtc));
                    }
                    RenderState::WallpaperScheduled => {
                        if let Some(tok) = surface.repaint_timer.take() {
                            timers_to_cancel.push(tok);
                        }
                        surface.render_state = RenderState::Scheduled;
                        to_render.push((node, crtc));
                    }
                    RenderState::WaitingForVBlank { .. } if moves && surface.ahead.has_room() => {
                        surface.render_state = RenderState::Scheduled;
                        to_render.push((node, crtc));
                    }
                    RenderState::WaitingForVBlank { dirty } => {
                        *dirty = true;
                    }
                    RenderState::Scheduled => {}
                }
            }
        }
        for tok in timers_to_cancel {
            self.handle.remove(tok);
        }

        let now = self.clock.now();
        for (node, crtc) in to_render {
            let frame_target = self
                .space
                .outputs()
                .find(|o| {
                    o.user_data().get::<UdevOutputId>()
                        == Some(&UdevOutputId {
                            device_id: node,
                            crtc,
                        })
                })
                .and_then(|o| o.current_mode())
                .map(|mode| self.next_target(node, crtc, now, Duration::from_secs_f64(1_000f64 / mode.refresh as f64)))
                .unwrap_or(now);
            self.render_surface(node, crtc, frame_target);
        }
    }

    fn frame_finish(&mut self, dev_id: DrmNode, crtc: crtc::Handle, metadata: &mut Option<DrmEventMetadata>) {
        profiling::scope!("frame_finish", &format!("{crtc:?}"));

        let Some(device_backend) = self.backend_data.backends.get_mut(&dev_id) else {
            error!("Trying to finish frame on non-existent backend {}", dev_id);
            return;
        };

        let Some(surface) = device_backend.surfaces.get_mut(&crtc) else {
            error!("Trying to finish frame on non-existent crtc {:?}", crtc);
            return;
        };

        if let Some(timer_token) = surface.vblank_throttle_timer.take() {
            self.handle.remove(timer_token);
        }

        let Some(output) = self
            .space
            .outputs()
            .find(|o| {
                o.user_data().get::<UdevOutputId>()
                    == Some(&UdevOutputId {
                        device_id: surface.device_id,
                        crtc,
                    })
            })
            .cloned()
        else {
            surface.render_state = RenderState::Idle;
            return;
        };

        self.builtin_shell.finger_light_shown(&output);

        let Some(frame_duration) = output
            .current_mode()
            .map(|mode| Duration::from_secs_f64(1_000f64 / mode.refresh as f64))
        else {
            surface.render_state = RenderState::Idle;
            return;
        };

        let tp = metadata.as_ref().and_then(|metadata| match metadata.time {
            DrmEventTime::Monotonic(tp) => tp.is_zero().not().then_some(tp),
            DrmEventTime::Realtime(_) => None,
        });
        let seq = metadata.as_ref().map(|metadata| metadata.sequence).unwrap_or(0);

        let (clock, flags) = if let Some(tp) = tp {
            (
                tp.into(),
                wp_presentation_feedback::Kind::Vsync
                    | wp_presentation_feedback::Kind::HwClock
                    | wp_presentation_feedback::Kind::HwCompletion,
            )
        } else {
            (self.clock.now(), wp_presentation_feedback::Kind::Vsync)
        };

        let now = self.clock.now();
        let last = surface.last_presentation_time.zip(surface.last_presentation_seen).map(|(at, seen)| (at.into(), seen.into()));
        let (clock, too_early) = match refresh_time(last, clock.into(), now.into(), frame_duration) {
            Ok(clock) => (clock.into(), None),
            Err(wait) => (clock, Some(wait)),
        };

        if let Some(vblank_remaining_time) = too_early {
            static WARN_ONCE: Once = Once::new();
            WARN_ONCE.call_once(|| {
                warn!("Display running faster than expected, throttling vblanks and disabling HwClock");
            });
            let throttled_time = tp
                .map(|tp| tp.saturating_add(vblank_remaining_time))
                .unwrap_or(Duration::ZERO);
            let throttled_metadata = DrmEventMetadata {
                sequence: seq,
                time: DrmEventTime::Monotonic(throttled_time),
            };
            match self
                .handle
                .insert_source(Timer::from_duration(vblank_remaining_time), move |_, _, data| {
                    data.frame_finish(dev_id, crtc, &mut Some(throttled_metadata));
                    TimeoutAction::Drop
                }) {
                Ok(timer_token) => {
                    surface.vblank_throttle_timer = Some(timer_token);
                    return;
                }
                Err(err) => {
                    warn!("Failed to register vblank throttle timer: {err}");
                }
            }
        }
        surface.last_presentation_time = Some(clock);
        surface.last_presentation_seen = Some(now);
        // A frame that waited for its time belongs to the refresh before this one.
        let waited = surface.repaint_timer.take().map(|token| self.handle.remove(token)).is_some();
        if let Some(shown) = surface.ahead.shown(clock.into(), frame_duration) {
            let late = Duration::from(clock) > shown.target + frame_duration / 2;
            if late {
                self.frame_stats.missed_refresh();
            }
            self.background.frame_shown(late);
            surface.gpu_margin = next_gpu_margin(surface.gpu_margin, clock.into(), shown.target, frame_duration);
            if shown.changed {
                info!(output = %output.name(), on = surface.ahead.is_on(), "Two frames on the way while something moves");
            }
        }

        let submit_result = surface.drm_output.frame_submitted();
        let was_dirty = matches!(surface.render_state, RenderState::WaitingForVBlank { dirty: true })
            || (waited && surface.render_state == RenderState::Scheduled);
        let render_estimate = surface.render_estimate;
        let gpu_margin = surface.gpu_margin;
        let next_target = surface.ahead.next_target(clock.into(), frame_duration);
        let head_start = surface.ahead.head_start(frame_duration);
        let wait_ahead = surface.ahead.wait(frame_duration, gpu_margin);
        let is_multigpu_copy = match &self.backend_data.render_backend {
            RenderBackend::Gles { primary_gpu, .. } => surface
                .render_node
                .map(|rn| rn != *primary_gpu)
                .unwrap_or(true),
            RenderBackend::Pixman { .. } => false,
        };

        let can_schedule = match submit_result {
            Ok(user_data) => {
                if let Some(mut feedback) = user_data.flatten() {
                    feedback.presented(clock, Refresh::fixed(frame_duration), seq as u64, flags);
                }
                true
            }
            Err(err) => {
                warn!("Error finishing submitted frame: {:?}", err);
                match err {
                    SwapBuffersError::AlreadySwapped => true,
                    SwapBuffersError::TemporaryFailure(err)
                        if matches!(err.downcast_ref::<DrmError>(), Some(&DrmError::DeviceInactive)) =>
                    {
                        false
                    }
                    SwapBuffersError::TemporaryFailure(err) => matches!(
                        err.downcast_ref::<DrmError>(),
                        Some(DrmError::Access(DrmAccessError { source, .. }))
                            if source.kind() == io::ErrorKind::PermissionDenied
                    ),
                    SwapBuffersError::ContextLost(err) => {
                        error!("Critical rendering error during frame_finish: {err}");
                        self.running.store(false, Ordering::SeqCst);
                        false
                    }
                }
            }
        };

        let needs_high_rate = (was_dirty && !self.backend_data.dpms_off) || self.wants_next_frame();
        let needs_wallpaper = !self.backend_data.dpms_off
            && self.needs_wallpaper_animation_for_output(&output);

        if can_schedule && needs_high_rate {
            let next_frame_target: Time<Monotonic> = next_target.into();
            // Start early enough to make the next vblank: twice the measured CPU time (the
            // GPU finishes the frame after we submit it) plus a commit margin. A fixed 60 %
            // delay made a 4 ms frame miss every other vblank → 30 fps animations.
            let budget = match std::env::var("FAVOR_REPAINT_BUDGET_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
                Some(ms) => Duration::from_millis(ms), // tuning aid
                None => render_estimate.saturating_mul(2) + Duration::from_millis(3) + gpu_margin,
            };
            let repaint_delay = wait_ahead.unwrap_or_else(|| {
                frame_duration
                    .saturating_sub(budget)
                    .min(Duration::from_secs_f64(frame_duration.as_secs_f64() * 0.6f64))
            });
            // Counted from the refresh itself: its event may come much later.
            let repaint_delay = repaint_delay.saturating_sub(Duration::from(now).saturating_sub(clock.into()));

            let timer = if is_multigpu_copy {
                trace!("Scheduling immediate repaint timer on {:?}", crtc);
                Timer::immediate()
            } else {
                trace!("Scheduling repaint timer with delay {:?} on {:?}", repaint_delay, crtc);
                Timer::from_duration(repaint_delay)
            };

            match self.handle.insert_source(timer, move |_, _, data| {
                data.render_surface(dev_id, crtc, next_frame_target);
                TimeoutAction::Drop
            }) {
                Ok(token) => {
                    if let Some(surface) = self
                        .backend_data
                        .backends
                        .get_mut(&dev_id)
                        .and_then(|b| b.surfaces.get_mut(&crtc))
                    {
                        surface.repaint_timer = Some(token);
                        surface.render_state = RenderState::Scheduled;
                    }
                }
                Err(err) => {
                    warn!("Failed to schedule repaint timer: {err}");
                    if let Some(surface) = self
                        .backend_data
                        .backends
                        .get_mut(&dev_id)
                        .and_then(|b| b.surfaces.get_mut(&crtc))
                    {
                        surface.render_state = RenderState::Idle;
                    }
                }
            }
        } else if can_schedule && needs_wallpaper {
            let refresh_mhz = output
                .current_mode()
                .map(|m| m.refresh.max(0) as u32)
                .unwrap_or(60_000);
            let vblanks = self.background.vblanks_per_frame(refresh_mhz);
            let interval = frame_duration.saturating_mul(vblanks);
            let next_frame_target = clock + interval;
            let now: Duration = self.clock.now().into();
            let repaint_delay =
                compute_wallpaper_repaint_delay(clock.into(), now, frame_duration, vblanks, head_start);
            let timer = if vblanks <= 1 || repaint_delay.is_zero() {
                Timer::immediate()
            } else {
                Timer::from_duration(repaint_delay)
            };

            match self
                .handle
                .insert_source(timer, move |_, _, data| {
                    data.render_surface(dev_id, crtc, next_frame_target);
                    TimeoutAction::Drop
                }) {
                Ok(token) => {
                    if let Some(surface) = self
                        .backend_data
                        .backends
                        .get_mut(&dev_id)
                        .and_then(|b| b.surfaces.get_mut(&crtc))
                    {
                        surface.repaint_timer = Some(token);
                        surface.render_state = RenderState::WallpaperScheduled;
                    }
                }
                Err(err) => {
                    warn!("Failed to schedule wallpaper repaint timer: {err}");
                    if let Some(surface) = self
                        .backend_data
                        .backends
                        .get_mut(&dev_id)
                        .and_then(|b| b.surfaces.get_mut(&crtc))
                    {
                        surface.render_state = RenderState::Idle;
                    }
                }
            }
        } else {
            // Stay completely idle with zero active timers until the next event.
            if let Some(surface) = self
                .backend_data
                .backends
                .get_mut(&dev_id)
                .and_then(|b| b.surfaces.get_mut(&crtc))
            {
                surface.render_state = RenderState::Idle;
            }
        }
    }

    fn prepare_ahead(&mut self, node: DrmNode, crtc: crtc::Handle, output: &Output) {
        let Some(frame) = output.current_mode().map(|m| Duration::from_secs_f64(1_000f64 / m.refresh as f64)) else { return };
        let Some(surface) = self.backend_data.backends.get_mut(&node).and_then(|b| b.surfaces.get_mut(&crtc)) else { return };
        if !surface.ahead.has_room() {
            return;
        }
        let target = surface.ahead.next_target(self.clock.now().into(), frame);
        let timer = self.handle.insert_source(Timer::immediate(), move |_, _, data| {
            data.render_surface(node, crtc, target.into());
            TimeoutAction::Drop
        });
        match timer {
            Ok(token) => {
                surface.repaint_timer = Some(token);
                surface.render_state = RenderState::Scheduled;
            }
            Err(err) => warn!("Failed to schedule the frame ahead: {err}"),
        }
    }

    /// When a frame begun at `now` is shown: after those that are on the way.
    fn next_target(&self, node: DrmNode, crtc: crtc::Handle, now: Time<Monotonic>, frame: Duration) -> Time<Monotonic> {
        self.backend_data
            .backends
            .get(&node)
            .and_then(|b| b.surfaces.get(&crtc))
            .map_or(now + frame, |s| s.ahead.next_target(now.into(), frame).into())
    }

    fn render_surface(&mut self, node: DrmNode, crtc: crtc::Handle, frame_target: Time<Monotonic>) {
        // Screens off: a frame queued now (a vblank or timer of a frame from before) would
        // turn its monitor on again, and nothing would turn it off. Captures (screenshots, remote
        // help) are still drawn, but their frame does not go to the monitor.
        let dark = self.backend_data.dpms_off && !self.resting_crtcs().is_some_and(|r| r.contains(&(node, crtc)));
        if dark
            && !self.screenshots.has_any_pending()
            && !self.screencopy.has_immediate_pending()
            && !self.remote.needs_immediate_capture()
            && !self.recording.needs_immediate_capture()
        {
            return;
        }
        // Read before backend data is borrowed: the lock screen hides the theme reveal.
        let locked_now = self.is_session_locked();
        profiling::scope!("render_surface", &format!("{crtc:?}"));

        if let Some(surface) = self
            .backend_data
            .backends
            .get_mut(&node)
            .and_then(|b| b.surfaces.get_mut(&crtc))
        {
            surface.repaint_timer = None;
        }

        let Some(output) = self
            .space
            .outputs()
            .find(|o| {
                o.user_data().get::<UdevOutputId>()
                    == Some(&UdevOutputId {
                        device_id: node,
                        crtc,
                    })
            })
            .cloned()
        else {
            return;
        };

        let began: Duration = self.clock.now().into();
        self.advance_animations_for_output(frame_target.into(), &output);
        let moves = self.wants_next_frame() || self.finger.is_down();
        self.pre_repaint(&output, frame_target);

        let render_start = Instant::now();

        if matches!(&self.cursor_status, CursorImageStatus::Surface(surface) if !surface.alive()) {
            self.cursor_status = CursorImageStatus::default_named();
        }
        let mut effective_cursor = self.effective_cursor_status();
        let cursor_buf_scale: i32;
        let frame = if self.should_draw_stylus_cursor() {
            let is_eraser = self.tablet_rt.live.tool_type == "eraser";
            let tip_down = self.tablet_rt.live.tip_down;
            let c = self.wm.settings.appearance.accent.rgb();
            let rgb = [((c >> 16) & 0xff) as u8, ((c >> 8) & 0xff) as u8, (c & 0xff) as u8];
            let sc = output.current_scale().integer_scale().clamp(1, 3) as u32;
            cursor_buf_scale = sc as i32;
            self.backend_data
                .pointer_image
                .get_stylus_image(is_eraser, tip_down, rgb, sc)
        } else {
            cursor_buf_scale = 1;
            let named_icon = match effective_cursor {
                CursorImageStatus::Named(icon) => icon,
                _ => CursorIcon::Default,
            };
            self.backend_data
                .pointer_image
                .get_image(named_icon, 1, self.clock.now().into())
        };
        // During remote help there are two arrows, the administrator's has a colour.
        let hands = self.remote.hands.as_ref().map(|h| (h.remote, h.other));
        let frame = if matches!(hands, Some((true, _))) { crate::hands::tinted(frame) } else { frame };
        let other_arrow = hands.and_then(|(remote, at)| Some((remote, at?))).map(|(remote, at)| {
            let arrow = self.backend_data.pointer_image.get_image(CursorIcon::Default, 1, self.clock.now().into());
            (if remote { arrow } else { crate::hands::tinted(arrow) }, at)
        });
        let default_cursor_hotspot = Point::from((
            frame.xhot as i32 / cursor_buf_scale,
            frame.yhot as i32 / cursor_buf_scale,
        ));

        let pointer_images = &mut self.backend_data.pointer_images;
        let mut buffer_of = |frame: xcursor::parser::Image, scale: i32| {
            if let Some((_, buffer)) = pointer_images.iter().find(|(image, _)| *image == frame) {
                return buffer.clone();
            }
            let buffer = MemoryRenderBuffer::from_slice(
                &frame.pixels_rgba,
                Fourcc::Abgr8888,
                (frame.width as i32, frame.height as i32),
                scale,
                Transform::Normal,
                None,
            );
            if pointer_images.len() >= 64 {
                pointer_images.remove(0);
            }
            pointer_images.push((frame, buffer.clone()));
            buffer
        };
        let pointer_image = buffer_of(frame, cursor_buf_scale);
        let other_arrow = other_arrow.map(|(arrow, at)| {
            let tip = Point::from((arrow.xhot as i32, arrow.yhot as i32));
            (buffer_of(arrow, 1), tip, at)
        });
        self.backend_data.pointer_element.other = other_arrow;

        self.sync_x11_windows();
        let pointer_location = self.drawn_pointer_location();
        self.wm.magnifier.center = pointer_location;
        let output_name = output.name();
        let capture_targets = self.screenshots.targets_for_output(&output_name);
        let pres_time: Duration = frame_target.into();
        let primary_output_name = self.shell_primary_output_name();
        let is_primary_output = self
            .primary_output()
            .is_none_or(|primary| primary.name() == output_name);
        let active_ws = self.wm.workspaces.active();
        let ws_count = self.wm.workspaces.count();
        let active_app = self.shell_active_app_label();
        let (_, layout_short) = self.current_layout_info();
        let mut output_geo_for_shell = self.space.output_geometry(&output);
        let covered = self.is_output_background_occluded(&output);
        self.background.set_covered(&output_name, covered);
        let mut output_phys_size = output
            .current_mode()
            .map(|mode| output.current_transform().transform_size(mode.size))
            .unwrap_or_default();
        let output_scale = Scale::from(output.current_scale().fractional_scale());
        let mut shell_just_created = false;
        let shell_windows = self.shell_window_summaries();
        let shell_root = self.wm.config_root().to_path_buf();
        let mut shell_now: Duration = self.clock.now().into();

        // Capture old-theme offscreen GPU snapshot BEFORE committing the new theme so the
        // circular reveal always wipes away the previous theme cleanly (cursor excluded).
        if self.theme_transition.is_capture_requested() {
            let mapped_outputs: Vec<String> = self.space.outputs().map(Output::name).collect();
            self.theme_transition.prune_pending_outputs(&mapped_outputs);
            if self.theme_transition.needs_capture_for(&output_name) {
                let captured = {
                    let UdevData {
                        render_backend,
                        backends,
                        ..
                    } = &mut self.backend_data;

                    match (
                        backends
                            .get_mut(&node)
                            .and_then(|d| d.surfaces.get_mut(&crtc)),
                        render_backend,
                    ) {
                        (
                            Some(surface),
                            RenderBackend::Gles {
                                primary_gpu, gpus, ..
                            },
                        ) => {
                            let drm_format = match &surface.drm_output {
                                SurfaceOutput::Gbm(drm_output) => Some(drm_output.format()),
                                SurfaceOutput::Dumb(_) => None,
                            };
                            let render_node = surface.render_node.unwrap_or(*primary_gpu);
                            // Hybrid graphics (output on another GPU than the one rendering):
                            // no offscreen snapshot through the cross-GPU path, which can stall
                            // the whole session; the theme is then applied without the reveal.
                            let drm_format = drm_format.filter(|_| *primary_gpu == render_node);
                            if let Some(format) = drm_format {
                                let renderer_res = if *primary_gpu == render_node {
                                    gpus.single_renderer(&render_node)
                                } else {
                                    gpus.renderer(primary_gpu, &render_node, format)
                                };
                                match renderer_res {
                                    Ok(mut renderer) => {
                                        crate::render::prepare_window_snapshots(
                                            &mut renderer,
                                            &mut self.wm,
                                            &mut self.shader_cache,
                                            output_scale,
                                        );
                                        self.background.prepare_render(
                                            &mut renderer,
                                            &mut self.shader_cache,
                                            &output_name,
                                            output_phys_size,
                                        );
                                        if let Some(geo) = output_geo_for_shell {
                                            let params = crate::builtin_shell::ShellRenderParams {
                                                output: &output,
                                                output_geo: geo,
                                                primary_name: primary_output_name.as_deref(),
                                                favor_root: &shell_root,
                                                settings: &self.wm.settings,
                                                active_ws,
                                                ws_count,
                                                ws_slide_dx: self
                                                    .wm
                                                    .workspaces
                                                    .active_slide_dx(geo.size.w as f64),
                                                active_app: &active_app,
                                                layout_short: &layout_short,
                                                windows: &shell_windows,
                                                now: shell_now,
                                            };
                                            shell_just_created |= self
                                                .builtin_shell
                                                .prepare_render(&params, &mut renderer);
                                        }
                                        let (old_elements, old_clear) = output_elements(
                                            &output,
                                            &self.space,
                                            &self.wm,
                                            &self.session_lock,
                                            &self.builtin_shell,
                                            primary_output_name.as_deref(),
                                            std::iter::empty(),
                                            &mut self.background,
                                            &mut self.shader_cache,
                                            &mut renderer,
                                            self.show_window_preview,
                                        );
                                        renderer.render_offscreen_gles_texture(
                                            output_phys_size,
                                            output_scale,
                                            &old_elements,
                                            old_clear,
                                        )
                                    }
                                    Err(err) => {
                                        warn!(
                                            output = %output_name,
                                            %err,
                                            "Failed to acquire GLES renderer for theme reveal snapshot"
                                        );
                                        None
                                    }
                                }
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                };

                match captured {
                    Some((context_id, texture)) => {
                        self.theme_transition.record_capture(
                            &output_name,
                            context_id,
                            texture,
                            output_phys_size,
                        );
                        if let Some((dark, save_settings)) =
                            self.theme_transition.try_begin_running(pres_time)
                        {
                            self.apply_theme_dark_now(dark, save_settings, true);
                            shell_now = self.clock.now().into();
                            if self.space.outputs().count() > 1 {
                                self.mark_dirty();
                            }
                        } else {
                            self.mark_dirty();
                        }
                    }
                    None => {
                        warn!(
                            output = %output_name,
                            "Offscreen snapshot for theme reveal failed; applying theme immediately"
                        );
                        if let Some((dark, save_settings)) = self.theme_transition.abort_capture() {
                            self.apply_theme_dark_now(dark, save_settings, false);
                            shell_now = self.clock.now().into();
                        }
                    }
                }
            } else if let Some((dark, save_settings)) =
                self.theme_transition.try_begin_running(pres_time)
            {
                self.apply_theme_dark_now(dark, save_settings, true);
                shell_now = self.clock.now().into();
                if self.space.outputs().count() > 1 {
                    self.mark_dirty();
                }
            }
        }

        // Capture old-orientation offscreen GPU snapshot BEFORE committing a screen rotation so
        // the 120 FPS rotation stage smoothly turns from the exact previous physical pixels.
        if self.rotation_transition.needs_capture_for(&output_name) {
            let captured = {
                let UdevData {
                    render_backend,
                    backends,
                    ..
                } = &mut self.backend_data;

                match (
                    backends
                        .get_mut(&node)
                        .and_then(|d| d.surfaces.get_mut(&crtc)),
                    render_backend,
                ) {
                    (
                        Some(surface),
                        RenderBackend::Gles {
                            primary_gpu, gpus, ..
                        },
                    ) => {
                        let render_node = surface.render_node.unwrap_or(*primary_gpu);
                        let drm_format = match &surface.drm_output {
                            SurfaceOutput::Gbm(drm_output) => Some(drm_output.format()),
                            _ => None,
                        };
                        let drm_format = drm_format.filter(|_| *primary_gpu == render_node);
                        if let Some(format) = drm_format {
                            let renderer_res = if *primary_gpu == render_node {
                                gpus.single_renderer(&render_node)
                            } else {
                                gpus.renderer(primary_gpu, &render_node, format)
                            };
                            match renderer_res {
                                Ok(mut renderer) => {
                                    crate::render::prepare_window_snapshots(
                                        &mut renderer,
                                        &mut self.wm,
                                        &mut self.shader_cache,
                                        output_scale,
                                    );
                                    self.background.prepare_render(
                                        &mut renderer,
                                        &mut self.shader_cache,
                                        &output_name,
                                        output_phys_size,
                                    );
                                    if let Some(geo) = output_geo_for_shell {
                                        let params = crate::builtin_shell::ShellRenderParams {
                                            output: &output,
                                            output_geo: geo,
                                            primary_name: primary_output_name.as_deref(),
                                            favor_root: &shell_root,
                                            settings: &self.wm.settings,
                                            active_ws,
                                            ws_count,
                                            ws_slide_dx: self
                                                .wm
                                                .workspaces
                                                .active_slide_dx(geo.size.w as f64),
                                            active_app: &active_app,
                                            layout_short: &layout_short,
                                            windows: &shell_windows,
                                            now: shell_now,
                                        };
                                        shell_just_created |= self
                                            .builtin_shell
                                            .prepare_render(&params, &mut renderer);
                                    }
                                    let (old_elements, old_clear) = output_elements(
                                        &output,
                                        &self.space,
                                        &self.wm,
                                        &self.session_lock,
                                        &self.builtin_shell,
                                        primary_output_name.as_deref(),
                                        std::iter::empty(),
                                        &mut self.background,
                                        &mut self.shader_cache,
                                        &mut renderer,
                                        self.show_window_preview,
                                    );
                                    renderer.render_offscreen_gles_texture(
                                        output_phys_size,
                                        output_scale,
                                        &old_elements,
                                        old_clear,
                                    )
                                }
                                Err(_) => None,
                            }
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            };

            let to_apply = match captured {
                Some((context_id, texture)) => {
                    self.rotation_transition
                        .begin_running(context_id, texture, output_phys_size, pres_time)
                }
                None => self.rotation_transition.abort_capture(),
            };
            if let Some((rot_out, to_tr)) = to_apply {
                if self
                    .apply_output_action(&rot_out, &crate::display::OutputAction::Transform(to_tr))
                    .is_ok()
                {
                    self.relayout_outputs();
                    output_geo_for_shell = self.space.output_geometry(&output);
                    output_phys_size = output
                        .current_mode()
                        .map(|mode| output.current_transform().transform_size(mode.size))
                        .unwrap_or_default();
                    shell_now = self.clock.now().into();
                    self.mark_dirty();
                }
            }
        }

        type SurfaceRenderOutput = (
            bool,
            RenderElementStates,
            Option<SurfaceDmabufFeedback>,
            Vec<CaptureResult>,
            Option<Duration>,
            Option<Duration>,
        );

        let result: Result<SurfaceRenderOutput, SwapBuffersError> = {
            let UdevData {
                render_backend,
                backends,
                pointer_element,
                ..
            } = &mut self.backend_data;

            let Some(device) = backends.get_mut(&node) else {
                return;
            };
            let Some(surface) = device.surfaces.get_mut(&crtc) else {
                return;
            };

            let dmabuf_feedback = surface.dmabuf_feedback.clone();
            let disable_direct_scanout = surface.disable_direct_scanout;
            let still_ground = &mut surface.still_ground;
            let ahead = &mut surface.ahead;

            let render_res = match (&mut surface.drm_output, render_backend) {
                (
                    SurfaceOutput::Gbm(drm_output),
                    RenderBackend::Gles {
                        primary_gpu, gpus, ..
                    },
                ) => {
                    let render_node = surface.render_node.unwrap_or(*primary_gpu);
                    let renderer_res = if *primary_gpu == render_node {
                        gpus.single_renderer(&render_node)
                    } else {
                        let format = drm_output.format();
                        gpus.renderer(primary_gpu, &render_node, format)
                    };
                    match renderer_res {
                        Ok(mut renderer) => {
                            crate::render::prepare_window_snapshots(
                                &mut renderer,
                                &mut self.wm,
                                &mut self.shader_cache,
                                output_scale,
                            );
                            self.background.prepare_render(
                                &mut renderer,
                                &mut self.shader_cache,
                                &output_name,
                                output_phys_size,
                            );
                            if let Some(geo) = output_geo_for_shell {
                                self.builtin_shell.capture_pending_thumbnails(
                                    &output,
                                    geo,
                                    primary_output_name.as_deref(),
                                    &self.space,
                                    &self.wm,
                                    &mut self.background,
                                    &mut self.shader_cache,
                                    &mut renderer,
                                );
                                let params = crate::builtin_shell::ShellRenderParams {
                                    output: &output,
                                    output_geo: geo,
                                    primary_name: primary_output_name.as_deref(),
                                    favor_root: &shell_root,
                                    settings: &self.wm.settings,
                                    active_ws,
                                    ws_count,
                                    ws_slide_dx: self.wm.workspaces.active_slide_dx(geo.size.w as f64),
                                    active_app: &active_app,
                                    layout_short: &layout_short,
                                    windows: &shell_windows,
                                    now: shell_now,
                                };
                                shell_just_created |= self
                                    .builtin_shell
                                    .prepare_render(&params, &mut renderer);
                            }
                            // The reveal shows a snapshot of the previous frame (maybe the
                            // desktop with windows): never draw it over the lock screen.
                            let theme_reveal = if locked_now {
                                None
                            } else {
                                build_theme_reveal_element(
                                &self.theme_transition,
                                &output_name,
                                output_phys_size,
                                output_scale,
                                pres_time,
                                self.wm.settings.appearance.accent,
                                &mut renderer,
                                &mut self.shader_cache,
                            )
                            };
                            render_drm_surface(
                                drm_output,
                                (ahead, began, moves, dark),
                                still_ground,
                                disable_direct_scanout,
                                &mut renderer,
                                &self.space,
                                &self.wm,
                                &self.session_lock,
                                &self.builtin_shell,
                                primary_output_name.as_deref(),
                                &mut self.screencopy,
                                &mut self.remote,
                                &mut self.recording,
                                is_primary_output,
                                &output,
                                &mut self.background,
                                &mut self.shader_cache,
                                pointer_location,
                                default_cursor_hotspot,
                                &pointer_image,
                                pointer_element,
                                &self.dnd_icon,
                                &mut effective_cursor,
                                self.show_window_preview,
                                &capture_targets,
                                pres_time,
                                theme_reveal,
                                Some(&self.rotation_transition),
                            )
                        }
                        Err(err) => Err(SwapBuffersError::ContextLost(Box::new(err))),
                    }
                }
                (SurfaceOutput::Dumb(drm_output), RenderBackend::Pixman { renderer }) => {
                    crate::render::prepare_window_snapshots(
                        renderer,
                        &mut self.wm,
                        &mut self.shader_cache,
                        output_scale,
                    );
                    self.background.prepare_render(
                        renderer,
                        &mut self.shader_cache,
                        &output_name,
                        output_phys_size,
                    );
                    if let Some(geo) = output_geo_for_shell {
                        self.builtin_shell.capture_pending_thumbnails(
                            &output,
                            geo,
                            primary_output_name.as_deref(),
                            &self.space,
                            &self.wm,
                            &mut self.background,
                            &mut self.shader_cache,
                            renderer,
                        );
                        let params = crate::builtin_shell::ShellRenderParams {
                            output: &output,
                            output_geo: geo,
                            primary_name: primary_output_name.as_deref(),
                            favor_root: &shell_root,
                            settings: &self.wm.settings,
                            active_ws,
                            ws_count,
                            ws_slide_dx: self.wm.workspaces.active_slide_dx(geo.size.w as f64),
                            active_app: &active_app,
                            layout_short: &layout_short,
                            windows: &shell_windows,
                            now: shell_now,
                        };
                        shell_just_created |= self.builtin_shell.prepare_render(&params, renderer);
                    }
                    render_drm_surface(
                        drm_output,
                        (ahead, began, moves, dark),
                        still_ground,
                        true,
                        renderer,
                        &self.space,
                        &self.wm,
                        &self.session_lock,
                        &self.builtin_shell,
                        primary_output_name.as_deref(),
                        &mut self.screencopy,
                        &mut self.remote,
                        &mut self.recording,
                        is_primary_output,
                        &output,
                        &mut self.background,
                        &mut self.shader_cache,
                        pointer_location,
                        default_cursor_hotspot,
                        &pointer_image,
                        pointer_element,
                        &self.dnd_icon,
                        &mut effective_cursor,
                        self.show_window_preview,
                        &capture_targets,
                        pres_time,
                        None,
                        None,
                    )
                }
                _ => return,
            };

            render_res.map(
                |(has_rendered, states, shot_results, remote_defer, record_defer)| {
                    (
                        has_rendered,
                        states,
                        dmabuf_feedback,
                        shot_results,
                        remote_defer,
                        record_defer,
                    )
                },
            )
        };

        if shell_just_created {
            self.schedule_shell_clock_timer();
            self.ensure_desktop_inotify_watcher();
            self.sync_dock_visibility();
        }
        self.sync_shell_slint_timer();

        match result {
            Ok((has_rendered, states, dmabuf_feedback, shot_results, remote_defer, record_defer)) => {
                if let Some(delay) = remote_defer {
                    self.schedule_remote_throttle_timer(delay);
                }
                if let Some(delay) = record_defer {
                    self.schedule_recording_frame_timer(delay);
                }
                if self.session_lock.is_locked() {
                    self.session_lock.confirm_lock();
                }
                if !shot_results.is_empty() {
                    self.complete_screenshot_output(&output_name, &shot_results);
                }
                let still_animating = self.wants_next_frame();
                let needs_wallpaper = !self.backend_data.dpms_off
                    && self.needs_wallpaper_animation_for_output(&output);
                if has_rendered {
                    let elapsed = render_start.elapsed();
                    trace!(?elapsed, "Rendered surface");
                    self.record_frame(elapsed);
                    if let Some(surface) = self
                        .backend_data
                        .backends
                        .get_mut(&node)
                        .and_then(|b| b.surfaces.get_mut(&crtc))
                    {
                        // Rise at once on a slow frame, fall slowly (1/8 per frame).
                        surface.render_estimate = elapsed.max(surface.render_estimate * 7 / 8 + elapsed / 8);
                        surface.render_state = RenderState::WaitingForVBlank {
                            dirty: still_animating,
                        };
                    }
                    // The frame after it, while the graphics chip draws this one.
                    if still_animating {
                        self.prepare_ahead(node, crtc, &output);
                    }
                } else if still_animating {
                    let frame_duration = output
                        .current_mode()
                        .map(|mode| Duration::from_secs_f64(1_000f64 / mode.refresh as f64))
                        .unwrap_or_else(|| Duration::from_millis(16));
                    let next_target = self.clock.now() + frame_duration;
                    let timer = Timer::from_duration(frame_duration);
                    match self.handle.insert_source(timer, move |_, _, data| {
                        data.render_surface(node, crtc, next_target);
                        TimeoutAction::Drop
                    }) {
                        Ok(token) => {
                            if let Some(surface) = self
                                .backend_data
                                .backends
                                .get_mut(&node)
                                .and_then(|b| b.surfaces.get_mut(&crtc))
                            {
                                surface.repaint_timer = Some(token);
                                surface.render_state = RenderState::Scheduled;
                            }
                        }
                        Err(err) => {
                            warn!("Failed to schedule animation continuation timer: {err}");
                            if let Some(surface) = self
                                .backend_data
                                .backends
                                .get_mut(&node)
                                .and_then(|b| b.surfaces.get_mut(&crtc))
                            {
                                surface.render_state = RenderState::Idle;
                            }
                        }
                    }
                } else if needs_wallpaper {
                    let refresh_mhz = output
                        .current_mode()
                        .map(|m| m.refresh.max(0) as u32)
                        .unwrap_or(60_000);
                    let frame_duration = output
                        .current_mode()
                        .map(|mode| Duration::from_secs_f64(1_000f64 / mode.refresh as f64))
                        .unwrap_or_else(|| Duration::from_millis(16));
                    let now_time = self.clock.now();
                    let due_delay = self
                        .background
                        .delay_until_next_live_frame(now_time.into(), refresh_mhz);
                    let next_target = now_time + due_delay;
                    // Wake one refresh period before `next_target` (plus a small safety margin)
                    // so CPU+GPU finish well before the target vblank instead of sleeping until
                    // `next_target` and missing it by one vblank.
                    let head_start = self
                        .backend_data
                        .backends
                        .get(&node)
                        .and_then(|b| b.surfaces.get(&crtc))
                        .map_or(frame_duration, |s| s.ahead.head_start(frame_duration));
                    let sleep_delay = due_delay.saturating_sub(head_start).max(Duration::from_millis(1));
                    match self
                        .handle
                        .insert_source(Timer::from_duration(sleep_delay), move |_, _, data| {
                            data.render_surface(node, crtc, next_target);
                            TimeoutAction::Drop
                        }) {
                        Ok(token) => {
                            if let Some(surface) = self
                                .backend_data
                                .backends
                                .get_mut(&node)
                                .and_then(|b| b.surfaces.get_mut(&crtc))
                            {
                                surface.repaint_timer = Some(token);
                                surface.render_state = RenderState::WallpaperScheduled;
                            }
                        }
                        Err(err) => {
                            warn!("Failed to schedule wallpaper continuation timer: {err}");
                            if let Some(surface) = self
                                .backend_data
                                .backends
                                .get_mut(&node)
                                .and_then(|b| b.surfaces.get_mut(&crtc))
                            {
                                surface.render_state = RenderState::Idle;
                            }
                        }
                    }
                } else if let Some(surface) = self
                    .backend_data
                    .backends
                    .get_mut(&node)
                    .and_then(|b| b.surfaces.get_mut(&crtc))
                {
                    surface.render_state = RenderState::Idle;
                }

                self.post_repaint(&output, frame_target, dmabuf_feedback, &states);
            }
            Err(err) => {
                warn!("Error during DRM rendering: {:#?}", err);
                match err {
                    SwapBuffersError::AlreadySwapped => {
                        if let Some(surface) = self
                            .backend_data
                            .backends
                            .get_mut(&node)
                            .and_then(|b| b.surfaces.get_mut(&crtc))
                        {
                            surface.render_state = RenderState::WaitingForVBlank { dirty: true };
                        }
                    }
                    SwapBuffersError::TemporaryFailure(err) => {
                        if let Some(surface) = self
                            .backend_data
                            .backends
                            .get_mut(&node)
                            .and_then(|b| b.surfaces.get_mut(&crtc))
                        {
                            surface.render_state = RenderState::Idle;
                        }
                        if matches!(
                            err.downcast_ref::<DrmError>(),
                            Some(DrmError::Access(DrmAccessError { source, .. }))
                                if source.kind() == io::ErrorKind::PermissionDenied
                        ) {
                            let timer = Timer::from_duration(Duration::from_secs(1));
                            let _ = self.handle.insert_source(timer, move |_, _, data| {
                                data.mark_dirty();
                                TimeoutAction::Drop
                            });
                        }
                    }
                    SwapBuffersError::ContextLost(err) => {
                        // A rejected commit (test failed, or EINVAL on the page flip — seen on
                        // amdgpu while a client resized its buffers) is recoverable: reset the
                        // DRM state and draw again instead of ending the whole session.
                        let recoverable = match err.downcast_ref::<DrmError>() {
                            Some(DrmError::TestFailed(_)) => true,
                            Some(DrmError::Access(DrmAccessError { source, .. })) => {
                                source.raw_os_error() == Some(22) // EINVAL
                            }
                            _ => false,
                        };
                        if recoverable {
                            warn!("Recoverable DRM commit failure, resetting state: {err}");
                            if let Some(device) = self.backend_data.backends.get_mut(&node) {
                                if let Err(reset_err) = device.output_manager.device_mut().reset_state() {
                                    error!("Failed to reset DRM device state: {reset_err}");
                                }
                                if let Some(surface) = device.surfaces.get_mut(&crtc) {
                                    surface.starts_anew();
                                }
                            }
                            let timer = Timer::from_duration(Duration::from_millis(100));
                            let _ = self.handle.insert_source(timer, move |_, _, data| {
                                data.mark_dirty();
                                TimeoutAction::Drop
                            });
                        } else {
                            error!("Critical DRM rendering error: {}", err);
                            self.running.store(false, Ordering::SeqCst);
                        }
                    }
                }
            }
        }

        profiling::finish_frame!();
    }
}

type DrmRenderOutput = (
    bool,
    RenderElementStates,
    Vec<CaptureResult>,
    Option<Duration>,
    Option<Duration>,
);

#[allow(clippy::too_many_arguments)]
#[profiling::function]
fn render_drm_surface<R, A, F>(
    drm_output: &mut DrmOutput<A, F, Option<OutputPresentationFeedback>, DrmDeviceFd>,
    (ahead, began, moves, dark): (&mut crate::frame_ahead::FrameAhead, Duration, bool, bool),
    still_ground: &mut crate::still_ground::StillGround,
    disable_direct_scanout: bool,
    renderer: &mut R,
    space: &Space<WindowElement>,
    wm: &WmState,
    session_lock: &SessionLock,
    builtin_shell: &BuiltinShell,
    primary_output_name: Option<&str>,
    screencopy: &mut ScreencopyState,
    remote: &mut RemoteState,
    recording: &mut RecordingState,
    is_primary_output: bool,
    output: &Output,
    background: &mut WallpaperManager,
    shader_cache: &mut ShaderCache,
    pointer_location: Point<f64, Logical>,
    default_cursor_hotspot: Point<i32, Logical>,
    pointer_image: &MemoryRenderBuffer,
    pointer_element: &mut PointerElement,
    dnd_icon: &Option<DndIcon>,
    cursor_status: &mut CursorImageStatus,
    show_window_preview: bool,
    capture_targets: &[CaptureTarget],
    presentation_time: Duration,
    theme_reveal: Option<OutputRenderElements<R, WindowRenderElement<R>>>,
    rotation_transition: Option<&crate::rotation_transition::RotationTransition>,
) -> Result<DrmRenderOutput, SwapBuffersError>
where
    R: FavorRenderer + Bind<Dmabuf> + ScreenshotRenderer + ScreencopyRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
    R::Error: Into<SwapBuffersError> + Send + Sync + 'static,
    A: Allocator + Clone + std::fmt::Debug,
    <A as Allocator>::Buffer: AsDmabuf,
    <A as Allocator>::Error: std::error::Error + Send + Sync + 'static,
    <<A as Allocator>::Buffer as AsDmabuf>::Error: std::error::Error + Send + Sync + 'static,
    F: ExportFramebuffer<<A as Allocator>::Buffer> + Clone,
    <F as ExportFramebuffer<<A as Allocator>::Buffer>>::Framebuffer: std::fmt::Debug + 'static,
    <F as ExportFramebuffer<<A as Allocator>::Buffer>>::Error: std::error::Error + Send + Sync + 'static,
{
    let Some(output_geometry) = space.output_geometry(output) else {
        return Ok((false, RenderElementStates::default(), Vec::new(), None, None));
    };
    let scale = Scale::from(output.current_scale().fractional_scale());

    let mut custom_elements: Vec<CustomRenderElements<R>> = Vec::new();

    if output_geometry.to_f64().contains(pointer_location) {
        if matches!(cursor_status, CursorImageStatus::Surface(surface) if !surface.alive()) {
            *cursor_status = CursorImageStatus::default_named();
        }

        let cursor_hotspot = match cursor_status {
            CursorImageStatus::Surface(ref surface) => compositor::with_states(surface, |states| {
                states
                    .data_map
                    .get::<Mutex<CursorImageAttributes>>()
                    .and_then(|attrs| attrs.lock().ok())
                    .map(|attrs| attrs.hotspot)
                    .unwrap_or_default()
            }),
            CursorImageStatus::Named(_) => default_cursor_hotspot,
            CursorImageStatus::Hidden => (0, 0).into(),
        };
        let cursor_pos = pointer_location - output_geometry.loc.to_f64();

        pointer_element.set_buffer(pointer_image.clone());
        pointer_element.set_status(cursor_status.clone());

        custom_elements.extend(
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
            cursor_status,
            session_lock.is_locked() || builtin_shell.is_locked(),
        ) {
            crate::render::push_launch_fx_element(
                &mut custom_elements,
                wm,
                cursor_pos,
                scale,
                renderer,
                shader_cache,
            );
        }

        if !session_lock.is_locked() && !builtin_shell.is_locked() {
            if let Some(icon) = dnd_icon.as_ref() {
                let dnd_icon_pos = (cursor_pos + icon.offset.to_f64())
                    .to_physical(scale)
                    .to_i32_round();
                if icon.surface.alive() {
                    custom_elements.extend(AsRenderElements::<R>::render_elements(
                        &SurfaceTree::from_surface(&icon.surface),
                        renderer,
                        dnd_icon_pos,
                        scale,
                        1.0,
                    ));
                }
            }
        }
    }

    custom_elements.extend(pointer_element.other_arrow(renderer, output_geometry, scale).map(CustomRenderElements::from));

    let custom_count = custom_elements.len();
    let (mut elements, clear_color) = output_elements(
        output,
        space,
        wm,
        session_lock,
        builtin_shell,
        primary_output_name,
        custom_elements,
        background,
        shader_cache,
        renderer,
        show_window_preview,
    );

    if let Some(reveal_elem) = theme_reveal {
        let idx = if wm.magnifier.factor() > 1.0005 {
            0
        } else {
            custom_count.min(elements.len())
        };
        elements.insert(idx, reveal_elem);
    }

    let mut force_composited = disable_direct_scanout;
    if let Some(rot) = rotation_transition {
        let out_name = output.name();
        if rot.is_running_for(&out_name) {
            let output_phys_size = output
                .current_mode()
                .map(|mode| output.current_transform().transform_size(mode.size))
                .unwrap_or_default();
            if let Some((new_ctx, new_tex)) = renderer.render_offscreen_gles_texture(
                output_phys_size,
                scale,
                &elements,
                clear_color,
            ) {
                if let Some(rot_elements) = crate::render::build_rotation_stage_elements(
                    rot,
                    &out_name,
                    new_tex,
                    new_ctx,
                    output_phys_size,
                    scale,
                    presentation_time,
                    wm.settings.appearance.accent,
                    renderer,
                    shader_cache,
                ) {
                    elements = rot_elements;
                    force_composited = true;
                }
            }
        }
    }

    if let Some(mode) = output.current_mode() {
        let size = output.current_transform().transform_size(mode.size);
        still_ground.apply(renderer, &mut elements, output_geometry.size, size, scale, clear_color);
    }

    let frame_mode = if force_composited {
        FrameFlags::empty()
    } else {
        FrameFlags::DEFAULT
    };

    // One-handed mode: what is above the lowered picture stays in place.
    let hint = builtin_shell.render_one_hand(output, primary_output_name, renderer);
    let (above, down) = (usize::from(hint.is_some()), builtin_shell.one_hand_px(output, primary_output_name));
    if let Some(e) = hint {
        elements.insert(0, e);
    }
    let frame = crate::one_hand::lowered(&elements, above, down);

    let mut drawn = None;
    let (rendered, states) = if dark {
        (false, RenderElementStates::default())
    } else {
        drm_output
            .render_frame(renderer, &frame, clear_color, frame_mode)
            .map(|result| {
                if let PrimaryPlaneElement::Swapchain(ref element) = result.primary_element {
                    drawn = element.sync.export();
                }
                // The driver cannot be told to wait for the drawing: it has to be over before the flip.
                if result.needs_sync() {
                    if let PrimaryPlaneElement::Swapchain(ref element) = result.primary_element {
                        if element.sync.wait().is_err() {
                            warn!("Waiting for the frame to be drawn was interrupted");
                        }
                    }
                }
                (!result.is_empty, result.states)
            })
            .map_err(|err| match err {
                RenderFrameError::PrepareFrame(err) => SwapBuffersError::from(err),
                RenderFrameError::RenderFrame(OutputDamageTrackerError::Rendering(err)) => err.into(),
                RenderFrameError::RenderFrame(OutputDamageTrackerError::OutputNoMode(err)) => {
                    SwapBuffersError::ContextLost(Box::new(err))
                }
            })?
    };

    drop(frame);
    elements.drain(..above);

    let lock_wl = session_lock.surface_for_output(output).map(|s| s.wl_surface());
    update_primary_scanout_output(
        space,
        output,
        dnd_icon,
        cursor_status,
        lock_wl,
        &wm.x11_overrides,
        &states,
    );

    if rendered {
        let output_presentation_feedback =
            take_presentation_feedback(output, space, lock_wl, &wm.x11_overrides, &states);
        drm_output
            .queue_frame(Some(output_presentation_feedback))
            .map_err(Into::<SwapBuffersError>::into)?;
        ahead.sent(presentation_time, began, moves, drawn);
    }

    let output_name = output.name();
    let recording_active_here = recording.is_active_for_output(&output_name);
    let need_clean_capture = (!capture_targets.is_empty() || recording_active_here)
        && (builtin_shell.is_screenshot_ui_visible() || builtin_shell.is_screenshot_flash_active());

    let clean_capture = need_clean_capture.then(|| {
        let mut cap_custom: Vec<CustomRenderElements<R>> = Vec::new();
        if output_geometry.to_f64().contains(pointer_location) {
            let cursor_hotspot = match cursor_status {
                CursorImageStatus::Surface(ref surface) => compositor::with_states(surface, |states| {
                    states
                        .data_map
                        .get::<Mutex<CursorImageAttributes>>()
                        .and_then(|attrs| attrs.lock().ok())
                        .map(|attrs| attrs.hotspot)
                        .unwrap_or_default()
                }),
                CursorImageStatus::Named(_) => default_cursor_hotspot,
                CursorImageStatus::Hidden => (0, 0).into(),
            };
            let cursor_pos = pointer_location - output_geometry.loc.to_f64();
            cap_custom.extend(pointer_element.render_elements(
                renderer,
                (cursor_pos - cursor_hotspot.to_f64())
                    .to_physical(scale)
                    .to_i32_round(),
                scale,
                1.0,
            ));
            if crate::drawing::launch_fx_allowed(
                cursor_status,
                session_lock.is_locked() || builtin_shell.is_locked(),
            ) {
                crate::render::push_launch_fx_element(
                    &mut cap_custom,
                    wm,
                    cursor_pos,
                    scale,
                    renderer,
                    shader_cache,
                );
            }
            if !session_lock.is_locked() && !builtin_shell.is_locked() {
                if let Some(icon) = dnd_icon.as_ref() {
                    let dnd_icon_pos = (cursor_pos + icon.offset.to_f64())
                        .to_physical(scale)
                        .to_i32_round();
                    if icon.surface.alive() {
                        cap_custom.extend(AsRenderElements::<R>::render_elements(
                            &SurfaceTree::from_surface(&icon.surface),
                            renderer,
                            dnd_icon_pos,
                            scale,
                            1.0,
                        ));
                    }
                }
            }
        }
        cap_custom.extend(pointer_element.other_arrow(renderer, output_geometry, scale).map(CustomRenderElements::from));
        output_elements_for_capture(
            output,
            space,
            wm,
            session_lock,
            builtin_shell,
            primary_output_name,
            cap_custom,
            background,
            shader_cache,
            renderer,
            show_window_preview,
        )
    });

    let (cap_elems, cap_clear) = match clean_capture.as_ref() {
        Some((elems, bg)) => (elems.as_slice(), *bg),
        None => (elements.as_slice(), clear_color),
    };

    let shot_results = if !capture_targets.is_empty() {
        capture_targets_for_output(
            renderer,
            output,
            space,
            wm,
            session_lock,
            builtin_shell,
            primary_output_name,
            background,
            shader_cache,
            show_window_preview,
            cap_elems,
            cap_clear,
            capture_targets,
        )
    } else {
        Vec::new()
    };

    let output_copies = screencopy.take_ready_for_output(&output_name, rendered);
    let toplevel_copies = screencopy.take_ready_toplevels(rendered);
    if !output_copies.is_empty() || !toplevel_copies.is_empty() {
        fulfill_screencopies(
            renderer,
            output,
            space,
            wm,
            session_lock,
            builtin_shell,
            primary_output_name,
            background,
            shader_cache,
            show_window_preview,
            &elements,
            clear_color,
            output_copies,
            toplevel_copies,
            presentation_time,
        );
    }

    let remote_defer = remote.capture_if_needed(
        renderer,
        output,
        &elements,
        clear_color,
        is_primary_output,
        rendered,
    );

    let record_defer = if recording_active_here {
        capture_recording_frame(
            renderer,
            output,
            space,
            wm,
            session_lock,
            builtin_shell,
            primary_output_name,
            background,
            shader_cache,
            show_window_preview,
            cap_elems,
            cap_clear,
            recording,
            Instant::now(),
        )
    } else {
        None
    };

    Ok((rendered, states, shot_results, remote_defer, record_defer))
}

fn read_connector_edid(drm_device: &DrmDevice, conn: connector::Handle) -> Option<Vec<u8>> {
    let props = drm_device.get_properties(conn).ok()?;
    let (info, value) = props
        .into_iter()
        .filter_map(|(handle, value)| {
            let info = drm_device.get_property(handle).ok()?;
            Some((info, value))
        })
        .find(|(info, _)| info.name().to_str() == Ok("EDID"))?;
    let blob = info.value_type().convert_value(value).as_blob()?;
    drm_device.get_property_blob(blob).ok()
}

fn read_connector_vrr_capable(drm_device: &DrmDevice, conn: connector::Handle) -> bool {
    drm_device
        .get_properties(conn)
        .ok()
        .and_then(|props| {
            let (info, value) = props
                .into_iter()
                .filter_map(|(handle, value)| {
                    let info = drm_device.get_property(handle).ok()?;
                    Some((info, value))
                })
                .find(|(info, _)| info.name().to_str() == Ok("vrr_capable"))?;
            Some(value != 0 && info.value_type().convert_value(value).as_boolean().unwrap_or(value != 0))
        })
        .unwrap_or(false)
}

/// The refresh an event of the kernel belongs to, or how long to wait when the screen really
/// runs too fast. `last` is the refresh before and when its event came.
///
/// A panel that keeps its own picture (most phones) reports a frame once it has been sent over,
/// close to the next refresh: the same time then comes twice and the one after it is skipped,
/// while the frames themselves follow evenly.
fn refresh_time(last: Option<(Duration, Duration)>, clock: Duration, now: Duration, frame: Duration) -> Result<Duration, Duration> {
    let Some((at, seen)) = last else { return Ok(clock) };
    if clock.saturating_sub(at) >= frame / 2 {
        return Ok(clock);
    }
    if now.saturating_sub(seen) >= frame / 2 {
        return Ok(at + frame);
    }
    Err(frame.saturating_sub(clock.saturating_sub(at)))
}

/// Head start for the next frame. A frame that reached the screen a vblank late was not finished by
/// the GPU in time, so the next ones start earlier; on time, the head start shrinks slowly.
fn next_gpu_margin(margin: Duration, shown: Duration, target: Duration, frame: Duration) -> Duration {
    if shown > target + frame / 2 {
        (margin + frame / 8).min(frame)
    } else {
        margin.saturating_sub(frame / 256)
    }
}

/// Compute the wall-clock delay from `now` until the compositor should start rendering the next
/// live wallpaper frame after a pageflip completed at hardware timestamp `vblank_clock`.
///
/// - For `vblanks <= 1` (`Smooth` mode), returns `Duration::ZERO` so rendering starts immediately
///   after every vblank and stays locked to the full display refresh rate (e.g. 60 fps).
/// - For `vblanks >= 2` (`Eco` mode), wakes `head_start` before the target vblank: ~1 ms after the
///   one before it, or earlier where a frame takes longer than that. It is counted from
///   `vblank_clock` rather than `now`. That guarantees epoll lag cannot drift the wakeup closer
///   to the target vblank, prevents committing early on the skipped vblank, and leaves nearly a
///   full refresh period for CPU+GPU rendering so Eco stays locked at 30 fps (300 frames / 10 s).
pub(crate) fn compute_wallpaper_repaint_delay(
    vblank_clock: Duration,
    now: Duration,
    frame_duration: Duration,
    vblanks: u32,
    head_start: Duration,
) -> Duration {
    if vblanks <= 1 {
        return Duration::ZERO;
    }
    let target = vblank_clock.saturating_add(frame_duration.saturating_mul(vblanks));
    target.saturating_sub(head_start).max(vblank_clock).saturating_sub(now)
}

#[cfg(test)]
mod pacing_tests {
    use super::*;
    use crate::background::{vblanks_per_wallpaper_frame_for_mode, WallpaperFramePacer};
    use favor_config::WallpaperFps;

    /// Simulate 10 seconds of DRM vblank cadence with epoll lag, timer slack, and 2 ms GPU shader
    /// execution to confirm Eco hits exactly 30 fps (300/10 s) and Smooth hits 60 fps (600/10 s).
    #[test]
    fn drm_wallpaper_pacing_hits_exact_30_fps_eco_and_60_fps_smooth_at_60hz() {
        let refresh_mhz = 60_000u32;
        let frame_ns = 1_000_000_000_000u64 / u64::from(refresh_mhz);
        let frame_duration = Duration::from_nanos(frame_ns);
        let epoll_lag = Duration::from_micros(600);
        let timer_slack = Duration::from_micros(400);
        let gpu_plus_cpu = Duration::from_millis(3);
        let ten_secs = Duration::from_secs(10);

        for (mode, expected_frames) in [(WallpaperFps::Eco, 300u32), (WallpaperFps::Smooth, 600u32)]
        {
            let vblanks = vblanks_per_wallpaper_frame_for_mode(refresh_mhz, mode);
            let mut pacer = WallpaperFramePacer::new();
            let mut vblank_clock = Duration::ZERO;
            let mut presented = 0u32;

            while vblank_clock + frame_duration <= ten_secs {
                let now = vblank_clock + epoll_lag;
                let delay = compute_wallpaper_repaint_delay(
                    vblank_clock,
                    now,
                    frame_duration,
                    vblanks,
                    crate::frame_ahead::FrameAhead::default().head_start(frame_duration),
                );
                let wake_time = now + delay + timer_slack;
                let target_vblank = vblank_clock + frame_duration.saturating_mul(vblanks);
                assert!(
                    pacer
                        .try_advance_with_mode(target_vblank, refresh_mhz, mode)
                        .is_some(),
                    "{mode:?}: pacer unexpectedly rejected target vblank {target_vblank:?}"
                );
                let submit_done = wake_time + gpu_plus_cpu;
                // DRM latches the flip on the first vblank strictly after `submit_done`.
                let latched_idx = (submit_done.as_nanos() / frame_ns as u128) + 1;
                vblank_clock = Duration::from_nanos((latched_idx as u64) * frame_ns);
                assert_eq!(
                    vblank_clock, target_vblank,
                    "{mode:?}: expected flip on {target_vblank:?}, latched on {vblank_clock:?}"
                );
                presented += 1;
            }
            assert_eq!(
                presented, expected_frames,
                "{mode:?}: expected {expected_frames} frames in 10s at 60Hz, got {presented}"
            );
        }
    }
}

/// Ends the boot logo (favor-splash) as the compositor takes over the display.
fn stop_boot_splash() {
    let Some(pid) = std::fs::read_to_string("/run/favor-splash.pid").ok().and_then(|s| s.trim().parse::<i32>().ok()) else {
        return;
    };
    // SAFETY: kill(2) on the pid the splash wrote itself.
    unsafe { libc::kill(pid, libc::SIGTERM) };
    let t = std::time::Instant::now();
    while t.elapsed() < std::time::Duration::from_millis(400) && std::path::Path::new(&format!("/proc/{pid}")).exists() {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn gl_renderer_name(renderer: &mut GlesRenderer) -> String {
    renderer
        .with_context(|gl| {
            // SAFETY: the context is current; the returned string is static and NUL-terminated.
            unsafe {
                let p = gl.GetString(smithay::backend::renderer::gles::ffi::RENDERER);
                if p.is_null() {
                    String::new()
                } else {
                    std::ffi::CStr::from_ptr(p.cast()).to_string_lossy().into_owned()
                }
            }
        })
        .unwrap_or_default()
}

/// Mesa's renderers that run on the processor.
fn is_software_gl(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["llvmpipe", "softpipe", "swrast", "software rasterizer"].iter().any(|s| n.contains(s))
}

#[cfg(test)]
mod software_gl_tests {
    use super::is_software_gl;

    #[test]
    fn tells_emulated_opengl_from_cards() {
        assert!(is_software_gl("llvmpipe (LLVM 21.1.0, 256 bits)"));
        // A virtual machine whose host has no card either.
        assert!(is_software_gl("virgl (LLVMPIPE (LLVM 20.1.2, 256 bits))"));
        assert!(!is_software_gl("NVIDIA GeForce RTX 4070/PCIe/SSE2"));
        assert!(!is_software_gl("Mesa Intel(R) Graphics (RPL-S)"));
        assert!(!is_software_gl(""));
    }
}

#[cfg(test)]
mod refresh_time_tests {
    use super::*;

    const FRAME: Duration = Duration::from_micros(8333);

    /// As the panel of the Xiaomi 12 reports its frames: evenly, but numbered 0, 1, 1, 3, 4, 4.
    #[test]
    fn a_number_that_comes_twice_costs_no_refresh() {
        let mut last = None;
        for (n, number) in [0u32, 1, 1, 3, 4, 4, 6].into_iter().enumerate() {
            let seen = FRAME * (n as u32 + 1) - Duration::from_millis(3);
            let clock = refresh_time(last, FRAME * number, seen, FRAME).expect("nothing is waited for");
            assert_eq!(clock, FRAME * n as u32);
            last = Some((clock, seen));
        }
    }

    #[test]
    fn a_missed_refresh_stays_missed() {
        assert_eq!(refresh_time(Some((FRAME, FRAME)), FRAME * 3, FRAME * 3, FRAME), Ok(FRAME * 3));
        assert_eq!(refresh_time(None, FRAME, FRAME, FRAME), Ok(FRAME));
    }

    /// Some virtual screens answer at once: they are held to their own pace.
    #[test]
    fn a_screen_without_a_pace_is_slowed_down() {
        let ms = Duration::from_millis;
        assert_eq!(refresh_time(Some((ms(100), ms(100))), ms(101), ms(101), FRAME), Err(FRAME - ms(1)));
    }
}

#[cfg(test)]
mod gpu_margin_tests {
    use super::*;

    #[test]
    fn late_frames_start_earlier() {
        let frame = Duration::from_micros(16_640);
        let t = Duration::from_secs(5);
        let late = next_gpu_margin(Duration::ZERO, t + frame, t, frame);
        assert_eq!(late, frame / 8);
        assert!(next_gpu_margin(late, t + Duration::from_micros(300), t, frame) < late);
        assert_eq!(next_gpu_margin(frame, t + frame, t, frame), frame);
    }
}

/// The property with the colour matrix of a screen, and what is in it.
fn colour_matrix_of(drm: &impl control::Device, crtc: crtc::Handle) -> Option<(control::property::Handle, u64)> {
    let props = drm.get_properties(crtc).ok()?;
    let (handles, values) = props.as_props_and_values();
    handles
        .iter()
        .zip(values)
        .find(|(p, _)| drm.get_property(**p).is_ok_and(|i| i.name().to_bytes() == b"CTM"))
        .map(|(p, v)| (*p, *v))
}
