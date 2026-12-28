use std::{collections::HashMap, io::Read, time::Duration};

use smithay::input::pointer::CursorIcon;
use tracing::warn;
use xcursor::{
    parser::{parse_xcursor, Image},
    CursorTheme,
};

static FALLBACK_CURSOR_DATA: &[u8] = include_bytes!("../resources/cursor.rgba");

fn fallback_default_cursor() -> Image {
    Image {
        size: 32,
        width: 64,
        height: 64,
        xhot: 1,
        yhot: 1,
        delay: 1,
        pixels_rgba: Vec::from(FALLBACK_CURSOR_DATA),
        pixels_argb: Vec::new(),
    }
}

/// Loads XCursor themes (defaulting to Adwaita) with per-shape caching and procedural fallbacks.
pub struct Cursor {
    theme: CursorTheme,
    fallback_theme: CursorTheme,
    size: u32,
    cache: HashMap<CursorIcon, Vec<Image>>,
    stylus_cache: HashMap<(bool, bool, [u8; 3], u32), Image>,
}

impl Cursor {
    /// Changes the pointer size (Settings → Mouse); images reload lazily in the new size and
    /// apps started afterwards inherit `XCURSOR_SIZE`.
    pub fn set_size(&mut self, size: u32) {
        let size = size.clamp(16, 128);
        if size != self.size {
            self.size = size;
            self.cache.clear();
            self.stylus_cache.clear();
            std::env::set_var("XCURSOR_SIZE", size.to_string());
        }
    }

    pub fn load() -> Cursor {
        let name = std::env::var("XCURSOR_THEME")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Adwaita".into());
        // Settings → Mouse → Pointer size wins over the environment.
        let from_settings = favor_config::Settings::load(&favor_config::favor_root()).pointer.cursor_size;
        let size = Some(from_settings)
            .filter(|s| (16..=128).contains(s))
            .or_else(|| std::env::var("XCURSOR_SIZE").ok().and_then(|s| s.parse().ok()).filter(|&s| s > 0))
            .unwrap_or(24);
        std::env::set_var("XCURSOR_SIZE", size.to_string());

        let theme = CursorTheme::load(&name);
        let fallback_theme = CursorTheme::load("default");
        let default_aliases = [CursorIcon::Default.name(), "left_ptr", "arrow"];
        let default_icons = load_icon_aliases(&theme, &default_aliases)
            .or_else(|| load_icon_aliases(&fallback_theme, &default_aliases))
            .unwrap_or_else(|| {
                warn!(
                    "Unable to load xcursor theme '{}' (or default), using fallback cursor",
                    name
                );
                vec![fallback_default_cursor()]
            });

        let mut cache = HashMap::new();
        cache.insert(CursorIcon::Default, default_icons);

        Cursor {
            theme,
            fallback_theme,
            size,
            cache,
            stylus_cache: HashMap::new(),
        }
    }

    /// Returns a crisp, anti-aliased precision stylus or eraser cursor (centered hotspot),
    /// visually distinct from the mouse arrow. Cached per `(is_eraser, tip_down, accent_rgb, scale)`.
    pub fn get_stylus_image(
        &mut self,
        is_eraser: bool,
        tip_down: bool,
        accent_rgb: [u8; 3],
        scale: u32,
    ) -> Image {
        let sc = scale.clamp(1, 3);
        let key = (is_eraser, tip_down, accent_rgb, sc);
        self.stylus_cache
            .entry(key)
            .or_insert_with(|| render_stylus_cursor(is_eraser, tip_down, accent_rgb, sc))
            .clone()
    }

    pub fn get_image(&mut self, icon: CursorIcon, scale: u32, time: Duration) -> Image {
        let size = self.size.saturating_mul(scale.max(1));
        let icons = self.cache.entry(icon).or_insert_with(|| {
            let names = cursor_icon_aliases(icon);
            load_icon_aliases(&self.theme, &names)
                .or_else(|| load_icon_aliases(&self.fallback_theme, &names))
                .unwrap_or_else(|| vec![fallback_cursor_for_icon(icon)])
        });

        frame(time.as_millis() as u32, size, icons).unwrap_or_else(|| fallback_cursor_for_icon(icon))
    }
}

