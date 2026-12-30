//! Built-in Slint desktop shell embedded in `favor-comp`:
//! `TopBar`, `Desktop` (greeting + icons), `Dock` (pinned + running apps), and shared `ContextMenu`.

use std::time::Instant;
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
            gles::{ffi, GlesRenderer, GlesTexProgram, GlesTexture, Uniform},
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

mod hint;
mod one_hand;
mod battery;
mod clip_card;
mod pen_card;
pub(crate) mod record_panel;
pub(crate) mod sound_sheet;
mod privacy;
mod snooze;
mod shot_card;
mod side_dock;
use favor_config::DockPosition;
use favor_config::i18n::{pick_in, tr_in};
use favor_shell::{
    context_menu::{ContextMenuLayer, MenuActivation},
    control::{
        BannerAction, BannerLayer, CalendarAction, CalendarLayer, ControlAction,
        ControlCenterLayer, OsdAction, OsdKind, OsdLayer, SystemStatus,
    },
    desktop::{
        open_command_for_entry, DesktopAction, DesktopLayer, DesktopMenuSpec, RectF,
    },
    dock::{
        dock_click_decision_with_previews, is_pointer_near_dock_edge,
        should_dock_hide, DockAction, DockClickDecision, DockLayer, DockMenuAction, WindowSummary,
    },
    dock_preview::{
        DockPreviewAction, DockPreviewHoverState, DockPreviewLayer, DockPreviewWindowInput,
        PreviewHoverAction, DOCK_PREVIEW_ANIM_DURATION, DOCK_PREVIEW_PEEK_DURATION,
        DOCK_PREVIEW_THUMB_INTERVAL,
    },
    gl_layer::GlLayer,
    ambient::{AmbientLayer, AmbientView},
    lock::{LockAction, LockScreenLayer},
    notify::{BannerQueue, NotificationHistory, NotifyNote},
    overview::{
        AppMenuEffect,
        OverviewAction, OverviewDragVisual, OverviewLayer, OverviewWindowInput,
        Rect as OverviewRect, RgbaThumb, WorkspaceStripEntry, MAX_WORKSPACES,
    },
    platform::{duration_until_next_timer_update, take_any_redraw, update_timers_and_animations},
    call::CallLayer,
    power::{PowerAction, PowerMenuLayer, POWER_MENU_ANIM_DURATION},
    drag_ghost::{DragGhostLayer, GHOST_H, GHOST_LEAVE, GHOST_W},
    tour::{TourLayer, TOUR_H, TOUR_W},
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

/// The bar at the size of the elements chosen in Settings.
fn bar_height() -> i32 {
    favor_shell::topbar::height() as i32
}

const DESKTOP_RELOAD_DEBOUNCE: Duration = Duration::from_millis(100);
const POPOVER_ANIM_DURATION: Duration = Duration::from_millis(180);
const ACCENT_TRANSITION_DURATION: Duration = Duration::from_millis(200);
const POPOVER_START_SCALE: f64 = 0.96;
const MENU_OPEN_DURATION: Duration = Duration::from_millis(130);
const MENU_CLOSE_DURATION: Duration = Duration::from_millis(90);
/// Under a finger, as `ArrowPopup` of Launcher3 (Android Open Source Project, Apache License 2.0).
const POPUP_OPEN_DURATION: Duration = Duration::from_millis(400);
const POPUP_CLOSE_DURATION: Duration = Duration::from_millis(233);

/// `PathInterpolator` of Android: the curve through (0, 0) and (1, 1) with these two points.
fn path_curve((x1, y1, x2, y2): (f64, f64, f64, f64), x: f64) -> f64 {
    let at = |a: f64, b: f64, t: f64| 3.0 * (1.0 - t).powi(2) * t * a + 3.0 * (1.0 - t) * t * t * b + t.powi(3);
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..24 {
        let t = (low + high) / 2.0;
        if at(x1, x2, t) < x { low = t } else { high = t }
    }
    at(y1, y2, (low + high) / 2.0)
}

/// Size and opacity of such a menu, `p` of its way in or out: from half its size a little over the
/// whole, and back.
fn popup_pose(p: f64, closing: bool) -> (f64, f32) {
    if closing {
        let ms = (1.0 - p) * 233.0;
        let k = path_curve((0.3, 0.0, 0.8, 0.15), 1.0 - p);
        return (1.0 - 0.5 * k, 1.0 - ((ms - 150.0) / 83.0).clamp(0.0, 1.0) as f32);
    }
    let ms = p * 400.0;
    let zoom = if ms < 200.0 {
        0.5 + 0.52 * path_curve((0.05, 0.7, 0.1, 1.0), ms / 200.0)
    } else {
        1.02 - 0.02 * path_curve((0.3, 0.0, 0.33, 1.0), (ms - 200.0) / 200.0)
    };
    (zoom, (ms / 83.0).min(1.0) as f32)
}
const OSD_DISPLAY_DURATION: Duration = Duration::from_millis(1500);
/// The volume panel waits for a finger (`VolumeDialogVisibilityInteractor`).
const VOLUME_PANEL_DURATION: Duration = Duration::from_secs(3);
const SYS_POLL_IDLE_INTERVAL: Duration = Duration::from_secs(6);
/// Nobody sees the screen: only so that the battery is known.
const SYS_POLL_DARK_INTERVAL: Duration = Duration::from_secs(60);
const SYS_POLL_OPEN_INTERVAL: Duration = Duration::from_millis(2500);
const CLIPBOARD_MAX_BYTES: usize = 1024 * 1024;
const MIME_GNOME_COPIED_FILES: &str = "x-special/gnome-copied-files";
const MIME_URI_LIST: &str = "text/uri-list";

/// A window card taken in the overview on another monitor than the panel's.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SideCardDrag {
    pub id: u64,
    /// Where the pointer focus (that monitor) starts: motion comes relative to it.
    pub origin: (f64, f64),
    pub press: (f64, f64),
    pub cur: (f64, f64),
    /// Grab point inside the card, 0…1 of its size.
    pub grab: (f64, f64),
    pub size: (f64, f64),
    /// Moved far enough to be a drag, not a click.
    pub active: bool,
}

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
    /// A call: the whole screen, or the small sign of it.
    Call,
    Screenshot,
    /// The dock of a monitor that is not the main one.
    SideDock(u8),
    /// The card that teaches the gestures of tablet mode.
    Tour,
    /// The volume panel of tablet mode.
    Volume,
    /// A taken screenshot in the corner, in tablet mode.
    ShotCard,
    /// What was just copied, in the same corner.
    ClipCard,
    /// The card that connects a pen.
    PenCard,
    RecordPanel,
    SoundSheet,
}

#[derive(Debug, Clone)]
struct LocalMediaNotice {
    path: PathBuf,
    is_video: bool,
    /// The window a screenshot could go on in, and its monitor.
    more: Option<(u64, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocalUpdateNotice {
    Available,
    Ready,
    /// A damaged file system or failing drive: the action opens Settings → Disks.
    Disks,
    /// The keyboard was taken off: tablet mode?
    TabletMode,
    /// A call that was missed; the number.
    MissedCall(String),
    /// Messages of this number.
    Sms(String),
    /// Little charge is left: save power?
    Saver,
}

/// What hangs at the pointer.
enum Carried {
    Files(Vec<PathBuf>),
    App(favor_shell::drag_ghost::AppPicture),
}

#[derive(Debug, Clone)]
pub(crate) enum ActiveContextMenu {
    Desktop(DesktopMenuSpec),
    /// `runs`: rows with ways to start the program ("Run on graphics card", "Processor and phone
    /// model") and the launch choices behind their submenus.
    /// `admin`: the row of "Run as administrator".
    /// `split`: the row that gives the program a half of the screen.
    /// `actions`: rows of the program itself (jump list) and their commands.
    Dock {
        app_id: String,
        runs: HashMap<usize, Vec<String>>,
        admin: Option<usize>,
        split: Option<usize>,
        bubble: Option<usize>,
        /// "App info" and the desktop id.
        info: Option<(usize, String)>,
        actions: HashMap<usize, Vec<String>>,
    },
    /// The dock itself.
    DockOwn,
    /// Applications grid tile (`key`: app id or `folder:<name>`).
    /// `own`: which row of `app_context_menu_items` stands at each place, if one does.
    AppGrid {
        key: String,
        own: Vec<Option<usize>>,
        runs: HashMap<usize, Vec<String>>,
        admin: Option<usize>,
        split: Option<usize>,
        bubble: Option<usize>,
        actions: HashMap<usize, Vec<String>>,
    },
    /// Menu of a tray icon: dbusmenu ids behind the rows.
    Tray { key: String, ids: Vec<i32>, sub_ids: HashMap<usize, Vec<i32>> },
    /// Menu of a window: what its rows do.
    Window { id: u64, commands: Vec<crate::window_menu::WindowCommand> },
}

/// GPU texture render element for a FemtoVG-rendered Slint layer.
///
/// Works with both `GlesRenderer` (winit) and `MultiRenderer` (udev/DRM) via `FavorRenderer`.
#[derive(Debug, Clone)]
pub struct ShellGlesTextureElement {
    id: Id,
    texture: GlesTexture,
    area: Rectangle<f64, Logical>,
    snapshot: DamageSnapshot<i32, BufferCoord>,
    transform: Transform,
    alpha: f32,
    program: Option<(GlesTexProgram, Vec<Uniform<'static>>)>,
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
            area: area.to_f64(),
            snapshot,
            // OpenGL FBO rows are bottom-up; Flipped180 flips vertically to top-down.
            transform: Transform::Flipped180,
            alpha: alpha.clamp(0.0, 1.0),
            program: None,
        }
    }

    /// Bent by the wave from a pen. Its own name: all of it changes with every picture.
    pub(crate) fn bend(&mut self, program: &GlesTexProgram, wave: &crate::pen_wave::Sample, height: f64) {
        if self.program.is_none() {
            self.program = Some((program.clone(), wave.bend(self.area, height)));
            self.id = Id::new();
        }
    }

    /// Drawn at `area`, which need not lie on whole points.
    fn at(mut self, area: Rectangle<f64, Logical>) -> Self {
        self.area = area;
        self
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
                self.program.as_ref().map(|(p, _)| p),
                self.program.as_ref().map_or(&[], |(_, u)| u.as_slice()),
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

    /// The picture scaled so that its middle line at `own_y` lies at `y`.
    fn render_element_around<R>(
        &self,
        renderer: &mut R,
        scale: Scale<f64>,
        own_y: f64,
        y: f64,
        zoom: f64,
        alpha: f32,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if (zoom - 1.0).abs() < 1e-4 && (own_y - y).abs() < 1e-3 {
            return self.render_element_transformed(renderer, scale, Point::from((0, 0)), 1.0, alpha);
        }
        match self {
            Self::Gles { id, texture: Some(texture), damage, logical_rect, .. } => {
                if alpha <= 0.001 {
                    return None;
                }
                let size = logical_rect.size.to_f64();
                let area = Rectangle::new(
                    Point::from((f64::from(logical_rect.loc.x) + size.w * (1.0 - zoom) / 2.0, f64::from(logical_rect.loc.y) + y - own_y * zoom)),
                    Size::from((size.w * zoom, size.h * zoom)),
                );
                let elem = ShellGlesTextureElement::with_alpha(id.clone(), texture.clone(), *logical_rect, damage.snapshot(), alpha).at(area);
                Some(OutputRenderElements::ShellTexture(elem))
            }
            _ => self.render_element_transformed(renderer, scale, Point::from((0, (y - own_y * zoom).round() as i32)), zoom, alpha),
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

/// The frosted glass of the sheet of programs.
pub const SHEET_GLASS: u64 = u64::MAX - 6;

/// Built-in Slint shell controller embedded in `FavorState`.
/// Length of the lock / unlock effect.
const LOCK_FX_DURATION: Duration = Duration::from_millis(380);
/// Windows leaving before the lock screen comes in (seconds).
const LOCK_FX_WINDOWS_OUT: f32 = 0.46;
/// Windows coming back after the lock screen has gone (seconds).
const LOCK_FX_WINDOWS_IN: f32 = 0.62;

pub struct BuiltinShell {
    enabled: bool,
    installer_mode: bool,
    top_bar: Option<TopBarLayer>,
    top_bar_backing: Option<LayerBacking>,
    /// Settings → Dock → top bar off: the bar is kept (its state feeds the dock's status
    /// area) but neither drawn nor clickable.
    top_bar_off: bool,
    /// Where the last clicked tray item's menu opens (output-local y).
    tray_menu_y: f32,
    desktop: Option<DesktopLayer>,
    desktop_backing: Option<LayerBacking>,
    dock: Option<DockLayer>,
    dock_backing: Option<LayerBacking>,
    /// Docks of the other monitors.
    side_docks: Vec<side_dock::SideDock>,
    /// They were just made and take the colours as they are now.
    theme_side_docks: bool,
    /// What plays now, for the player in the docks.
    pub(crate) player: Option<favor_shell::tray::Player>,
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
    menu_anim: Option<Tween>,
    menu_closing: bool,
    pub(crate) tray: favor_shell::tray::Tray,
    /// Replies of favor-tray, answered off the event loop (a slow program never stalls frames).
    tray_replies: Option<smithay::reexports::calloop::channel::Sender<TrayReply>>,
    pub(crate) control_center: Option<ControlCenterLayer>,
    control_backing: Option<LayerBacking>,
    control_anim: Option<Tween>,
    control_closing: bool,
    field_prev_focus_window: Option<u64>,
    /// The note an answer is being typed into.
    banner_typing: Option<u32>,
    /// The banner whose card is open: it stays.
    banner_guts: Option<u32>,
    /// An answer is typed in the notification list.
    list_typing: Option<u32>,
    /// Notes that came while the screen is locked, oldest first.
    lock_notes: Vec<u32>,
    calendar: Option<CalendarLayer>,
    calendar_backing: Option<LayerBacking>,
    calendar_anim: Option<Tween>,
    /// A panel being drawn from the top edge by a finger, or on its way after it.
    popover_pull: Option<PopoverPull>,
    /// The bar and the dock come out over a fullscreen window: 0 hidden, 1 at their places.
    fullscreen_peek: Option<f64>,
    calendar_closing: bool,
    osd: Option<OsdLayer>,
    osd_backing: Option<LayerBacking>,
    osd_hide_timer: Option<RegistrationToken>,
    radial_menu: Option<favor_shell::radial_menu::RadialMenuLayer>,
    radial_backing: Option<LayerBacking>,
    pen_cal: Option<(String, favor_shell::pen_calibration::PenCalibrationLayer, LayerBacking)>,
    radial_output: Option<String>,
    radial_origin: Point<i32, Logical>,
    radial_device_id: String,
    radial_actions: Vec<String>,
    /// A tablet was seen: only then is the pen menu's layer worth its memory.
    radial_wanted: bool,
    /// The layout indicator is up and waits for the keys of the shortcut to come up.
    layout_osd_until_release: bool,
    /// The monitor the layout indicator is on while it sits above a text cursor (else the
    /// panel's monitor).
    osd_output: Option<String>,
    banner: Option<BannerLayer>,
    banner_backing: Option<LayerBacking>,
    /// Files dragged out of Files, drawn at the pointer.
    drag_ghost: Option<DragGhostLayer>,
    /// One-handed mode: how much lower the picture is, of how much.
    pub(crate) one_hand_down: (f64, f64),
    one_hand: Option<(favor_shell::one_hand::OneHandLayer, LayerBacking)>,
    tour: Option<TourLayer>,
    shot_card: Option<shot_card::ShotCard>,
    pen_card: Option<pen_card::PenCard>,
    record_panel: Option<record_panel::RecordPanel>,
    record_plan: record_panel::RecordPlan,
    sound_sheet: Option<sound_sheet::SoundSheet>,
    /// The power mode before saving power was agreed to.
    saver_from: Option<u8>,
    pen_looks: pen_card::PenLooks,
    pen_wave: crate::pen_wave::PenWave,
    clip_card: Option<clip_card::ClipCard>,
    clip_card_last: Option<u64>,
    /// A program being scrolled for a long picture, and the last of those pictures.
    pub(crate) long_shot: Option<crate::long_shot::LongShot>,
    pub long_shot_made: Option<PathBuf>,
    /// Words that go by themselves: what waits to be said, and the layer (made when first needed).
    hint_pending: Option<hint::Hint>,
    hint: Option<(OsdLayer, LayerBacking)>,
    hint_turn: u32,
    tour_backing: Option<LayerBacking>,
    /// What the card shows, and what it was last given.
    pub(crate) tour_view: Option<crate::tour::TourView>,
    tour_given: Option<crate::tour::TourView>,
    tour_at: Point<i32, Logical>,
    drag_ghost_backing: Option<LayerBacking>,
    /// The icon that flies home with a window of tablet mode; what it is to show next.
    flying: Option<(DragGhostLayer, LayerBacking)>,
    flying_pending: Option<favor_shell::drag_ghost::AppPicture>,
    /// Programs that were last opened from the desktop: they go back to their icon there.
    pub(crate) from_desktop: std::collections::HashSet<String>,
    /// Files to show once the next frame is prepared (the layer needs the renderer).
    drag_ghost_pending: Option<Carried>,
    /// When the shrink after a drop is over.
    drag_ghost_hide_at: Option<Instant>,
    /// An icon of the dock is being carried.
    dock_carried: bool,
    /// The pointer, global logical.
    pub drag_ghost_pos: Point<f64, Logical>,
    banner_queue: BannerQueue,
    banner_expiry_timer: Option<RegistrationToken>,
    notify_history: NotificationHistory,
    /// Notes that come back later.
    snoozed: Vec<snooze::Snoozed>,
    snooze_timer: Option<RegistrationToken>,
    system_status: SystemStatus,
    sys_worker: Option<SysWorkerHandle>,
    sys_poll_timer: Option<RegistrationToken>,
    power_watch_token: Option<RegistrationToken>,
    notify_client: Option<NotifyClientHandle>,
    /// Program of the window that had the keyboard last.
    notes_seen_for: String,
    auto_update: Option<crate::auto_update::AutoUpdateHandle>,
    fs_health: Option<crate::fs_health::FsHealthHandle>,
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
    /// Overview on the other monitors: their windows arranged on their own screen
    /// `(window id, output name, global target rect)`, fixed when the overview opens.
    pub(crate) overview_side: Vec<(u64, String, Rectangle<f64, Logical>)>,
    /// Where the side cards go; `overview_side` glides there (`tick_side_cards`).
    overview_side_target: Vec<(u64, String, Rectangle<f64, Logical>)>,
    overview_side_snap: bool,
    overview_side_anim_at: Option<std::time::Instant>,
    /// Dim of the other monitors' overview, per output (`(w, h, alpha‰)` key, buffer).
    overview_side_scrims: std::cell::RefCell<HashMap<String, ((i32, i32, u32), SolidColorBuffer)>>,
    /// The pointer's last overview hit was on another monitor (set by `shell_layer_under`:
    /// the pointer handle is locked while its focus gets the motion).
    pub(crate) overview_pointer_side: std::cell::Cell<bool>,
    pub(crate) overview_side_pos: std::cell::Cell<(f64, f64)>,
    /// The monitor of the last overview hit on another monitor (its global origin).
    pub(crate) overview_side_origin: std::cell::Cell<(f64, f64)>,
    /// Global origin of the panel's monitor, where the overview's own layer is.
    pub(crate) overview_primary_origin: std::cell::Cell<(f64, f64)>,
    /// A card dragged on another monitor's overview.
    pub(crate) overview_side_drag: Option<SideCardDrag>,
    /// The monitor a dragged card would move to, lit up while it is over it.
    pub(crate) overview_drop_output: Option<String>,
    /// The card under the pointer on another monitor's overview, framed in the accent colour.
    pub(crate) overview_side_hover: Option<u64>,
    overview_side_frames: std::cell::RefCell<HashMap<String, [SolidColorBuffer; 4]>>,
    /// Last pointer position delivered to Overview (for identifying the dragged app tile).
    overview_last_pointer: (f32, f32),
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
    pub(crate) finger_light: crate::finger_light::FingerLight,
    /// How calls rang before the shortcut of the lock screen silenced them.
    ring_before: favor_config::Ring,
    /// The lock screen may use the fingerprint reader and the camera. Kept here: the layer is made
    /// after the start and anew with every size of the screen.
    lock_reader_on: bool,
    lock_backing: Option<LayerBacking>,
    locked: bool,
    /// What the resting screen shows; `None` while it does not.
    ambient_view: Option<AmbientView>,
    ambient: Option<AmbientLayer>,
    ambient_backing: Option<LayerBacking>,
    /// The resting clock leaves over the woken desktop.
    pub(crate) rest: crate::rest::Rest,
    ambient_flash: i32,
    /// A system status has arrived (network sounds only for later changes).
    net_status_seen: bool,
    /// Prevents repeating the <15% wireless graphics tablet low-battery notification.
    tablet_low_bat_notified: bool,
    /// Lock / unlock effect in progress: when it started and whether the screen is locking.
    lock_fx: Option<(std::time::Instant, bool)>,
    /// Monitors mirroring the main one.
    mirror_outputs: Vec<String>,
    lock_auth_ping: Option<Ping>,
    lock_lockout_timer: Option<RegistrationToken>,
    power_menu: Option<PowerMenuLayer>,
    power_backing: Option<LayerBacking>,
    power_anim: Option<Tween>,
    power_closing: bool,
    /// There only while a call is on the screen.
    pub(crate) call: Option<CallLayer>,
    call_backing: Option<LayerBacking>,
    /// Its layer is made with the next picture.
    pub(crate) call_wanted: bool,
    pub(crate) call_anim: Option<Tween>,
    pub(crate) call_closing: bool,
    #[allow(clippy::type_complexity)]
    power_action_hook: Option<Box<dyn FnMut(PowerAction)>>,
    screenshot_ui: Option<ScreenshotLayer>,
    screenshot_backing: Option<LayerBacking>,
    screenshot_anim: Option<Tween>,
    screenshot_closing: bool,
    screenshot_thumbs_dirty: bool,
    screenshot_target_output: Option<String>,
    /// Where the open overlay is: global area and scale of its monitor.
    screenshot_geo: Option<(Rectangle<i32, Logical>, f32)>,
    screenshot_flash_anim: Option<Tween>,
    screenshot_flash_output: Option<String>,
    screenshot_flash_rect: Option<Rectangle<i32, Logical>>,
    screenshot_flash_buf: SolidColorBuffer,
    screenshot_flash_key: (i32, i32, u32),
    local_media_notices: HashMap<u32, LocalMediaNotice>,
    local_update_notices: HashMap<u32, LocalUpdateNotice>,
    recording_active_ui: bool,
    /// Who is connected for remote help (empty: nobody).
    pub(crate) helper: String,
    /// Nothing moves and no finger is down: a good time for work ahead.
    pub(crate) calm: bool,
    /// The panels drawn ahead (bits of `Ahead`), and when the last was.
    ahead: (u8, Option<Duration>),
    recording_elapsed_ui: favor_shell::topbar::RecordTime,
    hot_corner: crate::hot_corner_fx::HotCornerController,
    hot_corner_dwell_timer: Option<RegistrationToken>,
    hot_corner_decay_timer: Option<RegistrationToken>,
    dock_hide_spring: Spring1D,
    dock_last_anim_time: Option<Duration>,
    dock_hidden_target: bool,
    pointer_near_dock_edge: bool,
    output_name: Option<String>,
    pub(crate) last_output_geo: Rectangle<i32, Logical>,
    /// Every monitor `(name, global rect)`, the panel's first: the desktop spans them all.
    desktop_screens: Vec<(String, Rectangle<i32, Logical>)>,
    /// Global origin of the context menu's coordinates (the monitor it is on).
    menu_origin: Option<Point<i32, Logical>>,
    last_scale: f32,
    clock_timer: Option<RegistrationToken>,
    slint_timer: Option<RegistrationToken>,
    desktop_watch_token: Option<RegistrationToken>,
    desktop_watched_path: Option<PathBuf>,
    privacy_watch: bool,
    privacy: privacy::Privacy,
    /// In touch mode the dot is seen where the top bar is not.
    privacy_dot_on: bool,
    desktop_reload_timer: Option<RegistrationToken>,
    desktop_bg_ping: Option<Ping>,
    shell_modifiers: smithay::input::keyboard::ModifiersState,
    clipboard_mimes: Vec<String>,
    #[allow(clippy::type_complexity)]
    command_launcher: Option<Box<dyn FnMut(&[String])>>,
    theme_dark: bool,
    theme_animations: bool,
    /// The shell changing shape (dock style or side, top bar off or on), see `shell_morph`.
    morph: Option<crate::shell_morph::Morph>,
    theme_high_contrast: bool,
    /// Size of the text, per cent.
    theme_text: u16,
    theme_touch: bool,
    /// Buttons grow to the size of a finger, 0..1, and the way there.
    finger: f32,
    finger_tween: Option<Tween>,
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

/// The first picture of a panel takes up to 0.2 s on a phone (shaders, letters, icons). It is drawn
/// while nothing moves, so that the first pull of a finger finds it ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ahead {
    Control = 1,
    Calendar = 2,
    Overview = 4,
}

/// Calm for this long before the first one, and between two.
const AHEAD_AFTER: Duration = Duration::from_millis(1500);

/// Quick settings or notifications between the top edge (0) and their place (1).
#[derive(Debug, Clone, Copy)]
struct PopoverPull {
    control: bool,
    at: Spring1D,
    held: bool,
    last: Option<Duration>,
}

/// How a panel at the top is drawn: moved by so many pixels, its zoom, its opacity.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PopoverPose {
    dy: f64,
    zoom: f64,
    alpha: f32,
}

/// `at`: way from the edge to the place; `bottom`: the lower edge of the panel at its place.
fn pulled_pose(at: f64, bottom: f64) -> PopoverPose {
    let dy = if at <= 1.0 { (at - 1.0) * bottom } else { 26.0 * (1.0 - (-(at - 1.0) * 2.4).exp()) };
    PopoverPose { dy, zoom: 1.0, alpha: (at * 5.0).clamp(0.0, 1.0) as f32 }
}

impl BuiltinShell {
    pub fn new_enabled() -> Self {
        Self {
            enabled: true,
            installer_mode: false,
            top_bar: None,
            top_bar_backing: None,
            top_bar_off: false,
            tray_menu_y: TOP_BAR_HEIGHT as f32,
            desktop: None,
            desktop_backing: None,
            dock: None,
            dock_backing: None,
            side_docks: Vec::new(),
            theme_side_docks: false,
            player: None,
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
            tray_replies: None,
            control_center: None,
            control_backing: None,
            control_anim: None,
            menu_anim: None,
            menu_closing: false,
            control_closing: false,
            field_prev_focus_window: None,
            banner_typing: None,
            banner_guts: None,
            list_typing: None,
            lock_notes: Vec::new(),
            calendar: None,
            calendar_backing: None,
            calendar_anim: None,
            popover_pull: None,
            fullscreen_peek: None,
            calendar_closing: false,
            osd: None,
            osd_backing: None,
            osd_hide_timer: None,
            radial_menu: None,
            radial_backing: None,
            pen_cal: None,
            radial_output: None,
            radial_origin: Point::from((0, 0)),
            radial_device_id: String::new(),
            radial_actions: Vec::new(),
            radial_wanted: false,
            layout_osd_until_release: false,
            osd_output: None,
            banner: None,
            banner_backing: None,
            drag_ghost: None,
            one_hand_down: (0.0, 0.0),
            one_hand: None,
            tour: None,
            shot_card: None,
            pen_card: None,
            record_panel: None,
            sound_sheet: None,
            record_plan: Default::default(),
            saver_from: None,
            pen_looks: Default::default(),
            pen_wave: Default::default(),
            clip_card: None,
            clip_card_last: None,
            long_shot: None,
            long_shot_made: None,
            hint_pending: None,
            hint: None,
            hint_turn: 0,
            tour_backing: None,
            tour_view: None,
            tour_given: None,
            tour_at: Point::from((0, 0)),
            drag_ghost_backing: None,
            flying: None,
            flying_pending: None,
            from_desktop: std::collections::HashSet::new(),
            drag_ghost_pending: None,
            drag_ghost_hide_at: None,
            dock_carried: false,
            drag_ghost_pos: Point::from((0.0, 0.0)),
            banner_queue: BannerQueue::new(),
            banner_expiry_timer: None,
            notify_history: NotificationHistory::default(),
            snoozed: Vec::new(),
            snooze_timer: None,
            system_status: SystemStatus::default(),
            sys_worker: None,
            sys_poll_timer: None,
            power_watch_token: None,
            notify_client: None,
            notes_seen_for: String::new(),
            auto_update: None,
            fs_health: None,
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
            overview_side: Vec::new(),
            overview_side_target: Vec::new(),
            overview_side_snap: true,
            overview_side_anim_at: None,
            overview_side_scrims: std::cell::RefCell::new(HashMap::new()),
            overview_pointer_side: std::cell::Cell::new(false),
            overview_side_pos: std::cell::Cell::new((0.0, 0.0)),
            overview_side_origin: std::cell::Cell::new((0.0, 0.0)),
            overview_primary_origin: std::cell::Cell::new((0.0, 0.0)),
            overview_side_drag: None,
            overview_drop_output: None,
            overview_side_hover: None,
            overview_side_frames: std::cell::RefCell::new(HashMap::new()),
            overview_last_pointer: (0.0, 0.0),
            overview_open_folder: None,
            overview_pending_folder: None,
            overview_drag_app_id: None,
            desktop_dock_drop_active: false,
            desktop_drag_pointer: None,
            switcher: None,
            switcher_backing: None,
            switcher_thumbs_dirty: false,
            lock_screen: None,
            finger_light: Default::default(),
            ring_before: favor_config::Ring::Sound,
            lock_reader_on: false,
            lock_backing: None,
            ambient_view: None,
            ambient: None,
            ambient_backing: None,
            rest: Default::default(),
            ambient_flash: 0,
            locked: false,
            lock_fx: None,
            mirror_outputs: Vec::new(),
            net_status_seen: false,
            tablet_low_bat_notified: false,
            lock_auth_ping: None,
            lock_lockout_timer: None,
            power_menu: None,
            power_backing: None,
            power_anim: None,
            power_closing: false,
            call: None,
            call_backing: None,
            call_wanted: false,
            call_anim: None,
            call_closing: false,
            power_action_hook: None,
            screenshot_ui: None,
            screenshot_backing: None,
            screenshot_anim: None,
            screenshot_closing: false,
            screenshot_thumbs_dirty: false,
            screenshot_target_output: None,
            screenshot_geo: None,
            screenshot_flash_anim: None,
            screenshot_flash_output: None,
            screenshot_flash_rect: None,
            screenshot_flash_buf: SolidColorBuffer::new((1, 1), [0.0, 0.0, 0.0, 0.0]),
            screenshot_flash_key: (1, 1, 0),
            local_media_notices: HashMap::new(),
            local_update_notices: HashMap::new(),
            recording_active_ui: false,
            helper: String::new(),
            calm: false,
            ahead: (0, None),
            recording_elapsed_ui: favor_shell::topbar::RecordTime::Goes(0),
            hot_corner: crate::hot_corner_fx::HotCornerController::new(),
            hot_corner_dwell_timer: None,
            hot_corner_decay_timer: None,
            dock_hide_spring: Spring1D::settled(0.0, SpringParams::ui()),
            dock_last_anim_time: None,
            dock_hidden_target: false,
            pointer_near_dock_edge: false,
            output_name: None,
            last_output_geo: Rectangle::from_size((1280, 800).into()),
            desktop_screens: Vec::new(),
            menu_origin: None,
            last_scale: 1.0,
            clock_timer: None,
            slint_timer: None,
            desktop_watch_token: None,
            desktop_watched_path: None,
            privacy_watch: false,
            privacy: Default::default(),
            privacy_dot_on: false,
            desktop_reload_timer: None,
            desktop_bg_ping: None,
            shell_modifiers: smithay::input::keyboard::ModifiersState::default(),
            clipboard_mimes: Vec::new(),
            command_launcher: None,
            theme_dark: true,
            theme_animations: true,
            morph: None,
            theme_high_contrast: false,
            theme_text: 100,
            theme_touch: false,
            finger: 0.0,
            finger_tween: None,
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

    /// Lock/unlock effect: `(lock screen progress 0..=1, windows shown 0..=1, locking, done)`.
    /// Locking: the windows leave first, then the lock screen comes in. Unlocking: the lock
    /// screen leaves first, then the windows come back.
    fn lock_fx_state(&self) -> Option<(f32, f32, bool, bool)> {
        let (start, locking) = self.lock_fx?;
        if let (false, Some((windows, done))) = (locking, self.finger_light.windows(std::time::Instant::now())) {
            return Some((0.0, windows, false, done));
        }
        let t = start.elapsed().as_secs_f32();
        let ease = |x: f32| {
            let x = x.clamp(0.0, 1.0);
            1.0 - (1.0 - x).powi(3)
        };
        let screen = LOCK_FX_DURATION.as_secs_f32();
        Some(if locking {
            let screen_at = LOCK_FX_WINDOWS_OUT * 0.7;
            let windows = 1.0 - ((t / LOCK_FX_WINDOWS_OUT).clamp(0.0, 1.0)).powf(1.6);
            (ease((t - screen_at) / screen), windows, true, t >= screen_at + screen)
        } else {
            let windows_at = screen * 0.55;
            let windows = ease((t - windows_at) / LOCK_FX_WINDOWS_IN);
            (ease(t / screen), windows, false, t >= windows_at + LOCK_FX_WINDOWS_IN)
        })
    }

    /// Eased progress `0..=1` of the lock screen's part of the effect and whether it is locking.
    fn lock_fx_progress(&self) -> Option<(f32, bool)> {
        self.lock_fx_state().map(|(e, _, locking, _)| (e, locking))
    }

    /// Shows the resting clock with `view`, or takes it away. True when anything changed.
    pub(crate) fn set_ambient(&mut self, view: Option<AmbientView>) -> bool {
        if self.ambient_view == view {
            return false;
        }
        self.ambient_view = view;
        true
    }

    pub fn is_ambient(&self) -> bool {
        self.ambient_view.is_some()
    }

    pub(crate) fn ambient_flash(&self) -> i32 {
        self.ambient_flash
    }

    /// Something new came while the screen rests: a light runs around its edge.
    pub(crate) fn flash_ambient(&mut self) {
        self.ambient_flash = self.ambient_flash.wrapping_add(1);
    }

    /// The resting clock has something new to draw.
    pub fn ambient_needs_frame(&self) -> bool {
        self.ambient_view.is_some()
            && (self.rest.moves_picture() || self.ambient.as_ref().is_none_or(|a| a.needs_frame() || a.view() != self.ambient_view.as_ref()))
    }

    /// The hotspot is on or being switched on.
    pub(crate) fn shares_internet(&self) -> bool {
        self.system_status.hotspot.as_ref().is_some_and(|h| h.state != 0)
    }

    /// Unread notes, newest first.
    pub(crate) fn unread_notes(&self) -> Vec<&NotifyNote> {
        self.notify_history.unread_items()
    }

    /// The screen shows nothing but the resting clock.
    pub fn is_ambient_alone(&self) -> bool {
        self.ambient_view.is_some() && self.rest.alone
    }

    /// The frame has to go out again though nothing on it is new.
    pub(crate) fn redraw_ambient(&self) {
        if let Some(a) = &self.ambient {
            a.force_redraw();
        }
    }

    /// Draws the resting clock into its texture; once it has left, frees it.
    fn prepare_ambient<R: FavorRenderer>(&mut self, w: u32, h: u32, scale: f32, favor_root: &Path, theme: favor_shell::ShellTheme, renderer: &mut R) {
        let Some(view) = self.ambient_view.clone() else {
            self.ambient = None;
            self.ambient_backing = None;
            return;
        };
        let rect = Rectangle::new((0, 0).into(), (w as i32, h as i32).into());
        if self.ambient.is_none() {
            let gl = renderer.as_gles_renderer_mut().map(|gles| {
                let id = gles.context_id();
                let ctx = gles.egl_context();
                let layer = AmbientLayer::new_gl(ctx.display(), ctx, w, h, scale);
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { ctx.make_current() };
                (id, layer)
            });
            match gl {
                Some((id, Ok(layer))) => {
                    self.ambient = Some(layer);
                    self.ambient_backing = Some(LayerBacking::new_gles(id, rect));
                }
                other => {
                    if let Some((_, Err(err))) = other {
                        warn!("Always-on screen: {err}");
                    }
                    if let Ok(layer) = AmbientLayer::new_software(w, h, scale) {
                        self.ambient_backing = Some(LayerBacking::new_software(layer.physical_size(), rect));
                        self.ambient = Some(layer);
                    }
                }
            }
            if let Some(a) = self.ambient.as_mut() {
                a.apply_theme(theme);
            }
        }
        if let (Some(a), Some(backing)) = (self.ambient.as_mut(), self.ambient_backing.as_mut()) {
            let resized = a.resize(w, h, scale);
            a.apply(&view, favor_root);
            backing.set_logical_rect(rect);
            render_layer_backing(a, backing, renderer, resized, "Ambient");
            self.rest.begin();
        }
    }

    /// The resting clock in its place on the way between the lock screen and rest.
    pub fn render_ambient_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        self.ambient_view.as_ref()?;
        if !self.is_panel_output(output, primary_name) {
            return None;
        }
        let look = self.rest.look();
        let (own_y, own_size) = self.ambient.as_ref()?.clock_place();
        // From the clock of the lock screen, or a little smaller where there is none.
        let (from_y, from_size) = match self.lock_screen.as_ref().filter(|_| self.locked) {
            Some(l) => l.clock_place(),
            None => (own_y, own_size * 0.94),
        };
        let small = f64::from((from_size / own_size.max(1.0)).clamp(0.6, 1.35));
        let k = f64::from(look.settled);
        let zoom = small + (1.0 - small) * k;
        let middle = f64::from(from_y) + f64::from(own_y - from_y) * k;
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.ambient_backing.as_ref()?.render_element_around(renderer, scale, f64::from(own_y), middle, zoom, look.clock)
    }

    /// The black between the interface and the resting clock.
    pub fn rest_veil(&self) -> f32 {
        if self.ambient_view.is_some() { self.rest.look().veil } else { 0.0 }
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
        shader_cache: &mut crate::render::ShaderCache,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let (e, locking) = self.lock_fx_progress()?;
        if !self.is_panel_output(output, primary_name) {
            return None;
        }
        if self.finger_light.is_sweeping() {
            return self.pushed_lock_screen(output, renderer, shader_cache);
        }
        let (alpha, zoom) = if locking { (e, 1.04 - 0.04 * e as f64) } else { (1.0 - e, 1.0 + 0.04 * e as f64) };
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.lock_backing.as_ref()?.render_element_transformed(renderer, scale, Point::from((0, 0)), zoom, alpha)
    }

    /// A picture is on `output` now.
    pub fn finger_light_shown(&mut self, output: &Output) {
        if self.output_name.as_deref().is_none_or(|n| n == output.name()) {
            self.finger_light.shown(std::time::Instant::now());
        }
    }

    /// The light around the reader on `output`: what the shader is told and where the reader is.
    pub fn finger_light(&self, output: &Output, primary_name: Option<&str>, size: Size<i32, Logical>) -> Option<(&Id, crate::finger_light::Sample, [f32; 2])> {
        let adding = self.finger_light.is_shown_for_adding();
        if adding && crate::finger_light::spot_of(output).is_none() || !adding && (!self.theme_animations || !self.is_panel_output(output, primary_name)) {
            return None;
        }
        let (origin, far) = crate::finger_light::origin(output, size);
        let mut s = self.finger_light.sample(std::time::Instant::now(), far)?;
        if !self.theme_animations {
            s.time = 0.0;
        }
        Some((&self.finger_light.id, s, origin))
    }

    /// The lock screen before the wave from the reader.
    fn pushed_lock_screen<R>(
        &self,
        output: &Output,
        renderer: &mut R,
        shader_cache: &mut crate::render::ShaderCache,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let Some(LayerBacking::Gles { texture: Some(texture), logical_rect, .. }) = self.lock_backing.as_ref() else { return None };
        let (origin, far) = crate::finger_light::origin(output, logical_rect.size);
        let s = self.finger_light.sample(std::time::Instant::now(), far)?;
        let program = renderer.gles_shaders(shader_cache)?.finger_push;
        let wide = logical_rect.size.w as f32 / logical_rect.size.h.max(1) as f32;
        let mut damage = DamageBag::new(1);
        damage.add([Rectangle::from_size(texture.size())]);
        // Its own name: everything of it changes with every picture.
        let mut e = ShellGlesTextureElement::new(self.finger_light.push_id.clone(), texture.clone(), *logical_rect, damage.snapshot());
        e.program = Some((
            program,
            vec![
                Uniform::new("u_origin", origin),
                Uniform::new("u_wide", wide),
                Uniform::new("u_radius", s.radius),
                Uniform::new("u_way", s.way),
            ],
        ));
        Some(OutputRenderElements::ShellTexture(e))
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

    pub(crate) fn drop_call(&mut self) {
        (self.call_wanted, self.call_closing, self.call_anim) = (false, false, None);
        (self.call, self.call_backing) = (None, None);
    }

    /// A call takes the whole screen.
    pub fn is_call_full(&self) -> bool {
        !self.call_closing && self.call.as_ref().is_some_and(|c| c.is_open() && !c.is_mini())
    }

    pub fn is_call_visible(&self) -> bool {
        self.call.as_ref().is_some_and(CallLayer::is_open)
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

    /// Global area of the monitor the screenshot overlay is on.
    pub fn screenshot_geo(&self) -> Rectangle<i32, Logical> {
        self.screenshot_geo.map_or(self.last_output_geo, |g| g.0)
    }

    fn place_screenshot_ui(&mut self) -> bool {
        let (geo, scale) = self.screenshot_geo.unwrap_or((self.last_output_geo, self.last_scale));
        let (w, h) = (geo.size.w.max(1), geo.size.h.max(1));
        if let Some(backing) = self.screenshot_backing.as_mut() {
            backing.set_logical_rect(Rectangle::from_size((w, h).into()));
        }
        self.screenshot_ui.as_mut().is_some_and(|ss| ss.resize(w as u32, h as u32, scale))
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

    /// Where the open menu is, on its monitor.
    pub fn context_menu_rect(&self) -> Option<RectF> {
        self.context_menu.as_ref().filter(|_| self.is_context_menu_open()).map(|m| m.menu_rect())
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

    pub fn is_answering_in_list(&self) -> bool {
        self.list_typing.is_some()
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

    pub fn osd(&self) -> Option<&OsdLayer> {
        self.osd.as_ref()
    }

    pub fn is_osd_visible(&self) -> bool {
        self.osd.as_ref().is_some_and(OsdLayer::is_visible)
    }

    /// Prepares the pen's quick menu with the next frame.
    pub fn expect_radial_menu(&mut self) {
        self.radial_wanted = true;
    }

    pub fn is_radial_menu_open(&self) -> bool {
        self.radial_menu
            .as_ref()
            .is_some_and(favor_shell::radial_menu::RadialMenuLayer::is_visible)
    }

    /// Shows the ghost of files dragged out of Files at the pointer.
    pub fn show_drag_ghost(&mut self, paths: Vec<PathBuf>) {
        self.drag_ghost_hide_at = None;
        self.drag_ghost_pending = Some(Carried::Files(paths));
    }

    /// Shows the icon of a program carried out of the dock.
    fn carry_dock_icon(&mut self, app_id: &str) {
        let Some(icon) = self.dock().and_then(|d| d.icon_picture(app_id)) else { return };
        self.drag_ghost_hide_at = None;
        self.drag_ghost_pending = Some(Carried::App(icon));
    }

    /// The files were let go: the ghost shrinks away.
    pub fn hide_drag_ghost(&mut self) {
        self.drag_ghost_pending = None;
        if let Some(g) = self.drag_ghost.as_mut().filter(|g| g.is_visible()) {
            g.begin_hide();
            self.drag_ghost_hide_at = Some(Instant::now() + GHOST_LEAVE);
        }
    }

    pub fn is_drag_ghost_visible(&self) -> bool {
        self.drag_ghost_pending.is_some() || self.drag_ghost.as_ref().is_some_and(DragGhostLayer::is_visible)
    }

    /// Unread notes of a window's program.
    pub(crate) fn window_badge(&self, window_id: u64, app_id: &str) -> u32 {
        self.dock().map_or(0, |d| d.badge_for_window(window_id, app_id))
    }

    /// The pixels of the icon of a window's program, premultiplied.
    pub(crate) fn window_icon(&self, window_id: u64, app_id: &str) -> Option<image::RgbaImage> {
        let icon = self.dock().and_then(|d| d.icon_picture_for_window(window_id, app_id))?.to_rgba8_premultiplied()?;
        image::RgbaImage::from_raw(icon.width(), icon.height(), icon.as_bytes().to_vec())
    }

    /// The icon of this window gets ready to fly; false when the dock has no picture of it.
    /// Tablet mode: the icon on the desktop a window goes home to (`getFirstHomeElementForAppClose`):
    /// the one it was opened from, else the dock's own, else one on the page that is shown.
    pub(crate) fn home_icon(&self, window_id: u64, app_id: &str) -> Option<(Rectangle<f64, Logical>, Option<PathBuf>)> {
        let (id, pinned) = self.dock()?.program_of_window(window_id, app_id)?;
        if pinned && !self.from_desktop.contains(&id.to_lowercase()) {
            return None;
        }
        let (r, path) = self.desktop()?.icon_of_program(id)?;
        Some((self.desktop_rect_global(r), path))
    }

    pub(crate) fn desktop_rect_global(&self, r: RectF) -> Rectangle<f64, Logical> {
        let at = self.desktop_union().loc.to_f64() + Point::from((f64::from(r.x), f64::from(r.y)));
        Rectangle::new(at, (f64::from(r.w).max(1.0), f64::from(r.h).max(1.0)).into())
    }

    pub(crate) fn fly_icon(&mut self, window_id: u64, app_id: &str) -> bool {
        self.flying_pending = self.dock().and_then(|d| d.icon_picture_for_window(window_id, app_id));
        self.flying_pending.is_some()
    }

    fn prepare_flying<R: FavorRenderer>(&mut self, scale: f32, settings: &favor_config::Settings, renderer: &mut R) {
        if let Some(icon) = self.flying_pending.take() {
            if self.flying.is_none() {
                self.flying = Self::new_drag_ghost(scale, settings, renderer);
            }
            if let Some((g, _)) = self.flying.as_mut() {
                g.show_icon(icon);
            }
        }
        if let Some((g, backing)) = self.flying.as_mut().filter(|(g, _)| g.is_visible()) {
            let resized = g.resize(scale);
            render_layer_backing(g, backing, renderer, resized, "FlyingIcon");
        }
    }

    /// The icon on its way home with a window.
    pub(crate) fn render_flying_icon<R>(
        &self,
        output: &Output,
        output_geo: Rectangle<i32, Logical>,
        (screen, place, seen): &(Rectangle<i32, Logical>, Rectangle<f64, Logical>, f32),
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let (_, backing) = self.flying.as_ref().filter(|_| *screen == output_geo)?;
        // The icon is the left square of its layer.
        let wide = f64::from(GHOST_W) / f64::from(GHOST_H);
        let area = Rectangle::new(place.loc - output_geo.loc.to_f64(), (place.size.w * wide, place.size.h).into());
        let scale = Scale::from(output.current_scale().fractional_scale());
        match backing.render_element_transformed(renderer, scale, (0, 0).into(), 1.0, *seen)? {
            OutputRenderElements::ShellTexture(e) => Some(OutputRenderElements::ShellTexture(e.at(area))),
            _ => {
                let LayerBacking::Software { buffer, phys_size, .. } = backing else { return None };
                let src = Rectangle::from_size(phys_size.to_f64());
                let at = area.loc.to_physical(scale);
                let size = Some(area.size.to_i32_round());
                MemoryRenderBufferRenderElement::from_buffer(renderer, at, buffer, Some(*seen), Some(src), size, Kind::Unspecified)
                    .ok()
                    .map(OutputRenderElements::Memory)
            }
        }
    }

    fn init_drag_ghost<R: FavorRenderer>(&mut self, scale: f32, settings: &favor_config::Settings, renderer: &mut R) {
        if let Some((g, backing)) = Self::new_drag_ghost(scale, settings, renderer) {
            self.drag_ghost = Some(g);
            self.drag_ghost_backing = Some(backing);
        }
    }

    fn new_drag_ghost<R: FavorRenderer>(
        scale: f32,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) -> Option<(DragGhostLayer, LayerBacking)> {
        let rect = Rectangle::new((0, 0).into(), (GHOST_W as i32, GHOST_H as i32).into());
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = DragGhostLayer::new_gl(egl_ctx.display(), egl_ctx, scale, settings);
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(g) = res {
                return Some((g, LayerBacking::new_gles(ctx_id, rect)));
            }
        }
        let g = DragGhostLayer::new_software(scale, settings).ok()?;
        let phys = g.physical_size();
        Some((g, LayerBacking::new_software(phys, rect)))
    }

    /// Shows, steps and renders the drag ghost for this frame.
    fn prepare_drag_ghost<R: FavorRenderer>(&mut self, scale: f32, settings: &favor_config::Settings, renderer: &mut R) {
        if let Some(what) = self.drag_ghost_pending.take() {
            if self.drag_ghost.is_none() {
                self.init_drag_ghost(scale, settings, renderer);
            }
            if let Some(g) = self.drag_ghost.as_mut() {
                match what {
                    Carried::Files(paths) => g.show(&paths),
                    Carried::App(icon) => g.show_app(icon),
                }
            }
        }
        if self.drag_ghost_hide_at.is_some_and(|t| Instant::now() >= t) {
            self.drag_ghost_hide_at = None;
            if let Some(g) = self.drag_ghost.as_mut() {
                g.finish_hide();
            }
        }
        if let (Some(g), Some(backing)) = (self.drag_ghost.as_mut(), self.drag_ghost_backing.as_mut()) {
            if g.is_visible() {
                let resized = g.resize(scale);
                backing.set_logical_rect(Rectangle::new((0, 0).into(), (GHOST_W as i32, GHOST_H as i32).into()));
                render_layer_backing(g, backing, renderer, resized, "DragGhost");
            }
        }
    }

    fn init_tour<R: FavorRenderer>(&mut self, scale: f32, settings: &favor_config::Settings, renderer: &mut R) {
        let rect = Rectangle::new((0, 0).into(), (TOUR_W as i32, TOUR_H as i32).into());
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = TourLayer::new_gl(egl_ctx.display(), egl_ctx, scale, settings);
                // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(t) = res {
                self.tour = Some(t);
                self.tour_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                return;
            }
        }
        if let Ok(t) = TourLayer::new_software(scale, settings) {
            let phys = t.physical_size();
            self.tour = Some(t);
            self.tour_backing = Some(LayerBacking::new_software(phys, rect));
        }
    }

    /// Shows, steps and renders the card that teaches the gestures.
    fn prepare_tour<R: FavorRenderer>(&mut self, scale: f32, settings: &favor_config::Settings, renderer: &mut R) {
        if self.tour_view != self.tour_given {
            if self.tour_view.is_some() && self.tour.is_none() {
                self.init_tour(scale, settings, renderer);
            }
            if let Some(t) = self.tour.as_mut() {
                match self.tour_view {
                    Some(v) => {
                        t.set_step(v.step, v.index, v.count, v.right, v.turning);
                        if !t.is_visible() {
                            t.show();
                        }
                        if v.leaving {
                            t.begin_hide();
                        }
                    }
                    None => t.finish_hide(),
                }
            }
            self.tour_given = self.tour_view;
        }
        let screen = self.last_output_geo.size;
        // Above the menus of the dock, below the bar.
        let at = Point::from((
            (screen.w - TOUR_W as i32) / 2,
            (f64::from(screen.h - TOUR_H as i32) * 0.36).max(0.0).round() as i32,
        ));
        if let (Some(t), Some(backing)) = (self.tour.as_mut(), self.tour_backing.as_mut()) {
            if t.is_visible() {
                self.tour_at = at;
                t.set_room(screen.w);
                let resized = t.resize(scale);
                backing.set_logical_rect(Rectangle::new(at, (TOUR_W as i32, TOUR_H as i32).into()));
                render_layer_backing(t, backing, renderer, resized, "Tour");
            }
        }
    }

    pub fn render_tour_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.is_locked() || !self.is_panel_output(output, primary_name) || !self.tour.as_ref().is_some_and(TourLayer::is_visible) {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.tour_backing.as_ref()?.render_element(renderer, scale, Point::from((0, 0)))
    }

    /// Where the card is, its shadow included.
    pub fn tour_rect(&self) -> Option<Rectangle<i32, Logical>> {
        self.tour.as_ref().filter(|t| t.is_visible())?;
        Some(Rectangle::new(self.tour_at, (TOUR_W as i32, TOUR_H as i32).into()))
    }

    /// The drag ghost at the pointer, on whichever output the pointer is.
    pub fn render_drag_ghost_element<R>(
        &self,
        output: &Output,
        output_geo: Rectangle<i32, Logical>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let hotspot = self.drag_ghost.as_ref().filter(|g| g.is_visible())?.hotspot();
        let p = self.drag_ghost_pos;
        let local = Point::<f64, Logical>::from((p.x - output_geo.loc.x as f64, p.y - output_geo.loc.y as f64));
        if local.x < -(GHOST_W as f64) || local.y < -(GHOST_H as f64)
            || local.x > output_geo.size.w as f64 || local.y > output_geo.size.h as f64
        {
            return None;
        }
        let off = Point::<i32, Logical>::from((
            (local.x - hotspot.0 as f64).round() as i32,
            (local.y - hotspot.1 as f64).round() as i32,
        ));
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.drag_ghost_backing.as_ref()?.render_element(renderer, scale, off)
    }

    /// Passes word to the session's services, when they run.
    pub(crate) fn tell_services(&self, tell: impl FnOnce(&NotifyClientHandle)) {
        if let Some(client) = self.notify_client.as_ref() {
            tell(client);
        }
    }

    /// What the services of mobile networks and NFC tell; the rest of the status stays.
    pub(crate) fn show_radio(&mut self, change: impl FnOnce(&mut SystemStatus)) -> bool {
        let mut status = self.system_status.clone();
        change(&mut status);
        if status == self.system_status {
            return false;
        }
        self.system_status = status;
        let s = &self.system_status;
        self.top_bar.as_mut().is_some_and(|b| b.apply_system_status(s))
            | self.control_center.as_mut().is_some_and(|c| c.apply_system_status(s))
            | self.lock_screen.as_mut().is_some_and(|l| l.apply_system_status(s))
    }

    /// The flashlight tile as the lamp is now: a camera program lights it too.
    fn show_torch(&mut self) {
        self.system_status.torch = favor_sys::torch::torch();
        self.system_status.torch_level = favor_sys::torch::level();
        if let Some(cc) = self.control_center.as_mut() {
            cc.apply_system_status(&self.system_status);
        }
        if let Some(l) = self.lock_screen.as_mut() {
            l.apply_system_status(&self.system_status);
        }
    }

    /// The tiles of the device's sensors after a change made here.
    pub(crate) fn show_sensor_tiles(&mut self, display: &favor_config::Display) {
        if let Some(cc) = self.control_center.as_mut() {
            cc.set_sensor_tiles(display);
        }
    }

    pub(crate) fn brightness(&self) -> f32 {
        self.system_status.brightness
    }

    /// The brightness follows the light around: the slider shows it, the worker writes it.
    pub(crate) fn auto_brightness(&mut self, pct: f32, write: SysCommand) {
        self.system_status.brightness = pct;
        if let Some(d) = self.system_status.displays.first_mut() {
            d.1 = pct;
        }
        if let Some(cc) = self.control_center.as_mut() {
            cc.apply_system_status(&self.system_status);
        }
        if let Some(worker) = self.sys_worker.as_ref() {
            worker.send(write);
        }
    }

    pub(crate) fn set_keep_awake(&mut self, on: bool, by: &str) {
        if let Some(cc) = self.control_center.as_mut() {
            cc.set_keep_awake(on, by);
        }
    }

    /// The lock screen asks for the password.
    pub(crate) fn lock_wants_keys(&self) -> bool {
        self.locked && self.lock_screen.as_ref().is_some_and(LockScreenLayer::wants_keys)
    }

    pub(crate) fn fold_lock(&mut self) {
        if let Some(ls) = self.lock_screen.as_mut() {
            ls.fold();
        }
    }

    pub(crate) fn set_lock_touch(&mut self, finger: bool, keyboard: i32) {
        if let Some(ls) = self.lock_screen.as_mut() {
            ls.set_touch(finger, keyboard as f32);
        }
    }

    pub(crate) fn set_screen_keyboard(&mut self, up: bool, offered: bool) {
        if let Some(cc) = self.control_center.as_mut() {
            cc.set_screen_keyboard(up, offered);
        }
    }

    /// Banners on the screen, those still leaving included.
    pub fn is_banner_showing(&self) -> bool {
        self.banner.as_ref().is_some_and(BannerLayer::is_showing)
    }

    pub fn has_visible_banners(&self) -> bool {
        self.banner
            .as_ref()
            .is_some_and(BannerLayer::has_visible)
    }

    pub fn control_center(&self) -> Option<&ControlCenterLayer> {
        self.control_center.as_ref()
    }

    #[doc(hidden)]
    pub fn calendar_mut(&mut self) -> Option<&mut CalendarLayer> {
        self.calendar.as_mut()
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

    pub fn banner(&self) -> Option<&BannerLayer> {
        self.banner.as_ref()
    }

    pub(crate) fn one_banner_at_a_time(&mut self, single: bool) {
        self.banner_queue.set_single(single);
    }

    pub fn is_note_listed(&self, id: u32) -> bool {
        self.notify_history.contains(id)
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
        !self.installer_mode && !self.is_compact_menu() && self.is_panel_output(output, primary_name) && self.is_overview_visible()
    }

    /// The overview is on every monitor (the windows of the others lie there as cards), the
    /// «Компакт» menu only on the one with the bar: a fullscreen window gives way to it there.
    pub fn overview_covers(&self, output: &Output, primary_name: Option<&str>) -> bool {
        !self.installer_mode
            && self.is_overview_visible()
            && (!self.is_compact_menu() || self.is_panel_output(output, primary_name))
    }

    /// The «Компакт» menu of programs is up: a card above the dock, windows drawn as usual.
    pub fn is_compact_menu(&self) -> bool {
        self.is_overview_visible() && self.overview.as_ref().is_some_and(OverviewLayer::is_compact)
    }

    /// The sheet of all programs in tablet mode is up or on its way.
    pub fn is_sheet(&self) -> bool {
        self.is_overview_visible() && self.overview.as_ref().is_some_and(OverviewLayer::is_sheet)
    }

    /// The open programs stand in a row (tablet mode).
    pub fn overview_is_row(&self) -> bool {
        self.overview.as_ref().is_some_and(OverviewLayer::is_row)
    }

    /// How far the sheet still is below its place.
    fn sheet_down(&self) -> i32 {
        let Some(r) = self.overview.as_ref().filter(|o| o.is_sheet()).map(OverviewLayer::sheet_rect) else { return 0 };
        ((1.0 - self.overview_progress()) * r.h).round() as i32
    }

    /// The part of the screen the sheet covers now, in pixels of its monitor.
    fn sheet_rect_now(&self) -> Option<RectF> {
        let ov = self.overview.as_ref().filter(|_| self.is_sheet())?;
        let r = ov.sheet_rect();
        Some(RectF::new(r.x, r.y + self.sheet_down() as f32, r.w, r.h))
    }

    /// The dim under the sheet: over the windows, below the bar and the dock.
    pub fn render_sheet_scrim<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        scale: Scale<f64>,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode || !self.is_sheet() || !self.is_panel_output(output, primary_name) {
            return None;
        }
        self.render_overview_scrim_element(scale)
    }

    /// Render element of the «Компакт» menu (above windows, like the other popovers).
    pub fn render_compact_menu_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.installer_mode || !self.is_compact_menu() || !self.is_panel_output(output, primary_name) {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.overview_backing.as_ref()?.render_element(renderer, scale, Point::from((0, self.sheet_down())))
    }

    pub fn overview_progress(&self) -> f32 {
        self.overview_spring.value().clamp(0.0, 1.0) as f32
    }

    /// The overview reaches `output` as a monitor other than the panel's: its windows are
    /// arranged on it.
    pub fn is_side_overview_on(&self, output: &Output, primary_name: Option<&str>) -> bool {
        !self.installer_mode
            && self.enabled
            && !self.is_compact_menu()
            && !self.is_panel_output(output, primary_name)
            && self.is_overview_visible()
    }

    /// Overview target of a window shown on another monitor (global logical rect).
    pub fn overview_side_rect(&self, window_id: u64) -> Option<Rectangle<f64, Logical>> {
        self.overview_side.iter().find(|(id, _, _)| *id == window_id).map(|(_, _, r)| *r)
    }

    fn set_side_targets(&mut self, targets: Vec<(u64, String, Rectangle<f64, Logical>)>) {
        if std::mem::take(&mut self.overview_side_snap) {
            self.overview_side = targets.clone();
        } else {
            // Cards already shown keep their place and glide; new ones grow in at theirs.
            let old = std::mem::take(&mut self.overview_side);
            self.overview_side = targets
                .iter()
                .map(|(id, o, t)| {
                    let r = old
                        .iter()
                        .find(|(oid, oo, _)| oid == id && oo == o)
                        .map(|(_, _, r)| *r)
                        .unwrap_or_else(|| {
                            let (w, h) = (t.size.w * 0.82, t.size.h * 0.82);
                            Rectangle::new(
                                Point::from((t.loc.x + (t.size.w - w) / 2.0, t.loc.y + (t.size.h - h) / 2.0)),
                                Size::from((w, h)),
                            )
                        });
                    (*id, o.clone(), r)
                })
                .collect();
        }
        self.overview_side_target = targets;
    }

    /// Glides the side-monitor overview cards to their places; `true` while moving.
    pub fn tick_side_cards(&mut self) -> bool {
        let now = std::time::Instant::now();
        let dt = self
            .overview_side_anim_at
            .map(|t| now.duration_since(t).as_secs_f64())
            .unwrap_or(1.0 / 60.0)
            .clamp(0.0, 0.1);
        let k = 1.0 - (-dt / 0.11).exp();
        let mut moving = false;
        for ((_, _, r), (_, _, t)) in self.overview_side.iter_mut().zip(self.overview_side_target.iter()) {
            let d = (t.loc.x - r.loc.x).abs() + (t.loc.y - r.loc.y).abs() + (t.size.w - r.size.w).abs() + (t.size.h - r.size.h).abs();
            if d > 0.3 {
                r.loc.x += (t.loc.x - r.loc.x) * k;
                r.loc.y += (t.loc.y - r.loc.y) * k;
                r.size.w += (t.size.w - r.size.w) * k;
                r.size.h += (t.size.h - r.size.h) * k;
                moving = true;
            } else {
                *r = *t;
            }
        }
        self.overview_side_anim_at = moving.then_some(now);
        moving
    }

    /// Like [`Self::overview_side_rect`], for a window laid out on `output_name`.
    pub fn overview_side_rect_on(&self, window_id: u64, output_name: &str) -> Option<Rectangle<f64, Logical>> {
        self.overview_side
            .iter()
            .find(|(id, o, _)| *id == window_id && o == output_name)
            .map(|(_, _, r)| *r)
    }

    /// Whether `window_id` is laid out on another monitor than the panel's.
    pub fn overview_on_side(&self, window_id: u64) -> bool {
        self.overview_side.iter().any(|(id, _, _)| *id == window_id)
    }

    /// The dim behind the overview on another monitor.
    pub fn render_side_overview_scrim<R>(
        &self,
        output: &Output,
        size: Size<i32, Logical>,
        scale: Scale<f64>,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        // The monitor a dragged card would go to lights up.
        let dim = if self.overview_drop_output.as_deref() == Some(output.name().as_str()) { 0.5 } else { 0.72 };
        let alpha = (dim * self.overview_progress()).clamp(0.0, 1.0);
        if alpha <= 0.002 {
            return None;
        }
        let key = (size.w, size.h, (alpha * 1000.0).round() as u32);
        let mut scrims = self.overview_side_scrims.borrow_mut();
        let entry = scrims
            .entry(output.name())
            .or_insert_with(|| ((0, 0, 0), SolidColorBuffer::new((1, 1), [0.0; 4])));
        if entry.0 != key {
            entry.0 = key;
            entry.1.update(size, [0.008 * alpha, 0.016 * alpha, 0.039 * alpha, alpha]);
        }
        Some(OutputRenderElements::Solid(SolidColorRenderElement::from_buffer(
            &entry.1,
            Point::from((0, 0)),
            scale,
            1.0,
            Kind::Unspecified,
        )))
    }

    /// An accent frame around the hovered card of the overview on another monitor (the
    /// panel's monitor has its own, drawn by the overview layer).
    pub fn render_side_card_frame<R>(
        &self,
        output: &Output,
        output_geo: Rectangle<i32, Logical>,
        scale: Scale<f64>,
    ) -> Vec<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let progress = self.overview_progress();
        let Some(id) = self.overview_side_hover.filter(|_| self.overview_open && progress > 0.5) else {
            return Vec::new();
        };
        if self.overview_side_drag.is_some_and(|d| d.active) {
            return Vec::new();
        }
        let Some(r) = self.overview_side_rect_on(id, &output.name()) else { return Vec::new() };
        let (gap, t) = (5.0, 3.0);
        let (x, y) = (r.loc.x - output_geo.loc.x as f64 - gap, r.loc.y - output_geo.loc.y as f64 - gap);
        let (w, h) = (r.size.w + 2.0 * gap, r.size.h + 2.0 * gap);
        let [cr, cg, cb] = self.accent_current;
        let color = [f32::from(cr) / 255.0, f32::from(cg) / 255.0, f32::from(cb) / 255.0, 1.0];
        let parts = [(x, y, w, t), (x, y + h - t, w, t), (x, y + t, t, h - 2.0 * t), (x + w - t, y + t, t, h - 2.0 * t)];
        let mut frames = self.overview_side_frames.borrow_mut();
        let bufs = frames.entry(output.name()).or_insert_with(|| std::array::from_fn(|_| SolidColorBuffer::new((1, 1), [0.0; 4])));
        let mut out = Vec::new();
        for (buf, (px, py, pw, ph)) in bufs.iter_mut().zip(parts) {
            buf.update((pw.round().max(1.0) as i32, ph.round().max(1.0) as i32), color);
            out.push(OutputRenderElements::Solid(SolidColorRenderElement::from_buffer(
                buf,
                Point::from((px.round() as i32, py.round() as i32)),
                scale,
                1.0,
                Kind::Unspecified,
            )));
        }
        out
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

    /// Opacity of a window's overview card (new windows fade in).
    pub fn overview_card_alpha(&self, window_id: u64) -> f32 {
        self.overview.as_ref().map_or(1.0, |o| o.card_alpha(window_id))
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
        if let Some(there) = self.side_dock_icon(fallback_output_geo, window_id, app_id) {
            return there;
        }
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

    /// The window card being dragged in the overview, on any monitor: `(id, global rect, alpha)`.
    pub fn overview_drag_global(&self) -> Option<(u64, Rectangle<f64, Logical>, f32)> {
        if let Some(d) = self.overview_side_drag.filter(|d| d.active) {
            let (w, h) = (d.size.0 * 0.9, d.size.1 * 0.9);
            let loc = Point::from((d.cur.0 - d.grab.0 * w, d.cur.1 - d.grab.1 * h));
            return Some((d.id, Rectangle::new(loc, Size::from((w.max(1.0), h.max(1.0)))), 0.95));
        }
        let v = self.overview_drag_visual()?;
        let (ox, oy) = self.overview_primary_origin.get();
        let loc = Point::from((ox + f64::from(v.rect.x), oy + f64::from(v.rect.y)));
        Some((v.window_id, Rectangle::new(loc, Size::from((f64::from(v.rect.w).max(1.0), f64::from(v.rect.h).max(1.0)))), v.alpha))
    }

    fn overview_drag_global_of(&self, d: &SideCardDrag) -> Rectangle<f64, Logical> {
        let (w, h) = (d.size.0 * 0.9, d.size.1 * 0.9);
        Rectangle::new(Point::from((d.cur.0 - d.grab.0 * w, d.cur.1 - d.grab.1 * h)), Size::from((w.max(1.0), h.max(1.0))))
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

    pub fn clipboard_mimes(&self) -> &[String] {
        &self.clipboard_mimes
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

    pub fn set_top_bar_off(&mut self, off: bool) {
        self.top_bar_off = off;
    }

    /// Before new settings reach the layers: when the dock changes style or side, or the top
    /// bar goes off or on, remember where everything is so it can fly to its new place.
    pub fn begin_morph(&mut self, settings: &favor_config::Settings) {
        use crate::shell_morph::{Morph, MorphOld};
        // A change in the middle of another: the layers simply take the new state.
        if self.morph.take().is_some() {
            if let Some(dock) = self.dock.as_mut() {
                dock.set_reveal(1.0, 1.0);
            }
            if let Some(bar) = self.top_bar.as_mut() {
                bar.set_items_reveal(1.0);
            }
            return;
        }
        if !settings.appearance.animations || self.installer_mode {
            return;
        }
        let (Some(dock), Some(dock_backing)) = (self.dock.as_ref(), self.dock_backing.as_ref()) else { return };
        let (Some(bar), Some(bar_backing)) = (self.top_bar.as_ref(), self.top_bar_backing.as_ref()) else { return };
        let new_off = !settings.dock.top_bar;
        let new_panel = settings.dock.style == favor_config::DockStyle::Panel
            && settings.dock.position == favor_config::DockPosition::Bottom;
        let shape = dock.panel() != new_panel || dock.position() != settings.dock.position;
        let bar_change = new_off != self.top_bar_off;
        if !shape && !bar_change {
            return;
        }
        let status = if self.top_bar_off { dock.status_boxes() } else { bar.status_boxes() };
        self.morph = Some(Morph::new(MorphOld {
            icons: dock.icon_rects(),
            glass: dock.glass_rect(),
            glass_radius: if dock.panel() { 0.0 } else { 22.0 },
            dock_win: rect_i32_to_f(dock_backing.logical_rect()),
            bar_rect: rect_i32_to_f(bar_backing.logical_rect()),
            // The groups move with the top bar, or with a dock that changes form.
            status: if bar_change || (shape && self.top_bar_off) { status } else { Vec::new() },
            status_in_bar: !self.top_bar_off,
            bar_leaving: bar_change && new_off,
            bar_arriving: bar_change && !new_off,
            shape,
        }));
    }

    /// Takes the old look of the dock and the top bar (and the bar without its groups, which
    /// fly on their own) as soon as a renderer is at hand.
    fn capture_morph<R>(&mut self, renderer: &mut R, scale: f64)
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let sc = Scale::from(scale);
        let Some(m) = self.morph.as_mut() else { return };
        // The icons and groups alone, without the glass behind them (only the copies fly). A
        // dock that already took its new style keeps its last frame (glass included).
        if let (Some(dock), Some(b)) = (self.dock.as_mut(), self.dock_backing.as_mut()) {
            if !m.old.shape {
                dock.set_items_only(true);
                render_layer_backing(dock, b, renderer, true, "Dock");
            }
            m.dock_snap = snap_layer(renderer, b, m.old.dock_win, sc);
            if !m.old.shape {
                dock.set_items_only(false);
            }
        }
        if m.old.status_in_bar && !m.old.status.is_empty() {
            if let (Some(bar), Some(b)) = (self.top_bar.as_mut(), self.top_bar_backing.as_mut()) {
                bar.set_items_only(true);
                render_layer_backing(bar, b, renderer, true, "TopBar");
                m.bar_snap = snap_layer(renderer, b, m.old.bar_rect, sc);
                bar.set_items_only(false);
                if !m.old.bar_leaving {
                    render_layer_backing(bar, b, renderer, true, "TopBar");
                }
            }
        }
        if m.old.bar_leaving {
            if let (Some(bar), Some(b)) = (self.top_bar.as_mut(), self.top_bar_backing.as_mut()) {
                bar.set_items_reveal(0.0);
                render_layer_backing(bar, b, renderer, true, "TopBar");
                m.bar_bare = snap_layer(renderer, b, m.old.bar_rect, sc);
            }
        }
        if m.old.bar_arriving {
            if let Some(bar) = self.top_bar.as_mut() {
                bar.set_items_reveal(0.0);
            }
        }
        m.started = Some(Instant::now());
    }

    /// The real icons and groups come in as their copies land; the change ends.
    fn step_morph(&mut self) {
        let Some(m) = self.morph.as_ref().filter(|m| m.started.is_some()) else { return };
        let now = Instant::now();
        let t = m.progress(now);
        let done = m.finished(now);
        let rv = if done { 1.0 } else { m.reveal(t) };
        let icons = if m.old.icons.is_empty() { 1.0 } else { rv };
        let status = if self.top_bar_off && !m.old.status.is_empty() { rv } else { 1.0 };
        let bar_items = if m.old.bar_arriving { rv } else if m.old.bar_leaving && !done { 0.0 } else { 1.0 };
        if let Some(dock) = self.dock.as_mut() {
            dock.set_reveal(icons, status);
        }
        if let Some(bar) = self.top_bar.as_mut() {
            bar.set_items_reveal(bar_items);
        }
        if done {
            self.morph = None;
        }
    }

    /// The top bar coming in: (offset up, opacity).
    fn bar_arrive_now(&self) -> (f32, f32) {
        if let Some(p) = self.fullscreen_peek {
            return ((1.0 - p) as f32 * 64.0, (p * 3.0).min(1.0) as f32);
        }
        self.morph
            .as_ref()
            .filter(|m| m.old.bar_arriving && m.started.is_some())
            .map_or((0.0, 1.0), |m| m.bar_arrive(m.progress(Instant::now())))
    }

    /// Copies flying to their new places and the dock glass changing form (output-local).
    pub fn morph_draws(&self, output: &Output, primary_name: Option<&str>) -> Vec<crate::shell_morph::MorphDraw<'_>> {
        use crate::shell_morph::FlightKey;
        let Some(m) = self.morph.as_ref() else { return Vec::new() };
        if !self.is_panel_output(output, primary_name) {
            return Vec::new();
        }
        let slide = self.dock_slide_offset();
        let (dy, _) = self.bar_arrive_now();
        let dock_status = self.dock.as_ref().map(|d| d.status_boxes()).unwrap_or_default();
        let dock_icons = self.dock.as_ref().map(|d| d.icon_rects()).unwrap_or_default();
        let bar_status = self.top_bar.as_ref().map(|b| b.status_boxes()).unwrap_or_default();
        let target = |k: &FlightKey| -> Option<favor_shell::desktop::RectF> {
            match k {
                FlightKey::Icon(id) => {
                    let r = dock_icons.iter().find(|(i, _)| i == id)?.1;
                    Some(favor_shell::desktop::RectF::new(r.x + slide.x as f32, r.y + slide.y as f32, r.w, r.h))
                }
                FlightKey::Status(i) => {
                    let r = if self.top_bar_off {
                        let r = *dock_status.get(*i)?;
                        favor_shell::desktop::RectF::new(r.x + slide.x as f32, r.y + slide.y as f32, r.w, r.h)
                    } else {
                        let r = *bar_status.get(*i)?;
                        favor_shell::desktop::RectF::new(r.x, r.y - dy, r.w, r.h)
                    };
                    (r.w >= 2.0 && r.h >= 2.0).then_some(r)
                }
            }
        };
        let glass = self.dock.as_ref().map(|d| {
            let g = d.glass_rect();
            (
                favor_shell::desktop::RectF::new(g.x + slide.x as f32, g.y + slide.y as f32, g.w, g.h),
                if d.panel() { 0.0 } else { 22.0 },
            )
        });
        m.draws(Instant::now(), &target, glass)
    }

    /// Frost under the top bar while it slides away.
    pub fn morph_bar_frost(&self, output: &Output, primary_name: Option<&str>) -> Option<(Rectangle<f64, Logical>, f32)> {
        if !self.is_panel_output(output, primary_name) {
            return None;
        }
        let (r, a) = self.morph.as_ref()?.leaving_bar_frost(Instant::now())?;
        Some((Rectangle::new(Point::from((f64::from(r.x), f64::from(r.y))), Size::from((f64::from(r.w), f64::from(r.h)))), a))
    }

    pub fn has_active_animations(&self) -> bool {
        self.morph.is_some()
            || self.drag_ghost_pending.is_some()
            || self.drag_ghost_hide_at.is_some()
            || self.drag_ghost.as_ref().is_some_and(DragGhostLayer::has_active_animations)
            || self.tour_view != self.tour_given
            || self.tour.as_ref().is_some_and(TourLayer::has_active_animations)
            || self.one_hand_moves()
            || self.shot_card_moves()
            || self.clip_card_moves()
            || self.pen_card_moves()
            || self.record_panel_moves()
            || self.sound_sheet_moves()
            || self.long_shot.as_ref().is_some_and(crate::long_shot::LongShot::fades)
            || self.hint_pending.is_some()
            || self.hint_layer().is_some_and(OsdLayer::has_active_animations)
            || !self.dock_hide_spring.is_settled()
            || self.side_docks_move()
            || (!self.overview_gesture_active && !self.overview_spring.is_settled())
            || (!self.overview_gesture_active && !self.overview_apps_spring.is_settled())
            || self.control_anim.is_some_and(|t| !t.is_finished())
            || self.menu_anim.is_some_and(|t| !t.is_finished())
            || self.calendar_anim.is_some_and(|t| !t.is_finished())
            || self.popover_pull.is_some_and(|p| !p.held)
            || self.dock_preview_anim.is_some_and(|t| !t.is_finished())
            || self.peek_tween.is_some_and(|t| !t.is_finished())
            || self.power_anim.is_some_and(|t| !t.is_finished())
            || self.call_anim.is_some_and(|t| !t.is_finished())
            || self.screenshot_anim.is_some_and(|t| !t.is_finished())
            || self.screenshot_flash_anim.is_some_and(|t| !t.is_finished())
            || self.accent_tween.is_some_and(|t| !t.is_finished())
            || self.finger_tween.is_some()
            || (self.locked && self.theme_animations && self.finger_light.is_active(std::time::Instant::now()))
            || self.finger_light.is_shown_for_adding()
            || self.pen_wave.moves(std::time::Instant::now())
            || self.rest.moves_picture()
            || self.hot_corner.is_animating(self.theme_animations)
            || (self.locked
                && self
                    .lock_screen
                    .as_ref()
                    .is_some_and(LockScreenLayer::has_active_animations))
            || self.call.as_ref().is_some_and(CallLayer::has_active_animations)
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
            || self.pen_cal.as_ref().is_some_and(|(_, c, _)| c.has_active_animations())
            || (self.is_radial_menu_open()
                && self
                    .radial_menu
                    .as_ref()
                    .is_some_and(favor_shell::radial_menu::RadialMenuLayer::has_active_animations))
            || (self.is_banner_showing()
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
        self.drag_ghost.as_ref().is_some_and(DragGhostLayer::needs_redraw)
            || self.tour.as_ref().is_some_and(TourLayer::needs_redraw)
            || self.one_hand_moves()
            || self.shot_card_needs_redraw()
            || self.clip_card_needs_redraw()
            || self.pen_card_needs_redraw()
            || self.record_panel_needs_redraw()
            || self.sound_sheet_needs_redraw()
            || self.hint_pending.is_some()
            || self.hint_layer().is_some_and(OsdLayer::needs_redraw)
            || self.top_bar.as_ref().is_some_and(TopBarLayer::needs_redraw)
            || self.desktop.as_ref().is_some_and(DesktopLayer::needs_redraw)
            || self.dock.as_ref().is_some_and(DockLayer::needs_redraw)
            || self.side_dock_layers().any(DockLayer::needs_redraw)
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
            || self.pen_cal.as_ref().is_some_and(|(_, c, _)| c.needs_redraw())
            || (self.is_radial_menu_open()
                && self
                    .radial_menu
                    .as_ref()
                    .is_some_and(favor_shell::radial_menu::RadialMenuLayer::needs_redraw))
            || (self.is_banner_showing()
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
            || self.call.as_ref().is_some_and(CallLayer::needs_redraw)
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
        for dock in self.all_docks_mut() {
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
        if let Some(rm) = self.radial_menu.as_mut() {
            changed |= rm.apply_theme(theme);
        }
        if let Some((_, cal, _)) = self.pen_cal.as_mut() {
            changed |= cal.apply_theme(theme);
        }
        if let Some(g) = self.drag_ghost.as_mut() {
            changed |= g.apply_theme(theme);
        }
        if let Some(t) = self.tour.as_mut() {
            changed |= t.apply_theme(theme);
        }
        if let Some((l, _)) = self.hint.as_mut() {
            changed |= l.apply_theme(theme);
        }
        if let Some(l) = self.clip_card_layer() {
            changed |= l.apply_theme(theme);
        }
        if let Some(l) = self.pen_card_layer() {
            changed |= l.apply_theme(theme);
        }
        if let Some(l) = self.record_panel_layer() {
            changed |= l.apply_theme(theme);
        }
        if let Some(l) = self.sound_sheet_layer() {
            changed |= l.apply_theme(theme);
        }
        if let Some(l) = self.shot_card_layer() {
            changed |= l.apply_theme(theme);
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
        if let Some(c) = self.call.as_mut() {
            changed |= c.apply_theme(theme);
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
        self.theme_text = settings.text_percent(settings.desktop.tablet_mode) as u16;
        let to = if settings.desktop.tablet_mode { 1.0 } else { 0.0 };
        if !self.accent_initialized || !settings.appearance.animations {
            self.finger = to;
            self.finger_tween = None;
        } else if self.theme_touch != settings.desktop.tablet_mode {
            self.finger_tween = Some(Tween::new(now, favor_ui::FINGER_GROWTH, f64::from(self.finger), f64::from(to), Easing::EaseInOutCubic));
        }
        self.theme_touch = settings.desktop.tablet_mode;
        self.theme_glass = favor_shell::panel_glass(settings);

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

        let spec = self.theme_now();
        self.apply_theme_to_all_layers(spec)
    }

    /// The colours and sizes as they are now.
    fn theme_now(&self) -> favor_shell::ShellTheme {
        favor_shell::ShellTheme {
            dark: self.theme_dark,
            accent_rgb: self.accent_current,
            animations: self.theme_animations,
            high_contrast: self.theme_high_contrast,
            text: self.theme_text,
            elements: (favor_shell::elements() * 100.0).round() as u16,
            touch: self.theme_touch,
            finger: (self.finger * 255.0).round() as u8,
            glass: self.theme_glass,
        }
    }

    /// Advances the 200 ms accent colour tween at `now` and pushes the interpolated colour to
    /// every shell layer through the single shared `apply_theme_to_all_layers` helper.
    pub fn tick_accent_transition(&mut self, now: Duration) -> bool {
        if self.accent_tween.is_none() && self.finger_tween.is_none() {
            return false;
        }
        let mut progressed = false;
        if let Some(mut tween) = self.accent_tween {
            progressed |= tween.advance(now);
            if tween.is_finished() {
                self.accent_current = self.accent_to;
                self.accent_from = self.accent_to;
                self.accent_tween = None;
                progressed = true;
            } else {
                let k = tween.value().clamp(0.0, 1.0) as f32;
                self.accent_current = favor_shell::lerp_rgb_u8(self.accent_from, self.accent_to, k);
                self.accent_tween = Some(tween);
            }
        }
        if let Some(mut tween) = self.finger_tween {
            progressed |= tween.advance(now);
            self.finger = tween.value() as f32;
            self.finger_tween = (!tween.is_finished()).then_some(tween);
        }
        let spec = self.theme_now();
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
    /// Sizes the desktop layer to all monitors and tells it where each one is.
    fn sync_desktop_geometry(&mut self, logical_w: u32, logical_h: u32, scale: f32) -> bool {
        let union = self.desktop_union();
        let main_off = self.desktop_main_offset();
        let others: Vec<favor_shell::desktop::RectF> = self
            .desktop_screens
            .iter()
            .skip(1)
            .map(|(_, r)| {
                favor_shell::desktop::RectF::new(
                    (r.loc.x - union.loc.x) as f32,
                    (r.loc.y - union.loc.y) as f32,
                    r.size.w as f32,
                    r.size.h as f32,
                )
            })
            .collect();
        let resized = self.desktop.as_mut().is_some_and(|desk| {
            let r = desk.resize(union.size.w.max(1) as u32, union.size.h.max(1) as u32, scale);
            desk.set_screens(
                favor_shell::desktop::RectF::new(main_off.x as f32, main_off.y as f32, logical_w as f32, logical_h as f32),
                others,
            );
            r
        });
        if let Some(backing) = self.desktop_backing.as_mut() {
            backing.set_logical_rect(Rectangle::new(Point::from((-main_off.x, -main_off.y)), union.size));
        }
        resized
    }

    /// The desktop layer's rectangle in global coordinates (all monitors together).
    pub fn desktop_union(&self) -> Rectangle<i32, Logical> {
        let mut it = self.desktop_screens.iter().map(|(_, r)| *r);
        let Some(first) = it.next() else {
            return self.last_output_geo;
        };
        it.fold(first, |a, r| a.merge(r))
    }

    /// Where the main monitor sits inside the desktop layer.
    pub fn desktop_main_offset(&self) -> Point<i32, Logical> {
        self.last_output_geo.loc - self.desktop_union().loc
    }

    /// Global position of `output`, when it is a known monitor.
    fn screen_loc(&self, output: &Output) -> Option<Point<i32, Logical>> {
        let name = output.name();
        self.desktop_screens.iter().find(|(n, _)| *n == name).map(|(_, r)| r.loc)
    }

    /// Global origin of the context menu's coordinates.
    pub fn menu_origin(&self) -> Point<i32, Logical> {
        self.menu_origin.unwrap_or(self.last_output_geo.loc)
    }

    /// Monitors that show the main one's picture get its panel, dock and menus too.
    pub fn set_mirror_outputs(&mut self, names: Vec<String>) {
        self.mirror_outputs = names;
    }

    pub fn is_panel_output(&self, output: &Output, primary_name: Option<&str>) -> bool {
        if !self.enabled {
            return false;
        }
        if self.mirror_outputs.iter().any(|n| *n == output.name()) {
            return true;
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
    pub(crate) fn dock_slide_offset(&self) -> Point<i32, Logical> {
        self.dock_slid_by(self.dock_gone().max(self.dock_under_sheet()))
    }

    /// The dock as it lies for a program carried to it: the sheet that comes back over it the
    /// moment the program is let go does not count.
    fn dock_slide_for_drop(&self) -> Point<i32, Logical> {
        self.dock_slid_by(self.dock_gone())
    }

    fn dock_gone(&self) -> f64 {
        self.fullscreen_peek.map_or(self.dock_hide_spring.value(), |p| 1.0 - p)
    }

    fn dock_slid_by(&self, t: f64) -> Point<i32, Logical> {
        self.dock.as_ref().map_or_else(Default::default, |dock| slide_of(dock, t))
    }

    /// The sheet of all programs takes the place of the dock: it goes down as the sheet comes up,
    /// and is back while a program is carried to it.
    fn dock_under_sheet(&self) -> f64 {
        let Some(ov) = self.overview.as_ref().filter(|_| self.is_sheet()) else { return 0.0 };
        crate::anim::smoothstep(0.12, 0.6, f64::from(self.overview_progress())) * f64::from(ov.sheet_shown())
    }

    /// The dock is out of sight or on its way there.
    pub(crate) fn dock_is_away(&self) -> bool {
        self.fullscreen_peek.map_or(self.dock_hidden_target, |p| p < 0.5)
    }

    fn dock_fully_hidden(&self) -> bool {
        self.fullscreen_peek.map_or(self.dock_hide_spring.value() >= 0.995 && self.dock_hidden_target, |p| p <= 0.004)
            || self.dock_under_sheet() >= 0.995
    }

    /// The panel to draw ahead in this frame.
    fn next_ahead(&mut self, now: Duration) -> Option<Ahead> {
        let next = [Ahead::Control, Ahead::Calendar, Ahead::Overview].into_iter().find(|a| self.ahead.0 & *a as u8 == 0)?;
        if !self.calm {
            self.ahead.1 = Some(now);
            return None;
        }
        if now.saturating_sub(*self.ahead.1.get_or_insert(now)) < AHEAD_AFTER {
            return None;
        }
        self.ahead = (self.ahead.0 | next as u8, Some(now));
        Some(next)
    }

    /// Prepares (and if dirty, renders) all built-in Slint layers BEFORE binding the compositor
    /// output framebuffer so EGL context switches never disturb an active backend bind.
    pub fn prepare_render<R: FavorRenderer>(
        &mut self,
        params: &ShellRenderParams<'_>,
        renderer: &mut R,
    ) -> bool
    where
        R::TextureId: Clone + Send + Texture + 'static,
    {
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
            return self.prepare_side_dock(params, renderer);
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
            &self.radial_backing,
            &self.drag_ghost_backing,
            &self.tour_backing,
            &self.banner_backing,
            &self.overview_backing,
            &self.switcher_backing,
            &self.lock_backing,
            &self.ambient_backing,
            &self.power_backing,
            &self.call_backing,
            &self.screenshot_backing,
        ]
        .iter()
        .any(|b| {
            b.as_ref()
                .is_some_and(|bk| !bk.matches_gles_context(renderer.as_gles_renderer_mut()))
        });
        let need_recreate =
            need_recreate || self.flying.as_ref().is_some_and(|(_, b)| !b.matches_gles_context(renderer.as_gles_renderer_mut()));
        if need_recreate {
            self.ahead = (0, None);
            self.top_bar = None;
            self.top_bar_backing = None;
            self.desktop = None;
            self.desktop_backing = None;
            self.dock = None;
            self.dock_backing = None;
            self.side_docks.clear();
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
            self.radial_menu = None;
            self.pen_cal = None;
            self.radial_backing = None;
            self.drag_ghost = None;
            self.drag_ghost_backing = None;
            self.flying = None;
            self.tour = None;
            self.tour_backing = None;
            self.tour_given = None;
            self.banner = None;
            self.banner_backing = None;
            self.overview = None;
            self.overview_backing = None;
            self.switcher = None;
            self.switcher_backing = None;
            self.lock_screen = None;
            self.lock_backing = None;
            self.ambient = None;
            self.ambient_backing = None;
            self.power_menu = None;
            self.power_backing = None;
            self.call = None;
            self.call_backing = None;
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

        if !self.accent_initialized {
            favor_shell::set_elements(settings.elements_scale());
            favor_shell::set_text(settings.text_scale());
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

        // Made anew (at the start, after the graphics were lost), the parts are as they were shown.
        let made_with = if self.dock.is_none() || self.control_center.is_none() {
            std::borrow::Cow::Owned(settings.as_shown())
        } else {
            std::borrow::Cow::Borrowed(settings)
        };

        // 3. Lazily initialize Dock.
        if self.dock.is_none() {
            just_created |= self.init_dock(
                output,
                logical_w,
                logical_h,
                scale,
                favor_root,
                &made_with,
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
            self.init_control_center(logical_w, logical_h, scale, &made_with, renderer);
        }
        if self.calendar.is_none() {
            self.init_calendar(logical_w, logical_h, scale, favor_root, settings, renderer);
        }
        if self.osd.is_none() {
            self.init_osd(logical_w, logical_h, scale, settings, renderer);
        }
        if self.radial_wanted && self.radial_menu.is_none() {
            self.init_radial_menu(scale, settings, renderer);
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
        let insets = dock_desktop_insets(&settings.dock_shown(), settings.desktop.tablet_mode);
        if let Some(desktop) = self.desktop.as_mut() {
            desktop.set_dock_insets(insets);
        }
        if let Some(cc) = self.control_center.as_mut() {
            cc.set_dock_insets(insets);
        }
        if let Some(cal) = self.calendar.as_mut() {
            cal.set_dock_insets(insets);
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
        let desktop_resized = self.sync_desktop_geometry(logical_w, logical_h, scale);
        let main_off = self.desktop_main_offset();
        let union = self.desktop_union();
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
        if self.call_wanted && self.call.is_none() {
            self.init_call(logical_w, logical_h, scale, settings, renderer);
        }
        let call_resized = self.call.as_mut().is_some_and(|c| c.resize(logical_w, logical_h, scale));
        let screenshot_resized = self.place_screenshot_ui();

        // Update Overview backdrop scrim buffer if output size or progress changed.
        if self.is_overview_visible() {
            let p = self.overview_progress();
            let ap = self.overview_apps_progress();
            let reveal_target = if self.overview.as_ref().is_some_and(OverviewLayer::drag_reveals_desktop) { 0.2 } else { 1.0 };
            self.overview_reveal += (reveal_target - self.overview_reveal) * 0.3;
            if (self.overview_reveal - reveal_target).abs() < 0.01 {
                self.overview_reveal = reveal_target;
            }
            let deep = if self.is_sheet() { 0.42 } else { 0.72 };
            let alpha = (deep * p * self.overview_reveal).clamp(0.0, 1.0);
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

        // The shell changing shape: capture its old look before anything draws the new one.
        if self.morph.as_ref().is_some_and(|m| m.started.is_none()) {
            self.capture_morph(renderer, f64::from(scale));
        }

        // Render TopBar if dirty.
        let top_rect = Rectangle::new((0, 0).into(), (logical_w as i32, bar_height()).into());
        if let (Some(bar), Some(backing)) = (self.top_bar.as_mut(), self.top_bar_backing.as_mut()) {
            backing.set_logical_rect(top_rect);
            render_layer_backing(bar, backing, renderer, top_resized, "TopBar");
        }
        // Top bar off: its state goes to the dock's status area; panels open above the dock.
        if let (Some(bar), Some(dock)) = (self.top_bar.as_ref(), self.dock.as_mut()) {
            dock.set_status_area(self.top_bar_off);
            let anchor = self.top_bar_off.then(|| dock.top_edge() - 10.0);
            // A bottom dock: each panel opens over its own button (indicators, clock).
            let boxes = if self.top_bar_off && dock.position() == favor_config::DockPosition::Bottom {
                dock.status_boxes()
            } else {
                Vec::new()
            };
            let centre = |i: usize| boxes.get(i).filter(|b| b.w > 1.0).map(|b| b.x + b.w / 2.0);
            if let Some(cc) = self.control_center.as_mut() {
                cc.set_anchor_x(centre(1));
            }
            if let Some(cal) = self.calendar.as_mut() {
                cal.set_anchor_x(centre(2));
            }
            if self.top_bar_off {
                dock.sync_status(bar, bar.tray_items());
            }
            if let Some(cc) = self.control_center.as_mut() {
                cc.set_bottom_anchor(anchor);
            }
            if let Some(cal) = self.calendar.as_mut() {
                cal.set_bottom_anchor(anchor);
            }
        }
        self.step_morph();

        // Render Desktop if dirty.
        let desk_rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());
        if let (Some(desk), Some(backing)) = (self.desktop.as_mut(), self.desktop_backing.as_mut())
        {
            backing.set_logical_rect(Rectangle::new(Point::from((-main_off.x, -main_off.y)), union.size));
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

        let ahead = self.next_ahead(now);

        // Render Overview if visible and dirty.
        if self.is_overview_visible() || ahead == Some(Ahead::Overview) {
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
            if cc.is_open() || ahead == Some(Ahead::Control) {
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
            if cal.is_open() || ahead == Some(Ahead::Calendar) {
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

        // Render circular tablet Radial Pie Menu if open.
        if let (Some(rm), Some(backing)) = (self.radial_menu.as_mut(), self.radial_backing.as_mut()) {
            if rm.is_visible() {
                backing.set_logical_rect(rectf_to_logical(rm.window_rect()));
                render_layer_backing(rm, backing, renderer, false, "RadialMenu");
            }
        }

        self.prepare_drag_ghost(scale, settings, renderer);
        self.prepare_flying(scale, settings, renderer);
        self.prepare_tour(scale, settings, renderer);
        self.prepare_shot_card((logical_w, logical_h, scale), settings, renderer);
        self.prepare_clip_card((logical_w, logical_h, scale), settings, renderer);
        self.prepare_pen_card((logical_w, logical_h, scale), settings, renderer);
        self.prepare_record_panel((logical_w, logical_h, scale), settings, now, renderer);
        self.prepare_sound_sheet((logical_w, logical_h, scale), settings, now, renderer);
        self.prepare_one_hand((logical_w, scale), settings, renderer);
        self.prepare_hint((logical_w, logical_h, scale), settings, renderer);

        // Render notification Banner stack if visible and dirty.
        if let (Some(bn), Some(backing)) = (self.banner.as_mut(), self.banner_backing.as_mut()) {
            if bn.is_showing() {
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

        self.prepare_ambient(logical_w, logical_h, scale, favor_root, favor_shell::ShellTheme::from_settings(settings), renderer);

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

        if let (Some(c), Some(backing)) = (self.call.as_mut().filter(|c| c.is_open()), self.call_backing.as_mut()) {
            let (x, y, w, h) = c.rect();
            backing.set_logical_rect(Rectangle::new((x, y).into(), (w as i32, h as i32).into()));
            render_layer_backing(c, backing, renderer, call_resized, "Call");
        }

        // Render Screenshot UI overlay if open/animating and dirty.
        if self.is_screenshot_ui_visible() {
            if let (Some(ss), Some(backing)) =
                (self.screenshot_ui.as_mut(), self.screenshot_backing.as_mut())
            {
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
        let rect = Rectangle::new((0, 0).into(), (logical_w as i32, bar_height()).into());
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
                    bar.set_notes(self.notify_history.items().iter());
                    bar.set_popover_states(self.is_control_center_open(), self.is_calendar_open());
                    bar.set_recording(self.recording_active_ui, self.recording_elapsed_ui);
                    bar.set_helper(&self.helper);
                    bar.set_player(self.player.as_ref());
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
                    bar.set_notes(self.notify_history.items().iter());
                bar.set_popover_states(self.is_control_center_open(), self.is_calendar_open());
                bar.set_recording(self.recording_active_ui, self.recording_elapsed_ui);
                    bar.set_helper(&self.helper);
                    bar.set_player(self.player.as_ref());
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
                    desk.set_dock_insets(dock_desktop_insets(&settings.dock_shown(), settings.desktop.tablet_mode));
                    desk.set_player(self.player.as_ref());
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
                desk.set_dock_insets(dock_desktop_insets(&settings.dock_shown(), settings.desktop.tablet_mode));
                desk.set_player(self.player.as_ref());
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
                    dock.set_player(self.player.as_ref());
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
                dock.set_player(self.player.as_ref());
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
                    cc.set_player(self.player.as_ref());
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
            cc.set_player(self.player.as_ref());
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
                    cal.set_player(self.player.as_ref());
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
            cal.set_player(self.player.as_ref());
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

    fn init_radial_menu<R: FavorRenderer>(
        &mut self,
        scale: f32,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let res = {
                let egl_ctx = gles.egl_context();
                let r = favor_shell::radial_menu::RadialMenuLayer::new_gl(
                    egl_ctx.display(),
                    egl_ctx,
                    scale,
                    settings,
                );
                let _ = unsafe { egl_ctx.make_current() };
                r
            };
            if let Ok(rm) = res {
                let rect = rectf_to_logical(rm.window_rect());
                self.radial_menu = Some(rm);
                self.radial_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                return;
            }
        }
        if let Ok(rm) = favor_shell::radial_menu::RadialMenuLayer::new_software(scale, settings) {
            let phys = rm.physical_size();
            let rect = rectf_to_logical(rm.window_rect());
            self.radial_menu = Some(rm);
            self.radial_backing = Some(LayerBacking::new_software(phys, rect));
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
                    bn.set_note_rules(&settings.notifications, self.notes_without_rules());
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
            bn.set_note_rules(&settings.notifications, self.notes_without_rules());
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
                ls.set_player(self.player.as_ref());
                ls.set_reader_on(self.lock_reader_on);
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
            ls.set_player(self.player.as_ref());
            ls.set_reader_on(self.lock_reader_on);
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

    fn init_call<R: FavorRenderer>(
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
                let r = CallLayer::new_gl(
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
            if let Ok(c) = res {
                self.call = Some(c);
                self.call_backing = Some(LayerBacking::new_gles(ctx_id, rect));
                return;
            }
        }
        if let Ok(c) = CallLayer::new_software(output_w, output_h, scale, settings) {
            let phys = c.physical_size();
            self.call = Some(c);
            self.call_backing = Some(LayerBacking::new_software(phys, rect));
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
                            win.minimized.then_some(win.id),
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
                            win.minimized.then_some(win.id),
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
                                win.minimized.then_some(win.id),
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
                    win.minimized.then_some(win.id),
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

    /// A call, over everything but the power menu.
    pub fn render_call_element<R>(&self, output: &Output, primary_name: Option<&str>, renderer: &mut R) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_panel_output(output, primary_name) || !self.is_call_visible() {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.call_backing.as_ref()?.render_element(renderer, scale, Point::from((0, 0)))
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
        if self.installer_mode || !self.is_screenshot_ui_visible() {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        let here = match self.screenshot_target_output.as_deref() {
            Some(name) => output.name() == name,
            None => self.is_panel_output(output, primary_name),
        };
        if !here {
            // The other monitors are dimmed: a click there moves the overlay to them.
            let progress = self.screenshot_anim.map_or(1.0, |t| t.value()).clamp(0.0, 1.0) as f32;
            let size = output.current_mode().map(|m| {
                output.current_transform().transform_size(m.size).to_f64().to_logical(scale).to_i32_ceil::<i32>()
            })?;
            let buf = SolidColorBuffer::new(size, [0.0, 0.0, 0.0, 0.55 * progress]);
            return Some(OutputRenderElements::Solid(SolidColorRenderElement::from_buffer(
                &buf,
                Point::<i32, Physical>::from((0, 0)),
                scale,
                1.0,
                Kind::Unspecified,
            )));
        }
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
        if self.installer_mode || !(self.is_context_menu_open() || self.menu_closing) {
            return None;
        }
        let here = if self.is_panel_output(output, primary_name) {
            self.last_output_geo.loc
        } else {
            self.screen_loc(output)?
        };
        if here != self.menu_origin() {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        let (zoom, alpha, offset) = self.menu_pose();
        self.menu_backing.as_ref()?.render_element_transformed(renderer, scale, offset, zoom, alpha)
    }

    /// How large the menu is now, how much of it is seen and how far it is from its place.
    fn menu_pose(&self) -> (f64, f32, Point<i32, Logical>) {
        let p = self.menu_anim.map_or(1.0, |t| t.value().clamp(0.0, 1.0));
        match self.context_menu.as_ref().filter(|_| self.theme_touch) {
            // It grows out of the point the finger held; the picture shrinks to the middle of its top.
            Some(menu) => {
                let (zoom, alpha) = popup_pose(p, self.menu_closing);
                let (r, (x, y)) = (menu.window_rect(), menu.grows_from());
                let by = |d: f32| (f64::from(d) * (1.0 - zoom)).round() as i32;
                (zoom, alpha, Point::from((by(x - r.x - r.w / 2.0), by(y - r.y))))
            }
            None => (POPOVER_START_SCALE + (1.0 - POPOVER_START_SCALE) * p, p as f32, Point::from((0, 0))),
        }
    }

    /// The glass of the open menu and its submenu on this screen, with the radius of the corners
    /// and how much is seen.
    pub fn menu_glass(&self) -> Vec<(u64, Rectangle<f64, Logical>, f32, f32)> {
        let Some(menu) = self.context_menu.as_ref() else { return Vec::new() };
        let (zoom, alpha, by) = self.menu_pose();
        let radius = if self.theme_touch { 20.0 } else { 14.0 } * favor_shell::elements() * zoom as f32;
        let whole = menu.window_rect();
        let place = |r: RectF| zoomed(r, whole, zoom, by.to_f64());
        let mut out = vec![(u64::MAX - 30, place(menu.menu_rect()), radius, alpha)];
        out.extend(menu.submenu_rect().map(|r| (u64::MAX - 31, place(r), radius, alpha)));
        out
    }

    /// The same of the banners.
    pub fn banner_glass(&self) -> Vec<(u64, Rectangle<f64, Logical>, f32, f32)> {
        let cards = self.banner.as_ref().map(BannerLayer::glass).unwrap_or_default();
        cards.into_iter().zip(0..).map(|((r, radius, shown), i)| (u64::MAX - 40 - i, glass_area(r), radius, shown)).collect()
    }

    /// Of the level of the brightness and the volume, or of the languages of the keyboard.
    pub fn osd_glass(&self) -> Option<(u64, Rectangle<f64, Logical>, f32, f32)> {
        let osd = self.osd.as_ref()?;
        let pill = osd.pill_glass().map(|(r, radius, shown)| (u64::MAX - 32, glass_area(r), radius, shown));
        pill.or_else(|| Some((u64::MAX - 21, glass_area(osd.volume_glass()?), 30.0, 1.0)))
    }

    /// Of the words at the bottom.
    pub fn hint_glass(&self) -> Option<(u64, Rectangle<f64, Logical>, f32, f32)> {
        let (r, radius, shown) = self.hint_layer()?.pill_glass()?;
        Some((u64::MAX - 35, glass_area(r), radius, shown))
    }

    /// Of the switcher of windows (Alt+Tab).
    pub fn switcher_glass(&self) -> Option<(u64, Rectangle<f64, Logical>, f32, f32)> {
        let sw = self.switcher.as_ref()?;
        Some((u64::MAX - 33, glass_area(sw.card_rect()), 26.0 * favor_shell::elements(), 1.0))
    }

    /// Of the pictures of windows over the dock.
    pub fn dock_preview_glass(&self) -> Option<(u64, Rectangle<f64, Logical>, f32, f32)> {
        let dp = self.dock_preview.as_ref()?;
        let (zoom, p) = self.dock_preview_pose();
        let area = zoomed(dp.panel_rect(), dp.window_rect(), zoom, Point::from((0.0, 0.0)));
        Some((u64::MAX - 34, area, 18.0 * favor_shell::elements() * zoom as f32, p))
    }

    fn dock_preview_pose(&self) -> (f64, f32) {
        let p = self.dock_preview_anim.map_or(1.0, |t| t.value().clamp(0.0, 1.0));
        (POPOVER_START_SCALE + (1.0 - POPOVER_START_SCALE) * p, p as f32)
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
        let pose = self.popover_pose(true);
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.control_backing
            .as_ref()?
            .render_element_transformed(renderer, scale, Point::from((0, pose.dy.round() as i32)), pose.zoom, pose.alpha)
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
        let pose = self.popover_pose(false);
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.calendar_backing
            .as_ref()?
            .render_element_transformed(renderer, scale, Point::from((0, pose.dy.round() as i32)), pose.zoom, pose.alpha)
    }

    /// Over a fullscreen window the bar and the dock are drawn and take touches.
    pub fn is_peeking(&self, output: &Output, primary_name: Option<&str>) -> bool {
        self.fullscreen_peek.is_some_and(|p| p > 0.004) && self.is_panel_output(output, primary_name)
    }

    pub(crate) fn set_fullscreen_peek(&mut self, p: Option<f64>) -> bool {
        std::mem::replace(&mut self.fullscreen_peek, p).is_some() != p.is_some()
    }

    /// Lower edge of quick settings or of the notifications at their place.
    pub fn popover_bottom(&self, control: bool) -> f64 {
        let r = if control {
            self.control_center.as_ref().map(ControlCenterLayer::panel_rect)
        } else {
            self.calendar.as_ref().map(CalendarLayer::panel_rect)
        };
        r.map_or(400.0, |r| f64::from(r.y + r.h)).max(120.0)
    }

    fn popover_pose(&self, control: bool) -> PopoverPose {
        if let Some(p) = self.popover_pull.filter(|p| p.control == control) {
            return pulled_pose(p.at.value(), self.popover_bottom(control));
        }
        let anim = if control { self.control_anim } else { self.calendar_anim };
        let p = anim.map_or(1.0, |t| t.value().clamp(0.0, 1.0));
        PopoverPose { dy: 0.0, zoom: POPOVER_START_SCALE + (1.0 - POPOVER_START_SCALE) * p, alpha: p as f32 }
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
        let place = |win: RectF, panel: RectF, pose: PopoverPose| -> Rectangle<f64, Logical> {
            let zoom = pose.zoom;
            let cx = f64::from(win.x) + f64::from(win.w) / 2.0;
            let top = f64::from(win.y);
            Rectangle::new(
                Point::from((cx + (f64::from(panel.x) - cx) * zoom, top + (f64::from(panel.y) - top) * zoom + pose.dy.round())),
                Size::from((f64::from(panel.w) * zoom, f64::from(panel.h) * zoom)),
            )
        };
        if self.is_control_center_visible() {
            if let Some(cc) = self.control_center.as_ref() {
                let pose = self.popover_pose(true);
                out.push((u64::MAX - 1, place(cc.window_rect(), cc.panel_rect(), pose), pose.alpha));
            }
        }
        if let Some((r, shown)) = self.sheet_rect_now().zip(self.overview.as_ref().map(OverviewLayer::sheet_shown)) {
            // It goes on below the edge of the screen, where its lower corners are.
            let area = Rectangle::new(
                Point::from((f64::from(r.x), f64::from(r.y))),
                Size::from((f64::from(r.w), f64::from(r.h) + 40.0)),
            );
            out.push((SHEET_GLASS, area, shown));
        }
        if self.is_calendar_visible() {
            if let Some(cal) = self.calendar.as_ref() {
                let pose = self.popover_pose(false);
                out.push((u64::MAX - 2, place(cal.window_rect(), cal.panel_rect(), pose), pose.alpha));
            }
        }
        out
    }

    /// Top bar glass rectangle (output-local logical) for the frosted underlay.
    pub fn top_bar_glass_rect(&self, output: &Output, primary_name: Option<&str>) -> Option<Rectangle<f64, Logical>> {
        if self.installer_mode || self.top_bar_off || !self.is_panel_output(output, primary_name) {
            return None;
        }
        let r = self.top_bar_backing.as_ref()?.logical_rect();
        let (dy, _) = self.bar_arrive_now();
        Some(Rectangle::new(Point::from((f64::from(r.loc.x), f64::from(r.loc.y) - f64::from(dy))), r.size.to_f64()))
    }

    /// Dock glass rectangle (output-local logical, following its slide) for the frosted underlay.
    pub fn dock_glass_rect(&self, output: &Output, primary_name: Option<&str>) -> Option<Rectangle<f64, Logical>> {
        if !self.is_panel_output(output, primary_name) {
            return self.side_dock_glass(output);
        }
        if self.installer_mode || self.dock_fully_hidden() {
            return None;
        }
        let dock = self.dock.as_ref()?;
        let mut r = dock.glass_rect();
        // Changing form: the frost follows the glass between its old and new shape.
        if let Some(m) = self.morph.as_ref().filter(|m| m.old.shape && m.started.is_some()) {
            r = m.glass(m.progress(Instant::now()), r, if dock.panel() { 0.0 } else { 22.0 }).0;
        }
        let slide = self.dock_slide_offset();
        Some(Rectangle::new(
            Point::from((f64::from(r.x) + f64::from(slide.x), f64::from(r.y) + f64::from(slide.y))),
            Size::from((f64::from(r.w), f64::from(r.h))),
        ))
    }

    /// Creates, updates and draws the pen calibration on its screen; drops it once it faded out.
    fn prepare_pen_calibration<R: FavorRenderer>(
        &mut self,
        output: &Output,
        session: Option<&mut crate::pen_calibration::PenCalibration>,
        settings: &favor_config::Settings,
        renderer: &mut R,
    ) {
        use favor_shell::pen_calibration::PenCalibrationLayer;
        if self.pen_cal.as_ref().is_some_and(|(_, c, _)| c.is_finished()) {
            self.pen_cal = None;
        }
        if let Some(s) = session.filter(|s| s.output == output.name()) {
            let fresh = self.pen_cal.as_ref().is_some_and(|(o, c, b)| {
                *o == s.output && c.is_open() && b.matches_gles_context(renderer.as_gles_renderer_mut())
            });
            if !fresh {
                let (w, h) = (s.geo.size.w as f32, s.geo.size.h as f32);
                let scale = output.current_scale().fractional_scale() as f32;
                let rect = Rectangle::new((0, 0).into(), s.geo.size);
                let gl = renderer.as_gles_renderer_mut().and_then(|gles| {
                    let ctx = gles.context_id();
                    let egl = gles.egl_context();
                    let layer = PenCalibrationLayer::new_gl(egl.display(), egl, w, h, scale, settings);
                    // SAFETY: back to Smithay's EGL context on the main thread after Slint init.
                    let _ = unsafe { egl.make_current() };
                    layer.ok().map(|l| (l, LayerBacking::new_gles(ctx, rect)))
                });
                let made = gl.or_else(|| {
                    let l = PenCalibrationLayer::new_software(w, h, scale, settings).ok()?;
                    let phys = l.physical_size();
                    Some((l, LayerBacking::new_software(phys, rect)))
                });
                self.pen_cal = made.map(|(l, b)| (s.output.clone(), l, b));
                s.changed = true;
            }
            if let (true, Some((_, layer, _))) = (std::mem::take(&mut s.changed), self.pen_cal.as_mut()) {
                if s.result.is_some() {
                    layer.check();
                } else {
                    layer.ask(s.step(), s.hint as i32);
                }
            }
        }
        if let Some((o, layer, backing)) = self.pen_cal.as_mut() {
            if *o == output.name() {
                render_layer_backing(layer, backing, renderer, false, "PenCalibration");
            }
        }
    }

    pub fn render_pen_calibration_element<R>(
        &self,
        output: &Output,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let (_, _, backing) = self.pen_cal.as_ref().filter(|(o, _, _)| *o == output.name())?;
        backing.render_element(renderer, Scale::from(output.current_scale().fractional_scale()), Point::from((0, 0)))
    }

    pub(crate) fn close_pen_calibration(&mut self) {
        if let Some((_, c, _)) = self.pen_cal.as_mut() {
            c.close();
        }
    }

    pub(crate) fn calibration_pen(&mut self, at: Point<f64, Logical>, draw: bool, new_stroke: bool) {
        if let Some((_, c, _)) = self.pen_cal.as_mut() {
            c.pen(at.x as f32, at.y as f32, draw, new_stroke);
        }
    }

    pub(crate) fn calibration_pen_out(&self) {
        if let Some((_, c, _)) = self.pen_cal.as_ref() {
            c.hide_pen();
        }
    }

    pub(crate) fn calibration_pressed(&self, pressed: bool) {
        if let Some((_, c, _)) = self.pen_cal.as_ref() {
            c.set_pressed(pressed);
        }
    }

    pub(crate) fn calibration_hover(&self, at: Point<f64, Logical>) {
        if let Some((_, c, _)) = self.pen_cal.as_ref() {
            c.set_hover(at.x as f32, at.y as f32);
        }
    }

    pub(crate) fn calibration_button_at(&self, at: Point<f64, Logical>) -> Option<favor_shell::pen_calibration::Button> {
        self.pen_cal.as_ref()?.1.button_at(at.x as f32, at.y as f32)
    }

    /// Produces the render element for the circular graphics-tablet Radial Pie Menu.
    pub fn render_radial_menu_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_radial_menu_open() {
            return None;
        }
        let here = match self.radial_output.as_deref() {
            Some(name) => output.name() == name,
            None => self.is_panel_output(output, primary_name),
        };
        if !here {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.radial_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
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
        let here = match self.osd_output.as_deref() {
            Some(name) => output.name() == name,
            None => self.is_panel_output(output, primary_name),
        };
        if !here || !self.is_osd_visible() {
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
            || !self.is_banner_showing()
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
        if self.installer_mode || self.top_bar_off || !self.is_panel_output(output, primary_name) {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        let (dy, alpha) = self.bar_arrive_now();
        self.top_bar_backing
            .as_ref()?
            .render_element_transformed(renderer, scale, Point::from((0, -(dy.round() as i32))), 1.0, alpha)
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
        if !self.is_panel_output(output, primary_name) {
            return self.render_side_dock(output, renderer);
        }
        if self.installer_mode
            || self.dock_fully_hidden()
        {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        let slide = self.dock_slide_offset();
        // Its glass changing form: the real dock comes in at the end.
        let alpha = self
            .morph
            .as_ref()
            .filter(|m| m.started.is_some())
            .map_or(1.0, |m| m.dock_alpha(m.progress(Instant::now())));
        self.dock_backing
            .as_ref()?
            .render_element_transformed(renderer, scale, slide, 1.0, alpha)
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
        let (zoom, p) = self.dock_preview_pose();
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.dock_preview_backing
            .as_ref()?
            .render_element_transformed(renderer, scale, Point::from((0, 0)), zoom, p)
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
        if self.installer_mode {
            return None;
        }
        // The layer is placed for the main monitor; others see their part of it.
        let offset = if self.is_panel_output(output, primary_name) {
            Point::from((0, 0))
        } else {
            self.last_output_geo.loc - self.screen_loc(output)?
        };
        let scale = Scale::from(output.current_scale().fractional_scale());
        // Between the cards of tablet mode only the wallpaper is seen.
        let seen = if self.is_overview_visible() && self.overview_is_row() { 1.0 - self.overview_progress() } else { 1.0 };
        if seen < 0.004 {
            return None;
        }
        self.desktop_backing.as_ref()?.render_element_transformed(renderer, scale, offset, 1.0, seen)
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
        let off = self.desktop_main_offset();
        let (x, y) = (x - off.x, y - off.y);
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

impl ShellLayerRenderable for favor_shell::pen_calibration::PenCalibrationLayer {
    fn force_redraw(&self) {
        Self::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        Self::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        Self::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        Self::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for favor_shell::radial_menu::RadialMenuLayer {
    fn force_redraw(&self) {
        favor_shell::radial_menu::RadialMenuLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        favor_shell::radial_menu::RadialMenuLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        favor_shell::radial_menu::RadialMenuLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        favor_shell::radial_menu::RadialMenuLayer::render_software_if_needed(self)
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

impl ShellLayerRenderable for AmbientLayer {
    fn force_redraw(&self) {
        AmbientLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        AmbientLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        AmbientLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        AmbientLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for favor_shell::one_hand::OneHandLayer {
    fn force_redraw(&self) {
        Self::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        Self::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        Self::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        Self::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for TourLayer {
    fn force_redraw(&self) {
        TourLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        TourLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        TourLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        TourLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for favor_shell::shot_card::ShotCardLayer {
    fn force_redraw(&self) {
        favor_shell::shot_card::ShotCardLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        favor_shell::shot_card::ShotCardLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        favor_shell::shot_card::ShotCardLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        favor_shell::shot_card::ShotCardLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for favor_shell::clip_card::ClipCardLayer {
    fn force_redraw(&self) {
        favor_shell::clip_card::ClipCardLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        favor_shell::clip_card::ClipCardLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        favor_shell::clip_card::ClipCardLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        favor_shell::clip_card::ClipCardLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for favor_shell::pen_card::PenCardLayer {
    fn force_redraw(&self) {
        favor_shell::pen_card::PenCardLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        favor_shell::pen_card::PenCardLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        favor_shell::pen_card::PenCardLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        favor_shell::pen_card::PenCardLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for favor_shell::record_panel::RecordPanelLayer {
    fn force_redraw(&self) {
        favor_shell::record_panel::RecordPanelLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        favor_shell::record_panel::RecordPanelLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        favor_shell::record_panel::RecordPanelLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        favor_shell::record_panel::RecordPanelLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for favor_shell::sound_sheet::SoundSheetLayer {
    fn force_redraw(&self) {
        favor_shell::sound_sheet::SoundSheetLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        favor_shell::sound_sheet::SoundSheetLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        favor_shell::sound_sheet::SoundSheetLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        favor_shell::sound_sheet::SoundSheetLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for DragGhostLayer {
    fn force_redraw(&self) {
        DragGhostLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        DragGhostLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        DragGhostLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        DragGhostLayer::render_software_if_needed(self)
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

impl ShellLayerRenderable for CallLayer {
    fn force_redraw(&self) {
        CallLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&mut self) -> Result<Option<u64>, String> {
        CallLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        CallLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        CallLayer::render_software_if_needed(self)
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

fn glass_area(r: RectF) -> Rectangle<f64, Logical> {
    Rectangle::new(Point::from((f64::from(r.x), f64::from(r.y))), Size::from((f64::from(r.w), f64::from(r.h))))
}

/// A part `r` of the layer `whole` when the layer is drawn smaller around the middle of its top.
fn zoomed(r: RectF, whole: RectF, zoom: f64, by: Point<f64, Logical>) -> Rectangle<f64, Logical> {
    let (r, whole) = (glass_area(r), glass_area(whole));
    let from = Point::<f64, Logical>::from((whole.loc.x + whole.size.w / 2.0, whole.loc.y));
    Rectangle::new((r.loc - from).upscale(zoom) + from + by, r.size.upscale(zoom))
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

/// Captures `backing` as it was drawn at `rect` (output-local logical) into its own texture.
fn snap_layer<R>(
    renderer: &mut R,
    backing: &mut LayerBacking,
    rect: favor_shell::desktop::RectF,
    sc: Scale<f64>,
) -> Option<crate::shell_morph::Snap>
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    let r = Rectangle::<i32, Logical>::new(
        Point::from((rect.x.round() as i32, rect.y.round() as i32)),
        Size::from(((rect.w.round() as i32).max(1), (rect.h.round() as i32).max(1))),
    );
    let saved = backing.logical_rect();
    backing.set_logical_rect(r);
    let elem = backing.render_element(renderer, sc, Point::from((-r.loc.x, -r.loc.y)));
    backing.set_logical_rect(saved);
    let elem = elem?;
    let phys = r.size.to_physical_precise_round(sc);
    let snap = renderer.render_offscreen_snapshot(phys, sc, &[elem])?;
    Some(crate::shell_morph::Snap {
        backing: snap,
        phys,
        rect: favor_shell::desktop::RectF::new(r.loc.x as f32, r.loc.y as f32, r.size.w as f32, r.size.h as f32),
    })
}

fn rect_i32_to_f(r: Rectangle<i32, Logical>) -> favor_shell::desktop::RectF {
    favor_shell::desktop::RectF::new(r.loc.x as f32, r.loc.y as f32, r.size.w as f32, r.size.h as f32)
}

/// How far a dock went behind its edge (`t`: 0 = in its place, 1 = out of sight).
fn slide_of(dock: &DockLayer, t: f64) -> Point<i32, Logical> {
    let t = t.clamp(0.0, 1.0);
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

/// Converts a `DockLayer`'s snapped `window_rect` into an integer logical rectangle.
fn dock_logical_rect(dock: &DockLayer) -> Rectangle<i32, Logical> {
    let wr = dock.window_rect();
    Rectangle::new(
        Point::from((wr.x.round() as i32, wr.y.round() as i32)),
        Size::from((wr.w.ceil().max(1.0) as i32, wr.h.ceil().max(1.0) as i32)),
    )
}

/// Height windows leave for the top bar (none when it is off).
pub fn top_panel_height(settings: &favor_config::Settings) -> i32 {
    if settings.dock.top_bar {
        (BUILTIN_TOP_BAR_HEIGHT as f32 * settings.elements_scale()).round() as i32
    } else {
        0
    }
}

/// Computes `(bottom, left, right)` exclusive insets for desktop icon layout based on `Settings.dock`.
fn dock_desktop_insets(dock: &favor_config::Dock, tablet: bool) -> (f32, f32, f32) {
    let mut dock = dock.clone();
    if tablet {
        // It goes away in programs, but on the desktop it is always there.
        dock.visibility = favor_config::DockVisibility::Always;
    }
    let thick = favor_shell::dock::dock_exclusive_for(&dock) as f32;
    if thick <= 0.0 {
        return (0.0, 0.0, 0.0);
    }
    match dock.position {
        DockPosition::Bottom => (thick, 0.0, 0.0),
        DockPosition::Left => (0.0, thick, 0.0),
        DockPosition::Right => (0.0, 0.0, thick),
    }
}

/// Returns the `ExclusiveZoneSpec` reserved by the dock for window snapping/maximization, if any.
pub fn dock_exclusive_zone_spec(dock: &favor_config::Dock) -> Option<ExclusiveZoneSpec> {
    let thick = favor_shell::dock::dock_exclusive_for(dock);
    if thick <= 0 {
        return None;
    }
    let edge = match dock.position {
        DockPosition::Bottom => ExclusiveEdge::Bottom,
        DockPosition::Left => ExclusiveEdge::Left,
        DockPosition::Right => ExclusiveEdge::Right,
    };
    Some(ExclusiveZoneSpec::new(edge, thick, 0))
}

/// `/run/favor-screen-lock`: `1` while the screen is locked. The password vault locks with it.
fn tell_screen_lock(locked: bool) {
    // SAFETY: always safe. Only the desktop of the system, not a test in somebody's folder.
    if unsafe { libc::geteuid() } == 0 && !cfg!(test) {
        let _ = std::fs::write("/run/favor-screen-lock", if locked { "1" } else { "0" });
    }
}

/// Non-blocking inotify watcher for `C:\Users\<user>\Desktop` and the all-users
/// `C:\Users\Public\Desktop`: file additions/removals/renames.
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
        if let Some(public) = favor_shell::desktop::public_desktop_dir(desktop_dir) {
            let _ = inotify::add_watch(&fd, &public, flags);
        }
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

/// Remembers apps that sent notifications (`~/.local/state/favor/notification-apps`, `name<TAB>desktop file`
/// per line) so Settings → Notifications can list them.
fn record_notification_app(note: &NotifyNote) {
    let (app, desktop) = (note.app.trim(), note.desktop.trim());
    if app.is_empty() || app.contains(['\n', '\t']) {
        return;
    }
    let Some(home) = std::env::var_os("HOME") else { return };
    let dir = std::path::PathBuf::from(home).join(".local/state/favor");
    let path = dir.join("notification-apps");
    let known = std::fs::read_to_string(&path).unwrap_or_default();
    let name = |l: &str| l.split('\t').next() == Some(app);
    if known.lines().any(|l| name(l) && (desktop.is_empty() || l.ends_with(&format!("\t{desktop}")))) {
        return;
    }
    let mut next: String = known.lines().filter(|l| !name(l)).map(|l| format!("{l}\n")).collect();
    next.push_str(app);
    if !desktop.is_empty() && !desktop.contains(['\n', '\t']) {
        next.push('\t');
        next.push_str(desktop);
    }
    next.push('\n');
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&path, next);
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
        let settings = self.wm.settings.as_shown();
        favor_shell::set_elements(settings.elements_scale());
        favor_shell::set_text(settings.text_scale());

        let mut bar = TopBarLayer::new_software(logical_w, scale)?;
        bar.apply_settings(&settings);
        let bar_phys = bar.physical_size();
        let bar_rect = Rectangle::new((0, 0).into(), (logical_w as i32, bar_height()).into());

        let mut desk = DesktopLayer::new_software(logical_w, logical_h, scale, &root, &settings)?;
        desk.set_dock_insets(dock_desktop_insets(&settings.dock, settings.desktop.tablet_mode));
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
        ls.set_player(self.builtin_shell.player.as_ref());
        ls.set_reader_on(self.builtin_shell.lock_reader_on);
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
        // Background services: automatic updates, file-system health (once per session).
        self.ensure_background_services();

        self.ensure_lock_auth_ping();
        self.builtin_shell.top_bar_off = !self.wm.settings.dock.top_bar;
        self.wm.top_panel_height = top_panel_height(&self.wm.settings);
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
        self.follow_calls();
        self.follow_nfc();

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

        // Background services: automatic updates, file-system health (once per session).
        self.ensure_background_services();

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
            let dark = state.idle.is_screen_off();
            if let Some(ls) = state.builtin_shell.lock_screen.as_mut() {
                ls.set_dark(dark);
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

    /// The camera of the lock screen works only while the screens are lit.
    pub(crate) fn lock_is_lit(&mut self, lit: bool) {
        let now: Duration = self.clock.now().into();
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            ls.set_lit(lit, now);
            self.sync_shell_slint_timer();
        }
    }

    /// This desktop is on the screen, so its lock screen may use the fingerprint reader. Never
    /// for a desktop without a screen of its own (remote, in a window, in tests).
    pub fn let_lock_use_reader(&mut self, on: bool) {
        let on = on && !crate::remote::is_remote_greeter() && !self.builtin_shell.is_installer_mode();
        self.builtin_shell.lock_reader_on = on;
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            ls.set_reader_on(on);
        }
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

    /// Starts the automatic update service (hourly check, optional auto-download) and the
    /// file-system health watcher, unless they run already: shell start, service restart and
    /// every lock call this, and each spawn used to add another thread and event source.
    fn ensure_background_services(&mut self) {
        if self.builtin_shell.is_installer_mode() {
            return;
        }
        if self.builtin_shell.auto_update.is_none() {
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
        // The log of the kernel is about the disks of the computer the tests run on.
        if self.builtin_shell.fs_health.is_none() && self.socket_name != crate::state::HEADLESS {
            let (fs_handle, fs_rx) = crate::fs_health::FsHealthHandle::spawn();
            self.builtin_shell.fs_health = Some(fs_handle);
            if let Err(err) = self.handle.insert_source(fs_rx, |evt, _, state| {
                if let smithay::reexports::calloop::channel::Event::Msg(p) = evt {
                    state.handle_fs_problem(p);
                }
            }) {
                warn!(%err, "Failed to register fs-health channel source");
            }
        }
    }

    /// Activates the built-in LockScreen above everything, revoking client grabs/focus and
    /// transitioning the live wallpaper to its blurred/dimmed `lock` variant.
    pub fn lock_builtin_session(&mut self) {
        self.end_link_input();
        if self.builtin_shell.is_installer_mode() {
            return;
        }
        if !self.builtin_shell.is_enabled() {
            crate::ipc::broadcast_event(self, "lock");
            return;
        }
        let was_locked = self.builtin_shell.locked;
        info!("lock: begin");
        // Background services: automatic updates, file-system health (once per session).
        self.ensure_background_services();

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
        self.builtin_shell.tell_services(|c| c.locked(true));
        self.sync_lock_notes();
        self.sync_screen_keyboard();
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
            tell_screen_lock(true);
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
        tell_screen_lock(false);
        self.builtin_shell.tell_services(|c| c.locked(false));
        self.sync_lock_notes();
        self.sync_screen_keyboard();
        let start = std::time::Instant::now();
        self.builtin_shell.lock_fx = self.wm.animations_enabled().then_some((start, false));
        let by_finger = self.builtin_shell.lock_screen.as_mut().is_some_and(LockScreenLayer::take_by_finger);
        // Without a graphics card the screen fades as it does after a password.
        if by_finger && self.wm.animations_enabled() && matches!(self.builtin_shell.lock_backing, Some(LayerBacking::Gles { .. })) {
            self.builtin_shell.finger_light.sweep(start);
        } else {
            self.builtin_shell.finger_light.stop();
        }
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
        let lockdown = self.builtin_shell.lock_screen.as_ref().is_some_and(|ls| ls.needs_password() && !ls.is_locked_down());
        if let Some(pm) = self.builtin_shell.power_menu.as_mut() {
            pm.open(&user_name, from_lock, lockdown);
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

    /// Idle sleep (Settings → Power): the same as «Sleep» in the power menu.
    pub fn auto_suspend(&mut self) {
        if self.builtin_shell.is_installer_mode() || self.calls.going() {
            return;
        }
        self.handle_power_action(PowerAction::Sleep);
    }

    pub(crate) fn handle_power_action(&mut self, action: PowerAction) {
        if let Some(mut hook) = self.builtin_shell.power_action_hook.take() {
            hook(action);
            self.builtin_shell.power_action_hook = Some(hook);
            match action {
                PowerAction::Cancel => self.close_power_menu(),
                PowerAction::Lock | PowerAction::Lockdown | PowerAction::Sleep | PowerAction::Hibernate => {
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
            PowerAction::Lockdown => {
                self.close_power_menu();
                self.lock_builtin_session();
                if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
                    ls.lock_down();
                }
                self.sync_lock_notes();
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
                if self.pocket_asked_to_sleep() {
                    return;
                }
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
        for dock in self.builtin_shell.all_docks_mut() {
            dock.sync_windows(&summaries, now);
        }
        self.mark_dirty();
    }

    /// Another version of a pinned program was chosen: its icon keeps the place in the dock.
    fn follow_program_versions(&mut self) {
        let moved = self.builtin_shell.dock().map(|d| d.moved_pins()).unwrap_or_default();
        if moved.is_empty() {
            return;
        }
        let pins = &mut self.wm.settings.dock.pinned;
        for (old, new) in &moved {
            let there = pins.iter().any(|p| p.eq_ignore_ascii_case(new));
            pins.retain(|p| !(there && p.eq_ignore_ascii_case(old)));
            for p in pins.iter_mut().filter(|p| p.eq_ignore_ascii_case(old)) {
                *p = new.clone();
            }
        }
        if let Err(err) = self.wm.save_settings() {
            warn!(%err, "Failed to save dock pinned apps to favor.toml");
        }
        self.on_shell_settings_changed();
    }

    /// The screen is seen again: what it shows is read anew.
    pub(crate) fn sys_poll_now(&mut self) {
        if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
            worker.send(SysCommand::RefreshPeriodic);
        }
        self.schedule_sys_poll_timer();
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
        } else if crate::watchdog::SCREEN_DARK.load(std::sync::atomic::Ordering::Relaxed) {
            SYS_POLL_DARK_INTERVAL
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
            state.follow_program_versions();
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
        status.ring = self.wm.settings.ring();
        // Told by services of their own.
        status.mobile = self.builtin_shell.system_status.mobile.clone();
        status.nfc = self.builtin_shell.system_status.nfc;
        if self.builtin_shell.net_status_seen && self.builtin_shell.system_status.airplane != status.airplane {
            self.radio_follows_airplane(status.airplane);
        }
        let mut changed = self.builtin_shell.system_status != status;
        let shared = self.builtin_shell.shares_internet();
        self.builtin_shell.system_status = status.clone();
        if shared != self.builtin_shell.shares_internet() {
            self.awake_changed();
        }
        self.light_refresh();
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
        self.tell_sound_sheet();
    }

    fn handle_sys_worker_event(&mut self, evt: SysEvent) {
        match evt {
            SysEvent::Status(status) => {
                use favor_config::sound::{event, play};
                let old = &self.builtin_shell.system_status;
                if let (Some(was), Some(now_pct)) = (old.battery, status.battery) {
                    if status.plugged != old.plugged {
                        play(if status.plugged { event::POWER_PLUG } else { event::POWER_UNPLUG });
                    } else if !status.charging && was > 5 && now_pct <= 5 {
                        play(event::BATTERY_CRITICAL);
                    } else if !status.charging && was > 10 && now_pct <= 10 {
                        play(event::BATTERY_LOW);
                    }
                }
                if let (Some(was), Some(left), false) = (old.battery, status.battery, status.charging) {
                    // Unplugged with little left is news too.
                    self.warn_of_low_battery(if old.plugged && !status.plugged { 100 } else { was }, left);
                }
                let old = &self.builtin_shell.system_status;
                // Network: online (Wi-Fi joined or cable in) / offline, after the first status.
                let net = |s: &favor_shell::control::SystemStatus| s.ethernet_connected || (s.wifi_on && !s.wifi_ssid.is_empty()) || s.mobile.as_ref().is_some_and(|m| m.online);
                if self.builtin_shell.net_status_seen && net(old) != net(&status) && !crate::pocket::comes_and_goes_unheard() {
                    play(if net(&status) { event::NETWORK_UP } else { event::NETWORK_DOWN });
                }
                let wifi_just_enabled = !old.wifi_on && status.wifi_on;
                let bt_just_enabled = !old.bt_on && status.bt_on;
                let tablet_bat = status.tablet_battery.clone();
                self.builtin_shell.net_status_seen = true;
                self.apply_shell_system_status(status);
                self.saver_goes_on();
                self.refresh_always_on();
                // Wireless / Bluetooth graphics tablet low-battery alert (< 15%, hysteresis reset at >= 20%).
                match tablet_bat {
                    Some((dev_name, pct, false)) if pct < 15 => {
                        if !self.builtin_shell.tablet_low_bat_notified {
                            self.builtin_shell.tablet_low_bat_notified = true;
                            play(event::BATTERY_LOW);
                            let lang = self.wm.settings.locale.language.clone();
                            let app = favor_config::i18n::pick_in(
                                &lang,
                                "Графический планшет",
                                "Graphics tablet",
                                "Графічний планшет",
                            )
                            .to_string();
                            let title = format!(
                                "{} ({pct}%)",
                                favor_config::i18n::pick_in(
                                    &lang,
                                    "Низкий заряд планшета",
                                    "Tablet battery low",
                                    "Низький заряд планшета",
                                )
                            );
                            let body = format!(
                                "{dev_name}: {}",
                                favor_config::i18n::pick_in(
                                    &lang,
                                    "подключите зарядку, чтобы не прервать работу пером",
                                    "plug in your tablet to keep drawing",
                                    "підключіть зарядку, щоб не перервати роботу пером",
                                )
                            );
                            self.push_local_error_banner(app, title, body);
                        }
                    }
                    Some((_, pct, _)) if pct >= 20 => {
                        self.builtin_shell.tablet_low_bat_notified = false;
                    }
                    None => {
                        self.builtin_shell.tablet_low_bat_notified = false;
                    }
                    _ => {}
                }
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
            SysEvent::HotspotOff(n) => {
                self.push_hotspot_notification(&n);
            }
        }
    }

    /// Tells why the hotspot is off; stays in the list for whoever was away.
    fn push_hotspot_notification(&mut self, n: &favor_hotspot::Notice) {
        use favor_hotspot::{text, Why};
        let as_wished = n.why == Why::Idle;
        let note = NotifyNote {
            app: favor_config::i18n::pick("Точка доступа", "Hotspot", "Точка доступу").into(),
            icon: if as_wished { "network-wireless" } else { "dialog-error" }.into(),
            summary: text::notice_title().into(),
            body: text::notice(n),
            urgency: 1,
            timeout_ms: 8000,
            ..NotifyNote::default()
        };
        if !as_wished {
            favor_config::sound::play(favor_config::sound::event::ERROR);
        }
        let now: Duration = self.clock.now().into();
        let id = self.builtin_shell.banner_queue.push_local_note(note.clone(), now);
        if as_wished && self.builtin_shell.system_status.dnd {
            self.builtin_shell.banner_queue.close(id, true, now);
        }
        let unread = !self.builtin_shell.is_calendar_open();
        self.builtin_shell.notify_history.upsert(NotifyNote { id, ..note }, unread);
        self.sync_banners_and_timer();
    }

    /// Processes an incoming event from `favor-notifyd` (or unit tests).
    pub fn handle_notify_client_event(&mut self, evt: NotifyClientEvent) {
        self.builtin_shell.notify_history.keep_log(self.wm.settings.notifications.history);
        let now: Duration = self.clock.now().into();
        match evt {
            NotifyClientEvent::History(mut notes) => {
                self.snooze_as_before(&notes);
                notes.retain(|n| !self.note_is_kept_back(n));
                self.builtin_shell.notify_history.replace_all(notes);
                self.sync_calendar_notices();
            }
            NotifyClientEvent::Show(note) => {
                record_notification_app(&note);
                if self.note_is_kept_back(&note) {
                    return;
                }
                let cal_open = self.builtin_shell.is_calendar_open();
                // The program changes a note it has already shown.
                let shown = self.builtin_shell.banner_queue.is_shown(note.id, false);
                let known = shown || self.builtin_shell.notify_history.contains(note.id);
                if !known && self.wm.settings.accessibility.screen_reader && !self.builtin_shell.system_status.dnd {
                    let lang = self.wm.settings.locale.language.clone();
                    crate::speech::speak(&format!("{}. {}. {}", note.app, note.summary, note.body), &lang);
                }
                let prefs = &self.wm.settings.notifications;
                let rule = prefs.rule(&note.app);
                let on_lock_screen = rule.lock_screen && prefs.lock_screen != favor_config::LockNotes::Off;
                let muted = !rule.banners;
                // Muted apps (Settings → Notifications) still land in the list, without a banner.
                let dnd = (self.builtin_shell.system_status.dnd && !rule.important) || (muted && note.urgency < 2);
                if !note.transient {
                    self.builtin_shell.notify_history.upsert(note.clone(), !cal_open && !muted);
                } else if dnd {
                    if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                        client.expire(note.id);
                    }
                }
                let locked = self.is_session_locked();
                if locked && on_lock_screen && !note.transient && !self.builtin_shell.lock_notes.contains(&note.id) {
                    self.builtin_shell.lock_notes.push(note.id);
                }
                if !known && !dnd {
                    self.light_notify();
                    self.pocket_has_news();
                }
                if !known && !dnd && rule.sound && (!locked || on_lock_screen) {
                    if note.sound != "none" {
                        self.feel_note();
                    }
                    // The program's wish first (hints), then the system sound; programs that
                    // play their own (Telegram…) get none, so it is not heard twice.
                    match note.sound.as_str() {
                        "none" => {}
                        s if s.starts_with("event:") => favor_config::sound::play(&s["event:".len()..]),
                        s if s.starts_with("file:") => favor_config::sound::play_file(std::path::Path::new(&s["file:".len()..])),
                        _ => favor_config::sound::play(favor_config::sound::event::NOTIFICATION),
                    }
                }
                if !known && !dnd && on_lock_screen {
                    self.news_for_resting_screen();
                }
                // A progress whose banner has gone runs on quietly in the list, to its end.
                if shown || !known || !(0..100).contains(&note.value) {
                    self.builtin_shell.banner_queue.push_remote(note, now, dnd);
                }
                self.sync_calendar_notices();
                self.sync_lock_notes();
                self.sync_banners_and_timer();
            }
            NotifyClientEvent::Close(id) => {
                if self.builtin_shell.snoozed.iter().any(|s| s.note.id == id) {
                    self.builtin_shell.snoozed.retain(|s| s.note.id != id);
                    self.snooze_waits();
                }
                self.builtin_shell.notify_history.remove(id);
                self.builtin_shell.banner_queue.close_remote(id, now);
                self.sync_calendar_notices();
                self.sync_lock_notes();
                self.sync_banners_and_timer();
            }
            NotifyClientEvent::Open(note) => self.open_program_of_note(&note),
            NotifyClientEvent::Dnd(on) => {
                self.set_shell_dnd_local(on);
            }
            NotifyClientEvent::Awake(holds) => self.set_awake_holds(holds),
            NotifyClientEvent::Lock => {
                if !self.is_session_locked() {
                    self.lock_builtin_session();
                }
            }
            NotifyClientEvent::Activity => self.notify_user_activity(),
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
            if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
                ls.apply_system_status(&st);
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

    /// Shows or removes the remote help badge of the top bar.
    pub fn sync_remote_help_ui(&mut self, helper: &str) {
        self.builtin_shell.helper = helper.to_string();
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.set_helper(helper);
        }
        self.mark_dirty();
    }

    /// Synchronizes the screen-recording red indicator & elapsed timer into TopBar and ControlCenter.
    pub fn sync_recording_shell_ui(&mut self) {
        let begins = self.recording_begins_in();
        let active = self.recording.is_active() || begins.is_some();
        let elapsed = match begins {
            Some(left) => favor_shell::topbar::RecordTime::BeginsIn(left),
            None => favor_shell::topbar::RecordTime::Goes(self.recording.elapsed_secs(std::time::Instant::now())),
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

        // On the monitor the person is working at: the one with the pointer.
        let pos = self.pointer.current_location();
        let target_output = self
            .space
            .outputs()
            .find(|o| self.space.output_geometry(o).is_some_and(|g| g.to_f64().contains(pos)))
            .cloned()
            .or_else(|| self.primary_output());
        let screen_label = target_output.as_ref().map(format_output_screen_label).unwrap_or_default();
        self.set_screenshot_output(target_output.as_ref());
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

        self.shell_takes_keys(ShellLayerId::Screenshot);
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
        // Closed without a picture: a program waiting for it hears so.
        self.screenshots.asker.take_if(|a| a.person_chooses());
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

    /// Monitors numbered from left to right, as the overlay lists them.
    fn screenshot_outputs(&self) -> Vec<Output> {
        let mut list: Vec<(Output, Point<i32, Logical>)> =
            self.space.outputs().filter_map(|o| Some((o.clone(), self.space.output_geometry(o)?.loc))).collect();
        list.sort_by_key(|(_, loc)| (loc.x, loc.y));
        list.into_iter().map(|(o, _)| o).collect()
    }

    /// Puts the screenshot overlay on `output`.
    fn set_screenshot_output(&mut self, output: Option<&Output>) {
        let geo = output.and_then(|o| Some((self.space.output_geometry(o)?, o.current_scale().fractional_scale() as f32)));
        self.builtin_shell.screenshot_target_output = output.map(Output::name);
        self.builtin_shell.screenshot_geo = geo;
        self.builtin_shell.screenshot_thumbs_dirty = true;
        self.builtin_shell.place_screenshot_ui();
        let outputs = self.screenshot_outputs();
        let active = outputs.iter().position(|o| Some(o) == output).unwrap_or(0);
        // Numbered as in Settings → Display.
        let number = |i: usize, o: &Output| {
            self.display_state.outputs.iter().position(|d| d.name == o.name()).unwrap_or(i) as i32 + 1
        };
        let monitors: Vec<(i32, String)> = outputs.iter().enumerate().map(|(i, o)| (number(i, o), o.name())).collect();
        if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
            ss.set_monitors(&monitors, active);
        }
    }

    /// Moves the open overlay to `output`.
    fn move_screenshot_ui(&mut self, output: &Output) {
        if self.builtin_shell.screenshot_target_output.as_deref() == Some(output.name().as_str()) {
            return;
        }
        self.set_screenshot_output(Some(output));
        let label = format_output_screen_label(output);
        if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
            ss.set_screen_label(&label, true);
        }
        self.sync_screenshot_windows_basic();
        self.schedule_pointer_focus_refresh();
        self.update_screenshot_cursor_from_layer();
        self.mark_dirty();
    }

    /// Keeps the open overlay right after monitors were connected, removed or rearranged.
    pub fn refresh_screenshot_output(&mut self) {
        if !self.builtin_shell.is_screenshot_ui_open() {
            return;
        }
        let name = self.builtin_shell.screenshot_target_output.clone();
        let output = self.space.outputs().find(|o| Some(o.name()) == name).cloned().or_else(|| self.primary_output());
        self.set_screenshot_output(output.as_ref());
        self.mark_dirty();
    }

    /// Moves the overlay to the monitor under `global_pos` (a click on another monitor).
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
        self.move_screenshot_ui(&output);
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

    /// Under a finger a screenshot goes to a card in the corner instead of a banner.
    pub(crate) fn shot_card_wanted(&self) -> bool {
        self.builtin_shell.is_enabled() && self.wm.settings.desktop.tablet_mode && !self.is_session_locked()
    }

    /// Shows a localized "Screenshot saved" notification with thumbnail and Open / Show in folder /
    /// Copy action buttons.
    pub fn push_screenshot_saved_notification(&mut self, path: &Path, output_name: &str, banner: bool) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        // The card in the corner has its own button for it.
        let more = self.long_shot_window(output_name).filter(|_| banner).map(|w| (w, output_name.to_string()));
        let lang = self.wm.settings.locale.language.as_str();
        let app = pick_in(lang, "Снимок экрана", "Screenshot", "Знімок екрана");
        let summary = pick_in(lang, "Снимок экрана сохранён", "Screenshot saved", "Знімок екрана збережено");
        let open_lbl = pick_in(lang, "Открыть", "Open", "Відкрити");
        let folder_lbl = pick_in(lang, "Показать в папке", "Show in folder", "Показати в папці");
        let copy_lbl = pick_in(lang, "Копировать", "Copy", "Копіювати");
        let edit_lbl = pick_in(lang, "Изменить", "Edit", "Змінити");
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
                ("edit".to_string(), edit_lbl.to_string()),
                ("folder".to_string(), folder_lbl.to_string()),
                ("copy".to_string(), copy_lbl.to_string()),
            ]
            .into_iter()
            .chain(more.as_ref().map(|_| ("more".to_string(), pick_in(lang, "Снять с прокруткой", "Capture more", "Зняти з прокруткою").to_string())))
            .collect(),
            urgency: 1,
            timeout_ms: 6000,
            time: unix_now,
            sound: String::new(),
            ..NotifyNote::default()
        };
        let now: Duration = self.clock.now().into();
        let id = self.builtin_shell.banner_queue.push_local_note(note.clone(), now);
        if !banner {
            // The card in the corner says it; the list of notifications keeps it.
            self.builtin_shell.banner_queue.close(id, true, now);
        }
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
                more,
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
        let app = pick_in(lang, "Снимок экрана", "Screenshot", "Знімок екрана");
        let title = pick_in(lang, "Не удалось сделать снимок", "Screenshot failed", "Не вдалося зробити знімок");
        self.push_local_error_banner(app.to_string(), title.to_string(), err.to_string());
    }

    /// The desktop left files as they are: the person has no rights to them.
    fn push_no_rights_notification(&mut self) {
        if self.builtin_shell.is_enabled() {
            let lang = self.wm.settings.locale.language.as_str();
            let app = pick_in(lang, "Рабочий стол", "Desktop", "Робочий стіл");
            let title = pick_in(lang, "Сделано не всё", "Not everything was done", "Зроблено не все");
            let text = pick_in(lang, "На часть этих файлов у вас нет прав.", "You have no rights to some of these files.", "На частину цих файлів у вас немає прав.");
            self.push_local_error_banner(app.to_string(), title.to_string(), text.to_string());
        }
    }

    /// Shows a localized notification when a screen recording finishes (or stops due to low disk).
    pub fn push_recording_finished_notification(&mut self, summary: &favor_record::RecordingSummary) {
        favor_fileops::fsops::adopt_media(&summary.path);
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let lang = self.wm.settings.locale.language.as_str();
        let app = pick_in(lang, "Запись экрана", "Screen recording", "Запис екрана");
        let saved_title = pick_in(lang, "Запись экрана сохранена", "Screencast saved", "Запис екрана збережено");
        let low_disk_title = pick_in(
            lang,
            "Запись остановлена: недостаточно места на диске",
            "Recording stopped: low disk space",
            "Запис зупинено: недостатньо місця на диску",
        );
        let err_title = pick_in(lang, "Ошибка записи экрана", "Screen recording error", "Помилка запису екрана");
        let open_lbl = pick_in(lang, "Открыть", "Open", "Відкрити");
        let folder_lbl = pick_in(lang, "Показать в папке", "Show in folder", "Показати в папці");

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
            ..NotifyNote::default()
        };
        let now: Duration = self.clock.now().into();
        let id = self.builtin_shell.banner_queue.push_local_note(note.clone(), now);
        let page = summary.reason == favor_record::StopReason::UserRequested && summary.frames_written > 0 && self.shot_card_wanted();
        if page {
            // Its page says it; the list of notifications keeps it.
            self.builtin_shell.banner_queue.close(id, true, now);
            self.open_recorded(&summary.path);
        }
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
                    more: None,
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
        let app = pick_in(lang, "Запись экрана", "Screen recording", "Запис екрана");
        let title = pick_in(lang, "Не удалось записать экран", "Screen recording failed", "Не вдалося записати екран");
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
        let out_geo = self.builtin_shell.screenshot_geo();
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

    /// Whether the pointer is seen: chosen for pictures and for videos on their own. True when
    /// that is a new choice.
    fn keep_pointer_choice(&mut self, kind: CaptureKind, show: bool) -> bool {
        let s = &mut self.wm.settings.screenshot;
        let kept = match kind {
            CaptureKind::Screenshot => &mut s.show_pointer,
            CaptureKind::Record => &mut s.record_pointer,
        };
        std::mem::replace(kept, show) != show
    }

    fn handle_screenshot_action(&mut self, action: ScreenshotAction) {
        match action {
            ScreenshotAction::Cancel => {
                self.close_screenshot_ui(true);
            }
            ScreenshotAction::ShowPointerChanged(kind, show) => {
                if self.keep_pointer_choice(kind, show) {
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
            ScreenshotAction::MonitorSelected(i) => {
                if let Some(output) = self.screenshot_outputs().get(i).cloned() {
                    self.move_screenshot_ui(&output);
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
                let mut settings_dirty = self.keep_pointer_choice(kind, show_pointer);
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
                let asker = self.screenshots.asker.take().filter(|_| kind == CaptureKind::Screenshot);
                self.close_screenshot_ui(false);
                self.screenshots.asker = asker;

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
                                            self.wm_output_of_window(&w.window).map(|o| o.name())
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
                let app = pick_in(lang, "Обновления", "Updates", "Оновлення");
                let summary = tr_in(lang, "Доступно обновление {}", "Update {} available", "Доступне оновлення {}", &[&version]);
                let body = pick_in(
                    lang,
                    "Откройте «Настройки → Обновления», чтобы установить.",
                    "Open Settings → Updates to install.",
                    "Відкрийте «Налаштування → Оновлення», щоб встановити.",
                )
                .to_string();
                let open_lbl = pick_in(lang, "Открыть", "Open", "Відкрити");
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
                let app = pick_in(lang, "Обновления", "Updates", "Оновлення");
                let summary = tr_in(lang, "Обновление {} готово", "Update {} ready", "Оновлення {} готове", &[&version]);
                let body = tr_in(
                    lang,
                    "Обновление {} готово — перезагрузите компьютер",
                    "Update {} is ready — restart your computer",
                    "Оновлення {} готове — перезавантажте компʼютер",
                    &[&version],
                );
                let restart_lbl = pick_in(lang, "Перезагрузить", "Restart", "Перезавантажити");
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

        self.post_local_system_note(kind, app, "system-software-update", summary, body, actions, 1, timeout_ms, unix_now);
    }

    pub(crate) fn post_local_system_note(
        &mut self,
        kind: LocalUpdateNotice,
        app: String,
        icon: &str,
        summary: String,
        body: String,
        actions: Vec<(String, String)>,
        urgency: u8,
        timeout_ms: i32,
        unix_now: u64,
    ) {
        let note = NotifyNote {
            id: 0,
            app,
            icon: icon.to_string(),
            summary,
            body,
            actions,
            urgency,
            timeout_ms,
            time: unix_now,
            sound: String::new(),
            ..NotifyNote::default()
        };
        let now: Duration = self.clock.now().into();
        // Calls and messages come from people: the rules of the person for "Phone" and "Messages"
        // hold for them, as for any program.
        let from_afar = matches!(kind, LocalUpdateNotice::MissedCall(_) | LocalUpdateNotice::Sms(_));
        let prefs = &self.wm.settings.notifications;
        let rule = prefs.rule(&note.app);
        let on_lock_screen = from_afar && rule.lock_screen && prefs.lock_screen != favor_config::LockNotes::Off;
        let locked = self.is_session_locked();
        let dnd = self.builtin_shell.system_status.dnd;
        let dnd = if from_afar { (dnd && !rule.important) || !rule.banners } else { dnd };
        if from_afar {
            record_notification_app(&note);
            if rule.off {
                return;
            }
        }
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
            self.light_notify();
            if from_afar {
                self.pocket_has_news();
            }
            if if from_afar { rule.sound && (!locked || on_lock_screen) } else { !locked } {
                self.feel_note();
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
        if locked && on_lock_screen {
            self.builtin_shell.lock_notes.push(id);
        }
        if on_lock_screen && !dnd {
            self.news_for_resting_screen();
        }
        self.sync_calendar_notices();
        self.sync_lock_notes();
        self.sync_banners_and_timer();
    }

    /// A damaged file system or a drive that fails to read: a lasting, urgent notice whose
    /// button opens Settings → Disks, where the partition can be checked and repaired.
    pub fn handle_fs_problem(&mut self, p: crate::fs_health::FsProblem) {
        if !self.builtin_shell.is_enabled() || self.builtin_shell.is_installer_mode() {
            return;
        }
        let lang = self.wm.settings.locale.language.as_str();
        let unix_now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let what = if p.place.is_empty() { p.device.clone() } else { format!("{} ({})", p.device, p.place) };
        let media = p.kind == crate::fs_health::FsProblemKind::Media;
        let app = pick_in(lang, "Диски", "Disks", "Диски");
        let summary = if media {
            pick_in(lang, "Диск не может прочитать данные", "A drive cannot read data", "Диск не може прочитати дані")
        } else {
            pick_in(lang, "Ошибки файловой системы", "File system errors", "Помилки файлової системи")
        }
        .to_string();
        let body = if media {
            tr_in(
                lang,
                "{}: часть данных не удалось прочитать. Есть риск потери данных — скопируйте важные файлы и проверьте разделы.",
                "{}: some data could not be read. Data may be lost — copy important files and check the partitions.",
                "{}: частину даних не вдалося прочитати. Є ризик втрати даних — скопіюйте важливі файли та перевірте розділи.",
                &[&what],
            )
        } else {
            tr_in(
                lang,
                "На {} найдены ошибки. Необходимо выполнить исправление, есть риск потери данных.",
                "Errors were found on {}. It needs repairing, data may be lost.",
                "На {} знайдено помилки. Потрібно виконати виправлення, є ризик втрати даних.",
                &[&what],
            )
        };
        let open = pick_in(lang, "Исправить", "Repair", "Виправити");
        self.post_local_system_note(
            LocalUpdateNotice::Disks,
            app.to_string(),
            "drive-harddisk",
            summary,
            body,
            vec![("repair".to_string(), open.to_string())],
            2,
            0,
            unix_now,
        );
    }

    pub(crate) fn ask_for_tablet_mode(&mut self, app: String, summary: String, body: String, yes: String, always: String) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let unix_now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let actions = vec![("on".to_string(), yes), ("always".to_string(), always)];
        self.post_local_system_note(LocalUpdateNotice::TabletMode, app, "favor-tablet-mode", summary, body, actions, 1, 12_000, unix_now);
    }

    pub(crate) fn withdraw_tablet_question(&mut self) {
        self.withdraw_system_note(|k| matches!(k, LocalUpdateNotice::TabletMode));
    }

    pub(crate) fn withdraw_system_note(&mut self, asked: impl Fn(&LocalUpdateNotice) -> bool) {
        let ids: Vec<u32> = self.builtin_shell.local_update_notices.iter().filter(|(_, k)| asked(k)).map(|(id, _)| *id).collect();
        if ids.is_empty() {
            return;
        }
        let now: Duration = self.clock.now().into();
        for id in ids {
            self.builtin_shell.local_update_notices.remove(&id);
            self.builtin_shell.notify_history.remove(id);
            self.builtin_shell.banner_queue.close(id, true, now);
        }
        self.sync_calendar_notices();
        self.sync_banners_and_timer();
    }

    fn handle_local_update_action(&mut self, id: u32, key: &str) {
        let Some(kind) = self.builtin_shell.local_update_notices.remove(&id) else {
            return;
        };
        match (kind, key) {
            (LocalUpdateNotice::Saver, _) => self.saver_answered(key),
            (LocalUpdateNotice::Disks, _) => {
                self.spawn_shell_command(&["favor-settings".to_string(), "--page".to_string(), "disks".to_string()]);
            }
            (LocalUpdateNotice::TabletMode, _) => {
                if key == "always" {
                    self.wm.settings.desktop.tablet_auto = favor_config::TabletAuto::Always;
                }
                self.posture_answered();
            }
            (LocalUpdateNotice::MissedCall(number), "call") => self.spawn_shell_command(&["favor-phone".to_string(), number]),
            (LocalUpdateNotice::MissedCall(_), _) => self.spawn_shell_command(&["favor-phone".to_string(), "--calls".to_string()]),
            (LocalUpdateNotice::Sms(number), _) => self.spawn_shell_command(&["favor-phone".to_string(), "--messages".to_string(), number]),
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
            "edit" if !meta.is_video => {
                self.spawn_shell_command(&["favor-capture".to_string(), meta.path.to_string_lossy().into_owned()]);
            }
            "copy" if !meta.is_video => {
                self.copy_png_file_to_clipboard(&meta.path);
            }
            "more" => {
                if let Some((window, output)) = &meta.more {
                    self.begin_long_shot(*window, output, meta.path.clone());
                }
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
        let fixed = self.builtin_shell.notes_without_rules();
        if let Some(cal) = self.builtin_shell.calendar.as_mut() {
            cal.set_note_rules(&self.wm.settings.notifications, fixed);
            cal.set_notices(&notes);
        }
        // The program took its note back in the middle of an answer.
        if self.builtin_shell.list_typing.is_some_and(|id| !self.builtin_shell.notify_history.contains(id)) {
            self.list_typing_ends();
        }
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.set_unread(unread);
            bar.set_notes(notes.iter());
        }
        self.sync_note_counts();
        self.refresh_always_on();
        self.mark_dirty();
    }

    /// Counters of unread notes on the dock.
    fn sync_note_counts(&mut self) {
        let counts = self.builtin_shell.notify_history.unread_by_program();
        for dock in self.builtin_shell.all_docks_mut() {
            dock.set_note_counts(counts.clone());
        }
        self.bubble_heed_notes();
    }

    /// Name of a program to show, from whatever it calls itself: a window's app id, a desktop
    /// id, a file (`/usr/bin/mpv`).
    pub(crate) fn program_title(&self, app: &str) -> String {
        let bare = app.rsplit('/').next().unwrap_or(app);
        let (_, name) = self.program_of_window(bare);
        if name.is_empty() {
            bare.to_string()
        } else {
            name
        }
    }

    /// Desktop id and name of the program a window belongs to.
    fn program_of_window(&self, window_app_id: &str) -> (String, String) {
        self.builtin_shell
            .dock()
            .and_then(|d| favor_shell::apps::for_window(d.catalog(), window_app_id))
            .map_or((window_app_id.to_string(), String::new()), |a| (a.id.clone(), a.name.clone()))
    }

    /// The person went to a window: what its program wanted to say has been seen. Urgent notes
    /// and lasting ones (a player) stay.
    pub(crate) fn notes_seen_in_window(&mut self, window: u64) {
        if self.is_session_locked() || !self.builtin_shell.is_enabled() {
            return;
        }
        let Some(app_id) = self.wm.window_by_id(window).map(|w| w.window.app_id_and_title().0) else {
            return;
        };
        // Back from the calendar or a menu to the same program: nothing was opened.
        if app_id.is_empty() || std::mem::replace(&mut self.builtin_shell.notes_seen_for, app_id.clone()) == app_id {
            return;
        }
        if self.builtin_shell.notify_history.items().is_empty() {
            return;
        }
        let (id, name) = self.program_of_window(&app_id);
        let local = |n: u32| {
            self.builtin_shell.local_update_notices.contains_key(&n) || self.builtin_shell.local_media_notices.contains_key(&n)
        };
        let seen: Vec<u32> = self
            .builtin_shell
            .notify_history
            .items()
            .iter()
            .filter(|n| n.urgency < 2 && !n.resident && !local(n.id) && n.is_from(&id, &name, &app_id))
            .map(|n| n.id)
            .collect();
        if seen.is_empty() {
            return;
        }
        let now: Duration = self.clock.now().into();
        for n in seen {
            self.builtin_shell.notify_history.remove(n);
            self.builtin_shell.banner_queue.close_remote(n, now);
            if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                client.dismiss(n);
            }
        }
        self.sync_calendar_notices();
        self.sync_banners_and_timer();
    }

    /// The person used a note of a program: its action is run with the right to come to the
    /// front. A note without an action of its own simply opens the program.
    fn use_program_note(&mut self, id: u32, key: &str) {
        let now: Duration = self.clock.now().into();
        let note = self.builtin_shell.notify_history.get(id).cloned().or_else(|| {
            self.builtin_shell.banner_queue.visible().iter().find(|b| b.note.id == id && !b.is_local).map(|b| b.note.clone())
        });
        self.builtin_shell.banner_queue.close_remote(id, now);
        if !note.as_ref().is_some_and(|n| n.resident) {
            self.builtin_shell.notify_history.remove(id);
        }
        let token = self.issue_activation_token();
        if let Some(client) = self.builtin_shell.notify_client.as_ref() {
            client.action_with_token(id, key, &token);
        }
        if let Some(note) = note.filter(|n| key == "default" && !n.actions.iter().any(|(k, _)| k == "default")) {
            self.open_program_of_note(&note);
        }
        self.sync_calendar_notices();
        self.sync_banners_and_timer();
    }

    fn open_program_of_note(&mut self, note: &favor_shell::notify::NotifyNote) {
        // Topmost first.
        let window = self.wm.windows.iter().rev().find_map(|w| {
            let app_id = w.window.app_id_and_title().0;
            let (id, name) = self.program_of_window(&app_id);
            note.is_from(&id, &name, &app_id).then_some(w.id)
        });
        if let Some(window) = window {
            if self.builtin_shell.is_overview_open() {
                self.close_overview(false);
            }
            let _ = self.wm_focus_window(window);
            return;
        }
        let app = (!note.desktop.is_empty())
            .then(|| self.builtin_shell.dock())
            .flatten()
            .and_then(|d| d.catalog().iter().find(|a| note.is_from(&a.id, &a.name, "")).cloned());
        if let Some(app) = app {
            let now: Duration = self.clock.now().into();
            self.spawn_shell_command_with_id(Some(&app.id), &app.exec);
            if let Some(dock) = self.builtin_shell.dock_mut() {
                dock.start_launch_bounce(&app.id, now);
            }
        }
    }

    /// Nobody types an answer any more: the keys go back to the window.
    fn banner_typing_ends(&mut self) {
        if self.builtin_shell.banner_typing.take().is_some() {
            self.set_layer_keyboard_focus(ShellLayerId::Banner, false);
            self.hold_banners(false);
        }
    }

    /// The keys left the banners for a window.
    pub(crate) fn banner_keys_left(&mut self) {
        if self.builtin_shell.banner_typing.is_some() {
            if let Some(bn) = self.builtin_shell.banner.as_ref() {
                bn.keys_left();
            }
            self.queue_shell_actions();
        }
    }

    /// The same for an answer in the notification list.
    fn list_typing_ends(&mut self) {
        if self.builtin_shell.list_typing.take().is_some() {
            // A field with nothing in it closes.
            if let Some(cal) = self.builtin_shell.calendar.as_ref() {
                cal.keys_left();
            }
            self.set_layer_keyboard_focus(ShellLayerId::CalendarPopover, false);
        }
    }

    pub(crate) fn calendar_keys_left(&mut self) {
        if self.builtin_shell.list_typing.is_some() {
            if let Some(cal) = self.builtin_shell.calendar.as_ref() {
                cal.keys_left();
            }
            self.queue_shell_actions();
        }
    }

    /// Sends the answer typed under a note to its program.
    fn answer_note(&mut self, id: u32, text: &str) {
        let now: Duration = self.clock.now().into();
        if let Some(client) = self.builtin_shell.notify_client.as_ref() {
            client.reply(id, text);
        }
        self.builtin_shell.banner_queue.close_remote(id, now);
        if !self.builtin_shell.notify_history.get(id).is_some_and(|n| n.resident) {
            self.builtin_shell.notify_history.remove(id);
        }
        self.sync_calendar_notices();
        self.sync_banners_and_timer();
    }

    /// The pointer came to the banners or left them. An answer being typed keeps them as well.
    fn hold_banners(&mut self, held: bool) {
        let now: Duration = self.clock.now().into();
        let held = held || self.builtin_shell.banner_typing.is_some() || self.builtin_shell.banner_guts.is_some();
        if self.builtin_shell.banner_queue.hold(held, now) {
            self.arm_banner_timer();
        }
    }

    /// The banners leave the screen, their notes stay in the list: a finger pushed them up, or pulls
    /// the list down from them.
    pub(crate) fn put_banners_away(&mut self, pushed: bool) {
        let now: Duration = self.clock.now().into();
        self.builtin_shell.banner_queue.put_away(pushed, now);
        self.sync_banners_and_timer();
    }

    /// What came while the screen is locked, for the lock screen.
    fn sync_lock_notes(&mut self) {
        let prefs = &self.wm.settings.notifications;
        let full = prefs.lock_screen == favor_config::LockNotes::Full;
        let shell = &mut self.builtin_shell;
        let Some(ls) = shell.lock_screen.as_mut() else { return };
        let history = &shell.notify_history;
        shell.lock_notes.retain(|id| shell.locked && history.contains(*id));
        let hidden = ls.is_locked_down();
        let notes: Vec<&NotifyNote> = shell.lock_notes.iter().filter(|_| !hidden).filter_map(|id| history.get(*id)).collect();
        ls.set_notes(&notes, full, self.wm.settings.panel.clock_24h, self.wm.config_root());
        if shell.locked {
            self.mark_dirty();
        }
    }

    fn sync_banners_and_timer(&mut self) {
        // `HeadsUpManager`: none while the shade is open.
        if self.tablet_mode.is_on() && self.builtin_shell.is_calendar_open() {
            let shell = &mut self.builtin_shell;
            shell.banner_queue.leave_to_list(&shell.notify_history);
        }
        // Over a pinned program nothing comes up; the notes are in the list.
        let visible = if self.pinned.is_on() { Vec::new() } else { self.builtin_shell.banner_queue.visible().to_vec() };
        let fixed = self.builtin_shell.notes_without_rules();
        if let Some(bn) = self.builtin_shell.banner.as_mut() {
            bn.set_note_rules(&self.wm.settings.notifications, fixed);
            bn.sync_banners(&visible);
        }
        if self.builtin_shell.banner_guts.is_some_and(|id| !visible.iter().any(|b| b.note.id == id)) {
            self.builtin_shell.banner_guts = None;
            self.hold_banners(false);
        }
        if self.builtin_shell.banner_typing.is_some_and(|id| !visible.iter().any(|b| b.note.id == id && !b.is_local)) {
            self.banner_typing_ends();
        }
        if visible.is_empty() {
            let now: Duration = self.clock.now().into();
            self.builtin_shell.banner_queue.hold(false, now);
        }
        self.arm_banner_timer();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    fn arm_banner_timer(&mut self) {
        if let Some(old) = self.builtin_shell.banner_expiry_timer.take() {
            self.handle.remove(old);
        }
        let now: Duration = self.clock.now().into();
        if let Some(delay) = self.builtin_shell.banner_queue.next_expiry(now) {
            let timer = Timer::from_duration(delay.max(Duration::from_millis(20)));
            if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
                state.builtin_shell.banner_expiry_timer = None;
                let t: Duration = state.clock.now().into();
                let queue = &mut state.builtin_shell.banner_queue;
                let brief: Vec<u32> =
                    queue.visible().iter().filter(|b| b.note.transient && !b.is_local).map(|b| b.note.id).collect();
                queue.tick(t);
                let over: Vec<u32> = brief.into_iter().filter(|id| !queue.is_shown(*id, false)).collect();
                if let Some(client) = state.builtin_shell.notify_client.as_ref() {
                    over.into_iter().for_each(|id| client.expire(id));
                }
                state.sync_banners_and_timer();
                TimeoutAction::Drop
            }) {
                self.builtin_shell.banner_expiry_timer = Some(token);
            }
        }
    }

    /// A finger takes a panel at the top: a closed one from the edge, an open one from its place.
    pub fn popover_pull_begin(&mut self, control: bool) -> f64 {
        let open = |s: &Self| if control { s.builtin_shell.is_control_center_open() } else { s.builtin_shell.is_calendar_open() };
        let at = match self.builtin_shell.popover_pull.filter(|p| p.control == control) {
            Some(p) => p.at.value(),
            None if open(self) => 1.0,
            None => 0.0,
        };
        if !open(self) {
            if control {
                self.open_control_center();
            } else {
                self.open_calendar_popover();
            }
        }
        if !open(self) {
            return 0.0;
        }
        if control {
            self.builtin_shell.control_anim = None;
        } else {
            self.builtin_shell.calendar_anim = None;
        }
        let params = SpringParams { stiffness: 420.0, damping: 34.0, epsilon_pos: 0.0008, epsilon_vel: 0.01 };
        self.builtin_shell.popover_pull =
            Some(PopoverPull { control, at: Spring1D::settled(at, params), held: true, last: None });
        self.mark_dirty();
        at
    }

    pub fn popover_pull_to(&mut self, at: f64) {
        if let Some(p) = self.builtin_shell.popover_pull.as_mut() {
            p.at.set_immediate(at.max(0.0));
            self.mark_dirty();
        }
    }

    /// The finger let go; `velocity` in ways of the panel per second.
    pub fn popover_pull_end(&mut self, open: bool, velocity: f64) {
        let animate = self.wm.animations_enabled();
        let Some(p) = self.builtin_shell.popover_pull.as_mut() else { return };
        p.held = false;
        p.last = None;
        p.at.set_target_with_velocity(f64::from(u8::from(open)), velocity.clamp(-12.0, 12.0), animate);
        let control = p.control;
        if control {
            self.builtin_shell.control_closing = !open;
        } else {
            self.builtin_shell.calendar_closing = !open;
        }
        if !open {
            if control {
                let unsaved = self.builtin_shell.control_center.as_mut().map(ControlCenterLayer::about_to_close);
                for action in unsaved.unwrap_or_default() {
                    self.handle_control_action(action);
                }
                self.set_control_center_keyboard_focus(false);
            }
            if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
                bar.set_popover_states(false, false);
            }
        }
        if !animate {
            self.popover_pull_tick(self.clock.now().into());
        }
        self.schedule_sys_poll_timer();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    fn popover_pull_tick(&mut self, now: Duration) -> bool {
        let Some(p) = self.builtin_shell.popover_pull.as_mut().filter(|p| !p.held) else { return false };
        let dt = p.last.map_or(Duration::from_millis(16), |l| now.saturating_sub(l));
        p.last = Some(now);
        p.at.advance(dt);
        // Behind the edge there is nothing left to see.
        if p.at.is_settled() || p.at.target() == 0.0 && p.at.value() <= 0.0 {
            let control = p.control;
            self.builtin_shell.popover_pull = None;
            if control && std::mem::take(&mut self.builtin_shell.control_closing) {
                if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                    cc.close();
                }
                self.schedule_sys_poll_timer();
            }
            if !control && std::mem::take(&mut self.builtin_shell.calendar_closing) {
                if let Some(cal) = self.builtin_shell.calendar.as_mut() {
                    cal.close();
                }
            }
        }
        true
    }

    /// Opens `ControlCenter` with a 180 ms scale (0.96→1) & opacity animation.
    pub fn open_control_center(&mut self) {
        if self.pin_refuses() {
            return;
        }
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
        self.show_who_keeps_awake();
        self.builtin_shell.show_torch();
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
        self.builtin_shell.popover_pull.take_if(|p| p.control);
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
        self.set_layer_keyboard_focus(ShellLayerId::ControlCenter, active);
    }

    /// The keys go to a field of `layer`, and back to the window they came from.
    fn set_layer_keyboard_focus(&mut self, layer: ShellLayerId, active: bool) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let target = KeyboardFocusTarget::ShellLayer(layer);
        if active {
            if self.builtin_shell.field_prev_focus_window.is_none() {
                self.builtin_shell.field_prev_focus_window = self.wm.active_window_id;
            }
            self.shell_takes_keys(layer);
        } else {
            let prev = self.builtin_shell.field_prev_focus_window.take();
            if keyboard.current_focus() == Some(target) {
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
    pub(crate) fn close_control_center_force(&mut self) {
        if !self.builtin_shell.is_control_center_visible() || self.builtin_shell.control_closing {
            return;
        }
        if self.builtin_shell.popover_pull.is_some_and(|p| p.control) {
            return self.popover_pull_end(false, 0.0);
        }
        // An arrangement of tiles in progress is kept.
        let unsaved = self.builtin_shell.control_center.as_mut().map(ControlCenterLayer::about_to_close);
        for action in unsaved.unwrap_or_default() {
            self.handle_control_action(action);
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
        if self.pin_refuses() {
            return;
        }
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
        let fixed = self.builtin_shell.notes_without_rules();
        if let Some(cal) = self.builtin_shell.calendar.as_mut() {
            cal.set_note_rules(&self.wm.settings.notifications, fixed);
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
        self.builtin_shell.popover_pull.take_if(|p| !p.control);
        self.builtin_shell.calendar_anim = Some(Tween::new(now, dur, 0.0, 1.0, Easing::EaseOutCubic));
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.set_unread(0);
            bar.set_popover_states(false, true);
        }
        self.sync_note_counts();
        if self.tablet_mode.is_on() {
            self.sync_banners_and_timer();
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Closes `CalendarPopover`.
    pub fn close_calendar_popover(&mut self) {
        if !self.builtin_shell.is_calendar_visible() || self.builtin_shell.calendar_closing {
            return;
        }
        if self.builtin_shell.popover_pull.is_some_and(|p| !p.control) {
            return self.popover_pull_end(false, 0.0);
        }
        self.list_typing_ends();
        self.snooze_closing_list();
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
        self.builtin_shell.osd_output = None;
        let on_call = self.builtin_shell.is_call_full();
        let ring = self.wm.settings.ring();
        if let Some(osd) = self.builtin_shell.osd.as_mut() {
            if kind == OsdKind::Volume && !osd.is_panel() {
                osd.set_ring(ring, self.feeler.vibrates());
            }
            osd.set_layout_anchor(None);
            osd.set_on_top(on_call);
            osd.show(kind, value, muted);
        }
        self.keep_osd();
        self.mark_dirty();
    }

    /// Offers to turn the screen for five seconds (`RotationButtonController`).
    pub(crate) fn offer_turn(&mut self, left: bool, right: bool, bottom: bool) {
        if !self.builtin_shell.is_enabled() || self.builtin_shell.osd.as_ref().is_some_and(OsdLayer::is_panel) {
            return;
        }
        let dock = bottom && self.wm.settings.dock.position == favor_config::DockPosition::Bottom && !self.builtin_shell.dock_is_away();
        let clear = if dock {
            let b = self.builtin_shell.last_output_geo;
            let top = self.builtin_shell.dock().map_or(0.0, |d| d.glass_rect().y);
            (b.size.h as f32 - top).clamp(0.0, 160.0)
        } else if bottom {
            0.0
        } else {
            24.0
        };
        self.builtin_shell.osd_output = None;
        if let Some(osd) = self.builtin_shell.osd.as_mut() {
            osd.show_turn(left, right, bottom, clear);
        }
        self.hide_osd_after(Duration::from_secs(5));
        self.mark_dirty();
    }

    pub(crate) fn withdraw_turn(&mut self) {
        if self.builtin_shell.osd.as_ref().is_some_and(OsdLayer::is_turn) {
            self.hide_osd_after(Duration::ZERO);
        }
    }

    fn keep_osd(&mut self) {
        let panel = self.builtin_shell.osd.as_ref().is_some_and(OsdLayer::is_panel);
        self.hide_osd_after(if panel { VOLUME_PANEL_DURATION } else { OSD_DISPLAY_DURATION });
    }

    /// Calls and notifications ring, vibrate or are silent from now on
    /// (`VolumeDialogRingerDrawerViewModel.onRingerButtonClicked`).
    pub(crate) fn choose_ring(&mut self, to: favor_config::Ring) {
        self.wm.settings.audio.ring = to;
        if let Err(err) = self.wm.save_settings() {
            warn!(%err, "Failed to save the ring mode");
        }
        self.sync_ring();
        match to {
            favor_config::Ring::Sound => {
                let audio = &self.wm.settings.audio;
                if audio.system_sounds_enabled {
                    favor_config::sound::play_at(favor_config::sound::event::VOLUME, audio.system_sounds_volume);
                }
            }
            favor_config::Ring::Silent => self.feel(crate::feel::Feel::Toggle),
            favor_config::Ring::Vibrate => self.feel_twice(30, 100, 30),
        }
    }

    /// A shortcut of the lock screen that needs nobody to be let in.
    fn lock_shortcut(&mut self, what: favor_config::LockShortcut) {
        use favor_config::{LockShortcut, Ring};
        match what {
            LockShortcut::Flashlight => self.handle_control_action(ControlAction::ToggleTorch),
            LockShortcut::DoNotDisturb => self.handle_control_action(ControlAction::ToggleDnd),
            // Back to what it was (`MuteQuickAffordanceConfig`).
            LockShortcut::Mute => match self.wm.settings.audio.ring {
                Ring::Silent => self.choose_ring(self.builtin_shell.ring_before),
                ring => {
                    self.builtin_shell.ring_before = ring;
                    self.choose_ring(Ring::Silent);
                }
            },
            LockShortcut::Camera | LockShortcut::VideoCamera | LockShortcut::None => {}
        }
    }

    /// The bar, the panel and a call that rings follow the setting.
    fn sync_ring(&mut self) {
        let ring = self.wm.settings.ring();
        if self.builtin_shell.system_status.ring == ring {
            return;
        }
        self.builtin_shell.system_status.ring = ring;
        let st = self.builtin_shell.system_status.clone();
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.apply_system_status(&st);
        }
        if let Some(cc) = self.builtin_shell.control_center.as_mut() {
            cc.apply_system_status(&st);
        }
        if let Some(ls) = self.builtin_shell.lock_screen.as_mut() {
            ls.apply_system_status(&st);
        }
        if let Some(osd) = self.builtin_shell.osd.as_mut() {
            osd.set_ring(ring, self.feeler.vibrates());
        }
        self.ring_anew();
        self.mark_dirty();
    }

    fn drain_volume_panel(&mut self) {
        for action in self.builtin_shell.osd.as_ref().map(OsdLayer::take_actions).unwrap_or_default() {
            match action {
                OsdAction::SetVolume(v) => self.handle_control_action(ControlAction::SetVolume(v)),
                OsdAction::Ring(to) => {
                    self.hint_ring(to);
                    self.choose_ring(to);
                }
                OsdAction::OpenSettings => {
                    self.hide_osd_after(Duration::ZERO);
                    self.open_sound_sheet();
                    continue;
                }
                OsdAction::Turn => {
                    self.withdraw_turn();
                    self.turn_as_held();
                    continue;
                }
                OsdAction::Used => {}
                OsdAction::Felt => self.feel(crate::feel::Feel::Point),
            }
            let st = &self.builtin_shell.system_status;
            let (volume, muted) = (st.volume, st.muted);
            if let Some(osd) = self.builtin_shell.osd.as_mut() {
                osd.follow(volume, muted);
            }
            self.keep_osd();
        }
    }

    /// Displays a brief text OSD toast pill above the dock (e.g. tablet screen / mode / dial).
    pub fn show_osd_toast(&mut self, text: &str) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        if let Some(old) = self.builtin_shell.osd_hide_timer.take() {
            self.handle.remove(old);
        }
        self.builtin_shell.osd_output = None;
        if let Some(osd) = self.builtin_shell.osd.as_mut() {
            osd.set_layout_anchor(None);
            osd.show_toast(text);
        }
        self.hide_osd_after(OSD_DISPLAY_DURATION);
        self.mark_dirty();
    }

    /// Opens the circular Radial Pie Menu centered on the stylus cursor.
    /// Falls back to the shared context menu if the radial layer hasn't initialized yet.
    pub fn open_tablet_quick_menu(&mut self, device_id: &str, entries: &[(String, String)]) {
        if !self.builtin_shell.is_enabled() || entries.is_empty() {
            return;
        }
        if self.builtin_shell.is_radial_menu_open() {
            self.close_tablet_radial_menu();
            return;
        }
        let loc = self.pointer.current_location();
        let out_match = self.space.outputs().find_map(|o| {
            let g = self.space.output_geometry(o)?;
            g.to_f64().contains(loc).then(|| (o.name(), g))
        });
        let (out_name, out_geo) = match out_match {
            Some((n, g)) => (Some(n), g),
            None => (None, self.builtin_shell.last_output_geo),
        };
        let local_x = (loc.x - out_geo.loc.x as f64).max(0.0) as f32;
        let local_y = (loc.y - out_geo.loc.y as f64).max(0.0) as f32;
        let scale = self.builtin_shell.last_scale;
        let labels: Vec<String> = entries.iter().map(|(l, _)| l.clone()).collect();
        let actions: Vec<String> = entries.iter().map(|(_, a)| a.clone()).collect();

        if let Some(rm) = self.builtin_shell.radial_menu.as_mut() {
            rm.open(
                &labels,
                local_x,
                local_y,
                out_geo.size.w.max(1) as f32,
                out_geo.size.h.max(1) as f32,
                scale,
            );
            self.builtin_shell.radial_output = out_name;
            self.builtin_shell.radial_origin = out_geo.loc;
            self.builtin_shell.radial_device_id = device_id.to_string();
            self.builtin_shell.radial_actions = actions;
            self.mark_dirty();
        }
    }

    /// Updates hovered slice in the Radial Pie Menu from global pointer/pen coordinates.
    pub fn update_tablet_radial_pointer(&mut self, global_loc: Point<f64, Logical>) {
        if !self.builtin_shell.is_radial_menu_open() {
            return;
        }
        let orig = self.builtin_shell.radial_origin;
        let lx = (global_loc.x - orig.x as f64) as f32;
        let ly = (global_loc.y - orig.y as f64) as f32;
        if let Some(rm) = self.builtin_shell.radial_menu.as_mut() {
            rm.update_pointer(lx, ly);
            self.mark_dirty();
        }
    }

    /// Closes the Radial Pie Menu without executing any slice.
    pub fn close_tablet_radial_menu(&mut self) {
        if let Some(rm) = self.builtin_shell.radial_menu.as_mut() {
            rm.close();
        }
        self.builtin_shell.radial_actions.clear();
        self.mark_dirty();
    }

    /// Confirms the currently hovered slice (used by flick-release or tap).
    /// Returns `true` if a slice was executed or `close_if_center` dismissed the menu.
    pub fn confirm_tablet_radial_menu(&mut self, close_if_center: bool) -> bool {
        if !self.builtin_shell.is_radial_menu_open() {
            return false;
        }
        let hovered = self
            .builtin_shell
            .radial_menu
            .as_ref()
            .map(|rm| rm.hovered())
            .unwrap_or(-1);
        if hovered < 0 {
            if close_if_center {
                self.close_tablet_radial_menu();
                return true;
            }
            return false;
        }
        let spec = self.builtin_shell.radial_actions.get(hovered as usize).cloned();
        let dev = self.builtin_shell.radial_device_id.clone();
        self.close_tablet_radial_menu();
        if let Some(spec) = spec {
            let parsed = favor_config::parse_tablet_action(&spec);
            self.fire_tablet_pulse(&dev, parsed, 0);
        }
        true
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
                // With the screen off first: nobody reads the sensors in this sleep.
                if !hibernate && self.pocket_asked_to_sleep() {
                    return;
                }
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
        // Above the text cursor when the program tells where it is; else above the dock.
        let caret = self.text_caret_on_output();
        self.builtin_shell.osd_output = caret.as_ref().map(|(name, _)| name.clone());
        if let Some(osd) = self.builtin_shell.osd.as_mut() {
            osd.set_layout_anchor(caret.map(|(_, a)| a));
            osd.show_layouts(&tiles, current);
        }
        // Gone as soon as the keys of the shortcut are let go (see `layout_osd_keys_released`);
        // the timer only covers a key that never comes up.
        self.builtin_shell.layout_osd_until_release = true;
        self.hide_osd_after(OSD_DISPLAY_DURATION);
        self.mark_dirty();
    }

    /// The text cursor of the focused window: the monitor it is on and, relative to that monitor,
    /// its centre x, top, bottom, and the monitor's size.
    fn text_caret_on_output(&self) -> Option<(String, [f32; 5])> {
        use smithay::wayland::text_input::TextInputSeat;
        let (surface, rect) = self.seat.text_input().caret()?;
        let entry = self.wm.window_for_surface(&surface)?;
        let geo = entry.window.geometry();
        // A fullscreen window is drawn at its monitor's corner, wherever it was before.
        let fullscreen_at = self.space.outputs().find_map(|o| {
            self.active_fullscreen_on_output(o)
                .filter(|w| w.id() == entry.id)
                .and_then(|_| self.space.output_geometry(o))
                .map(|g| g.loc.to_f64())
        });
        let origin = match fullscreen_at {
            Some(loc) => loc,
            None => {
                let t = self.wm_window_transform(entry);
                let header = if entry.window.is_ssd() { crate::decorations::HEADER_BAR_HEIGHT } else { 0 };
                Point::from((t.rect.loc.x, t.rect.loc.y + header as f64)) - geo.loc.to_f64()
            }
        };
        let x = origin.x + rect.loc.x as f64 + rect.size.w as f64 / 2.0;
        let top = origin.y + rect.loc.y as f64;
        let bottom = top + rect.size.h.max(1) as f64;
        let (output, out) = self.space.outputs().find_map(|o| {
            let g = self.space.output_geometry(o)?;
            g.to_f64().contains(Point::from((x, (top + bottom) / 2.0))).then(|| (o.name(), g))
        })?;
        Some((
            output,
            [
                (x - out.loc.x as f64) as f32,
                (top - out.loc.y as f64) as f32,
                (bottom - out.loc.y as f64) as f32,
                out.size.w as f32,
                out.size.h as f32,
            ],
        ))
    }

    /// Every key is up again after a layout switch: the indicator leaves.
    pub fn layout_osd_keys_released(&mut self) {
        if std::mem::take(&mut self.builtin_shell.layout_osd_until_release) && self.builtin_shell.is_osd_visible() {
            // A moment to read it after a quick tap of the shortcut.
            self.hide_osd_after(Duration::from_millis(350));
        }
    }

    /// Lets the OSD leave after `delay`: its leaving animation first, then the layer goes down.
    fn hide_osd_after(&mut self, delay: Duration) {
        if let Some(old) = self.builtin_shell.osd_hide_timer.take() {
            self.handle.remove(old);
        }
        let token = self.handle.insert_source(Timer::from_duration(delay), |_, _, state| {
            if let Some(osd) = state.builtin_shell.osd.as_mut() {
                osd.begin_hide();
            }
            state.builtin_shell.layout_osd_until_release = false;
            state.mark_dirty();
            // The animation takes 240 ms.
            let done = state.handle.insert_source(Timer::from_duration(Duration::from_millis(280)), |_, _, state| {
                state.builtin_shell.osd_hide_timer = None;
                if let Some(osd) = state.builtin_shell.osd.as_mut() {
                    osd.finish_hide();
                }
                state.mark_dirty();
                TimeoutAction::Drop
            });
            state.builtin_shell.osd_hide_timer = done.ok();
            TimeoutAction::Drop
        });
        self.builtin_shell.osd_hide_timer = token.ok();
    }

    /// Handles hardware Volume Up / Volume Down keys with OSD feedback.
    pub fn handle_volume_step(&mut self, delta_pct: i32) {
        // During a call the keys are for the person at the far end.
        if let Some(volume) = self.calls.step_volume(delta_pct > 0) {
            return self.show_osd(OsdKind::Volume, volume, false);
        }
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
            self.brightness_by_hand(next);
        }
        if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
            worker.send(SysCommand::StepBrightness {
                delta_pct,
                show_osd: true,
            });
        }
    }

    /// Collects window summaries for the dock (ordered bottom-to-top in WM stacking order).
    /// Dialogs have no place of their own in the dock: what happens to them (the keyboard, a call
    /// for attention) shows on the window they belong to.
    pub fn shell_window_summaries(&self) -> Vec<WindowSummary> {
        let active_root = self.wm.active_window_id.map(|id| self.wm.root_owner_of(id));
        let urgent_roots: Vec<u64> = self
            .wm
            .windows
            .iter()
            .filter(|w| w.demands_attention && w.window.alive())
            .map(|w| self.wm.root_owner_of(w.id))
            .collect();
        self.wm
            .windows
            .iter()
            .filter(|w| w.window.alive() && self.wm.owner_of(w.id).is_none())
            // A minimized one must have a way back.
            .filter(|w| !w.skip_taskbar || w.minimized)
            .filter(|w| !w.dot)
            .map(|w| {
                let (app_id, title) = w.window.app_id_and_title();
                WindowSummary {
                    id: w.id,
                    app_id,
                    title,
                    workspace: w.workspace,
                    minimized: w.minimized,
                    focused: active_root == Some(w.id) && !w.minimized,
                    urgent: urgent_roots.contains(&w.id),
                }
            })
            .collect()
    }

    /// Returns `(ShellLayerId, top_left_global)` if `pos` hits an above-windows built-in shell
    /// layer (`ContextMenu`, `TopBar`, or visible `Dock`).
    /// A panel, the dock, a menu or the keyboard lies there; the desktop does not count.
    pub(crate) fn shell_above_windows_at(&self, pos: Point<f64, Logical>) -> bool {
        let Some((o, geo)) = self.space.outputs().filter_map(|o| self.space.output_geometry(o).map(|g| (o, g))).find(|(_, g)| g.to_f64().contains(pos)) else {
            return true;
        };
        self.osk_covers(pos) || self.shell_layer_under(o, geo, pos).is_some_and(|(l, _)| l != ShellLayerId::Desktop)
    }

    pub fn shell_layer_under(
        &self,
        output: &Output,
        output_geo: Rectangle<i32, Logical>,
        pos: Point<f64, Logical>,
    ) -> Option<(ShellLayerId, Point<f64, Logical>)> {
        if !self.builtin_shell.is_enabled() {
            return None;
        }
        // The open screenshot overlay takes its whole monitor, whichever one it is on.
        if self.builtin_shell.is_screenshot_ui_open()
            && !self.builtin_shell.is_locked()
            && !self.builtin_shell.is_power_menu_open()
        {
            let here = self.builtin_shell.screenshot_target_output.as_deref() == Some(output.name().as_str());
            return (here && output_geo.to_f64().contains(pos)).then(|| (ShellLayerId::Screenshot, output_geo.loc.to_f64()));
        }
        let primary = self.shell_primary_output_name();
        if !self.builtin_shell.is_panel_output(output, primary.as_deref()) {
            // A desktop context menu opened on this monitor.
            if let Some(menu) = self.builtin_shell.context_menu.as_ref() {
                let mo = self.builtin_shell.menu_origin();
                let (mx, my) = ((pos.x - mo.x as f64) as f32, (pos.y - mo.y as f64) as f32);
                if menu.is_open() && menu.hit_contains(mx, my) {
                    let wr = menu.window_rect();
                    let origin = Point::from((mo.x as f64 + wr.x as f64, mo.y as f64 + wr.y as f64));
                    return Some((ShellLayerId::ContextMenu, origin));
                }
            }
            if let Some(dock) = self.builtin_shell.side_dock_under(output, pos) {
                return Some(dock);
            }
            // The overview on another monitor takes its clicks (open a card / close).
            if self.builtin_shell.is_overview_open()
                && !self.builtin_shell.is_compact_menu()
                && !self.builtin_shell.is_installer_mode()
                && output_geo.to_f64().contains(pos)
            {
                self.builtin_shell.overview_pointer_side.set(true);
                self.builtin_shell.overview_side_pos.set((pos.x, pos.y));
                self.builtin_shell.overview_side_origin.set((output_geo.loc.x as f64, output_geo.loc.y as f64));
                return Some((ShellLayerId::Overview, output_geo.loc.to_f64()));
            }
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

        if let Some(c) = self.builtin_shell.call.as_ref().filter(|c| c.is_open() && !self.builtin_shell.call_closing) {
            let (x, y, w, h) = c.rect();
            let (cx, cy) = (local_x - x as f32, local_y - y as f32);
            if cx >= 0.0 && cy >= 0.0 && cx < w as f32 && cy < h as f32 {
                return Some((ShellLayerId::Call, output_geo.loc.to_f64() + Point::from((f64::from(x), f64::from(y)))));
            }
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
            self.builtin_shell.overview_pointer_side.set(false);
            self.builtin_shell.overview_primary_origin.set((output_geo.loc.x as f64, output_geo.loc.y as f64));
            return Some((ShellLayerId::Overview, output_geo.loc.to_f64()));
        }

        // -1. Built-in LockScreen captures the entire primary output exclusively, but for the card of a pen.
        if self.builtin_shell.is_locked() {
            if let Some(l) = self.builtin_shell.pen_card_layer().filter(|l| l.contains(local_x, local_y)) {
                let wr = l.window_rect();
                return Some((ShellLayerId::PenCard, output_geo.loc.to_f64() + Point::from((f64::from(wr.x), f64::from(wr.y)))));
            }
            if local_x >= 0.0
                && local_x < output_geo.size.w as f32
                && local_y >= 0.0
                && local_y < output_geo.size.h as f32
            {
                return Some((ShellLayerId::LockScreen, output_geo.loc.to_f64()));
            }
            return None;
        }

        // The card that teaches the gestures lies above all.
        if let Some(t) = self.builtin_shell.tour.as_ref() {
            let at = self.builtin_shell.tour_at;
            if t.card_contains(local_x - at.x as f32, local_y - at.y as f32) {
                return Some((ShellLayerId::Tour, (output_geo.loc + at).to_f64()));
            }
        }

        if let Some(l) = self.builtin_shell.sound_sheet_layer().filter(|l| !l.is_leaving()) {
            // Everything beside it closes it.
            let wr = l.window_rect();
            return Some((ShellLayerId::SoundSheet, output_geo.loc.to_f64() + Point::from((f64::from(wr.x), f64::from(wr.y)))));
        }

        if let Some(l) = self.builtin_shell.record_panel_layer().filter(|l| self.builtin_shell.record_panel_takes_all() || l.contains(local_x, local_y)) {
            let wr = l.window_rect();
            return Some((ShellLayerId::RecordPanel, output_geo.loc.to_f64() + Point::from((f64::from(wr.x), f64::from(wr.y)))));
        }

        if let Some(l) = self.builtin_shell.pen_card_layer().filter(|l| l.contains(local_x, local_y)) {
            let wr = l.window_rect();
            return Some((ShellLayerId::PenCard, output_geo.loc.to_f64() + Point::from((f64::from(wr.x), f64::from(wr.y)))));
        }

        if let Some(l) = self.builtin_shell.clip_card_layer().filter(|l| l.contains(local_x, local_y)) {
            let wr = l.window_rect();
            return Some((ShellLayerId::ClipCard, output_geo.loc.to_f64() + Point::from((f64::from(wr.x), f64::from(wr.y)))));
        }

        if let Some(l) = self.builtin_shell.shot_card_layer().filter(|l| l.contains(local_x, local_y)) {
            let wr = l.window_rect();
            return Some((ShellLayerId::ShotCard, output_geo.loc.to_f64() + Point::from((f64::from(wr.x), f64::from(wr.y)))));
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

        if let Some(osd) = self.builtin_shell.osd.as_ref().filter(|o| (o.is_panel() || o.is_turn()) && o.panel_rect().contains(local_x, local_y)) {
            let wr = osd.window_rect();
            return Some((ShellLayerId::Volume, output_geo.loc.to_f64() + Point::from((f64::from(wr.x), f64::from(wr.y)))));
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
            let mo = self.builtin_shell.menu_origin();
            let (mx, my) = ((pos.x - mo.x as f64) as f32, (pos.y - mo.y as f64) as f32);
            if menu.is_open() && menu.hit_contains(mx, my) {
                let wr = menu.window_rect();
                let origin = Point::from((mo.x as f64 + wr.x as f64, mo.y as f64 + wr.y as f64));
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
        if !self.builtin_shell.top_bar_off
            && local_x >= 0.0
            && local_x < output_geo.size.w as f32
            && local_y >= 0.0
            && local_y < bar_height() as f32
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

        // 3. Dock (when not hidden; stays interactive during Overview, but not under the sheet).
        let under_sheet = self.builtin_shell.is_overview_open()
            && self.builtin_shell.sheet_rect_now().is_some_and(|r| r.contains(local_x, local_y));
        if !self.builtin_shell.dock_fully_hidden() && !under_sheet {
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
            self.builtin_shell.overview_pointer_side.set(false);
            self.builtin_shell.overview_primary_origin.set((output_geo.loc.x as f64, output_geo.loc.y as f64));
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
        let _ = output;
        let local_x = pos.x - output_geo.loc.x as f64;
        let local_y = pos.y - output_geo.loc.y as f64;
        if local_x >= 0.0
            && local_x < output_geo.size.w as f64
            && local_y >= 0.0
            && local_y < output_geo.size.h as f64
        {
            // One desktop layer spans every monitor.
            Some((ShellLayerId::Desktop, self.builtin_shell.desktop_union().loc.to_f64()))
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
        if let Some(there) = self.bubble_spot(window_id) {
            return there;
        }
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
        for dock in self.builtin_shell.all_docks_mut() {
            dock.trigger_accept_pulse(window_id, app_id, now);
        }
    }

    fn open_game_bar(&mut self) {
        self.spawn_shell_command(&["favor-gamebar".into(), "--show".into()]);
    }

    /// Fingers need a way to the game bar: a game is in front. Android does not say which programs
    /// are games; one that takes the whole screen counts.
    fn game_under_fingers(&self) -> bool {
        if !self.tablet_mode.is_on() || !self.wm.settings.gaming.gamebar_enabled {
            return false;
        }
        self.wm.active_window().filter(|w| !w.minimized).is_some_and(|w| self.is_game_window(w))
    }

    pub(crate) fn is_game_window(&self, w: &crate::wm::WmWindow) -> bool {
        let (app, _) = w.window.app_id_and_title();
        let kinds = self
            .builtin_shell
            .dock()
            .and_then(|d| favor_shell::apps::for_window(d.catalog(), &app))
            .map_or(&[][..], |a| a.categories.as_slice());
        is_game(&app, kinds, w.fullscreen_on.is_some())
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

    /// Where the windows of the active workspace lie, on all monitors.
    fn active_window_rects(&self) -> Vec<Rectangle<i32, Logical>> {
        let active_ws = self.wm.workspaces.active();
        self.wm
            .windows
            .iter()
            .filter(|w| w.workspace == active_ws && !w.minimized && w.window.alive())
            // Under a finger a small picture makes room for the dock, not the dock for it.
            .filter(|w| w.pip.is_none() || !self.tablet_mode.is_on())
            .map(|w| Rectangle::new(self.space.element_location(&w.window).unwrap_or(w.location), w.window.geometry().size))
            .filter(|r| r.size.w > 0 && r.size.h > 0)
            .collect()
    }

    /// Re-evaluates smart-hide / auto-hide state for the dock based on active workspace windows,
    /// pointer edge proximity, dock hover, and open context menus.
    pub fn sync_dock_visibility(&mut self) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        self.pip_heed_home();
        self.sync_side_docks_visibility();
        let Some(dock) = self.builtin_shell.dock.as_ref() else {
            return;
        };
        let visibility = dock.visibility();
        let resting = dock.resting_rect();
        // A finger that is gone is nowhere, whatever it touched last.
        let away = self.tablet_mode.is_on() && self.finger.is_away();
        let pointer_in_dock = dock.pointer_inside() && !away;
        let pointer_near_edge = self.builtin_shell.pointer_near_dock_edge && !away;
        let menu_open = (matches!(
            self.builtin_shell.active_menu,
            Some(ActiveContextMenu::Dock { .. } | ActiveContextMenu::DockOwn)
        ) && self.builtin_shell.is_context_menu_open())
            || self.builtin_shell.is_dock_preview_open();

        let out_geo = self.builtin_shell.last_output_geo;
        let active_rects: Vec<RectF> = self
            .active_window_rects()
            .into_iter()
            .map(|r| RectF::new((r.loc.x - out_geo.loc.x) as f32, (r.loc.y - out_geo.loc.y) as f32, r.size.w as f32, r.size.h as f32))
            .collect();

        let want_hidden = if self.builtin_shell.is_overview_open()
            || self.builtin_shell.has_dock_drop_slot()
            || self.builtin_shell.fullscreen_peek.is_some()
            || self.nav_wants_dock()
            || dock.is_calling_attention()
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
        let front = self.wm.active_window().map(|w| w.window.app_id_and_title().0);
        let front = front.map(|app| self.program_of_window(&app)).unwrap_or_default();

        let mut dirty = false;
        if let Some(bar) = self.builtin_shell.top_bar_mut() {
            bar.set_front(&front.0, &front.1);
            if bar.update_wm_state(active_ws, ws_count, &active_app, &layout_short) {
                dirty = true;
            }
        }
        for dock in self.builtin_shell.all_docks_mut() {
            if dock.sync_windows(&summaries, now) {
                dirty = true;
            }
        }
        // After the dock, which has read the programs anew if they changed.
        let game = self.game_under_fingers();
        dirty |= self.builtin_shell.top_bar_mut().is_some_and(|bar| bar.set_game(game));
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
        if self.pin_refuses() {
            return;
        }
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
        // With nothing open there is only the way to all programs.
        let initial_mode = if self.tablet_mode.is_on() && !self.nav_has_cards() { 1 } else { initial_mode };
        let sheet = initial_mode == 1 && self.tablet_mode.is_on();
        self.nav_opens_overview();
        self.overview_changes_kind(sheet);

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
        self.builtin_shell.overview_open_folder = None;
        self.builtin_shell.overview_pending_folder = None;
        self.builtin_shell.overview_drag_app_id = None;
        let p = self.builtin_shell.overview_progress();

        self.builtin_shell.overview_side_snap = true;
        let compact = self.compact_menu_bottom(initial_mode);
        if let Some(ov) = self.builtin_shell.overview_mut() {
            ov.set_sheet(sheet);
            ov.set_compact(compact);
            ov.prepare_open(initial_mode);
            ov.set_progress(p);
            ov.set_apps_progress(target_apps as f32);
        }
        self.sync_overview_state();
        self.nav_row_to_cards();

        self.shell_takes_keys(ShellLayerId::Overview);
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

    /// The sheet and the open programs are drawn by one layer: what is still on its way out makes
    /// room for the other.
    fn overview_changes_kind(&mut self, sheet: bool) {
        let shell = &mut self.builtin_shell;
        if shell.is_overview_visible() && shell.is_sheet() != sheet && self.tablet_mode.is_on() {
            shell.overview_spring.set_immediate(0.0);
        }
    }

    /// Closes Overview with 300 ms spring-back animation.
    pub fn close_overview(&mut self, restore_focus: bool) {
        if !self.builtin_shell.overview_open {
            return;
        }
        self.builtin_shell.overview_open = false;
        self.builtin_shell.overview_gesture_active = false;
        self.builtin_shell.overview_side_hover = None;
        self.builtin_shell.overview_side_drag = None;
        self.builtin_shell.overview_drop_output = None;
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
        if self.pin_refuses() {
            return;
        }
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
        // Tablet mode: one goes down, then the other comes.
        if self.tablet_mode.is_on() && self.builtin_shell.is_overview_open() {
            if self.builtin_shell.is_sheet() != (mode == 1) {
                self.close_overview(true);
                if mode == 1 || self.nav_has_cards() {
                    self.nav_opens_next(mode);
                }
            }
            return;
        }
        let target = if mode == 1 { 1.0 } else { 0.0 };
        let animate = self.wm.animations_enabled();
        self.builtin_shell
            .overview_apps_spring
            .set_target(target, animate);
        self.builtin_shell.overview_apps_last_anim_time = None;
        self.builtin_shell.overview_open_folder = None;
        self.builtin_shell.overview_pending_folder = None;
        self.builtin_shell.overview_drag_app_id = None;
        let ap = self.builtin_shell.overview_apps_progress();
        let compact = self.builtin_shell.is_compact_menu();
        if let Some(ov) = self.builtin_shell.overview_mut() {
            // From the compact menu to the windows: the full-screen overview.
            if mode == 0 && compact {
                ov.set_compact(None);
            }
            ov.set_mode(mode);
            ov.set_apps_progress(ap);
        }
        self.mark_dirty();
    }

    /// Bottom edge of the «Компакт» menu card when it is the style and the programs open
    /// (above a bottom dock, else near the screen's bottom).
    fn compact_menu_bottom(&self, mode: i32) -> Option<f32> {
        if mode != 1 || self.tablet_mode.is_on() || self.wm.settings.dock.menu != favor_config::MenuStyle::Compact {
            return None;
        }
        let h = self.builtin_shell.last_output_geo.size.h as f32;
        let dock_top = self
            .builtin_shell
            .dock()
            .filter(|d| d.position() == favor_config::DockPosition::Bottom && !self.builtin_shell.dock_fully_hidden())
            .map(|d| d.top_edge());
        Some(dock_top.unwrap_or(h) - 12.0)
    }

    /// Starts an interactive 1:1 touchpad vertical gesture for Overview / App Grid.
    /// Returns `(start_stage, start_progress, start_apps_progress)` if Overview is available.
    pub fn begin_overview_gesture(&mut self) -> Option<(OverviewStage, f64, f64)> {
        self.begin_overview_gesture_in(false)
    }

    /// `sheet`: all programs of tablet mode, pulled up from the bottom edge.
    pub(crate) fn begin_overview_gesture_in(&mut self, sheet: bool) -> Option<(OverviewStage, f64, f64)> {
        if self.pin_refuses() {
            return None;
        }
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
        if stage == OverviewStage::Desktop {
            self.overview_changes_kind(sheet);
        }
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
            self.builtin_shell.overview_side_snap = true;
            if let Some(ov) = self.builtin_shell.overview_mut() {
                ov.set_sheet(sheet);
                if sheet {
                    ov.set_compact(None);
                }
                ov.prepare_open(i32::from(sheet));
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
                self.shell_takes_keys(ShellLayerId::Overview);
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

        // Windows on the other monitors stay there: arranged on their own screen (GNOME).
        let primary = self.shell_primary_output_name();
        let outputs: Vec<(String, Rectangle<i32, Logical>)> = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o).map(|g| (o.name(), g)))
            .collect();
        // A minimized window belongs to the monitor it was minimized on, like an open one.
        let side_of = |w: &crate::wm::WmWindow| -> Option<String> {
            let r = w.frame_rect();
            let c = Point::<i32, Logical>::from((r.loc.x + r.size.w / 2, r.loc.y + r.size.h / 2));
            outputs
                .iter()
                .find(|(_, g)| g.contains(c))
                .map(|(n, _)| n.clone())
                .filter(|n| primary.as_deref().is_some_and(|p| p != n))
        };
        let mut side: Vec<(String, u64, (f32, f32))> = Vec::new();
        for w in self.wm.overview_windows_on_workspace(active_ws) {
            if let Some(out) = side_of(w) {
                if let Some(size) = crate::wm::overview_window_card_size(w.frame_rect().size, w.minimized) {
                    side.push((out, w.id, size));
                }
            }
        }
        side.sort_by_key(|(_, id, _)| *id);
        let mut side_rects = Vec::new();
        for (name, geo) in &outputs {
            let mine: Vec<&(String, u64, (f32, f32))> = side.iter().filter(|(o, _, _)| o == name).collect();
            if mine.is_empty() {
                continue;
            }
            let (w, h) = (geo.size.w.max(1) as f32, geo.size.h.max(1) as f32);
            let margin = (w * 0.06).clamp(40.0, 110.0);
            let area = favor_shell::overview::Rect::new(margin, 72.0, (w - 2.0 * margin).max(80.0), (h - 144.0).max(80.0));
            let sizes: Vec<(f32, f32)> = mine.iter().map(|(_, _, s)| *s).collect();
            let arranged = favor_shell::overview::arrange(&sizes, area, favor_shell::overview::OVERVIEW_WINDOW_GAP);
            for ((_, id, _), r) in mine.into_iter().zip(arranged) {
                side_rects.push((
                    *id,
                    name.clone(),
                    Rectangle::new(
                        Point::from((geo.loc.x as f64 + f64::from(r.x), geo.loc.y as f64 + f64::from(r.y))),
                        Size::from((f64::from(r.w).max(1.0), f64::from(r.h).max(1.0))),
                    ),
                ));
            }
        }
        self.builtin_shell.set_side_targets(side_rects);

        let mut win_inputs: Vec<OverviewWindowInput> = self
            .wm
            .overview_windows_on_workspace(active_ws)
            .filter(|w| side_of(w).is_none())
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
        if self.tablet_mode.is_on() {
            // The latest first, as they stand in the row under the finger.
            let order = self.nav_card_order();
            win_inputs.sort_by_key(|w| order.iter().position(|id| *id == w.id).unwrap_or(usize::MAX));
        } else {
            // Keep stable card order left-to-right by window ID so hovering/closing doesn't shuffle cards.
            win_inputs.sort_by_key(|w| w.id);
        }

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

        let mut emptied = false;
        if let Some(ov) = self.builtin_shell.overview_mut() {
            let had = !ov.row_stops().is_empty();
            ov.sync_windows(&win_inputs);
            ov.sync_workspaces(active_ws, &ws_entries);
            emptied = ov.is_row() && had && win_inputs.is_empty() && ws_count < 2;
        }
        // The last card is gone: the desktop is what is left.
        if emptied && self.builtin_shell.is_overview_open() {
            self.close_overview(false);
        }
        self.nav_cards_rest();
    }

    /// Records where every monitor is (the panel's first) for the desktop that spans them.
    pub fn refresh_desktop_screens(&mut self) {
        self.refresh_screenshot_output();
        let primary = self.shell_primary_output_name();
        let mut screens: Vec<(String, Rectangle<i32, Logical>)> = self
            .space
            .outputs()
            .filter_map(|o| Some((o.name(), self.space.output_geometry(o)?)))
            .collect();
        // Mirrored monitors share a place: one desktop for them.
        let mut seen = Vec::new();
        screens.retain(|(_, r)| {
            let dup = seen.contains(&r.loc);
            seen.push(r.loc);
            !dup
        });
        screens.sort_by_key(|(n, r)| (primary.as_deref() != Some(n.as_str()), r.loc.x, r.loc.y));
        self.builtin_shell.side_docks_of(&screens, primary.as_deref());
        if screens != self.builtin_shell.desktop_screens {
            self.builtin_shell.desktop_screens = screens;
            self.mark_dirty();
        }
    }

    /// Finds the windows pressed against the top panel (their top edge at the panel's bottom),
    /// topmost first, for the panel tint; repaints when the set changes.
    pub fn update_panel_touch(&mut self) {
        let mut touch = Vec::new();
        let primary = self.shell_primary_output_name();
        let panel = self.space.outputs().find_map(|o| {
            let r = self.builtin_shell.top_bar_glass_rect(o, primary.as_deref())?;
            Some((self.space.output_geometry(o)?, r))
        });
        if let Some((geo, bar)) = panel.filter(|_| {
            !self.builtin_shell.is_overview_visible() && !self.is_session_locked()
        }) {
            let bottom = geo.loc.y as f64 + bar.loc.y + bar.size.h;
            let active_ws = self.wm.workspaces.active();
            let (ox0, ox1) = (geo.loc.x as f64, (geo.loc.x + geo.size.w) as f64);
            for w in self.wm.visible_windows_on_workspace(active_ws).collect::<Vec<_>>().into_iter().rev() {
                if w.minimized || !w.window.alive() || !w.placed || w.anim.is_some() {
                    continue;
                }
                let r = w.visual_transform().rect;
                let (x0, x1) = (r.loc.x.max(ox0), (r.loc.x + r.size.w).min(ox1));
                if x1 - x0 < 8.0 {
                    continue;
                }
                // Pressed against the panel: its top within a few pixels of the panel's bottom.
                if r.loc.y >= geo.loc.y as f64 && r.loc.y <= bottom + 6.0 {
                    touch.push((w.id, x0, x1));
                }
            }
        }
        if touch != self.wm.panel_touch {
            self.wm.panel_touch = touch;
            self.mark_dirty();
        }
        self.advance_panel_tint();
    }

    /// Fades the panel tint of each window in and out (the panel never changes color at once).
    fn advance_panel_tint(&mut self) {
        /// Seconds for a full fade.
        const FADE: f32 = 0.26;
        let now = std::time::Instant::now();
        let dt = self.wm.panel_tint_at.replace(now).map_or(0.0, |at| (now - at).as_secs_f32().min(0.1));
        let step = if self.builtin_shell.theme_animations { dt / FADE } else { 1.0 };
        let mut moving = false;
        for (id, x0, x1) in &self.wm.panel_touch {
            match self.wm.panel_tint.iter_mut().find(|t| t.0 == *id) {
                Some(t) => {
                    (t.1, t.2) = (*x0, *x1);
                    if t.3 < 1.0 {
                        t.3 = (t.3 + step).min(1.0);
                        moving = true;
                    }
                }
                None => {
                    // The first step starts the clock: strength grows from the next frame on.
                    self.wm.panel_tint.push((*id, *x0, *x1, if step >= 1.0 { 1.0 } else { 0.0 }));
                    moving = true;
                }
            }
        }
        let touch = &self.wm.panel_touch;
        let before = self.wm.panel_tint.len();
        for t in self.wm.panel_tint.iter_mut().filter(|t| !touch.iter().any(|(id, ..)| *id == t.0)) {
            t.3 -= step;
            moving = true;
        }
        self.wm.panel_tint.retain(|t| t.3 > 0.0 || touch.iter().any(|(id, ..)| *id == t.0));
        // Same order as the windows: topmost first, fading ones below.
        let order = |id: u64| touch.iter().position(|(t, ..)| *t == id).unwrap_or(usize::MAX);
        self.wm.panel_tint.sort_by_key(|t| order(t.0));
        if moving || before != self.wm.panel_tint.len() {
            self.mark_dirty();
        } else {
            self.wm.panel_tint_at = None;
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
        // By use, not by who lies on top: a window kept above the others is not the last one used.
        let mut recent: Vec<_> = self.wm.windows.iter().rev().collect();
        recent.sort_by_key(|w| std::cmp::Reverse(w.used));
        for minimized_pass in [false, true] {
            for win in &recent {
                let minimized = win.minimized && !win.minimized_itself;
                if !win.window.alive() || minimized != minimized_pass {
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
            self.shell_takes_keys(ShellLayerId::WindowSwitcher);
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
            self.pointer_follows_to_fullscreen();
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

        let top_rect = Rectangle::new((0, 0).into(), (logical_w as i32, bar_height()).into());
        if let Some(bar) = self.builtin_shell.top_bar.as_mut() {
            bar.resize(logical_w, scale);
        }
        if let Some(backing) = self.builtin_shell.top_bar_backing.as_mut() {
            backing.set_logical_rect(top_rect);
        }

        self.refresh_desktop_screens();
        self.builtin_shell.sync_desktop_geometry(logical_w, logical_h, scale);
        let desk_rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());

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
        if let Some(c) = self.builtin_shell.call.as_mut() {
            c.resize(logical_w, logical_h, scale);
        }
        if !self.builtin_shell.is_screenshot_ui_open() {
            self.builtin_shell.place_screenshot_ui();
        }

        self.sync_dock_visibility();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Tablet mode is changing: the dock takes the next size on its way.
    pub(crate) fn apply_dock_icon_size(&mut self, size: u32) {
        let mut settings = self.wm.settings.as_shown();
        settings.dock.icon_size = size;
        let summaries = self.shell_window_summaries();
        let now: Duration = self.clock.now().into();
        if let Some(dock) = self.builtin_shell.dock.as_mut() {
            dock.apply_settings(&settings);
            dock.sync_windows(&summaries, now);
            let rect = dock_logical_rect(dock);
            if let Some(backing) = self.builtin_shell.dock_backing.as_mut() {
                backing.set_logical_rect(rect);
            }
        }
        self.builtin_shell.side_docks_take_settings(&settings, &summaries, now);
    }

    /// Applies updated `favor_config::Settings` to all built-in shell layers and re-layouts windows
    /// when dock exclusive zones change.
    pub fn on_shell_settings_changed(&mut self) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        // The shell may have been idle for a long time: bring its animation clock to now first,
        // or an animation started by the new settings (the desktop gliding after the top bar,
        // the dock changing style) would count from the old time and end at once.
        update_timers_and_animations();
        self.sync_tablet_mode();
        self.sync_ring();
        favor_shell::set_text(self.wm.settings.text_scale());
        if favor_shell::set_elements(self.wm.settings.elements_scale()) {
            let output = self.space.outputs().find(|o| Some(o.name()) == self.builtin_shell.output_name).cloned();
            if let Some(output) = output {
                self.sync_shell_output_geometry(&output);
            }
        }
        let mut settings = self.wm.settings.as_shown();
        // The dock grows and shrinks step by step (`apply_dock_icon_size`).
        settings.dock.icon_size = self.tablet_mode.dock_icon().unwrap_or(settings.dock.icon_size);
        let root = self.wm.config_root().to_path_buf();
        let summaries = self.shell_window_summaries();
        let now: Duration = self.clock.now().into();
        self.update_night_light();
        self.builtin_shell.notify_history.keep_log(self.wm.settings.notifications.history);
        // Dock style or side, top bar off or on: everything flies to its new place.
        self.builtin_shell.begin_morph(&settings);

        if let Some(bar) = self.builtin_shell.top_bar_mut() {
            bar.apply_settings(&settings);
        }
        self.builtin_shell.top_bar_off = !settings.dock.top_bar;
        if !self.builtin_shell.is_installer_mode() {
            self.wm.top_panel_height = top_panel_height(&settings);
        }
        if let Some(desk) = self.builtin_shell.desktop_mut() {
            desk.apply_settings(&settings, &root);
            desk.set_dock_insets(dock_desktop_insets(&settings.dock, settings.desktop.tablet_mode));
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
        self.builtin_shell.side_docks_take_settings(&settings, &summaries, now);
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
        if let Some(rm) = self.builtin_shell.radial_menu.as_mut() {
            rm.apply_settings(&settings);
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

        // The top bar (on every monitor) turned on or off, or the dock reserves another strip:
        // maximized and snapped windows on every monitor take the new free area, a title bar
        // never stays under the top bar.
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        for output in &outputs {
            self.wm_relayout_for_work_area_change(output);
        }
        self.ensure_desktop_inotify_watcher();
        self.watch_privacy_feed();
        self.sync_panel_signs();
        self.ensure_desktop_bg_ping();
        self.sync_dock_visibility();
        self.schedule_pointer_focus_refresh();
        self.schedule_shell_clock_timer();
        self.sync_shell_slint_timer();
        self.mark_dirty();
    }

    /// The signs of the top bar that do not come from the settings: who uses the camera, the
    /// microphone and the screen (`favor-privacy` writes the file), and whether captions run.
    pub fn sync_panel_signs(&mut self) {
        let feed = Path::new(favor_config::privacy::FEED);
        let (sensors, uses) = if self.wm.settings.privacy.show_topbar_indicators {
            (favor_config::privacy::sensors_now(feed), favor_config::privacy::uses_now(feed))
        } else {
            Default::default()
        };
        let sensors = self.privacy_seen(sensors, uses);
        let captions = self.space.outputs().any(|o| smithay::desktop::layer_map_for_output(o).layers().any(|l| l.namespace() == "favor-captions"));
        if let Some(bar) = self.builtin_shell.top_bar_mut() {
            bar.set_privacy_sensors(sensors);
            bar.set_captions(captions);
        }
        self.sync_shell_slint_timer();
        self.mark_dirty();
    }

    /// Follows the file of `favor-privacy`: it is replaced as a whole at every change.
    fn watch_privacy_feed(&mut self) {
        if self.builtin_shell.privacy_watch || !self.builtin_shell.is_enabled() {
            return;
        }
        let feed = Path::new(favor_config::privacy::FEED);
        let (Some(dir), Some(name)) = (feed.parent(), feed.file_name()) else { return };
        let Ok(fd) = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC) else { return };
        if inotify::add_watch(&fd, dir, inotify::WatchFlags::MOVED_TO | inotify::WatchFlags::DELETE).is_err() {
            return;
        }
        let source = Generic::new(fd, Interest::READ, Mode::Level);
        let added = self.handle.insert_source(source, move |_, fd, data| {
            let mut buf = [MaybeUninit::<u8>::uninit(); 4096];
            let mut reader = inotify::Reader::new(&*fd, &mut buf);
            let mut ours = false;
            while let Ok(e) = reader.next() {
                ours |= e.file_name().is_some_and(|n| n.to_bytes() == name.as_encoded_bytes());
            }
            if ours {
                data.sync_panel_signs();
            }
            Ok(PostAction::Continue)
        });
        self.builtin_shell.privacy_watch = added.is_ok();
        tell_screen_lock(self.builtin_shell.locked);
        self.sync_panel_signs();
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
        self.refresh_always_on();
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

        if self.builtin_shell.locked {
            let now = std::time::Instant::now();
            let look = self.builtin_shell.lock_screen.as_ref().map(LockScreenLayer::finger_look).unwrap_or_default();
            self.builtin_shell.finger_light.forget_asked();
            if self.builtin_shell.finger_light.follow(look, now) {
                use favor_shell::lock_bio::FingerLook;
                match look {
                    FingerLook::Right => self.feel(crate::feel::Feel::Go),
                    FingerLook::Wrong => self.feel(crate::feel::Feel::Hold),
                    FingerLook::Reading | FingerLook::Away => {}
                }
                progressed = true;
            }
            progressed |= self.builtin_shell.theme_animations && self.builtin_shell.finger_light.is_active(now);
        } else {
            progressed |= self.builtin_shell.finger_light.tick(std::time::Instant::now());
        }
        progressed |= self.builtin_shell.pen_wave.moves(std::time::Instant::now());
        // Lock / unlock effect: windows fade against the lock screen.
        match self.builtin_shell.lock_fx_state() {
            Some((_, windows, _, done)) => {
                crate::render::set_windows_fade(windows);
                if done {
                    self.builtin_shell.lock_fx = None;
                    self.builtin_shell.finger_light.stop();
                    crate::render::set_windows_fade(1.0);
                }
                progressed = true;
            }
            None => crate::render::set_windows_fade(1.0),
        }

        progressed |= self.builtin_shell.tick_side_docks(now);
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

        if self.builtin_shell.is_overview_visible() {
            let mut felt = false;
            if let Some(ov) = self.builtin_shell.overview_mut() {
                if ov.tick_cards() {
                    progressed = true;
                }
                felt = ov.take_felt();
            }
            if felt {
                self.feel(crate::feel::Feel::Point);
            }
            if self.builtin_shell.tick_side_cards() {
                progressed = true;
            }
            if self.builtin_shell.overview().is_some_and(OverviewLayer::has_actions) {
                self.drain_shell_actions();
            }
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
        self.builtin_shell.overview_open_folder = None;
        self.builtin_shell.overview_pending_folder = None;
        self.builtin_shell.overview_drag_app_id = None;
        }

        if let Some(dock) = self.builtin_shell.dock_mut() {
            let scrolled = dock.is_scrolling();
            if dock.tick_bounce(now) {
                progressed = true;
            }
            if scrolled {
                // Another icon came under the pointer, or under the one that is carried.
                self.sync_dock_preview_hover();
                self.queue_shell_actions();
            }
        }
        // A program came over the open folder: back on the desktop it is closed.
        if self.wm.active_window_id.and_then(|id| self.wm.window_by_id(id)).is_some_and(|w| !w.minimized) {
            self.close_desktop_folder();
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

        if let Some(ref mut tween) = self.builtin_shell.menu_anim {
            progressed |= tween.advance(now);
            if tween.is_finished() {
                self.builtin_shell.menu_anim = None;
                progressed |= std::mem::take(&mut self.builtin_shell.menu_closing);
            }
        }

        progressed |= self.popover_pull_tick(now);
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
                    self.snooze_closing_list();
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

        progressed |= self.call_moves(now);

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
        self.spawn_shell_command_on_gpu(app_id, argv, None);
    }

    /// [`Self::spawn_shell_command_with_id`] on the graphics card picked for this launch
    /// (`auto` or `vvvv:dddd`); `None` = the program's own choice or the default card.
    pub fn spawn_shell_command_on_gpu(&mut self, app_id: Option<&str>, argv: &[String], gpu: Option<&str>) {
        let Some(orig_program) = argv.first() else {
            return;
        };
        if orig_program.is_empty() {
            return;
        }
        if let Some(blocked) = favor_fileops::trust_apps::instead(argv) {
            return self.spawn_shell_command_on_gpu(Some("favor-win"), &blocked, None);
        }
        let exec_name = crate::launch_fx::exec_name_from_argv(argv);
        let launch_id = app_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&exec_name)
            .to_string();
        // "Run as administrator": the same launch behind `favor-admin`, which asks first.
        if gpu == Some(favor_fileops::apps::AS_ADMIN) {
            let wrapped = favor_fileops::apps::admin_argv(argv);
            return self.spawn_shell_command_on_gpu(app_id, &wrapped, None);
        }
        // Another version of the program (FavorOS, Flathub, a container): kept and started.
        if let Some((program, place)) = gpu.and_then(|g| g.strip_prefix(favor_config::versions::CHOICE_PREFIX)).and_then(|g| g.rsplit_once(':')) {
            let argv = ["favor-box", "open-app", program, place].map(String::from);
            return self.spawn_shell_command_on_gpu(app_id, &argv, None);
        }
        info!(program = %orig_program, args = ?&argv[1..], "Launching application from built-in shell");
        // Settings → Storage tells which programs have not been opened for long.
        if let Some(id) = app_id.map(|i| i.trim().to_string()).filter(|_| self.builtin_shell.command_launcher.is_none()) {
            std::thread::spawn(move || favor_config::opened::note(&favor_config::favor_root(), &id));
        }
        // Flatpak apps run as the desktop user (see favor-box as-user).
        let user_argv = favor_fileops::apps::as_user_argv(argv);
        let program = &user_argv[0];
        let gpu_env = favor_fileops::apps::gpu_env(argv, &[app_id.unwrap_or(""), orig_program.as_str()], gpu);
        if let Some(launcher) = self.builtin_shell.command_launcher.as_mut() {
            launcher(&user_argv);
            self.start_launch_feedback(launch_id, exec_name);
            return;
        }

        // For external native Linux binaries/installers launched from the App Menu or Dock,
        // run dependency check & runtime missing-library detection on a background thread so
        // the compositor never blocks and the user gets the "Resolve dependencies" dialog.
        if let Some(exe_path) = resolve_external_linux_exe(orig_program) {
            if std::path::Path::new("/usr/bin/favor-pkg").exists()
                && std::path::Path::new("/usr/bin/favor-box").exists()
            {
                let socket_name = self.socket_name.clone();
                let launch_argv = user_argv.clone();
                self.start_launch_feedback(launch_id, exec_name);
                std::thread::spawn(move || {
                    spawn_with_dep_watch(&exe_path, &launch_argv, &socket_name, &gpu_env);
                });
                return;
            }
        }

        match Command::new(program)
            .args(&user_argv[1..])
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "favor")
            .env("GNOME_DESKTOP_SESSION_ID", "this-is-deprecated")
            .envs(gpu_env)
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
        let (spec, icon) = match self.builtin_shell.desktop() {
            Some(desk) => (desk.build_context_menu(local_x, local_y, can_paste), desk.menu_icon(local_x, local_y)),
            None => return,
        };
        // Desktop coordinates → the monitor under them; the menu opens there.
        let union = self.builtin_shell.desktop_union();
        let global = Point::<i32, Logical>::from((
            union.loc.x + local_x.round() as i32,
            union.loc.y + local_y.round() as i32,
        ));
        let screen = self
            .builtin_shell
            .desktop_screens
            .iter()
            .map(|(_, r)| *r)
            .find(|r| r.contains(global))
            .unwrap_or(self.builtin_shell.last_output_geo);
        let (local_x, local_y) = ((global.x - screen.loc.x) as f32, (global.y - screen.loc.y) as f32);
        let (dx, dy) = ((union.loc.x - screen.loc.x) as f32, (union.loc.y - screen.loc.y) as f32);
        let scale = self.builtin_shell.last_scale;
        self.builtin_shell.menu_origin = Some(screen.loc);
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.open_with_submenus(
                spec.items.clone(),
                spec.submenus.clone(),
                local_x,
                local_y,
                screen.size.w.max(1) as f32,
                screen.size.h.max(1) as f32,
                scale,
            );
            if let Some(i) = icon {
                menu.stand_by(RectF::new(i.x + dx, i.y + dy, i.w, i.h));
            }
            self.show_menu(ActiveContextMenu::Desktop(spec));
            self.mark_dirty();
        }
    }

    fn open_dock_own_menu(&mut self, side: Option<u8>, x: f32, y: f32) {
        let spot = side.and_then(|i| self.builtin_shell.side_dock_spot(i));
        let dock = match side {
            Some(i) => self.builtin_shell.side_dock(i),
            None => self.builtin_shell.dock(),
        };
        let Some(dock) = dock else { return };
        let (items, r) = (dock.own_menu_items(), dock.window_rect());
        // A short menu would find room over the dock itself.
        let glass = (dock.position() == favor_config::DockPosition::Bottom).then(|| dock.resting_rect());
        let slide = spot.as_ref().map_or_else(|| self.builtin_shell.dock_slide_offset(), |s| s.slide);
        let geo = spot.as_ref().map_or(self.builtin_shell.last_output_geo, |s| s.geo);
        let scale = self.builtin_shell.last_scale;
        self.builtin_shell.menu_origin = spot.map(|s| s.geo.loc);
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            let (x, y) = (r.x + slide.x as f32 + x, r.y + slide.y as f32 + y);
            menu.open_with_submenus(items, HashMap::new(), x, y, geo.size.w.max(1) as f32, geo.size.h.max(1) as f32, scale);
            if let Some(g) = glass {
                menu.stand_by(RectF::new(x - 20.0, g.y + slide.y as f32, 40.0, g.h));
            }
            self.show_menu(ActiveContextMenu::DockOwn);
            self.sync_dock_visibility();
            self.mark_dirty();
        }
    }

    /// Whether the dock stays beside a program: the choice of the mode there is.
    fn switch_dock_always(&mut self) {
        use favor_config::DockVisibility;
        let tablet = self.tablet_mode.is_on();
        let d = &mut self.wm.settings.dock;
        if tablet {
            d.tablet_always = !d.tablet_always;
        } else {
            d.visibility = if d.visibility == DockVisibility::Always { DockVisibility::Intelligent } else { DockVisibility::Always };
        }
        if let Err(err) = self.wm.save_settings() {
            warn!(%err, "Failed to save when the dock is seen");
        }
        self.on_shell_settings_changed();
    }

    fn open_dock_context_menu(&mut self, side: Option<u8>, app_id: String, dock_local_x: f32, dock_local_y: f32) {
        self.close_dock_preview(false);
        // The button of all programs has nothing else to offer.
        if app_id.is_empty() || app_id == favor_shell::dock::LAUNCHER_APP_ID {
            return self.open_dock_own_menu(side, dock_local_x, dock_local_y);
        }
        let tablet = self.tablet_mode.is_on();
        let spot = side.and_then(|i| self.builtin_shell.side_dock_spot(i));
        let dock = match side {
            Some(i) => self.builtin_shell.side_dock(i),
            None => self.builtin_shell.dock(),
        };
        let (items, subs, runs, admin, split, bubble, info, icon, actions, anchor_x, anchor_y) = match dock {
            Some(dock) => {
                let mut items = dock.context_menu_items(&app_id);
                let mut subs = HashMap::new();
                // Last row, so the fixed rows above keep their places.
                let mut runs = HashMap::new();
                let gpu = dock.gpu_menu(&app_id);
                let device = dock.device_menu(&app_id, gpu.is_none());
                let version = dock.version_menu(&app_id, gpu.is_none() && device.is_none());
                for row in [gpu, device, dock.cores_menu(&app_id), version].into_iter().flatten() {
                    let idx = items.len();
                    items.push(row.item);
                    subs.insert(idx, row.sub);
                    runs.insert(idx, row.ids);
                }
                let admin = dock.admin_item(&app_id, runs.is_empty()).map(|item| {
                    items.push(item);
                    items.len() - 1
                });
                let split = tablet.then(|| dock.split_item(&app_id)).flatten().map(|item| {
                    items.push(item);
                    items.len() - 1
                });
                // For the mouse as well: one row more, in the same place.
                let bubble = dock.bubble_item(&app_id, &crate::window_menu::bubble_title(), split.is_none()).filter(|_| self.bubbles_allowed()).map(|item| {
                    items.push(item);
                    items.len() - 1
                });
                let info = tablet.then(|| dock.info_item(&app_id)).flatten().map(|(mut item, id)| {
                    item.separator_before = split.is_none() && bubble.is_none();
                    items.push(item);
                    (items.len() - 1, id)
                });
                let mut actions = HashMap::new();
                for (item, exec) in dock.action_items(&app_id) {
                    actions.insert(items.len(), exec);
                    items.push(item);
                }
                let wr = dock.window_rect();
                let slide = spot.as_ref().map_or_else(|| self.builtin_shell.dock_slide_offset(), |s| s.slide);
                (
                    items,
                    subs,
                    runs,
                    admin,
                    split,
                    bubble,
                    info,
                    // Under a finger the icon stays in sight (`ArrowPopup`).
                    dock.icon_rect_for_app(&app_id)
                        .filter(|_| tablet)
                        .map(|r| RectF::new(r.x + slide.x as f32, r.y + slide.y as f32, r.w, r.h)),
                    actions,
                    wr.x + slide.x as f32 + dock_local_x,
                    wr.y + slide.y as f32 + dock_local_y,
                )
            }
            None => return,
        };
        let out_geo = spot.as_ref().map_or(self.builtin_shell.last_output_geo, |s| s.geo);
        let scale = self.builtin_shell.last_scale;
        self.builtin_shell.menu_origin = spot.map(|s| s.geo.loc);
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.open_with_submenus(
                items,
                subs,
                anchor_x,
                anchor_y,
                out_geo.size.w.max(1) as f32,
                out_geo.size.h.max(1) as f32,
                scale,
            );
            if let Some(icon) = icon {
                menu.stand_by(icon);
            }
            self.show_menu(ActiveContextMenu::Dock { app_id, runs, admin, split, bubble, info, actions });
            self.sync_dock_visibility();
            self.mark_dirty();
        }
    }

    /// Shows what plays in the dock, the bar and the shade; none takes the player away.
    pub fn show_player(&mut self, player: Option<favor_shell::tray::Player>) {
        for dock in self.builtin_shell.all_docks_mut() {
            dock.set_player(player.as_ref());
        }
        if let Some(desk) = self.builtin_shell.desktop_mut() {
            desk.set_player(player.as_ref());
        }
        let shell = &mut self.builtin_shell;
        if let Some(bar) = shell.top_bar_mut() {
            bar.set_player(player.as_ref());
        }
        if let Some(cc) = shell.control_center.as_mut() {
            cc.set_player(player.as_ref());
        }
        if let Some(cal) = shell.calendar.as_mut() {
            cal.set_player(player.as_ref());
        }
        if let Some(ls) = shell.lock_screen.as_mut() {
            ls.set_player(player.as_ref());
        }
        shell.player = player;
        if shell.locked {
            // The notes give it room.
            self.sync_lock_notes();
        }
        self.mark_dirty();
        self.tell_sound_sheet();
    }

    /// Picks up tray changes published by favor-tray (called every second).
    pub fn poll_tray(&mut self) {
        if let Some(badges) = self.builtin_shell.tray.poll_badges() {
            for dock in self.builtin_shell.all_docks_mut() {
                dock.set_badges(badges.clone());
            }
            self.mark_dirty();
        }
        if let Some(player) = self.builtin_shell.tray.poll_player() {
            self.show_player(player);
        }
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
        self.tray_click_at(key, button, x, bar_height() as f32);
    }

    /// `x`, `y`: output-local point the item's menu opens at (under the top bar, or above the
    /// dock's status area — menus that do not fit below open above).
    fn tray_click_at(&mut self, key: &str, button: i32, x: f32, y: f32) {
        self.builtin_shell.tray_menu_y = y;
        let Some(entry) = self.builtin_shell.tray.entry(key).cloned() else { return };
        // The person asked the program for something: its window may come up in answer.
        self.wm_note_user_request();
        let out = self.builtin_shell.last_output_geo;
        let (sx, sy) = (out.loc.x + x as i32, out.loc.y + y as i32);
        match button {
            1 => self.open_tray_menu(key, x, sx, sy),
            2 => self.builtin_shell.tray.send_async(format!("secondary {key} {sx} {sy}")),
            _ if entry.item_is_menu => self.open_tray_menu(key, x, sx, sy),
            _ => self.tray_request(TrayAsk::Activate, key, x, sx, sy),
        }
    }

    /// `sx`, `sy`: screen position of the click (X11 tray icons open their own menu there).
    fn open_tray_menu(&mut self, key: &str, x: f32, sx: i32, sy: i32) {
        self.tray_request(TrayAsk::Menu, key, x, sx, sy);
    }

    /// Asks favor-tray in the background; the answer comes back through [`Self::on_tray_reply`].
    fn tray_request(&mut self, ask: TrayAsk, key: &str, x: f32, sx: i32, sy: i32) {
        if self.builtin_shell.tray_replies.is_none() {
            let (tx, rx) = smithay::reexports::calloop::channel::channel::<TrayReply>();
            if let Err(err) = self.handle.insert_source(rx, |evt, _, state| {
                if let smithay::reexports::calloop::channel::Event::Msg(r) = evt {
                    state.on_tray_reply(r);
                }
            }) {
                warn!(%err, "Failed to register the tray reply channel");
                return;
            }
            self.builtin_shell.tray_replies = Some(tx);
        }
        let Some(tx) = self.builtin_shell.tray_replies.clone() else { return };
        let (line, timeout) = match ask {
            TrayAsk::Activate => (format!("activate {key} {sx} {sy}"), Duration::from_millis(600)),
            TrayAsk::Menu => (format!("menu {key} {sx} {sy}"), Duration::from_millis(1500)),
        };
        let Some(sock) = self.builtin_shell.tray.ctl_path() else { return };
        let key = key.to_string();
        let _ = std::thread::Builder::new().name("favor-tray-ask".into()).spawn(move || {
            let reply = favor_shell::tray::ask(&sock, &line, timeout);
            let _ = tx.send(TrayReply { ask, key, x, sx, sy, reply });
        });
    }

    fn on_tray_reply(&mut self, r: TrayReply) {
        match r.ask {
            // Items without Activate (libappindicator) show their menu instead.
            TrayAsk::Activate => {
                if r.reply.as_deref() == Some("MENU") {
                    self.open_tray_menu(&r.key, r.x, r.sx, r.sy);
                }
            }
            TrayAsk::Menu => {
                if let Some(json) = r.reply {
                    self.show_tray_menu(&r.key, r.x, &json);
                }
            }
        }
    }

    fn show_tray_menu(&mut self, key: &str, x: f32, json: &str) {
        let nodes: Vec<favor_shell::tray::MenuNode> = serde_json::from_str(json).unwrap_or_default();
        if nodes.is_empty() {
            return;
        }
        let built = favor_shell::tray::build_menu(&nodes);
        let out_geo = self.builtin_shell.last_output_geo;
        let scale = self.builtin_shell.last_scale;
        self.builtin_shell.menu_origin = None;
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.open_with_submenus(
                built.items,
                built.submenus,
                x,
                self.builtin_shell.tray_menu_y,
                out_geo.size.w.max(1) as f32,
                out_geo.size.h.max(1) as f32,
                scale,
            );
            self.show_menu(ActiveContextMenu::Tray { key: key.to_string(), ids: built.ids, sub_ids: built.sub_ids });
            self.mark_dirty();
        }
    }

    /// The menu just opened in the shared layer is this one: it fades and grows in.
    fn show_menu(&mut self, menu: ActiveContextMenu) {
        self.builtin_shell.active_menu = Some(menu);
        self.builtin_shell.menu_closing = false;
        let now: Duration = self.clock.now().into();
        let (time, way) =
            if self.builtin_shell.theme_touch { (POPUP_OPEN_DURATION, Easing::Linear) } else { (MENU_OPEN_DURATION, Easing::EaseOutCubic) };
        self.builtin_shell.menu_anim = self.wm.animations_enabled().then(|| Tween::new(now, time, 0.0, 1.0, way));
    }

    /// Opens a menu with its corner at `at` (global), on the monitor there.
    pub(crate) fn open_shell_menu_at(
        &mut self,
        at: Point<f64, Logical>,
        build: impl FnOnce(&favor_shell::ui::Icons<'_>) -> (Vec<favor_shell::ui::MenuItem>, ActiveContextMenu),
    ) {
        self.close_dock_preview(false);
        let global = at.to_i32_round();
        let shell = &self.builtin_shell;
        let screen =
            shell.desktop_screens.iter().map(|(_, r)| *r).find(|r| r.contains(global)).unwrap_or(shell.last_output_geo);
        let scale = shell.last_scale;
        self.builtin_shell.menu_origin = Some(screen.loc);
        let Some(menu) = self.builtin_shell.context_menu.as_mut() else { return };
        let (items, kind) = build(&menu.icons());
        menu.open(
            items,
            (global.x - screen.loc.x) as f32,
            (global.y - screen.loc.y) as f32,
            screen.size.w.max(1) as f32,
            screen.size.h.max(1) as f32,
            scale,
        );
        self.show_menu(kind);
        self.mark_dirty();
    }

    /// Walks through the open menu with the keyboard.
    pub fn context_menu_key(&mut self, key: favor_shell::context_menu::MenuKey) {
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.on_menu_key(key);
        }
        self.queue_shell_actions();
        self.mark_dirty();
    }

    /// Closes the shared context menu if open. Returns `true` if a menu was dismissed.
    pub fn close_context_menu(&mut self) -> bool {
        let closed_radial = if self.builtin_shell.is_radial_menu_open() {
            self.close_tablet_radial_menu();
            true
        } else {
            false
        };
        if !self.builtin_shell.is_context_menu_open() {
            return closed_radial;
        }
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.close();
        }
        self.builtin_shell.active_menu = None;
        // Its last picture fades out.
        if self.wm.animations_enabled() {
            let now: Duration = self.clock.now().into();
            let from = self.builtin_shell.menu_anim.map_or(1.0, |t| t.value());
            self.builtin_shell.menu_closing = true;
            self.builtin_shell.menu_anim = Some(if self.builtin_shell.theme_touch {
                Tween::new(now, POPUP_CLOSE_DURATION, 1.0, 0.0, Easing::Linear)
            } else {
                Tween::new(now, MENU_CLOSE_DURATION, from, 0.0, Easing::EaseInCubic)
            });
        }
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
        // A finger does not hover: resting it opens the menu.
        let enabled = self.wm.settings.dock.window_previews
            && !self.finger.active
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

    /// A button of the player. Its picture brings the window forward; a program without one (hidden
    /// in the tray) is asked to show itself.
    pub(crate) fn player_command(&mut self, name: &str, command: &str) {
        if command == "output" {
            self.open_control_center();
            if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                cc.show_sound_outputs();
            }
            return;
        }
        if command == "raise" {
            // The way to the program: the shade leaves it.
            self.close_control_center();
            self.close_calendar_popover();
            let window = self.wm.windows.iter().rev().find(|w| favor_shell::tray::is_window_of_player(name, &w.window.app_id_and_title().0)).map(|w| w.id);
            if let Some(id) = window {
                if self.builtin_shell.is_overview_open() {
                    self.close_overview(false);
                }
                let _ = self.wm_focus_window(id);
                return;
            }
        }
        // The name comes from the bus: one word.
        self.builtin_shell.tray.send_async(format!("player {name} {command}"));
    }

    /// A top bar button, or the same button of the dock's status area.
    fn handle_top_bar_action(&mut self, action: TopBarAction) {
        match action {
            TopBarAction::Player { name, command } => self.player_command(&name, &command),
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
            TopBarAction::SwitchLayout => {
                self.switch_layout_next();
            }
            TopBarAction::PowerMenu => {
                self.toggle_power_menu();
                crate::ipc::broadcast_event(self, "power-menu");
            }
            TopBarAction::EndHelp => {
                self.end_link_input();
                self.stop_remote_help();
            }
            TopBarAction::OpenGameBar => self.open_game_bar(),
            TopBarAction::OpenSpotlight => {
                self.spawn_shell_command(&["favor-spotlight".into()]);
            }
            TopBarAction::OpenPrivacyList => self.open_privacy_list(),
            TopBarAction::OpenGoing(id) => {
                if let Some(note) = self.builtin_shell.notify_history.get(id).cloned() {
                    let now: Duration = self.clock.now().into();
                    self.builtin_shell.banner_queue.bring(note, now);
                    self.sync_banners_and_timer();
                }
            }
            TopBarAction::OpenPrivacy => {
                self.spawn_shell_command(&["favor-settings".into(), "--page".into(), "privacy".into()]);
            }
            TopBarAction::OpenFocus => {
                self.spawn_shell_command(&["favor-settings".into(), "--page".into(), "profiles".into()]);
            }
            TopBarAction::ToggleCaptions => {
                self.spawn_shell_command(&["favor-captions".into(), "--toggle".into()]);
            }
            TopBarAction::StopRecording => {
                self.record_chip_pressed();
            }
            TopBarAction::Tray { key, button, x } => {
                self.tray_click(&key, button, x);
            }
            TopBarAction::EmptyClick => {
                self.close_control_center_force();
                self.close_calendar_popover();
            }
            TopBarAction::TrayScroll { key, delta } => {
                self.builtin_shell.tray.send_async(format!("scroll {key} {delta}"));
            }
        }
    }

    pub fn drain_shell_actions(&mut self) {
        if let Some(text) = favor_shell::platform::take_copied() {
            // Told before anything else is: it can be pasted in the next field at once.
            if let Ok(mut history) = self.clip_history.lock() {
                history.add(crate::clip_history::Kind::Text, text.as_bytes());
            }
            self.copy_text_to_clipboard(text);
        }
        for what in favor_shell::platform::take_felt() {
            if let Some(what) = crate::feel::Feel::parse(&what) {
                self.feel(what);
            }
        }
        self.drain_volume_panel();
        // 1. TopBar actions.
        if let Some(actions) = self.builtin_shell.top_bar().map(TopBarLayer::take_actions) {
            for action in actions {
                self.handle_top_bar_action(action);
            }
        }

        // 2. Desktop actions.
        self.drain_desktop_actions();

        // 3. Dock actions.
        let mut docks: Vec<(Option<u8>, Vec<DockAction>)> = vec![(None, self.builtin_shell.dock().map(DockLayer::take_actions).unwrap_or_default())];
        docks.extend(self.builtin_shell.side_dock_layers().zip(0..).map(|(d, i)| (Some(i), d.take_actions())));
        for (side, actions) in docks {
            for action in actions {
                let new_window = matches!(action, DockAction::NewWindow(_));
                match action {
                    DockAction::Clicked(app_id) | DockAction::NewWindow(app_id) => {
                        let summaries = self.shell_window_summaries();
                        let active_ws = self.wm.workspaces.active();
                        // The previews open over the main dock; another goes through the windows.
                        let previews_enabled = self.wm.settings.dock.window_previews && side.is_none();
                        let preview_open_for_app = self.builtin_shell.is_dock_preview_open()
                            && self
                                .builtin_shell
                                .dock_preview()
                                .and_then(DockPreviewLayer::app_id)
                                == Some(app_id.as_str());
                        let dock = match side {
                            Some(i) => self.builtin_shell.side_dock(i),
                            None => self.builtin_shell.dock(),
                        };
                        let decision = dock
                            .and_then(|d| d.item_by_id(&app_id))
                            .filter(|item| !new_window || !item.exec.is_empty())
                            .map(|item| {
                                if new_window {
                                    return DockClickDecision::Launch { id: item.id.clone(), exec: item.exec.clone() };
                                }
                                dock_click_decision_with_previews(
                                    item,
                                    &summaries,
                                    active_ws,
                                    previews_enabled,
                                    preview_open_for_app,
                                )
                            });
                        let together = dock.and_then(|d| d.item_by_id(&app_id)).map(|i| i.window_ids.clone()).unwrap_or_default();
                        // The second program of a pair may come from the dock as well.
                        if let Some(DockClickDecision::FocusWindow(wid) | DockClickDecision::MinimizeWindow(wid)) = decision {
                            if self.tablet_staged_with(Some(wid)) {
                                self.close_overview(false);
                                continue;
                            }
                        }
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
                                        self.tablet_staged_with(None);
                                        if self.builtin_shell.is_overview_open() {
                                            self.close_overview(false);
                                        }
                                        let now: Duration = self.clock.now().into();
                                        let origin = match side {
                                            Some(i) => self.builtin_shell.side_dock_icon_center(i, &id),
                                            None => self.dock_icon_center_for_app(&id),
                                        };
                                        if let Some(origin) = origin {
                                            let exec_name = exec
                                                .first()
                                                .and_then(|p| Path::new(p).file_name())
                                                .and_then(|s| s.to_str())
                                                .unwrap_or(&id)
                                                .to_string();
                                            self.wm.record_dock_launch(id.clone(), exec_name, origin, now);
                                        }
                                        self.builtin_shell.from_desktop.remove(&id.to_lowercase());
                                        self.spawn_shell_command_with_id(Some(&id), &exec);
                                        for dock in self.builtin_shell.all_docks_mut() {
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
                                    self.nav_dock_away();
                                    self.builtin_shell.from_desktop.remove(&app_id.to_lowercase());
                                    // A small window of the program over its main one: both come, or the
                                    // main one would take a second click.
                                    let in_use = summaries.iter().any(|w| w.focused && together.contains(&w.id));
                                    if together.len() > 1 && !in_use && !self.tablet_mode.is_on() {
                                        self.wm.raise_together(&together, wid);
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
                        self.open_dock_context_menu(side, id, local_x, local_y);
                    }
                    DockAction::DragMove { id, local_x, local_y } => {
                        self.close_dock_preview(false);
                        let now: Duration = self.clock.now().into();
                        let (x, y) = self.dock_local_to_output(local_x, local_y);
                        self.carry_dock_icon_to(&id, x, y);
                        let slide = self.builtin_shell.dock_slide_offset();
                        if let Some(dock) = self.builtin_shell.dock_mut() {
                            let slot = dock.drop_slot_at(x - slide.x as f32, y - slide.y as f32);
                            dock.set_drop_slot(slot, now);
                        }
                        self.bubble_hint_at(&id, x, y);
                        self.tablet_hint_at(x, y);
                        if self.wm.bubble_hint.is_some() {
                            self.tablet_mode.icon_side = None;
                        }
                        self.sync_dock_visibility();
                        self.mark_dirty();
                    }
                    DockAction::DragEnd { id, local_x, local_y } => {
                        self.builtin_shell.dock_carried = false;
                        self.builtin_shell.hide_drag_ghost();
                        let (x, y) = self.dock_local_to_output(local_x, local_y);
                        self.tablet_mode.icon_side = None;
                        self.bubble_hint_at(&id, x, y);
                        let corner = self.wm.bubble_hint.take();
                        self.wm.bubble_hint_at = None;
                        match self.tablet_side_at(x, y) {
                            _ if corner.is_some() => {
                                if self.wm.bubbles.list.is_empty() {
                                    self.wm.bubbles.left = corner == Some(true);
                                }
                                self.bubble_app(&id);
                                self.drop_dock_icon(favor_shell::dock::LAUNCHER_APP_ID, x, y);
                            }
                            Some(first) if id != favor_shell::dock::LAUNCHER_APP_ID => {
                                self.tablet_split_app(&id, first);
                                self.drop_dock_icon(favor_shell::dock::LAUNCHER_APP_ID, x, y);
                            }
                            _ => self.drop_dock_icon(&id, x, y),
                        }
                    }
                    DockAction::Player { name, command } => {
                        self.player_command(&name, &command);
                    }
                    DockAction::Status(a) => self.handle_top_bar_action(a),
                    DockAction::Tray { key, button, local_x, local_y } => {
                        let (x, y) = self.dock_local_to_output(local_x, local_y);
                        self.tray_click_at(&key, button, x, y);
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
                Some(ActiveContextMenu::DockOwn) => match act {
                    MenuActivation::Primary(0) => self.switch_dock_always(),
                    MenuActivation::Primary(_) => self.spawn_shell_command(&["favor-settings".into(), "--page".into(), "dock".into()]),
                    _ => {}
                },
                Some(ActiveContextMenu::Dock { app_id, runs, admin, split, bubble, info, actions }) => match act {
                    MenuActivation::Primary(idx) if info.as_ref().is_some_and(|(i, _)| *i == idx) => {
                        self.open_app_info(info.unwrap().1, None);
                    }
                    MenuActivation::Primary(idx) if actions.contains_key(&idx) => {
                        self.launch_dock_command(&app_id, &actions[&idx], None);
                    }
                    MenuActivation::Primary(idx) if split == Some(idx) => self.tablet_split_app(&app_id, false),
                    MenuActivation::Primary(idx) if bubble == Some(idx) => self.bubble_app(&app_id),
                    MenuActivation::Primary(idx) if admin == Some(idx) => {
                        self.launch_dock_app(&app_id, Some(favor_fileops::apps::AS_ADMIN));
                    }
                    MenuActivation::Primary(idx) if !runs.contains_key(&idx) => {
                        self.handle_dock_menu_action(&app_id, idx);
                    }
                    MenuActivation::Submenu { parent, index } => {
                        if let Some(choice) = runs.get(&parent).and_then(|ids| ids.get(index)) {
                            self.launch_dock_app(&app_id, Some(choice));
                        }
                    }
                    _ => {}
                },
                Some(ActiveContextMenu::AppGrid { key, own, runs, admin, split, bubble, actions }) => match act {
                    MenuActivation::Primary(idx) if actions.contains_key(&idx) => {
                        self.close_overview(false);
                        self.launch_dock_command(&key, &actions[&idx], None);
                    }
                    MenuActivation::Primary(idx) if split == Some(idx) => self.split_from_grid(&key),
                    MenuActivation::Primary(idx) if bubble == Some(idx) => match self.window_of_app(&key) {
                        Some(id) => {
                            self.close_overview(false);
                            self.bubble_shown(id);
                        }
                        None => {
                            self.wm_bubble_wait();
                            let effect = self.builtin_shell.overview_mut().and_then(|ov| ov.launch_effect(&key));
                            self.apply_app_menu_effect(effect, None);
                        }
                    },
                    MenuActivation::Primary(idx) if admin == Some(idx) => {
                        let effect = self.builtin_shell.overview_mut().and_then(|ov| ov.launch_effect(&key));
                        self.apply_app_menu_effect(effect, Some(favor_fileops::apps::AS_ADMIN));
                    }
                    MenuActivation::Primary(idx) if !runs.contains_key(&idx) => {
                        if let Some(idx) = own.get(idx).copied().flatten() {
                            self.handle_app_grid_menu_action(&key, idx);
                        }
                    }
                    MenuActivation::Submenu { parent, index } => {
                        if let Some(choice) = runs.get(&parent).and_then(|ids| ids.get(index)) {
                            let effect = self.builtin_shell.overview_mut().and_then(|ov| ov.launch_effect(&key));
                            self.apply_app_menu_effect(effect, Some(choice));
                        }
                    }
                    _ => {}
                },
                Some(ActiveContextMenu::Window { id, commands }) => {
                    if let MenuActivation::Primary(i) = act {
                        if let Some(command) = commands.get(i) {
                            self.run_window_command(id, command);
                        }
                    }
                }
                Some(ActiveContextMenu::Tray { key, ids, sub_ids }) => {
                    let id = match act {
                        MenuActivation::Primary(i) => ids.get(i).copied(),
                        MenuActivation::Submenu { parent, index } => sub_ids.get(&parent).and_then(|v| v.get(index)).copied(),
                        MenuActivation::Tag(_) => None,
                    };
                    if let Some(id) = id {
                        self.wm_note_user_request();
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
                    OverviewAction::CancelSplit => {
                        self.tablet_unstage();
                    }
                    OverviewAction::ActivateWindow(wid) if self.tablet_staged().is_some_and(|(id, _)| id != wid) => {
                        // One that cannot share the screen: another is to be chosen.
                        if self.tablet_staged_with(Some(wid)) {
                            self.close_overview(false);
                        } else {
                            self.feel(crate::feel::Feel::Point);
                        }
                    }
                    OverviewAction::ActivateWindow(wid) => {
                        // In the row it grows out of its card, not out of the dock.
                        if self.builtin_shell.overview_is_row() {
                            self.nav_show(wid);
                        }
                        self.nav_dock_away();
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
                    OverviewAction::ShotWindow { window_id, card } => {
                        let from = Rectangle::new((card.x as i32, card.y as i32).into(), (card.w as i32, card.h as i32).into());
                        self.screenshot_window_from(window_id, Some(from));
                    }
                    OverviewAction::CardMenu { window_id, x, y } => {
                        self.feel(crate::feel::Feel::Point);
                        self.open_card_menu(window_id, x as f32, y as f32);
                    }
                    OverviewAction::SplitWindow { window_id, first } => {
                        self.tablet_split(window_id, first);
                        self.close_overview(false);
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
                        from,
                    } => {
                        if !exec.is_empty() {
                            self.tablet_staged_with(None);
                        }
                        self.nav_dock_away();
                        self.close_overview(false);
                        if !exec.is_empty() {
                            let argv = if terminal {
                                let mut v = vec!["favor-terminal".to_string(), "-e".to_string()];
                                v.extend(exec);
                                v
                            } else {
                                exec
                            };
                            let (x, y) = self.builtin_shell.overview_primary_origin.get();
                            let icon = from.map(|r| {
                                Rectangle::new((x + f64::from(r.x), y + f64::from(r.y)).into(), (f64::from(r.w), f64::from(r.h)).into())
                            });
                            self.builtin_shell.from_desktop.remove(&id.to_lowercase());
                            if self.start_out_of(Some(&id).filter(|i| !i.is_empty()).map(String::as_str), icon, &argv) {
                                let now: Duration = self.clock.now().into();
                                if let Some(dock) = self.builtin_shell.dock_mut() {
                                    dock.start_launch_bounce(&id, now);
                                }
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
                    OverviewAction::PowerMenu => {
                        self.close_overview(true);
                        self.toggle_power_menu();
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
            self.pointer_follows_to_fullscreen();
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

        if self.builtin_shell.lock_screen.as_ref().is_some_and(LockScreenLayer::take_felt) {
            self.feel(crate::feel::Feel::Key);
        }

        // 10. Built-in LockScreen actions.
        if let Some(actions) = self
            .builtin_shell
            .lock_screen
            .as_ref()
            .map(LockScreenLayer::take_actions)
        {
            // A finger lets in from a dark screen too: it lights up.
            if self.idle.is_screen_off() && actions.iter().any(|a| !matches!(a, LockAction::OpenPowerMenu | LockAction::TappedTwice | LockAction::Shortcut(_) | LockAction::Player { .. })) {
                self.builtin_shell.finger_light.dark = true;
                self.notify_user_activity();
            }
            for action in actions {
                if crate::remote::is_remote_greeter() {
                    // Remote sign-in screen: report who signed in and quit; the remote
                    // session manager connects the viewer to that person's desktop.
                    let root = self.wm.config_root().to_path_buf();
                    let login = match action {
                        LockAction::Unlocked => favor_config::users::session_login(&root),
                        LockAction::SwitchUser(l) => l,
                        LockAction::OpenPowerMenu | LockAction::TappedTwice | LockAction::Shortcut(_) | LockAction::Player { .. } => continue,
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
                            _ => {
                                let wish = self.builtin_shell.lock_screen.as_ref().and_then(LockScreenLayer::take_wish);
                                self.unlock_builtin_session();
                                match wish {
                                    Some(favor_shell::lock::Wish::Camera) => self.spawn_shell_command(&["favor-camera".to_string()]),
                                    Some(favor_shell::lock::Wish::VideoCamera) => self.spawn_shell_command(&["favor-camera".to_string(), "--video".to_string()]),
                                    Some(favor_shell::lock::Wish::Player(name)) => self.player_command(&name, "raise"),
                                    Some(favor_shell::lock::Wish::Note { id, held: false }) => self.use_listed_note(id, "default"),
                                    Some(favor_shell::lock::Wish::Note { id, held: true }) => {
                                        self.open_calendar_popover();
                                        if let Some(cal) = self.builtin_shell.calendar.as_mut() {
                                            cal.open_card_of(id);
                                        }
                                    }
                                    None => {}
                                }
                            }
                        }
                    }
                    LockAction::Player { name, command } => self.player_command(&name, &command),
                    LockAction::Shortcut(what) => self.lock_shortcut(what),
                    LockAction::TappedTwice => self.tapped_twice(),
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

        self.call_actions();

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

    /// Displays with adjustable brightness as JSON `[{"name":..,"value":..}]` (IPC `brightness`).
    pub fn brightness_listing(&self) -> String {
        let list: Vec<serde_json::Value> = self
            .builtin_shell
            .system_status
            .displays
            .iter()
            .map(|(name, v)| serde_json::json!({ "name": name, "value": v.round() as i32 }))
            .collect();
        serde_json::Value::Array(list).to_string()
    }

    /// IPC `brightness <index|all> <percent>`: same as the control-center sliders.
    pub fn ipc_set_brightness(&mut self, index: Option<usize>, pct: f32) {
        match index {
            None => self.handle_control_action(ControlAction::SetBrightness(pct)),
            Some(i) => {
                self.handle_control_action(ControlAction::SetDisplayBrightness(i, pct));
                let st = self.builtin_shell.system_status.clone();
                if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                    cc.apply_system_status(&st);
                }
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
            ControlAction::ToggleSoundFx | ControlAction::ToggleDenoise => {
                let mic = matches!(action, ControlAction::ToggleDenoise);
                if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                    cc.flip_sound_fx(mic);
                }
                // Off the compositor's thread: finding the default device asks WirePlumber.
                std::thread::spawn(move || {
                    let root = favor_config::favor_root();
                    let mut s = favor_config::Settings::load(&root);
                    if mic {
                        s.audio.fx.mic.enabled = !s.audio.fx.mic.enabled;
                    } else {
                        let sink = favor_sound::engine::default_sink().unwrap_or_default();
                        let o = s.audio.fx.output_for_mut(&sink);
                        o.enabled = !o.enabled;
                    }
                    let _ = s.save(&root);
                });
            }
            ControlAction::OpenSoundSettings => {
                self.close_control_center_force();
                self.spawn_shell_command(&["favor-settings".to_string(), "--page".to_string(), "equalizer".to_string()]);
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
            ControlAction::SetAppVolume { ids, volume } => {
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::SetAppVolume { ids, volume });
                }
            }
            ControlAction::SetAppMute { ids, mute } => {
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::SetAppMute { ids, mute });
                }
            }
            ControlAction::SelectSink(i) => {
                let id = self.builtin_shell.system_status.sinks.get(i).map(|s| s.0);
                if let (Some(id), Some(worker)) = (id, self.builtin_shell.sys_worker.as_ref()) {
                    worker.send(SysCommand::SetDefaultSink(id));
                }
            }
            ControlAction::ToggleHotspot => {
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::ToggleHotspot);
                }
            }
            ControlAction::HotspotDrawerOpened => {
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::RefreshHotspot(true));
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
            ControlAction::SetPowerMode(m) => {
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::SetPowerMode(m));
                }
            }
            ControlAction::SetQuickTiles(tiles) => {
                if self.wm.settings.panel.quick_tiles != tiles {
                    self.wm.settings.panel.quick_tiles = tiles;
                    if let Err(err) = self.wm.save_settings() {
                        warn!(%err, "Failed to save the tiles of the quick settings");
                    }
                }
            }
            ControlAction::SetTabletMode(on) => {
                // The panel leaves: what changes is behind it.
                self.close_control_center_force();
                self.posture_by_hand();
                self.set_tablet_mode(on);
            }
            ControlAction::ToggleKeepAwake => self.toggle_keep_awake(),
            ControlAction::ToggleAutoRotate => self.toggle_auto_rotate(),
            ControlAction::ToggleAutoLight => self.toggle_auto_light(),
            ControlAction::ToggleTorch => {
                if let Err(err) = favor_sys::torch::set_torch(favor_sys::torch::torch() != Some(true)) {
                    warn!("Flashlight: {err}");
                }
                self.builtin_shell.show_torch();
                self.mark_dirty();
            }
            ControlAction::SetTorch(level, keep) => {
                if let Err(err) = favor_sys::torch::set_level(level, keep) {
                    warn!("Flashlight: {err}");
                }
                self.builtin_shell.show_torch();
                self.mark_dirty();
            }
            ControlAction::ToggleMobile => self.toggle_mobile_data(),
            ControlAction::ToggleNfc => self.toggle_nfc(),
            ControlAction::ToggleSetting(id) => self.toggle_setting(&id),
            ControlAction::OpenGameBar => {
                self.close_control_center_force();
                self.open_game_bar();
            }
            ControlAction::ToggleScreenKeyboard => {
                // The panel would stand in front of what is typed into.
                self.close_control_center();
                self.osk_call(None);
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
            ControlAction::ChooseRecord => {
                self.feel(crate::feel::Feel::Hold);
                self.close_control_center_force();
                self.record_tile_held();
            }
            ControlAction::ToggleRecord => {
                self.close_control_center_force();
                self.record_tile_pressed();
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
                for d in &mut self.builtin_shell.system_status.displays {
                    d.1 = clamped;
                }
                let st = self.builtin_shell.system_status.clone();
                if let Some(cc) = self.builtin_shell.control_center.as_mut() {
                    cc.apply_system_status(&st);
                }
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::SetBrightness(clamped));
                }
                self.brightness_by_hand(clamped);
                self.mark_dirty();
            }
            ControlAction::SetDisplayBrightness(index, v) => {
                let clamped = v.clamp(5.0, 100.0);
                if let Some(d) = self.builtin_shell.system_status.displays.get_mut(index) {
                    d.1 = clamped;
                }
                if let Some(worker) = self.builtin_shell.sys_worker.as_ref() {
                    worker.send(SysCommand::SetDisplayBrightness(index, clamped));
                }
                if index == 0 {
                    self.brightness_by_hand(clamped);
                }
                self.mark_dirty();
            }
            ControlAction::ClosePrivacyApp(program) => self.close_privacy_app(&program),
            ControlAction::OpenSettings => {
                self.close_control_center_force();
                self.spawn_shell_command(&["favor-settings".to_string()]);
            }
            ControlAction::Player { name, command } => self.player_command(&name, &command),
            ControlAction::OpenSettingsPage(page) => {
                self.feel(crate::feel::Feel::Hold);
                self.close_control_center_force();
                self.spawn_shell_command(&["favor-settings".to_string(), "--page".to_string(), page]);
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
            CalendarAction::Player { name, command } => self.player_command(&name, &command),
            CalendarAction::Felt => self.feel(crate::feel::Feel::Point),
            CalendarAction::ClearNotices => {
                self.builtin_shell.notify_history.clear();
                if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                    client.clear();
                }
                self.sync_calendar_notices();
            }
            CalendarAction::ClearQuiet(ids) => {
                for id in ids {
                    self.builtin_shell.notify_history.remove(id);
                    self.builtin_shell.banner_queue.close_remote(id, now);
                    if let Some(client) = self.builtin_shell.notify_client.as_ref() {
                        client.dismiss(id);
                    }
                }
                self.sync_calendar_notices();
                self.sync_banners_and_timer();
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
            CalendarAction::Typing { id, on: true } => {
                self.builtin_shell.list_typing = Some(id);
                self.set_layer_keyboard_focus(ShellLayerId::CalendarPopover, true);
            }
            CalendarAction::Typing { id, on: false } => {
                if self.builtin_shell.list_typing == Some(id) {
                    self.list_typing_ends();
                }
            }
            CalendarAction::Reply { id, text } => {
                self.list_typing_ends();
                self.answer_note(id, &text);
            }
            CalendarAction::OpenNotice(id) => self.use_listed_note(id, "default"),
            CalendarAction::Use { id, key } => self.use_listed_note(id, &key),
            CalendarAction::Snooze { ids, minutes } => self.snooze_notes(&ids, minutes),
            CalendarAction::Loud { id, loud } => self.note_program_loud(id, loud),
            CalendarAction::TurnOff(id) => self.note_program_off(id),
            CalendarAction::Page(page) => {
                self.close_calendar_popover();
                self.spawn_shell_command(&["favor-settings", "--page", page].map(String::from));
            }
            CalendarAction::NoteSettings(id) => {
                let app = self.builtin_shell.notify_history.get(id).map_or(String::new(), |n| n.app.clone());
                self.close_calendar_popover();
                self.spawn_shell_command(&["favor-settings", "--page", "notifications", "--of", &app].map(String::from));
            }
        }
    }

    /// A note of the list was clicked, or one of its buttons.
    fn use_listed_note(&mut self, id: u32, key: &str) {
        let now: Duration = self.clock.now().into();
        let of_shell = self.builtin_shell.local_update_notices.contains_key(&id)
            || self.builtin_shell.local_media_notices.contains_key(&id);
        if !of_shell {
            self.wm_note_user_request();
            self.use_program_note(id, key);
            return;
        }
        self.builtin_shell.notify_history.remove(id);
        self.builtin_shell.banner_queue.close(id, true, now);
        if self.builtin_shell.local_update_notices.contains_key(&id) {
            self.handle_local_update_action(id, key);
        } else {
            self.handle_local_media_action(id, key);
        }
        self.sync_calendar_notices();
        self.sync_banners_and_timer();
    }

    fn handle_banner_action(&mut self, action: BannerAction) {
        let now: Duration = self.clock.now().into();
        if matches!(action, BannerAction::Clicked { .. } | BannerAction::Action { .. }) {
            self.wm_note_user_request();
        }
        match action {
            BannerAction::Felt => self.feel(crate::feel::Feel::Point),
            BannerAction::Guts { id, on } => {
                self.builtin_shell.banner_guts = on.then_some(id);
                self.hold_banners(on);
                self.mark_dirty();
            }
            BannerAction::Card { is_local, does } => {
                let (gone, settings) = match does {
                    CalendarAction::TurnOff(id) => (Some(id), false),
                    _ => (None, matches!(does, CalendarAction::NoteSettings(_))),
                };
                self.handle_calendar_action(does);
                if let Some(id) = gone {
                    self.builtin_shell.banner_queue.close(id, is_local, now);
                }
                if settings {
                    // The settings come up under it.
                    self.put_banners_away(false);
                } else {
                    self.sync_banners_and_timer();
                }
            }
            BannerAction::Typing { id, on: true } => {
                self.builtin_shell.banner_typing = Some(id);
                self.hold_banners(true);
                self.set_layer_keyboard_focus(ShellLayerId::Banner, true);
            }
            BannerAction::Typing { id, on: false } => {
                if self.builtin_shell.banner_typing == Some(id) {
                    self.banner_typing_ends();
                }
            }
            BannerAction::Reply { id, text } => {
                self.banner_typing_ends();
                self.answer_note(id, &text);
            }
            BannerAction::Clicked { id, is_local: false } => self.use_program_note(id, "default"),
            BannerAction::Action { id, key, is_local: false } => self.use_program_note(id, &key),
            BannerAction::Clicked { id, is_local } => {
                self.builtin_shell.banner_queue.close(id, is_local, now);
                self.builtin_shell.notify_history.remove(id);
                if self.builtin_shell.local_update_notices.contains_key(&id) {
                    self.handle_local_update_action(id, "default");
                } else {
                    self.handle_local_media_action(id, "default");
                }
                self.sync_calendar_notices();
                self.sync_banners_and_timer();
            }
            BannerAction::Action { id, key, is_local } => {
                self.builtin_shell.banner_queue.close(id, is_local, now);
                self.builtin_shell.notify_history.remove(id);
                if self.builtin_shell.local_update_notices.contains_key(&id) {
                    self.handle_local_update_action(id, &key);
                } else {
                    self.handle_local_media_action(id, &key);
                }
                self.sync_calendar_notices();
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
                DesktopAction::Open(entry) => self.open_from_desktop(&entry),
                DesktopAction::AppInfo(id) => self.open_app_info(id, None),
                DesktopAction::Uninstall(id) => {
                    self.spawn_shell_command(&["favor-settings", "--page", "apps", "--remove", &id].map(String::from));
                }
                DesktopAction::Split { entry, app } => self.split_from_desktop(&entry, &app),
                DesktopAction::OpenOnGpu { entry, gpu } => {
                    let (prog, mut args) = open_command_for_entry(&entry);
                    let mut argv = Vec::with_capacity(args.len() + 1);
                    argv.push(prog);
                    argv.append(&mut args);
                    self.spawn_shell_command_on_gpu(None, &argv, Some(&gpu));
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
                DesktopAction::TappedTwice => self.desktop_tapped_twice(),
                DesktopAction::OverPlace => self.feel(crate::feel::Feel::Tap),
                DesktopAction::Player { name, command } => self.player_command(&name, &command),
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
                DesktopAction::PrefsChanged { icon_size, sort, sort_desc, show_trash, show_hidden } => {
                    let d = &mut self.wm.settings.desktop;
                    d.icon_size = icon_size;
                    d.icon_sort = sort;
                    d.icon_sort_desc = sort_desc;
                    d.show_trash = show_trash;
                    d.show_hidden = show_hidden;
                    d.icon_prefs_saved = true;
                    if let Err(err) = self.wm.save_settings() {
                        warn!(%err, "Failed to save desktop icon preferences to favor.toml");
                    }
                    let settings = self.wm.settings.clone();
                    let root = self.wm.config_root().to_path_buf();
                    if let Some(desk) = self.builtin_shell.desktop_mut() {
                        desk.apply_settings(&settings, &root);
                    }
                }
                DesktopAction::DesktopSettings => {
                    self.spawn_shell_command(&[
                        "favor-settings".to_string(),
                        "--page".to_string(),
                        "desktop".to_string(),
                    ]);
                }
                DesktopAction::Refused => self.push_no_rights_notification(),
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
        let slide = self.builtin_shell.dock_slide_for_drop();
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
        // The sheet has made room already: it does not come back over the dock and the desktop.
        if self.builtin_shell.is_sheet() {
            self.close_overview(true);
            self.builtin_shell.overview_spring.set_target(0.0, false);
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
        let off = self.builtin_shell.desktop_main_offset();
        let (x, y) = (x + off.x as f32, y + off.y as f32);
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
        self.builtin_shell.menu_origin = None;
        let tablet = self.tablet_mode.is_on();
        let mut own: Vec<Option<usize>> = (0..items.len()).map(Some).collect();
        let mut items = items;
        let (mut split, mut bubble, mut actions) = (None, None, HashMap::new());
        let is_program = !key.starts_with(favor_shell::app_grid::FOLDER_PREFIX);
        if let Some(ov) = self.builtin_shell.overview().filter(|_| tablet && is_program) {
            // As Launcher3 has it: what the program offers, its page, the split screen; the rest is
            // ours. A touch opens the program, there is no row for that.
            let mut rest: Vec<_> = items.drain(..).enumerate().skip(1).collect();
            own.clear();
            for (item, exec) in ov.action_items(&key) {
                actions.insert(items.len(), exec);
                items.push(item);
                own.push(None);
            }
            if let Some((i, mut item)) = rest.pop() {
                item.separator_before = !items.is_empty();
                items.push(item);
                own.push(Some(i));
            }
            if let Some(item) = ov.split_item(&key) {
                split = Some(items.len());
                items.push(item);
                own.push(None);
            }
            if let Some(item) = ov.bubble_item(&key, &crate::window_menu::bubble_title()).filter(|_| self.bubbles_allowed()) {
                bubble = Some(items.len());
                items.push(item);
                own.push(None);
            }
            if let Some((_, first)) = rest.first_mut() {
                first.separator_before = true;
            }
            for (i, item) in rest {
                items.push(item);
                own.push(Some(i));
            }
        }
        let icon = self.builtin_shell.overview().filter(|_| tablet).and_then(|ov| ov.menu_icon(&key));
        let mut subs = HashMap::new();
        let mut runs = HashMap::new();
        let gpu = self.builtin_shell.overview().and_then(|ov| ov.gpu_menu(&key));
        let device = self.builtin_shell.overview().and_then(|ov| ov.device_menu(&key, gpu.is_none()));
        let cores = self.builtin_shell.overview().and_then(|ov| ov.cores_menu(&key));
        let version = self.builtin_shell.overview().and_then(|ov| ov.version_menu(&key, gpu.is_none() && device.is_none()));
        for row in [gpu, device, cores, version].into_iter().flatten() {
            let idx = items.len();
            items.push(row.item);
            subs.insert(idx, row.sub);
            runs.insert(idx, row.ids);
        }
        let admin = self.builtin_shell.overview().and_then(|ov| ov.admin_item(&key, runs.is_empty())).map(|item| {
            items.push(item);
            items.len() - 1
        });
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.open_with_submenus(items, subs, x, y, out_geo.size.w.max(1) as f32, out_geo.size.h.max(1) as f32, scale);
            if let Some(icon) = icon {
                menu.stand_by(icon);
            }
            self.show_menu(ActiveContextMenu::AppGrid { key, own, runs, admin, split, bubble, actions });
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
        self.apply_app_menu_effect(effect, None);
    }

    fn apply_app_menu_effect(&mut self, effect: Option<AppMenuEffect>, gpu: Option<&str>) {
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
                self.spawn_shell_command_on_gpu(Some(&id), &argv, gpu);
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
            Some(AppMenuEffect::Info(id)) => self.open_app_info(id, None),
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
        // Over the open overview, the overview corner closes it (as in GNOME); other corner
        // actions wait until it is closed.
        if self.builtin_shell.is_overview_open() {
            if matches!(action, H::Overview | H::Apps) {
                self.close_overview(true);
                self.mark_dirty();
            }
            return;
        }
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

    /// Starts the program of a dock icon (a new window of it), optionally on a picked card.
    /// The icon taken out of the dock follows the pointer (`x`, `y`: on the monitor with the dock).
    fn carry_dock_icon_to(&mut self, id: &str, x: f32, y: f32) {
        let origin = self
            .shell_primary_output_name()
            .and_then(|n| self.space.outputs().find(|o| o.name() == n).cloned())
            .and_then(|o| self.space.output_geometry(&o))
            .map_or_else(Point::default, |g| g.loc);
        self.builtin_shell.drag_ghost_pos = origin.to_f64() + Point::from((f64::from(x), f64::from(y)));
        if !std::mem::replace(&mut self.builtin_shell.dock_carried, true) {
            self.builtin_shell.carry_dock_icon(id);
        }
    }

    /// A program of the list takes a half of the screen: its open window, or a new one.
    fn split_from_grid(&mut self, key: &str) {
        if self.builtin_shell.dock().is_some_and(|d| d.item_by_id(key).is_some()) {
            return self.tablet_split_app(key, false);
        }
        let ws = self.wm.workspaces.active();
        let windows = self.shell_window_summaries();
        let open = windows.iter().rev().find(|w| w.workspace == ws && w.app_id.eq_ignore_ascii_case(key)).map(|w| w.id);
        let effect = self.builtin_shell.overview_mut().and_then(|ov| ov.launch_effect(key));
        self.close_overview(false);
        if let Some(id) = open {
            if self.wm.window_by_id(id).is_some_and(|w| w.minimized) {
                let _ = self.wm_unminimize_window(id);
            }
            return self.tablet_split(id, false);
        }
        self.tablet_split_wait(false);
        self.apply_app_menu_effect(effect, None);
    }

    /// A program of the desktop takes a half of the screen: its open window, or a new one.
    /// Opens an icon of the desktop: the window comes out of it. In tablet mode a program that runs
    /// comes back instead of starting once more.
    fn open_from_desktop(&mut self, entry: &favor_shell::desktop::DesktopEntry) {
        let shell = &self.builtin_shell;
        let program = shell.desktop().filter(|_| entry.is_desktop_file).and_then(|d| {
            d.program_id(entry).or_else(|| entry.path.file_stem()?.to_str().map(str::to_string))
        });
        let icon = shell.desktop().and_then(|d| d.icon_at_path(&entry.path)).map(|r| shell.desktop_rect_global(r));
        if let Some(id) = &program {
            self.builtin_shell.from_desktop.insert(id.to_lowercase());
        }
        let (command, args) = open_command_for_entry(entry);
        let argv: Vec<String> = std::iter::once(command).chain(args).collect();
        self.start_out_of(program.as_deref(), icon, &argv);
    }

    /// Starts `argv` out of an icon of the screen. In tablet mode a program that runs comes back
    /// out of it instead; false then.
    fn start_out_of(&mut self, program: Option<&str>, icon: Option<Rectangle<f64, Logical>>, argv: &[String]) -> bool {
        let open = program.filter(|_| self.tablet_mode.is_on()).and_then(|id| self.window_of_app(id));
        if let Some(id) = open {
            self.wm.opens_from = icon;
            let _ = self.wm_focus_window(id);
            self.wm.opens_from = None;
            return false;
        }
        if let Some(r) = icon {
            let exec = argv.first().and_then(|p| Path::new(p).file_name()).and_then(|s| s.to_str()).unwrap_or_default().to_string();
            let mid = Point::from((r.loc.x + r.size.w / 2.0, r.loc.y + r.size.h / 2.0));
            let now: Duration = self.clock.now().into();
            self.wm.record_dock_launch(program.unwrap_or(&exec).to_string(), exec, mid, now);
        }
        self.spawn_shell_command_with_id(program, argv);
        true
    }

    fn split_from_desktop(&mut self, entry: &favor_shell::desktop::DesktopEntry, app: &str) {
        if self.builtin_shell.dock().is_some_and(|d| d.item_by_id(app).is_some()) {
            return self.tablet_split_app(app, false);
        }
        let ws = self.wm.workspaces.active();
        let windows = self.shell_window_summaries();
        let open = windows.iter().rev().find(|w| w.workspace == ws && w.app_id.eq_ignore_ascii_case(app)).map(|w| w.id);
        if let Some(id) = open {
            if self.wm.window_by_id(id).is_some_and(|w| w.minimized) {
                let _ = self.wm_unminimize_window(id);
            }
            return self.tablet_split(id, false);
        }
        self.tablet_split_wait(false);
        let (program, args) = open_command_for_entry(entry);
        let argv: Vec<String> = std::iter::once(program).chain(args).collect();
        self.spawn_shell_command(&argv);
    }

    /// The dock's program takes a half of the screen: its open window, or a new one.
    /// The latest window of the program with this desktop id.
    fn window_of_app(&self, app_id: &str) -> Option<u64> {
        let ids = &self.builtin_shell.dock()?.item_by_id(app_id)?.window_ids;
        self.wm.windows.iter().filter(|w| ids.contains(&w.id) && w.window.alive() && self.wm.owner_of(w.id).is_none()).max_by_key(|w| w.used).map(|w| w.id)
    }

    /// The program of the dock opens over the others, in a circle (`SystemShortcut.BubbleShortcut`).
    fn bubble_app(&mut self, app_id: &str) {
        match self.window_of_app(app_id) {
            Some(id) => self.bubble_shown(id),
            None => {
                self.wm_bubble_wait();
                self.launch_dock_app(app_id, None);
            }
        }
        self.close_overview(false);
    }

    fn tablet_split_app(&mut self, app_id: &str, first: bool) {
        let summaries = self.shell_window_summaries();
        let ws = self.wm.workspaces.active();
        let decision = self
            .builtin_shell
            .dock()
            .and_then(|d| d.item_by_id(app_id))
            .map(|item| dock_click_decision_with_previews(item, &summaries, ws, false, false));
        match decision {
            Some(DockClickDecision::FocusWindow(id) | DockClickDecision::MinimizeWindow(id)) => {
                if self.wm.window_by_id(id).is_some_and(|w| w.minimized) {
                    let _ = self.wm_unminimize_window(id);
                }
                self.tablet_split(id, first);
            }
            _ => {
                self.tablet_split_wait(first);
                self.launch_dock_app(app_id, None);
            }
        }
        self.close_overview(false);
    }

    fn launch_dock_app(&mut self, app_id: &str, gpu: Option<&str>) {
        let exec = self.builtin_shell.dock().and_then(|d| d.item_by_id(app_id)).map(|it| it.exec.clone()).unwrap_or_default();
        self.launch_dock_command(app_id, &exec, gpu);
    }

    /// Starts `exec` out of the icon of `app_id`: the program itself or a row of its menu.
    fn launch_dock_command(&mut self, app_id: &str, exec: &[String], gpu: Option<&str>) {
        if exec.is_empty() {
            return;
        }
        let now: Duration = self.clock.now().into();
        if let Some(origin) = self.dock_icon_center_for_app(app_id) {
            let exec_name =
                exec.first().and_then(|p| Path::new(p).file_name()).and_then(|s| s.to_str()).unwrap_or(app_id).to_string();
            self.wm.record_dock_launch(app_id.to_string(), exec_name, origin, now);
        }
        self.spawn_shell_command_on_gpu(Some(app_id), exec, gpu);
        if let Some(dock) = self.builtin_shell.dock_mut() {
            dock.start_launch_bounce(app_id, now);
        }
        self.mark_dirty();
    }

    fn handle_dock_menu_action(&mut self, app_id: &str, idx: usize) {
        let Some(action) = DockMenuAction::from_index(idx) else {
            return;
        };
        match action {
            DockMenuAction::NewWindow => self.launch_dock_app(app_id, None),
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
        if let Err(err) = favor_config::create_user_dir(&dest_dir) {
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
            // The clipboard comes from any program of the session, and the compositor runs as root.
            let _rights = match favor_fileops::unpriv::as_person() {
                Ok(rights) => rights,
                Err(err) => {
                    warn!(%err, "Desktop paste: the rights of the person could not be taken");
                    return;
                }
            };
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
    pub fn prepare_shell_render<R: FavorRenderer>(&mut self, output: &Output, renderer: &mut R)
    where
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        self.check_pen_calibration(output);
        self.builtin_shell.privacy_dot_on = self.tablet_mode.is_on();
        if self.builtin_shell.privacy_dot_on {
            self.builtin_shell.make_privacy_dot(output.current_scale().fractional_scale());
        }
        self.tidy_spots();
        self.builtin_shell.prepare_pen_calibration(
            output,
            self.pen_calibration.as_mut(),
            &self.wm.settings,
            renderer,
        );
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
        if self.builtin_shell.is_drag_ghost_visible() {
            self.builtin_shell.drag_ghost_pos = global_pos;
            self.mark_dirty();
        }
        if !self.builtin_shell.is_enabled() || self.builtin_shell.is_installer_mode() {
            return;
        }
        if self.is_session_locked()
            || self.builtin_shell.is_power_menu_open()
            || self.builtin_shell.is_screenshot_ui_open()
        {
            self.cancel_hot_corner_charge(true);
            if self.builtin_shell.is_screenshot_ui_open() {
                let out_geo = self.builtin_shell.screenshot_geo();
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
        let suppressed = self.builtin_shell.is_switcher_open()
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

        self.side_docks_pointer(global_pos);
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
            // A card carried off the panel's monitor lights up the one it would go to.
            let drop = if self.builtin_shell.overview().is_some_and(OverviewLayer::is_actively_dragging) {
                self.output_name_at((global_pos.x, global_pos.y))
                    .filter(|n| self.shell_primary_output_name().as_deref() != Some(n.as_str()))
            } else {
                None
            };
            if drop != self.builtin_shell.overview_drop_output {
                self.builtin_shell.overview_drop_output = drop;
                self.mark_dirty();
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
            let off = self.builtin_shell.desktop_main_offset();
            if let Some(desk) = self.builtin_shell.desktop_mut() {
                desk.on_pointer_motion_mods(local_x + off.x as f32, local_y + off.y as f32, mods.ctrl, mods.alt);
            }
            let is_icon_drag = self.builtin_shell.is_desktop_dragging_icons();
            // Over a window the icons are dragged as files: any program can take them. The desktop
            // goes on with its own drag, for when they are carried back.
            if is_icon_drag {
                let over = self.files_go_to_window(global_pos);
                if over && (!self.desktop_icons_out || !self.builtin_shell.is_drag_ghost_visible()) {
                    let paths = self.builtin_shell.desktop().map(DesktopLayer::dragged_paths).unwrap_or_default();
                    if !self.desktop_icons_out && !paths.is_empty() {
                        self.desktop_icons_out = self.drag_files(crate::shell::xdnd::paths_to_file_uris(&paths)).is_ok();
                    }
                    // The icons themselves are under the windows.
                    if self.desktop_icons_out {
                        self.builtin_shell.show_drag_ghost(paths);
                    }
                } else if !over && self.desktop_icons_out {
                    self.builtin_shell.hide_drag_ghost();
                }
                self.builtin_shell.drag_ghost_pos = global_pos;
            }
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
    /// Files dragged out of Files and let go where no window is: they go onto the desktop
    /// (moved, as Files does within one disk; Ctrl copies, Alt links).
    pub fn drop_files_on_desktop(&mut self, uris: &[String], foreign: bool, global_pos: Point<f64, Logical>) {
        use favor_fileops::clipboard::DragAction;
        let paths: Vec<PathBuf> =
            uris.iter().filter_map(|u| favor_fileops::xbel::file_uri_to_path(u)).collect();
        if paths.is_empty() {
            return;
        }
        let mods = self.seat.get_keyboard().map(|kb| kb.modifier_state()).unwrap_or_default();
        // The desktop has the rights of the system: what a program names is not taken from its place.
        let action = if mods.ctrl || foreign {
            DragAction::Copy
        } else if mods.alt {
            DragAction::Link
        } else {
            DragAction::Auto
        };
        self.drop_paths_on_desktop(paths, action, global_pos);
    }

    /// Files let go here are for a window: neither the desktop nor the dock or a panel above it.
    pub(crate) fn files_go_to_window(&self, pos: Point<f64, Logical>) -> bool {
        self.wm_window_under(pos).is_some() && !matches!(self.surface_under(pos), Some((crate::focus::PointerFocusTarget::ShellLayer(_), _)))
    }

    pub(crate) fn drop_paths_on_desktop(&mut self, paths: Vec<PathBuf>, action: favor_fileops::clipboard::DragAction, global_pos: Point<f64, Logical>) {
        let out_geo = self.builtin_shell.last_output_geo;
        let off = self.builtin_shell.desktop_main_offset();
        let x = (global_pos.x - out_geo.loc.x as f64) as f32 + off.x as f32;
        let y = (global_pos.y - out_geo.loc.y as f64) as f32 + off.y as f32;
        if let Some(desk) = self.builtin_shell.desktop_mut() {
            desk.drop_external_files_at(paths, action, x, y);
        }
        self.drain_shell_actions();
        self.mark_dirty();
    }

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

        // Icons of the desktop that were dragged over a window (see the motion): that window takes
        // them, or they are let go on the desktop as if they had never left it.
        if !pressed && button == 0x110 && std::mem::take(&mut self.desktop_icons_out) && self.builtin_shell.is_desktop_dragging_icons() {
            if self.files_go_to_window(global_pos) {
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.cancel_icon_drag_external(false);
                }
                self.builtin_shell.desktop_drag_pointer = None;
                self.mark_dirty();
            } else {
                self.server_dnd_files = None;
                let _ = self.shell_on_pointer_button_pre(button, pressed, global_pos);
            }
            // The release ends the drag of files too.
            return false;
        }

        // Finish an active screenshot region drag even if released outside the primary output.
        if !pressed && button == 0x110 && self.builtin_shell.is_screenshot_dragging() {
            let geo = self.builtin_shell.screenshot_geo();
            let (x, y) = ((global_pos.x - geo.loc.x as f64) as f32, (global_pos.y - geo.loc.y as f64) as f32);
            if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                ss.on_pointer_motion(x, y);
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
            // Dropped on another monitor: the window moves there.
            if self.builtin_shell.overview_drop_output.take().is_some()
                && self.builtin_shell.overview().is_some_and(OverviewLayer::is_actively_dragging)
            {
                let rect = self.builtin_shell.overview_drag_global().map(|d| d.1);
                if let Some(id) = self.builtin_shell.overview_mut().and_then(OverviewLayer::take_window_drag) {
                    self.overview_drop_window(id, (global_pos.x, global_pos.y), rect);
                }
                self.sync_shell_slint_timer();
                return true;
            }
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

                // 2. Check cross-window drop onto `favor-files` or an XWayland / Windows (Wine) window.
                let under_win = self.wm_window_under(global_pos);
                let over_favor_files = under_win.as_ref().is_some_and(|(_, win)| {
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
                if let (Some((_, win)), Some(display)) = (under_win, self.xdisplay) {
                    if let Some(xs) = win.0.x11_surface() {
                        let paths = self
                            .builtin_shell
                            .desktop()
                            .map(DesktopLayer::dragged_paths)
                            .unwrap_or_default();
                        if !paths.is_empty() {
                            self.builtin_shell.desktop_dock_drop_active = false;
                            if let Some(dock) = self.builtin_shell.dock_mut() {
                                dock.set_drop_target(None, None, now);
                            }
                            if let Some(desk) = self.builtin_shell.desktop_mut() {
                                desk.cancel_icon_drag_external(false);
                            }
                            let uris = crate::shell::xdnd::paths_to_file_uris(&paths);
                            let k = self.xwayland_scale.max(1.0);
                            crate::shell::xdnd::drop_uris_on_x11(
                                display,
                                xs.window_id(),
                                (global_pos.x * k).round() as i32,
                                (global_pos.y * k).round() as i32,
                                uris,
                            );
                            self.sync_dock_visibility();
                            self.mark_dirty();
                            return true;
                        }
                    }
                }
            }

            if self.builtin_shell.desktop_dock_drop_active {
                self.builtin_shell.desktop_dock_drop_active = false;
                if let Some(dock) = self.builtin_shell.dock_mut() {
                    dock.set_drop_target(None, None, now);
                }
                self.sync_dock_visibility();
            }

            let off = self.builtin_shell.desktop_main_offset();
            if let Some(desk) = self.builtin_shell.desktop_mut() {
                desk.on_pointer_motion_mods(local_x + off.x as f32, local_y + off.y as f32, mods.ctrl, mods.alt);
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
                let off = self.builtin_shell.desktop_main_offset();
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.drop_external_files_at(paths, action, local_x + off.x as f32, local_y + off.y as f32);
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
            let on_topbar = !self.builtin_shell.top_bar_off
                && local_x >= 0.0
                && local_x < out_geo.size.w as f32
                && local_y >= 0.0
                && local_y < bar_height() as f32;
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
            let mo = self.builtin_shell.menu_origin();
            let (mx, my) = ((global_pos.x - mo.x as f64) as f32, (global_pos.y - mo.y as f64) as f32);
            let inside = self
                .builtin_shell
                .context_menu
                .as_ref()
                .is_some_and(|m| m.hit_contains(mx, my));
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
            ShellLayerId::SideDock(i) => {
                if let Some(dock) = self.builtin_shell.side_dock_mut(i) {
                    dock.on_pointer_motion(local.x as f32, local.y as f32);
                }
                self.sync_side_docks_visibility();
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
            ShellLayerId::Volume => {
                if let Some(osd) = self.builtin_shell.osd.as_ref() {
                    osd.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::ClipCard => {
                self.clip_card_touched();
                if let Some(l) = self.builtin_shell.clip_card_layer() {
                    l.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::RecordPanel => {
                self.builtin_shell.record_panel_motion(local);
            }
            ShellLayerId::SoundSheet => {
                self.builtin_shell.sound_sheet_motion(local);
                self.drain_sound_sheet();
            }
            ShellLayerId::PenCard => {
                if let Some(l) = self.builtin_shell.pen_card_layer() {
                    l.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::ShotCard => {
                self.shot_card_touched();
                if let Some(l) = self.builtin_shell.shot_card_layer() {
                    l.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::Tour => {
                if let Some(t) = self.builtin_shell.tour.as_ref() {
                    t.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::Banner => {
                if let Some(bn) = self.builtin_shell.banner.as_ref() {
                    bn.on_pointer_motion(local.x as f32, local.y as f32);
                }
                self.hold_banners(true);
            }
            ShellLayerId::Overview if self.builtin_shell.overview_side_drag.is_some() => {
                self.side_card_drag_motion(local);
            }
            ShellLayerId::Overview if self.pointer_on_side_overview() && !self.builtin_shell.is_overview_dragging() => {
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.on_pointer_leave();
                }
                let pos = Point::<f64, Logical>::from(self.builtin_shell.overview_side_pos.get());
                let hover = self.builtin_shell.overview_side.iter().find(|(_, _, r)| r.contains(pos)).map(|(id, _, _)| *id);
                if hover != self.builtin_shell.overview_side_hover {
                    self.builtin_shell.overview_side_hover = hover;
                    self.mark_dirty();
                }
            }
            ShellLayerId::Overview => {
                if self.builtin_shell.overview_side_hover.take().is_some() {
                    self.mark_dirty();
                }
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
            ShellLayerId::Call => {
                if let Some(c) = self.builtin_shell.call.as_ref() {
                    c.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::Screenshot => {
                if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                    ss.on_pointer_motion(local.x as f32, local.y as f32);
                }
                self.update_screenshot_cursor_local(local.x as f32, local.y as f32);
            }
        }
        self.queue_shell_actions();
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
            ShellLayerId::SideDock(i) => {
                if let Some(dock) = self.builtin_shell.side_dock_mut(i) {
                    dock.on_pointer_leave();
                }
                self.sync_side_docks_visibility();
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
            ShellLayerId::Volume => {
                if let Some(osd) = self.builtin_shell.osd.as_ref() {
                    osd.on_pointer_leave();
                }
            }
            ShellLayerId::ClipCard => {
                if let Some(l) = self.builtin_shell.clip_card_layer() {
                    l.on_pointer_leave();
                }
            }
            ShellLayerId::RecordPanel => {
                if let Some(l) = self.builtin_shell.record_panel_layer() {
                    l.on_pointer_leave();
                }
            }
            ShellLayerId::SoundSheet => {
                if let Some(l) = self.builtin_shell.sound_sheet_layer() {
                    l.on_pointer_leave();
                }
            }
            ShellLayerId::PenCard => {
                if let Some(l) = self.builtin_shell.pen_card_layer() {
                    l.on_pointer_leave();
                }
            }
            ShellLayerId::ShotCard => {
                if let Some(l) = self.builtin_shell.shot_card_layer() {
                    l.on_pointer_leave();
                }
            }
            ShellLayerId::Tour => {
                if let Some(t) = self.builtin_shell.tour.as_ref() {
                    t.on_pointer_leave();
                }
            }
            ShellLayerId::Banner => {
                if let Some(bn) = self.builtin_shell.banner.as_ref() {
                    bn.on_pointer_leave();
                }
                self.hold_banners(false);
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
            ShellLayerId::Call => {
                if let Some(c) = self.builtin_shell.call.as_ref() {
                    c.on_pointer_leave();
                }
            }
            ShellLayerId::Screenshot => {
                if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                    ss.on_pointer_leave();
                }
            }
        }
        self.queue_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// The pointer is on a monitor other than the panel's while the overview is open.
    /// The monitor at a global point.
    fn output_name_at(&self, at: (f64, f64)) -> Option<String> {
        let p = Point::<f64, Logical>::from(at);
        self.space
            .outputs()
            .find(|o| self.space.output_geometry(o).is_some_and(|g| g.to_f64().contains(p)))
            .map(|o| o.name())
    }

    /// The monitor a window is shown on in the overview.
    fn overview_window_output(&self, id: u64) -> Option<String> {
        if let Some((_, o, _)) = self.builtin_shell.overview_side.iter().find(|(w, _, _)| *w == id) {
            return Some(o.clone());
        }
        self.shell_primary_output_name()
    }

    /// Overview on another monitor: a click opens a card's window, a drag carries it to any
    /// monitor (onto the workspace strip too), the middle button closes it, and a click
    /// beside the cards closes the overview.
    fn side_overview_button(&mut self, button: u32, pressed: bool) {
        // Not `self.pointer.current_location()`: the pointer is locked here.
        let (x, y) = self.builtin_shell.overview_side_pos.get();
        let card_at = |shell: &BuiltinShell, x: f64, y: f64| {
            let pos = Point::<f64, Logical>::from((x, y));
            shell.overview_side.iter().find(|(_, _, r)| r.contains(pos)).map(|(id, _, r)| (*id, *r))
        };
        match (button, pressed) {
            (0x110, true) => {
                if let Some((id, r)) = card_at(&self.builtin_shell, x, y) {
                    self.builtin_shell.overview_side_drag = Some(SideCardDrag {
                        id,
                        origin: self.builtin_shell.overview_side_origin.get(),
                        press: (x, y),
                        cur: (x, y),
                        grab: (((x - r.loc.x) / r.size.w.max(1.0)).clamp(0.0, 1.0), ((y - r.loc.y) / r.size.h.max(1.0)).clamp(0.0, 1.0)),
                        size: (r.size.w, r.size.h),
                        active: false,
                    });
                }
            }
            (0x110, false) => {
                let drag = self.builtin_shell.overview_side_drag.take();
                self.builtin_shell.overview_drop_output = None;
                match drag {
                    Some(d) if d.active => {
                        let rect = self.builtin_shell.overview_drag_global_of(&d);
                        self.overview_drop_window(d.id, d.cur, Some(rect));
                    }
                    Some(d) => {
                        self.close_overview(false);
                        let _ = self.wm_focus_window(d.id);
                    }
                    None if card_at(&self.builtin_shell, x, y).is_none() => self.close_overview(true),
                    None => {}
                }
                self.mark_dirty();
            }
            (0x112, false) => {
                if let Some((id, _)) = card_at(&self.builtin_shell, x, y) {
                    let _ = self.wm_close_window(id);
                    self.sync_overview_state();
                    self.mark_dirty();
                }
            }
            _ => {}
        }
    }

    fn side_card_drag_motion(&mut self, local: Point<f64, Logical>) {
        let Some(mut d) = self.builtin_shell.overview_side_drag else { return };
        d.cur = (d.origin.0 + local.x, d.origin.1 + local.y);
        if !d.active && ((d.cur.0 - d.press.0).powi(2) + (d.cur.1 - d.press.1).powi(2)).sqrt() >= 8.0 {
            d.active = true;
        }
        self.builtin_shell.overview_side_drag = Some(d);
        if d.active {
            let own = self.overview_window_output(d.id);
            self.builtin_shell.overview_drop_output = self.output_name_at(d.cur).filter(|n| Some(n) != own.as_ref());
            self.mark_dirty();
        }
    }

    /// A window card dropped at global `at` in the overview: onto another monitor it moves
    /// there (onto the panel monitor's workspace strip — to that workspace), and the card
    /// glides from where it was let go to its new place.
    fn overview_drop_window(&mut self, id: u64, at: (f64, f64), from: Option<Rectangle<f64, Logical>>) {
        let target = self.space.outputs().find(|o| {
            self.space.output_geometry(o).is_some_and(|g| g.to_f64().contains(Point::<f64, Logical>::from(at)))
        }).cloned();
        let Some(target) = target else { return };
        // The cards rearrange after a drop: the frame comes back with the next pointer motion,
        // over the card that is then under the pointer.
        self.builtin_shell.overview_side_hover = None;
        let own = self.overview_window_output(id);
        let primary = self.shell_primary_output_name();
        let mut workspace = None;
        if primary.as_deref() == Some(target.name().as_str()) {
            if let Some(geo) = self.space.output_geometry(&target) {
                let ws_count = self.wm.workspaces.count().clamp(1, MAX_WORKSPACES);
                let (lx, ly) = ((at.0 - geo.loc.x as f64) as f32, (at.1 - geo.loc.y as f64) as f32);
                workspace = match favor_shell::overview::hit_test_workspace_strip(geo.size.w as f32, ws_count as usize, lx, ly) {
                    favor_shell::overview::WorkspaceStripHit::Workspace(ws) if ws != self.wm.workspaces.active() => Some(ws),
                    favor_shell::overview::WorkspaceStripHit::AddWorkspace if ws_count < MAX_WORKSPACES => {
                        Some(ws_count + 1)
                    }
                    _ => None,
                };
            }
        }
        if own.as_deref() != Some(target.name().as_str()) {
            self.wm_move_window_to_output(id, &target);
            // The card starts where it was let go and glides to its place there.
            if let Some(r) = from {
                self.builtin_shell.overview_side.retain(|(w, _, _)| *w != id);
                self.builtin_shell.overview_side.push((id, target.name(), r));
            }
        }
        if let Some(ws) = workspace {
            let _ = self.wm_move_window_to_workspace(id, ws, false);
        }
        self.sync_overview_state();
        self.mark_dirty();
    }

    fn pointer_on_side_overview(&self) -> bool {
        self.builtin_shell.is_overview_open() && self.builtin_shell.overview_pointer_side.get()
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
            ShellLayerId::SideDock(i) => {
                if let Some(dock) = self.builtin_shell.side_dock(i) {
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
            ShellLayerId::Volume => {
                if let Some(osd) = self.builtin_shell.osd.as_ref() {
                    osd.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::ClipCard => {
                self.clip_card_touched();
                if let Some(l) = self.builtin_shell.clip_card_layer() {
                    l.on_pointer_button(button, pressed);
                }
                self.drain_clip_card();
            }
            ShellLayerId::RecordPanel => self.record_panel_button(button, pressed),
            ShellLayerId::SoundSheet => self.sound_sheet_button(button, pressed),
            ShellLayerId::PenCard => {
                if let Some(l) = self.builtin_shell.pen_card_layer() {
                    l.on_pointer_button(button, pressed);
                }
                self.drain_pen_card();
            }
            ShellLayerId::ShotCard => {
                self.shot_card_touched();
                if let Some(l) = self.builtin_shell.shot_card_layer() {
                    l.on_pointer_button(button, pressed);
                }
                self.drain_shot_card();
            }
            ShellLayerId::Tour => {
                let (done, no) = self.builtin_shell.tour.as_ref().map_or((false, false), |t| {
                    t.on_pointer_button(button, pressed);
                    (t.take_skipped(), t.take_declined())
                });
                if self.pinned.asks().is_some() {
                    if done || no {
                        self.pin_answered(done);
                    }
                } else if done {
                    self.tour_pressed();
                }
            }
            ShellLayerId::Banner => {
                if let Some(bn) = self.builtin_shell.banner.as_ref() {
                    bn.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::Overview
                if self.builtin_shell.overview_side_drag.is_some()
                    || (self.pointer_on_side_overview() && !self.builtin_shell.is_overview_dragging()) =>
            {
                self.side_overview_button(button, pressed);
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
            ShellLayerId::Call => {
                if let Some(c) = self.builtin_shell.call.as_ref() {
                    c.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::Screenshot => {
                if let Some(ss) = self.builtin_shell.screenshot_ui.as_mut() {
                    ss.on_pointer_button(button, pressed);
                }
            }
        }
        self.queue_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Clicks and scrolls reach the shell from inside the pointer's grab, which holds the
    /// pointer's lock: an action that asks where the pointer is (the screenshot frame, the
    /// theme reveal, a menu at the pointer) would wait on that lock forever and freeze the
    /// screen. The actions run as soon as this event is handled.
    ///
    /// The same holds for the keyboard: a key handled by a shell layer runs inside the keyboard's
    /// lock, and an action that focuses a window (Alt+Tab to another workspace) asks the keyboard
    /// whether it is grabbed and waited on it forever.
    ///
    /// Moving onto a layer and off it is no exception: a lifted finger takes the pointer away from
    /// the button it has just pressed, before what the button does has run.
    ///
    /// They run at the end of the input event (`run_queued_shell_actions`), else on the next
    /// idle of the event loop.
    fn queue_shell_actions(&mut self) {
        if std::mem::replace(&mut self.shell_actions_queued, true) {
            return;
        }
        self.handle.insert_idle(|state| state.run_queued_shell_actions());
    }

    /// Runs the shell actions queued by pointer or keyboard input. Call only where no input lock
    /// is held.
    pub fn run_queued_shell_actions(&mut self) {
        if !std::mem::take(&mut self.shell_actions_queued) {
            return;
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// The wheel or two fingers over a dock with more icons than fit: it scrolls. False when
    /// all icons fit (the wheel then goes through the windows of the program).
    pub fn scroll_dock(&mut self, layer: ShellLayerId, frame: &smithay::input::pointer::AxisFrame) -> bool {
        let along = |x: f64, y: f64| if x.abs() > y.abs() { x as f32 } else { y as f32 };
        let turns = frame.v120.map(|(x, y)| along(f64::from(x), f64::from(y)) / 120.0).filter(|t| *t != 0.0);
        let pixels = if turns.is_some() { 0.0 } else { along(frame.axis.0, frame.axis.1) };
        let dock = match layer {
            ShellLayerId::SideDock(i) => self.builtin_shell.side_dock_mut(i),
            _ => self.builtin_shell.dock_mut(),
        };
        let taken = dock.is_some_and(|d| d.on_wheel(turns.unwrap_or(0.0), pixels));
        if taken {
            self.close_dock_preview(true);
            self.mark_dirty();
        }
        taken
    }

    /// The dock has more icons than fit.
    pub(crate) fn dock_overfull(&self) -> bool {
        self.builtin_shell.dock().is_some_and(|d| d.overfull())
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
            ShellLayerId::ContextMenu => {
                if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
                    menu.on_pointer_scroll(delta_x, delta_y);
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
        self.queue_shell_actions();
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
                if self.builtin_shell.list_typing.is_some() {
                    if let Some(cal) = self.builtin_shell.calendar.as_ref() {
                        cal.on_key(keysym, utf8, pressed);
                    }
                } else if pressed && keysym == 0xff1b {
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
            ShellLayerId::Call => {}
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
            ShellLayerId::Banner => {
                if let Some(bn) = self.builtin_shell.banner.as_ref() {
                    bn.on_key(keysym, utf8, pressed);
                }
            }
            ShellLayerId::WindowSwitcher | ShellLayerId::Dock | ShellLayerId::SideDock(_) | ShellLayerId::Tour | ShellLayerId::Volume | ShellLayerId::ShotCard | ShellLayerId::ClipCard | ShellLayerId::PenCard | ShellLayerId::RecordPanel | ShellLayerId::SoundSheet => {}
        }
        self.queue_shell_actions();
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
        if self.builtin_shell.overview_open_folder.is_some() {
            match ov.folder_entry_at(x, y) {
                None => self.builtin_shell.overview_open_folder = None,
                Some(app) => self.builtin_shell.overview_drag_app_id = app,
            }
            return;
        }

        match ov.grid_entry_at(x, y) {
            Some(Ok(app)) => self.builtin_shell.overview_drag_app_id = Some(app),
            Some(Err(folder)) => self.builtin_shell.overview_pending_folder = Some(folder),
            None => {}
        }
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

/// Links are copied as links. Runs with the rights of the person (`unpriv::as_person`): what they
/// may not read is refused, what lands on the desktop is theirs.
fn paste_one_path(src: &Path, dest_dir: &Path, cut: bool) -> io::Result<()> {
    let Some(name) = src.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return Ok(());
    };
    let meta = fs::symlink_metadata(src)?;
    // What the person may read but not take away is copied.
    let cut = cut && favor_fileops::fsops::may_take_away(src);
    let dst = unique_dest_path(dest_dir, &name);
    if cut && fs::rename(src, &dst).is_ok() {
        return Ok(());
    }
    let whole = copy_recursive(src, &dst)?;
    if cut && whole {
        if meta.is_dir() {
            let _ = fs::remove_dir_all(src);
        } else {
            let _ = fs::remove_file(src);
        }
    }
    Ok(())
}

/// False when something inside a folder was left out.
fn copy_recursive(src: &Path, dst: &Path) -> io::Result<bool> {
    let meta = fs::symlink_metadata(src)?;
    let mut whole = true;
    if meta.file_type().is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
    } else if meta.is_dir() {
        let inside = fs::read_dir(src)?;
        fs::create_dir_all(dst)?;
        for entry in inside.flatten() {
            whole &= match copy_recursive(&entry.path(), &dst.join(entry.file_name())) {
                // Skipped quietly, as Files does with what it may not read.
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => false,
                r => r?,
            };
        }
    } else if meta.is_file() {
        // Where it was downloaded from comes with it, before a read-only file refuses it.
        use std::os::unix::fs::PermissionsExt;
        let mut from = fs::File::open(src)?;
        io::copy(&mut from, &mut fs::File::create(dst)?)?;
        favor_fileops::scripts::mark_copy(src, dst);
        // Set-uid/set-gid must not survive a change of owner.
        let _ = fs::set_permissions(dst, fs::Permissions::from_mode(meta.permissions().mode() & 0o777));
    } else {
        // Device nodes, sockets, fifos: nothing to paste.
        whole = false;
    }
    Ok(whole)
}

/// Whether a program is a game, by the kind its menu entry names. Games of Steam run without an
/// entry of their own.
fn is_game(app: &str, kinds: &[String], fullscreen: bool) -> bool {
    let has = |k: &str| kinds.iter().any(|x| x.eq_ignore_ascii_case(k));
    has("Game") || app.starts_with("steam_app_") || (fullscreen && has("Android"))
}

#[cfg(test)]
mod game_tests {
    #[test]
    fn games_are_known_by_their_kind() {
        let game = |app: &str, k: &str, full| super::is_game(app, &k.split(';').map(str::to_string).collect::<Vec<_>>(), full);
        assert!(game("org.supertuxkart", "Game;ArcadeGame", false));
        assert!(game("steam_app_730", "", false), "no entry of its own");
        assert!(game("favor-android-some.game", "Android;Application", true));
        assert!(!game("favor-android-some.chat", "Android;Application", false));
        assert!(!game("firefox", "Network;WebBrowser", true), "a film");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_menu_under_a_finger_springs_open() {
        let (zoom, alpha) = popup_pose(0.0, false);
        assert!((zoom - 0.5).abs() < 1e-3 && alpha == 0.0);
        let (zoom, alpha) = popup_pose(0.5, false);
        assert!((zoom - 1.02).abs() < 1e-3 && alpha == 1.0, "{zoom}");
        assert!((popup_pose(1.0, false).0 - 1.0).abs() < 1e-3);
        assert!((popup_pose(1.0, true).0 - 1.0).abs() < 1e-3 && popup_pose(0.5, true).1 == 1.0);
        let (zoom, alpha) = popup_pose(0.0, true);
        assert!((zoom - 0.5).abs() < 1e-3 && alpha < 1e-3);
    }
    use favor_config::DockVisibility;

    #[test]
    fn desktop_paste_takes_only_what_the_user_may_read() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("favor-paste-guard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (from, to) = (dir.join("from"), dir.join("to"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&to).unwrap();
        let secret = from.join("secret");
        fs::write(&secret, "x").unwrap();
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
        assert!(paste_one_path(&secret, &to, false).is_err());
        assert!(!to.join("secret").exists());
        // A link is copied as a link, never as what it points at.
        std::os::unix::fs::symlink("/etc/hostname", from.join("link")).unwrap();
        paste_one_path(&from.join("link"), &to, false).unwrap();
        assert!(fs::symlink_metadata(to.join("link")).unwrap().file_type().is_symlink());
        let suid = from.join("prog");
        fs::write(&suid, "x").unwrap();
        fs::set_permissions(&suid, fs::Permissions::from_mode(0o4755)).unwrap();
        paste_one_path(&suid, &to, false).unwrap();
        assert_eq!(fs::metadata(to.join("prog")).unwrap().permissions().mode() & 0o7777, 0o755);
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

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
        let spec = dock_exclusive_zone_spec(&settings.dock).expect("always reserves bottom zone");
        assert_eq!(spec.edge, ExclusiveEdge::Bottom);
        assert!(spec.size >= 70);

        settings.dock.position = DockPosition::Left;
        let spec = dock_exclusive_zone_spec(&settings.dock).expect("always reserves left zone");
        assert_eq!(spec.edge, ExclusiveEdge::Left);

        // Smart hiding: windows use the whole screen, the dock hides when covered.
        settings.dock.visibility = DockVisibility::Intelligent;
        assert!(dock_exclusive_zone_spec(&settings.dock).is_none());

        settings.dock.visibility = DockVisibility::AutoHide;
        assert!(dock_exclusive_zone_spec(&settings.dock).is_none());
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

    #[test]
    fn resolves_only_external_linux_executables() {
        assert!(resolve_external_linux_exe("favor-files").is_none());
        assert!(resolve_external_linux_exe("/usr/bin/favor-settings").is_none());
        assert!(resolve_external_linux_exe("flatpak").is_none());
        assert!(resolve_external_linux_exe("sh").is_none());

        let dir = std::env::temp_dir().join(format!("favor-comp-ext-exe-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let elf = dir.join("custom-app");
        fs::write(&elf, b"\x7fELF\x02\x01\x01\x00").unwrap();
        assert_eq!(
            resolve_external_linux_exe(&elf.to_string_lossy()),
            Some(elf.clone())
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Resolves an external (non-FavorOS built-in, non-container-wrapper) Linux executable path so
/// app-menu / dock launches can offer the "Resolve dependencies" dialog when shared libs are missing.
fn resolve_external_linux_exe(program: &str) -> Option<PathBuf> {
    let base = Path::new(program).file_name()?.to_str()?;
    if base.starts_with("favor-")
        || matches!(
            base,
            "flatpak" | "sh" | "bash" | "dash" | "env" | "xdg-open" | "wine" | "wineserver" | "firefox"
        )
    {
        return None;
    }
    let candidate = if program.contains('/') {
        PathBuf::from(program)
    } else {
        let path_env = std::env::var_os("PATH")?;
        std::env::split_paths(&path_env)
            .map(|d| d.join(program))
            .find(|p| p.is_file())?
    };
    if candidate.is_file() && favor_fileops::apps::is_linux_program(&candidate) {
        Some(candidate)
    } else {
        None
    }
}

/// Background launcher for external Linux apps invoked from the App Menu / Dock:
/// checks missing host libraries before start and watches stderr for runtime missing-library crashes.
fn spawn_with_dep_watch(exe_path: &Path, launch_argv: &[String], socket_name: &str, gpu_env: &[(String, String)]) {
    let is_appimage = exe_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("appimage"));
    let is_run = exe_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("run"));

    let mut missing = if !is_appimage {
        favor_fileops::apps::missing_host_shared_libs(exe_path)
    } else {
        Vec::new()
    };
    if is_run {
        for lib in favor_fileops::apps::known_installer_missing_libs(exe_path) {
            if !missing.contains(&lib) {
                missing.push(lib);
            }
        }
    }

    let open_fix_deps = |libs: &[String]| {
        let mut c = Command::new("favor-pkg");
        c.arg("--fix-deps").arg(exe_path);
        if !libs.is_empty() {
            c.arg("--missing").arg(libs.join(","));
        }
        let _ = c
            .env("WAYLAND_DISPLAY", socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_CURRENT_DESKTOP", "favor")
            .env("GNOME_DESKTOP_SESSION_ID", "this-is-deprecated")
            .stdin(Stdio::null())
            .spawn();
    };

    if !missing.is_empty() {
        open_fix_deps(&missing);
        return;
    }

    let Some(program) = launch_argv.first() else {
        return;
    };
    let mut cmd = Command::new(program);
    if is_appimage {
        favor_fileops::apps::appimage_env(&mut cmd, exe_path);
    }
    let Ok(mut child) = cmd
        .args(&launch_argv[1..])
        .env("WAYLAND_DISPLAY", socket_name)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", "favor")
        .env("GNOME_DESKTOP_SESSION_ID", "this-is-deprecated")
        .envs(gpu_env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return;
    };

    use std::io::Read;
    let mut captured = Vec::new();
    if let Some(mut err) = child.stderr.take() {
        let mut buf = [0u8; 4096];
        while let Ok(n) = err.read(&mut buf) {
            if n == 0 {
                break;
            }
            if captured.len() < 16384 {
                let keep = (16384 - captured.len()).min(n);
                captured.extend_from_slice(&buf[..keep]);
            }
        }
    }
    if let Ok(status) = child.wait() {
        if !status.success() {
            let text = String::from_utf8_lossy(&captured);
            let detected = favor_fileops::apps::parse_runtime_missing_libs(&text);
            if !detected.is_empty() {
                open_fix_deps(&detected);
            }
        }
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

#[derive(Clone, Copy, Debug)]
enum TrayAsk {
    Activate,
    Menu,
}

#[derive(Debug)]
struct TrayReply {
    ask: TrayAsk,
    key: String,
    x: f32,
    sx: i32,
    sy: i32,
    reply: Option<String>,
}
