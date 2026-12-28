//! Shared terminal frame geometry and software dirty-row renderer (`SharedPixelBuffer`).

use crate::cursor::CursorFrame;
use crate::font::{CellMetrics, FontEngine, GlyphKey};
use crate::palette::Palette;
use crate::search::SearchState;
use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::selection::SelectionRange;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Term, TermDamage};
use alacritty_terminal::vte::ansi::CursorShape;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// Viewport padding in logical pixels around the terminal grid.
pub const VIEWPORT_PAD_LOGICAL: f32 = 12.0;

/// Hovered hyperlink range on a viewport row (`0`-based row, inclusive column bounds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoveredLink {
    pub row: usize,
    pub start_col: usize,
    pub end_col: usize,
}

/// Visual overlay state passed to both software and OpenGL renderers.
#[derive(Debug, Clone)]
pub struct RenderOverlays<'a> {
    pub cursor: CursorFrame,
    pub search: &'a SearchState,
    pub hovered_link: Option<HoveredLink>,
    /// Sub-row smooth scroll pixel offset (positive shifts text slightly down while scrolling up).
    pub scroll_px_offset: f32,
    /// Padding in physical pixels around the grid inside the viewport.
    pub pad_px: i32,
}

/// Software terminal renderer with dirty-row incremental repainting into `SharedPixelBuffer`.
pub struct SoftRenderer {
    buf: SharedPixelBuffer<Rgba8Pixel>,
    width: u32,
    height: u32,
    prev_cursor_bbox: Option<[f32; 4]>,
    prev_selection: Option<SelectionRange>,
    prev_display_offset: usize,
    prev_scroll_px: f32,
    prev_hover: Option<HoveredLink>,
    prev_search_sig: (bool, usize, usize),
    prev_palette: Option<Palette>,
    prev_font_epoch: u64,
    prev_pad: i32,
    force_full: bool,
}

impl Default for SoftRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftRenderer {
    pub fn new() -> Self {
        Self {
            buf: SharedPixelBuffer::new(1, 1),
            width: 1,
            height: 1,
            prev_cursor_bbox: None,
            prev_selection: None,
            prev_display_offset: 0,
            prev_scroll_px: 0.0,
            prev_hover: None,
            prev_search_sig: (false, 0, 0),
            prev_palette: None,
            prev_font_epoch: 0,
            prev_pad: 0,
            force_full: true,
        }
    }

    /// Forces a full repaint on the next `render` call (e.g. after switching tabs).
    pub fn invalidate(&mut self) {
        self.force_full = true;
    }

