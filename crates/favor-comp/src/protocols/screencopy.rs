use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use smithay::{
    backend::{
        allocator::{dmabuf::Dmabuf, Buffer as _, Fourcc},
        drm::DrmDeviceFd,
        renderer::{
            damage::OutputDamageTracker,
            element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
            gles::{GlesRenderbuffer, GlesRenderer, GlesTexture},
            multigpu::{gbm::GbmGlesBackend, MultiRenderer},
            pixman::PixmanRenderer,
            utils::{CommitCounter, DamageSet, OpaqueRegions},
            Bind, Color32F, ExportMem, Offscreen, Renderer, Texture,
        },
    },
    output::Output,
    reexports::{
        pixman,
        wayland_protocols::ext::{
            image_capture_source::v1::server::{
                ext_foreign_toplevel_image_capture_source_manager_v1::{
                    self, ExtForeignToplevelImageCaptureSourceManagerV1,
                },
                ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
                ext_output_image_capture_source_manager_v1::{
                    self, ExtOutputImageCaptureSourceManagerV1,
                },
            },
            image_copy_capture::v1::server::{
                ext_image_copy_capture_cursor_session_v1::{
                    self, ExtImageCopyCaptureCursorSessionV1,
                },
                ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
                ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
                ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
            },
        },
        wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
            zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
        },
        wayland_server::{
            backend::{ClientId, GlobalId},
            protocol::{
                wl_buffer::WlBuffer,
                wl_output,
                wl_shm::Format as ShmFormat,
            },
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
        },
    },
    utils::{Buffer as BufferCoord, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::{
        dmabuf::get_dmabuf,
        foreign_toplevel_list::ForeignToplevelHandle,
        shm::with_buffer_contents_mut,
    },
};
use tracing::{debug, warn};

use crate::{
    protocols::{
        foreign_toplevel::ForeignToplevelWindowId,
        security::{can_view, ProtocolGlobal},
    },
    state::{Backend, FavorState},
};

// ---------------------------------------------------------------------------
// Public data structures
// ---------------------------------------------------------------------------

/// What an `ext_image_capture_source_v1` refers to.
#[derive(Debug, Clone)]
pub enum CaptureSourceKind {
    Output(String),
    Toplevel(u64),
    Cursor,
}

#[derive(Debug, Clone)]
pub struct ImageCaptureSourceData {
    pub kind: CaptureSourceKind,
}

#[derive(Debug)]
pub struct ExtCaptureSessionShared {
    pub kind: CaptureSourceKind,
    pub paint_cursors: bool,
    pub expected_size: Mutex<Size<i32, Physical>>,
    pub has_active_frame: AtomicBool,
    pub captured_first_frame: AtomicBool,
    pub stopped: AtomicBool,
}

#[derive(Debug)]
pub struct ExtCaptureSessionData {
    pub shared: Arc<ExtCaptureSessionShared>,
}

#[derive(Debug)]
pub struct ExtCaptureFrameData {
    pub session: Arc<ExtCaptureSessionShared>,
    pub state: Mutex<ExtFrameInner>,
}

#[derive(Debug, Default)]
pub struct ExtFrameInner {
    pub buffer: Option<WlBuffer>,
    pub captured: bool,
}

#[derive(Debug)]
pub struct ExtCursorSessionData {
    pub has_capture_session: AtomicBool,
}

#[derive(Debug)]
pub struct WlrScreencopyFrameData {
    pub output_name: String,
    pub region_phys: Rectangle<i32, Physical>,
    pub overlay_cursor: bool,
    pub used: AtomicBool,
}

/// Target of a pending copy operation.
#[derive(Debug, Clone)]
pub enum PendingCopyTarget {
    Output {
        output_name: String,
        region_phys: Rectangle<i32, Physical>,
        overlay_cursor: bool,
    },
    Toplevel {
        window_id: u64,
        expected_size: Size<i32, Physical>,
    },
}

/// Protocol handle waiting for pixels to be written into `buffer`.
#[derive(Debug)]
pub enum PendingCopyFrame {
    Wlr {
        frame: ZwlrScreencopyFrameV1,
        with_damage: bool,
    },
    Ext {
        frame: ExtImageCopyCaptureFrameV1,
        session: Arc<ExtCaptureSessionShared>,
    },
}

#[derive(Debug)]
pub struct PendingScreencopy {
    pub target: PendingCopyTarget,
    pub buffer: WlBuffer,
    pub frame: PendingCopyFrame,
    pub immediate: bool,
}

/// State owning screencopy globals (`wlr-screencopy-v1`, `ext-image-capture-source-v1`,
/// `ext-image-copy-capture-v1`) and queued copy requests.
#[derive(Debug)]
pub struct ScreencopyState {
    _wlr_global: GlobalId,
    _ext_output_source_global: GlobalId,
    _ext_toplevel_source_global: GlobalId,
    _ext_copy_global: GlobalId,
    ext_sessions: Vec<(ExtImageCopyCaptureSessionV1, Arc<ExtCaptureSessionShared>)>,
    pending: Vec<PendingScreencopy>,
}

impl ScreencopyState {
    pub fn new<BackendData: Backend + 'static>(dh: &DisplayHandle) -> Self {
        let wlr_global =
            dh.create_global::<FavorState<BackendData>, ZwlrScreencopyManagerV1, _>(3, ());
        let ext_output_source_global = dh
            .create_global::<FavorState<BackendData>, ExtOutputImageCaptureSourceManagerV1, _>(1, ());
        let ext_toplevel_source_global = dh.create_global::<
            FavorState<BackendData>,
            ExtForeignToplevelImageCaptureSourceManagerV1,
            _,
        >(1, ());
        let ext_copy_global =
            dh.create_global::<FavorState<BackendData>, ExtImageCopyCaptureManagerV1, _>(1, ());

