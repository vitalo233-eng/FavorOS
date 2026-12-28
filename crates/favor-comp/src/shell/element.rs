use std::{
    borrow::Cow,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use smithay::{
    backend::renderer::{
        element::{
            memory::MemoryRenderBufferRenderElement, surface::WaylandSurfaceRenderElement,
            AsRenderElements,
        },
        ImportAll, ImportMem, Renderer, Texture,
    },
    desktop::{
        space::SpaceElement, utils::OutputPresentationFeedback, Window, WindowSurface, WindowSurfaceType,
    },
    input::{
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
            GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
            GestureSwipeUpdateEvent, MotionEvent, PointerTarget, RelativeMotionEvent,
        },
        touch::TouchTarget,
        Seat,
    },
    output::Output,
    reexports::{
        wayland_protocols::wp::presentation_time::server::wp_presentation_feedback,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    render_elements,
    utils::{user_data::UserDataMap, IsAlive, Logical, Physical, Point, Rectangle, Scale, Serial},
    wayland::{
        compositor::{with_states, SurfaceData as WlSurfaceData},
        dmabuf::DmabufFeedback,
        seat::WaylandFocus,
        shell::xdg::XdgToplevelSurfaceData,
    },
};

use super::ssd::HEADER_BAR_HEIGHT;
use crate::{focus::PointerFocusTarget, state::Backend, wm::pip::PipInput, FavorState};

#[derive(Debug, Clone, PartialEq)]
pub struct WindowElement(pub Window);

/// `STEAM_GAME` of Steam's own windows (Big Picture).
const STEAM_ITSELF: u32 = 769;

impl WindowElement {
    pub fn surface_under(
        &self,
        location: Point<f64, Logical>,
        window_type: WindowSurfaceType,
    ) -> Option<(PointerFocusTarget, Point<i32, Logical>)> {
        let state = self.decoration_state();
        let window_geo = SpaceElement::geometry(&self.0);
        if state.is_ssd {
            let hx = window_geo.loc.x as f64;
            let hy = window_geo.loc.y as f64;
            let hw = window_geo.size.w as f64;
            if location.x >= hx
                && location.x < hx + hw
                && location.y >= hy
                && location.y < hy + HEADER_BAR_HEIGHT as f64
            {
                return Some((PointerFocusTarget::Ssd(Ssd(self.clone())), window_geo.loc));
            }
        }
        let offset = if state.is_ssd {
            Point::from((0, HEADER_BAR_HEIGHT))
        } else {
            Point::default()
        };

        let surface_under = self.0.surface_under(location - offset.to_f64(), window_type);
        let (under, loc) = match self.0.underlying_surface() {
            WindowSurface::Wayland(_) => {
                surface_under.map(|(surface, loc)| (PointerFocusTarget::WlSurface(surface), loc))
            }
            WindowSurface::X11(s) => surface_under.map(|(_, loc)| (PointerFocusTarget::X11Surface(s.clone()), loc)),
        }?;
        Some((under, loc + offset))
    }

    pub fn with_surfaces<F>(&self, processor: F)
    where
        F: FnMut(&WlSurface, &WlSurfaceData),
    {
        self.0.with_surfaces(processor);
    }

    pub fn send_frame<T, F>(
        &self,
        output: &Output,
        time: T,
        throttle: Option<Duration>,
        primary_scan_out_output: F,
    ) where
        T: Into<Duration>,
        F: FnMut(&WlSurface, &WlSurfaceData) -> Option<Output> + Copy,
    {
        self.0.send_frame(output, time, throttle, primary_scan_out_output)
    }

    pub fn send_dmabuf_feedback<'a, P, F>(
        &self,
        output: &Output,
        primary_scan_out_output: P,
        select_dmabuf_feedback: F,
    ) where
        P: FnMut(&WlSurface, &WlSurfaceData) -> Option<Output> + Copy,
        F: Fn(&WlSurface, &WlSurfaceData) -> &'a DmabufFeedback + Copy,
    {
        self.0
            .send_dmabuf_feedback(output, primary_scan_out_output, select_dmabuf_feedback)
    }

    pub fn take_presentation_feedback<F1, F2>(
        &self,
        output_feedback: &mut OutputPresentationFeedback,
        primary_scan_out_output: F1,
        presentation_feedback_flags: F2,
    ) where
        F1: FnMut(&WlSurface, &WlSurfaceData) -> Option<Output> + Copy,
        F2: FnMut(&WlSurface, &WlSurfaceData) -> wp_presentation_feedback::Kind + Copy,
    {
        self.0.take_presentation_feedback(
            output_feedback,
            primary_scan_out_output,
            presentation_feedback_flags,
        )
    }

    #[inline]
    pub fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        self.0.wl_surface()
    }

    #[inline]
    pub fn user_data(&self) -> &UserDataMap {
        self.0.user_data()
    }

    pub fn id(&self) -> u64 {
        struct WindowId(u64);
        static NEXT_WINDOW_ID: AtomicU64 = AtomicU64::new(1);

        self.user_data()
            .insert_if_missing(|| WindowId(NEXT_WINDOW_ID.fetch_add(1, Ordering::Relaxed)));
        self.user_data()
            .get::<WindowId>()
            .map(|id| id.0)
            .unwrap_or(0)
    }

    pub fn app_id_and_title(&self) -> (String, String) {
        if let Some(xs) = self.0.x11_surface() {
            // X11: WM_CLASS class (lower-cased, like Wayland app ids) and _NET_WM_NAME.
            let class = xs.class();
            let app_id = if class.is_empty() { xs.instance() } else { class }.to_lowercase();
            // A native game of Steam names itself as it likes ("cs2"); under Proton Steam gives it
            // this class, by which its icon and name are found. Steam's own windows stay Steam.
            let app_id = match xs.steam_game() {
                Some(n) if n != STEAM_ITSELF && !app_id.starts_with("steam") => format!("steam_app_{n}"),
                _ => app_id,
            };
            return (app_id, clean_title(&xs.title()));
        }
        self.wl_surface()
            .map(|surface| {
                with_states(&surface, |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|data| data.lock().ok())
                        .map(|data| {
                            (
                                data.app_id.clone().unwrap_or_default(),
                                clean_title(data.title.as_deref().unwrap_or_default()),
                            )
                        })
                        .unwrap_or_default()
                })
            })
            .unwrap_or_default()
    }

    pub fn workspace(&self) -> u32 {
        self.decoration_state().workspace
    }
}

