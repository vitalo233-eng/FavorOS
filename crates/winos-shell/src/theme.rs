//! Next-gen WiLi OS visual design system — blending GNOME 47, macOS Sequoia, and Windows 11.
//!
//! Features frosted translucent surfaces, floating glass dock & top bar,
//! live accent presets, traffic-light window chrome, and refined elevation shadows.

use iced::widget::{button, container, progress_bar, slider, text_input};
use iced::{Background, Border, Color, Shadow, Theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccentPreset {
    Ocean,
    Violet,
    Emerald,
    Coral,
}

impl AccentPreset {
    pub fn colors(self) -> (Color, Color) {
        match self {
            AccentPreset::Ocean => (
                Color::from_rgb8(37, 137, 245),
                Color::from_rgb8(82, 168, 255),
            ),
            AccentPreset::Violet => (
                Color::from_rgb8(139, 92, 246),
                Color::from_rgb8(167, 139, 250),
            ),
            AccentPreset::Emerald => (
                Color::from_rgb8(16, 185, 129),
                Color::from_rgb8(52, 211, 153),
            ),
            AccentPreset::Coral => (
                Color::from_rgb8(244, 92, 118),
                Color::from_rgb8(251, 132, 152),
            ),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct GlassPalette {
    pub dark: bool,
    pub topbar_bg: Color,
    pub topbar_border: Color,
    pub dock_bg: Color,
    pub dock_border: Color,
    pub window_bg: Color,
    pub window_header_bg: Color,
    pub sidebar_bg: Color,
    pub card_bg: Color,
    pub card_hover_bg: Color,
    pub popover_bg: Color,
    pub input_bg: Color,
    pub border: Color,
    pub border_strong: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub ok: Color,
}

impl GlassPalette {
    pub fn build(dark: bool, preset: AccentPreset) -> Self {
        let (accent, accent_soft) = preset.colors();
        if dark {
            Self {
                dark: true,
                topbar_bg: Color::from_rgba8(10, 13, 22, 0.72),
                topbar_border: Color::from_rgba8(255, 255, 255, 0.08),
                dock_bg: Color::from_rgba8(16, 21, 34, 0.74),
                dock_border: Color::from_rgba8(255, 255, 255, 0.16),
                window_bg: Color::from_rgba8(20, 24, 35, 0.97),
                window_header_bg: Color::from_rgba8(26, 31, 45, 0.97),
                sidebar_bg: Color::from_rgba8(15, 19, 29, 0.92),
                card_bg: Color::from_rgba8(32, 39, 56, 0.85),
                card_hover_bg: Color::from_rgba8(44, 53, 74, 0.92),
                popover_bg: Color::from_rgba8(18, 22, 34, 0.97),
                input_bg: Color::from_rgba8(12, 16, 25, 0.72),
                border: Color::from_rgba8(255, 255, 255, 0.09),
                border_strong: Color::from_rgba8(255, 255, 255, 0.16),
                accent,
                accent_soft,
                text_primary: Color::from_rgb8(244, 247, 252),
                text_secondary: Color::from_rgb8(196, 206, 222),
                text_muted: Color::from_rgb8(134, 147, 168),
                ok: Color::from_rgb8(52, 211, 153),
            }
        } else {
            Self {
                dark: false,
                topbar_bg: Color::from_rgba8(248, 250, 255, 0.74),
                topbar_border: Color::from_rgba8(15, 23, 42, 0.08),
                dock_bg: Color::from_rgba8(255, 255, 255, 0.68),
                dock_border: Color::from_rgba8(255, 255, 255, 0.82),
                window_bg: Color::from_rgba8(249, 251, 255, 0.93),
                window_header_bg: Color::from_rgba8(242, 245, 252, 0.94),
                sidebar_bg: Color::from_rgba8(236, 241, 249, 0.78),
                card_bg: Color::from_rgba8(255, 255, 255, 0.86),
                card_hover_bg: Color::from_rgba8(255, 255, 255, 0.98),
                popover_bg: Color::from_rgba8(248, 250, 255, 0.94),
                input_bg: Color::from_rgba8(232, 238, 248, 0.78),
                border: Color::from_rgba8(15, 23, 42, 0.09),
                border_strong: Color::from_rgba8(15, 23, 42, 0.16),
                accent,
                accent_soft,
                text_primary: Color::from_rgb8(15, 23, 42),
                text_secondary: Color::from_rgb8(51, 65, 85),
                text_muted: Color::from_rgb8(100, 116, 139),
                ok: Color::from_rgb8(5, 150, 105),
            }
        }
    }
}

#[allow(dead_code)]
pub fn topbar_style(p: GlassPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.topbar_bg)),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.topbar_border,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

#[allow(dead_code)]
pub fn dock_style(p: GlassPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.dock_bg)),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.dock_border,
            width: 1.5,
            radius: 22.0.into(),
        },
        shadow: Shadow::default(),
        snap: false,
    }
}

