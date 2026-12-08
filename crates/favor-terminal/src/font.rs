//! Font discovery, fallback chain (JetBrains Mono → DejaVu Sans Mono → Noto Sans Mono +
//! symbols/emoji/CJK), cell metrics, and cached `swash` glyph rasterization.

use crate::boxdraw;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::Format;
use swash::{CacheKey, FontRef};

/// Loaded font bytes + swash offset & cache key.
struct FontFace {
    data: Vec<u8>,
    offset: u32,
    key: CacheKey,
}

impl FontFace {
    fn load(path: &Path) -> Option<Self> {
        let data = std::fs::read(path).ok()?;
        let font = FontRef::from_index(&data, 0)?;
        let offset = font.offset;
        let key = font.key;
        Some(Self { data, offset, key })
    }

    fn as_ref(&self) -> FontRef<'_> {
        FontRef {
            data: &self.data,
            offset: self.offset,
            key: self.key,
        }
    }

    fn map_char(&self, ch: char) -> u16 {
        self.as_ref().charmap().map(ch)
    }
}

/// Physical pixel metrics for one terminal grid cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellMetrics {
    pub cell_w: u32,
    pub cell_h: u32,
    /// Distance in pixels from the top of the cell to the text baseline.
    pub baseline: i32,
    /// Distance from top of cell to underline stroke.
    pub underline_y: i32,
    /// Distance from top of cell to strikethrough stroke.
    pub strikeout_y: i32,
    /// Stroke thickness in pixels (>= 1).
    pub stroke_thickness: i32,
}

/// A rasterized glyph ready for CPU blitting or GPU atlas upload.
#[derive(Debug, Clone)]
pub struct RasterGlyph {
    pub width: u32,
    pub height: u32,
    /// Offset from cell left edge (in pixels).
    pub left: i32,
    /// Offset from cell top edge (in pixels).
    pub top: i32,
    /// True when `data` is 4-byte RGBA (e.g. color emoji); false when 1-byte alpha mask.
    pub is_color: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub ch: char,
    pub bold: bool,
    pub italic: bool,
    pub wide: bool,
}

/// Manages font faces, metrics, and glyph rasterization cache for one logical font configuration.
pub struct FontEngine {
    family: String,
    size_px: f32,
    /// Primary style faces: [regular, bold, italic, bold_italic].
    primary: [Option<FontFace>; 4],
    /// Secondary fallback faces searched in order when the primary lacks a glyph.
    fallbacks: Vec<FontFace>,
    metrics: CellMetrics,
    scale_ctx: ScaleContext,
    cache: HashMap<GlyphKey, RasterGlyph>,
    /// Incremented whenever font family or physical size changes (invalidates GPU atlas).
    epoch: u64,
}

impl FontEngine {
    pub fn new(family: &str, size_px: f32) -> Self {
        let mut engine = Self {
            family: String::new(),
            size_px: 0.0,
            primary: [None, None, None, None],
            fallbacks: Vec::new(),
            metrics: CellMetrics {
                cell_w: 9,
                cell_h: 18,
                baseline: 14,
                underline_y: 16,
                strikeout_y: 9,
                stroke_thickness: 1,
            },
            scale_ctx: ScaleContext::new(),
            cache: HashMap::new(),
            epoch: 1,
        };
        engine.configure(family, size_px);
        engine
    }

