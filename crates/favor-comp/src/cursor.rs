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
}

impl Cursor {
    /// Changes the pointer size (Settings → Mouse); images reload lazily in the new size and
    /// apps started afterwards inherit `XCURSOR_SIZE`.
    pub fn set_size(&mut self, size: u32) {
        let size = size.clamp(16, 128);
        if size != self.size {
            self.size = size;
            self.cache.clear();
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
        }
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