impl IsAlive for WindowElement {
    #[inline]
    fn alive(&self) -> bool {
        self.0.alive()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ssd(pub WindowElement);

impl IsAlive for Ssd {
    #[inline]
    fn alive(&self) -> bool {
        self.0.alive()
    }
}

impl WaylandFocus for Ssd {
    #[inline]
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        self.0.wl_surface()
    }
}

impl<BackendData: Backend + 'static> PointerTarget<FavorState<BackendData>> for Ssd {
    fn enter(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &MotionEvent,
    ) {
        if data.pip_input(&self.0, PipInput::Enter(event.location)) {
            return;
        }
        let mut state = self.0.decoration_state();
        if state.is_ssd && state.header_bar.pointer_motion(event.location) {
            data.mark_dirty();
        }
    }
    fn motion(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &MotionEvent,
    ) {
        if data.pip_input(&self.0, PipInput::Motion(event.location)) {
            return;
        }
        let mut state = self.0.decoration_state();
        if state.is_ssd && state.header_bar.pointer_motion(event.location) {
            data.mark_dirty();
        }
    }
    fn relative_motion(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _event: &RelativeMotionEvent,
    ) {
    }
    fn button(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &ButtonEvent,
    ) {
        let input = match event.state {
            smithay::backend::input::ButtonState::Pressed => PipInput::Press { button: event.button, time: event.time },
            smithay::backend::input::ButtonState::Released => PipInput::Release { button: event.button },
        };
        if data.pip_input(&self.0, input) {
            return;
        }
        let mut state = self.0.decoration_state();
        if state.is_ssd {
            state.header_bar.pointer_button(seat, data, &self.0, event);
            data.mark_dirty();
        }
    }
    fn axis(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        frame: AxisFrame,
    ) {
        // The wheel over a small picture makes it larger or smaller.
        let steps = frame.v120.map_or(frame.axis.1 / 15.0, |v| f64::from(v.1) / 120.0);
        if steps != 0.0 {
            data.pip_input(&self.0, PipInput::Wheel(-steps));
        }
    }
    fn frame(&self, _seat: &Seat<FavorState<BackendData>>, _data: &mut FavorState<BackendData>) {}
    fn leave(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        _serial: Serial,
        _time: u32,
    ) {
        if data.pip_input(&self.0, PipInput::Leave) {
            return;
        }
        let mut state = self.0.decoration_state();
        if state.is_ssd && state.header_bar.pointer_leave() {
            data.mark_dirty();
        }
    }
    fn gesture_swipe_begin(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _event: &GestureSwipeBeginEvent,
    ) {
    }
    fn gesture_swipe_update(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _event: &GestureSwipeUpdateEvent,
    ) {
    }
    fn gesture_swipe_end(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _event: &GestureSwipeEndEvent,
    ) {
    }
    fn gesture_pinch_begin(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _event: &GesturePinchBeginEvent,
    ) {
    }
    fn gesture_pinch_update(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _event: &GesturePinchUpdateEvent,
    ) {
    }
    fn gesture_pinch_end(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _event: &GesturePinchEndEvent,
    ) {
    }
    fn gesture_hold_begin(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _event: &GestureHoldBeginEvent,
    ) {
    }
    fn gesture_hold_end(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _event: &GestureHoldEndEvent,
    ) {
    }
}

