//! Screen recording in touch mode, after `ScreenRecordTileUserActionInteractor`,
//! `SmallScreenCaptureRecordViewModel` and `ScreenRecordChipViewModel` of Android 17 (Copyright The
//! Android Open Source Project, Apache License 2.0): the tile and the red chip open the bar, the
//! recording begins three seconds after "Start", touches are drawn while they are wanted.

use std::time::Instant;

use favor_shell::record_panel::{RecordApp, RecordChoice, RecordPanelLayer};
use smithay::backend::input::TouchSlot;

use super::*;

/// `defaultRecordingRelay`
const BEGINS_IN: Duration = Duration::from_secs(3);
/// `scrim` at 32 %.
const DIM: f32 = 0.32;
/// `SPOT_FADE_DURATION`
pub const SPOT_FADES: Duration = Duration::from_millis(200);

pub(super) struct RecordPanel {
    made: Option<(RecordPanelLayer, LayerBacking)>,
    choice: RecordChoice,
    dim: SolidColorBuffer,
    /// How dark it is around the bar.
    dark: Tween,
    /// Where the pointer is, from the corner of the layer.
    at: Point<f64, Logical>,
}

/// What was chosen; a new recording begins with nothing of it.
#[derive(Debug, Default)]
pub(super) struct RecordPlan {
    begins: Option<(Instant, RecordChoice, RegistrationToken)>,
    /// The camera with the face of the person over everything.
    selfie: Option<std::process::Child>,
}

/// A finger on the glass while a recording shows them.
#[derive(Debug, Clone)]
pub struct Spot {
    pub id: Id,
    slot: TouchSlot,
    pub at: Point<f64, Logical>,
    lifted: Option<Instant>,
}

impl Spot {
    pub fn alpha(&self, now: Instant) -> f32 {
        self.lifted.map_or(1.0, |t| 1.0 - now.duration_since(t).as_secs_f32() / SPOT_FADES.as_secs_f32()).max(0.0)
    }
}

#[derive(Debug, Default)]
pub struct Spots {
    pub wanted: bool,
    pub list: Vec<Spot>,
}

impl Spots {
    fn touch(&mut self, slot: TouchSlot, at: Point<f64, Logical>) {
        match self.list.iter_mut().find(|s| s.slot == slot && s.lifted.is_none()) {
            Some(s) => s.at = at,
            None => self.list.push(Spot { id: Id::new(), slot, at, lifted: None }),
        }
    }

    fn lift(&mut self, slot: Option<TouchSlot>, now: Instant) {
        self.list.iter_mut().filter(|s| s.lifted.is_none() && slot.is_none_or(|l| l == s.slot)).for_each(|s| s.lifted = Some(now));
    }

    fn tidy(&mut self, now: Instant) {
        self.list.retain(|s| s.alpha(now) > 0.0);
    }

    pub fn fade(&self) -> bool {
        self.list.iter().any(|s| s.lifted.is_some())
    }
}

/// The panel asks for no more: which camera it is, the program finds out.
fn has_camera(root: &Path) -> bool {
    // Another root is a test, and this computer's own camera stays off.
    let dev = if root == Path::new("/var/lib/favoros") { PathBuf::from("/dev") } else { root.join("dev") };
    let dev = std::fs::read_dir(dev).into_iter().flatten().flatten();
    dev.filter_map(|e| e.file_name().into_string().ok()).any(|n| n.starts_with("video") || n.starts_with("media"))
}

/// Seconds that are left, as the chip counts them.
fn left(at: Instant, now: Instant) -> u64 {
    at.saturating_duration_since(now).as_millis().div_ceil(1000) as u64
}

impl BuiltinShell {
    pub(super) fn record_panel_layer(&self) -> Option<&RecordPanelLayer> {
        self.record_panel.as_ref()?.made.as_ref().map(|m| &m.0)
    }

    pub fn is_record_panel_open(&self) -> bool {
        self.record_panel.as_ref().is_some_and(|p| p.made.as_ref().is_none_or(|(l, _)| !l.is_leaving()))
    }

    /// Everything beside the bar is dark, and a touch there closes it.
    pub(super) fn record_panel_takes_all(&self) -> bool {
        self.is_record_panel_open() && self.record_panel.as_ref().is_some_and(|p| !p.choice.recording && !p.choice.selfie)
    }

    pub(super) fn record_panel_motion(&mut self, at: Point<f64, Logical>) {
        if let Some(p) = self.record_panel.as_mut() {
            p.at = at;
            if let Some((l, _)) = p.made.as_ref() {
                l.on_pointer_motion(at.x as f32, at.y as f32);
            }
        }
    }

