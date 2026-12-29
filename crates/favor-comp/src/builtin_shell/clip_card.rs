//! Tablet mode: what was just copied waits in the corner of the screen, to be shared or edited.
//!
//! Ported from the Android Open Source Project (Apache License 2.0), SystemUI `ClipboardListener`
//! and `ClipboardOverlayController`: over the keyboard it is only a sign that opens into the card,
//! a touch beside it or six seconds send it away, and so does a taken screenshot.

use std::time::Instant;

use favor_shell::clip_card::{ClipCardLayer, Copied};

use super::*;
use crate::clip_history::Kind;

const STAYS: Duration = Duration::from_secs(6);
/// Wide enough for the picture in the card on any screen.
const PICTURE: u32 = 320;

/// What the card is about, to be shared and edited.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Source {
    Entry(u64, Kind),
    Files(Vec<PathBuf>),
    Secret,
}

pub(super) struct ClipCard {
    what: Copied,
    source: Source,
    touched: Instant,
    /// How much of the screen the keyboard takes.
    keys: f32,
    made: Option<(ClipCardLayer, LayerBacking)>,
}

/// A small picture for the card, its colours multiplied by the alpha.
fn small_picture(png: &[u8]) -> Option<Copied> {
    let img = image::load_from_memory(png).ok()?;
    let (w, h) = (img.width().max(1), img.height().max(1));
    let to_w = w.min(PICTURE);
    let to_h = (u64::from(h) * u64::from(to_w) / u64::from(w)).clamp(1, 960) as u32;
    let mut rgba = img.thumbnail_exact(to_w, to_h).into_rgba8().into_raw();
    for px in rgba.chunks_exact_mut(4) {
        let a = u16::from(px[3]);
        px[..3].iter_mut().for_each(|c| *c = (u16::from(*c) * a / 255) as u8);
    }
    Some(Copied::Image { width: to_w, height: to_h, rgba })
}

/// Copied files also say their names as a text, a line for each.
fn files_of(what: &Copied) -> Option<Vec<PathBuf>> {
    let Copied::Text(names) = what else { return None };
    let files: Vec<PathBuf> = names.lines().filter(|l| !l.is_empty()).map(|l| favor_fileops::xbel::file_uri_to_path(l).unwrap_or_else(|| l.into())).collect();
    (!files.is_empty() && files.iter().all(|f| f.is_absolute())).then_some(files)
}

impl BuiltinShell {
    pub(super) fn clip_card_layer(&self) -> Option<&ClipCardLayer> {
        self.clip_card.as_ref()?.made.as_ref().map(|m| &m.0)
    }

    pub(super) fn clip_card_moves(&self) -> bool {
        self.clip_card.as_ref().is_some_and(|c| c.made.as_ref().is_none_or(|(l, _)| l.is_leaving() || l.has_active_animations()))
    }

    pub(super) fn clip_card_needs_redraw(&self) -> bool {
        self.clip_card.as_ref().is_some_and(|c| c.made.as_ref().is_none_or(|(l, _)| l.needs_redraw()))
    }

    pub fn is_clip_card_shown(&self) -> bool {
        self.clip_card_layer().is_some_and(|l| !l.is_leaving())
    }

    /// The sign over the keyboard, not the whole card.
    pub fn is_clip_card_small(&self) -> bool {
        self.clip_card_layer().is_some_and(|l| l.is_small())
    }