fn cursor_icon_aliases(icon: CursorIcon) -> Vec<&'static str> {
    let mut names = vec![icon.name()];
    match icon {
        CursorIcon::Default => names.extend_from_slice(&["left_ptr", "arrow", "top_left_arrow"]),
        CursorIcon::ContextMenu => names.extend_from_slice(&["context-menu", "left_ptr"]),
        CursorIcon::Help => names.extend_from_slice(&["question_arrow", "whats_this", "help"]),
        CursorIcon::Pointer => names.extend_from_slice(&["hand2", "hand1", "pointing_hand"]),
        CursorIcon::Progress => names.extend_from_slice(&["left_ptr_watch", "half-busy", "watch"]),
        CursorIcon::Wait => names.extend_from_slice(&["watch", "wait", "clock"]),
        CursorIcon::Cell => names.extend_from_slice(&["plus", "crosshair"]),
        CursorIcon::Crosshair => names.extend_from_slice(&["cross", "tcross", "crosshair"]),
        CursorIcon::Text => names.extend_from_slice(&["xterm", "ibeam", "text"]),
        CursorIcon::VerticalText => names.extend_from_slice(&["vertical-text", "xterm"]),
        CursorIcon::Alias => names.extend_from_slice(&["link", "dnd-link"]),
        CursorIcon::Copy => names.extend_from_slice(&["copy", "dnd-copy", "plus"]),
        CursorIcon::Move => names.extend_from_slice(&["fleur", "move", "dnd-move", "grabbing"]),
        CursorIcon::NoDrop => names.extend_from_slice(&["no-drop", "dnd-no-drop", "crossed_circle", "not-allowed"]),
        CursorIcon::NotAllowed => names.extend_from_slice(&["not-allowed", "crossed_circle", "pirate"]),
        CursorIcon::Grab => names.extend_from_slice(&["grab", "openhand", "hand1"]),
        CursorIcon::Grabbing => names.extend_from_slice(&["grabbing", "closedhand", "fleur", "move"]),
        CursorIcon::AllScroll => names.extend_from_slice(&["all-scroll", "fleur", "move"]),
        CursorIcon::ColResize => names.extend_from_slice(&["col-resize", "split_h", "sb_h_double_arrow", "ew-resize"]),
        CursorIcon::RowResize => names.extend_from_slice(&["row-resize", "split_v", "sb_v_double_arrow", "ns-resize"]),
        CursorIcon::NResize => names.extend_from_slice(&["ns-resize", "top_side", "sb_v_double_arrow"]),
        CursorIcon::SResize => names.extend_from_slice(&["ns-resize", "bottom_side", "sb_v_double_arrow"]),
        CursorIcon::EResize => names.extend_from_slice(&["ew-resize", "right_side", "sb_h_double_arrow"]),
        CursorIcon::WResize => names.extend_from_slice(&["ew-resize", "left_side", "sb_h_double_arrow"]),
        CursorIcon::NsResize => names.extend_from_slice(&["ns-resize", "v_double_arrow", "sb_v_double_arrow"]),
        CursorIcon::EwResize => names.extend_from_slice(&["ew-resize", "h_double_arrow", "sb_h_double_arrow"]),
        CursorIcon::NwResize => names.extend_from_slice(&["nwse-resize", "top_left_corner", "bd_double_arrow"]),
        CursorIcon::SeResize => names.extend_from_slice(&["nwse-resize", "bottom_right_corner", "bd_double_arrow"]),
        CursorIcon::NwseResize => names.extend_from_slice(&["nwse-resize", "bd_double_arrow", "size_fdiag"]),
        CursorIcon::NeResize => names.extend_from_slice(&["nesw-resize", "top_right_corner", "fd_double_arrow"]),
        CursorIcon::SwResize => names.extend_from_slice(&["nesw-resize", "bottom_left_corner", "fd_double_arrow"]),
        CursorIcon::NeswResize => names.extend_from_slice(&["nesw-resize", "fd_double_arrow", "size_bdiag"]),
        CursorIcon::ZoomIn => names.extend_from_slice(&["zoom-in"]),
        CursorIcon::ZoomOut => names.extend_from_slice(&["zoom-out"]),
        _ => {}
    }
    names
}

fn load_icon_aliases(theme: &CursorTheme, names: &[&str]) -> Option<Vec<Image>> {
    for name in names {
        if let Some(icon_path) = theme.load_icon(name) {
            if let Ok(mut file) = std::fs::File::open(icon_path) {
                let mut data = Vec::new();
                if file.read_to_end(&mut data).is_ok() {
                    if let Some(images) = parse_xcursor(&data) {
                        if !images.is_empty() {
                            return Some(images);
                        }
                    }
                }
            }
        }
    }
    None
}

fn nearest_images(size: u32, images: &[Image]) -> Option<impl Iterator<Item = &Image>> {
    let nearest_image = images
        .iter()
        .min_by_key(|image| (size as i32 - image.size as i32).abs())?;

    Some(
        images
            .iter()
            .filter(move |image| image.width == nearest_image.width && image.height == nearest_image.height),
    )
}

