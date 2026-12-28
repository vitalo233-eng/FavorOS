use smithay::{
    desktop::{layer_map_for_output, LayerSurface, PopupKind, Space, WindowSurfaceType},
    output::Output,
    reexports::wayland_server::{
        protocol::{wl_output, wl_surface::WlSurface},
        DisplayHandle,
    },
    utils::{Logical, Point, Rectangle, Size, SERIAL_COUNTER as SCOUNTER},
    wayland::{
        compositor::with_states,
        seat::WaylandFocus,
        shell::{
            wlr_layer::{
                Anchor, ExclusiveZone, KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface,
                LayerSurfaceCachedState, LayerSurfaceData, WlrLayerShellHandler,
                WlrLayerShellState,
            },
            xdg::PopupSurface,
        },
    },
};
use tracing::warn;

use crate::{
    protocols::security::{filter_for, ProtocolGlobal},
    shell::WindowElement,
    state::{Backend, FavorState},
};

/// Screen edge reserved by an exclusive layer-shell surface or built-in panel/dock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusiveEdge {
    Top,
    Bottom,
    Left,
    Right,
}

/// Exclusive zone reservation along one edge of an output (including margin).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExclusiveZoneSpec {
    pub edge: ExclusiveEdge,
    pub size: i32,
    pub margin: i32,
}

impl ExclusiveZoneSpec {
    pub const fn new(edge: ExclusiveEdge, size: i32, margin: i32) -> Self {
        Self { edge, size, margin }
    }

    /// Derive an edge reservation from a `zwlr_layer_surface_v1` cached state.
    ///
    /// Per `wlr-layer-shell-unstable-v1`, an exclusive zone > 0 only reserves space when the
    /// surface is anchored to a single edge (or a single edge plus the two perpendicular edges).
    pub fn from_layer_state(state: &LayerSurfaceCachedState) -> Option<Self> {
        let ExclusiveZone::Exclusive(amount) = state.exclusive_zone else {
            return None;
        };
        if amount == 0 {
            return None;
        }
        let size = amount as i32;
        let a = state.anchor;
        let top = a.contains(Anchor::TOP);
        let bottom = a.contains(Anchor::BOTTOM);
        let left = a.contains(Anchor::LEFT);
        let right = a.contains(Anchor::RIGHT);

        // Single edge or full-span bar along one edge:
        if top && !bottom && (left == right) {
            Some(Self::new(ExclusiveEdge::Top, size, state.margin.top))
        } else if bottom && !top && (left == right) {
            Some(Self::new(ExclusiveEdge::Bottom, size, state.margin.bottom))
        } else if left && !right && (top == bottom) {
            Some(Self::new(ExclusiveEdge::Left, size, state.margin.left))
        } else if right && !left && (top == bottom) {
            Some(Self::new(ExclusiveEdge::Right, size, state.margin.right))
        } else {
            None
        }
    }
}

/// Compute the usable work area inside `output_rect` after subtracting all exclusive zones.
///
/// Multiple zones on the same edge stack cumulatively, and the resulting width/height are
/// clamped to non-negative values inside `output_rect`.
pub fn compute_work_area(
    output_rect: Rectangle<i32, Logical>,
    zones: &[ExclusiveZoneSpec],
) -> Rectangle<i32, Logical> {
    let mut top = 0i32;
    let mut bottom = 0i32;
    let mut left = 0i32;
    let mut right = 0i32;

    for zone in zones {
        let total = zone.size.max(0).saturating_add(zone.margin.max(0));
        match zone.edge {
            ExclusiveEdge::Top => top = top.saturating_add(total),
            ExclusiveEdge::Bottom => bottom = bottom.saturating_add(total),
            ExclusiveEdge::Left => left = left.saturating_add(total),
            ExclusiveEdge::Right => right = right.saturating_add(total),
        }
    }

    let x = output_rect.loc.x.saturating_add(left.min(output_rect.size.w.max(0)));
    let y = output_rect.loc.y.saturating_add(top.min(output_rect.size.h.max(0)));
    let w = output_rect
        .size
        .w
        .saturating_sub(left)
        .saturating_sub(right)
        .max(0);
    let h = output_rect
        .size
        .h
        .saturating_sub(top)
        .saturating_sub(bottom)
        .max(0);

    Rectangle::new(Point::from((x, y)), Size::from((w, h)))
}

