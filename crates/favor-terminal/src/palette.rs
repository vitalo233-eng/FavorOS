//! FavorOS terminal colour palette (dark deep-navy & light porcelain-frost), ANSI 16,
//! 256-colour cube, truecolor resolution, and selection/search highlight colours.

use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::color::Colors as TermColors;
use alacritty_terminal::vte::ansi::{Color as AnsiColor, NamedColor, Rgb};

/// Resolved terminal colour palette following FavorOS `Theme` (dark/light + system accent).
#[derive(Debug, Clone, PartialEq)]
pub struct Palette {
    pub dark: bool,
    pub bg: [u8; 3],
    pub bg_alpha: u8,
    pub fg: [u8; 3],
    pub accent: [u8; 3],
    pub ansi: [[u8; 3]; 16],
    pub dim: [[u8; 3]; 8],
    pub selection_bg: [u8; 4],
    pub search_bg: [u8; 4],
    pub search_active_bg: [u8; 4],
    pub link_color: [u8; 3],
}

impl Palette {
    /// Builds a palette matching FavorOS dark/light mode, accent colour, and opacity (`0.5..=1.0`).
    pub fn from_theme(dark: bool, accent: favor_config::Accent, opacity: f32) -> Self {
        let rgb_u32 = accent.rgb();
        let accent_rgb = [
            ((rgb_u32 >> 16) & 0xFF) as u8,
            ((rgb_u32 >> 8) & 0xFF) as u8,
            (rgb_u32 & 0xFF) as u8,
        ];
        let bg_alpha = (opacity.clamp(0.5, 1.0) * 255.0).round() as u8;

        if dark {
            Self {
                dark: true,
                // Deep navy FavorOS window background (#0A1020)
                bg: [0x0A, 0x10, 0x20],
                bg_alpha,
                fg: [0xE6, 0xED, 0xF7],
                accent: accent_rgb,
                ansi: [
                    [0x15, 0x20, 0x38], // 0  Black
                    [0xFB, 0x71, 0x85], // 1  Red (FavorOS coral/danger)
                    [0x34, 0xD3, 0x99], // 2  Green (FavorOS emerald/ok)
                    [0xFB, 0xBF, 0x24], // 3  Yellow (FavorOS amber/warn)
                    [0x60, 0xA5, 0xFA], // 4  Blue
                    [0xC0, 0x84, 0xFC], // 5  Magenta (FavorOS violet)
                    [0x38, 0xBD, 0xF8], // 6  Cyan (FavorOS ocean)
                    [0xCB, 0xD5, 0xE1], // 7  White
                    [0x64, 0x74, 0x8B], // 8  Bright Black
                    [0xFD, 0xA4, 0xAF], // 9  Bright Red
                    [0x6E, 0xE7, 0xB7], // 10 Bright Green
                    [0xFD, 0xE6, 0x8A], // 11 Bright Yellow
                    [0x93, 0xC5, 0xFD], // 12 Bright Blue
                    [0xD8, 0xB4, 0xFE], // 13 Bright Magenta
                    [0x7D, 0xD3, 0xFC], // 14 Bright Cyan
                    [0xF8, 0xFA, 0xFC], // 15 Bright White
                ],
                dim: [
                    [0x0F, 0x17, 0x2A],
                    [0xBE, 0x4B, 0x62],
                    [0x23, 0x99, 0x6F],
                    [0xC2, 0x8E, 0x16],
                    [0x3B, 0x74, 0xB8],
                    [0x8E, 0x5B, 0xC2],
                    [0x24, 0x8B, 0xB8],
                    [0x94, 0xA3, 0xB8],
                ],
                selection_bg: [accent_rgb[0], accent_rgb[1], accent_rgb[2], 96],
                search_bg: [0xFB, 0xBF, 0x24, 96],
                search_active_bg: [0xFB, 0xBF, 0x24, 195],
                link_color: accent_rgb,
            }
        } else {
            Self {
                dark: false,
                // Porcelain frost FavorOS window background (#F4F7FD)
                bg: [0xF4, 0xF7, 0xFD],
                bg_alpha,
                fg: [0x0F, 0x17, 0x2A],
                accent: accent_rgb,
                ansi: [
                    [0x1E, 0x29, 0x3B], // 0  Black
                    [0xDC, 0x26, 0x26], // 1  Red
                    [0x05, 0x96, 0x69], // 2  Green
                    [0xB4, 0x53, 0x09], // 3  Yellow
                    [0x25, 0x63, 0xEB], // 4  Blue
                    [0x7C, 0x3A, 0xED], // 5  Magenta
                    [0x02, 0x84, 0xC7], // 6  Cyan
                    [0x64, 0x74, 0x8B], // 7  White
                    [0x47, 0x55, 0x69], // 8  Bright Black
                    [0xE1, 0x1D, 0x48], // 9  Bright Red
                    [0x10, 0xB9, 0x81], // 10 Bright Green
                    [0xD9, 0x77, 0x06], // 11 Bright Yellow
                    [0x3B, 0x82, 0xF6], // 12 Bright Blue
                    [0x8B, 0x5C, 0xF6], // 13 Bright Magenta
                    [0x0E, 0xA5, 0xE9], // 14 Bright Cyan
                    [0x0F, 0x17, 0x2A], // 15 Bright White
                ],
                dim: [
                    [0x47, 0x55, 0x69],
                    [0xB9, 0x1C, 0x1C],
                    [0x04, 0x78, 0x57],
                    [0x92, 0x40, 0x0E],
                    [0x1D, 0x4E, 0xD8],
                    [0x6D, 0x28, 0xD9],
                    [0x03, 0x69, 0xA1],
                    [0x94, 0xA3, 0xB8],
                ],
                selection_bg: [accent_rgb[0], accent_rgb[1], accent_rgb[2], 82],
                search_bg: [0xF5, 0x9E, 0x0B, 92],
                search_active_bg: [0xF5, 0x9E, 0x0B, 190],
                link_color: [0x02, 0x84, 0xC7],
            }
        }
    }