    pub fn metrics(&self) -> CellMetrics {
        self.metrics
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Updates font family or physical pixel size; reloads faces and clears cache only when changed.
    pub fn configure(&mut self, family: &str, size_px: f32) -> bool {
        let size_px = size_px.clamp(8.0, 96.0);
        let family_changed = self.family != family;
        let size_changed = (self.size_px - size_px).abs() > 0.05;
        if !family_changed && !size_changed {
            return false;
        }
        self.family = family.to_string();
        self.size_px = size_px;
        if family_changed {
            self.load_faces(family);
        }
        self.recompute_metrics();
        self.cache.clear();
        self.epoch = self.epoch.wrapping_add(1);
        true
    }

    fn load_faces(&mut self, family: &str) {
        self.primary = find_family_faces(family);
        // If requested family isn't installed, fall back to JetBrains Mono → DejaVu Sans Mono → Noto Sans Mono.
        if self.primary[0].is_none() {
            for fallback_fam in ["JetBrains Mono", "DejaVu Sans Mono", "Noto Sans Mono"] {
                if !fallback_fam.eq_ignore_ascii_case(family) {
                    let faces = find_family_faces(fallback_fam);
                    if faces[0].is_some() {
                        self.primary = faces;
                        break;
                    }
                }
            }
        }

        self.fallbacks.clear();
        for path in fallback_font_paths() {
            if let Some(face) = FontFace::load(&path) {
                self.fallbacks.push(face);
            }
        }
    }

    fn recompute_metrics(&mut self) {
        let size = self.size_px;
        let (cell_w, cell_h, baseline) = if let Some(face) = self.primary[0].as_ref() {
            let fref = face.as_ref();
            let m = fref.metrics(&[]).scale(size);
            let gid = fref.charmap().map('M');
            let adv = fref.glyph_metrics(&[]).scale(size).advance_width(gid);
            let cw = adv.round().max(4.0) as u32;
            let raw_h = m.ascent + m.descent + m.leading;
            let ch = (raw_h * 1.15).ceil().max(size.ceil()) as u32;
            let extra = (ch as f32 - (m.ascent + m.descent)).max(0.0);
            let base = (m.ascent + extra * 0.45).round() as i32;
            (cw, ch, base)
        } else {
            let cw = (size * 0.6).round().max(5.0) as u32;
            let ch = (size * 1.25).ceil().max(10.0) as u32;
            (cw, ch, (size * 0.95).round() as i32)
        };

        let stroke = (size / 14.0).round().clamp(1.0, 3.0) as i32;
        let underline_y = (baseline + (cell_h as i32 - baseline).max(2) / 2).min(cell_h as i32 - stroke);
        let strikeout_y = (baseline * 65 / 100).max(1);

        self.metrics = CellMetrics {
            cell_w,
            cell_h,
            baseline,
            underline_y,
            strikeout_y,
            stroke_thickness: stroke,
        };
    }

    /// Returns a cached rasterized glyph for `key` (procedural box/block/powerline or swash).
    pub fn rasterize(&mut self, key: GlyphKey) -> &RasterGlyph {
        if !self.cache.contains_key(&key) {
            let glyph = self.rasterize_uncached(key);
            self.cache.insert(key, glyph);
        }
        // Safe: just inserted above if absent.
        &self.cache[&key]
    }

    fn rasterize_uncached(&mut self, key: GlyphKey) -> RasterGlyph {
        let m = self.metrics;
        let target_w = if key.wide { m.cell_w * 2 } else { m.cell_w };

        // Procedural pixel-exact box drawing, block elements, braille, and Powerline glyphs.
        if let Some(mask) = boxdraw::rasterize(key.ch, m.cell_w, m.cell_h) {
            return RasterGlyph {
                width: m.cell_w,
                height: m.cell_h,
                left: 0,
                top: 0,
                is_color: false,
                data: mask,
            };
        }

        if key.ch == ' ' || key.ch == '\0' {
            return RasterGlyph {
                width: 0,
                height: 0,
                left: 0,
                top: 0,
                is_color: false,
                data: Vec::new(),
            };
        }

        // Select best matching primary face or fallback face.
        let style_idx = (key.bold as usize) | ((key.italic as usize) << 1);
        let mut selected: Option<(FontRef<'_>, u16, bool, bool)> = None;

        if let Some(face) = self.primary[style_idx].as_ref() {
            let gid = face.map_char(key.ch);
            if gid != 0 {
                selected = Some((face.as_ref(), gid, false, false));
            }
        }
        if selected.is_none() {
            if let Some(face) = self.primary[0].as_ref() {
                let gid = face.map_char(key.ch);
                if gid != 0 {
                    selected = Some((face.as_ref(), gid, key.bold, key.italic));
                }
            }
        }
        if selected.is_none() {
            for face in &self.fallbacks {
                let gid = face.map_char(key.ch);
                if gid != 0 {
                    selected = Some((face.as_ref(), gid, key.bold, key.italic));
                    break;
                }
            }
        }

        let Some((font_ref, gid, synth_bold, synth_italic)) = selected else {
            return RasterGlyph {
                width: 0,
                height: 0,
                left: 0,
                top: 0,
                is_color: false,
                data: Vec::new(),
            };
        };

        let mut scaler = self
            .scale_ctx
            .builder(font_ref)
            .size(self.size_px)
            .hint(true)
            .build();

        let mut render = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ]);
        render.format(Format::Alpha);
        if synth_bold {
            render.embolden(self.size_px * 0.04);
        }
        if synth_italic {
            render.transform(Some(swash::zeno::Transform::skew(
                swash::zeno::Angle::from_degrees(-12.0),
                swash::zeno::Angle::ZERO,
            )));
        }

        let Some(img) = render.render(&mut scaler, gid) else {
            return RasterGlyph {
                width: 0,
                height: 0,
                left: 0,
                top: 0,
                is_color: false,
                data: Vec::new(),
            };
        };

        match img.content {
            swash::scale::image::Content::Color => {
                // Fit color emoji cleanly inside the 1-cell or 2-cell bounding box.
                let (w, h, rgba) = fit_color_bitmap(
                    img.placement.width,
                    img.placement.height,
                    &img.data,
                    target_w,
                    m.cell_h,
                );
                let left = ((target_w as i32 - w as i32) / 2).max(0);
                let top = ((m.cell_h as i32 - h as i32) / 2).max(0);
                RasterGlyph {
                    width: w,
                    height: h,
                    left,
                    top,
                    is_color: true,
                    data: rgba,
                }
            }
            swash::scale::image::Content::Mask => RasterGlyph {
                width: img.placement.width,
                height: img.placement.height,
                left: img.placement.left,
                top: m.baseline - img.placement.top,
                is_color: false,
                data: img.data,
            },
            swash::scale::image::Content::SubpixelMask => {
                // Convert RGBA subpixel mask to luminance alpha mask.
                let alpha: Vec<u8> = img
                    .data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| ((c[0] as u16 + c[1] as u16 + c[2] as u16) / 3) as u8)
                    .collect();
                RasterGlyph {
                    width: img.placement.width,
                    height: img.placement.height,
                    left: img.placement.left,
                    top: m.baseline - img.placement.top,
                    is_color: false,
                    data: alpha,
                }
            }
        }
    }
}

