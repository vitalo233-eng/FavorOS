pub mod alive;
mod bubble_touch;
pub use bubble_touch::FACE as BUBBLE_FACE;
pub(crate) use bubble_touch::{face as bubble_face, face_at};
pub mod bubbles;
pub mod away;
pub mod pip;
pub mod placement;
pub mod snap;
pub mod workspace;

use std::{
    path::PathBuf,
    time::{Duration, SystemTime},
};

use smithay::{
    backend::renderer::element::Id,
    desktop::{layer_map_for_output, space::SpaceElement, Space, WindowSurface, WindowSurfaceType},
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
    shell::{Ssd, WindowElement},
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
    /// Asked for another size before it is placed: not drawn until the program answers, or
    /// `ANSWER_TIME` is over.
    pub resizes_first: bool,
    pub minimized: bool,
    pub snap_state: WindowSnapState,
    pub saved_floating_geo: Option<Rectangle<i32, Logical>>,
    /// Where the window was before it went fullscreen (X11: the server moves it; Mutter's
    /// `saved_rect`).
    pub saved_fullscreen_geo: Option<Rectangle<i32, Logical>>,
    /// The monitor it fills. One and the same for drawing, clicks and the way back, so that no
    /// window fills two of them.
    pub fullscreen_on: Option<String>,
    pub anim: Option<WindowAnim>,
    pub needs_snapshot: bool,
    /// Tablet mode: the title bar goes (`true`) or returns once the last frame is captured, so that
    /// it is part of the picture that fades.
    pub bare_after_snapshot: Option<bool>,
    pub snapshot_bake_rounded: bool,
    pub pending_close_snapshot: bool,
    /// Close was requested: send it to the client right after its last frame is captured, so
    /// the close animation has the window content (fast clients unmap before the next frame).
    pub close_after_snapshot: bool,
    pub content_type: ContentTypeHint,
    pub demands_attention: bool,
    /// The program minimized it after the user had gone to another window (fullscreen games do):
    /// it keeps its place in Alt+Tab, the next press goes back to it.
    pub minimized_itself: bool,
    /// When it last became the active window (a counter, 0 = never): the order of Alt+Tab.
    pub used: u64,
    pub is_modal: bool,
    /// The window this one belongs to, as last seen (a closed dialog no longer knows it).
    pub owner: Option<u64>,
    /// The compositor's own dialog about another window ("is not responding"): belongs to it.
    pub attached_to: Option<u64>,
    /// Minimized together with its owner: comes back with it.
    pub minimized_with_owner: bool,
    /// Damage id of the dimming drawn while its program does not answer.
    pub veil_id: Id,
    /// How dark it is: behind a dialog, or when its program does not answer.
    pub shade: Spring1D,
    pub icon: Option<ToplevelIconInfo>,
    /// Fullscreen by our guess (a frameless X11 window as large as a monitor), not by asking.
    pub fullscreen_guessed: bool,
    /// Risen by so much for the on-screen keyboard.
    pub lift: f64,
    /// The person took it out of a guessed fullscreen: no more guessing for this window.
    pub fullscreen_guess_refused: bool,
    pub layer: WindowLayer,
    /// The program keeps it out of the dock (a tool window, a splash).
    pub skip_taskbar: bool,
    /// An X11 window of one pixel (Proton and Wine open such ones while starting): it takes no
    /// keyboard and is not in the dock until it has a size.
    pub dot: bool,
    /// It goes along to every workspace.
    pub sticky: bool,
    /// Shown small in a corner (see [`pip`]).
    pub pip: Option<Box<pip::Pip>>,
    /// Its monitor went away: where it was, to return there with the monitor.
    pub away: Option<Box<away::Away>>,
}

/// Where a window stands among the others, whichever of them is in use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum WindowLayer {
    Below,
    #[default]
    Normal,
    Above,
}


impl WmWindow {
    /// Nothing to draw yet: no picture, or one of a size it will not have.
    pub fn not_ready(&self) -> bool {
        !self.placed && (self.resizes_first || self.window.geometry().size.w <= 0)
    }

    /// Logical frame rectangle of the window (including SSD headerbar if active).
    pub fn frame_rect(&self) -> Rectangle<i32, Logical> {
        let size = self.window.geometry().size;
        let size = self.pip.as_ref().map_or(size, |p| p.size_of(size));
        Rectangle::new(self.location, size)
    }

    /// The title bar goes or returns: with the picture of the last frame when there is a movement,
    /// else at once.
    fn set_bar(&mut self, bare: Option<bool>) {
        let Some(bare) = bare else { return };
        if self.anim.is_some() && self.needs_snapshot {
            self.bare_after_snapshot = Some(bare);
        } else {
            self.window.set_bare(bare);
        }
    }

