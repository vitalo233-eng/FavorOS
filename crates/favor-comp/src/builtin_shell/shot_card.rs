//! Tablet mode: a taken screenshot flies to the corner of the screen and waits there with its
//! buttons.
//!
//! Ported from the Android Open Source Project (Apache License 2.0), SystemUI
//! `ScreenshotAnimationController`: the flash comes in 133 ms, on its way out the picture goes to
//! its place, sideways and in size quicker (234 ms) than down (500 ms).

use std::time::Instant;

use favor_shell::shot_card::{rounded, ShotCardLayer};

use super::*;
use crate::screenshot::Picture;

const FLASH_IN: f32 = 0.133;
const FLASH_OUT: f32 = 0.217;
const ACROSS: f32 = 0.234;
const DOWN: f32 = 0.500;
/// The card goes when nobody has touched it for so long.
const STAYS: Duration = Duration::from_secs(6);

/// `fast_out_slow_in`: the curve through (0.4, 0) and (0.2, 1).
fn curve(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    let at = |t: f32, a: f32, b: f32| 3.0 * a * t * (1.0 - t) * (1.0 - t) + 3.0 * b * t * t * (1.0 - t) + t * t * t;
    let (mut low, mut high) = (0.0f32, 1.0f32);
    for _ in 0..16 {
        let t = (low + high) / 2.0;
        if at(t, 0.4, 0.2) < x { low = t } else { high = t }
    }
    at((low + high) / 2.0, 0.0, 1.0)
}

/// How white the screen is, and where the picture is on its way from `from` to `to`, `t` seconds
/// after the shot.
fn flight(t: f32, from: Rectangle<f64, Logical>, to: Rectangle<f64, Logical>) -> (f32, Option<Rectangle<f64, Logical>>) {
    if t < FLASH_IN {
        return (curve(t / FLASH_IN), None);
    }
    let t = t - FLASH_IN;
    let (across, down) = (f64::from(curve(t / ACROSS)), f64::from(curve(t / DOWN)));
    let lerp = |a: f64, b: f64, k: f64| a + (b - a) * k;
    let (w, h) = (lerp(from.size.w, to.size.w, across), lerp(from.size.h, to.size.h, across));
    let x = lerp(from.loc.x + from.size.w / 2.0, to.loc.x + to.size.w / 2.0, across);
    let y = lerp(from.loc.y + from.size.h / 2.0, to.loc.y + to.size.h / 2.0, down);
    let at = Rectangle::new((x - w / 2.0, y - h / 2.0).into(), (w, h).into());
    (1.0 - curve(t / FLASH_OUT), (t < DOWN).then_some(at))
}

pub(super) struct ShotCard {
    path: PathBuf,
    /// The program that may be scrolled for more of it.
    more: Option<u64>,
    picture: Picture,
    /// The monitor it was taken from, and what of it.
    output: String,
    from: Option<Rectangle<i32, Logical>>,
    since: Instant,
    touched: Instant,
    animated: bool,
    made: Option<Made>,
    flash: SolidColorBuffer,
    at: Option<Rectangle<f64, Logical>>,
}

struct Made {
    layer: ShotCardLayer,
    backing: LayerBacking,
    buffer: MemoryRenderBuffer,
    shown: bool,
}

impl ShotCard {
    fn is_moving(&self) -> bool {
        self.made.as_ref().is_none_or(|m| {
            m.layer.is_leaving() || m.layer.has_active_animations() || (self.animated && self.since.elapsed().as_secs_f32() < FLASH_IN + DOWN + 0.05)
        })
    }
}

impl BuiltinShell {
    pub(super) fn shot_card_moves(&self) -> bool {
        self.shot_card.as_ref().is_some_and(ShotCard::is_moving)
    }

    pub(super) fn shot_card_needs_redraw(&self) -> bool {
        self.shot_card.as_ref().is_some_and(|c| c.made.as_ref().is_none_or(|m| m.layer.needs_redraw()))
    }

    pub(super) fn shot_card_layer(&self) -> Option<&ShotCardLayer> {
        self.shot_card.as_ref()?.made.as_ref().map(|m| &m.layer)
    }

    /// A card to look at and to press.
    pub fn is_shot_card_shown(&self) -> bool {
        self.shot_card_layer().is_some_and(|l| !l.is_leaving())
    }

