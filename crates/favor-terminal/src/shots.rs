//! Off-screen screenshot generator (`favor-terminal --screenshots <dir>`).
//!
//! Renders all key terminal states in both dark and light FavorOS themes using Slint's
//! `MinimalSoftwareWindow` and `SoftRenderer`:
//! empty prompt, `ls --color`, `htop`-style TUI with box-drawing, multiple tabs,
//! search overlay, settings modal, and a mid-flight cursor trail frame.

use crate::cursor::CursorAnimator;
use crate::font::FontEngine;
use crate::palette::Palette;
use crate::pty::GridSize;
use crate::render::{RenderOverlays, SoftRenderer, VIEWPORT_PAD_LOGICAL};
use crate::search::SearchState;
use crate::{TabItem, TerminalWindow, Theme};
use alacritty_terminal::event::VoidListener;
use alacritty_terminal::term::{Config as TermConfig, Term};
use alacritty_terminal::vte::ansi::{CursorShape, Processor};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::path::Path;
use std::rc::Rc;

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn snap(
    window: &MinimalSoftwareWindow,
    w: u32,
    h: u32,
    dark: bool,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    slint::platform::update_timers_and_animations();
    let mut buf = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
    window.request_redraw();
    window.draw_if_needed(|r| {
        r.render(&mut buf, w as usize);
    });
    // Composite over a subtle desktop backdrop so semi-transparent terminal alpha looks realistic.
    let backdrop: [u8; 3] = if dark { [16, 28, 52] } else { [220, 232, 248] };
    let mut img = image::RgbaImage::new(w, h);
    for (px, c) in img.pixels_mut().zip(buf.iter()) {
        let inv = 255u16.saturating_sub(c.alpha as u16);
        let r = (c.red as u16 + (backdrop[0] as u16 * inv + 127) / 255).min(255) as u8;
        let g = (c.green as u16 + (backdrop[1] as u16 * inv + 127) / 255).min(255) as u8;
        let b = (c.blue as u16 + (backdrop[2] as u16 * inv + 127) / 255).min(255) as u8;
        *px = image::Rgba([r, g, b, 255]);
    }
    img.save(path)?;
    Ok(())
}

fn build_term(cols: usize, lines: usize, stream: &[u8]) -> Term<VoidListener> {
    let cfg = TermConfig {
        scrolling_history: 2000,
        ..Default::default()
    };
    let mut term = Term::new(cfg, &GridSize { cols, lines }, VoidListener);
    let mut parser: Processor = Processor::new();
    parser.advance(&mut term, stream);
    term
}

fn tabs_model(items: &[(&str, bool, bool)]) -> ModelRc<TabItem> {
    let v: Vec<TabItem> = items
        .iter()
        .enumerate()
        .map(|(i, &(title, busy, active))| TabItem {
            id: i as i32,
            title: SharedString::from(title),
            busy,
            active,
        })
        .collect();
    ModelRc::new(VecModel::from(v))
}

#[allow(clippy::too_many_arguments)]
fn render_into_ui(
    ui: &TerminalWindow,
    term: &mut Term<VoidListener>,
    palette: &Palette,
    fonts: &mut FontEngine,
    soft: &mut SoftRenderer,
    vp_w: u32,
    vp_h: u32,
    cursor: &CursorAnimator,
    search: &SearchState,
) {
    soft.invalidate();
    let overlays = RenderOverlays {
        cursor: cursor.frame(),
        search,
        hovered_link: None,
        scroll_px_offset: 0.0,
        pad_px: VIEWPORT_PAD_LOGICAL as i32,
    };
    let img = soft.render(term, palette, fonts, vp_w, vp_h, &overlays);
    ui.set_terminal_image(img);
}

