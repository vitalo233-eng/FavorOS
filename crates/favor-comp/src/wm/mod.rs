pub mod placement;
pub mod snap;
pub mod workspace;

use std::{
    path::PathBuf,
    time::{Duration, SystemTime},
};

use smithay::{
    backend::renderer::element::Id,
    desktop::{layer_map_for_output, space::SpaceElement, Space, WindowSurfaceType},
    input::pointer::CursorIcon,
    output::Output,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel,
        wayland_server::{protocol::{wl_output, wl_surface::WlSurface}, Resource},
    },
    utils::{IsAlive, Logical, Point, Rectangle, Size, SERIAL_COUNTER as SCOUNTER},
    wayland::{seat::WaylandFocus, shell::wlr_layer::Layer as WlrLayer},
};
use favor_config::{Settings, Watcher};
use favor_input::{InputConfig, Shortcuts};

use crate::{
    anim::{
        evaluate_close_transform, Easing, Spring1D, SpringParams, SpringRect, Tween, WindowAnim,
        WindowVisualTransform, WINDOW_CLOSE_DURATION,
    },
    decorations::HEADER_BAR_HEIGHT,
    focus::PointerFocusTarget,
    protocols::xdg_extras::{
        read_surface_content_type, read_surface_icon, ContentTypeHint, ToplevelIconInfo,
    },
    shell::{FullscreenSurface, Ssd, WindowElement},
    state::{Backend, FavorState},
};

pub use placement::{clamp_window_to_work_area, place_centered_cascade};
pub use snap::{
    cursor_for_resize_edge, detect_resize_edge, detect_snap_zone, snap_layouts_geometry, snap_layouts_hit,
    snap_layouts_wanted, snap_rect, unsnap_drag_location, SnapZone, WindowSnapState, RESIZE_BORDER_PX,
};
pub use workspace::WorkspaceManager;

/// Tracked window metadata across all workspaces.
#[derive(Debug)]
pub struct WmWindow {
    pub id: u64,
    pub window: WindowElement,
    pub workspace: u32,
    pub location: Point<i32, Logical>,
    pub placed: bool,
    pub minimized: bool,
    pub snap_state: WindowSnapState,
    pub saved_floating_geo: Option<Rectangle<i32, Logical>>,
    pub anim: Option<WindowAnim>,
    pub needs_snapshot: bool,
    pub snapshot_bake_rounded: bool,
    pub pending_close_snapshot: bool,
    /// Close was requested: send it to the client right after its last frame is captured, so
    /// the close animation has the window content (fast clients unmap before the next frame).
    pub close_after_snapshot: bool,
    pub content_type: ContentTypeHint,
    pub demands_attention: bool,
    pub is_modal: bool,
    pub icon: Option<ToplevelIconInfo>,
}

impl WmWindow {
    /// Logical frame rectangle of the window (including SSD headerbar if active).
    pub fn frame_rect(&self) -> Rectangle<i32, Logical> {
        let size = self.window.geometry().size;
        Rectangle::new(self.location, size)
    }

    pub fn visual_transform(&self) -> WindowVisualTransform {
        let base = self.frame_rect();
        let maximized = self.snap_state == WindowSnapState::Maximized;
        match &self.anim {
            Some(anim) => anim.evaluate(base, maximized),
            None => WindowVisualTransform::identity_for_state(base, maximized),
        }
    }
}

/// Snapshot of a window being animated out after it closes.
/// Asks a window's client to close (xdg toplevel close, or WM_DELETE_WINDOW / kill for X11).
pub fn send_close_request(window: &WindowElement, id: u64) {
    #[allow(irrefutable_let_patterns)]
    if let Some(toplevel) = window.0.toplevel() {
        toplevel.send_close();
    } else if let Some(xs) = window.0.x11_surface() {
        if let Err(err) = xs.close() {
            tracing::warn!(id, %err, "Failed to close X11 window");
        }
    }
}

#[derive(Debug)]
pub struct ClosingWindow {
    pub id: u64,
    pub window_id: u64,
    pub window: WindowElement,
    pub workspace: u32,
    pub start_rect: Rectangle<f64, Logical>,
    pub start_alpha: f32,
    pub start_roundness: f32,
    pub tween: Tween,
    pub shadow_id: Id,
    pub needs_snapshot: bool,
}

impl ClosingWindow {
    pub fn visual_transform(&self) -> WindowVisualTransform {
        evaluate_close_transform(
            self.start_rect,
            self.start_alpha,
            self.start_roundness,
            self.tween.value(),
        )
    }
}

/// Recent application launch from the dock so the new window can grow out of its dock icon.
#[derive(Debug, Clone)]
pub struct PendingDockLaunch {
    pub app_id: String,
    pub exec_name: String,
    pub origin: Point<f64, Logical>,
    pub launched_at: Duration,
}

/// Snap layouts panel shown at the top while a window is dragged there.
#[derive(Debug)]
pub struct SnapLayoutsState {
    pub alpha: Spring1D,
    pub hovered: Option<(usize, SnapZone)>,
    pub work_area: Rectangle<i32, Logical>,
    pub ids: Vec<Id>,
}

impl SnapLayoutsState {
    pub fn new() -> Self {
        Self {
            alpha: Spring1D::settled(0.0, SpringParams::ui()),
            hovered: None,
            work_area: Rectangle::from_size((1, 1).into()),
            ids: (0..32).map(|_| Id::new()).collect(),
        }
    }

    pub fn set_visible(&mut self, visible: bool, work_area: Rectangle<i32, Logical>, animate: bool) {
        if visible {
            self.work_area = work_area;
        } else {
            self.hovered = None;
        }
        self.alpha.set_target(if visible { 1.0 } else { 0.0 }, animate);
    }

    pub fn is_visible(&self) -> bool {
        self.alpha.value() > 0.005 || self.alpha.target() > 0.5
    }

    pub fn is_animating(&self) -> bool {
        !self.alpha.is_settled()
    }
}

/// Animated translucent snap-zone preview shown while dragging a window near screen edges.
#[derive(Debug)]
pub struct SnapPreviewState {
    pub zone: Option<SnapZone>,
    pub window_id: Option<u64>,
    pub alpha: Spring1D,
    pub rect: SpringRect,
    pub id: Id,
}

impl SnapPreviewState {
    pub fn new() -> Self {
        Self {
            zone: None,
            window_id: None,
            alpha: Spring1D::settled(0.0, SpringParams::ui()),
            rect: SpringRect::settled(Rectangle::from_size((1, 1).into()), SpringParams::geometry()),
            id: Id::new(),
        }
    }

    pub fn set_zone(
        &mut self,
        zone: Option<SnapZone>,
        work_area: Rectangle<i32, Logical>,
        animate: bool,
        window_id: Option<u64>,
    ) {
        if zone.is_some() {
            self.window_id = window_id;
        }
        if self.zone == zone {
            return;
        }
        let was_visible = self.alpha.value() > 0.01;
        self.zone = zone;
        match zone {
            Some(z) => {
                let target = snap_rect(z, work_area);
                if !was_visible || !animate {
                    // Start slightly inset so appearance animates smoothly outward.
                    if animate {
                        let inset = 18;
                        let start = Rectangle::new(
                            Point::from((target.loc.x + inset, target.loc.y + inset)),
                            Size::from(((target.size.w - inset * 2).max(16), (target.size.h - inset * 2).max(16))),
                        );
                        self.rect = SpringRect::new(start, target, SpringParams::geometry());
                    } else {
                        self.rect = SpringRect::settled(target, SpringParams::geometry());
                    }
                } else {
                    self.rect.set_target(target, true);
                }
                self.alpha.set_target(1.0, animate);
            }
            None => {
                self.alpha.set_target(0.0, animate);
                if !animate {
                    self.window_id = None;
                }
            }
        }
    }

    pub fn clear(&mut self, animate: bool) {
        self.zone = None;
        self.alpha.set_target(0.0, animate);
        if !animate {
            self.window_id = None;
        }
    }

    pub fn is_visible(&self) -> bool {
        self.alpha.value() > 0.005 || self.alpha.target() > 0.5
    }

    pub fn is_animating(&self) -> bool {
        !self.alpha.is_settled() || (self.is_visible() && !self.rect.is_settled())
    }

    pub fn advance(&mut self, dt: Duration) -> bool {
        let a = self.alpha.advance(dt);
        let b = if self.is_visible() {
            self.rect.advance(dt)
        } else {
            false
        };
        if !self.is_visible() && self.zone.is_none() {
            self.window_id = None;
        }
        a || b
    }
}

impl Default for SnapPreviewState {
    fn default() -> Self {
        Self::new()
    }
}

/// Flags describing which configuration sections changed on disk.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConfigChanges {
    pub visual: bool,
    pub theme_dark_changed: Option<bool>,
    pub shell: bool,
    pub display: bool,
    pub pointer: bool,
    pub keyboard: bool,
    pub input_config: bool,
    pub accessibility: bool,
    pub network: bool,
}

/// Interactive pointer-drag region selection for `Shift+Print` screenshots.
#[derive(Debug, Clone)]
pub struct RegionSelectState {
    pub anchor: Option<Point<f64, Logical>>,
    pub current: Point<f64, Logical>,
}

impl RegionSelectState {
    pub fn rect(&self) -> Option<Rectangle<i32, Logical>> {
        let a = self.anchor?;
        let x0 = a.x.min(self.current.x).round() as i32;
        let y0 = a.y.min(self.current.y).round() as i32;
        let x1 = a.x.max(self.current.x).round() as i32;
        let y1 = a.y.max(self.current.y).round() as i32;
        let w = x1 - x0;
        let h = y1 - y0;
        (w >= 2 && h >= 2).then(|| Rectangle::new(Point::from((x0, y0)), Size::from((w, h))))
    }
}

/// Core window manager state owned by `FavorState`.
/// Screen magnifier: the frame is drawn offscreen and shown enlarged around the pointer
/// (the point under the pointer stays fixed, so input needs no remapping).
#[derive(Debug, Clone)]
pub struct Magnifier {
    pub zoom: Spring1D,
    /// Zoom used when the magnifier is switched on (kept between toggles).
    pub level: f64,
    /// Global logical pointer position the view follows.
    pub center: Point<f64, Logical>,
}

impl Magnifier {
    pub const MIN: f64 = 1.25;
    pub const MAX: f64 = 8.0;

    pub fn new() -> Self {
        Self { zoom: Spring1D::settled(1.0, SpringParams::ui()), level: 2.0, center: Point::default() }
    }

    pub fn is_on(&self) -> bool {
        self.zoom.target() > 1.0
    }

    /// Current zoom factor (1.0 = off and settled).
    pub fn factor(&self) -> f64 {
        self.zoom.value().max(1.0)
    }

    pub fn set_on(&mut self, on: bool, animate: bool) {
        self.zoom.set_target(if on { self.level } else { 1.0 }, animate);
    }

    /// Multiplies the zoom (switching the magnifier on when it is off).
    pub fn step(&mut self, factor: f64, animate: bool) {
        let base = if self.is_on() { self.zoom.target() } else { 1.0 };
        let next = (base * factor).clamp(1.0, Self::MAX);
        if next < Self::MIN {
            self.zoom.set_target(1.0, animate);
        } else {
            self.level = next;
            self.zoom.set_target(next, animate);
        }
    }
}