/// Bilinearly downscales an oversized RGBA bitmap (such as NotoColorEmoji) to fit `max_w x max_h`.
fn fit_color_bitmap(src_w: u32, src_h: u32, src: &[u8], max_w: u32, max_h: u32) -> (u32, u32, Vec<u8>) {
    if src_w == 0 || src_h == 0 || (src_w <= max_w && src_h <= max_h) {
        return (src_w, src_h, src.to_vec());
    }
    let scale = (max_w as f32 / src_w as f32).min(max_h as f32 / src_h as f32);
    let dst_w = ((src_w as f32 * scale).round() as u32).max(1);
    let dst_h = ((src_h as f32 * scale).round() as u32).max(1);
    let mut dst = vec![0u8; (dst_w * dst_h * 4) as usize];

    for y in 0..dst_h {
        let sy = ((y as f32 + 0.5) / scale - 0.5).clamp(0.0, (src_h - 1) as f32);
        let y0 = sy.floor() as u32;
        let y1 = (y0 + 1).min(src_h - 1);
        let fy = sy - y0 as f32;
        for x in 0..dst_w {
            let sx = ((x as f32 + 0.5) / scale - 0.5).clamp(0.0, (src_w - 1) as f32);
            let x0 = sx.floor() as u32;
            let x1 = (x0 + 1).min(src_w - 1);
            let fx = sx - x0 as f32;

            let idx = |px: u32, py: u32| ((py * src_w + px) * 4) as usize;
            let c00 = &src[idx(x0, y0)..idx(x0, y0) + 4];
            let c10 = &src[idx(x1, y0)..idx(x1, y0) + 4];
            let c01 = &src[idx(x0, y1)..idx(x0, y1) + 4];
            let c11 = &src[idx(x1, y1)..idx(x1, y1) + 4];

            let out = ((y * dst_w + x) * 4) as usize;
            for ch in 0..4 {
                let top = c00[ch] as f32 * (1.0 - fx) + c10[ch] as f32 * fx;
                let bot = c01[ch] as f32 * (1.0 - fx) + c11[ch] as f32 * fx;
                dst[out + ch] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    (dst_w, dst_h, dst)
}

fn font_search_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/usr/share/fonts/truetype/jetbrains-mono"),
        PathBuf::from("/usr/share/fonts/truetype/dejavu"),
        PathBuf::from("/usr/share/fonts/truetype/noto"),
        PathBuf::from("/usr/share/fonts/truetype/liberation"),
        PathBuf::from("/usr/share/fonts/truetype/ubuntu"),
        PathBuf::from("/usr/share/fonts/opentype/noto"),
        PathBuf::from("/usr/share/fonts/truetype/arphic"),
        PathBuf::from("/usr/local/share/fonts"),
        // Development workspace staged fonts (for local `--screenshots` runs before image packing).
        PathBuf::from("build/extra-drivers/usr/share/fonts/truetype/jetbrains-mono"),
        PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../build/extra-drivers/usr/share/fonts/truetype/jetbrains-mono"
        )),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/fonts"));
    }
    dirs
}

