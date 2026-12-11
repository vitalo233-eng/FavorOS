//! Built-in Slint desktop shell embedded in `favor-comp`:
//! `TopBar`, `Desktop` (greeting + icons), `Dock` (pinned + running apps), and shared `ContextMenu`.

use std::{
    collections::HashMap,
    fs,
    io::{self, Read},
    mem::MaybeUninit,
    os::unix::io::{AsFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{atomic::Ordering, Arc},
    time::Duration,
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::{SolidColorBuffer, SolidColorRenderElement},
                utils::CropRenderElement,
                Element, Id, Kind, RenderElement, UnderlyingStorage,
            },
            gles::{ffi, GlesRenderer, GlesTexture},
            utils::{CommitCounter, DamageBag, DamageSet, DamageSnapshot, OpaqueRegions},
            ContextId, Renderer, Texture,
        },
    },
    desktop::{space::SpaceElement, Space},
    input::pointer::{CursorIcon, CursorImageStatus, MotionEvent},
    output::Output,
    reexports::{
        calloop::{
            generic::Generic,
            ping::{make_ping, Ping},
            timer::{TimeoutAction, Timer},
            Interest, Mode, PostAction, RegistrationToken,
        },
        rustix::{fs::inotify, pipe},
    },
    utils::{
        Buffer as BufferCoord, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size,
        Transform, SERIAL_COUNTER as SCOUNTER,
    },
    wayland::selection::data_device::request_data_device_client_selection,
};
use tracing::{debug, info, warn};
use favor_config::DockPosition;
use favor_shell::{
    app_grid::{self, GridItem},
    context_menu::{ContextMenuLayer, MenuActivation},
    control::{
        BannerAction, BannerLayer, CalendarAction, CalendarLayer, ControlAction,
        ControlCenterLayer, OsdKind, OsdLayer, SystemStatus,
    },
    desktop::{
        open_command_for_entry, DesktopAction, DesktopLayer, DesktopMenuSpec, RectF,
    },
    dock::{
        dock_click_decision_with_previews, dock_exclusive_thickness, is_pointer_near_dock_edge,
        should_dock_hide, DockAction, DockClickDecision, DockLayer, DockMenuAction, WindowSummary,
    },
    dock_preview::{
        DockPreviewAction, DockPreviewHoverState, DockPreviewLayer, DockPreviewWindowInput,
        PreviewHoverAction, DOCK_PREVIEW_ANIM_DURATION, DOCK_PREVIEW_PEEK_DURATION,
        DOCK_PREVIEW_THUMB_INTERVAL,
    },
    gl_layer::GlLayer,
    lock::{LockAction, LockScreenLayer},
    notify::{BannerQueue, NotificationHistory, NotifyNote},
    overview::{
        AppMenuEffect,
        OverviewAction, OverviewDragVisual, OverviewLayer, OverviewWindowInput,
        Rect as OverviewRect, RgbaThumb, WorkspaceStripEntry, MAX_WORKSPACES,
    },
    platform::{duration_until_next_timer_update, take_any_redraw, update_timers_and_animations},
    power::{PowerAction, PowerMenuLayer, POWER_MENU_ANIM_DURATION},
    screenshot::{
        CaptureKind, CaptureMode, ScreenshotAction, ScreenshotCursor, ScreenshotLayer,
        ScreenshotWindowInput, SCREENSHOT_FLASH_DURATION, SCREENSHOT_UI_ANIM_DURATION,
    },
    switcher::{SwitcherWindowInput, WindowSwitcherLayer},
    topbar::{SoftwareFrame, TopBarAction, TopBarLayer, TOP_BAR_HEIGHT},
};

use crate::{
    anim::{Easing, Spring1D, SpringParams, Tween},
    background::WallpaperManager,
    decorations::DecorationTheme,
    focus::KeyboardFocusTarget,
    gestures::OverviewStage,
    protocols::layer_shell::{ExclusiveEdge, ExclusiveZoneSpec},
    render::{
        render_window_thumbnail_rgba, render_workspace_thumbnail_rgba, OutputRenderElements,
        ShaderCache, FavorRenderer,
    },
    screenshot::{RecordTarget, ScreenshotRenderer},
    shell::{WindowElement, WindowRenderElement},
    state::{Backend, FavorState},
    sys_monitor::{
        ensure_session_dbus, notify_socket_path, probe_sysfs_fast, NotifyClientEvent,
        NotifyClientHandle, PowerSupplyWatcher, SysCommand, SysEvent, SysWorkerHandle,
    },
    wm::WmState,
};

/// Logical height of the built-in top panel in pixels.
pub const BUILTIN_TOP_BAR_HEIGHT: i32 = TOP_BAR_HEIGHT as i32;

const DESKTOP_RELOAD_DEBOUNCE: Duration = Duration::from_millis(100);
const POPOVER_ANIM_DURATION: Duration = Duration::from_millis(180);
const ACCENT_TRANSITION_DURATION: Duration = Duration::from_millis(200);
const POPOVER_START_SCALE: f64 = 0.96;
const OSD_DISPLAY_DURATION: Duration = Duration::from_millis(1500);
const SYS_POLL_IDLE_INTERVAL: Duration = Duration::from_secs(6);
const SYS_POLL_OPEN_INTERVAL: Duration = Duration::from_millis(2500);
const CLIPBOARD_MAX_BYTES: usize = 1024 * 1024;
const MIME_GNOME_COPIED_FILES: &str = "x-special/gnome-copied-files";
const MIME_URI_LIST: &str = "text/uri-list";

/// Identifies a built-in Slint shell layer for pointer/keyboard focus routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellLayerId {
    TopBar,
    Dock,
    DockPreview,
    Desktop,
    ContextMenu,
    ControlCenter,
    CalendarPopover,
    Banner,
    Overview,
    WindowSwitcher,
    LockScreen,
    PowerMenu,
    Screenshot,
}

#[derive(Debug, Clone)]
struct LocalMediaNotice {
    path: PathBuf,
    is_video: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalUpdateNotice {
    Available,
    Ready,
}

#[derive(Debug, Clone)]
enum ActiveContextMenu {
    Desktop(DesktopMenuSpec),
    Dock { app_id: String },
    /// Applications grid tile (`key`: app id or `folder:<name>`).
    AppGrid { key: String },
    /// Menu of a tray icon: dbusmenu ids behind the rows.
    Tray { key: String, ids: Vec<i32>, sub_ids: HashMap<usize, Vec<i32>> },
}

/// GPU texture render element for a FemtoVG-rendered Slint layer.
///
/// Works with both `GlesRenderer` (winit) and `MultiRenderer` (udev/DRM) via `FavorRenderer`.
#[derive(Debug, Clone)]
pub struct ShellGlesTextureElement {
    id: Id,
    texture: GlesTexture,
    area: Rectangle<i32, Logical>,
    snapshot: DamageSnapshot<i32, BufferCoord>,
    transform: Transform,
    alpha: f32,
}

impl ShellGlesTextureElement {
    pub fn new(
        id: Id,
        texture: GlesTexture,
        area: Rectangle<i32, Logical>,
        snapshot: DamageSnapshot<i32, BufferCoord>,
    ) -> Self {
        Self::with_alpha(id, texture, area, snapshot, 1.0)
    }

    pub fn with_alpha(
        id: Id,
        texture: GlesTexture,
        area: Rectangle<i32, Logical>,
        snapshot: DamageSnapshot<i32, BufferCoord>,
        alpha: f32,
    ) -> Self {
        Self {
            id,
            texture,
            area,
            snapshot,
            // OpenGL FBO rows are bottom-up; Flipped180 flips vertically to top-down.
            transform: Transform::Flipped180,
            alpha: alpha.clamp(0.0, 1.0),
        }
    }
}

impl Element for ShellGlesTextureElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.snapshot.current_commit()
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        Rectangle::from_size(self.texture.size().to_f64())
    }

    fn transform(&self) -> Transform {
        self.transform
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area.to_physical_precise_round(scale)
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        let Some(buf_damage) = self.snapshot.damage_since(commit) else {
            return DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)]);
        };
        if buf_damage.is_empty() {
            return DamageSet::default();
        }
        DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // Shell layers are translucent glass/transparent overlays; always blend.
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: FavorRenderer> RenderElement<R> for ShellGlesTextureElement {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        let Some(gles_frame) = R::frame_as_gles_mut(frame) else {
            return Ok(());
        };
        gles_frame
            .render_texture_from_to(
                &self.texture,
                src,
                dst,
                damage,
                opaque_regions,
                self.transform,
                self.alpha,
                None,
                &[],
            )
            .map_err(R::map_gles_error)
    }

    #[inline]
    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

enum LayerBacking {
    Gles {
        id: Id,
        context_id: ContextId<GlesTexture>,
        texture: Option<GlesTexture>,
        tex_gen: u64,
        damage: DamageBag<i32, BufferCoord>,
        logical_rect: Rectangle<i32, Logical>,
    },
    Software {
        buffer: MemoryRenderBuffer,
        phys_size: Size<i32, Logical>,
        logical_rect: Rectangle<i32, Logical>,
    },
}

impl LayerBacking {
    fn logical_rect(&self) -> Rectangle<i32, Logical> {
        match self {
            Self::Gles { logical_rect, .. } | Self::Software { logical_rect, .. } => *logical_rect,
        }
    }

    fn new_gles(context_id: ContextId<GlesTexture>, logical_rect: Rectangle<i32, Logical>) -> Self {
        Self::Gles {
            id: Id::new(),
            context_id,
            texture: None,
            tex_gen: 0,
            damage: DamageBag::new(4),
            logical_rect,
        }
    }

    fn new_software(phys_size: (u32, u32), logical_rect: Rectangle<i32, Logical>) -> Self {
        let buf = MemoryRenderBuffer::new(
            Fourcc::Abgr8888,
            (phys_size.0.max(1) as i32, phys_size.1.max(1) as i32),
            1,
            Transform::Normal,
            None,
        );
        Self::Software {
            buffer: buf,
            phys_size: Size::from((phys_size.0.max(1) as i32, phys_size.1.max(1) as i32)),
            logical_rect,
        }
    }

    fn matches_gles_context(&self, gles: Option<&mut GlesRenderer>) -> bool {
        match (self, gles) {
            (Self::Gles { context_id, .. }, Some(gles)) => *context_id == gles.context_id(),
            _ => true,
        }
    }

    fn set_logical_rect(&mut self, rect: Rectangle<i32, Logical>) {
        match self {
            Self::Gles { logical_rect, .. } | Self::Software { logical_rect, .. } => {
                *logical_rect = rect;
            }
        }
    }

    fn sync_gles(
        &mut self,
        gles: &mut GlesRenderer,
        gl: &GlLayer,
        new_gen: u64,
    ) {
        if let Self::Gles {
            texture,
            tex_gen,
            damage,
            ..
        } = self
        {
            let (pw, ph) = gl.size();
            if texture.is_none() || *tex_gen != new_gen {
                let (raw_tex, (tw, th)) = gl.take_texture_ownership();
                // SAFETY: `raw_tex` was allocated in a shared EGL context and
                // `take_texture_ownership()` transfers deletion ownership to `GlesTexture`.
                let gles_tex = unsafe {
                    GlesTexture::from_raw(
                        gles,
                        Some(ffi::RGBA),
                        false,
                        raw_tex,
                        (tw as i32, th as i32).into(),
                    )
                };
                *texture = Some(gles_tex);
                *tex_gen = new_gen;
            }
            damage.add([Rectangle::from_size((pw as i32, ph as i32).into())]);
        }
    }

    fn sync_software(&mut self, frame: SoftwareFrame<'_>) {
        if let Self::Software {
            buffer, phys_size, ..
        } = self
        {
            let new_phys = Size::from((frame.width as i32, frame.height as i32));
            let size_changed = *phys_size != new_phys;
            if size_changed {
                *phys_size = new_phys;
            }
            let mut ctx = buffer.render();
            if size_changed {
                ctx.resize((frame.width as i32, frame.height as i32));
            }
            let _ = ctx.draw(|dst| {
                let copy_len = dst.len().min(frame.rgba.len());
                dst[..copy_len].copy_from_slice(&frame.rgba[..copy_len]);
                let rects: Vec<Rectangle<i32, BufferCoord>> =
                    if size_changed || frame.damage.is_empty() {
                        vec![Rectangle::from_size(
                            (frame.width as i32, frame.height as i32).into(),
                        )]
                    } else {
                        frame
                            .damage
                            .into_iter()
                            .map(|(x, y, w, h)| Rectangle::new((x, y).into(), (w, h).into()))
                            .collect()
                    };
                Ok::<_, ()>(rects)
            });
        }
    }

    fn render_element<R>(
        &self,
        renderer: &mut R,
        scale: Scale<f64>,
        offset: Point<i32, Logical>,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        self.render_element_transformed(renderer, scale, offset, 1.0, 1.0)
    }

    fn render_element_transformed<R>(
        &self,
        renderer: &mut R,
        scale: Scale<f64>,
        offset: Point<i32, Logical>,
        zoom: f64,
        alpha: f32,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let alpha = alpha.clamp(0.0, 1.0);
        if alpha <= 0.001 {
            return None;
        }
        let zoom = zoom.clamp(0.1, 2.0);
        match self {
            Self::Gles {
                id,
                texture: Some(texture),
                damage,
                logical_rect,
                ..
            } => {
                let base = Rectangle::new(logical_rect.loc + offset, logical_rect.size);
                let area = scale_rect_top_centered(base, zoom);
                let elem = ShellGlesTextureElement::with_alpha(
                    id.clone(),
                    texture.clone(),
                    area,
                    damage.snapshot(),
                    alpha,
                );
                Some(OutputRenderElements::ShellTexture(elem))
            }
            Self::Software {
                buffer,
                phys_size,
                logical_rect,
            } => {
                let base = Rectangle::new(logical_rect.loc + offset, logical_rect.size);
                let area = scale_rect_top_centered(base, zoom);
                let src = Rectangle::from_size(phys_size.to_f64());
                let loc_phys = area.loc.to_f64().to_physical(scale);
                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc_phys,
                    buffer,
                    Some(alpha),
                    Some(src),
                    Some(area.size),
                    Kind::Unspecified,
                ) {
                    Ok(elem) => Some(OutputRenderElements::Memory(elem)),
                    Err(err) => {
                        warn!("Failed to build software shell layer render element: {err}");
                        None
                    }
                }
            }
            _ => None,
        }
    }

    fn render_element_cropped<R>(
        &self,
        renderer: &mut R,
        scale: Scale<f64>,
        crop_logical: Rectangle<i32, Logical>,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if crop_logical.size.w <= 0 || crop_logical.size.h <= 0 {
            return None;
        }
        let crop_phys = crop_logical.to_physical_precise_round(scale);
        match self {
            Self::Gles {
                id,
                texture: Some(texture),
                damage,
                logical_rect,
                ..
            } => {
                let elem = ShellGlesTextureElement::new(
                    id.clone(),
                    texture.clone(),
                    *logical_rect,
                    damage.snapshot(),
                );
                CropRenderElement::from_element(elem, scale, crop_phys)
                    .map(OutputRenderElements::CroppedShell)
            }
            Self::Software {
                buffer,
                phys_size,
                logical_rect,
            } => {
                let src = Rectangle::from_size(phys_size.to_f64());
                let loc_phys = logical_rect.loc.to_f64().to_physical(scale);
                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc_phys,
                    buffer,
                    Some(1.0),
                    Some(src),
                    Some(logical_rect.size),
                    Kind::Unspecified,
                ) {
                    Ok(elem) => CropRenderElement::from_element(elem, scale, crop_phys)
                        .map(OutputRenderElements::CroppedMemory),
                    Err(err) => {
                        warn!("Failed to build cropped software shell layer render element: {err}");
                        None
                    }
                }
            }
            _ => None,
        }
    }
}

/// Built-in Slint shell controller embedded in `FavorState`.
/// Length of the lock / unlock effect.
const LOCK_FX_DURATION: Duration = Duration::from_millis(380);

pub struct BuiltinShell {
    enabled: bool,
    installer_mode: bool,
    top_bar: Option<TopBarLayer>,
    top_bar_backing: Option<LayerBacking>,
    desktop: Option<DesktopLayer>,
    desktop_backing: Option<LayerBacking>,
    dock: Option<DockLayer>,
    dock_backing: Option<LayerBacking>,
    dock_preview: Option<DockPreviewLayer>,
    dock_preview_backing: Option<LayerBacking>,
    dock_preview_hover: DockPreviewHoverState,
    dock_preview_hover_timer: Option<RegistrationToken>,
    /// App whose dock previews stay hidden until the pointer leaves its icon (it was just clicked).
    dock_preview_quiet: Option<String>,
    dock_preview_thumb_timer: Option<RegistrationToken>,
    dock_preview_thumbs_dirty: bool,
    dock_preview_anim: Option<Tween>,
    dock_preview_closing: bool,
    minimized_thumbs: HashMap<u64, RgbaThumb>,
    pending_minimized_captures: Vec<u64>,
    peek_window_id: Option<u64>,
    peek_target_active: bool,
    peek_tween: Option<Tween>,
    peek_strength: f32,
    context_menu: Option<ContextMenuLayer>,
    menu_backing: Option<LayerBacking>,
    active_menu: Option<ActiveContextMenu>,
    pub(crate) tray: favor_shell::tray::Tray,
    pub(crate) control_center: Option<ControlCenterLayer>,
    control_backing: Option<LayerBacking>,
    control_anim: Option<Tween>,
    control_closing: bool,
    control_prev_focus_window: Option<u64>,
    calendar: Option<CalendarLayer>,
    calendar_backing: Option<LayerBacking>,
    calendar_anim: Option<Tween>,
    calendar_closing: bool,
    osd: Option<OsdLayer>,
    osd_backing: Option<LayerBacking>,
    osd_hide_timer: Option<RegistrationToken>,
    banner: Option<BannerLayer>,
    banner_backing: Option<LayerBacking>,
    banner_queue: BannerQueue,
    banner_expiry_timer: Option<RegistrationToken>,
    notify_history: NotificationHistory,
    system_status: SystemStatus,
    sys_worker: Option<SysWorkerHandle>,
    sys_poll_timer: Option<RegistrationToken>,
    power_watch_token: Option<RegistrationToken>,
    notify_client: Option<NotifyClientHandle>,
    auto_update: Option<crate::auto_update::AutoUpdateHandle>,
    overview: Option<OverviewLayer>,
    overview_backing: Option<LayerBacking>,
    overview_open: bool,
    overview_gesture_active: bool,
    overview_spring: Spring1D,
    overview_apps_spring: Spring1D,
    overview_last_anim_time: Option<Duration>,
    overview_apps_last_anim_time: Option<Duration>,
    overview_scrim: SolidColorBuffer,
    overview_scrim_key: (i32, i32, u32),
    /// 1 = normal overview backdrop, → 0.2 while an app dragged from the grid is outside it.
    overview_reveal: f32,
    overview_thumbs_dirty: bool,
    overview_prev_focus_window: Option<u64>,
    /// Last pointer position delivered to Overview (for identifying the dragged app tile).
    overview_last_pointer: (f32, f32),
    /// Mirrored vertical scroll offset of the Applications grid.
    overview_grid_scroll: f32,
    /// Mirrored open app-grid folder name (if any).
    overview_open_folder: Option<String>,
    /// Folder tile pressed in Applications grid (opens on click release without drag).
    overview_pending_folder: Option<String>,
    /// App id currently lifted from the Applications grid (for dock reorder-vs-insert preview).
    overview_drag_app_id: Option<String>,
    /// True while a dragged desktop `.desktop` shortcut is actively opening a dock drop slot.
    desktop_dock_drop_active: bool,
    /// Last output-local pointer position while dragging desktop icons.
    desktop_drag_pointer: Option<(f32, f32)>,
    switcher: Option<WindowSwitcherLayer>,
    switcher_backing: Option<LayerBacking>,
    switcher_thumbs_dirty: bool,
    lock_screen: Option<LockScreenLayer>,
    lock_backing: Option<LayerBacking>,
    locked: bool,
    /// A system status has arrived (network sounds only for later changes).
    net_status_seen: bool,
    /// Lock / unlock effect in progress: when it started and whether the screen is locking.
    lock_fx: Option<(std::time::Instant, bool)>,
    lock_auth_ping: Option<Ping>,
    lock_lockout_timer: Option<RegistrationToken>,
    power_menu: Option<PowerMenuLayer>,
    power_backing: Option<LayerBacking>,
    power_anim: Option<Tween>,
    power_closing: bool,
    #[allow(clippy::type_complexity)]
    power_action_hook: Option<Box<dyn FnMut(PowerAction)>>,
    screenshot_ui: Option<ScreenshotLayer>,
    screenshot_backing: Option<LayerBacking>,
    screenshot_anim: Option<Tween>,
    screenshot_closing: bool,
    screenshot_thumbs_dirty: bool,
    screenshot_target_output: Option<String>,
    screenshot_flash_anim: Option<Tween>,
    screenshot_flash_output: Option<String>,
    screenshot_flash_rect: Option<Rectangle<i32, Logical>>,
    screenshot_flash_buf: SolidColorBuffer,
    screenshot_flash_key: (i32, i32, u32),
    local_media_notices: HashMap<u32, LocalMediaNotice>,
    local_update_notices: HashMap<u32, LocalUpdateNotice>,
    recording_active_ui: bool,
    recording_elapsed_ui: u64,
    hot_corner: crate::hot_corner_fx::HotCornerController,
    hot_corner_dwell_timer: Option<RegistrationToken>,
    hot_corner_decay_timer: Option<RegistrationToken>,
    dock_hide_spring: Spring1D,
    dock_last_anim_time: Option<Duration>,
    dock_hidden_target: bool,
    pointer_near_dock_edge: bool,
    output_name: Option<String>,
    last_output_geo: Rectangle<i32, Logical>,
    last_scale: f32,
    clock_timer: Option<RegistrationToken>,
    slint_timer: Option<RegistrationToken>,
    desktop_watch_token: Option<RegistrationToken>,
    desktop_watched_path: Option<PathBuf>,
    desktop_reload_timer: Option<RegistrationToken>,
    desktop_bg_ping: Option<Ping>,
    shell_modifiers: smithay::input::keyboard::ModifiersState,
    clipboard_mimes: Vec<String>,
    #[allow(clippy::type_complexity)]
    command_launcher: Option<Box<dyn FnMut(&[String])>>,
    theme_dark: bool,
    theme_animations: bool,
    theme_high_contrast: bool,
    theme_large_text: bool,
    theme_glass: u8,
    accent_initialized: bool,
    accent_from: [u8; 3],
    accent_to: [u8; 3],
    accent_current: [u8; 3],
    accent_tween: Option<Tween>,
}

impl std::fmt::Debug for BuiltinShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltinShell")
            .field("enabled", &self.enabled)
            .field("installer_mode", &self.installer_mode)
            .field("top_bar", &self.top_bar.is_some())
            .field("desktop", &self.desktop.is_some())
            .field("dock", &self.dock.is_some())
            .field("dock_preview_open", &self.is_dock_preview_open())
            .field("overview_open", &self.overview_open)
            .field("control_open", &self.is_control_center_open())
            .field("calendar_open", &self.is_calendar_open())
            .field("osd_visible", &self.is_osd_visible())
            .field("banners", &self.banner_queue.visible().len())
            .field("switcher_open", &self.is_switcher_open())
            .field("menu_open", &self.is_context_menu_open())
            .field("locked", &self.locked)
            .field("power_open", &self.is_power_menu_open())
            .field("screenshot_open", &self.is_screenshot_ui_open())
            .field("output_name", &self.output_name)
            .finish()
    }
}

/// Per-frame compositor snapshot passed into `BuiltinShell::prepare_render`.
pub struct ShellRenderParams<'a> {
    pub output: &'a Output,
    pub output_geo: Rectangle<i32, Logical>,
    pub primary_name: Option<&'a str>,
    pub favor_root: &'a Path,
    pub settings: &'a favor_config::Settings,
    pub active_ws: u32,
    pub ws_count: u32,
    pub ws_slide_dx: f64,
    pub active_app: &'a str,
    pub layout_short: &'a str,
    pub windows: &'a [WindowSummary],
    pub now: Duration,
}

impl BuiltinShell {
    pub fn new_enabled() -> Self {
        Self {
            enabled: true,
            installer_mode: false,
            top_bar: None,
            top_bar_backing: None,
            desktop: None,
            desktop_backing: None,
            dock: None,
            dock_backing: None,
            dock_preview: None,
            dock_preview_backing: None,
            dock_preview_hover: DockPreviewHoverState::new(),
            dock_preview_hover_timer: None,
            dock_preview_quiet: None,
            dock_preview_thumb_timer: None,
            dock_preview_thumbs_dirty: false,
            dock_preview_anim: None,
            dock_preview_closing: false,
            minimized_thumbs: HashMap::new(),
            pending_minimized_captures: Vec::new(),
            peek_window_id: None,
            peek_target_active: false,
            peek_tween: None,
            peek_strength: 0.0,
            context_menu: None,
            menu_backing: None,
            active_menu: None,
            tray: favor_shell::tray::Tray::default(),
            control_center: None,
            control_backing: None,
            control_anim: None,
            control_closing: false,
            control_prev_focus_window: None,
            calendar: None,
            calendar_backing: None,
            calendar_anim: None,
            calendar_closing: false,
            osd: None,
            osd_backing: None,
            osd_hide_timer: None,
            banner: None,
            banner_backing: None,
            banner_queue: BannerQueue::new(),
            banner_expiry_timer: None,
            notify_history: NotificationHistory::default(),
            system_status: SystemStatus::default(),
            sys_worker: None,
            sys_poll_timer: None,
            power_watch_token: None,
            notify_client: None,
            auto_update: None,
            overview: None,
            overview_backing: None,
            overview_open: false,
            overview_gesture_active: false,
            overview_spring: Spring1D::settled(0.0, SpringParams::workspace()),
            overview_apps_spring: Spring1D::settled(0.0, SpringParams::workspace()),
            overview_last_anim_time: None,
            overview_apps_last_anim_time: None,
            overview_scrim: SolidColorBuffer::new((1, 1), [0.0, 0.0, 0.0, 0.0]),
            overview_scrim_key: (1, 1, 0),
            overview_reveal: 1.0,
            overview_thumbs_dirty: false,
            overview_prev_focus_window: None,
            overview_last_pointer: (0.0, 0.0),
            overview_grid_scroll: 0.0,
            overview_open_folder: None,
            overview_pending_folder: None,
            overview_drag_app_id: None,
            desktop_dock_drop_active: false,
            desktop_drag_pointer: None,
            switcher: None,
            switcher_backing: None,
            switcher_thumbs_dirty: false,
            lock_screen: None,
            lock_backing: None,
            locked: false,
            lock_fx: None,
            net_status_seen: false,
            lock_auth_ping: None,
            lock_lockout_timer: None,
            power_menu: None,
            power_backing: None,
            power_anim: None,
            power_closing: false,
            power_action_hook: None,
            screenshot_ui: None,
            screenshot_backing: None,
            screenshot_anim: None,
            screenshot_closing: false,
            screenshot_thumbs_dirty: false,
            screenshot_target_output: None,
            screenshot_flash_anim: None,
            screenshot_flash_output: None,
            screenshot_flash_rect: None,
            screenshot_flash_buf: SolidColorBuffer::new((1, 1), [0.0, 0.0, 0.0, 0.0]),
            screenshot_flash_key: (1, 1, 0),
            local_media_notices: HashMap::new(),
            local_update_notices: HashMap::new(),
            recording_active_ui: false,
            recording_elapsed_ui: 0,
            hot_corner: crate::hot_corner_fx::HotCornerController::new(),
            hot_corner_dwell_timer: None,
            hot_corner_decay_timer: None,
            dock_hide_spring: Spring1D::settled(0.0, SpringParams::ui()),
            dock_last_anim_time: None,
            dock_hidden_target: false,
            pointer_near_dock_edge: false,
            output_name: None,
            last_output_geo: Rectangle::from_size((1280, 800).into()),
            last_scale: 1.0,
            clock_timer: None,
            slint_timer: None,
            desktop_watch_token: None,
            desktop_watched_path: None,
            desktop_reload_timer: None,
            desktop_bg_ping: None,
            shell_modifiers: smithay::input::keyboard::ModifiersState::default(),
            clipboard_mimes: Vec::new(),
            command_launcher: None,
            theme_dark: true,
            theme_animations: true,
            theme_high_contrast: false,
            theme_large_text: false,
            theme_glass: 0,
            accent_initialized: false,
            accent_from: favor_shell::accent_rgb(favor_config::Accent::default()),
            accent_to: favor_shell::accent_rgb(favor_config::Accent::default()),
            accent_current: favor_shell::accent_rgb(favor_config::Accent::default()),
            accent_tween: None,
        }
    }

    pub fn disabled() -> Self {
        let mut s = Self::new_enabled();
        s.enabled = false;
        s
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn is_installer_mode(&self) -> bool {
        self.installer_mode
    }

    pub fn set_installer_mode(&mut self, active: bool) {
        self.installer_mode = active;
    }

    pub fn top_bar(&self) -> Option<&TopBarLayer> {
        self.top_bar.as_ref()
    }

    pub fn top_bar_mut(&mut self) -> Option<&mut TopBarLayer> {
        self.top_bar.as_mut()
    }

    pub fn desktop(&self) -> Option<&DesktopLayer> {
        self.desktop.as_ref()
    }

    pub fn desktop_mut(&mut self) -> Option<&mut DesktopLayer> {
        self.desktop.as_mut()
    }

    pub fn dock(&self) -> Option<&DockLayer> {
        self.dock.as_ref()
    }

    pub fn dock_mut(&mut self) -> Option<&mut DockLayer> {
        self.dock.as_mut()
    }

    pub fn dock_preview(&self) -> Option<&DockPreviewLayer> {
        self.dock_preview.as_ref()
    }

    pub fn dock_preview_mut(&mut self) -> Option<&mut DockPreviewLayer> {
        self.dock_preview.as_mut()
    }

    pub fn is_dock_preview_open(&self) -> bool {
        self.dock_preview
            .as_ref()
            .is_some_and(DockPreviewLayer::is_open)
            && !self.dock_preview_closing
    }

    pub fn is_dock_preview_visible(&self) -> bool {
        self.dock_preview
            .as_ref()
            .is_some_and(DockPreviewLayer::is_open)
    }

    /// Returns `(peeked_window_id, strength)` in `0.0..=1.0` while Aero Peek is active or fading out.
    pub fn window_peek_state(&self) -> Option<(u64, f32)> {
        let wid = self.peek_window_id?;
        (self.peek_strength > 0.004).then_some((wid, self.peek_strength.clamp(0.0, 1.0)))
    }

    /// Queues a thumbnail capture of `window_id`'s last frame upon minimization.
    pub fn queue_minimized_thumb_capture(&mut self, window_id: u64) {
        if !self.pending_minimized_captures.contains(&window_id) {
            self.pending_minimized_captures.push(window_id);
        }
    }

    /// Removes any cached pre-minimize thumbnail when `window_id` is restored.
    pub fn clear_minimized_thumb(&mut self, window_id: u64) {
        self.minimized_thumbs.remove(&window_id);
        self.pending_minimized_captures.retain(|&id| id != window_id);
    }

    pub fn cached_minimized_thumb(&self, window_id: u64) -> Option<&RgbaThumb> {
        self.minimized_thumbs.get(&window_id)
    }

    /// Overrides application spawning from built-in shell layers (used by integration tests).
    pub fn set_command_launcher(&mut self, launcher: impl FnMut(&[String]) + 'static) {
        self.command_launcher = Some(Box::new(launcher));
    }

    /// Restores default process spawning for built-in shell layers.
    pub fn clear_command_launcher(&mut self) {
        self.command_launcher = None;
    }

    /// Overrides system power actions (Sleep/Restart/Shutdown/Logout) for integration tests.
    pub fn set_power_action_hook(&mut self, hook: impl FnMut(PowerAction) + 'static) {
        self.power_action_hook = Some(Box::new(hook));
    }

    /// Restores real system power actions.
    pub fn clear_power_action_hook(&mut self) {
        self.power_action_hook = None;
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Eased progress `0..=1` of the lock/unlock effect and whether it is locking.
    fn lock_fx_progress(&self) -> Option<(f32, bool)> {
        let (start, locking) = self.lock_fx?;
        let t = (start.elapsed().as_secs_f32() / LOCK_FX_DURATION.as_secs_f32()).min(1.0);
        Some((1.0 - (1.0 - t).powi(3), locking))
    }

    /// While the screen locks, the desktop stays drawn under the incoming lock screen.
    pub fn is_lock_fx_entering(&self) -> bool {
        self.lock_fx_progress().is_some_and(|(_, locking)| locking)
    }

    /// The lock screen layer over the desktop during the effect: fading in with a slight zoom
    /// while locking, out while unlocking.
    pub fn render_lock_fx_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let (e, locking) = self.lock_fx_progress()?;
        if !self.is_panel_output(output, primary_name) {
            return None;
        }
        let (alpha, zoom) = if locking { (e, 1.04 - 0.04 * e as f64) } else { (1.0 - e, 1.0 + 0.04 * e as f64) };
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.lock_backing.as_ref()?.render_element_transformed(renderer, scale, Point::from((0, 0)), zoom, alpha)
    }

    pub fn lock_screen(&self) -> Option<&LockScreenLayer> {
        self.lock_screen.as_ref()
    }

    pub fn lock_screen_mut(&mut self) -> Option<&mut LockScreenLayer> {
        self.lock_screen.as_mut()
    }

    pub fn power_menu(&self) -> Option<&PowerMenuLayer> {
        self.power_menu.as_ref()
    }

    pub fn is_power_menu_open(&self) -> bool {
        self.power_menu
            .as_ref()
            .is_some_and(PowerMenuLayer::is_open)
            && !self.power_closing
    }

    pub fn is_power_menu_visible(&self) -> bool {
        self.power_menu
            .as_ref()
            .is_some_and(PowerMenuLayer::is_open)
    }

    pub fn screenshot_ui(&self) -> Option<&ScreenshotLayer> {
        self.screenshot_ui.as_ref()
    }

    pub fn screenshot_ui_mut(&mut self) -> Option<&mut ScreenshotLayer> {
        self.screenshot_ui.as_mut()
    }

    pub fn is_screenshot_ui_open(&self) -> bool {
        self.screenshot_ui
            .as_ref()
            .is_some_and(ScreenshotLayer::is_open)
            && !self.screenshot_closing
    }

    pub fn is_screenshot_ui_visible(&self) -> bool {
        self.screenshot_ui
            .as_ref()
            .is_some_and(ScreenshotLayer::is_open)
    }

    pub fn is_screenshot_dragging(&self) -> bool {
        self.is_screenshot_ui_open()
            && self
                .screenshot_ui
                .as_ref()
                .is_some_and(ScreenshotLayer::is_dragging_region)
    }

    pub fn is_screenshot_flash_active(&self) -> bool {
        self.screenshot_flash_anim
            .is_some_and(|t| !t.is_finished())
    }

    pub fn clipboard_has_png(&self) -> bool {
        self.clipboard_mimes.iter().any(|m| m == "image/png")
    }

    pub fn is_context_menu_open(&self) -> bool {
        self.context_menu
            .as_ref()
            .is_some_and(ContextMenuLayer::is_open)
    }

    pub fn is_control_center_open(&self) -> bool {
        self.control_center
            .as_ref()
            .is_some_and(ControlCenterLayer::is_open)
            && !self.control_closing
    }

    pub fn is_control_center_visible(&self) -> bool {
        self.control_center
            .as_ref()
            .is_some_and(ControlCenterLayer::is_open)
    }

    pub fn is_calendar_open(&self) -> bool {
        self.calendar
            .as_ref()
            .is_some_and(CalendarLayer::is_open)
            && !self.calendar_closing
    }

    pub fn is_calendar_visible(&self) -> bool {
        self.calendar
            .as_ref()
            .is_some_and(CalendarLayer::is_open)
    }

    pub fn is_osd_visible(&self) -> bool {
        self.osd.as_ref().is_some_and(OsdLayer::is_visible)
    }

    pub fn has_visible_banners(&self) -> bool {
        self.banner
            .as_ref()
            .is_some_and(BannerLayer::has_visible)
    }

    pub fn control_center(&self) -> Option<&ControlCenterLayer> {
        self.control_center.as_ref()
    }

    pub fn calendar(&self) -> Option<&CalendarLayer> {
        self.calendar.as_ref()
    }

    pub fn system_status(&self) -> &SystemStatus {
        &self.system_status
    }

    pub fn notification_history(&self) -> &NotificationHistory {
        &self.notify_history
    }

    pub fn banner_queue(&self) -> &BannerQueue {
        &self.banner_queue
    }

    pub fn is_desktop_dragging(&self) -> bool {
        self.desktop.as_ref().is_some_and(DesktopLayer::is_dragging)
    }

    pub fn is_desktop_dragging_icons(&self) -> bool {
        self.desktop
            .as_ref()
            .is_some_and(DesktopLayer::is_dragging_icons)
    }

    pub fn has_dock_drop_slot(&self) -> bool {
        self.dock.as_ref().is_some_and(DockLayer::has_drop_slot)
    }

    pub fn overview(&self) -> Option<&OverviewLayer> {
        self.overview.as_ref()
    }

    pub fn overview_mut(&mut self) -> Option<&mut OverviewLayer> {
        self.overview.as_mut()
    }

    pub fn switcher(&self) -> Option<&WindowSwitcherLayer> {
        self.switcher.as_ref()
    }

    pub fn switcher_mut(&mut self) -> Option<&mut WindowSwitcherLayer> {
        self.switcher.as_mut()
    }

    pub fn is_overview_open(&self) -> bool {
        self.overview_open
    }

    pub fn is_overview_visible(&self) -> bool {
        self.overview_open || self.overview_gesture_active || self.overview_spring.value() > 0.002
    }

    pub fn is_overview_visible_on(&self, output: &Output, primary_name: Option<&str>) -> bool {
        !self.installer_mode && self.is_panel_output(output, primary_name) && self.is_overview_visible()
    }

    pub fn overview_progress(&self) -> f32 {
        self.overview_spring.value().clamp(0.0, 1.0) as f32
    }

    pub fn overview_apps_progress(&self) -> f32 {
        self.overview_apps_spring.value().clamp(0.0, 1.0) as f32
    }

    pub fn overview_stage(&self) -> OverviewStage {
        if !self.overview_open {
            OverviewStage::Desktop
        } else if self.overview.as_ref().is_some_and(|o| o.mode() == 1)
            || self.overview_apps_spring.target() >= 0.5
        {
            OverviewStage::AppGrid
        } else {
            OverviewStage::Overview
        }
    }

    pub fn overview_shows_windows(&self) -> bool {
        self.overview_apps_progress() < 0.999
    }

    pub fn overview_window_rect(&self, window_id: u64) -> Option<OverviewRect> {
        self.overview
            .as_ref()
            .and_then(|o| o.window_rect_for(window_id))
    }

    /// Global logical rectangle and dock edge of the dock icon for `(window_id, app_id)`.
    /// Falls back to a centered icon rectangle on the configured dock edge when no dock item matches.
    pub fn dock_icon_rect_for_window(
        &self,
        window_id: u64,
        app_id: &str,
        fallback_output_geo: Rectangle<i32, Logical>,
        settings: &favor_config::Settings,
    ) -> (Rectangle<f64, Logical>, DockPosition) {
        if let Some(dock) = self.dock() {
            let pos = dock.position();
            if let Some(local) = dock.icon_rect_for_window(window_id, app_id) {
                let out_loc = self.last_output_geo.loc;
                let slide = self.dock_slide_offset();
                let rect = Rectangle::new(
                    Point::from((
                        out_loc.x as f64 + slide.x as f64 + f64::from(local.x),
                        out_loc.y as f64 + slide.y as f64 + f64::from(local.y),
                    )),
                    Size::from((f64::from(local.w).max(1.0), f64::from(local.h).max(1.0))),
                );
                return (rect, pos);
            }
        }
        let edge = settings.dock.position;
        let icon_size = settings.dock.icon_size;
        (
            crate::wm::fallback_dock_icon_rect(fallback_output_geo, edge, icon_size),
            edge,
        )
    }

    pub fn overview_drag_visual(&self) -> Option<OverviewDragVisual> {
        self.overview
            .as_ref()
            .and_then(OverviewLayer::active_drag_visual)
    }

    pub fn is_overview_dragging(&self) -> bool {
        self.overview_open
            && self
                .overview
                .as_ref()
                .is_some_and(OverviewLayer::is_dragging)
    }

    pub fn is_overview_app_dragging(&self) -> bool {
        self.overview_open
            && self
                .overview
                .as_ref()
                .is_some_and(OverviewLayer::is_app_dragging)
    }

    pub fn is_switcher_open(&self) -> bool {
        self.switcher
            .as_ref()
            .is_some_and(WindowSwitcherLayer::is_open)
    }

    pub fn needs_thumbnail_capture(&self) -> bool {
        (self.overview_open && self.overview_thumbs_dirty)
            || (self.is_switcher_open() && self.switcher_thumbs_dirty)
            || (self.is_dock_preview_visible() && self.dock_preview_thumbs_dirty)
            || (self.is_screenshot_ui_open() && self.screenshot_thumbs_dirty)
            || !self.pending_minimized_captures.is_empty()
    }

    pub fn set_clipboard_mimes(&mut self, mimes: Vec<String>) {
        self.clipboard_mimes = mimes;
    }

    pub fn set_shell_modifiers(&mut self, mods: smithay::input::keyboard::ModifiersState) {
        self.shell_modifiers = mods;
    }

    pub fn shell_modifiers(&self) -> smithay::input::keyboard::ModifiersState {
        self.shell_modifiers
    }

    pub fn can_paste_files(&self) -> bool {
        self.clipboard_mimes
            .iter()
            .any(|m| m == MIME_GNOME_COPIED_FILES || m == MIME_URI_LIST)
            || self
                .desktop
                .as_ref()
                .is_some_and(DesktopLayer::has_internal_clipboard)
    }

    pub fn has_active_animations(&self) -> bool {
        !self.dock_hide_spring.is_settled()
            || (!self.overview_gesture_active && !self.overview_spring.is_settled())
            || (!self.overview_gesture_active && !self.overview_apps_spring.is_settled())
            || self.control_anim.is_some_and(|t| !t.is_finished())
            || self.calendar_anim.is_some_and(|t| !t.is_finished())
            || self.dock_preview_anim.is_some_and(|t| !t.is_finished())
            || self.peek_tween.is_some_and(|t| !t.is_finished())
            || self.power_anim.is_some_and(|t| !t.is_finished())
            || self.screenshot_anim.is_some_and(|t| !t.is_finished())
            || self.screenshot_flash_anim.is_some_and(|t| !t.is_finished())
            || self.accent_tween.is_some_and(|t| !t.is_finished())
            || self.hot_corner.is_animating(self.theme_animations)
            || (self.locked
                && self
                    .lock_screen
                    .as_ref()
                    .is_some_and(LockScreenLayer::has_active_animations))
            || (self.is_power_menu_visible()
                && self
                    .power_menu
                    .as_ref()
                    .is_some_and(PowerMenuLayer::has_active_animations))
            || (self.is_screenshot_ui_visible()
                && self
                    .screenshot_ui
                    .as_ref()
                    .is_some_and(ScreenshotLayer::has_active_animations))
            || self
                .top_bar
                .as_ref()
                .is_some_and(TopBarLayer::has_active_animations)
            || self
                .desktop
                .as_ref()
                .is_some_and(DesktopLayer::has_active_animations)
            || self
                .dock
                .as_ref()
                .is_some_and(DockLayer::has_active_animations)
            || (self.is_dock_preview_visible()
                && self
                    .dock_preview
                    .as_ref()
                    .is_some_and(DockPreviewLayer::has_active_animations))
            || self
                .context_menu
                .as_ref()
                .is_some_and(ContextMenuLayer::has_active_animations)
            || (self.is_control_center_visible()
                && self
                    .control_center
                    .as_ref()
                    .is_some_and(ControlCenterLayer::has_active_animations))
            || (self.is_calendar_visible()
                && self
                    .calendar
                    .as_ref()
                    .is_some_and(CalendarLayer::has_active_animations))
            || (self.is_osd_visible()
                && self
                    .osd
                    .as_ref()
                    .is_some_and(OsdLayer::has_active_animations))
            || (self.has_visible_banners()
                && self
                    .banner
                    .as_ref()
                    .is_some_and(BannerLayer::has_active_animations))
            || (self.is_overview_visible()
                && self
                    .overview
                    .as_ref()
                    .is_some_and(OverviewLayer::has_active_animations))
            || (self.is_switcher_open()
                && self
                    .switcher
                    .as_ref()
                    .is_some_and(WindowSwitcherLayer::has_active_animations))
    }

    pub fn needs_redraw(&self) -> bool {
        self.top_bar.as_ref().is_some_and(TopBarLayer::needs_redraw)
            || self.desktop.as_ref().is_some_and(DesktopLayer::needs_redraw)
            || self.dock.as_ref().is_some_and(DockLayer::needs_redraw)
            || (self.is_dock_preview_visible()
                && self
                    .dock_preview
                    .as_ref()
                    .is_some_and(DockPreviewLayer::needs_redraw))
            || self
                .context_menu
                .as_ref()
                .is_some_and(ContextMenuLayer::needs_redraw)
            || (self.is_control_center_visible()
                && self
                    .control_center
                    .as_ref()
                    .is_some_and(ControlCenterLayer::needs_redraw))
            || (self.is_calendar_visible()
                && self
                    .calendar
                    .as_ref()
                    .is_some_and(CalendarLayer::needs_redraw))
            || (self.is_osd_visible()
                && self.osd.as_ref().is_some_and(OsdLayer::needs_redraw))
            || (self.has_visible_banners()
                && self
                    .banner
                    .as_ref()
                    .is_some_and(BannerLayer::needs_redraw))
            || (self.is_overview_visible()
                && self
                    .overview
                    .as_ref()
                    .is_some_and(OverviewLayer::needs_redraw))
            || (self.is_switcher_open()
                && self
                    .switcher
                    .as_ref()
                    .is_some_and(WindowSwitcherLayer::needs_redraw))
            || (self.locked
                && self
                    .lock_screen
                    .as_ref()
                    .is_some_and(LockScreenLayer::needs_redraw))
            || (self.is_power_menu_visible()
                && self
                    .power_menu
                    .as_ref()
                    .is_some_and(PowerMenuLayer::needs_redraw))
            || (self.is_screenshot_ui_visible()
                && self
                    .screenshot_ui
                    .as_ref()
                    .is_some_and(ScreenshotLayer::needs_redraw))
    }

    /// Single shared method applying `ShellTheme` across every initialized built-in shell layer.
    pub fn apply_theme_to_all_layers(&mut self, theme: favor_shell::ShellTheme) -> bool {
        let mut changed = false;
        if let Some(bar) = self.top_bar.as_mut() {
            changed |= bar.apply_theme(theme);
        }
        if let Some(desk) = self.desktop.as_mut() {
            changed |= desk.apply_theme(theme);
        }
        if let Some(dock) = self.dock.as_mut() {
            changed |= dock.apply_theme(theme);
        }
        if let Some(dp) = self.dock_preview.as_mut() {
            changed |= dp.apply_theme(theme);
        }
        if let Some(menu) = self.context_menu.as_mut() {
            changed |= menu.apply_theme(theme);
        }
        if let Some(ov) = self.overview.as_mut() {
            changed |= ov.apply_theme(theme);
        }
        if let Some(sw) = self.switcher.as_mut() {
            changed |= sw.apply_theme(theme);
        }
        if let Some(cc) = self.control_center.as_mut() {
            changed |= cc.apply_theme(theme);
        }
        if let Some(cal) = self.calendar.as_mut() {
            changed |= cal.apply_theme(theme);
        }
        if let Some(osd) = self.osd.as_mut() {
            changed |= osd.apply_theme(theme);
        }
        if let Some(bn) = self.banner.as_mut() {
            changed |= bn.apply_theme(theme);
        }
        if let Some(ls) = self.lock_screen.as_mut() {
            changed |= ls.apply_theme(theme);
        }
        if let Some(pm) = self.power_menu.as_mut() {
            changed |= pm.apply_theme(theme);
        }
        if let Some(ss) = self.screenshot_ui.as_mut() {
            changed |= ss.apply_theme(theme);
        }
        changed
    }

    /// Synchronises theme & accent across all shell layers from `settings`, starting a smooth
    /// 200 ms RGB transition when `accent` changes live with animations enabled.
    pub fn sync_theme_from_settings(
        &mut self,
        settings: &favor_config::Settings,
        now: Duration,
    ) -> bool {
        let target = favor_shell::accent_rgb(settings.appearance.accent);
        self.theme_dark = settings.appearance.dark;
        self.theme_animations = settings.appearance.animations;
        self.theme_high_contrast = settings.accessibility.high_contrast;
        self.theme_large_text = settings.accessibility.large_text;
        self.theme_glass = settings.appearance.effective_window_transparency();

        if !self.accent_initialized {
            self.accent_initialized = true;
            self.accent_from = target;
            self.accent_to = target;
            self.accent_current = target;
            self.accent_tween = None;
        } else if target != self.accent_to {
            if settings.appearance.animations {
                self.accent_from = self.accent_current;
                self.accent_to = target;
                self.accent_tween = Some(Tween::new(
                    now,
                    ACCENT_TRANSITION_DURATION,
                    0.0,
                    1.0,
                    Easing::EaseInOutCubic,
                ));
            } else {
                self.accent_from = target;
                self.accent_to = target;
                self.accent_current = target;
                self.accent_tween = None;
            }
        } else if !settings.appearance.animations && self.accent_tween.is_some() {
            self.accent_from = self.accent_to;
            self.accent_current = self.accent_to;
            self.accent_tween = None;
        }

        let spec = favor_shell::ShellTheme {
            dark: self.theme_dark,
            accent_rgb: self.accent_current,
            animations: self.theme_animations,
            high_contrast: self.theme_high_contrast,
            large_text: self.theme_large_text,
            glass: self.theme_glass,
        };
        self.apply_theme_to_all_layers(spec)
    }

    /// Advances the 200 ms accent colour tween at `now` and pushes the interpolated colour to
    /// every shell layer through the single shared `apply_theme_to_all_layers` helper.
    pub fn tick_accent_transition(&mut self, now: Duration) -> bool {
        let Some(mut tween) = self.accent_tween else {
            return false;
        };
        let mut progressed = tween.advance(now);
        let finished = tween.is_finished();
        if finished {
            self.accent_current = self.accent_to;
            self.accent_from = self.accent_to;
            self.accent_tween = None;
            progressed = true;
        } else {
            let k = tween.value().clamp(0.0, 1.0) as f32;
            self.accent_current = favor_shell::lerp_rgb_u8(self.accent_from, self.accent_to, k);
            self.accent_tween = Some(tween);
        }
        let spec = favor_shell::ShellTheme {
            dark: self.theme_dark,
            accent_rgb: self.accent_current,
            animations: self.theme_animations,
            high_contrast: self.theme_high_contrast,
            large_text: self.theme_large_text,
            glass: self.theme_glass,
        };
        progressed |= self.apply_theme_to_all_layers(spec);
        progressed
    }

    /// Current interpolated shell accent RGB `[r, g, b]`.
    pub fn current_accent_rgb(&self) -> [u8; 3] {
        self.accent_current
    }

    /// True if the hot-corner glow or activation flash is currently visible on `output`.
    pub fn is_hot_corner_fx_visible(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        animations_enabled: bool,
    ) -> bool {
        !self.installer_mode
            && self.is_panel_output(output, primary_name)
            && self.hot_corner.is_visible(animations_enabled)
    }

    /// Samples shader parameters for the hot-corner glow/flash on the primary output.
    pub fn hot_corner_fx_sample(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        output_size: Size<i32, Logical>,
        animations_enabled: bool,
    ) -> Option<(&Id, crate::hot_corner_fx::HotCornerFxSample)> {
        if self.installer_mode || !self.is_panel_output(output, primary_name) {
            return None;
        }
        let sample = self.hot_corner.sample(output_size, animations_enabled)?;
        Some((self.hot_corner.element_id(), sample))
    }

    /// Returns `true` if `output` hosts the built-in shell layers.
    pub fn is_panel_output(&self, output: &Output, primary_name: Option<&str>) -> bool {
        if !self.enabled {
            return false;
        }
        match primary_name {
            Some(name) => output.name() == name,
            None => self
                .output_name
                .as_deref()
                .map(|n| n == output.name())
                .unwrap_or(true),
        }
    }

    /// Computes the current logical slide offset of the dock from `dock_hide_spring`.
    fn dock_slide_offset(&self) -> Point<i32, Logical> {
        let Some(dock) = self.dock.as_ref() else {
            return Point::from((0, 0));
        };
        let t = self.dock_hide_spring.value().clamp(0.0, 1.0);
        if t < 0.001 {
            return Point::from((0, 0));
        }
        let rect = dock.window_rect();
        match dock.position() {
            DockPosition::Bottom => Point::from((0, ((rect.h as f64 + 16.0) * t).round() as i32)),
            DockPosition::Left => Point::from((-((rect.w as f64 + 16.0) * t).round() as i32, 0)),
            DockPosition::Right => Point::from((((rect.w as f64 + 16.0) * t).round() as i32, 0)),
        }
    }

    fn dock_fully_hidden(&self) -> bool {
        self.dock_hide_spring.value() >= 0.995 && self.dock_hidden_target
    }

    /// Prepares (and if dirty, renders) all built-in Slint layers BEFORE binding the compositor
    /// output framebuffer so EGL context switches never disturb an active backend bind.
    pub fn prepare_render<R: FavorRenderer>(
        &mut self,
        params: &ShellRenderParams<'_>,
        renderer: &mut R,
    ) -> bool {
        let ShellRenderParams {
            output,
            output_geo,
            primary_name,
            favor_root,
            settings,
            active_ws,
            ws_count,
            ws_slide_dx,
            active_app,
            layout_short,
            windows,
            now,
        } = *params;
        if !self.is_panel_output(output, primary_name) {
            return false;
        }

        let logical_w = output_geo.size.w.max(1) as u32;
        let logical_h = output_geo.size.h.max(1) as u32;
        let scale = output.current_scale().fractional_scale() as f32;
        self.output_name = Some(output.name());
        self.last_output_geo = output_geo;
        self.last_scale = scale;

        let mut just_created = false;
        let need_recreate = [
            &self.top_bar_backing,
            &self.desktop_backing,
            &self.dock_backing,
            &self.dock_preview_backing,
            &self.menu_backing,
            &self.control_backing,
            &self.calendar_backing,
            &self.osd_backing,
            &self.banner_backing,
            &self.overview_backing,
            &self.switcher_backing,
            &self.lock_backing,
            &self.power_backing,
            &self.screenshot_backing,
        ]
        .iter()
        .any(|b| {
            b.as_ref()
                .is_some_and(|bk| !bk.matches_gles_context(renderer.as_gles_renderer_mut()))
        });
        if need_recreate {
            self.top_bar = None;
            self.top_bar_backing = None;
            self.desktop = None;
            self.desktop_backing = None;
            self.dock = None;
            self.dock_backing = None;
            self.dock_preview = None;
            self.dock_preview_backing = None;
            self.context_menu = None;
            self.menu_backing = None;
            self.control_center = None;
            self.control_backing = None;
            self.calendar = None;
            self.calendar_backing = None;
            self.osd = None;
            self.osd_backing = None;
            self.banner = None;
            self.banner_backing = None;
            self.overview = None;
            self.overview_backing = None;
            self.switcher = None;
            self.switcher_backing = None;
            self.lock_screen = None;
            self.lock_backing = None;
            self.power_menu = None;
            self.power_backing = None;
            self.screenshot_ui = None;
            self.screenshot_backing = None;
        }

        // In installer mode, keep TopBar/Desktop/Dock/Overview/Popovers uninitialized and hidden;
        // only maintain OSD and PowerMenu for hardware keys.
        if self.installer_mode {
            if self.osd.is_none() {
                self.init_osd(logical_w, logical_h, scale, settings, renderer);
            }
            if self.power_menu.is_none() {
                self.init_power_menu(logical_w, logical_h, scale, settings, renderer);
            }
            let osd_resized = self
                .osd
                .as_mut()
                .is_some_and(|o| o.resize_output(logical_w, logical_h, scale));
            let power_resized = self
                .power_menu
                .as_mut()
                .is_some_and(|pm| pm.resize(logical_w, logical_h, scale));
            update_timers_and_animations();
            if let (Some(osd), Some(backing)) = (self.osd.as_mut(), self.osd_backing.as_mut()) {
                if osd.is_visible() {
                    let wr = osd.window_rect();
                    let osd_rect = Rectangle::new(
                        Point::from((wr.x.round() as i32, wr.y.round() as i32)),
                        Size::from((wr.w.ceil().max(1.0) as i32, wr.h.ceil().max(1.0) as i32)),
                    );
                    backing.set_logical_rect(osd_rect);
                    render_layer_backing(osd, backing, renderer, osd_resized, "Osd");
                }
            }
            let desk_rect =
                Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());
            if self.is_power_menu_visible() {
                if let (Some(pm), Some(backing)) =
                    (self.power_menu.as_mut(), self.power_backing.as_mut())
                {
                    backing.set_logical_rect(desk_rect);
                    render_layer_backing(pm, backing, renderer, power_resized, "PowerMenu");
                }
            }
            return false;
        }

        // 1. Lazily initialize TopBar.
        if self.top_bar.is_none() {
            just_created |= self.init_top_bar(
                output,
                logical_w,
                scale,
                settings,
                active_ws,
                ws_count,
                active_app,
                layout_short,
                renderer,
            );
        }
        if !self.accent_initialized {
            self.sync_theme_from_settings(settings, now);
        }

        // 2. Lazily initialize Desktop (greeting + icons).
        if self.desktop.is_none() {
            just_created |=
                self.init_desktop(output, logical_w, logical_h, scale, favor_root, settings, renderer);
        }

        // 3. Lazily initialize Dock.
        if self.dock.is_none() {
            just_created |= self.init_dock(
                output,
                logical_w,
                logical_h,
                scale,
                favor_root,
                settings,
                windows,
                now,
                renderer,
            );
        }

        // 3.5. Lazily initialize DockPreview popover layer.
        if self.dock_preview.is_none() {
            self.init_dock_preview(logical_w, logical_h, scale, favor_root, settings, renderer);
        }

        // 4. Lazily initialize shared ContextMenu.
        if self.context_menu.is_none() {
            self.init_context_menu(scale, settings, renderer);
        }

        // 5. Lazily initialize Overview layer.
        if self.overview.is_none() {
            self.init_overview(output, logical_w, logical_h, scale, favor_root, settings, renderer);
        }

        // 6. Lazily initialize Alt+Tab WindowSwitcher layer.
        if self.switcher.is_none() {
            self.init_switcher(logical_w, logical_h, scale, settings, renderer);
        }

        // 7. Lazily initialize ControlCenter, CalendarPopover, Osd, and Banner layers.
        if self.control_center.is_none() {
            self.init_control_center(logical_w, logical_h, scale, settings, renderer);
        }
        if self.calendar.is_none() {
            self.init_calendar(logical_w, logical_h, scale, favor_root, settings, renderer);
        }
        if self.osd.is_none() {
            self.init_osd(logical_w, logical_h, scale, settings, renderer);
        }
        if self.banner.is_none() {
            self.init_banner(logical_w, logical_h, scale, favor_root, settings, renderer);
        }

        // 8. Lazily initialize LockScreen and PowerMenu layers.
        if self.lock_screen.is_none() {
            self.init_lock_screen(
                logical_w,
                logical_h,
                scale,
                favor_root,
                settings,
                layout_short,
                now,
                renderer,
            );
        }
        if self.power_menu.is_none() {
            self.init_power_menu(logical_w, logical_h, scale, settings, renderer);
        }
        if self.screenshot_ui.is_none() {
            self.init_screenshot_ui(logical_w, logical_h, scale, favor_root, settings, renderer);
        }

        // Keep desktop icon insets in sync with dock exclusive zone.
        if let Some(desktop) = self.desktop.as_mut() {
            let insets = dock_desktop_insets(settings);
            desktop.set_dock_insets(insets);
        }

        // Update dynamic state & resize layers before rendering.
        let top_resized = self
            .top_bar
            .as_mut()
            .is_some_and(|bar| {
                let r = bar.resize(logical_w, scale);
                bar.update_wm_state(active_ws, ws_count, active_app, layout_short);
                r
            });
        let desktop_resized = self
            .desktop
            .as_mut()
            .is_some_and(|desk| desk.resize(logical_w, logical_h, scale));
        let dock_resized = self.dock.as_mut().is_some_and(|dock| {
            let r = dock.resize_output(logical_w, logical_h, scale);
            dock.sync_windows(windows, now);
            r
        });
        let dock_preview_resized = self
            .dock_preview
            .as_mut()
            .is_some_and(|dp| dp.resize_output(logical_w, logical_h, scale));
        let overview_resized = self
            .overview
            .as_mut()
            .is_some_and(|ov| ov.resize(logical_w, logical_h, scale));
        let switcher_resized = self
            .switcher
            .as_mut()
            .is_some_and(|sw| sw.resize_output(logical_w, logical_h, scale));
        let control_resized = self
            .control_center
            .as_mut()
            .is_some_and(|cc| cc.resize_output(logical_w, logical_h, scale));
        let calendar_resized = self
            .calendar
            .as_mut()
            .is_some_and(|cal| cal.resize_output(logical_w, logical_h, scale));
        let osd_resized = self
            .osd
            .as_mut()
            .is_some_and(|o| o.resize_output(logical_w, logical_h, scale));
        let banner_resized = self
            .banner
            .as_mut()
            .is_some_and(|b| b.resize_output(logical_w, logical_h, scale));
        let lock_resized = self
            .lock_screen
            .as_mut()
            .is_some_and(|ls| ls.resize(logical_w, logical_h, scale));
        let power_resized = self
            .power_menu
            .as_mut()
            .is_some_and(|pm| pm.resize(logical_w, logical_h, scale));
        let screenshot_resized = self
            .screenshot_ui
            .as_mut()
            .is_some_and(|ss| ss.resize(logical_w, logical_h, scale));

        // Update Overview backdrop scrim buffer if output size or progress changed.
        if self.is_overview_visible() {
            let p = self.overview_progress();
            let ap = self.overview_apps_progress();
            let reveal_target = if self.overview.as_ref().is_some_and(OverviewLayer::drag_reveals_desktop) { 0.2 } else { 1.0 };
            self.overview_reveal += (reveal_target - self.overview_reveal) * 0.3;
            if (self.overview_reveal - reveal_target).abs() < 0.01 {
                self.overview_reveal = reveal_target;
            }
            let alpha = (0.72 * p * self.overview_reveal).clamp(0.0, 1.0);
            let key = (logical_w as i32, logical_h as i32, (alpha * 1000.0).round() as u32);
            if self.overview_scrim_key != key {
                self.overview_scrim_key = key;
                self.overview_scrim.update(
                    (logical_w as i32, logical_h as i32),
                    [0.008 * alpha, 0.016 * alpha, 0.039 * alpha, alpha],
                );
            }
            if let Some(ov) = self.overview.as_mut() {
                ov.set_progress(p);
                ov.set_apps_progress(ap);
                ov.set_workspace_offset(ws_slide_dx as f32);
            }
        }

        update_timers_and_animations();

        // Render TopBar if dirty.
        let top_rect = Rectangle::new((0, 0).into(), (logical_w as i32, BUILTIN_TOP_BAR_HEIGHT).into());
        if let (Some(bar), Some(backing)) = (self.top_bar.as_mut(), self.top_bar_backing.as_mut()) {
            backing.set_logical_rect(top_rect);
            render_layer_backing(bar, backing, renderer, top_resized, "TopBar");
        }

        // Render Desktop if dirty.
        let desk_rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());
        if let (Some(desk), Some(backing)) = (self.desktop.as_mut(), self.desktop_backing.as_mut())
        {
            backing.set_logical_rect(desk_rect);
            render_layer_backing(desk, backing, renderer, desktop_resized, "Desktop");
        }

        // Render Dock if dirty.
        if let (Some(dock), Some(backing)) = (self.dock.as_mut(), self.dock_backing.as_mut()) {
            backing.set_logical_rect(dock_logical_rect(dock));
            render_layer_backing(dock, backing, renderer, dock_resized, "Dock");
        }

        // Render DockPreview if open/animating and dirty.
        if let (Some(dp), Some(backing)) =
            (self.dock_preview.as_mut(), self.dock_preview_backing.as_mut())
        {
            if dp.is_open() {
                backing.set_logical_rect(rectf_to_logical(dp.window_rect()));
                render_layer_backing(dp, backing, renderer, dock_preview_resized, "DockPreview");
            }
        }

        // Render ContextMenu if open and dirty.
        if let (Some(menu), Some(backing)) = (self.context_menu.as_mut(), self.menu_backing.as_mut())
        {
            if menu.is_open() {
                let wr = menu.window_rect();
                let menu_rect = Rectangle::new(
                    Point::from((wr.x.round() as i32, wr.y.round() as i32)),
                    Size::from((wr.w.ceil().max(1.0) as i32, wr.h.ceil().max(1.0) as i32)),
                );
                backing.set_logical_rect(menu_rect);
                render_layer_backing(menu, backing, renderer, false, "ContextMenu");
            }
        }

        // Render Overview if visible and dirty.
        if self.is_overview_visible() {
            if let (Some(ov), Some(backing)) =
                (self.overview.as_mut(), self.overview_backing.as_mut())
            {
                backing.set_logical_rect(desk_rect);
                render_layer_backing(ov, backing, renderer, overview_resized, "Overview");
            }
        }

        // Render Alt+Tab WindowSwitcher if open and dirty.
        if let (Some(sw), Some(backing)) = (self.switcher.as_mut(), self.switcher_backing.as_mut())
        {
            if sw.is_open() {
                let wr = sw.window_rect();
                let sw_rect = Rectangle::new(
                    Point::from((wr.x.round() as i32, wr.y.round() as i32)),
                    Size::from((wr.w.ceil().max(1.0) as i32, wr.h.ceil().max(1.0) as i32)),
                );
                backing.set_logical_rect(sw_rect);
                render_layer_backing(sw, backing, renderer, switcher_resized, "WindowSwitcher");
            }
        }

        // Render ControlCenter if open/animating and dirty.
        if let (Some(cc), Some(backing)) =
            (self.control_center.as_mut(), self.control_backing.as_mut())
        {
            if cc.is_open() {
                let resized = control_resized || cc.sync_content_size();
                render_layer_backing(cc, backing, renderer, resized, "ControlCenter");
                // Slint creates conditional rows on the first draw: if that changed the
                // height, render again at the new size (re-imports the new texture).
                if cc.sync_content_size() {
                    render_layer_backing(cc, backing, renderer, true, "ControlCenter");
                }
                backing.set_logical_rect(rectf_to_logical(cc.window_rect()));
            }
        }

        // Render CalendarPopover if open/animating and dirty.
        if let (Some(cal), Some(backing)) = (self.calendar.as_mut(), self.calendar_backing.as_mut())
        {
            if cal.is_open() {
                let resized = calendar_resized || cal.sync_content_size();
                render_layer_backing(cal, backing, renderer, resized, "CalendarPopover");
                // Slint creates conditional rows on the first draw: if that changed the
                // height, render again at the new size (re-imports the new texture).
                if cal.sync_content_size() {
                    render_layer_backing(cal, backing, renderer, true, "CalendarPopover");
                }
                backing.set_logical_rect(rectf_to_logical(cal.window_rect()));
            }
        }

        // Render OSD if visible and dirty.
        if let (Some(osd), Some(backing)) = (self.osd.as_mut(), self.osd_backing.as_mut()) {
            if osd.is_visible() {
                let wr = osd.window_rect();
                let osd_rect = Rectangle::new(
                    Point::from((wr.x.round() as i32, wr.y.round() as i32)),
                    Size::from((wr.w.ceil().max(1.0) as i32, wr.h.ceil().max(1.0) as i32)),
                );
                backing.set_logical_rect(osd_rect);
                render_layer_backing(osd, backing, renderer, osd_resized, "Osd");
            }
        }

        // Render notification Banner stack if visible and dirty.
        if let (Some(bn), Some(backing)) = (self.banner.as_mut(), self.banner_backing.as_mut()) {
            if bn.has_visible() {
                let resized = banner_resized || bn.sync_content_size();
                render_layer_backing(bn, backing, renderer, resized, "Banner");
                // Slint creates conditional rows on the first draw: if that changed the
                // height, render again at the new size (re-imports the new texture).
                if bn.sync_content_size() {
                    render_layer_backing(bn, backing, renderer, true, "Banner");
                }
                backing.set_logical_rect(rectf_to_logical(bn.window_rect()));
            }
        }

        // Render LockScreen if locked and dirty.
        if self.locked {
            if let (Some(ls), Some(backing)) =
                (self.lock_screen.as_mut(), self.lock_backing.as_mut())
            {
                backing.set_logical_rect(desk_rect);
                render_layer_backing(ls, backing, renderer, lock_resized, "LockScreen");
            }
        }

        // Render PowerMenu if open/animating and dirty.
        if self.is_power_menu_visible() {
            if let (Some(pm), Some(backing)) =
                (self.power_menu.as_mut(), self.power_backing.as_mut())
            {
                backing.set_logical_rect(desk_rect);
                render_layer_backing(pm, backing, renderer, power_resized, "PowerMenu");
            }
        }

        // Render Screenshot UI overlay if open/animating and dirty.
        if self.is_screenshot_ui_visible() {
            if let (Some(ss), Some(backing)) =
                (self.screenshot_ui.as_mut(), self.screenshot_backing.as_mut())
            {
                backing.set_logical_rect(desk_rect);
                render_layer_backing(ss, backing, renderer, screenshot_resized, "Screenshot");
            }
        }

        // Keep white capture flash buffer updated while animating (~120 ms ease-out).
        if let Some(tween) = self.screenshot_flash_anim {
            let alpha = (tween.value().clamp(0.0, 1.0) as f32) * 0.72;
            let rect = self
                .screenshot_flash_rect
                .unwrap_or_else(|| Rectangle::from_size((logical_w as i32, logical_h as i32).into()));
            let key = (
                rect.size.w.max(1),
                rect.size.h.max(1),
                (alpha * 1000.0).round() as u32,
            );
            if self.screenshot_flash_key != key {
                self.screenshot_flash_key = key;
                self.screenshot_flash_buf
                    .update((rect.size.w.max(1), rect.size.h.max(1)), [alpha, alpha, alpha, alpha]);
            }
        }

        just_created
    }

    #[allow(clippy::too_many_arguments)]
    fn init_top_bar<R: FavorRenderer>(
        &mut self,
        output: &Output,
        logical_w: u32,
        scale: f32,
        settings: &favor_config::Settings,
        active_ws: u32,
        ws_count: u32,
        active_app: &str,
        layout_short: &str,
        renderer: &mut R,
    ) -> bool {
        let rect = Rectangle::new((0, 0).into(), (logical_w as i32, BUILTIN_TOP_BAR_HEIGHT).into());
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = TopBarLayer::new_gl(egl_ctx.display(), egl_ctx, logical_w, scale);
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            match res {
                Ok(mut bar) => {
                    info!(output = %output.name(), width = logical_w, scale, "Initialized built-in Slint TopBar (FemtoVG GPU)");
                    bar.apply_settings(settings);
                    bar.apply_system_status(&self.system_status);
                    bar.set_unread(self.notify_history.unread());
                    bar.set_popover_states(self.is_control_center_open(), self.is_calendar_open());
                    bar.set_recording(self.recording_active_ui, self.recording_elapsed_ui);
                    bar.update_wm_state(active_ws, ws_count, active_app, layout_short);
                    self.top_bar = Some(bar);
                    self.top_bar_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                    return true;
                }
                Err(err) => warn!("Failed to initialize GPU Slint TopBar ({err}), falling back to software"),
            }
        }
        match TopBarLayer::new_software(logical_w, scale) {
            Ok(mut bar) => {
                info!(output = %output.name(), width = logical_w, scale, "Initialized built-in Slint TopBar (Software)");
                bar.apply_settings(settings);
                bar.apply_system_status(&self.system_status);
                bar.set_unread(self.notify_history.unread());
                bar.set_popover_states(self.is_control_center_open(), self.is_calendar_open());
                bar.set_recording(self.recording_active_ui, self.recording_elapsed_ui);
                bar.update_wm_state(active_ws, ws_count, active_app, layout_short);
                let phys = bar.physical_size();
                self.top_bar = Some(bar);
                self.top_bar_backing = Some(LayerBacking::new_software(phys, rect));
                true
            }
            Err(err) => {
                warn!("Failed to initialize software Slint TopBar: {err}");
                false
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn init_desktop<R: FavorRenderer>(
        &mut self,
        output: &Output,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) -> bool {
        let rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = DesktopLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    logical_w,
                    logical_h,
                    scale,
                    favor_root,
                    settings,
                );
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            match res {
                Ok(mut desk) => {
                    info!(output = %output.name(), width = logical_w, height = logical_h, scale, "Initialized built-in Slint Desktop (FemtoVG GPU)");
                    desk.set_dock_insets(dock_desktop_insets(settings));
                    self.desktop = Some(desk);
                    self.desktop_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                    return true;
                }
                Err(err) => warn!("Failed to initialize GPU Slint Desktop ({err}), falling back to software"),
            }
        }
        match DesktopLayer::new_software(logical_w, logical_h, scale, favor_root, settings) {
            Ok(mut desk) => {
                info!(output = %output.name(), width = logical_w, height = logical_h, scale, "Initialized built-in Slint Desktop (Software)");
                desk.set_dock_insets(dock_desktop_insets(settings));
                let phys = desk.physical_size();
                self.desktop = Some(desk);
                self.desktop_backing = Some(LayerBacking::new_software(phys, rect));
                true
            }
            Err(err) => {
                warn!("Failed to initialize software Slint Desktop: {err}");
                false
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn init_dock<R: FavorRenderer>(
        &mut self,
        output: &Output,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &favor_config::Settings,
        windows: &[WindowSummary],
        now: Duration,
        renderer: &mut R,
    ) -> bool {
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = DockLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    logical_w,
                    logical_h,
                    scale,
                    favor_root,
                    settings,
                );
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            match res {
                Ok(mut dock) => {
                    info!(output = %output.name(), width = logical_w, height = logical_h, scale, "Initialized built-in Slint Dock (FemtoVG GPU)");
                    dock.sync_windows(windows, now);
                    let rect = dock_logical_rect(&dock);
                    self.dock = Some(dock);
                    self.dock_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                    return true;
                }
                Err(err) => warn!("Failed to initialize GPU Slint Dock ({err}), falling back to software"),
            }
        }
        match DockLayer::new_software(logical_w, logical_h, scale, favor_root, settings) {
            Ok(mut dock) => {
                info!(output = %output.name(), width = logical_w, height = logical_h, scale, "Initialized built-in Slint Dock (Software)");
                dock.sync_windows(windows, now);
                let rect = dock_logical_rect(&dock);
                let phys = dock.physical_size();
                self.dock = Some(dock);
                self.dock_backing = Some(LayerBacking::new_software(phys, rect));
                true
            }
            Err(err) => {
                warn!("Failed to initialize software Slint Dock: {err}");
                false
            }
        }
    }

    fn init_dock_preview<R: FavorRenderer>(
        &mut self,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = DockPreviewLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    output_w,
                    output_h,
                    scale,
                    favor_root,
                    settings,
                );
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(dp) = res {
                let rect = rectf_to_logical(dp.window_rect());
                self.dock_preview = Some(dp);
                self.dock_preview_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                return;
            }
        }
        if let Ok(dp) =
            DockPreviewLayer::new_software(output_w, output_h, scale, favor_root, settings)
        {
            let phys = dp.physical_size();
            let rect = rectf_to_logical(dp.window_rect());
            self.dock_preview = Some(dp);
            self.dock_preview_backing = Some(LayerBacking::new_software(phys, rect));
        }
    }

    fn init_context_menu<R: FavorRenderer>(
        &mut self,
        scale: f32,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        let init_rect = Rectangle::new((0, 0).into(), (288, 254).into());
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = ContextMenuLayer::new_gl(egl_ctx.display(), egl_ctx, scale, settings);
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(menu) = res {
                self.context_menu = Some(menu);
                self.menu_backing = Some(LayerBacking::new_gles(ctx_id, init_rect));
                return;
            }
        }
        if let Ok(menu) = ContextMenuLayer::new_software(scale, settings) {
            let phys = menu.physical_size();
            self.context_menu = Some(menu);
            self.menu_backing = Some(LayerBacking::new_software(phys, init_rect));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn init_overview<R: FavorRenderer>(
        &mut self,
        output: &Output,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        let rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = OverviewLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    logical_w,
                    logical_h,
                    scale,
                    favor_root,
                    settings,
                );
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            match res {
                Ok(ov) => {
                    info!(output = %output.name(), width = logical_w, height = logical_h, scale, "Initialized built-in Slint Overview (FemtoVG GPU)");
                    self.overview = Some(ov);
                    self.overview_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                    return;
                }
                Err(err) => warn!("Failed to initialize GPU Slint Overview ({err}), falling back to software"),
            }
        }
        match OverviewLayer::new_software(logical_w, logical_h, scale, favor_root, settings) {
            Ok(ov) => {
                let phys = ov.physical_size();
                self.overview = Some(ov);
                self.overview_backing = Some(LayerBacking::new_software(phys, rect));
            }
            Err(err) => warn!("Failed to initialize software Slint Overview: {err}"),
        }
    }

    fn init_switcher<R: FavorRenderer>(
        &mut self,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        let init_rect = Rectangle::new((0, 0).into(), (340, 332).into());
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = WindowSwitcherLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    output_w,
                    output_h,
                    scale,
                    settings,
                );
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(sw) = res {
                self.switcher = Some(sw);
                self.switcher_backing = Some(LayerBacking::new_gles(ctx_id, init_rect));
                return;
            }
        }
        if let Ok(sw) = WindowSwitcherLayer::new_software(output_w, output_h, scale, settings) {
            let phys = sw.physical_size();
            self.switcher = Some(sw);
            self.switcher_backing = Some(LayerBacking::new_software(phys, init_rect));
        }
    }

    fn init_control_center<R: FavorRenderer>(
        &mut self,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let mut r = ControlCenterLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    output_w,
                    output_h,
                    scale,
                    settings,
                );
                if let Ok(ref mut cc) = r {
                    cc.apply_system_status(&self.system_status);
                    cc.set_recording(self.recording_active_ui, self.recording_elapsed_ui);
                }
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init/resize.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(cc) = res {
                let rect = rectf_to_logical(cc.window_rect());
                self.control_center = Some(cc);
                self.control_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                return;
            }
        }
        if let Ok(mut cc) = ControlCenterLayer::new_software(output_w, output_h, scale, settings) {
            cc.apply_system_status(&self.system_status);
            cc.set_recording(self.recording_active_ui, self.recording_elapsed_ui);
            let phys = cc.physical_size();
            let rect = rectf_to_logical(cc.window_rect());
            self.control_center = Some(cc);
            self.control_backing = Some(LayerBacking::new_software(phys, rect));
        }
    }

    fn init_calendar<R: FavorRenderer>(
        &mut self,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        let history: Vec<_> = self.notify_history.items().iter().cloned().collect();
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let mut r = CalendarLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    output_w,
                    output_h,
                    scale,
                    favor_root,
                    settings,
                );
                if let Ok(ref mut cal) = r {
                    cal.set_notices(&history);
                }
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init/resize.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(cal) = res {
                let rect = rectf_to_logical(cal.window_rect());
                self.calendar = Some(cal);
                self.calendar_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                return;
            }
        }
        if let Ok(mut cal) =
            CalendarLayer::new_software(output_w, output_h, scale, favor_root, settings)
        {
            cal.set_notices(&history);
            let phys = cal.physical_size();
            let rect = rectf_to_logical(cal.window_rect());
            self.calendar = Some(cal);
            self.calendar_backing = Some(LayerBacking::new_software(phys, rect));
        }
    }

    fn init_osd<R: FavorRenderer>(
        &mut self,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = OsdLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    output_w,
                    output_h,
                    scale,
                    settings,
                );
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(osd) = res {
                let rect = rectf_to_logical(osd.window_rect());
                self.osd = Some(osd);
                self.osd_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                return;
            }
        }
        if let Ok(osd) = OsdLayer::new_software(output_w, output_h, scale, settings) {
            let phys = osd.physical_size();
            let rect = rectf_to_logical(osd.window_rect());
            self.osd = Some(osd);
            self.osd_backing = Some(LayerBacking::new_software(phys, rect));
        }
    }

    fn init_banner<R: FavorRenderer>(
        &mut self,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let mut r = BannerLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    output_w,
                    output_h,
                    scale,
                    favor_root,
                    settings,
                );
                if let Ok(ref mut bn) = r {
                    bn.sync_banners(self.banner_queue.visible());
                }
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init/resize.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(bn) = res {
                let rect = rectf_to_logical(bn.window_rect());
                self.banner = Some(bn);
                self.banner_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                return;
            }
        }
        if let Ok(mut bn) =
            BannerLayer::new_software(output_w, output_h, scale, favor_root, settings)
        {
            bn.sync_banners(self.banner_queue.visible());
            let phys = bn.physical_size();
            let rect = rectf_to_logical(bn.window_rect());
            self.banner = Some(bn);
            self.banner_backing = Some(LayerBacking::new_software(phys, rect));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn init_lock_screen<R: FavorRenderer>(
        &mut self,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &favor_config::Settings,
        layout_short: &str,
        now: Duration,
        renderer: &mut R,
    ) {
        let rect = Rectangle::new((0, 0).into(), (output_w as i32, output_h as i32).into());
        let attach_wakeup = |ls: &mut LockScreenLayer, ping: &Option<Ping>| {
            if let Some(p) = ping.clone() {
                ls.set_auth_wakeup(Arc::new(move || p.ping()));
            }
        };
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = LockScreenLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    output_w,
                    output_h,
                    scale,
                    favor_root,
                    settings,
                );
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(mut ls) = res {
                attach_wakeup(&mut ls, &self.lock_auth_ping);
                ls.apply_system_status(&self.system_status);
                ls.update_layout(layout_short);
                if self.locked {
                    ls.open(favor_root, settings, now);
                }
                self.lock_screen = Some(ls);
                self.lock_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                return;
            }
        }
        if let Ok(mut ls) =
            LockScreenLayer::new_software(output_w, output_h, scale, favor_root, settings)
        {
            attach_wakeup(&mut ls, &self.lock_auth_ping);
            ls.apply_system_status(&self.system_status);
            ls.update_layout(layout_short);
            if self.locked {
                ls.open(favor_root, settings, now);
            }
            let phys = ls.physical_size();
            self.lock_screen = Some(ls);
            self.lock_backing = Some(LayerBacking::new_software(phys, rect));
        }
    }

    fn init_power_menu<R: FavorRenderer>(
        &mut self,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        let rect = Rectangle::new((0, 0).into(), (output_w as i32, output_h as i32).into());
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = PowerMenuLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    output_w,
                    output_h,
                    scale,
                    settings,
                );
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(pm) = res {
                self.power_menu = Some(pm);
                self.power_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                return;
            }
        }
        if let Ok(pm) = PowerMenuLayer::new_software(output_w, output_h, scale, settings) {
            let phys = pm.physical_size();
            self.power_menu = Some(pm);
            self.power_backing = Some(LayerBacking::new_software(phys, rect));
        }
    }

    fn init_screenshot_ui<R: FavorRenderer>(
        &mut self,
        output_w: u32,
        output_h: u32,
        scale: f32,
        favor_root: &Path,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        let rect = Rectangle::new((0, 0).into(), (output_w as i32, output_h as i32).into());
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = ScreenshotLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    output_w,
                    output_h,
                    scale,
                    favor_root,
                    settings,
                );
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(mut ss) = res {
                ss.set_draw_window_content(true);
                self.screenshot_ui = Some(ss);
                self.screenshot_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                return;
            }
        }
        if let Ok(mut ss) =
            ScreenshotLayer::new_software(output_w, output_h, scale, favor_root, settings)
        {
            ss.set_draw_window_content(true);
            let phys = ss.physical_size();
            self.screenshot_ui = Some(ss);
            self.screenshot_backing = Some(LayerBacking::new_software(phys, rect));
        }
    }

    /// Captures offscreen workspace thumbnails (for Overview) and window thumbnails (for Alt+Tab)
    /// when flagged dirty. Must be called BEFORE binding the main output framebuffer.
    #[allow(clippy::too_many_arguments)]
    pub fn capture_pending_thumbnails<R>(
        &mut self,
        output: &Output,
        output_geo: Rectangle<i32, Logical>,
        primary_name: Option<&str>,
        space: &Space<WindowElement>,
        wm: &WmState,
        background: &mut WallpaperManager,
        shader_cache: &mut ShaderCache,
        renderer: &mut R,
    ) where
        R: FavorRenderer + ScreenshotRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_panel_output(output, primary_name) || !self.needs_thumbnail_capture() {
            return;
        }
        let scale = output.current_scale().fractional_scale();

        if self.overview_open && self.overview_thumbs_dirty {
            self.overview_thumbs_dirty = false;
            let ws_count = wm.workspaces.count().clamp(1, MAX_WORKSPACES);
            let active_ws = wm.workspaces.active();
            let mut entries = Vec::with_capacity(ws_count as usize);
            let mut fallback_wp: Option<RgbaThumb> = None;

            for ws in 1..=ws_count {
                let win_count = wm.overview_windows_on_workspace(ws).count();
                let thumb = render_workspace_thumbnail_rgba(
                    renderer,
                    space,
                    wm,
                    output_geo,
                    scale,
                    ws,
                    background,
                    shader_cache,
                );
                if fallback_wp.is_none() && win_count == 0 {
                    fallback_wp = thumb.clone();
                }
                entries.push(WorkspaceStripEntry {
                    workspace: ws,
                    window_count: win_count,
                    thumb,
                });
            }
            if let Some(ov) = self.overview.as_mut() {
                if let Some(ref wp) = fallback_wp {
                    ov.set_wallpaper_thumb(wp);
                }
                ov.sync_workspaces(active_ws, &entries);
            }
        }

        if self.is_switcher_open() && self.switcher_thumbs_dirty {
            self.switcher_thumbs_dirty = false;
            let ids: Vec<u64> = self
                .switcher
                .as_ref()
                .map(|sw| sw.items().iter().map(|it| it.window_id).collect())
                .unwrap_or_default();
            let theme = DecorationTheme::from_appearance(&wm.settings.appearance);
            let max_w = (200.0 * scale.clamp(1.0, 2.0)).round() as u32;
            let max_h = (135.0 * scale.clamp(1.0, 2.0)).round() as u32;
            let mut thumbs = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(win) = wm.window_by_id(id) {
                    if win.window.alive() {
                        if let Some(raw) = render_window_thumbnail_rgba(
                            renderer,
                            &win.window,
                            max_w,
                            max_h,
                            theme,
                            shader_cache,
                        ) {
                            thumbs.push((id, raw));
                        }
                    }
                }
            }
            if let Some(sw) = self.switcher.as_mut() {
                sw.update_thumbs(&thumbs);
            }
        }

        // Capture last-frame snapshots for newly minimized windows.
        if !self.pending_minimized_captures.is_empty() {
            let pending = std::mem::take(&mut self.pending_minimized_captures);
            let theme = DecorationTheme::from_appearance(&wm.settings.appearance);
            let max_w = (264.0 * scale.clamp(1.0, 2.0)).round() as u32;
            let max_h = (160.0 * scale.clamp(1.0, 2.0)).round() as u32;
            for id in pending {
                if let Some(win) = wm.window_by_id(id) {
                    if win.window.alive() {
                        if let Some(raw) = render_window_thumbnail_rgba(
                            renderer,
                            &win.window,
                            max_w,
                            max_h,
                            theme,
                            shader_cache,
                        ) {
                            self.minimized_thumbs.insert(id, raw);
                        }
                    }
                }
            }
        }

        // Capture live thumbnails only for currently visible cards in the open dock preview.
        if self.is_dock_preview_visible() && self.dock_preview_thumbs_dirty {
            self.dock_preview_thumbs_dirty = false;
            let requests = self
                .dock_preview
                .as_ref()
                .map(DockPreviewLayer::visible_thumb_requests)
                .unwrap_or_default();
            if !requests.is_empty() {
                let theme = DecorationTheme::from_appearance(&wm.settings.appearance);
                let mut thumbs = Vec::with_capacity(requests.len());
                for (id, max_w, max_h, minimized) in requests {
                    if minimized {
                        if let Some(cached) = self.minimized_thumbs.get(&id).cloned() {
                            thumbs.push((id, cached));
                            continue;
                        }
                    }
                    if let Some(win) = wm.window_by_id(id) {
                        if win.window.alive() {
                            if let Some(raw) = render_window_thumbnail_rgba(
                                renderer,
                                &win.window,
                                max_w,
                                max_h,
                                theme,
                                shader_cache,
                            ) {
                                if minimized {
                                    self.minimized_thumbs.insert(id, raw.clone());
                                }
                                thumbs.push((id, raw));
                            }
                        }
                    }
                }
                if let Some(dp) = self.dock_preview.as_mut() {
                    dp.update_thumbs(&thumbs);
                }
            }
        }

        // Capture live window thumbnails for the Screenshot UI Window-pick mode.
        if self.is_screenshot_ui_open() && self.screenshot_thumbs_dirty {
            self.screenshot_thumbs_dirty = false;
            let active_ws = wm.workspaces.active();
            let theme = DecorationTheme::from_appearance(&wm.settings.appearance);
            let max_w = (420.0 * scale.clamp(1.0, 2.0)).round() as u32;
            let max_h = (280.0 * scale.clamp(1.0, 2.0)).round() as u32;
            let mut inputs = Vec::new();
            for win in wm.visible_windows_on_workspace(active_ws) {
                if !win.window.alive() {
                    continue;
                }
                let sz = win.frame_rect().size;
                if sz.w <= 0 || sz.h <= 0 {
                    continue;
                }
                let (app_id, title) = win.window.app_id_and_title();
                let display_title = if !title.is_empty() { title } else { app_id.clone() };
                let thumb = render_window_thumbnail_rgba(
                    renderer,
                    &win.window,
                    max_w,
                    max_h,
                    theme,
                    shader_cache,
                );
                inputs.push(ScreenshotWindowInput {
                    id: win.id,
                    app_id,
                    title: display_title,
                    size: (sz.w as f32, sz.h as f32),
                    thumb,
                });
            }
            if let Some(ss) = self.screenshot_ui.as_mut() {
                ss.set_draw_window_content(true);
                ss.sync_windows(&inputs, wm.active_window_id);
            }
        }
    }

    /// Produces the render element for the built-in `LockScreen` (when locked, above blurred wallpaper).
    pub fn render_lock_screen_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_panel_output(output, primary_name) || !self.locked {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.lock_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
    }

    /// Produces the render element for the full-screen modal `PowerMenu` (with 200 ms fade animation).
    pub fn render_power_menu_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_panel_output(output, primary_name) || !self.is_power_menu_visible() {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.power_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
    }

    /// Produces the render element for the interactive GNOME-style Screenshot UI overlay.
    pub fn render_screenshot_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode
            || !self.is_panel_output(output, primary_name)
            || !self.is_screenshot_ui_visible()
        {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.screenshot_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
    }

    /// Produces the 120 ms white capture flash element over the captured area on `output`.
    pub fn render_screenshot_flash_element<R>(
        &self,
        output: &Output,
        scale: Scale<f64>,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let tween = self.screenshot_flash_anim?;
        if tween.is_finished() || tween.value() <= 0.005 {
            return None;
        }
        if let Some(target_out) = self.screenshot_flash_output.as_deref() {
            if output.name() != target_out {
                return None;
            }
        }
        let loc = self
            .screenshot_flash_rect
            .map(|r| r.loc)
            .unwrap_or_else(|| Point::from((0, 0)));
        Some(OutputRenderElements::Solid(
            SolidColorRenderElement::from_buffer(
                &self.screenshot_flash_buf,
                loc.to_physical_precise_round(scale),
                scale,
                1.0,
                Kind::Unspecified,
            ),
        ))
    }

    /// Produces the render element for the Alt+Tab WindowSwitcher (when open, above all layers).
    pub fn render_switcher_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode || !self.is_panel_output(output, primary_name) || !self.is_switcher_open() {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.switcher_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
    }

    /// Produces the render element for the Overview Slint chrome (above overview window textures).
    pub fn render_overview_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_overview_visible_on(output, primary_name) {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.overview_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
    }

    /// Produces the dimmed backdrop scrim rendered below overview window textures and above Desktop.
    pub fn render_overview_scrim_element<R>(
        &self,
        scale: Scale<f64>,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_overview_visible() {
            return None;
        }
        Some(OutputRenderElements::Solid(
            SolidColorRenderElement::from_buffer(
                &self.overview_scrim,
                Point::from((0, 0)),
                scale,
                1.0,
                Kind::Unspecified,
            ),
        ))
    }

    /// Produces the render element for the open context menu (above top bar and dock).
    pub fn render_context_menu_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode
            || !self.is_panel_output(output, primary_name)
            || !self.is_context_menu_open()
        {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.menu_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
    }

    /// Produces the render element for `ControlCenter` with its 180 ms scale (0.96→1) & opacity animation.
    pub fn render_control_center_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode
            || !self.is_panel_output(output, primary_name)
            || !self.is_control_center_visible()
        {
            return None;
        }
        let p = self
            .control_anim
            .map(|t| t.value().clamp(0.0, 1.0))
            .unwrap_or(1.0);
        let zoom = POPOVER_START_SCALE + (1.0 - POPOVER_START_SCALE) * p;
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.control_backing
            .as_ref()?
            .render_element_transformed(renderer, scale, Point::from((0, 0)), zoom, p as f32)
    }

    /// Produces the render element for `CalendarPopover` with its 180 ms scale & opacity animation.
    pub fn render_calendar_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode
            || !self.is_panel_output(output, primary_name)
            || !self.is_calendar_visible()
        {
            return None;
        }
        let p = self
            .calendar_anim
            .map(|t| t.value().clamp(0.0, 1.0))
            .unwrap_or(1.0);
        let zoom = POPOVER_START_SCALE + (1.0 - POPOVER_START_SCALE) * p;
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.calendar_backing
            .as_ref()?
            .render_element_transformed(renderer, scale, Point::from((0, 0)), zoom, p as f32)
    }

    /// Visible glass rectangles of the open Control Center and calendar popovers (output-local
    /// logical, following their open/close zoom) with their fade, for the frosted underlay.
    pub fn popover_glass_rects(
        &self,
        output: &Output,
        primary_name: Option<&str>,
    ) -> Vec<(u64, Rectangle<f64, Logical>, f32)> {
        let mut out = Vec::new();
        if self.installer_mode || !self.is_panel_output(output, primary_name) {
            return out;
        }
        let place = |win: RectF, panel: RectF, p: f64| -> Rectangle<f64, Logical> {
            let zoom = POPOVER_START_SCALE + (1.0 - POPOVER_START_SCALE) * p;
            let cx = f64::from(win.x) + f64::from(win.w) / 2.0;
            let top = f64::from(win.y);
            Rectangle::new(
                Point::from((cx + (f64::from(panel.x) - cx) * zoom, top + (f64::from(panel.y) - top) * zoom)),
                Size::from((f64::from(panel.w) * zoom, f64::from(panel.h) * zoom)),
            )
        };
        if self.is_control_center_visible() {
            if let Some(cc) = self.control_center.as_ref() {
                let p = self.control_anim.map(|t| t.value().clamp(0.0, 1.0)).unwrap_or(1.0);
                out.push((u64::MAX - 1, place(cc.window_rect(), cc.panel_rect(), p), p as f32));
            }
        }
        if self.is_calendar_visible() {
            if let Some(cal) = self.calendar.as_ref() {
                let p = self.calendar_anim.map(|t| t.value().clamp(0.0, 1.0)).unwrap_or(1.0);
                out.push((u64::MAX - 2, place(cal.window_rect(), cal.panel_rect(), p), p as f32));
            }
        }
        out
    }

    /// Top bar glass rectangle (output-local logical) for the frosted underlay.
    pub fn top_bar_glass_rect(&self, output: &Output, primary_name: Option<&str>) -> Option<Rectangle<f64, Logical>> {
        if self.installer_mode || !self.is_panel_output(output, primary_name) {
            return None;
        }
        let r = self.top_bar_backing.as_ref()?.logical_rect();
        Some(Rectangle::new(r.loc.to_f64(), r.size.to_f64()))
    }

    /// Dock glass rectangle (output-local logical, following its slide) for the frosted underlay.
    pub fn dock_glass_rect(&self, output: &Output, primary_name: Option<&str>) -> Option<Rectangle<f64, Logical>> {
        if self.installer_mode || !self.is_panel_output(output, primary_name) || self.dock_fully_hidden() {
            return None;
        }
        let r = self.dock.as_ref()?.resting_rect();
        let slide = self.dock_slide_offset();
        Some(Rectangle::new(
            Point::from((f64::from(r.x) + f64::from(slide.x), f64::from(r.y) + f64::from(slide.y))),
            Size::from((f64::from(r.w), f64::from(r.h))),
        ))
    }

    /// Produces the render element for the volume/brightness OSD above the dock.
    pub fn render_osd_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_panel_output(output, primary_name) || !self.is_osd_visible() {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.osd_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
    }

    /// Produces the render element for the top-right notification banner stack.
    pub fn render_banner_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode
            || !self.is_panel_output(output, primary_name)
            || !self.has_visible_banners()
        {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.banner_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
    }

    /// Produces the render element for the top bar on `output`, if present and rendered.
    pub fn render_element_for_output<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode || !self.is_panel_output(output, primary_name) {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.top_bar_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
    }

    /// Produces the render element for the dock on `output` (above windows), if not fully hidden.
    pub fn render_dock_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode
            || !self.is_panel_output(output, primary_name)
            || self.dock_fully_hidden()
        {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        let slide = self.dock_slide_offset();
        self.dock_backing
            .as_ref()?
            .render_element(renderer, scale, slide)
    }

    /// Produces the render element for `DockPreview` with its 140 ms scale (0.96→1) & opacity animation.
    pub fn render_dock_preview_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode
            || !self.is_panel_output(output, primary_name)
            || !self.is_dock_preview_visible()
        {
            return None;
        }
        let p = self
            .dock_preview_anim
            .map(|t| t.value().clamp(0.0, 1.0))
            .unwrap_or(1.0);
        let zoom = POPOVER_START_SCALE + (1.0 - POPOVER_START_SCALE) * p;
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.dock_preview_backing
            .as_ref()?
            .render_element_transformed(renderer, scale, Point::from((0, 0)), zoom, p as f32)
    }

    /// Produces the render element for the desktop layer (greeting + icons, under windows).
    pub fn render_desktop_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode || !self.is_panel_output(output, primary_name) {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.desktop_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
    }

    /// Renders only the dock-region slice of the desktop layer above the dock while dragging
    /// desktop icons with open windows, so the dragged icon appears over the dock without
    /// drawing static desktop icons over application windows.
    /// The desktop's permanent-delete confirmation is open (it is shown above all windows).
    pub fn is_desktop_confirm_open(&self) -> bool {
        self.desktop.as_ref().is_some_and(DesktopLayer::is_confirm_open)
    }

    /// The desktop's confirmation card alone, to draw above the windows (with a dim under it).
    pub fn render_desktop_confirm_card<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode || !self.is_panel_output(output, primary_name) {
            return None;
        }
        let (x, y, w, h) = self.desktop.as_ref()?.confirm_card_rect()?;
        // A few pixels around the card for its soft edge.
        let pad = 2;
        let crop = Rectangle::new((x - pad, y - pad).into(), (w + 2 * pad, h + 2 * pad).into());
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.desktop_backing.as_ref()?.render_element_cropped(renderer, scale, crop)
    }

    pub fn render_desktop_dock_drag_overlay<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode
            || !self.is_panel_output(output, primary_name)
            || !self.is_desktop_dragging_icons()
            || self.dock_fully_hidden()
        {
            return None;
        }
        let dock = self.dock.as_ref()?;
        let slide = self.dock_slide_offset();
        let wr = dock.window_rect();
        let out_w = self.last_output_geo.size.w.max(1);
        let out_h = self.last_output_geo.size.h.max(1);
        let pad = 20_i32;
        let x0 = ((wr.x + slide.x as f32).floor() as i32 - pad).clamp(0, out_w);
        let y0 = ((wr.y + slide.y as f32).floor() as i32 - pad).clamp(0, out_h);
        let x1 = ((wr.x + wr.w + slide.x as f32).ceil() as i32 + pad).clamp(x0, out_w);
        let y1 = ((wr.y + wr.h + slide.y as f32).ceil() as i32 + pad).clamp(y0, out_h);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let near_dock = self.has_dock_drop_slot()
            || self.desktop_drag_pointer.is_some_and(|(px, py)| {
                let reach = 96.0_f32;
                px >= x0 as f32 - reach
                    && px <= x1 as f32 + reach
                    && py >= y0 as f32 - reach
                    && py <= y1 as f32 + reach
            });
        if !near_dock {
            return None;
        }
        let crop = Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into());
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.desktop_backing
            .as_ref()?
            .render_element_cropped(renderer, scale, crop)
    }
}

trait ShellLayerRenderable {
    fn force_redraw(&self);
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String>;
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>>;
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>>;
}

impl ShellLayerRenderable for TopBarLayer {
    fn force_redraw(&self) {
        TopBarLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        TopBarLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        TopBarLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        TopBarLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for DesktopLayer {
    fn force_redraw(&self) {
        DesktopLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        DesktopLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        DesktopLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        DesktopLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for DockLayer {
    fn force_redraw(&self) {
        DockLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        DockLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        DockLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        DockLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for DockPreviewLayer {
    fn force_redraw(&self) {
        DockPreviewLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        DockPreviewLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        DockPreviewLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        DockPreviewLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for ContextMenuLayer {
    fn force_redraw(&self) {
        ContextMenuLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        ContextMenuLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        ContextMenuLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        ContextMenuLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for OverviewLayer {
    fn force_redraw(&self) {
        OverviewLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        OverviewLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        OverviewLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        OverviewLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for WindowSwitcherLayer {
    fn force_redraw(&self) {
        WindowSwitcherLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        WindowSwitcherLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        WindowSwitcherLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        WindowSwitcherLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for ControlCenterLayer {
    fn force_redraw(&self) {
        ControlCenterLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        ControlCenterLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        ControlCenterLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        ControlCenterLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for CalendarLayer {
    fn force_redraw(&self) {
        CalendarLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        CalendarLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        CalendarLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        CalendarLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for OsdLayer {
    fn force_redraw(&self) {
        OsdLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        OsdLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        OsdLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        OsdLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for BannerLayer {
    fn force_redraw(&self) {
        BannerLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        BannerLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        BannerLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        BannerLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for LockScreenLayer {
    fn force_redraw(&self) {
        LockScreenLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        LockScreenLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        LockScreenLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        LockScreenLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for PowerMenuLayer {
    fn force_redraw(&self) {
        PowerMenuLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        PowerMenuLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        PowerMenuLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        PowerMenuLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for ScreenshotLayer {
    fn force_redraw(&self) {
        ScreenshotLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        ScreenshotLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        ScreenshotLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        ScreenshotLayer::render_software_if_needed(self)
    }
}

fn rectf_to_logical(r: RectF) -> Rectangle<i32, Logical> {
    Rectangle::new(
        Point::from((r.x.round() as i32, r.y.round() as i32)),
        Size::from((r.w.ceil().max(1.0) as i32, r.h.ceil().max(1.0) as i32)),
    )
}

fn scale_rect_top_centered(rect: Rectangle<i32, Logical>, zoom: f64) -> Rectangle<i32, Logical> {
    if (zoom - 1.0).abs() < 1e-4 {
        return rect;
    }
    let w = (rect.size.w as f64 * zoom).round().max(1.0) as i32;
    let h = (rect.size.h as f64 * zoom).round().max(1.0) as i32;
    let dx = (rect.size.w - w) / 2;
    Rectangle::new(Point::from((rect.loc.x + dx, rect.loc.y)), Size::from((w, h)))
}

fn render_layer_backing<R: FavorRenderer, L: ShellLayerRenderable>(
    layer: &mut L,
    backing: &mut LayerBacking,
    renderer: &mut R,
    resized: bool,
    name: &str,
) {
    match backing {
        LayerBacking::Gles { texture, .. } => {
            if let Some(gles) = renderer.as_gles_renderer_mut() {
                if resized || texture.is_none() {
                    layer.force_redraw();
                }
                let res = layer.render_gl_if_needed();
                if res.as_ref().is_ok_and(|g| g.is_some()) || resized {
                    // SAFETY: restore Smithay's GLES context on the main thread after Slint render.
                    let _ = unsafe { gles.egl_context().make_current() };
                }
                match res {
                    Ok(Some(new_gen)) => {
                        if let Some(gl) = layer.gl_layer() {
                            backing.sync_gles(gles, gl, new_gen);
                        }
                    }
                    Ok(None) => {}
                    Err(err) => warn!("Slint GPU {name} render error: {err}"),
                }
            }
        }
        LayerBacking::Software { .. } => {
            if resized {
                layer.force_redraw();
            }
            if let Some(frame) = layer.render_software_if_needed() {
                backing.sync_software(frame);
            }
        }
    }
}

/// Converts a `DockLayer`'s snapped `window_rect` into an integer logical rectangle.
fn dock_logical_rect(dock: &DockLayer) -> Rectangle<i32, Logical> {
    let wr = dock.window_rect();
    Rectangle::new(
        Point::from((wr.x.round() as i32, wr.y.round() as i32)),
        Size::from((wr.w.ceil().max(1.0) as i32, wr.h.ceil().max(1.0) as i32)),
    )
}

/// Computes `(bottom, left, right)` exclusive insets for desktop icon layout based on `Settings.dock`.
fn dock_desktop_insets(settings: &favor_config::Settings) -> (f32, f32, f32) {
    let thick = dock_exclusive_thickness(settings.dock.icon_size, settings.dock.visibility) as f32;
    if thick <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    match settings.dock.position {
        DockPosition::Bottom => (thick, 0.0, 0.0),
        DockPosition::Left => (0.0, thick, 0.0),
        DockPosition::Right => (0.0, 0.0, thick),
    }
}

/// Returns the `ExclusiveZoneSpec` reserved by the dock for window snapping/maximization, if any.
pub fn dock_exclusive_zone_spec(settings: &favor_config::Settings) -> Option<ExclusiveZoneSpec> {
    let thick = dock_exclusive_thickness(settings.dock.icon_size, settings.dock.visibility);
    if thick <= 0 {
        return None;
    }
    let edge = match settings.dock.position {
        DockPosition::Bottom => ExclusiveEdge::Bottom,
        DockPosition::Left => ExclusiveEdge::Left,
        DockPosition::Right => ExclusiveEdge::Right,
    };
    Some(ExclusiveZoneSpec::new(edge, thick, 0))
}

/// Non-blocking inotify watcher for `C:\Users\<user>\Desktop` file additions/removals/renames.
struct DesktopInotifyWatcher {
    fd: OwnedFd,
}

impl DesktopInotifyWatcher {
    fn new(desktop_dir: &Path) -> io::Result<Self> {
        let fd = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC)?;
        let flags = inotify::WatchFlags::CREATE
            | inotify::WatchFlags::DELETE
            | inotify::WatchFlags::MOVED_FROM
            | inotify::WatchFlags::MOVED_TO
            | inotify::WatchFlags::CLOSE_WRITE
            | inotify::WatchFlags::ATTRIB;
        inotify::add_watch(&fd, desktop_dir, flags)?;
        Ok(Self { fd })
    }

    fn drain_relevant(&self) -> io::Result<bool> {
        let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
        let mut relevant = false;
        loop {
            let mut reader = inotify::Reader::new(&self.fd, &mut buf);
            match reader.next() {
                Ok(event) => {
                    let is_layout = event.file_name().is_some_and(|n| {
                        let s = n.to_string_lossy();
                        s == ".favor-layout.toml" || s == ".favor-layout.toml.tmp"
                    });
                    if !is_layout {
                        relevant = true;
                    }
                }
                Err(err) => {
                    let io_err = io::Error::from(err);
                    if io_err.kind() == io::ErrorKind::WouldBlock {
                        return Ok(relevant);
                    }
                    if io_err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(io_err);
                }
            }
        }
    }
}

impl AsFd for DesktopInotifyWatcher {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// Remembers apps that sent notifications (`~/.local/state/favor/notification-apps`, one name
/// per line) so Settings → Notifications can list them.
fn record_notification_app(app: &str) {
    let app = app.trim();
    if app.is_empty() {
        return;
    }
    let Some(home) = std::env::var_os("HOME") else { return };
    let dir = std::path::PathBuf::from(home).join(".local/state/favor");
    let path = dir.join("notification-apps");
    let known = std::fs::read_to_string(&path).unwrap_or_default();
    if known.lines().any(|l| l == app) {
        return;
    }
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&path, format!("{known}{app}\n"));
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Returns the name of the primary output hosting the built-in shell, if any.
    pub fn shell_primary_output_name(&self) -> Option<String> {
        self.display_state
            .primary_name()
            .map(str::to_string)
            .or_else(|| self.space.outputs().next().map(Output::name))
    }

    /// Enables software-rendered built-in shell layers (`TopBar`, `Desktop`, `Dock`, `ContextMenu`)
    /// for headless integration tests.
    pub fn enable_headless_shell(&mut self, logical_w: u32, scale: f32) -> Result<(), String> {
        let logical_h = self
            .space
            .outputs()
            .next()
            .and_then(|o| self.space.output_geometry(o))
            .map(|g| g.size.h.max(1) as u32)
            .unwrap_or(800);
        let root = self.wm.config_root().to_path_buf();
        let settings = self.wm.settings.clone();

        let mut bar = TopBarLayer::new_software(logical_w, scale)?;
        bar.apply_settings(&settings);
        let bar_phys = bar.physical_size();
        let bar_rect = Rectangle::new((0, 0).into(), (logical_w as i32, BUILTIN_TOP_BAR_HEIGHT).into());

        let mut desk = DesktopLayer::new_software(logical_w, logical_h, scale, &root, &settings)?;
        desk.set_dock_insets(dock_desktop_insets(&settings));
        let desk_phys = desk.physical_size();
        let desk_rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());

        let mut dock = DockLayer::new_software(logical_w, logical_h, scale, &root, &settings)?;
        let summaries = self.shell_window_summaries();
        let now: Duration = self.clock.now().into();
        dock.sync_windows(&summaries, now);
        let dock_rect = dock_logical_rect(&dock);
        let dock_phys = dock.physical_size();

        let dock_preview =
            DockPreviewLayer::new_software(logical_w, logical_h, scale, &root, &settings)?;
        let dp_phys = dock_preview.physical_size();
        let dp_rect = rectf_to_logical(dock_preview.window_rect());

        let menu = ContextMenuLayer::new_software(scale, &settings)?;
        let menu_phys = menu.physical_size();
        let menu_rect = Rectangle::new((0, 0).into(), (288, 254).into());

        let ov = OverviewLayer::new_software(logical_w, logical_h, scale, &root, &settings)?;
        let ov_phys = ov.physical_size();
        let ov_rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());

        let sw = WindowSwitcherLayer::new_software(logical_w, logical_h, scale, &settings)?;
        let sw_phys = sw.physical_size();
        let sw_rect = Rectangle::new((0, 0).into(), (340, 332).into());

        let mut cc = ControlCenterLayer::new_software(logical_w, logical_h, scale, &settings)?;
        cc.apply_system_status(&self.builtin_shell.system_status);
        let cc_phys = cc.physical_size();
        let cc_rect = rectf_to_logical(cc.window_rect());

        let cal = CalendarLayer::new_software(logical_w, logical_h, scale, &root, &settings)?;
        let cal_phys = cal.physical_size();
        let cal_rect = rectf_to_logical(cal.window_rect());

        let osd = OsdLayer::new_software(logical_w, logical_h, scale, &settings)?;
        let osd_phys = osd.physical_size();
        let osd_rect = rectf_to_logical(osd.window_rect());

        let bn = BannerLayer::new_software(logical_w, logical_h, scale, &root, &settings)?;
        let bn_phys = bn.physical_size();
        let bn_rect = rectf_to_logical(bn.window_rect());

        let mut ls = LockScreenLayer::new_software(logical_w, logical_h, scale, &root, &settings)?;
        ls.apply_system_status(&self.builtin_shell.system_status);
        if self.builtin_shell.locked {
            ls.set_signed_in(!crate::state::STARTUP_LOCK.load(std::sync::atomic::Ordering::Relaxed));
            ls.open(&root, &settings, now);
        }
        let ls_phys = ls.physical_size();
        let ls_rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());

        let pm = PowerMenuLayer::new_software(logical_w, logical_h, scale, &settings)?;
        let pm_phys = pm.physical_size();
        let pm_rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());

        let mut ss = ScreenshotLayer::new_software(logical_w, logical_h, scale, &root, &settings)?;
        ss.set_draw_window_content(true);
        let ss_phys = ss.physical_size();
        let ss_rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());

        self.builtin_shell.enabled = true;
        self.builtin_shell.last_output_geo =
            Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());
        self.builtin_shell.last_scale = scale;
        self.builtin_shell.top_bar = Some(bar);
        self.builtin_shell.top_bar_backing = Some(LayerBacking::new_software(bar_phys, bar_rect));
        self.builtin_shell.desktop = Some(desk);
        self.builtin_shell.desktop_backing = Some(LayerBacking::new_software(desk_phys, desk_rect));
        self.builtin_shell.dock = Some(dock);
        self.builtin_shell.dock_backing = Some(LayerBacking::new_software(dock_phys, dock_rect));
        self.builtin_shell.dock_preview = Some(dock_preview);
        self.builtin_shell.dock_preview_backing =
            Some(LayerBacking::new_software(dp_phys, dp_rect));
        self.builtin_shell.context_menu = Some(menu);
        self.builtin_shell.menu_backing = Some(LayerBacking::new_software(menu_phys, menu_rect));
        self.builtin_shell.control_center = Some(cc);
        self.builtin_shell.control_backing = Some(LayerBacking::new_software(cc_phys, cc_rect));
        self.builtin_shell.calendar = Some(cal);
        self.builtin_shell.calendar_backing = Some(LayerBacking::new_software(cal_phys, cal_rect));
        self.builtin_shell.osd = Some(osd);
        self.builtin_shell.osd_backing = Some(LayerBacking::new_software(osd_phys, osd_rect));
        self.builtin_shell.banner = Some(bn);
        self.builtin_shell.banner_backing = Some(LayerBacking::new_software(bn_phys, bn_rect));
        self.builtin_shell.overview = Some(ov);
        self.builtin_shell.overview_backing = Some(LayerBacking::new_software(ov_phys, ov_rect));
        self.builtin_shell.switcher = Some(sw);
        self.builtin_shell.switcher_backing = Some(LayerBacking::new_software(sw_phys, sw_rect));
        self.builtin_shell.lock_screen = Some(ls);
        self.builtin_shell.lock_backing = Some(LayerBacking::new_software(ls_phys, ls_rect));
        self.builtin_shell.power_menu = Some(pm);
        self.builtin_shell.power_backing = Some(LayerBacking::new_software(pm_phys, pm_rect));
        self.builtin_shell.screenshot_ui = Some(ss);
        self.builtin_shell.screenshot_backing = Some(LayerBacking::new_software(ss_phys, ss_rect));
        // Background automatic update service (hourly check, optional auto-download).
        if !self.builtin_shell.is_installer_mode() {
            let root = self.wm.config_root().to_path_buf();
            let (updater_handle, updater_rx) = crate::auto_update::AutoUpdateHandle::spawn(root);
            self.builtin_shell.auto_update = Some(updater_handle);
            if let Err(err) = self.handle.insert_source(updater_rx, |evt, _, state| {
                if let smithay::reexports::calloop::channel::Event::Msg(msg) = evt {
                    state.handle_auto_update_event(msg);
                }
            }) {
                warn!(%err, "Failed to register auto-update channel source");
            }
        }

        self.ensure_lock_auth_ping();
        self.wm.top_panel_height = BUILTIN_TOP_BAR_HEIGHT;
        self.sync_shell_wm_state();
        self.schedule_shell_clock_timer();
        Ok(())
    }

    /// Starts session D-Bus (if missing), background hardware/wireless monitor, `/sys/class/power_supply`
    /// inotify watcher, and the `favor-notifyd` socket subscriber. Called once from `FavorState::init`.
    pub fn start_shell_services(&mut self) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let _ = ensure_session_dbus();

        // Populate immediate real sysfs state (battery/backlight/network/rfkill) before first frame.
        let initial_status = probe_sysfs_fast();
        self.apply_shell_system_status(initial_status.clone());

        // Background hardware & wireless worker.
        let (worker, sys_rx) = SysWorkerHandle::spawn(initial_status);
        self.builtin_shell.sys_worker = Some(worker);
        if let Err(err) = self.handle.insert_source(sys_rx, |evt, _, state| {
            if let smithay::reexports::calloop::channel::Event::Msg(msg) = evt {
                state.handle_sys_worker_event(msg);
            }
        }) {
            warn!(%err, "Failed to register sys-worker channel source");
        }

        // Event-driven inotify watcher on /sys/class/power_supply.
        match PowerSupplyWatcher::new() {
            Ok(watcher) => {
                let source = Generic::new(watcher, Interest::READ, Mode::Level);
                match self.handle.insert_source(source, |_, watcher, state| {
                    match watcher.drain() {
                        Ok(true) => {
                            if let Some(worker) = state.builtin_shell.sys_worker.as_ref() {
                                worker.send(SysCommand::RefreshPower);
                            }
                        }
                        Ok(false) => {}
                        Err(err) => {
                            debug!(%err, "power_supply inotify read error; removing watcher");
                            state.builtin_shell.power_watch_token = None;
                            return Ok(PostAction::Remove);
                        }
                    }
                    Ok(PostAction::Continue)
                }) {
                    Ok(token) => self.builtin_shell.power_watch_token = Some(token),
                    Err(err) => debug!(%err, "Failed to insert power_supply inotify watcher"),
                }
            }
            Err(err) => debug!(%err, "power_supply inotify unavailable"),
        }

        // Slow periodic poll timer (>= 2.5 s when ControlCenter is open, 6 s idle).
        self.schedule_sys_poll_timer();

        // favor-notifyd Unix-socket client with automatic reconnection.
        let sock_path = notify_socket_path();
        let (notify_handle, notify_rx) = NotifyClientHandle::spawn(sock_path, true);
        self.builtin_shell.notify_client = Some(notify_handle);
        if let Err(err) = self.handle.insert_source(notify_rx, |evt, _, state| {
            if let smithay::reexports::calloop::channel::Event::Msg(msg) = evt {
                state.handle_notify_client_event(msg);
            }
        }) {
            warn!(%err, "Failed to register notifyd channel source");
        }

        // Background automatic update service (hourly check, optional auto-download).
        if !self.builtin_shell.is_installer_mode() {
            let root = self.wm.config_root().to_path_buf();
            let (updater_handle, updater_rx) = crate::auto_update::AutoUpdateHandle::spawn(root);
            self.builtin_shell.auto_update = Some(updater_handle);
            if let Err(err) = self.handle.insert_source(updater_rx, |evt, _, state| {
                if let smithay::reexports::calloop::channel::Event::Msg(msg) = evt {
                    state.handle_auto_update_event(msg);
                }
            }) {
                warn!(%err, "Failed to register auto-update channel source");
            }
        }

        self.ensure_lock_auth_ping();
    }

    /// Registers a calloop ping source used by the lock screen's background password verifier
    /// thread to wake the compositor main loop immediately upon completion.
    pub fn ensure_lock_auth_ping(&mut self) {
        if self.builtin_shell.lock_auth_ping.is_some() {
            return;
        }
        let Ok((ping, source)) = make_ping() else {
            return;
        };
        if let Err(err) = self.handle.insert_source(source, |_, _, state| {
            let now: Duration = state.clock.now().into();
            if let Some(ls) = state.builtin_shell.lock_screen.as_mut() {
                if ls.tick(now) {
                    state.mark_dirty();
                }
            }
            state.drain_shell_actions();
            state.schedule_lock_lockout_timer();
            state.sync_shell_slint_timer();
        }) {
            warn!(%err, "Failed to register lock auth ping source");
            return;
        }
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            let p = ping.clone();
            ls.set_auth_wakeup(Arc::new(move || p.ping()));
        }
        self.builtin_shell.lock_auth_ping = Some(ping);
    }

    fn schedule_lock_lockout_timer(&mut self) {
        if let Some(old) = self.builtin_shell.lock_lockout_timer.take() {
            self.handle.remove(old);
        }
        if !self.builtin_shell.locked {
            return;
        }
        let now: Duration = self.clock.now().into();
        let delay = self
            .builtin_shell
            .lock_screen
            .as_mut()
            .and_then(|ls| ls.next_lockout_tick_delay(now));
        if let Some(delay) = delay {
            let timer = Timer::from_duration(delay);
            if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
                state.builtin_shell.lock_lockout_timer = None;
                let t: Duration = state.clock.now().into();
                if let Some(ls) = state.builtin_shell.lock_screen.as_mut() {
                    if ls.tick(t) {
                        state.mark_dirty();
                    }
                }
                state.drain_shell_actions();
                state.schedule_lock_lockout_timer();
                TimeoutAction::Drop
            }) {
                self.builtin_shell.lock_lockout_timer = Some(token);
            }
        }
    }

    /// Activates the built-in LockScreen above everything, revoking client grabs/focus and
    /// transitioning the live wallpaper to its blurred/dimmed `lock` variant.
    pub fn lock_builtin_session(&mut self) {
        if self.builtin_shell.is_installer_mode() {
            return;
        }
        if !self.builtin_shell.is_enabled() {
            crate::ipc::broadcast_event(self, "lock");
            return;
        }
        let was_locked = self.builtin_shell.locked;
        info!("lock: begin");
        // Background automatic update service (hourly check, optional auto-download).
        if !self.builtin_shell.is_installer_mode() {
            let root = self.wm.config_root().to_path_buf();
            let (updater_handle, updater_rx) = crate::auto_update::AutoUpdateHandle::spawn(root);
            self.builtin_shell.auto_update = Some(updater_handle);
            if let Err(err) = self.handle.insert_source(updater_rx, |evt, _, state| {
                if let smithay::reexports::calloop::channel::Event::Msg(msg) = evt {
                    state.handle_auto_update_event(msg);
                }
            }) {
                warn!(%err, "Failed to register auto-update channel source");
            }
        }

        self.ensure_lock_auth_ping();
        self.close_context_menu();
        self.close_dock_preview(false);
        self.close_control_center_force();
        self.close_calendar_popover();
        self.close_power_menu();
        self.close_screenshot_ui(false);
        if self.builtin_shell.is_overview_open() {
            self.close_overview(false);
        }
        if self.builtin_shell.is_switcher_open() {
            self.cancel_window_switcher();
        }
        self.cancel_hot_corner_charge(true);

        // Revoke all input grabs and focus from desktop clients.
        self.dnd_icon = None;
        self.wm.region_select = None;
        self.wm.cursor_override = None;
        self.cursor_status = CursorImageStatus::default_named();

        let serial = SCOUNTER.next_serial();
        self.wm_set_active_id(None);
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.unset_grab(self);
            keyboard.set_focus(
                self,
                Some(KeyboardFocusTarget::ShellLayer(ShellLayerId::LockScreen)),
                serial,
            );
        }
        // The pointer is released right after the current event: locking is often triggered
        // from a click (quick settings, power menu, hot corner), i.e. from inside the pointer's
        // own button dispatch, where touching the pointer again deadlocks the compositor.
        self.handle.insert_idle(move |state| {
            if !state.builtin_shell.locked {
                return;
            }
            let pointer = state.pointer.clone();
            let loc = pointer.current_location();
            pointer.unset_grab(state, serial, state.clock.now().as_millis());
            pointer.motion(
                state,
                None,
                &MotionEvent {
                    location: loc,
                    serial,
                    time: state.clock.now().as_millis(),
                },
            );
            pointer.frame(state);
        });
        if let Some(touch) = self.seat.get_touch() {
            touch.unset_grab(self);
        }

        self.builtin_shell.locked = true;
        if !was_locked && self.wm.animations_enabled() {
            self.builtin_shell.lock_fx = Some((std::time::Instant::now(), true));
        }
        let handle = self.handle.clone();
        self.idle.cancel_lock_timer(&handle);

        let now: Duration = self.clock.now().into();
        let root = self.wm.config_root().to_path_buf();
        let settings = self.wm.settings.clone();
        let status = self.builtin_shell.system_status.clone();
        let (_, layout_short) = self.current_layout_info();
        info!("lock: input released, opening the lock screen");
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            ls.apply_system_status(&status);
            ls.update_layout(&layout_short);
            ls.set_signed_in(!crate::state::STARTUP_LOCK.load(std::sync::atomic::Ordering::Relaxed));
            ls.open(&root, &settings, now);
        }
        info!("lock: lock screen open");

        self.sync_idle_inhibitors();
        self.sync_wallpaper_lock_target();
        self.schedule_lock_lockout_timer();
        self.schedule_pointer_focus_refresh();
        if !was_locked {
            info!("Built-in LockScreen activated");
            crate::ipc::broadcast_event(self, "lock");
        }
        self.mark_dirty();
    }

    /// Dismisses the built-in LockScreen after authentication (or passwordless unlock),
    /// restoring window focus, wallpaper, and idle timers.
    /// After a switch to someone else's desktop: this lock screen shows its own person again.
    /// After the sign-out fade. A desktop started by a user switch hands the screen back and
    /// ends; the first desktop stays, closes this person's programs and shows everyone.
    fn finish_logout(&mut self) {
        if let Some(back) = std::env::var("FAVOR_RETURN_VT").ok().and_then(|v| v.parse().ok()) {
            crate::user_sessions::EXIT_ON_PAUSE.store(true, Ordering::Relaxed);
            // Off the list before the screen goes back (its sign-in list must not show us).
            crate::user_sessions::unregister_self();
            // The desktop taking the screen back shows the list of people.
            let _ = std::fs::write(crate::user_sessions::SHOW_LIST_FILE, b"");
            crate::user_sessions::activate_vt(back);
            // In case the switch never comes.
            let _ = self.handle.insert_source(
                smithay::reexports::calloop::timer::Timer::from_duration(Duration::from_secs(3)),
                |_, _, st| {
                    st.running.store(false, Ordering::SeqCst);
                    smithay::reexports::calloop::timer::TimeoutAction::Drop
                },
            );
            return;
        }
        if !crate::user_sessions::ON_SCREEN.load(Ordering::Relaxed) {
            self.running.store(false, Ordering::SeqCst);
            return;
        }
        // Their programs: asked to close, then made to.
        let pids: Vec<i32> = self
            .wm
            .windows
            .iter()
            .filter_map(|e| {
                e.window
                    .wl_surface()
                    .and_then(|s| smithay::reexports::wayland_server::Resource::client(s.as_ref()))
                    .and_then(|c| c.get_credentials(&self.display_handle).ok())
                    .map(|c| c.pid)
            })
            .filter(|p| *p > 1 && *p != std::process::id() as i32)
            .collect();
        for p in &pids {
            // SAFETY: plain signal to a process id.
            unsafe { libc::kill(*p, libc::SIGTERM) };
        }
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            for p in pids {
                // SAFETY: as above.
                unsafe { libc::kill(p, libc::SIGKILL) };
            }
        });
        crate::user_sessions::unregister_self();
        crate::user_sessions::register_free();
        let _ = favor_config::users::set_session_login(self.wm.config_root(), None);
        crate::state::STARTUP_LOCK.store(true, Ordering::Relaxed);
        self.lock_builtin_session();
        self.reset_lock_screen(false);
        let _ = self.handle.insert_source(
            smithay::reexports::calloop::timer::Timer::from_duration(Duration::from_millis(300)),
            |_, _, st| {
                st.run_switch_fade(0.0, None);
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            },
        );
    }

    pub fn reset_lock_screen_to_own_person(&mut self) {
        // Nobody signed in here (sign-in list): it stays a list.
        let signed = !crate::state::STARTUP_LOCK.load(Ordering::Relaxed);
        self.reset_lock_screen(signed);
    }

    /// `own_person`: show this desktop's person; otherwise the list of everyone.
    pub fn reset_lock_screen(&mut self, own_person: bool) {
        let root = self.wm.config_root().to_path_buf();
        let settings = self.wm.settings.clone();
        let now: Duration = self.clock.now().into();
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            ls.set_signed_in(own_person);
            ls.open(&root, &settings, now);
        }
        self.mark_dirty();
    }

    pub fn unlock_builtin_session(&mut self) {
        if !self.builtin_shell.locked {
            return;
        }
        // First sign-in at this desktop: now it is someone's (listed for user switching).
        if crate::state::STARTUP_LOCK.swap(false, std::sync::atomic::Ordering::Relaxed)
        {
            crate::user_sessions::register_self();
        }
        // First sign-in of a release: the sign-in screen goes dark first, the release intro
        // starts, and the session is unlocked only once the screen is black.
        if self.welcome_pending && !crate::release_intro::unlock_held() {
            if let Some(name) = self.release_intro_due() {
                if self.start_release_intro(name, false) {
                    crate::release_intro::hold_unlock(true);
                    let dark = Duration::from_secs_f32(crate::release_intro::DARKEN + 0.05);
                    let res = self.handle.insert_source(Timer::from_duration(dark), |_, _, data| {
                        data.unlock_builtin_session();
                        crate::release_intro::hold_unlock(false);
                        TimeoutAction::Drop
                    });
                    if res.is_ok() {
                        return;
                    }
                    crate::release_intro::hold_unlock(false);
                }
            }
        }
        self.builtin_shell.locked = false;
        self.builtin_shell.lock_fx = self.wm.animations_enabled().then(|| (std::time::Instant::now(), false));
        if let Some(old) = self.builtin_shell.lock_lockout_timer.take() {
            self.handle.remove(old);
        }
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            ls.close();
        }
        self.close_power_menu();
        self.wm_focus_top_on_active_workspace();
        let handle = self.handle.clone();
        self.idle.arm_lock_timer(&handle, false);
        self.sync_idle_inhibitors();
        self.sync_wallpaper_lock_target();
        self.schedule_pointer_focus_refresh();
        info!("Built-in LockScreen unlocked");
        crate::ipc::broadcast_event(self, "unlock");
        if self.welcome_pending {
            self.launch_welcome();
        }
        self.mark_dirty();
    }

    /// Opens the modal `PowerMenu` with a 200 ms fade-in animation.
    pub fn open_power_menu(&mut self) {
        if !self.builtin_shell.is_enabled() || self.session_lock.is_locked() {
            return;
        }
        self.close_context_menu();
        self.close_dock_preview(false);
        self.close_control_center_force();
        self.close_calendar_popover();
        self.close_screenshot_ui(false);
        if self.builtin_shell.is_switcher_open() {
            self.cancel_window_switcher();
        }
        let user_name = self.wm.settings.session.user_name.clone();
        let from_lock = self.builtin_shell.locked;
        if let Some(pm) = self.builtin_shell.power_menu.as_mut() {
            pm.open(&user_name, from_lock);
        }
        let now: Duration = self.clock.now().into();
        let dur = if self.wm.animations_enabled() {
            POWER_MENU_ANIM_DURATION
        } else {
            Duration::ZERO
        };
        self.builtin_shell.power_closing = false;
        let tween = Tween::new(now, dur, 0.0, 1.0, Easing::EaseOutCubic);
        let init_p = tween.value() as f32;
        if let Some(pm) = self.builtin_shell.power_menu.as_mut() {
            pm.set_progress(init_p);
        }
        self.builtin_shell.power_anim = Some(tween);
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.set_power_open(true);
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Closes the modal `PowerMenu` with a 200 ms fade-out animation (instant when animations off).
    pub fn close_power_menu(&mut self) {
        if !self.builtin_shell.is_power_menu_visible() || self.builtin_shell.power_closing {
            return;
        }
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.set_power_open(false);
        }
        if self.wm.animations_enabled() {
            let now: Duration = self.clock.now().into();
            let cur = self
                .builtin_shell
                .power_anim
                .map(|t| t.value())
                .unwrap_or(1.0);
            self.builtin_shell.power_closing = true;
            self.builtin_shell.power_anim = Some(Tween::new(
                now,
                POWER_MENU_ANIM_DURATION,
                cur,
                0.0,
                Easing::EaseInCubic,
            ));
        } else {
            self.builtin_shell.power_closing = false;
            self.builtin_shell.power_anim = None;
            if let Some(pm) = self.builtin_shell.power_menu.as_mut() {
                pm.close();
            }
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    pub fn toggle_power_menu(&mut self) {
        if self.builtin_shell.is_power_menu_open() {
            self.close_power_menu();
        } else {
            self.open_power_menu();
        }
    }

    fn handle_power_action(&mut self, action: PowerAction) {
        if let Some(mut hook) = self.builtin_shell.power_action_hook.take() {
            hook(action);
            self.builtin_shell.power_action_hook = Some(hook);
            match action {
                PowerAction::Cancel => self.close_power_menu(),
                PowerAction::Lock | PowerAction::Sleep | PowerAction::Hibernate => {
                    self.close_power_menu();
                    self.lock_builtin_session();
                }
                PowerAction::Logout | PowerAction::Restart | PowerAction::Shutdown => {
                    self.close_power_menu();
                }
            }
            return;
        }

        match action {
            PowerAction::Cancel => {
                self.close_power_menu();
            }
            PowerAction::Lock => {
                self.close_power_menu();
                self.lock_builtin_session();
            }
            PowerAction::Logout => {
                // Signing out returns to the installer's account's sign-in screen next time.
                self.close_power_menu();
                info!("PowerMenu: Log out");
                favor_config::sound::play(favor_config::sound::event::LOGOUT);
                // The screen fades to black first; what happens behind it is never seen.
                self.run_switch_fade(1.0, Some(Box::new(|st: &mut Self| st.finish_logout())));
            }
            PowerAction::Sleep => {
                self.close_power_menu();
                self.lock_builtin_session();
                info!("PowerMenu: Sleep — locking screen and writing 'mem' to /sys/power/state");
                let _ = std::thread::Builder::new()
                    .name("favor-sleep".to_string())
                    .spawn(|| {
                        // Allow the locked frame to commit to DRM before entering suspend.
                        std::thread::sleep(Duration::from_millis(120));
                        if let Err(err) = favor_shell::power::write_sys_power_mem() {
                            warn!(%err, "Failed to suspend system via /sys/power/state");
                        }
                    });
            }
            PowerAction::Hibernate => {
                self.close_power_menu();
                self.lock_builtin_session();
                info!("PowerMenu: Hibernate — locking, then the memory image to disk");
                let _ = std::thread::Builder::new().name("favor-hibernate".to_string()).spawn(|| {
                    // Let the locked frame reach the screen first (it is what comes back).
                    std::thread::sleep(Duration::from_millis(250));
                    if let Err(err) = favor_shell::power::hibernate_or_suspend() {
                        warn!(%err, "Hibernation failed");
                    }
                });
            }
            PowerAction::Restart | PowerAction::Shutdown => {
                self.close_power_menu();
                let restart = action == PowerAction::Restart;
                info!(restart, "PowerMenu: restart / shut down — signalling PID 1 (favor-init)");
                // The shut-down sound plays out before the session goes.
                favor_config::sound::play(favor_config::sound::event::SHUTDOWN);
                let _ = std::thread::Builder::new().name("favor-poweroff".into()).spawn(move || {
                    std::thread::sleep(Duration::from_millis(900));
                    let r = if restart {
                        favor_shell::power::signal_init_restart()
                    } else {
                        favor_shell::power::signal_init_shutdown()
                    };
                    if let Err(err) = r {
                        warn!(%err, "Failed to signal PID 1 for restart / shutdown");
                    }
                });
            }
        }
    }

    /// A program was installed or removed (e.g. from Settings → Apps) while no window opened or
    /// closed: the dock rescans so a removed app's icon goes away and a new one can appear.
    fn refresh_dock_if_apps_changed(&mut self) {
        if !self.builtin_shell.dock().is_some_and(|d| d.catalog_changed()) {
            return;
        }
        let summaries = self.shell_window_summaries();
        let now: Duration = self.clock.now().into();
        if let Some(dock) = self.builtin_shell.dock_mut() {
            dock.sync_windows(&summaries, now);
        }
        self.mark_dirty();
    }

    fn schedule_sys_poll_timer(&mut self) {
        if let Some(old) = self.builtin_shell.sys_poll_timer.take() {
            self.handle.remove(old);
        }
        if !self.builtin_shell.is_enabled() || self.builtin_shell.sys_worker.is_none() {
            return;
        }
        let interval = if self.builtin_shell.is_control_center_open() {
            SYS_POLL_OPEN_INTERVAL
        } else {
            SYS_POLL_IDLE_INTERVAL
        };
        let timer = Timer::from_duration(interval);
        if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
            state.builtin_shell.sys_poll_timer = None;
            if let Some(worker) = state.builtin_shell.sys_worker.as_ref() {
                worker.send(SysCommand::RefreshPeriodic);
            }
            state.refresh_dock_if_apps_changed();
            state.schedule_sys_poll_timer();
            TimeoutAction::Drop
        }) {
            self.builtin_shell.sys_poll_timer = Some(token);
        }
    }

    /// Applies an updated `SystemStatus` snapshot to TopBar and ControlCenter.
    pub fn apply_shell_system_status(&mut self, mut status: SystemStatus) {
        // Preserve authoritative DND state owned by notifyd / shell.
        status.dnd = self.builtin_shell.system_status.dnd;
        let mut changed = self.builtin_shell.system_status != status;
        self.builtin_shell.system_status = status.clone();
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            changed |= bar.apply_system_status(&status);
        }
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            changed |= cc.apply_system_status(&status);
        }
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            changed |= ls.apply_system_status(&status);
        }
        if changed {
            self.mark_dirty();
        }
    }

    fn handle_sys_worker_event(&mut self, evt: SysEvent) {
        match evt {
            SysEvent::Status(status) => {
                use favor_config::sound::{event, play};
                let old = &self.builtin_shell.system_status;
                if let (Some(was), Some(now_pct)) = (old.battery, status.battery) {
                    if status.charging != old.charging {
                        play(if status.charging { event::POWER_PLUG } else { event::POWER_UNPLUG });
                    } else if !status.charging && was > 5 && now_pct <= 5 {
                        play(event::BATTERY_CRITICAL);
                    } else if !status.charging && was > 10 && now_pct <= 10 {
                        play(event::BATTERY_LOW);
                    }
                }
                // Network: online (Wi-Fi joined or cable in) / offline, after the first status.
                let net = |s: &favor_shell::control::SystemStatus| s.ethernet_connected || (s.wifi_on && !s.wifi_ssid.is_empty());
                if self.builtin_shell.net_status_seen && net(old) != net(&status) {
                    play(if net(&status) { event::NETWORK_UP } else { event::NETWORK_DOWN });
                }
                let wifi_just_enabled = !old.wifi_on && status.wifi_on;
                let bt_just_enabled = !old.bt_on && status.bt_on;
                self.builtin_shell.net_status_seen = true;
                self.apply_shell_system_status(status);
                if self.builtin_shell.is_control_center_open() {
                    let drawer = self
                        .builtin_shell
                        .control_center
                        .as_ref()
                        .map(ControlCenterLayer::expanded_drawer)
                        .unwrap_or(0);
                    if wifi_just_enabled && drawer == 1 {
                        if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                            worker.send(SysCommand::ScanWifi);
                        }
                    } else if bt_just_enabled && drawer == 2 {
                        if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                            worker.send(SysCommand::RefreshBtDevices);
                        }
                    }
                }
            }
            SysEvent::OsdVolume { volume, muted } => {
                self.builtin_shell.system_status.volume = volume;
                self.builtin_shell.system_status.muted = muted;
                let st = self.builtin_shell.system_status.clone();
                if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
                    bar.apply_system_status(&st);
                }
                if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                    cc.apply_system_status(&st);
                }
                self.show_osd(OsdKind::Volume, volume, muted);
            }
            SysEvent::OsdBrightness { brightness } => {
                self.builtin_shell.system_status.has_backlight = true;
                self.builtin_shell.system_status.brightness = brightness;
                let st = self.builtin_shell.system_status.clone();
                if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                    cc.apply_system_status(&st);
                }
                self.show_osd(OsdKind::Brightness, brightness, false);
            }
            SysEvent::TileError { app, title, body } => {
                self.push_local_error_banner(app, title, body);
            }
        }
    }

    /// Processes an incoming event from `favor-notifyd` (or unit tests).
    pub fn handle_notify_client_event(&mut self, evt: NotifyClientEvent) {
        let now: Duration = self.clock.now().into();
        match evt {
            NotifyClientEvent::History(notes) => {
                self.builtin_shell.notify_history.replace_all(notes);
                self.sync_calendar_notices();
            }
            NotifyClientEvent::Show(note) => {
                let cal_open = self.builtin_shell.is_calendar_open();
                self.builtin_shell
                    .notify_history
                    .upsert(note.clone(), !cal_open);
                record_notification_app(&note.app);
                if self.wm.settings.accessibility.screen_reader && !self.builtin_shell.system_status.dnd {
                    let lang = self.wm.settings.locale.language.clone();
                    crate::speech::speak(&format!("{}. {}. {}", note.app, note.summary, note.body), &lang);
                }
                let muted = self
                    .wm
                    .settings
                    .notifications
                    .muted_apps
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(&note.app));
                // Muted apps (Settings → Notifications) still land in the list, without a banner.
                let dnd = self.builtin_shell.system_status.dnd || (muted && note.urgency < 2);
                if !dnd && !self.is_session_locked() {
                    // The program's wish first (hints), then the system sound; programs that
                    // play their own (Telegram…) get none, so it is not heard twice.
                    match note.sound.as_str() {
                        "none" => {}
                        s if s.starts_with("event:") => favor_config::sound::play(&s["event:".len()..]),
                        s if s.starts_with("file:") => favor_config::sound::play_file(std::path::Path::new(&s["file:".len()..])),
                        _ => favor_config::sound::play(favor_config::sound::event::NOTIFICATION),
                    }
                }
                self.builtin_shell.banner_queue.push_remote(note, now, dnd);
                self.sync_calendar_notices();
                self.sync_banners_and_timer();
            }
            NotifyClientEvent::Close(id) => {
                self.builtin_shell.notify_history.remove(id);
                self.builtin_shell.banner_queue.close_remote(id, now);
                self.sync_calendar_notices();
                self.sync_banners_and_timer();
            }
            NotifyClientEvent::Dnd(on) => {
                self.set_shell_dnd_local(on);
            }
        }
    }

    fn set_shell_dnd_local(&mut self, on: bool) {
        let now: Duration = self.clock.now().into();
        if self.builtin_shell.system_status.dnd != on {
            self.builtin_shell.system_status.dnd = on;
            let st = self.builtin_shell.system_status.clone();
            if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
                bar.apply_system_status(&st);
            }
            if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                cc.apply_system_status(&st);
            }
            if on && self.builtin_shell.banner_queue.hide_non_critical(now) {
                self.sync_banners_and_timer();
            }
            self.mark_dirty();
        }
    }

    /// Shows a short local error banner at top-right (e.g. failed hardware toggle).
    pub fn push_local_error_banner(&mut self, app: String, title: String, body: String) {
        favor_config::sound::play(favor_config::sound::event::ERROR);
        let now: Duration = self.clock.now().into();
        self.builtin_shell
            .banner_queue
            .push_local_error(app, title, body, now);
        self.sync_banners_and_timer();
    }

    /// Synchronizes the screen-recording red indicator & elapsed timer into TopBar and ControlCenter.
    pub fn sync_recording_shell_ui(&mut self) {
        let active = self.recording.is_active();
        let elapsed = if active {
            self.recording.elapsed_secs(std::time::Instant::now())
        } else {
            0
        };
        self.builtin_shell.recording_active_ui = active;
        self.builtin_shell.recording_elapsed_ui = elapsed;
        let mut changed = false;
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            changed |= bar.set_recording(active, elapsed);
        }
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            changed |= cc.set_recording(active, elapsed);
        }
        if changed {
            self.mark_dirty();
        }
    }

    /// Opens the GNOME-style interactive Screenshot & Screen Recording overlay with ~150 ms fade.
    pub fn open_screenshot_ui(&mut self, mode: CaptureMode, kind: CaptureKind) {
        if self.is_session_locked() || self.builtin_shell.is_power_menu_open() {
            return;
        }
        if !self.builtin_shell.is_enabled() || self.builtin_shell.is_installer_mode() {
            if kind == CaptureKind::Record {
                self.toggle_screen_recording();
            } else {
                self.trigger_screenshot_full();
            }
            return;
        }
        self.close_context_menu();
        self.close_dock_preview(false);
        self.close_control_center_force();
        self.close_calendar_popover();
        if self.builtin_shell.is_switcher_open() {
            self.cancel_window_switcher();
        }
        if self.builtin_shell.is_overview_open() {
            self.close_overview(false);
        }
        self.cancel_hot_corner_charge(true);

        let target_output = self.primary_output();
        let target_name = target_output.as_ref().map(Output::name);
        let screen_label = target_output
            .as_ref()
            .map(format_output_screen_label)
            .unwrap_or_default();
        self.builtin_shell.screenshot_target_output = target_name;
        self.builtin_shell.screenshot_thumbs_dirty = true;
        self.builtin_shell.screenshot_closing = false;

        let saved_region = self.wm.settings.screenshot.last_region;
        if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
            ss.open(mode, kind, &screen_label, saved_region);
        }
        self.sync_screenshot_windows_basic();

        let now: Duration = self.clock.now().into();
        let dur = if self.wm.animations_enabled() {
            SCREENSHOT_UI_ANIM_DURATION
        } else {
            Duration::ZERO
        };
        let tween = Tween::new(now, dur, 0.0, 1.0, Easing::EaseOutCubic);
        let init_p = tween.value() as f32;
        if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
            ss.set_progress(init_p);
        }
        self.builtin_shell.screenshot_anim = Some(tween);

        if let Some(keyboard) = self.seat.get_keyboard() {
            if !keyboard.is_grabbed() {
                keyboard.set_focus(
                    self,
                    Some(KeyboardFocusTarget::ShellLayer(ShellLayerId::Screenshot)),
                    SCOUNTER.next_serial(),
                );
            }
        }
        self.wm.cursor_override = (mode == CaptureMode::Region).then_some(CursorIcon::Crosshair);
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Closes the interactive Screenshot UI overlay (instant when `animate == false` or animations off).
    pub fn close_screenshot_ui(&mut self, animate: bool) {
        if !self.builtin_shell.is_screenshot_ui_visible() {
            return;
        }
        self.wm.cursor_override = None;
        self.builtin_shell.screenshot_thumbs_dirty = false;
        if animate && self.wm.animations_enabled() {
            if self.builtin_shell.screenshot_closing {
                return;
            }
            let now: Duration = self.clock.now().into();
            let cur = self
                .builtin_shell
                .screenshot_anim
                .map(|t| t.value())
                .unwrap_or(1.0);
            self.builtin_shell.screenshot_closing = true;
            self.builtin_shell.screenshot_anim = Some(Tween::new(
                now,
                SCREENSHOT_UI_ANIM_DURATION,
                cur,
                0.0,
                Easing::EaseInCubic,
            ));
        } else {
            self.builtin_shell.screenshot_closing = false;
            self.builtin_shell.screenshot_anim = None;
            if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                ss.close();
            }
        }
        self.wm_focus_top_on_active_workspace();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Selects the output under `global_pos` when picking a screen in multi-monitor Screen mode.
    pub fn select_screenshot_output_at(&mut self, global_pos: Point<f64, Logical>) {
        let Some(output) = self
            .space
            .outputs()
            .find(|o| {
                self.space
                    .output_geometry(o)
                    .is_some_and(|g| g.to_f64().contains(global_pos))
            })
            .cloned()
        else {
            return;
        };
        let name = output.name();
        let label = format_output_screen_label(&output);
        self.builtin_shell.screenshot_target_output = Some(name);
        if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
            ss.set_screen_label(&label, true);
        }
        self.mark_dirty();
    }

    /// Starts the ~120 ms white capture flash over `local_rect` (or full output if `None`),
    /// respecting the system Animations toggle.
    pub fn trigger_screenshot_flash(
        &mut self,
        output_name: &str,
        local_rect: Option<Rectangle<i32, Logical>>,
    ) {
        if !self.wm.animations_enabled() {
            self.builtin_shell.screenshot_flash_anim = None;
            return;
        }
        let now: Duration = self.clock.now().into();
        self.builtin_shell.screenshot_flash_output = Some(output_name.to_string());
        self.builtin_shell.screenshot_flash_rect = local_rect;
        self.builtin_shell.screenshot_flash_anim = Some(Tween::new(
            now,
            SCREENSHOT_FLASH_DURATION,
            1.0,
            0.0,
            Easing::EaseOutCubic,
        ));
        self.mark_dirty();
    }

    /// Shows a localized "Screenshot saved" notification with thumbnail and Open / Show in folder /
    /// Copy action buttons.
    pub fn push_screenshot_saved_notification(&mut self, path: &Path) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let lang = self.wm.settings.locale.language.as_str();
        let (app, summary, open_lbl, folder_lbl, copy_lbl) = if lang.starts_with("uk") {
            (
                "Знімок екрана",
                "Знімок екрана збережено",
                "Відкрити",
                "Показати в папці",
                "Копіювати",
            )
        } else if lang.starts_with("en") {
            (
                "Screenshot",
                "Screenshot saved",
                "Open",
                "Show in folder",
                "Copy",
            )
        } else {
            (
                "Снимок экрана",
                "Снимок экрана сохранён",
                "Открыть",
                "Показать в папке",
                "Копировать",
            )
        };
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let unix_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let note = NotifyNote {
            id: 0,
            app: app.to_string(),
            icon: path.to_string_lossy().into_owned(),
            summary: summary.to_string(),
            body: file_name,
            actions: vec![
                ("open".to_string(), open_lbl.to_string()),
                ("folder".to_string(), folder_lbl.to_string()),
                ("copy".to_string(), copy_lbl.to_string()),
            ],
            urgency: 1,
            timeout_ms: 6000,
            time: unix_now,
            sound: String::new(),
        };
        let now: Duration = self.clock.now().into();
        let id = self.builtin_shell.banner_queue.push_local_note(note.clone(), now);
        let mut hist_note = note;
        hist_note.id = id;
        self.builtin_shell
            .notify_history
            .upsert(hist_note, !self.builtin_shell.is_calendar_open());
        if self.builtin_shell.local_media_notices.len() >= 64 {
            self.builtin_shell.local_media_notices.clear();
        }
        self.builtin_shell.local_media_notices.insert(
            id,
            LocalMediaNotice {
                path: path.to_path_buf(),
                is_video: false,
            },
        );
        self.sync_calendar_notices();
        self.sync_banners_and_timer();
    }

    /// Shows a localized notification when a screenshot fails.
    pub fn push_screenshot_error_notification(&mut self, err: &str) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let lang = self.wm.settings.locale.language.as_str();
        let (app, title) = if lang.starts_with("uk") {
            ("Знімок екрана", "Не вдалося зробити знімок")
        } else if lang.starts_with("en") {
            ("Screenshot", "Screenshot failed")
        } else {
            ("Снимок экрана", "Не удалось сделать снимок")
        };
        self.push_local_error_banner(app.to_string(), title.to_string(), err.to_string());
    }

    /// Shows a localized notification when a screen recording finishes (or stops due to low disk).
    pub fn push_recording_finished_notification(&mut self, summary: &favor_record::RecordingSummary) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let lang = self.wm.settings.locale.language.as_str();
        let (app, saved_title, low_disk_title, err_title, open_lbl, folder_lbl) =
            if lang.starts_with("uk") {
                (
                    "Запис екрана",
                    "Запис екрана збережено",
                    "Запис зупинено: недостатньо місця на диску",
                    "Помилка запису екрана",
                    "Відкрити",
                    "Показати в папці",
                )
            } else if lang.starts_with("en") {
                (
                    "Screen recording",
                    "Screencast saved",
                    "Recording stopped: low disk space",
                    "Screen recording error",
                    "Open",
                    "Show in folder",
                )
            } else {
                (
                    "Запись экрана",
                    "Запись экрана сохранена",
                    "Запись остановлена: недостаточно места на диске",
                    "Ошибка записи экрана",
                    "Открыть",
                    "Показать в папке",
                )
            };

        let file_name = summary
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| summary.path.to_string_lossy().into_owned());

        let (title, body, icon, urgency) = match &summary.reason {
            favor_record::StopReason::UserRequested => {
                (saved_title.to_string(), file_name, "video-x-generic", 1u8)
            }
            favor_record::StopReason::LowDiskSpace => {
                (low_disk_title.to_string(), file_name, "dialog-warning", 2u8)
            }
            favor_record::StopReason::Error(msg) => {
                (err_title.to_string(), msg.clone(), "dialog-error", 1u8)
            }
        };

        let actions = if summary.frames_written > 0 && summary.path.exists() {
            vec![
                ("open".to_string(), open_lbl.to_string()),
                ("folder".to_string(), folder_lbl.to_string()),
            ]
        } else {
            Vec::new()
        };

        let unix_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let note = NotifyNote {
            id: 0,
            app: app.to_string(),
            icon: icon.to_string(),
            summary: title,
            body,
            actions,
            urgency,
            timeout_ms: 6000,
            time: unix_now,
            sound: String::new(),
        };
        let now: Duration = self.clock.now().into();
        let id = self.builtin_shell.banner_queue.push_local_note(note.clone(), now);
        let mut hist_note = note;
        hist_note.id = id;
        self.builtin_shell
            .notify_history
            .upsert(hist_note, !self.builtin_shell.is_calendar_open());
        if summary.frames_written > 0 {
            if self.builtin_shell.local_media_notices.len() >= 64 {
                self.builtin_shell.local_media_notices.clear();
            }
            self.builtin_shell.local_media_notices.insert(
                id,
                LocalMediaNotice {
                    path: summary.path.clone(),
                    is_video: true,
                },
            );
        }
        self.sync_calendar_notices();
        self.sync_banners_and_timer();
    }

    /// Shows a localized error notification when screen recording fails to start or finalize.
    pub fn push_recording_error_notification(&mut self, err: &str) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let lang = self.wm.settings.locale.language.as_str();
        let (app, title) = if lang.starts_with("uk") {
            ("Запис екрана", "Не вдалося записати екран")
        } else if lang.starts_with("en") {
            ("Screen recording", "Screen recording failed")
        } else {
            ("Запись экрана", "Не удалось записать экран")
        };
        self.push_local_error_banner(app.to_string(), title.to_string(), err.to_string());
    }

    fn sync_screenshot_windows_basic(&mut self) {
        let active_ws = self.wm.workspaces.active();
        let mut inputs = Vec::new();
        for win in self.wm.visible_windows_on_workspace(active_ws) {
            if !win.window.alive() {
                continue;
            }
            let sz = win.frame_rect().size;
            if sz.w <= 0 || sz.h <= 0 {
                continue;
            }
            let (app_id, title) = win.window.app_id_and_title();
            let display_title = if !title.is_empty() { title } else { app_id.clone() };
            inputs.push(ScreenshotWindowInput {
                id: win.id,
                app_id,
                title: display_title,
                size: (sz.w as f32, sz.h as f32),
                thumb: None,
            });
        }
        let preferred = self.wm.active_window_id;
        if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
            ss.set_draw_window_content(true);
            ss.sync_windows(&inputs, preferred);
        }
    }

    fn apply_screenshot_cursor_hint(&mut self, hint: ScreenshotCursor) {
        self.wm.cursor_override = match hint {
            ScreenshotCursor::Default => None,
            ScreenshotCursor::Crosshair => Some(CursorIcon::Crosshair),
            ScreenshotCursor::Move => Some(CursorIcon::Move),
            ScreenshotCursor::NwseResize => Some(CursorIcon::NwseResize),
            ScreenshotCursor::NeswResize => Some(CursorIcon::NeswResize),
            ScreenshotCursor::NsResize => Some(CursorIcon::NsResize),
            ScreenshotCursor::EwResize => Some(CursorIcon::EwResize),
        };
    }

    fn update_screenshot_cursor(&mut self, global_pos: Point<f64, Logical>) {
        if !self.builtin_shell.is_screenshot_ui_open() {
            return;
        }
        let out_geo = self.builtin_shell.last_output_geo;
        let local_x = (global_pos.x - out_geo.loc.x as f64) as f32;
        let local_y = (global_pos.y - out_geo.loc.y as f64) as f32;
        self.update_screenshot_cursor_local(local_x, local_y);
    }

    fn update_screenshot_cursor_local(&mut self, local_x: f32, local_y: f32) {
        if !self.builtin_shell.is_screenshot_ui_open() {
            return;
        }
        let hint = self
            .builtin_shell
            .screenshot_ui
            .as_ref()
            .map(|ss| ss.cursor_at(local_x, local_y))
            .unwrap_or(ScreenshotCursor::Default);
        self.apply_screenshot_cursor_hint(hint);
    }

    fn update_screenshot_cursor_from_layer(&mut self) {
        if !self.builtin_shell.is_screenshot_ui_open() {
            return;
        }
        let hint = self
            .builtin_shell
            .screenshot_ui
            .as_ref()
            .map(ScreenshotLayer::cursor_at_last_pointer)
            .unwrap_or(ScreenshotCursor::Default);
        self.apply_screenshot_cursor_hint(hint);
    }

    fn handle_screenshot_action(&mut self, action: ScreenshotAction) {
        match action {
            ScreenshotAction::Cancel => {
                self.close_screenshot_ui(true);
            }
            ScreenshotAction::ShowPointerChanged(show) => {
                if self.wm.settings.screenshot.show_pointer != show {
                    self.wm.settings.screenshot.show_pointer = show;
                    let _ = self.wm.save_settings();
                }
            }
            ScreenshotAction::RegionChanged(rect) => {
                let arr = [
                    rect.x.round() as i32,
                    rect.y.round() as i32,
                    rect.w.round() as i32,
                    rect.h.round() as i32,
                ];
                if self.wm.settings.screenshot.last_region != Some(arr) {
                    self.wm.settings.screenshot.last_region = Some(arr);
                    let _ = self.wm.save_settings();
                }
            }
            ScreenshotAction::ModeChanged(mode) => {
                if mode == CaptureMode::Window {
                    self.builtin_shell.screenshot_thumbs_dirty = true;
                    self.sync_screenshot_windows_basic();
                }
                self.update_screenshot_cursor_from_layer();
                self.mark_dirty();
            }
            ScreenshotAction::KindChanged(_) => {
                self.mark_dirty();
            }
            ScreenshotAction::ScreenClicked { .. } => {
                let outputs: Vec<Output> = self.space.outputs().cloned().collect();
                if outputs.len() > 1 {
                    let cur = self.builtin_shell.screenshot_target_output.as_deref();
                    let next_idx = cur
                        .and_then(|name| outputs.iter().position(|o| o.name() == name))
                        .map(|i| (i + 1) % outputs.len())
                        .unwrap_or(0);
                    let next_out = &outputs[next_idx];
                    let label = format_output_screen_label(next_out);
                    self.builtin_shell.screenshot_target_output = Some(next_out.name());
                    if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                        ss.set_screen_label(&label, true);
                    }
                    self.mark_dirty();
                }
            }
            ScreenshotAction::Capture {
                mode,
                kind,
                region,
                window_id,
                show_pointer,
            } => {
                // Persist last selection & pointer preference before closing.
                let mut settings_dirty = false;
                if self.wm.settings.screenshot.show_pointer != show_pointer {
                    self.wm.settings.screenshot.show_pointer = show_pointer;
                    settings_dirty = true;
                }
                if mode == CaptureMode::Region {
                    let arr = [
                        region.x.round() as i32,
                        region.y.round() as i32,
                        region.w.round() as i32,
                        region.h.round() as i32,
                    ];
                    if self.wm.settings.screenshot.last_region != Some(arr) {
                        self.wm.settings.screenshot.last_region = Some(arr);
                        settings_dirty = true;
                    }
                }
                if settings_dirty {
                    let _ = self.wm.save_settings();
                }

                let target_output_name = self
                    .builtin_shell
                    .screenshot_target_output
                    .clone()
                    .or_else(|| self.primary_output().map(|o| o.name()))
                    .unwrap_or_default();

                // Close Screenshot UI immediately so scrim/pill never appear in captured pixels.
                self.close_screenshot_ui(false);

                let logical_region = Rectangle::new(
                    Point::from((region.x.round() as i32, region.y.round() as i32)),
                    Size::from((region.w.round().max(2.0) as i32, region.h.round().max(2.0) as i32)),
                );

                match kind {
                    CaptureKind::Screenshot => match mode {
                        CaptureMode::Region => {
                            if !target_output_name.is_empty() {
                                self.trigger_screenshot_region_on_output(
                                    &target_output_name,
                                    logical_region,
                                    show_pointer,
                                );
                            }
                        }
                        CaptureMode::Screen => {
                            if !target_output_name.is_empty() {
                                self.trigger_screenshot_output(&target_output_name, show_pointer);
                            } else {
                                self.trigger_screenshot_full();
                            }
                        }
                        CaptureMode::Window => {
                            if let Some(wid) = window_id {
                                self.trigger_screenshot_window(wid);
                            } else if !target_output_name.is_empty() {
                                self.trigger_screenshot_output(&target_output_name, show_pointer);
                            }
                        }
                    },
                    CaptureKind::Record => {
                        let rec_target = match mode {
                            CaptureMode::Region => RecordTarget::Output {
                                output_name: target_output_name,
                                crop: Some(logical_region),
                            },
                            CaptureMode::Screen => RecordTarget::Output {
                                output_name: target_output_name,
                                crop: None,
                            },
                            CaptureMode::Window => {
                                if let Some(wid) = window_id {
                                    let win_out = self
                                        .wm
                                        .window_by_id(wid)
                                        .and_then(|w| {
                                            self.space
                                                .outputs_for_element(&w.window)
                                                .first()
                                                .map(Output::name)
                                        })
                                        .unwrap_or(target_output_name);
                                    RecordTarget::Window {
                                        output_name: win_out,
                                        window_id: wid,
                                    }
                                } else {
                                    RecordTarget::Output {
                                        output_name: target_output_name,
                                        crop: None,
                                    }
                                }
                            }
                        };
                        if let Err(err) = self.start_screen_recording(rec_target, show_pointer, None)
                        {
                            warn!(%err, "Failed to start screen recording from Screenshot UI");
                            self.push_recording_error_notification(&err);
                        }
                    }
                }
            }
        }
    }

    /// Handles an automatic update notification emitted by the background updater thread.
    pub fn handle_auto_update_event(&mut self, evt: crate::auto_update::AutoUpdateEvent) {
        if !self.builtin_shell.is_enabled() || self.builtin_shell.is_installer_mode() {
            return;
        }
        let lang = self.wm.settings.locale.language.as_str();
        let unix_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let (kind, app, summary, body, actions, timeout_ms) = match evt {
            crate::auto_update::AutoUpdateEvent::UpdateAvailable { version } => {
                let (app, summary, body, open_lbl) = if lang.starts_with("uk") {
                    (
                        "Оновлення",
                        format!("Доступне оновлення {version}"),
                        "Відкрийте «Налаштування → Оновлення», щоб встановити.".to_string(),
                        "Відкрити",
                    )
                } else if lang.starts_with("en") {
                    (
                        "Updates",
                        format!("Update {version} available"),
                        "Open Settings → Updates to install.".to_string(),
                        "Open",
                    )
                } else {
                    (
                        "Обновления",
                        format!("Доступно обновление {version}"),
                        "Откройте «Настройки → Обновления», чтобы установить.".to_string(),
                        "Открыть",
                    )
                };
                (
                    LocalUpdateNotice::Available,
                    app.to_string(),
                    summary,
                    body,
                    vec![("open_updates".to_string(), open_lbl.to_string())],
                    8000,
                )
            }
            crate::auto_update::AutoUpdateEvent::UpdateReady { version } => {
                let (app, summary, body, restart_lbl) = if lang.starts_with("uk") {
                    (
                        "Оновлення",
                        format!("Оновлення {version} готове"),
                        format!("Оновлення {version} готове — перезавантажте компʼютер"),
                        "Перезавантажити",
                    )
                } else if lang.starts_with("en") {
                    (
                        "Updates",
                        format!("Update {version} ready"),
                        format!("Update {version} is ready — restart your computer"),
                        "Restart",
                    )
                } else {
                    (
                        "Обновления",
                        format!("Обновление {version} готово"),
                        format!("Обновление {version} готово — перезагрузите компьютер"),
                        "Перезагрузить",
                    )
                };
                (
                    LocalUpdateNotice::Ready,
                    app.to_string(),
                    summary,
                    body,
                    vec![("restart".to_string(), restart_lbl.to_string())],
                    10_000,
                )
            }
        };

        let note = NotifyNote {
            id: 0,
            app,
            icon: "system-software-update".to_string(),
            summary,
            body,
            actions,
            urgency: 1,
            timeout_ms,
            time: unix_now,
            sound: String::new(),
        };
        let now: Duration = self.clock.now().into();
        let dnd = self.builtin_shell.system_status.dnd;
        let id = if dnd {
            // Respect Do Not Disturb for the pop-up banner, still record in notification center.
            let mut hist = note;
            let alloc = self.builtin_shell.banner_queue.push_local_note(hist.clone(), now);
            self.builtin_shell.banner_queue.close(alloc, true, now);
            hist.id = alloc;
            self.builtin_shell
                .notify_history
                .upsert(hist, !self.builtin_shell.is_calendar_open());
            alloc
        } else {
            if !self.is_session_locked() {
                favor_config::sound::play(favor_config::sound::event::NOTIFICATION);
            }
            let alloc = self.builtin_shell.banner_queue.push_local_note(note.clone(), now);
            let mut hist = note;
            hist.id = alloc;
            self.builtin_shell
                .notify_history
                .upsert(hist, !self.builtin_shell.is_calendar_open());
            alloc
        };
        if self.builtin_shell.local_update_notices.len() >= 32 {
            self.builtin_shell.local_update_notices.clear();
        }
        self.builtin_shell.local_update_notices.insert(id, kind);
        self.sync_calendar_notices();
        self.sync_banners_and_timer();
    }

    fn handle_local_update_action(&mut self, id: u32, key: &str) {
        let Some(kind) = self.builtin_shell.local_update_notices.remove(&id) else {
            return;
        };
        match (kind, key) {
            (LocalUpdateNotice::Ready, "restart") => {
                self.handle_power_action(PowerAction::Restart);
            }
            _ => {
                self.spawn_shell_command(&[
                    "favor-settings".to_string(),
                    "--page".to_string(),
                    "updates".to_string(),
                ]);
            }
        }
    }

    fn handle_local_media_action(&mut self, id: u32, key: &str) {
        let Some(meta) = self.builtin_shell.local_media_notices.get(&id).cloned() else {
            return;
        };
        match key {
            "open" | "default" => {
                let path_str = meta.path.to_string_lossy().into_owned();
                if meta.is_video {
                    self.spawn_shell_command(&["xdg-open".to_string(), path_str]);
                } else {
                    self.spawn_shell_command(&["favor-viewer".to_string(), path_str]);
                }
            }
            "folder" => {
                let dir = meta
                    .path
                    .parent()
                    .unwrap_or(Path::new("/"))
                    .to_string_lossy()
                    .into_owned();
                self.spawn_shell_command(&["favor-files".to_string(), dir]);
            }
            "copy" if !meta.is_video => {
                self.copy_png_file_to_clipboard(&meta.path);
            }
            _ => {}
        }
    }

    fn sync_calendar_notices(&mut self) {
        let notes: Vec<_> = self
            .builtin_shell
            .notify_history
            .items()
            .iter()
            .cloned()
            .collect();
        let unread = self.builtin_shell.notify_history.unread();
        if let Some(cal) = self.builtin_shell.calendar.as_mut() {
            cal.set_notices(&notes);
        }
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.set_unread(unread);
        }
        self.mark_dirty();
    }

    fn sync_banners_and_timer(&mut self) {
        if let Some(old) = self.builtin_shell.banner_expiry_timer.take() {
            self.handle.remove(old);
        }
        let now: Duration = self.clock.now().into();
        let visible = self.builtin_shell.banner_queue.visible().to_vec();
        if let Some(bn) = self.builtin_shell.banner.as_mut() {
            bn.sync_banners(&visible);
        }
        if let Some(delay) = self.builtin_shell.banner_queue.next_expiry(now) {
            let timer = Timer::from_duration(delay.max(Duration::from_millis(20)));
            if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
                state.builtin_shell.banner_expiry_timer = None;
                let t: Duration = state.clock.now().into();
                state.builtin_shell.banner_queue.tick(t);
                state.sync_banners_and_timer();
                TimeoutAction::Drop
            }) {
                self.builtin_shell.banner_expiry_timer = Some(token);
            }
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Opens `ControlCenter` with a 180 ms scale (0.96→1) & opacity animation.
    pub fn open_control_center(&mut self) {
        if !self.builtin_shell.is_enabled()
            || self.builtin_shell.is_installer_mode()
            || self.is_session_locked()
        {
            return;
        }
        self.close_context_menu();
        self.close_dock_preview(false);
        self.close_calendar_popover();
        if self.builtin_shell.is_switcher_open() {
            self.cancel_window_switcher();
        }
        let st = self.builtin_shell.system_status.clone();
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            cc.apply_system_status(&st);
            cc.open();
        }
        let now: Duration = self.clock.now().into();
        let dur = if self.wm.animations_enabled() {
            POPOVER_ANIM_DURATION
        } else {
            Duration::ZERO
        };
        self.builtin_shell.control_closing = false;
        self.builtin_shell.control_anim = Some(Tween::new(now, dur, 0.0, 1.0, Easing::EaseOutCubic));
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.set_popover_states(true, false);
        }
        if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
            worker.send(SysCommand::RefreshAll);
        }
        self.schedule_sys_poll_timer();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Routes keyboard focus to `ControlCenter` while its inline Wi-Fi password field is active,
    /// and restores focus to the previous window once dismissed.
    fn set_control_center_keyboard_focus(&mut self, active: bool) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if active {
            if self.builtin_shell.control_prev_focus_window.is_none() {
                self.builtin_shell.control_prev_focus_window = self.wm.active_window_id;
            }
            if !keyboard.is_grabbed() {
                keyboard.set_focus(
                    self,
                    Some(KeyboardFocusTarget::ShellLayer(ShellLayerId::ControlCenter)),
                    SCOUNTER.next_serial(),
                );
            }
        } else {
            let prev = self.builtin_shell.control_prev_focus_window.take();
            if keyboard.current_focus()
                == Some(KeyboardFocusTarget::ShellLayer(ShellLayerId::ControlCenter))
            {
                let active_ws = self.wm.workspaces.active();
                let can_restore = prev.is_some_and(|id| {
                    self.wm
                        .window_by_id(id)
                        .is_some_and(|w| w.workspace == active_ws && !w.minimized && w.window.alive())
                });
                if can_restore {
                    if let Some(id) = prev {
                        let _ = self.wm_focus_window(id);
                    }
                } else {
                    self.wm_focus_top_on_active_workspace();
                }
            }
        }
    }

    /// Collapses an expanded inline Wi-Fi/Bluetooth list (or password prompt) first when Escape is
    /// pressed; closes `ControlCenter` once already collapsed.
    pub fn close_control_center(&mut self) {
        if !self.builtin_shell.is_control_center_visible() || self.builtin_shell.control_closing {
            return;
        }
        let collapsed = self
            .builtin_shell
            .control_center
            .as_mut()
            .is_some_and(ControlCenterLayer::collapse_on_escape);
        if collapsed {
            self.drain_shell_actions();
            self.mark_dirty();
            self.sync_shell_slint_timer();
            return;
        }
        self.close_control_center_force();
    }

    /// Unconditionally closes `ControlCenter` with a 180 ms fade/scale-out animation
    /// (instant when animations off).
    fn close_control_center_force(&mut self) {
        if !self.builtin_shell.is_control_center_visible() || self.builtin_shell.control_closing {
            return;
        }
        self.set_control_center_keyboard_focus(false);
        let cal_open = self.builtin_shell.is_calendar_open();
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.set_popover_states(false, cal_open);
        }
        if self.wm.animations_enabled() {
            let now: Duration = self.clock.now().into();
            let cur = self
                .builtin_shell
                .control_anim
                .map(|t| t.value())
                .unwrap_or(1.0);
            self.builtin_shell.control_closing = true;
            self.builtin_shell.control_anim = Some(Tween::new(
                now,
                POPOVER_ANIM_DURATION,
                cur,
                0.0,
                Easing::EaseInCubic,
            ));
        } else {
            self.builtin_shell.control_closing = false;
            self.builtin_shell.control_anim = None;
            if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                cc.close();
            }
        }
        self.schedule_sys_poll_timer();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    pub fn toggle_control_center(&mut self) {
        if self.builtin_shell.is_control_center_open() {
            self.close_control_center_force();
        } else {
            self.open_control_center();
        }
    }

    /// Opens `CalendarPopover` (resetting to today's month and clearing the unread dot).
    pub fn open_calendar_popover(&mut self) {
        if !self.builtin_shell.is_enabled()
            || self.builtin_shell.is_installer_mode()
            || self.is_session_locked()
        {
            return;
        }
        self.close_context_menu();
        self.close_dock_preview(false);
        self.close_control_center_force();
        if self.builtin_shell.is_switcher_open() {
            self.cancel_window_switcher();
        }
        self.builtin_shell.notify_history.mark_all_read();
        let notes: Vec<_> = self
            .builtin_shell
            .notify_history
            .items()
            .iter()
            .cloned()
            .collect();
        if let Some(cal) = self.builtin_shell.calendar.as_mut() {
            cal.set_notices(&notes);
            cal.open();
        }
        let now: Duration = self.clock.now().into();
        let dur = if self.wm.animations_enabled() {
            POPOVER_ANIM_DURATION
        } else {
            Duration::ZERO
        };
        self.builtin_shell.calendar_closing = false;
        self.builtin_shell.calendar_anim = Some(Tween::new(now, dur, 0.0, 1.0, Easing::EaseOutCubic));
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.set_unread(0);
            bar.set_popover_states(false, true);
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Closes `CalendarPopover`.
    pub fn close_calendar_popover(&mut self) {
        if !self.builtin_shell.is_calendar_visible() || self.builtin_shell.calendar_closing {
            return;
        }
        let cc_open = self.builtin_shell.is_control_center_open();
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.set_popover_states(cc_open, false);
        }
        if self.wm.animations_enabled() {
            let now: Duration = self.clock.now().into();
            let cur = self
                .builtin_shell
                .calendar_anim
                .map(|t| t.value())
                .unwrap_or(1.0);
            self.builtin_shell.calendar_closing = true;
            self.builtin_shell.calendar_anim = Some(Tween::new(
                now,
                POPOVER_ANIM_DURATION,
                cur,
                0.0,
                Easing::EaseInCubic,
            ));
        } else {
            self.builtin_shell.calendar_closing = false;
            self.builtin_shell.calendar_anim = None;
            if let Some(cal) = self.builtin_shell.calendar.as_mut() {
                cal.close();
            }
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    pub fn toggle_calendar_popover(&mut self) {
        if self.builtin_shell.is_calendar_open() {
            self.close_calendar_popover();
        } else {
            self.open_calendar_popover();
        }
    }

    /// Displays the volume/brightness OSD above the dock and auto-hides after 1.5 s.
    pub fn show_osd(&mut self, kind: OsdKind, value: f32, muted: bool) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        if let Some(old) = self.builtin_shell.osd_hide_timer.take() {
            self.handle.remove(old);
        }
        if let Some(osd) = self.builtin_shell.osd.as_mut() {
            osd.show(kind, value, muted);
        }
        let timer = Timer::from_duration(OSD_DISPLAY_DURATION);
        if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
            state.builtin_shell.osd_hide_timer = None;
            if let Some(osd) = state.builtin_shell.osd.as_mut() {
                osd.hide();
            }
            state.mark_dirty();
            TimeoutAction::Drop
        }) {
            self.builtin_shell.osd_hide_timer = Some(token);
        }
        self.mark_dirty();
    }

    /// The laptop lid was closed: Settings → Power decides (on battery or plugged in). With an
    /// external monitor the laptop keeps working with the lid closed, as on every desktop OS.
    pub fn on_lid_closed(&mut self) {
        use favor_config::LidAction;
        if self.space.outputs().count() > 1 {
            info!("Lid closed with an external monitor: nothing to do");
            return;
        }
        let st = &self.builtin_shell.system_status;
        let on_battery = st.battery.is_some() && !st.charging;
        let p = &self.wm.settings.power;
        let action = if on_battery { p.lid_battery } else { p.lid_ac };
        info!(?action, on_battery, "Lid closed");
        match action {
            LidAction::Nothing => {}
            LidAction::Lock => self.lock_builtin_session(),
            LidAction::ScreenOff => self.screen_off_now(),
            LidAction::Shutdown => {
                let _ = favor_shell::power::signal_init_shutdown();
            }
            LidAction::Suspend | LidAction::Hibernate => {
                self.lock_builtin_session();
                let hibernate = action == LidAction::Hibernate;
                let _ = std::thread::Builder::new().name("favor-lid".into()).spawn(move || {
                    // The locked frame reaches the screen before the machine sleeps.
                    std::thread::sleep(Duration::from_millis(150));
                    let r = if hibernate {
                        favor_shell::power::hibernate_or_suspend()
                    } else {
                        favor_shell::power::write_sys_power_mem()
                    };
                    if let Err(err) = r {
                        warn!(%err, "Lid: could not suspend / hibernate");
                    }
                });
            }
        }
    }

    /// Keyboard backlight keys: one level up / down, or on/off (off ↔ the last level, or max).
    pub fn handle_kbd_backlight(&mut self, dir: i32) {
        static LAST_ON: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        // The level as last read by the status worker (reading the LED here can hang the
        // compositor on laptops whose backlight is behind the embedded controller).
        let Some((cur, max)) = self.builtin_shell.system_status.kbd_light else { return };
        let next = match dir {
            0 if cur > 0 => {
                LAST_ON.store(cur, std::sync::atomic::Ordering::Relaxed);
                0
            }
            0 => match LAST_ON.load(std::sync::atomic::Ordering::Relaxed) {
                0 => max,
                l => l.min(max),
            },
            d if d > 0 => (cur + 1).min(max),
            _ => cur.saturating_sub(1),
        };
        if next != cur {
            favor_sys::hardware::set_kbd_backlight_async(next);
        }
        // The quick-settings slider follows the keys at once.
        self.builtin_shell.system_status.kbd_light = Some((next, max));
        let st = self.builtin_shell.system_status.clone();
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            cc.apply_system_status(&st);
        }
        self.show_osd(OsdKind::KbdBacklight, next as f32 * 100.0 / max as f32, false);
    }

    /// Shows the keyboard layouts in the middle of the screen with the active one lit (on every
    /// layout switch, for the OSD time).
    pub fn show_layout_osd(&mut self) {
        if !self.builtin_shell.is_enabled() || self.is_session_locked() {
            return;
        }
        let codes = self.wm.input_config.layouts.clone();
        if codes.len() < 2 {
            return;
        }
        let tiles: Vec<(String, String)> = codes.iter().map(|c| (c.to_uppercase(), layout_display_name(c))).collect();
        let current = (self.active_layout_index as usize).min(codes.len() - 1);
        if let Some(old) = self.builtin_shell.osd_hide_timer.take() {
            self.handle.remove(old);
        }
        if let Some(osd) = self.builtin_shell.osd.as_mut() {
            osd.show_layouts(&tiles, current);
        }
        let timer = Timer::from_duration(OSD_DISPLAY_DURATION);
        if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
            state.builtin_shell.osd_hide_timer = None;
            if let Some(osd) = state.builtin_shell.osd.as_mut() {
                osd.hide();
            }
            state.mark_dirty();
            TimeoutAction::Drop
        }) {
            self.builtin_shell.osd_hide_timer = Some(token);
        }
        self.mark_dirty();
    }

    /// Handles hardware Volume Up / Volume Down keys with OSD feedback.
    pub fn handle_volume_step(&mut self, delta_pct: i32) {
        let next = (self.builtin_shell.system_status.volume + delta_pct as f32).clamp(0.0, 100.0);
        let muted = self.builtin_shell.system_status.muted;
        self.builtin_shell.system_status.volume = next;
        let st = self.builtin_shell.system_status.clone();
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.apply_system_status(&st);
        }
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            cc.apply_system_status(&st);
        }
        self.show_osd(OsdKind::Volume, next, muted);
        if !muted && delta_pct != 0 {
            favor_config::sound::play(favor_config::sound::event::VOLUME);
        }
        if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
            worker.send(SysCommand::StepVolume {
                delta_pct,
                show_osd: true,
            });
        }
    }

    /// Handles hardware Volume Mute key with OSD feedback.
    pub fn handle_volume_mute(&mut self) {
        let next_muted = !self.builtin_shell.system_status.muted;
        let vol = self.builtin_shell.system_status.volume;
        self.builtin_shell.system_status.muted = next_muted;
        let st = self.builtin_shell.system_status.clone();
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.apply_system_status(&st);
        }
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            cc.apply_system_status(&st);
        }
        self.show_osd(OsdKind::Volume, vol, next_muted);
        if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
            worker.send(SysCommand::ToggleMute { show_osd: true });
        }
    }

    /// Handles hardware Brightness Up / Brightness Down keys with OSD feedback.
    pub fn handle_brightness_step(&mut self, delta_pct: i32) {
        if self.builtin_shell.system_status.has_backlight {
            let next =
                (self.builtin_shell.system_status.brightness + delta_pct as f32).clamp(5.0, 100.0);
            self.builtin_shell.system_status.brightness = next;
            let st = self.builtin_shell.system_status.clone();
            if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                cc.apply_system_status(&st);
            }
            self.show_osd(OsdKind::Brightness, next, false);
        }
        if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
            worker.send(SysCommand::StepBrightness {
                delta_pct,
                show_osd: true,
            });
        }
    }

    /// Collects window summaries for the dock (ordered bottom-to-top in WM stacking order).
    pub fn shell_window_summaries(&self) -> Vec<WindowSummary> {
        self.wm
            .windows
            .iter()
            .filter(|w| w.window.alive())
            .map(|w| {
                let (app_id, title) = w.window.app_id_and_title();
                WindowSummary {
                    id: w.id,
                    app_id,
                    title,
                    workspace: w.workspace,
                    minimized: w.minimized,
                    focused: self.wm.active_window_id == Some(w.id) && !w.minimized,
                }
            })
            .collect()
    }

    /// Returns `(ShellLayerId, top_left_global)` if `pos` hits an above-windows built-in shell
    /// layer (`ContextMenu`, `TopBar`, or visible `Dock`).
    pub fn shell_layer_under(
        &self,
        output: &Output,
        output_geo: Rectangle<i32, Logical>,
        pos: Point<f64, Logical>,
    ) -> Option<(ShellLayerId, Point<f64, Logical>)> {
        if !self.builtin_shell.is_enabled() {
            return None;
        }
        let primary = self.shell_primary_output_name();
        if !self.builtin_shell.is_panel_output(output, primary.as_deref()) {
            return None;
        }
        let local_x = (pos.x - output_geo.loc.x as f64) as f32;
        let local_y = (pos.y - output_geo.loc.y as f64) as f32;

        // -2. Modal PowerMenu captures the entire primary output above everything else.
        if self.builtin_shell.is_power_menu_open()
            && local_x >= 0.0
            && local_x < output_geo.size.w as f32
            && local_y >= 0.0
            && local_y < output_geo.size.h as f32
        {
            return Some((ShellLayerId::PowerMenu, output_geo.loc.to_f64()));
        }

        // In live installer mode no panel, dock, popovers, or overview are interactive.
        if self.builtin_shell.is_installer_mode() {
            return None;
        }

        // A tile lifted from the applications grid follows the pointer over the dock and the
        // desktop: Overview keeps all pointer input until it is dropped.
        if self.builtin_shell.is_overview_open()
            && self.builtin_shell.overview().is_some_and(OverviewLayer::is_app_dragging)
        {
            return Some((ShellLayerId::Overview, output_geo.loc.to_f64()));
        }

        // -1. Built-in LockScreen captures the entire primary output exclusively.
        if self.builtin_shell.is_locked() {
            if local_x >= 0.0
                && local_x < output_geo.size.w as f32
                && local_y >= 0.0
                && local_y < output_geo.size.h as f32
            {
                return Some((ShellLayerId::LockScreen, output_geo.loc.to_f64()));
            }
            return None;
        }

        // -0.5. Interactive Screenshot UI overlay captures the entire primary output above windows/panel/dock.
        if self.builtin_shell.is_screenshot_ui_open()
            && local_x >= 0.0
            && local_x < output_geo.size.w as f32
            && local_y >= 0.0
            && local_y < output_geo.size.h as f32
        {
            return Some((ShellLayerId::Screenshot, output_geo.loc.to_f64()));
        }

        // 0. Open Alt+Tab WindowSwitcher sits above everything else.
        if let Some(sw) = self.builtin_shell.switcher.as_ref() {
            if sw.is_open() && sw.card_rect().contains(local_x, local_y) {
                let wr = sw.window_rect();
                let origin = Point::from((
                    output_geo.loc.x as f64 + wr.x as f64,
                    output_geo.loc.y as f64 + wr.y as f64,
                ));
                return Some((ShellLayerId::WindowSwitcher, origin));
            }
        }

        // 0.5. Active notification banners (top-right) sit above popovers and TopBar.
        if let Some(bn) = self.builtin_shell.banner.as_ref() {
            if bn.has_visible() && bn.hit_rect().contains(local_x, local_y) {
                let wr = bn.window_rect();
                let origin = Point::from((
                    output_geo.loc.x as f64 + wr.x as f64,
                    output_geo.loc.y as f64 + wr.y as f64,
                ));
                return Some((ShellLayerId::Banner, origin));
            }
        }

        // 1. Open ContextMenu sits above TopBar, Dock, and Overview (including open submenu).
        if let Some(menu) = self.builtin_shell.context_menu.as_ref() {
            if menu.is_open() && menu.hit_contains(local_x, local_y) {
                let wr = menu.window_rect();
                let origin = Point::from((
                    output_geo.loc.x as f64 + wr.x as f64,
                    output_geo.loc.y as f64 + wr.y as f64,
                ));
                return Some((ShellLayerId::ContextMenu, origin));
            }
        }

        // 1.5. Open ControlCenter or CalendarPopover.
        if self.builtin_shell.is_control_center_open() {
            if let Some(cc) = self.builtin_shell.control_center.as_ref() {
                if cc.panel_rect().contains(local_x, local_y) {
                    let wr = cc.window_rect();
                    let origin = Point::from((
                        output_geo.loc.x as f64 + wr.x as f64,
                        output_geo.loc.y as f64 + wr.y as f64,
                    ));
                    return Some((ShellLayerId::ControlCenter, origin));
                }
            }
        }
        if self.builtin_shell.is_calendar_open() {
            if let Some(cal) = self.builtin_shell.calendar.as_ref() {
                if cal.panel_rect().contains(local_x, local_y) {
                    let wr = cal.window_rect();
                    let origin = Point::from((
                        output_geo.loc.x as f64 + wr.x as f64,
                        output_geo.loc.y as f64 + wr.y as f64,
                    ));
                    return Some((ShellLayerId::CalendarPopover, origin));
                }
            }
        }

        // 2. TopBar along top edge (stays interactive during Overview).
        if local_x >= 0.0
            && local_x < output_geo.size.w as f32
            && local_y >= 0.0
            && local_y < BUILTIN_TOP_BAR_HEIGHT as f32
        {
            return Some((ShellLayerId::TopBar, output_geo.loc.to_f64()));
        }

        // 2.5. Open DockPreview popover sits above Dock and normal windows.
        if self.builtin_shell.is_dock_preview_open() {
            if let Some(dp) = self.builtin_shell.dock_preview.as_ref() {
                if dp.panel_rect().contains(local_x, local_y) {
                    let wr = dp.window_rect();
                    let origin = Point::from((
                        output_geo.loc.x as f64 + wr.x as f64,
                        output_geo.loc.y as f64 + wr.y as f64,
                    ));
                    return Some((ShellLayerId::DockPreview, origin));
                }
            }
        }

        // 3. Dock (when not hidden; stays interactive during Overview).
        if !self.builtin_shell.dock_fully_hidden() {
            if let Some(dock) = self.builtin_shell.dock.as_ref() {
                let slide = self.builtin_shell.dock_slide_offset();
                let hr = dock.hit_rect();
                let shifted_hit = RectF::new(
                    hr.x + slide.x as f32,
                    hr.y + slide.y as f32,
                    hr.w,
                    hr.h,
                );
                if shifted_hit.contains(local_x, local_y) {
                    let wr = dock.window_rect();
                    let origin = Point::from((
                        output_geo.loc.x as f64 + wr.x as f64 + slide.x as f64,
                        output_geo.loc.y as f64 + wr.y as f64 + slide.y as f64,
                    ));
                    return Some((ShellLayerId::Dock, origin));
                }
            }
        }

        // 4. Open Overview captures all remaining pointer input over the primary output.
        if self.builtin_shell.is_overview_open()
            && local_x >= 0.0
            && local_x < output_geo.size.w as f32
            && local_y >= 0.0
            && local_y < output_geo.size.h as f32
        {
            return Some((ShellLayerId::Overview, output_geo.loc.to_f64()));
        }

        None
    }

    /// Returns `(ShellLayerId::Desktop, output_origin)` when `pos` falls on the desktop layer
    /// (below all windows and bottom layer-shell surfaces).
    pub fn shell_desktop_layer_under(
        &self,
        output: &Output,
        output_geo: Rectangle<i32, Logical>,
        pos: Point<f64, Logical>,
    ) -> Option<(ShellLayerId, Point<f64, Logical>)> {
        if !self.builtin_shell.is_enabled()
            || self.builtin_shell.is_installer_mode()
            || self.builtin_shell.desktop.is_none()
        {
            return None;
        }
        let primary = self.shell_primary_output_name();
        if !self.builtin_shell.is_panel_output(output, primary.as_deref()) {
            return None;
        }
        let local_x = pos.x - output_geo.loc.x as f64;
        let local_y = pos.y - output_geo.loc.y as f64;
        if local_x >= 0.0
            && local_x < output_geo.size.w as f64
            && local_y >= 0.0
            && local_y < output_geo.size.h as f64
        {
            Some((ShellLayerId::Desktop, output_geo.loc.to_f64()))
        } else {
            None
        }
    }

    /// Global logical rectangle and dock edge of the dock icon for `(window_id, app_id)`.
    /// Falls back to a centered icon rectangle on the configured dock edge when no dock item matches.
    pub fn dock_icon_rect_for_window(
        &self,
        window_id: u64,
        app_id: &str,
        fallback_output_geo: Rectangle<i32, Logical>,
    ) -> (Rectangle<f64, Logical>, DockPosition) {
        self.builtin_shell.dock_icon_rect_for_window(
            window_id,
            app_id,
            fallback_output_geo,
            &self.wm.settings,
        )
    }

    /// Global logical center of the dock icon for `app_id`, if present on the dock.
    pub fn dock_icon_center_for_app(&self, app_id: &str) -> Option<Point<f64, Logical>> {
        let dock = self.builtin_shell.dock()?;
        let local = dock.icon_rect_for_app(app_id)?;
        let out_loc = self.builtin_shell.last_output_geo.loc;
        let slide = self.builtin_shell.dock_slide_offset();
        Some(Point::from((
            out_loc.x as f64 + slide.x as f64 + f64::from(local.x + local.w * 0.5),
            out_loc.y as f64 + slide.y as f64 + f64::from(local.y + local.h * 0.5),
        )))
    }

    /// Triggers a short spring catch bounce on the dock icon accepting or restoring a window.
    pub fn trigger_dock_accept_pulse(&mut self, window_id: Option<u64>, app_id: &str) {
        if !self.wm.animations_enabled() {
            return;
        }
        let now: Duration = self.clock.now().into();
        if let Some(dock) = self.builtin_shell.dock_mut() {
            dock.trigger_accept_pulse(window_id, app_id, now);
        }
    }

    /// Computes active application display title for the top panel.
    pub fn shell_active_app_label(&self) -> String {
        self.wm
            .active_window()
            .map(|w| {
                let (app_id, title) = w.window.app_id_and_title();
                if !title.is_empty() {
                    title
                } else {
                    app_id
                }
            })
            .unwrap_or_default()
    }

    /// Re-evaluates smart-hide / auto-hide state for the dock based on active workspace windows,
    /// pointer edge proximity, dock hover, and open context menus.
    pub fn sync_dock_visibility(&mut self) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let Some(dock) = self.builtin_shell.dock.as_ref() else {
            return;
        };
        let visibility = dock.visibility();
        let resting = dock.resting_rect();
        let pointer_in_dock = dock.pointer_inside();
        let pointer_near_edge = self.builtin_shell.pointer_near_dock_edge;
        let menu_open = (matches!(
            self.builtin_shell.active_menu,
            Some(ActiveContextMenu::Dock { .. })
        ) && self.builtin_shell.is_context_menu_open())
            || self.builtin_shell.is_dock_preview_open();

        let out_geo = self.builtin_shell.last_output_geo;
        let active_ws = self.wm.workspaces.active();
        let active_rects: Vec<RectF> = self
            .wm
            .windows
            .iter()
            .filter(|w| w.workspace == active_ws && !w.minimized && w.window.alive())
            .filter_map(|w| {
                let loc = self.space.element_location(&w.window).unwrap_or(w.location);
                let sz = w.window.geometry().size;
                if sz.w <= 0 || sz.h <= 0 {
                    return None;
                }
                Some(RectF::new(
                    (loc.x - out_geo.loc.x) as f32,
                    (loc.y - out_geo.loc.y) as f32,
                    sz.w as f32,
                    sz.h as f32,
                ))
            })
            .collect();

        let want_hidden = if self.builtin_shell.is_overview_open()
            || self.builtin_shell.has_dock_drop_slot()
        {
            false
        } else {
            should_dock_hide(
                visibility,
                resting,
                &active_rects,
                pointer_near_edge,
                pointer_in_dock,
                menu_open,
            )
        };

        if want_hidden != self.builtin_shell.dock_hidden_target {
            self.builtin_shell.dock_hidden_target = want_hidden;
            let target = if want_hidden { 1.0 } else { 0.0 };
            let animate = self.wm.animations_enabled();
            self.builtin_shell.dock_hide_spring.set_target(target, animate);
            self.mark_dirty();
        }
    }

    /// Synchronizes workspace, active window title, keyboard layout, dock windows, and smart-hide.
    pub fn sync_shell_wm_state(&mut self) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let active_ws = self.wm.workspaces.active();
        let ws_count = self.wm.workspaces.count();
        let active_app = self.shell_active_app_label();
        let (_, layout_short) = self.current_layout_info();
        let summaries = self.shell_window_summaries();
        let now: Duration = self.clock.now().into();

        let mut dirty = false;
        if let Some(bar) = self.builtin_shell.top_bar_mut() {
            if bar.update_wm_state(active_ws, ws_count, &active_app, &layout_short) {
                dirty = true;
            }
        }
        if let Some(dock) = self.builtin_shell.dock_mut() {
            if dock.sync_windows(&summaries, now) {
                dirty = true;
            }
        }
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            if ls.update_layout(&layout_short) {
                dirty = true;
            }
        }
        if self.builtin_shell.is_overview_open() {
            self.sync_overview_state();
            dirty = true;
        }
        self.sync_open_dock_preview_windows();
        self.sync_dock_visibility();
        if dirty {
            self.mark_dirty();
        }
    }

    /// Opens Overview (`initial_mode`: `0` = Windows, `1` = Applications) with 300 ms spring.
    pub fn open_overview(&mut self, initial_mode: i32) {
        if !self.builtin_shell.is_enabled()
            || self.builtin_shell.is_installer_mode()
            || self.is_session_locked()
        {
            return;
        }
        let initial_mode = if initial_mode == 1 { 1 } else { 0 };
        if self.builtin_shell.is_overview_open() {
            self.set_overview_mode(initial_mode);
            return;
        }

        self.close_context_menu();
        self.close_dock_preview(false);
        self.close_control_center_force();
        self.close_calendar_popover();
        self.close_screenshot_ui(false);
        if self.builtin_shell.is_switcher_open() {
            self.cancel_window_switcher();
        }
        self.cancel_hot_corner_charge(false);

        self.builtin_shell.overview_prev_focus_window = self.wm.active_window_id;
        self.builtin_shell.overview_open = true;
        self.builtin_shell.overview_gesture_active = false;
        self.builtin_shell.overview_thumbs_dirty = true;
        let animate = self.wm.animations_enabled();
        let target_apps = if initial_mode == 1 { 1.0 } else { 0.0 };
        self.builtin_shell.overview_apps_spring.set_immediate(target_apps);
        self.builtin_shell.overview_spring.set_target(1.0, animate);
        self.builtin_shell.overview_last_anim_time = None;
        self.builtin_shell.overview_apps_last_anim_time = None;
        self.builtin_shell.overview_grid_scroll = 0.0;
        self.builtin_shell.overview_open_folder = None;
        self.builtin_shell.overview_pending_folder = None;
        self.builtin_shell.overview_drag_app_id = None;
        let p = self.builtin_shell.overview_progress();

        if let Some(ov) = self.builtin_shell.overview_mut() {
            ov.prepare_open(initial_mode);
            ov.set_progress(p);
            ov.set_apps_progress(target_apps as f32);
        }
        self.sync_overview_state();

        if let Some(keyboard) = self.seat.get_keyboard() {
            if !keyboard.is_grabbed() {
                keyboard.set_focus(
                    self,
                    Some(KeyboardFocusTarget::ShellLayer(ShellLayerId::Overview)),
                    SCOUNTER.next_serial(),
                );
            }
        }
        self.sync_wallpaper_lock_target();
        self.sync_dock_visibility();
        self.schedule_pointer_focus_refresh();
        crate::ipc::broadcast_event(
            self,
            if initial_mode == 1 {
                "overview-apps"
            } else {
                "overview"
            },
        );
        self.mark_dirty();
    }

    /// Closes Overview with 300 ms spring-back animation.
    pub fn close_overview(&mut self, restore_focus: bool) {
        if !self.builtin_shell.overview_open {
            return;
        }
        self.builtin_shell.overview_open = false;
        self.builtin_shell.overview_gesture_active = false;
        self.builtin_shell.overview_thumbs_dirty = false;
        if self.builtin_shell.has_dock_drop_slot() {
            let now: Duration = self.clock.now().into();
            if let Some(dock) = self.builtin_shell.dock_mut() {
                dock.set_drop_target(None, None, now);
            }
        }
        let animate = self.wm.animations_enabled();
        self.builtin_shell.overview_spring.set_target(0.0, animate);
        self.builtin_shell.overview_last_anim_time = None;
        self.builtin_shell.overview_apps_last_anim_time = None;
        self.builtin_shell.overview_grid_scroll = 0.0;
        self.builtin_shell.overview_open_folder = None;
        self.builtin_shell.overview_pending_folder = None;
        self.builtin_shell.overview_drag_app_id = None;
        let p = self.builtin_shell.overview_progress();
        if let Some(ov) = self.builtin_shell.overview_mut() {
            ov.prepare_close();
            ov.set_progress(p);
        }

        if restore_focus {
            let active_ws = self.wm.workspaces.active();
            let prev = self.builtin_shell.overview_prev_focus_window.take();
            let can_restore_prev = prev.is_some_and(|id| {
                self.wm
                    .window_by_id(id)
                    .is_some_and(|w| w.workspace == active_ws && !w.minimized && w.window.alive())
            });
            if can_restore_prev {
                if let Some(id) = prev {
                    let _ = self.wm_focus_window(id);
                }
            } else {
                self.wm_focus_top_on_active_workspace();
            }
        } else {
            self.builtin_shell.overview_prev_focus_window = None;
        }

        self.sync_wallpaper_lock_target();
        self.sync_dock_visibility();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Toggles Overview (`mode`: `0` = Windows, `1` = Applications).
    pub fn toggle_overview(&mut self, mode: i32) {
        if self.builtin_shell.is_installer_mode() {
            return;
        }
        if !self.builtin_shell.is_enabled() {
            self.show_window_preview = !self.show_window_preview;
            self.sync_wallpaper_lock_target();
            self.mark_dirty();
            return;
        }
        if self.builtin_shell.is_overview_open() {
            let cur_mode = self
                .builtin_shell
                .overview()
                .map(OverviewLayer::mode)
                .unwrap_or(0);
            if mode == 1 && cur_mode != 1 {
                self.set_overview_mode(1);
            } else {
                self.close_overview(true);
            }
        } else {
            self.open_overview(mode);
        }
    }

    /// Transitions an open Overview between Windows (`0`) and Applications grid (`1`) with spring.
    pub fn set_overview_mode(&mut self, mode: i32) {
        let mode = if mode == 1 { 1 } else { 0 };
        let target = if mode == 1 { 1.0 } else { 0.0 };
        let animate = self.wm.animations_enabled();
        self.builtin_shell
            .overview_apps_spring
            .set_target(target, animate);
        self.builtin_shell.overview_apps_last_anim_time = None;
        self.builtin_shell.overview_grid_scroll = 0.0;
        self.builtin_shell.overview_open_folder = None;
        self.builtin_shell.overview_pending_folder = None;
        self.builtin_shell.overview_drag_app_id = None;
        let ap = self.builtin_shell.overview_apps_progress();
        if let Some(ov) = self.builtin_shell.overview_mut() {
            ov.set_mode(mode);
            ov.set_apps_progress(ap);
        }
        self.mark_dirty();
    }

    /// Starts an interactive 1:1 touchpad vertical gesture for Overview / App Grid.
    /// Returns `(start_stage, start_progress, start_apps_progress)` if Overview is available.
    pub fn begin_overview_gesture(&mut self) -> Option<(OverviewStage, f64, f64)> {
        if !self.builtin_shell.is_enabled()
            || self.builtin_shell.is_installer_mode()
            || self.is_session_locked()
        {
            return None;
        }
        self.close_context_menu();
        self.close_dock_preview(false);
        self.close_control_center_force();
        self.close_calendar_popover();
        self.close_screenshot_ui(false);
        if self.builtin_shell.is_switcher_open() {
            self.cancel_window_switcher();
        }
        self.cancel_hot_corner_charge(false);

        let stage = self.builtin_shell.overview_stage();
        let cur_p = self.builtin_shell.overview_spring.value().clamp(0.0, 1.0);
        let cur_ap = if stage == OverviewStage::Desktop && cur_p <= 0.002 {
            0.0
        } else {
            self.builtin_shell
                .overview_apps_spring
                .value()
                .clamp(0.0, 1.0)
        };

        if stage == OverviewStage::Desktop {
            if self.builtin_shell.overview_prev_focus_window.is_none() {
                self.builtin_shell.overview_prev_focus_window = self.wm.active_window_id;
            }
            self.builtin_shell.overview_thumbs_dirty = true;
            if let Some(ov) = self.builtin_shell.overview_mut() {
                ov.prepare_open(0);
                ov.prepare_close();
                ov.set_progress(cur_p as f32);
                ov.set_apps_progress(cur_ap as f32);
            }
            self.sync_overview_state();
        }

        self.builtin_shell.overview_gesture_active = true;
        self.builtin_shell.overview_spring.set_immediate(cur_p);
        self.builtin_shell.overview_apps_spring.set_immediate(cur_ap);
        self.builtin_shell.overview_last_anim_time = None;
        self.builtin_shell.overview_apps_last_anim_time = None;
        self.builtin_shell.overview_grid_scroll = 0.0;
        self.builtin_shell.overview_open_folder = None;
        self.builtin_shell.overview_pending_folder = None;
        self.builtin_shell.overview_drag_app_id = None;
        Some((stage, cur_p, cur_ap))
    }

    /// Applies direct 1:1 finger progress to Overview without triggering any preset animation.
    pub fn update_overview_gesture(&mut self, progress: f64, apps_progress: f64) {
        let p = progress.clamp(0.0, 1.0);
        let ap = apps_progress.clamp(0.0, 1.0);
        self.builtin_shell.overview_spring.set_immediate(p);
        self.builtin_shell.overview_apps_spring.set_immediate(ap);
        if let Some(ov) = self.builtin_shell.overview_mut() {
            ov.set_progress(p as f32);
            ov.set_apps_progress(ap as f32);
        }
        self.mark_dirty();
    }

    /// Releases an interactive Overview gesture and settles with a critically damped spring toward
    /// `target` (`Desktop`, `Overview`, or `AppGrid`).
    pub fn finish_overview_gesture(
        &mut self,
        target: OverviewStage,
        progress_vel: f64,
        apps_vel: f64,
    ) {
        self.builtin_shell.overview_gesture_active = false;
        let animate = self.wm.animations_enabled();
        self.builtin_shell.overview_last_anim_time = None;
        self.builtin_shell.overview_apps_last_anim_time = None;
        self.builtin_shell.overview_grid_scroll = 0.0;
        self.builtin_shell.overview_open_folder = None;
        self.builtin_shell.overview_pending_folder = None;
        self.builtin_shell.overview_drag_app_id = None;

        match target {
            OverviewStage::Desktop => {
                self.builtin_shell.overview_open = false;
                self.builtin_shell.overview_thumbs_dirty = false;
                self.builtin_shell
                    .overview_spring
                    .set_target_with_velocity(0.0, progress_vel, animate);
                self.builtin_shell
                    .overview_apps_spring
                    .set_target_with_velocity(0.0, apps_vel, animate);
                let p = self.builtin_shell.overview_progress();
                let ap = self.builtin_shell.overview_apps_progress();
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.prepare_close();
                    ov.set_progress(p);
                    ov.set_apps_progress(ap);
                }

                let active_ws = self.wm.workspaces.active();
                let prev = self.builtin_shell.overview_prev_focus_window.take();
                let can_restore_prev = prev.is_some_and(|id| {
                    self.wm
                        .window_by_id(id)
                        .is_some_and(|w| w.workspace == active_ws && !w.minimized && w.window.alive())
                });
                if can_restore_prev {
                    if let Some(id) = prev {
                        let _ = self.wm_focus_window(id);
                    }
                } else {
                    self.wm_focus_top_on_active_workspace();
                }
            }
            OverviewStage::Overview | OverviewStage::AppGrid => {
                let was_open = self.builtin_shell.overview_open;
                let mode = if target == OverviewStage::AppGrid { 1 } else { 0 };
                let target_apps = if mode == 1 { 1.0 } else { 0.0 };
                self.builtin_shell.overview_open = true;
                self.builtin_shell
                    .overview_spring
                    .set_target_with_velocity(1.0, progress_vel, animate);
                self.builtin_shell
                    .overview_apps_spring
                    .set_target_with_velocity(target_apps, apps_vel, animate);
                let p = self.builtin_shell.overview_progress();
                let ap = self.builtin_shell.overview_apps_progress();
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.set_mode(mode);
                    ov.set_progress(p);
                    ov.set_apps_progress(ap);
                }
                if let Some(keyboard) = self.seat.get_keyboard() {
                    if !keyboard.is_grabbed() {
                        keyboard.set_focus(
                            self,
                            Some(KeyboardFocusTarget::ShellLayer(ShellLayerId::Overview)),
                            SCOUNTER.next_serial(),
                        );
                    }
                }
                if !was_open {
                    crate::ipc::broadcast_event(
                        self,
                        if mode == 1 { "overview-apps" } else { "overview" },
                    );
                }
            }
        }

        self.sync_wallpaper_lock_target();
        self.sync_dock_visibility();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Refreshes Overview window cards and workspace strip counts from current WM state.
    pub fn sync_overview_state(&mut self) {
        if self.builtin_shell.overview.is_none() {
            return;
        }
        let active_ws = self.wm.workspaces.active();
        let ws_count = self.wm.workspaces.count().clamp(1, MAX_WORKSPACES);

        let mut win_inputs: Vec<OverviewWindowInput> = self
            .wm
            .overview_windows_on_workspace(active_ws)
            .filter_map(|w| {
                let size = crate::wm::overview_window_card_size(w.frame_rect().size, w.minimized)?;
                let (app_id, title) = w.window.app_id_and_title();
                Some(OverviewWindowInput {
                    id: w.id,
                    app_id,
                    title,
                    size,
                })
            })
            .collect();
        // Keep stable card order left-to-right by window ID so hovering/closing doesn't shuffle cards.
        win_inputs.sort_by_key(|w| w.id);

        let ws_entries: Vec<WorkspaceStripEntry> = (1..=ws_count)
            .map(|ws| {
                let count = self.wm.overview_windows_on_workspace(ws).count();
                WorkspaceStripEntry {
                    workspace: ws,
                    window_count: count,
                    thumb: None,
                }
            })
            .collect();

        if let Some(ov) = self.builtin_shell.overview_mut() {
            ov.sync_windows(&win_inputs);
            ov.sync_workspaces(active_ws, &ws_entries);
        }
    }

    /// Automatic theme: dark while the sun is down at the time zone's city (7:00–19:00 light
    /// when the zone is unknown). Saving the settings lets every app and the shell follow.
    pub fn apply_auto_theme(&mut self) {
        let ap = &self.wm.settings.appearance;
        if !ap.auto_theme {
            return;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let dark = match favor_ui::zones::coords(&self.wm.settings.locale.timezone) {
            Some((lat, lon)) => favor_config::sun::is_dark(lat, lon, now),
            None => {
                let h = favor_ui::clock::now("").hour;
                !(7..19).contains(&h)
            }
        };
        let effective_dark = self.theme_transition.pending_dark().unwrap_or(ap.dark);
        if dark != effective_dark {
            self.set_theme_dark_from(dark, crate::theme_transition::SUN_REVEAL_CENTER);
        }
    }

    /// Switches the system theme: on GLES with animations enabled, defers application until the
    /// next render frame captures an old-theme GPU snapshot for the circular reveal; otherwise
    /// applies immediately.
    pub fn set_theme_dark(&mut self, dark: bool) {
        self.set_theme_dark_from(dark, crate::theme_transition::SUN_REVEAL_CENTER);
    }

    /// Like [`Self::set_theme_dark`], with an explicit normalized reveal origin `[0..1, 0..1]`.
    pub fn set_theme_dark_from(&mut self, dark: bool, center: [f32; 2]) {
        if dark == self.wm.settings.appearance.dark {
            let _ = self.theme_transition.cancel();
            if let Err(err) = self.wm.save_settings() {
                warn!(%err, "Failed to persist Settings.appearance.dark");
            }
            self.mark_dirty();
            return;
        }
        if self.can_animate_theme_reveal() {
            self.request_theme_transition(dark, center, true);
        } else {
            let _ = self.theme_transition.cancel();
            self.apply_theme_dark_now(dark, true, false);
        }
    }

    /// Immediately commits `appearance.dark`, optionally persists `favor.toml`, and updates
    /// wallpaper and built-in shell layers.
    pub(crate) fn apply_theme_dark_now(
        &mut self,
        dark: bool,
        save_settings: bool,
        snap_wallpaper: bool,
    ) {
        if self.wm.settings.appearance.dark != dark {
            favor_config::sound::play(favor_config::sound::event::THEME);
        }
        self.wm.settings.appearance.dark = dark;
        if save_settings {
            if let Err(err) = self.wm.save_settings() {
                warn!(%err, "Failed to persist Settings.appearance.dark");
            }
        }
        let appearance = self.wm.settings.appearance.clone();
        let now: Duration = self.clock.now().into();
        if snap_wallpaper && appearance.animations {
            // Let the circular reveal carry the theme transition instead of a separate 400 ms
            // wallpaper crossfade inside the expanding circle.
            let mut snap = appearance.clone();
            snap.animations = false;
            self.background.apply_appearance(&snap, now);
            self.background.apply_appearance(&appearance, now);
        } else {
            self.background.apply_appearance(&appearance, now);
        }
        self.on_shell_settings_changed();
    }

    /// Empty workspaces disappear once the overview is closed (dynamic workspaces).
    pub fn compact_workspaces_if_idle(&mut self) {
        if self.builtin_shell.is_overview_open() || self.is_session_locked() {
            return;
        }
        if self.wm.compact_workspaces() {
            self.builtin_shell.overview_thumbs_dirty = true;
            self.sync_shell_wm_state();
            self.sync_overview_state();
            self.mark_dirty();
        }
    }

    /// Adds a virtual workspace (up to 9); it lives while it has windows or is shown.
    pub fn add_workspace_from_overview(&mut self) -> Option<u32> {
        let cur = self.wm.workspaces.count();
        if cur >= MAX_WORKSPACES {
            return None;
        }
        let next = cur + 1;
        self.wm.workspaces.set_count(next);
        self.builtin_shell.overview_thumbs_dirty = true;
        self.sync_shell_wm_state();
        self.sync_overview_state();
        self.mark_dirty();
        Some(next)
    }

    /// Opens the Alt+Tab `WindowSwitcher` (all workspaces, MRU order) or steps its selection.
    pub fn open_or_step_window_switcher(&mut self, backward: bool) {
        if self.builtin_shell.is_installer_mode() {
            return;
        }
        if !self.builtin_shell.is_enabled() {
            self.wm_cycle_focus();
            return;
        }
        if self.is_session_locked() {
            return;
        }
        if self.builtin_shell.is_switcher_open() {
            if let Some(sw) = self.builtin_shell.switcher_mut() {
                sw.step(if backward { -1 } else { 1 });
            }
            self.mark_dirty();
            return;
        }

        if self.builtin_shell.is_overview_open() {
            self.close_overview(false);
        }
        self.close_context_menu();
        self.close_dock_preview(false);
        self.close_control_center_force();
        self.close_calendar_popover();

        // Build MRU list (all workspaces, or the current one per Settings → Multitasking):
        // non-minimized first, then minimized.
        let only_ws = self
            .wm
            .settings
            .desktop
            .switcher_current_workspace
            .then(|| self.wm.workspaces.active());
        let mut items = Vec::new();
        for minimized_pass in [false, true] {
            for win in self.wm.windows.iter().rev() {
                if !win.window.alive() || win.minimized != minimized_pass {
                    continue;
                }
                if only_ws.is_some_and(|ws| win.workspace != ws) {
                    continue;
                }
                let (app_id, title) = win.window.app_id_and_title();
                items.push(SwitcherWindowInput {
                    window_id: win.id,
                    app_id,
                    title,
                    workspace: win.workspace,
                    thumb: None,
                });
            }
        }
        if items.is_empty() {
            return;
        }

        let opened = self
            .builtin_shell
            .switcher_mut()
            .is_some_and(|sw| sw.open(items, backward));
        if opened {
            self.builtin_shell.switcher_thumbs_dirty = true;
            if let Some(keyboard) = self.seat.get_keyboard() {
                if !keyboard.is_grabbed() {
                    keyboard.set_focus(
                        self,
                        Some(KeyboardFocusTarget::ShellLayer(ShellLayerId::WindowSwitcher)),
                        SCOUNTER.next_serial(),
                    );
                }
            }
            self.schedule_pointer_focus_refresh();
            self.mark_dirty();
        }
    }

    /// Activates the currently highlighted Alt+Tab window and closes the switcher.
    pub fn confirm_window_switcher(&mut self) {
        let target = self
            .builtin_shell
            .switcher()
            .and_then(WindowSwitcherLayer::selected_window_id);
        if let Some(sw) = self.builtin_shell.switcher_mut() {
            sw.close();
        }
        self.builtin_shell.switcher_thumbs_dirty = false;
        if let Some(wid) = target {
            let _ = self.wm_focus_window(wid);
        } else {
            self.wm_focus_top_on_active_workspace();
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Cancels the Alt+Tab switcher without changing the focused window.
    pub fn cancel_window_switcher(&mut self) {
        if !self.builtin_shell.is_switcher_open() {
            return;
        }
        if let Some(sw) = self.builtin_shell.switcher_mut() {
            sw.close();
        }
        self.builtin_shell.switcher_thumbs_dirty = false;
        if let Some(id) = self.wm.active_window_id {
            let _ = self.wm_focus_window(id);
        } else {
            self.wm_focus_top_on_active_workspace();
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Resizes built-in shell layers immediately after an output's mode, scale, transform, or
    /// logical position changes so hit-testing (`shell_layer_under`) stays exact before the next frame.
    pub fn sync_shell_output_geometry(&mut self, output: &Output) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let primary = self.shell_primary_output_name();
        if !self.builtin_shell.is_panel_output(output, primary.as_deref()) {
            return;
        }
        let Some(output_geo) = self.space.output_geometry(output) else {
            return;
        };
        let logical_w = output_geo.size.w.max(1) as u32;
        let logical_h = output_geo.size.h.max(1) as u32;
        let scale = output.current_scale().fractional_scale() as f32;

        self.builtin_shell.output_name = Some(output.name());
        self.builtin_shell.last_output_geo = output_geo;
        self.builtin_shell.last_scale = scale;

        let top_rect = Rectangle::new((0, 0).into(), (logical_w as i32, BUILTIN_TOP_BAR_HEIGHT).into());
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.resize(logical_w, scale);
        }
        if let Some(backing) = self.builtin_shell.top_bar_backing.as_mut() {
            backing.set_logical_rect(top_rect);
        }

        let desk_rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());
        if let Some(desk) = self.builtin_shell.desktop.as_mut() {
            desk.resize(logical_w, logical_h, scale);
        }
        if let Some(backing) = self.builtin_shell.desktop_backing.as_mut() {
            backing.set_logical_rect(desk_rect);
        }

        if let Some(dock) = self.builtin_shell.dock.as_mut() {
            dock.resize_output(logical_w, logical_h, scale);
            let dock_rect = dock_logical_rect(dock);
            if let Some(backing) = self.builtin_shell.dock_backing.as_mut() {
                backing.set_logical_rect(dock_rect);
            }
        }
        if let Some(dp) = self.builtin_shell.dock_preview.as_mut() {
            dp.resize_output(logical_w, logical_h, scale);
        }

        if let Some(ov) = self.builtin_shell.overview.as_mut() {
            ov.resize(logical_w, logical_h, scale);
        }
        if let Some(backing) = self.builtin_shell.overview_backing.as_mut() {
            backing.set_logical_rect(desk_rect);
        }

        if let Some(sw) = self.builtin_shell.switcher.as_mut() {
            sw.resize_output(logical_w, logical_h, scale);
        }
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            cc.resize_output(logical_w, logical_h, scale);
        }
        if let Some(cal) = self.builtin_shell.calendar.as_mut() {
            cal.resize_output(logical_w, logical_h, scale);
        }
        if let Some(osd) = self.builtin_shell.osd.as_mut() {
            osd.resize_output(logical_w, logical_h, scale);
        }
        if let Some(bn) = self.builtin_shell.banner.as_mut() {
            bn.resize_output(logical_w, logical_h, scale);
        }
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            ls.resize(logical_w, logical_h, scale);
        }
        if let Some(backing) = self.builtin_shell.lock_backing.as_mut() {
            backing.set_logical_rect(desk_rect);
        }
        if let Some(pm) = self.builtin_shell.power_menu.as_mut() {
            pm.resize(logical_w, logical_h, scale);
        }
        if let Some(backing) = self.builtin_shell.power_backing.as_mut() {
            backing.set_logical_rect(desk_rect);
        }
        if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
            ss.resize(logical_w, logical_h, scale);
        }
        if let Some(backing) = self.builtin_shell.screenshot_backing.as_mut() {
            backing.set_logical_rect(desk_rect);
        }

        self.sync_dock_visibility();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Applies updated `favor_config::Settings` to all built-in shell layers and re-layouts windows
    /// when dock exclusive zones change.
    pub fn on_shell_settings_changed(&mut self) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let settings = self.wm.settings.clone();
        let root = self.wm.config_root().to_path_buf();
        let summaries = self.shell_window_summaries();
        let now: Duration = self.clock.now().into();
        self.update_night_light();

        if let Some(bar) = self.builtin_shell.top_bar_mut() {
            bar.apply_settings(&settings);
        }
        if let Some(desk) = self.builtin_shell.desktop_mut() {
            desk.apply_settings(&settings, &root);
            desk.set_dock_insets(dock_desktop_insets(&settings));
        }
        if let Some(dock) = self.builtin_shell.dock.as_mut() {
            let old_pos = dock.position();
            dock.apply_settings(&settings);
            dock.sync_windows(&summaries, now);
            let dock_rect = dock_logical_rect(dock);
            if let Some(backing) = self.builtin_shell.dock_backing.as_mut() {
                backing.set_logical_rect(dock_rect);
            }
            if !settings.dock.window_previews || old_pos != settings.dock.position {
                self.close_dock_preview(false);
            }
        }
        if let Some(dp) = self.builtin_shell.dock_preview.as_mut() {
            dp.apply_settings(&settings);
        }
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.apply_settings(&settings);
        }
        if let Some(ov) = self.builtin_shell.overview_mut() {
            ov.apply_settings(&settings);
        }
        if self.builtin_shell.is_overview_open() {
            self.builtin_shell.overview_thumbs_dirty = true;
            self.sync_overview_state();
        }
        if let Some(sw) = self.builtin_shell.switcher_mut() {
            sw.apply_settings(&settings);
        }
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            cc.apply_settings(&settings);
        }
        if let Some(cal) = self.builtin_shell.calendar.as_mut() {
            cal.apply_settings(&settings);
        }
        if let Some(osd) = self.builtin_shell.osd.as_mut() {
            osd.apply_settings(&settings);
        }
        if let Some(bn) = self.builtin_shell.banner.as_mut() {
            bn.apply_settings(&settings);
        }
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            ls.apply_settings(&settings, &root);
        }
        if let Some(pm) = self.builtin_shell.power_menu.as_mut() {
            pm.apply_settings(&settings);
        }
        if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
            ss.apply_settings(&settings);
        }
        // Apply theme & start smooth 200 ms accent interpolation across every layer in one place.
        self.builtin_shell.sync_theme_from_settings(&settings, now);

        if let Some(primary) = self.primary_output() {
            self.wm_relayout_for_work_area_change(&primary);
        }
        self.ensure_desktop_inotify_watcher();
        self.ensure_desktop_bg_ping();
        self.sync_dock_visibility();
        self.schedule_pointer_focus_refresh();
        self.schedule_shell_clock_timer();
        self.sync_shell_slint_timer();
        self.mark_dirty();
    }

    /// Registers (or updates) an inotify watcher on `C:\Users\<user>\Desktop` so external file
    /// changes refresh desktop icons without polling.
    pub fn ensure_desktop_inotify_watcher(&mut self) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let target = favor_shell::desktop::desktop_dir(
            self.wm.config_root(),
            &self.wm.settings.session.user_name,
        );
        if self.builtin_shell.desktop_watched_path.as_ref() == Some(&target)
            && self.builtin_shell.desktop_watch_token.is_some()
        {
            return;
        }
        if let Some(old) = self.builtin_shell.desktop_watch_token.take() {
            self.handle.remove(old);
        }
        self.builtin_shell.desktop_watched_path = None;
        if !target.is_dir() {
            return;
        }
        match DesktopInotifyWatcher::new(&target) {
            Ok(watcher) => {
                let source = Generic::new(watcher, Interest::READ, Mode::Level);
                match self.handle.insert_source(source, |_, watcher, data| {
                    match watcher.drain_relevant() {
                        Ok(true) => data.schedule_desktop_icons_reload(),
                        Ok(false) => {}
                        Err(err) => {
                            warn!(%err, "Desktop inotify read error; removing watcher");
                            data.builtin_shell.desktop_watch_token = None;
                            return Ok(PostAction::Remove);
                        }
                    }
                    Ok(PostAction::Continue)
                }) {
                    Ok(token) => {
                        self.builtin_shell.desktop_watch_token = Some(token);
                        self.builtin_shell.desktop_watched_path = Some(target);
                    }
                    Err(err) => warn!(%err, "Failed to register desktop inotify watcher"),
                }
            }
            Err(err) => debug!(dir = %target.display(), %err, "Desktop inotify unavailable"),
        }
    }

    fn ensure_desktop_bg_ping(&mut self) {
        if self.builtin_shell.desktop_bg_ping.is_some() {
            if let (Some(ping), Some(desk)) = (
                self.builtin_shell.desktop_bg_ping.clone(),
                self.builtin_shell.desktop.as_mut(),
            ) {
                desk.set_wakeup(Arc::new(move || ping.ping()));
            }
            return;
        }
        let Ok((ping, ping_src)) = make_ping() else {
            return;
        };
        if self
            .handle
            .insert_source(ping_src, |_, _, state| {
                let dirty = state
                    .builtin_shell
                    .desktop_mut()
                    .is_some_and(DesktopLayer::poll_background);
                if dirty {
                    state.drain_shell_actions();
                    state.mark_dirty();
                }
            })
            .is_ok()
        {
            if let Some(desk) = self.builtin_shell.desktop.as_mut() {
                let p = ping.clone();
                desk.set_wakeup(Arc::new(move || p.ping()));
            }
            self.builtin_shell.desktop_bg_ping = Some(ping);
        }
    }

    fn schedule_desktop_icons_reload(&mut self) {
        if let Some(old) = self.builtin_shell.desktop_reload_timer.take() {
            self.handle.remove(old);
        }
        let timer = Timer::from_duration(DESKTOP_RELOAD_DEBOUNCE);
        if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
            state.builtin_shell.desktop_reload_timer = None;
            if let Some(desk) = state.builtin_shell.desktop_mut() {
                desk.refresh_icons();
                state.mark_dirty();
            }
            TimeoutAction::Drop
        }) {
            self.builtin_shell.desktop_reload_timer = Some(token);
        }
    }

    /// Schedules a single one-shot calloop timer for the next clock minute (or second).
    pub fn schedule_shell_clock_timer(&mut self) {
        if let Some(old) = self.builtin_shell.clock_timer.take() {
            self.handle.remove(old);
        }
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let delay = TopBarLayer::next_clock_tick_delay(self.wm.settings.panel.show_seconds);
        let timer = Timer::from_duration(delay);
        match self.handle.insert_source(timer, |_, _, state| {
            state.builtin_shell.clock_timer = None;
            state.on_shell_clock_tick();
            TimeoutAction::Drop
        }) {
            Ok(token) => self.builtin_shell.clock_timer = Some(token),
            Err(err) => warn!("Failed to arm shell clock timer: {err}"),
        }
    }

    fn on_shell_clock_tick(&mut self) {
        let settings = self.wm.settings.clone();
        let mut changed = false;
        if let Some(bar) = self.builtin_shell.top_bar_mut() {
            if bar.update_clock(&settings) {
                changed = true;
            }
        }
        if let Some(desk) = self.builtin_shell.desktop_mut() {
            if desk.update_greeting(&settings) {
                changed = true;
            }
        }
        if let Some(cal) = self.builtin_shell.calendar.as_mut() {
            cal.refresh_today();
        }
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            if ls.update_clock(&settings) {
                changed = true;
            }
        }
        if changed {
            self.mark_dirty();
        }
        // Scheduled night light switches on/off at the minute boundary.
        self.update_night_light();
        self.schedule_shell_clock_timer();
    }

    /// Arms or disarms the one-shot calloop timer matching Slint's `duration_until_next_timer_update`.
    pub fn sync_shell_slint_timer(&mut self) {
        if let Some(old) = self.builtin_shell.slint_timer.take() {
            self.handle.remove(old);
        }
        if !self.builtin_shell.is_enabled() {
            return;
        }
        if let Some(dur) = duration_until_next_timer_update() {
            let delay = dur.max(Duration::from_millis(1));
            let timer = Timer::from_duration(delay);
            match self.handle.insert_source(timer, |_, _, state| {
                state.builtin_shell.slint_timer = None;
                state.on_shell_slint_timer();
                TimeoutAction::Drop
            }) {
                Ok(token) => self.builtin_shell.slint_timer = Some(token),
                Err(err) => warn!("Failed to arm Slint timer wakeup: {err}"),
            }
        }
    }

    fn on_shell_slint_timer(&mut self) {
        update_timers_and_animations();
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Advances Slint timers, dock launch bounce, and shell springs during the frame tick.
    pub fn shell_tick_animations(&mut self) -> bool {
        let now: Duration = self.clock.now().into();
        self.shell_tick_animations_at(now)
    }

    /// Advances Slint timers, dock launch bounce, and shell springs at timestamp `now`.
    pub fn shell_tick_animations_at(&mut self, now: Duration) -> bool {
        if !self.builtin_shell.is_enabled() {
            return false;
        }
        let mut progressed = false;

        // Lock / unlock effect: windows fade against the lock screen.
        match self.builtin_shell.lock_fx_progress() {
            Some((e, locking)) => {
                crate::render::set_windows_fade(if locking { 1.0 - e } else { e });
                if e >= 1.0 {
                    self.builtin_shell.lock_fx = None;
                    crate::render::set_windows_fade(1.0);
                }
                progressed = true;
            }
            None => crate::render::set_windows_fade(1.0),
        }

        if !self.builtin_shell.dock_hide_spring.is_settled() {
            let dt = self
                .builtin_shell
                .dock_last_anim_time
                .map(|prev| now.saturating_sub(prev))
                .unwrap_or(Duration::from_millis(16));
            self.builtin_shell.dock_last_anim_time = Some(now);
            if self.builtin_shell.dock_hide_spring.advance(dt) {
                progressed = true;
            }
        } else {
            self.builtin_shell.dock_last_anim_time = None;
        }

        if !self.builtin_shell.overview_gesture_active
            && !self.builtin_shell.overview_spring.is_settled()
        {
            let dt = self
                .builtin_shell
                .overview_last_anim_time
                .map(|prev| now.saturating_sub(prev))
                .unwrap_or(Duration::from_millis(16));
            self.builtin_shell.overview_last_anim_time = Some(now);
            if self.builtin_shell.overview_spring.advance(dt) {
                let p = self.builtin_shell.overview_progress();
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.set_progress(p);
                }
                progressed = true;
            }
        } else {
            self.builtin_shell.overview_last_anim_time = None;
        }

        if !self.builtin_shell.overview_gesture_active
            && !self.builtin_shell.overview_apps_spring.is_settled()
        {
            let dt = self
                .builtin_shell
                .overview_apps_last_anim_time
                .map(|prev| now.saturating_sub(prev))
                .unwrap_or(Duration::from_millis(16));
            self.builtin_shell.overview_apps_last_anim_time = Some(now);
            if self.builtin_shell.overview_apps_spring.advance(dt) {
                let ap = self.builtin_shell.overview_apps_progress();
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.set_apps_progress(ap);
                }
                progressed = true;
            }
        } else {
            self.builtin_shell.overview_apps_last_anim_time = None;
        self.builtin_shell.overview_grid_scroll = 0.0;
        self.builtin_shell.overview_open_folder = None;
        self.builtin_shell.overview_pending_folder = None;
        self.builtin_shell.overview_drag_app_id = None;
        }

        if let Some(dock) = self.builtin_shell.dock_mut() {
            if dock.tick_bounce(now) {
                progressed = true;
            }
        }
        if let Some(desk) = self.builtin_shell.desktop_mut() {
            if desk.poll_background() {
                progressed = true;
            }
            if desk.tick_animations(std::time::Instant::now()) {
                progressed = true;
            }
        }

        // Advance dock preview hover/hide state machine, 140 ms open/close tween, and 150 ms Aero Peek.
        match self.builtin_shell.dock_preview_hover.tick(now) {
            PreviewHoverAction::ShowImmediate(app_id) => {
                self.open_dock_preview(&app_id, false);
                progressed = true;
            }
            PreviewHoverAction::HideImmediate => {
                self.close_dock_preview(true);
                progressed = true;
            }
            PreviewHoverAction::None => {}
        }

        if let Some(ref mut tween) = self.builtin_shell.dock_preview_anim {
            if tween.advance(now) {
                progressed = true;
            }
            if tween.is_finished() {
                if self.builtin_shell.dock_preview_closing {
                    self.builtin_shell.dock_preview_closing = false;
                    self.builtin_shell.dock_preview_anim = None;
                    if let Some(dp) = self.builtin_shell.dock_preview.as_mut() {
                        dp.close();
                    }
                    self.builtin_shell.dock_preview_thumbs_dirty = false;
                    progressed = true;
                } else {
                    self.builtin_shell.dock_preview_anim = None;
                }
            }
        }

        if let Some(ref mut tween) = self.builtin_shell.peek_tween {
            if tween.advance(now) {
                progressed = true;
            }
            self.builtin_shell.peek_strength = tween.value().clamp(0.0, 1.0) as f32;
            if tween.is_finished() {
                self.builtin_shell.peek_tween = None;
                if !self.builtin_shell.peek_target_active {
                    self.builtin_shell.peek_window_id = None;
                    self.builtin_shell.peek_strength = 0.0;
                }
                progressed = true;
            }
        }

        if let Some(ref mut tween) = self.builtin_shell.control_anim {
            if tween.advance(now) {
                progressed = true;
            }
            if tween.is_finished() {
                if self.builtin_shell.control_closing {
                    self.builtin_shell.control_closing = false;
                    self.builtin_shell.control_anim = None;
                    if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                        cc.close();
                    }
                    progressed = true;
                } else {
                    self.builtin_shell.control_anim = None;
                }
            }
        }

        if let Some(cal) = self.builtin_shell.calendar.as_mut() {
            if cal.is_open() && cal.tick_departures(std::time::Instant::now()) {
                progressed = true;
            }
        }

        if let Some(ref mut tween) = self.builtin_shell.calendar_anim {
            if tween.advance(now) {
                progressed = true;
            }
            if tween.is_finished() {
                if self.builtin_shell.calendar_closing {
                    self.builtin_shell.calendar_closing = false;
                    self.builtin_shell.calendar_anim = None;
                    if let Some(cal) = self.builtin_shell.calendar.as_mut() {
                        cal.close();
                    }
                    progressed = true;
                } else {
                    self.builtin_shell.calendar_anim = None;
                }
            }
        }

        if let Some(ref mut tween) = self.builtin_shell.power_anim {
            if tween.advance(now) {
                progressed = true;
            }
            let p = tween.value() as f32;
            if let Some(pm) = self.builtin_shell.power_menu.as_mut() {
                pm.set_progress(p);
            }
            if tween.is_finished() {
                if self.builtin_shell.power_closing {
                    self.builtin_shell.power_closing = false;
                    self.builtin_shell.power_anim = None;
                    if let Some(pm) = self.builtin_shell.power_menu.as_mut() {
                        pm.close();
                    }
                    progressed = true;
                } else {
                    self.builtin_shell.power_anim = None;
                }
            }
        }

        if let Some(ref mut tween) = self.builtin_shell.screenshot_anim {
            if tween.advance(now) {
                progressed = true;
            }
            let p = tween.value() as f32;
            if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                ss.set_progress(p);
            }
            if tween.is_finished() {
                if self.builtin_shell.screenshot_closing {
                    self.builtin_shell.screenshot_closing = false;
                    self.builtin_shell.screenshot_anim = None;
                    if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                        ss.close();
                    }
                    progressed = true;
                } else {
                    self.builtin_shell.screenshot_anim = None;
                }
            }
        }

        if let Some(ref mut tween) = self.builtin_shell.screenshot_flash_anim {
            if tween.advance(now) {
                progressed = true;
            }
            if tween.is_finished() {
                self.builtin_shell.screenshot_flash_anim = None;
                self.builtin_shell.screenshot_flash_output = None;
                self.builtin_shell.screenshot_flash_rect = None;
                progressed = true;
            }
        }

        if self.builtin_shell.tick_accent_transition(now) {
            progressed = true;
        }

        let animations_enabled = self.wm.animations_enabled();
        if self.builtin_shell.hot_corner.tick(now, animations_enabled) {
            progressed = true;
        }

        if self.builtin_shell.locked {
            if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
                if ls.tick(now) {
                    progressed = true;
                }
            }
            self.schedule_lock_lockout_timer();
        }

        update_timers_and_animations();
        self.drain_shell_actions();
        let active = progressed
            || self.builtin_shell.has_active_animations()
            || self.builtin_shell.needs_redraw()
            || take_any_redraw();
        self.sync_shell_slint_timer();
        active
    }

    /// Spawns a desktop application command with `WAYLAND_DISPLAY` and `XDG_SESSION_TYPE=wayland`.
    pub fn spawn_shell_command(&mut self, argv: &[String]) {
        self.spawn_shell_command_with_id(None, argv);
    }

    /// Spawns a desktop application command and starts cursor launch feedback with an optional
    /// explicit desktop `app_id` (falling back to the executable name from `argv`).
    pub fn spawn_shell_command_with_id(&mut self, app_id: Option<&str>, argv: &[String]) {
        let Some(program) = argv.first() else {
            return;
        };
        if program.is_empty() {
            return;
        }
        let exec_name = crate::launch_fx::exec_name_from_argv(argv);
        let launch_id = app_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&exec_name)
            .to_string();
        info!(program = %program, args = ?&argv[1..], "Launching application from built-in shell");
        // Flatpak apps run as the desktop user (see favor-box as-user).
        let argv = &favor_fileops::apps::as_user_argv(argv);
        let program = &argv[0];
        if let Some(launcher) = self.builtin_shell.command_launcher.as_mut() {
            launcher(argv);
            self.start_launch_feedback(launch_id, exec_name);
            return;
        }
        match Command::new(program)
            .args(&argv[1..])
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "favor")
            .stdin(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                self.track_child(child);
                self.start_launch_feedback(launch_id, exec_name);
            }
            Err(err) => warn!(program = %program, %err, "Failed to launch application"),
        }
    }

    fn open_desktop_context_menu(&mut self, local_x: f32, local_y: f32) {
        self.close_dock_preview(false);
        let can_paste = self.builtin_shell.can_paste_files();
        let spec = match self.builtin_shell.desktop() {
            Some(desk) => desk.build_context_menu(local_x, local_y, can_paste),
            None => return,
        };
        let out_geo = self.builtin_shell.last_output_geo;
        let scale = self.builtin_shell.last_scale;
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.open_with_submenus(
                spec.items.clone(),
                spec.submenus.clone(),
                local_x,
                local_y,
                out_geo.size.w.max(1) as f32,
                out_geo.size.h.max(1) as f32,
                scale,
            );
            self.builtin_shell.active_menu = Some(ActiveContextMenu::Desktop(spec));
            self.mark_dirty();
        }
    }

    fn open_dock_context_menu(&mut self, app_id: String, dock_local_x: f32, dock_local_y: f32) {
        self.close_dock_preview(false);
        let (items, anchor_x, anchor_y) = match self.builtin_shell.dock() {
            Some(dock) => {
                let items = dock.context_menu_items(&app_id);
                let wr = dock.window_rect();
                let slide = self.builtin_shell.dock_slide_offset();
                (
                    items,
                    wr.x + slide.x as f32 + dock_local_x,
                    wr.y + slide.y as f32 + dock_local_y,
                )
            }
            None => return,
        };
        let out_geo = self.builtin_shell.last_output_geo;
        let scale = self.builtin_shell.last_scale;
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.open(
                items,
                anchor_x,
                anchor_y,
                out_geo.size.w.max(1) as f32,
                out_geo.size.h.max(1) as f32,
                scale,
            );
            self.builtin_shell.active_menu = Some(ActiveContextMenu::Dock { app_id });
            self.sync_dock_visibility();
            self.mark_dirty();
        }
    }

    /// Picks up tray changes published by favor-tray (called every second).
    pub fn poll_tray(&mut self) {
        if let Some(icons) = self.builtin_shell.tray.poll() {
            if let Some(tb) = self.builtin_shell.top_bar_mut() {
                tb.set_tray(icons);
            }
            self.mark_dirty();
        }
    }

    /// Tray icon click: left = the program's action (or its menu), right = menu, middle =
    /// secondary action.
    fn tray_click(&mut self, key: &str, button: i32, x: f32) {
        let Some(entry) = self.builtin_shell.tray.entry(key).cloned() else { return };
        let out = self.builtin_shell.last_output_geo;
        let (sx, sy) = (out.loc.x + x as i32, out.loc.y + TOP_BAR_HEIGHT as i32);
        match button {
            1 => self.open_tray_menu(key, x, sx, sy),
            2 => self.builtin_shell.tray.send_async(format!("secondary {key} {sx} {sy}")),
            _ if entry.item_is_menu => self.open_tray_menu(key, x, sx, sy),
            _ => {
                let reply = self.builtin_shell.tray.request(&format!("activate {key} {sx} {sy}"), Duration::from_millis(600));
                // Items without Activate (libappindicator) show their menu instead.
                if reply.as_deref() == Some("MENU") {
                    self.open_tray_menu(key, x, sx, sy);
                }
            }
        }
    }

    /// `sx`, `sy`: screen position of the click (X11 tray icons open their own menu there).
    fn open_tray_menu(&mut self, key: &str, x: f32, sx: i32, sy: i32) {
        let Some(json) = self.builtin_shell.tray.request(&format!("menu {key} {sx} {sy}"), Duration::from_millis(700)) else { return };
        let nodes: Vec<favor_shell::tray::MenuNode> = serde_json::from_str(&json).unwrap_or_default();
        if nodes.is_empty() {
            return;
        }
        let built = favor_shell::tray::build_menu(&nodes);
        let out_geo = self.builtin_shell.last_output_geo;
        let scale = self.builtin_shell.last_scale;
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.open_with_submenus(
                built.items,
                built.submenus,
                x,
                TOP_BAR_HEIGHT as f32,
                out_geo.size.w.max(1) as f32,
                out_geo.size.h.max(1) as f32,
                scale,
            );
            self.builtin_shell.active_menu = Some(ActiveContextMenu::Tray { key: key.to_string(), ids: built.ids, sub_ids: built.sub_ids });
            self.mark_dirty();
        }
    }

    /// Closes the shared context menu if open. Returns `true` if a menu was dismissed.
    pub fn close_context_menu(&mut self) -> bool {
        if !self.builtin_shell.is_context_menu_open() {
            return false;
        }
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.close();
        }
        self.builtin_shell.active_menu = None;
        self.sync_dock_visibility();
        self.mark_dirty();
        true
    }

    fn hovered_running_dock_app_id(&self) -> Option<String> {
        let dock = self.builtin_shell.dock()?;
        let hovered = dock.hovered_app_id()?;
        let item = dock.item_by_id(&hovered)?;
        (item.running && !item.window_ids.is_empty()).then_some(item.id.clone())
    }

    fn build_dock_preview_inputs(&self, window_ids: &[u64]) -> Vec<DockPreviewWindowInput> {
        let mut out = Vec::with_capacity(window_ids.len());
        for &wid in window_ids {
            let Some(win) = self.wm.window_by_id(wid) else {
                continue;
            };
            if !win.window.alive() {
                continue;
            }
            let (app_id, title) = win.window.app_id_and_title();
            let frame_sz = win.frame_rect().size;
            let size = (
                frame_sz.w.max(160) as f32,
                frame_sz.h.max(120) as f32,
            );
            let thumb = if win.minimized {
                self.builtin_shell.cached_minimized_thumb(wid).cloned()
            } else {
                None
            };
            out.push(DockPreviewWindowInput {
                window_id: win.id,
                app_id,
                title,
                workspace: win.workspace,
                minimized: win.minimized,
                focused: self.wm.active_window_id == Some(win.id) && !win.minimized,
                size,
                thumb,
            });
        }
        out
    }

    fn schedule_dock_preview_hover_timer(&mut self) {
        if let Some(old) = self.builtin_shell.dock_preview_hover_timer.take() {
            self.handle.remove(old);
        }
        let Some(deadline) = self.builtin_shell.dock_preview_hover.next_deadline() else {
            return;
        };
        let now: Duration = self.clock.now().into();
        let delay = deadline.saturating_sub(now).max(Duration::from_millis(1));
        let timer = Timer::from_duration(delay);
        if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
            state.builtin_shell.dock_preview_hover_timer = None;
            let t: Duration = state.clock.now().into();
            match state.builtin_shell.dock_preview_hover.tick(t) {
                PreviewHoverAction::ShowImmediate(app_id) => {
                    state.open_dock_preview(&app_id, false);
                }
                PreviewHoverAction::HideImmediate => {
                    state.close_dock_preview(true);
                }
                PreviewHoverAction::None => {}
            }
            state.schedule_dock_preview_hover_timer();
            TimeoutAction::Drop
        }) {
            self.builtin_shell.dock_preview_hover_timer = Some(token);
        }
    }

    fn schedule_dock_preview_thumb_timer(&mut self) {
        if let Some(old) = self.builtin_shell.dock_preview_thumb_timer.take() {
            self.handle.remove(old);
        }
        if !self.builtin_shell.is_dock_preview_open() {
            return;
        }
        let has_live = self
            .builtin_shell
            .dock_preview()
            .is_some_and(|dp| dp.visible_thumb_requests().iter().any(|(_, _, _, min)| !min));
        if !has_live {
            return;
        }
        let timer = Timer::from_duration(DOCK_PREVIEW_THUMB_INTERVAL);
        if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
            state.builtin_shell.dock_preview_thumb_timer = None;
            if state.builtin_shell.is_dock_preview_open() {
                state.builtin_shell.dock_preview_thumbs_dirty = true;
                state.mark_dirty();
                state.schedule_dock_preview_thumb_timer();
            }
            TimeoutAction::Drop
        }) {
            self.builtin_shell.dock_preview_thumb_timer = Some(token);
        }
    }

    /// Opens (or switches) the dock window preview popover for running app `app_id`.
    pub fn open_dock_preview(&mut self, app_id: &str, explicit: bool) {
        if !self.builtin_shell.is_enabled()
            || self.builtin_shell.is_installer_mode()
            || self.is_session_locked()
            || !self.wm.settings.dock.window_previews
            || self.builtin_shell.is_overview_open()
            || self.builtin_shell.is_switcher_open()
            || self.builtin_shell.is_context_menu_open()
            || self.builtin_shell.is_power_menu_open()
        {
            return;
        }

        let (item_id, app_title, icon_name, window_ids, dock_pos, dock_resting, icon_rect) = {
            let Some(dock) = self.builtin_shell.dock() else {
                return;
            };
            let Some(item) = dock.item_by_id(app_id) else {
                return;
            };
            if item.window_ids.is_empty() {
                return;
            }
            let icon_rect = dock
                .icon_rect_for_app(&item.id)
                .unwrap_or_else(|| dock.resting_rect());
            (
                item.id.clone(),
                item.title.clone(),
                item.icon_name.clone(),
                item.window_ids.clone(),
                dock.position(),
                dock.resting_rect(),
                icon_rect,
            )
        };

        let inputs = self.build_dock_preview_inputs(&window_ids);
        if inputs.is_empty() {
            self.close_dock_preview(false);
            return;
        }

        let was_open = self.builtin_shell.is_dock_preview_open();
        let prev_app = self.builtin_shell.dock_preview().and_then(DockPreviewLayer::app_id).map(str::to_string);
        let active_ws = self.wm.workspaces.active();
        let opened = self.builtin_shell.dock_preview_mut().is_some_and(|dp| {
            dp.open(
                &item_id,
                &app_title,
                &icon_name,
                inputs,
                active_ws,
                dock_pos,
                dock_resting,
                icon_rect,
            )
        });
        if !opened {
            return;
        }

        if let Some(dock) = self.builtin_shell.dock_mut() {
            dock.set_preview_app_id(Some(&item_id));
        }
        if explicit {
            self.builtin_shell.dock_preview_hover.on_explicit_open(&item_id);
        }

        // A refresh of the open preview (another window's title changed — Telegram's unread
        // count — or a window opened/closed) keeps the peek on the hovered window; it ends only
        // for a different app or when that window is gone.
        let keep_peek = was_open
            && prev_app.as_deref() == Some(item_id.as_str())
            && self.builtin_shell.peek_window_id.is_some_and(|w| window_ids.contains(&w));
        if !keep_peek {
            self.set_dock_preview_peek(None);
        }
        self.builtin_shell.dock_preview_closing = false;
        if !was_open {
            let now: Duration = self.clock.now().into();
            let dur = if self.wm.animations_enabled() {
                DOCK_PREVIEW_ANIM_DURATION
            } else {
                Duration::ZERO
            };
            self.builtin_shell.dock_preview_anim =
                Some(Tween::new(now, dur, 0.0, 1.0, Easing::EaseOutCubic));
        } else {
            self.builtin_shell.dock_preview_anim = None;
        }

        self.builtin_shell.dock_preview_thumbs_dirty = true;
        self.schedule_dock_preview_hover_timer();
        self.schedule_dock_preview_thumb_timer();
        self.sync_dock_visibility();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Closes the dock window preview popover (140 ms fade/scale when `animated` and animations on).
    pub fn close_dock_preview(&mut self, animated: bool) {
        if let Some(tok) = self.builtin_shell.dock_preview_hover_timer.take() {
            self.handle.remove(tok);
        }
        if let Some(tok) = self.builtin_shell.dock_preview_thumb_timer.take() {
            self.handle.remove(tok);
        }
        self.builtin_shell.dock_preview_hover.on_force_close();
        self.set_dock_preview_peek(None);
        if let Some(dock) = self.builtin_shell.dock_mut() {
            dock.set_preview_app_id(None);
        }

        if !self.builtin_shell.is_dock_preview_visible() {
            self.builtin_shell.dock_preview_anim = None;
            self.builtin_shell.dock_preview_closing = false;
            self.builtin_shell.dock_preview_thumbs_dirty = false;
            return;
        }

        if animated && self.wm.animations_enabled() && !self.builtin_shell.dock_preview_closing {
            let now: Duration = self.clock.now().into();
            let cur = self
                .builtin_shell
                .dock_preview_anim
                .map(|t| t.value())
                .unwrap_or(1.0);
            self.builtin_shell.dock_preview_closing = true;
            self.builtin_shell.dock_preview_anim = Some(Tween::new(
                now,
                DOCK_PREVIEW_ANIM_DURATION,
                cur,
                0.0,
                Easing::EaseInCubic,
            ));
        } else {
            self.builtin_shell.dock_preview_closing = false;
            self.builtin_shell.dock_preview_anim = None;
            self.builtin_shell.dock_preview_thumbs_dirty = false;
            if let Some(dp) = self.builtin_shell.dock_preview.as_mut() {
                dp.close();
            }
        }
        self.sync_dock_visibility();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Updates the Aero Peek target window (smooth ~150 ms transition; instant when animations off).
    pub fn set_dock_preview_peek(&mut self, window_id: Option<u64>) {
        let now: Duration = self.clock.now().into();
        let animate = self.wm.animations_enabled();
        match window_id {
            Some(wid) => {
                let already_same = self.builtin_shell.peek_window_id == Some(wid)
                    && self.builtin_shell.peek_target_active;
                if already_same {
                    return;
                }
                self.builtin_shell.peek_window_id = Some(wid);
                self.builtin_shell.peek_target_active = true;
                if animate {
                    let cur = f64::from(self.builtin_shell.peek_strength);
                    if cur < 0.999 {
                        self.builtin_shell.peek_tween = Some(Tween::new(
                            now,
                            DOCK_PREVIEW_PEEK_DURATION,
                            cur,
                            1.0,
                            Easing::EaseOutCubic,
                        ));
                    } else {
                        self.builtin_shell.peek_strength = 1.0;
                        self.builtin_shell.peek_tween = None;
                    }
                } else {
                    self.builtin_shell.peek_strength = 1.0;
                    self.builtin_shell.peek_tween = None;
                }
                self.mark_dirty();
            }
            None => {
                if !self.builtin_shell.peek_target_active && self.builtin_shell.peek_window_id.is_none() {
                    return;
                }
                self.builtin_shell.peek_target_active = false;
                if animate && self.builtin_shell.peek_strength > 0.004 {
                    let cur = f64::from(self.builtin_shell.peek_strength);
                    self.builtin_shell.peek_tween = Some(Tween::new(
                        now,
                        DOCK_PREVIEW_PEEK_DURATION,
                        cur,
                        0.0,
                        Easing::EaseInOutCubic,
                    ));
                } else {
                    self.builtin_shell.peek_window_id = None;
                    self.builtin_shell.peek_strength = 0.0;
                    self.builtin_shell.peek_tween = None;
                }
                self.mark_dirty();
            }
        }
    }

    fn sync_dock_preview_hover(&mut self) {
        let enabled = self.wm.settings.dock.window_previews
            && !self.builtin_shell.is_overview_open()
            && !self.builtin_shell.is_switcher_open()
            && !self.builtin_shell.is_context_menu_open()
            && !self.builtin_shell.is_power_menu_open()
            && !self.is_session_locked();
        let mut hovered = self.hovered_running_dock_app_id();
        // After a click that opened or focused the app, its previews wait until the pointer has
        // left the icon (they would cover the window that just appeared).
        if let Some(q) = self.builtin_shell.dock_preview_quiet.clone() {
            if hovered.as_deref() == Some(q.as_str()) {
                hovered = None;
            } else {
                self.builtin_shell.dock_preview_quiet = None;
            }
        }
        let now: Duration = self.clock.now().into();
        let action = self
            .builtin_shell
            .dock_preview_hover
            .on_dock_hover(hovered.as_deref(), now, enabled);
        match action {
            PreviewHoverAction::ShowImmediate(app_id) => {
                self.open_dock_preview(&app_id, false);
            }
            PreviewHoverAction::HideImmediate => {
                self.close_dock_preview(true);
            }
            PreviewHoverAction::None => {
                self.schedule_dock_preview_hover_timer();
            }
        }
    }

    fn sync_open_dock_preview_windows(&mut self) {
        // Prune cached minimized thumbnails for closed/dead windows.
        self.builtin_shell
            .minimized_thumbs
            .retain(|&wid, _| self.wm.window_by_id(wid).is_some_and(|w| w.window.alive()));
        self.builtin_shell
            .pending_minimized_captures
            .retain(|&wid| self.wm.window_by_id(wid).is_some_and(|w| w.window.alive()));

        if !self.builtin_shell.is_dock_preview_open() {
            return;
        }
        let Some(open_app_id) = self
            .builtin_shell
            .dock_preview()
            .and_then(DockPreviewLayer::app_id)
            .map(str::to_string)
        else {
            return;
        };
        let has_windows = self
            .builtin_shell
            .dock()
            .and_then(|d| d.item_by_id(&open_app_id))
            .is_some_and(|it| !it.window_ids.is_empty());
        if has_windows {
            self.open_dock_preview(&open_app_id, false);
        } else {
            self.close_dock_preview(false);
        }
    }

    fn cycle_dock_app_windows(&mut self, app_id: &str, step: i32) {
        let mut ids = self
            .builtin_shell
            .dock()
            .and_then(|d| d.item_by_id(app_id))
            .map(|it| it.window_ids.clone())
            .unwrap_or_default();
        if ids.is_empty() {
            return;
        }
        ids.sort_unstable();
        let next = if ids.len() == 1 {
            ids[0]
        } else if let Some(pos) = ids
            .iter()
            .position(|&wid| self.wm.active_window_id == Some(wid))
        {
            let idx = (pos as isize + step as isize).rem_euclid(ids.len() as isize) as usize;
            ids[idx]
        } else {
            ids[0]
        };
        let _ = self.wm_focus_window(next);
    }

    /// Executes callbacks emitted by all Slint shell layers.
    /// The theme tile of quick settings (see `ControlAction::ToggleTheme`).
    fn toggle_theme_from_quick_settings(&mut self) {
        // A manual choice ends the automatic schedule (as on macOS).
        self.wm.settings.appearance.auto_theme = false;
        let current_dark = self
            .theme_transition
            .pending_dark()
            .unwrap_or(self.wm.settings.appearance.dark);
        let dark = !current_dark;
        let center = crate::theme_transition::control_center_reveal_center(
            self.builtin_shell.last_output_geo,
            self.builtin_shell
                .control_center
                .as_ref()
                .map(ControlCenterLayer::panel_rect),
            self.pointer.current_location(),
        );
        // Same way as a change from Settings (written to favor.toml, picked up by the
        // config watcher at a quiet moment), which is reliable on every GPU; applying it
        // here — in the middle of the open panel's own input handling, while that panel
        // re-themes — could hang the session. The reveal still starts at the click.
        let mut on_disk = self.wm.settings.clone();
        on_disk.appearance.dark = dark;
        crate::theme_transition::set_next_reveal_center(center);
        if let Err(err) = on_disk.save(self.wm.config_root()) {
            warn!(%err, "Theme from quick settings: favor.toml not written, applying directly");
            let _ = crate::theme_transition::take_next_reveal_center();
            self.set_theme_dark_from(dark, center);
        }
        self.mark_dirty();
    }

    pub fn drain_shell_actions(&mut self) {
        // 1. TopBar actions.
        if let Some(actions) = self.builtin_shell.top_bar().map(TopBarLayer::take_actions) {
            for action in actions {
                match action {
                    TopBarAction::Overview => {
                        self.toggle_overview(0);
                    }
                    TopBarAction::SwitchWorkspace(ws) => {
                        self.close_control_center_force();
                        self.close_calendar_popover();
                        if let Err(err) = self.wm_switch_workspace(ws) {
                            warn!(workspace = ws, %err, "Failed to switch workspace from TopBar");
                        }
                    }
                    TopBarAction::ToggleCalendar => {
                        self.toggle_calendar_popover();
                        crate::ipc::broadcast_event(self, "toggle-calendar");
                    }
                    TopBarAction::ToggleControl => {
                        self.toggle_control_center();
                        crate::ipc::broadcast_event(self, "toggle-control");
                    }
                    TopBarAction::PowerMenu => {
                        self.toggle_power_menu();
                        crate::ipc::broadcast_event(self, "power-menu");
                    }
                    TopBarAction::StopRecording => {
                        let _ = self.stop_screen_recording();
                    }
                    TopBarAction::Tray { key, button, x } => {
                        self.tray_click(&key, button, x);
                    }
                    TopBarAction::TrayScroll { key, delta } => {
                        self.builtin_shell.tray.send_async(format!("scroll {key} {delta}"));
                    }
                }
            }
        }

        // 2. Desktop actions.
        self.drain_desktop_actions();

        // 3. Dock actions.
        if let Some(actions) = self.builtin_shell.dock().map(DockLayer::take_actions) {
            for action in actions {
                match action {
                    DockAction::Clicked(app_id) => {
                        let summaries = self.shell_window_summaries();
                        let active_ws = self.wm.workspaces.active();
                        let previews_enabled = self.wm.settings.dock.window_previews;
                        let preview_open_for_app = self.builtin_shell.is_dock_preview_open()
                            && self
                                .builtin_shell
                                .dock_preview()
                                .and_then(DockPreviewLayer::app_id)
                                == Some(app_id.as_str());
                        let decision = self
                            .builtin_shell
                            .dock()
                            .and_then(|d| d.item_by_id(&app_id))
                            .map(|item| {
                                dock_click_decision_with_previews(
                                    item,
                                    &summaries,
                                    active_ws,
                                    previews_enabled,
                                    preview_open_for_app,
                                )
                            });
                        if let Some(decision) = decision {
                            match decision {
                                DockClickDecision::ShowPreviews(id) => {
                                    if self.builtin_shell.is_overview_open() {
                                        self.close_overview(false);
                                    }
                                    self.open_dock_preview(&id, true);
                                }
                                DockClickDecision::OpenLauncher => {
                                    self.close_dock_preview(false);
                                    self.toggle_overview(1);
                                }
                                DockClickDecision::Launch { id, exec } => {
                                    self.close_dock_preview(false);
                                    self.builtin_shell.dock_preview_quiet = Some(id.clone());
                                    if !exec.is_empty() {
                                        if self.builtin_shell.is_overview_open() {
                                            self.close_overview(false);
                                        }
                                        let now: Duration = self.clock.now().into();
                                        if let Some(origin) = self.dock_icon_center_for_app(&id) {
                                            let exec_name = exec
                                                .first()
                                                .and_then(|p| Path::new(p).file_name())
                                                .and_then(|s| s.to_str())
                                                .unwrap_or(&id)
                                                .to_string();
                                            self.wm.record_dock_launch(id.clone(), exec_name, origin, now);
                                        }
                                        self.spawn_shell_command_with_id(Some(&id), &exec);
                                        if let Some(dock) = self.builtin_shell.dock_mut() {
                                            dock.start_launch_bounce(&id, now);
                                        }
                                        self.mark_dirty();
                                    }
                                }
                                DockClickDecision::FocusWindow(wid) => {
                                    self.close_dock_preview(false);
                                    self.builtin_shell.dock_preview_quiet = Some(app_id.clone());
                                    if self.builtin_shell.is_overview_open() {
                                        self.close_overview(false);
                                    }
                                    let _ = self.wm_focus_window(wid);
                                }
                                DockClickDecision::MinimizeWindow(wid) => {
                                    self.close_dock_preview(false);
                                    self.builtin_shell.dock_preview_quiet = Some(app_id.clone());
                                    if self.builtin_shell.is_overview_open() {
                                        self.close_overview(false);
                                        let _ = self.wm_focus_window(wid);
                                    } else {
                                        let _ = self.wm_minimize_window(wid);
                                    }
                                }
                            }
                        }
                    }
                    DockAction::OpenContextMenu {
                        id,
                        local_x,
                        local_y,
                    } => {
                        self.open_dock_context_menu(id, local_x, local_y);
                    }
                    DockAction::DragMove { local_x, local_y, .. } => {
                        self.close_dock_preview(false);
                        let now: Duration = self.clock.now().into();
                        let (x, y) = self.dock_local_to_output(local_x, local_y);
                        let slide = self.builtin_shell.dock_slide_offset();
                        if let Some(dock) = self.builtin_shell.dock_mut() {
                            let slot = dock.drop_slot_at(x - slide.x as f32, y - slide.y as f32);
                            dock.set_drop_slot(slot, now);
                        }
                        self.sync_dock_visibility();
                        self.mark_dirty();
                    }
                    DockAction::DragEnd { id, local_x, local_y } => {
                        let (x, y) = self.dock_local_to_output(local_x, local_y);
                        self.drop_dock_icon(&id, x, y);
                    }
                }
            }
        }

        // 3.5. DockPreview actions (window select, close button / middle-click, hover Aero Peek).
        if let Some(actions) = self
            .builtin_shell
            .dock_preview_mut()
            .map(DockPreviewLayer::take_actions)
        {
            for action in actions {
                match action {
                    DockPreviewAction::ActivateWindow(wid) => {
                        self.close_dock_preview(false);
                        let _ = self.wm_focus_window(wid);
                    }
                    DockPreviewAction::CloseWindow(wid) => {
                        if self.builtin_shell.peek_window_id == Some(wid) {
                            self.set_dock_preview_peek(None);
                        }
                        let _ = self.wm_close_window(wid);
                        self.builtin_shell.dock_preview_thumbs_dirty = true;
                        self.mark_dirty();
                    }
                    DockPreviewAction::HoverChanged(wid) => {
                        // Between cards or over a card's close button the preview reports "no
                        // card": the peek stays on the last window instead of flashing the others
                        // back to full opacity. It ends when the pointer leaves the preview.
                        if wid.is_some() && self.builtin_shell.is_dock_preview_open() {
                            self.set_dock_preview_peek(wid);
                        }
                    }
                }
            }
        }

        // 4. ContextMenu activation (primary, submenu, or Finder tag dot).
        let activation = self
            .builtin_shell
            .context_menu
            .as_ref()
            .and_then(ContextMenuLayer::take_activation);
        if let Some(act) = activation {
            let active = self.builtin_shell.active_menu.clone();
            self.close_context_menu();
            match active {
                Some(ActiveContextMenu::Desktop(spec)) => {
                    if let Some(cmd) = spec.resolve(act) {
                        if let Some(desk) = self.builtin_shell.desktop_mut() {
                            desk.execute_context_cmd(cmd, spec.anchor_x, spec.anchor_y);
                        }
                        self.ensure_desktop_inotify_watcher();
                        self.drain_desktop_actions();
                        self.mark_dirty();
                    }
                }
                Some(ActiveContextMenu::Dock { app_id }) => {
                    if let MenuActivation::Primary(idx) = act {
                        self.handle_dock_menu_action(&app_id, idx);
                    }
                }
                Some(ActiveContextMenu::AppGrid { key }) => {
                    if let MenuActivation::Primary(idx) = act {
                        self.handle_app_grid_menu_action(&key, idx);
                    }
                }
                Some(ActiveContextMenu::Tray { key, ids, sub_ids }) => {
                    let id = match act {
                        MenuActivation::Primary(i) => ids.get(i).copied(),
                        MenuActivation::Submenu { parent, index } => sub_ids.get(&parent).and_then(|v| v.get(index)).copied(),
                        MenuActivation::Tag(_) => None,
                    };
                    if let Some(id) = id {
                        self.builtin_shell.tray.send_async(format!("click {key} {id}"));
                    }
                }
                None => {}
            }
        }

        // 5. Overview actions.
        if let Some(actions) = self
            .builtin_shell
            .overview_mut()
            .map(OverviewLayer::take_actions)
        {
            for action in actions {
                match action {
                    OverviewAction::ActivateWindow(wid) => {
                        self.close_overview(false);
                        let _ = self.wm_focus_window(wid);
                    }
                    OverviewAction::CloseWindow(wid) => {
                        let _ = self.wm_close_window(wid);
                        self.builtin_shell.overview_thumbs_dirty = true;
                        self.mark_dirty();
                    }
                    OverviewAction::SwitchWorkspace(ws) => {
                        if let Err(err) = self.wm_switch_workspace(ws) {
                            warn!(workspace = ws, %err, "Failed to switch workspace from Overview");
                        }
                    }
                    OverviewAction::AddWorkspace => {
                        let _ = self.add_workspace_from_overview();
                    }
                    OverviewAction::MoveWindowToWorkspace {
                        window_id,
                        workspace,
                    } => {
                        if let Err(err) =
                            self.wm_move_window_to_workspace(window_id, workspace, false)
                        {
                            warn!(window_id, workspace, %err, "Failed to move window from Overview");
                        } else {
                            self.builtin_shell.overview_thumbs_dirty = true;
                            self.sync_overview_state();
                            self.mark_dirty();
                        }
                    }
                    OverviewAction::MoveWindowToNewWorkspace { window_id } => {
                        if let Some(new_ws) = self.add_workspace_from_overview() {
                            if let Err(err) =
                                self.wm_move_window_to_workspace(window_id, new_ws, false)
                            {
                                warn!(window_id, new_ws, %err, "Failed to move window to new workspace");
                            } else {
                                self.builtin_shell.overview_thumbs_dirty = true;
                                self.sync_overview_state();
                                self.mark_dirty();
                            }
                        }
                    }
                    OverviewAction::LaunchApp {
                        id,
                        exec,
                        terminal,
                    } => {
                        self.close_overview(false);
                        if !exec.is_empty() {
                            let argv = if terminal {
                                let mut v = vec!["favor-terminal".to_string(), "-e".to_string()];
                                v.extend(exec);
                                v
                            } else {
                                exec
                            };
                            self.spawn_shell_command_with_id(Some(&id), &argv);
                            let now: Duration = self.clock.now().into();
                            if let Some(dock) = self.builtin_shell.dock_mut() {
                                dock.start_launch_bounce(&id, now);
                            }
                            self.mark_dirty();
                        }
                    }
                    OverviewAction::ModeChanged(m) => {
                        self.set_overview_mode(m);
                    }
                    OverviewAction::Dismiss => {
                        self.close_overview(true);
                    }
                    OverviewAction::AppDragHover(pos) => {
                        let now: Duration = self.clock.now().into();
                        let slide = self.builtin_shell.dock_slide_offset();
                        let dragged_id = if pos.is_some() {
                            self.builtin_shell.overview_drag_app_id.clone()
                        } else {
                            self.builtin_shell.overview_drag_app_id = None;
                            None
                        };
                        if let Some(dock) = self.builtin_shell.dock_mut() {
                            let slot = pos.and_then(|(x, y)| {
                                dock.drop_slot_at_for_app(
                                    x as f32 - slide.x as f32,
                                    y as f32 - slide.y as f32,
                                    dragged_id.as_deref(),
                                )
                            });
                            dock.set_drop_target(slot, dragged_id.as_deref(), now);
                        }
                        self.sync_dock_visibility();
                        self.mark_dirty();
                    }
                    OverviewAction::AppDroppedOutside { id, x, y } => {
                        self.drop_app_outside_grid(&id, x as f32, y as f32);
                    }
                    OverviewAction::AppContextMenu { key, x, y } => {
                        self.open_app_grid_context_menu(key, x as f32, y as f32);
                    }
                    OverviewAction::SaveAppsLayout(apps) => {
                        if self.wm.settings.apps != apps {
                            self.wm.settings.apps = apps;
                            if let Err(err) = self.wm.save_settings() {
                                warn!(%err, "Failed to save the applications grid layout");
                            }
                        }
                    }
                }
            }
        }

        // 6. Alt+Tab WindowSwitcher direct card click (`picked`).
        let picked_win = self
            .builtin_shell
            .switcher()
            .and_then(WindowSwitcherLayer::take_picked_window_id);
        if let Some(wid) = picked_win {
            if let Some(sw) = self.builtin_shell.switcher_mut() {
                sw.close();
            }
            self.builtin_shell.switcher_thumbs_dirty = false;
            let _ = self.wm_focus_window(wid);
            self.schedule_pointer_focus_refresh();
            self.mark_dirty();
        }

        // 7. ControlCenter actions.
        if let Some(actions) = self
            .builtin_shell
            .control_center
            .as_ref()
            .map(ControlCenterLayer::take_actions)
        {
            for action in actions {
                self.handle_control_action(action);
            }
        }

        // 8. CalendarPopover actions.
        if let Some(actions) = self
            .builtin_shell
            .calendar
            .as_mut()
            .map(CalendarLayer::take_actions)
        {
            for action in actions {
                self.handle_calendar_action(action);
            }
        }

        // 9. Notification Banner actions.
        if let Some(actions) = self
            .builtin_shell
            .banner
            .as_ref()
            .map(BannerLayer::take_actions)
        {
            for action in actions {
                self.handle_banner_action(action);
            }
        }

        // 10. Built-in LockScreen actions.
        if let Some(actions) = self
            .builtin_shell
            .lock_screen
            .as_ref()
            .map(LockScreenLayer::take_actions)
        {
            for action in actions {
                if crate::remote::is_remote_greeter() {
                    // Remote sign-in screen: report who signed in and quit; the remote
                    // session manager connects the viewer to that person's desktop.
                    let root = self.wm.config_root().to_path_buf();
                    let login = match action {
                        LockAction::Unlocked => favor_config::users::session_login(&root),
                        LockAction::SwitchUser(l) => l,
                        LockAction::OpenPowerMenu => continue,
                    }
                    .unwrap_or_else(|| favor_config::users::primary_login(&root));
                    println!("LOGIN {login}");
                    use std::io::Write as _;
                    let _ = std::io::stdout().flush();
                    self.running.store(false, std::sync::atomic::Ordering::SeqCst);
                    continue;
                }
                match action {
                    LockAction::Unlocked => {
                        // Their desktop may be running on another terminal already.
                        match favor_config::session_account().map(|a| a.0) {
                            Some(l) if crate::user_sessions::find_other(&l).is_some() => {
                                self.switch_session_user(Some(l));
                            }
                            _ => self.unlock_builtin_session(),
                        }
                    }
                    LockAction::OpenPowerMenu => {
                        self.open_power_menu();
                        crate::ipc::broadcast_event(self, "power-menu");
                    }
                    LockAction::SwitchUser(login) => {
                        self.switch_session_user(login);
                    }
                }
            }
        }

        // 11. Modal PowerMenu actions.
        if let Some(actions) = self
            .builtin_shell
            .power_menu
            .as_ref()
            .map(PowerMenuLayer::take_actions)
        {
            for action in actions {
                self.handle_power_action(action);
            }
        }

        // 12. Interactive Screenshot / Recording UI actions.
        if let Some(actions) = self
            .builtin_shell
            .screenshot_ui
            .as_ref()
            .map(ScreenshotLayer::take_actions)
        {
            for action in actions {
                self.handle_screenshot_action(action);
            }
        }
    }

    fn handle_control_action(&mut self, action: ControlAction) {
        let lang = self.wm.settings.locale.language.clone();
        match action {
            ControlAction::ToggleWifi => {
                if self.builtin_shell.system_status.has_wifi {
                    if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                        worker.send(SysCommand::ToggleWifi { lang });
                    }
                }
            }
            ControlAction::WifiDrawerOpened | ControlAction::WifiRescan => {
                if self.builtin_shell.system_status.has_wifi
                    && self.builtin_shell.system_status.wifi_on
                {
                    if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                        worker.send(SysCommand::ScanWifi);
                    }
                }
            }
            ControlAction::WifiConnect { ssid, password } => {
                if self.builtin_shell.system_status.has_wifi
                    && self.builtin_shell.system_status.wifi_on
                {
                    if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                        worker.send(SysCommand::ConnectWifi { ssid, password, lang });
                    }
                }
            }
            ControlAction::OpenWifiSettings => {
                self.close_control_center_force();
                self.spawn_shell_command(&[
                    "favor-settings".to_string(),
                    "--page".to_string(),
                    "network".to_string(),
                ]);
            }
            ControlAction::ToggleBt => {
                if self.builtin_shell.system_status.has_bt {
                    if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                        worker.send(SysCommand::ToggleBt { lang });
                    }
                }
            }
            ControlAction::BtDrawerOpened | ControlAction::BtRescan => {
                if self.builtin_shell.system_status.has_bt
                    && self.builtin_shell.system_status.bt_on
                {
                    if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                        worker.send(SysCommand::RefreshBtDevices);
                    }
                }
            }
            ControlAction::ToggleBtDevice { mac, connect } => {
                if self.builtin_shell.system_status.has_bt
                    && self.builtin_shell.system_status.bt_on
                {
                    if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                        worker.send(SysCommand::ToggleBtDevice { mac, connect, lang });
                    }
                }
            }
            ControlAction::OpenBtSettings => {
                self.close_control_center_force();
                self.spawn_shell_command(&[
                    "favor-settings".to_string(),
                    "--page".to_string(),
                    "bluetooth".to_string(),
                ]);
            }
            ControlAction::PasswordInputActive(active) => {
                self.set_control_center_keyboard_focus(active);
            }
            ControlAction::ToggleDnd => {
                let next = !self.builtin_shell.system_status.dnd;
                self.set_shell_dnd_local(next);
                if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                    client.set_dnd(next);
                }
            }
            ControlAction::ToggleTheme => {
                // Runs after this click is fully handled: shell actions are drained from inside
                // the pointer's button dispatch, which holds the pointer lock, and the reveal
                // needs the pointer position — asking for it here deadlocked the compositor
                // (frozen screen, watchdog restart) on every click of the theme tile.
                self.handle.insert_idle(|state| state.toggle_theme_from_quick_settings());
            }
            ControlAction::ToggleAirplane => {
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::ToggleAirplane { lang });
                }
            }
            ControlAction::SelectSink(i) => {
                let id = self.builtin_shell.system_status.sinks.get(i).map(|s| s.0);
                if let (Some(id), Some(worker)) = (id, self.builtin_shell.sys_worker.as_ref()) {
                    worker.send(SysCommand::SetDefaultSink(id));
                }
            }
            ControlAction::ToggleVpn => {
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::ToggleVpn { lang });
                }
            }
            ControlAction::CyclePowerMode => {
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::CyclePowerMode);
                }
            }
            ControlAction::ToggleNightLight => {
                let d = &mut self.wm.settings.display;
                let on_now = d.night_light_active_at(crate::night_light::local_minutes());
                // A manual toggle overrides the schedule, like GNOME's «Disable until tomorrow».
                d.night_light_scheduled = false;
                d.night_light = !on_now;
                if let Err(err) = self.wm.save_settings() {
                    warn!(%err, "Failed to save night light setting");
                }
                self.update_night_light();
            }
            ControlAction::Screenshot => {
                self.close_control_center_force();
                self.open_screenshot_ui(CaptureMode::Region, CaptureKind::Screenshot);
            }
            ControlAction::ToggleRecord => {
                self.close_control_center_force();
                self.toggle_screen_recording();
            }
            ControlAction::SetVolume(v) => {
                let clamped = v.clamp(0.0, 100.0);
                self.builtin_shell.system_status.volume = clamped;
                if clamped > 0.0 && self.builtin_shell.system_status.muted {
                    self.builtin_shell.system_status.muted = false;
                }
                let st = self.builtin_shell.system_status.clone();
                if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
                    bar.apply_system_status(&st);
                }
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::SetVolume(clamped));
                }
                // Feedback at the new level while the slider moves (like the volume keys), at most
                // every 180 ms so dragging does not turn into a buzz.
                {
                    static LAST: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
                    let due = LAST.lock().map(|mut last| {
                        let due = last.is_none_or(|t| t.elapsed() >= Duration::from_millis(180));
                        if due {
                            *last = Some(std::time::Instant::now());
                        }
                        due
                    });
                    if due.unwrap_or(false) && clamped > 0.0 && !self.builtin_shell.system_status.muted {
                        favor_config::sound::play(favor_config::sound::event::VOLUME);
                    }
                }
                self.mark_dirty();
            }
            ControlAction::ToggleMute => {
                let next_muted = !self.builtin_shell.system_status.muted;
                self.builtin_shell.system_status.muted = next_muted;
                let st = self.builtin_shell.system_status.clone();
                if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
                    bar.apply_system_status(&st);
                }
                if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                    cc.apply_system_status(&st);
                }
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::ToggleMute { show_osd: false });
                }
                self.mark_dirty();
            }
            ControlAction::SetKbdLight(v) => {
                // Cached max; the write itself runs in the background (see handle_kbd_backlight).
                if let Some((cur, max)) = self.builtin_shell.system_status.kbd_light {
                    let level = ((v / 100.0) * max as f32).round().clamp(0.0, max as f32) as u32;
                    if level != cur {
                        favor_sys::hardware::set_kbd_backlight_async(level);
                    }
                    self.builtin_shell.system_status.kbd_light = Some((level, max));
                    let st = self.builtin_shell.system_status.clone();
                    // Snap the slider to the level the keyboard will have.
                    if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                        cc.apply_system_status(&st);
                    }
                }
                self.mark_dirty();
            }
            ControlAction::SetBrightness(v) => {
                let clamped = v.clamp(5.0, 100.0);
                self.builtin_shell.system_status.brightness = clamped;
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::SetBrightness(clamped));
                }
                self.mark_dirty();
            }
            ControlAction::OpenSettings => {
                self.close_control_center_force();
                self.spawn_shell_command(&["favor-settings".to_string()]);
            }
            ControlAction::Lock => {
                self.close_control_center_force();
                self.lock_builtin_session();
            }
            ControlAction::PowerMenu => {
                self.close_control_center_force();
                self.open_power_menu();
                crate::ipc::broadcast_event(self, "power-menu");
            }
        }
    }

    fn handle_calendar_action(&mut self, action: CalendarAction) {
        let now: Duration = self.clock.now().into();
        match action {
            CalendarAction::ClearNotices => {
                self.builtin_shell.notify_history.clear();
                if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                    client.clear();
                }
                self.sync_calendar_notices();
            }
            CalendarAction::DismissNotice(id) => {
                self.builtin_shell.notify_history.remove(id);
                self.builtin_shell.banner_queue.close_remote(id, now);
                if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                    client.dismiss(id);
                }
                self.sync_calendar_notices();
                self.sync_banners_and_timer();
            }
            CalendarAction::OpenNotice(id) => {
                self.builtin_shell.notify_history.remove(id);
                self.builtin_shell.banner_queue.close_remote(id, now);
                self.builtin_shell.banner_queue.close(id, true, now);
                if self.builtin_shell.local_update_notices.contains_key(&id) {
                    self.handle_local_update_action(id, "default");
                } else if self.builtin_shell.local_media_notices.contains_key(&id) {
                    self.handle_local_media_action(id, "default");
                } else if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                    client.action(id, "default");
                }
                self.sync_calendar_notices();
                self.sync_banners_and_timer();
            }
        }
    }

    fn handle_banner_action(&mut self, action: BannerAction) {
        let now: Duration = self.clock.now().into();
        match action {
            BannerAction::Clicked { id, is_local } => {
                self.builtin_shell.banner_queue.close(id, is_local, now);
                if is_local {
                    self.builtin_shell.notify_history.remove(id);
                    if self.builtin_shell.local_update_notices.contains_key(&id) {
                        self.handle_local_update_action(id, "default");
                    } else {
                        self.handle_local_media_action(id, "default");
                    }
                    self.sync_calendar_notices();
                } else {
                    self.builtin_shell.notify_history.remove(id);
                    if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                        client.action(id, "default");
                    }
                    self.sync_calendar_notices();
                }
                self.sync_banners_and_timer();
            }
            BannerAction::Action { id, key, is_local } => {
                self.builtin_shell.banner_queue.close(id, is_local, now);
                if is_local {
                    self.builtin_shell.notify_history.remove(id);
                    if self.builtin_shell.local_update_notices.contains_key(&id) {
                        self.handle_local_update_action(id, &key);
                    } else {
                        self.handle_local_media_action(id, &key);
                    }
                    self.sync_calendar_notices();
                } else {
                    self.builtin_shell.notify_history.remove(id);
                    if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                        client.action(id, &key);
                    }
                    self.sync_calendar_notices();
                }
                self.sync_banners_and_timer();
            }
            BannerAction::Dismiss { id, is_local } => {
                self.builtin_shell.banner_queue.close(id, is_local, now);
                if is_local {
                    self.builtin_shell.notify_history.remove(id);
                    self.sync_calendar_notices();
                } else {
                    self.builtin_shell.notify_history.remove(id);
                    if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                        client.dismiss(id);
                    }
                    self.sync_calendar_notices();
                }
                self.sync_banners_and_timer();
            }
        }
    }

    fn drain_desktop_actions(&mut self) {
        let Some(actions) = self
            .builtin_shell
            .desktop()
            .map(DesktopLayer::take_actions)
        else {
            return;
        };
        for action in actions {
            match action {
                DesktopAction::Open(entry) => {
                    let (prog, mut args) = open_command_for_entry(&entry);
                    let mut argv = Vec::with_capacity(args.len() + 1);
                    argv.push(prog);
                    argv.append(&mut args);
                    self.spawn_shell_command(&argv);
                }
                DesktopAction::LaunchCommand { program, mut args } => {
                    let mut argv = Vec::with_capacity(args.len() + 1);
                    argv.push(program);
                    argv.append(&mut args);
                    self.spawn_shell_command(&argv);
                }
                DesktopAction::OpenContextMenu { x, y, .. } => {
                    self.open_desktop_context_menu(x, y);
                }
                DesktopAction::PasteRequested { near_x, near_y } => {
                    self.paste_clipboard_files_to_desktop_near(near_x, near_y);
                }
                DesktopAction::ClipboardCopied { paths, cut } => {
                    favor_fileops::clipboard::write_system_file_clipboard(&paths, cut);
                }
                DesktopAction::RevealInFiles(path) => {
                    self.spawn_shell_command(&[
                        "favor-files".to_string(),
                        "--select".to_string(),
                        path.to_string_lossy().into_owned(),
                    ]);
                }
                DesktopAction::ShowProperties(path) => {
                    self.spawn_shell_command(&[
                        "favor-files".to_string(),
                        "--properties".to_string(),
                        path.to_string_lossy().into_owned(),
                    ]);
                }
                DesktopAction::OpenDesktopInFiles(dir) => {
                    self.spawn_shell_command(&[
                        "favor-files".to_string(),
                        dir.to_string_lossy().into_owned(),
                    ]);
                }
                DesktopAction::OpenTrash => {
                    self.spawn_shell_command(&[
                        "favor-files".to_string(),
                        "trash://".to_string(),
                    ]);
                }
                DesktopAction::OpenTerminal(dir) => {
                    self.spawn_shell_command(&[
                        "favor-terminal".to_string(),
                        "--cwd".to_string(),
                        dir.to_string_lossy().into_owned(),
                    ]);
                }
                DesktopAction::ChangeWallpaper => {
                    self.spawn_shell_command(&[
                        "favor-settings".to_string(),
                        "--page".to_string(),
                        "appearance".to_string(),
                    ]);
                }
                DesktopAction::DesktopSettings => {
                    self.spawn_shell_command(&[
                        "favor-settings".to_string(),
                        "--page".to_string(),
                        "desktop".to_string(),
                    ]);
                }
                DesktopAction::LaunchFilesOperation { op, dest, sources } => {
                    let mut argv = vec![
                        "favor-files".to_string(),
                        "--operation".to_string(),
                        op,
                        "--dest".to_string(),
                        dest.to_string_lossy().into_owned(),
                    ];
                    for s in sources {
                        argv.push(s.to_string_lossy().into_owned());
                    }
                    self.spawn_shell_command(&argv);
                }
            }
        }
    }

    /// Dock-local position (from the dock window) in output-local logical coordinates.
    fn dock_local_to_output(&self, local_x: f32, local_y: f32) -> (f32, f32) {
        match self.builtin_shell.dock() {
            Some(dock) => {
                let wr = dock.window_rect();
                let slide = self.builtin_shell.dock_slide_offset();
                (wr.x + slide.x as f32 + local_x, wr.y + slide.y as f32 + local_y)
            }
            None => (local_x, local_y),
        }
    }

    /// An icon dragged inside the dock was released: it moves to the slot under the pointer
    /// (an open, unpinned app gets pinned there). Dropped away from the dock, nothing changes.
    fn drop_dock_icon(&mut self, id: &str, x: f32, y: f32) {
        let now: Duration = self.clock.now().into();
        let slide = self.builtin_shell.dock_slide_offset();
        let adj_x = x - slide.x as f32;
        let adj_y = y - slide.y as f32;
        let slot = self
            .builtin_shell
            .dock()
            .and_then(|d| d.drop_slot_at(adj_x, adj_y));
        if id == favor_shell::dock::LAUNCHER_APP_ID {
            if let Some(dock) = self.builtin_shell.dock_mut() {
                dock.set_drop_slot(None, now);
            }
            self.sync_dock_visibility();
            self.mark_dirty();
            return;
        }
        if let Some(slot) = slot {
            // The dragged icon itself occupies a slot before the drop point: count without it.
            let own = self
                .builtin_shell
                .dock()
                .and_then(|d| d.slot_of(id))
                .filter(|own| *own < slot);
            let slot = if own.is_some() { slot - 1 } else { slot };
            let key = self
                .builtin_shell
                .dock()
                .and_then(|d| d.pin_key_of(id))
                .unwrap_or_else(|| id.to_string());
            let index = self
                .builtin_shell
                .dock()
                .map(|d| d.pinned_index_for_slot_excluding(slot, &self.wm.settings.dock.pinned, id))
                .unwrap_or(self.wm.settings.dock.pinned.len());
            let before = self.wm.settings.dock.pinned.clone();
            if !key.eq_ignore_ascii_case(id) {
                self.wm
                    .settings
                    .dock
                    .pinned
                    .retain(|p| !p.eq_ignore_ascii_case(id));
            }
            let _ = favor_shell::dock::pin_at(&mut self.wm.settings.dock.pinned, &key, index);
            let changed = self.wm.settings.dock.pinned != before;
            if changed {
                if let Some(dock) = self.builtin_shell.dock_mut() {
                    dock.commit_drop_slot(&key, now);
                }
                if let Err(err) = self.wm.save_settings() {
                    warn!(%err, "Failed to save dock pinned apps to favor.toml");
                }
                self.on_shell_settings_changed();
            } else {
                if let Some(dock) = self.builtin_shell.dock_mut() {
                    dock.set_drop_slot(None, now);
                }
                self.sync_dock_visibility();
            }
            if let Some(dock) = self.builtin_shell.dock_mut() {
                dock.trigger_accept_pulse(None, id, now);
            }
        } else {
            if let Some(dock) = self.builtin_shell.dock_mut() {
                dock.set_drop_slot(None, now);
            }
            self.sync_dock_visibility();
        }
        self.mark_dirty();
    }

    /// Pins (or reorders) `id` at the dock drop slot under output-local `(x, y)`.
    /// Returns `true` when the pointer landed on a valid dock drop slot.
    fn pin_app_at_dock_slot(&mut self, id: &str, x: f32, y: f32) -> bool {
        let now: Duration = self.clock.now().into();
        let slide = self.builtin_shell.dock_slide_offset();
        let adj_x = x - slide.x as f32;
        let adj_y = y - slide.y as f32;
        let slot = self
            .builtin_shell
            .dock()
            .and_then(|d| d.drop_slot_at_for_app(adj_x, adj_y, Some(id)));
        let Some(slot) = slot else {
            if let Some(dock) = self.builtin_shell.dock_mut() {
                dock.set_drop_target(None, None, now);
            }
            self.sync_dock_visibility();
            return false;
        };

        let key = self
            .builtin_shell
            .dock()
            .and_then(|d| d.pin_key_of(id))
            .unwrap_or_else(|| id.to_string());
        let index = self
            .builtin_shell
            .dock()
            .map(|d| d.pinned_index_for_slot_excluding(slot, &self.wm.settings.dock.pinned, id))
            .unwrap_or(self.wm.settings.dock.pinned.len());
        let before = self.wm.settings.dock.pinned.clone();
        if !key.eq_ignore_ascii_case(id) {
            self.wm
                .settings
                .dock
                .pinned
                .retain(|p| !p.eq_ignore_ascii_case(id));
        }
        let _ = favor_shell::dock::pin_at(&mut self.wm.settings.dock.pinned, &key, index);
        let changed = self.wm.settings.dock.pinned != before;
        if changed {
            if let Some(dock) = self.builtin_shell.dock_mut() {
                dock.commit_drop_slot(&key, now);
            }
            if let Err(err) = self.wm.save_settings() {
                warn!(%err, "Failed to save dock pinned apps to favor.toml");
            }
            self.on_shell_settings_changed();
        } else {
            if let Some(dock) = self.builtin_shell.dock_mut() {
                dock.set_drop_target(None, None, now);
            }
            self.sync_dock_visibility();
        }
        if let Some(dock) = self.builtin_shell.dock_mut() {
            dock.trigger_accept_pulse(None, &key, now);
        }
        true
    }

    /// Pins `id` at the dock slot under `(x, y)` (output-local logical), or puts a shortcut on
    /// the desktop when dropped elsewhere.
    fn drop_app_outside_grid(&mut self, id: &str, x: f32, y: f32) {
        self.builtin_shell.overview_drag_app_id = None;
        if !self.pin_app_at_dock_slot(id, x, y) {
            self.add_app_to_desktop(id, Some((x, y)));
        }
        self.mark_dirty();
    }

    fn add_app_to_desktop(&mut self, id: &str, at: Option<(f32, f32)>) {
        let Some(path) = self
            .builtin_shell
            .overview()
            .and_then(|ov| favor_shell::apps::desktop_file_path(ov.data_dirs(), id))
        else {
            warn!(id, "No .desktop file to put on the desktop");
            return;
        };
        let geo = self.builtin_shell.last_output_geo;
        let (x, y) = at.unwrap_or((geo.size.w as f32 / 2.0, geo.size.h as f32 / 2.0));
        if let Some(desk) = self.builtin_shell.desktop_mut() {
            if let Err(err) = desk.add_app_shortcut_near(&path, x, y) {
                warn!(id, %err, "Failed to add the app shortcut to the desktop");
            }
        }
    }

    fn open_app_grid_context_menu(&mut self, key: String, x: f32, y: f32) {
        let pinned = self.wm.settings.dock.pinned.iter().any(|p| p.eq_ignore_ascii_case(&key));
        let Some(items) = self.builtin_shell.overview().map(|ov| ov.app_context_menu_items(&key, pinned)) else {
            return;
        };
        let out_geo = self.builtin_shell.last_output_geo;
        let scale = self.builtin_shell.last_scale;
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.open(items, x, y, out_geo.size.w.max(1) as f32, out_geo.size.h.max(1) as f32, scale);
            self.builtin_shell.active_menu = Some(ActiveContextMenu::AppGrid { key });
            self.mark_dirty();
        }
    }

    fn handle_app_grid_menu_action(&mut self, key: &str, idx: usize) {
        let effect = self.builtin_shell.overview_mut().and_then(|ov| ov.apply_app_menu(key, idx));
        // Layout edits come back as `SaveAppsLayout` actions.
        let pending = self.builtin_shell.overview_mut().map(OverviewLayer::take_actions).unwrap_or_default();
        for a in pending {
            if let OverviewAction::SaveAppsLayout(apps) = a {
                self.wm.settings.apps = apps;
                if let Err(err) = self.wm.save_settings() {
                    warn!(%err, "Failed to save the applications grid layout");
                }
            }
        }
        match effect {
            Some(AppMenuEffect::Launch { id, exec, terminal }) => {
                self.close_overview(false);
                let argv = if terminal {
                    let mut v = vec!["favor-terminal".to_string(), "-e".to_string()];
                    v.extend(exec);
                    v
                } else {
                    exec
                };
                self.spawn_shell_command_with_id(Some(&id), &argv);
                let now: Duration = self.clock.now().into();
                if let Some(dock) = self.builtin_shell.dock_mut() {
                    dock.start_launch_bounce(&id, now);
                }
            }
            Some(AppMenuEffect::TogglePin(id)) => {
                let pins = &mut self.wm.settings.dock.pinned;
                if pins.iter().any(|p| p.eq_ignore_ascii_case(&id)) {
                    pins.retain(|p| !p.eq_ignore_ascii_case(&id));
                } else {
                    pins.push(id.clone());
                }
                if let Err(err) = self.wm.save_settings() {
                    warn!(%err, "Failed to save dock pinned apps to favor.toml");
                }
                self.on_shell_settings_changed();
                let now: Duration = self.clock.now().into();
                if let Some(dock) = self.builtin_shell.dock_mut() {
                    dock.trigger_accept_pulse(None, &id, now);
                }
            }
            Some(AppMenuEffect::AddToDesktop(id)) => self.add_app_to_desktop(&id, None),
            Some(AppMenuEffect::ShowInStore(id)) => {
                self.close_overview(false);
                self.spawn_shell_command(&["favor-store".to_string(), id]);
            }
            Some(AppMenuEffect::Uninstall(id)) => {
                self.close_overview(false);
                self.spawn_shell_command(&[
                    "favor-settings".to_string(),
                    "--page".to_string(),
                    "apps".to_string(),
                    "--remove".to_string(),
                    id,
                ]);
            }
            None => {}
        }
        self.mark_dirty();
    }

    fn run_hot_corner_action(&mut self, action: favor_config::HotAction) {
        use favor_config::HotAction as H;
        match action {
            H::None => {}
            H::Overview => self.open_overview(0),
            H::Apps => self.open_overview(1),
            H::ShowDesktop => self.wm_toggle_show_desktop(),
            H::Notifications => self.open_calendar_popover(),
            H::QuickSettings => self.open_control_center(),
            H::Lock => self.lock_builtin_session(),
            H::ScreenOff => self.backend_data.set_dpms(false),
        }
        self.mark_dirty();
    }

    fn handle_dock_menu_action(&mut self, app_id: &str, idx: usize) {
        let Some(action) = DockMenuAction::from_index(idx) else {
            return;
        };
        match action {
            DockMenuAction::NewWindow => {
                let exec = self
                    .builtin_shell
                    .dock()
                    .and_then(|d| d.item_by_id(app_id))
                    .map(|it| it.exec.clone())
                    .unwrap_or_default();
                if !exec.is_empty() {
                    let now: Duration = self.clock.now().into();
                    if let Some(origin) = self.dock_icon_center_for_app(app_id) {
                        let exec_name = exec
                            .first()
                            .and_then(|p| Path::new(p).file_name())
                            .and_then(|s| s.to_str())
                            .unwrap_or(app_id)
                            .to_string();
                        self.wm
                            .record_dock_launch(app_id.to_string(), exec_name, origin, now);
                    }
                    self.spawn_shell_command_with_id(Some(app_id), &exec);
                    if let Some(dock) = self.builtin_shell.dock_mut() {
                        dock.start_launch_bounce(app_id, now);
                    }
                    self.mark_dirty();
                }
            }
            DockMenuAction::TogglePin => {
                let item = self
                    .builtin_shell
                    .dock()
                    .and_then(|d| d.item_by_id(app_id))
                    .cloned();
                if let Some(item) = item {
                    if item.pinned {
                        self.wm.settings.dock.pinned.retain(|p| {
                            !p.eq_ignore_ascii_case(&item.pin_key)
                                && !p.eq_ignore_ascii_case(&item.id)
                        });
                    } else if !self
                        .wm
                        .settings
                        .dock
                        .pinned
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(&item.id))
                    {
                        self.wm.settings.dock.pinned.push(item.id);
                    }
                    if let Err(err) = self.wm.save_settings() {
                        warn!(%err, "Failed to save dock pinned apps to favor.toml");
                    }
                    self.on_shell_settings_changed();
                }
            }
            DockMenuAction::CloseAllWindows => {
                let ids: Vec<u64> = self
                    .builtin_shell
                    .dock()
                    .and_then(|d| d.item_by_id(app_id))
                    .map(|it| it.window_ids.clone())
                    .unwrap_or_default();
                for wid in ids {
                    let _ = self.wm_close_window(wid);
                }
            }
        }
    }

    fn paste_clipboard_files_to_desktop_near(&mut self, near_x: f32, near_y: f32) {
        let mime = if self
            .builtin_shell
            .clipboard_mimes
            .iter()
            .any(|m| m == MIME_GNOME_COPIED_FILES)
        {
            Some(MIME_GNOME_COPIED_FILES)
        } else if self
            .builtin_shell
            .clipboard_mimes
            .iter()
            .any(|m| m == MIME_URI_LIST)
        {
            Some(MIME_URI_LIST)
        } else {
            None
        };

        let Some(mime) = mime else {
            // Fall back to internal Desktop clipboard (copy/cut inside Desktop).
            if let Some(desk) = self.builtin_shell.desktop_mut() {
                if let Some(clip) = desk.internal_clipboard() {
                    desk.paste_clip(clip, Some((near_x, near_y)));
                    self.mark_dirty();
                }
            }
            return;
        };

        let dest_dir = favor_shell::desktop::desktop_dir(
            self.wm.config_root(),
            &self.wm.settings.session.user_name,
        );
        if let Err(err) = fs::create_dir_all(&dest_dir) {
            warn!(dir = %dest_dir.display(), %err, "Cannot create Desktop dir for paste");
            return;
        }
        self.ensure_desktop_inotify_watcher();

        let Ok((read_fd, write_fd)) = pipe::pipe() else {
            warn!("Failed to create pipe for clipboard paste");
            return;
        };
        if let Err(err) =
            request_data_device_client_selection(&self.seat, mime.to_string(), write_fd)
        {
            debug!(%err, "Clipboard selection request failed during desktop paste; falling back");
            if let Some(desk) = self.builtin_shell.desktop_mut() {
                if let Some(clip) = desk.internal_clipboard() {
                    desk.paste_clip(clip, Some((near_x, near_y)));
                    self.mark_dirty();
                }
            }
            return;
        }
        let _ = self.display_handle.flush_clients();

        let is_gnome = mime == MIME_GNOME_COPIED_FILES;
        let ping = self.builtin_shell.desktop_bg_ping.clone();
        std::thread::spawn(move || {
            let mut file = fs::File::from(read_fd);
            let mut raw = Vec::new();
            let _ = (&mut file)
                .take(CLIPBOARD_MAX_BYTES as u64)
                .read_to_end(&mut raw);
            let text = String::from_utf8_lossy(&raw);
            let (cut, paths) = parse_clipboard_file_uris(&text, is_gnome);
            for src in paths {
                if let Err(err) = paste_one_path(&src, &dest_dir, cut) {
                    warn!(src = %src.display(), dest = %dest_dir.display(), %err, "Desktop paste failed");
                }
            }
            if let Some(p) = ping {
                p.ping();
            }
        });
    }

    /// Prepares and renders dirty Slint shell layers for `output` using `renderer`.
    pub fn prepare_shell_render<R: FavorRenderer>(&mut self, output: &Output, renderer: &mut R) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let Some(output_geo) = self.space.output_geometry(output) else {
            return;
        };
        let primary = self.shell_primary_output_name();
        let active_ws = self.wm.workspaces.active();
        let ws_count = self.wm.workspaces.count();
        let ws_slide_dx = self.wm.workspaces.active_slide_dx(output_geo.size.w as f64);
        let active_app = self.shell_active_app_label();
        let (_, layout_short) = self.current_layout_info();
        let summaries = self.shell_window_summaries();
        let now: Duration = self.clock.now().into();
        let root = self.wm.config_root().to_path_buf();
        let params = ShellRenderParams {
            output,
            output_geo,
            primary_name: primary.as_deref(),
            favor_root: &root,
            settings: &self.wm.settings,
            active_ws,
            ws_count,
            ws_slide_dx,
            active_app: &active_app,
            layout_short: &layout_short,
            windows: &summaries,
            now,
        };
        let just_created = self.builtin_shell.prepare_render(&params, renderer);
        if just_created {
            self.schedule_shell_clock_timer();
            self.ensure_desktop_inotify_watcher();
            self.ensure_desktop_bg_ping();
            self.sync_dock_visibility();
        }
        self.sync_shell_slint_timer();
    }

    fn cancel_hot_corner_timers(&mut self) {
        if let Some(tok) = self.builtin_shell.hot_corner_dwell_timer.take() {
            self.handle.remove(tok);
        }
        if let Some(tok) = self.builtin_shell.hot_corner_decay_timer.take() {
            self.handle.remove(tok);
        }
    }

    fn cancel_hot_corner_charge(&mut self, clear_burst: bool) {
        self.cancel_hot_corner_timers();
        let now: Duration = self.clock.now().into();
        let anim = self.wm.animations_enabled();
        self.builtin_shell.hot_corner.cancel(now, anim, clear_burst);
    }

    fn sync_hot_corner_decay_timer(&mut self) {
        if let Some(tok) = self.builtin_shell.hot_corner_decay_timer.take() {
            self.handle.remove(tok);
        }
        let now: Duration = self.clock.now().into();
        let Some(delay) = self.builtin_shell.hot_corner.next_decay_delay(now) else {
            return;
        };
        let timer = Timer::from_duration(delay.max(Duration::from_millis(1)));
        if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
            state.builtin_shell.hot_corner_decay_timer = None;
            let t: Duration = state.clock.now().into();
            let anim = state.wm.animations_enabled();
            if state.builtin_shell.hot_corner.tick(t, anim) {
                state.mark_dirty();
            }
            state.sync_hot_corner_decay_timer();
            TimeoutAction::Drop
        }) {
            self.builtin_shell.hot_corner_decay_timer = Some(token);
        }
    }

    /// Updates dock edge-reveal state, hot corners (absolute-pointer fallback), and active drags.
    pub fn shell_on_global_pointer_motion(&mut self, global_pos: Point<f64, Logical>) {
        self.shell_on_global_pointer_motion_with_delta(global_pos, None);
    }

    /// Updates dock edge-reveal state, pressure-activated hot corners, and active drags on
    /// every pointer move. Pass `delta_unaccel = Some(...)` for relative devices (mice/touchpads)
    /// and `None` for absolute devices (tablets, VM absolute mouse).
    pub fn shell_on_global_pointer_motion_with_delta(
        &mut self,
        global_pos: Point<f64, Logical>,
        delta_unaccel: Option<Point<f64, Logical>>,
    ) {
        if !self.builtin_shell.is_enabled() || self.builtin_shell.is_installer_mode() {
            return;
        }
        if self.is_session_locked()
            || self.builtin_shell.is_power_menu_open()
            || self.builtin_shell.is_screenshot_ui_open()
        {
            self.cancel_hot_corner_charge(true);
            if self.builtin_shell.is_screenshot_ui_open() {
                let out_geo = self.builtin_shell.last_output_geo;
                let local_x = (global_pos.x - out_geo.loc.x as f64) as f32;
                let local_y = (global_pos.y - out_geo.loc.y as f64) as f32;
                if self.builtin_shell.is_screenshot_dragging() {
                    if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                        ss.on_pointer_motion(local_x, local_y);
                    }
                    self.drain_shell_actions();
                    if self.builtin_shell.needs_redraw() || take_any_redraw() {
                        self.mark_dirty();
                    }
                }
                self.update_screenshot_cursor(global_pos);
            }
            return;
        }
        let out_geo = self.builtin_shell.last_output_geo;
        let local_x = (global_pos.x - out_geo.loc.x as f64) as f32;
        let local_y = (global_pos.y - out_geo.loc.y as f64) as f32;

        // Pressure-activated hot corners (actions & strength from Settings → Multitasking).
        let (ow, oh) = (out_geo.size.w.max(1) as f32, out_geo.size.h.max(1) as f32);
        let now: Duration = self.clock.now().into();
        let anim = self.wm.animations_enabled();
        let suppressed = self.builtin_shell.is_overview_open()
            || self.builtin_shell.is_switcher_open()
            || self.is_session_locked()
            || self.builtin_shell.is_power_menu_open()
            || self.pointer.is_grabbed();
        let hc_res = self.builtin_shell.hot_corner.on_motion(
            local_x,
            local_y,
            ow,
            oh,
            delta_unaccel.map(|d| (d.x, d.y)),
            self.wm.settings.desktop.hot_corner,
            self.wm.settings.desktop.hot_corners,
            self.wm.settings.desktop.hot_corner_pressure,
            suppressed,
            anim,
            now,
        );
        match hc_res {
            crate::hot_corner_fx::HotCornerMotionResult::None => {}
            crate::hot_corner_fx::HotCornerMotionResult::CancelDwell => {
                if let Some(tok) = self.builtin_shell.hot_corner_dwell_timer.take() {
                    self.handle.remove(tok);
                }
            }
            crate::hot_corner_fx::HotCornerMotionResult::Triggered { action, .. } => {
                self.cancel_hot_corner_timers();
                self.run_hot_corner_action(action);
            }
            crate::hot_corner_fx::HotCornerMotionResult::ArmDwell { delay, .. } => {
                if let Some(tok) = self.builtin_shell.hot_corner_dwell_timer.take() {
                    self.handle.remove(tok);
                }
                let timer = Timer::from_duration(delay);
                if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
                    state.builtin_shell.hot_corner_dwell_timer = None;
                    let t: Duration = state.clock.now().into();
                    let anim = state.wm.animations_enabled();
                    let suppressed = state.is_session_locked()
                        || state.builtin_shell.is_power_menu_open()
                        || state.builtin_shell.is_overview_open()
                        || state.builtin_shell.is_switcher_open()
                        || state.pointer.is_grabbed();
                    if let Some((_, action)) = state
                        .builtin_shell
                        .hot_corner
                        .on_dwell_timeout(suppressed, anim, t)
                    {
                        state.run_hot_corner_action(action);
                    } else if state.builtin_shell.hot_corner.is_animating(anim) {
                        state.mark_dirty();
                    }
                    TimeoutAction::Drop
                }) {
                    self.builtin_shell.hot_corner_dwell_timer = Some(token);
                }
            }
        }
        self.sync_hot_corner_decay_timer();
        if self.builtin_shell.hot_corner.is_animating(anim) {
            self.mark_dirty();
        }

        // Close any open dock preview as soon as a window/desktop/DnD drag begins.
        if self.builtin_shell.is_dock_preview_visible()
            && (self.pointer.is_grabbed()
                || self.dnd_icon.is_some()
                || self.builtin_shell.is_desktop_dragging()
                || self.builtin_shell.is_overview_dragging())
        {
            self.close_dock_preview(false);
        }

        if let Some(dock) = self.builtin_shell.dock() {
            let near = is_pointer_near_dock_edge(
                (local_x, local_y),
                out_geo.size.w.max(1) as f32,
                out_geo.size.h.max(1) as f32,
                dock.position(),
            );
            if near != self.builtin_shell.pointer_near_dock_edge || self.pointer.is_grabbed() {
                self.builtin_shell.pointer_near_dock_edge = near;
                self.sync_dock_visibility();
            }
        }

        if self.builtin_shell.is_overview_dragging() {
            if let Some(ov) = self.builtin_shell.overview_mut() {
                ov.on_pointer_motion(local_x, local_y);
            }
            self.drain_shell_actions();
            if self.builtin_shell.needs_redraw() || take_any_redraw() {
                self.mark_dirty();
            }
        }

        if self.builtin_shell.is_desktop_dragging() {
            let mods = self
                .seat
                .get_keyboard()
                .map(|kb| kb.modifier_state())
                .unwrap_or_default();
            if let Some(desk) = self.builtin_shell.desktop_mut() {
                desk.on_pointer_motion_mods(local_x, local_y, mods.ctrl, mods.alt);
            }
            let is_icon_drag = self.builtin_shell.is_desktop_dragging_icons();
            if is_icon_drag {
                self.builtin_shell.desktop_drag_pointer = Some((local_x, local_y));
                let slide = self.builtin_shell.dock_slide_offset();
                let adj_x = local_x - slide.x as f32;
                let adj_y = local_y - slide.y as f32;
                let over_dock_trash = !self.builtin_shell.dock_fully_hidden()
                    && self.builtin_shell.dock().is_some_and(|dock| {
                        dock.item_at_output_pos(adj_x, adj_y).is_some_and(|item| {
                            let low = item.id.to_ascii_lowercase();
                            low.contains("trash") || low.contains("recycle")
                        })
                    });
                let app_id = if over_dock_trash {
                    None
                } else {
                    self.desktop_dragged_app_id()
                };
                if let Some(app_id) = app_id {
                    let slot = self
                        .builtin_shell
                        .dock()
                        .and_then(|dock| dock.drop_slot_at_for_app(adj_x, adj_y, Some(&app_id)));
                    if let Some(dock) = self.builtin_shell.dock_mut() {
                        dock.set_drop_target(slot, Some(&app_id), now);
                    }
                    self.builtin_shell.desktop_dock_drop_active = slot.is_some();
                    self.sync_dock_visibility();
                } else if self.builtin_shell.desktop_dock_drop_active {
                    self.builtin_shell.desktop_dock_drop_active = false;
                    if let Some(dock) = self.builtin_shell.dock_mut() {
                        dock.set_drop_target(None, None, now);
                    }
                    self.sync_dock_visibility();
                }
            } else {
                self.builtin_shell.desktop_drag_pointer = None;
                if self.builtin_shell.desktop_dock_drop_active {
                    self.builtin_shell.desktop_dock_drop_active = false;
                    if let Some(dock) = self.builtin_shell.dock_mut() {
                        dock.set_drop_target(None, None, now);
                    }
                    self.sync_dock_visibility();
                }
            }
            self.drain_shell_actions();
            if self.builtin_shell.needs_redraw()
                || take_any_redraw()
                || self.builtin_shell.has_dock_drop_slot()
            {
                self.mark_dirty();
            }
        }

        // Keep delivering slider drag motion to ControlCenter even if cursor leaves its bounds.
        if self
            .builtin_shell
            .control_center
            .as_ref()
            .is_some_and(ControlCenterLayer::is_pointer_pressed)
        {
            if let Some(cc) = self.builtin_shell.control_center.as_ref() {
                let wr = cc.window_rect();
                cc.on_pointer_motion(local_x - wr.x, local_y - wr.y);
            }
            self.drain_shell_actions();
            if self.builtin_shell.needs_redraw() || take_any_redraw() {
                self.mark_dirty();
            }
        }

        // Keep delivering horizontal card-swipe drag motion to CalendarPopover even if cursor leaves bounds.
        if self
            .builtin_shell
            .calendar
            .as_ref()
            .is_some_and(CalendarLayer::is_pointer_pressed)
        {
            if let Some(cal) = self.builtin_shell.calendar.as_ref() {
                let wr = cal.window_rect();
                cal.on_pointer_motion(local_x - wr.x, local_y - wr.y);
            }
            self.drain_shell_actions();
            if self.builtin_shell.needs_redraw() || take_any_redraw() {
                self.mark_dirty();
            }
        }
    }

    /// Pre-processes pointer button events for open switcher, context menus, and active drags.
    /// Returns `true` if the click was consumed.
    pub fn shell_on_pointer_button_pre(
        &mut self,
        button: u32,
        pressed: bool,
        global_pos: Point<f64, Logical>,
    ) -> bool {
        if !self.builtin_shell.is_enabled() {
            return false;
        }
        let out_geo = self.builtin_shell.last_output_geo;
        let local_x = (global_pos.x - out_geo.loc.x as f64) as f32;
        let local_y = (global_pos.y - out_geo.loc.y as f64) as f32;

        // Finish an active screenshot region drag even if released outside the primary output.
        if !pressed && button == 0x110 && self.builtin_shell.is_screenshot_dragging() {
            if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                ss.on_pointer_motion(local_x, local_y);
                ss.on_pointer_button(button, false);
            }
            self.drain_shell_actions();
            self.update_screenshot_cursor(global_pos);
            if self.builtin_shell.needs_redraw() || take_any_redraw() {
                self.mark_dirty();
            }
            self.sync_shell_slint_timer();
            return true;
        }

        // Finish an active overview window-card drag even if released over TopBar or Dock.
        if !pressed && button == 0x110 && self.builtin_shell.is_overview_dragging() {
            if let Some(ov) = self.builtin_shell.overview_mut() {
                ov.on_pointer_motion(local_x, local_y);
                ov.on_pointer_button(button, false);
            }
            self.drain_shell_actions();
            if self.builtin_shell.needs_redraw() || take_any_redraw() {
                self.mark_dirty();
            }
            self.sync_shell_slint_timer();
            return true;
        }

        // Finish an active desktop icon/rubber-band drag even if released over a window, dock, or panel.
        if !pressed && button == 0x110 && self.builtin_shell.is_desktop_dragging() {
            let now: Duration = self.clock.now().into();
            self.builtin_shell.desktop_drag_pointer = None;
            let mods = self
                .seat
                .get_keyboard()
                .map(|kb| kb.modifier_state())
                .unwrap_or_default();
            let is_icon_drag = self
                .builtin_shell
                .desktop()
                .is_some_and(DesktopLayer::is_dragging_icons);

            if is_icon_drag {
                // 1. Check drop onto a Dock Trash icon.
                let over_dock_trash = !self.builtin_shell.dock_fully_hidden()
                    && self.builtin_shell.dock().is_some_and(|dock| {
                        let slide = self.builtin_shell.dock_slide_offset();
                        dock.item_at_output_pos(
                            local_x - slide.x as f32,
                            local_y - slide.y as f32,
                        )
                        .is_some_and(|item| {
                            let low = item.id.to_ascii_lowercase();
                            low.contains("trash") || low.contains("recycle")
                        })
                    });
                if over_dock_trash {
                    self.builtin_shell.desktop_dock_drop_active = false;
                    if let Some(dock) = self.builtin_shell.dock_mut() {
                        dock.set_drop_target(None, None, now);
                    }
                    if let Some(desk) = self.builtin_shell.desktop_mut() {
                        let paths = desk.dragged_paths();
                        desk.cancel_icon_drag_external(false);
                        desk.trash_paths(paths);
                    }
                    self.sync_dock_visibility();
                    self.drain_shell_actions();
                    self.mark_dirty();
                    return true;
                }

                // 1.5. Check drop of a single `.desktop` app shortcut onto a Dock drop slot.
                if let Some(app_id) = self.desktop_dragged_app_id() {
                    let slide = self.builtin_shell.dock_slide_offset();
                    let on_dock_slot = !self.builtin_shell.dock_fully_hidden()
                        && self.builtin_shell.dock().is_some_and(|dock| {
                            dock.drop_slot_at_for_app(
                                local_x - slide.x as f32,
                                local_y - slide.y as f32,
                                Some(&app_id),
                            )
                            .is_some()
                        });
                    if on_dock_slot {
                        self.builtin_shell.desktop_dock_drop_active = false;
                        if let Some(desk) = self.builtin_shell.desktop_mut() {
                            desk.cancel_icon_drag_external(false);
                        }
                        self.pin_app_at_dock_slot(&app_id, local_x, local_y);
                        self.drain_shell_actions();
                        self.mark_dirty();
                        self.sync_shell_slint_timer();
                        return true;
                    }
                }

                // 2. Check cross-window drop onto a `favor-files` window (leave handoff file for Explorer).
                let over_favor_files = self.wm_window_under(global_pos).is_some_and(|(_, win)| {
                    let (app_id, _) = win.app_id_and_title();
                    app_id.eq_ignore_ascii_case("favor-files")
                });
                if over_favor_files {
                    self.builtin_shell.desktop_dock_drop_active = false;
                    if let Some(dock) = self.builtin_shell.dock_mut() {
                        dock.set_drop_target(None, None, now);
                    }
                    if let Some(desk) = self.builtin_shell.desktop_mut() {
                        desk.cancel_icon_drag_external(true);
                    }
                    self.sync_dock_visibility();
                    self.mark_dirty();
                    // Return false so pointer release is forwarded to `favor-files` to receive the drop.
                    return false;
                }
            }

            if self.builtin_shell.desktop_dock_drop_active {
                self.builtin_shell.desktop_dock_drop_active = false;
                if let Some(dock) = self.builtin_shell.dock_mut() {
                    dock.set_drop_target(None, None, now);
                }
                self.sync_dock_visibility();
            }

            if let Some(desk) = self.builtin_shell.desktop_mut() {
                desk.on_pointer_motion_mods(local_x, local_y, mods.ctrl, mods.alt);
                desk.on_pointer_button_mods(button, false, mods.ctrl, mods.shift, mods.alt);
            }
            self.drain_shell_actions();
            if self.builtin_shell.needs_redraw() || take_any_redraw() {
                self.mark_dirty();
            }
            self.sync_shell_slint_timer();
            return true;
        }

        // Cross-window drop from `favor-files` onto Desktop (picked up via `$XDG_RUNTIME_DIR/favor-files-drag.uri`).
        if !pressed
            && button == 0x110
            && !self.builtin_shell.is_desktop_dragging()
            && favor_fileops::clipboard::peek_external_drag_handoff().is_some()
            && self.wm_window_under(global_pos).is_none()
        {
            if let Some((paths, h_action)) = favor_fileops::clipboard::take_external_drag_handoff() {
                let mods = self
                    .seat
                    .get_keyboard()
                    .map(|kb| kb.modifier_state())
                    .unwrap_or_default();
                let action = if mods.ctrl {
                    favor_fileops::clipboard::DragAction::Copy
                } else if mods.alt {
                    favor_fileops::clipboard::DragAction::Link
                } else {
                    h_action
                };
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.drop_external_files_at(paths, action, local_x, local_y);
                }
                self.drain_shell_actions();
                self.mark_dirty();
            }
        }

        // Clicking outside the open Alt+Tab switcher cancels it.
        if pressed && self.builtin_shell.is_switcher_open() {
            let inside = self
                .builtin_shell
                .switcher()
                .is_some_and(|sw| sw.card_rect().contains(local_x, local_y));
            if !inside {
                self.cancel_window_switcher();
                return true;
            }
        }

        // Finish an active ControlCenter slider drag if focus was somehow lost; when Smithay's
        // implicit ClickGrab is still focused on ControlCenter, let normal `pointer.button`
        // deliver the release so the ClickGrab ends cleanly.
        if !pressed
            && button == 0x110
            && self
                .builtin_shell
                .control_center
                .as_ref()
                .is_some_and(ControlCenterLayer::is_pointer_pressed)
        {
            if self.pointer.current_focus()
                == Some(crate::focus::PointerFocusTarget::ShellLayer(
                    ShellLayerId::ControlCenter,
                ))
            {
                return false;
            }
            if let Some(cc) = self.builtin_shell.control_center.as_ref() {
                let wr = cc.window_rect();
                cc.on_pointer_motion(local_x - wr.x, local_y - wr.y);
                cc.on_pointer_button(button, false);
            }
            self.drain_shell_actions();
            if self.builtin_shell.needs_redraw() || take_any_redraw() {
                self.mark_dirty();
            }
            self.sync_shell_slint_timer();
            return true;
        }

        // Finish an active CalendarPopover card-swipe drag if released after focus left the popover.
        if !pressed
            && button == 0x110
            && self
                .builtin_shell
                .calendar
                .as_ref()
                .is_some_and(CalendarLayer::is_pointer_pressed)
        {
            if self.pointer.current_focus()
                == Some(crate::focus::PointerFocusTarget::ShellLayer(
                    ShellLayerId::CalendarPopover,
                ))
            {
                return false;
            }
            if let Some(cal) = self.builtin_shell.calendar.as_mut() {
                let wr = cal.window_rect();
                cal.on_pointer_motion(local_x - wr.x, local_y - wr.y);
                cal.on_pointer_button(button, false);
            }
            self.drain_shell_actions();
            if self.builtin_shell.needs_redraw() || take_any_redraw() {
                self.mark_dirty();
            }
            self.sync_shell_slint_timer();
            return true;
        }

        // Clicking outside an open ControlCenter or CalendarPopover closes it.
        if pressed
            && (self.builtin_shell.is_control_center_open()
                || self.builtin_shell.is_calendar_open())
        {
            let on_topbar = local_x >= 0.0
                && local_x < out_geo.size.w as f32
                && local_y >= 0.0
                && local_y < BUILTIN_TOP_BAR_HEIGHT as f32;
            let on_banner = self
                .builtin_shell
                .banner
                .as_ref()
                .is_some_and(|bn| bn.has_visible() && bn.hit_rect().contains(local_x, local_y));
            let on_control = self.builtin_shell.is_control_center_open()
                && self
                    .builtin_shell
                    .control_center
                    .as_ref()
                    .is_some_and(|cc| cc.panel_rect().contains(local_x, local_y));
            let on_calendar = self.builtin_shell.is_calendar_open()
                && self
                    .builtin_shell
                    .calendar
                    .as_ref()
                    .is_some_and(|cal| cal.panel_rect().contains(local_x, local_y));

            if !on_topbar && !on_banner && !on_control && !on_calendar {
                self.close_control_center_force();
                self.close_calendar_popover();
                return true;
            }
        }

        if pressed && self.builtin_shell.is_dock_preview_open() {
            let on_preview = self
                .builtin_shell
                .dock_preview
                .as_ref()
                .is_some_and(|dp| dp.panel_rect().contains(local_x, local_y));
            let on_dock = self.builtin_shell.dock.as_ref().is_some_and(|dock| {
                let slide = self.builtin_shell.dock_slide_offset();
                let hr = dock.hit_rect();
                RectF::new(hr.x + slide.x as f32, hr.y + slide.y as f32, hr.w, hr.h)
                    .contains(local_x, local_y)
            });
            if !on_preview && !on_dock {
                self.close_dock_preview(true);
            }
        }

        if pressed && self.builtin_shell.is_context_menu_open() {
            let inside = self
                .builtin_shell
                .context_menu
                .as_ref()
                .is_some_and(|m| m.hit_contains(local_x, local_y));
            if !inside {
                self.close_context_menu();
                // Left-click outside simply dismisses; right-click may open a new context menu.
                return button != 0x111;
            }
        }
        false
    }

    /// Delivers pointer motion to a built-in shell layer.
    pub fn shell_pointer_motion(&mut self, layer: ShellLayerId, local: Point<f64, Logical>) {
        match layer {
            ShellLayerId::TopBar => {
                if let Some(bar) = self.builtin_shell.top_bar() {
                    bar.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::Dock => {
                if let Some(dock) = self.builtin_shell.dock_mut() {
                    dock.on_pointer_motion(local.x as f32, local.y as f32);
                }
                self.sync_dock_preview_hover();
                self.sync_dock_visibility();
            }
            ShellLayerId::DockPreview => {
                self.builtin_shell.dock_preview_hover.on_preview_enter();
                self.schedule_dock_preview_hover_timer();
                if let Some(dp) = self.builtin_shell.dock_preview.as_ref() {
                    dp.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::Desktop => {
                let mods = self
                    .seat
                    .get_keyboard()
                    .map(|kb| kb.modifier_state())
                    .unwrap_or_default();
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.on_pointer_motion_mods(local.x as f32, local.y as f32, mods.ctrl, mods.alt);
                }
            }
            ShellLayerId::ContextMenu => {
                if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
                    menu.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::ControlCenter => {
                if let Some(cc) = self.builtin_shell.control_center.as_ref() {
                    cc.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::CalendarPopover => {
                if let Some(cal) = self.builtin_shell.calendar.as_ref() {
                    cal.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::Banner => {
                if let Some(bn) = self.builtin_shell.banner.as_ref() {
                    bn.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::Overview => {
                self.builtin_shell.overview_last_pointer = (local.x as f32, local.y as f32);
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::WindowSwitcher => {
                if let Some(sw) = self.builtin_shell.switcher() {
                    sw.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::LockScreen => {
                if let Some(ls) = self.builtin_shell.lock_screen.as_ref() {
                    ls.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::PowerMenu => {
                if let Some(pm) = self.builtin_shell.power_menu.as_ref() {
                    pm.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::Screenshot => {
                if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                    ss.on_pointer_motion(local.x as f32, local.y as f32);
                }
                self.update_screenshot_cursor_local(local.x as f32, local.y as f32);
            }
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Delivers pointer leave to a built-in shell layer.
    pub fn shell_pointer_leave(&mut self, layer: ShellLayerId) {
        match layer {
            ShellLayerId::TopBar => {
                if let Some(bar) = self.builtin_shell.top_bar() {
                    bar.on_pointer_leave();
                }
            }
            ShellLayerId::Dock => {
                if let Some(dock) = self.builtin_shell.dock_mut() {
                    dock.on_pointer_leave();
                }
                self.sync_dock_preview_hover();
                self.sync_dock_visibility();
            }
            ShellLayerId::DockPreview => {
                if let Some(dp) = self.builtin_shell.dock_preview.as_mut() {
                    dp.on_pointer_leave();
                }
                let hovered = self.hovered_running_dock_app_id();
                let now: Duration = self.clock.now().into();
                self.builtin_shell
                    .dock_preview_hover
                    .on_preview_leave(hovered.as_deref(), now);
                self.schedule_dock_preview_hover_timer();
                self.set_dock_preview_peek(None);
            }
            ShellLayerId::Desktop => {
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.on_pointer_leave();
                }
            }
            ShellLayerId::ContextMenu => {
                if let Some(menu) = self.builtin_shell.context_menu.as_ref() {
                    menu.on_pointer_leave();
                }
            }
            ShellLayerId::ControlCenter => {
                if let Some(cc) = self.builtin_shell.control_center.as_ref() {
                    cc.on_pointer_leave();
                }
            }
            ShellLayerId::CalendarPopover => {
                if let Some(cal) = self.builtin_shell.calendar.as_ref() {
                    cal.on_pointer_leave();
                }
            }
            ShellLayerId::Banner => {
                if let Some(bn) = self.builtin_shell.banner.as_ref() {
                    bn.on_pointer_leave();
                }
            }
            ShellLayerId::Overview => {
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.on_pointer_leave();
                }
            }
            ShellLayerId::WindowSwitcher => {
                if let Some(sw) = self.builtin_shell.switcher() {
                    sw.on_pointer_leave();
                }
            }
            ShellLayerId::LockScreen => {
                if let Some(ls) = self.builtin_shell.lock_screen.as_ref() {
                    ls.on_pointer_leave();
                }
            }
            ShellLayerId::PowerMenu => {
                if let Some(pm) = self.builtin_shell.power_menu.as_ref() {
                    pm.on_pointer_leave();
                }
            }
            ShellLayerId::Screenshot => {
                if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                    ss.on_pointer_leave();
                }
            }
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Delivers pointer button press/release to a built-in shell layer.
    pub fn shell_pointer_button(&mut self, layer: ShellLayerId, button: u32, pressed: bool) {
        let mods = self
            .seat
            .get_keyboard()
            .map(|kb| kb.modifier_state())
            .unwrap_or_default();
        match layer {
            ShellLayerId::TopBar => {
                if let Some(bar) = self.builtin_shell.top_bar() {
                    bar.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::Dock => {
                if let Some(dock) = self.builtin_shell.dock() {
                    dock.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::DockPreview => {
                if let Some(dp) = self.builtin_shell.dock_preview.as_ref() {
                    dp.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::Desktop => {
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.on_pointer_button_mods(button, pressed, mods.ctrl, mods.shift, mods.alt);
                }
            }
            ShellLayerId::ContextMenu => {
                if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
                    menu.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::ControlCenter => {
                if let Some(cc) = self.builtin_shell.control_center.as_ref() {
                    cc.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::CalendarPopover => {
                if let Some(cal) = self.builtin_shell.calendar.as_mut() {
                    cal.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::Banner => {
                if let Some(bn) = self.builtin_shell.banner.as_ref() {
                    bn.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::Overview => {
                if button == 0x110 && pressed {
                    self.track_overview_app_press();
                } else if button == 0x110 && !pressed {
                    let was_dragging = self.builtin_shell.is_overview_app_dragging();
                    if !was_dragging {
                        if let Some(folder) = self.builtin_shell.overview_pending_folder.take() {
                            self.builtin_shell.overview_open_folder = Some(folder);
                        }
                        self.builtin_shell.overview_drag_app_id = None;
                    } else {
                        self.builtin_shell.overview_pending_folder = None;
                    }
                }
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::WindowSwitcher => {
                if let Some(sw) = self.builtin_shell.switcher() {
                    sw.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::LockScreen => {
                let now: Duration = self.clock.now().into();
                if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
                    ls.on_pointer_button(button, pressed, now);
                }
                if self.builtin_shell.locked {
                    self.schedule_lock_lockout_timer();
                }
            }
            ShellLayerId::PowerMenu => {
                if let Some(pm) = self.builtin_shell.power_menu.as_ref() {
                    pm.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::Screenshot => {
                if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                    ss.on_pointer_button(button, pressed);
                }
            }
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Delivers pointer scroll delta to a built-in shell layer.
    pub fn shell_pointer_scroll(&mut self, layer: ShellLayerId, delta_x: f32, delta_y: f32) {
        match layer {
            ShellLayerId::TopBar => {
                if let Some(bar) = self.builtin_shell.top_bar() {
                    bar.on_pointer_scroll(delta_x, delta_y);
                }
            }
            ShellLayerId::DockPreview => {
                let scrolled = self
                    .builtin_shell
                    .dock_preview
                    .as_mut()
                    .is_some_and(|dp| dp.on_pointer_scroll(delta_x, delta_y));
                if scrolled {
                    self.builtin_shell.dock_preview_thumbs_dirty = true;
                }
            }
            ShellLayerId::Overview => {
                self.track_overview_grid_scroll(delta_y);
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.on_scroll(delta_y);
                }
            }
            ShellLayerId::Dock if delta_y.abs() >= 0.5 => {
                if let Some(app_id) = self.hovered_running_dock_app_id() {
                    let step = if delta_y > 0.0 { -1 } else { 1 };
                    self.cycle_dock_app_windows(&app_id, step);
                }
            }
            ShellLayerId::ControlCenter => {
                if let Some(cc) = self.builtin_shell.control_center.as_ref() {
                    cc.on_pointer_scroll(delta_x, delta_y);
                }
            }
            ShellLayerId::CalendarPopover => {
                if let Some(cal) = self.builtin_shell.calendar.as_ref() {
                    cal.on_pointer_scroll(delta_x, delta_y);
                }
            }
            ShellLayerId::Desktop => {
                let ctrl = self
                    .seat
                    .get_keyboard()
                    .is_some_and(|kb| kb.modifier_state().ctrl);
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.on_scroll(delta_y, ctrl);
                }
            }
            _ => {}
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Delivers XKB key press/release to a focused built-in shell layer.
    /// Must NOT lock `KeyboardHandle` because callers may invoke this from `KeyboardTarget::key`.
    #[allow(clippy::too_many_arguments)]
    pub fn shell_key(
        &mut self,
        layer: ShellLayerId,
        keysym: u32,
        utf8: Option<&str>,
        pressed: bool,
        ctrl: bool,
        alt: bool,
        logo: bool,
    ) {
        match layer {
            ShellLayerId::TopBar => {
                if let Some(bar) = self.builtin_shell.top_bar() {
                    bar.on_key(keysym, utf8, pressed);
                }
            }
            ShellLayerId::Desktop => {
                let shift = self.builtin_shell.shell_modifiers().shift;
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.on_key_event(keysym, utf8, pressed, ctrl, shift, alt);
                }
            }
            ShellLayerId::ContextMenu => {
                if pressed && keysym == 0xff1b {
                    self.close_context_menu();
                }
            }
            ShellLayerId::ControlCenter => {
                if pressed && keysym == 0xff1b {
                    self.close_control_center();
                } else if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                    cc.on_key(keysym, utf8, pressed);
                }
            }
            ShellLayerId::CalendarPopover => {
                if pressed && keysym == 0xff1b {
                    self.close_calendar_popover();
                }
            }
            ShellLayerId::Overview => {
                if pressed && keysym == 0xff1b {
                    self.builtin_shell.overview_drag_app_id = None;
                    self.builtin_shell.overview_pending_folder = None;
                    if self.builtin_shell.overview_open_folder.is_some() {
                        self.builtin_shell.overview_open_folder = None;
                    }
                }
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.on_key(keysym, utf8, pressed, ctrl, alt, logo);
                }
            }
            ShellLayerId::LockScreen => {
                let now: Duration = self.clock.now().into();
                if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
                    ls.on_key(keysym, utf8, pressed, now);
                }
                if self.builtin_shell.locked {
                    self.schedule_lock_lockout_timer();
                }
            }
            ShellLayerId::PowerMenu => {
                if let Some(pm) = self.builtin_shell.power_menu.as_ref() {
                    pm.on_key(keysym, pressed);
                }
            }
            ShellLayerId::Screenshot => {
                if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                    ss.on_key(keysym, pressed);
                }
            }
            ShellLayerId::DockPreview => {
                if pressed && keysym == 0xff1b {
                    self.close_dock_preview(true);
                }
            }
            ShellLayerId::WindowSwitcher | ShellLayerId::Dock | ShellLayerId::Banner => {}
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Resolves a single dragged `.desktop` shortcut on Desktop into its dock catalog app id.
    fn desktop_dragged_app_id(&self) -> Option<String> {
        let desk = self.builtin_shell.desktop()?;
        let dock = self.builtin_shell.dock()?;
        let paths = desk.dragged_paths();
        if paths.len() != 1 {
            return None;
        }
        resolve_desktop_app_id(&paths[0], dock.catalog())
    }

    /// Mirrors `OverviewLayer::on_scroll` so grid hit-testing stays aligned when scrolled.
    fn track_overview_grid_scroll(&mut self, dy: f32) {
        let Some(ov) = self.builtin_shell.overview() else {
            return;
        };
        if ov.mode() != 1 || self.builtin_shell.overview_open_folder.is_some() {
            return;
        }
        let (w, h) = ov.logical_size();
        let items = overview_grid_items(ov, &self.wm.settings.apps);
        let cols = overview_grid_columns(w as f32);
        let rows = items.len().div_ceil(cols);
        let content = rows as f32 * OVERVIEW_CELL_H;
        let grid_h = (h as f32 - 260.0).max(OVERVIEW_CELL_H);
        let max = (content - grid_h + 20.0).max(0.0);
        self.builtin_shell.overview_grid_scroll =
            (self.builtin_shell.overview_grid_scroll - dy).clamp(0.0, max);
    }

    /// Identifies the app tile pressed in the Applications grid so `AppDragHover` knows
    /// whether the dragged app is already on the dock (reorder preview vs empty slot).
    fn track_overview_app_press(&mut self) {
        self.builtin_shell.overview_drag_app_id = None;
        self.builtin_shell.overview_pending_folder = None;
        let Some(ov) = self.builtin_shell.overview() else {
            return;
        };
        if ov.mode() != 1 {
            return;
        }
        let (x, y) = self.builtin_shell.overview_last_pointer;
        let (w, h) = (ov.logical_size().0 as f32, ov.logical_size().1 as f32);
        let items = overview_grid_items(ov, &self.wm.settings.apps);

        if let Some(folder_name) = self.builtin_shell.overview_open_folder.clone() {
            let members: Vec<&favor_shell::apps::App> = items
                .iter()
                .find_map(|item| match item {
                    GridItem::Folder { name, apps } if *name == folder_name => Some(apps.as_slice()),
                    _ => None,
                })
                .map(|apps| apps.iter().collect())
                .unwrap_or_default();
            let n = members.len().max(1);
            let cols = n.clamp(1, 4);
            let rows = n.div_ceil(cols);
            let pw = cols as f32 * OVERVIEW_CELL_W + 48.0;
            let ph = 70.0 + rows as f32 * OVERVIEW_CELL_H + 24.0;
            let panel = RectF::new((w - pw) / 2.0, (h - ph) / 2.0 - 20.0, pw, ph);
            if !panel.contains(x, y) {
                self.builtin_shell.overview_open_folder = None;
                return;
            }
            for (i, app) in members.iter().enumerate() {
                let r = RectF::new(
                    panel.x + 24.0 + (i % cols) as f32 * OVERVIEW_CELL_W + 8.0,
                    panel.y + 70.0 + (i / cols) as f32 * OVERVIEW_CELL_H,
                    OVERVIEW_ITEM_W,
                    OVERVIEW_ITEM_H,
                );
                if r.contains(x, y) {
                    self.builtin_shell.overview_drag_app_id = Some(app.id.clone());
                    return;
                }
            }
            return;
        }

        let gw = (w - 120.0).min(7.0 * OVERVIEW_CELL_W).max(OVERVIEW_CELL_W);
        let grid = RectF::new((w - gw) / 2.0, OVERVIEW_GRID_TOP, gw, (h - 260.0).max(OVERVIEW_CELL_H));
        if !grid.contains(x, y) {
            return;
        }
        let cols = overview_grid_columns(w);
        let scroll = self.builtin_shell.overview_grid_scroll;
        for (slot, item) in items.iter().enumerate() {
            let r = RectF::new(
                grid.x + (slot % cols) as f32 * OVERVIEW_CELL_W + 8.0,
                grid.y + (slot / cols) as f32 * OVERVIEW_CELL_H - scroll,
                OVERVIEW_ITEM_W,
                OVERVIEW_ITEM_H,
            );
            if r.contains(x, y) {
                match item {
                    GridItem::App(app) => {
                        self.builtin_shell.overview_drag_app_id = Some(app.id.clone());
                    }
                    GridItem::Folder { name, .. } => {
                        self.builtin_shell.overview_pending_folder = Some(name.clone());
                    }
                }
                return;
            }
        }
    }
}

const OVERVIEW_GRID_TOP: f32 = 120.0;
const OVERVIEW_CELL_W: f32 = 132.0;
const OVERVIEW_CELL_H: f32 = 140.0;
const OVERVIEW_ITEM_W: f32 = 116.0;
const OVERVIEW_ITEM_H: f32 = 126.0;

fn overview_grid_columns(logical_w: f32) -> usize {
    let grid_w = (logical_w - 120.0).min(7.0 * OVERVIEW_CELL_W);
    ((grid_w / OVERVIEW_CELL_W).floor() as i32).max(1) as usize
}

fn overview_grid_items(ov: &OverviewLayer, apps_cfg: &favor_config::Apps) -> Vec<GridItem> {
    if ov.query().trim().is_empty() {
        app_grid::build(apps_cfg, ov.filtered_apps())
    } else {
        ov.filtered_apps()
            .iter()
            .cloned()
            .map(GridItem::App)
            .collect()
    }
}

fn strip_duplicate_copy_suffix(stem: &str) -> &str {
    if let Some(rest) = stem.strip_suffix(')') {
        if let Some((head, digits)) = rest.rsplit_once(" (") {
            if !head.is_empty()
                && !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
            {
                return head;
            }
        }
    }
    stem
}

fn resolve_desktop_app_id(path: &Path, catalog: &[favor_shell::apps::App]) -> Option<String> {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("desktop"))
    {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    let clean = strip_duplicate_copy_suffix(stem);
    catalog
        .iter()
        .find(|a| a.id.eq_ignore_ascii_case(stem) || a.id.eq_ignore_ascii_case(clean))
        .or_else(|| favor_shell::apps::for_window(catalog, clean))
        .map(|a| a.id.clone())
}

fn format_output_screen_label(output: &Output) -> String {
    let name = output.name();
    if let Some(mode) = output.current_mode() {
        let phys = output.current_transform().transform_size(mode.size);
        format!("{name} · {}×{}", phys.w, phys.h)
    } else {
        name
    }
}

fn parse_clipboard_file_uris(text: &str, gnome_format: bool) -> (bool, Vec<PathBuf>) {
    let mut lines = text.lines();
    let mut cut = false;
    if gnome_format {
        if let Some(first) = lines.next() {
            cut = first.trim().eq_ignore_ascii_case("cut");
        }
    }
    let mut paths = Vec::new();
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(raw_path) = trimmed.strip_prefix("file://") {
            let decoded = percent_decode(raw_path);
            let p = PathBuf::from(decoded);
            if p.exists() {
                paths.push(p);
            }
        }
    }
    (cut, paths)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn unique_dest_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = Path::new(name);
    let (stem, ext) = match (
        p.file_stem().and_then(|s| s.to_str()),
        p.extension().and_then(|s| s.to_str()),
    ) {
        (Some(s), Some(e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    for n in 2..=9999 {
        let cand = dir.join(format!("{stem} ({n}){ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    dir.join(format!("{stem}-copy{ext}"))
}

fn paste_one_path(src: &Path, dest_dir: &Path, cut: bool) -> io::Result<()> {
    let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return Ok(());
    };
    let dst = unique_dest_path(dest_dir, &name);
    if cut && fs::rename(src, &dst).is_ok() {
        return Ok(());
    }
    copy_recursive(src, &dst)?;
    if cut {
        if src.is_dir() {
            let _ = fs::remove_dir_all(src);
        } else {
            let _ = fs::remove_file(src);
        }
    }
    Ok(())
}

fn copy_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    if src.is_dir() {
        fs::create_dir_all(dst)?;
        for entry in fs::read_dir(src)?.flatten() {
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        fs::copy(src, dst)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use favor_config::DockVisibility;

    #[test]
    fn parses_gnome_copied_files_and_uri_list() {
        let dir = std::env::temp_dir().join(format!("favor-paste-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        let f = dir.join("hello world.txt");
        fs::write(&f, "data").expect("write file");

        let uri = format!("file://{}", f.to_string_lossy().replace(' ', "%20"));
        let gnome = format!("cut\n{uri}\n");
        let (cut, paths) = parse_clipboard_file_uris(&gnome, true);
        assert!(cut);
        assert_eq!(paths, vec![f.clone()]);

        let (cut2, paths2) = parse_clipboard_file_uris(&format!("# comment\n{uri}\n"), false);
        assert!(!cut2);
        assert_eq!(paths2, vec![f]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dock_exclusive_zone_spec_respects_position_and_autohide() {
        let mut settings = favor_config::Settings::default();
        settings.dock.position = DockPosition::Bottom;
        settings.dock.visibility = DockVisibility::Always;
        let spec = dock_exclusive_zone_spec(&settings).expect("always reserves bottom zone");
        assert_eq!(spec.edge, ExclusiveEdge::Bottom);
        assert!(spec.size >= 70);

        settings.dock.position = DockPosition::Left;
        let spec = dock_exclusive_zone_spec(&settings).expect("always reserves left zone");
        assert_eq!(spec.edge, ExclusiveEdge::Left);

        // Smart hiding: windows use the whole screen, the dock hides when covered.
        settings.dock.visibility = DockVisibility::Intelligent;
        assert!(dock_exclusive_zone_spec(&settings).is_none());

        settings.dock.visibility = DockVisibility::AutoHide;
        assert!(dock_exclusive_zone_spec(&settings).is_none());
    }

    #[test]
    fn builtin_shell_accent_applies_to_all_layers_with_smooth_200ms_transition() {
        let dir =
            std::env::temp_dir().join(format!("favor-comp-shell-accent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");

        let mut settings = favor_config::Settings::default();
        settings.appearance.accent = favor_config::Accent::Ocean;
        settings.appearance.animations = true;

        let mut shell = BuiltinShell::new_enabled();
        let mut bar = TopBarLayer::new_software(1280, 1.0).expect("TopBar");
        bar.apply_settings(&settings);
        shell.top_bar = Some(bar);
        shell.desktop = Some(DesktopLayer::new_software(1280, 800, 1.0, &dir, &settings).expect("Desktop"));
        shell.dock = Some(DockLayer::new_software(1280, 800, 1.0, &dir, &settings).expect("Dock"));
        shell.dock_preview =
            Some(DockPreviewLayer::new_software(1280, 800, 1.0, &dir, &settings).expect("DockPreview"));
        shell.context_menu = Some(ContextMenuLayer::new_software(1.0, &settings).expect("ContextMenu"));
        shell.overview = Some(OverviewLayer::new_software(1280, 800, 1.0, &dir, &settings).expect("Overview"));
        shell.switcher = Some(WindowSwitcherLayer::new_software(1280, 800, 1.0, &settings).expect("Switcher"));
        shell.control_center = Some(ControlCenterLayer::new_software(1280, 800, 1.0, &settings).expect("Control"));
        shell.calendar = Some(CalendarLayer::new_software(1280, 800, 1.0, &dir, &settings).expect("Calendar"));
        shell.osd = Some(OsdLayer::new_software(1280, 800, 1.0, &settings).expect("Osd"));
        shell.banner = Some(BannerLayer::new_software(1280, 800, 1.0, &dir, &settings).expect("Banner"));
        shell.lock_screen = Some(LockScreenLayer::new_software(1280, 800, 1.0, &dir, &settings).expect("Lock"));
        shell.power_menu = Some(PowerMenuLayer::new_software(1280, 800, 1.0, &settings).expect("Power"));
        shell.screenshot_ui =
            Some(ScreenshotLayer::new_software(1280, 800, 1.0, &dir, &settings).expect("Screenshot"));

        let ocean = favor_shell::accent_rgb(favor_config::Accent::Ocean);
        let amber = favor_shell::accent_rgb(favor_config::Accent::Amber);

        // Initial sync snaps immediately to startup accent.
        shell.sync_theme_from_settings(&settings, Duration::from_millis(1000));
        assert!(!shell.has_active_animations());
        assert_eq!(shell.current_accent_rgb(), ocean);
        assert_eq!(shell.top_bar.as_ref().expect("tb").theme_accent_rgb(), ocean);
        assert_eq!(shell.lock_screen.as_ref().expect("ls").theme_accent_rgb(), ocean);
        assert_eq!(shell.banner.as_ref().expect("bn").theme_accent_rgb(), ocean);

        // Live accent change starts a smooth 200 ms interpolation.
        settings.appearance.accent = favor_config::Accent::Amber;
        shell.sync_theme_from_settings(&settings, Duration::from_millis(2000));
        assert!(shell.has_active_animations());

        // Midpoint at 100 ms: colour is strictly between Ocean and Amber on every layer.
        assert!(shell.tick_accent_transition(Duration::from_millis(2100)));
        let mid = shell.current_accent_rgb();
        assert_ne!(mid, ocean);
        assert_ne!(mid, amber);
        assert_eq!(shell.top_bar.as_ref().expect("tb").theme_accent_rgb(), mid);
        assert_eq!(shell.desktop.as_ref().expect("dk").theme_accent_rgb(), mid);
        assert_eq!(shell.dock.as_ref().expect("dc").theme_accent_rgb(), mid);
        assert_eq!(shell.dock_preview.as_ref().expect("dp").theme_accent_rgb(), mid);
        assert_eq!(shell.context_menu.as_ref().expect("cm").theme_accent_rgb(), mid);
        assert_eq!(shell.overview.as_ref().expect("ov").theme_accent_rgb(), mid);
        assert_eq!(shell.switcher.as_ref().expect("sw").theme_accent_rgb(), mid);
        assert_eq!(shell.control_center.as_ref().expect("cc").theme_accent_rgb(), mid);
        assert_eq!(shell.calendar.as_ref().expect("ca").theme_accent_rgb(), mid);
        assert_eq!(shell.osd.as_ref().expect("os").theme_accent_rgb(), mid);
        assert_eq!(shell.banner.as_ref().expect("bn").theme_accent_rgb(), mid);
        assert_eq!(shell.lock_screen.as_ref().expect("ls").theme_accent_rgb(), mid);
        assert_eq!(shell.power_menu.as_ref().expect("pw").theme_accent_rgb(), mid);
        assert_eq!(shell.screenshot_ui.as_ref().expect("ss").theme_accent_rgb(), mid);

        // End at 200 ms: settles cleanly on Amber across every layer.
        assert!(shell.tick_accent_transition(Duration::from_millis(2200)));
        assert!(!shell.has_active_animations());
        assert_eq!(shell.current_accent_rgb(), amber);
        assert_eq!(shell.top_bar.as_ref().expect("tb").theme_accent_rgb(), amber);
        assert_eq!(shell.lock_screen.as_ref().expect("ls").theme_accent_rgb(), amber);
        assert_eq!(shell.power_menu.as_ref().expect("pw").theme_accent_rgb(), amber);
        assert_eq!(shell.screenshot_ui.as_ref().expect("ss").theme_accent_rgb(), amber);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dock_drop_slot_index_from_cursor_coords_and_pin_at_order() {
        let dir = std::env::temp_dir().join(format!(
            "favor-comp-dock-drop-slot-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let apps_dir = dir.join("flatpak/exports/share/applications");
        fs::create_dir_all(&apps_dir).expect("create applications dir");
        for (id, name) in [
            ("favor-files", "Files"),
            ("favor-terminal", "Terminal"),
            ("favor-settings", "Settings"),
            ("favor-monitor", "Monitor"),
        ] {
            fs::write(
                apps_dir.join(format!("{id}.desktop")),
                format!(
                    "[Desktop Entry]\nType=Application\nName={name}\nExec={id}\nIcon={id}\n"
                ),
            )
            .expect("write desktop entry");
        }

        let mut settings = favor_config::Settings::default();
        settings.dock.position = DockPosition::Bottom;
        settings.dock.pinned = vec![
            favor_shell::dock::LAUNCHER_APP_ID.into(),
            "favor-files".into(),
            "favor-terminal".into(),
            "favor-settings".into(),
        ];

        let mut dock = DockLayer::new_software(1280, 800, 1.0, &dir, &settings).expect("Dock");
        let t0 = Duration::from_millis(1000);
        dock.sync_windows(&[], t0);

        let hr = dock.hit_rect();
        let mid_y = hr.y + hr.h * 0.5;
        let icon = settings.dock.icon_size as f32;
        let step = icon + 6.0;
        let pill_w = 4.0 * icon + 3.0 * 6.0 + 24.0;
        let pill_x = (1280.0 - pill_w) * 0.5;

        // Cursor far above the dock returns None.
        assert_eq!(dock.drop_slot_at_for_app(640.0, 40.0, Some("favor-monitor")), None);

        // Cursor over the launcher slot (0) clamps to slot 1 (right of Applications button).
        assert_eq!(
            dock.drop_slot_at_for_app(pill_x + 12.0 + icon * 0.3, mid_y, Some("favor-monitor")),
            Some(1)
        );

        // Cursor between favor-files (1) and favor-terminal (2) resolves to slot 2.
        let between_1_2 = pill_x + 12.0 + 2.0 * step - 3.0;
        let slot_new = dock
            .drop_slot_at_for_app(between_1_2, mid_y, Some("favor-monitor"))
            .expect("slot between files and terminal");
        assert_eq!(slot_new, 2);

        // Cursor past the rightmost icon resolves to the end slot (4).
        assert_eq!(
            dock.drop_slot_at_for_app(pill_x + pill_w - 4.0, mid_y, Some("favor-monitor")),
            Some(4)
        );

        // Pinning at slot 2 lands favor-monitor right between favor-files and favor-terminal.
        let mut pinned = settings.dock.pinned.clone();
        let pin_idx = dock.pinned_index_for_slot_excluding(slot_new, &pinned, "favor-monitor");
        assert!(favor_shell::dock::pin_at(&mut pinned, "favor-monitor", pin_idx));
        assert_eq!(
            pinned,
            vec![
                favor_shell::dock::LAUNCHER_APP_ID,
                "favor-files",
                "favor-monitor",
                "favor-terminal",
                "favor-settings",
            ]
        );

        // Dragging an already-pinned app (favor-settings) to the left side of favor-files
        // resolves to slot 1 and reorders it without adding an empty slot.
        let slot_reorder = dock
            .drop_slot_at_for_app(pill_x + 12.0 + step + 4.0, mid_y, Some("favor-settings"))
            .expect("reorder slot");
        assert_eq!(slot_reorder, 1);
        let mut pinned_reorder = settings.dock.pinned.clone();
        let reorder_idx =
            dock.pinned_index_for_slot_excluding(slot_reorder, &pinned_reorder, "favor-settings");
        assert!(favor_shell::dock::pin_at(&mut pinned_reorder, "favor-settings", reorder_idx));
        assert_eq!(
            pinned_reorder,
            vec![
                favor_shell::dock::LAUNCHER_APP_ID,
                "favor-settings",
                "favor-files",
                "favor-terminal",
            ]
        );

        // Desktop `.desktop` shortcut path (including duplicate " (2)" copy suffix) resolves cleanly.
        assert_eq!(
            resolve_desktop_app_id(Path::new("/tmp/favor-monitor.desktop"), dock.catalog()).as_deref(),
            Some("favor-monitor")
        );
        assert_eq!(
            resolve_desktop_app_id(Path::new("/tmp/favor-monitor (2).desktop"), dock.catalog())
                .as_deref(),
            Some("favor-monitor")
        );
        assert_eq!(
            resolve_desktop_app_id(Path::new("/tmp/notes.txt"), dock.catalog()),
            None
        );

        let _ = fs::remove_dir_all(&dir);
    }
}

/// Name of an XKB layout in its own language («Русский» for `ru`), from the interface language
/// list; the code itself when no language uses it.
pub fn layout_display_name(code: &str) -> String {
    if code == "us" {
        return "English".to_string();
    }
    favor_config::i18n::languages()
        .iter()
        .find(|l| l.xkb.split(',').last() == Some(code))
        .map(|l| l.native.to_string())
        .unwrap_or_else(|| code.to_uppercase())
}
