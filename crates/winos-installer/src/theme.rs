//! Frosted Glass theme & styling primitives for WiLi OS Installer.

use iced::widget::{button, container, progress_bar, text_input};
use iced::{Background, Border, Color, Shadow, Theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accent {
    Ocean,
    Violet,
    Emerald,
    Coral,
}

impl Accent {
    pub fn color(self) -> Color {
        match self {
            Accent::Ocean => Color::from_rgb8(59, 130, 246),
            Accent::Violet => Color::from_rgb8(139, 92, 246),
            Accent::Emerald => Color::from_rgb8(16, 185, 129),
            Accent::Coral => Color::from_rgb8(244, 63, 94),
        }
    }

    pub fn soft(self, dark: bool) -> Color {
        let c = self.color();
        Color::from_rgba(c.r, c.g, c.b, if dark { 0.20 } else { 0.14 })
    }
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub struct Palette {
    pub dark: bool,
    pub accent: Color,
    pub accent_soft: Color,
    pub wizard_bg: Color,
    pub wizard_border: Color,
    pub card_bg: Color,
    pub card_hover: Color,
    pub card_border: Color,
    pub pill_bg: Color,
    pub input_bg: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub ok: Color,
    pub warn: Color,
    pub warn_bg: Color,
    pub danger: Color,
    pub danger_bg: Color,
    pub esp_bar: Color,
    pub sys_bar: Color,
    pub drive_c_bar: Color,
}

impl Palette {
    pub fn build(dark: bool, accent: Accent) -> Self {
        let ac = accent.color();
        let ac_soft = accent.soft(dark);
        if dark {
            Self {
                dark: true,
                accent: ac,
                accent_soft: ac_soft,
                wizard_bg: Color::from_rgba(0.06, 0.08, 0.14, 0.90),
                wizard_border: Color::from_rgba(1.0, 1.0, 1.0, 0.13),
                card_bg: Color::from_rgba(1.0, 1.0, 1.0, 0.055),
                card_hover: Color::from_rgba(1.0, 1.0, 1.0, 0.095),
                card_border: Color::from_rgba(1.0, 1.0, 1.0, 0.10),
                pill_bg: Color::from_rgba(1.0, 1.0, 1.0, 0.08),
                input_bg: Color::from_rgba(0.03, 0.05, 0.10, 0.72),
                text_primary: Color::from_rgb8(244, 247, 254),
                text_secondary: Color::from_rgb8(194, 206, 228),
                text_muted: Color::from_rgb8(136, 152, 180),
                ok: Color::from_rgb8(52, 211, 153),
                warn: Color::from_rgb8(251, 191, 36),
                warn_bg: Color::from_rgba(0.96, 0.62, 0.04, 0.14),
                danger: Color::from_rgb8(248, 113, 113),
                danger_bg: Color::from_rgba(0.94, 0.27, 0.27, 0.16),
                esp_bar: Color::from_rgb8(167, 139, 250),
                sys_bar: Color::from_rgb8(56, 189, 248),
                drive_c_bar: ac,
            }
        } else {
            Self {
                dark: false,
                accent: ac,
                accent_soft: ac_soft,
                wizard_bg: Color::from_rgba(0.97, 0.98, 1.0, 0.92),
                wizard_border: Color::from_rgba(0.06, 0.09, 0.16, 0.10),
                card_bg: Color::from_rgba(1.0, 1.0, 1.0, 0.76),
                card_hover: Color::from_rgba(1.0, 1.0, 1.0, 0.96),
                card_border: Color::from_rgba(0.06, 0.09, 0.16, 0.09),
                pill_bg: Color::from_rgba(0.06, 0.09, 0.16, 0.06),
                input_bg: Color::from_rgba(1.0, 1.0, 1.0, 0.92),
                text_primary: Color::from_rgb8(15, 23, 42),
                text_secondary: Color::from_rgb8(51, 65, 85),
                text_muted: Color::from_rgb8(100, 116, 139),
                ok: Color::from_rgb8(5, 150, 105),
                warn: Color::from_rgb8(180, 83, 9),
                warn_bg: Color::from_rgba(0.96, 0.62, 0.04, 0.14),
                danger: Color::from_rgb8(220, 38, 38),
                danger_bg: Color::from_rgba(0.94, 0.27, 0.27, 0.12),
                esp_bar: Color::from_rgb8(139, 92, 246),
                sys_bar: Color::from_rgb8(14, 165, 233),
                drive_c_bar: ac,
            }
        }
    }
}

pub fn wizard_card_style(p: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.wizard_bg)),
        border: Border {
            color: p.wizard_border,
            width: 1.5,
            radius: 24.0.into(),
        },
        // Keep Shadow disabled so iced_tiny_skia 0.14's unclipped shadow draw_pixmap
        // never darkens the wizard card on partial-damage mouse hover repaints!
        shadow: Shadow::default(),
        ..Default::default()
    }
}