fn frame(mut millis: u32, size: u32, images: &[Image]) -> Option<Image> {
    let total: u32 = nearest_images(size, images)?.fold(0u32, |acc, image| acc.saturating_add(image.delay));
    if total == 0 {
        return nearest_images(size, images)?.next().cloned();
    }
    millis %= total;

    for img in nearest_images(size, images)? {
        if millis < img.delay {
            return Some(img.clone());
        }
        millis -= img.delay;
    }

    nearest_images(size, images)?.next().cloned()
}

/// Crisp 24x24 procedural resize / move cursor fallback for environments without xcursor themes.
fn fallback_cursor_for_icon(icon: CursorIcon) -> Image {
    use std::f32::consts::FRAC_1_SQRT_2;
    match icon {
        CursorIcon::NResize | CursorIcon::SResize | CursorIcon::NsResize => render_double_arrow(0.0, 1.0),
        CursorIcon::EResize | CursorIcon::WResize | CursorIcon::EwResize => render_double_arrow(1.0, 0.0),
        CursorIcon::NwResize | CursorIcon::SeResize | CursorIcon::NwseResize => {
            render_double_arrow(FRAC_1_SQRT_2, FRAC_1_SQRT_2)
        }
        CursorIcon::NeResize | CursorIcon::SwResize | CursorIcon::NeswResize => {
            render_double_arrow(FRAC_1_SQRT_2, -FRAC_1_SQRT_2)
        }
        CursorIcon::Move | CursorIcon::Grabbing | CursorIcon::AllScroll => render_four_way_arrow(),
        _ => fallback_default_cursor(),
    }
}

fn render_double_arrow(dx: f32, dy: f32) -> Image {
    let size = 24usize;
    let mut pixels = vec![0u8; size * size * 4];
    let cx = 12.0_f32;
    let cy = 12.0_f32;
    let px_vec = -dy;
    let py_vec = dx;

    for y in 0..size {
        for x in 0..size {
            let rx = x as f32 + 0.5 - cx;
            let ry = y as f32 + 0.5 - cy;
            let along = (rx * dx + ry * dy).abs();
            let across = (rx * px_vec + ry * py_vec).abs();

            // Double-headed arrow: shaft (along <= 5.5, across <= 1.2) + heads (5.0..=9.5).
            let in_shaft = along <= 5.5 && across <= 1.25;
            let in_head = (4.8..=9.5).contains(&along) && across <= (9.5 - along) * 0.95;
            let in_fill = in_shaft || in_head;

            let border_shaft = along <= 6.5 && across <= 2.3;
            let border_head = (3.8..=10.7).contains(&along) && across <= (10.7 - along) * 0.95;
            let in_outline = border_shaft || border_head;

            let idx = (y * size + x) * 4;
            if in_fill {
                pixels[idx..idx + 4].copy_from_slice(&[250, 252, 255, 255]);
            } else if in_outline {
                pixels[idx..idx + 4].copy_from_slice(&[12, 16, 28, 235]);
            }
        }
    }

    Image {
        size: size as u32,
        width: size as u32,
        height: size as u32,
        xhot: 12,
        yhot: 12,
        delay: 1,
        pixels_rgba: pixels,
        pixels_argb: Vec::new(),
    }
}

fn render_four_way_arrow() -> Image {
    let h = render_double_arrow(1.0, 0.0);
    let v = render_double_arrow(0.0, 1.0);
    let mut pixels = h.pixels_rgba;
    for i in (0..pixels.len()).step_by(4) {
        let va = v.pixels_rgba[i + 3];
        if va > pixels[i + 3] || (v.pixels_rgba[i] > 200 && pixels[i] < 200) {
            pixels[i..i + 4].copy_from_slice(&v.pixels_rgba[i..i + 4]);
        }
    }
    Image {
        pixels_rgba: pixels,
        ..h
    }
}