    /// Resolves a single `vte::ansi::Color` into `[r, g, b]` taking dynamic OSC 4/10/11/12
    /// overrides from `term_colors` into account.
    pub fn resolve_color(&self, color: AnsiColor, term_colors: &TermColors, bold_bright: bool) -> [u8; 3] {
        match color {
            AnsiColor::Spec(Rgb { r, g, b }) => [r, g, b],
            AnsiColor::Indexed(idx) => {
                if let Some(rgb) = term_colors[idx as usize] {
                    return [rgb.r, rgb.g, rgb.b];
                }
                self.indexed_256(idx)
            }
            AnsiColor::Named(named) => {
                let effective = if bold_bright {
                    match named {
                        NamedColor::Black => NamedColor::BrightBlack,
                        NamedColor::Red => NamedColor::BrightRed,
                        NamedColor::Green => NamedColor::BrightGreen,
                        NamedColor::Yellow => NamedColor::BrightYellow,
                        NamedColor::Blue => NamedColor::BrightBlue,
                        NamedColor::Magenta => NamedColor::BrightMagenta,
                        NamedColor::Cyan => NamedColor::BrightCyan,
                        NamedColor::White => NamedColor::BrightWhite,
                        other => other,
                    }
                } else {
                    named
                };
                if let Some(rgb) = term_colors[effective] {
                    return [rgb.r, rgb.g, rgb.b];
                }
                self.named(effective)
            }
        }
    }

    /// Resolves a `NamedColor` using this palette.
    pub fn named(&self, named: NamedColor) -> [u8; 3] {
        match named {
            NamedColor::Black => self.ansi[0],
            NamedColor::Red => self.ansi[1],
            NamedColor::Green => self.ansi[2],
            NamedColor::Yellow => self.ansi[3],
            NamedColor::Blue => self.ansi[4],
            NamedColor::Magenta => self.ansi[5],
            NamedColor::Cyan => self.ansi[6],
            NamedColor::White => self.ansi[7],
            NamedColor::BrightBlack => self.ansi[8],
            NamedColor::BrightRed => self.ansi[9],
            NamedColor::BrightGreen => self.ansi[10],
            NamedColor::BrightYellow => self.ansi[11],
            NamedColor::BrightBlue => self.ansi[12],
            NamedColor::BrightMagenta => self.ansi[13],
            NamedColor::BrightCyan => self.ansi[14],
            NamedColor::BrightWhite => self.ansi[15],
            NamedColor::Foreground | NamedColor::BrightForeground => self.fg,
            NamedColor::Background => self.bg,
            NamedColor::Cursor => self.accent,
            NamedColor::DimBlack => self.dim[0],
            NamedColor::DimRed => self.dim[1],
            NamedColor::DimGreen => self.dim[2],
            NamedColor::DimYellow => self.dim[3],
            NamedColor::DimBlue => self.dim[4],
            NamedColor::DimMagenta => self.dim[5],
            NamedColor::DimCyan => self.dim[6],
            NamedColor::DimWhite => self.dim[7],
            NamedColor::DimForeground => dim_rgb(self.fg, self.bg),
        }
    }

