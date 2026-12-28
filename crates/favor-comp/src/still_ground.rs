//! What lies still at the bottom of the screen (wallpaper, desktop, dimming) becomes one picture
//! while something large moves above it, so that a frame draws one layer there and not all of them.

use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::{Element, Id};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Color32F, ContextId, Offscreen, Renderer, Texture};
use smithay::utils::{Buffer as BufferCoord, Logical, Physical, Rectangle, Scale, Size};

use crate::background::CachedWallpaperElement;
use crate::render::{FavorRenderer, OutputRenderElements};
use crate::shell::WindowRenderElement;

/// Frames for which the layers have to lie still before they are drawn into one.
const STILL_FROM: u8 = 3;
/// The picture's memory is given back when nothing has needed it for so long.
const KEEP: Duration = Duration::from_secs(5);

/// A layer as it was seen in a frame; the same again means the same picture.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    id: Id,
    commit: CommitCounter,
    place: Rectangle<i32, Physical>,
    part: Rectangle<f64, BufferCoord>,
    alpha: f32,
}

impl Seen {
    fn of(e: &impl Element, scale: Scale<f64>) -> Self {
        Self { id: e.id().clone(), commit: e.current_commit(), place: e.geometry(scale), part: e.src(), alpha: e.alpha() }
    }
}

/// Which layers have lain still, counted from the lowest.
#[derive(Debug, Default)]
struct Steady {
    seen: Vec<(Seen, u8)>,
}

impl Steady {
    /// Takes the layers of a new frame, the lowest first.
    fn look(&mut self, now: impl Iterator<Item = Seen>) {
        let mut same = true;
        let mut at = 0;
        for seen in now {
            let frames = match self.seen.get(at) {
                Some((before, n)) if same && *before == seen => n.saturating_add(1),
                _ => {
                    same = false;
                    0
                }
            };
            match self.seen.get_mut(at) {
                Some(slot) => *slot = (seen, frames),
                None => self.seen.push((seen, frames)),
            }
            at += 1;
        }
        self.seen.truncate(at);
    }

    /// How many of the lowest layers have lain still for at least `frames`.
    fn still(&self, frames: u8) -> usize {
        self.seen.iter().take_while(|(_, n)| *n >= frames).count()
    }
}

#[derive(Debug)]
struct Picture {
    context: ContextId<GlesTexture>,
    texture: GlesTexture,
    /// Layers in it; none: only the memory is kept.
    layers: usize,
    clear: Color32F,
    id: Id,
    commit: CommitCounter,
    used: Instant,
}

#[derive(Debug, Default)]
pub struct StillGround {
    steady: Steady,
    /// Where the first layer of others, just above ours, was.
    above: Option<Rectangle<i32, Physical>>,
    picture: Option<Picture>,
}

impl StillGround {
    /// Puts the picture in the place of the layers that lie still in `elements` (the uppermost
    /// first). `scale` is that of the output, `size` its picture's size.
    pub fn apply<R>(
        &mut self,
        renderer: &mut R,
        elements: &mut Vec<OutputRenderElements<R, WindowRenderElement<R>>>,
        area: Size<i32, Logical>,
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        clear: Color32F,
    )
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        // Programs' surfaces stay outside: they are told when their picture was shown.
        let own = elements.iter().rev().take_while(|e| is_ours(e)).count();
        let first = elements.len() - own;
        self.steady.look(elements[first..].iter().rev().map(|e| Seen::of(e, scale)));

        let above = first.checked_sub(1).map(|i| elements[i].geometry(scale));
        let carried = above != self.above && above.is_some_and(|r| large(r, size));
        self.above = above;