    pub fn visual_transform(&self) -> WindowVisualTransform {
        let base = self.frame_rect();
        let maximized = self.snap_state == WindowSnapState::Maximized;
        let mut t = match &self.anim {
            Some(anim) => anim.evaluate(base, maximized),
            None => WindowVisualTransform::identity_for_state(base, maximized),
        };
        t.rect.loc.y -= self.lift;
        if let Some(s) = self.pip.as_ref().and_then(|p| p.selfie.as_ref()) {
            // The radius is of the window as its program draws it.
            let own = SpaceElement::geometry(&self.window).size.w;
            t.roundness = (s.corner() * f64::from(own)) as f32 / crate::decorations::WINDOW_CORNER_RADIUS;
        }
        t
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
    pub tablet: bool,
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
    pub config_root: PathBuf,
    pub settings: Settings,
    config_watcher: Watcher,
    pub shortcuts: Shortcuts,
    shortcuts_stamp: Option<(SystemTime, u64)>,
    pub input_config: InputConfig,
    input_config_stamp: Option<(SystemTime, u64)>,
    pub workspaces: WorkspaceManager,
    /// The light of tablet mode coming or going: what is drawn of it on each monitor.
    pub nav_draw: crate::tablet_nav::NavDraw,
    /// Touch mode: the desktop is in front, the small pictures stand beside its dock.
    pub home_front: bool,
    /// The divider between two programs of tablet mode.
    pub divider: Option<crate::tablet_split::DividerDraw>,
    pub half_hint: Option<crate::tablet_split::HalfHint>,
    /// The circle under a finger that rests.
    pub finger_ring: Option<crate::finger::Ring>,
    /// Fingers that a screen recording shows.
    pub spots: crate::builtin_shell::record_panel::Spots,
    /// Windows behind a pair of tablet mode, not drawn.
    pub covered: Vec<u64>,
    pub tablet_wave: Option<(Id, Vec<(String, crate::tablet_mode::WaveSample)>)>,
    /// The wallpaper comes a little nearer under that light and goes back (1 = as it is).
    pub tablet_zoom: f32,
    pub windows: Vec<WmWindow>,
    pub closing: Vec<ClosingWindow>,
    /// Windows pressed against the top panel `(id, global x0, x1)`, topmost first: the panel
    /// takes their color there (see `update_panel_touch`).
    pub panel_touch: Vec<(u64, f64, f64)>,
    /// The panel tint of each such window as it fades in and out: window, left and right edge,
    /// strength 0..1. A window that left the panel stays here until its tint has faded.
    pub panel_tint: Vec<(u64, f64, f64, f32)>,
    /// When the tint strengths were last advanced.
    pub panel_tint_at: Option<std::time::Instant>,
    pub pending_dock_launches: Vec<PendingDockLaunch>,
    /// The icon of the desktop a window is being brought back from.
    pub opens_from: Option<Rectangle<f64, Logical>>,
    /// When the user last asked for a program through a notification.
    pub user_request_at: Option<std::time::Instant>,
    /// Programs in circles at the edge.
    pub bubbles: bubbles::Bubbles,
    bubble_press: Option<bubble_touch::Press>,
    /// An icon of the dock is carried over the corner where it becomes a circle: the left one?
    pub bubble_hint: Option<bool>,
    /// Where that circle would stand.
    pub bubble_hint_at: Option<Point<f64, Logical>>,
    pub bubble_closing: bubble_touch::Closing,
    pub launch_fx: crate::launch_fx::LaunchFeedback,
    launch_fx_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    next_closing_id: u64,
    /// Programs asked whether they still answer ([`alive`]).
    pub alive: alive::AliveState,
    pub active_window_id: Option<u64>,
    /// Counts the changes of the active window, for [`WmWindow::used`].
    uses: u64,
    pub snap_preview: SnapPreviewState,
    /// The places of the windows when the pointer was last asked what it is over.
    pointer_layout: u64,
    pub snap_layouts: SnapLayoutsState,
    pub keyboard_drag: Option<crate::shell::KeyboardDrag>,
    /// Full-screen magnifier (Super+Alt+8, Super+Alt+= / -).
    pub magnifier: Magnifier,
    /// X11 menus, tooltips and drop-downs (override-redirect), drawn above windows.
    pub x11_overrides: Vec<smithay::xwayland::X11Surface>,
    pub region_select: Option<RegionSelectState>,
    pub cursor_override: Option<CursorIcon>,
    /// The wheel is held and pulled to scroll.
    pub wheel_drag: Option<crate::wheel_drag::WheelDrag>,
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
            nav_draw: Default::default(),
            home_front: false,
            divider: None,
            half_hint: None,
            finger_ring: None,
            spots: Default::default(),
            covered: Vec::new(),
            tablet_wave: None,
            tablet_zoom: 1.0,
            windows: Vec::new(),
            closing: Vec::new(),
            panel_touch: Vec::new(),
            panel_tint: Vec::new(),
            panel_tint_at: None,
            pending_dock_launches: Vec::new(),
            opens_from: None,
            user_request_at: None,
            bubbles: Default::default(),
            bubble_press: None,
            bubble_hint: None,
            bubble_hint_at: None,
            bubble_closing: Default::default(),
            launch_fx: crate::launch_fx::LaunchFeedback::new(),
            launch_fx_timer: None,
            next_closing_id: 1,
            alive: alive::AliveState::default(),
            active_window_id: None,
            uses: 1,
            snap_preview: SnapPreviewState::new(),
            pointer_layout: 0,
            keyboard_drag: None,
            snap_layouts: SnapLayoutsState::new(),
            magnifier,
            x11_overrides: Vec::new(),
            region_select: None,
            cursor_override: None,
            wheel_drag: None,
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
                || new_settings.audio.fx != self.settings.audio.fx
            {
                changes.shell = true;
            }
            if new_settings.display != self.settings.display {
                changes.display = true;
            }
            if new_settings.pointer != self.settings.pointer {
                changes.pointer = true;
            }
            if new_settings.tablet != self.settings.tablet {
                changes.tablet = true;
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

    /// How dark a window has to be.
    fn shade_wanted(&self, id: u64) -> f64 {
        if self.alive.is_hung(id) {
            return 0.42;
        }
        let asked = self.windows.iter().any(|w| {
            let modal = w.is_modal || w.window.0.x11_surface().is_some_and(|x| x.is_popup());
            modal && !w.minimized && w.window.alive() && self.owner_of(w.id) == Some(id)
        });
        if asked { 0.26 } else { 0.0 }
    }

    /// Windows behind dialogs grow dark softly and come back the same way.
    fn aim_shades(&mut self, animate: bool) {
        for i in 0..self.windows.len() {
            let wanted = self.shade_wanted(self.windows[i].id);
            if self.windows[i].shade.target() != wanted || !animate {
                self.windows[i].shade.set_target(wanted, animate);
            }
        }
    }

    pub fn has_active_animations(&self) -> bool {
        self.workspaces.is_animating()
            || !self.closing.is_empty()
            || self.snap_preview.is_animating()
            || self.snap_layouts.is_animating()
            || !self.magnifier.zoom.is_settled()
            || self.bubbles.is_animating()
            || !(self.bubble_closing.shown.is_settled() && self.bubble_closing.near.is_settled())
            || self.windows.iter().any(|w| !w.shade.is_settled() || w.shade.target() != self.shade_wanted(w.id))
            || self.windows.iter().any(|w| w.anim.is_some() || w.pip.as_ref().is_some_and(|p| !(p.shown.is_settled() && p.circle.is_settled() && p.near.is_settled() && p.selfie.as_ref().is_none_or(|s| s.round.is_settled()))))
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
                    || (needle == "favor-terminal" && exec_lc.contains("terminal"))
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
        self.aim_shades(false);
        for win in &mut self.windows {
            if let Some(pip) = win.pip.as_mut() {
                pip.shown.snap_to_target();
                pip.circle.snap_to_target();
                if let Some(s) = pip.selfie.as_mut() {
                    s.round.snap_to_target();
                }
                pip.near.snap_to_target();
            }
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
        self.aim_shades(true);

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

        progressed |= self.bubbles.advance(dt) | self.bubble_closing.shown.advance(dt) | self.bubble_closing.near.advance(dt);

        for win in &mut self.windows {
            if win.shade.advance(dt) {
                progressed = true;
            }
            if win.pip.as_mut().is_some_and(|p| p.shown.advance(dt) | p.circle.advance(dt) | p.near.advance(dt) | p.selfie.as_mut().is_some_and(|s| s.round.advance(dt))) {
                progressed = true;
            }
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

    /// The topmost window that fills `output` on workspace `ws`.
    pub fn fullscreen_on(&self, output: &str, ws: u32) -> Option<&WmWindow> {
        self.windows
            .iter()
            .rev()
            .find(|w| w.workspace == ws && !w.minimized && w.window.alive() && w.fullscreen_on.as_deref() == Some(output))
    }

    /// Brought to the front, `id` lifts: it floats free and some other shown window of its
    /// workspace is above it and over part of it.
    pub fn lifts_on_raise(&self, id: u64) -> bool {
        let Some(idx) = self.windows.iter().position(|w| w.id == id) else { return false };
        let me = &self.windows[idx];
        // Only a free-floating window lifts: a maximized, snapped or full-screen one fills its
        // area, and dipping it back would bare the desktop around it, as if it opened anew.
        if me.minimized
            || me.snap_state != WindowSnapState::Floating
            || me.saved_fullscreen_geo.is_some()
        {
            return false;
        }
        let r = me.frame_rect();
        let layer = self.layer_of(id);
        self.windows[idx + 1..].iter().any(|w| {
            w.workspace == me.workspace
                && self.layer_of(w.id) <= layer
                && !w.minimized
                && w.owner != Some(id)
                && w.frame_rect().intersection(r).is_some_and(|i| i.size.w >= 8 && i.size.h >= 8)
        })
    }

    /// Raise `id` to the top of the WM stacking order.
    pub fn raise_in_stack(&mut self, id: u64) {
        if let Some(idx) = self.windows.iter().position(|w| w.id == id) {
            let entry = self.windows.remove(idx);
            self.windows.push(entry);
        }
    }

    /// The windows `ids` of a program come up together, in their order and with their dialogs, for
    /// `front` to be put above them. Those of another workspace, the minimized ones and those
    /// under another program's fullscreen window stay where they are.
    pub fn raise_together(&mut self, ids: &[u64], front: u64) {
        let Some(ws) = self.window_by_id(front).map(|w| w.workspace) else { return };
        let ours = |id: u64| ids.contains(&self.root_owner_of(id));
        let shown = |w: &&WmWindow| w.workspace == ws && !w.minimized && w.window.alive();
        let full: Vec<_> = self
            .windows
            .iter()
            .filter(shown)
            .filter(|w| w.saved_fullscreen_geo.is_some() && !ours(w.id))
            .map(|w| w.frame_rect())
            .collect();
        let up: Vec<u64> = self
            .windows
            .iter()
            .filter(shown)
            .filter(|w| ours(w.id) && !full.iter().any(|f| f.overlaps(w.frame_rect())))
            .map(|w| w.id)
            .collect();
        for id in up {
            self.raise_in_stack(id);
        }
    }

    /// Index of the window `idx` belongs to: the parent of a Wayland dialog, the
    /// WM_TRANSIENT_FOR window of an X11 one (owned windows of Windows programs).
    fn owner_index(&self, idx: usize) -> Option<usize> {
        if let Some(target) = self.windows[idx].attached_to {
            return self.windows.iter().position(|w| w.id == target);
        }
        match self.windows[idx].window.0.underlying_surface() {
            WindowSurface::Wayland(tl) => {
                let parent = tl.parent()?;
                self.windows.iter().position(|w| w.window.wl_surface().as_deref() == Some(&parent))
            }
            WindowSurface::X11(x) => {
                let owner = x.is_transient_for()?;
                self.windows
                    .iter()
                    .position(|w| w.window.0.x11_surface().is_some_and(|o| o.window_id() == owner))
            }
        }
    }

    /// Dialogs and menus stay above the window they belong to, as on Windows: raising a
    /// window must not hide its own dialog behind it. Moves each owned window right above
    /// its owner when it fell below; everything else keeps its order.
    pub fn keep_owned_above_owner(&mut self) {
        for i in 0..self.windows.len() {
            if self.windows[i].window.alive() {
                self.windows[i].owner = self.owner_index(i).map(|o| self.windows[o].id);
            }
        }
        for _ in 0..self.windows.len() {
            let mut moved = false;
            for i in 0..self.windows.len() {
                if let Some(o) = self.owner_index(i).filter(|&o| o > i) {
                    let entry = self.windows.remove(i);
                    // the owner moved down by one: it is now at o - 1, put the dialog above it
                    self.windows.insert(o, entry);
                    moved = true;
                    break;
                }
            }
            if !moved {
                break;
            }
        }
        // Windows kept above or below the others; what belongs to one stands with it.
        let layers: Vec<(u64, WindowLayer)> = self.windows.iter().map(|w| (w.id, self.layer_of(w.id))).collect();
        if layers.iter().any(|(_, l)| *l != WindowLayer::Normal) {
            self.windows.sort_by_key(|w| layers.iter().find(|(id, _)| *id == w.id).map_or(WindowLayer::Normal, |(_, l)| *l));
        }
    }

    /// On every workspace, itself or with the window it belongs to.
    pub fn is_sticky(&self, id: u64) -> bool {
        self.window_by_id(self.root_owner_of(id)).is_some_and(|w| w.sticky)
    }

    /// The layer of a window: its own, or that of the window it belongs to when that one was moved
    /// out of the ordinary order.
    pub fn layer_of(&self, id: u64) -> WindowLayer {
        std::iter::once(id)
            .chain(self.owners_of(id))
            .filter_map(|w| self.window_by_id(w))
            // A game over the whole monitor often calls itself topmost: it is in front because it
            // is in use, and must not hide the window the user has switched to.
            .filter(|w| !(w.layer == WindowLayer::Above && w.fullscreen_on.is_some()))
            .map(|w| w.layer)
            .find(|l| *l != WindowLayer::Normal)
            .unwrap_or_default()
    }

    /// The window `id` belongs to (see [`Self::owner_index`]).
    pub fn owner_of(&self, id: u64) -> Option<u64> {
        self.owners_of(id).first().copied()
    }

    /// The owners of `id`, the nearest first. X11 windows may name each other in a circle: then
    /// nobody owns anybody.
    pub fn owners_of(&self, id: u64) -> Vec<u64> {
        let mut chain = Vec::new();
        let mut idx = self.windows.iter().position(|w| w.id == id);
        while let Some(o) = idx.and_then(|i| self.owner_index(i)) {
            let owner = self.windows[o].id;
            if owner == id || chain.contains(&owner) {
                return Vec::new();
            }
            chain.push(owner);
            idx = Some(o);
        }
        chain
    }

    /// The window at the top of the chain of owners (`id` itself when it belongs to nobody).
    pub fn root_owner_of(&self, id: u64) -> u64 {
        self.owners_of(id).last().copied().unwrap_or(id)
    }

    /// Windows that belong to `id` directly, bottom to top.
    pub fn owned_by(&self, id: u64) -> Vec<u64> {
        self.windows
            .iter()
            .filter(|w| w.id != id && w.window.alive())
            .map(|w| w.id)
            .filter(|w| self.owner_of(*w) == Some(id))
            .collect()
    }

    /// Topmost non-minimized window ID on `workspace`.
    pub fn top_window_on_workspace(&self, workspace: u32) -> Option<u64> {
        // A window kept above the others is not the one in use just because it is on top.
        let shown = |w: &&WmWindow| w.workspace == workspace && !w.minimized && w.window.alive();
        self.windows
            .iter()
            .rev()
            .filter(shown)
            .find(|w| self.layer_of(w.id) != WindowLayer::Above)
            .or_else(|| self.windows.iter().rev().filter(shown).find(|w| w.pip.is_none()))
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
        // In tablet mode every program that is not in front is away in the dock.
        let show_minimized = self.settings.desktop.overview_show_minimized || self.settings.desktop.tablet_mode;
        self.windows.iter().filter(|w| !self.bubbles.has(w.id)).filter(move |w| {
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
/// An X11 window was asked once to shrink into the work area.
#[derive(Default)]
struct X11FitAsked;

/// How long a new window may take to draw itself in the size it was asked for.
const ANSWER_TIME: Duration = Duration::from_millis(500);

/// Frame size that fits 92 % of `work`, or `None` when it fits. The window keeps its aspect, but not
/// on an upright screen (a phone): a wide window would become a stamp there.
pub fn fit_frame_to_work_area(frame: Size<i32, Logical>, work: Size<i32, Logical>) -> Option<Size<i32, Logical>> {
    let (mw, mh) = ((work.w as f64 * 0.92) as i32, (work.h as f64 * 0.92) as i32);
    if frame.w <= work.w && frame.h <= work.h {
        return None;
    }
    if work.h > work.w {
        return Some(Size::from((frame.w.min(mw), frame.h.min(mh))));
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
        self.wm.keep_owned_above_owner();
        let active_ws = self.wm.workspaces.active();
        let ordered: Vec<WindowElement> = self
            .wm
            .windows
            .iter()
            .filter(|w| w.workspace == active_ws && !w.minimized && w.window.alive())
            .map(|w| w.window.clone())
            .collect();
        for window in &ordered {
            self.space.raise_element(window, false);
        }
        // Xwayland gives the pointer to the topmost window of its own stack: without this the
        // clicks on a window went to the Windows game hidden behind it. The windows nobody sees
        // (minimized, on another workspace) are in that stack as well: at the bottom, or they
        // would take the clicks of the game they lie over there.
        // Bottom to top: "upwards" puts every next window above the one before it (the Smithay
        // docs say the opposite of what its code does).
        let unseen = self.wm.windows.iter().filter(|w| (w.workspace != active_ws || w.minimized) && w.window.alive());
        let x11: Vec<_> = unseen.map(|w| &w.window).chain(&ordered).filter_map(|w| w.0.x11_surface().cloned()).collect();
        if let Some(xwm) = self.xwm.as_mut().filter(|_| x11.len() > 1) {
            if let Err(e) = xwm.update_stacking_order_upwards(x11.iter()) {
                tracing::warn!("X11 stacking order: {e}");
            }
        }
    }
}

/// High-level WM actions implemented on `FavorState`.
impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Non-exclusive work area for `output`, accounting for layer-shell, built-in top panel,
    /// and non-auto-hide built-in dock exclusive zones.
    pub fn work_area_for_output(&self, output: &Output) -> Rectangle<i32, Logical> {
        if self.is_installer_mode() {
            let mut zones = Vec::new();
            self.keyboard_zone(output, &mut zones);
            return crate::protocols::layer_shell::output_work_area_with_insets(&self.space, output, &zones);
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
            if let Some(dock_zone) = crate::builtin_shell::dock_exclusive_zone_spec(&self.wm.settings.dock_shown()) {
                zones.push(dock_zone);
            }
        } else if self.wm.settings.dock.other_monitors && self.builtin_shell.is_enabled() {
            zones.extend(crate::builtin_shell::dock_exclusive_zone_spec(&self.wm.settings.dock_shown()));
        }
        self.keyboard_zone(output, &mut zones);
        crate::protocols::layer_shell::output_work_area_with_insets(&self.space, output, &zones)
    }

    /// An on-screen keyboard that stays covers the dock and takes its place from the windows.
    fn keyboard_zone(&self, output: &Output, zones: &mut Vec<crate::protocols::layer_shell::ExclusiveZoneSpec>) {
        use crate::protocols::layer_shell::{ExclusiveEdge, ExclusiveZoneSpec};
        if let Some((_, height)) = self.osk.zone.as_ref().filter(|(on, _)| *on == output.name()) {
            zones.retain(|z| z.edge != ExclusiveEdge::Bottom);
            zones.push(ExclusiveZoneSpec::new(ExclusiveEdge::Bottom, *height, 0));
        }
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

    /// The place a maximized or snapped window has in the layout (None for a floating one). A
    /// window leaving fullscreen goes back there: it is still maximized/tiled for the program.
    pub fn wm_layout_rect(&self, window: &WindowElement) -> Option<Rectangle<i32, Logical>> {
        let zone = match self.wm.window_by_id(window.id())?.snap_state {
            WindowSnapState::Floating => return None,
            WindowSnapState::Maximized => SnapZone::Maximize,
            WindowSnapState::Snapped(z) => z,
        };
        Some(snap_rect(zone, self.work_area_for_window(window)))
    }

    /// A window going fullscreen covers its monitor from the corner (Mutter's fullscreen
    /// constraint); where it was is kept for its return.
    pub fn wm_place_fullscreen(&mut self, window: &WindowElement, output: &Output) {
        let Some(monitor) = self.space.output_geometry(output) else { return };
        self.wm_pip_return(window.id());
        self.wm_set_fullscreen_on(window.id(), Some(output));
        let mapped = self.space.element_location(window);
        let size = smithay::desktop::space::SpaceElement::geometry(window).size;
        if let Some(e) = self.wm.window_by_id_mut(window.id()) {
            if e.saved_fullscreen_geo.is_none() {
                let before = Rectangle::new(mapped.unwrap_or(e.location), size);
                // Already as large as the monitor (a window that remembered such a size): leaving
                // fullscreen would change nothing, so it goes back smaller, centred.
                let covers = before.size.w >= monitor.size.w - 1 && before.size.h >= monitor.size.h - 1;
                e.saved_fullscreen_geo = Some(if covers { centred_part(monitor, 0.8) } else { before });
            }
            e.location = monitor.loc;
            e.placed = true;
            e.anim = None;
        }
        if mapped.is_some() {
            self.space.map_element(window.clone(), monitor.loc, false);
        }
    }

    /// The monitor `id` fills from now on, or none. The one it leaves is drawn anew.
    pub(crate) fn wm_set_fullscreen_on(&mut self, id: u64, output: Option<&Output>) {
        let Some(entry) = self.wm.window_by_id_mut(id) else { return };
        let before = std::mem::replace(&mut entry.fullscreen_on, output.map(Output::name));
        if before == entry.fullscreen_on {
            return;
        }
        if let Some(left) = before.and_then(|n| self.space.outputs().find(|o| o.name() == n).cloned()) {
            self.backend_data.reset_buffers(&left);
        }
        self.mark_dirty();
    }

    /// The monitor `id` fills, if it is there.
    pub(crate) fn wm_fullscreen_output(&self, id: u64) -> Option<Output> {
        let name = self.wm.window_by_id(id)?.fullscreen_on.as_deref()?;
        self.space.outputs().find(|o| o.name() == name).cloned()
    }

    /// A window leaving fullscreen goes back: to its maximized/snapped place (it is still that
    /// for the program), else where it was. Returns the place and whether it is a layout place
    /// (whose size the program must be told; a floating Wayland window keeps its own).
    pub fn wm_unplace_fullscreen(&mut self, window: &WindowElement) -> Option<(Rectangle<i32, Logical>, bool)> {
        if self.wm_is_pip(window.id()) {
            return self.wm_pip_unfullscreen(window.id());
        }
        self.wm_set_fullscreen_on(window.id(), None);
        // A game minimized on losing focus leaves fullscreen right after (SDL): it stays minimized,
        // its place is only remembered.
        let minimized = self.wm.window_by_id(window.id()).is_some_and(|e| e.minimized);
        let saved = self.wm.window_by_id_mut(window.id()).and_then(|e| e.saved_fullscreen_geo.take());
        let (rect, layout) = match self.wm_layout_rect(window) {
            Some(r) => (r, true),
            None => (saved?, false),
        };
        if let Some(e) = self.wm.window_by_id_mut(window.id()) {
            e.location = rect.loc;
        }
        if !minimized && self.space.element_location(window).is_some() {
            self.space.map_element(window.clone(), rect.loc, false);
        }
        Some((rect, layout))
    }

    /// Non-exclusive work area for `window` without locking the pointer mutex (safe inside grabs).
    pub fn work_area_for_window(&self, window: &WindowElement) -> Rectangle<i32, Logical> {
        self.wm_output_of_window(window)
            .or_else(|| self.space.outputs().next().cloned())
            .map(|o| self.work_area_for_output(&o))
            .map(|work| self.tablet_half(window.id(), work).unwrap_or(work))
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
                transform.rect.loc.y -= entry.lift;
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
        self.wm_surface_under_of(pos, output_geo, |_| true)
    }

    /// The same among the windows kept above the fullscreen window `full`.
    pub(crate) fn wm_surface_over(
        &self,
        full: u64,
        pos: Point<f64, Logical>,
        output_geo: Rectangle<i32, Logical>,
    ) -> Option<(u64, WindowElement, PointerFocusTarget, Point<f64, Logical>)> {
        let layer = self.wm.layer_of(full);
        self.wm_surface_under_of(pos, output_geo, |id| self.wm.layer_of(id) > layer)
    }

    fn wm_surface_under_of(
        &self,
        pos: Point<f64, Logical>,
        output_geo: Rectangle<i32, Logical>,
        wanted: impl Fn(u64) -> bool,
    ) -> Option<(u64, WindowElement, PointerFocusTarget, Point<f64, Logical>)> {
        let active_ws = self.wm.workspaces.active();
        let slide_dx = self.wm.workspaces.active_slide_dx(output_geo.size.w as f64);
        let in_gap = self.tablet_gap_at(pos);
        let mut pair_seen = false;

        for entry in self.wm.windows.iter().rev() {
            if entry.workspace != active_ws || entry.minimized || !entry.window.alive() {
                continue;
            }
            // Behind a pair of programs, seen by nobody.
            if in_gap && self.tablet_mode.holds(entry.id) {
                pair_seen |= self.tablet_mode.split.is_some_and(|s| s.slot(entry.id).is_some());
                if pair_seen {
                    continue;
                }
            }
            // Torn off and carried by a drag: what is dropped goes to the window below.
            if self.tab_drags.carried == Some(entry.id) || !wanted(entry.id) {
                continue;
            }
            if entry.not_ready() {
                continue;
            }
            if self.wm_fullscreen_on_other_output(entry.id, output_geo) {
                continue;
            }

            let window_geo = SpaceElement::geometry(&entry.window.0);
            if window_geo.size.w <= 0 || window_geo.size.h <= 0 {
                continue;
            }

            let transform = self.wm_window_transform(entry);
            // A picture is moved and closed as a whole; its program gets no input.
            if entry.pip.is_some() {
                if transform.rect.contains(pos) {
                    let target = PointerFocusTarget::Ssd(Ssd(entry.window.clone()));
                    return Some((entry.id, entry.window.clone(), target, transform.rect.loc));
                }
                continue;
            }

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
                    let target = match entry.window.0.underlying_surface() {
                        smithay::desktop::WindowSurface::Wayland(_) => PointerFocusTarget::WlSurface(surf),
                        smithay::desktop::WindowSurface::X11(s) => PointerFocusTarget::X11Surface(s.clone()),
                    };
                    return Some((
                        entry.id,
                        entry.window.clone(),
                        target,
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

    /// The monitor a window is on: the one holding its largest part (Mutter's
    /// `meta_monitor_manager_get_logical_monitor_from_rect`); for a window beyond every monitor,
    /// the nearest one. Works for minimized windows and other workspaces too.
    pub fn wm_output_of_window(&self, window: &WindowElement) -> Option<Output> {
        if let Some(output) = self.wm_fullscreen_output(window.id()) {
            return Some(output);
        }
        let loc = self
            .space
            .element_location(window)
            .or_else(|| self.wm.window_by_id(window.id()).map(|w| w.location))?;
        self.output_of_rect(Rectangle::new(loc, window.geometry().size))
    }

    /// The monitor an X11 program itself chose for its new window. Many centre it on all monitors
    /// together, as if they were one: such a window lies on none of them.
    fn x11_named_output(&self, window: &WindowElement) -> Option<Output> {
        let asked = window.0.x11_surface()?.geometry().loc;
        let rect = Rectangle::new(asked, window.geometry().size);
        if asked == Point::from((0, 0)) || rect.size.w <= 0 || rect.size.h <= 0 {
            return None;
        }
        let output = self.output_of_rect(rect)?;
        let part = self.space.output_geometry(&output)?.intersection(rect)?;
        let area = |s: Size<i32, Logical>| i64::from(s.w) * i64::from(s.h);
        (area(part.size) * 4 >= area(rect.size) * 3).then_some(output)
    }

    /// The monitor holding the largest part of `rect`, else the nearest one.
    pub fn output_of_rect(&self, rect: Rectangle<i32, Logical>) -> Option<Output> {
        let geos: Vec<(Output, Rectangle<i32, Logical>)> = self
            .space
            .outputs()
            .filter_map(|o| Some((o.clone(), self.space.output_geometry(o)?)))
            .collect();
        largest_part(rect, geos.iter().map(|(_, g)| *g)).map(|i| geos[i].0.clone())
    }

    /// `id` fills another monitor as its fullscreen window. Its place among the ordinary windows
    /// is still where it was before, which may reach onto this monitor: it is neither drawn nor
    /// clicked here.
    pub(crate) fn wm_fullscreen_on_other_output(&self, id: u64, output_geo: Rectangle<i32, Logical>) -> bool {
        self.space.outputs().any(|o| {
            self.space.output_geometry(o).is_some_and(|g| g != output_geo)
                && self.active_fullscreen_on_output(o).is_some_and(|w| w.id() == id)
        })
    }

    /// The fullscreen window the user is in now, if any.
    fn wm_fullscreen_in_use(&self) -> Option<WindowElement> {
        let active = self.wm.active_window_id?;
        self.space
            .outputs()
            .filter_map(|o| self.active_fullscreen_on_output(o))
            .find(|w| w.id() == active)
    }

    pub(crate) fn wm_window_pid(&self, window: &WindowElement) -> Option<i32> {
        if let Some(xs) = window.0.x11_surface() {
            return xs.pid().map(|p| p as i32);
        }
        let surface = window.wl_surface()?;
        smithay::reexports::wayland_server::Resource::client(surface.as_ref())
            .and_then(|c| c.get_credentials(&self.display_handle).ok())
            .map(|c| c.pid)
    }

    /// Whether `window` would interrupt a fullscreen game or film on its own: it belongs to a
    /// program that was already running beside it (a messenger showing a message), not to the
    /// fullscreen program itself and not to one started just now.
    pub(crate) fn wm_would_interrupt_fullscreen(&self, window: &WindowElement) -> bool {
        let Some(full) = self.wm_fullscreen_in_use() else { return false };
        if full.id() == window.id() {
            return false;
        }
        let pid = self.wm_window_pid(window);
        if pid.is_none() || pid == self.wm_window_pid(&full) {
            return false;
        }
        let (app_id, _) = window.app_id_and_title();
        self.wm.windows.iter().any(|w| {
            w.id != window.id()
                && (self.wm_window_pid(&w.window) == pid
                    || (!app_id.is_empty() && w.window.app_id_and_title().0 == app_id))
        })
    }

    /// The same for a window that already exists and asks to be activated.
    pub(crate) fn wm_interrupts_by_activation(&self, window: &WindowElement) -> bool {
        self.wm_fullscreen_in_use().is_some_and(|full| {
            full.id() != window.id() && self.wm_window_pid(&full) != self.wm_window_pid(window)
        })
    }

    /// The user clicked a notification: what it opens may come to the front.
    pub(crate) fn wm_note_user_request(&mut self) {
        self.wm.user_request_at = Some(std::time::Instant::now());
    }

    pub(crate) fn wm_user_request_recent(&self) -> bool {
        self.wm
            .user_request_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(5))
    }

    /// The person clicked a tray icon, a tray menu item or a notification a moment ago.
    pub(crate) fn wm_shell_request_just_now(&self) -> bool {
        self.wm
            .user_request_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
    }

    /// Register a newly created toplevel window on the active workspace.
    pub fn wm_add_window(&mut self, window: WindowElement) {
        let id = window.id();
        // The compositor's own dialog about a hung window opens where that window is.
        let pid = self.wm_window_pid(&window).and_then(|p| u32::try_from(p).ok());
        let attached_to = self.wm_dialog_target(&window).or_else(|| pid.and_then(|p| self.take_dialog_of(p)));
        let workspace = attached_to
            .and_then(|t| self.wm.window_by_id(t))
            .map_or(self.wm.workspaces.active(), |w| w.workspace);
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

        let dot = attached_to.is_none() && is_dot(&window);
        self.wm.windows.push(WmWindow {
            id,
            window: window.clone(),
            workspace,
            location: tentative,
            placed: false,
            resizes_first: false,
            minimized: false,
            snap_state,
            saved_floating_geo: None,
            saved_fullscreen_geo: None,
            fullscreen_on: None,
            anim: None,
            needs_snapshot: false,
            bare_after_snapshot: None,
            snapshot_bake_rounded: false,
            pending_close_snapshot: false,
            close_after_snapshot: false,
            content_type: ContentTypeHint::None,
            demands_attention: false,
            minimized_itself: false,
            used: 0,
            is_modal: attached_to.is_some(),
            owner: attached_to,
            attached_to,
            minimized_with_owner: false,
            veil_id: Id::new(),
            shade: Spring1D::settled(0.0, SpringParams::ui()),
            icon: None,
            fullscreen_guessed: false,
            lift: 0.0,
            fullscreen_guess_refused: false,
            layer: WindowLayer::Normal,
            skip_taskbar: false,
            dot,
            sticky: false,
            pip: None,
            away: None,
        });

        if workspace == self.wm.workspaces.active() {
            self.space.map_element(window.clone(), tentative, false);
        }
        if attached_to.is_some() {
            // It takes the keyboard only from the window it is about.
            if attached_to == self.wm.active_window_id && !self.session_lock.is_locked() {
                let _ = self.wm_focus_window(id);
            }
            self.sync_space_stack_order();
        } else if !dot {
            self.wm_new_window_in_use(id, &window);
        }
        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
        self.mark_dirty();
    }

    /// A new window takes the keyboard, unless that would interrupt a fullscreen one.
    fn wm_new_window_in_use(&mut self, id: u64, window: &WindowElement) {
        let pinned = self.pinned.window().filter(|_| !self.pin_lets(id));
        if pinned.is_some() || (!self.wm_user_request_recent() && self.wm_would_interrupt_fullscreen(window)) {
            // It waits below the fullscreen window and shows in the dock.
            let full = pinned.or(self.wm.active_window_id);
            if let Some(full) = full {
                self.wm.raise_in_stack(full);
            }
            self.sync_space_stack_order();
            self.wm_set_demands_attention(id, true);
        } else if !self.session_lock.is_locked() {
            let _ = self.wm_focus_window(id);
        }
    }

    /// A window that moved or got another size under a resting pointer: the pointer is over
    /// something else now, or no longer at an edge (its resize arrow stayed until it was moved).
    pub(crate) fn wm_pointer_follows_windows(&mut self) {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        for w in &self.wm.windows {
            let r = w.frame_rect();
            (w.id, r.loc.x, r.loc.y, r.size.w, r.size.h, w.workspace, w.minimized, w.anim.is_some()).hash(&mut h);
        }
        let now = h.finish();
        if std::mem::replace(&mut self.wm.pointer_layout, now) != now {
            self.schedule_pointer_focus_refresh();
        }
    }

    /// Windows of one pixel that have a size now, however they got it (by themselves, maximized, as
    /// wide as the monitor), are windows like others.
    pub(crate) fn wm_dots_grown(&mut self) {
        while let Some(w) = self.wm.windows.iter_mut().find(|w| w.dot && !is_dot(&w.window)) {
            w.dot = false;
            let (id, window, minimized) = (w.id, w.window.clone(), w.minimized);
            if !minimized {
                self.wm_new_window_in_use(id, &window);
            }
            self.sync_foreign_toplevels();
            self.sync_shell_wm_state();
            self.mark_dirty();
        }
    }

    /// The window was asked for another size and stays unseen until it comes. A program that does
    /// not draw again (fixed size, stuck at the start) is shown as it is after `ANSWER_TIME`.
    fn wm_waits_for_size(&mut self, id: u64) {
        let Some(w) = self.wm.window_by_id_mut(id) else { return };
        w.resizes_first = true;
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(ANSWER_TIME);
        let _ = self.handle.insert_source(timer, move |_, _, state| {
            let late = state.wm.window_by_id_mut(id).filter(|w| w.resizes_first && !w.placed && w.window.alive());
            let surface = late.and_then(|w| {
                w.resizes_first = false;
                w.window.wl_surface().map(|s| s.into_owned())
            });
            // Asked already: this time it is placed with the size it has.
            if let Some(s) = surface {
                state.wm_on_toplevel_commit(&s);
                state.mark_dirty();
            }
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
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
        self.wm_dots_grown();
        if geo.size.w > 4 && geo.size.h > 4 && !placed {
            // A picture whose program asks something is a window again.
            if let Some(root) = Some(self.wm.root_owner_of(id)).filter(|r| *r != id && self.wm_is_pip(*r)) {
                self.wm_pip_return(root);
            }
            // A dialog opens over the window it belongs to: on its workspace and its monitor,
            // wherever the pointer is.
            let workspace = self.wm_follow_owner_workspace(id).unwrap_or(workspace);
            let parent = self
                .wm
                .owner_of(id)
                .and_then(|o| self.wm.window_by_id(o))
                .filter(|p| !(p.minimized && p.window.0.x11_surface().is_some()))
                .map(|p| {
                    let loc = self.space.element_location(&p.window).unwrap_or(p.location);
                    (p.window.clone(), Rectangle::new(loc, p.window.geometry().size))
                });
            let named = self.x11_named_output(&window);
            let work_area = match (&parent, &named) {
                (None, Some(output)) => self.work_area_for_output(output),
                (parent, _) => self.work_area_for_window(parent.as_ref().map_or(&window, |(w, _)| w)),
            };
            // A place across two monitors, or away from its owner, is no place to keep.
            let place_named = named.is_some_and(|o| self.work_area_for_output(&o) == work_area);
            let parent_rect = parent.map(|(_, r)| r);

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

            // Tablet mode: it is asked for the whole screen, and shown when it has that size.
            let selfie = window.app_id_and_title().0 == pip::SELFIE_APP;
            let tablet = if installer_fullscreen || parent_rect.is_some() || selfie {
                None
            } else {
                // After the mode they stand like windows opened one after another.
                let taken: Vec<_> = self.tablet_mode.places_after().filter(|(w, _)| *w != id).map(|(_, at)| at).collect();
                let step = placement::free_cascade_step(work_area, geo.size, &taken);
                let natural = Rectangle::new(place_centered_cascade(work_area, geo.size, step), geo.size);
                self.tablet_opens(id, &window, work_area, natural)
            };
            if tablet == Some(true) {
                self.wm_waits_for_size(id);
                return;
            }
            let is_tiled = is_tiled && tablet.is_none();

            // A new floating window larger than the work area (apps with a fixed preferred
            // size on a small screen) is asked once to shrink to 92 % of it, and is placed when
            // the smaller buffer arrives.
            if !installer_fullscreen && tablet.is_none() && !is_tiled && parent_rect.is_none() && !selfie {
                let header_h = if window.is_ssd() { HEADER_BAR_HEIGHT } else { 0 };
                let frame = Size::<i32, Logical>::from((geo.size.w, geo.size.h + header_h));
                if let Some(target) = fit_frame_to_work_area(frame, work_area.size) {
                    // X11 programs too (Steam that remembered a window as large as another
                    // monitor), once, and only when they say they can be that small.
                    if let Some(xs) = window.0.x11_surface() {
                        let fits_min = xs.min_size().is_none_or(|m| m.w <= target.w && m.h <= target.h);
                        let fixed = xs.max_size().is_some_and(|m| m.w > 0 && m.h > 0 && m.w <= geo.size.w && m.h <= geo.size.h);
                        let first = window.user_data().get::<X11FitAsked>().is_none();
                        let fills = xs.is_fullscreen() || self.wm.window_by_id(window.id()).is_some_and(|w| w.fullscreen_on.is_some());
                        if first && fits_min && !fixed && !fills {
                            window.user_data().insert_if_missing(X11FitAsked::default);
                            crate::shell::x11::request_size(&window, client_size_for_frame(&window, target));
                            self.sync_x11_windows();
                            return;
                        }
                    }
                    #[allow(irrefutable_let_patterns)]
                    if let Some(tl) = window.0.toplevel() {
                        let client = client_size_for_frame(&window, target);
                        let already = tl.with_pending_state(|s| s.size == Some(client));
                        if !already {
                            tl.with_pending_state(|s| s.size = Some(client));
                            tl.send_pending_configure();
                            self.wm_waits_for_size(id);
                            return;
                        }
                    }
                }
            }

            // The film of a browser stays in sight, as it does on other systems.
            let program_picture = tablet.is_none() && !is_tiled && pip::is_program_picture(&window.app_id_and_title().1);
            if program_picture {
                self.wm_set_layer(id, WindowLayer::Above);
                self.wm_set_sticky(id, true);
            }
            let torn_off = if installer_fullscreen || tablet.is_some() { None } else { self.tab_drag_place(id) };
            let loc = if installer_fullscreen || tablet.is_some() {
                work_area.loc
            } else if let Some(at) = torn_off {
                at
            } else if is_tiled {
                self.wm
                    .window_by_id(id)
                    .map(|w| w.location)
                    .unwrap_or(work_area.loc)
            } else if let Some(asked) = x11_program_position(&window, work_area).filter(|_| place_named) {
                asked
            } else if is_centered_dialog_app(&window.app_id_and_title().0) {
                centered_in(work_area, geo.size)
            } else if program_picture {
                Point::from((work_area.loc.x + work_area.size.w - geo.size.w - 16, work_area.loc.y + work_area.size.h - geo.size.h - 16))
            } else if let Some(parent) = parent_rect {
                // Center dialogs / transient child windows over their parent window.
                let centered = Point::from((
                    parent.loc.x + (parent.size.w - geo.size.w) / 2,
                    parent.loc.y + (parent.size.h - geo.size.h) / 2,
                ));
                clamp_window_to_work_area(centered, geo.size, work_area)
            } else {
                // Centred; shifted down-right only while another window already sits there.
                let taken: Vec<Point<i32, Logical>> = self
                    .wm
                    .windows
                    .iter()
                    .filter(|w| w.id != id && w.workspace == workspace && w.placed && !w.minimized)
                    .map(|w| self.space.element_location(&w.window).unwrap_or(w.location))
                    .collect();
                place_centered_cascade(work_area, geo.size, placement::free_cascade_step(work_area, geo.size, &taken))
            };

            let now: Duration = self.clock.now().into();
            let animate = self.wm.animations_enabled() && !installer_fullscreen && torn_off.is_none();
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
            if selfie {
                self.wm_make_pip(id);
                let entry = self.wm.window_by_id_mut(id).filter(|_| animate);
                if let Some(entry) = entry {
                    entry.anim = Some(WindowAnim::open(now));
                }
                return;
            }
            if is_modal {
                self.wm_ensure_modal_stacking(id);
            }
            self.pin_meets(id);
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
        } else if placed && self.wm_is_pip(id) {
            let now: Duration = self.clock.now().into();
            if let Some(anim) = self.wm.window_by_id_mut(id).and_then(|w| w.anim.as_mut()) {
                anim.notify_buffer_size(now, geo.size);
            }
            let animate = self.wm.animations_enabled();
            self.wm_settle_pips(animate);
        } else if placed && geo.size.w > 0 && geo.size.h > 0 {
            let now: Duration = self.clock.now().into();
            if let Some(entry) = self.wm.window_by_id_mut(id) {
                if let Some(anim) = entry.anim.as_mut() {
                    anim.notify_buffer_size(now, geo.size);
                }
            }
            // Game dialogs change height with their content (account list, sign-in, sync):
            // keep them in the middle of the screen.
            if !is_tiled && is_centered_dialog_app(&window.app_id_and_title().0) {
                let loc = centered_in(self.work_area_for_window(&window), geo.size);
                if self.wm.window_by_id(id).is_some_and(|w| w.location != loc) {
                    if let Some(entry) = self.wm.window_by_id_mut(id) {
                        entry.location = loc;
                    }
                    if workspace == self.wm.workspaces.active() {
                        self.space.map_element(window.clone(), loc, false);
                        self.sync_space_stack_order();
                    }
                    self.mark_dirty();
                }
            }
        }

        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
    }

    /// Mark or clear the `demands_attention` flag for a window (used by xdg-activation without token).
    pub fn wm_set_demands_attention(&mut self, id: u64, urgent: bool) {
        // The window being used already has the person's attention.
        if urgent && self.wm.active_window_id == Some(id) && !self.is_session_locked() {
            return;
        }
        if let Some(entry) = self.wm.window_by_id_mut(id) {
            if entry.demands_attention != urgent {
                entry.demands_attention = urgent;
                self.sync_shell_wm_state();
                self.mark_dirty();
            }
        }
    }

    /// Moves a dialog that is about to appear to the workspace of its owner and returns that
    /// workspace. Opened out of sight, it gives the keyboard back and asks for attention.
    fn wm_follow_owner_workspace(&mut self, id: u64) -> Option<u32> {
        let owner = self.wm.owner_of(id)?;
        let target = self.wm.window_by_id(owner)?.workspace;
        let entry = self.wm.window_by_id_mut(id)?;
        if entry.workspace == target {
            return Some(target);
        }
        entry.workspace = target;
        entry.window.set_workspace(target);
        let window = entry.window.clone();
        if target != self.wm.workspaces.active() {
            self.space.unmap_elem(&window);
            if self.wm.active_window_id == Some(id) {
                self.wm_focus_top_on_active_workspace();
            }
            self.wm_set_demands_attention(id, true);
        }
        Some(target)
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
        self.wm
            .windows
            .iter()
            .rev()
            .filter(|w| w.is_modal && w.window.alive() && !w.minimized)
            .map(|w| w.id)
            .find(|w| self.wm.owner_of(*w) == Some(parent_id))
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
            .filter(|w| w.pip.is_none() && !self.wm.bubbles.has(w.id))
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
            if self.wm.window_by_id(id).is_some_and(|w| w.fullscreen_on.is_some()) {
                self.wm_fullscreen_to_output(id, old_output_geo, target_output);
                continue;
            }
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
        self.wm_settle_pips(false);
        self.bubbles_relayout();
        self.sync_space_stack_order();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Moves one window to another monitor (overview drag between screens): it keeps its
    /// place relative to the monitor, a maximized or snapped one fills the same zone there, and
    /// one larger than the new monitor's work area is asked to fit it.
    pub fn wm_move_window_to_output(&mut self, id: u64, target_output: &Output) {
        self.wm.sync_locations_from_space(&self.space);
        let Some(entry) = self.wm.window_by_id(id) else { return };
        let (window, workspace, minimized, snap_state, old_rect) =
            (entry.window.clone(), entry.workspace, entry.minimized, entry.snap_state, entry.frame_rect());
        if self.space.output_geometry(target_output).is_none() {
            return;
        }
        let Some(old_output) = self.wm_fullscreen_output(id).or_else(|| self.output_of_rect(old_rect)) else { return };
        if old_output == *target_output {
            return;
        }
        if self.wm_is_pip(id) {
            self.wm_pip_to_output(id, target_output.name());
            return;
        }
        // Work area to work area: a panel on one of them must not shift the window with every move.
        let old_area = self.work_area_for_output(&old_output);
        let from = self.wm.window_by_id(id).map(|w| self.wm_window_transform(w));
        if self.wm.window_by_id(id).is_some_and(|w| w.fullscreen_on.is_some()) {
            self.wm_fullscreen_to_output(id, old_area, target_output);
            self.wm_glide_from(id, from, 0.0);
            return;
        }
        let target_work_area = self.work_area_for_output(target_output);
        let resize = |window: &WindowElement, frame: Size<i32, Logical>| {
            let client_size = client_size_for_frame(window, frame);
            crate::shell::x11::request_size(window, client_size);
            #[allow(irrefutable_let_patterns)]
            if let Some(toplevel) = window.0.toplevel() {
                toplevel.with_pending_state(|state| state.size = Some(client_size));
                if toplevel.is_initial_configure_sent() {
                    toplevel.send_pending_configure();
                }
            }
        };
        let new_loc = match snap_state {
            WindowSnapState::Maximized | WindowSnapState::Snapped(_) => {
                let zone = match snap_state {
                    WindowSnapState::Snapped(z) => z,
                    _ => SnapZone::Maximize,
                };
                let target_rect = snap_rect(zone, target_work_area);
                resize(&window, target_rect.size);
                if let Some(e) = self.wm.window_by_id_mut(id) {
                    if let Some(saved) = e.saved_floating_geo {
                        let loc = crate::display::relocate_window_rect(saved, old_area, target_work_area);
                        e.saved_floating_geo = Some(Rectangle::new(loc, saved.size));
                    }
                }
                target_rect.loc
            }
            WindowSnapState::Floating => {
                let mut rect = old_rect;
                if let Some(fit) = fit_frame_to_work_area(rect.size, target_work_area.size) {
                    resize(&window, fit);
                    rect.size = fit;
                }
                crate::display::relocate_window_rect(rect, old_area, target_work_area)
            }
        };
        if let Some(e) = self.wm.window_by_id_mut(id) {
            e.location = new_loc;
        }
        if workspace == self.wm.workspaces.active() && !minimized {
            self.space.map_element(window, new_loc, false);
        }
        self.sync_space_stack_order();
        self.wm_glide_from(id, from, if snap_state == WindowSnapState::Maximized { 0.0 } else { 1.0 });
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// A window that has just been given another place glides there from where it was seen.
    fn wm_glide_from(&mut self, id: u64, from: Option<WindowVisualTransform>, roundness: f64) {
        // The overview moves its cards itself.
        let shown = self.wm.animations_enabled() && !self.builtin_shell.is_overview_visible() && !self.is_session_locked();
        let now: Duration = self.clock.now().into();
        let active_ws = self.wm.workspaces.active();
        let Some(entry) = self.wm.window_by_id_mut(id) else { return };
        let target = entry.frame_rect();
        match from.filter(|f| shown && !entry.minimized && entry.workspace == active_ws && f.rect.size.w > 0.0 && target.size.w > 0) {
            Some(from) => start_geometry_animation(entry, now, from, target, roundness, target.size),
            None => entry.anim = None,
        }
        self.mark_dirty();
    }

    /// A fullscreen window goes over to `output` and fills it, with the size of that monitor.
    /// The place it returns to from fullscreen goes along.
    pub(crate) fn wm_fullscreen_to_output(&mut self, id: u64, old_area: Rectangle<i32, Logical>, output: &Output) {
        let Some(geo) = self.space.output_geometry(output) else { return };
        let Some(window) = self.wm.window_by_id(id).map(|w| w.window.clone()) else { return };
        let area = self.work_area_for_output(output);
        self.wm_set_fullscreen_on(id, Some(output));
        let active_ws = self.wm.workspaces.active();
        let Some(entry) = self.wm.window_by_id_mut(id) else { return };
        for place in [&mut entry.saved_fullscreen_geo, &mut entry.saved_floating_geo].into_iter().flatten() {
            place.loc = crate::display::relocate_window_rect(*place, old_area, area);
        }
        entry.location = geo.loc;
        entry.anim = None;
        if entry.workspace == active_ws && !entry.minimized {
            self.space.map_element(window.clone(), geo.loc, false);
        }
        crate::shell::x11::request_size(&window, geo.size);
        #[allow(irrefutable_let_patterns)]
        if let Some(toplevel) = window.0.toplevel() {
            let on = toplevel.wl_surface().client().and_then(|c| output.client_outputs(&c).next());
            toplevel.with_pending_state(|state| {
                state.size = Some(geo.size);
                state.fullscreen_output = on;
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }
        self.sync_x11_windows();
        self.sync_space_stack_order();
        self.sync_foreign_toplevels();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// The window in use goes to the next monitor, from the last one to the first.
    pub fn wm_move_to_next_output(&mut self, id: u64) {
        let Some(own) = self.wm.window_by_id(id).and_then(|w| {
            self.wm_fullscreen_output(id).or_else(|| self.output_of_rect(w.frame_rect()))
        }) else { return };
        let mut there: Vec<(i32, i32, Output)> = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o).map(|g| (g.loc.x, g.loc.y, o.clone())))
            .collect();
        there.sort_by_key(|(x, y, _)| (*x, *y));
        let Some(at) = there.iter().position(|(.., o)| *o == own) else { return };
        let next = there[(at + 1) % there.len()].2.clone();
        self.wm_move_window_to_output(id, &next);
    }

    /// Toggle "show desktop" on the active workspace: minimize all visible windows,
    /// or unminimize all windows if none are currently visible.
    pub fn wm_toggle_show_desktop(&mut self) {
        if self.pin_refuses() {
            return;
        }
        let active_ws = self.wm.workspaces.active();
        let visible_ids: Vec<u64> = self
            .wm
            .windows
            .iter()
            .filter(|w| w.workspace == active_ws && !w.minimized && w.window.alive())
            .map(|w| w.id)
            .collect();
        if !visible_ids.is_empty() {
            self.tablet_mode.all_away = true;
            for id in visible_ids {
                let _ = self.wm_minimize_window(id);
            }
            self.tablet_mode.all_away = false;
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
                if !w.window.alive() || w.pip.is_some() || self.wm.bubbles.has(w.id) {
                    return None;
                }
                let rect = w.frame_rect();
                let item = || RelayoutItem {
                    id: w.id,
                    snap_state: w.snap_state,
                    window: w.window.clone(),
                    workspace: w.workspace,
                    minimized: w.minimized,
                    rect,
                };
                // It follows its monitor wherever that goes, and no other one.
                if let Some(on) = w.fullscreen_on.as_deref() {
                    return (on == output.name()).then(item);
                }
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
                Some(item())
            })
            .collect();

        let active_ws = self.wm.workspaces.active();
        for item in to_update {
            // A fullscreen window covers the output, whatever the panels leave free: moved below
            // the top panel, a game under the open game bar got the pointer 34 pixels off.
            if self.wm.window_by_id(item.id).is_some_and(|w| w.fullscreen_on.is_some()) {
                let Some(target) = self.space.output_geometry(output) else { continue };
                crate::shell::x11::request_size(&item.window, target.size);
                #[allow(irrefutable_let_patterns)]
                if let Some(toplevel) = item.window.0.toplevel() {
                    toplevel.with_pending_state(|state| state.size = Some(target.size));
                    if toplevel.is_initial_configure_sent() {
                        toplevel.send_pending_configure();
                    }
                }
                if let Some(entry) = self.wm.window_by_id_mut(item.id) {
                    entry.location = target.loc;
                }
                if item.workspace == active_ws && !item.minimized {
                    self.space.map_element(item.window, target.loc, false);
                }
                continue;
            }
            match item.snap_state {
                WindowSnapState::Maximized | WindowSnapState::Snapped(_) => {
                    let target = match item.snap_state {
                        WindowSnapState::Maximized => {
                            snap_rect(SnapZone::Maximize, self.tablet_half(item.id, work_area).unwrap_or(work_area))
                        }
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
        self.wm_settle_pips(false);
        self.bubbles_relayout();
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
                .or_else(|| self.wm_output_of_window(&window))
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
            self.wm_place_fullscreen(&window, &output);
            if toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
        } else {
            let size = self
                .wm_unplace_fullscreen(&window)
                .filter(|(_, layout)| *layout)
                .map(|(r, _)| client_size_for_frame(&window, r.size));
            toplevel.with_pending_state(|state| {
                state.states.unset(xdg_toplevel::State::Fullscreen);
                state.size = size;
                state.fullscreen_output = None;
            });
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
        if !self.pin_lets(id) && self.pin_refuses() {
            return Ok(());
        }
        if self.wm.bubbles.has(id) && self.wm.bubbles.open != Some(id) {
            self.wm_bubble_open(id);
            return Ok(());
        }
        self.wm_pip_return(id);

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
            // The top window of that workspace is active for a moment on the way: it was not used.
            let used: Vec<u64> = self.wm.windows.iter().map(|w| w.used).collect();
            let ids: Vec<u64> = self.wm.windows.iter().map(|w| w.id).collect();
            let _ = self.wm_switch_workspace(workspace);
            for (id, used) in ids.into_iter().zip(used) {
                if let Some(w) = self.wm.window_by_id_mut(id) {
                    w.used = used;
                }
            }
        }

        if minimized {
            let _ = self.wm_unminimize_window(target_id);
            // Its modal dialog came back with it and takes the keyboard.
            if let Some(modal_id) = self.topmost_modal_child(target_id) {
                self.wm.raise_in_stack(target_id);
                return self.wm_focus_window(modal_id);
            }
        }

        let was_urgent = [id, target_id].into_iter().fold(false, |any, w| {
            self.wm
                .window_by_id_mut(w)
                .is_some_and(|e| std::mem::take(&mut e.demands_attention))
                || any
        });

        // Under other windows: it comes up with a short lift (not when it is already on top).
        if !minimized && self.wm.animations_enabled() && self.wm.lifts_on_raise(target_id) {
            let now: Duration = self.clock.now().into();
            if let Some(e) = self.wm.window_by_id_mut(target_id).filter(|e| e.anim.is_none()) {
                e.anim = Some(WindowAnim::raise(now));
            }
        }

        // The windows it belongs to come up with it, right below (Mutter raises the ancestor).
        for owner in self.wm.owners_of(target_id).into_iter().rev() {
            self.wm.raise_in_stack(owner);
        }
        self.tablet_front(target_id);
        for owner in self.wm.owners_of(target_id).into_iter().rev() {
            self.wm.raise_in_stack(owner);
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
        if was_urgent {
            self.sync_shell_wm_state();
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        Ok(())
    }

    /// After a window closed, the keyboard goes to the window it belonged to (a dialog's owner),
    /// else to the topmost one.
    pub(crate) fn wm_focus_after_close(&mut self, owner: Option<u64>) {
        let active_ws = self.wm.workspaces.active();
        let owner = owner.filter(|o| {
            self.wm
                .window_by_id(*o)
                .is_some_and(|w| !w.minimized && w.workspace == active_ws && w.window.alive())
        });
        match owner {
            Some(o) if !self.is_session_locked() => {
                let _ = self.wm_focus_window(o);
            }
            _ => self.wm_focus_top_on_active_workspace(),
        }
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
        let last = self.wm.uses;
        if let Some(w) = new_active.and_then(|id| self.wm.window_by_id_mut(id)).filter(|w| w.used != last) {
            w.used = last + 1;
            self.wm.uses = last + 1;
        }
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
            self.pin_follows(new_active);
            self.bubble_heeds_focus();
            self.take_pointer_from_holder();
            self.sync_foreign_toplevels();
            self.sync_shell_wm_state();
            if let Some(id) = new_active {
                self.notes_seen_in_window(id);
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
        self.wm_check_alive(id, true);
        // The closing animation needs a frame with the window; behind the lock screen there is none.
        if self.wm.animations_enabled() && !self.is_session_locked() {
            if let Some(entry) = self.wm.window_by_id_mut(id) {
                if !entry.minimized && entry.placed {
                    entry.needs_snapshot = true;
                    entry.snapshot_bake_rounded = false;
                    entry.pending_close_snapshot = true;
                    entry.close_after_snapshot = true;
                    self.mark_dirty();
                    self.close_without_frame(id);
                    return Ok(());
                }
            }
        }
        send_close_request(&window, id);
        self.mark_dirty();
        Ok(())
    }

    /// Nothing is drawn while the display is off: a window that waits for the frame of its closing
    /// animation stayed open until somebody moved the mouse. Without a frame it closes plainly.
    fn close_without_frame(&mut self, id: u64) {
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(Duration::from_millis(250));
        let _ = self.handle.insert_source(timer, move |_, _, state| {
            if let Some(entry) = state.wm.window_by_id_mut(id).filter(|w| w.close_after_snapshot) {
                entry.close_after_snapshot = false;
                entry.pending_close_snapshot = false;
                entry.needs_snapshot = false;
                send_close_request(&entry.window, id);
            }
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        });
    }

    /// Switch to workspace `target` (`1..=count`) with animated horizontal slide.
    pub fn wm_switch_workspace(&mut self, target: u32) -> Result<(), String> {
        let animate = self.wm.animations_enabled() && !self.builtin_shell.is_overview_open();
        self.wm_switch_workspace_internal(target, animate)
    }

    fn wm_switch_workspace_internal(&mut self, target: u32, animate: bool) -> Result<(), String> {
        if target != self.wm.workspaces.active() && self.pin_refuses() {
            return Ok(());
        }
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
        let along: Vec<u64> = self.wm.windows.iter().map(|w| w.id).filter(|id| self.wm.is_sticky(*id)).collect();
        for id in along {
            if let Some(w) = self.wm.window_by_id_mut(id) {
                w.workspace = new_ws;
                w.window.set_workspace(new_ws);
            }
        }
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

        // A dialog stays with its window: the whole family moves.
        let root = self.wm.root_owner_of(id);
        if root != id {
            self.wm_move_window_to_workspace(root, target_ws, false)?;
            if follow {
                let _ = self.wm_switch_workspace(target_ws);
                let _ = self.wm_focus_window(id);
            }
            return Ok(());
        }
        if target_ws != self.wm.workspaces.active() {
            self.wm_set_sticky(id, false);
        }
        self.wm_move_family_to_workspace(id, target_ws, follow)
    }

    fn wm_move_family_to_workspace(&mut self, id: u64, target_ws: u32, follow: bool) -> Result<(), String> {
        self.wm.sync_locations_from_space(&self.space);
        for dialog in self.wm.owned_by(id) {
            self.wm_move_family_to_workspace(dialog, target_ws, false)?;
        }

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
        self.wm_output_of_window(window)
            .or_else(|| self.space.outputs().next().cloned())
            .and_then(|o| self.space.output_geometry(&o))
            .unwrap_or_else(|| Rectangle::from_size((1280, 800).into()))
    }

    /// Maximize window `id` to the full work area with geometry crossfade animation.
    /// While a window is fullscreen, maximize/restore/snap only change what it returns to
    /// (Mutter: the fullscreen constraint wins). Returns true when handled that way.
    fn wm_retarget_fullscreen(&mut self, id: u64, to: WindowSnapState) -> bool {
        let Some(window) = self.wm.window_by_id(id).map(|w| w.window.clone()) else { return false };
        let fullscreen = self.wm.window_by_id(id).is_some_and(|w| w.fullscreen_on.is_some())
            || window.0.x11_surface().is_some_and(|x| x.is_fullscreen())
            || window.0.toplevel().is_some_and(|t| {
                t.with_pending_state(|s| s.states.contains(xdg_toplevel::State::Fullscreen))
            });
        if !fullscreen {
            return false;
        }
        if let Some(e) = self.wm.window_by_id_mut(id) {
            if e.snap_state == WindowSnapState::Floating && to != WindowSnapState::Floating {
                e.saved_floating_geo = e.saved_fullscreen_geo;
            }
            e.snap_state = to;
        }
        crate::shell::x11::set_x11_maximized(&window, to == WindowSnapState::Maximized);
        if let Some(toplevel) = window.0.toplevel() {
            toplevel.with_pending_state(|state| {
                if to == WindowSnapState::Maximized {
                    state.states.set(xdg_toplevel::State::Maximized);
                } else {
                    state.states.unset(xdg_toplevel::State::Maximized);
                }
            });
            if toplevel.is_initial_configure_sent() {
                toplevel.send_configure();
            }
        }
        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
        true
    }

    pub fn wm_maximize_window(&mut self, id: u64) -> Result<(), String> {
        if self.wm_keeps_its_size(id) {
            return Ok(());
        }
        self.wm_maximize_window_in(id, None)
    }

    /// A dialog, a splash, a game in a window: it has one size, so it neither fills the screen nor
    /// half of it. Asked to, it would stay as small in a corner (GTK even draws its shadow wrong
    /// after that). What the program asks for itself is done.
    pub(crate) fn wm_keeps_its_size(&self, id: u64) -> bool {
        self.wm
            .window_by_id(id)
            .is_some_and(|w| w.snap_state == WindowSnapState::Floating && w.fullscreen_on.is_none() && w.window.fixed_size())
    }

    pub(crate) fn wm_maximize_window_in(
        &mut self,
        id: u64,
        work_area: Option<Rectangle<i32, Logical>>,
    ) -> Result<(), String> {
        self.wm_pip_return(id);
        if self.wm_retarget_fullscreen(id, WindowSnapState::Maximized) {
            return Ok(());
        }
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

        if snap_state == WindowSnapState::Maximized
            && self.tablet_mode.bar_change(id).is_none()
            && self.tablet_mode.refit != Some(id)
        {
            return Ok(());
        }

        let work_area = work_area.unwrap_or_else(|| self.work_area_for_window(&window));
        let target_rect = snap_rect(SnapZone::Maximize, work_area);
        let bar = self.tablet_mode.bar_change(id);
        let client_size = Size::from((
            target_rect.size.w.max(1),
            (target_rect.size.h - crate::tablet_mode::bar_height_after(&window, bar)).max(1),
        ));
        let animate = self.wm.animations_enabled();
        let now: Duration = self.clock.now().into();

        crate::shell::x11::request_size(&window, client_size);
        crate::shell::x11::set_x11_maximized(&window, true);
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
                // One that opens maximized had no place yet: later it goes to the middle.
                let place = if entry.placed { current_rect.loc } else { place_centered_cascade(work_area, current_rect.size, 0) };
                entry.saved_floating_geo = Some(Rectangle::new(place, current_rect.size));
            }
            entry.snap_state = WindowSnapState::Maximized;
            entry.location = target_rect.loc;
            entry.placed = true;
            if animate && !minimized && current_rect.size.w > 0 && current_rect.size.h > 0 {
                start_geometry_animation(entry, now, current_vis, target_rect, 0.0, current_rect.size);
            } else {
                entry.anim = None;
            }
            entry.set_bar(bar);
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
        self.wm_pip_return(id);
        // In tablet mode windows fill the screen.
        if self.tablet_mode.holds(id) {
            return Ok(());
        }
        if self.wm.window_by_id(id).is_some_and(|w| w.snap_state != WindowSnapState::Floating)
            && self.wm_retarget_fullscreen(id, WindowSnapState::Floating)
        {
            return Ok(());
        }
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
        let bar = self.tablet_mode.bar_change(id);
        let client_size = Size::from((
            target_rect.size.w.max(1),
            (target_rect.size.h - crate::tablet_mode::bar_height_after(&window, bar)).max(1),
        ));
        let animate = self.wm.animations_enabled();
        let now: Duration = self.clock.now().into();

        crate::shell::x11::request_size(&window, client_size);
        crate::shell::x11::set_x11_maximized(&window, false);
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
            entry.set_bar(bar);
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
        self.wm_snap_window_in(id, zone, None)
    }

    /// Snaps within `work_area`: a window dropped at a screen edge goes to the monitor whose edge
    /// it was (where the preview was shown), even if most of it is still on another one.
    pub fn wm_snap_window_in(
        &mut self,
        id: u64,
        zone: SnapZone,
        work_area: Option<Rectangle<i32, Logical>>,
    ) -> Result<(), String> {
        if self.wm_keeps_its_size(id) {
            return Ok(());
        }
        if zone == SnapZone::Maximize {
            return self.wm_maximize_window_in(id, work_area);
        }
        self.wm_pip_return(id);
        // In tablet mode a half is shared with another program.
        if self.tablet_mode.holds(id) {
            match zone {
                SnapZone::Left => self.tablet_split(id, true),
                SnapZone::Right => self.tablet_split(id, false),
                _ => {}
            }
            return Ok(());
        }
        if self.wm_retarget_fullscreen(id, WindowSnapState::Snapped(zone)) {
            return Ok(());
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

        let work_area = work_area.unwrap_or_else(|| self.work_area_for_window(&window));
        let target_rect = snap_rect(zone, work_area);
        let bar = self.tablet_mode.bar_change(id);
        let client_size = Size::from((
            target_rect.size.w.max(1),
            (target_rect.size.h - crate::tablet_mode::bar_height_after(&window, bar)).max(1),
        ));
        let animate = self.wm.animations_enabled();
        let now: Duration = self.clock.now().into();

        crate::shell::x11::request_size(&window, client_size);
        crate::shell::x11::set_x11_maximized(&window, false);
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
                // One that opens maximized had no place yet: later it goes to the middle.
                let place = if entry.placed { current_rect.loc } else { place_centered_cascade(work_area, current_rect.size, 0) };
                entry.saved_floating_geo = Some(Rectangle::new(place, current_rect.size));
            }
            entry.snap_state = WindowSnapState::Snapped(zone);
            entry.location = target_rect.loc;
            entry.placed = true;
            if animate && !minimized && current_rect.size.w > 0 && current_rect.size.h > 0 {
                start_geometry_animation(entry, now, current_vis, target_rect, 1.0, current_rect.size);
            } else {
                entry.anim = None;
            }
            entry.set_bar(bar);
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
        crate::shell::x11::set_x11_maximized(&window, false);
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

    /// Keeps a window above or below the others, or puts it back among them.
    pub fn wm_set_layer(&mut self, id: u64, layer: WindowLayer) {
        use smithay::xwayland::xwm::WmStateHint;
        let Some(entry) = self.wm.window_by_id_mut(id).filter(|w| w.layer != layer) else { return };
        entry.layer = layer;
        if let Some(xs) = entry.window.0.x11_surface() {
            let _ = xs.set_state_hint(WmStateHint::Above, layer == WindowLayer::Above);
            let _ = xs.set_state_hint(WmStateHint::Below, layer == WindowLayer::Below);
        }
        self.wm.raise_in_stack(id);
        // One of the ordinary windows again, but not the one in use (a game that left its
        // fullscreen mode when the user went to another window): it stays below that one.
        if let Some(active) = self.wm.active_window_id.filter(|a| layer == WindowLayer::Normal && self.wm.root_owner_of(*a) != self.wm.root_owner_of(id)) {
            for w in self.wm.owners_of(active).into_iter().rev().chain([active]) {
                self.wm.raise_in_stack(w);
            }
        }
        self.sync_space_stack_order();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// Shows a window on every workspace, or only on this one again.
    pub fn wm_set_sticky(&mut self, id: u64, sticky: bool) {
        let root = self.wm.root_owner_of(id);
        let Some(entry) = self.wm.window_by_id_mut(root).filter(|w| w.sticky != sticky) else { return };
        entry.sticky = sticky;
        if let Some(xs) = entry.window.0.x11_surface() {
            let _ = xs.set_state_hint(smithay::xwayland::xwm::WmStateHint::Sticky, sticky);
        }
        let active = self.wm.workspaces.active();
        if sticky && self.wm.window_by_id(root).is_some_and(|w| w.workspace != active) {
            let _ = self.wm_move_window_to_workspace(root, active, false);
        }
        self.mark_dirty();
    }

    /// The program asks to minimize its window: a click on its own button, or a fullscreen game
    /// that goes away by itself when the user is in another window.
    pub(crate) fn wm_minimize_for_program(&mut self, id: u64) {
        let left = self.wm.active_window_id != Some(id) || self.builtin_shell.is_switcher_open();
        let _ = self.wm_minimize_window(id);
        if let Some(w) = self.wm.window_by_id_mut(id) {
            w.minimized_itself = left && w.minimized;
        }
    }

    /// Minimize window `id` into its dock icon (Genie or Scale style) and transfer focus.
    pub fn wm_minimize_window(&mut self, id: u64) -> Result<(), String> {
        // A modal dialog cannot leave the window it blocks: they go together.
        if self.wm.window_by_id(id).is_some_and(|w| w.is_modal) {
            if let Some(owner) = self.wm.owner_of(id) {
                return self.wm_minimize_window(owner);
            }
        }
        self.wm_minimize_one(id)?;
        if !self.tablet_mode.all_away {
            self.tablet_split_without(id);
        }
        Ok(())
    }

    fn wm_minimize_one(&mut self, id: u64) -> Result<(), String> {
        if self.pinned.window() == Some(id) && self.pin_refuses() {
            return Ok(());
        }
        for dialog in self.wm.owned_by(id) {
            if self.wm.window_by_id(dialog).is_some_and(|w| !w.minimized) {
                self.wm_minimize_one(dialog)?;
                if let Some(entry) = self.wm.window_by_id_mut(dialog) {
                    entry.minimized_with_owner = true;
                }
            }
        }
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
        if self.wm.bubbles.open == Some(id) {
            self.wm_bubble_close();
            return Ok(());
        }

        let (app_id, _) = window.app_id_and_title();
        let output_geo = self.output_geometry_for_window(&window);
        let (icon_rect, dock_edge) = self.dock_icon_rect_for_window(id, &app_id, output_geo);
        let now: Duration = self.clock.now().into();
        let animate = self.wm.animations_enabled();
        let style = self.wm.settings.appearance.minimize_style;

        self.space.unmap_elem(&window);
        // X11 programs (Wine) must learn they are iconic: they stop drawing and wait for
        // WM_STATE, and a window left mapped in Normal state stops responding.
        if let Some(xs) = window.0.x11_surface() {
            self.x11_set_iconic(xs, true);
        }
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
        self.sync_space_stack_order();
        self.sync_idle_inhibitors();
        self.sync_foreign_toplevels();
        self.sync_shell_wm_state();
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        Ok(())
    }

    /// Restore a minimized window `id` out of its dock icon (reverse Genie or Scale).
    pub fn wm_unminimize_window(&mut self, id: u64) -> Result<(), String> {
        if self.wm.bubbles.has(id) && self.wm.bubbles.open != Some(id) {
            self.wm_bubble_open(id);
            return Ok(());
        }
        // A dialog that went down with its window brings the window back, and the window its
        // dialogs.
        let with_owner = self
            .wm
            .window_by_id_mut(id)
            .is_some_and(|e| {
                e.minimized_itself = false;
                std::mem::take(&mut e.minimized_with_owner)
            });
        if with_owner {
            if let Some(owner) = self.wm.owner_of(id) {
                self.wm_unminimize_window(owner)?;
            }
        }
        self.wm_unminimize_one(id)?;
        for dialog in self.wm.owned_by(id) {
            if self.wm.window_by_id(dialog).is_some_and(|w| w.minimized_with_owner) {
                self.wm_unminimize_window(dialog)?;
            }
        }
        Ok(())
    }

    fn wm_unminimize_one(&mut self, id: u64) -> Result<(), String> {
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
        if let Some(xs) = window.0.x11_surface() {
            self.x11_set_iconic(xs, false);
        }

        let (app_id, _) = window.app_id_and_title();
        let output_geo = self.output_geometry_for_window(&window);
        let (mut icon_rect, dock_edge) = self.dock_icon_rect_for_window(id, &app_id, output_geo);
        let now: Duration = self.clock.now().into();
        let animate = self.wm.animations_enabled();
        let mut style = self.wm.settings.appearance.minimize_style;
        let from_desktop = self.wm.opens_from.take();
        if let Some(r) = from_desktop {
            // The funnel only reaches the edge of the screen.
            (icon_rect, style) = (r, favor_config::MinimizeStyle::Scale);
        }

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
            if animate && from_desktop.is_none() {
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
        let mut closed_owner = None;

        for idx in dead_indices.into_iter().rev() {
            let entry = self.wm.windows.remove(idx);
            let mut vis = self.wm_window_transform(&entry);
            // Closed from the overview: it leaves from its card, not from the desktop.
            if self.builtin_shell.is_overview_visible() && !entry.minimized {
                let primary = self.shell_primary_output_name();
                let card = self.builtin_shell.overview_side_rect(entry.id).or_else(|| {
                    let r = self.builtin_shell.overview_window_rect(entry.id)?;
                    let o = self.space.outputs().find(|o| primary.as_deref() == Some(o.name().as_str()))?;
                    let g = self.space.output_geometry(o)?;
                    Some(Rectangle::new(
                        Point::from((g.loc.x as f64 + f64::from(r.x), g.loc.y as f64 + f64::from(r.y))),
                        Size::from((f64::from(r.w).max(1.0), f64::from(r.h).max(1.0))),
                    ))
                });
                if let Some(card) = card {
                    vis.rect = card;
                    // A card swiped away is gone already.
                    vis.alpha = self.builtin_shell.overview_card_alpha(entry.id);
                }
            }
            self.space.unmap_elem(&entry.window);

            if self.wm.active_window_id == Some(entry.id) {
                active_was_closed = true;
                closed_owner = entry.owner;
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

        self.wm_forget_alive_checks();
        self.tablet_split_check();
        self.bubbles_settle();
        if active_was_closed {
            self.wm.active_window_id = None;
            self.wm_focus_after_close(closed_owner);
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
        self.wm_resize_edge_near(pos, 0)
    }

    /// The same with `slack` more pixels outside the frame: a finger is thicker than a pointer.
    pub fn wm_resize_edge_near(&self, pos: Point<f64, Logical>, slack: i32) -> Option<(WindowElement, u64, crate::shell::ResizeEdge)> {
        let output = self.space.outputs().find(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|geometry| geometry.contains(pos.to_i32_round()))
        })?;
        let output_geo = self.space.output_geometry(output)?;

        // Do not intercept resize edges behind an active fullscreen window or Overlay/Top layer surface.
        let full = self.active_fullscreen_on_output(output).map(|w| self.wm.layer_of(w.id()));
        let layers = layer_map_for_output(output);
        if crate::osk::layer_under(&layers, WlrLayer::Overlay, pos - output_geo.loc.to_f64())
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

        // The dock, the bar and the cards of the shell lie over the windows: a window under them is
        // not pulled through them. In front of a fullscreen one they are not there.
        if full.is_none() && self.shell_layer_under(output, output_geo, pos).is_some() {
            return None;
        }

        // X11 menus and other override-redirect windows are above every window.
        if self.wm.x11_overrides.iter().any(|xs| xs.wl_surface().is_some() && xs.geometry().to_f64().contains(pos)) {
            return None;
        }
        let fullscreen: Vec<u64> = self.wm.windows.iter().filter(|w| w.fullscreen_on.is_some()).map(|w| w.id).collect();

        let active_ws = self.wm.workspaces.active();
        let slide_dx = self.wm.workspaces.active_slide_dx(output_geo.size.w as f64);

        // Top to bottom: every window covers the ones under it, the ones without edges too.
        let stack = self.wm.windows.iter().rev().filter_map(|entry| {
            if entry.workspace != active_ws || entry.minimized || !entry.window.alive() {
                return None;
            }
            if full.is_some_and(|l| self.wm.layer_of(entry.id) <= l) {
                return None;
            }
            if entry.not_ready() {
                return None;
            }
            let geo = entry.window.geometry();
            if geo.size.w <= 0 || geo.size.h <= 0 {
                return None;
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
            let fills_monitor = self.output_of_rect(frame_rect).and_then(|o| self.space.output_geometry(&o)).is_some_and(|g| covers(frame_rect, g));
            // One that fills its monitor, a picture in a corner and one of one size have none.
            let band = edge_band(
                entry.pip.is_some()
                    || entry.snap_state == WindowSnapState::Maximized
                    || fullscreen.contains(&entry.id)
                    || fills_monitor
                    || entry.window.fixed_size(),
                entry.window.is_ssd(),
            )
            .map(|(outside, inside)| (outside + slack, inside));
            Some((entry, frame_rect, band))
        });
        let (entry, edges) = resize_edge_in_stack(pos, stack)?;
        Some((entry.window.clone(), entry.id, edges))
    }
}

/// The window whose resize edge is under `pos`, in a stack listed from the top: (window, frame,
/// resize band outside and inside the frame, `None` for a window without edges). A window covers
/// the pointer for every window under it, with edges or not.
/// Whether `frame` covers all of the monitor `output`.
pub(crate) fn covers(frame: Rectangle<i32, Logical>, output: Rectangle<i32, Logical>) -> bool {
    frame.loc.x <= output.loc.x
        && frame.loc.y <= output.loc.y
        && frame.loc.x + frame.size.w >= output.loc.x + output.size.w
        && frame.loc.y + frame.size.h >= output.loc.y + output.size.h
}

/// Resize band of a window: (outside, inside) in pixels. SSD windows get 4 + 4 px, CSD ones 8 px
/// outside only, so their own widgets are never covered. A window filling its monitor (maximized,
/// fullscreen, a game's borderless window) has none: its band would lie on the next monitor.
pub(crate) fn edge_band(none: bool, ssd: bool) -> Option<(i32, i32)> {
    if none {
        None
    } else if ssd {
        Some((RESIZE_BORDER_PX / 2, RESIZE_BORDER_PX / 2))
    } else {
        Some((RESIZE_BORDER_PX, 0))
    }
}

pub(crate) fn resize_edge_in_stack<T>(
    pos: Point<f64, Logical>,
    stack: impl Iterator<Item = (T, Rectangle<i32, Logical>, Option<(i32, i32)>)>,
) -> Option<(T, crate::shell::ResizeEdge)> {
    for (item, frame, band) in stack {
        if let Some((outer, inner)) = band {
            let edges = detect_resize_edge(pos, frame, outer, inner);
            if !edges.is_empty() {
                return Some((item, edges));
            }
        }
        if frame.to_f64().contains(pos) {
            return None;
        }
    }
    None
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
        // A phone held upright.
        let phone = Size::from((432, 900));
        assert_eq!(fit_frame_to_work_area(Size::from((760, 850)), phone), Some(Size::from((397, 828))));
        assert_eq!(fit_frame_to_work_area(Size::from((760, 500)), phone), Some(Size::from((397, 500))));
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

/// Borderless dialogs shown over a game (who is playing, cloud saves): always in the middle of
/// the screen, never cascaded.
/// Where a Windows program put its new window itself: setup windows and message boxes centred
/// on the screen, dialogs centred over their owner. Wine puts a window the program left to the
/// system at the top-left corner of the work area; the shell places such a window itself.
fn x11_program_position(window: &WindowElement, work_area: Rectangle<i32, Logical>) -> Option<Point<i32, Logical>> {
    let asked = window.0.x11_surface()?.geometry().loc;
    let near = |p: Point<i32, Logical>| (asked.x - p.x).abs() <= 1 && (asked.y - p.y).abs() <= 1;
    if near(Point::from((0, 0))) || near(work_area.loc) {
        return None;
    }
    let header_h = if window.is_ssd() { HEADER_BAR_HEIGHT } else { 0 };
    let size = window.geometry().size;
    let frame = Size::from((size.w, size.h + header_h));
    Some(clamp_window_to_work_area(Point::from((asked.x, asked.y - header_h)), frame, work_area))
}

/// Index of the monitor with the largest part of `rect`, else of the one nearest to its centre.
fn largest_part(
    rect: Rectangle<i32, Logical>,
    monitors: impl Iterator<Item = Rectangle<i32, Logical>> + Clone,
) -> Option<usize> {
    let rect = Rectangle::new(rect.loc, Size::from((rect.size.w.max(1), rect.size.h.max(1))));
    let mut best: Option<(usize, i64)> = None;
    for (i, m) in monitors.clone().enumerate() {
        let area = m.intersection(rect).map_or(0, |r| i64::from(r.size.w) * i64::from(r.size.h));
        if area > 0 && best.is_none_or(|(_, a)| area > a) {
            best = Some((i, area));
        }
    }
    best.map(|(i, _)| i).or_else(|| {
        let (cx, cy) = (rect.loc.x + rect.size.w / 2, rect.loc.y + rect.size.h / 2);
        monitors
            .enumerate()
            .min_by_key(|(_, m)| {
                let dx = i64::from(cx - cx.clamp(m.loc.x, m.loc.x + m.size.w));
                let dy = i64::from(cy - cy.clamp(m.loc.y, m.loc.y + m.size.h));
                dx * dx + dy * dy
            })
            .map(|(i, _)| i)
    })
}

fn is_centered_dialog_app(app_id: &str) -> bool {
    app_id == "favor-gamesync"
}

fn centered_in(work_area: Rectangle<i32, Logical>, size: Size<i32, Logical>) -> Point<i32, Logical> {
    Point::from((
        work_area.loc.x + (work_area.size.w - size.w).max(0) / 2,
        work_area.loc.y + (work_area.size.h - size.h).max(0) / 2,
    ))
}

/// An X11 window of one pixel (without the title bar we give it).
fn is_dot(window: &WindowElement) -> bool {
    window.0.x11_surface().map(|x| x.geometry().size).is_some_and(|s| s.w <= 4 && s.h <= 4)
}

/// A rectangle `part` of `area`'s width and height, centred in it.
fn centred_part(area: Rectangle<i32, Logical>, part: f64) -> Rectangle<i32, Logical> {
    let w = (area.size.w as f64 * part).round() as i32;
    let h = (area.size.h as f64 * part).round() as i32;
    Rectangle::new(
        (area.loc.x + (area.size.w - w) / 2, area.loc.y + (area.size.h - h) / 2).into(),
        (w, h).into(),
    )
}