    /// Resolves xterm 256-colour index.
    pub fn indexed_256(&self, idx: u8) -> [u8; 3] {
        if idx < 16 {
            return self.ansi[idx as usize];
        }
        if idx < 232 {
            let v = idx - 16;
            let r = v / 36;
            let g = (v % 36) / 6;
            let b = v % 6;
            const LEVELS: [u8; 6] = [0x00, 0x5F, 0x87, 0xAF, 0xD7, 0xFF];
            return [LEVELS[r as usize], LEVELS[g as usize], LEVELS[b as usize]];
        }
        let gray = 8 + (idx - 232) * 10;
        [gray, gray, gray]
    }

    /// Resolves cell foreground and optional explicit background (`None` means default
    /// transparent window background). Handles `INVERSE`, `DIM`, `BOLD`, and `HIDDEN`.
    pub fn cell_colors(
        &self,
        fg: AnsiColor,
        bg: AnsiColor,
        flags: Flags,
        term_colors: &TermColors,
    ) -> ([u8; 3], Option<[u8; 3]>) {
        let bold_bright = flags.contains(Flags::BOLD) && !flags.contains(Flags::DIM);
        let mut fg_rgb = self.resolve_color(fg, term_colors, bold_bright);
        let bg_is_default = matches!(bg, AnsiColor::Named(NamedColor::Background))
            && term_colors[NamedColor::Background].is_none();
        let mut bg_rgb = self.resolve_color(bg, term_colors, false);

        if flags.contains(Flags::DIM) {
            fg_rgb = dim_rgb(fg_rgb, self.bg);
        }

        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg_rgb, &mut bg_rgb);
            if flags.contains(Flags::HIDDEN) {
                fg_rgb = bg_rgb;
            }
            return (fg_rgb, Some(bg_rgb));
        }

        if flags.contains(Flags::HIDDEN) {
            fg_rgb = bg_rgb;
        }

        let explicit_bg = if bg_is_default { None } else { Some(bg_rgb) };
        (fg_rgb, explicit_bg)
    }

    /// Contrasting text colour drawn on top of a filled block cursor of colour `self.accent`.
    pub fn cursor_text_color(&self) -> [u8; 3] {
        // Perceived luminance (Rec. 709) determines dark vs light ink on the accent block.
        let lum = 0.2126 * self.accent[0] as f32
            + 0.7152 * self.accent[1] as f32
            + 0.0722 * self.accent[2] as f32;
        if lum > 130.0 {
            [0x04, 0x11, 0x1F]
        } else {
            [0xF8, 0xFA, 0xFC]
        }
    }

    /// Responds to OSC 10/11/12/4 colour queries using our palette as fallback.
    pub fn query_rgb(&self, index: usize, term_colors: &TermColors) -> Rgb {
        if let Some(rgb) = term_colors[index] {
            return rgb;
        }
        let c = if index < 256 {
            self.indexed_256(index as u8)
        } else if index == NamedColor::Foreground as usize {
            self.fg
        } else if index == NamedColor::Background as usize {
            self.bg
        } else if index == NamedColor::Cursor as usize {
            self.accent
        } else {
            self.fg
        };
        Rgb { r: c[0], g: c[1], b: c[2] }
    }
}

/// Blends `fg` toward `bg` for SGR faint/dim text.
fn dim_rgb(fg: [u8; 3], bg: [u8; 3]) -> [u8; 3] {
    [
        ((fg[0] as u16 * 165 + bg[0] as u16 * 90) / 255) as u8,
        ((fg[1] as u16 * 165 + bg[1] as u16 * 90) / 255) as u8,
        ((fg[2] as u16 * 165 + bg[2] as u16 * 90) / 255) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_256_and_truecolor_and_inverse() {
        let p = Palette::from_theme(true, favor_config::Accent::Ocean, 0.9);
        let tc = TermColors::default();
        assert_eq!(p.indexed_256(16), [0, 0, 0]);
        assert_eq!(p.indexed_256(231), [255, 255, 255]);
        assert_eq!(p.indexed_256(232), [8, 8, 8]);
        assert_eq!(p.indexed_256(255), [238, 238, 238]);

        let (fg, bg) = p.cell_colors(
            AnsiColor::Spec(Rgb { r: 10, g: 20, b: 30 }),
            AnsiColor::Named(NamedColor::Background),
            Flags::empty(),
            &tc,
        );
        assert_eq!(fg, [10, 20, 30]);
        assert_eq!(bg, None);

        let (inv_fg, inv_bg) = p.cell_colors(
            AnsiColor::Named(NamedColor::Foreground),
            AnsiColor::Named(NamedColor::Background),
            Flags::INVERSE,
            &tc,
        );
        assert_eq!(inv_fg, p.bg);
        assert_eq!(inv_bg, Some(p.fg));
    }
}