    pub(super) fn record_panel_moves(&self) -> bool {
        self.record_panel.as_ref().is_some_and(|p| !p.dark.is_finished() || p.made.as_ref().is_none_or(|(l, _)| l.is_leaving() || l.has_active_animations()))
    }

    pub(super) fn record_panel_needs_redraw(&self) -> bool {
        self.record_panel.as_ref().is_some_and(|p| p.made.as_ref().is_none_or(|(l, _)| l.needs_redraw()))
    }

    pub(super) fn prepare_record_panel<R: FavorRenderer>(&mut self, (w, h, scale): (u32, u32, f32), settings: &favor_config::Settings, now: Duration, renderer: &mut R) {
        let Some(panel) = self.record_panel.as_mut() else { return };
        if panel.made.as_ref().is_some_and(|(l, b)| l.is_gone() || !b.matches_gles_context(renderer.as_gles_renderer_mut())) {
            self.record_panel = None;
            return;
        }
        if panel.made.is_none() {
            let made = 'made: {
                if let Some(gles) = renderer.as_gles_renderer_mut() {
                    let ctx_id = gles.context_id();
                    let egl_ctx = gles.egl_context();
                    let r = RecordPanelLayer::new_gl(egl_ctx.display(), egl_ctx, (w, h, scale), settings, &panel.choice);
                    // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                    let _ = unsafe { egl_ctx.make_current() };
                    if let Ok(l) = r {
                        let rect = rectf_to_logical(l.window_rect());
                        break 'made Some((l, LayerBacking::new_gles(ctx_id, rect)));
                    }
                }
                RecordPanelLayer::new_software((w, h, scale), settings, &panel.choice).ok().map(|l| {
                    let backing = LayerBacking::new_software(l.physical_size(), rectf_to_logical(l.window_rect()));
                    (l, backing)
                })
            };
            let Some(made) = made else {
                self.record_panel = None;
                return;
            };
            made.0.show();
            panel.made = Some(made);
        }
        panel.dark.advance(now);
        panel.dim.update((w as i32, h as i32), [0.0, 0.0, 0.0, DIM * panel.dark.value() as f32]);
        let Some((layer, backing)) = panel.made.as_mut() else { return };
        let resized = layer.resize_output(w, h, scale);
        backing.set_logical_rect(rectf_to_logical(layer.window_rect()));
        render_layer_backing(layer, backing, renderer, resized, "RecordPanel");
    }

    pub fn render_record_panel_elements<R>(&self, output: &Output, primary_name: Option<&str>, renderer: &mut R) -> Vec<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let mut elements = Vec::new();
        let Some((panel, (_, backing))) = self.record_panel.as_ref().and_then(|p| Some((p, p.made.as_ref()?))) else { return elements };
        if self.is_locked() || !self.is_panel_output(output, primary_name) {
            return elements;
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        elements.extend(backing.render_element(renderer, scale, Point::from((0, 0))));
        if panel.dim.color().a() > 0.004 {
            elements.push(OutputRenderElements::Solid(SolidColorRenderElement::from_buffer(&panel.dim, Point::from((0, 0)), scale, 1.0, Kind::Unspecified)));
        }
        elements
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    fn record_by_finger(&self) -> bool {
        self.shot_card_wanted()
    }

    /// The tile "Screen recording".
    pub fn record_tile_pressed(&mut self) {
        if self.builtin_shell.record_plan.begins.is_some() {
            self.recording_does_not_begin();
        } else if self.recording.is_active() || !self.record_by_finger() {
            self.toggle_screen_recording();
        } else {
            self.open_record_panel();
        }
    }

    /// The tile held, or pressed with the right button: with a mouse a click records at once.
    pub fn record_tile_held(&mut self) {
        if self.builtin_shell.record_plan.begins.is_some() {
            self.recording_does_not_begin();
        } else {
            self.open_record_panel();
        }
    }

    /// The red chip of the top bar.
    pub fn record_chip_pressed(&mut self) {
        if self.builtin_shell.record_plan.begins.is_some() {
            return;
        }
        if self.record_by_finger() {
            self.open_record_panel();
        } else {
            let _ = self.stop_screen_recording();
        }
    }

    pub fn open_record_panel(&mut self) {
        if self.builtin_shell.is_record_panel_open() {
            return;
        }
        self.close_control_center_force();
        self.close_calendar_popover();
        self.close_context_menu();
        self.leave_shot_card();
        self.osk_call(Some(false));
        let recording = self.recording.active().map(|r| (r.window(), r.sound));
        let choice = RecordChoice {
            recording: recording.is_some(),
            app: recording.and_then(|r| r.0),
            device_audio: recording.is_some_and(|r| r.1.device),
            microphone: recording.is_some_and(|r| r.1.microphone),
            touches: self.wm.spots.wanted,
            has_camera: has_camera(self.wm.config_root()),
            selfie: self.builtin_shell.record_plan.selfie.is_some(),
            apps: self.apps_to_record(),
        };
        let now: Duration = self.clock.now().into();
        let long = Duration::from_millis(if self.wm.animations_enabled() && !choice.recording { 200 } else { 0 });
        let dark = Tween::new(now, long, 0.0, if choice.recording { 0.0 } else { 1.0 }, Easing::EaseOutCubic);
        self.builtin_shell.record_panel = Some(RecordPanel { made: None, choice, dim: SolidColorBuffer::new((1, 1), [0.0; 4]), dark, at: Default::default() });
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    #[doc(hidden)]
    pub fn record_panel_for_tests(&mut self, part: &str) {
        if part != "" {
            self.record_choice(|c| c.app = c.apps.first().map(|a| a.id));
        }
        if let Some(l) = self.builtin_shell.record_panel_layer() {
            l.show_part(part);
        }
    }

    fn apps_to_record(&self) -> Vec<RecordApp> {
        let catalog = self.builtin_shell.dock().map(|d| d.catalog()).unwrap_or_default();
        let dirs = favor_shell::apps::data_dirs(&self.wm.config_root().join("flatpak"));
        let active = self.wm.active_window_id;
        let mut windows: Vec<_> = self.wm.windows.iter().rev().filter(|w| w.window.alive() && self.wm.owner_of(w.id).is_none()).collect();
        windows.sort_by_key(|w| (Some(w.id) != active, w.minimized));
        windows
            .into_iter()
            .map(|w| {
                let (app, title) = w.window.app_id_and_title();
                let known = favor_shell::apps::for_window(catalog, &app);
                let name = known.map(|a| a.name.clone()).unwrap_or(if title.is_empty() { app.clone() } else { title });
                RecordApp { id: w.id, name, icon: favor_shell::apps::find_icon(&dirs, known.map_or(app.as_str(), |a| a.icon.as_str())), app }
            })
            .collect()
    }

    /// `false`: there was none.
    pub(crate) fn leave_record_panel(&mut self) -> bool {
        if !self.builtin_shell.is_record_panel_open() {
            return false;
        }
        if !self.recording.is_active() {
            self.selfie_wanted(false);
        }
        let now: Duration = self.clock.now().into();
        let long = Duration::from_millis(if self.wm.animations_enabled() { 200 } else { 0 });
        match self.builtin_shell.record_panel.as_mut() {
            Some(p) if p.made.is_some() => {
                p.dark = Tween::new(now, long, p.dark.value(), 0.0, Easing::EaseOutCubic);
                p.made.as_ref().unwrap().0.leave();
            }
            _ => self.builtin_shell.record_panel = None,
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        true
    }

    /// A press beside the bar closes it.
    pub(super) fn record_panel_button(&mut self, button: u32, pressed: bool) {
        let Some(l) = self.builtin_shell.record_panel_layer() else { return };
        // The pointer is busy with this very press, it cannot be asked.
        let (r, at) = (l.window_rect(), self.builtin_shell.record_panel.as_ref().map(|p| p.at).unwrap_or_default());
        if pressed && !l.contains(at.x as f32 + r.x, at.y as f32 + r.y) {
            self.leave_record_panel();
            return;
        }
        l.on_pointer_button(button, pressed);
        self.drain_record_panel();
    }

    fn drain_record_panel(&mut self) {
        let Some(l) = self.builtin_shell.record_panel_layer() else { return };
        let (actions, picked) = (l.take_actions(), l.take_picked());
        if let Some(id) = picked {
            self.record_choice(|c| c.app = Some(id));
            if let Some(l) = self.builtin_shell.record_panel_layer() {
                l.to_settings();
            }
        }
        for what in actions {
            match what.as_str() {
                "device" => self.record_choice(|c| c.device_audio = !c.device_audio),
                "microphone" => self.record_choice(|c| c.microphone = !c.microphone),
                "touches" => {
                    self.record_choice(|c| c.touches = !c.touches);
                    if self.recording.is_active() {
                        let on = self.builtin_shell.record_panel.as_ref().is_some_and(|p| p.choice.touches);
                        self.show_touches(on);
                    }
                }
                "selfie" => {
                    let on = self.builtin_shell.record_plan.selfie.is_none();
                    self.selfie_wanted(on);
                }
                "screen" => self.record_choice(|c| c.app = None),
                "app" => {
                    // The film of one program has nothing over it.
                    self.selfie_wanted(false);
                    self.record_choice(|c| c.app = c.app.or(c.apps.first().map(|a| a.id)));
                }
                "locked" => {
                    let lang = &self.wm.settings.locale.language;
                    let words = pick_in(lang, "Настройки звука нельзя изменить во время записи", "Can't change audio settings while recording", "Не можна змінити налаштування звуку під час запису");
                    self.hint_words(words.to_string());
                }
                "go" => {
                    let choice = self.builtin_shell.record_panel.as_ref().map(|p| p.choice.clone());
                    let selfie = self.builtin_shell.record_plan.selfie.take();
                    self.leave_record_panel();
                    self.builtin_shell.record_plan.selfie = selfie;
                    match choice {
                        Some(c) if !c.recording => self.recording_will_begin(c),
                        _ => self.toggle_screen_recording(),
                    }
                }
                _ => {
                    self.leave_record_panel();
                }
            }
        }
    }

    /// The camera over the recording comes or goes.
    pub(crate) fn selfie_wanted(&mut self, on: bool) {
        if on == self.builtin_shell.record_plan.selfie.is_some() {
            return;
        }
        if on {
            let run = std::process::Command::new("favor-camera")
                .arg("--selfie")
                .env("WAYLAND_DISPLAY", &self.socket_name)
                .env("XDG_SESSION_TYPE", "wayland")
                .env("XDG_CURRENT_DESKTOP", "favor")
                .stdin(std::process::Stdio::null())
                .spawn();
            match run {
                Ok(child) => self.builtin_shell.record_plan.selfie = Some(child),
                Err(err) => {
                    warn!(%err, "The camera does not start");
                    return;
                }
            }
            if let Some(words) = self.builtin_shell.record_panel_layer().map(|l| l.selfie_hint()) {
                self.hint_words(words);
            }
        } else if let Some(mut child) = self.builtin_shell.record_plan.selfie.take() {
            let there = self.wm.windows.iter().find(|w| w.pip.as_ref().is_some_and(|p| p.selfie.is_some())).map(|w| w.id);
            match there {
                Some(id) => {
                    let _ = self.wm_close_window(id);
                }
                None => {
                    let _ = child.kill();
                }
            }
            std::thread::spawn(move || {
                // The camera is let go in any case.
                for _ in 0..30 {
                    if !matches!(child.try_wait(), Ok(None)) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                let _ = child.kill();
                let _ = child.wait();
            });
        }
        let now: Duration = self.clock.now().into();
        let long = Duration::from_millis(if self.wm.animations_enabled() { 200 } else { 0 });
        if let Some(p) = self.builtin_shell.record_panel.as_mut().filter(|p| !p.choice.recording) {
            // The face is seen as it will be, and led to its place at once.
            p.dark = Tween::new(now, long, p.dark.value(), if on { 0.0 } else { 1.0 }, Easing::EaseOutCubic);
        }
        self.record_choice(|c| c.selfie = on);
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    fn record_choice(&mut self, change: impl FnOnce(&mut RecordChoice)) {
        let Some(panel) = self.builtin_shell.record_panel.as_mut() else { return };
        change(&mut panel.choice);
        if let Some((l, _)) = panel.made.as_ref() {
            l.say(&panel.choice);
        }
        self.mark_dirty();
    }

    /// The chip counts three seconds, then it begins.
    fn recording_will_begin(&mut self, choice: RecordChoice) {
        if let Some(id) = choice.app {
            let _ = self.wm_restore_window(id);
            let _ = self.wm_focus_window(id);
        }
        self.recording_does_not_begin();
        let at = Instant::now() + BEGINS_IN;
        let timer = Timer::from_duration(Duration::from_secs(1));
        let token = self.handle.insert_source(timer, |_, _, state| {
            let Some(at) = state.builtin_shell.record_plan.begins.as_ref().map(|b| b.0) else { return TimeoutAction::Drop };
            let now = Instant::now();
            if now < at {
                state.sync_recording_shell_ui();
                // The next whole second.
                let ms = at.duration_since(now).as_millis() as u64;
                return TimeoutAction::ToDuration(Duration::from_millis(ms.saturating_sub(1) % 1000 + 1));
            }
            if let Some((_, choice, _)) = state.builtin_shell.record_plan.begins.take() {
                state.recording_begins(choice);
            }
            TimeoutAction::Drop
        });
        match token {
            Ok(token) => self.builtin_shell.record_plan.begins = Some((at, choice, token)),
            Err(err) => warn!(%err, "The recording cannot be counted down"),
        }
        self.sync_recording_shell_ui();
    }

    fn recording_does_not_begin(&mut self) {
        if let Some((_, _, token)) = self.builtin_shell.record_plan.begins.take() {
            self.handle.remove(token);
            self.selfie_wanted(false);
            self.sync_recording_shell_ui();
        }
    }

    fn recording_begins(&mut self, choice: RecordChoice) {
        if self.is_session_locked() {
            self.selfie_wanted(false);
            self.sync_recording_shell_ui();
            return;
        }
        let output_name = self.primary_output().map(|o| o.name()).unwrap_or_default();
        let target = match choice.app.and_then(|id| self.wm.window_by_id(id)) {
            Some(w) => RecordTarget::Window { window_id: w.id, output_name: self.wm_output_of_window(&w.window).map_or(output_name, |o| o.name()) },
            None => RecordTarget::Output { output_name, crop: None },
        };
        let whole = choice.app.is_none();
        let sound = crate::screenshot::RecordSound { microphone: choice.microphone, device: choice.device_audio };
        // The mouse belongs to it as everywhere.
        let pointer = self.wm.settings.screenshot.record_pointer;
        use favor_config::sound::{event, play};
        if sound == Default::default() {
            play(event::RECORDING_START);
        }
        match self.start_screen_recording_with(target, pointer, None, sound) {
            Ok(_) => self.show_touches(whole && choice.touches),
            Err(err) => {
                warn!(%err, "Failed to start screen recording");
                self.selfie_wanted(false);
                self.sync_recording_shell_ui();
                self.push_recording_error_notification(&err);
            }
        }
    }

    /// The page of a finished recording (`setupSmallScreenPostRecordings`).
    pub(super) fn open_recorded(&mut self, film: &Path) {
        let mut words = vec!["favor-media".to_string(), "--recording".to_string(), film.to_string_lossy().into_owned()];
        let catalog = self.builtin_shell.dock().map(|d| d.catalog()).unwrap_or_default();
        if let Some(editor) = catalog.iter().find(|a| a.categories.iter().any(|c| c == "AudioVideoEditing") && !a.exec.is_empty()) {
            words.push("--editor".to_string());
            words.extend(editor.exec.iter().cloned());
        }
        self.spawn_shell_command(&words);
    }

    pub(crate) fn show_touches(&mut self, on: bool) {
        self.wm.spots = Spots { wanted: on, list: Vec::new() };
        self.mark_dirty();
    }

    /// Seconds until the recording begins.
    pub(super) fn recording_begins_in(&self) -> Option<u64> {
        self.builtin_shell.record_plan.begins.as_ref().map(|b| left(b.0, Instant::now()).max(1))
    }

    pub(crate) fn spot_touched(&mut self, slot: TouchSlot, at: Point<f64, Logical>) {
        if self.wm.spots.wanted {
            self.wm.spots.touch(slot, at);
            self.mark_dirty();
        }
    }

    /// `None`: all of them.
    pub(crate) fn spot_lifted(&mut self, slot: Option<TouchSlot>) {
        if self.wm.spots.wanted {
            self.wm.spots.lift(slot, Instant::now());
            self.mark_dirty();
        }
    }

    pub(super) fn tidy_spots(&mut self) {
        self.wm.spots.tidy(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spot_follows_the_finger_and_fades_when_it_is_lifted() {
        let (a, b) = (TouchSlot::from(Some(1)), TouchSlot::from(Some(2)));
        let now = Instant::now();
        let mut s = Spots { wanted: true, ..Default::default() };
        s.touch(a, (10.0, 10.0).into());
        s.touch(a, (20.0, 12.0).into());
        s.touch(b, (90.0, 90.0).into());
        assert!(s.list.len() == 2 && s.list[0].at == (20.0, 12.0).into() && !s.fade());
        s.lift(Some(a), now);
        assert!(s.fade() && (s.list[0].alpha(now + SPOT_FADES / 2) - 0.5).abs() < 0.01 && s.list[1].alpha(now) == 1.0);
        // The same finger again is another spot.
        s.touch(a, (50.0, 50.0).into());
        assert_eq!(s.list.len(), 3);
        s.tidy(now + SPOT_FADES);
        assert_eq!(s.list.len(), 2);
        s.lift(None, now);
        s.tidy(now + SPOT_FADES);
        assert!(s.list.is_empty());
    }

    #[test]
    fn the_seconds_are_counted_down_to_one() {
        let now = Instant::now();
        let at = now + BEGINS_IN;
        assert_eq!([0, 1, 1000, 1500, 2000, 2999].map(|ms| left(at, now + Duration::from_millis(ms))), [3, 3, 2, 2, 1, 1]);
    }
}
