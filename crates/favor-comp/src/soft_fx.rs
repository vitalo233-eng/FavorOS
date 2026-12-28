//! Window shadows, rounded panels and highlights for screens without 3D acceleration.
//!
//! The shaders of the GPU path become small nine-patch pictures, rasterized once per look and
//! scale: corners are copied as they are, edges are tiled, so a frame costs plain unscaled copies.

use std::collections::HashMap;

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
            pixman::{PixmanRenderer, PixmanTexture},
            utils::{CommitCounter, OpaqueRegions},
            Color32F, Frame, ImportMem,
        },
    },
    utils::{Buffer as BufferCoord, Logical, Physical, Point, Rectangle, Scale, Size, Transform},
};
use tracing::warn;

use crate::render::FavorRenderer;

/// Length of the repeated part of edges, physical pixels.
const TILE: i32 = 64;
const MAX_PATCHES: usize = 48;

#[derive(Debug, Clone)]
struct Patch {
    tex: PixmanTexture,
    /// Size of the corners.
    corner: i32,
    /// How far from the outer edge the edge strips have anything to draw.
    depth: i32,
    centre: Option<Color32F>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Look {
    /// Radius and scale in quarters of a pixel / hundredths.
    Shadow { radius4: u32, scale100: u32, active: bool },
    Fill { radius4: u32, fill: [u8; 4], border: [u8; 4] },
}

#[derive(Debug, Default)]
pub struct SoftFx {
    importer: Option<PixmanRenderer>,
    patches: HashMap<Look, Patch>,
    /// Scale of the output being composed.
    pub scale: f64,
}

/// Shadow parameters in logical pixels: lighter and tighter than on the GPU, the blended area is
/// what the CPU pays for.
struct ShadowLook {
    key_sigma: f32,
    key_opacity: f32,
    key_offset: f32,
    ambient_sigma: f32,
    ambient_opacity: f32,
}

impl ShadowLook {
    fn new(active: bool) -> Self {
        if active {
            Self { key_sigma: 5.0, key_opacity: 0.26, key_offset: 5.0, ambient_sigma: 12.0, ambient_opacity: 0.30 }
        } else {
            Self { key_sigma: 3.0, key_opacity: 0.16, key_offset: 3.0, ambient_sigma: 8.0, ambient_opacity: 0.18 }
        }
    }

    fn pad(&self) -> f32 {
        2.6 * self.ambient_sigma + self.key_offset
    }
}

impl SoftFx {
    fn patch(&mut self, look: Look) -> Option<Patch> {
        if let Some(p) = self.patches.get(&look) {
            return Some(p.clone());
        }
        if self.patches.len() >= MAX_PATCHES {
            self.patches.clear();
        }
        let (rgba, corner, depth, centre) = match look {
            Look::Shadow { radius4, scale100, active } => raster_shadow(radius4 as f32 / 4.0, scale100 as f32 / 100.0, active),
            Look::Fill { radius4, fill, border } => raster_fill(radius4 as f32 / 4.0, fill, border),
        };
        if self.importer.is_none() {
            self.importer = PixmanRenderer::new().map_err(|e| warn!("Software effects unavailable: {e}")).ok();
        }
        let side = corner * 2 + TILE;
        let tex = self
            .importer
            .as_mut()?
            .import_memory(&rgba, Fourcc::Abgr8888, Size::from((side, side)), false)
            .map_err(|e| warn!("Software effect picture failed: {e}"))
            .ok()?;
        let patch = Patch { tex, corner, depth, centre };
        self.patches.insert(look, patch.clone());
        Some(patch)
    }