        let now = Instant::now();
        let context = renderer.as_gles_renderer_mut().map(|g| g.context_id());
        if self.picture.as_ref().is_some_and(|p| Some(&p.context) != context.as_ref() || p.size() != size) {
            self.picture = None;
        }
        let drawn = self.picture.as_ref().filter(|p| p.clear == clear).map_or(0, |p| p.layers);
        let still = self.steady.still(STILL_FROM);
        // What was drawn holds only as long as all of its layers are the same as in the last frame.
        let holds = drawn > 0 && self.steady.still(STILL_FROM) >= drawn;
        // Only while something large above changes: a clock or a pointer is cheap as it is.
        let moves = own > still && self.steady.seen[still].1 == 0 && large(self.steady.seen[still].0.place, size)
            || own == still && carried;
        if still >= 2 && moves && (!holds || still > drawn) {
            self.draw(renderer, &elements[elements.len() - still..], still, size, scale, clear);
        } else if !holds {
            if let Some(p) = self.picture.as_mut() {
                p.layers = 0;
            }
        }
        match self.picture.as_mut() {
            Some(p) if p.layers > 0 => {
                p.used = now;
                let e = CachedWallpaperElement::new(p.texture.clone(), p.id.clone(), p.commit, Rectangle::from_size(area), size);
                elements.truncate(elements.len() - p.layers);
                elements.push(OutputRenderElements::CachedWallpaper(e));
            }
            Some(p) if now.duration_since(p.used) > KEEP => self.picture = None,
            _ => {}
        }
    }

    fn draw<R>(
        &mut self,
        renderer: &mut R,
        layers: &[OutputRenderElements<R, WindowRenderElement<R>>],
        count: usize,
        size: Size<i32, Physical>,
        scale: Scale<f64>,
        clear: Color32F,
    )
    where
        R: FavorRenderer,
        R::TextureId: Clone + Send + Texture + 'static,
    {
        if self.picture.is_none() {
            let Some(gles) = renderer.as_gles_renderer_mut() else { return };
            let buffer = Size::<i32, BufferCoord>::from((size.w, size.h));
            let made: Result<GlesTexture, _> = Offscreen::<GlesTexture>::create_buffer(gles as &mut GlesRenderer, Fourcc::Abgr8888, buffer);
            let Ok(texture) = made else { return };
            self.picture = Some(Picture {
                context: gles.context_id(),
                texture,
                layers: 0,
                clear,
                id: Id::new(),
                commit: CommitCounter::default(),
                used: Instant::now(),
            });
        }
        let Some(p) = self.picture.as_mut() else { return };
        let done = renderer.render_elements_to_gles_texture(&mut p.texture, size, scale, layers, clear);
        p.layers = if done { count } else { 0 };
        p.clear = clear;
        p.commit.increment();
    }
}

impl Picture {
    fn size(&self) -> Size<i32, Physical> {
        let s = self.texture.size();
        (s.w, s.h).into()
    }
}

/// At least a quarter of the screen.
fn large(place: Rectangle<i32, Physical>, size: Size<i32, Physical>) -> bool {
    place
        .intersection(Rectangle::from_size(size))
        .is_some_and(|r| i64::from(r.size.w) * i64::from(r.size.h) * 4 >= i64::from(size.w) * i64::from(size.h))
}

fn is_ours<R>(e: &OutputRenderElements<R, WindowRenderElement<R>>) -> bool
where
    R: FavorRenderer,
    R::TextureId: Clone + Send + Texture + 'static,
{
    matches!(
        e,
        OutputRenderElements::CachedWallpaper(_)
            | OutputRenderElements::WallpaperImage(_)
            | OutputRenderElements::ShellTexture(_)
            | OutputRenderElements::Solid(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(id: &Id, commit: usize) -> Seen {
        Seen {
            id: id.clone(),
            commit: CommitCounter::from(commit),
            place: Rectangle::from_size((100, 200).into()),
            part: Rectangle::from_size((100.0, 200.0).into()),
            alpha: 1.0,
        }
    }

    #[test]
    fn layers_that_lie_still_are_counted_from_below() {
        let ids = [Id::new(), Id::new(), Id::new()];
        let mut s = Steady::default();
        for frame in 0..5 {
            // The wallpaper and the desktop rest, the sheet above moves.
            s.look([seen(&ids[0], 7), seen(&ids[1], 1), seen(&ids[2], frame)].into_iter());
        }
        assert_eq!((s.still(STILL_FROM), s.still(4), s.still(5)), (2, 2, 0));
        assert_eq!(s.seen[2].1, 0);
        // The lowest changes: nothing above it may be kept with it.
        s.look([seen(&ids[0], 8), seen(&ids[1], 1), seen(&ids[2], 4)].into_iter());
        assert_eq!(s.still(1), 0);
        // One layer fewer, and another one in its place.
        s.look([seen(&ids[0], 8)].into_iter());
        assert_eq!((s.seen.len(), s.still(1)), (1, 1));
        let mut faded = seen(&ids[0], 8);
        faded.alpha = 0.5;
        s.look([faded].into_iter());
        assert_eq!(s.still(1), 0);
    }

    #[test]
    fn only_a_large_layer_is_worth_a_picture() {
        let screen = Size::from((1080, 2400));
        assert!(large(Rectangle::new((0, 90).into(), (1080, 2310).into()), screen));
        assert!(!large(Rectangle::from_size((1080, 80).into()), screen));
        // Pushed almost off the screen.
        assert!(!large(Rectangle::new((0, 2300).into(), (1080, 2310).into()), screen));
    }
}