impl Default for Magnifier {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagnifierCommand {
    Toggle,
    ZoomIn,
    ZoomOut,
}

/// Logical rectangle the magnified frame is drawn into: `output` scaled by `zoom` about `center`
/// (output-local), clamped so the enlarged frame always covers the whole output.
pub fn magnified_rect(output: Size<f64, Logical>, center: Point<f64, Logical>, zoom: f64) -> Rectangle<f64, Logical> {
    let w = output.w * zoom;
    let h = output.h * zoom;
    let x = (center.x - center.x * zoom).clamp(output.w - w, 0.0);
    let y = (center.y - center.y * zoom).clamp(output.h - h, 0.0);
    Rectangle::new((x, y).into(), (w, h).into())
}

pub struct WmState {
    config_root: PathBuf,
    pub settings: Settings,
    config_watcher: Watcher,
    pub shortcuts: Shortcuts,
    shortcuts_stamp: Option<(SystemTime, u64)>,
    pub input_config: InputConfig,
    input_config_stamp: Option<(SystemTime, u64)>,
    pub workspaces: WorkspaceManager,
    pub windows: Vec<WmWindow>,
    pub closing: Vec<ClosingWindow>,
    pub pending_dock_launches: Vec<PendingDockLaunch>,
    pub launch_fx: crate::launch_fx::LaunchFeedback,
    launch_fx_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    next_closing_id: u64,
    pub active_window_id: Option<u64>,
    pub snap_preview: SnapPreviewState,
    pub snap_layouts: SnapLayoutsState,
    /// Full-screen magnifier (Super+Alt+8, Super+Alt+= / -).
    pub magnifier: Magnifier,
    /// X11 menus, tooltips and drop-downs (override-redirect), drawn above windows.
    pub x11_overrides: Vec<smithay::xwayland::X11Surface>,
    pub region_select: Option<RegionSelectState>,
    pub cursor_override: Option<CursorIcon>,
    /// Logical height reserved at the top edge by the built-in shell panel (0 when headless).
    pub top_panel_height: i32,
    last_anim_time: Option<Duration>,
}

impl std::fmt::Debug for WmState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WmState")
            .field("active_workspace", &self.workspaces.active())
            .field("windows", &self.windows.len())
            .field("closing", &self.closing.len())
            .field("active_window_id", &self.active_window_id)
            .finish()
    }
}

impl WmState {
    pub fn new() -> Self {
        let config_root = favor_config::favor_root();
        let settings = Settings::load(&config_root);
        let config_watcher = Watcher::new(&config_root);
        let shortcuts_path = Shortcuts::path(&config_root);
        let shortcuts = Shortcuts::load(&config_root);
        let shortcuts_stamp = file_stamp(&shortcuts_path);
        let input_config_path = InputConfig::path(&config_root);
        let input_config = InputConfig::load(&config_root);
        let input_config_stamp = file_stamp(&input_config_path);
        let mut magnifier = Magnifier::new();
        magnifier.level = settings.accessibility.magnifier_zoom.clamp(Magnifier::MIN, Magnifier::MAX);
        magnifier.set_on(settings.accessibility.magnifier, false);
        // Workspaces are dynamic: one at start, more from the overview, empty ones go away.
        let workspaces = WorkspaceManager::new(1);

        Self {
            config_root,
            settings,
            config_watcher,
            shortcuts,
            shortcuts_stamp,
            input_config,
            input_config_stamp,
            workspaces,
            windows: Vec::new(),
            closing: Vec::new(),
            pending_dock_launches: Vec::new(),
            launch_fx: crate::launch_fx::LaunchFeedback::new(),
            launch_fx_timer: None,
            next_closing_id: 1,
            active_window_id: None,
            snap_preview: SnapPreviewState::new(),
            snap_layouts: SnapLayoutsState::new(),
            magnifier,
            x11_overrides: Vec::new(),
            region_select: None,
            cursor_override: None,
            top_panel_height: 0,
            last_anim_time: None,
        }
    }

    pub fn config_root(&self) -> &std::path::Path {
        &self.config_root
    }

    /// Persist `self.settings` atomically to `favor.toml` and advance the file watcher
    /// so the compositor does not needlessly re-apply its own write.
    pub fn save_settings(&mut self) -> std::io::Result<()> {
        self.settings.save(&self.config_root)?;
        let _ = self.config_watcher.changed();
        Ok(())
    }

    /// Applies `accessibility.magnifier` / `magnifier_zoom` (startup and Settings changes).
    pub fn sync_magnifier_from_settings(&mut self, animate: bool) {
        let a = &self.settings.accessibility;
        self.magnifier.level = a.magnifier_zoom.clamp(Magnifier::MIN, Magnifier::MAX);
        let animate = animate && self.animations_enabled();
        if a.magnifier != self.magnifier.is_on()
            || (a.magnifier && (self.magnifier.zoom.target() - self.magnifier.level).abs() > 1e-3)
        {
            self.magnifier.set_on(a.magnifier, animate);
        }
    }

    /// Keyboard control of the magnifier; the new state is saved to Settings.
    pub fn magnifier_command(&mut self, cmd: MagnifierCommand) {
        let animate = self.animations_enabled();
        match cmd {
            MagnifierCommand::Toggle => {
                let on = !self.magnifier.is_on();
                self.magnifier.set_on(on, animate);
            }
            MagnifierCommand::ZoomIn => self.magnifier.step(1.25, animate),
            MagnifierCommand::ZoomOut => self.magnifier.step(0.8, animate),
        }
        let a = &mut self.settings.accessibility;
        a.magnifier = self.magnifier.is_on();
        a.magnifier_zoom = self.magnifier.level;
        if let Err(err) = self.save_settings() {
            tracing::warn!(%err, "Failed to save magnifier state");
        }
    }

    #[inline]
    pub fn animations_enabled(&self) -> bool {
        self.settings.appearance.animations
    }

    /// Check `favor.toml`, `shortcuts.conf`, and `input.conf` for changes (cheap `stat()` per call).
    pub fn reload_config_if_changed(&mut self) -> ConfigChanges {
        let mut changes = ConfigChanges::default();

        if self.config_watcher.changed() {
            let new_settings = Settings::load(&self.config_root);
            if !new_settings.appearance.animations {
                self.finish_all_animations_immediately();
            }
            if new_settings.appearance != self.settings.appearance {
                changes.visual = true;
                changes.shell = true;
                if new_settings.appearance.dark != self.settings.appearance.dark {
                    changes.theme_dark_changed = Some(new_settings.appearance.dark);
                }
            }
            if new_settings.locale != self.settings.locale
                || new_settings.panel != self.settings.panel
                || new_settings.desktop != self.settings.desktop
                || new_settings.dock != self.settings.dock
                || new_settings.session != self.settings.session
            {
                changes.shell = true;
            }
            if new_settings.display != self.settings.display {
                changes.display = true;
            }
            if new_settings.pointer != self.settings.pointer {
                changes.pointer = true;
            }
            if new_settings.keyboard != self.settings.keyboard {
                changes.keyboard = true;
            }
            if new_settings.network != self.settings.network {
                changes.network = true;
            }
            if new_settings.accessibility != self.settings.accessibility {
                changes.accessibility = true;
                changes.shell = true;
            }
            self.settings = new_settings;
            if changes.accessibility {
                self.sync_magnifier_from_settings(true);
            }
        }

        let shortcuts_path = Shortcuts::path(&self.config_root);
        let stamp = file_stamp(&shortcuts_path);
        if stamp != self.shortcuts_stamp {
            self.shortcuts_stamp = stamp;
            self.shortcuts = Shortcuts::load(&self.config_root);
        }

        let input_path = InputConfig::path(&self.config_root);
        let input_stamp = file_stamp(&input_path);
        if input_stamp != self.input_config_stamp {
            self.input_config_stamp = input_stamp;
            let new_input = InputConfig::load(&self.config_root);
            if new_input != self.input_config {
                self.input_config = new_input;
                changes.input_config = true;
            }
        }

        changes
    }

    pub fn has_active_animations(&self) -> bool {
        self.workspaces.is_animating()
            || !self.closing.is_empty()
            || self.snap_preview.is_animating()
            || self.snap_layouts.is_animating()
            || !self.magnifier.zoom.is_settled()
            || self.windows.iter().any(|w| w.anim.is_some())
            || self.launch_fx.is_animating(self.animations_enabled())
    }

    /// True if any window or closing window still needs an offscreen texture snapshot captured.
    pub fn has_pending_snapshots(&self) -> bool {
        self.windows.iter().any(|w| w.needs_snapshot)
            || self.closing.iter().any(|c| c.needs_snapshot)
    }

    /// Records the dock icon center when an app is launched from the dock so its first window
    /// opens with a short flight out of that icon.
    pub fn record_dock_launch(
        &mut self,
        app_id: String,
        exec_name: String,
        origin: Point<f64, Logical>,
        now: Duration,
    ) {
        self.pending_dock_launches
            .retain(|l| now.saturating_sub(l.launched_at) < Duration::from_secs(5));
        self.pending_dock_launches.push(PendingDockLaunch {
            app_id,
            exec_name,
            origin,
            launched_at: now,
        });
    }

    /// Matches and consumes a recent dock launch origin for `win_app_id`.
    pub fn take_pending_dock_launch(
        &mut self,
        win_app_id: &str,
        now: Duration,
    ) -> Option<Point<f64, Logical>> {
        self.pending_dock_launches
            .retain(|l| now.saturating_sub(l.launched_at) < Duration::from_secs(5));
        if self.pending_dock_launches.is_empty() {
            return None;
        }
        let needle = win_app_id.to_ascii_lowercase();
        let needle_tail = needle.rsplit('.').next().unwrap_or("");
        let idx = if !needle.is_empty() {
            self.pending_dock_launches.iter().position(|l| {
                let id_lc = l.app_id.to_ascii_lowercase();
                let exec_lc = l.exec_name.to_ascii_lowercase();
                let id_tail = id_lc.rsplit('.').next().unwrap_or("");
                id_lc == needle
                    || exec_lc == needle
                    || (!needle_tail.is_empty() && (id_tail == needle_tail || exec_lc == needle_tail))
                    || ((needle.contains("wezterm") || needle == "favor-terminal")
                        && (id_lc == "favor-terminal" || exec_lc.contains("terminal") || exec_lc.contains("wezterm")))
            })
        } else {
            None
        }
        .or_else(|| {
            // If exactly one dock launch happened within the last 2.5 s, match it even when the
            // client reports an unexpected app_id.
            (self.pending_dock_launches.len() == 1
                && now.saturating_sub(self.pending_dock_launches[0].launched_at)
                    < Duration::from_millis(2500))
            .then_some(0)
        })?;
        Some(self.pending_dock_launches.remove(idx).origin)
    }

    fn finish_all_animations_immediately(&mut self) {
        self.workspaces.cancel_animation();
        self.closing.clear();
        self.snap_preview.alpha.snap_to_target();
        self.snap_layouts.alpha.snap_to_target();
        self.launch_fx.set_animations_disabled();
        for win in &mut self.windows {
            win.anim = None;
            win.needs_snapshot = false;
            win.pending_close_snapshot = false;
        }
        self.last_anim_time = None;
    }

    /// Advance all active window/workspace/overlay animations using presentation timestamp `now`.
    /// Returns `true` if any animation progressed.
    /// Drops empty workspaces other than the active one (windows on later workspaces move down).
    /// Waits while a slide or a close animation is running. Returns true when something changed.
    pub fn compact_workspaces(&mut self) -> bool {
        if self.workspaces.is_transitioning() || !self.closing.is_empty() {
            return false;
        }
        let mut changed = false;
        let mut ws = self.workspaces.count();
        while ws >= 1 {
            let empty = !self.windows.iter().any(|w| w.workspace == ws);
            if empty && self.workspaces.remove(ws) {
                for w in &mut self.windows {
                    if w.workspace > ws {
                        w.workspace -= 1;
                        w.window.set_workspace(w.workspace);
                    }
                }
                changed = true;
            }
            ws -= 1;
        }
        changed
    }

    pub fn advance_animations(&mut self, now: Duration) -> bool {
        let anim_enabled = self.animations_enabled();
        let launch_progressed = self.launch_fx.tick(now, anim_enabled);

        if !self.has_active_animations() {
            self.last_anim_time = None;
            return launch_progressed;
        }

        if !anim_enabled {
            self.finish_all_animations_immediately();
            return true;
        }

        let dt = self
            .last_anim_time
            .map(|prev| now.saturating_sub(prev))
            .unwrap_or(Duration::from_millis(16));
        self.last_anim_time = Some(now);

        let mut progressed = false;

        if self.workspaces.advance(dt) {
            progressed = true;
        }
        if self.snap_preview.advance(dt) {
            progressed = true;
        }
        if self.snap_layouts.alpha.advance(dt) {
            progressed = true;
        }
        if self.magnifier.zoom.advance(dt) {
            progressed = true;
        }

        for win in &mut self.windows {
            if let Some(anim) = win.anim.as_mut() {
                if anim.advance(now, dt) {
                    progressed = true;
                }
                if anim.is_finished() {
                    win.anim = None;
                    progressed = true;
                }
            }
        }

        let prev_closing = self.closing.len();
        for closing in &mut self.closing {
            if closing.tween.advance(now) {
                progressed = true;
            }
        }
        self.closing.retain(|c| !c.tween.is_finished());
        if self.closing.len() != prev_closing {
            progressed = true;
        }

        if !self.has_active_animations() {
            self.last_anim_time = None;
        }

        progressed || launch_progressed
    }

