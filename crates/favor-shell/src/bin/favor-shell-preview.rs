//! Off-screen screenshots of the shell layers over a wallpaper (software renderer).
//! `favor-shell-preview <out-dir> <wallpaper.png> [light-wallpaper.png]`
//! `favor-shell-preview --accents [out-dir]`

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use slint::platform::software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};
use favor_config::{Accent, DockPosition};
use favor_shell::dock::{dock_icon_rect, dock_resting_rect};
use favor_shell::dock_preview::compute_dock_preview_layout;
use favor_shell::overview::{arrange, Rect};
use favor_shell::screenshot::arrange_picker_windows;
use favor_shell::ui::{
    AppVolume, BtDeviceItem, DayCell, DesktopItem, DockApp, DockPreviewItem, Greeting, Icons, LauncherApp,
    MenuItem, Notice, OverviewWindow, ScreenshotMonitor, ScreenshotWindowItem, ShellPreview, ShellState, SwitcherItem,
    Theme, WifiNetItem, WorkspaceThumb,
};

struct Offscreen {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
}
impl Offscreen {
    fn new(window: Rc<MinimalSoftwareWindow>) -> (Self, Rc<Cell<Duration>>) {
        let now = Rc::new(Cell::new(Duration::ZERO));
        (Self { window, now: now.clone() }, now)
    }
}
impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.now.get()
    }
}