/// Compute the non-exclusive work area for `output`, accounting for all mapped layer-shell
/// exclusive zones on that output plus optional built-in shell reservations (top bar, dock).
pub fn output_work_area_with_insets(
    space: &Space<WindowElement>,
    output: &Output,
    extra_zones: &[ExclusiveZoneSpec],
) -> Rectangle<i32, Logical> {
    let geo = space
        .output_geometry(output)
        .unwrap_or_else(|| Rectangle::from_size((1280, 800).into()));
    let map = layer_map_for_output(output);
    let mut specs = Vec::with_capacity(extra_zones.len() + 4);
    for &zone in extra_zones {
        if zone.size > 0 || zone.margin > 0 {
            specs.push(zone);
        }
    }
    for layer in map.layers() {
        let cached = with_states(layer.wl_surface(), |states| {
            *states.cached_state.get::<LayerSurfaceCachedState>().current()
        });
        if let Some(spec) = ExclusiveZoneSpec::from_layer_state(&cached) {
            specs.push(spec);
        }
    }
    drop(map);

    let area = compute_work_area(geo, &specs);
    if area.size.w > 0 && area.size.h > 0 {
        area
    } else {
        geo
    }
}

/// Compute the non-exclusive work area for `output`, accounting for all mapped layer-shell
/// exclusive zones on that output plus an optional built-in top panel reservation.
pub fn output_work_area_with_top_inset(
    space: &Space<WindowElement>,
    output: &Output,
    top_inset: i32,
) -> Rectangle<i32, Logical> {
    if top_inset > 0 {
        output_work_area_with_insets(
            space,
            output,
            &[ExclusiveZoneSpec::new(ExclusiveEdge::Top, top_inset, 0)],
        )
    } else {
        output_work_area_with_insets(space, output, &[])
    }
}

/// Compute the non-exclusive work area for `output`, accounting for all mapped layer-shell
/// exclusive zones on that output.
pub fn output_work_area(
    space: &Space<WindowElement>,
    output: &Output,
) -> Rectangle<i32, Logical> {
    output_work_area_with_top_inset(space, output, 0)
}

/// Create the `zwlr_layer_shell_v1` global with security-context filtering.
pub fn init_layer_shell<BackendData: Backend + 'static>(dh: &DisplayHandle) -> WlrLayerShellState {
    WlrLayerShellState::new_with_filter::<FavorState<BackendData>, _>(
        dh,
        filter_for(ProtocolGlobal::WlrLayerShell),
    )
}

/// Find the topmost layer surface requesting `KeyboardInteractivity::Exclusive` on Top/Overlay.
pub fn exclusive_keyboard_layer<BackendData: Backend + 'static>(
    state: &FavorState<BackendData>,
) -> Option<LayerSurface> {
    for layer in state.layer_shell_state.layer_surfaces().rev() {
        let data = with_states(layer.wl_surface(), |states| {
            *states.cached_state.get::<LayerSurfaceCachedState>().current()
        });
        if data.keyboard_interactivity == KeyboardInteractivity::Exclusive
            && matches!(data.layer, Layer::Top | Layer::Overlay)
        {
            let found = state.space.outputs().find_map(|o| {
                let map = layer_map_for_output(o);
                let hit = map.layers().find(|l| l.layer_surface() == &layer).cloned();
                hit
            });
            if found.is_some() {
                return found;
            }
        }
    }
    None
}

