use std::{io::Read, time::Duration};

use tracing::warn;
use xcursor::{
    parser::{parse_xcursor, Image},
    CursorTheme,
};

static FALLBACK_CURSOR_DATA: &[u8] = include_bytes!("../resources/cursor.rgba");

fn fallback_cursor_image() -> Image {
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

pub struct Cursor {
    icons: Vec<Image>,
    size: u32,
}

impl Cursor {
    pub fn load() -> Cursor {
        let name = std::env::var("XCURSOR_THEME")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "default".into());
        let size = std::env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&s| s > 0)
            .unwrap_or(24);

        let theme = CursorTheme::load(&name);
        let icons = load_icon(&theme)
            .ok()
            .filter(|icons| !icons.is_empty())
            .unwrap_or_else(|| {
                warn!("Unable to load xcursor theme '{}', using fallback cursor", name);
                vec![fallback_cursor_image()]
            });

        Cursor { icons, size }
    }

    pub fn get_image(&self, scale: u32, time: Duration) -> Image {
        let size = self.size.saturating_mul(scale.max(1));
        frame(time.as_millis() as u32, size, &self.icons)
            .unwrap_or_else(fallback_cursor_image)
    }
}

fn nearest_images(size: u32, images: &[Image]) -> Option<impl Iterator<Item = &Image>> {
    // Follow the nominal size of the cursor to choose the nearest match.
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

#[derive(thiserror::Error, Debug)]
enum Error {
    #[error("Theme has no default cursor")]
    NoDefaultCursor,
    #[error("Error opening xcursor file: {0}")]
    File(#[from] std::io::Error),
    #[error("Failed to parse XCursor file")]
    Parse,
}

fn load_icon(theme: &CursorTheme) -> Result<Vec<Image>, Error> {
    let icon_path = theme.load_icon("default").ok_or(Error::NoDefaultCursor)?;
    let mut cursor_file = std::fs::File::open(icon_path)?;
    let mut cursor_data = Vec::new();
    cursor_file.read_to_end(&mut cursor_data)?;
    parse_xcursor(&cursor_data).ok_or(Error::Parse)
}