        Self {
            _wlr_global: wlr_global,
            _ext_output_source_global: ext_output_source_global,
            _ext_toplevel_source_global: ext_toplevel_source_global,
            _ext_copy_global: ext_copy_global,
            ext_sessions: Vec::new(),
            pending: Vec::new(),
        }
    }

    /// True if any queued capture needs a render pass immediately (even on an idle desktop).
    pub fn has_immediate_pending(&self) -> bool {
        self.pending.iter().any(|p| p.immediate && p.is_alive())
    }

    /// True if any capture is waiting for `output_name` (or any toplevel capture is queued).
    pub fn has_pending_for_output(&self, output_name: &str, had_damage: bool) -> bool {
        self.pending.iter().any(|p| {
            if !p.is_alive() {
                return false;
            }
            if !p.immediate && !had_damage {
                return false;
            }
            match &p.target {
                PendingCopyTarget::Output {
                    output_name: name, ..
                } => name == output_name,
                PendingCopyTarget::Toplevel { .. } => true,
            }
        })
    }

    /// True if any pending capture for `output_name` needs a cursorless render pass.
    pub fn needs_cursorless_for_output(&self, output_name: &str, had_damage: bool) -> bool {
        self.pending.iter().any(|p| {
            p.is_alive()
                && (p.immediate || had_damage)
                && matches!(
                    &p.target,
                    PendingCopyTarget::Output {
                        output_name: name,
                        overlay_cursor: false,
                        ..
                    } if name == output_name
                )
        })
    }

    /// Extract all ready output captures for `output_name`.
    pub fn take_ready_for_output(
        &mut self,
        output_name: &str,
        had_damage: bool,
    ) -> Vec<PendingScreencopy> {
        let mut ready = Vec::new();
        let mut remaining = Vec::with_capacity(self.pending.len());
        for item in self.pending.drain(..) {
            if !item.is_alive() {
                continue;
            }
            let matches_output = matches!(
                &item.target,
                PendingCopyTarget::Output {
                    output_name: name, ..
                } if name == output_name
            );
            if matches_output && (item.immediate || had_damage) {
                ready.push(item);
            } else {
                remaining.push(item);
            }
        }
        self.pending = remaining;
        ready
    }

    /// Extract all ready toplevel captures.
    pub fn take_ready_toplevels(&mut self, had_damage: bool) -> Vec<PendingScreencopy> {
        let mut ready = Vec::new();
        let mut remaining = Vec::with_capacity(self.pending.len());
        for item in self.pending.drain(..) {
            if !item.is_alive() {
                continue;
            }
            if matches!(item.target, PendingCopyTarget::Toplevel { .. })
                && (item.immediate || had_damage)
            {
                ready.push(item);
            } else {
                remaining.push(item);
            }
        }
        self.pending = remaining;
        ready
    }

    /// Stop all `ext-image-copy-capture` sessions and fail pending frames for a closed toplevel.
    pub fn stop_toplevel_sessions(&mut self, window_id: u64) {
        self.ext_sessions.retain(|(session, shared)| {
            if !session.is_alive() {
                return false;
            }
            if matches!(shared.kind, CaptureSourceKind::Toplevel(id) if id == window_id) {
                if !shared.stopped.swap(true, Ordering::Relaxed) {
                    session.stopped();
                }
                return false;
            }
            true
        });

        let mut remaining = Vec::with_capacity(self.pending.len());
        for item in self.pending.drain(..) {
            if matches!(item.target, PendingCopyTarget::Toplevel { window_id: id, .. } if id == window_id)
            {
                item.fail(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
            } else {
                remaining.push(item);
            }
        }
        self.pending = remaining;
    }

    /// Stop all sessions and fail pending frames for a disconnected output.
    pub fn stop_output_sessions(&mut self, output_name: &str) {
        self.ext_sessions.retain(|(session, shared)| {
            if !session.is_alive() {
                return false;
            }
            if matches!(&shared.kind, CaptureSourceKind::Output(name) if name == output_name) {
                if !shared.stopped.swap(true, Ordering::Relaxed) {
                    session.stopped();
                }
                return false;
            }
            true
        });

        let mut remaining = Vec::with_capacity(self.pending.len());
        for item in self.pending.drain(..) {
            if matches!(&item.target, PendingCopyTarget::Output { output_name: name, .. } if name == output_name)
            {
                item.fail(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
            } else {
                remaining.push(item);
            }
        }
        self.pending = remaining;
    }

    fn remove_wlr_frame(&mut self, frame: &ZwlrScreencopyFrameV1) {
        self.pending.retain(|p| {
            !matches!(&p.frame, PendingCopyFrame::Wlr { frame: f, .. } if f == frame)
        });
    }

    fn remove_ext_frame(&mut self, frame: &ExtImageCopyCaptureFrameV1) {
        self.pending.retain(|p| {
            !matches!(&p.frame, PendingCopyFrame::Ext { frame: f, .. } if f == frame)
        });
    }
}

impl PendingScreencopy {
    fn is_alive(&self) -> bool {
        if !self.buffer.is_alive() {
            return false;
        }
        match &self.frame {
            PendingCopyFrame::Wlr { frame, .. } => frame.is_alive(),
            PendingCopyFrame::Ext { frame, .. } => frame.is_alive(),
        }
    }

    pub fn fail(self, ext_reason: ext_image_copy_capture_frame_v1::FailureReason) {
        match self.frame {
            PendingCopyFrame::Wlr { frame, .. } => {
                if frame.is_alive() {
                    frame.failed();
                }
            }
            PendingCopyFrame::Ext { frame, .. } => {
                if frame.is_alive() {
                    frame.failed(ext_reason);
                }
            }
        }
    }

    pub fn succeed(self, width: u32, height: u32, presentation_time: Duration) {
        let secs = presentation_time.as_secs();
        let tv_sec_hi = (secs >> 32) as u32;
        let tv_sec_lo = (secs & 0xFFFF_FFFF) as u32;
        let tv_nsec = presentation_time.subsec_nanos();

        match self.frame {
            PendingCopyFrame::Wlr { frame, with_damage } => {
                if !frame.is_alive() {
                    return;
                }
                frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
                if with_damage && frame.version() >= 2 {
                    frame.damage(0, 0, width, height);
                }
                frame.ready(tv_sec_hi, tv_sec_lo, tv_nsec);
            }
            PendingCopyFrame::Ext { frame, session } => {
                if !frame.is_alive() {
                    return;
                }
                session.captured_first_frame.store(true, Ordering::Relaxed);
                frame.transform(wl_output::Transform::Normal);
                frame.damage(0, 0, width as i32, height as i32);
                frame.presentation_time(tv_sec_hi, tv_sec_lo, tv_nsec);
                frame.ready();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// wlr-screencopy-unstable-v1 dispatch
// ---------------------------------------------------------------------------

impl<BackendData: Backend + 'static> GlobalDispatch<ZwlrScreencopyManagerV1, ()>
    for FavorState<BackendData>
{
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        can_view(&client, ProtocolGlobal::WlrScreencopy)
    }
}

impl<BackendData: Backend + 'static> Dispatch<ZwlrScreencopyManagerV1, ()>
    for FavorState<BackendData>
{
    fn request(
        state: &mut Self,
        _client: &Client,
        _manager: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => {
                let resolved = Output::from_resource(&output);
                let Some((output_name, phys_size)) = resolved.as_ref().and_then(output_physical_size)
                else {
                    let f = data_init.init(
                        frame,
                        WlrScreencopyFrameData {
                            output_name: String::new(),
                            region_phys: Rectangle::default(),
                            overlay_cursor: overlay_cursor != 0,
                            used: AtomicBool::new(true),
                        },
                    );
                    f.failed();
                    return;
                };
                let region_phys = Rectangle::from_size(phys_size);
                init_wlr_frame(
                    state,
                    frame,
                    data_init,
                    output_name,
                    region_phys,
                    overlay_cursor != 0,
                );
            }
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                let resolved = Output::from_resource(&output);
                let Some((output_name, region_phys)) = resolved.as_ref().and_then(|o| {
                    let (name, phys_size) = output_physical_size(o)?;
                    let scale = o.current_scale().fractional_scale();
                    let logical_region = Rectangle::<i32, smithay::utils::Logical>::new(
                        (x, y).into(),
                        (width, height).into(),
                    );
                    let scaled = logical_region.to_physical_precise_round(Scale::from(scale));
                    let clamped = scaled.intersection(Rectangle::from_size(phys_size))?;
                    if clamped.size.w <= 0 || clamped.size.h <= 0 {
                        return None;
                    }
                    Some((name, clamped))
                }) else {
                    let f = data_init.init(
                        frame,
                        WlrScreencopyFrameData {
                            output_name: String::new(),
                            region_phys: Rectangle::default(),
                            overlay_cursor: overlay_cursor != 0,
                            used: AtomicBool::new(true),
                        },
                    );
                    f.failed();
                    return;
                };
                init_wlr_frame(
                    state,
                    frame,
                    data_init,
                    output_name,
                    region_phys,
                    overlay_cursor != 0,
                );
            }
            zwlr_screencopy_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

fn init_wlr_frame<BackendData: Backend + 'static>(
    state: &FavorState<BackendData>,
    frame: New<ZwlrScreencopyFrameV1>,
    data_init: &mut DataInit<'_, FavorState<BackendData>>,
    output_name: String,
    region_phys: Rectangle<i32, Physical>,
    overlay_cursor: bool,
) {
    let w = region_phys.size.w as u32;
    let h = region_phys.size.h as u32;
    let stride = w.saturating_mul(4);

    let f = data_init.init(
        frame,
        WlrScreencopyFrameData {
            output_name,
            region_phys,
            overlay_cursor,
            used: AtomicBool::new(false),
        },
    );

    f.buffer(ShmFormat::Xrgb8888, w, h, stride);
    if f.version() >= 3 {
        if state.backend_data.screencopy_dmabuf_device().is_some() {
            f.linux_dmabuf(Fourcc::Xrgb8888 as u32, w, h);
        }
        f.buffer_done();
    }
}

impl<BackendData: Backend + 'static> Dispatch<ZwlrScreencopyFrameV1, WlrScreencopyFrameData>
    for FavorState<BackendData>
{
    fn request(
        state: &mut Self,
        _client: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &WlrScreencopyFrameData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => {
                queue_wlr_copy(state, frame, data, buffer, false);
            }
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => {
                queue_wlr_copy(state, frame, data, buffer, true);
            }
            zwlr_screencopy_frame_v1::Request::Destroy => {
                state.screencopy.remove_wlr_frame(frame);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        frame: &ZwlrScreencopyFrameV1,
        _data: &WlrScreencopyFrameData,
    ) {
        state.screencopy.remove_wlr_frame(frame);
    }
}

fn queue_wlr_copy<BackendData: Backend + 'static>(
    state: &mut FavorState<BackendData>,
    frame: &ZwlrScreencopyFrameV1,
    data: &WlrScreencopyFrameData,
    buffer: WlBuffer,
    with_damage: bool,
) {
    if data.used.swap(true, Ordering::Relaxed) {
        frame.post_error(
            zwlr_screencopy_frame_v1::Error::AlreadyUsed,
            "screencopy frame already used",
        );
        return;
    }

    let expected_w = data.region_phys.size.w;
    let expected_h = data.region_phys.size.h;
    if !validate_copy_buffer(
        &buffer,
        expected_w,
        expected_h,
        state.backend_data.screencopy_dmabuf_device().is_some(),
    ) {
        frame.post_error(
            zwlr_screencopy_frame_v1::Error::InvalidBuffer,
            "screencopy buffer dimensions, stride, or format are invalid",
        );
        return;
    }

    state.screencopy.pending.push(PendingScreencopy {
        target: PendingCopyTarget::Output {
            output_name: data.output_name.clone(),
            region_phys: data.region_phys,
            overlay_cursor: data.overlay_cursor,
        },
        buffer,
        frame: PendingCopyFrame::Wlr {
            frame: frame.clone(),
            with_damage,
        },
        // Always capture immediately for `copy` (and for `copy_with_damage` when dirty/first).
        immediate: !with_damage,
    });

    if !with_damage {
        state.mark_dirty();
    }
}

// ---------------------------------------------------------------------------
// ext-image-capture-source-v1 dispatch
// ---------------------------------------------------------------------------

impl<BackendData: Backend + 'static> GlobalDispatch<ExtOutputImageCaptureSourceManagerV1, ()>
    for FavorState<BackendData>
{
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtOutputImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        can_view(&client, ProtocolGlobal::ExtOutputCaptureSource)
    }
}

impl<BackendData: Backend + 'static> Dispatch<ExtOutputImageCaptureSourceManagerV1, ()>
    for FavorState<BackendData>
{
    fn request(
        _state: &mut Self,
        _client: &Client,
        _manager: &ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_output_image_capture_source_manager_v1::Request::CreateSource { source, output } => {
                let output_name = Output::from_resource(&output)
                    .map(|o| o.name())
                    .unwrap_or_default();
                data_init.init(
                    source,
                    ImageCaptureSourceData {
                        kind: CaptureSourceKind::Output(output_name),
                    },
                );
            }
            ext_output_image_capture_source_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl<BackendData: Backend + 'static>
    GlobalDispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for FavorState<BackendData>
{
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtForeignToplevelImageCaptureSourceManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        can_view(&client, ProtocolGlobal::ExtForeignToplevelCaptureSource)
    }
}

impl<BackendData: Backend + 'static> Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()>
    for FavorState<BackendData>
{
    fn request(
        _state: &mut Self,
        _client: &Client,
        _manager: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: ext_foreign_toplevel_image_capture_source_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_foreign_toplevel_image_capture_source_manager_v1::Request::CreateSource {
                source,
                toplevel_handle,
            } => {
                let window_id = ForeignToplevelHandle::from_resource(&toplevel_handle)
                    .and_then(|h| h.user_data().get::<ForeignToplevelWindowId>().map(|id| id.0))
                    .unwrap_or(0);
                data_init.init(
                    source,
                    ImageCaptureSourceData {
                        kind: CaptureSourceKind::Toplevel(window_id),
                    },
                );
            }
            ext_foreign_toplevel_image_capture_source_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl<BackendData: Backend + 'static> Dispatch<ExtImageCaptureSourceV1, ImageCaptureSourceData>
    for FavorState<BackendData>
{
    fn request(
        _state: &mut Self,
        _client: &Client,
        _source: &ExtImageCaptureSourceV1,
        request: ext_image_capture_source_v1::Request,
        _data: &ImageCaptureSourceData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = request;
    }
}

// ---------------------------------------------------------------------------
// ext-image-copy-capture-v1 dispatch
// ---------------------------------------------------------------------------

impl<BackendData: Backend + 'static> GlobalDispatch<ExtImageCopyCaptureManagerV1, ()>
    for FavorState<BackendData>
{
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ExtImageCopyCaptureManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        can_view(&client, ProtocolGlobal::ExtImageCopyCapture)
    }
}

impl<BackendData: Backend + 'static> Dispatch<ExtImageCopyCaptureManagerV1, ()>
    for FavorState<BackendData>
{
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_manager_v1::Request::CreateSession {
                session,
                source,
                options,
            } => {
                let Ok(opts) = options.into_result() else {
                    manager.post_error(
                        ext_image_copy_capture_manager_v1::Error::InvalidOption,
                        "invalid ext-image-copy-capture option bits",
                    );
                    return;
                };
                let paint_cursors =
                    opts.contains(ext_image_copy_capture_manager_v1::Options::PaintCursors);
                let kind = source
                    .data::<ImageCaptureSourceData>()
                    .map(|d| d.kind.clone())
                    .unwrap_or(CaptureSourceKind::Cursor);

                let maybe_size = resolve_source_size(state, &kind);
                let stopped = maybe_size.is_none();
                let initial_size = maybe_size.unwrap_or_default();

                let shared = Arc::new(ExtCaptureSessionShared {
                    kind,
                    paint_cursors,
                    expected_size: Mutex::new(initial_size),
                    has_active_frame: AtomicBool::new(false),
                    captured_first_frame: AtomicBool::new(false),
                    stopped: AtomicBool::new(stopped),
                });

                let sess = data_init.init(
                    session,
                    ExtCaptureSessionData {
                        shared: shared.clone(),
                    },
                );

                if stopped {
                    sess.stopped();
                } else {
                    send_ext_session_constraints(state, &sess, initial_size);
                    state.screencopy.ext_sessions.push((sess, shared));
                }
            }
            ext_image_copy_capture_manager_v1::Request::CreatePointerCursorSession {
                session,
                source: _,
                pointer: _,
            } => {
                let cursor_sess = data_init.init(
                    session,
                    ExtCursorSessionData {
                        has_capture_session: AtomicBool::new(false),
                    },
                );
                cursor_sess.leave();
            }
            ext_image_copy_capture_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

fn send_ext_session_constraints<BackendData: Backend + 'static>(
    state: &FavorState<BackendData>,
    sess: &ExtImageCopyCaptureSessionV1,
    size: Size<i32, Physical>,
) {
    sess.buffer_size(size.w.max(1) as u32, size.h.max(1) as u32);
    sess.shm_format(ShmFormat::Xrgb8888);
    sess.shm_format(ShmFormat::Argb8888);
    sess.shm_format(ShmFormat::Xbgr8888);
    sess.shm_format(ShmFormat::Abgr8888);

    if let Some(dev_id) = state.backend_data.screencopy_dmabuf_device() {
        sess.dmabuf_device(dev_id.to_ne_bytes().to_vec());
        for (fourcc, modifiers) in state.backend_data.screencopy_dmabuf_formats() {
            let mut mod_bytes = Vec::with_capacity(modifiers.len() * 8);
            for m in modifiers {
                mod_bytes.extend_from_slice(&m.to_ne_bytes());
            }
            sess.dmabuf_format(fourcc, mod_bytes);
        }
    }
    sess.done();
}

impl<BackendData: Backend + 'static>
    Dispatch<ExtImageCopyCaptureSessionV1, ExtCaptureSessionData> for FavorState<BackendData>
{
    fn request(
        state: &mut Self,
        _client: &Client,
        session: &ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        data: &ExtCaptureSessionData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_session_v1::Request::CreateFrame { frame } => {
                if data.shared.has_active_frame.swap(true, Ordering::Relaxed) {
                    session.post_error(
                        ext_image_copy_capture_session_v1::Error::DuplicateFrame,
                        "previous capture frame must be destroyed before creating another",
                    );
                    return;
                }
                data_init.init(
                    frame,
                    ExtCaptureFrameData {
                        session: data.shared.clone(),
                        state: Mutex::new(ExtFrameInner::default()),
                    },
                );
            }
            ext_image_copy_capture_session_v1::Request::Destroy => {
                state
                    .screencopy
                    .ext_sessions
                    .retain(|(s, _)| s != session);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        session: &ExtImageCopyCaptureSessionV1,
        _data: &ExtCaptureSessionData,
    ) {
        state
            .screencopy
            .ext_sessions
            .retain(|(s, _)| s != session);
    }
}

impl<BackendData: Backend + 'static> Dispatch<ExtImageCopyCaptureFrameV1, ExtCaptureFrameData>
    for FavorState<BackendData>
{
    fn request(
        state: &mut Self,
        _client: &Client,
        frame: &ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        data: &ExtCaptureFrameData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_frame_v1::Request::AttachBuffer { buffer } => {
                if let Ok(mut guard) = data.state.lock() {
                    if guard.captured {
                        frame.post_error(
                            ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                            "cannot attach_buffer after capture",
                        );
                        return;
                    }
                    guard.buffer = Some(buffer);
                }
            }
            ext_image_copy_capture_frame_v1::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if let Ok(guard) = data.state.lock() {
                    if guard.captured {
                        frame.post_error(
                            ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                            "cannot damage_buffer after capture",
                        );
                        return;
                    }
                }
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    frame.post_error(
                        ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage,
                        "invalid buffer damage rectangle",
                    );
                }
            }
            ext_image_copy_capture_frame_v1::Request::Capture => {
                let buffer = {
                    let Ok(mut guard) = data.state.lock() else {
                        frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Unknown);
                        return;
                    };
                    if guard.captured {
                        frame.post_error(
                            ext_image_copy_capture_frame_v1::Error::AlreadyCaptured,
                            "capture already requested on frame",
                        );
                        return;
                    }
                    let Some(buffer) = guard.buffer.clone() else {
                        frame.post_error(
                            ext_image_copy_capture_frame_v1::Error::NoBuffer,
                            "capture sent without attach_buffer",
                        );
                        return;
                    };
                    guard.captured = true;
                    buffer
                };

                if data.session.stopped.load(Ordering::Relaxed) {
                    frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
                    return;
                }

                let expected_size = data
                    .session
                    .expected_size
                    .lock()
                    .map(|g| *g)
                    .unwrap_or_default();

                // Verify latest source size matches constraints; otherwise ask client to reallocate.
                let Some(live_size) = resolve_source_size(state, &data.session.kind) else {
                    data.session.stopped.store(true, Ordering::Relaxed);
                    frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
                    return;
                };
                if live_size != expected_size {
                    if let Ok(mut g) = data.session.expected_size.lock() {
                        *g = live_size;
                    }
                    if let Some((sess, _)) = state
                        .screencopy
                        .ext_sessions
                        .iter()
                        .find(|(_, s)| Arc::ptr_eq(s, &data.session))
                        .cloned()
                    {
                        send_ext_session_constraints(state, &sess, live_size);
                    }
                    frame.failed(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints);
                    return;
                }

                if !validate_copy_buffer(
                    &buffer,
                    expected_size.w,
                    expected_size.h,
                    state.backend_data.screencopy_dmabuf_device().is_some(),
                ) {
                    frame.failed(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints);
                    return;
                }

                let target = match &data.session.kind {
                    CaptureSourceKind::Output(name) => PendingCopyTarget::Output {
                        output_name: name.clone(),
                        region_phys: Rectangle::from_size(expected_size),
                        overlay_cursor: data.session.paint_cursors,
                    },
                    CaptureSourceKind::Toplevel(window_id) => PendingCopyTarget::Toplevel {
                        window_id: *window_id,
                        expected_size,
                    },
                    CaptureSourceKind::Cursor => {
                        frame.failed(ext_image_copy_capture_frame_v1::FailureReason::Stopped);
                        return;
                    }
                };

                let immediate = !data.session.captured_first_frame.load(Ordering::Relaxed);
                state.screencopy.pending.push(PendingScreencopy {
                    target,
                    buffer,
                    frame: PendingCopyFrame::Ext {
                        frame: frame.clone(),
                        session: data.session.clone(),
                    },
                    immediate,
                });

                if immediate {
                    state.mark_dirty();
                }
            }
            ext_image_copy_capture_frame_v1::Request::Destroy => {
                data.session.has_active_frame.store(false, Ordering::Relaxed);
                state.screencopy.remove_ext_frame(frame);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        frame: &ExtImageCopyCaptureFrameV1,
        data: &ExtCaptureFrameData,
    ) {
        data.session.has_active_frame.store(false, Ordering::Relaxed);
        state.screencopy.remove_ext_frame(frame);
    }
}

impl<BackendData: Backend + 'static>
    Dispatch<ExtImageCopyCaptureCursorSessionV1, ExtCursorSessionData> for FavorState<BackendData>
{
    fn request(
        _state: &mut Self,
        _client: &Client,
        cursor_session: &ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        data: &ExtCursorSessionData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_cursor_session_v1::Request::GetCaptureSession { session } => {
                if data.has_capture_session.swap(true, Ordering::Relaxed) {
                    cursor_session.post_error(
                        ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession,
                        "get_capture_session already called",
                    );
                    return;
                }
                let shared = Arc::new(ExtCaptureSessionShared {
                    kind: CaptureSourceKind::Cursor,
                    paint_cursors: false,
                    expected_size: Mutex::new(Size::from((1, 1))),
                    has_active_frame: AtomicBool::new(false),
                    captured_first_frame: AtomicBool::new(false),
                    stopped: AtomicBool::new(true),
                });
                let sess = data_init.init(session, ExtCaptureSessionData { shared });
                sess.stopped();
            }
            ext_image_copy_capture_cursor_session_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Buffer validation & helpers
// ---------------------------------------------------------------------------

fn output_physical_size(output: &Output) -> Option<(String, Size<i32, Physical>)> {
    let mode = output.current_mode()?;
    let size = output.current_transform().transform_size(mode.size);
    if size.w <= 0 || size.h <= 0 {
        return None;
    }
    Some((output.name(), size))
}

fn resolve_source_size<BackendData: Backend + 'static>(
    state: &FavorState<BackendData>,
    kind: &CaptureSourceKind,
) -> Option<Size<i32, Physical>> {
    match kind {
        CaptureSourceKind::Output(name) => state
            .space
            .outputs()
            .find(|o| o.name() == *name)
            .and_then(output_physical_size)
            .map(|(_, s)| s),
        CaptureSourceKind::Toplevel(window_id) => {
            let win = state.wm.window_by_id(*window_id)?;
            let geo = win.frame_rect();
            if geo.size.w <= 0 || geo.size.h <= 0 {
                return None;
            }
            let scale = state
                .space
                .outputs_for_element(&win.window)
                .first()
                .map(|o| o.current_scale().fractional_scale())
                .unwrap_or(1.0);
            let phys = geo.size.to_f64().to_physical(Scale::from(scale)).to_i32_round();
            (phys.w > 0 && phys.h > 0).then_some(phys)
        }
        CaptureSourceKind::Cursor => None,
    }
}

fn is_supported_shm_format(fmt: ShmFormat) -> bool {
    matches!(
        fmt,
        ShmFormat::Xrgb8888 | ShmFormat::Argb8888 | ShmFormat::Xbgr8888 | ShmFormat::Abgr8888
    )
}

fn is_supported_dmabuf_fourcc(code: Fourcc) -> bool {
    matches!(
        code,
        Fourcc::Xrgb8888 | Fourcc::Argb8888 | Fourcc::Xbgr8888 | Fourcc::Abgr8888
    )
}

fn validate_copy_buffer(
    buffer: &WlBuffer,
    expected_w: i32,
    expected_h: i32,
    allow_dmabuf: bool,
) -> bool {
    if expected_w <= 0 || expected_h <= 0 {
        return false;
    }
    if let Ok(dmabuf) = get_dmabuf(buffer) {
        if !allow_dmabuf {
            return false;
        }
        let size = dmabuf.size();
        return size.w == expected_w
            && size.h == expected_h
            && is_supported_dmabuf_fourcc(dmabuf.format().code);
    }

    matches!(
        with_buffer_contents_mut(buffer, |_ptr, len, data| {
            let fmt_ok = is_supported_shm_format(data.format);
            let min_stride = expected_w.checked_mul(4).unwrap_or(i32::MAX);
            let needed = (data.offset as usize)
                .checked_add((data.stride.max(0) as usize).saturating_mul(expected_h as usize));
            fmt_ok
                && data.width == expected_w
                && data.height == expected_h
                && data.stride >= min_stride
                && data.offset >= 0
                && needed.is_some_and(|n| n <= len)
        }),
        Ok(true)
    )
}

// ---------------------------------------------------------------------------
// Zero-allocation element offset wrapper + GPU/Pixman capture trait
// ---------------------------------------------------------------------------

struct OffsetElement<'a, E> {
    inner: &'a E,
    offset: Point<i32, Physical>,
}

impl<E: Element> Element for OffsetElement<'_, E> {
    fn id(&self) -> &Id {
        self.inner.id()
    }
    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }
    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale) - self.offset
    }
    fn src(&self) -> Rectangle<f64, BufferCoord> {
        self.inner.src()
    }
    fn transform(&self) -> Transform {
        self.inner.transform()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        let mut geo = self.inner.geometry(scale);
        geo.loc -= self.offset;
        geo
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.inner.opaque_regions(scale)
    }
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<R: Renderer, E: RenderElement<R>> RenderElement<R> for OffsetElement<'_, E> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        crate::render::drawn_moved(Point::from((0, 0)) - self.offset, || self.inner.draw(frame, src, dst, damage, opaque_regions))
    }

    fn underlying_storage(&self, renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        self.inner.underlying_storage(renderer)
    }
}