/// Arrange layer surfaces after a layer commit, send initial configure if needed, and enforce
/// `KeyboardInteractivity::Exclusive` focus transitions.
pub fn on_layer_surface_commit<BackendData: Backend + 'static>(
    state: &mut FavorState<BackendData>,
    surface: &WlSurface,
) -> bool {
    let Some(output) = state.space.outputs().find(|o| {
        let map = layer_map_for_output(o);
        map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .is_some()
    }).cloned() else {
        return false;
    };

    let initial_configure_sent = with_states(surface, |states| {
        states
            .data_map
            .get::<LayerSurfaceData>()
            .and_then(|data| data.lock().ok())
            .map(|data| data.initial_configure_sent)
            .unwrap_or(true)
    });

    let mut map = layer_map_for_output(&output);
    let arranged = map.arrange();
    let layer_handle = map
        .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
        .cloned();
    if !initial_configure_sent {
        if let Some(ref layer) = layer_handle {
            layer.layer_surface().send_configure();
        }
    }
    drop(map);

    if !state.is_session_locked() {
        if let Some(layer) = layer_handle {
            let cached = with_states(layer.wl_surface(), |states| {
                *states.cached_state.get::<LayerSurfaceCachedState>().current()
            });
            if cached.keyboard_interactivity == KeyboardInteractivity::Exclusive
                && matches!(cached.layer, Layer::Top | Layer::Overlay)
            {
                if let Some(keyboard) = state.seat.get_keyboard() {
                    if !keyboard.is_grabbed() {
                        state.wm_set_active_id(None);
                        keyboard.set_focus(state, Some(layer.into()), SCOUNTER.next_serial());
                    }
                }
            } else if cached.keyboard_interactivity == KeyboardInteractivity::None {
                let is_focused = state
                    .seat
                    .get_keyboard()
                    .and_then(|kb| kb.current_focus())
                    .and_then(|focus| focus.wl_surface().map(|s| s.into_owned()))
                    .is_some_and(|s| &s == surface);
                if is_focused {
                    state.wm_focus_top_on_active_workspace();
                }
            }
        }
    }

    if arranged {
        state.wm_relayout_for_work_area_change(&output);
    }

    true
}