    pub(super) fn prepare_shot_card<R: FavorRenderer>(&mut self, (w, h, scale): (u32, u32, f32), settings: &favor_config::Settings, renderer: &mut R) {
        let Some(card) = self.shot_card.as_mut() else { return };
        if card.made.as_ref().is_some_and(|m| m.layer.is_gone() || !m.backing.matches_gles_context(renderer.as_gles_renderer_mut())) {
            self.shot_card = None;
            return;
        }
        if card.made.is_none() {
            let shown = (card.picture.width, card.picture.height, &card.picture.rgba[..]);
            let made = 'made: {
                if let Some(gles) = renderer.as_gles_renderer_mut() {
                    let ctx_id = gles.context_id();
                    let egl_ctx = gles.egl_context();
                    let r = ShotCardLayer::new_gl(egl_ctx.display(), egl_ctx, (w, h, scale), settings, shown);
                    // SAFETY: restore Smithay's EGL context on the main thread after Slint init.
                    let _ = unsafe { egl_ctx.make_current() };
                    if let Ok(l) = r {
                        let rect = rectf_to_logical(l.window_rect());
                        break 'made Some((l, LayerBacking::new_gles(ctx_id, rect)));
                    }
                }
                ShotCardLayer::new_software((w, h, scale), settings, shown).ok().map(|l| {
                    let backing = LayerBacking::new_software(l.physical_size(), rectf_to_logical(l.window_rect()));
                    (l, backing)
                })
            };
            let Some((layer, backing)) = made else {
                self.shot_card = None;
                return;
            };
            let size = Size::<i32, BufferCoord>::from((shown.0 as i32, shown.1 as i32));
            let buffer = MemoryRenderBuffer::from_slice(shown.2, Fourcc::Abgr8888, size, 1, Transform::Normal, None);
            // The making of it is not a part of the movement.
            card.since = Instant::now();
            card.made = Some(Made { layer, backing, buffer, shown: false });
        }
        let Some(made) = card.made.as_mut() else { return };
        let resized = made.layer.resize_output(w, h, scale);
        made.backing.set_logical_rect(rectf_to_logical(made.layer.window_rect()));

        let t = if card.animated { card.since.elapsed().as_secs_f32() } else { f32::MAX };
        let screen = Rectangle::from_size((w as i32, h as i32).into());
        let p = made.layer.picture_rect();
        let to = Rectangle::new((f64::from(p.x), f64::from(p.y)).into(), (f64::from(p.w), f64::from(p.h)).into());
        let (white, at) = flight(t, card.from.unwrap_or(screen).to_f64(), to);
        card.flash.update(card.from.unwrap_or(screen).size, [white, white, white, white]);
        card.at = at;
        if t >= FLASH_IN && !made.shown {
            made.shown = true;
            made.layer.show(card.more.is_some());
        }
        if made.shown && at.is_none() {
            made.layer.land();
        }
        if made.shown {
            render_layer_backing(&mut made.layer, &mut made.backing, renderer, resized, "ShotCard");
        }
    }

    /// From the front to the back: the white, the picture on its way, the card.
    pub fn render_shot_card_elements<R>(
        &self,
        output: &Output,
        primary_name: Option<&str>,
        renderer: &mut R,
    ) -> Vec<OutputRenderElements<R, WindowRenderElement<R>>>
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        let mut elements = Vec::new();
        let Some((card, made)) = self.shot_card.as_ref().and_then(|c| Some((c, c.made.as_ref()?))).filter(|_| !self.is_locked()) else {
            return elements;
        };
        let scale = Scale::from(output.current_scale().fractional_scale());
        let panel = self.is_panel_output(output, primary_name);
        if output.name() == card.output {
            if card.flash.color().a() > 0.004 {
                let at = card.from.map(|r| r.loc).unwrap_or_default().to_physical_precise_round(scale);
                elements.push(OutputRenderElements::Solid(SolidColorRenderElement::from_buffer(&card.flash, at, scale, 1.0, Kind::Unspecified)));
            }
            // Taken from another monitor it does not cross over: there is only the flash there.
            if let Some(at) = card.at.filter(|_| panel) {
                let src = Rectangle::from_size((f64::from(card.picture.width), f64::from(card.picture.height)).into());
                let size = Some(at.size.to_i32_round());
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(renderer, at.loc.to_physical(scale), &made.buffer, None, Some(src), size, Kind::Unspecified) {
                    elements.push(OutputRenderElements::Memory(e));
                }
            }
        }
        if panel && made.shown {
            elements.extend(made.backing.render_element(renderer, scale, Point::from((0, 0))));
        }
        elements
    }
}

