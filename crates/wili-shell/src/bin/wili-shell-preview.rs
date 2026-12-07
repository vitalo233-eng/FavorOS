//! Off-screen screenshots of the shell layers over a wallpaper (software renderer).
//! `wili-shell-preview <out-dir> <wallpaper.png> [light-wallpaper.png]`
//! `wili-shell-preview --accents [out-dir]`

use std::path::{Path, PathBuf};
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, Image, ModelRc, SharedString, VecModel};
use wili_config::{Accent, DockPosition};
use wili_shell::dock::{dock_icon_rect, dock_resting_rect};
use wili_shell::dock_preview::compute_dock_preview_layout;
use wili_shell::overview::{arrange, Rect};
use wili_shell::screenshot::arrange_picker_windows;
use wili_shell::ui::{
    DayCell, DesktopItem, DockApp, DockPreviewItem, Greeting, Icons, LauncherApp, MenuItem, Notice,
    OverviewWindow, ScreenshotWindowItem, ShellPreview, ShellState, SwitcherItem, Theme,
    WorkspaceThumb,
};

struct Offscreen(Rc<MinimalSoftwareWindow>);
impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn rgb(hex: u32) -> slint::Color {
    slint::Color::from_rgb_u8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const ACCENTS: &[(&str, Accent)] = &[
    ("ocean", Accent::Ocean),
    ("violet", Accent::Violet),
    ("emerald", Accent::Emerald),
    ("coral", Accent::Coral),
    ("amber", Accent::Amber),
    ("graphite", Accent::Graphite),
];

fn default_accent_out_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/wallpapers/accent")
}

fn default_dock_out_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/dock")
}

fn default_screenshot_out_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/screenshot")
}

/// Renders a crisp synthetic desktop window thumbnail (titlebar + sidebar/terminal/editor content)
/// for off-screen dock preview showcase screenshots.
fn synth_window_thumb(w: u32, h: u32, dark: bool, variant: u8) -> Image {
    let w = w.max(64);
    let h = h.max(48);
    let mut img = image::RgbaImage::new(w, h);
    let bg = match (dark, variant % 3) {
        (true, 0) => [15u8, 23, 42, 255],
        (true, 1) => [17, 24, 39, 255],
        (true, _) => [20, 27, 45, 255],
        (false, 0) => [248, 250, 252, 255],
        (false, 1) => [241, 245, 249, 255],
        (false, _) => [255, 255, 255, 255],
    };
    let header = if dark { [30, 41, 59, 255] } else { [226, 232, 240, 255] };
    let sidebar = if dark { [22, 31, 52, 255] } else { [236, 241, 248, 255] };
    let accent = match variant % 4 {
        0 => [56u8, 189, 248, 255],
        1 => [52, 211, 153, 255],
        2 => [167, 139, 250, 255],
        _ => [251, 191, 36, 255],
    };
    let line_fg = if dark { [148, 163, 184, 255] } else { [100, 116, 139, 255] };
    let header_h = (h / 7).clamp(14, 22);
    let side_w = if variant.is_multiple_of(3) { w / 4 } else { 0 };

    for y in 0..h {
        for x in 0..w {
            let px = if y < header_h {
                header
            } else if x < side_w {
                sidebar
            } else {
                bg
            };
            img.put_pixel(x, y, image::Rgba(px));
        }
    }

    // Window buttons in top-right of titlebar.
    let btn_y = header_h / 2;
    for (k, col) in [
        [251u8, 191, 36, 255],
        [52, 211, 153, 255],
        [251, 113, 133, 255],
    ]
    .iter()
    .enumerate()
    {
        let cx = w.saturating_sub(10 + (2 - k as u32) * 11);
        for dy in -2i32..=2 {
            for dx in -2i32..=2 {
                if dx * dx + dy * dy <= 5 {
                    let px = (cx as i32 + dx).clamp(0, w as i32 - 1) as u32;
                    let py = (btn_y as i32 + dy).clamp(0, h as i32 - 1) as u32;
                    img.put_pixel(px, py, image::Rgba(*col));
                }
            }
        }
    }

    // Content blocks or terminal lines.
    if variant.is_multiple_of(3) {
        // File-manager / card grid look.
        let gx0 = side_w + 12;
        let gy0 = header_h + 12;
        let tile_w = ((w.saturating_sub(gx0 + 16)) / 3).clamp(24, 52);
        let tile_h = (tile_w * 4 / 5).max(20);
        for row in 0..2u32 {
            for col in 0..3u32 {
                let tx = gx0 + col * (tile_w + 8);
                let ty = gy0 + row * (tile_h + 8);
                if tx + tile_w < w - 4 && ty + tile_h < h - 4 {
                    for y in ty..ty + tile_h {
                        for x in tx..tx + tile_w {
                            let c = if y < ty + tile_h / 2 && x > tx + 6 && x < tx + tile_w - 6 {
                                accent
                            } else if dark {
                                [36, 48, 72, 255]
                            } else {
                                [226, 232, 240, 255]
                            };
                            img.put_pixel(x, y, image::Rgba(c));
                        }
                    }
                }
            }
        }
    } else {
        // Terminal / code editor lines.
        let x0 = 12u32;
        let mut y = header_h + 10;
        let mut line = 0u32;
        while y + 6 < h - 8 {
            let frac = 35 + ((line * 29 + variant as u32 * 17) % 52);
            let lw = ((w.saturating_sub(24)) * frac / 100).max(24);
            let col = if line.is_multiple_of(3) { accent } else { line_fg };
            for yy in y..(y + 4).min(h) {
                for xx in x0..(x0 + lw).min(w - 8) {
                    img.put_pixel(xx, yy, image::Rgba(col));
                }
            }
            y += 11;
            line += 1;
        }
    }

    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
    Image::from_rgba8(buf)
}