/// Renders a crisp, high-contrast anti-aliased stylus or eraser cursor (32×32 @1x) centered on
/// `(size/2, size/2)`.
/// - Pen hovering: thin white precision ring with dark halo, 4 fine crosshair ticks, and exact center dot.
/// - Pen touching (`tip_down`): inner ring + center dot light up with FavorOS accent color.
/// - Eraser: rounded square eraser outline with dark halo and soft rose/accent indicator dot.
fn render_stylus_cursor(is_eraser: bool, tip_down: bool, accent: [u8; 3], scale: u32) -> Image {
    let sc = scale.clamp(1, 3) as usize;
    let size = 32 * sc;
    let s = sc as f32;
    let cx = (size as f32) * 0.5;
    let cy = (size as f32) * 0.5;
    let mut pixels = vec![0u8; size * size * 4];

    let blend = |dst: &mut [u8], r: u8, g: u8, b: u8, a: f32| {
        let a = a.clamp(0.0, 1.0);
        if a <= 0.001 {
            return;
        }
        let da = dst[3] as f32 / 255.0;
        let out_a = a + da * (1.0 - a);
        if out_a <= 0.001 {
            return;
        }
        let mix = |src_c: u8, dst_c: u8| -> u8 {
            let v = (src_c as f32 * a + dst_c as f32 * da * (1.0 - a)) / out_a;
            v.round().clamp(0.0, 255.0) as u8
        };
        dst[0] = mix(r, dst[0]);
        dst[1] = mix(g, dst[1]);
        dst[2] = mix(b, dst[2]);
        dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    };

    let smoothstep = |edge0: f32, edge1: f32, x: f32| -> f32 {
        let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };

    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5 - cx) / s;
            let dy = (y as f32 + 0.5 - cy) / s;
            let dist = dx.hypot(dy);
            let idx = (y * size + x) * 4;
            let px = &mut pixels[idx..idx + 4];

            if is_eraser {
                // Rounded square SDF of half-size 7.0, corner radius 2.5
                let qx = dx.abs() - 4.5;
                let qy = dy.abs() - 4.5;
                let sdf = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - 2.5;
                let halo = 1.0 - smoothstep(1.2, 2.3, sdf.abs());
                if halo > 0.0 {
                    blend(px, 12, 16, 28, halo * 0.85);
                }
                let stroke = 1.0 - smoothstep(0.55, 1.25, sdf.abs());
                if stroke > 0.0 {
                    if tip_down {
                        blend(px, 244, 114, 182, stroke);
                    } else {
                        blend(px, 250, 252, 255, stroke);
                    }
                }
                // Soft inner tint when touching with eraser
                if sdf < -0.5 {
                    let fill_a = if tip_down { 0.28 } else { 0.10 };
                    blend(px, 244, 114, 182, fill_a);
                }
                // Center precision dot
                let dot = 1.0 - smoothstep(1.1, 1.8, dist);
                if dot > 0.0 {
                    blend(px, 244, 114, 182, dot);
                }
            } else {
                // Precision pen reticle: outer ring + 4 fine ticks + exact center pinpoint
                let ring_r = if tip_down { 6.2 } else { 7.5 };
                let ring_d = (dist - ring_r).abs();

                // 4 outer ticks along N/E/S/W between r = ring_r + 1.5 .. ring_r + 5.0
                let on_h_tick = dy.abs() <= 1.2 && dx.abs() >= ring_r + 1.2 && dx.abs() <= ring_r + 5.2;
                let on_v_tick = dx.abs() <= 1.2 && dy.abs() >= ring_r + 1.2 && dy.abs() <= ring_r + 5.2;
                let on_tick_halo = (dy.abs() <= 2.0 && dx.abs() >= ring_r + 0.6 && dx.abs() <= ring_r + 5.8)
                    || (dx.abs() <= 2.0 && dy.abs() >= ring_r + 0.6 && dy.abs() <= ring_r + 5.8);

                // Dark contrast halo around ring & ticks
                let ring_halo = 1.0 - smoothstep(1.1, 2.2, ring_d);
                if ring_halo > 0.0 {
                    blend(px, 12, 16, 28, ring_halo * 0.85);
                } else if on_tick_halo {
                    blend(px, 12, 16, 28, 0.72);
                }

                // Bright ring & ticks (accent-tinted on tip_down)
                let ring_stroke = 1.0 - smoothstep(0.5, 1.15, ring_d);
                let (rr, rg, rb) = if tip_down {
                    (accent[0], accent[1], accent[2])
                } else {
                    (250, 252, 255)
                };
                if ring_stroke > 0.0 {
                    blend(px, rr, rg, rb, ring_stroke);
                }
                if on_h_tick || on_v_tick {
                    let across = if on_h_tick { dy.abs() } else { dx.abs() };
                    let tick_a = 1.0 - smoothstep(0.45, 1.1, across);
                    blend(px, 250, 252, 255, tick_a);
                }

                // Center pinpoint dot (dark outline + crisp white/accent center)
                let dot_halo = 1.0 - smoothstep(1.7, 2.5, dist);
                if dot_halo > 0.0 {
                    blend(px, 12, 16, 28, dot_halo * 0.85);
                }
                let dot = 1.0 - smoothstep(0.8, 1.5, dist);
                if dot > 0.0 {
                    blend(px, rr, rg, rb, dot);
                }
            }
        }
    }

    Image {
        size: size as u32,
        width: size as u32,
        height: size as u32,
        xhot: (size / 2) as u32,
        yhot: (size / 2) as u32,
        delay: 1,
        pixels_rgba: pixels,
        pixels_argb: Vec::new(),
    }
}