impl<BackendData: Backend + 'static> TouchTarget<FavorState<BackendData>> for Ssd {
    fn down(
        &self,
        seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &smithay::input::touch::DownEvent,
        _seq: Serial,
    ) {
        if data.pip_input(&self.0, PipInput::TouchDown(event.location, event.time)) {
            return;
        }
        let mut state = self.0.decoration_state();
        if state.is_ssd {
            state.header_bar.pointer_motion(event.location);
            state.header_bar.touch_down(seat, data, &self.0, event.serial, event.time);
            data.mark_dirty();
        }
    }

    fn up(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        _event: &smithay::input::touch::UpEvent,
        _seq: Serial,
    ) {
        if data.pip_input(&self.0, PipInput::TouchUp) {
            return;
        }
        let mut state = self.0.decoration_state();
        if state.is_ssd {
            state.header_bar.touch_up(data, &self.0);
            data.mark_dirty();
        }
    }

    fn motion(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        data: &mut FavorState<BackendData>,
        event: &smithay::input::touch::MotionEvent,
        _seq: Serial,
    ) {
        let mut state = self.0.decoration_state();
        if state.is_ssd && state.header_bar.pointer_motion(event.location) {
            data.mark_dirty();
        }
    }

    fn frame(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _seq: Serial,
    ) {
    }

    fn cancel(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _seq: Serial,
    ) {
    }

    fn shape(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _event: &smithay::input::touch::ShapeEvent,
        _seq: Serial,
    ) {
    }

    fn orientation(
        &self,
        _seat: &Seat<FavorState<BackendData>>,
        _data: &mut FavorState<BackendData>,
        _event: &smithay::input::touch::OrientationEvent,
        _seq: Serial,
    ) {
    }
}

impl SpaceElement for WindowElement {
    fn geometry(&self) -> Rectangle<i32, Logical> {
        let mut geo = SpaceElement::geometry(&self.0);
        if self.decoration_state().is_ssd {
            geo.size.h += HEADER_BAR_HEIGHT;
        }
        geo
    }
    fn bbox(&self) -> Rectangle<i32, Logical> {
        let mut bbox = SpaceElement::bbox(&self.0);
        if self.decoration_state().is_ssd {
            bbox.size.h += HEADER_BAR_HEIGHT;
        }
        bbox
    }
    fn is_in_input_region(&self, point: &Point<f64, Logical>) -> bool {
        if self.decoration_state().is_ssd {
            let window_geo = SpaceElement::geometry(&self.0);
            let hx = window_geo.loc.x as f64;
            let hy = window_geo.loc.y as f64;
            let hw = window_geo.size.w as f64;
            let in_header = point.x >= hx
                && point.x < hx + hw
                && point.y >= hy
                && point.y < hy + HEADER_BAR_HEIGHT as f64;
            in_header
                || SpaceElement::is_in_input_region(
                    &self.0,
                    &(*point - Point::from((0.0, HEADER_BAR_HEIGHT as f64))),
                )
        } else {
            SpaceElement::is_in_input_region(&self.0, point)
        }
    }
    fn z_index(&self) -> u8 {
        SpaceElement::z_index(&self.0)
    }

    fn set_activate(&self, activated: bool) {
        SpaceElement::set_activate(&self.0, activated);
    }
    fn output_enter(&self, output: &Output, overlap: Rectangle<i32, Logical>) {
        SpaceElement::output_enter(&self.0, output, overlap);
    }
    fn output_leave(&self, output: &Output) {
        SpaceElement::output_leave(&self.0, output);
    }
    #[profiling::function]
    fn refresh(&self) {
        SpaceElement::refresh(&self.0);
    }
}