    /// Soft shadow around the window `rect` (output coordinates).
    pub fn shadow(&mut self, id: Id, commit: CommitCounter, rect: Rectangle<f64, Logical>, radius: f32, active: bool, alpha: f32) -> Option<SoftPatchElement> {
        let scale = self.scale.max(0.5);
        // Steps of 2 px: a corner animating from round to square must not raster every frame.
        let radius_px = ((radius as f64 * scale) / 2.0).round() * 2.0;
        let look = Look::Shadow { radius4: (radius_px * 4.0) as u32, scale100: (scale * 100.0).round() as u32, active };
        let patch = self.patch(look)?;
        let pad = (ShadowLook::new(active).pad() * scale as f32).ceil() as i32;
        let win: Rectangle<i32, Physical> = rect.to_physical(Scale::from(scale)).to_i32_round();
        let area = Rectangle::new(
            win.loc - Point::from((pad, pad)),
            Size::from((win.size.w + 2 * pad, win.size.h + 2 * pad)),
        );
        Some(SoftPatchElement { patch, id, commit, area, alpha })
    }

    /// Rounded rectangle with an optional thin border (premultiplied colours).
    #[allow(clippy::too_many_arguments)]
    pub fn fill(&mut self, id: Id, commit: CommitCounter, rect: Rectangle<i32, Logical>, fill: [f32; 4], border: [f32; 4], radius: f32, alpha: f32) -> Option<SoftPatchElement> {
        let scale = self.scale.max(0.5);
        let q = |c: [f32; 4]| c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
        let area: Rectangle<i32, Physical> = rect.to_physical_precise_round(Scale::from(scale));
        let radius_px = (radius as f64 * scale).min(f64::from(area.size.w.min(area.size.h)) / 2.0);
        let patch = self.patch(Look::Fill { radius4: (radius_px * 4.0).round() as u32, fill: q(fill), border: q(border) })?;
        Some(SoftPatchElement { patch, id, commit, area, alpha })
    }
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn sd_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let (qx, qy) = (px.abs() - hx + r, py.abs() - hy + r);
    (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r
}

fn erf(x: f32) -> f32 {
    let a = x.abs();
    let t = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    x.signum() * (1.0 - 1.0 / (t * t * t * t))
}

/// Gaussian blur of a centred rounded box at `(px, py)`: exact along x, sampled along y.
fn box_shadow(px: f32, py: f32, hx: f32, hy: f32, sigma: f32, r: f32) -> f32 {
    const N: usize = 8;
    let start = (-3.0 * sigma).clamp(py - hy, py + hy);
    let end = (3.0 * sigma).clamp(py - hy, py + hy);
    let step = (end - start) / N as f32;
    let k = std::f32::consts::FRAC_1_SQRT_2 / sigma;
    let mut y = start + step * 0.5;
    let mut sum = 0.0;
    for _ in 0..N {
        let delta = (hy - r - (py - y).abs()).min(0.0);
        let curved = hx - r + (r * r - delta * delta).max(0.0).sqrt();
        let row = 0.5 * (erf((px + curved) * k) - erf((px - curved) * k));
        sum += row * (-(y * y) / (2.0 * sigma * sigma)).exp() / (2.506_628_3 * sigma) * step;
        y += step;
    }
    sum
}

fn raster_shadow(radius: f32, scale: f32, active: bool) -> (Vec<u8>, i32, i32, Option<Color32F>) {
    let look = ShadowLook::new(active);
    let pad = (look.pad() * scale).ceil() as i32;
    let (s1, s2, off) = (look.key_sigma * scale, look.ambient_sigma * scale, look.key_offset * scale);
    // Past this distance from the window's corner the shadow along an edge no longer changes.
    let corner = pad + (radius + 2.6 * s2 + off).ceil() as i32;
    let side = corner * 2 + TILE;
    let half = side as f32 / 2.0;
    let h = half - pad as f32;
    let mut out = vec![0u8; (side * side * 4) as usize];
    for y in 0..side {
        let py = y as f32 + 0.5 - half;
        for x in 0..(side + 1) / 2 {
            let px = x as f32 + 0.5 - half;
            let d = sd_rounded_box(px, py, h, h, radius);
            let outside = smoothstep(-1.0, 1.0, d);
            if outside <= 0.0 {
                continue;
            }
            let a = box_shadow(px, py - off, h, h, s1, radius) * look.key_opacity
                + box_shadow(px, py, h, h, s2, radius) * look.ambient_opacity;
            // Faded out towards the picture's edge, so the cut-off never shows as a line.
            let edge = (x.min(y).min(side - 1 - y)) as f32 / (pad as f32 * 0.25);
            let a = (a.clamp(0.0, 1.0) * outside * edge.min(1.0) * 255.0).round() as u8;
            out[((y * side + x) * 4 + 3) as usize] = a;
            out[((y * side + side - 1 - x) * 4 + 3) as usize] = a;
        }
    }
    (out, corner, pad + 2, None)
}

fn raster_fill(radius: f32, fill: [u8; 4], border: [u8; 4]) -> (Vec<u8>, i32, i32, Option<Color32F>) {
    let corner = radius.ceil() as i32 + 3;
    let side = corner * 2 + TILE;
    let half = side as f32 / 2.0;
    let mut out = vec![0u8; (side * side * 4) as usize];
    for y in 0..side {
        for x in 0..side {
            let d = sd_rounded_box(x as f32 + 0.5 - half, y as f32 + 0.5 - half, half, half, radius);
            let inside = (0.5 - d).clamp(0.0, 1.0);
            let line = if border[3] == 0 { 0.0 } else { (1.5 + d).clamp(0.0, 1.0) * inside };
            for c in 0..4 {
                let v = f32::from(fill[c]) * (inside - line).max(0.0) + f32::from(border[c]) * line;
                out[((y * side + x) * 4) as usize + c] = v.round().min(255.0) as u8;
            }
        }
    }
    let f = fill.map(|v| f32::from(v) / 255.0);
    (out, corner, corner, Some(Color32F::new(f[0], f[1], f[2], f[3])))
}

/// A nine-patch picture stretched over `area` (physical output coordinates).
#[derive(Debug, Clone)]
pub struct SoftPatchElement {
    patch: Patch,
    id: Id,
    commit: CommitCounter,
    area: Rectangle<i32, Physical>,
    alpha: f32,
}

/// One axis of the patch: `(source start, destination start, length, is middle)`.
fn spans(corner: i32, len: i32) -> Vec<(i32, i32, i32, bool)> {
    let side = corner * 2 + TILE;
    let first = corner.min((len + 1) / 2);
    let last = corner.min(len - first);
    let mut v = vec![(0, 0, first, false)];
    let mut at = first;
    while at < len - last {
        let n = TILE.min(len - last - at);
        v.push((corner, at, n, true));
        at += n;
    }
    if last > 0 {
        v.push((side - last, len - last, last, false));
    }
    v
}

impl SoftPatchElement {
    /// `(source, destination)` of the copies that make up a patch of `size`.
    fn pieces(&self, size: Size<i32, Physical>) -> Vec<(Rectangle<i32, BufferCoord>, Rectangle<i32, Physical>)> {
        let depth = self.patch.depth.min(self.patch.corner);
        let side = self.patch.corner * 2 + TILE;
        let cols = spans(self.patch.corner, size.w);
        let rows = spans(self.patch.corner, size.h);
        let mut out = Vec::new();
        // Middle parts of an edge only have something to draw `depth` pixels deep.
        let trim = |(src, dst, len, _): (i32, i32, i32, bool)| {
            if src == 0 {
                (src, dst, len.min(depth))
            } else {
                let cut = (src - (side - depth)).min(0);
                let cut = (-cut).min(len);
                (src + cut, dst + cut, len - cut)
            }
        };
        for &r in &rows {
            for &c in &cols {
                let (cx, cy) = match (c.3, r.3) {
                    (true, true) => continue,
                    (true, false) => ((c.0, c.1, c.2), trim(r)),
                    (false, true) => (trim(c), (r.0, r.1, r.2)),
                    (false, false) => ((c.0, c.1, c.2), (r.0, r.1, r.2)),
                };
                if cx.2 > 0 && cy.2 > 0 {
                    out.push((
                        Rectangle::new((cx.0, cy.0).into(), (cx.2, cy.2).into()),
                        Rectangle::new((cx.1, cy.1).into(), (cx.2, cy.2).into()),
                    ));
                }
            }
        }
        out
    }
}

fn damage_in(damage: &[Rectangle<i32, Physical>], part: Rectangle<i32, Physical>) -> Vec<Rectangle<i32, Physical>> {
    damage
        .iter()
        .filter_map(|d| d.intersection(part))
        .map(|mut d| {
            d.loc -= part.loc;
            d
        })
        .collect()
}

impl Element for SoftPatchElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoord> {
        Rectangle::from_size(Size::from((f64::from(self.area.size.w), f64::from(self.area.size.h))))
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.area
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R: FavorRenderer> RenderElement<R> for SoftPatchElement {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        _src: Rectangle<f64, BufferCoord>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        let Some(frame) = R::frame_as_pixman_mut(frame) else {
            return Ok(());
        };
        for (from, to) in self.pieces(dst.size) {
            let part = damage_in(damage, to);
            if part.is_empty() {
                continue;
            }
            let at = Rectangle::new(dst.loc + to.loc, to.size);
            frame
                .render_texture_from_to(&self.patch.tex, from.to_f64(), at, &part, &[], Transform::Normal, self.alpha)
                .map_err(R::map_pixman_error)?;
        }
        if let Some(colour) = self.patch.centre {
            let c = self.patch.corner;
            let inner = Rectangle::new(Point::from((c, c)), Size::from((dst.size.w - 2 * c, dst.size.h - 2 * c)));
            if inner.size.w > 0 && inner.size.h > 0 {
                let part = damage_in(damage, inner);
                if !part.is_empty() {
                    frame
                        .draw_solid(Rectangle::new(dst.loc + inner.loc, inner.size), &part, colour * self.alpha)
                        .map_err(R::map_pixman_error)?;
                }
            }
        }
        Ok(())
    }