/// Renderer capability to copy elements into a client's `wl_shm` or `dmabuf` buffer.
pub trait ScreencopyRenderer: Renderer + Sized {
    fn copy_elements_to_rgba<E: RenderElement<Self>>(
        &mut self,
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        offset: Point<i32, Physical>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<Vec<u8>, String>;

    fn copy_elements_to_dmabuf<E: RenderElement<Self>>(
        &mut self,
        dmabuf: &mut Dmabuf,
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        offset: Point<i32, Physical>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(), String>;
}

impl ScreencopyRenderer for GlesRenderer {
    fn copy_elements_to_rgba<E: RenderElement<Self>>(
        &mut self,
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        offset: Point<i32, Physical>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<Vec<u8>, String> {
        render_offscreen_rgba::<Self, GlesRenderbuffer, E>(
            self,
            size,
            scale,
            offset,
            elements,
            clear_color,
        )
        .or_else(|_| {
            render_offscreen_rgba::<Self, GlesTexture, E>(
                self,
                size,
                scale,
                offset,
                elements,
                clear_color,
            )
        })
    }

    fn copy_elements_to_dmabuf<E: RenderElement<Self>>(
        &mut self,
        dmabuf: &mut Dmabuf,
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        offset: Point<i32, Physical>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(), String> {
        render_into_dmabuf(self, dmabuf, size, scale, offset, elements, clear_color)
    }
}

impl ScreencopyRenderer
    for MultiRenderer<
        '_,
        '_,
        GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
        GbmGlesBackend<GlesRenderer, DrmDeviceFd>,
    >
{
    fn copy_elements_to_rgba<E: RenderElement<Self>>(
        &mut self,
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        offset: Point<i32, Physical>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<Vec<u8>, String> {
        render_offscreen_rgba::<Self, GlesRenderbuffer, E>(
            self,
            size,
            scale,
            offset,
            elements,
            clear_color,
        )
        .or_else(|_| {
            render_offscreen_rgba::<Self, GlesTexture, E>(
                self,
                size,
                scale,
                offset,
                elements,
                clear_color,
            )
        })
    }

    fn copy_elements_to_dmabuf<E: RenderElement<Self>>(
        &mut self,
        dmabuf: &mut Dmabuf,
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        offset: Point<i32, Physical>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<(), String> {
        render_into_dmabuf(self, dmabuf, size, scale, offset, elements, clear_color)
    }
}

impl ScreencopyRenderer for PixmanRenderer {
    fn copy_elements_to_rgba<E: RenderElement<Self>>(
        &mut self,
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        offset: Point<i32, Physical>,
        elements: &[E],
        clear_color: Color32F,
    ) -> Result<Vec<u8>, String> {
        render_offscreen_rgba::<Self, pixman::Image<'static, 'static>, E>(
            self,
            size,
            scale,
            offset,
            elements,
            clear_color,
        )
    }

    fn copy_elements_to_dmabuf<E: RenderElement<Self>>(
        &mut self,
        _dmabuf: &mut Dmabuf,
        _size: Size<i32, Physical>,
        _scale: Scale<f64>,
        _offset: Point<i32, Physical>,
        _elements: &[E],
        _clear_color: Color32F,
    ) -> Result<(), String> {
        Err("dmabuf screencopy is unavailable on Pixman renderer".to_string())
    }
}

fn render_into_dmabuf<R, E>(
    renderer: &mut R,
    dmabuf: &mut Dmabuf,
    size: Size<i32, Physical>,
    scale: Scale<f64>,
    offset: Point<i32, Physical>,
    elements: &[E],
    clear_color: Color32F,
) -> Result<(), String>
where
    R: Renderer + Bind<Dmabuf>,
    E: RenderElement<R>,
{
    let mut fb = renderer
        .bind(dmabuf)
        .map_err(|err| format!("failed to bind client dmabuf for screencopy: {err}"))?;
    let mut tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
    let shifted: Vec<OffsetElement<'_, E>> = elements
        .iter()
        .map(|inner| OffsetElement { inner, offset })
        .collect();
    let res = tracker
        .render_output(renderer, &mut fb, 0, &shifted, clear_color)
        .map_err(|err| format!("failed to render into dmabuf: {err}"))?;
    let _ = renderer.wait(&res.sync);
    Ok(())
}

fn render_offscreen_rgba<R, T, E>(
    renderer: &mut R,
    size: Size<i32, Physical>,
    scale: Scale<f64>,
    offset: Point<i32, Physical>,
    elements: &[E],
    clear_color: Color32F,
) -> Result<Vec<u8>, String>
where
    R: Renderer + Offscreen<T> + Bind<T> + ExportMem,
    R::TextureId: Texture,
    E: RenderElement<R>,
{
    if size.w <= 0 || size.h <= 0 {
        return Err(format!("invalid capture size {}x{}", size.w, size.h));
    }
    let buffer_size: Size<i32, BufferCoord> = (size.w, size.h).into();
    let mut target = renderer
        .create_buffer(Fourcc::Abgr8888, buffer_size)
        .map_err(|err| format!("failed to allocate screencopy offscreen buffer: {err}"))?;

    let mapping = {
        let mut fb = renderer
            .bind(&mut target)
            .map_err(|err| format!("failed to bind screencopy offscreen buffer: {err}"))?;
        let mut tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
        let shifted: Vec<OffsetElement<'_, E>> = elements
            .iter()
            .map(|inner| OffsetElement { inner, offset })
            .collect();
        let res = tracker
            .render_output(renderer, &mut fb, 0, &shifted, clear_color)
            .map_err(|err| format!("failed to render screencopy offscreen frame: {err}"))?;
        let _ = renderer.wait(&res.sync);
        renderer
            .copy_framebuffer(&fb, Rectangle::from_size(buffer_size), Fourcc::Abgr8888)
            .map_err(|err| format!("failed to read back screencopy framebuffer: {err}"))?
    };

    let pixels = {
        let slice = renderer
            .map_texture(&mapping)
            .map_err(|err| format!("failed to map screencopy pixels: {err}"))?;
        slice.to_vec()
    };
    drop(mapping);
    let _ = renderer.cleanup_texture_cache();
    Ok(pixels)
}

/// Copy `elements` into `pending.buffer` (dmabuf GPU blit or shm conversion) and signal the client.
#[allow(clippy::too_many_arguments)]
pub fn fulfill_copy<R, E>(
    renderer: &mut R,
    pending: PendingScreencopy,
    size: Size<i32, Physical>,
    scale: Scale<f64>,
    offset: Point<i32, Physical>,
    elements: &[E],
    clear_color: Color32F,
    presentation_time: Duration,
) where
    R: ScreencopyRenderer,
    E: RenderElement<R>,
{
    if !pending.is_alive() {
        return;
    }

    let width = size.w as u32;
    let height = size.h as u32;

    if let Ok(mut dmabuf) = get_dmabuf(&pending.buffer).cloned() {
        match renderer.copy_elements_to_dmabuf(
            &mut dmabuf,
            size,
            scale,
            offset,
            elements,
            clear_color,
        ) {
            Ok(()) => {
                debug!(width, height, "Completed dmabuf screencopy");
                pending.succeed(width, height, presentation_time);
            }
            Err(err) => {
                warn!("dmabuf screencopy failed: {err}");
                pending.fail(ext_image_copy_capture_frame_v1::FailureReason::Unknown);
            }
        }
        return;
    }

    let rgba = match renderer.copy_elements_to_rgba(size, scale, offset, elements, clear_color) {
        Ok(px) => px,
        Err(err) => {
            warn!("shm screencopy render failed: {err}");
            pending.fail(ext_image_copy_capture_frame_v1::FailureReason::Unknown);
            return;
        }
    };

    let write_res = with_buffer_contents_mut(&pending.buffer, |ptr, len, buf| {
        let fmt = buf.format;
        if !is_supported_shm_format(fmt) {
            return Err("unsupported shm format");
        }
        if buf.width != size.w || buf.height != size.h || buf.offset < 0 || buf.stride < size.w * 4
        {
            return Err("buffer dimensions mismatch");
        }
        let w = buf.width as usize;
        let h = buf.height as usize;
        let stride = buf.stride as usize;
        let base_off = buf.offset as usize;
        if base_off.saturating_add(stride.saturating_mul(h)) > len {
            return Err("shm pool too small");
        }
        if rgba.len() < w * h * 4 {
            return Err("source rgba buffer truncated");
        }

        for row in 0..h {
            let src_row = &rgba[row * w * 4..(row + 1) * w * 4];
            let dst_off = base_off + row * stride;
            // SAFETY: `with_buffer_contents_mut` maps the client's SHM pool with a SIGBUS guard
            // and we verified `base_off + h * stride <= len` above.
            let dst_row = unsafe { std::slice::from_raw_parts_mut(ptr.add(dst_off), w * 4) };
            convert_rgba_row(fmt, src_row, dst_row);
        }
        Ok(())
    });

    match write_res {
        Ok(Ok(())) => {
            debug!(width, height, "Completed shm screencopy");
            pending.succeed(width, height, presentation_time);
        }
        Ok(Err(reason)) => {
            warn!("shm screencopy copy failed: {reason}");
            pending.fail(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints);
        }
        Err(err) => {
            warn!("shm screencopy buffer access failed: {err}");
            pending.fail(ext_image_copy_capture_frame_v1::FailureReason::BufferConstraints);
        }
    }
}

fn convert_rgba_row(format: ShmFormat, src: &[u8], dst: &mut [u8]) {
    let (src_px, _) = src.as_chunks::<4>();
    let (dst_px, _) = dst.as_chunks_mut::<4>();
    match format {
        ShmFormat::Abgr8888 => dst.copy_from_slice(src),
        ShmFormat::Xbgr8888 => {
            for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
                d[0] = s[0];
                d[1] = s[1];
                d[2] = s[2];
                d[3] = 0xFF;
            }
        }
        ShmFormat::Argb8888 => {
            for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = s[3];
            }
        }
        ShmFormat::Xrgb8888 => {
            for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 0xFF;
            }
        }
        _ => dst.copy_from_slice(src),
    }
}