render_elements!(
    pub WindowRenderElement<R> where R: ImportAll + ImportMem;
    Window=WaylandSurfaceRenderElement<R>,
    Decoration=MemoryRenderBufferRenderElement<R>,
);

impl<R: Renderer> std::fmt::Debug for WindowRenderElement<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Window(arg0) => f.debug_tuple("Window").field(arg0).finish(),
            Self::Decoration(arg0) => f.debug_tuple("Decoration").field(arg0).finish(),
            Self::_GenericCatcher(arg0) => f.debug_tuple("_GenericCatcher").field(arg0).finish(),
        }
    }
}

impl WindowElement {
    /// Surfaces other clients embedded in this window (favor_embed_v1), drawn above it.
    fn embedded_render_elements<R>(
        &self,
        renderer: &mut R,
        location: Point<i32, Physical>,
        scale: Scale<f64>,
        alpha: f32,
    ) -> Vec<WindowRenderElement<R>>
    where
        R: Renderer + ImportAll + ImportMem,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let Some(root) = self.0.wl_surface() else { return Vec::new() };
        crate::protocols::embed::render_elements(renderer, &root, location, scale, alpha)
            .into_iter()
            .map(WindowRenderElement::Window)
            .collect()
    }
}

impl<R> AsRenderElements<R> for WindowElement
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + Texture + 'static,
{
    type RenderElement = WindowRenderElement<R>;

    fn render_elements<C: From<Self::RenderElement>>(
        &self,
        renderer: &mut R,
        mut location: Point<i32, Physical>,
        scale: Scale<f64>,
        alpha: f32,
    ) -> Vec<C> {
        let window_bbox = SpaceElement::bbox(&self.0);

        if self.decoration_state().is_ssd && !window_bbox.is_empty() {
            let window_geo = SpaceElement::geometry(&self.0);
            let (_, title) = self.app_id_and_title();

            let mut state = self.decoration_state();
            let width = window_geo.size.w.max(0) as u32;
            state.header_bar.ensure_buffer(
                width,
                scale.x,
                &title,
                true,
                false,
                true,
                Default::default(),
                1.0,
            );
            let header_loc = location + window_geo.loc.to_physical_precise_round(scale);
            let mut vec = Vec::new();
            if let Some(elem) = state.header_bar.render_element(
                renderer,
                header_loc.to_f64(),
                (width as i32, HEADER_BAR_HEIGHT).into(),
                alpha,
            ) {
                vec.push(WindowRenderElement::Decoration(elem));
            }
            drop(state);

            location.y += (scale.y * HEADER_BAR_HEIGHT as f64).round() as i32;

            vec.extend(self.embedded_render_elements(renderer, location, scale, alpha));
            let window_elements: Vec<WindowRenderElement<R>> =
                AsRenderElements::render_elements(&self.0, renderer, location, scale, alpha);
            vec.extend(window_elements);
            vec.into_iter().map(C::from).collect()
        } else {
            let mut vec = self.embedded_render_elements(renderer, location, scale, alpha);
            vec.extend(AsRenderElements::<R>::render_elements::<WindowRenderElement<R>>(&self.0, renderer, location, scale, alpha));
            vec.into_iter().map(C::from).collect()
        }
    }
}

/// A window title as the shell shows it: control characters (line breaks and tabs become
/// spaces), invisible formatting marks (bidi isolates, zero-width characters) and private-use
/// characters (icons of a program's own font: FL Studio puts one before "trial mode"), which
/// would be drawn as boxes, are left out.
pub fn clean_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c.is_control() {
            if c.is_whitespace() && !out.ends_with(' ') {
                out.push(' ');
            }
        } else if !matches!(
            c,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{E000}'..='\u{F8FF}'
                | '\u{F0000}'..='\u{10FFFF}'
        ) {
            out.push(c);
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod clean_title_tests {
    use super::clean_title;

    #[test]
    fn titles_lose_control_and_invisible_format_characters() {
        assert_eq!(clean_title("Welcome to FL Studio - in \u{2068}trial mode\u{2069}"), "Welcome to FL Studio - in trial mode");
        assert_eq!(clean_title("a\u{1}b\tc\r\nd"), "ab c d");
        assert_eq!(clean_title("in \u{E409}trial mode\u{E40A}"), "in trial mode");
        assert_eq!(clean_title("Привет, мир"), "Привет, мир");
    }
}