    pub fn window_by_id(&self, id: u64) -> Option<&WmWindow> {
        self.windows.iter().find(|w| w.id == id)
    }

    pub fn window_by_id_mut(&mut self, id: u64) -> Option<&mut WmWindow> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    pub fn window_for_surface(&self, surface: &WlSurface) -> Option<&WmWindow> {
        self.windows
            .iter()
            .find(|w| w.window.wl_surface().as_deref() == Some(surface))
    }

    pub fn window_for_surface_mut(&mut self, surface: &WlSurface) -> Option<&mut WmWindow> {
        self.windows
            .iter_mut()
            .find(|w| w.window.wl_surface().as_deref() == Some(surface))
    }

    pub fn active_window(&self) -> Option<&WmWindow> {
        let id = self.active_window_id?;
        self.window_by_id(id)
    }

    pub fn is_window_active(&self, id: u64) -> bool {
        self.active_window_id == Some(id)
    }

    /// Synchronize stored window locations from `space` for the active workspace.
    pub fn sync_locations_from_space(&mut self, space: &Space<WindowElement>) {
        for win in &mut self.windows {
            if let Some(loc) = space.element_location(&win.window) {
                win.location = loc;
            }
        }
    }

    /// Raise `id` to the top of the WM stacking order.
    pub fn raise_in_stack(&mut self, id: u64) {
        if let Some(idx) = self.windows.iter().position(|w| w.id == id) {
            let entry = self.windows.remove(idx);
            self.windows.push(entry);
        }
    }

    /// Topmost non-minimized window ID on `workspace`.
    pub fn top_window_on_workspace(&self, workspace: u32) -> Option<u64> {
        self.windows
            .iter()
            .rev()
            .find(|w| w.workspace == workspace && !w.minimized && w.window.alive())
            .map(|w| w.id)
    }

    /// Visible windows on `workspace` ordered bottom-to-top (includes windows currently playing
    /// their minimize-out animation).
    pub fn visible_windows_on_workspace(&self, workspace: u32) -> impl Iterator<Item = &WmWindow> {
        self.windows.iter().filter(move |w| {
            w.workspace == workspace
                && (!w.minimized || matches!(w.anim, Some(WindowAnim::Minimize { .. })))
        })
    }

    /// Windows on `workspace` shown in Overview, ordered bottom-to-top.
    /// Includes minimized windows when `settings.desktop.overview_show_minimized` is enabled.
    pub fn overview_windows_on_workspace(&self, workspace: u32) -> impl Iterator<Item = &WmWindow> {
        let show_minimized = self.settings.desktop.overview_show_minimized;
        self.windows.iter().filter(move |w| {
            include_in_overview(
                w.workspace,
                workspace,
                w.minimized,
                w.window.alive(),
                show_minimized,
            )
        })
    }
}

/// Fallback logical card size used in Overview for a minimized window with no committed buffer.
pub const OVERVIEW_MINIMIZED_FALLBACK_SIZE: (f32, f32) = (640.0, 400.0);

/// Returns whether a window should be included in Overview for `target_workspace`.
#[inline]
pub fn include_in_overview(
    window_workspace: u32,
    target_workspace: u32,
    minimized: bool,
    alive: bool,
    show_minimized: bool,
) -> bool {
    alive && window_workspace == target_workspace && (show_minimized || !minimized)
}

/// Computes the logical card size `(w, h)` for Overview `arrange()`, returning `None` for
/// non-minimized windows without valid geometry yet and a 16:10 fallback for bufferless minimized
/// windows so they still appear as glass placeholder cards.
#[inline]
pub fn overview_window_card_size(
    frame_size: Size<i32, Logical>,
    minimized: bool,
) -> Option<(f32, f32)> {
    if frame_size.w > 0 && frame_size.h > 0 {
        Some((frame_size.w as f32, frame_size.h as f32))
    } else if minimized {
        Some(OVERVIEW_MINIMIZED_FALLBACK_SIZE)
    } else {
        None
    }
}

impl Default for WmState {
    fn default() -> Self {
        Self::new()
    }
}

