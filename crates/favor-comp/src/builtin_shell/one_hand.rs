//! The words above the lowered screen of one-handed mode (`OneHandedTutorialHandler`). The layer is
//! there only while the screen is lower: a phone has better use for its memory.

use favor_shell::one_hand::{OneHandLayer, ROUND};

use super::*;

impl BuiltinShell {
    pub(super) fn one_hand_moves(&self) -> bool {
        (self.one_hand_down.0 > 0.0) != self.one_hand.is_some() || self.one_hand.as_ref().is_some_and(|(l, _)| l.needs_redraw())
    }

    pub(super) fn prepare_one_hand<R: FavorRenderer>(&mut self, (w, scale): (u32, f32), settings: &favor_config::Settings, renderer: &mut R) {
        let (down, way) = self.one_hand_down;
        if down <= 0.0 {
            self.one_hand = None;
            return;
        }
        let size = (w, way.round() as u32 + ROUND);
        let rect = Rectangle::new((0, 0).into(), (size.0 as i32, size.1 as i32).into());
        if self.one_hand.as_ref().is_some_and(|(_, b)| !b.matches_gles_context(renderer.as_gles_renderer_mut()) || b.logical_rect() != rect) {
            self.one_hand = None;
        }
        if self.one_hand.is_none() {
            self.one_hand = Self::new_one_hand(size, rect, scale, settings, renderer);
        }
        if let Some((l, backing)) = self.one_hand.as_mut() {
            l.set(down as f32, way as f32);
            render_layer_backing(l, backing, renderer, false, "OneHand");
        }
    }

    fn new_one_hand<R: FavorRenderer>(size: (u32, u32), rect: Rectangle<i32, Logical>, scale: f32, settings: &favor_config::Settings, renderer: &mut R) -> Option<(OneHandLayer, LayerBacking)> {
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let egl_ctx = gles.egl_context();
            let r = OneHandLayer::new_gl(egl_ctx.display(), egl_ctx, size, scale, settings);
            // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
            let _ = unsafe { egl_ctx.make_current() };
            if let Ok(l) = r {
                return Some((l, LayerBacking::new_gles(ctx_id, rect)));
            }
        }
        let l = OneHandLayer::new_software(size, scale, settings).ok()?;
        let backing = LayerBacking::new_software(l.physical_size(), rect);
        Some((l, backing))
    }

    /// How much lower the picture of `output` is drawn, in its pixels.
    pub fn one_hand_px(&self, output: &Output, primary_name: Option<&str>) -> i32 {
        if self.one_hand_down.0 <= 0.0 || !self.is_panel_output(output, primary_name) {
            return 0;
        }
        (self.one_hand_down.0 * output.current_scale().fractional_scale()).round() as i32
    }

    pub fn render_one_hand<R>(&self, output: &Output, primary_name: Option<&str>, renderer: &mut R) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        (self.one_hand_px(output, primary_name) > 0).then_some(())?;
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.one_hand.as_ref()?.1.render_element(renderer, scale, Point::from((0, 0)))
    }
}