    /// Renders changed rows (or full viewport when needed) and returns a Slint `Image`.
    pub fn render<T: EventListener>(
        &mut self,
        term: &mut Term<T>,
        palette: &Palette,
        fonts: &mut FontEngine,
        width: u32,
        height: u32,
        overlays: &RenderOverlays<'_>,
    ) -> Image {
        let width = width.max(1);
        let height = height.max(1);
        let metrics = fonts.metrics();
        let grid_rows = term.screen_lines();
        let grid_cols = term.columns();
        let display_offset = term.grid().display_offset();
        let selection = term.selection.as_ref().and_then(|s| s.to_range(term));
        let search_sig = (
            overlays.search.open,
            overlays.search.matches.len(),
            overlays.search.current,
        );

        let mut full = self.force_full
            || self.width != width
            || self.height != height
            || self.prev_display_offset != display_offset
            || (self.prev_scroll_px - overlays.scroll_px_offset).abs() > 0.25
            || self.prev_selection != selection
            || self.prev_search_sig != search_sig
            || self.prev_palette.as_ref() != Some(palette)
            || self.prev_font_epoch != fonts.epoch()
            || self.prev_pad != overlays.pad_px;

        if self.width != width || self.height != height {
            self.buf = SharedPixelBuffer::new(width, height);
            self.width = width;
            self.height = height;
            full = true;
        }

        let mut dirty_rows = vec![false; grid_rows];
        match term.damage() {
            TermDamage::Full => full = true,
            TermDamage::Partial(iter) => {
                for bounds in iter {
                    if bounds.line < grid_rows {
                        dirty_rows[bounds.line] = true;
                    }
                }
            }
        }
        term.reset_damage();

        if self.prev_hover != overlays.hovered_link {
            if let Some(h) = self.prev_hover {
                if h.row < grid_rows {
                    dirty_rows[h.row] = true;
                }
            }
            if let Some(h) = overlays.hovered_link {
                if h.row < grid_rows {
                    dirty_rows[h.row] = true;
                }
            }
        }

        // Mark rows overlapped by previous or current cursor/trail bounding boxes as dirty.
        let new_cursor_bbox = overlays.cursor.visible.then(|| {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for c in overlays.cursor.corners {
                min_x = min_x.min(c.x);
                max_x = max_x.max(c.x);
                min_y = min_y.min(c.y);
                max_y = max_y.max(c.y);
            }
            [min_x, min_y, max_x, max_y]
        });

        for bbox in [self.prev_cursor_bbox, new_cursor_bbox].into_iter().flatten() {
            mark_bbox_rows(
                bbox,
                overlays.pad_px,
                overlays.scroll_px_offset,
                metrics.cell_h,
                &mut dirty_rows,
            );
        }

        let bg_px = Rgba8Pixel::new(palette.bg[0], palette.bg[1], palette.bg[2], palette.bg_alpha);
        let pixels = self.buf.make_mut_slice();
        let stride = width as usize;

        if full {
            pixels.fill(bg_px);
            dirty_rows.fill(true);
        }

        let content = term.renderable_content();
        let term_colors = content.colors;
        let scroll_off_i = overlays.scroll_px_offset.round() as i32;
        let pad = overlays.pad_px;
        let cw = metrics.cell_w as i32;
        let ch = metrics.cell_h as i32;

        // Draw every dirty row cleanly from top to bottom.
        for (row_idx, &is_dirty) in dirty_rows.iter().enumerate() {
            if !is_dirty {
                continue;
            }
            let row_y = pad + (row_idx as i32) * ch + scroll_off_i;
            // Clear row strip back to window background (including left/right padding).
            fill_solid_rect(pixels, width, height, 0, row_y, width as i32, row_y + ch, bg_px);

            let grid_line = Line(row_idx as i32 - display_offset as i32);
            let grid_row = &term.grid()[grid_line];

            for col_idx in 0..grid_cols {
                let cell = &grid_row[Column(col_idx)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let wide = cell.flags.contains(Flags::WIDE_CHAR);
                let cell_w_px = if wide { cw * 2 } else { cw };
                let x0 = pad + (col_idx as i32) * cw;
                let y0 = row_y;
                let pt = Point::new(grid_line, Column(col_idx));

                let (fg_rgb, explicit_bg) =
                    palette.cell_colors(cell.fg, cell.bg, cell.flags, term_colors);

                if let Some(bg) = explicit_bg {
                    let px = Rgba8Pixel::new(bg[0], bg[1], bg[2], 255);
                    fill_solid_rect(pixels, width, height, x0, y0, x0 + cell_w_px, y0 + ch, px);
                }

                // Selection highlight (accent tint)
                if let Some(sel) = selection {
                    if sel.contains(pt) {
                        blend_rect(
                            pixels,
                            stride,
                            width,
                            height,
                            x0,
                            y0,
                            x0 + cell_w_px,
                            y0 + ch,
                            palette.selection_bg,
                        );
                    }
                }

                // Search highlight
                let (is_match, is_active) = overlays.search.cell_highlight(pt);
                if is_match {
                    let c = if is_active {
                        palette.search_active_bg
                    } else {
                        palette.search_bg
                    };
                    blend_rect(pixels, stride, width, height, x0, y0, x0 + cell_w_px, y0 + ch, c);
                }

                // Glyph
                if cell.c != ' ' && cell.c != '\0' {
                    let key = GlyphKey {
                        ch: cell.c,
                        bold: cell.flags.contains(Flags::BOLD),
                        italic: cell.flags.contains(Flags::ITALIC),
                        wide,
                    };
                    let glyph = fonts.rasterize(key);
                    blit_glyph(pixels, stride, width, height, x0, y0, glyph, fg_rgb);
                }

                // Underlines / strikethrough / hovered link underline
                let hovered = overlays
                    .hovered_link
                    .is_some_and(|h| h.row == row_idx && col_idx >= h.start_col && col_idx <= h.end_col);
                draw_cell_decorations(
                    pixels,
                    stride,
                    width,
                    height,
                    x0,
                    y0,
                    cell_w_px,
                    metrics,
                    cell.flags,
                    cell.underline_color()
                        .map(|c| palette.resolve_color(c, term_colors, false)),
                    fg_rgb,
                    hovered,
                    palette.link_color,
                );
            }
        }

        // Draw animated cursor + trail on top of affected rows.
        if overlays.cursor.visible && overlays.cursor.alpha > 0.01 {
            let alpha_u8 = (overlays.cursor.alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
            let cursor_rgba = [
                palette.accent[0],
                palette.accent[1],
                palette.accent[2],
                alpha_u8,
            ];
            if overlays.cursor.shape == CursorShape::HollowBlock {
                let [x, y, w, h] = overlays.cursor.target_rect;
                draw_hollow_rect(
                    pixels,
                    stride,
                    width,
                    height,
                    x.round() as i32,
                    y.round() as i32,
                    w.round() as i32,
                    h.round() as i32,
                    2,
                    cursor_rgba,
                );
            } else {
                fill_quad_aa(pixels, stride, width, height, overlays.cursor.corners, cursor_rgba);

                // Invert glyph under solid block cursor so text beneath remains sharp.
                if overlays.cursor.shape == CursorShape::Block && overlays.cursor.alpha > 0.35 {
                    let cur_pt = term.grid().cursor.point;
                    let vp_row_i = cur_pt.line.0 + display_offset as i32;
                    if vp_row_i >= 0 && (vp_row_i as usize) < grid_rows {
                        let cell = &term.grid()[cur_pt.line][cur_pt.column];
                        if cell.c != ' '
                            && cell.c != '\0'
                            && !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                        {
                            let wide = cell.flags.contains(Flags::WIDE_CHAR);
                            let x0 = pad + (cur_pt.column.0 as i32) * cw;
                            let y0 = pad + vp_row_i * ch + scroll_off_i;
                            let key = GlyphKey {
                                ch: cell.c,
                                bold: cell.flags.contains(Flags::BOLD),
                                italic: cell.flags.contains(Flags::ITALIC),
                                wide,
                            };
                            let glyph = fonts.rasterize(key);
                            let inv_fg = palette.cursor_text_color();
                            blit_glyph(pixels, stride, width, height, x0, y0, glyph, inv_fg);
                        }
                    }
                }
            }
        }

        // Update previous frame tracking state.
        self.prev_cursor_bbox = new_cursor_bbox;
        self.prev_selection = selection;
        self.prev_display_offset = display_offset;
        self.prev_scroll_px = overlays.scroll_px_offset;
        self.prev_hover = overlays.hovered_link;
        self.prev_search_sig = search_sig;
        self.prev_palette = Some(palette.clone());
        self.prev_font_epoch = fonts.epoch();
        self.prev_pad = overlays.pad_px;
        self.force_full = false;

        Image::from_rgba8(self.buf.clone())
    }
}

fn mark_bbox_rows(
    bbox: [f32; 4],
    pad: i32,
    scroll_px: f32,
    cell_h: u32,
    dirty_rows: &mut [bool],
) {
    if cell_h == 0 || dirty_rows.is_empty() {
        return;
    }
    let ch = cell_h as f32;
    let top = ((bbox[1] - pad as f32 - scroll_px - 2.0) / ch).floor() as i32;
    let bot = ((bbox[3] - pad as f32 - scroll_px + 2.0) / ch).ceil() as i32;
    let end = (bot.max(0) as usize).min(dirty_rows.len());
    // The window has become lower: what was drawn there is outside now.
    let start = (top.max(0) as usize).min(end);
    for row in &mut dirty_rows[start..end] {
        *row = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_solid_rect(
    pixels: &mut [Rgba8Pixel],
    width: u32,
    height: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    px: Rgba8Pixel,
) {
    let x0 = x0.clamp(0, width as i32) as usize;
    let x1 = x1.clamp(0, width as i32) as usize;
    let y0 = y0.clamp(0, height as i32) as usize;
    let y1 = y1.clamp(0, height as i32) as usize;
    let stride = width as usize;
    for y in y0..y1 {
        let row = &mut pixels[y * stride..(y + 1) * stride];
        row[x0..x1].fill(px);
    }
}

#[inline]
fn blend_pixel(dst: &mut Rgba8Pixel, src_rgb: [u8; 3], src_a: u8) {
    if src_a == 0 {
        return;
    }
    if src_a == 255 {
        dst.r = src_rgb[0];
        dst.g = src_rgb[1];
        dst.b = src_rgb[2];
        dst.a = 255;
        return;
    }
    let sa = src_a as u16;
    let inv = 255 - sa;
    dst.r = ((src_rgb[0] as u16 * sa + dst.r as u16 * inv + 127) / 255) as u8;
    dst.g = ((src_rgb[1] as u16 * sa + dst.g as u16 * inv + 127) / 255) as u8;
    dst.b = ((src_rgb[2] as u16 * sa + dst.b as u16 * inv + 127) / 255) as u8;
    dst.a = (sa + ((dst.a as u16 * inv + 127) / 255)).min(255) as u8;
}

#[allow(clippy::too_many_arguments)]
fn blend_rect(
    pixels: &mut [Rgba8Pixel],
    stride: usize,
    width: u32,
    height: u32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    rgba: [u8; 4],
) {
    let x0 = x0.clamp(0, width as i32) as usize;
    let x1 = x1.clamp(0, width as i32) as usize;
    let y0 = y0.clamp(0, height as i32) as usize;
    let y1 = y1.clamp(0, height as i32) as usize;
    let rgb = [rgba[0], rgba[1], rgba[2]];
    let a = rgba[3];
    for y in y0..y1 {
        let row = &mut pixels[y * stride..(y + 1) * stride];
        for px in &mut row[x0..x1] {
            blend_pixel(px, rgb, a);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_glyph(
    pixels: &mut [Rgba8Pixel],
    stride: usize,
    width: u32,
    height: u32,
    cell_x: i32,
    cell_y: i32,
    glyph: &crate::font::RasterGlyph,
    fg: [u8; 3],
) {
    if glyph.width == 0 || glyph.height == 0 {
        return;
    }
    let gx0 = cell_x + glyph.left;
    let gy0 = cell_y + glyph.top;
    let gw = glyph.width as i32;
    let gh = glyph.height as i32;
    let w = width as i32;
    let h = height as i32;

    for sy in 0..gh {
        let dy = gy0 + sy;
        if dy < 0 || dy >= h {
            continue;
        }
        let dst_row = &mut pixels[dy as usize * stride..];
        if glyph.is_color {
            let src_off = (sy as usize) * (glyph.width as usize) * 4;
            for sx in 0..gw {
                let dx = gx0 + sx;
                if dx < 0 || dx >= w {
                    continue;
                }
                let p = src_off + (sx as usize) * 4;
                let a = glyph.data[p + 3];
                if a > 0 {
                    blend_pixel(
                        &mut dst_row[dx as usize],
                        [glyph.data[p], glyph.data[p + 1], glyph.data[p + 2]],
                        a,
                    );
                }
            }
        } else {
            let src_off = (sy as usize) * (glyph.width as usize);
            for sx in 0..gw {
                let dx = gx0 + sx;
                if dx < 0 || dx >= w {
                    continue;
                }
                let a = glyph.data[src_off + sx as usize];
                if a > 0 {
                    blend_pixel(&mut dst_row[dx as usize], fg, a);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_cell_decorations(
    pixels: &mut [Rgba8Pixel],
    stride: usize,
    width: u32,
    height: u32,
    x0: i32,
    y0: i32,
    cell_w: i32,
    metrics: CellMetrics,
    flags: Flags,
    underline_color: Option<[u8; 3]>,
    fg: [u8; 3],
    hovered_link: bool,
    link_color: [u8; 3],
) {
    let ul_rgb = if hovered_link {
        link_color
    } else {
        underline_color.unwrap_or(fg)
    };
    let thick = metrics.stroke_thickness;
    let uy = y0 + metrics.underline_y;

    if flags.contains(Flags::UNDERCURL) {
        let amp = (thick as f32).max(1.2);
        let period = (metrics.cell_w as f32).max(6.0);
        for dx in 0..cell_w {
            let px = x0 + dx;
            if px < 0 || px >= width as i32 {
                continue;
            }
            let phase = ((dx as f32) / period) * std::f32::consts::TAU;
            let cy = uy as f32 + phase.sin() * amp;
            let yi = cy.floor() as i32;
            let frac = cy - yi as f32;
            for (oy, w_cov) in [(yi, 1.0 - frac), (yi + 1, frac)] {
                if oy >= 0 && oy < height as i32 {
                    let a = (w_cov * 255.0).round() as u8;
                    blend_pixel(&mut pixels[oy as usize * stride + px as usize], ul_rgb, a);
                }
            }
        }
    } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
        blend_rect(pixels, stride, width, height, x0, uy - 1, x0 + cell_w, uy, [ul_rgb[0], ul_rgb[1], ul_rgb[2], 255]);
        blend_rect(pixels, stride, width, height, x0, uy + 1, x0 + cell_w, uy + 2, [ul_rgb[0], ul_rgb[1], ul_rgb[2], 255]);
    } else if flags.contains(Flags::DOTTED_UNDERLINE) {
        for dx in (0..cell_w).step_by(2) {
            blend_rect(pixels, stride, width, height, x0 + dx, uy, x0 + dx + 1, uy + thick, [ul_rgb[0], ul_rgb[1], ul_rgb[2], 255]);
        }
    } else if flags.contains(Flags::DASHED_UNDERLINE) {
        let dash = (cell_w / 2).max(2);
        blend_rect(pixels, stride, width, height, x0, uy, x0 + dash, uy + thick, [ul_rgb[0], ul_rgb[1], ul_rgb[2], 255]);
    } else if flags.contains(Flags::UNDERLINE) || hovered_link {
        blend_rect(pixels, stride, width, height, x0, uy, x0 + cell_w, uy + thick, [ul_rgb[0], ul_rgb[1], ul_rgb[2], 255]);
    }

    if flags.contains(Flags::STRIKEOUT) {
        let sy = y0 + metrics.strikeout_y;
        blend_rect(pixels, stride, width, height, x0, sy, x0 + cell_w, sy + thick, [fg[0], fg[1], fg[2], 255]);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_hollow_rect(
    pixels: &mut [Rgba8Pixel],
    stride: usize,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    t: i32,
    rgba: [u8; 4],
) {
    if w <= 0 || h <= 0 {
        return;
    }
    blend_rect(pixels, stride, width, height, x, y, x + w, y + t, rgba);
    blend_rect(pixels, stride, width, height, x, y + h - t, x + w, y + h, rgba);
    blend_rect(pixels, stride, width, height, x, y + t, x + t, y + h - t, rgba);
    blend_rect(pixels, stride, width, height, x + w - t, y + t, x + w, y + h - t, rgba);
}

/// Anti-aliased rasterizer for a 4-corner cursor/trail quadrilateral using half-plane SDF.
fn fill_quad_aa(
    pixels: &mut [Rgba8Pixel],
    stride: usize,
    width: u32,
    height: u32,
    corners: [crate::cursor::Point2; 4],
    rgba: [u8; 4],
) {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in corners {
        min_x = min_x.min(p.x);
        max_x = max_x.max(p.x);
        min_y = min_y.min(p.y);
        max_y = max_y.max(p.y);
    }
    let ix0 = (min_x.floor() as i32 - 1).clamp(0, width as i32);
    let ix1 = (max_x.ceil() as i32 + 1).clamp(0, width as i32);
    let iy0 = (min_y.floor() as i32 - 1).clamp(0, height as i32);
    let iy1 = (max_y.ceil() as i32 + 1).clamp(0, height as i32);

    // Precompute normalized inward edge normals (for clockwise winding in y-down coordinates).
    let mut edges = [(0.0f32, 0.0f32, 0.0f32, 0.0f32); 4];
    let mut area2 = 0.0f32;
    for i in 0..4 {
        let a = corners[i];
        let b = corners[(i + 1) % 4];
        area2 += a.x * b.y - b.x * a.y;
    }
    let sign = if area2 >= 0.0 { 1.0f32 } else { -1.0f32 };
    for i in 0..4 {
        let a = corners[i];
        let b = corners[(i + 1) % 4];
        let ex = b.x - a.x;
        let ey = b.y - a.y;
        let len = (ex * ex + ey * ey).sqrt().max(1e-5);
        // Inward normal for clockwise polygon in screen space (y-down): (-ey, ex).
        let nx = (-ey / len) * sign;
        let ny = (ex / len) * sign;
        edges[i] = (a.x, a.y, nx, ny);
    }

    let rgb = [rgba[0], rgba[1], rgba[2]];
    let base_a = rgba[3] as f32;

    for y in iy0..iy1 {
        let py = y as f32 + 0.5;
        let row = &mut pixels[y as usize * stride..];
        for x in ix0..ix1 {
            let px = x as f32 + 0.5;
            let mut min_dist = f32::INFINITY;
            for &(ax, ay, nx, ny) in &edges {
                let d = (px - ax) * nx + (py - ay) * ny;
                min_dist = min_dist.min(d);
            }
            let cov = (min_dist + 0.5).clamp(0.0, 1.0);
            if cov > 0.004 {
                let a = (cov * base_a).round() as u8;
                blend_pixel(&mut row[x as usize], rgb, a);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_drawn_below_a_lower_window_is_left_alone() {
        let mut rows = [false; 39];
        mark_bbox_rows([0.0, 64.5 * 20.0, 100.0, 66.0 * 20.0], 0, 0.0, 20, &mut rows);
        assert!(rows.iter().all(|r| !r));
        mark_bbox_rows([0.0, 38.0 * 20.0, 100.0, 50.0 * 20.0], 0, 0.0, 20, &mut rows);
        assert!(rows[38] && !rows[36]);
    }
    use crate::cursor::CursorAnimator;
    use crate::pty::GridSize;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::Config as TermConfig;
    use alacritty_terminal::vte::ansi::Processor;

    #[test]
    fn vttest_cursor_scroll_region_and_insert_delete_lines() {
        let mut term = Term::new(TermConfig::default(), &GridSize { cols: 20, lines: 6 }, VoidListener);
        let mut parser: Processor = Processor::new();
        // Fill lines 1..6, set scroll region 2..5 (DECSTBM), insert/delete lines, DECSCUSR beam.
        parser.advance(
            &mut term,
            b"L1\r\nL2\r\nL3\r\nL4\r\nL5\r\nL6\x1b[2;5r\x1b[3;1H\x1b[1M\x1b[2;1H\x1b[1L\x1b[6 q",
        );
        assert_eq!(term.grid()[Line(0)][Column(0)].c, 'L');
        assert_eq!(term.grid()[Line(0)][Column(1)].c, '1');
        // Line 2 became blank after insert line; line 6 stayed untouched outside scroll region.
        assert_eq!(term.grid()[Line(1)][Column(0)].c, ' ');
        assert_eq!(term.grid()[Line(5)][Column(1)].c, '6');
        assert_eq!(term.cursor_style().shape, CursorShape::Beam);
    }

    #[test]
    fn soft_renderer_dirty_rows_and_cursor_render_cleanly() {
        let mut term = Term::new(TermConfig::default(), &GridSize { cols: 30, lines: 8 }, VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, b"Hello \x1b[32mWiLi\x1b[0m \xe2\x94\x80\xe2\x96\x88");
        let palette = Palette::from_theme(true, favor_config::Accent::Ocean, 0.92);
        let mut fonts = FontEngine::new("JetBrains Mono", 14.0);
        let mut soft = SoftRenderer::new();
        let mut cur = CursorAnimator::new();
        cur.set_target(0, 0, 12.0, 12.0, 9.0, 18.0, CursorShape::Block, true);
        let search = SearchState::default();
        let ov = RenderOverlays {
            cursor: cur.frame(),
            search: &search,
            hovered_link: None,
            scroll_px_offset: 0.0,
            pad_px: 12,
        };
        let img1 = soft.render(&mut term, &palette, &mut fonts, 320, 200, &ov);
        assert_eq!(img1.size(), slint::SharedPixelBuffer::<Rgba8Pixel>::new(320, 200).size());
        // Incremental dirty-row update on a single appended character.
        parser.advance(&mut term, b"!");
        let img2 = soft.render(&mut term, &palette, &mut fonts, 320, 200, &ov);
        assert_eq!(img2.size(), img1.size());
    }
}
