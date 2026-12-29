//! The dock of every monitor that is not the main one (Settings → Dock → On every monitor): the
//! same programs in the same style, and of the status area the player and the clock. Its menus
//! open on its monitor; the panels of the shell stay on the main one.

use super::*;

pub(super) struct SideDock {
    output: String,
    geo: Rectangle<i32, Logical>,
    dock: DockLayer,
    backing: LayerBacking,
    /// 0 = in its place, 1 = behind the edge.
    hide: Spring1D,
    last_tick: Option<Duration>,
    hidden: bool,
    /// Not wanted any more: it goes behind the edge, then is gone.
    leaving: bool,
    near_edge: bool,
}

impl SideDock {
    fn gone(&self) -> bool {
        self.hidden && self.hide.value() >= 0.995
    }

    fn slide(&self) -> Point<i32, Logical> {
        slide_of(&self.dock, self.hide.value())
    }

    /// Where `r` of the dock is on all monitors now.
    fn global(&self, r: RectF) -> Rectangle<f64, Logical> {
        let at = (self.geo.loc + self.slide()).to_f64();
        Rectangle::new(
            Point::from((at.x + f64::from(r.x), at.y + f64::from(r.y))),
            Size::from((f64::from(r.w).max(1.0), f64::from(r.h).max(1.0))),
        )
    }

    fn take_settings(&mut self, settings: &favor_config::Settings, windows: &[WindowSummary], now: Duration) {
        self.dock.apply_settings(settings);
        self.dock.sync_windows(windows, now);
        self.backing.set_logical_rect(dock_logical_rect(&self.dock));
    }
}

/// What the click on an icon of a side dock needs to know of it.
pub(super) struct SideDockSpot {
    pub geo: Rectangle<i32, Logical>,
    pub slide: Point<i32, Logical>,
}

impl BuiltinShell {
    /// Whether a monitor that is not the main one has a dock with these settings.
    fn has_side_dock(&self, settings: &favor_config::Settings) -> bool {
        settings.dock.other_monitors && self.enabled && !self.installer_mode
    }

    /// Makes and draws the dock of `params.output`, which is not the main monitor.
    pub(super) fn prepare_side_dock<R: FavorRenderer>(&mut self, params: &ShellRenderParams<'_>, renderer: &mut R) -> bool
    where
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let name = params.output.name();
        // The first theme and the clock come with the main monitor.
        if self.installer_mode || self.top_bar.is_none() {
            self.side_docks.retain(|d| d.output != name);
            return false;
        }
        let (w, h) = (params.output_geo.size.w.max(1) as u32, params.output_geo.size.h.max(1) as u32);
        let scale = params.output.current_scale().fractional_scale() as f32;
        self.side_docks.retain(|d| d.output != name || d.backing.matches_gles_context(renderer.as_gles_renderer_mut()));
        let mut made = false;
        if !self.side_docks.iter().any(|d| d.output == name) {
            if !self.has_side_dock(params.settings) {
                return false;
            }
            let settings = params.settings.as_shown();
            let Some((mut dock, backing)) = new_dock(w, h, scale, params.favor_root, &settings, renderer) else { return false };
            info!(output = %name, width = w, height = h, scale, "Dock on another monitor");
            dock.set_aside(&settings);
            dock.set_status_area(true);
            dock.set_player(self.player.as_ref());
            dock.set_note_counts(self.notify_history.unread_by_program());
            if let Some(main) = self.dock.as_ref() {
                dock.set_badges(main.badges().clone());
            }
            // It comes up from behind the edge.
            let mut hide = Spring1D::settled(1.0, SpringParams::ui());
            hide.set_target(0.0, settings.appearance.animations);
            self.side_docks.push(SideDock {
                output: name.clone(),
                geo: params.output_geo,
                dock,
                backing,
                hide,
                last_tick: None,
                hidden: false,
                leaving: false,
                near_edge: false,
            });
            // The colours as they are now, which may be on their way to others.
            self.theme_side_docks = true;
            made = true;
        }
        if std::mem::take(&mut self.theme_side_docks) {
            let theme = self.theme_now();
            for d in &mut self.side_docks {
                d.dock.apply_theme(theme);
            }
        }
        let (Some(side), Some(bar)) = (self.side_docks.iter_mut().find(|d| d.output == name), self.top_bar.as_ref()) else {
            return made;
        };
        side.geo = params.output_geo;
        let resized = side.dock.resize_output(w, h, scale);
        side.dock.sync_windows(params.windows, params.now);
        update_timers_and_animations();
        side.dock.sync_status(bar, Vec::new());
        side.backing.set_logical_rect(dock_logical_rect(&side.dock));
        render_layer_backing(&mut side.dock, &mut side.backing, renderer, resized, "SideDock");
        made
    }