fn render_dock_previews(out: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out)?;
    wili_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = ShellPreview::new()?;
    populate_preview_ui(&ui);

    let (w, h) = (1440u32, 900u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    let repo_docs = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/wallpapers");
    let wp_dark = Image::load_from_path(&repo_docs.join("aurora-desktop.png")).unwrap_or_default();
    let wp_light = {
        // Soft luminous daylight gradient matching WiLi light theme.
        let mut img = image::RgbaImage::new(w, h);
        for y in 0..h {
            let ty = y as f32 / h as f32;
            for x in 0..w {
                let tx = x as f32 / w as f32;
                let wave = ((tx * std::f32::consts::PI * 1.4 + ty * 1.8).sin() * 0.5 + 0.5) * 18.0;
                let r = (218.0 + ty * 22.0 - tx * 14.0 + wave * 0.5).clamp(0.0, 255.0) as u8;
                let g = (232.0 + ty * 14.0 - tx * 6.0 + wave * 0.4).clamp(0.0, 255.0) as u8;
                let b = (250.0 - ty * 8.0 + tx * 4.0).clamp(0.0, 255.0) as u8;
                img.put_pixel(x, y, image::Rgba([r, g, b, 255]));
            }
        }
        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
        Image::from_rgba8(buf)
    };

    let icons = ui.global::<Icons>();
    let mut written = 0usize;

    type PreviewWindowSpec = (&'static str, (f32, f32), bool, bool, i32, u8);

    struct DockScenario {
        slug: &'static str,
        pos: DockPosition,
        icon_idx: usize,
        windows: Vec<PreviewWindowSpec>,
        hover_idx: i32,
        peek: bool,
    }

    let scenarios = vec![
        DockScenario {
            slug: "preview-1",
            pos: DockPosition::Bottom,
            icon_idx: 1,
            windows: vec![("Проводник — Документы", (1100.0, 720.0), false, true, 1, 0)],
            hover_idx: -1,
            peek: false,
        },
        DockScenario {
            slug: "preview-3",
            pos: DockPosition::Bottom,
            icon_idx: 3,
            windows: vec![
                ("Терминал — ~/winos", (960.0, 600.0), false, true, 1, 1),
                ("Терминал — cargo test", (880.0, 560.0), true, false, 1, 2),
                ("Терминал — htop", (1020.0, 640.0), false, false, 2, 4),
            ],
            hover_idx: -1,
            peek: false,
        },
        DockScenario {
            slug: "preview-9",
            pos: DockPosition::Bottom,
            icon_idx: 3,
            windows: vec![
                ("Терминал — build", (960.0, 600.0), false, true, 1, 1),
                ("Терминал — git log", (960.0, 600.0), false, false, 1, 2),
                ("Терминал — tests", (960.0, 600.0), true, false, 1, 4),
                ("Терминал — ssh", (960.0, 600.0), false, false, 2, 5),
                ("Терминал — journal", (960.0, 600.0), false, false, 2, 1),
                ("Терминал — docker", (960.0, 600.0), false, false, 3, 2),
                ("Терминал — cargo", (960.0, 600.0), true, false, 3, 4),
                ("Терминал — nvim", (960.0, 600.0), false, false, 4, 5),
                ("Терминал — notes", (960.0, 600.0), false, false, 4, 1),
            ],
            hover_idx: -1,
            peek: false,
        },
        DockScenario {
            slug: "preview-peek",
            pos: DockPosition::Bottom,
            icon_idx: 3,
            windows: vec![
                ("Терминал — ~/winos", (960.0, 600.0), false, false, 1, 1),
                ("Терминал — cargo test", (960.0, 600.0), false, true, 1, 2),
                ("Терминал — htop", (960.0, 600.0), true, false, 2, 4),
            ],
            hover_idx: 1,
            peek: true,
        },
        DockScenario {
            slug: "preview-vertical",
            pos: DockPosition::Left,
            icon_idx: 3,
            windows: vec![
                ("Терминал — ~/winos", (960.0, 600.0), false, true, 1, 1),
                ("Терминал — cargo test", (960.0, 600.0), true, false, 1, 2),
                ("Терминал — htop", (960.0, 600.0), false, false, 2, 4),
            ],
            hover_idx: 0,
            peek: false,
        },
    ];

    for dark in [true, false] {
        let theme = wili_shell::ShellTheme {
            dark,
            accent_rgb: wili_shell::accent_rgb(Accent::Ocean),
            animations: false,
        };
        let _ = wili_shell::apply_theme_to_global(&ui.global::<Theme>(), theme);
        ui.set_wallpaper(if dark { wp_dark.clone() } else { wp_light.clone() });
        ui.set_light_wallpaper(!dark);
        ui.set_overview_open(false);
        ui.set_lock_open(false);
        ui.set_power_open(false);
        ui.set_control_open(false);
        ui.set_calendar_open(false);
        ui.set_menu_open(false);
        ui.set_switcher_open(false);
        ui.set_osd_open(false);
        ui.set_banner_open(false);

        let suffix = if dark { "dark" } else { "light" };

        for sc in &scenarios {
            let pos_int = match sc.pos {
                DockPosition::Bottom => 0,
                DockPosition::Left => 1,
                DockPosition::Right => 2,
            };
            ui.set_dock_position(pos_int);
            ui.set_peek_demo(sc.peek);

            let rest = dock_resting_rect(w as f32, h as f32, sc.pos, 52, 7);
            let icon_rect = dock_icon_rect(w as f32, h as f32, sc.pos, 52, 7, sc.icon_idx);
            let sizes: Vec<(f32, f32)> = sc.windows.iter().map(|win| win.1).collect();
            let layout = compute_dock_preview_layout(
                w as f32,
                h as f32,
                sc.pos,
                rest,
                icon_rect,
                &sizes,
            );

            let (glyph, ca, cb) = if sc.icon_idx == 1 {
                (icons.get_folder(), rgb(0x38BDF8), rgb(0x2563EB))
            } else {
                (icons.get_terminal(), rgb(0x334155), rgb(0x0F172A))
            };

            let items: Vec<DockPreviewItem> = sc
                .windows
                .iter()
                .zip(layout.cards.iter())
                .enumerate()
                .map(|(idx, (win, card))| DockPreviewItem {
                    window_id: idx as i32 + 1,
                    title: win.0.into(),
                    icon: Image::default(),
                    glyph: glyph.clone(),
                    color_a: ca,
                    color_b: cb,
                    thumb: synth_window_thumb(
                        card.thumb_w.round() as u32,
                        card.thumb_h.round() as u32,
                        dark || win.5 % 3 != 0,
                        win.5,
                    ),
                    thumb_w: card.thumb_w,
                    thumb_h: card.thumb_h,
                    card_w: card.card_w,
                    card_h: card.card_h,
                    minimized: win.2,
                    focused: win.3,
                    other_workspace: win.4 != 1,
                    workspace: win.4,
                })
                .collect();

            ui.set_dock_preview_items(ModelRc::new(VecModel::from(items)));
            ui.set_dock_preview_vertical(layout.vertical);
            ui.set_dock_preview_overflow(layout.overflow_count as i32);
            ui.set_dock_preview_x(layout.panel_rect.x);
            ui.set_dock_preview_y(layout.panel_rect.y);
            ui.set_dock_preview_w(layout.panel_rect.w);
            ui.set_dock_preview_h(layout.panel_rect.h);
            ui.set_dock_preview_card_w(layout.uniform_card_w);
            ui.set_dock_preview_card_h(layout.uniform_card_h);
            ui.set_dock_preview_hover_index(sc.hover_idx);
            ui.set_dock_preview_open(true);

            save_frame(&window, w, h, &out.join(format!("{}-{suffix}.png", sc.slug)))?;
            written += 1;
        }
    }

    Ok(written)
}

fn render_screenshot_previews(out: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out)?;
    wili_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = ShellPreview::new()?;
    populate_preview_ui(&ui);

    let (w, h) = (1440u32, 900u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    let repo_docs = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/wallpapers");
    let wp_dark = Image::load_from_path(&repo_docs.join("aurora-desktop.png")).unwrap_or_default();
    let wp_light = {
        let mut img = image::RgbaImage::new(w, h);
        for y in 0..h {
            let ty = y as f32 / h as f32;
            for x in 0..w {
                let tx = x as f32 / w as f32;
                let wave = ((tx * std::f32::consts::PI * 1.4 + ty * 1.8).sin() * 0.5 + 0.5) * 18.0;
                let r = (218.0 + ty * 22.0 - tx * 14.0 + wave * 0.5).clamp(0.0, 255.0) as u8;
                let g = (232.0 + ty * 14.0 - tx * 6.0 + wave * 0.4).clamp(0.0, 255.0) as u8;
                let b = (250.0 - ty * 8.0 + tx * 4.0).clamp(0.0, 255.0) as u8;
                img.put_pixel(x, y, image::Rgba([r, g, b, 255]));
            }
        }
        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
        Image::from_rgba8(buf)
    };

    let icons = ui.global::<Icons>();
    let mut written = 0usize;

    for dark in [true, false] {
        let theme = wili_shell::ShellTheme {
            dark,
            accent_rgb: wili_shell::accent_rgb(Accent::Ocean),
            animations: false,
        };
        let _ = wili_shell::apply_theme_to_global(&ui.global::<Theme>(), theme);
        ui.set_wallpaper(if dark { wp_dark.clone() } else { wp_light.clone() });
        ui.set_light_wallpaper(!dark);
        ui.set_overview_open(false);
        ui.set_lock_open(false);
        ui.set_power_open(false);
        ui.set_control_open(false);
        ui.set_calendar_open(false);
        ui.set_menu_open(false);
        ui.set_switcher_open(false);
        ui.set_osd_open(false);
        ui.set_banner_open(false);
        ui.set_dock_preview_open(false);
        ui.set_peek_demo(false);
        ui.set_dock_position(0);

        let st = ui.global::<ShellState>();
        st.set_recording(false);
        st.set_recording_time("00:00".into());

        let suffix = if dark { "dark" } else { "light" };

        // Populate window picker items.
        let win_specs = [
            ("Проводник — Документы", icons.get_folder(), 0x38BDF8u32, 0x2563EBu32, (1100.0f32, 720.0f32), 0u8),
            ("Терминал — ~/winos", icons.get_terminal(), 0x334155, 0x0F172A, (960.0, 600.0), 1),
            ("Параметры", icons.get_settings(), 0x94A3B8, 0x475569, (1040.0, 680.0), 2),
        ];
        let sizes: Vec<(f32, f32)> = win_specs.iter().map(|s| s.4).collect();
        let rects = arrange_picker_windows(&sizes, w as f32, h as f32);
        let shot_wins: Vec<ScreenshotWindowItem> = win_specs
            .iter()
            .zip(rects.iter())
            .enumerate()
            .map(|(idx, (spec, r))| ScreenshotWindowItem {
                id: idx as i32,
                title: spec.0.into(),
                glyph: spec.1.clone(),
                icon: Image::default(),
                color_a: rgb(spec.2),
                color_b: rgb(spec.3),
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
                thumb: synth_window_thumb(
                    r.w.round() as u32,
                    r.h.round() as u32,
                    dark || spec.5 == 1,
                    spec.5,
                ),
            })
            .collect();
        ui.set_screenshot_windows(ModelRc::new(VecModel::from(shot_wins)));
        ui.set_screenshot_selected_window(0);
        ui.set_screenshot_sel_x(360.0);
        ui.set_screenshot_sel_y(135.0);
        ui.set_screenshot_sel_w(780.0);
        ui.set_screenshot_sel_h(530.0);
        ui.set_screenshot_size_label("975 × 663".into());
        ui.set_screenshot_screen_label("eDP-1 · 1920 × 1200".into());

        // 1. Region mode (Screenshot)
        ui.set_screenshot_open(true);
        ui.set_screenshot_mode(0);
        ui.set_screenshot_kind(0);
        ui.set_screenshot_show_pointer(false);
        save_frame(&window, w, h, &out.join(format!("region-{suffix}.png")))?;
        written += 1;

        // 2. Screen mode (Screenshot)
        ui.set_screenshot_mode(1);
        ui.set_screenshot_kind(0);
        ui.set_screenshot_show_pointer(true);
        save_frame(&window, w, h, &out.join(format!("screen-{suffix}.png")))?;
        written += 1;

        // 3. Window mode (Screenshot)
        ui.set_screenshot_mode(2);
        ui.set_screenshot_kind(0);
        ui.set_screenshot_show_pointer(false);
        save_frame(&window, w, h, &out.join(format!("window-{suffix}.png")))?;
        written += 1;

        // 4. Record mode (Region + red record button)
        ui.set_screenshot_mode(0);
        ui.set_screenshot_kind(1);
        ui.set_screenshot_show_pointer(true);
        save_frame(&window, w, h, &out.join(format!("record-mode-{suffix}.png")))?;
        written += 1;

        // 5. Quick settings tiles (idle)
        ui.set_screenshot_open(false);
        ui.set_control_open(true);
        st.set_recording(false);
        save_frame(&window, w, h, &out.join(format!("quick-settings-{suffix}.png")))?;
        written += 1;

        // 6. Active recording indicator in top bar + Quick Settings ("Stop recording")
        st.set_recording(true);
        st.set_recording_time("00:42".into());
        ui.set_control_open(true);
        save_frame(&window, w, h, &out.join(format!("recording-panel-{suffix}.png")))?;
        written += 1;

        // 7. Post-screenshot notification banner with thumbnail & action buttons
        st.set_recording(false);
        ui.set_control_open(false);
        let thumb_img = synth_window_thumb(192, 120, dark, 0);
        let shot_notice = Notice {
            app: "Снимок экрана".into(),
            glyph: icons.get_camera(),
            icon: thumb_img,
            color_a: rgb(0x38BDF8),
            color_b: rgb(0x6366F1),
            title: "Снимок экрана сохранён".into(),
            body: "Снимок экрана от 2026-12-07 20-15-03.png".into(),
            time: "20:15".into(),
        };
        ui.set_notices(ModelRc::new(VecModel::from(vec![shot_notice])));
        let actions: Vec<SharedString> = ["Открыть", "Показать в папке", "Копировать"]
            .iter()
            .map(|s| (*s).into())
            .collect();
        ui.set_banner_actions(ModelRc::new(VecModel::from(actions)));
        ui.set_banner_open(true);
        save_frame(&window, w, h, &out.join(format!("notification-{suffix}.png")))?;
        written += 1;
    }

    Ok(written)
}

fn populate_preview_ui(ui: &ShellPreview) {
    ui.global::<Theme>().set_animations(false);
    let icons = ui.global::<Icons>();

    let app = |id: &str, title: &str, glyph: Image, a: u32, b: u32, running: bool, focused: bool| DockApp {
        id: id.into(),
        title: title.into(),
        glyph,
        icon: Image::default(),
        color_a: rgb(a),
        color_b: rgb(b),
        running,
        focused,
        bounce: 0.0,
    };
    let apps = vec![
        app("launcher", "Программы", icons.get_grid(), 0x8B5CF6, 0x6366F1, false, false),
        app("files", "Проводник", icons.get_folder(), 0x38BDF8, 0x2563EB, true, true),
        app("store", "Магазин", icons.get_store(), 0x22D3EE, 0x6366F1, false, false),
        app("terminal", "Терминал", icons.get_terminal(), 0x334155, 0x0F172A, true, false),
        app("monitor", "Диспетчер задач", icons.get_activity(), 0x34D399, 0x0D9488, false, false),
        app("firewall", "Брандмауэр", icons.get_shield(), 0x10B981, 0x0EA5E9, false, false),
        app("settings", "Параметры", icons.get_settings(), 0x94A3B8, 0x475569, false, false),
    ];
    ui.set_apps(ModelRc::new(VecModel::from(apps)));

    let notice = |app: &str, glyph: Image, a: u32, b: u32, title: &str, body: &str, time: &str| Notice {
        app: app.into(),
        glyph,
        icon: Image::default(),
        color_a: rgb(a),
        color_b: rgb(b),
        title: title.into(),
        body: body.into(),
        time: time.into(),
    };
    ui.set_notices(ModelRc::new(VecModel::from(vec![
        notice("Обновления", icons.get_update(), 0x6366F1, 0x8B5CF6, "Доступно обновление 0.1.15", "Новая оболочка, брандмауэр и установщик. Перезагрузка займёт меньше минуты.", "04:12"),
        notice("Брандмауэр", icons.get_shield(), 0x10B981, 0x0EA5E9, "Заблокировано подключение", "192.168.1.77 пытался подключиться к порту 445 (SMB).", "03:58"),
    ])));

    let mut days = Vec::new();
    days.push(DayCell { day: 30, current_month: false, today: false });
    for d in 1..=31 {
        days.push(DayCell { day: d, current_month: true, today: d == 7 });
    }
    let mut d = 1;
    while days.len() < 42 {
        days.push(DayCell { day: d, current_month: false, today: false });
        d += 1;
    }
    ui.set_days(ModelRc::new(VecModel::from(days)));
    ui.set_month_title("Декабрь 2026".into());
    let wd: Vec<SharedString> = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"].iter().map(|s| (*s).into()).collect();
    ui.set_weekdays(ModelRc::new(VecModel::from(wd)));

    let st = ui.global::<ShellState>();
    st.set_active_app("Проводник".into());
    st.set_bt_device("WH-1000XM5".into());
    let g = ui.global::<Greeting>();
    g.set_user_name("Alex".into());

    let wins = [
        ("Проводник — Документы", icons.get_folder(), 0x38BDF8, 0x2563EB, (1100.0, 720.0)),
        ("Терминал — ~", icons.get_terminal(), 0x334155, 0x0F172A, (900.0, 560.0)),
        ("Параметры", icons.get_settings(), 0x94A3B8, 0x475569, (1080.0, 720.0)),
        ("Брандмауэр", icons.get_shield(), 0x10B981, 0x0EA5E9, (1000.0, 700.0)),
    ];
    let sizes: Vec<(f32, f32)> = wins.iter().map(|w| w.4).collect();
    let rects = arrange(&sizes, Rect::new(80.0, 236.0, 1280.0, 440.0), 48.0);
    let ow: Vec<OverviewWindow> = wins
        .iter()
        .zip(rects)
        .enumerate()
        .map(|(i, (w, r))| OverviewWindow {
            id: i as i32,
            title: w.0.into(),
            glyph: w.1.clone(),
            icon: Image::default(),
            color_a: rgb(w.2),
            color_b: rgb(w.3),
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
            thumb: Image::default(),
        })
        .collect();
    ui.set_overview_windows(ModelRc::new(VecModel::from(ow)));
    let thumbs: Vec<WorkspaceThumb> = [4, 1, 0, 0].iter().map(|n| WorkspaceThumb { windows: *n, thumb: Image::default() }).collect();
    ui.set_workspace_thumbs(ModelRc::new(VecModel::from(thumbs)));
    let la = |id: &str, title: &str, glyph: Image, a: u32, b: u32| LauncherApp { id: id.into(), title: title.into(), glyph, icon: Image::default(), color_a: rgb(a), color_b: rgb(b), kind: 0, minis: ModelRc::default(), is_new: false, slot: 0, hidden: false, drop_hover: false };
    let numbered = |v: Vec<LauncherApp>| -> Vec<LauncherApp> { v.into_iter().enumerate().map(|(i, mut a)| { a.slot = i as i32; a }).collect() };
    ui.set_launcher_apps(ModelRc::new(VecModel::from(numbered(vec![
        la("files", "Проводник", icons.get_folder(), 0x38BDF8, 0x2563EB),
        la("terminal", "Терминал", icons.get_terminal(), 0x334155, 0x0F172A),
        la("settings", "Параметры", icons.get_settings(), 0x94A3B8, 0x475569),
        la("store", "Магазин приложений", icons.get_store(), 0x22D3EE, 0x6366F1),
        la("monitor", "Диспетчер задач", icons.get_activity(), 0x34D399, 0x0D9488),
        la("firewall", "Брандмауэр", icons.get_shield(), 0x10B981, 0x0EA5E9),
        la("browser", "Браузер", icons.get_globe(), 0xF97316, 0xDB2777),
        la("camera", "Снимок экрана", icons.get_camera(), 0xF43F5E, 0xA855F7),
        la("calendar", "Календарь", icons.get_calendar(), 0xFB7185, 0xF59E0B),
        la("disks", "Диски", icons.get_storage(), 0x64748B, 0x334155),
        la("updates", "Обновления", icons.get_update(), 0x6366F1, 0x8B5CF6),
        la("remote", "Удалённый доступ", icons.get_remote(), 0x0EA5E9, 0x6366F1),
        la("keyboard", "Раскладки", icons.get_keyboard(), 0xA3A3A3, 0x525252),
        la("help", "Справка", icons.get_info(), 0x38BDF8, 0x0EA5E9),
    ]))));
    let items = [("Проекты", "folder"), ("Документы", "folder"), ("План.md", "text"), ("Setup.exe", "program"), ("фото.zip", "archive")];
    let desk: Vec<DesktopItem> = items
        .iter()
        .enumerate()
        .map(|(i, (n, k))| DesktopItem { name: (*n).into(), kind: (*k).into(), thumb: Image::default(), x: 1440.0 - 24.0 - 96.0, y: 50.0 + i as f32 * 108.0, selected: i == 2 })
        .collect();
    ui.set_desktop_items(ModelRc::new(VecModel::from(desk)));
    let sw = |t: &str, g: Image, a: u32, b: u32| SwitcherItem { title: t.into(), glyph: g, icon: Image::default(), color_a: rgb(a), color_b: rgb(b), thumb: Image::default() };
    ui.set_switcher_items(ModelRc::new(VecModel::from(vec![
        sw("Проводник — Документы", icons.get_folder(), 0x38BDF8, 0x2563EB),
        sw("Терминал — ~", icons.get_terminal(), 0x334155, 0x0F172A),
        sw("Параметры", icons.get_settings(), 0x94A3B8, 0x475569),
        sw("Брандмауэр", icons.get_shield(), 0x10B981, 0x0EA5E9),
    ])));
    ui.set_switcher_current(1);
    let mi = |t: &str, i: Image, danger: bool, sep: bool| MenuItem { title: t.into(), icon: i, danger, separator_before: sep, enabled: true };
    ui.set_menu_items(ModelRc::new(VecModel::from(vec![
        mi("Создать папку", icons.get_folder(), false, false),
        mi("Вставить", icons.get_paste(), false, false),
        mi("Обновить", icons.get_refresh(), false, false),
        mi("Сменить обои", icons.get_palette(), false, true),
        mi("Параметры рабочего стола", icons.get_settings(), false, false),
    ])));
    ui.set_menu_x(1040.0);
    ui.set_menu_y(330.0);
}

fn save_frame(
    window: &MinimalSoftwareWindow,
    w: u32,
    h: u32,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    slint::platform::update_timers_and_animations();
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    let mut img = image::RgbaImage::new(w, h);
    for (px, c) in img.pixels_mut().zip(buf.iter()) {
        *px = image::Rgba([c.red, c.green, c.blue, 255]);
    }
    img.save(path)?;
    Ok(())
}

fn render_accent_previews(out: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out)?;
    wili_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = ShellPreview::new()?;
    populate_preview_ui(&ui);

    let (w, h) = (1440u32, 900u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    let mut written = 0usize;
    for &(key, accent) in ACCENTS {
        let wp_path = out.join(format!("aurora-{key}.png"));
        ui.set_wallpaper(Image::load_from_path(&wp_path).unwrap_or_default());
        ui.set_light_wallpaper(false);
        let theme = wili_shell::ShellTheme {
            dark: true,
            accent_rgb: wili_shell::accent_rgb(accent),
            animations: false,
        };
        let _ = wili_shell::apply_theme_to_global(&ui.global::<Theme>(), theme);

        // Main shell accent screenshot: TopBar + Dock + ControlCenter + OSD + Desktop selection.
        ui.set_overview_open(false);
        ui.set_lock_open(false);
        ui.set_power_open(false);
        ui.set_calendar_open(false);
        ui.set_menu_open(false);
        ui.set_switcher_open(false);
        ui.set_banner_open(false);
        ui.set_control_open(true);
        ui.set_osd_open(true);
        save_frame(&window, w, h, &out.join(format!("shell-{key}.png")))?;
        written += 1;
    }

    // Additional accent showcase shots (Overview, Banner + Calendar, LockScreen) using Coral & Violet.
    let coral = wili_shell::ShellTheme {
        dark: true,
        accent_rgb: wili_shell::accent_rgb(Accent::Coral),
        animations: false,
    };
    let _ = wili_shell::apply_theme_to_global(&ui.global::<Theme>(), coral);
    ui.set_wallpaper(Image::load_from_path(&out.join("aurora-coral.png")).unwrap_or_default());
    ui.set_control_open(false);
    ui.set_osd_open(false);
    ui.set_calendar_open(true);
    ui.set_banner_open(true);
    save_frame(&window, w, h, &out.join("shell-calendar-banner-coral.png"))?;
    written += 1;

    ui.set_calendar_open(false);
    ui.set_banner_open(false);
    ui.set_overview_open(true);
    ui.set_overview_mode(0);
    save_frame(&window, w, h, &out.join("shell-overview-coral.png"))?;
    written += 1;

    let violet = wili_shell::ShellTheme {
        dark: true,
        accent_rgb: wili_shell::accent_rgb(Accent::Violet),
        animations: false,
    };
    let _ = wili_shell::apply_theme_to_global(&ui.global::<Theme>(), violet);
    ui.set_overview_open(false);
    let folds_locked = out.parent().unwrap_or(out).join("folds-locked.png");
    ui.set_lock_wallpaper(Image::load_from_path(&folds_locked).unwrap_or_default());
    ui.set_lock_open(true);
    ui.set_lock_stage(1.0);
    ui.set_lock_wrong(false);
    save_frame(&window, w, h, &out.join("shell-lock-violet.png"))?;
    written += 1;

    Ok(written)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--accents") {
        let out = args
            .get(2)
            .map(PathBuf::from)
            .unwrap_or_else(default_accent_out_dir);
        render_accent_previews(&out)?;
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some("--dock-previews") {
        let out = args
            .get(2)
            .map(PathBuf::from)
            .unwrap_or_else(default_dock_out_dir);
        render_dock_previews(&out)?;
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some("--screenshot-ui") {
        let out = args
            .get(2)
            .map(PathBuf::from)
            .unwrap_or_else(default_screenshot_out_dir);
        render_screenshot_previews(&out)?;
        return Ok(());
    }

    let out = PathBuf::from(args.get(1).cloned().unwrap_or_else(|| ".".into()));
    let wp_dark = args.get(2).cloned().unwrap_or_default();
    let wp_light = args.get(3).cloned().unwrap_or_else(|| wp_dark.clone());
    std::fs::create_dir_all(&out)?;
    wili_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).map_err(|e| format!("{e}"))?;
    let ui = ShellPreview::new()?;
    populate_preview_ui(&ui);

    let lock_wp = wp_dark.replace("-dark.png", "-dark-lock.png");
    ui.set_lock_wallpaper(Image::load_from_path(Path::new(&lock_wp)).unwrap_or_default());

    let (w, h) = (1440u32, 900u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    let shots: [(&str, bool, bool, bool, bool, u8); 12] = [
        ("desktop-menu-dark", true, false, false, false, 6),
        ("alt-tab-dark", true, false, false, false, 7),
        ("desktop-dark", true, false, false, false, 0),
        ("control-dark", true, true, false, false, 0),
        ("calendar-dark", true, false, true, false, 0),
        ("power-dark", true, false, false, true, 0),
        ("control-light", false, true, false, false, 0),
        ("overview-dark", true, false, false, false, 1),
        ("apps-dark", true, false, false, false, 2),
        ("lock-dark", true, false, false, false, 3),
        ("lock-login-dark", true, false, false, false, 4),
        ("osd-banner-dark", true, false, false, false, 5),
    ];
    for (name, dark, control, calendar, power, extra) in shots {
        ui.set_overview_open(extra == 1 || extra == 2);
        ui.set_overview_mode(if extra == 2 { 1 } else { 0 });
        ui.set_lock_open(extra == 3 || extra == 4);
        ui.set_lock_stage(if extra == 4 { 1.0 } else { 0.0 });
        ui.set_lock_wrong(extra == 4);
        ui.set_osd_open(extra == 5);
        ui.set_banner_open(extra == 5);
        ui.set_menu_open(extra == 6);
        ui.set_switcher_open(extra == 7);
        let wp = if dark { &wp_dark } else { &wp_light };
        ui.set_wallpaper(Image::load_from_path(Path::new(wp)).unwrap_or_default());
        ui.set_light_wallpaper(!dark);
        ui.set_dark(dark);
        ui.set_control_open(control);
        ui.set_calendar_open(calendar);
        ui.set_power_open(power);
        save_frame(&window, w, h, &out.join(format!("shell-{name}.png")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Generates shell screenshots for all 6 accents + accent showcase overlays into `docs/wallpapers/accent/`.
    #[test]
    #[ignore]
    fn generate_docs_shell_accent_previews() {
        let out = default_accent_out_dir();
        let written = render_accent_previews(&out).expect("render shell accent previews");
        assert_eq!(written, ACCENTS.len() + 3);
    }

    /// Generates dock window preview screenshots (dark + light) into `docs/dock/`.
    #[test]
    #[ignore]
    fn generate_docs_dock_previews() {
        let out = default_dock_out_dir();
        let written = render_dock_previews(&out).expect("render dock preview screenshots");
        assert_eq!(written, 10);
    }

    /// Generates Screenshot & Screen Recording UI previews (dark + light) into `docs/screenshot/`.
    #[test]
    #[ignore]
    fn generate_docs_screenshot_previews() {
        let out = default_screenshot_out_dir();
        let written = render_screenshot_previews(&out).expect("render screenshot UI previews");
        assert_eq!(written, 14);
    }
}