/// `FAVOR_TOUCH=1`: as in tablet mode.
fn touch_preview() -> bool {
    std::env::var_os("FAVOR_TOUCH").is_some()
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
    ("black", Accent::Black),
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
    favor_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let (platform, _clock) = Offscreen::new(window.clone());
    slint::platform::set_platform(Box::new(platform)).map_err(|e| format!("{e}"))?;
    let ui = ShellPreview::new()?;
    populate_preview_ui(&ui);

    let (w, h) = (1440u32, 900u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    let repo_docs = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/wallpapers");
    let wp_dark = Image::load_from_path(&repo_docs.join("aurora-desktop.png")).unwrap_or_default();
    let wp_light = {
        // Soft luminous daylight gradient matching FavorOS light theme.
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
                ("Терминал — ~/favoros", (960.0, 600.0), false, true, 1, 1),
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
                ("Терминал — ~/favoros", (960.0, 600.0), false, false, 1, 1),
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
                ("Терминал — ~/favoros", (960.0, 600.0), false, true, 1, 1),
                ("Терминал — cargo test", (960.0, 600.0), true, false, 1, 2),
                ("Терминал — htop", (960.0, 600.0), false, false, 2, 4),
            ],
            hover_idx: 0,
            peek: false,
        },
    ];

    for dark in [true, false] {
        let theme = favor_shell::ShellTheme {
            dark,
            accent_rgb: favor_shell::accent_rgb(Accent::Ocean),
            animations: false,
            high_contrast: false,
            text: 100,
            elements: 100,
            touch: touch_preview(),
            finger: if touch_preview() { 255 } else { 0 },
            glass: 2,
        };
        let _ = favor_shell::apply_theme_to_global(&ui.global::<Theme>(), theme);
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
    favor_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let (platform, clock) = Offscreen::new(window.clone());
    slint::platform::set_platform(Box::new(platform)).map_err(|e| format!("{e}"))?;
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
        let theme = favor_shell::ShellTheme {
            dark,
            accent_rgb: favor_shell::accent_rgb(Accent::Ocean),
            animations: false,
            high_contrast: false,
            text: 100,
            elements: 100,
            touch: touch_preview(),
            finger: if touch_preview() { 255 } else { 0 },
            glass: 2,
        };
        let _ = favor_shell::apply_theme_to_global(&ui.global::<Theme>(), theme);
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
            ("Терминал — ~/favoros", icons.get_terminal(), 0x334155, 0x0F172A, (960.0, 600.0), 1),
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
        ui.set_screenshot_monitors(ModelRc::new(VecModel::from(vec![
            ScreenshotMonitor { number: 2, name: "HDMI-A-1".into(), active: false },
            ScreenshotMonitor { number: 1, name: "eDP-1".into(), active: true },
        ])));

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

        // 5b. A VPN appearing while the panel exists (its tiles are created at runtime): the rows
        // must keep two tiles each.
        st.set_has_vpn(true);
        st.set_vpn_state(2);
        st.set_vpn_name("Office".into());
        save_frame(&window, w, h, &out.join(format!("quick-settings-vpn-{suffix}.png")))?;
        written += 1;
        st.set_has_vpn(false);

        // 5c. The volume drawer with two outputs and the programs mixer.
        let icon = |p: &str| slint::Image::load_from_path(std::path::Path::new(p)).unwrap_or_default();
        ui.set_mixer_apps(slint::ModelRc::new(slint::VecModel::from(vec![
            AppVolume { name: "Firefox".into(), icon: icon("/usr/share/icons/hicolor/128x128/apps/firefox.png"), volume: 72.0, muted: false },
            AppVolume { name: "Discord".into(), icon: icon("/var/lib/flatpak/exports/share/icons/hicolor/256x256/apps/com.discordapp.Discord.png"), volume: 45.0, muted: true },
            AppVolume { name: "WEBRTC VoiceEngine".into(), icon: slint::Image::default(), volume: 100.0, muted: false },
        ])));
        st.set_sinks(slint::ModelRc::new(slint::VecModel::from(vec![slint::SharedString::from("Built-in Audio"), "LG ULTRAGEAR".into()])));
        st.set_sink_current(0);
        ui.set_mixer_open(true);
        save_frame(&window, w, h, &out.join(format!("quick-settings-mixer-{suffix}.png")))?;
        written += 1;
        ui.set_mixer_open(false);
        ui.set_mixer_apps(slint::ModelRc::default());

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
            stack: 1,
            expanded: false,
            member: false,
            folding: false,
            picture: Image::default(),
            progress: -1,
            actions: ModelRc::default(),
            reply_at: -1,
            reply_hint: SharedString::default(),
            loud: true,
            fixed: false,
            sleeps: false,
            quiet_head: false,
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

        // 8. Overview app folder: closed tile, mid-open fly-out, and fully open panel.
        ui.set_banner_open(false);
        ui.set_overview_open(true);
        ui.set_overview_mode(1);
        ui.set_overview_query("".into());

        let la = |id: &str, title: &str, glyph: Image, a: u32, b: u32, slot: i32| LauncherApp {
            id: id.into(),
            title: title.into(),
            glyph,
            icon: Image::default(),
            color_a: rgb(a),
            color_b: rgb(b),
            kind: 0,
            minis: ModelRc::default(),
            is_new: false,
            slot,
            hidden: false,
            drop_hover: false,
        };
        let mini_tile = |a: u32, b: u32| -> Image {
            let sz = 48u32;
            let mut img = image::RgbaImage::new(sz, sz);
            let ra = ((a >> 16) & 0xff) as f32;
            let ga = ((a >> 8) & 0xff) as f32;
            let ba = (a & 0xff) as f32;
            let rb = ((b >> 16) & 0xff) as f32;
            let gb = ((b >> 8) & 0xff) as f32;
            let bb = (b & 0xff) as f32;
            let rad = sz as f32 * 0.24;
            for y in 0..sz {
                let ty = y as f32 / (sz - 1) as f32;
                for x in 0..sz {
                    let dx = (rad - x as f32).max(0.0).max(x as f32 - (sz as f32 - 1.0 - rad));
                    let dy = (rad - y as f32).max(0.0).max(y as f32 - (sz as f32 - 1.0 - rad));
                    let dist = (dx * dx + dy * dy).sqrt();
                    let alpha = (rad + 0.5 - dist).clamp(0.0, 1.0);
                    if alpha <= 0.0 {
                        img.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
                        continue;
                    }
                    let hi = if ty < 0.5 { (1.0 - ty * 2.0) * 42.0 } else { 0.0 };
                    let r = (ra + (rb - ra) * ty + hi).clamp(0.0, 255.0) as u8;
                    let g = (ga + (gb - ga) * ty + hi).clamp(0.0, 255.0) as u8;
                    let bl = (ba + (bb - ba) * ty + hi).clamp(0.0, 255.0) as u8;
                    img.put_pixel(x, y, image::Rgba([r, g, bl, (alpha * 255.0).round() as u8]));
                }
            }
            let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), sz, sz);
            Image::from_rgba8(buf)
        };

        let folder_members = vec![
            la("disks", "Диски", icons.get_storage(), 0x64748B, 0x334155, 0),
            la("updates", "Обновления", icons.get_update(), 0x6366F1, 0x8B5CF6, 1),
            la("remote", "Удалённый доступ", icons.get_remote(), 0x0EA5E9, 0x6366F1, 2),
            la("keyboard", "Раскладки", icons.get_keyboard(), 0xF59E0B, 0xD97706, 3),
        ];
        let folder_minis = vec![
            mini_tile(0x64748B, 0x334155),
            mini_tile(0x6366F1, 0x8B5CF6),
            mini_tile(0x0EA5E9, 0x6366F1),
            mini_tile(0xF59E0B, 0xD97706),
        ];
        let folder_slot = 8i32; // Row 1, Col 1 in 7-column grid (off-center so fly-out trajectory is obvious).
        let grid_apps = vec![
            la("files", "Проводник", icons.get_folder(), 0x38BDF8, 0x2563EB, 0),
            la("terminal", "Терминал", icons.get_terminal(), 0x334155, 0x0F172A, 1),
            la("settings", "Параметры", icons.get_settings(), 0x94A3B8, 0x475569, 2),
            la("store", "Магазин приложений", icons.get_store(), 0x22D3EE, 0x6366F1, 3),
            la("monitor", "Диспетчер задач", icons.get_activity(), 0x34D399, 0x0D9488, 4),
            la("firewall", "Брандмауэр", icons.get_shield(), 0x10B981, 0x0EA5E9, 5),
            la("browser", "Браузер", icons.get_globe(), 0xF97316, 0xDB2777, 6),
            la("camera", "Снимок экрана", icons.get_camera(), 0xF43F5E, 0xA855F7, 7),
            LauncherApp {
                id: "folder:Система".into(),
                title: "Система".into(),
                glyph: Image::default(),
                icon: Image::default(),
                color_a: rgb(0x334155),
                color_b: rgb(0x0F172A),
                kind: 1,
                minis: ModelRc::new(VecModel::from(folder_minis)),
                is_new: false,
                slot: folder_slot,
                hidden: false,
                drop_hover: false,
            },
            la("calendar", "Календарь", icons.get_calendar(), 0xFB7185, 0xF59E0B, 9),
            la("help", "Справка", icons.get_info(), 0x38BDF8, 0x0EA5E9, 10),
        ];
        // Compute exact FolderTile origin rect for slot 8 at 1440x900 (matches OverviewLayer::folder_tile_rect).
        let grid_w = (w as f32 - 120.0).min(7.0 * 132.0);
        let grid_x = (w as f32 - grid_w) * 0.5;
        let cols = ((grid_w / 132.0).floor() as i32).max(1);
        let slot_x = grid_x + (folder_slot % cols) as f32 * 132.0 + 8.0;
        let slot_y = 120.0 + (folder_slot / cols) as f32 * 140.0;
        let tile_x = slot_x + (116.0 - 66.0) * 0.5;
        let tile_y = slot_y + (92.0 - 66.0) * 0.5;

        let apps_model = Rc::new(VecModel::from(grid_apps.clone()));
        ui.set_launcher_apps(ModelRc::from(apps_model.clone()));
        ui.set_overview_folder_name("Система".into());
        ui.set_overview_folder_origin_id("folder:Система".into());
        ui.set_overview_folder_apps(ModelRc::new(VecModel::from(folder_members)));
        ui.set_overview_folder_from_x(tile_x);
        ui.set_overview_folder_from_y(tile_y);
        ui.set_overview_folder_from_w(66.0);
        ui.set_overview_folder_from_h(66.0);

        // 8a. App grid with closed folder tile
        ui.set_overview_folder_open(false);
        ui.set_overview_folder_progress(0.0);
        save_frame(&window, w, h, &out.join(format!("app-folder-closed-{suffix}.png")))?;
        written += 1;

        // 8b. Mid-opening (~45% progress): panel emerging from tile, icons mid-flight
        ui.set_overview_folder_open(true);
        ui.set_overview_folder_progress(0.45);
        save_frame(&window, w, h, &out.join(format!("app-folder-mid-{suffix}.png")))?;
        written += 1;

        // 8c. Fully open folder panel (100% progress)
        ui.set_overview_folder_open(true);
        ui.set_overview_folder_progress(1.0);
        save_frame(&window, w, h, &out.join(format!("app-folder-open-{suffix}.png")))?;
        written += 1;

        ui.set_overview_folder_open(false);
        ui.set_overview_folder_progress(0.0);

        // 9a. Live mid-reorder frame: drag tile 0 ("Проводник") to slot 8 across the row wrap
        // while neighbours smoothly spring to their new slots (captured deterministically mid-flight).
        let advance = |ms: u64| clock.set(clock.get() + Duration::from_millis(ms));
        let slot_center = |s: i32| -> (f32, f32) {
            let sx = grid_x + (s % cols) as f32 * 132.0 + 8.0;
            let sy = 120.0 + (s / cols) as f32 * 140.0;
            (sx + 58.0, sy + 46.0)
        };
        let dragged_visual = grid_apps[0].clone();
        ui.global::<Theme>().set_animations(true);
        // Prime resting slot positions on the live model before triggering the in-place shift.
        advance(10);
        slint::platform::update_timers_and_animations();
        {
            let mut prime_buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut prime_buf, w as usize);
            });
        }
        let reorder_slots = favor_shell::app_grid::display_slots(grid_apps.len(), Some(0), Some(8));
        for (i, mut item) in grid_apps.iter().cloned().enumerate() {
            item.slot = reorder_slots[i] as i32;
            item.hidden = i == 0;
            apps_model.set_row_data(i, item);
        }
        let (gap_cx, gap_cy) = slot_center(8);
        ui.set_overview_drag_app(dragged_visual.clone());
        ui.set_overview_drag_x(gap_cx + 18.0);
        ui.set_overview_drag_y(gap_cy - 14.0);
        ui.set_overview_drag_tilt(6.0);
        ui.set_overview_drag_outside(false);
        ui.set_overview_drag_active(true);
        advance(1);
        slint::platform::update_timers_and_animations();
        {
            let mut start_buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut start_buf, w as usize);
            });
        }
        // Advance 55ms into the 280ms spring so neighbours and the row-wrapping tile are mid-flight.
        advance(55);
        save_frame(&window, w, h, &out.join(format!("app-grid-reorder-mid-{suffix}.png")))?;
        written += 1;

        // 9b. Folder-merge hover (MERGE_INSET): glowing frosted halo + enlarged target tile.
        for (i, mut item) in grid_apps.iter().cloned().enumerate() {
            item.slot = i as i32;
            item.hidden = i == 0;
            item.drop_hover = i == 3;
            apps_model.set_row_data(i, item);
        }
        let (merge_cx, merge_cy) = slot_center(3);
        ui.set_overview_drag_x(merge_cx + 24.0);
        ui.set_overview_drag_y(merge_cy + 14.0);
        ui.set_overview_drag_tilt(-3.5);
        advance(1);
        slint::platform::update_timers_and_animations();
        {
            let mut start_buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut start_buf, w as usize);
            });
        }
        advance(260);
        save_frame(&window, w, h, &out.join(format!("app-grid-merge-hover-{suffix}.png")))?;
        written += 1;

        // 9c. Mid drop-settle frame: released tile gliding smoothly down into its target cell.
        for (i, mut item) in grid_apps.iter().cloned().enumerate() {
            item.slot = reorder_slots[i] as i32;
            item.hidden = false;
            item.drop_hover = false;
            apps_model.set_row_data(i, item);
        }
        ui.set_overview_drag_active(false);
        ui.set_overview_settle_active(true);
        ui.set_overview_settle_id("files".into());
        ui.set_overview_settle_in_folder(false);
        ui.set_overview_settle_merge(false);
        ui.set_overview_settle_from_x(gap_cx + 145.0);
        ui.set_overview_settle_from_y(gap_cy + 58.0);
        ui.set_overview_settle_to_x(gap_cx);
        ui.set_overview_settle_to_y(gap_cy);
        ui.set_overview_settle_from_tilt(5.0);
        ui.set_overview_settle_progress(0.42);
        advance(1);
        slint::platform::update_timers_and_animations();
        {
            let mut settle_buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut settle_buf, w as usize);
            });
        }
        advance(320);
        save_frame(&window, w, h, &out.join(format!("app-grid-settle-mid-{suffix}.png")))?;
        written += 1;

        ui.set_overview_drag_active(false);
        ui.set_overview_drag_tilt(0.0);
        ui.set_overview_settle_active(false);
        ui.set_overview_settle_id("".into());
        ui.set_overview_settle_progress(-1.0);
        ui.global::<Theme>().set_animations(false);
        ui.set_overview_folder_progress(-1.0);
        ui.set_overview_open(false);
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
        urgent: false,
        bounce: 0.0,
        windows: if focused { 3 } else { i32::from(running) },
        ..Default::default()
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
    // Unread counters (a messenger, a mail client).
    let mut apps = apps;
    apps[1].badge = 3;
    apps[3].badge = 128;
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
        stack: 1,
        expanded: false,
        member: false,
        folding: false,
        picture: Image::default(),
        progress: -1,
            actions: ModelRc::default(),
            reply_at: -1,
            reply_hint: SharedString::default(),
            loud: true,
            fixed: false,
            sleeps: false,
            quiet_head: false,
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
            alpha: 1.0,
            held: false,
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
    let items = [("Проекты", "folder"), ("Документы", "folder"), ("План.md", "text"), ("Setup.exe", "win-exe"), ("фото.zip", "archive")];
    let desk: Vec<DesktopItem> = items
        .iter()
        .enumerate()
        .map(|(i, (n, k))| DesktopItem {
            name: (*n).into(),
            kind: (*k).into(),
            thumb: Image::default(),
            x: 1440.0 - 24.0 - 96.0,
            y: 50.0 + i as f32 * 108.0,
            selected: i == 2,
            ..Default::default()
        })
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
    let mi = |t: &str, i: Image, danger: bool, sep: bool| MenuItem {
        title: t.into(),
        icon: i,
        danger,
        separator_before: sep,
        enabled: true,
        ..Default::default()
    };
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
    favor_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let (platform, _clock) = Offscreen::new(window.clone());
    slint::platform::set_platform(Box::new(platform)).map_err(|e| format!("{e}"))?;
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
        let theme = favor_shell::ShellTheme {
            dark: true,
            accent_rgb: favor_shell::accent_rgb(accent),
            animations: false,
            high_contrast: false,
            text: 100,
            elements: 100,
            touch: touch_preview(),
            finger: if touch_preview() { 255 } else { 0 },
            glass: 2,
        };
        let _ = favor_shell::apply_theme_to_global(&ui.global::<Theme>(), theme);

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
    let coral = favor_shell::ShellTheme {
        dark: true,
        accent_rgb: favor_shell::accent_rgb(Accent::Coral),
        animations: false,
            high_contrast: false,
            text: 100,
            elements: 100,
            touch: touch_preview(),
            finger: if touch_preview() { 255 } else { 0 },
            glass: 2,
    };
    let _ = favor_shell::apply_theme_to_global(&ui.global::<Theme>(), coral);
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

    let violet = favor_shell::ShellTheme {
        dark: true,
        accent_rgb: favor_shell::accent_rgb(Accent::Violet),
        animations: false,
            high_contrast: false,
            text: 100,
            elements: 100,
            touch: touch_preview(),
            finger: if touch_preview() { 255 } else { 0 },
            glass: 2,
    };
    let _ = favor_shell::apply_theme_to_global(&ui.global::<Theme>(), violet);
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