pub fn sub_card_style(p: Palette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.card_bg)),
        border: Border {
            color: p.card_border,
            width: 1.0,
            radius: 14.0.into(),
        },
        ..Default::default()
    }
}

pub fn banner_style(bg: Color, border: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: Color::from_rgba(border.r, border.g, border.b, 0.35),
            width: 1.0,
            radius: 12.0.into(),
        },
        ..Default::default()
    }
}

pub fn badge_style(bg: Color, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: radius.into(),
        },
        ..Default::default()
    }
}

pub fn selectable_card_button(
    p: Palette,
    selected: bool,
    disabled: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered) && !disabled;
        let bg = if disabled {
            Color::from_rgba(p.card_bg.r, p.card_bg.g, p.card_bg.b, p.card_bg.a * 0.45)
        } else if selected {
            p.accent_soft
        } else if hovered {
            p.card_hover
        } else {
            p.card_bg
        };
        let border_col = if disabled {
            Color::from_rgba(p.card_border.r, p.card_border.g, p.card_border.b, 0.05)
        } else if selected {
            p.accent
        } else {
            p.card_border
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if disabled { p.text_muted } else { p.text_primary },
            border: Border {
                color: border_col,
                width: if selected { 1.6 } else { 1.0 },
                radius: 14.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn primary_button(p: Palette, enabled: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if !enabled {
            p.pill_bg
        } else if matches!(status, button::Status::Hovered) {
            Color::from_rgba(
                (p.accent.r + 0.08).min(1.0),
                (p.accent.g + 0.08).min(1.0),
                (p.accent.b + 0.08).min(1.0),
                1.0,
            )
        } else {
            p.accent
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if enabled { Color::WHITE } else { p.text_muted },
            border: Border {
                color: if enabled {
                    Color::from_rgba(1.0, 1.0, 1.0, 0.22)
                } else {
                    Color::TRANSPARENT
                },
                width: if enabled { 1.0 } else { 0.0 },
                radius: 12.0.into(),
            },
            shadow: Shadow::default(),
            ..Default::default()
        }
    }
}

pub fn mode_pill_button(
    p: Palette,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered);
        let bg = if active {
            if hovered {
                Color::from_rgba(
                    (p.accent.r + 0.08).min(1.0),
                    (p.accent.g + 0.08).min(1.0),
                    (p.accent.b + 0.08).min(1.0),
                    1.0,
                )
            } else {
                p.accent
            }
        } else if hovered {
            p.card_hover
        } else {
            p.pill_bg
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if active { Color::WHITE } else { p.text_primary },
            border: Border {
                color: if active { Color::TRANSPARENT } else { p.card_border },
                width: if active { 0.0 } else { 1.0 },
                radius: 12.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn ghost_button(p: Palette) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if matches!(status, button::Status::Hovered) {
            p.card_hover
        } else {
            p.pill_bg
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: p.text_primary,
            border: Border {
                color: p.card_border,
                width: 1.0,
                radius: 12.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn swatch_button(color: Color, active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, _| button::Style {
        background: Some(Background::Color(color)),
        border: Border {
            color: if active { Color::WHITE } else { Color::TRANSPARENT },
            width: if active { 2.2 } else { 0.0 },
            radius: 10.0.into(),
        },
        ..Default::default()
    }
}

pub fn glass_input_style(p: Palette) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let focused = matches!(status, text_input::Status::Focused { .. });
        text_input::Style {
            background: Background::Color(p.input_bg),
            border: Border {
                color: if focused { p.accent } else { p.card_border },
                width: if focused { 1.5 } else { 1.0 },
                radius: 10.0.into(),
            },
            icon: p.text_muted,
            placeholder: p.text_muted,
            value: p.text_primary,
            selection: p.accent_soft,
        }
    }
}

pub fn install_progress_style(p: Palette) -> impl Fn(&Theme) -> progress_bar::Style {
    move |_| progress_bar::Style {
        background: Background::Color(p.pill_bg),
        bar: Background::Color(p.accent),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 6.0.into(),
        },
    }
}