impl<BackendData: Backend + 'static> FavorState<BackendData> {
    /// A taken screenshot goes to the corner, a card before it makes room.
    pub fn show_shot_card(&mut self, path: PathBuf, mut picture: Picture, output: &str, from: Option<Rectangle<i32, Logical>>) {
        self.leave_clip_card();
        let screen = self.builtin_shell.last_output_geo.size;
        rounded(&mut picture.rgba, picture.width, picture.height, (screen.w as f32, screen.h as f32));
        let now = Instant::now();
        let new = self.builtin_shell.shot_card.is_none();
        self.builtin_shell.shot_card = Some(ShotCard {
            path,
            more: self.long_shot_window(output),
            picture,
            output: output.to_string(),
            from,
            since: now,
            touched: now,
            animated: self.wm.animations_enabled(),
            made: None,
            flash: SolidColorBuffer::new((1, 1), [0.0; 4]),
            at: None,
        });
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        if new {
            self.arm_shot_card(STAYS);
        }
    }

    fn arm_shot_card(&mut self, after: Duration) {
        let _ = self.handle.insert_source(Timer::from_duration(after), |_, _, state| {
            let Some(card) = state.builtin_shell.shot_card.as_mut() else { return TimeoutAction::Drop };
            if card.made.as_ref().is_some_and(|m| m.layer.is_held()) {
                card.touched = Instant::now();
            }
            let left = STAYS.saturating_sub(card.touched.elapsed());
            if left.is_zero() {
                state.leave_shot_card();
                // One that comes meanwhile is waited for as well.
                return TimeoutAction::ToDuration(Duration::from_secs(1));
            }
            TimeoutAction::ToDuration(left.max(Duration::from_millis(50)))
        });
    }

    pub(super) fn shot_card_touched(&mut self) {
        if let Some(c) = self.builtin_shell.shot_card.as_mut() {
            c.touched = Instant::now();
        }
    }

    /// Away with the card, also by "back". `false`: there was none.
    pub(crate) fn leave_shot_card(&mut self) -> bool {
        if !self.builtin_shell.is_shot_card_shown() {
            return false;
        }
        if let Some(l) = self.builtin_shell.shot_card_layer() {
            l.leave();
        }
        self.schedule_pointer_focus_refresh();
        self.mark_dirty();
        true
    }

    pub(super) fn drain_shot_card(&mut self) {
        let Some(card) = self.builtin_shell.shot_card.as_ref() else { return };
        let (path, more, output) = (card.path.clone(), card.more, card.output.clone());
        let (path, actions) = (path, card.made.as_ref().map(|m| m.layer.take_actions()).unwrap_or_default());
        let name = path.to_string_lossy().into_owned();
        for what in actions {
            match what.as_str() {
                "share" => self.spawn_shell_command(&["favor-share".to_string(), name.clone()]),
                "edit" => self.spawn_shell_command(&["favor-capture".to_string(), name.clone()]),
                "open" => self.spawn_shell_command(&["favor-viewer".to_string(), name.clone()]),
                "more" => {
                    if let Some(window) = more {
                        self.begin_long_shot(window, &output, path.clone());
                    }
                }
                "copy" => self.copy_png_file_to_clipboard(&path),
                "delete" => {
                    if let Some(desk) = self.builtin_shell.desktop_mut() {
                        desk.trash_paths(vec![path.clone()]);
                    }
                }
                _ => continue,
            }
            self.leave_shot_card();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_starts_as_the_screen_and_ends_in_its_place() {
        let screen = Rectangle::<f64, Logical>::from_size((411.0, 915.0).into());
        let to = Rectangle::new((16.0, 633.0).into(), (80.0, 178.0).into());
        let (white, at) = flight(0.0, screen, to);
        assert!(white < 1e-3 && at.is_none());
        let (white, at) = flight(FLASH_IN, screen, to);
        assert!(white > 0.99 && (at.unwrap().size.w - 411.0).abs() < 0.5);
        // Small already, still on its way down.
        let (white, at) = flight(FLASH_IN + ACROSS, screen, to);
        let at = at.unwrap();
        assert!(white < 0.01 && (at.size.w - 80.0).abs() < 0.5 && (at.loc.x - 16.0).abs() < 0.5);
        assert!(at.loc.y > 480.0 && at.loc.y < 632.0, "{at:?}");
        assert_eq!(flight(FLASH_IN + DOWN, screen, to).1, None);
        assert!((curve(0.5) - 0.78).abs() < 0.02 && curve(0.0) < 1e-3 && curve(1.0) > 0.999);
    }
}