fn default_desktop_out_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/desktop")
}

fn make_photo_thumb(variant: u8) -> Image {
    let (w, h) = (160u32, 120u32);
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        let ty = y as f32 / h as f32;
        for x in 0..w {
            let tx = x as f32 / w as f32;
            let px = match variant {
                0 => {
                    // Sunset mountain horizon.
                    let ridge = 0.58 + (tx * 6.5).sin() * 0.08 + (tx * 13.0).cos() * 0.04;
                    if ty > ridge {
                        let d = ((ty - ridge) * 2.4).clamp(0.0, 1.0);
                        [(30.0 - d * 18.0) as u8, (28.0 - d * 12.0) as u8, (64.0 - d * 24.0) as u8, 255]
                    } else {
                        let sun = ((tx - 0.68).hypot(ty - 0.36) * 5.0).clamp(0.0, 1.0);
                        let glow = (1.0 - sun).powf(2.2);
                        [
                            (70.0 + ty * 170.0 + glow * 85.0).clamp(0.0, 255.0) as u8,
                            (58.0 + ty * 90.0 + glow * 130.0).clamp(0.0, 255.0) as u8,
                            (130.0 - ty * 35.0 + glow * 40.0).clamp(0.0, 255.0) as u8,
                            255,
                        ]
                    }
                }
                1 => {
                    // Coastal azure waves.
                    let sea = 0.48 + (tx * 5.0).sin() * 0.02;
                    if ty > sea {
                        let foam = (((tx * 18.0 + ty * 30.0).sin() * 0.5 + 0.5) * 40.0) as u8;
                        [16 + foam / 2, 118 + foam, 185 + foam / 2, 255]
                    } else {
                        [
                            (130.0 + ty * 90.0).clamp(0.0, 255.0) as u8,
                            (195.0 + ty * 45.0).clamp(0.0, 255.0) as u8,
                            245,
                            255,
                        ]
                    }
                }
                _ => {
                    // Miniature PDF document page with header bar, chart, and text lines.
                    if x < 6 || x >= w - 6 || y < 6 || y >= h - 6 {
                        [226, 232, 240, 255]
                    } else if y < 28 {
                        [220, 38, 38, 255]
                    } else if (38..74).contains(&y) && (16..70).contains(&x) {
                        let bar = (x - 16) / 10;
                        let bh = 12 + (bar * 7) % 24;
                        if y > 74 - bh {
                            [56, 189, 248, 255]
                        } else {
                            [241, 245, 249, 255]
                        }
                    } else if y > 36 && y % 9 < 3 && x > 14 && x < w - 18 && !(y < 76 && x < 76) {
                        [100, 116, 139, 255]
                    } else {
                        [252, 253, 255, 255]
                    }
                }
            };
            img.put_pixel(x, y, image::Rgba(px));
        }
    }
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
    Image::from_rgba8(buf)
}