fn find_file(names: &[&str]) -> Option<PathBuf> {
    let dirs = font_search_dirs();
    for dir in &dirs {
        for name in names {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn find_family_faces(family: &str) -> [Option<FontFace>; 4] {
    let (reg, bold, ital, bi): (&[&str], &[&str], &[&str], &[&str]) =
        match family.to_ascii_lowercase().as_str() {
            "dejavu sans mono" => (
                &["DejaVuSansMono.ttf"],
                &["DejaVuSansMono-Bold.ttf"],
                &["DejaVuSansMono-Oblique.ttf"],
                &["DejaVuSansMono-BoldOblique.ttf"],
            ),
            "noto sans mono" => (
                &["NotoSansMono-Regular.ttf", "NotoMono-Regular.ttf"],
                &["NotoSansMono-Bold.ttf"],
                &["NotoSansMono-Regular.ttf"],
                &["NotoSansMono-Bold.ttf"],
            ),
            _ => (
                &["JetBrainsMono-Regular.ttf", "JetBrainsMonoNL-Regular.ttf"],
                &["JetBrainsMono-Bold.ttf", "JetBrainsMonoNL-Bold.ttf"],
                &["JetBrainsMono-Italic.ttf", "JetBrainsMonoNL-Italic.ttf"],
                &["JetBrainsMono-BoldItalic.ttf", "JetBrainsMonoNL-BoldItalic.ttf"],
            ),
        };
    [
        find_file(reg).and_then(|p| FontFace::load(&p)),
        find_file(bold).and_then(|p| FontFace::load(&p)),
        find_file(ital).and_then(|p| FontFace::load(&p)),
        find_file(bi).and_then(|p| FontFace::load(&p)),
    ]
}

fn fallback_font_paths() -> Vec<PathBuf> {
    let candidates: &[&[&str]] = &[
        &["DejaVuSansMono.ttf"],
        &["NotoColorEmoji.ttf"],
        &["NotoSansSymbols2-Regular.ttf"],
        &["NotoSansSymbols-Regular.ttf"],
        &["DejaVuSans.ttf"],
        &["NotoSans-Regular.ttf"],
        &["NotoSansCJK-Regular.ttc", "uming.ttc", "ukai.ttc"],
    ];
    candidates
        .iter()
        .filter_map(|names| find_file(names))
        .collect()
}
