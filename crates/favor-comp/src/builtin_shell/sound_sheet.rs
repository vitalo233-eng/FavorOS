//! The sound sheet of touch mode, opened by the button of the volume slider, after
//! `VolumePanelActivity` and `AudioSlidersInteractor` of Android 17 (Copyright The Android Open
//! Source Project, Apache License 2.0).

use favor_shell::sound_sheet::{SoundAction, SoundChoice, SoundSheetLayer};

use super::*;

/// `scrim` at 32 %.
const DIM: f32 = 0.32;

pub(super) struct SoundSheet {
    made: Option<(SoundSheetLayer, LayerBacking)>,
    choice: SoundChoice,
    dim: SolidColorBuffer,
    dark: Tween,
    /// Where the pointer is, from the corner of the layer.
    at: Point<f64, Logical>,
    /// What the notifications had before they were silenced here.
    notes_before: u32,
}

impl BuiltinShell {
    pub(super) fn sound_sheet_layer(&self) -> Option<&SoundSheetLayer> {
        self.sound_sheet.as_ref()?.made.as_ref().map(|m| &m.0)
    }

    /// Where its glass is, for what is blurred under it.
    pub fn sound_sheet_glass(&self) -> Option<(Rectangle<f64, Logical>, f32)> {
        let r = self.sound_sheet_layer()?.glass_rect();
        (r.h > 30.0).then(|| (glass_area(r), 1.0))
    }

    pub fn is_sound_sheet_open(&self) -> bool {
        self.sound_sheet.as_ref().is_some_and(|p| p.made.as_ref().is_none_or(|(l, _)| !l.is_leaving()))
    }

    pub(super) fn sound_sheet_motion(&mut self, at: Point<f64, Logical>) {
        if let Some(p) = self.sound_sheet.as_mut() {
            p.at = at;
            if let Some((l, _)) = p.made.as_ref() {
                l.on_pointer_motion(at.x as f32, at.y as f32);
            }
        }
    }

    pub(super) fn sound_sheet_moves(&self) -> bool {
        self.sound_sheet.as_ref().is_some_and(|p| !p.dark.is_finished() || p.made.as_ref().is_none_or(|(l, _)| l.is_leaving() || l.has_active_animations()))
    }

    pub(super) fn sound_sheet_needs_redraw(&self) -> bool {
        self.sound_sheet.as_ref().is_some_and(|p| p.made.as_ref().is_none_or(|(l, _)| l.needs_redraw()))
    }

