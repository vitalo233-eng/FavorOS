//! Built-in Slint desktop shell embedded in `wili-comp`:
//! `TopBar`, `Desktop` (greeting + icons), `Dock` (pinned + running apps), and shared `ContextMenu`.

use std::{
    fs, io::{self, Read},
    mem::MaybeUninit,
    os::unix::io::{AsFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::{SolidColorBuffer, SolidColorRenderElement},
                Element, Id, Kind, RenderElement, UnderlyingStorage,
            },
            gles::{ffi, GlesRenderer, GlesTexture},
            utils::{CommitCounter, DamageBag, DamageSet, DamageSnapshot, OpaqueRegions},
            ContextId, Renderer, Texture,
        },
    },
    desktop::{space::SpaceElement, Space},
    output::Output,
    reexports::{
        calloop::{
            generic::Generic,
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
use wili_config::DockPosition;
use wili_shell::{
    context_menu::ContextMenuLayer,
    desktop::{
        open_command_for_entry, DesktopAction, DesktopLayer, DesktopMenuAction, RectF,
    },
    dock::{
        dock_click_decision, dock_exclusive_thickness, is_pointer_near_dock_edge,
        should_dock_hide, DockAction, DockClickDecision, DockLayer, DockMenuAction, WindowSummary,
    },
    gl_layer::GlLayer,
    overview::{
        OverviewAction, OverviewDragVisual, OverviewLayer, OverviewWindowInput,
        Rect as OverviewRect, RgbaThumb, WorkspaceStripEntry, MAX_WORKSPACES,
    },
    platform::{duration_until_next_timer_update, take_any_redraw, update_timers_and_animations},
    switcher::{SwitcherWindowInput, WindowSwitcherLayer},
    topbar::{SoftwareFrame, TopBarAction, TopBarLayer, TOP_BAR_HEIGHT},
};

use crate::{
    anim::{Spring1D, SpringParams},
    background::WallpaperManager,
    decorations::DecorationTheme,
    focus::KeyboardFocusTarget,
    protocols::layer_shell::{ExclusiveEdge, ExclusiveZoneSpec},
    render::{
        render_window_thumbnail_rgba, render_workspace_thumbnail_rgba, OutputRenderElements,
        ShaderCache, WiliRenderer,
    },
    screenshot::ScreenshotRenderer,
    shell::{WindowElement, WindowRenderElement},
    state::{Backend, WiliState},
    wm::WmState,
};

/// Logical height of the built-in top panel in pixels.
pub const BUILTIN_TOP_BAR_HEIGHT: i32 = TOP_BAR_HEIGHT as i32;

const DESKTOP_RELOAD_DEBOUNCE: Duration = Duration::from_millis(100);
const HOT_CORNER_PX: f32 = 1.0;
const HOT_CORNER_DELAY: Duration = Duration::from_millis(150);
const HOT_CORNER_REARM_PX: f32 = 16.0;
const CLIPBOARD_MAX_BYTES: usize = 1024 * 1024;
const MIME_GNOME_COPIED_FILES: &str = "x-special/gnome-copied-files";
const MIME_URI_LIST: &str = "text/uri-list";

/// Identifies a built-in Slint shell layer for pointer/keyboard focus routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellLayerId {
    TopBar,
    Dock,
    Desktop,
    ContextMenu,
    Overview,
    WindowSwitcher,
}

#[derive(Debug, Clone)]
enum ActiveContextMenu {
    Desktop { x: f32, y: f32 },
    Dock { app_id: String },
}

/// GPU texture render element for a FemtoVG-rendered Slint layer.
///
/// Works with both `GlesRenderer` (winit) and `MultiRenderer` (udev/DRM) via `WiliRenderer`.
#[derive(Debug, Clone)]
pub struct ShellGlesTextureElement {
    id: Id,
    texture: GlesTexture,
    area: Rectangle<i32, Logical>,
    snapshot: DamageSnapshot<i32, BufferCoord>,
    transform: Transform,
}

impl ShellGlesTextureElement {
    pub fn new(
        id: Id,
        texture: GlesTexture,
        area: Rectangle<i32, Logical>,
        snapshot: DamageSnapshot<i32, BufferCoord>,
    ) -> Self {
        Self {
            id,
            texture,
            area,
            snapshot,
            // OpenGL FBO rows are bottom-up; Flipped180 flips vertically to top-down.
            transform: Transform::Flipped180,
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
        1.0
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: WiliRenderer> RenderElement<R> for ShellGlesTextureElement {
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
                1.0,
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
        R: WiliRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        match self {
            Self::Gles {
                id,
                texture: Some(texture),
                damage,
                logical_rect,
                ..
            } => {
                let area = Rectangle::new(logical_rect.loc + offset, logical_rect.size);
                let elem = ShellGlesTextureElement::new(
                    id.clone(),
                    texture.clone(),
                    area,
                    damage.snapshot(),
                );
                Some(OutputRenderElements::ShellTexture(elem))
            }
            Self::Software {
                buffer,
                phys_size,
                logical_rect,
            } => {
                let src = Rectangle::from_size(phys_size.to_f64());
                let loc_phys = (logical_rect.loc + offset).to_f64().to_physical(scale);
                match MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc_phys,
                    buffer,
                    Some(1.0),
                    Some(src),
                    Some(logical_rect.size),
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
}

/// Built-in Slint shell controller embedded in `WiliState`.
pub struct BuiltinShell {
    enabled: bool,
    top_bar: Option<TopBarLayer>,
    top_bar_backing: Option<LayerBacking>,
    desktop: Option<DesktopLayer>,
    desktop_backing: Option<LayerBacking>,
    dock: Option<DockLayer>,
    dock_backing: Option<LayerBacking>,
    context_menu: Option<ContextMenuLayer>,
    menu_backing: Option<LayerBacking>,
    active_menu: Option<ActiveContextMenu>,
    overview: Option<OverviewLayer>,
    overview_backing: Option<LayerBacking>,
    overview_open: bool,
    overview_spring: Spring1D,
    overview_last_anim_time: Option<Duration>,
    overview_scrim: SolidColorBuffer,
    overview_scrim_key: (i32, i32, u32),
    overview_thumbs_dirty: bool,
    overview_prev_focus_window: Option<u64>,
    switcher: Option<WindowSwitcherLayer>,
    switcher_backing: Option<LayerBacking>,
    switcher_thumbs_dirty: bool,
    hot_corner_timer: Option<RegistrationToken>,
    hot_corner_armed: bool,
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
    clipboard_mimes: Vec<String>,
    #[allow(clippy::type_complexity)]
    command_launcher: Option<Box<dyn FnMut(&[String])>>,
}

impl std::fmt::Debug for BuiltinShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltinShell")
            .field("enabled", &self.enabled)
            .field("top_bar", &self.top_bar.is_some())
            .field("desktop", &self.desktop.is_some())
            .field("dock", &self.dock.is_some())
            .field("overview_open", &self.overview_open)
            .field("switcher_open", &self.is_switcher_open())
            .field("menu_open", &self.is_context_menu_open())
            .field("output_name", &self.output_name)
            .finish()
    }
}

/// Per-frame compositor snapshot passed into `BuiltinShell::prepare_render`.
pub struct ShellRenderParams<'a> {
    pub output: &'a Output,
    pub output_geo: Rectangle<i32, Logical>,
    pub primary_name: Option<&'a str>,
    pub winos_root: &'a Path,
    pub settings: &'a wili_config::Settings,
    pub active_ws: u32,
    pub ws_count: u32,
    pub active_app: &'a str,
    pub layout_short: &'a str,
    pub windows: &'a [WindowSummary],
    pub now: Duration,
}

impl BuiltinShell {
    pub fn new_enabled() -> Self {
        Self {
            enabled: true,
            top_bar: None,
            top_bar_backing: None,
            desktop: None,
            desktop_backing: None,
            dock: None,
            dock_backing: None,
            context_menu: None,
            menu_backing: None,
            active_menu: None,
            overview: None,
            overview_backing: None,
            overview_open: false,
            overview_spring: Spring1D::settled(0.0, SpringParams::workspace()),
            overview_last_anim_time: None,
            overview_scrim: SolidColorBuffer::new((1, 1), [0.0, 0.0, 0.0, 0.0]),
            overview_scrim_key: (1, 1, 0),
            overview_thumbs_dirty: false,
            overview_prev_focus_window: None,
            switcher: None,
            switcher_backing: None,
            switcher_thumbs_dirty: false,
            hot_corner_timer: None,
            hot_corner_armed: true,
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
            clipboard_mimes: Vec::new(),
            command_launcher: None,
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

    /// Overrides application spawning from built-in shell layers (used by integration tests).
    pub fn set_command_launcher(&mut self, launcher: impl FnMut(&[String]) + 'static) {
        self.command_launcher = Some(Box::new(launcher));
    }

    /// Restores default process spawning for built-in shell layers.
    pub fn clear_command_launcher(&mut self) {
        self.command_launcher = None;
    }

    pub fn is_context_menu_open(&self) -> bool {
        self.context_menu
            .as_ref()
            .is_some_and(ContextMenuLayer::is_open)
    }

    pub fn is_desktop_dragging(&self) -> bool {
        self.desktop.as_ref().is_some_and(DesktopLayer::is_dragging)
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
        self.overview_open || self.overview_spring.value() > 0.002
    }

    pub fn is_overview_visible_on(&self, output: &Output, primary_name: Option<&str>) -> bool {
        self.is_panel_output(output, primary_name) && self.is_overview_visible()
    }

    pub fn overview_progress(&self) -> f32 {
        self.overview_spring.value().clamp(0.0, 1.0) as f32
    }

    pub fn overview_shows_windows(&self) -> bool {
        self.overview.as_ref().is_none_or(|o| o.mode() == 0)
    }

    pub fn overview_window_rect(&self, window_id: u64) -> Option<OverviewRect> {
        self.overview
            .as_ref()
            .and_then(|o| o.window_rect_for(window_id))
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

    pub fn is_switcher_open(&self) -> bool {
        self.switcher
            .as_ref()
            .is_some_and(WindowSwitcherLayer::is_open)
    }

    pub fn needs_thumbnail_capture(&self) -> bool {
        (self.overview_open && self.overview_thumbs_dirty)
            || (self.is_switcher_open() && self.switcher_thumbs_dirty)
    }

    pub fn set_clipboard_mimes(&mut self, mimes: Vec<String>) {
        self.clipboard_mimes = mimes;
    }

    pub fn can_paste_files(&self) -> bool {
        self.clipboard_mimes
            .iter()
            .any(|m| m == MIME_GNOME_COPIED_FILES || m == MIME_URI_LIST)
    }

    pub fn has_active_animations(&self) -> bool {
        !self.dock_hide_spring.is_settled()
            || !self.overview_spring.is_settled()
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
            || self
                .context_menu
                .as_ref()
                .is_some_and(ContextMenuLayer::has_active_animations)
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
            || self
                .context_menu
                .as_ref()
                .is_some_and(ContextMenuLayer::needs_redraw)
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
    pub fn prepare_render<R: WiliRenderer>(
        &mut self,
        params: &ShellRenderParams<'_>,
        renderer: &mut R,
    ) -> bool {
        let ShellRenderParams {
            output,
            output_geo,
            primary_name,
            winos_root,
            settings,
            active_ws,
            ws_count,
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
            &self.menu_backing,
            &self.overview_backing,
            &self.switcher_backing,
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
            self.context_menu = None;
            self.menu_backing = None;
            self.overview = None;
            self.overview_backing = None;
            self.switcher = None;
            self.switcher_backing = None;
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

        // 2. Lazily initialize Desktop (greeting + icons).
        if self.desktop.is_none() {
            just_created |=
                self.init_desktop(output, logical_w, logical_h, scale, winos_root, settings, renderer);
        }

        // 3. Lazily initialize Dock.
        if self.dock.is_none() {
            just_created |= self.init_dock(
                output,
                logical_w,
                logical_h,
                scale,
                winos_root,
                settings,
                windows,
                now,
                renderer,
            );
        }

        // 4. Lazily initialize shared ContextMenu.
        if self.context_menu.is_none() {
            self.init_context_menu(scale, settings, renderer);
        }

        // 5. Lazily initialize Overview layer.
        if self.overview.is_none() {
            self.init_overview(output, logical_w, logical_h, scale, winos_root, settings, renderer);
        }

        // 6. Lazily initialize Alt+Tab WindowSwitcher layer.
        if self.switcher.is_none() {
            self.init_switcher(logical_w, logical_h, scale, settings, renderer);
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
        let overview_resized = self
            .overview
            .as_mut()
            .is_some_and(|ov| ov.resize(logical_w, logical_h, scale));
        let switcher_resized = self
            .switcher
            .as_mut()
            .is_some_and(|sw| sw.resize_output(logical_w, logical_h, scale));

        // Update Overview backdrop scrim buffer if output size or progress changed.
        if self.is_overview_visible() {
            let p = self.overview_progress();
            let alpha = (0.72 * p).clamp(0.0, 1.0);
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

        just_created
    }

    #[allow(clippy::too_many_arguments)]
    fn init_top_bar<R: WiliRenderer>(
        &mut self,
        output: &Output,
        logical_w: u32,
        scale: f32,
        settings: &wili_config::Settings,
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
    fn init_desktop<R: WiliRenderer>(
        &mut self,
        output: &Output,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        winos_root: &Path,
        settings: &wili_config::Settings,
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
                    winos_root,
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
        match DesktopLayer::new_software(logical_w, logical_h, scale, winos_root, settings) {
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
    fn init_dock<R: WiliRenderer>(
        &mut self,
        output: &Output,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        winos_root: &Path,
        settings: &wili_config::Settings,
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
                    winos_root,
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
        match DockLayer::new_software(logical_w, logical_h, scale, winos_root, settings) {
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

    fn init_context_menu<R: WiliRenderer>(
        &mut self,
        scale: f32,
        settings: &wili_config::Settings,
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
    fn init_overview<R: WiliRenderer>(
        &mut self,
        output: &Output,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        winos_root: &Path,
        settings: &wili_config::Settings,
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
                    winos_root,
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
        match OverviewLayer::new_software(logical_w, logical_h, scale, winos_root, settings) {
            Ok(ov) => {
                let phys = ov.physical_size();
                self.overview = Some(ov);
                self.overview_backing = Some(LayerBacking::new_software(phys, rect));
            }
            Err(err) => warn!("Failed to initialize software Slint Overview: {err}"),
        }
    }

    fn init_switcher<R: WiliRenderer>(
        &mut self,
        output_w: u32,
        output_h: u32,
        scale: f32,
        settings: &wili_config::Settings,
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
        R: WiliRenderer + ScreenshotRenderer,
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
                let win_count = wm
                    .windows
                    .iter()
                    .filter(|w| w.workspace == ws && w.window.alive())
                    .count();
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
    }

    /// Produces the render element for the Alt+Tab WindowSwitcher (when open, above all layers).
    pub fn render_switcher_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: WiliRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_panel_output(output, primary_name) || !self.is_switcher_open() {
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
        R: WiliRenderer,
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
        R: WiliRenderer,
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
        R: WiliRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_panel_output(output, primary_name) || !self.is_context_menu_open() {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.menu_backing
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
        R: WiliRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_panel_output(output, primary_name) {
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
        R: WiliRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_panel_output(output, primary_name) || self.dock_fully_hidden() {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        let slide = self.dock_slide_offset();
        self.dock_backing
            .as_ref()?
            .render_element(renderer, scale, slide)
    }

    /// Produces the render element for the desktop layer (greeting + icons, under windows).
    pub fn render_desktop_element<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: WiliRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if !self.is_panel_output(output, primary_name) {
            return None;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.desktop_backing
            .as_ref()?
            .render_element(renderer, scale, Point::from((0, 0)))
    }
}

trait ShellLayerRenderable {
    fn force_redraw(&self);
    fn render_gl_if_needed(&self) -> Result<Option<u64>, String>;
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>>;
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>>;
}

impl ShellLayerRenderable for TopBarLayer {
    fn force_redraw(&self) {
        TopBarLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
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
    fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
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
    fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
        DockLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        DockLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        DockLayer::render_software_if_needed(self)
    }
}

impl ShellLayerRenderable for ContextMenuLayer {
    fn force_redraw(&self) {
        ContextMenuLayer::force_redraw(self);
    }
    fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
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
    fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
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
    fn render_gl_if_needed(&self) -> Result<Option<u64>, String> {
        WindowSwitcherLayer::render_gl_if_needed(self)
    }
    fn gl_layer(&self) -> Option<&std::rc::Rc<GlLayer>> {
        WindowSwitcherLayer::gl_layer(self)
    }
    fn render_software_if_needed(&mut self) -> Option<SoftwareFrame<'_>> {
        WindowSwitcherLayer::render_software_if_needed(self)
    }
}

fn render_layer_backing<R: WiliRenderer, L: ShellLayerRenderable>(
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
fn dock_desktop_insets(settings: &wili_config::Settings) -> (f32, f32, f32) {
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
pub fn dock_exclusive_zone_spec(settings: &wili_config::Settings) -> Option<ExclusiveZoneSpec> {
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
                        s == ".wili-layout.toml" || s == ".wili-layout.toml.tmp"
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

impl<BackendData: Backend + 'static> WiliState<BackendData> {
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

        let menu = ContextMenuLayer::new_software(scale, &settings)?;
        let menu_phys = menu.physical_size();
        let menu_rect = Rectangle::new((0, 0).into(), (288, 254).into());

        let ov = OverviewLayer::new_software(logical_w, logical_h, scale, &root, &settings)?;
        let ov_phys = ov.physical_size();
        let ov_rect = Rectangle::new((0, 0).into(), (logical_w as i32, logical_h as i32).into());

        let sw = WindowSwitcherLayer::new_software(logical_w, logical_h, scale, &settings)?;
        let sw_phys = sw.physical_size();
        let sw_rect = Rectangle::new((0, 0).into(), (340, 332).into());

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
        self.builtin_shell.context_menu = Some(menu);
        self.builtin_shell.menu_backing = Some(LayerBacking::new_software(menu_phys, menu_rect));
        self.builtin_shell.overview = Some(ov);
        self.builtin_shell.overview_backing = Some(LayerBacking::new_software(ov_phys, ov_rect));
        self.builtin_shell.switcher = Some(sw);
        self.builtin_shell.switcher_backing = Some(LayerBacking::new_software(sw_phys, sw_rect));
        self.wm.top_panel_height = BUILTIN_TOP_BAR_HEIGHT;
        self.sync_shell_wm_state();
        self.schedule_shell_clock_timer();
        Ok(())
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

        // 1. Open ContextMenu sits above TopBar, Dock, and Overview.
        if let Some(menu) = self.builtin_shell.context_menu.as_ref() {
            if menu.is_open() && menu.menu_rect().contains(local_x, local_y) {
                let wr = menu.window_rect();
                let origin = Point::from((
                    output_geo.loc.x as f64 + wr.x as f64,
                    output_geo.loc.y as f64 + wr.y as f64,
                ));
                return Some((ShellLayerId::ContextMenu, origin));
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
        if !self.builtin_shell.is_enabled() || self.builtin_shell.desktop.is_none() {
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
        let menu_open = matches!(
            self.builtin_shell.active_menu,
            Some(ActiveContextMenu::Dock { .. })
        ) && self.builtin_shell.is_context_menu_open();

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

        let want_hidden = if self.builtin_shell.is_overview_open() {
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
        if self.builtin_shell.is_overview_open() {
            self.sync_overview_state();
            dirty = true;
        }
        self.sync_dock_visibility();
        if dirty {
            self.mark_dirty();
        }
    }

    /// Opens Overview (`initial_mode`: `0` = Windows, `1` = Applications) with 300 ms spring.
    pub fn open_overview(&mut self, initial_mode: i32) {
        if !self.builtin_shell.is_enabled() || self.session_lock.is_locked() {
            return;
        }
        let initial_mode = if initial_mode == 1 { 1 } else { 0 };
        if self.builtin_shell.is_overview_open() {
            if let Some(ov) = self.builtin_shell.overview_mut() {
                if ov.mode() != initial_mode {
                    ov.set_mode(initial_mode);
                    self.mark_dirty();
                }
            }
            return;
        }

        self.close_context_menu();
        if self.builtin_shell.is_switcher_open() {
            self.cancel_window_switcher();
        }
        if let Some(tok) = self.builtin_shell.hot_corner_timer.take() {
            self.handle.remove(tok);
        }

        self.builtin_shell.overview_prev_focus_window = self.wm.active_window_id;
        self.builtin_shell.overview_open = true;
        self.builtin_shell.overview_thumbs_dirty = true;
        let animate = self.wm.animations_enabled();
        self.builtin_shell.overview_spring.set_target(1.0, animate);
        self.builtin_shell.overview_last_anim_time = None;
        let p = self.builtin_shell.overview_progress();

        if let Some(ov) = self.builtin_shell.overview_mut() {
            ov.prepare_open(initial_mode);
            ov.set_progress(p);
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
        self.builtin_shell.overview_thumbs_dirty = false;
        let animate = self.wm.animations_enabled();
        self.builtin_shell.overview_spring.set_target(0.0, animate);
        self.builtin_shell.overview_last_anim_time = None;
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
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.set_mode(1);
                }
                self.mark_dirty();
            } else {
                self.close_overview(true);
            }
        } else {
            self.open_overview(mode);
        }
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
            .visible_windows_on_workspace(active_ws)
            .filter(|w| w.window.alive())
            .filter_map(|w| {
                let sz = w.frame_rect().size;
                if sz.w <= 0 || sz.h <= 0 {
                    return None;
                }
                let (app_id, title) = w.window.app_id_and_title();
                Some(OverviewWindowInput {
                    id: w.id,
                    app_id,
                    title,
                    size: (sz.w as f32, sz.h as f32),
                })
            })
            .collect();
        // Keep stable card order left-to-right by window ID so hovering/closing doesn't shuffle cards.
        win_inputs.sort_by_key(|w| w.id);

        let ws_entries: Vec<WorkspaceStripEntry> = (1..=ws_count)
            .map(|ws| {
                let count = self
                    .wm
                    .windows
                    .iter()
                    .filter(|w| w.workspace == ws && w.window.alive())
                    .count();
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

    /// Adds a virtual workspace (up to 9) and persists `Settings.desktop.workspaces`.
    pub fn add_workspace_from_overview(&mut self) -> Option<u32> {
        let cur = self.wm.workspaces.count();
        if cur >= MAX_WORKSPACES {
            return None;
        }
        let next = cur + 1;
        self.wm.workspaces.set_count(next);
        self.wm.settings.desktop.workspaces = next;
        if let Err(err) = self.wm.save_settings() {
            warn!(%err, "Failed to persist Settings.desktop.workspaces");
        }
        self.builtin_shell.overview_thumbs_dirty = true;
        self.sync_shell_wm_state();
        self.sync_overview_state();
        self.mark_dirty();
        Some(next)
    }

    /// Opens the Alt+Tab `WindowSwitcher` (all workspaces, MRU order) or steps its selection.
    pub fn open_or_step_window_switcher(&mut self, backward: bool) {
        if !self.builtin_shell.is_enabled() {
            self.wm_cycle_focus();
            return;
        }
        if self.session_lock.is_locked() {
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

        // Build MRU list across all workspaces: non-minimized first, then minimized.
        let mut items = Vec::new();
        for minimized_pass in [false, true] {
            for win in self.wm.windows.iter().rev() {
                if !win.window.alive() || win.minimized != minimized_pass {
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

        if let Some(ov) = self.builtin_shell.overview.as_mut() {
            ov.resize(logical_w, logical_h, scale);
        }
        if let Some(backing) = self.builtin_shell.overview_backing.as_mut() {
            backing.set_logical_rect(desk_rect);
        }

        if let Some(sw) = self.builtin_shell.switcher.as_mut() {
            sw.resize_output(logical_w, logical_h, scale);
        }

        self.sync_dock_visibility();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Applies updated `wili_config::Settings` to all built-in shell layers and re-layouts windows
    /// when dock exclusive zones change.
    pub fn on_shell_settings_changed(&mut self) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let settings = self.wm.settings.clone();
        let root = self.wm.config_root().to_path_buf();
        let summaries = self.shell_window_summaries();
        let now: Duration = self.clock.now().into();

        if let Some(bar) = self.builtin_shell.top_bar_mut() {
            bar.apply_settings(&settings);
        }
        if let Some(desk) = self.builtin_shell.desktop_mut() {
            desk.apply_settings(&settings, &root);
            desk.set_dock_insets(dock_desktop_insets(&settings));
        }
        if let Some(dock) = self.builtin_shell.dock.as_mut() {
            dock.apply_settings(&settings);
            dock.sync_windows(&summaries, now);
            let dock_rect = dock_logical_rect(dock);
            if let Some(backing) = self.builtin_shell.dock_backing.as_mut() {
                backing.set_logical_rect(dock_rect);
            }
        }
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.apply_settings(&settings);
        }
        if let Some(ov) = self.builtin_shell.overview_mut() {
            ov.apply_settings(&settings);
        }
        if let Some(sw) = self.builtin_shell.switcher_mut() {
            sw.apply_settings(&settings);
        }

        if let Some(primary) = self.primary_output() {
            self.wm_relayout_for_work_area_change(&primary);
        }
        self.ensure_desktop_inotify_watcher();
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
        let target = wili_shell::desktop::desktop_dir(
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
        if changed {
            self.mark_dirty();
        }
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

    /// Advances Slint timers, dock launch bounce, and dock hide spring during the frame tick.
    pub fn shell_tick_animations(&mut self) -> bool {
        if !self.builtin_shell.is_enabled() {
            return false;
        }
        let now: Duration = self.clock.now().into();
        let mut progressed = false;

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

        if !self.builtin_shell.overview_spring.is_settled() {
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

        if let Some(dock) = self.builtin_shell.dock_mut() {
            if dock.tick_bounce(now) {
                progressed = true;
            }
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
        let Some(program) = argv.first() else {
            return;
        };
        if program.is_empty() {
            return;
        }
        info!(program = %program, args = ?&argv[1..], "Launching application from built-in shell");
        if let Some(launcher) = self.builtin_shell.command_launcher.as_mut() {
            launcher(argv);
            return;
        }
        match Command::new(program)
            .args(&argv[1..])
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .stdin(Stdio::null())
            .spawn()
        {
            Ok(child) => self.track_child(child),
            Err(err) => warn!(program = %program, %err, "Failed to launch application"),
        }
    }

    fn open_desktop_context_menu(&mut self, local_x: f32, local_y: f32) {
        let can_paste = self.builtin_shell.can_paste_files();
        let items = match self.builtin_shell.desktop() {
            Some(desk) => desk.context_menu_items(can_paste),
            None => return,
        };
        let out_geo = self.builtin_shell.last_output_geo;
        let scale = self.builtin_shell.last_scale;
        if let Some(menu) = self.builtin_shell.context_menu.as_mut() {
            menu.open(
                items,
                local_x,
                local_y,
                out_geo.size.w.max(1) as f32,
                out_geo.size.h.max(1) as f32,
                scale,
            );
            self.builtin_shell.active_menu = Some(ActiveContextMenu::Desktop {
                x: local_x,
                y: local_y,
            });
            self.mark_dirty();
        }
    }

    fn open_dock_context_menu(&mut self, app_id: String, dock_local_x: f32, dock_local_y: f32) {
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

    /// Executes callbacks emitted by all Slint shell layers.
    pub fn drain_shell_actions(&mut self) {
        // 1. TopBar actions.
        if let Some(actions) = self.builtin_shell.top_bar().map(TopBarLayer::take_actions) {
            for action in actions {
                match action {
                    TopBarAction::Overview => {
                        self.toggle_overview(0);
                    }
                    TopBarAction::SwitchWorkspace(ws) => {
                        if let Err(err) = self.wm_switch_workspace(ws) {
                            warn!(workspace = ws, %err, "Failed to switch workspace from TopBar");
                        }
                    }
                    TopBarAction::ToggleCalendar => {
                        crate::ipc::broadcast_event(self, "toggle-calendar");
                    }
                    TopBarAction::ToggleControl => {
                        crate::ipc::broadcast_event(self, "toggle-control");
                    }
                }
            }
        }

        // 2. Desktop actions.
        if let Some(actions) = self
            .builtin_shell
            .desktop()
            .map(DesktopLayer::take_actions)
        {
            for action in actions {
                match action {
                    DesktopAction::Open(entry) => {
                        let (prog, mut args) = open_command_for_entry(&entry);
                        let mut argv = Vec::with_capacity(args.len() + 1);
                        argv.push(prog);
                        argv.append(&mut args);
                        self.spawn_shell_command(&argv);
                    }
                    DesktopAction::OpenContextMenu { x, y } => {
                        self.open_desktop_context_menu(x, y);
                    }
                }
            }
        }

        // 3. Dock actions.
        if let Some(actions) = self.builtin_shell.dock().map(DockLayer::take_actions) {
            for action in actions {
                match action {
                    DockAction::Clicked(app_id) => {
                        let summaries = self.shell_window_summaries();
                        let active_ws = self.wm.workspaces.active();
                        let decision = self
                            .builtin_shell
                            .dock()
                            .and_then(|d| d.item_by_id(&app_id))
                            .map(|item| dock_click_decision(item, &summaries, active_ws));
                        if let Some(decision) = decision {
                            match decision {
                                DockClickDecision::OpenLauncher => {
                                    self.toggle_overview(1);
                                }
                                DockClickDecision::Launch { id, exec } => {
                                    if !exec.is_empty() {
                                        if self.builtin_shell.is_overview_open() {
                                            self.close_overview(false);
                                        }
                                        self.spawn_shell_command(&exec);
                                        let now: Duration = self.clock.now().into();
                                        if let Some(dock) = self.builtin_shell.dock_mut() {
                                            dock.start_launch_bounce(&id, now);
                                        }
                                        self.mark_dirty();
                                    }
                                }
                                DockClickDecision::FocusWindow(wid) => {
                                    if self.builtin_shell.is_overview_open() {
                                        self.close_overview(false);
                                    }
                                    let _ = self.wm_focus_window(wid);
                                }
                                DockClickDecision::MinimizeWindow(wid) => {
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
                }
            }
        }

        // 4. ContextMenu activation.
        let activated = self
            .builtin_shell
            .context_menu
            .as_ref()
            .and_then(ContextMenuLayer::take_activated);
        if let Some(idx) = activated {
            let active = self.builtin_shell.active_menu.clone();
            self.close_context_menu();
            match active {
                Some(ActiveContextMenu::Desktop { x, y }) => {
                    self.handle_desktop_menu_action(idx, x, y);
                }
                Some(ActiveContextMenu::Dock { app_id }) => {
                    self.handle_dock_menu_action(&app_id, idx);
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
                                let mut v = vec![
                                    "wezterm-gui".to_string(),
                                    "start".to_string(),
                                    "--".to_string(),
                                ];
                                v.extend(exec);
                                v
                            } else {
                                exec
                            };
                            self.spawn_shell_command(&argv);
                            let now: Duration = self.clock.now().into();
                            if let Some(dock) = self.builtin_shell.dock_mut() {
                                dock.start_launch_bounce(&id, now);
                            }
                            self.mark_dirty();
                        }
                    }
                    OverviewAction::ModeChanged(_) => {
                        self.mark_dirty();
                    }
                    OverviewAction::Dismiss => {
                        self.close_overview(true);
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
    }

    fn handle_desktop_menu_action(&mut self, idx: usize, x: f32, y: f32) {
        let Some(action) = DesktopMenuAction::from_index(idx) else {
            return;
        };
        match action {
            DesktopMenuAction::CreateFolder => {
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    if let Err(err) = desk.create_new_folder_near(x, y) {
                        warn!(%err, "Failed to create folder on desktop");
                    }
                }
                self.ensure_desktop_inotify_watcher();
                self.mark_dirty();
            }
            DesktopMenuAction::Paste => {
                self.paste_clipboard_files_to_desktop();
            }
            DesktopMenuAction::Refresh => {
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.refresh_icons();
                }
                self.mark_dirty();
            }
            DesktopMenuAction::ChangeWallpaper => {
                self.spawn_shell_command(&["wili-settings".to_string(), "--page".to_string(), "appearance".to_string()]);
            }
            DesktopMenuAction::DesktopSettings => {
                self.spawn_shell_command(&["wili-settings".to_string(), "--page".to_string(), "desktop".to_string()]);
            }
        }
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
                    self.spawn_shell_command(&exec);
                    let now: Duration = self.clock.now().into();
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
                        warn!(%err, "Failed to save dock pinned apps to wili.toml");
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

    fn paste_clipboard_files_to_desktop(&mut self) {
        let mime = if self
            .builtin_shell
            .clipboard_mimes
            .iter()
            .any(|m| m == MIME_GNOME_COPIED_FILES)
        {
            MIME_GNOME_COPIED_FILES
        } else if self
            .builtin_shell
            .clipboard_mimes
            .iter()
            .any(|m| m == MIME_URI_LIST)
        {
            MIME_URI_LIST
        } else {
            return;
        };

        let dest_dir = wili_shell::desktop::desktop_dir(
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
            debug!(%err, "Clipboard selection request failed during desktop paste");
            return;
        }
        let _ = self.display_handle.flush_clients();

        let is_gnome = mime == MIME_GNOME_COPIED_FILES;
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
        });
    }

    /// Prepares and renders dirty Slint shell layers for `output` using `renderer`.
    pub fn prepare_shell_render<R: WiliRenderer>(&mut self, output: &Output, renderer: &mut R) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let Some(output_geo) = self.space.output_geometry(output) else {
            return;
        };
        let primary = self.shell_primary_output_name();
        let active_ws = self.wm.workspaces.active();
        let ws_count = self.wm.workspaces.count();
        let active_app = self.shell_active_app_label();
        let (_, layout_short) = self.current_layout_info();
        let summaries = self.shell_window_summaries();
        let now: Duration = self.clock.now().into();
        let root = self.wm.config_root().to_path_buf();
        let params = ShellRenderParams {
            output,
            output_geo,
            primary_name: primary.as_deref(),
            winos_root: &root,
            settings: &self.wm.settings,
            active_ws,
            ws_count,
            active_app: &active_app,
            layout_short: &layout_short,
            windows: &summaries,
            now,
        };
        let just_created = self.builtin_shell.prepare_render(&params, renderer);
        if just_created {
            self.schedule_shell_clock_timer();
            self.ensure_desktop_inotify_watcher();
            self.sync_dock_visibility();
        }
        self.sync_shell_slint_timer();
    }

    /// Updates dock edge-reveal state, top-left hot corner (1 px, 150 ms), and active drags on
    /// every pointer move.
    pub fn shell_on_global_pointer_motion(&mut self, global_pos: Point<f64, Logical>) {
        if !self.builtin_shell.is_enabled() {
            return;
        }
        let out_geo = self.builtin_shell.last_output_geo;
        let local_x = (global_pos.x - out_geo.loc.x as f64) as f32;
        let local_y = (global_pos.y - out_geo.loc.y as f64) as f32;

        // Top-left hot corner (1 px, 150 ms delay) opens Overview.
        let in_hot_corner =
            (0.0..HOT_CORNER_PX).contains(&local_x) && (0.0..HOT_CORNER_PX).contains(&local_y);
        if in_hot_corner {
            if self.builtin_shell.hot_corner_armed
                && self.builtin_shell.hot_corner_timer.is_none()
                && !self.builtin_shell.is_overview_open()
                && !self.builtin_shell.is_switcher_open()
                && !self.session_lock.is_locked()
                && !self.pointer.is_grabbed()
            {
                let timer = Timer::from_duration(HOT_CORNER_DELAY);
                if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
                    state.builtin_shell.hot_corner_timer = None;
                    state.builtin_shell.hot_corner_armed = false;
                    if !state.session_lock.is_locked()
                        && !state.builtin_shell.is_overview_open()
                        && !state.builtin_shell.is_switcher_open()
                        && !state.pointer.is_grabbed()
                    {
                        state.open_overview(0);
                    }
                    TimeoutAction::Drop
                }) {
                    self.builtin_shell.hot_corner_timer = Some(token);
                }
            }
        } else {
            if let Some(tok) = self.builtin_shell.hot_corner_timer.take() {
                self.handle.remove(tok);
            }
            if local_x > HOT_CORNER_REARM_PX || local_y > HOT_CORNER_REARM_PX {
                self.builtin_shell.hot_corner_armed = true;
            }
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
            if let Some(desk) = self.builtin_shell.desktop_mut() {
                desk.on_pointer_motion(local_x, local_y);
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

        // Finish an active desktop icon/rubber-band drag even if released over a window or panel.
        if !pressed && button == 0x110 && self.builtin_shell.is_desktop_dragging() {
            let ctrl = self
                .seat
                .get_keyboard()
                .is_some_and(|kb| kb.modifier_state().ctrl);
            if let Some(desk) = self.builtin_shell.desktop_mut() {
                desk.on_pointer_motion(local_x, local_y);
                desk.on_pointer_button(button, false, ctrl);
            }
            self.drain_shell_actions();
            if self.builtin_shell.needs_redraw() || take_any_redraw() {
                self.mark_dirty();
            }
            self.sync_shell_slint_timer();
            return true;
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

        if pressed && self.builtin_shell.is_context_menu_open() {
            let inside = self
                .builtin_shell
                .context_menu
                .as_ref()
                .is_some_and(|m| m.menu_rect().contains(local_x, local_y));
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
                self.sync_dock_visibility();
            }
            ShellLayerId::Desktop => {
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::ContextMenu => {
                if let Some(menu) = self.builtin_shell.context_menu.as_ref() {
                    menu.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::Overview => {
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.on_pointer_motion(local.x as f32, local.y as f32);
                }
            }
            ShellLayerId::WindowSwitcher => {
                if let Some(sw) = self.builtin_shell.switcher() {
                    sw.on_pointer_motion(local.x as f32, local.y as f32);
                }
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
                self.sync_dock_visibility();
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
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
    }

    /// Delivers pointer button press/release to a built-in shell layer.
    pub fn shell_pointer_button(&mut self, layer: ShellLayerId, button: u32, pressed: bool) {
        let ctrl = self
            .seat
            .get_keyboard()
            .is_some_and(|kb| kb.modifier_state().ctrl);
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
            ShellLayerId::Desktop => {
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.on_pointer_button(button, pressed, ctrl);
                }
            }
            ShellLayerId::ContextMenu => {
                if let Some(menu) = self.builtin_shell.context_menu.as_ref() {
                    menu.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::Overview => {
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.on_pointer_button(button, pressed);
                }
            }
            ShellLayerId::WindowSwitcher => {
                if let Some(sw) = self.builtin_shell.switcher() {
                    sw.on_pointer_button(button, pressed);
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
        if layer == ShellLayerId::TopBar {
            if let Some(bar) = self.builtin_shell.top_bar() {
                bar.on_pointer_scroll(delta_x, delta_y);
            }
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
                if let Some(desk) = self.builtin_shell.desktop_mut() {
                    desk.on_key(keysym, pressed);
                }
            }
            ShellLayerId::ContextMenu => {
                if pressed && keysym == 0xff1b {
                    self.close_context_menu();
                }
            }
            ShellLayerId::Overview => {
                if let Some(ov) = self.builtin_shell.overview_mut() {
                    ov.on_key(keysym, utf8, pressed, ctrl, alt, logo);
                }
            }
            ShellLayerId::WindowSwitcher | ShellLayerId::Dock => {}
        }
        self.drain_shell_actions();
        if self.builtin_shell.needs_redraw() || take_any_redraw() {
            self.mark_dirty();
        }
        self.sync_shell_slint_timer();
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
    use wili_config::DockVisibility;

    #[test]
    fn parses_gnome_copied_files_and_uri_list() {
        let dir = std::env::temp_dir().join(format!("wili-paste-test-{}", std::process::id()));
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
        let mut settings = wili_config::Settings::default();
        settings.dock.position = DockPosition::Bottom;
        settings.dock.visibility = DockVisibility::Always;
        let spec = dock_exclusive_zone_spec(&settings).expect("always reserves bottom zone");
        assert_eq!(spec.edge, ExclusiveEdge::Bottom);
        assert!(spec.size >= 70);

        settings.dock.position = DockPosition::Left;
        settings.dock.visibility = DockVisibility::Intelligent;
        let spec = dock_exclusive_zone_spec(&settings).expect("intelligent reserves left zone");
        assert_eq!(spec.edge, ExclusiveEdge::Left);

        settings.dock.visibility = DockVisibility::AutoHide;
        assert!(dock_exclusive_zone_spec(&settings).is_none());
    }
}