    fn side_dock_on(&self, output: &Output) -> Option<&SideDock> {
        if self.installer_mode || self.is_locked() {
            return None;
        }
        let name = output.name();
        self.side_docks.iter().find(|d| d.output == name && !d.gone())
    }

    pub(super) fn render_side_dock<R>(&self, output: &Output, renderer: &mut R) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let d = self.side_dock_on(output)?;
        let scale = Scale::from(output.current_scale().fractional_scale());
        d.backing.render_element_transformed(renderer, scale, d.slide(), 1.0, 1.0)
    }

    /// Its glass, for the frost under it.
    pub(super) fn side_dock_glass(&self, output: &Output) -> Option<Rectangle<f64, Logical>> {
        let d = self.side_dock_on(output)?;
        let (r, slide) = (d.dock.glass_rect(), d.slide());
        Some(Rectangle::new(
            Point::from((f64::from(r.x) + f64::from(slide.x), f64::from(r.y) + f64::from(slide.y))),
            Size::from((f64::from(r.w), f64::from(r.h))),
        ))
    }

    /// The dock under the pointer on a monitor that is not the main one, and its origin.
    pub(super) fn side_dock_under(&self, output: &Output, pos: Point<f64, Logical>) -> Option<(ShellLayerId, Point<f64, Logical>)> {
        if self.is_power_menu_open() {
            return None;
        }
        let shown = self.side_dock_on(output)?;
        let index = self.side_docks.iter().position(|d| std::ptr::eq(d, shown))?;
        shown
            .global(shown.dock.hit_rect())
            .contains(pos)
            .then(|| (ShellLayerId::SideDock(index as u8), shown.global(shown.dock.window_rect()).loc))
    }

    pub(super) fn side_dock(&self, index: u8) -> Option<&DockLayer> {
        self.side_docks.get(usize::from(index)).map(|d| &d.dock)
    }

    pub(super) fn side_dock_mut(&mut self, index: u8) -> Option<&mut DockLayer> {
        self.side_docks.get_mut(usize::from(index)).map(|d| &mut d.dock)
    }

    pub(super) fn side_dock_spot(&self, index: u8) -> Option<SideDockSpot> {
        self.side_docks.get(usize::from(index)).map(|d| SideDockSpot { geo: d.geo, slide: d.slide() })
    }

    /// The docks of all monitors, the main one's first.
    pub(crate) fn all_docks_mut(&mut self) -> impl Iterator<Item = &mut DockLayer> {
        self.dock.iter_mut().chain(self.side_docks.iter_mut().map(|d| &mut d.dock))
    }

    pub(super) fn side_dock_layers(&self) -> impl Iterator<Item = &DockLayer> {
        self.side_docks.iter().map(|d| &d.dock)
    }

    /// Icon of a window on the dock of the monitor `geo`, when that monitor has one.
    pub(super) fn side_dock_icon(&self, geo: Rectangle<i32, Logical>, window: u64, app_id: &str) -> Option<(Rectangle<f64, Logical>, DockPosition)> {
        let d = self.side_docks.iter().find(|d| d.geo == geo)?;
        Some((d.global(d.dock.icon_rect_for_window(window, app_id)?), d.dock.position()))
    }

    /// Middle of a program's icon on a side dock.
    pub(super) fn side_dock_icon_center(&self, index: u8, app_id: &str) -> Option<Point<f64, Logical>> {
        let d = self.side_docks.get(usize::from(index))?;
        let r = d.global(d.dock.icon_rect_for_app(app_id)?);
        Some(r.loc + Point::from((r.size.w / 2.0, r.size.h / 2.0)))
    }

    /// Something moves on them: they are drawn on.
    pub(super) fn side_docks_move(&self) -> bool {
        self.side_docks.iter().any(|d| !d.hide.is_settled() || d.dock.has_active_animations())
    }

    pub(super) fn tick_side_docks(&mut self, now: Duration) -> bool {
        let mut moved = false;
        for d in &mut self.side_docks {
            if d.hide.is_settled() {
                d.last_tick = None;
            } else {
                let dt = d.last_tick.map_or(Duration::from_millis(16), |t| now.saturating_sub(t));
                d.last_tick = Some(now);
                moved |= d.hide.advance(dt);
            }
            moved |= d.dock.tick_bounce(now);
        }
        self.side_docks.retain(|d| !(d.leaving && d.gone()));
        moved
    }

    /// New settings: the docks change, or go when they are not wanted any more.
    pub(super) fn side_docks_take_settings(&mut self, settings: &favor_config::Settings, windows: &[WindowSummary], now: Duration) {
        let wanted = self.has_side_dock(settings);
        for d in &mut self.side_docks {
            d.take_settings(settings, windows, now);
            d.leaving = !wanted;
            if d.leaving {
                d.hidden = true;
                d.hide.set_target(1.0, settings.appearance.animations);
            }
        }
        self.side_docks.retain(|d| !(d.leaving && d.gone()));
    }

    /// Monitors that were unplugged, or show another's picture, have no dock.
    pub(super) fn side_docks_of(&mut self, screens: &[(String, Rectangle<i32, Logical>)], main: Option<&str>) {
        self.side_docks.retain(|d| main != Some(d.output.as_str()) && screens.iter().any(|(n, _)| *n == d.output));
    }
}