fn make_text_page_thumb() -> Image {
    let tmp = std::env::temp_dir().join(format!("favor-desk-preview-note-{}.md", std::process::id()));
    let _ = std::fs::write(
        &tmp,
        "# FavorOS 0.2 — План релиза\n\n- Полноценный рабочий стол\n- Контекстные меню и теги\n- Быстрые миниатюры\n- Перетаскивание в Проводник\n",
    );
    let img = match favor_fileops::thumbs::generate_text_thumb(&tmp, false) {
        Some(favor_fileops::thumbs::ThumbPayload::Rgba { width, height, data }) => {
            let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&data, width, height);
            Image::from_rgba8(buf)
        }
        _ => Image::default(),
    };
    let _ = std::fs::remove_file(&tmp);
    img
}

/// The pen calibration while it asks for a mark, after a refused touch and during the check.
fn render_pen_calibration(out: &Path) -> Result<(), Box<dyn std::error::Error>> {
    use favor_shell::pen_calibration::PenCalibrationLayer;
    std::fs::create_dir_all(out)?;
    let (w, h) = (1280.0, 800.0);
    for dark in [true, false] {
        let mut settings = favor_config::Settings::default();
        settings.appearance.dark = dark;
        let mut layer = PenCalibrationLayer::new_software(w, h, 1.0, &settings)?;
        favor_ui::apply_language("ru");
        for (name, step, hint) in [("first", 0, 0), ("third", 2, 0), ("missed", 1, 1), ("check", 4, 0)] {
            if step == 4 {
                layer.check();
                let line = (0..60).map(|i| (300.0 + i as f32 * 11.0, 640.0 + (i as f32 * 0.25).sin() * 50.0));
                for (i, (x, y)) in line.enumerate() {
                    layer.pen(x, y, true, i == 0);
                }
            } else {
                layer.ask(step, hint);
            }
            let end = std::time::Instant::now() + std::time::Duration::from_millis(900);
            let mut last = None;
            while std::time::Instant::now() < end {
                slint::platform::update_timers_and_animations();
                if let Some(f) = layer.render_software_if_needed() {
                    last = Some((f.width, f.height, f.rgba.to_vec()));
                }
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
            let (fw, fh, rgba) = last.ok_or("nothing drawn")?;
            let file = out.join(format!("pen-calibration-{name}-{}.png", if dark { "dark" } else { "light" }));
            image::RgbaImage::from_raw(fw, fh, rgba).ok_or("bad size")?.save(&file)?;
            println!("{}", file.display());
        }
    }
    Ok(())
}

fn render_desktop_previews(out: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out)?;
    favor_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let (platform, _clock) = Offscreen::new(window.clone());
    slint::platform::set_platform(Box::new(platform)).map_err(|e| format!("{e}"))?;
    let ui = ShellPreview::new()?;
    populate_preview_ui(&ui);

    let (w, h) = (1440u32, 900u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    // Clean desktop showcase without demo app window blocking icons.
    ui.set_window_demo(false);
    ui.set_overview_open(false);
    ui.set_control_open(false);
    ui.set_calendar_open(false);
    ui.set_power_open(false);
    ui.set_osd_open(false);
    ui.set_banner_open(false);
    ui.set_lock_open(false);
    ui.set_switcher_open(false);
    ui.set_dock_preview_open(false);
    ui.set_screenshot_open(false);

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

    let thumb_sunset = make_photo_thumb(0);
    let thumb_coast = make_photo_thumb(1);
    let thumb_pdf = make_photo_thumb(2);
    let thumb_text = make_text_page_thumb();
    let icons = ui.global::<Icons>();

    let c_red = rgb(0xEF4444);
    let c_blue = rgb(0x3B82F6);
    let c_green = rgb(0x22C55E);
    let c_amber = rgb(0xF97316);
    let c_violet = rgb(0xA855F7);

    // Column coordinates (right-to-left macOS layout, cell 96x104, gap 8x4).
    let col = |c: usize| 1440.0 - 24.0 - 96.0 - (c as f32) * 104.0;
    let row = |r: usize| 50.0 + (r as f32) * 108.0;

    let base_items = || -> Vec<DesktopItem> {
        vec![
            DesktopItem {
                name: "Корзина".into(),
                kind: "trash-full".into(),
                x: col(0),
                y: row(0),
                badge_count: 3,
                ..Default::default()
            },
            DesktopItem {
                name: "Проекты".into(),
                kind: "folder".into(),
                x: col(0),
                y: row(1),
                tag_count: 2,
                tag_c1: c_blue,
                tag_c2: c_green,
                ..Default::default()
            },
            DesktopItem {
                name: "Закат Алтай.png".into(),
                kind: "image".into(),
                thumb: thumb_sunset.clone(),
                x: col(0),
                y: row(2),
                tag_count: 1,
                tag_c1: c_amber,
                ..Default::default()
            },
            DesktopItem {
                name: "План релиза.md".into(),
                kind: "text".into(),
                thumb: thumb_text.clone(),
                x: col(0),
                y: row(3),
                ..Default::default()
            },
            DesktopItem {
                name: "Отчёт 2026.pdf".into(),
                kind: "pdf".into(),
                thumb: thumb_pdf.clone(),
                x: col(0),
                y: row(4),
                tag_count: 1,
                tag_c1: c_red,
                ..Default::default()
            },
            DesktopItem {
                name: "Документы".into(),
                kind: "folder".into(),
                x: col(1),
                y: row(0),
                ..Default::default()
            },
            DesktopItem {
                name: "Море лето.jpg".into(),
                kind: "image".into(),
                thumb: thumb_coast.clone(),
                x: col(1),
                y: row(1),
                ..Default::default()
            },
            DesktopItem {
                name: "Setup.exe".into(),
                kind: "win-exe".into(),
                x: col(1),
                y: row(2),
                ..Default::default()
            },
            DesktopItem {
                name: "Калькулятор".into(),
                kind: "program".into(),
                x: col(1),
                y: row(3),
                is_shortcut: true,
                ..Default::default()
            },
            DesktopItem {
                name: "Архив фото.zip".into(),
                kind: "archive".into(),
                x: col(1),
                y: row(4),
                tag_count: 2,
                tag_c1: c_red,
                tag_c2: c_violet,
                ..Default::default()
            },
        ]
    };

    let mk_item = |title: &str, icon: Image, shortcut: &str, danger: bool, sep: bool, sub: bool, chk: bool| MenuItem {
        title: title.into(),
        icon,
        shortcut: shortcut.into(),
        danger,
        separator_before: sep,
        enabled: true,
        has_submenu: sub,
        checked: chk,
        is_tag_row: false,
        tag_mask: 0,
    };

    let icon_menu_items = vec![
        mk_item("Открыть", icons.get_folder_open(), "Enter", false, false, false, false),
        mk_item("Открыть с помощью", icons.get_external(), "", false, false, true, false),
        mk_item("Вырезать", icons.get_cut(), "Ctrl+X", false, true, false, false),
        mk_item("Копировать", icons.get_copy(), "Ctrl+C", false, false, false, false),
        mk_item("Дублировать", icons.get_copy(), "", false, false, false, false),
        mk_item("Переименовать", icons.get_edit(), "F2", false, false, false, false),
        mk_item("Сжать", icons.get_file_archive(), "", false, true, false, false),
        mk_item("Распаковать сюда", icons.get_file_archive(), "", false, false, false, false),
        MenuItem {
            title: "Теги".into(),
            icon: icons.get_tag(),
            separator_before: true,
            enabled: true,
            is_tag_row: true,
            tag_mask: (1 << 0) | (1 << 5),
            ..Default::default()
        },
        mk_item("Показать в Файлах", icons.get_folder(), "", false, false, false, false),
        mk_item("Переместить в корзину", icons.get_trash(), "Del", false, true, false, false),
        mk_item("Удалить навсегда", icons.get_trash(), "Shift+Del", true, false, false, false),
        mk_item("Свойства", icons.get_info(), "Alt+Enter", false, true, false, false),
    ];

    let bg_menu_items = vec![
        mk_item("Создать", icons.get_plus(), "", false, false, true, false),
        mk_item("Вставить", icons.get_paste(), "Ctrl+V", false, false, false, false),
        mk_item("Выделить всё", icons.get_grid(), "Ctrl+A", false, false, false, false),
        mk_item("Упорядочить", icons.get_sort(), "", false, true, true, false),
        mk_item("Выровнять по сетке", icons.get_grid(), "", false, false, false, false),
        mk_item("Размер значков", icons.get_desktop(), "", false, false, true, false),
        mk_item("Показывать скрытые файлы", icons.get_eye(), "", false, true, false, false),
        mk_item("Показывать корзину на рабочем столе", icons.get_recycle(), "", false, false, false, true),
        mk_item("Обновить", icons.get_refresh(), "F5", false, false, false, false),
        mk_item("Открыть рабочий стол в Файлах", icons.get_folder_open(), "", false, true, false, false),
        mk_item("Открыть терминал здесь", icons.get_terminal(), "", false, false, false, false),
        mk_item("Сменить обои", icons.get_palette(), "", false, true, false, false),
        mk_item("Параметры рабочего стола", icons.get_settings(), "", false, false, false, false),
    ];

    let create_submenu_items = vec![
        mk_item("Папку", icons.get_folder_plus(), "", false, false, false, false),
        mk_item("Текстовый документ", icons.get_file_text(), "", false, false, false, false),
        mk_item("Отчёт.md", icons.get_file(), "", false, true, false, false),
        mk_item("Презентация.pptx", icons.get_file_presentation(), "", false, false, false, false),
    ];

    let mut written = 0usize;
    for &(dark, theme_tag) in &[(true, "dark"), (false, "light")] {
        let theme = favor_shell::ShellTheme {
            dark,
            accent_rgb: favor_shell::accent_rgb(Accent::Ocean),
            animations: false,
            high_contrast: false,
            text: 100,
            elements: 100,
            touch: touch_preview(),
            finger: if touch_preview() { 255 } else { 0 },
            glass: 2,
        };
        let _ = favor_shell::apply_theme_to_global(&ui.global::<Theme>(), theme);
        ui.set_wallpaper(if dark { wp_dark.clone() } else { wp_light.clone() });
        ui.set_light_wallpaper(!dark);
        ui.set_desktop_cell_w(96.0);
        ui.set_desktop_cell_h(104.0);
        ui.set_desktop_icon_box(54.0);
        ui.set_desktop_glyph_size(30.0);
        ui.set_desktop_font_size(12.0);

        let reset_overlays = |ui: &ShellPreview| {
            ui.set_menu_open(false);
            ui.set_menu_submenu_open(false);
            ui.set_menu_active_submenu(-1);
            ui.set_menu_forced_hover(-1);
            ui.set_desktop_band(false);
            ui.set_desktop_rename_active(false);
            ui.set_desktop_rename_error("".into());
            ui.set_desktop_drag_badge_visible(false);
        };

        // 1. Icon context menu (archive selected, with Finder tags & shortcuts).
        reset_overlays(&ui);
        let mut items = base_items();
        items[9].selected = true;
        ui.set_desktop_items(ModelRc::new(VecModel::from(items)));
        ui.set_menu_open(true);
        ui.set_menu_w(264.0);
        ui.set_menu_x(col(1) - 274.0);
        ui.set_menu_y(265.0);
        ui.set_menu_forced_hover(7);
        ui.set_menu_items(ModelRc::new(VecModel::from(icon_menu_items.clone())));
        save_frame(&window, w, h, &out.join(format!("icon-menu-{theme_tag}.png")))?;
        written += 1;

        // 2. Background context menu with "Создать ›" submenu open.
        reset_overlays(&ui);
        ui.set_desktop_items(ModelRc::new(VecModel::from(base_items())));
        ui.set_menu_open(true);
        ui.set_menu_w(324.0);
        ui.set_menu_x(470.0);
        ui.set_menu_y(210.0);
        ui.set_menu_active_submenu(0);
        ui.set_menu_forced_hover(0);
        ui.set_menu_items(ModelRc::new(VecModel::from(bg_menu_items.clone())));
        ui.set_menu_submenu_open(true);
        ui.set_menu_submenu_w(228.0);
        ui.set_menu_submenu_x(470.0 + 324.0 + 6.0);
        ui.set_menu_submenu_y(210.0);
        ui.set_menu_submenu_items(ModelRc::new(VecModel::from(create_submenu_items.clone())));
        save_frame(&window, w, h, &out.join(format!("bg-menu-create-{theme_tag}.png")))?;
        written += 1;

        // 2b. An Android program: the longest submenu, of processors and phone models.
        let blank = slint::Image::default();
        if let Some(menu) = favor_shell::context_menu::device_menu(
            "Процессор и модель телефона".into(), "Автоматически".into(), "Настоящая видеокарта".into(),
            blank, false, &["favordroid-com.example.game"],
        ) {
            let menu_w = favor_shell::context_menu::SUBMENU_WIDTH;
            ui.set_menu_items(ModelRc::new(VecModel::from(vec![menu.item])));
            ui.set_menu_submenu_w(menu_w);
            ui.set_menu_submenu_y(120.0);
            ui.set_menu_submenu_items(ModelRc::new(VecModel::from(menu.sub)));
            save_frame(&window, w, h, &out.join(format!("device-menu-{theme_tag}.png")))?;
            written += 1;
        }
        if let Some(menu) = favor_shell::context_menu::cores_menu(
            "Ядра процессора".into(), "Все".into(), ui.global::<Icons>().get_cpu(), false, &["favordroid-com.example.game"],
        ) {
            ui.set_menu_items(ModelRc::new(VecModel::from(vec![menu.item])));
            ui.set_menu_submenu_w(favor_shell::context_menu::SUBMENU_WIDTH);
            ui.set_menu_submenu_y(120.0);
            ui.set_menu_submenu_items(ModelRc::new(VecModel::from(menu.sub)));
            save_frame(&window, w, h, &out.join(format!("cores-menu-{theme_tag}.png")))?;
            written += 1;
        }

        // 3. Inline F2 rename with stem highlighted ("План релиза" selected, ".md" unselected).
        reset_overlays(&ui);
        let mut items = base_items();
        items[3].selected = true;
        items[3].is_renaming = true;
        let rx = items[3].x - 32.0;
        let ry = items[3].y + 64.0;
        ui.set_desktop_items(ModelRc::new(VecModel::from(items)));
        ui.set_desktop_rename_active(true);
        ui.set_desktop_rename_x(rx);
        ui.set_desktop_rename_y(ry);
        ui.set_desktop_rename_w(162.0);
        ui.set_desktop_rename_prefix("".into());
        ui.set_desktop_rename_selected("План релиза".into());
        ui.set_desktop_rename_suffix(".md".into());
        save_frame(&window, w, h, &out.join(format!("rename-{theme_tag}.png")))?;
        written += 1;

        // 4. Rubber-band selection box intersecting 4 icons.
        reset_overlays(&ui);
        let mut items = base_items();
        for idx in [1, 2, 6, 7] {
            items[idx].selected = true;
        }
        ui.set_desktop_items(ModelRc::new(VecModel::from(items)));
        ui.set_desktop_band(true);
        ui.set_desktop_band_x(col(1) - 34.0);
        ui.set_desktop_band_y(row(1) - 12.0);
        ui.set_desktop_band_w(246.0);
        ui.set_desktop_band_h(232.0);
        save_frame(&window, w, h, &out.join(format!("rubberband-{theme_tag}.png")))?;
        written += 1;

        // 5. Drag & drop onto highlighted folder with floating copy badge.
        reset_overlays(&ui);
        let mut items = base_items();
        items[1].drop_target = true; // "Проекты" folder glows as drop target
        items[2].selected = true;
        items[2].dragging = true;
        items[2].x = col(0) - 62.0;
        items[2].y = row(1) + 42.0;
        items[6].selected = true;
        items[6].dragging = true;
        items[6].x = col(0) - 46.0;
        items[6].y = row(1) + 56.0;
        ui.set_desktop_items(ModelRc::new(VecModel::from(items)));
        ui.set_desktop_drag_badge_visible(true);
        ui.set_desktop_drag_badge_x(col(0) - 8.0);
        ui.set_desktop_drag_badge_y(row(1) + 96.0);
        ui.set_desktop_drag_badge_text("+ Копировать (2)".into());
        ui.set_desktop_drag_badge_kind(1);
        save_frame(&window, w, h, &out.join(format!("drag-folder-{theme_tag}.png")))?;
        written += 1;

        // 6. Thumbnails & Large icon mode showcase with full-name tooltip pill.
        reset_overlays(&ui);
        ui.set_desktop_cell_w(118.0);
        ui.set_desktop_cell_h(128.0);
        ui.set_desktop_icon_box(72.0);
        ui.set_desktop_glyph_size(40.0);
        ui.set_desktop_font_size(13.0);
        let lcol = |c: usize| 1440.0 - 24.0 - 118.0 - (c as f32) * 126.0;
        let lrow = |r: usize| 50.0 + (r as f32) * 134.0;
        let large_items = vec![
            DesktopItem {
                name: "Закат Алтай.png".into(),
                kind: "image".into(),
                thumb: thumb_sunset.clone(),
                x: lcol(0),
                y: lrow(0),
                tag_count: 1,
                tag_c1: c_amber,
                ..Default::default()
            },
            DesktopItem {
                name: "Море лето.jpg".into(),
                kind: "image".into(),
                thumb: thumb_coast.clone(),
                x: lcol(0),
                y: lrow(1),
                ..Default::default()
            },
            DesktopItem {
                name: "План релиза.md".into(),
                kind: "text".into(),
                thumb: thumb_text.clone(),
                x: lcol(0),
                y: lrow(2),
                tag_count: 2,
                tag_c1: c_blue,
                tag_c2: c_green,
                ..Default::default()
            },
            DesktopItem {
                name: "Отчёт_квартал_2026_финал.pdf".into(),
                full_name: "Отчёт_квартал_2026_финал.pdf".into(),
                kind: "pdf".into(),
                thumb: thumb_pdf.clone(),
                x: lcol(0),
                y: lrow(3),
                hovered: true,
                tag_count: 1,
                tag_c1: c_red,
                ..Default::default()
            },
            DesktopItem {
                name: "Корзина".into(),
                kind: "trash-full".into(),
                x: lcol(1),
                y: lrow(0),
                badge_count: 3,
                ..Default::default()
            },
            DesktopItem {
                name: "Setup.exe".into(),
                kind: "win-exe".into(),
                x: lcol(1),
                y: lrow(1),
                ..Default::default()
            },
            DesktopItem {
                name: "Калькулятор".into(),
                kind: "program".into(),
                x: lcol(1),
                y: lrow(2),
                is_shortcut: true,
                ..Default::default()
            },
            DesktopItem {
                name: "Проекты".into(),
                kind: "folder".into(),
                x: lcol(1),
                y: lrow(3),
                tag_count: 3,
                tag_c1: c_red,
                tag_c2: c_blue,
                tag_c3: c_violet,
                ..Default::default()
            },
        ];
        ui.set_desktop_items(ModelRc::new(VecModel::from(large_items)));
        save_frame(&window, w, h, &out.join(format!("thumbnails-{theme_tag}.png")))?;
        written += 1;
    }

    Ok(written)
}

fn render_quick_settings_previews(out: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    std::fs::create_dir_all(out)?;
    favor_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let (platform, _clock) = Offscreen::new(window.clone());
    slint::platform::set_platform(Box::new(platform)).map_err(|e| format!("{e}"))?;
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

    let st = ui.global::<ShellState>();
    st.set_has_wifi(true);
    st.set_wifi_on(true);
    st.set_wifi_signal(3);
    st.set_wifi_ssid("Home-5G".into());
    st.set_wifi_networks(ModelRc::new(VecModel::from(vec![
        WifiNetItem {
            ssid: "Home-5G".into(),
            bars: 3,
            secured: true,
            saved: true,
            connected: true,
            connecting: false,
        },
        WifiNetItem {
            ssid: "Office-5G".into(),
            bars: 3,
            secured: true,
            saved: false,
            connected: false,
            connecting: false,
        },
        WifiNetItem {
            ssid: "Studio_Guest".into(),
            bars: 2,
            secured: true,
            saved: true,
            connected: false,
            connecting: false,
        },
        WifiNetItem {
            ssid: "CoffeeSpot Free".into(),
            bars: 1,
            secured: false,
            saved: false,
            connected: false,
            connecting: false,
        },
    ])));
    st.set_has_bt(true);
    st.set_bt_on(true);
    st.set_bt_device("Sony WH-1000XM5".into());
    st.set_bt_devices(ModelRc::new(VecModel::from(vec![
        BtDeviceItem {
            mac: "AA:BB:CC:11:22:33".into(),
            name: "Sony WH-1000XM5".into(),
            icon: "audio-headphones".into(),
            connected: true,
            battery: 85,
            busy: false,
        },
        BtDeviceItem {
            mac: "AA:BB:CC:44:55:66".into(),
            name: "MX Master 3S".into(),
            icon: "input-mouse".into(),
            connected: true,
            battery: -1,
            busy: false,
        },
        BtDeviceItem {
            mac: "AA:BB:CC:77:88:99".into(),
            name: "Keychron K2 Pro".into(),
            icon: "input-keyboard".into(),
            connected: false,
            battery: -1,
            busy: false,
        },
    ])));

    let mut written = 0usize;
    for dark in [true, false] {
        let theme = favor_shell::ShellTheme {
            dark,
            accent_rgb: favor_shell::accent_rgb(Accent::Ocean),
            animations: false,
            high_contrast: false,
            text: 100,
            elements: 100,
            touch: touch_preview(),
            finger: if touch_preview() { 255 } else { 0 },
            glass: 2,
        };
        let _ = favor_shell::apply_theme_to_global(&ui.global::<Theme>(), theme);
        ui.set_wallpaper(if dark { wp_dark.clone() } else { wp_light.clone() });
        ui.set_light_wallpaper(!dark);
        ui.set_overview_open(false);
        ui.set_lock_open(false);
        ui.set_power_open(false);
        ui.set_calendar_open(false);
        ui.set_menu_open(false);
        ui.set_switcher_open(false);
        ui.set_osd_open(false);
        ui.set_banner_open(false);
        ui.set_dock_preview_open(false);
        ui.set_screenshot_open(false);
        ui.set_control_open(true);

        let suffix = if dark { "dark" } else { "light" };

        // 1. Wi-Fi drawer expanded (with scanning indicator active)
        st.set_wifi_scanning(true);
        st.set_bt_scanning(false);
        ui.set_control_pending_wifi_ssid("".into());
        ui.set_control_wifi_password("".into());
        ui.set_control_expanded_drawer(1);
        save_frame(&window, w, h, &out.join(format!("qs-wifi-{suffix}.png")))?;
        written += 1;

        // 2. Wi-Fi drawer with inline password field expanded under "Office-5G"
        st.set_wifi_scanning(false);
        ui.set_control_pending_wifi_ssid("Office-5G".into());
        ui.set_control_wifi_password("secret123".into());
        ui.set_control_expanded_drawer(1);
        save_frame(&window, w, h, &out.join(format!("qs-wifi-password-{suffix}.png")))?;
        written += 1;

        // 3. Bluetooth drawer expanded (paired devices with type icons & battery)
        ui.set_control_pending_wifi_ssid("".into());
        ui.set_control_wifi_password("".into());
        ui.set_control_expanded_drawer(2);
        save_frame(&window, w, h, &out.join(format!("qs-bt-{suffix}.png")))?;
        written += 1;
    }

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
    if args.get(1).map(String::as_str) == Some("--pen-calibration") {
        let out = args.get(2).map(PathBuf::from).unwrap_or_else(default_screenshot_out_dir);
        render_pen_calibration(&out)?;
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
    if args.get(1).map(String::as_str) == Some("--desktop") {
        let out = args
            .get(2)
            .map(PathBuf::from)
            .unwrap_or_else(default_desktop_out_dir);
        render_desktop_previews(&out)?;
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some("--quick-settings") {
        let out = args
            .get(2)
            .map(PathBuf::from)
            .unwrap_or_else(default_screenshot_out_dir);
        render_quick_settings_previews(&out)?;
        return Ok(());
    }

    let out = PathBuf::from(args.get(1).cloned().unwrap_or_else(|| ".".into()));
    let wp_dark = args.get(2).cloned().unwrap_or_default();
    let wp_light = args.get(3).cloned().unwrap_or_else(|| wp_dark.clone());
    std::fs::create_dir_all(&out)?;
    favor_ui::apply_language("ru");

    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let (platform, _clock) = Offscreen::new(window.clone());
    slint::platform::set_platform(Box::new(platform)).map_err(|e| format!("{e}"))?;
    let ui = ShellPreview::new()?;
    populate_preview_ui(&ui);

    let lock_wp = wp_dark.replace("-dark.png", "-dark-lock.png");
    ui.set_lock_wallpaper(Image::load_from_path(Path::new(&lock_wp)).unwrap_or_default());
    ui.set_lock_avatar(
        Image::load_from_path(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/avatars/01.png"))
            .unwrap_or_default(),
    );

    let (w, h) = (1440u32, 900u32);
    window.set_size(slint::PhysicalSize::new(w, h));
    ui.show()?;

    let shots: [(&str, bool, bool, bool, bool, u8); 17] = [
        ("menu-compact-dark", true, false, false, false, 11),
        ("menu-compact-light", false, false, false, false, 11),
        ("desktop-dock-status-dark", true, false, false, false, 9),
        ("desktop-panel-status-light", false, false, false, false, 10),
        ("desktop-panel-dock-dark", true, false, false, false, 8),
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
        ui.set_overview_open(extra == 1 || extra == 2 || extra == 11);
        ui.set_overview_mode(if extra == 2 || extra == 11 { 1 } else { 0 });
        ui.set_menu_compact(extra == 11);
        ui.set_lock_open(extra == 3 || extra == 4);
        ui.set_lock_stage(if extra == 4 { 1.0 } else { 0.0 });
        ui.set_lock_wrong(extra == 4);
        ui.set_osd_open(extra == 5);
        ui.set_banner_open(extra == 5);
        ui.set_menu_open(extra == 6);
        ui.set_switcher_open(extra == 7);
        let panel = extra == 8 || extra == 10;
        ui.set_dock_full_span(if panel { w as f32 } else { 0.0 });
        ui.set_dock_panel(panel);
        ui.set_dock_status(extra == 9 || extra == 10);
        ui.set_dock_icon_size(if panel { favor_shell::dock::panel_icon(44) } else { 52.0 });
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
        assert_eq!(written, 26);
    }

    /// Generates full Desktop previews (dark + light: menus, rename, rubber-band, DnD, thumbnails) into `docs/desktop/`.
    #[test]
    #[ignore]
    fn generate_docs_desktop_previews() {
        let out = default_desktop_out_dir();
        let written = render_desktop_previews(&out).expect("render desktop previews");
        assert_eq!(written, 12);
    }

    /// Generates Quick Settings Wi-Fi / Bluetooth expandable drawer previews (dark + light).
    #[test]
    #[ignore]
    fn generate_quick_settings_drawer_previews() {
        let out = std::env::temp_dir().join("favor-qs-drawer-previews");
        let written = render_quick_settings_previews(&out).expect("render quick settings previews");
        assert_eq!(written, 6);
    }
}