    pub(super) fn prepare_clip_card<R: FavorRenderer>(&mut self, (w, h, scale): (u32, u32, f32), settings: &favor_config::Settings, renderer: &mut R) {
        let Some(card) = self.clip_card.as_mut() else { return };
        if card.made.as_ref().is_some_and(|(l, b)| l.is_gone() || !b.matches_gles_context(renderer.as_gles_renderer_mut())) {
            self.clip_card = None;
            return;
        }
        if card.made.is_none() {
            let made = 'made: {
                if let Some(gles) = renderer.as_gles_renderer_mut() {
                    let ctx_id = gles.context_id();
                    let egl_ctx = gles.egl_context();
                    let r = ClipCardLayer::new_gl(egl_ctx.display(), egl_ctx, (w, h, scale), card.keys, settings, &card.what);
                    // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                    let _ = unsafe { egl_ctx.make_current() };
                    if let Ok(l) = r {
                        let rect = rectf_to_logical(l.window_rect());
                        break 'made Some((l, LayerBacking::new_gles(ctx_id, rect)));
                    }
                }
                ClipCardLayer::new_software((w, h, scale), card.keys, settings, &card.what).ok().map(|l| {
                    let backing = LayerBacking::new_software(l.physical_size(), rectf_to_logical(l.window_rect()));
                    (l, backing)
                })
            };
            let Some(made) = made else {
                self.clip_card = None;
                return;
            };
            made.0.show();
            card.made = Some(made);
        }
        let Some((layer, backing)) = card.made.as_mut() else { return };
        let resized = layer.resize_output(w, h, scale, card.keys);
        backing.set_logical_rect(rectf_to_logical(layer.window_rect()));
        render_layer_backing(layer, backing, renderer, resized, "ClipCard");
    }

    pub fn render_clip_card_elements<R>(&self, output: &Output, primary_name: Option<&str>, renderer: &mut R) -> Vec<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let Some((_, backing)) = self.clip_card.as_ref().and_then(|c| c.made.as_ref()) else { return Vec::new() };
        if self.is_locked() || !self.is_panel_output(output, primary_name) {
            return Vec::new();
        }
        let scale = Scale::from(output.current_scale().fractional_scale());
        backing.render_element(renderer, scale, Point::from((0, 0))).into_iter().collect()
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// A program copied something that is not kept (a secret), or the copy is read and told of later.
    /// The history hears of it either way.
    pub(crate) fn clip_copied(&mut self, mimes: &[String], x11: bool) -> Option<(String, std::os::fd::OwnedFd)> {
        let wanted = self.shot_card_wanted();
        if x11 && !wanted {
            return None;
        }
        let Some((mime, kind)) = crate::clip_history::pick_mime(mimes) else {
            let secret = mimes.iter().any(|m| m == "x-kde-passwordManagerHint" || m == "application/x-favor-sensitive");
            if secret && wanted {
                self.show_clip_card(Copied::Hidden, Source::Secret);
            }
            return None;
        };
        let of_files = mimes.iter().any(|m| m == "text/uri-list" || m == "x-special/gnome-copied-files");
        let (tx, rx) = smithay::reexports::calloop::channel::channel::<(u64, Copied)>();
        let hears = wanted
            && self
                .handle
                .insert_source(rx, move |event, _, state| {
                    if let smithay::reexports::calloop::channel::Event::Msg((id, what)) = event {
                        // Windows programs offer the same again and again.
                        if !(x11 && state.builtin_shell.clip_card_last == Some(id)) {
                            let source = files_of(&what).filter(|_| of_files).map_or(Source::Entry(id, kind), Source::Files);
                            let what = if matches!(source, Source::Files(_)) { Copied::Else } else { what };
                            state.show_clip_card(what, source);
                        }
                    }
                })
                .is_ok();
        let fd = crate::clip_history::capture(self.clip_history.clone(), kind, move |id, bytes| {
            if hears {
                let what = match kind {
                    Kind::Text => Some(Copied::Text(String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).into_owned())),
                    Kind::Image => small_picture(bytes),
                };
                let _ = tx.send((id, what.unwrap_or(Copied::Else)));
            }
        })?;
        Some((mime, fd))
    }

    /// Files were copied on the desktop or in Files.
    pub(crate) fn clip_files_copied(&mut self, uris: &[String]) {
        let files: Vec<PathBuf> = uris.iter().filter_map(|u| favor_fileops::xbel::file_uri_to_path(u)).collect();
        if !files.is_empty() {
            self.show_clip_card(Copied::Else, Source::Files(files));
        }
    }

    #[doc(hidden)]
    pub fn clip_card_for_tests(&mut self, what: Copied) {
        self.show_clip_card(what, Source::Secret);
    }

    pub(crate) fn show_clip_card(&mut self, what: Copied, source: Source) {
        if !self.shot_card_wanted() {
            return;
        }
        let keys = self.clip_card_keys();
        self.builtin_shell.clip_card_last = if let Source::Entry(id, _) = source { Some(id) } else { None };
        // The same once more: it only stays longer.
        let same = self.builtin_shell.is_clip_card_shown() && self.builtin_shell.clip_card.as_ref().is_some_and(|c| c.what == what && c.source == source);
        if same {
            self.clip_card_touched();
            return;
        }
        self.leave_shot_card();
        let new = self.builtin_shell.clip_card.is_none();
        self.builtin_shell.clip_card = Some(ClipCard { what, source, touched: Instant::now(), keys, made: None });
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        if new {
            self.arm_clip_card();
        }
    }

    fn arm_clip_card(&mut self) {
        let _ = self.handle.insert_source(Timer::from_duration(STAYS), |_, _, state| {
            let Some(card) = state.builtin_shell.clip_card.as_mut() else { return TimeoutAction::Drop };
            if card.made.as_ref().is_some_and(|(l, _)| l.is_held()) {
                card.touched = Instant::now();
            }
            let left = STAYS.saturating_sub(card.touched.elapsed());
            if left.is_zero() {
                state.leave_clip_card();
                // One that comes meanwhile is waited for as well.
                return TimeoutAction::ToDuration(Duration::from_secs(1));
            }
            TimeoutAction::ToDuration(left.max(Duration::from_millis(50)))
        });
    }

    pub(super) fn clip_card_touched(&mut self) {
        if let Some(c) = self.builtin_shell.clip_card.as_mut() {
            c.touched = Instant::now();
        }
    }

    /// The keyboard came or went: the card stands on it.
    pub(crate) fn clip_card_follows(&mut self) {
        if self.builtin_shell.clip_card.is_none() {
            return;
        }
        let keys = self.clip_card_keys();
        if let Some(c) = self.builtin_shell.clip_card.as_mut().filter(|c| c.keys != keys) {
            c.keys = keys;
            self.mark_dirty();
        }
    }

    pub(crate) fn leave_clip_card(&mut self) {
        if !self.builtin_shell.is_clip_card_shown() {
            return;
        }
        if let Some(l) = self.builtin_shell.clip_card_layer() {
            l.leave();
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
    }

    /// A press anywhere: beside the card it goes.
    pub(crate) fn clip_card_pressed(&mut self, at: Point<f64, Logical>) {
        let geo = self.builtin_shell.last_output_geo;
        let at = at - geo.loc.to_f64();
        if self.builtin_shell.clip_card_layer().is_some_and(|l| !l.is_leaving() && !l.contains(at.x as f32, at.y as f32)) {
            self.leave_clip_card();
        }
    }

    pub(super) fn drain_clip_card(&mut self) {
        let Some(card) = self.builtin_shell.clip_card.as_ref() else { return };
        let actions = self.builtin_shell.clip_card_layer().map(|l| l.take_actions()).unwrap_or_default();
        let source = card.source.clone();
        for what in actions {
            if what == "open" {
                if let Some(l) = self.builtin_shell.clip_card_layer() {
                    l.open();
                }
                self.mark_dirty();
                continue;
            }
            let argv = match (&source, what.as_str()) {
                (Source::Files(files), "share") => std::iter::once("favor-share".to_string()).chain(files.iter().map(|f| f.to_string_lossy().into_owned())).collect(),
                (Source::Entry(id, kind), _) => {
                    let Some((path, bytes)) = self.clip_history.lock().ok().and_then(|h| {
                        let path = h.entries().iter().find(|e| e.id == *id).map(|e| h.path_of(e))?;
                        Some((path, h.content(*id)?.1))
                    }) else {
                        continue;
                    };
                    let name = path.to_string_lossy().into_owned();
                    let text = String::from_utf8_lossy(&bytes);
                    match (what.as_str(), kind) {
                        // A page of the web goes as a link, everything else as a file.
                        ("share", Kind::Text) if text.trim().starts_with("http") && !text.trim().contains(char::is_whitespace) => vec!["favor-share".into(), text.trim().to_string()],
                        ("share", _) => vec!["favor-share".into(), name],
                        ("edit", Kind::Text) => vec!["favor-clip".into(), "--edit".into(), id.to_string()],
                        ("edit", Kind::Image) => vec!["favor-capture".into(), name],
                        _ => continue,
                    }
                }
                _ => continue,
            };
            self.spawn_shell_command(&argv);
            self.leave_clip_card();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_made_small_and_keeps_its_shape() {
        let img = image::RgbaImage::from_pixel(1000, 500, image::Rgba([200, 100, 50, 128]));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let Some(Copied::Image { width, height, rgba }) = small_picture(png.get_ref()) else { panic!() };
        assert_eq!((width, height), (320, 160));
        assert_eq!(rgba[..4], [100, 50, 25, 128]);
        assert!(small_picture(b"no picture").is_none());
    }
}