/// A dock layer and what it is drawn into: on the graphics card, else in memory.
fn new_dock<R: FavorRenderer>(
    w: u32,
    h: u32,
    scale: f32,
    root: &Path,
    settings: &favor_config::Settings,
    renderer: &mut R,
) -> Option<(DockLayer, LayerBacking)> {
    if let Some(gles) = renderer.as_gles_renderer_mut() {
        let context = gles.context_id();
        let egl = gles.egl_context();
        let made = DockLayer::new_gl(egl.display(), egl, w, h, scale, root, settings);
        // SAFETY: back to Smithay's EGL context on the main thread after Slint init.
        let _ = unsafe { egl.make_current() };
        match made {
            Ok(dock) => {
                let rect = dock_logical_rect(&dock);
                return Some((dock, LayerBacking::new_gles(context, rect)));
            }
            Err(e) => warn!("dock on another monitor: {e}; drawn in memory"),
        }
    }
    let dock = DockLayer::new_software(w, h, scale, root, settings).map_err(|e| warn!("dock on another monitor: {e}")).ok()?;
    let backing = LayerBacking::new_software(dock.physical_size(), dock_logical_rect(&dock));
    Some((dock, backing))
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// The pointer went to an edge of another monitor, or away from it.
    pub(super) fn side_docks_pointer(&mut self, pos: Point<f64, Logical>) {
        let held = self.pointer.is_grabbed();
        let mut changed = false;
        for d in &mut self.builtin_shell.side_docks {
            let at = pos - d.geo.loc.to_f64();
            let near = d.geo.to_f64().contains(pos)
                && is_pointer_near_dock_edge((at.x as f32, at.y as f32), d.geo.size.w as f32, d.geo.size.h as f32, d.dock.position());
            changed |= near != d.near_edge || held;
            d.near_edge = near;
        }
        if changed {
            self.sync_side_docks_visibility();
        }
    }

    /// Smart and automatic hiding of each side dock by the windows of its own monitor.
    pub(super) fn sync_side_docks_visibility(&mut self) {
        if self.builtin_shell.side_docks.is_empty() {
            return;
        }
        let rects: Vec<Rectangle<i32, Logical>> = self.active_window_rects();
        let menu_at = (matches!(self.builtin_shell.active_menu, Some(ActiveContextMenu::Dock { .. } | ActiveContextMenu::DockOwn)) && self.builtin_shell.is_context_menu_open())
            .then(|| self.builtin_shell.menu_origin());
        let overview = self.builtin_shell.is_overview_open();
        let animate = self.wm.animations_enabled();
        let mut changed = false;
        for d in self.builtin_shell.side_docks.iter_mut().filter(|d| !d.leaving) {
            let here: Vec<RectF> = rects
                .iter()
                .map(|r| RectF::new((r.loc.x - d.geo.loc.x) as f32, (r.loc.y - d.geo.loc.y) as f32, r.size.w as f32, r.size.h as f32))
                .collect();
            let hidden = !overview
                && !d.dock.is_calling_attention()
                && should_dock_hide(
                    d.dock.visibility(),
                    d.dock.resting_rect(),
                    &here,
                    d.near_edge,
                    d.dock.pointer_inside(),
                    menu_at == Some(d.geo.loc),
                );
            if hidden != d.hidden {
                d.hidden = hidden;
                d.hide.set_target(if hidden { 1.0 } else { 0.0 }, animate);
                changed = true;
            }
        }
        if changed {
            self.mark_dirty();
        }
    }
}