fn file_stamp(path: &std::path::Path) -> Option<(SystemTime, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// Non-exclusive work area for an output (respecting layer-shell exclusive zones).
pub fn output_work_area(space: &Space<WindowElement>, output: &Output) -> Rectangle<i32, Logical> {
    crate::protocols::layer_shell::output_work_area(space, output)
}

/// Fallback dock icon rectangle on `dock_edge` when the built-in dock layer is unavailable.
pub fn fallback_dock_icon_rect(
    output_geo: Rectangle<i32, Logical>,
    dock_edge: favor_config::DockPosition,
    icon_size: u32,
) -> Rectangle<f64, Logical> {
    let icon = icon_size.clamp(32, 72) as f64;
    let margin = 26.0;
    let ox = output_geo.loc.x as f64;
    let oy = output_geo.loc.y as f64;
    let ow = output_geo.size.w.max(1) as f64;
    let oh = output_geo.size.h.max(1) as f64;
    match dock_edge {
        favor_config::DockPosition::Bottom => Rectangle::new(
            Point::from((ox + (ow - icon) * 0.5, (oy + oh - margin - icon).max(oy))),
            Size::from((icon, icon)),
        ),
        favor_config::DockPosition::Left => Rectangle::new(
            Point::from((ox + margin, oy + (oh - icon) * 0.5)),
            Size::from((icon, icon)),
        ),
        favor_config::DockPosition::Right => Rectangle::new(
            Point::from(((ox + ow - margin - icon).max(ox), oy + (oh - icon) * 0.5)),
            Size::from((icon, icon)),
        ),
    }
}

/// Dock target point at the bottom center of the output for minimize/unminimize animations.
pub fn dock_target_point(work_area: Rectangle<i32, Logical>) -> Point<f64, Logical> {
    Point::from((
        work_area.loc.x as f64 + work_area.size.w as f64 * 0.5,
        (work_area.loc.y + work_area.size.h - 20).max(work_area.loc.y) as f64,
    ))
}

/// Compute client toplevel surface size given the desired total frame size (subtracting SSD
/// headerbar height when the window uses server-side decorations).
/// Frame size that fits 92 % of `work` (keeping the window's aspect), or `None` when it fits.
pub fn fit_frame_to_work_area(frame: Size<i32, Logical>, work: Size<i32, Logical>) -> Option<Size<i32, Logical>> {
    let (mw, mh) = ((work.w as f64 * 0.92) as i32, (work.h as f64 * 0.92) as i32);
    if frame.w <= work.w && frame.h <= work.h {
        return None;
    }
    let k = (mw as f64 / frame.w.max(1) as f64).min(mh as f64 / frame.h.max(1) as f64).min(1.0);
    Some(Size::from((((frame.w as f64 * k) as i32).max(200), ((frame.h as f64 * k) as i32).max(150))))
}

pub fn client_size_for_frame(window: &WindowElement, frame_size: Size<i32, Logical>) -> Size<i32, Logical> {
    let header_h = if window.is_ssd() { HEADER_BAR_HEIGHT } else { 0 };
    Size::from((frame_size.w.max(1), (frame_size.h - header_h).max(1)))
}

impl<BackendData: Backend> FavorState<BackendData> {
    /// Keep `self.space` stacking order identical to `self.wm.windows` for the active workspace
    /// without mutating `Activated` state (which is owned exclusively by `wm_set_active_id`).
    pub fn sync_space_stack_order(&mut self) {
        let active_ws = self.wm.workspaces.active();
        let ordered: Vec<WindowElement> = self
            .wm
            .windows
            .iter()
            .filter(|w| w.workspace == active_ws && !w.minimized && w.window.alive())
            .map(|w| w.window.clone())
            .collect();
        for window in ordered {
            self.space.raise_element(&window, false);
        }
    }
}

/// High-level WM actions implemented on `FavorState`.
impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Non-exclusive work area for `output`, accounting for layer-shell, built-in top panel,
    /// and non-auto-hide built-in dock exclusive zones.
    pub fn work_area_for_output(&self, output: &Output) -> Rectangle<i32, Logical> {
        if self.is_installer_mode() {
            return crate::protocols::layer_shell::output_work_area(&self.space, output);
        }
        let primary = self.shell_primary_output_name();
        let mut zones = Vec::with_capacity(2);
        if self.builtin_shell.is_panel_output(output, primary.as_deref()) {
            if self.wm.top_panel_height > 0 {
                zones.push(crate::protocols::layer_shell::ExclusiveZoneSpec::new(
                    crate::protocols::layer_shell::ExclusiveEdge::Top,
                    self.wm.top_panel_height,
                    0,
                ));
            }
            if let Some(dock_zone) = crate::builtin_shell::dock_exclusive_zone_spec(&self.wm.settings) {
                zones.push(dock_zone);
            }
        }
        crate::protocols::layer_shell::output_work_area_with_insets(&self.space, output, &zones)
    }

    /// Non-exclusive work area for the output containing `pos` (safe to call inside pointer grabs).
    pub fn work_area_for_point(&self, pos: Point<f64, Logical>) -> Rectangle<i32, Logical> {
        let output = self
            .space
            .output_under(pos)
            .next()
            .or_else(|| self.space.outputs().next())
            .cloned();
        output
            .map(|o| self.work_area_for_output(&o))
            .unwrap_or_else(|| Rectangle::from_size((1280, 800).into()))
    }

    pub fn work_area_for_pointer(&self) -> Rectangle<i32, Logical> {
        self.work_area_for_point(self.pointer.current_location())
    }

    /// Non-exclusive work area for `window` without locking the pointer mutex (safe inside grabs).
    pub fn work_area_for_window(&self, window: &WindowElement) -> Rectangle<i32, Logical> {
        let center_output = self.wm.window_by_id(window.id()).and_then(|entry| {
            let loc = self.space.element_location(window).unwrap_or(entry.location);
            let size = window.geometry().size;
            let center = Point::<f64, Logical>::from((
                loc.x as f64 + size.w as f64 * 0.5,
                loc.y as f64 + size.h as f64 * 0.5,
            ));
            self.space.output_under(center).next().cloned()
        });
        let output = self
            .space
            .outputs_for_element(window)
            .first()
            .cloned()
            .or(center_output)
            .or_else(|| self.space.outputs().next().cloned());
        output
            .map(|o| self.work_area_for_output(&o))
            .unwrap_or_else(|| Rectangle::from_size((1280, 800).into()))
    }

    /// Schedule a deadlock-free pointer focus refresh on the next idle dispatch.
    pub fn schedule_pointer_focus_refresh(&self) {
        self.handle.insert_idle(|state| {
            state.refresh_pointer_focus();
        });
    }

    /// Arms a one-shot timer for the earliest pending launch-feedback timeout so static
    /// indicators (with animations disabled) still clear cleanly at 20 s with zero polling.
    pub fn sync_launch_fx_timer(&mut self) {
        if let Some(old) = self.wm.launch_fx_timer.take() {
            self.handle.remove(old);
        }
        let now: Duration = self.clock.now().into();
        let Some(delay) = self.wm.launch_fx.next_timeout_delay(now) else {
            return;
        };
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(
            delay.max(Duration::from_millis(1)),
        );
        if let Ok(token) = self.handle.insert_source(timer, |_, _, state| {
            state.wm.launch_fx_timer = None;
            let t: Duration = state.clock.now().into();
            let anim = state.wm.animations_enabled();
            if state.wm.launch_fx.tick(t, anim) {
                state.mark_dirty();
            }
            state.sync_launch_fx_timer();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        }) {
            self.wm.launch_fx_timer = Some(token);
        }
    }

    /// Starts (or extends) the cursor launch-feedback indicator for a newly launched application.
    pub fn start_launch_feedback(&mut self, app_id: String, exec_name: String) {
        let now: Duration = self.clock.now().into();
        let anim = self.wm.animations_enabled();
        self.wm.launch_fx.start_launch(app_id, exec_name, now, anim);
        self.sync_launch_fx_timer();
        self.mark_dirty();
    }

    /// Marks an explicitly tracked launch (`favor-ctl launch-feedback-done <id>`) as finished.
    pub fn finish_launch_feedback(&mut self, id: &str) {
        let now: Duration = self.clock.now().into();
        let anim = self.wm.animations_enabled();
        if self.wm.launch_fx.finish_launch_id(id, now, anim) {
            self.mark_dirty();
        }
        self.sync_launch_fx_timer();
    }

    /// Notifies the cursor launch-feedback state machine that a new top-level window mapped.
    pub fn notify_launch_window_mapped(&mut self, win_app_id: &str, now: Duration) {
        let anim = self.wm.animations_enabled();
        if self.wm.launch_fx.on_window_mapped(win_app_id, now, anim) {
            self.mark_dirty();
        }
        self.sync_launch_fx_timer();
    }

    /// Compute the visual transform for `entry`, matching `render::output_elements`.
    pub fn wm_window_transform(&self, entry: &WmWindow) -> WindowVisualTransform {
        let mut transform = entry.visual_transform();
        if entry.anim.is_none() {
            if let Some(live_loc) = self.space.element_location(&entry.window) {
                transform.rect.loc = live_loc.to_f64();
            }
        }
        transform
    }

    /// Hit-test visible windows on the active workspace in the exact top-to-bottom render order,
    /// accounting for workspace slide offsets, window animations, SSD titlebars, and popups.
    pub fn wm_surface_under(
        &self,
        pos: Point<f64, Logical>,
        output_geo: Rectangle<i32, Logical>,
    ) -> Option<(u64, WindowElement, PointerFocusTarget, Point<f64, Logical>)> {
        let active_ws = self.wm.workspaces.active();
        let slide_dx = self.wm.workspaces.active_slide_dx(output_geo.size.w as f64);

        for entry in self.wm.windows.iter().rev() {
            if entry.workspace != active_ws || entry.minimized || !entry.window.alive() {
                continue;
            }
            if !entry.placed && entry.window.geometry().size.w <= 0 {
                continue;
            }

            let window_geo = SpaceElement::geometry(&entry.window.0);
            if window_geo.size.w <= 0 || window_geo.size.h <= 0 {
                continue;
            }

            let transform = self.wm_window_transform(entry);

            let is_ssd = entry.window.is_ssd();
            let header_h = if is_ssd { HEADER_BAR_HEIGHT } else { 0 };
            let base_w = window_geo.size.w.max(1) as f64;
            let base_h = (window_geo.size.h + header_h).max(1) as f64;

            let vis_x = transform.rect.loc.x + slide_dx;
            let vis_y = transform.rect.loc.y;
            let vis_w = transform.rect.size.w.max(1.0);
            let vis_h = transform.rect.size.h.max(1.0);
            let sx = vis_w / base_w;
            let sy = vis_h / base_h;
            let vis_header_h = header_h as f64 * sy;

            // 1. Unclipped popups above the window (matching render.rs `include_popups`).
            if slide_dx.abs() < 0.5 {
                let client_origin =
                    Point::from((vis_x, vis_y + vis_header_h)) - window_geo.loc.to_f64();
                if let Some((popup_surf, surf_loc)) = entry.window.0.surface_under(
                    pos - client_origin,
                    WindowSurfaceType::POPUP | WindowSurfaceType::SUBSURFACE,
                ) {
                    return Some((
                        entry.id,
                        entry.window.clone(),
                        PointerFocusTarget::WlSurface(popup_surf),
                        client_origin + surf_loc.to_f64(),
                    ));
                }
            }

            // 2. Server-side FavorOS headerbar.
            if is_ssd
                && vis_header_h >= 1.0
                && pos.x >= vis_x
                && pos.x < vis_x + vis_w
                && pos.y >= vis_y
                && pos.y < vis_y + vis_header_h
            {
                let local_x = (pos.x - vis_x) / sx;
                let local_y = (pos.y - vis_y) / sy;
                let origin = Point::from((pos.x - local_x, pos.y - local_y));
                return Some((
                    entry.id,
                    entry.window.clone(),
                    PointerFocusTarget::Ssd(Ssd(entry.window.clone())),
                    origin,
                ));
            }

            // 3. Cropped client toplevel/subsurface inside the rendered frame rect.
            if pos.x >= vis_x
                && pos.x < vis_x + vis_w
                && pos.y >= vis_y + vis_header_h
                && pos.y < vis_y + vis_h
            {
                let unscaled_x = (pos.x - vis_x) / sx + window_geo.loc.x as f64;
                let unscaled_y = (pos.y - (vis_y + vis_header_h)) / sy + window_geo.loc.y as f64;
                if let Some((surf, surf_loc)) = entry.window.0.surface_under(
                    (unscaled_x, unscaled_y),
                    WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE,
                ) {
                    let origin = Point::from((
                        pos.x - (unscaled_x - surf_loc.x as f64),
                        pos.y - (unscaled_y - surf_loc.y as f64),
                    ));
                    return Some((
                        entry.id,
                        entry.window.clone(),
                        PointerFocusTarget::WlSurface(surf),
                        origin,
                    ));
                }
            }
        }
        None
    }

    /// Return `(window_id, window)` for the topmost active-workspace window under `pos`.
    pub fn wm_window_under(&self, pos: Point<f64, Logical>) -> Option<(u64, WindowElement)> {
        let output = self.space.outputs().find(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|geometry| geometry.contains(pos.to_i32_round()))
        })?;
        let output_geo = self.space.output_geometry(output)?;
        self.wm_surface_under(pos, output_geo)
            .map(|(id, window, _, _)| (id, window))
    }

    /// Register a newly created toplevel window on the active workspace.
    pub fn wm_add_window(&mut self, window: WindowElement) {
        let id = window.id();
        let workspace = self.wm.workspaces.active();
        window.set_workspace(workspace);

        let work_area = self.work_area_for_pointer();
        let mut snap_state = WindowSnapState::Floating;
        let mut tentative = Point::from((
            work_area.loc.x + work_area.size.w / 4,
            work_area.loc.y + work_area.size.h / 4,
        ));

        #[allow(irrefutable_let_patterns)]
        if let Some(toplevel) = window.0.toplevel() {
            if self.is_installer_mode() && toplevel.parent().is_none() {
                // In live `--installer` mode, expand the installer window borderless fullscreen.
                window.set_ssd(false);
                toplevel.with_pending_state(|state| {
                    state.states.set(xdg_toplevel::State::Fullscreen);
                    state.states.set(xdg_toplevel::State::Maximized);
                    state.size = Some(work_area.size);
                    state.bounds = Some(work_area.size);
                });
                tentative = work_area.loc;
                snap_state = WindowSnapState::Maximized;
            } else {
                let client_bounds = client_size_for_frame(&window, work_area.size);
                toplevel.with_pending_state(|state| {
                    state.bounds = Some(client_bounds);
                });
            }
        }

        self.wm.windows.push(WmWindow {
            id,
            window: window.clone(),
            workspace,
            location: tentative,
            placed: false,
            minimized: false,
            snap_state,
            saved_floating_geo: None,
            anim: None,
            needs_snapshot: false,
            snapshot_bake_rounded: false,
            pending_close_snapshot: false,
            close_after_snapshot: false,
            content_type: ContentTypeHint::None,
            demands_attention: false,
            is_modal: false,
            icon: None,
        });

        self.space.map_element(window, tentative, false);
        if !self.session_lock.is_locked() {
            let _ = self.wm_focus_window(id);
        }
        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
        self.mark_dirty();
    }

    /// Called on every toplevel surface commit so newly mapped floating windows get centered
    /// with cascade (or centered on parent for dialogs) once their actual geometry is known,
    /// and to refresh content-type, icon, and foreign-toplevel metadata.
    pub fn wm_on_toplevel_commit(&mut self, surface: &WlSurface) {
        let Some((id, workspace, placed, is_tiled, is_modal, window)) =
            self.wm.window_for_surface(surface).map(|w| {
                (
                    w.id,
                    w.workspace,
                    w.placed,
                    w.snap_state.is_tiled_or_maximized(),
                    w.is_modal,
                    w.window.clone(),
                )
            })
        else {
            return;
        };

        let content_type = read_surface_content_type(surface);
        let icon = read_surface_icon(surface);
        if let Some(entry) = self.wm.window_by_id_mut(id) {
            entry.content_type = content_type;
            entry.icon = icon;
        }

        let geo = window.geometry();
        if geo.size.w > 0 && geo.size.h > 0 && !placed {
            let work_area = self.work_area_for_window(&window);
            let parent_rect = {
                #[allow(irrefutable_let_patterns)]
                if let Some(tl) = window.0.toplevel() {
                    tl.parent()
                        .and_then(|ps| self.wm.window_for_surface(&ps))
                        .map(|p| {
                            let loc = self.space.element_location(&p.window).unwrap_or(p.location);
                            Rectangle::new(loc, p.window.geometry().size)
                        })
                } else {
                    None
                }
            };

            let installer_fullscreen =
                self.is_installer_mode() && parent_rect.is_none() && window.0.toplevel().is_some();
            if installer_fullscreen {
                window.set_ssd(false);
                #[allow(irrefutable_let_patterns)]
                if let Some(tl) = window.0.toplevel() {
                    let needs_cfg = tl.current_state().size != Some(work_area.size)
                        || !tl
                            .current_state()
                            .states
                            .contains(xdg_toplevel::State::Fullscreen);
                    if needs_cfg {
                        tl.with_pending_state(|state| {
                            state.states.set(xdg_toplevel::State::Fullscreen);
                            state.states.set(xdg_toplevel::State::Maximized);
                            state.size = Some(work_area.size);
                            state.bounds = Some(work_area.size);
                        });
                        tl.send_pending_configure();
                    }
                }
            }

            // A new floating window larger than the work area (apps with a fixed preferred
            // size on a small screen) is asked once to shrink to 92 % of it, and is placed when
            // the smaller buffer arrives.
            if !installer_fullscreen && !is_tiled && parent_rect.is_none() {
                let header_h = if window.is_ssd() { HEADER_BAR_HEIGHT } else { 0 };
                let frame = Size::<i32, Logical>::from((geo.size.w, geo.size.h + header_h));
                if let Some(target) = fit_frame_to_work_area(frame, work_area.size) {
                    #[allow(irrefutable_let_patterns)]
                    if let Some(tl) = window.0.toplevel() {
                        let client = client_size_for_frame(&window, target);
                        let already = tl.with_pending_state(|s| s.size == Some(client));
                        if !already {
                            tl.with_pending_state(|s| s.size = Some(client));
                            tl.send_pending_configure();
                            return;
                        }
                    }
                }
            }

            let loc = if installer_fullscreen {
                work_area.loc
            } else if is_tiled {
                self.wm
                    .window_by_id(id)
                    .map(|w| w.location)
                    .unwrap_or(work_area.loc)
            } else if let Some(parent) = parent_rect {
                // Center dialogs / transient child windows over their parent window.
                let centered = Point::from((
                    parent.loc.x + (parent.size.w - geo.size.w) / 2,
                    parent.loc.y + (parent.size.h - geo.size.h) / 2,
                ));
                clamp_window_to_work_area(centered, geo.size, work_area)
            } else {
                let step = self.wm.workspaces.next_cascade_index(workspace);
                place_centered_cascade(work_area, geo.size, step)
            };

            let now: Duration = self.clock.now().into();
            let animate = self.wm.animations_enabled() && !installer_fullscreen;
            let (win_app_id, _) = window.app_id_and_title();
            let dock_origin = if animate && parent_rect.is_none() {
                self.wm.take_pending_dock_launch(&win_app_id, now)
            } else {
                None
            };
            if parent_rect.is_none() {
                self.notify_launch_window_mapped(&win_app_id, now);
            }

            if let Some(entry) = self.wm.window_by_id_mut(id) {
                entry.location = loc;
                entry.placed = true;
                if installer_fullscreen {
                    entry.snap_state = WindowSnapState::Maximized;
                }
                if animate && !entry.minimized && entry.anim.is_none() {
                    entry.anim = Some(match dock_origin {
                        Some(pt) => WindowAnim::open_from_dock(now, pt),
                        None => WindowAnim::open(now),
                    });
                }
            }

            if workspace == self.wm.workspaces.active() {
                self.space.map_element(window.clone(), loc, false);
                self.sync_space_stack_order();
            }
            if is_modal {
                self.wm_ensure_modal_stacking(id);
            }
            // Keep keyboard focus and Activated state intact for newly placed active windows.
            if self.wm.active_window_id == Some(id) && !self.is_session_locked() {
                self.wm_set_active_id(Some(id));
                if let Some(keyboard) = self.seat.get_keyboard() {
                    if !keyboard.is_grabbed() {
                        let focused_same = keyboard
                            .current_focus()
                            .is_some_and(|f| f.wl_surface().as_deref() == Some(surface));
                        if !focused_same {
                            keyboard.set_focus(self, Some(window.into()), SCOUNTER.next_serial());
                        }
                    }
                }
            }
            self.schedule_pointer_focus_refresh();
            self.mark_dirty();
        } else if placed && geo.size.w > 0 && geo.size.h > 0 {
            let now: Duration = self.clock.now().into();
            if let Some(entry) = self.wm.window_by_id_mut(id) {
                if let Some(anim) = entry.anim.as_mut() {
                    anim.notify_buffer_size(now, geo.size);
                }
            }
        }

        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
    }

    /// Mark or clear the `demands_attention` flag for a window (used by xdg-activation without token).
    pub fn wm_set_demands_attention(&mut self, id: u64, urgent: bool) {
        if let Some(entry) = self.wm.window_by_id_mut(id) {
            if entry.demands_attention != urgent {
                entry.demands_attention = urgent;
                self.mark_dirty();
            }
        }
    }

    /// Ensure a modal dialog `modal_id` stays stacked above its parent window.
    pub fn wm_ensure_modal_stacking(&mut self, modal_id: u64) {
        if self.wm.window_by_id(modal_id).is_none() {
            return;
        }
        self.wm.raise_in_stack(modal_id);
        self.sync_space_stack_order();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Find the topmost alive modal child dialog for parent `parent_id`, if any.
    fn topmost_modal_child(&self, parent_id: u64) -> Option<u64> {
        let parent_surface = self
            .wm
            .window_by_id(parent_id)
            .and_then(|w| w.window.wl_surface().map(|s| s.into_owned()))?;
        self.wm.windows.iter().rev().find_map(|w| {
            if !w.is_modal || !w.window.alive() || w.minimized {
                return None;
            }
            #[allow(irrefutable_let_patterns)]
            let tl = w.window.0.toplevel()?;
            (tl.parent().as_ref() == Some(&parent_surface)).then_some(w.id)
        })
    }

    /// Relocate all windows (across all workspaces) whose geometry belonged to `old_output_geo`
    /// onto `target_output`, preserving relative positions and re-fitting tiled/maximized windows.
    pub fn wm_relocate_windows_from_output(
        &mut self,
        old_output_geo: Rectangle<i32, Logical>,
        target_output: &Output,
    ) {
        self.wm.sync_locations_from_space(&self.space);
        let target_work_area = self.work_area_for_output(target_output);
        let active_ws = self.wm.workspaces.active();

        struct RelocateCandidate {
            id: u64,
            window: WindowElement,
            workspace: u32,
            minimized: bool,
            snap_state: WindowSnapState,
            old_rect: Rectangle<i32, Logical>,
        }

        let to_relocate: Vec<RelocateCandidate> = self
            .wm
            .windows
            .iter()
            .filter_map(|w| {
                let rect = w.frame_rect();
                let center = Point::from((
                    rect.loc.x + rect.size.w / 2,
                    rect.loc.y + rect.size.h / 2,
                ));
                let on_old = old_output_geo.contains(center) || old_output_geo.contains(rect.loc);
                on_old.then(|| RelocateCandidate {
                    id: w.id,
                    window: w.window.clone(),
                    workspace: w.workspace,
                    minimized: w.minimized,
                    snap_state: w.snap_state,
                    old_rect: rect,
                })
            })
            .collect();

        for RelocateCandidate {
            id,
            window,
            workspace,
            minimized,
            snap_state,
            old_rect,
        } in to_relocate
        {
            match snap_state {
                WindowSnapState::Maximized | WindowSnapState::Snapped(_) => {
                    let zone = match snap_state {
                        WindowSnapState::Maximized => SnapZone::Maximize,
                        WindowSnapState::Snapped(z) => z,
                        WindowSnapState::Floating => unreachable!(),
                    };
                    let target_rect = snap_rect(zone, target_work_area);
                    let client_size = client_size_for_frame(&window, target_rect.size);
                    crate::shell::x11::request_size(&window, client_size);
                    #[allow(irrefutable_let_patterns)]
                    if let Some(toplevel) = window.0.toplevel() {
                        toplevel.with_pending_state(|state| {
                            state.size = Some(client_size);
                        });
                        if toplevel.is_initial_configure_sent() {
                            toplevel.send_pending_configure();
                        }
                    }
                    if let Some(entry) = self.wm.window_by_id_mut(id) {
                        entry.location = target_rect.loc;
                        if let Some(saved) = entry.saved_floating_geo {
                            let new_saved_loc = crate::display::relocate_window_rect(
                                saved,
                                old_output_geo,
                                target_work_area,
                            );
                            entry.saved_floating_geo = Some(Rectangle::new(new_saved_loc, saved.size));
                        }
                    }
                    if workspace == active_ws && !minimized {
                        self.space.map_element(window, target_rect.loc, false);
                    }
                }
                WindowSnapState::Floating => {
                    let new_loc = crate::display::relocate_window_rect(
                        old_rect,
                        old_output_geo,
                        target_work_area,
                    );
                    if let Some(entry) = self.wm.window_by_id_mut(id) {
                        entry.location = new_loc;
                    }
                    if workspace == active_ws && !minimized {
                        self.space.map_element(window, new_loc, false);
                    }
                }
            }
        }
        self.sync_space_stack_order();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Toggle "show desktop" on the active workspace: minimize all visible windows,
    /// or unminimize all windows if none are currently visible.
    pub fn wm_toggle_show_desktop(&mut self) {
        let active_ws = self.wm.workspaces.active();
        let visible_ids: Vec<u64> = self
            .wm
            .windows
            .iter()
            .filter(|w| w.workspace == active_ws && !w.minimized && w.window.alive())
            .map(|w| w.id)
            .collect();
        if !visible_ids.is_empty() {
            for id in visible_ids {
                let _ = self.wm_minimize_window(id);
            }
        } else {
            let minimized_ids: Vec<u64> = self
                .wm
                .windows
                .iter()
                .filter(|w| w.workspace == active_ws && w.minimized && w.window.alive())
                .map(|w| w.id)
                .collect();
            for id in minimized_ids {
                let _ = self.wm_unminimize_window(id);
            }
            self.wm_focus_top_on_active_workspace();
        }
    }

    /// Re-fit maximized/snapped windows and clamp floating windows inside `output`'s usable
    /// work area whenever its scale, resolution, transform, or exclusive zones change.
    pub fn wm_relayout_for_work_area_change(&mut self, output: &Output) {
        self.wm.sync_locations_from_space(&self.space);
        let work_area = self.work_area_for_output(output);
        let other_outputs: Vec<Rectangle<i32, Logical>> = self
            .space
            .outputs()
            .filter(|o| *o != output)
            .filter_map(|o| self.space.output_geometry(o))
            .collect();

        struct RelayoutItem {
            id: u64,
            snap_state: WindowSnapState,
            window: WindowElement,
            workspace: u32,
            minimized: bool,
            rect: Rectangle<i32, Logical>,
        }

        let to_update: Vec<RelayoutItem> = self
            .wm
            .windows
            .iter()
            .filter_map(|w| {
                if !w.window.alive() {
                    return None;
                }
                let rect = w.frame_rect();
                let on_this = self
                    .space
                    .outputs_for_element(&w.window)
                    .iter()
                    .any(|o| o == output);
                if !on_this {
                    let center = Point::from((
                        rect.loc.x + rect.size.w / 2,
                        rect.loc.y + rect.size.h / 2,
                    ));
                    // Leave windows that clearly live on another active output untouched.
                    if other_outputs
                        .iter()
                        .any(|geo| geo.contains(center) || geo.contains(rect.loc))
                    {
                        return None;
                    }
                }
                Some(RelayoutItem {
                    id: w.id,
                    snap_state: w.snap_state,
                    window: w.window.clone(),
                    workspace: w.workspace,
                    minimized: w.minimized,
                    rect,
                })
            })
            .collect();

        let active_ws = self.wm.workspaces.active();
        for item in to_update {
            match item.snap_state {
                WindowSnapState::Maximized | WindowSnapState::Snapped(_) => {
                    let target = match item.snap_state {
                        WindowSnapState::Maximized => snap_rect(SnapZone::Maximize, work_area),
                        WindowSnapState::Snapped(zone) => snap_rect(zone, work_area),
                        WindowSnapState::Floating => unreachable!(),
                    };
                    let client_size = client_size_for_frame(&item.window, target.size);
                    crate::shell::x11::request_size(&item.window, client_size);
                    #[allow(irrefutable_let_patterns)]
                    if let Some(toplevel) = item.window.0.toplevel() {
                        let bounds = client_size_for_frame(&item.window, work_area.size);
                        toplevel.with_pending_state(|state| {
                            state.bounds = Some(bounds);
                            state.size = Some(client_size);
                        });
                        if toplevel.is_initial_configure_sent() {
                            toplevel.send_pending_configure();
                        }
                    }
                    if let Some(entry) = self.wm.window_by_id_mut(item.id) {
                        entry.location = target.loc;
                        if let Some(saved) = entry.saved_floating_geo {
                            let clamped_sz = Size::from((
                                saved.size.w.min(work_area.size.w.max(1)),
                                saved.size.h.min(work_area.size.h.max(1)),
                            ));
                            let clamped_loc =
                                clamp_window_to_work_area(saved.loc, clamped_sz, work_area);
                            entry.saved_floating_geo = Some(Rectangle::new(clamped_loc, clamped_sz));
                        }
                    }
                    if item.workspace == active_ws && !item.minimized {
                        self.space.map_element(item.window, target.loc, false);
                    }
                }
                WindowSnapState::Floating => {
                    if item.rect.size.w <= 0 || item.rect.size.h <= 0 {
                        continue;
                    }
                    let clamped_size = Size::from((
                        item.rect.size.w.min(work_area.size.w.max(1)),
                        item.rect.size.h.min(work_area.size.h.max(1)),
                    ));
                    let new_loc =
                        clamp_window_to_work_area(item.rect.loc, clamped_size, work_area);
                    let size_shrunk = clamped_size != item.rect.size;
                    crate::shell::x11::request_size(&item.window, client_size_for_frame(&item.window, clamped_size));
                    #[allow(irrefutable_let_patterns)]
                    if let Some(toplevel) = item.window.0.toplevel() {
                        let bounds = client_size_for_frame(&item.window, work_area.size);
                        let client_size = client_size_for_frame(&item.window, clamped_size);
                        toplevel.with_pending_state(|state| {
                            state.bounds = Some(bounds);
                            if size_shrunk {
                                state.size = Some(client_size);
                            }
                        });
                        if size_shrunk && toplevel.is_initial_configure_sent() {
                            toplevel.send_pending_configure();
                        }
                    }
                    if new_loc != item.rect.loc {
                        if let Some(entry) = self.wm.window_by_id_mut(item.id) {
                            entry.location = new_loc;
                            entry.anim = None;
                        }
                        if item.workspace == active_ws && !item.minimized {
                            self.space.map_element(item.window, new_loc, false);
                        }
                    }
                }
            }
        }
        self.sync_space_stack_order();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Fullscreen or unfullscreen a window (used by `wlr-foreign-toplevel-management`).
    pub fn wm_set_fullscreen(
        &mut self,
        id: u64,
        fullscreen: bool,
        wl_output: Option<wl_output::WlOutput>,
    ) -> Result<(), String> {
        let Some(window) = self.wm.window_by_id(id).map(|w| w.window.clone()) else {
            return Err(format!("window {id} not found"));
        };
        #[allow(irrefutable_let_patterns)]
        let Some(toplevel) = window.0.toplevel().cloned() else {
            return Ok(());
        };

        if fullscreen {
            let output = wl_output
                .as_ref()
                .and_then(Output::from_resource)
                .or_else(|| self.space.outputs_for_element(&window).first().cloned())
                .or_else(|| self.space.outputs().next().cloned());
            let Some(output) = output else {
                return Ok(());
            };
            let Some(geo) = self.space.output_geometry(&output) else {
                return Ok(());
            };
            let client_out = toplevel
                .wl_surface()
                .client()
                .and_then(|c| output.client_outputs(&c).next());
            toplevel.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Fullscreen);
                state.size = Some(geo.size);
                state.fullscreen_output = client_out;
            });
            output.user_data().insert_if_missing(FullscreenSurface::default);
            if let Some(fs) = output.user_data().get::<FullscreenSurface>() {
                fs.set(window);
            }
            if toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
        } else {
            let ret = toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Fullscreen);
                state.size = None;
                state.fullscreen_output.take()
            });
            if let Some(output) = ret
                .as_ref()
                .and_then(Output::from_resource)
                .or_else(|| self.space.outputs().next().cloned())
            {
                if let Some(fs) = output.user_data().get::<FullscreenSurface>() {
                    if fs.get().as_ref().is_some_and(|w| w.id() == id) {
                        fs.clear();
                        self.backend_data.reset_buffers(&output);
                    }
                }
            }
            toplevel.send_pending_configure();
        }
        self.sync_foreign_toplevels();
        self.mark_dirty();
        Ok(())
    }

    /// Update active flags, raise in stack & space, and set Wayland keyboard focus to `id`.
    pub fn wm_focus_window(&mut self, id: u64) -> Result<(), String> {
        if self.session_lock.is_locked() {
            return Ok(());
        }

        // If `id` has an active modal child dialog, keep the modal stacked above it and focus it.
        let target_id = if let Some(modal_id) = self.topmost_modal_child(id) {
            self.wm.raise_in_stack(id);
            modal_id
        } else {
            id
        };

        let Some((workspace, minimized, window)) = self
            .wm
            .window_by_id(target_id)
            .map(|w| (w.workspace, w.minimized, w.window.clone()))
        else {
            return Err(format!("window {target_id} not found"));
        };

        if !window.alive() {
            return Err(format!("window {target_id} is no longer alive"));
        }

        if workspace != self.wm.workspaces.active() {
            let _ = self.wm_switch_workspace(workspace);
        }

        if minimized {
            let _ = self.wm_unminimize_window(target_id);
        }

        if let Some(entry) = self.wm.window_by_id_mut(target_id) {
            entry.demands_attention = false;
        }

        self.wm.raise_in_stack(target_id);
        self.sync_space_stack_order();
        if self.is_session_locked() {
            // It comes up front after unlocking; nothing may take input from the lock screen.
            self.mark_dirty();
            return Ok(());
        }
        self.wm_set_active_id(Some(target_id));

        if let Some(keyboard) = self.seat.get_keyboard() {
            if !keyboard.is_grabbed() {
                keyboard.set_focus(self, Some(window.into()), SCOUNTER.next_serial());
            }
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        Ok(())
    }

    /// Focus the topmost non-minimized window on the active workspace, or clear focus if empty.
    pub fn wm_focus_top_on_active_workspace(&mut self) {
        // The lock screen keeps the keyboard; focus is restored on unlock.
        if self.is_session_locked() {
            return;
        }
        let active_ws = self.wm.workspaces.active();
        if let Some(top_id) = self.wm.top_window_on_workspace(active_ws) {
            let _ = self.wm_focus_window(top_id);
        } else {
            self.wm_set_active_id(None);
            let desktop_focus = self.builtin_shell.is_enabled()
                && !self.builtin_shell.is_installer_mode()
                && !self.is_session_locked()
                && !self.builtin_shell.is_overview_open()
                && !self.builtin_shell.is_power_menu_open()
                && !self.builtin_shell.is_screenshot_ui_open();
            let target = desktop_focus.then_some(crate::focus::KeyboardFocusTarget::ShellLayer(
                crate::builtin_shell::ShellLayerId::Desktop,
            ));
            if let Some(keyboard) = self.seat.get_keyboard() {
                if !keyboard.is_grabbed() {
                    keyboard.set_focus(self, target, SCOUNTER.next_serial());
                }
            }
            self.schedule_pointer_focus_refresh();
            self.mark_dirty();
        }
    }

    /// Synchronize xdg_toplevel `Activated` state across all windows and update `active_window_id`.
    pub fn wm_set_active_id(&mut self, new_active: Option<u64>) {
        let changed = self.wm.active_window_id != new_active;
        // Transient panels (clipboard/emoji) close as soon as they lose focus, like Win+V.
        let close_panel = self
            .wm
            .active_window_id
            .filter(|old| changed && Some(*old) != new_active)
            .filter(|old| self.wm.window_by_id(*old).is_some_and(|w| w.window.app_id_and_title().0 == "favor-clip"));
        self.wm.active_window_id = new_active;
        if let Some(id) = close_panel {
            let _ = self.wm_close_window(id);
        }
        for win in &self.wm.windows {
            let activated = Some(win.id) == new_active;
            win.window.set_activate(activated);
            #[allow(irrefutable_let_patterns)]
            if let Some(toplevel) = win.window.0.toplevel() {
                if toplevel.is_initial_configure_sent() {
                    toplevel.send_pending_configure();
                }
            }
        }
        if changed {
            self.sync_foreign_toplevels();
            self.sync_shell_wm_state();
            if let Some(id) = new_active {
                crate::ipc::broadcast_event(self, &format!("focus {id}"));
                if self.wm.settings.accessibility.screen_reader {
                    if let Some(w) = self.wm.window_by_id(id) {
                        let (_, title) = w.window.app_id_and_title();
                        let lang = self.wm.settings.locale.language.clone();
                        crate::speech::speak(&title, &lang);
                    }
                }
            } else {
                crate::ipc::broadcast_event(self, "focus 0");
            }
            self.mark_dirty();
        }
    }

    /// Cycle keyboard focus across non-minimized windows on the active workspace (Alt+Tab).
    pub fn wm_cycle_focus(&mut self) {
        let active_ws = self.wm.workspaces.active();
        let candidates: Vec<u64> = self
            .wm
            .windows
            .iter()
            .filter(|w| w.workspace == active_ws && !w.minimized && w.window.alive())
            .map(|w| w.id)
            .collect();
        if candidates.len() < 2 {
            if let Some(&only) = candidates.first() {
                let _ = self.wm_focus_window(only);
            }
            return;
        }

        // Bottom-most candidate in stack is the oldest focused window (MRU cycling).
        let target = candidates[0];
        let _ = self.wm_focus_window(target);
    }

    /// Request graceful close of window `id`.
    pub fn wm_close_window(&mut self, id: u64) -> Result<(), String> {
        let Some(window) = self.wm.window_by_id(id).map(|w| w.window.clone()) else {
            return Err(format!("window {id} not found"));
        };
        if self.wm.animations_enabled() {
            if let Some(entry) = self.wm.window_by_id_mut(id) {
                if !entry.minimized && entry.placed {
                    entry.needs_snapshot = true;
                    entry.snapshot_bake_rounded = false;
                    entry.pending_close_snapshot = true;
                    entry.close_after_snapshot = true;
                    self.mark_dirty();
                    return Ok(());
                }
            }
        }
        send_close_request(&window, id);
        self.mark_dirty();
        Ok(())
    }

    /// Switch to workspace `target` (`1..=count`) with animated horizontal slide.
    pub fn wm_switch_workspace(&mut self, target: u32) -> Result<(), String> {
        let animate = self.wm.animations_enabled() && !self.builtin_shell.is_overview_open();
        self.wm_switch_workspace_internal(target, animate)
    }

    fn wm_switch_workspace_internal(&mut self, target: u32, animate: bool) -> Result<(), String> {
        // Dynamic workspaces: Super+N past the last one opens a new, empty workspace.
        if target > self.wm.workspaces.count() && target <= 9 {
            self.wm.workspaces.set_count(target);
        }
        let count = self.wm.workspaces.count();
        if target < 1 || target > count {
            return Err(format!("workspace out of range (1..={count})"));
        }
        if target == self.wm.workspaces.active() {
            return Ok(());
        }

        self.wm.sync_locations_from_space(&self.space);
        let Some((old_ws, new_ws)) = self.wm.workspaces.switch_to(target, animate) else {
            return Ok(());
        };

        // Unmap old workspace windows from `space` while keeping them in `wm.windows`.
        self.apply_workspace_change(old_ws, new_ws);
        Ok(())
    }

    /// Commits a touchpad workspace swipe gesture, launching the spring toward `target` with
    /// release `velocity` (workspaces/sec) and syncing mapped windows and shell state if changed.
    pub fn wm_finish_workspace_gesture(&mut self, target: u32, velocity: f64) {
        self.wm.sync_locations_from_space(&self.space);
        let animate = self.wm.animations_enabled();
        if let Some((old_ws, new_ws)) = self.wm.workspaces.finish_gesture(target, velocity, animate) {
            self.apply_workspace_change(old_ws, new_ws);
        } else {
            self.mark_dirty();
        }
    }

    fn apply_workspace_change(&mut self, old_ws: u32, new_ws: u32) {
        let old_windows: Vec<WindowElement> = self
            .wm
            .windows
            .iter()
            .filter(|w| w.workspace == old_ws)
            .map(|w| w.window.clone())
            .collect();
        for w in old_windows {
            self.space.unmap_elem(&w);
        }

        // Map new workspace non-minimized windows into `space` in stacking order.
        let new_windows: Vec<(WindowElement, Point<i32, Logical>)> = self
            .wm
            .windows
            .iter()
            .filter(|w| w.workspace == new_ws && !w.minimized && w.window.alive())
            .map(|w| (w.window.clone(), w.location))
            .collect();
        for (w, loc) in new_windows {
            self.space.map_element(w, loc, false);
        }

        if !self.builtin_shell.is_overview_open() {
            self.wm_focus_top_on_active_workspace();
        }
        self.sync_idle_inhibitors();
        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
        self.schedule_pointer_focus_refresh();
        crate::ipc::broadcast_event(self, &format!("workspace {new_ws}"));
        self.mark_dirty();
    }

    pub fn wm_switch_workspace_relative(&mut self, delta: i32) {
        let current = self.wm.workspaces.active() as i32;
        let count = self.wm.workspaces.count() as i32;
        let target = (current + delta).clamp(1, count) as u32;
        if target != self.wm.workspaces.active() {
            let _ = self.wm_switch_workspace(target);
        }
    }

    /// Move window `id` to workspace `target_ws` (`1..=count`).
    /// If `follow` is true, also switches the active workspace to `target_ws`.
    pub fn wm_move_window_to_workspace(
        &mut self,
        id: u64,
        target_ws: u32,
        follow: bool,
    ) -> Result<(), String> {
        // Dynamic workspaces: moving a window past the last one creates it (up to 9).
        if target_ws > self.wm.workspaces.count() && target_ws <= 9 {
            self.wm.workspaces.set_count(target_ws);
        }
        let count = self.wm.workspaces.count();
        if target_ws < 1 || target_ws > count {
            return Err(format!("workspace out of range (1..={count})"));
        }

        self.wm.sync_locations_from_space(&self.space);

        let Some((old_ws, minimized, location, window)) = self
            .wm
            .window_by_id(id)
            .map(|w| (w.workspace, w.minimized, w.location, w.window.clone()))
        else {
            return Err(format!("window {id} not found"));
        };

        if old_ws == target_ws {
            if follow && self.wm.workspaces.active() != target_ws {
                let _ = self.wm_switch_workspace(target_ws);
            }
            return Ok(());
        }

        if let Some(entry) = self.wm.window_by_id_mut(id) {
            entry.workspace = target_ws;
            entry.window.set_workspace(target_ws);
        }

        let active_ws = self.wm.workspaces.active();
        if old_ws == active_ws {
            self.space.unmap_elem(&window);
        }
        if target_ws == active_ws && !minimized {
            self.space.map_element(window.clone(), location, false);
            self.sync_space_stack_order();
        }

        if follow {
            let _ = self.wm_switch_workspace(target_ws);
            let _ = self.wm_focus_window(id);
        } else if old_ws == active_ws && self.wm.active_window_id == Some(id) {
            self.wm_focus_top_on_active_workspace();
        }

        self.schedule_pointer_focus_refresh();
        self.sync_shell_wm_state();
        self.mark_dirty();
        Ok(())
    }

    /// Output logical geometry containing `window` (for dock edge placement).
    pub fn output_geometry_for_window(&self, window: &WindowElement) -> Rectangle<i32, Logical> {
        let output = self
            .space
            .outputs_for_element(window)
            .first()
            .cloned()
            .or_else(|| self.space.outputs().next().cloned());
        output
            .and_then(|o| self.space.output_geometry(&o))
            .unwrap_or_else(|| Rectangle::from_size((1280, 800).into()))
    }

    /// Maximize window `id` to the full work area with geometry crossfade animation.
    pub fn wm_maximize_window(&mut self, id: u64) -> Result<(), String> {
        self.wm.sync_locations_from_space(&self.space);
        let Some((window, current_rect, current_vis, snap_state, workspace, minimized)) =
            self.wm.window_by_id(id).map(|w| {
                (
                    w.window.clone(),
                    w.frame_rect(),
                    self.wm_window_transform(w),
                    w.snap_state,
                    w.workspace,
                    w.minimized,
                )
            })
        else {
            return Err(format!("window {id} not found"));
        };

        if snap_state == WindowSnapState::Maximized {
            return Ok(());
        }

        let work_area = self.work_area_for_window(&window);
        let target_rect = snap_rect(SnapZone::Maximize, work_area);
        let client_size = client_size_for_frame(&window, target_rect.size);
        let animate = self.wm.animations_enabled();
        let now: Duration = self.clock.now().into();

        crate::shell::x11::request_size(&window, client_size);
        #[allow(irrefutable_let_patterns)]
        if let Some(toplevel) = window.0.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.set(xdg_toplevel::State::Maximized);
                state.states.unset(xdg_toplevel::State::TiledLeft);
                state.states.unset(xdg_toplevel::State::TiledRight);
                state.states.unset(xdg_toplevel::State::TiledTop);
                state.states.unset(xdg_toplevel::State::TiledBottom);
                state.size = Some(client_size);
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
        }

        if let Some(entry) = self.wm.window_by_id_mut(id) {
            if entry.snap_state == WindowSnapState::Floating && current_rect.size.w > 0 && current_rect.size.h > 0 {
                entry.saved_floating_geo = Some(current_rect);
            }
            entry.snap_state = WindowSnapState::Maximized;
            entry.location = target_rect.loc;
            entry.placed = true;
            if animate && !minimized && current_rect.size.w > 0 && current_rect.size.h > 0 {
                start_geometry_animation(entry, now, current_vis, target_rect, 0.0, current_rect.size);
            } else {
                entry.anim = None;
            }
        }

        if workspace == self.wm.workspaces.active() && !minimized {
            self.space.map_element(window, target_rect.loc, false);
            self.sync_space_stack_order();
        }
        self.sync_foreign_toplevels();
        self.schedule_pointer_focus_refresh();
        self.sync_shell_wm_state();
        self.mark_dirty();
        Ok(())
    }

    /// Restore a maximized or snapped window back to its saved floating geometry.
    pub fn wm_restore_window(&mut self, id: u64) -> Result<(), String> {
        self.wm.sync_locations_from_space(&self.space);
        let Some((window, current_rect, current_vis, snap_state, saved, workspace, minimized)) =
            self.wm.window_by_id(id).map(|w| {
                (
                    w.window.clone(),
                    w.frame_rect(),
                    self.wm_window_transform(w),
                    w.snap_state,
                    w.saved_floating_geo,
                    w.workspace,
                    w.minimized,
                )
            })
        else {
            return Err(format!("window {id} not found"));
        };

        if snap_state == WindowSnapState::Floating {
            return Ok(());
        }

        let work_area = self.work_area_for_window(&window);
        let target_rect = saved.unwrap_or_else(|| {
            let w = (work_area.size.w * 2 / 3).max(400);
            let h = (work_area.size.h * 2 / 3).max(300);
            let loc = place_centered_cascade(work_area, (w, h).into(), 0);
            Rectangle::new(loc, (w, h).into())
        });
        let clamped_loc = clamp_window_to_work_area(target_rect.loc, target_rect.size, work_area);
        let target_rect = Rectangle::new(clamped_loc, target_rect.size);
        let client_size = client_size_for_frame(&window, target_rect.size);
        let animate = self.wm.animations_enabled();
        let now: Duration = self.clock.now().into();

        crate::shell::x11::request_size(&window, client_size);
        #[allow(irrefutable_let_patterns)]
        if let Some(toplevel) = window.0.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Maximized);
                state.states.unset(xdg_toplevel::State::TiledLeft);
                state.states.unset(xdg_toplevel::State::TiledRight);
                state.states.unset(xdg_toplevel::State::TiledTop);
                state.states.unset(xdg_toplevel::State::TiledBottom);
                state.size = Some(client_size);
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
        }

        if let Some(entry) = self.wm.window_by_id_mut(id) {
            entry.snap_state = WindowSnapState::Floating;
            entry.location = target_rect.loc;
            if animate && !minimized && current_rect.size.w > 0 && current_rect.size.h > 0 {
                start_geometry_animation(entry, now, current_vis, target_rect, 1.0, current_rect.size);
            } else {
                entry.anim = None;
            }
        }

        if workspace == self.wm.workspaces.active() && !minimized {
            self.space.map_element(window, target_rect.loc, false);
            self.sync_space_stack_order();
        }
        self.sync_foreign_toplevels();
        self.schedule_pointer_focus_refresh();
        self.sync_shell_wm_state();
        self.mark_dirty();
        Ok(())
    }

    /// Toggle maximize / restore for window `id`.
    pub fn wm_toggle_maximize(&mut self, id: u64) -> Result<(), String> {
        let Some(snap_state) = self.wm.window_by_id(id).map(|w| w.snap_state) else {
            return Err(format!("window {id} not found"));
        };
        if snap_state == WindowSnapState::Maximized {
            self.wm_restore_window(id)
        } else {
            self.wm_maximize_window(id)
        }
    }

    /// Snap window `id` to `zone` (left, right, quarters, or maximize).
    pub fn wm_snap_window(&mut self, id: u64, zone: SnapZone) -> Result<(), String> {
        if zone == SnapZone::Maximize {
            return self.wm_maximize_window(id);
        }

        self.wm.sync_locations_from_space(&self.space);
        let Some((window, current_rect, current_vis, workspace, minimized)) =
            self.wm.window_by_id(id).map(|w| {
                (
                    w.window.clone(),
                    w.frame_rect(),
                    self.wm_window_transform(w),
                    w.workspace,
                    w.minimized,
                )
            })
        else {
            return Err(format!("window {id} not found"));
        };

        let work_area = self.work_area_for_window(&window);
        let target_rect = snap_rect(zone, work_area);
        let client_size = client_size_for_frame(&window, target_rect.size);
        let animate = self.wm.animations_enabled();
        let now: Duration = self.clock.now().into();

        crate::shell::x11::request_size(&window, client_size);
        #[allow(irrefutable_let_patterns)]
        if let Some(toplevel) = window.0.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Maximized);
                state.states.set(xdg_toplevel::State::TiledLeft);
                state.states.set(xdg_toplevel::State::TiledRight);
                state.states.set(xdg_toplevel::State::TiledTop);
                state.states.set(xdg_toplevel::State::TiledBottom);
                state.size = Some(client_size);
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
        }

        if let Some(entry) = self.wm.window_by_id_mut(id) {
            if entry.snap_state == WindowSnapState::Floating && current_rect.size.w > 0 && current_rect.size.h > 0 {
                entry.saved_floating_geo = Some(current_rect);
            }
            entry.snap_state = WindowSnapState::Snapped(zone);
            entry.location = target_rect.loc;
            entry.placed = true;
            if animate && !minimized && current_rect.size.w > 0 && current_rect.size.h > 0 {
                start_geometry_animation(entry, now, current_vis, target_rect, 1.0, current_rect.size);
            } else {
                entry.anim = None;
            }
        }

        if workspace == self.wm.workspaces.active() && !minimized {
            self.space.map_element(window, target_rect.loc, false);
            self.sync_space_stack_order();
        }
        self.schedule_pointer_focus_refresh();
        self.sync_shell_wm_state();
        self.mark_dirty();
        Ok(())
    }

    /// Detach a maximized or snapped window when starting a drag move, smoothly restoring its
    /// saved size proportionally under `pointer` and returning the new top-left window location.
    pub fn wm_unsnap_for_drag(
        &mut self,
        id: u64,
        pointer: Point<f64, Logical>,
    ) -> Option<Point<i32, Logical>> {
        self.wm.sync_locations_from_space(&self.space);
        let (window, current_rect, current_vis, snap_state, saved) =
            self.wm.window_by_id(id).map(|w| {
                (
                    w.window.clone(),
                    w.frame_rect(),
                    self.wm_window_transform(w),
                    w.snap_state,
                    w.saved_floating_geo,
                )
            })?;

        if !snap_state.is_tiled_or_maximized() {
            return Some(current_rect.loc);
        }

        let work_area = self.work_area_for_window(&window);
        let restored_size = saved.map(|r| r.size).unwrap_or_else(|| {
            Size::from((
                (work_area.size.w * 2 / 3).max(400),
                (work_area.size.h * 2 / 3).max(300),
            ))
        });
        let header_h = if window.is_ssd() { HEADER_BAR_HEIGHT } else { 38 };
        let new_loc = unsnap_drag_location(pointer, current_rect, restored_size, work_area, header_h);
        let target_rect = Rectangle::new(new_loc, restored_size);
        let client_size = client_size_for_frame(&window, restored_size);
        let animate = self.wm.animations_enabled();
        let now: Duration = self.clock.now().into();

        crate::shell::x11::request_size(&window, client_size);
        #[allow(irrefutable_let_patterns)]
        if let Some(toplevel) = window.0.toplevel() {
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Maximized);
                state.states.unset(xdg_toplevel::State::TiledLeft);
                state.states.unset(xdg_toplevel::State::TiledRight);
                state.states.unset(xdg_toplevel::State::TiledTop);
                state.states.unset(xdg_toplevel::State::TiledBottom);
                state.size = Some(client_size);
            });
            toplevel.send_configure();
        }

        if let Some(entry) = self.wm.window_by_id_mut(id) {
            entry.snap_state = WindowSnapState::Floating;
            entry.location = new_loc;
            if animate && current_rect.size.w > 0 && current_rect.size.h > 0 {
                start_geometry_animation(entry, now, current_vis, target_rect, 1.0, current_rect.size);
            } else {
                entry.anim = None;
            }
        }
        self.space.map_element(window, new_loc, false);
        self.sync_space_stack_order();
        self.mark_dirty();
        Some(new_loc)
    }

    /// Minimize window `id` into its dock icon (Genie or Scale style) and transfer focus.
    pub fn wm_minimize_window(&mut self, id: u64) -> Result<(), String> {
        self.wm.sync_locations_from_space(&self.space);
        let Some((window, current_rect, current_vis, existing_unmin, workspace, minimized)) =
            self.wm.window_by_id(id).map(|w| {
                let unmin_info = match &w.anim {
                    Some(WindowAnim::Unminimize { to_rect, .. }) => {
                        w.anim.as_ref().and_then(WindowAnim::minimize_progress).map(|p| (p, *to_rect))
                    }
                    _ => None,
                };
                (
                    w.window.clone(),
                    w.frame_rect(),
                    self.wm_window_transform(w),
                    unmin_info,
                    w.workspace,
                    w.minimized,
                )
            })
        else {
            return Err(format!("window {id} not found"));
        };

        if minimized {
            return Ok(());
        }

        let (app_id, _) = window.app_id_and_title();
        let output_geo = self.output_geometry_for_window(&window);
        let (icon_rect, dock_edge) = self.dock_icon_rect_for_window(id, &app_id, output_geo);
        let now: Duration = self.clock.now().into();
        let animate = self.wm.animations_enabled();
        let style = self.wm.settings.appearance.minimize_style;

        self.space.unmap_elem(&window);
        self.builtin_shell.queue_minimized_thumb_capture(id);

        let active_ws = self.wm.workspaces.active();
        if let Some(entry) = self.wm.window_by_id_mut(id) {
            entry.minimized = true;
            if animate && workspace == active_ws && current_rect.size.w > 0 && current_rect.size.h > 0 {
                let (start_progress, from_rect, reuse_snap) = match existing_unmin {
                    Some((p, full_rect)) => (p, full_rect, true),
                    None => (0.0, current_vis.rect, false),
                };
                entry.anim = Some(WindowAnim::minimize_from(
                    now,
                    from_rect,
                    icon_rect,
                    dock_edge,
                    style,
                    start_progress,
                ));
                if !reuse_snap {
                    entry.needs_snapshot = true;
                    entry.snapshot_bake_rounded = entry.snap_state != WindowSnapState::Maximized;
                }
            } else {
                entry.anim = None;
                // Keep a last-frame snapshot for Overview even when animations are off.
                if current_rect.size.w > 0 && current_rect.size.h > 0 {
                    entry.needs_snapshot = true;
                    entry.snapshot_bake_rounded = entry.snap_state != WindowSnapState::Maximized;
                }
            }
        }

        if animate && workspace == active_ws {
            self.trigger_dock_accept_pulse(Some(id), &app_id);
        }

        if self.wm.active_window_id == Some(id) {
            self.wm_focus_top_on_active_workspace();
        }
        self.sync_idle_inhibitors();
        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        Ok(())
    }

    /// Restore a minimized window `id` out of its dock icon (reverse Genie or Scale).
    pub fn wm_unminimize_window(&mut self, id: u64) -> Result<(), String> {
        let Some((window, target_rect, existing_min, workspace, minimized)) =
            self.wm.window_by_id(id).map(|w| {
                let min_progress = match &w.anim {
                    Some(WindowAnim::Minimize { .. }) => {
                        w.anim.as_ref().and_then(WindowAnim::minimize_progress)
                    }
                    _ => None,
                };
                (
                    w.window.clone(),
                    w.frame_rect(),
                    min_progress,
                    w.workspace,
                    w.minimized,
                )
            })
        else {
            return Err(format!("window {id} not found"));
        };

        if !minimized {
            return Ok(());
        }
        self.builtin_shell.clear_minimized_thumb(id);

        let (app_id, _) = window.app_id_and_title();
        let output_geo = self.output_geometry_for_window(&window);
        let (icon_rect, dock_edge) = self.dock_icon_rect_for_window(id, &app_id, output_geo);
        let now: Duration = self.clock.now().into();
        let animate = self.wm.animations_enabled();
        let style = self.wm.settings.appearance.minimize_style;

        if let Some(entry) = self.wm.window_by_id_mut(id) {
            entry.minimized = false;
            if animate && target_rect.size.w > 0 && target_rect.size.h > 0 {
                let (start_progress, reuse_snap) = match existing_min {
                    Some(p) => (p, true),
                    None => (1.0, false),
                };
                entry.anim = Some(WindowAnim::unminimize_from(
                    now,
                    icon_rect,
                    target_rect.to_f64(),
                    dock_edge,
                    style,
                    start_progress,
                ));
                if !reuse_snap {
                    entry.needs_snapshot = true;
                    entry.snapshot_bake_rounded = entry.snap_state != WindowSnapState::Maximized;
                }
            } else {
                entry.anim = None;
            }
        }

        if workspace == self.wm.workspaces.active() {
            self.space.map_element(window, target_rect.loc, false);
            self.sync_space_stack_order();
            if animate {
                self.trigger_dock_accept_pulse(Some(id), &app_id);
            }
        }
        self.sync_idle_inhibitors();
        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        Ok(())
    }

    /// Toggle minimized state for window `id`.
    pub fn wm_toggle_minimize(&mut self, id: u64) -> Result<(), String> {
        let Some(minimized) = self.wm.window_by_id(id).map(|w| w.minimized) else {
            return Err(format!("window {id} not found"));
        };
        if minimized {
            self.wm_focus_window(id)
        } else {
            self.wm_minimize_window(id)
        }
    }

    /// Remove dead windows, spawn closing animations for visible ones, and transfer focus.
    pub fn wm_cleanup_dead_windows(&mut self) -> bool {
        self.wm.sync_locations_from_space(&self.space);

        let dead_indices: Vec<usize> = self
            .wm
            .windows
            .iter()
            .enumerate()
            .filter_map(|(i, w)| (!w.window.alive()).then_some(i))
            .collect();

        if dead_indices.is_empty() {
            return false;
        }

        let now: Duration = self.clock.now().into();
        let animate = self.wm.animations_enabled();
        let active_ws = self.wm.workspaces.active();
        let mut active_was_closed = false;

        for idx in dead_indices.into_iter().rev() {
            let entry = self.wm.windows.remove(idx);
            let vis = self.wm_window_transform(&entry);
            self.space.unmap_elem(&entry.window);

            if self.wm.active_window_id == Some(entry.id) {
                active_was_closed = true;
            }

            if animate
                && entry.workspace == active_ws
                && !entry.minimized
                && entry.placed
                && vis.rect.size.w >= 1.0
                && vis.rect.size.h >= 1.0
                && vis.alpha > 0.01
            {
                let closing_id = self.wm.next_closing_id;
                self.wm.next_closing_id = self.wm.next_closing_id.wrapping_add(1).max(1);
                self.wm.closing.push(ClosingWindow {
                    id: closing_id,
                    window_id: entry.id,
                    window: entry.window,
                    workspace: entry.workspace,
                    start_rect: vis.rect,
                    start_alpha: vis.alpha,
                    start_roundness: vis.roundness,
                    tween: Tween::new(now, WINDOW_CLOSE_DURATION, 0.0, 1.0, Easing::EaseOutCubic),
                    shadow_id: Id::new(),
                    needs_snapshot: true,
                });
            }
        }

        if active_was_closed {
            self.wm.active_window_id = None;
            self.wm_focus_top_on_active_workspace();
        }
        self.sync_idle_inhibitors();
        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        true
    }

    /// Hit-test resize edges for visible windows on the active workspace (top-to-bottom).
    /// Returns `(window, id, edges)` if pointer is over a resize border.
    pub fn wm_resize_edge_under(&self, pos: Point<f64, Logical>) -> Option<(WindowElement, u64, crate::shell::ResizeEdge)> {
        let output = self.space.outputs().find(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|geometry| geometry.contains(pos.to_i32_round()))
        })?;
        let output_geo = self.space.output_geometry(output)?;

        // Do not intercept resize edges behind a fullscreen window or Overlay/Top layer surface.
        if output
            .user_data()
            .get::<FullscreenSurface>()
            .and_then(|f| f.get())
            .is_some()
        {
            return None;
        }
        let layers = layer_map_for_output(output);
        if layers
            .layer_under(WlrLayer::Overlay, pos - output_geo.loc.to_f64())
            .or_else(|| layers.layer_under(WlrLayer::Top, pos - output_geo.loc.to_f64()))
            .and_then(|layer| {
                let layer_loc = layers.layer_geometry(layer)?.loc;
                layer.surface_under(
                    pos - output_geo.loc.to_f64() - layer_loc.to_f64(),
                    WindowSurfaceType::ALL,
                )
            })
            .is_some()
        {
            return None;
        }
        drop(layers);

        let active_ws = self.wm.workspaces.active();
        let slide_dx = self.wm.workspaces.active_slide_dx(output_geo.size.w as f64);

        for entry in self.wm.windows.iter().rev() {
            if entry.workspace != active_ws || entry.minimized || !entry.window.alive() {
                continue;
            }
            if !entry.placed && entry.window.geometry().size.w <= 0 {
                continue;
            }
            if entry.snap_state == WindowSnapState::Maximized {
                continue;
            }

            let geo = entry.window.geometry();
            if geo.size.w <= 0 || geo.size.h <= 0 {
                continue;
            }
            let transform = self.wm_window_transform(entry);
            let frame_rect = Rectangle::new(
                Point::from((
                    (transform.rect.loc.x + slide_dx).round() as i32,
                    transform.rect.loc.y.round() as i32,
                )),
                Size::from((
                    transform.rect.size.w.round().max(1.0) as i32,
                    transform.rect.size.h.round().max(1.0) as i32,
                )),
            );

            // SSD windows get a full 8 px resize border (4 px outer + 4 px inner).
            // CSD windows only get an outer 8 px band so we never intercept client interior widgets.
            let (outer, inner) = if entry.window.is_ssd() {
                (RESIZE_BORDER_PX / 2, RESIZE_BORDER_PX / 2)
            } else {
                (RESIZE_BORDER_PX, 0)
            };

            let edges = detect_resize_edge(pos, frame_rect, outer, inner);
            if !edges.is_empty() {
                return Some((entry.window.clone(), entry.id, edges));
            }

            // Stop searching lower windows if this window solidly covers the pointer.
            if frame_rect.to_f64().contains(pos) {
                return None;
            }
        }
        None
    }
}