    #[inline]
    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(w: i32, h: i32, shadow: bool) -> SoftPatchElement {
        let mut fx = SoftFx { scale: 1.0, ..Default::default() };
        let mut e = if shadow {
            fx.shadow(Id::new(), CommitCounter::default(), Rectangle::from_size((100.0, 100.0).into()), 12.0, true, 1.0)
        } else {
            fx.fill(Id::new(), CommitCounter::default(), Rectangle::from_size((400, 300).into()), [0.2; 4], [1.0; 4], 14.0, 1.0)
        }
        .expect("patch");
        e.area.size = (w, h).into();
        e
    }

    #[test]
    fn pieces_stay_inside_and_never_overlap() {
        for shadow in [true, false] {
            for (w, h) in [(1, 1), (30, 20), (171, 173), (400, 300), (1000, 701)] {
                let e = element(w, h, shadow);
                let side = e.patch.corner * 2 + TILE;
                let pieces = e.pieces(Size::from((w, h)));
                for (i, (from, to)) in pieces.iter().enumerate() {
                    assert!(to.loc.x >= 0 && to.loc.y >= 0 && to.loc.x + to.size.w <= w && to.loc.y + to.size.h <= h, "{to:?}");
                    assert!(from.loc.x >= 0 && from.loc.y >= 0 && from.loc.x + from.size.w <= side && from.loc.y + from.size.h <= side);
                    for (_, other) in &pieces[i + 1..] {
                        assert!(to.intersection(*other).is_none_or(|r| r.is_empty()), "{to:?} {other:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn shadow_is_clear_under_the_window_and_at_its_edge() {
        let (rgba, corner, depth, _) = raster_shadow(12.0, 1.0, true);
        let side = corner * 2 + TILE;
        let a = |x: i32, y: i32| rgba[((y * side + x) * 4 + 3) as usize];
        assert_eq!(a(side / 2, side / 2), 0);
        assert_eq!(a(side / 2, 0), 0);
        assert!(a(side / 2, side - depth + 3) > 40);
        // The tiled part of an edge is constant along it.
        assert_eq!(a(corner, side - depth + 4), a(corner + TILE - 1, side - depth + 4));
        assert!((i32::from(a(corner, side - depth + 4)) - i32::from(a(side / 2, side - depth + 4))).abs() <= 1);
    }

    /// Draws a 4x4 picture of one colour over a white 40x40 screen and returns the screen's pixels.
    fn drawn(format: Fourcc, alpha: f32, clip: Option<(Rectangle<f64, Physical>, [f32; 4])>) -> Vec<[u8; 4]> {
        use smithay::backend::renderer::{Bind, ExportMem, Offscreen, Renderer, Texture};
        let mut r = PixmanRenderer::new().expect("renderer");
        let red: Vec<u8> = [0u8, 0, 255, 255].repeat(16); // BGRA in memory
        let tex = r.import_memory(&red, format, Size::from((4, 4)), false).expect("texture");
        let mut target = Offscreen::<smithay::reexports::pixman::Image<'static, 'static>>::create_buffer(&mut r, Fourcc::Argb8888, Size::from((40, 40))).expect("target");
        let mut fb = r.bind(&mut target).expect("bind");
        let all = Rectangle::from_size(Size::from((40, 40)));
        {
            let mut frame = r.render(&mut fb, Size::from((40, 40)), Transform::Normal).expect("frame");
            frame.clear(Color32F::new(1.0, 1.0, 1.0, 1.0), &[all]).expect("clear");
            frame.set_rounded_clip(clip);
            frame
                .render_texture_from_to(&tex, Rectangle::from_size(Size::from((4.0, 4.0))), all, &[all], &[all], Transform::Normal, alpha)
                .expect("draw");
            let _ = frame.finish().expect("finish");
        }
        let map = r.copy_framebuffer(&fb, Rectangle::from_size(fb.size()), Fourcc::Argb8888).expect("copy");
        r.map_texture(&map).expect("map").chunks_exact(4).map(|c| [c[2], c[1], c[0], c[3]]).collect()
    }

    #[test]
    fn opaque_picture_fades_into_the_background_not_to_black() {
        let px = drawn(Fourcc::Xrgb8888, 0.5, None);
        assert!(px.iter().all(|p| p[0] > 250 && (120..136).contains(&p[1])), "{:?}", px[820]);
    }

    #[test]
    fn scaled_picture_keeps_solid_edges() {
        for format in [Fourcc::Xrgb8888, Fourcc::Argb8888] {
            let px = drawn(format, 1.0, None);
            assert!(px.iter().all(|p| *p == [255, 0, 0, 255]), "{format:?} {:?}", px[0]);
        }
    }

    #[test]
    fn rounded_clip_cuts_only_the_chosen_corners() {
        let rect = Rectangle::from_size(Size::from((40.0, 40.0)));
        let px = drawn(Fourcc::Xrgb8888, 1.0, Some((rect, [12.0, 12.0, 0.0, 0.0])));
        let at = |x: usize, y: usize| px[y * 40 + x];
        assert_eq!(at(0, 0)[1], 255);
        assert_eq!(at(39, 0)[1], 255);
        assert_eq!(at(0, 39), [255, 0, 0, 255]);
        assert_eq!(at(39, 39), [255, 0, 0, 255]);
        assert_eq!(at(20, 0), [255, 0, 0, 255]);
        assert!((0..12).any(|x| (20..235).contains(&at(x, 1)[1])), "corner is not smooth");
    }
}
