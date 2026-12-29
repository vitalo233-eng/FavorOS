//! A few words at the bottom of the screen that go by themselves (`Toast` of Android), beside
//! whatever else is shown.

use super::*;

/// `Toast.LENGTH_SHORT` and `Toast.LENGTH_LONG`.
const STAYS: Duration = Duration::from_secs(2);
const STAYS_LONG: Duration = Duration::from_millis(3500);
const LEAVES: Duration = Duration::from_millis(280);
/// `SHOW_RINGER_TOAST_COUNT`: after so many times the person knows.
const RING_HINTS: u8 = 12;

#[derive(Debug, Clone)]
pub(crate) enum Hint {
    /// The ring mode and how loud.
    Ring(favor_config::Ring, f32),
    Words(String),
}

impl BuiltinShell {
    pub(super) fn hint_layer(&self) -> Option<&OsdLayer> {
        self.hint.as_ref().map(|(l, _)| l).filter(|l| l.is_visible())
    }

    /// Whether the words are there.
    pub fn is_hint_shown(&self) -> bool {
        self.hint_pending.is_some() || self.hint_layer().is_some()
    }

    pub(super) fn prepare_hint<R: FavorRenderer>(&mut self, (w, h, scale): (u32, u32, f32), settings: &favor_config::Settings, renderer: &mut R) {
        if self.hint.as_ref().is_some_and(|(_, b)| !b.matches_gles_context(renderer.as_gles_renderer_mut())) {
            self.hint = None;
        }
        if let Some(what) = self.hint_pending.take() {
            if self.hint.is_none() {
                self.hint = Self::new_hint((w, h, scale), settings, renderer);
            }
            if let Some((l, _)) = self.hint.as_mut() {
                l.apply_settings(settings);
                match what {
                    Hint::Ring(to, level) => l.show_hint(to, level),
                    Hint::Words(text) => l.show_hint_text(&text),
                }
            }
        }
        if let Some((l, backing)) = self.hint.as_mut().filter(|(l, _)| l.is_visible()) {
            l.resize_output(w, h, scale);
            let rect = rectf_to_logical(l.window_rect());
            let resized = backing.logical_rect() != rect;
            backing.set_logical_rect(rect);
            render_layer_backing(l, backing, renderer, resized, "Hint");
        }
    }

    fn new_hint<R: FavorRenderer>((w, h, scale): (u32, u32, f32), settings: &favor_config::Settings, renderer: &mut R) -> Option<(OsdLayer, LayerBacking)> {
        if let Some(gles) = renderer.as_gles_renderer_mut() {
            let ctx_id = gles.context_id();
            let egl_ctx = gles.egl_context();
            let r = OsdLayer::new_gl(egl_ctx.display(), egl_ctx, w, h, scale, settings);
            // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
            let _ = unsafe { egl_ctx.make_current() };
            if let Ok(l) = r {
                let rect = rectf_to_logical(l.window_rect());
                return Some((l, LayerBacking::new_gles(ctx_id, rect)));
            }
        }
        let l = OsdLayer::new_software(w, h, scale, settings).ok()?;
        let backing = LayerBacking::new_software(l.physical_size(), rectf_to_logical(l.window_rect()));
        Some((l, backing))
    }

    pub fn render_hint<R>(&self, output: &Output, primary_name: Option<&str>, renderer: &mut R) -> Option<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        self.hint_layer().filter(|_| self.is_panel_output(output, primary_name))?;
        let scale = Scale::from(output.current_scale().fractional_scale());
        self.hint.as_ref()?.1.render_element(renderer, scale, Point::from((0, 0)))
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// Says what calls and notifications do from now on (`maybeShowToast`).
    pub(super) fn hint_ring(&mut self, to: favor_config::Ring) {
        if self.wm.settings.audio.ring_hints >= RING_HINTS {
            return;
        }
        self.wm.settings.audio.ring_hints += 1;
        if let Err(err) = self.wm.save_settings() {
            warn!(%err, "Failed to count the hints of the ring mode");
        }
        self.hint_shows(Hint::Ring(to, self.builtin_shell.system_status.volume), STAYS);
    }

    /// A few words for a longer while.
    pub(crate) fn hint_words(&mut self, text: String) {
        if self.builtin_shell.is_enabled() {
            self.hint_shows(Hint::Words(text), STAYS_LONG);
        }
    }

    fn hint_shows(&mut self, what: Hint, stays: Duration) {
        self.builtin_shell.hint_pending = Some(what);
        self.builtin_shell.hint_turn += 1;
        let turn = self.builtin_shell.hint_turn;
        let _ = self.handle.insert_source(Timer::from_duration(stays), move |_, _, state| {
            if state.builtin_shell.hint_turn != turn {
                return TimeoutAction::Drop;
            }
            state.mark_dirty();
            let Some((l, _)) = state.builtin_shell.hint.as_mut().filter(|(l, _)| l.is_visible()) else { return TimeoutAction::Drop };
            if l.is_leaving() {
                l.finish_hide();
                return TimeoutAction::Drop;
            }
            l.begin_hide();
            TimeoutAction::ToDuration(LEAVES)
        });
        self.mark_dirty();
    }
}