    pub(super) fn prepare_sound_sheet<R: FavorRenderer>(&mut self, (w, h, scale): (u32, u32, f32), settings: &favor_config::Settings, now: Duration, renderer: &mut R) {
        let Some(sheet) = self.sound_sheet.as_mut() else { return };
        if sheet.made.as_ref().is_some_and(|(l, b)| l.is_gone() || !b.matches_gles_context(renderer.as_gles_renderer_mut())) {
            self.sound_sheet = None;
            return;
        }
        if sheet.made.is_none() {
            let made = 'made: {
                if let Some(gles) = renderer.as_gles_renderer_mut() {
                    let ctx_id = gles.context_id();
                    let egl_ctx = gles.egl_context();
                    let r = SoundSheetLayer::new_gl(egl_ctx.display(), egl_ctx, (w, h, scale), settings, &sheet.choice);
                    // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                    let _ = unsafe { egl_ctx.make_current() };
                    if let Ok(l) = r {
                        let rect = rectf_to_logical(l.window_rect());
                        break 'made Some((l, LayerBacking::new_gles(ctx_id, rect)));
                    }
                }
                SoundSheetLayer::new_software((w, h, scale), settings, &sheet.choice).ok().map(|l| {
                    let backing = LayerBacking::new_software(l.physical_size(), rectf_to_logical(l.window_rect()));
                    (l, backing)
                })
            };
            let Some(made) = made else {
                self.sound_sheet = None;
                return;
            };
            made.0.show();
            sheet.made = Some(made);
        }
        sheet.dark.advance(now);
        sheet.dim.update((w as i32, h as i32), [0.0, 0.0, 0.0, DIM * sheet.dark.value() as f32]);
        let Some((layer, backing)) = sheet.made.as_mut() else { return };
        let resized = layer.resize_output(w, h, scale);
        backing.set_logical_rect(rectf_to_logical(layer.window_rect()));
        render_layer_backing(layer, backing, renderer, resized, "SoundSheet");
    }

    pub fn render_sound_sheet_elements<R>(&self, output: &Output, primary_name: Option<&str>, renderer: &mut R) -> Vec<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let mut elements = Vec::new();
        let Some((sheet, (_, backing))) = self.sound_sheet.as_ref().and_then(|p| Some((p, p.made.as_ref()?))) else { return elements };
        if self.is_locked() || !self.is_panel_output(output, primary_name) {
            return elements;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        elements.extend(backing.render_element(renderer, scale, Point::from((0, 0))));
        if sheet.dim.color().a() > 0.004 {
            elements.push(OutputRenderElements::Solid(SolidColorRenderElement::from_buffer(&sheet.dim, Point::from((0, 0)), scale, 1.0, Kind::Unspecified)));
        }
        elements
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    pub fn open_sound_sheet(&mut self) {
        if self.builtin_shell.is_sound_sheet_open() {
            return;
        }
        self.close_control_center_force();
        self.close_calendar_popover();
        self.close_context_menu();
        self.osk_call(Some(false));
        let choice = self.sound_choice();
        let now: Duration = self.clock.now().into();
        let long = Duration::from_millis(if self.wm.animations_enabled() { 200 } else { 0 });
        let dark = Tween::new(now, long, 0.0, 1.0, Easing::EaseOutCubic);
        let notes_before = self.wm.settings.audio.system_sounds_volume;
        self.builtin_shell.sound_sheet = Some(SoundSheet { made: None, choice, dim: SolidColorBuffer::new((1, 1), [0.0; 4]), dark, at: Default::default(), notes_before });
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    fn sound_choice(&self) -> SoundChoice {
        let (st, audio) = (&self.builtin_shell.system_status, &self.wm.settings.audio);
        let catalog = self.builtin_shell.dock().map(|d| d.catalog()).unwrap_or_default();
        let player = self.builtin_shell.player.as_ref().filter(|p| p.playing).map(|p| {
            let known = catalog.iter().find(|a| p.is_of(&a.id, None)).map(|a| a.name.clone());
            known.unwrap_or_else(|| p.title.clone())
        });
        SoundChoice {
            player,
            outputs: st.sinks.iter().map(|s| s.1.clone()).collect(),
            output: st.sinks.iter().position(|s| s.2),
            media: st.volume,
            media_muted: st.muted,
            notes: audio.system_sounds_volume.min(100) as f32,
            notes_off: !audio.system_sounds_enabled,
        }
    }

    /// The sound changed somewhere.
    pub(super) fn tell_sound_sheet(&mut self) {
        if !self.builtin_shell.is_sound_sheet_open() {
            return;
        }
        let choice = self.sound_choice();
        let Some(sheet) = self.builtin_shell.sound_sheet.as_mut() else { return };
        let new = sheet.made.as_ref().is_some_and(|(l, _)| l.say(&choice));
        sheet.choice = choice;
        if new {
            self.mark_dirty();
        }
    }

    #[doc(hidden)]
    pub fn sound_sheet_for_tests(&mut self, part: &str, outputs: &[&str]) {
        self.builtin_shell.system_status.sinks = outputs.iter().enumerate().map(|(i, n)| (i as u32, n.to_string(), i == 0)).collect();
        self.tell_sound_sheet();
        if let Some(l) = self.builtin_shell.sound_sheet_layer() {
            l.show_part(part);
        }
    }

    /// `false`: there was none.
    pub(crate) fn leave_sound_sheet(&mut self) -> bool {
        if !self.builtin_shell.is_sound_sheet_open() {
            return false;
        }
        let now: Duration = self.clock.now().into();
        let long = Duration::from_millis(if self.wm.animations_enabled() { 200 } else { 0 });
        match self.builtin_shell.sound_sheet.as_mut() {
            Some(SoundSheet { made: Some((l, _)), dark, .. }) => {
                *dark = Tween::new(now, long, dark.value(), 0.0, Easing::EaseOutCubic);
                l.leave();
            }
            _ => self.builtin_shell.sound_sheet = None,
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        true
    }

    /// A press beside the sheet closes it.
    pub(super) fn sound_sheet_button(&mut self, button: u32, pressed: bool) {
        let Some(l) = self.builtin_shell.sound_sheet_layer() else { return };
        // The pointer is busy with this very press, it cannot be asked.
        let (r, at) = (l.window_rect(), self.builtin_shell.sound_sheet.as_ref().map(|p| p.at).unwrap_or_default());
        if pressed && !l.contains(at.x as f32 + r.x, at.y as f32 + r.y) {
            self.leave_sound_sheet();
            return;
        }
        l.on_pointer_button(button, pressed);
        self.drain_sound_sheet();
        if !pressed {
            self.tell_sound_sheet();
        }
    }

    pub(super) fn drain_sound_sheet(&mut self) {
        for action in self.builtin_shell.sound_sheet_layer().map(SoundSheetLayer::take_actions).unwrap_or_default() {
            match action {
                SoundAction::Media(v) => {
                    if self.builtin_shell.system_status.muted && v > 0.0 {
                        self.handle_control_action(ControlAction::ToggleMute);
                    }
                    self.handle_control_action(ControlAction::SetVolume(v));
                }
                SoundAction::MuteMedia => self.handle_control_action(ControlAction::ToggleMute),
                SoundAction::Output(i) => {
                    // Seen at once, the sound follows.
                    self.builtin_shell.system_status.sinks.iter_mut().enumerate().for_each(|(n, s)| s.2 = n == i);
                    self.handle_control_action(ControlAction::SelectSink(i));
                }
                SoundAction::Notes(v, last) => {
                    let audio = &mut self.wm.settings.audio;
                    audio.system_sounds_volume = v.round().clamp(0.0, 100.0) as u32;
                    audio.system_sounds_enabled = true;
                    if last {
                        self.notes_volume_chosen();
                    }
                }
                SoundAction::MuteNotes => {
                    let Some(sheet) = self.builtin_shell.sound_sheet.as_mut() else { return };
                    let audio = &mut self.wm.settings.audio;
                    if audio.system_sounds_enabled && audio.system_sounds_volume > 0 {
                        sheet.notes_before = audio.system_sounds_volume;
                        audio.system_sounds_enabled = false;
                    } else {
                        audio.system_sounds_enabled = true;
                        audio.system_sounds_volume = if sheet.notes_before > 0 { sheet.notes_before } else { 50 };
                    }
                    self.notes_volume_chosen();
                }
                SoundAction::Settings => {
                    self.leave_sound_sheet();
                    self.spawn_shell_command(&["favor-settings".to_string(), "--page".to_string(), "sound".to_string()]);
                }
                SoundAction::Close => {
                    self.leave_sound_sheet();
                }
            }
        }
    }

    /// Kept, and heard once.
    fn notes_volume_chosen(&mut self) {
        if let Err(err) = self.wm.save_settings() {
            warn!(%err, "Failed to save the volume of notifications");
        }
        let audio = &self.wm.settings.audio;
        if audio.system_sounds_enabled && audio.system_sounds_volume > 0 {
            favor_config::sound::play_at(favor_config::sound::event::VOLUME, audio.system_sounds_volume);
        }
    }
}