pub fn headerbar_style(p: GlassPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.window_header_bg)),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: iced::border::Radius {
                top_left: 16.0,
                top_right: 16.0,
                bottom_right: 0.0,
                bottom_left: 0.0,
            },
        },
        ..Default::default()
    }
}

pub fn sidebar_style(p: GlassPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.sidebar_bg)),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: iced::border::Radius {
                top_left: 0.0,
                top_right: 0.0,
                bottom_right: 0.0,
                bottom_left: 15.0,
            },
        },
        ..Default::default()
    }
}

pub fn inspector_drawer_style(p: GlassPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.sidebar_bg)),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: iced::border::Radius {
                top_left: 0.0,
                top_right: 0.0,
                bottom_right: 15.0,
                bottom_left: 0.0,
            },
        },
        ..Default::default()
    }
}

pub fn popover_style(p: GlassPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.popover_bg)),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border_strong,
            width: 1.5,
            radius: 18.0.into(),
        },
        shadow: Shadow::default(),
        snap: false,
    }
}

pub fn card_style(p: GlassPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.card_bg)),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 12.0.into(),
        },
        ..Default::default()
    }
}

pub fn pill_container_style(p: GlassPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.input_bg)),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..Default::default()
    }
}

pub fn divider_v(p: GlassPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.border_strong)),
        ..Default::default()
    }
}