fn start_geometry_animation(
    entry: &mut WmWindow,
    now: Duration,
    current_vis: WindowVisualTransform,
    target_rect: Rectangle<i32, Logical>,
    target_roundness: f64,
    old_frame_size: Size<i32, Logical>,
) {
    let retargeted = entry
        .anim
        .as_mut()
        .is_some_and(|anim| anim.retarget_geometry(now, target_rect, target_roundness, old_frame_size));
    if !retargeted {
        entry.anim = Some(WindowAnim::geometry_transition(
            now,
            current_vis.rect,
            target_rect,
            f64::from(current_vis.roundness),
            target_roundness,
            old_frame_size,
        ));
    }
    entry.needs_snapshot = true;
    entry.snapshot_bake_rounded = false;
}

#[cfg(test)]
mod fit_tests {
    use super::*;

    #[test]
    fn oversized_windows_shrink_into_the_work_area() {
        let work = Size::from((1280, 766));
        assert_eq!(fit_frame_to_work_area(Size::from((1100, 700)), work), None);
        let s = fit_frame_to_work_area(Size::from((1220, 836)), work).unwrap();
        assert!(s.w <= 1178 && s.h <= 705, "{s:?}");
        assert!((s.w as f64 / s.h as f64 - 1220.0 / 836.0).abs() < 0.02, "aspect kept");
    }