impl<BackendData: Backend + 'static> WlrLayerShellHandler for FavorState<BackendData> {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        wl_output: Option<wl_output::WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let Some(output) = wl_output
            .as_ref()
            .and_then(Output::from_resource)
            .or_else(|| self.space.outputs().next().cloned())
        else {
            warn!("Ignoring layer surface without any available output");
            return;
        };
        if namespace == "favor-osk" && self.started_osk(surface.wl_surface()) {
            crate::render::mark_own_osk(surface.wl_surface());
        }
        let captions = namespace == "favor-captions";
        let mut map = layer_map_for_output(&output);
        if let Err(err) = map.map_layer(&LayerSurface::new(surface, namespace)) {
            warn!("Failed to map layer surface: {err:?}");
        }
        drop(map);
        if captions {
            self.sync_panel_signs();
        }
        self.mark_dirty();
    }

    fn new_popup(&mut self, parent: WlrLayerSurface, popup: PopupSurface) {
        if let Some(output) = self.space.outputs().find(|o| {
            let map = layer_map_for_output(o);
            let found = map.layers().any(|l| l.layer_surface() == &parent);
            found
        }) {
            if let Some(output_geo) = self.space.output_geometry(output) {
                let map = layer_map_for_output(output);
                let layer_geo = map
                    .layers()
                    .find(|l| l.layer_surface() == &parent)
                    .and_then(|l| map.layer_geometry(l));
                drop(map);
                if let Some(layer_geo) = layer_geo {
                    let mut target = Rectangle::from_size(output_geo.size);
                    target.loc -= layer_geo.loc;
                    popup.with_pending_state(|state| {
                        state.geometry = state.positioner.get_unconstrained_geometry(target);
                    });
                }
            }
        }
        if let Err(err) = self.popups.track_popup(PopupKind::from(popup)) {
            warn!("Failed to track layer popup: {err}");
        }
        self.mark_dirty();
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let destroyed_wl = surface.wl_surface().clone();
        let affected_output = self.space.outputs().find_map(|o| {
            let mut map = layer_map_for_output(o);
            let layer = map
                .layers()
                .find(|&layer| layer.layer_surface() == &surface)
                .cloned()?;
            map.unmap_layer(&layer);
            map.arrange();
            Some(o.clone())
        });

        self.sync_panel_signs();
        if let Some(output) = affected_output {
            let had_focus = self
                .seat
                .get_keyboard()
                .and_then(|kb| kb.current_focus())
                .and_then(|f| f.wl_surface().map(|s| s.into_owned()))
                .is_some_and(|s| s == destroyed_wl);

            if had_focus && !self.is_session_locked() {
                if let Some(next_layer) = exclusive_keyboard_layer(self) {
                    if let Some(keyboard) = self.seat.get_keyboard() {
                        self.wm_set_active_id(None);
                        keyboard.set_focus(self, Some(next_layer.into()), SCOUNTER.next_serial());
                    }
                } else {
                    self.wm_focus_top_on_active_workspace();
                }
            }

            self.wm_relayout_for_work_area_change(&output);
            self.mark_dirty();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::wayland::shell::wlr_layer::Margins;

    #[test]
    fn work_area_with_exclusive_zones_on_all_four_edges() {
        let output = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let zones = [
            ExclusiveZoneSpec::new(ExclusiveEdge::Top, 32, 0),
            ExclusiveZoneSpec::new(ExclusiveEdge::Bottom, 64, 8),
            ExclusiveZoneSpec::new(ExclusiveEdge::Left, 48, 4),
            ExclusiveZoneSpec::new(ExclusiveEdge::Right, 24, 0),
        ];

        let work = compute_work_area(output, &zones);
        assert_eq!(work.loc, Point::from((52, 32)));
        assert_eq!(work.size, Size::from((1920 - 52 - 24, 1080 - 32 - 72)));
    }

    #[test]
    fn work_area_stacks_multiple_zones_on_same_edge_and_preserves_output_origin() {
        let output = Rectangle::new((1920, 0).into(), (1280, 720).into());
        let zones = [
            ExclusiveZoneSpec::new(ExclusiveEdge::Top, 28, 0),
            ExclusiveZoneSpec::new(ExclusiveEdge::Top, 20, 4),
            ExclusiveZoneSpec::new(ExclusiveEdge::Bottom, 56, 6),
        ];

        let work = compute_work_area(output, &zones);
        assert_eq!(work.loc, Point::from((1920, 52)));
        assert_eq!(work.size, Size::from((1280, 720 - 52 - 62)));
    }

    #[test]
    fn work_area_clamps_to_zero_when_zones_exceed_output() {
        let output = Rectangle::new((0, 0).into(), (400, 300).into());
        let zones = [
            ExclusiveZoneSpec::new(ExclusiveEdge::Left, 250, 0),
            ExclusiveZoneSpec::new(ExclusiveEdge::Right, 250, 0),
            ExclusiveZoneSpec::new(ExclusiveEdge::Top, 400, 0),
        ];

        let work = compute_work_area(output, &zones);
        assert_eq!(work.size, Size::from((0, 0)));
        assert_eq!(work.loc, Point::from((250, 300)));
    }

    #[test]
    fn layer_state_anchor_conversion_handles_bars_and_ignores_corners_or_neutral() {
        let top_bar = LayerSurfaceCachedState {
            anchor: Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: ExclusiveZone::Exclusive(36),
            margin: Margins {
                top: 4,
                right: 0,
                bottom: 0,
                left: 0,
            },
            ..Default::default()
        };
        assert_eq!(
            ExclusiveZoneSpec::from_layer_state(&top_bar),
            Some(ExclusiveZoneSpec::new(ExclusiveEdge::Top, 36, 4))
        );

        let corner = LayerSurfaceCachedState {
            anchor: Anchor::TOP | Anchor::LEFT,
            exclusive_zone: ExclusiveZone::Exclusive(36),
            ..Default::default()
        };
        assert_eq!(ExclusiveZoneSpec::from_layer_state(&corner), None);

        let neutral = LayerSurfaceCachedState {
            anchor: Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: ExclusiveZone::Neutral,
            ..Default::default()
        };
        assert_eq!(ExclusiveZoneSpec::from_layer_state(&neutral), None);
    }
}