pub fn topbar_pill_button(
    p: GlassPalette,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover_bg = if p.dark {
            Color::from_rgba8(255, 255, 255, 0.11)
        } else {
            Color::from_rgba8(15, 23, 42, 0.08)
        };
        let active_bg = if p.dark {
            Color::from_rgba8(255, 255, 255, 0.16)
        } else {
            Color::from_rgba8(15, 23, 42, 0.12)
        };
        let bg = if active {
            active_bg
        } else {
            match status {
                button::Status::Hovered | button::Status::Pressed => hover_bg,
                _ => Color::TRANSPARENT,
            }
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: p.text_primary,
            border: Border {
                radius: 999.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

pub fn dock_item_button(
    p: GlassPalette,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = if p.dark {
            Color::from_rgba8(255, 255, 255, 0.12)
        } else {
            Color::from_rgba8(15, 23, 42, 0.08)
        };
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => hover,
            _ if active => {
                if p.dark {
                    Color::from_rgba8(255, 255, 255, 0.06)
                } else {
                    Color::from_rgba8(15, 23, 42, 0.05)
                }
            }
            _ => Color::TRANSPARENT,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: p.text_primary,
            border: Border {
                radius: 14.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

pub fn accent_pill_button(p: GlassPalette) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => p.accent_soft,
            _ => p.accent,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: Color::WHITE,
            border: Border {
                color: Color::from_rgba(1.0, 1.0, 1.0, 0.20),
                width: 1.0,
                radius: 10.0.into(),
            },
            shadow: Shadow::default(),
            snap: false,
        }
    }
}

pub fn sidebar_item_button(
    p: GlassPalette,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if active {
            Color::from_rgba(p.accent.r, p.accent.g, p.accent.b, if p.dark { 0.24 } else { 0.16 })
        } else {
            match status {
                button::Status::Hovered => {
                    if p.dark {
                        Color::from_rgba8(255, 255, 255, 0.07)
                    } else {
                        Color::from_rgba8(15, 23, 42, 0.06)
                    }
                }
                _ => Color::TRANSPARENT,
            }
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if active {
                if p.dark { Color::WHITE } else { p.accent }
            } else {
                p.text_secondary
            },
            border: Border {
                radius: 9.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

pub fn file_tile_button(
    p: GlassPalette,
    selected: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if selected {
            Color::from_rgba(p.accent.r, p.accent.g, p.accent.b, if p.dark { 0.22 } else { 0.14 })
        } else {
            match status {
                button::Status::Hovered => p.card_hover_bg,
                _ => p.card_bg,
            }
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: p.text_primary,
            border: Border {
                color: if selected { p.accent } else { p.border },
                width: if selected { 1.5 } else { 1.0 },
                radius: 13.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn traffic_light_button(color: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let c = match status {
            button::Status::Hovered => Color {
                r: (color.r + 0.12).min(1.0),
                g: (color.g + 0.12).min(1.0),
                b: (color.b + 0.12).min(1.0),
                a: 1.0,
            },
            _ => color,
        };
        button::Style {
            background: Some(Background::Color(c)),
            text_color: Color::TRANSPARENT,
            border: Border {
                radius: 999.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }
}

pub fn glass_input_style(p: GlassPalette) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_, status| {
        let border_color = match status {
            text_input::Status::Focused { .. } => p.accent,
            _ => p.border,
        };
        text_input::Style {
            background: Background::Color(p.input_bg),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: 10.0.into(),
            },
            icon: p.text_muted,
            placeholder: p.text_muted,
            value: p.text_primary,
            selection: Color::from_rgba(p.accent.r, p.accent.g, p.accent.b, 0.35),
        }
    }
}

pub fn thin_progress_style(p: GlassPalette) -> impl Fn(&Theme) -> progress_bar::Style {
    move |_| progress_bar::Style {
        background: Background::Color(if p.dark {
            Color::from_rgba8(255, 255, 255, 0.10)
        } else {
            Color::from_rgba8(15, 23, 42, 0.10)
        }),
        bar: Background::Color(p.accent),
        border: Border {
            radius: 999.0.into(),
            ..Default::default()
        },
    }
}

pub fn accent_swatch_button(
    color: Color,
    selected: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, _| button::Style {
        background: Some(Background::Color(color)),
        text_color: Color::WHITE,
        border: Border {
            color: if selected { Color::WHITE } else { Color::TRANSPARENT },
            width: if selected { 2.0 } else { 0.0 },
            radius: 999.0.into(),
        },
        ..Default::default()
    }
}

pub fn quick_toggle_button(
    p: GlassPalette,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if active {
            match status {
                button::Status::Hovered => p.accent_soft,
                _ => p.accent,
            }
        } else {
            match status {
                button::Status::Hovered => p.card_hover_bg,
                _ => p.card_bg,
            }
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if active { Color::WHITE } else { p.text_primary },
            border: Border {
                color: if active { Color::TRANSPARENT } else { p.border },
                width: 1.0,
                radius: 12.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn borderless_input_style(
    p: GlassPalette,
) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_, _| text_input::Style {
        background: Background::Color(Color::TRANSPARENT),
        border: Border::default(),
        icon: p.text_muted,
        placeholder: p.text_muted,
        value: p.text_primary,
        selection: Color::from_rgba(p.accent.r, p.accent.g, p.accent.b, 0.35),
    }
}

pub fn scrim_style(p: GlassPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(if p.dark {
            Color::from_rgba8(4, 7, 15, 0.52)
        } else {
            Color::from_rgba8(15, 23, 42, 0.22)
        })),
        ..Default::default()
    }
}

pub fn floating_window_focused_style(
    p: GlassPalette,
    focused: bool,
) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(if focused {
            p.window_bg
        } else if p.dark {
            Color::from_rgba8(18, 22, 33, 0.84)
        } else {
            Color::from_rgba8(244, 247, 252, 0.86)
        })),
        text_color: Some(p.text_primary),
        border: Border {
            color: if focused { p.border_strong } else { p.border },
            width: if focused { 1.5 } else { 1.0 },
            radius: 16.0.into(),
        },
        shadow: Shadow::default(),
        snap: false,
    }
}

pub fn tab_pill_style(
    p: GlassPalette,
    active: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = if active {
            p.card_bg
        } else {
            match status {
                button::Status::Hovered => Color::from_rgba(
                    p.text_primary.r,
                    p.text_primary.g,
                    p.text_primary.b,
                    0.08,
                ),
                _ => Color::TRANSPARENT,
            }
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if active {
                p.text_primary
            } else {
                p.text_muted
            },
            border: Border {
                color: if active { p.border_strong } else { Color::TRANSPARENT },
                width: if active { 1.0 } else { 0.0 },
                radius: 9.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn glass_slider_style(
    p: GlassPalette,
) -> impl Fn(&Theme, slider::Status) -> slider::Style {
    move |_, status| {
        let handle_r = match status {
            slider::Status::Hovered | slider::Status::Dragged => 8.0,
            _ => 7.0,
        };
        slider::Style {
            rail: slider::Rail {
                backgrounds: (
                    Background::Color(p.accent),
                    Background::Color(if p.dark {
                        Color::from_rgba8(255, 255, 255, 0.14)
                    } else {
                        Color::from_rgba8(15, 23, 42, 0.14)
                    }),
                ),
                width: 6.0,
                border: Border {
                    radius: 999.0.into(),
                    ..Default::default()
                },
            },
            handle: slider::Handle {
                shape: slider::HandleShape::Circle { radius: handle_r },
                background: Background::Color(Color::WHITE),
                border_width: 1.5,
                border_color: p.accent,
            },
        }
    }
}

pub fn calendar_day_style(
    p: GlassPalette,
    is_today: bool,
    in_month: bool,
) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: if is_today {
            Some(Background::Color(p.accent))
        } else {
            None
        },
        text_color: Some(if is_today {
            Color::WHITE
        } else if in_month {
            p.text_primary
        } else {
            p.text_muted
        }),
        border: Border {
            radius: 999.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub fn context_menu_style(p: GlassPalette) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Background::Color(p.popover_bg)),
        text_color: Some(p.text_primary),
        border: Border {
            color: p.border_strong,
            width: 1.5,
            radius: 12.0.into(),
        },
        shadow: Shadow::default(),
        snap: false,
    }
}