fn cursor_at_term(
    term: &Term<VoidListener>,
    fonts: &FontEngine,
    shape: CursorShape,
) -> CursorAnimator {
    let m = fonts.metrics();
    let pad = VIEWPORT_PAD_LOGICAL;
    let pt = term.grid().cursor.point;
    let col = pt.column.0;
    let row = pt.line.0.max(0) as usize;
    let mut cur = CursorAnimator::new();
    cur.set_target(
        col,
        row,
        pad + col as f32 * m.cell_w as f32,
        pad + row as f32 * m.cell_h as f32,
        m.cell_w as f32,
        m.cell_h as f32,
        shape,
        true,
    );
    cur
}

/// Renders all dark and light terminal screenshots into `dir`.
pub fn render_all(dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone())))
        .map_err(|e| format!("{e}"))?;

    let ui = TerminalWindow::new()?;
    favor_ui::apply_language("ru");
    ui.global::<Theme>().set_animations(false);
    ui.set_gpu_active(false);
    ui.set_standalone_frame(true);
    ui.set_bg_opacity(0.92);

    let (w, h) = favor_ui::shot_size(960, 620);
    let tab_bar_h = 38u32;
    let vp_w = w;
    let vp_h_single = h;
    let vp_h_tabs = h - tab_bar_h;
    window.set_size(slint::PhysicalSize::new(w, h));
    if std::env::var_os("FAVOR_TOUCH").is_some() {
        ui.global::<Theme>().set_touch(true);
        ui.global::<Theme>().set_finger(1.0);
    }
    ui.show()?;

    let mut fonts = FontEngine::new("JetBrains Mono", 14.0);
    let m = fonts.metrics();
    let pad = VIEWPORT_PAD_LOGICAL as u32;
    let cols = ((vp_w.saturating_sub(pad * 2)) / m.cell_w.max(1)).max(40) as usize;
    let lines_single = ((vp_h_single.saturating_sub(pad * 2)) / m.cell_h.max(1)).max(16) as usize;
    let lines_tabs = ((vp_h_tabs.saturating_sub(pad * 2)) / m.cell_h.max(1)).max(16) as usize;
    let mut soft = SoftRenderer::new();

    // Sample streams
    let empty_stream = concat!(
        "\x1b[38;2;56;189;248muser@FavorOS-PC\x1b[0m ",
        "\x1b[1;34m~/Projects/favor\x1b[0m ",
        "\x1b[32m(main)\x1b[0m\r\n",
        "\x1b[1;36m❯\x1b[0m "
    );

    let ls_stream = concat!(
        "\x1b[38;2;56;189;248muser@FavorOS-PC\x1b[0m \x1b[1;34m~/Projects/favor\x1b[0m\r\n",
        "\x1b[1;36m❯\x1b[0m ls --color -la\r\n",
        "\x1b[2mtotal 148\x1b[0m\r\n",
        "drwxr-xr-x  8 user user  4096 Dec  7 18:10 \x1b[1;34m.\x1b[0m\r\n",
        "drwxr-xr-x  4 user user  4096 Dec  7 16:00 \x1b[1;34m..\x1b[0m\r\n",
        "drwxr-xr-x 28 user user  4096 Dec  7 18:17 \x1b[1;34mcrates/\x1b[0m\r\n",
        "drwxr-xr-x  6 user user  4096 Dec  7 17:40 \x1b[1;34mconfig/\x1b[0m\r\n",
        "drwxr-xr-x  5 user user  4096 Dec  7 18:05 \x1b[1;34mДокументы/\x1b[0m\r\n",
        "-rw-r--r--  1 user user  1842 Dec  7 18:12 \x1b[0mCargo.toml\x1b[0m\r\n",
        "-rw-r--r--  1 user user 68420 Dec  7 18:12 \x1b[2mCargo.lock\x1b[0m\r\n",
        "-rwxr-xr-x  1 user user 19456 Dec  7 17:59 \x1b[1;32mbuild-image.sh*\x1b[0m\r\n",
        "lrwxrwxrwx  1 user user    18 Dec  7 12:00 \x1b[1;36mcurrent\x1b[0m -> \x1b[1;34mtarget/release\x1b[0m\r\n",
        "-rw-r--r--  1 user user  4096 Dec  7 18:15 \x1b[33mREADME.md\x1b[0m\r\n",
        "-rw-r--r--  1 user user  8192 Dec  7 18:16 \x1b[35mзаметки.txt\x1b[0m\r\n",
        "\r\n",
        "\x1b[38;2;56;189;248muser@FavorOS-PC\x1b[0m \x1b[1;34m~/Projects/favor\x1b[0m\r\n",
        "\x1b[1;36m❯\x1b[0m \x1b[32mcargo\x1b[0m test \x1b[2m--offline -p favor-terminal\x1b[0m"
    );

    // Build htop mockup with exact 94-column box alignment.
    let htop_row = |inner: &str| -> String {
        let mut vis = 0usize;
        let mut in_esc = false;
        for ch in inner.chars() {
            if in_esc {
                if ch == 'm' {
                    in_esc = false;
                }
            } else if ch == '\x1b' {
                in_esc = true;
            } else {
                vis += 1;
            }
        }
        let pad = 92usize.saturating_sub(vis);
        format!("\x1b[36m│\x1b[0m{inner}{}\x1b[0m\x1b[36m│\x1b[0m\r\n", " ".repeat(pad))
    };
    let mut htop_stream = String::new();
    htop_stream.push_str(&format!(
        "\x1b[1;36m╭─ FavorOS System Monitor (htop) {}╮\x1b[0m\r\n",
        "─".repeat(63)
    ));
    htop_stream.push_str(&htop_row("  CPU 1 [\x1b[32m████████████\x1b[33m███\x1b[0m            \x1b[1m41.2%\x1b[0m]   Mem [\x1b[32m██████████\x1b[34m████\x1b[0m         \x1b[1m3.8G/16.0G\x1b[0m]"));
    htop_stream.push_str(&htop_row("  CPU 2 [\x1b[32m████████\x1b[0m                   \x1b[1m24.8%\x1b[0m]   Swp [\x1b[35m██\x1b[0m                      \x1b[1m256M/4.0G\x1b[0m]"));
    htop_stream.push_str(&htop_row("  CPU 3 [\x1b[32m████████████████\x1b[31m████\x1b[0m       \x1b[1m68.5%\x1b[0m]   Tasks: \x1b[1m84\x1b[0m, \x1b[32m2 running\x1b[0m  Load: 0.92 0.78 0.61"));
    htop_stream.push_str(&htop_row("  CPU 4 [\x1b[32m██████\x1b[0m                     \x1b[1m19.0%\x1b[0m]   Uptime: \x1b[1;36m04:18:22\x1b[0m   GPU: \x1b[32m44°C\x1b[0m  Fan: 1850 RPM"));
    htop_stream.push_str(&format!("\x1b[36m├{}┤\x1b[0m\r\n", "─".repeat(92)));
    htop_stream.push_str(&htop_row("\x1b[7;1m  PID USER      PRI  NI   VIRT    RES  CPU%  MEM%   TIME+  COMMAND                          \x1b[0m"));
    htop_stream.push_str(&htop_row("  412 user       20   0  1.24G  142.0M 14.2   0.9  12:41.2 \x1b[1;36mwili-comp\x1b[0m --drm"));
    htop_stream.push_str(&htop_row("\x1b[48;2;30;58;95m 1842 user       20   0   420M   28.4M  3.4   0.2   0:14.8 \x1b[1mwili-terminal\x1b[0m\x1b[48;2;30;58;95m                    \x1b[0m"));
    htop_stream.push_str(&htop_row(" 1855 user       20   0    48M   11.2M  0.3   0.1   0:01.9 /usr/bin/fish"));
    htop_stream.push_str(&htop_row("  610 user       20   0   512M   44.1M  1.8   0.3   2:08.5 favor-files"));
    htop_stream.push_str(&htop_row("  208 root       20   0    92M   16.8M  0.5   0.1   0:42.0 pipewire"));
    htop_stream.push_str(&htop_row("  214 root       20   0    64M   12.0M  0.2   0.1   0:19.4 wireplumber"));
    htop_stream.push_str(&htop_row("  115 root       20   0    28M    5.4M  0.0   0.0   0:03.1 seatd"));
    htop_stream.push_str(&format!("\x1b[36m╰{}╯\x1b[0m\r\n", "─".repeat(92)));
    htop_stream.push_str("\x1b[7mF1\x1b[0mHelp  \x1b[7mF2\x1b[0mSetup  \x1b[7mF3\x1b[0mSearch  \x1b[7mF4\x1b[0mFilter  \x1b[7mF5\x1b[0mTree  \x1b[7mF6\x1b[0mSortBy  \x1b[7mF9\x1b[0mKill  \x1b[7mF10\x1b[0mQuit");

    let search_stream = concat!(
        "\x1b[32m   Compiling\x1b[0m favor-config v0.1.0\r\n",
        "\x1b[32m   Compiling\x1b[0m favor-ui v0.1.0\r\n",
        "\x1b[32m   Compiling\x1b[0m favor-terminal v0.1.0\r\n",
        "\x1b[33mwarning\x1b[0m: testing cursor spring animation timing\r\n",
        "\x1b[32m    Finished\x1b[0m test profile in 1.84s\r\n",
        "     Running unittests src/main.rs\r\n",
        "test cursor::tests::spring_is_monotonic ... \x1b[32mok\x1b[0m\r\n",
        "test cursor::tests::smooth_blink_pauses ... \x1b[32mok\x1b[0m\r\n",
        "test input::tests::encodes_russian_layout ... \x1b[32mok\x1b[0m\r\n",
        "test osc::tests::osc7_parses_bel_st ... \x1b[32mok\x1b[0m\r\n",
        "test boxdraw::tests::horizontal_and_vertical ... \x1b[32mok\x1b[0m\r\n",
        "\r\n",
        "test result: \x1b[1;32mok\x1b[0m. 14 passed; 0 failed; cursor tests verified\r\n",
        "\x1b[1;36m❯\x1b[0m "
    );

    let trail_stream = concat!(
        "\x1b[38;2;56;189;248muser@FavorOS-PC\x1b[0m \x1b[1;34m~/Projects/favor\x1b[0m \x1b[32m(main)\x1b[0m\r\n",
        "\x1b[1;36m❯\x1b[0m cargo test --offline -p favor-terminal\r\n",
        "\x1b[32m   Compiling\x1b[0m favor-terminal v0.1.0\r\n",
        "\x1b[32m    Finished\x1b[0m `test` profile [unoptimized + debuginfo] in 1.42s\r\n",
        "\r\n",
        "\x1b[38;2;56;189;248muser@FavorOS-PC\x1b[0m \x1b[1;34m~/Projects/favor\x1b[0m \x1b[32m(main)\x1b[0m\r\n",
        "\x1b[1;36m❯\x1b[0m echo \"Плавный курсор со шлейфом FavorOS!\""
    );

    for dark in [true, false] {
        let suffix = if dark { "dark" } else { "light" };
        ui.set_dark(dark);
        ui.set_accent_color(favor_ui::accent_color(favor_config::Accent::Ocean));
        let palette = Palette::from_theme(dark, favor_config::Accent::Ocean, 0.92);
        let empty_search = SearchState::default();

        // 1. Empty shell prompt (single tab -> clean GNOME Console view without tab bar)
        ui.set_tabs(tabs_model(&[("~/Projects/favor", false, true)]));
        ui.set_search_open(false);
        ui.set_settings_open(false);
        ui.set_menu_open(false);
        ui.set_confirm_close_open(false);
        let mut t_empty = build_term(cols, lines_single, empty_stream.as_bytes());
        let cur = cursor_at_term(&t_empty, &fonts, CursorShape::Block);
        render_into_ui(&ui, &mut t_empty, &palette, &mut fonts, &mut soft, vp_w, vp_h_single, &cur, &empty_search);
        snap(&window, w, h, dark, &dir.join(format!("terminal-empty-{suffix}.png")))?;

        // 2. ls --color output (single tab)
        ui.set_tabs(tabs_model(&[("~/Projects/favor", false, true)]));
        let mut t_ls = build_term(cols, lines_single, ls_stream.as_bytes());
        let cur_ls = cursor_at_term(&t_ls, &fonts, CursorShape::Block);
        render_into_ui(&ui, &mut t_ls, &palette, &mut fonts, &mut soft, vp_w, vp_h_single, &cur_ls, &empty_search);
        snap(&window, w, h, dark, &dir.join(format!("terminal-ls-{suffix}.png")))?;

        // 3. htop-like screen with box-drawing frames (single tab)
        ui.set_tabs(tabs_model(&[("htop", true, true)]));
        let mut t_htop = build_term(cols, lines_single, htop_stream.as_bytes());
        let mut cur_htop = cursor_at_term(&t_htop, &fonts, CursorShape::Hidden);
        cur_htop.set_target(0, 0, 0.0, 0.0, 1.0, 1.0, CursorShape::Hidden, false);
        render_into_ui(&ui, &mut t_htop, &palette, &mut fonts, &mut soft, vp_w, vp_h_single, &cur_htop, &empty_search);
        snap(&window, w, h, dark, &dir.join(format!("terminal-htop-{suffix}.png")))?;

        // 4. Multiple tabs (tab bar revealed when >= 2 tabs: title, busy process, folder)
        ui.set_tabs(tabs_model(&[
            ("~/Projects/favor", false, true),
            ("cargo build", true, false),
            ("htop", true, false),
            ("/etc/favor", false, false),
        ]));
        let mut t_ls_tabs = build_term(cols, lines_tabs, ls_stream.as_bytes());
        let cur_ls_tabs = cursor_at_term(&t_ls_tabs, &fonts, CursorShape::Block);
        render_into_ui(&ui, &mut t_ls_tabs, &palette, &mut fonts, &mut soft, vp_w, vp_h_tabs, &cur_ls_tabs, &empty_search);
        snap(&window, w, h, dark, &dir.join(format!("terminal-tabs-{suffix}.png")))?;

        // 5. Search bar open with highlighted matches (2 tabs -> tab bar visible)
        let mut t_search = build_term(cols, lines_tabs, search_stream.as_bytes());
        let mut search = SearchState {
            open: true,
            ..Default::default()
        };
        search.update(&t_search, "cursor");
        ui.set_tabs(tabs_model(&[("cargo test", false, true), ("~/Projects/favor", false, false)]));
        ui.set_search_open(true);
        ui.set_search_query("cursor".into());
        ui.set_search_status(format!("{} / {}", search.current + 1, search.matches.len()).into());
        let cur_search = cursor_at_term(&t_search, &fonts, CursorShape::Block);
        render_into_ui(&ui, &mut t_search, &palette, &mut fonts, &mut soft, vp_w, vp_h_tabs, &cur_search, &search);
        snap(&window, w, h, dark, &dir.join(format!("terminal-search-{suffix}.png")))?;
        ui.set_search_open(false);

        // 6. Settings modal (single tab)
        ui.set_tabs(tabs_model(&[("~/Projects/favor", false, true)]));
        ui.set_settings_open(true);
        ui.set_cfg_font_idx(0);
        ui.set_cfg_font_size(14.0);
        ui.set_cfg_cursor_shape(0);
        ui.set_cfg_cursor_anim(true);
        ui.set_cfg_cursor_blink(true);
        ui.set_cfg_opacity(0.92);
        ui.set_cfg_scrollback_idx(1);
        ui.set_cfg_windows_commands(true);
        render_into_ui(&ui, &mut t_ls, &palette, &mut fonts, &mut soft, vp_w, vp_h_single, &cur_ls, &empty_search);
        snap(&window, w, h, dark, &dir.join(format!("terminal-settings-{suffix}.png")))?;
        ui.set_settings_open(false);

        // 7. Scripts opened by a double click: the question, the result
        ui.set_script_name("install-tools.sh".into());
        ui.set_script_folder("/home/user/Downloads".into());
        ui.set_script_origin_kind(1);
        ui.set_script_origin_from("files.example.org".into());
        ui.set_script_lines("#!/bin/bash\nset -e\n\n# Tools for the project\nsudo apt install -y build-essential git\ngit clone https://example.org/tools.git ~/tools\ncd ~/tools\n./configure --prefix=\"$HOME/.local\"\nmake -j\"$(nproc)\"\nmake install".into());
        ui.set_script_more(true);
        ui.set_script_ask_open(true);
        let mut t_none = build_term(cols, lines_single, b"");
        let mut cur_none = cursor_at_term(&t_none, &fonts, CursorShape::Hidden);
        cur_none.set_target(0, 0, 0.0, 0.0, 1.0, 1.0, CursorShape::Hidden, false);
        render_into_ui(&ui, &mut t_none, &palette, &mut fonts, &mut soft, vp_w, vp_h_single, &cur_none, &empty_search);
        snap(&window, w, h, dark, &dir.join(format!("terminal-script-ask-{suffix}.png")))?;
        ui.set_script_ask_open(false);
        for (code, name) in [(0, "done"), (2, "failed")] {
            ui.set_script_code(code);
            ui.set_script_seconds("3.2".into());
            ui.set_script_ended(true);
            let bar = 54;
            let mut t = build_term(cols, lines_single - 2, search_stream.as_bytes());
            render_into_ui(&ui, &mut t, &palette, &mut fonts, &mut soft, vp_w, vp_h_single - bar, &cur_none, &empty_search);
            snap(&window, w, h, dark, &dir.join(format!("terminal-script-{name}-{suffix}.png")))?;
        }
        ui.set_script_ended(false);

        // 8. Mid-flight cursor trail frame (diagonal jump showing angled Neovide/kitty trail quad)
        ui.set_tabs(tabs_model(&[("~/Projects/favor", false, true)]));
        let mut t_trail = build_term(cols, lines_single, trail_stream.as_bytes());
        let pt = t_trail.grid().cursor.point;
        let row = pt.line.0.max(0) as usize;
        let end_col = pt.column.0;
        let start_col = end_col.saturating_sub(18);
        let start_row = row.saturating_sub(3);
        let mut cur_trail = CursorAnimator::new();
        cur_trail.set_target(
            start_col,
            start_row,
            VIEWPORT_PAD_LOGICAL + start_col as f32 * m.cell_w as f32,
            VIEWPORT_PAD_LOGICAL + start_row as f32 * m.cell_h as f32,
            m.cell_w as f32,
            m.cell_h as f32,
            CursorShape::Block,
            true,
        );
        cur_trail.set_target(
            end_col,
            row,
            VIEWPORT_PAD_LOGICAL + end_col as f32 * m.cell_w as f32,
            VIEWPORT_PAD_LOGICAL + row as f32 * m.cell_h as f32,
            m.cell_w as f32,
            m.cell_h as f32,
            CursorShape::Block,
            true,
        );
        // Step 38ms into flight where leading corners lead and trailing corners form the trail quad.
        cur_trail.tick(0.038);
        render_into_ui(&ui, &mut t_trail, &palette, &mut fonts, &mut soft, vp_w, vp_h_single, &cur_trail, &empty_search);
        snap(&window, w, h, dark, &dir.join(format!("terminal-cursor-trail-{suffix}.png")))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn generate_docs_screenshots() {
        let dir = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/terminal"));
        render_all(dir).expect("render screenshots into docs/terminal");
    }
}