    #[test]
    fn overview_window_selection_respects_show_minimized_setting() {
        struct StubWin {
            id: u64,
            workspace: u32,
            minimized: bool,
            alive: bool,
        }
        let wins = [
            StubWin { id: 1, workspace: 1, minimized: false, alive: true },
            StubWin { id: 2, workspace: 1, minimized: true, alive: true },
            StubWin { id: 3, workspace: 2, minimized: false, alive: true },
            StubWin { id: 4, workspace: 2, minimized: true, alive: true },
            StubWin { id: 5, workspace: 1, minimized: true, alive: false },
            StubWin { id: 6, workspace: 1, minimized: false, alive: false },
        ];

        // Setting enabled (default): all alive windows on workspace 1, including minimized.
        let with_min: Vec<u64> = wins
            .iter()
            .filter(|w| include_in_overview(w.workspace, 1, w.minimized, w.alive, true))
            .map(|w| w.id)
            .collect();
        assert_eq!(with_min, vec![1, 2]);

        // Setting disabled: only non-minimized alive windows on workspace 1.
        let without_min: Vec<u64> = wins
            .iter()
            .filter(|w| include_in_overview(w.workspace, 1, w.minimized, w.alive, false))
            .map(|w| w.id)
            .collect();
        assert_eq!(without_min, vec![1]);

        // Workspace 2 follows the same rule independently.
        let ws2_with: Vec<u64> = wins
            .iter()
            .filter(|w| include_in_overview(w.workspace, 2, w.minimized, w.alive, true))
            .map(|w| w.id)
            .collect();
        let ws2_without: Vec<u64> = wins
            .iter()
            .filter(|w| include_in_overview(w.workspace, 2, w.minimized, w.alive, false))
            .map(|w| w.id)
            .collect();
        assert_eq!(ws2_with, vec![3, 4]);
        assert_eq!(ws2_without, vec![3]);
    }

    #[test]
    fn overview_card_size_falls_back_for_bufferless_minimized_windows() {
        assert_eq!(
            overview_window_card_size(Size::from((900, 600)), false),
            Some((900.0, 600.0))
        );
        assert_eq!(
            overview_window_card_size(Size::from((900, 600)), true),
            Some((900.0, 600.0))
        );
        assert_eq!(overview_window_card_size(Size::from((0, 0)), false), None);
        assert_eq!(
            overview_window_card_size(Size::from((0, 0)), true),
            Some(OVERVIEW_MINIMIZED_FALLBACK_SIZE)
        );
    }
}
