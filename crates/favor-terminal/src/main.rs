//! FavorOS Terminal (`favor-terminal`): GPU/software-rendered VT emulator with critically-damped
//! animated cursor & trail, tabs, scrollback search, OSC 7/8, xterm mouse, and FavorOS theme sync.

mod boxdraw;
mod config;
mod cursor;
mod font;
mod gl_renderer;
mod input;
mod osc;
mod palette;
mod pty;
mod render;
mod script;
mod search;
mod shots;

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::vte::ansi::CursorShape;
use config::{CursorShapeConfig, TerminalConfig, FONT_FAMILIES, MAX_FONT_SIZE, MIN_FONT_SIZE};
use cursor::CursorAnimator;
use font::FontEngine;
use gl_renderer::GlRenderer;
use input::{Modifiers, MouseAction, MouseButton};
use palette::Palette;
use pty::{TabEvent, TerminalTab};
use render::{HoveredLink, RenderOverlays, SoftRenderer, VIEWPORT_PAD_LOGICAL};
use search::SearchState;
use slint::{
    CloseRequestResponse, ComponentHandle, GraphicsAPI, Model, ModelRc, RenderingState,
    SharedString, Timer, TimerMode, VecModel,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

slint::include_modules!();

const SCROLLBACK_PRESETS: [usize; 3] = [2_000, 10_000, 50_000];
const MULTI_CLICK_MS: u128 = 420;
const SCROLLBAR_HIDE_MS: u64 = 1200;

/// Parsed CLI options for `favor-terminal`.
#[derive(Debug, Default)]
struct CliArgs {
    screenshots_dir: Option<PathBuf>,
    cwd: Option<PathBuf>,
    exec: Option<Vec<String>>,
    script: Option<PathBuf>,
}

fn parse_cli() -> CliArgs {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let mut cli = CliArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--screenshots" => {
                let dir = args.get(i + 1).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
                cli.screenshots_dir = Some(dir);
                i += 2;
            }
            "--cwd" => {
                if let Some(d) = args.get(i + 1) {
                    cli.cwd = Some(PathBuf::from(d));
                }
                i += 2;
            }
            "--script" => {
                cli.script = std::env::args_os().nth(i + 2).map(PathBuf::from);
                break;
            }
            "-e" => {
                let rest = args[i + 1..].to_vec();
                if !rest.is_empty() {
                    cli.exec = Some(rest);
                }
                break;
            }
            _ => {
                i += 1;
            }
        }
    }
    cli
}

fn scrollback_to_idx(lines: usize) -> i32 {
    if lines <= 4_000 {
        0
    } else if lines <= 25_000 {
        1
    } else {
        2
    }
}

fn font_to_idx(family: &str) -> i32 {
    FONT_FAMILIES
        .iter()
        .position(|f| f.eq_ignore_ascii_case(family))
        .unwrap_or(0) as i32
}

fn default_working_dir() -> PathBuf {
    pty::default_home_dir()
}

// ───────────────────────────── Clipboard ─────────────────────────────

fn clipboard_set(text: &str, primary: bool) {
    if let Ok(ctx) = slint::private_unstable_api::ensure_context() {
        let kind = if primary {
            slint::platform::Clipboard::SelectionClipboard
        } else {
            slint::platform::Clipboard::DefaultClipboard
        };
        ctx.platform().set_clipboard_text(text, kind);
    }
}

fn clipboard_get(primary: bool) -> Option<String> {
    let ctx = slint::private_unstable_api::ensure_context().ok()?;
    let kind = if primary {
        slint::platform::Clipboard::SelectionClipboard
    } else {
        slint::platform::Clipboard::DefaultClipboard
    };
    ctx.platform().clipboard_text(kind).filter(|s| !s.is_empty())
}

// ───────────────────────────── App State ─────────────────────────────

enum PendingClose {
    None,
    Tab(usize),
    Window,
}

struct AppState {
    cfg: TerminalConfig,
    sys_animations: bool,
    dark: bool,
    accent: favor_config::Accent,
    language: String,
    palette: Palette,
    fonts: FontEngine,
    soft: SoftRenderer,
    gl: Option<GlRenderer>,
    gpu_active: bool,
    scale: f32,
    vp_logical: (f32, f32),
    tabs: Vec<TerminalTab>,
    active: usize,
    next_tab_id: u64,
    ui_tx: Sender<(u64, TabEvent)>,
    ui_rx: Receiver<(u64, TabEvent)>,
    wakeup_pending: Arc<AtomicBool>,
    on_wakeup: Arc<dyn Fn() + Send + Sync>,
    cursor: CursorAnimator,
    search: SearchState,
    hovered_link: Option<(HoveredLink, String)>,
    // Mouse & selection state
    selecting: bool,
    pressed_mouse_btn: Option<MouseButton>,
    last_click: Option<(Instant, usize, usize, u8)>,
    // Tab drag reorder accumulator
    drag_accum_px: f32,
    // Visual bell flash intensity (1.0 -> 0.0)
    bell_flash: f32,
    last_frame_at: Instant,
    // Timers (stopped when idle for 0% CPU at rest)
    anim_timer: Timer,
    blink_timer: Timer,
    scrollbar_timer: Timer,
    settings_watch: favor_config::Watcher,
    pending_close: PendingClose,
    /// The script the question is about.
    ask: Option<Ask>,
    force_close: bool,
}

impl AppState {
    fn new(
        cfg: TerminalConfig,
        settings: &favor_config::Settings,
        favor_root: &std::path::Path,
        scale: f32,
        on_wakeup: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let palette = Palette::from_theme(settings.appearance.dark, settings.appearance.accent, cfg.opacity);
        let fonts = FontEngine::new(&cfg.font_family, cfg.font_size * scale.max(1.0));
        let (ui_tx, ui_rx) = mpsc::channel();
        let mut cursor = CursorAnimator::new();
        cursor.configure(cfg.cursor_animation && settings.appearance.animations, cfg.cursor_blink);

        Self {
            cfg,
            sys_animations: settings.appearance.animations,
            dark: settings.appearance.dark,
            accent: settings.appearance.accent,
            language: settings.locale.language.clone(),
            palette,
            fonts,
            soft: SoftRenderer::new(),
            gl: None,
            gpu_active: false,
            scale: scale.max(1.0),
            vp_logical: (960.0, 620.0),
            tabs: Vec::new(),
            active: 0,
            next_tab_id: 1,
            ui_tx,
            ui_rx,
            wakeup_pending: Arc::new(AtomicBool::new(false)),
            on_wakeup,
            cursor,
            search: SearchState::default(),
            hovered_link: None,
            selecting: false,
            pressed_mouse_btn: None,
            last_click: None,
            drag_accum_px: 0.0,
            bell_flash: 0.0,
            last_frame_at: Instant::now(),
            anim_timer: Timer::default(),
            blink_timer: Timer::default(),
            scrollbar_timer: Timer::default(),
            settings_watch: favor_config::Watcher::new(favor_root),
            pending_close: PendingClose::None,
            ask: None,
            force_close: false,
        }
    }

    fn effective_animations(&self) -> bool {
        self.cfg.cursor_animation && self.sys_animations
    }

    fn pad_px(&self) -> i32 {
        (VIEWPORT_PAD_LOGICAL * self.scale).round() as i32
    }

    fn vp_physical(&self) -> (u32, u32) {
        let w = (self.vp_logical.0 * self.scale).round().max(1.0) as u32;
        let h = (self.vp_logical.1 * self.scale).round().max(1.0) as u32;
        (w, h)
    }

    fn grid_size(&self) -> (usize, usize) {
        let (pw, ph) = self.vp_physical();
        let pad = (self.pad_px().max(0) as u32) * 2;
        let m = self.fonts.metrics();
        let cols = (pw.saturating_sub(pad) / m.cell_w.max(1)).max(2) as usize;
        let lines = (ph.saturating_sub(pad) / m.cell_h.max(1)).max(1) as usize;
        (cols, lines)
    }

    fn active_tab(&self) -> Option<&TerminalTab> {
        self.tabs.get(self.active)
    }

    fn active_tab_mut(&mut self) -> Option<&mut TerminalTab> {
        self.tabs.get_mut(self.active)
    }

    fn spawn_tab(&mut self, cwd: PathBuf, cmd: Option<Vec<String>>) -> std::io::Result<()> {
        let (cols, lines) = self.grid_size();
        let m = self.fonts.metrics();
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let tab = TerminalTab::spawn(
            id,
            cols,
            lines,
            m.cell_w as u16,
            m.cell_h as u16,
            self.cfg.scrollback,
            self.cfg.cursor_shape.to_vte(),
            self.cfg.windows_commands,
            cwd,
            cmd,
            self.ui_tx.clone(),
            self.wakeup_pending.clone(),
            self.on_wakeup.clone(),
        )?;
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        self.cursor.reset_snap();
        self.soft.invalidate();
        self.hovered_link = None;
        Ok(())
    }

    /// Runs a script in a tab of its own, in place of the tab `at` where it ran before.
    fn run_script(&mut self, path: PathBuf, at: Option<usize>) -> std::io::Result<()> {
        let cwd = path.parent().map(PathBuf::from).unwrap_or_else(default_working_dir);
        let me = std::env::current_exe()?.to_string_lossy().into_owned();
        self.spawn_tab(cwd, Some(vec![me, "--script-child".into(), path.to_string_lossy().into_owned()]))?;
        if let Some(tab) = self.tabs.last_mut() {
            tab.script = Some(pty::ScriptTab { path, started: Instant::now(), ended: None });
        }
        if let Some(i) = at.filter(|i| i + 1 < self.tabs.len()) {
            self.tabs.swap_remove(i);
            self.active = i;
        }
        Ok(())
    }

    /// Maps viewport-local logical coordinates `(lx, ly)` to `(col, row, Side)`.
    fn logical_to_cell(&self, lx: f32, ly: f32) -> (usize, usize, Side) {
        let px = lx * self.scale - self.pad_px() as f32;
        let py = ly * self.scale - self.pad_px() as f32;
        let m = self.fonts.metrics();
        let cw = m.cell_w.max(1) as f32;
        let ch = m.cell_h.max(1) as f32;
        let (cols, lines) = self.grid_size();
        let col_f = (px / cw).clamp(0.0, (cols - 1) as f32 + 0.99);
        let row_f = (py / ch).clamp(0.0, (lines - 1) as f32);
        let col = (col_f.floor() as usize).min(cols - 1);
        let row = (row_f.floor() as usize).min(lines - 1);
        let side = if col_f.fract() < 0.5 { Side::Left } else { Side::Right };
        (col, row, side)
    }

    fn resize_all_tabs(&mut self) {
        let (cols, lines) = self.grid_size();
        let m = self.fonts.metrics();
        for tab in &mut self.tabs {
            tab.resize(cols, lines, m.cell_w as u16, m.cell_h as u16);
        }
        self.cursor.reset_snap();
        self.soft.invalidate();
    }

    fn apply_font_change(&mut self) -> SettingsUiSnapshot {
        self.cfg.sanitize();
        let changed = self
            .fonts
            .configure(&self.cfg.font_family, self.cfg.font_size * self.scale);
        if changed {
            self.resize_all_tabs();
        }
        let _ = self.cfg.save();
        capture_settings_ui(self)
    }

    fn ensure_focused_on_input(&mut self) {
        if !self.cursor.is_focused() {
            self.cursor.set_focused(true);
            if let Some(tab) = self.active_tab() {
                tab.term.lock().is_focused = true;
            }
        }
    }

    fn update_cursor_target(&mut self) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let m = self.fonts.metrics();
        let pad = self.pad_px() as f32;
        let scroll_px = tab.scroll_px_offset;
        let (col, vp_row, wide, shape, visible) = {
            let term = tab.term.lock();
            let content = term.renderable_content();
            let display_offset = content.display_offset;
            let cursor = content.cursor;
            let show = term.mode().contains(TermMode::SHOW_CURSOR)
                && cursor.shape != CursorShape::Hidden;
            let vp_line = cursor.point.line.0 + display_offset as i32;
            let in_view = vp_line >= 0 && (vp_line as usize) < term.screen_lines();
            let wide = if in_view {
                term.grid()[cursor.point.line][cursor.point.column]
                    .flags
                    .contains(alacritty_terminal::term::cell::Flags::WIDE_CHAR)
            } else {
                false
            };
            (
                cursor.point.column.0,
                vp_line.max(0) as usize,
                wide,
                cursor.shape,
                show && in_view,
            )
        };
        let x = pad + col as f32 * m.cell_w as f32;
        let y = pad + vp_row as f32 * m.cell_h as f32 + scroll_px;
        let w = if wide { m.cell_w * 2 } else { m.cell_w } as f32;
        let h = m.cell_h as f32;
        self.cursor.set_target(col, vp_row, x, y, w, h, shape, visible);
    }
}

// ───────────────────────────── UI Snapshots & Rendering ─────────────────────────────
//
// Invariant: NEVER call `ui.set_*`, `ui.get_*`, `ui.invoke_*`, `ui.window().request_redraw()`,
// `ui.hide()`, or `clipboard_*` while holding a `RefCell` borrow on `AppState`. Every handler
// extracts a plain snapshot inside a tight borrow scope, drops the borrow, and then applies UI
// mutations so Slint `changed` handlers or synchronous re-entrancy can never panic.

struct TabsUiSnapshot {
    /// Exit code and time of the ended script in the active tab.
    script: Option<(i32, Duration)>,
    items: Vec<TabItem>,
    active: i32,
    win_title: SharedString,
}

fn capture_tabs_ui(st: &AppState, fallback: &str) -> TabsUiSnapshot {
    let items: Vec<TabItem> = st
        .tabs
        .iter()
        .enumerate()
        .map(|(i, tab)| TabItem {
            id: tab.id as i32,
            title: SharedString::from(tab.display_title(fallback)),
            busy: tab.has_foreground_process(),
            active: i == st.active,
        })
        .collect();
    let win_title = st
        .active_tab()
        .map(|t| t.display_title(fallback))
        .unwrap_or_else(|| fallback.to_string());
    let script = st.active_tab().and_then(|t| t.script.as_ref()).and_then(|s| s.ended);
    TabsUiSnapshot {
        script,
        items,
        active: st.active as i32,
        win_title: SharedString::from(win_title),
    }
}

fn apply_tabs_ui(ui: &TerminalWindow, snap: TabsUiSnapshot) {
    ui.set_tabs(ModelRc::new(VecModel::from(snap.items)));
    ui.set_active_tab(snap.active);
    if !ui.get_script_ask_open() {
        ui.set_window_title(snap.win_title);
    }
    if let Some((code, time)) = snap.script {
        ui.set_script_code(code);
        ui.set_script_minutes((time.as_secs() / 60) as i32);
        ui.set_script_seconds(match time.as_secs() {
            0..=9 => format!("{:.1}", time.as_secs_f32()),
            s => (s % 60).to_string(),
        }.into());
    }
    ui.set_script_ended(snap.script.is_some());
}

struct ScrollbarUiSnapshot {
    has_history: bool,
    ratio: f32,
    thumb: f32,
}

fn capture_scrollbar_ui(st: &AppState) -> ScrollbarUiSnapshot {
    let Some(tab) = st.active_tab() else {
        return ScrollbarUiSnapshot {
            has_history: false,
            ratio: 1.0,
            thumb: 1.0,
        };
    };
    let (history, screen, offset) = {
        let term = tab.term.lock();
        let g = term.grid();
        (g.history_size(), g.screen_lines(), g.display_offset())
    };
    if history == 0 {
        ScrollbarUiSnapshot {
            has_history: false,
            ratio: 1.0,
            thumb: 1.0,
        }
    } else {
        let total = (history + screen) as f32;
        ScrollbarUiSnapshot {
            has_history: true,
            thumb: (screen as f32 / total).clamp(0.05, 1.0),
            // offset = 0 at bottom (ratio = 1.0), offset = history at top (ratio = 0.0).
            ratio: 1.0 - (offset as f32 / history as f32).clamp(0.0, 1.0),
        }
    }
}

fn apply_scrollbar_ui(ui: &TerminalWindow, snap: ScrollbarUiSnapshot) {
    ui.set_scroll_has_history(snap.has_history);
    if snap.has_history {
        ui.set_scroll_thumb(snap.thumb);
        ui.set_scroll_ratio(snap.ratio);
    } else {
        ui.set_scroll_ratio(1.0);
        ui.set_scroll_thumb(1.0);
    }
}

struct SettingsUiSnapshot {
    bg_opacity: f32,
    font_idx: i32,
    font_size: f32,
    cursor_shape: i32,
    cursor_anim: bool,
    cursor_blink: bool,
    scrollback_idx: i32,
    windows_commands: bool,
}

fn capture_settings_ui(st: &AppState) -> SettingsUiSnapshot {
    SettingsUiSnapshot {
        bg_opacity: st.cfg.opacity,
        font_idx: font_to_idx(&st.cfg.font_family),
        font_size: st.cfg.font_size,
        cursor_shape: st.cfg.cursor_shape.to_index(),
        cursor_anim: st.cfg.cursor_animation,
        cursor_blink: st.cfg.cursor_blink,
        scrollback_idx: scrollback_to_idx(st.cfg.scrollback),
        windows_commands: st.cfg.windows_commands,
    }
}

fn apply_settings_ui(ui: &TerminalWindow, snap: SettingsUiSnapshot) {
    ui.set_bg_opacity(snap.bg_opacity);
    ui.set_cfg_font_idx(snap.font_idx);
    ui.set_cfg_font_size(snap.font_size);
    ui.set_cfg_cursor_shape(snap.cursor_shape);
    ui.set_cfg_cursor_anim(snap.cursor_anim);
    ui.set_cfg_cursor_blink(snap.cursor_blink);
    ui.set_cfg_opacity(snap.bg_opacity);
    ui.set_cfg_scrollback_idx(snap.scrollback_idx);
    ui.set_cfg_windows_commands(snap.windows_commands);
}

enum SearchStatusSnapshot {
    Empty,
    NoMatches,
    Match(usize, usize),
}

fn capture_search_status(st: &AppState) -> SearchStatusSnapshot {
    if st.search.query.is_empty() {
        SearchStatusSnapshot::Empty
    } else if st.search.matches.is_empty() {
        SearchStatusSnapshot::NoMatches
    } else {
        SearchStatusSnapshot::Match(st.search.current + 1, st.search.matches.len())
    }
}

fn apply_search_status(ui: &TerminalWindow, snap: SearchStatusSnapshot) {
    match snap {
        SearchStatusSnapshot::Empty => ui.set_search_status("".into()),
        SearchStatusSnapshot::NoMatches => {
            ui.set_search_status(ui.global::<Tr>().get_no_matches());
        }
        SearchStatusSnapshot::Match(cur, total) => {
            ui.set_search_status(format!("{cur} / {total}").into());
        }
    }
}

fn flash_scrollbar(ui: &TerminalWindow, state: &Rc<RefCell<AppState>>) {
    let weak = ui.as_weak();
    {
        let st = state.borrow();
        st.scrollbar_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(SCROLLBAR_HIDE_MS),
            move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_scroll_visible(false);
                }
            },
        );
    }
    ui.set_scroll_visible(true);
}

fn schedule_animation_timers(ui: &TerminalWindow, state: &Rc<RefCell<AppState>>) {
    let (need_anim, blink_ms) = {
        let st = state.borrow();
        let anim = st.cursor.needs_animation_frame() || st.bell_flash > 0.005;
        let blink = if anim { None } else { st.cursor.next_blink_wakeup_ms() };
        (anim, blink)
    };

    if need_anim {
        let st_ref = state.clone();
        let weak = ui.as_weak();
        let mut st = state.borrow_mut();
        st.blink_timer.stop();
        if !st.anim_timer.running() {
            st.last_frame_at = Instant::now();
            st.anim_timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
                let Some(ui) = weak.upgrade() else { return };
                tick_animation(&ui, &st_ref);
            });
        }
    } else {
        let mut st = state.borrow_mut();
        st.anim_timer.stop();
        if let Some(ms) = blink_ms {
            st.last_frame_at = Instant::now();
            let st_ref = state.clone();
            let weak = ui.as_weak();
            st.blink_timer
                .start(TimerMode::SingleShot, Duration::from_millis(ms), move || {
                    let Some(ui) = weak.upgrade() else { return };
                    tick_animation(&ui, &st_ref);
                });
        } else {
            st.blink_timer.stop();
        }
    }
}

fn tick_animation(ui: &TerminalWindow, state: &Rc<RefCell<AppState>>) {
    let (changed, bell_update) = {
        let mut st = state.borrow_mut();
        let now = Instant::now();
        // Allow up to 2s so single-shot idle blink wakeups advance in one shot;
        // spring physics internally clamps its own `dt` to 0.05s.
        let dt = now
            .saturating_duration_since(st.last_frame_at)
            .as_secs_f32()
            .clamp(0.001, 2.0);
        st.last_frame_at = now;
        let mut dirty = st.cursor.tick(dt);
        let mut bell_out = None;
        if st.bell_flash > 0.0 {
            st.bell_flash = if st.sys_animations {
                (st.bell_flash - dt / 0.18).max(0.0)
            } else {
                0.0
            };
            bell_out = Some(st.bell_flash);
            dirty = true;
        }
        (dirty, bell_out)
    };
    if let Some(v) = bell_update {
        ui.set_bell_flash(v);
    }
    if changed {
        render_active_frame(ui, state);
    }
    schedule_animation_timers(ui, state);
}

fn render_active_frame(ui: &TerminalWindow, state: &Rc<RefCell<AppState>>) {
    let (sb, has_sel, link_hovered, gpu_active, img, caret) = {
        let mut st = state.borrow_mut();
        st.update_cursor_target();
        let sb = capture_scrollbar_ui(&st);
        let has_sel = st
            .active_tab()
            .is_some_and(|t| t.term.lock().selection.is_some());
        let link_hovered = st.hovered_link.is_some();
        let gpu_active = st.gpu_active;

        let img = if gpu_active {
            None
        } else {
            let (pw, ph) = st.vp_physical();
            let pad = st.pad_px();
            let cursor_frame = st.cursor.frame();
            let hovered = st.hovered_link.as_ref().map(|(h, _)| *h);
            // Software Wayland surface (softbuffer XRGB8888) has no alpha channel, so keep
            // the terminal surface opaque over `Theme.window-bg` to avoid darkening against black.
            let mut palette = st.palette.clone();
            palette.bg_alpha = 255;
            let active_info = st
                .tabs
                .get(st.active)
                .map(|tab| (tab.scroll_px_offset, tab.term.clone()));
            active_info.map(|(scroll_px, term_arc)| {
                let mut term = term_arc.lock();
                let AppState { soft, fonts, search, .. } = &mut *st;
                let overlays = RenderOverlays {
                    cursor: cursor_frame,
                    search,
                    hovered_link: hovered,
                    scroll_px_offset: scroll_px,
                    pad_px: pad,
                };
                soft.render(&mut term, &palette, fonts, pw, ph, &overlays)
            })
        };
        (sb, has_sel, link_hovered, gpu_active, img, st.cursor.frame().target_rect)
    };
    if ui.get_term_focused() {
        let scale = ui.window().scale_factor().max(0.1);
        let [x, y, w, h] = caret.map(|v| (v / scale).round());
        favor_ui::terminal_field(ui.window(), [ui.get_term_x() + x, ui.get_term_y() + y, w, h]);
    }

    apply_scrollbar_ui(ui, sb);
    ui.set_has_selection(has_sel);
    ui.set_link_hovered(link_hovered);
    if gpu_active {
        ui.window().request_redraw();
    } else if let Some(img) = img {
        ui.set_terminal_image(img);
    }
}

fn process_pty_events(ui: &TerminalWindow, state: &Rc<RefCell<AppState>>) {
    let fallback: String = ui.global::<Tr>().get_terminal().into();
    let mut need_render = false;
    let mut tabs_dirty = false;
    let mut exited_ids = Vec::new();
    let mut script_ended = false;
    let mut should_quit = false;
    let mut bell_flash_set: Option<f32> = None;
    let mut clipboard_stores: Vec<String> = Vec::new();
    let mut search_snap: Option<SearchStatusSnapshot> = None;
    let mut tabs_snap: Option<TabsUiSnapshot> = None;

    {
        let mut st = state.borrow_mut();
        st.wakeup_pending.store(false, Ordering::Release);

        let events: Vec<(u64, TabEvent)> = st.ui_rx.try_iter().collect();
        for (tab_id, ev) in events {
            let Some(idx) = st.tabs.iter().position(|t| t.id == tab_id) else {
                continue;
            };
            match ev {
                TabEvent::Title(title) => {
                    st.tabs[idx].title = Some(title);
                    tabs_dirty = true;
                }
                TabEvent::ResetTitle => {
                    st.tabs[idx].title = None;
                    tabs_dirty = true;
                }
                TabEvent::Cwd(cwd) => {
                    st.tabs[idx].cwd = cwd;
                    tabs_dirty = true;
                }
                TabEvent::Bell => {
                    if idx == st.active {
                        st.bell_flash = 1.0;
                        bell_flash_set = Some(1.0);
                        need_render = true;
                    }
                }
                TabEvent::ClipboardStore(text) => {
                    clipboard_stores.push(text);
                }
                TabEvent::ColorRequest { index, formatter } => {
                    let rgb = {
                        let term = st.tabs[idx].term.lock();
                        st.palette.query_rgb(index, term.colors())
                    };
                    let reply = formatter(rgb);
                    st.tabs[idx].write(reply.into_bytes());
                }
                TabEvent::Exited(code) => {
                    st.tabs[idx].exited = true;
                    // The output of a script stays, with what came of it below.
                    match &mut st.tabs[idx].script {
                        Some(s) => {
                            s.ended = Some((code.unwrap_or(1), s.started.elapsed()));
                            script_ended = true;
                            tabs_dirty = true;
                        }
                        None => exited_ids.push(tab_id),
                    }
                }
            }
        }

        // Remove exited tabs; if the last tab exited, quit cleanly.
        for id in exited_ids {
            if let Some(pos) = st.tabs.iter().position(|t| t.id == id) {
                st.tabs.remove(pos);
                tabs_dirty = true;
                need_render = true;
                if st.tabs.is_empty() {
                    st.force_close = true;
                    should_quit = true;
                } else if st.active >= st.tabs.len() {
                    st.active = st.tabs.len() - 1;
                    st.cursor.reset_snap();
                    st.soft.invalidate();
                } else if pos == st.active {
                    st.cursor.reset_snap();
                    st.soft.invalidate();
                }
            }
        }

        // Any wakeup from active tab triggers a repaint.
        if !st.tabs.is_empty() {
            need_render = true;
            if st.search.open && !st.search.query.is_empty() {
                let q = st.search.query.clone();
                let term_arc = st.tabs[st.active].term.clone();
                st.search.update(&term_arc.lock(), &q);
                search_snap = Some(capture_search_status(&st));
            }
        }

        if tabs_dirty && !should_quit {
            tabs_snap = Some(capture_tabs_ui(&st, &fallback));
        }
    }

    for text in clipboard_stores {
        clipboard_set(&text, false);
    }
    if let Some(v) = bell_flash_set {
        ui.set_bell_flash(v);
    }
    if let Some(snap) = search_snap {
        apply_search_status(ui, snap);
    }
    if let Some(snap) = tabs_snap {
        apply_tabs_ui(ui, snap);
    }
    if script_ended && ui.get_confirm_close_open() {
        // Nothing runs any more, nothing to ask about.
        ui.invoke_confirm_close_cancel();
    }

    if should_quit {
        let _ = ui.hide();
        let _ = slint::quit_event_loop();
        return;
    }

    if need_render {
        render_active_frame(ui, state);
        schedule_animation_timers(ui, state);
    }
}

fn scroll_to_search_match(st: &mut AppState, m: search::SearchMatch) {
    let Some(tab) = st.active_tab_mut() else {
        return;
    };
    tab.scroll_px_offset = 0.0;
    let mut term = tab.term.lock();
    let lines = term.screen_lines() as i32;
    let history = term.grid().history_size() as i32;
    let target_offset = (-(m.start.line.0) + lines / 2).clamp(0, history) as usize;
    let cur_offset = term.grid().display_offset();
    let delta = target_offset as i32 - cur_offset as i32;
    if delta != 0 {
        term.scroll_display(Scroll::Delta(delta));
    }
}

fn detect_link_at_cell(st: &AppState, row: usize, col: usize) -> Option<(HoveredLink, String)> {
    let tab = st.active_tab()?;
    let term = tab.term.lock();
    let offset = term.grid().display_offset() as i32;
    let line = Line(row as i32 - offset);
    let cols = term.columns();
    if col >= cols {
        return None;
    }
    let grid_row = &term.grid()[line];
    // 1. Explicit OSC 8 hyperlink attached to the cell.
    if let Some(hl) = grid_row[Column(col)].hyperlink() {
        let id = hl.id().to_string();
        let uri = hl.uri().to_string();
        let mut s = col;
        while s > 0 && grid_row[Column(s - 1)].hyperlink().is_some_and(|h| h.id() == id) {
            s -= 1;
        }
        let mut e = col;
        while e + 1 < cols && grid_row[Column(e + 1)].hyperlink().is_some_and(|h| h.id() == id) {
            e += 1;
        }
        return Some((HoveredLink { row, start_col: s, end_col: e }, uri));
    }
    // 2. Plain URL in row text.
    let chars: Vec<char> = (0..cols).map(|c| grid_row[Column(c)].c).collect();
    let (s, e, url) = osc::detect_url_at(&chars, col)?;
    Some((HoveredLink { row, start_col: s, end_col: e }, url))
}

fn open_external_url(url: &str) {
    let _ = std::process::Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn copy_selection(state: &Rc<RefCell<AppState>>) {
    let text = {
        let st = state.borrow();
        st.active_tab()
            .and_then(|tab| tab.term.lock().selection_to_string())
            .filter(|t| !t.is_empty())
    };
    if let Some(t) = text {
        clipboard_set(&t, false);
        clipboard_set(&t, true);
    }
}

fn paste_clipboard(state: &Rc<RefCell<AppState>>, primary: bool) {
    let text = clipboard_get(primary).or_else(|| if primary { clipboard_get(false) } else { None });
    let Some(text) = text else { return };
    let mut st = state.borrow_mut();
    st.ensure_focused_on_input();
    let Some(tab) = st.active_tab_mut() else { return };
    let mode = {
        let mut t = tab.term.lock();
        if t.grid().display_offset() != 0 {
            t.scroll_display(Scroll::Bottom);
        }
        *t.mode()
    };
    tab.scroll_px_offset = 0.0;
    tab.write(input::encode_paste(&text, mode));
    st.cursor.notify_typing();
}

fn request_close_tab(ui: &TerminalWindow, state: &Rc<RefCell<AppState>>, idx: usize) {
    let needs_confirm = {
        let st = state.borrow();
        st.tabs.get(idx).is_some_and(TerminalTab::has_foreground_process)
    };
    if needs_confirm {
        ui.set_confirm_close_script(state.borrow().tabs.get(idx).is_some_and(|t| t.script.is_some()));
        state.borrow_mut().pending_close = PendingClose::Tab(idx);
        ui.set_confirm_close_open(true);
        return;
    }
    close_tab_now(ui, state, idx);
}

struct Ask {
    path: PathBuf,
    since: Instant,
    /// Contents that were shown.
    hash: Option<String>,
}

/// An answer sooner than this was meant for the window before.
const ASK_SETTLE: Duration = Duration::from_millis(600);

/// Shows the question about a script, or runs it at once when there is nothing to ask.
fn open_script(ui: &TerminalWindow, state: &Rc<RefCell<AppState>>, path: PathBuf) -> std::io::Result<()> {
    use favor_fileops::scripts::{self, Origin};
    let origin = scripts::origin(&path);
    if origin == Origin::Own || scripts::is_allowed(&path) {
        return state.borrow_mut().run_script(path, None);
    }
    let (kind, from) = match origin {
        Origin::Internet(s) => (1, s),
        Origin::Archive(s) => (2, s),
        Origin::Device => (3, String::new()),
        Origin::Medium(s) => (4, s),
        Origin::Network(s) => (5, s),
        Origin::Own | Origin::Unknown => (0, String::new()),
    };
    let hash = scripts::hash(&path).ok();
    let (lines, more) = scripts::preview(&path, 14);
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    ui.set_script_name(name.as_str().into());
    ui.set_script_folder(path.parent().unwrap_or(Path::new("/")).to_string_lossy().as_ref().into());
    ui.set_script_origin_kind(kind);
    ui.set_script_origin_from(from.into());
    ui.set_script_lines(lines.into());
    ui.set_script_more(more);
    // The list of allowed scripts is the person's, root does not write there.
    // SAFETY: geteuid is always safe.
    ui.set_script_admin(unsafe { libc::geteuid() } == 0);
    ui.set_window_title(name.into());
    ui.set_script_ask_open(true);
    state.borrow_mut().ask = Some(Ask { path, since: Instant::now(), hash });
    Ok(())
}

fn script_action(ui: &TerminalWindow, state: &Rc<RefCell<AppState>>, what: i32) {
    use favor_fileops::scripts;
    if what == 1 && state.borrow().ask.as_ref().is_some_and(|a| a.since.elapsed() < ASK_SETTLE) {
        return;
    }
    let asked = state.borrow_mut().ask.take();
    ui.set_script_ask_open(false);
    let quit = || {
        let _ = ui.hide();
        let _ = slint::quit_event_loop();
    };
    if let Some(Ask { path, hash, .. }) = asked {
        match what {
            1 => {
                if hash != scripts::hash(&path).ok() {
                    // Changed while the question was open: what was read is not what would run.
                    if let Err(e) = open_script(ui, state, path) {
                        eprintln!("favor-terminal: {e}");
                        quit();
                    }
                    return;
                }
                if ui.get_script_remember() && !ui.get_script_admin() {
                    if let Err(e) = scripts::allow(&path) {
                        eprintln!("favor-terminal: scripts-allowed: {e}");
                    }
                }
                if let Err(e) = state.borrow_mut().run_script(path, None) {
                    eprintln!("favor-terminal: {e}");
                    return quit();
                }
                refresh_tabs(ui, state);
            }
            2 => {
                if let Err(e) = scripts::edit(&path) {
                    eprintln!("favor-terminal: {}: {e}", path.display());
                }
                quit();
            }
            _ => quit(),
        }
        return;
    }
    let (at, path) = {
        let st = state.borrow();
        let Some(path) = st.active_tab().and_then(|t| t.script.as_ref()).map(|s| s.path.clone()) else { return };
        (st.active, path)
    };
    match what {
        2 => {
            if let Err(e) = scripts::edit(&path) {
                eprintln!("favor-terminal: {}: {e}", path.display());
            }
        }
        3 => {
            if let Err(e) = state.borrow_mut().run_script(path, Some(at)) {
                eprintln!("favor-terminal: {e}");
            }
            refresh_tabs(ui, state);
        }
        _ => close_tab_now(ui, state, at),
    }
}

fn refresh_tabs(ui: &TerminalWindow, state: &Rc<RefCell<AppState>>) {
    let fallback: String = ui.global::<Tr>().get_terminal().into();
    let snap = capture_tabs_ui(&state.borrow(), &fallback);
    apply_tabs_ui(ui, snap);
    render_active_frame(ui, state);
    schedule_animation_timers(ui, state);
    ui.invoke_focus_terminal();
}

fn close_tab_now(ui: &TerminalWindow, state: &Rc<RefCell<AppState>>, idx: usize) {
    let fallback: String = ui.global::<Tr>().get_terminal().into();
    let (quit, tabs_snap) = {
        let mut st = state.borrow_mut();
        if idx < st.tabs.len() {
            st.tabs.remove(idx);
        }
        if st.tabs.is_empty() {
            st.force_close = true;
            (true, None)
        } else {
            if st.active >= st.tabs.len() {
                st.active = st.tabs.len() - 1;
            }
            st.cursor.reset_snap();
            st.soft.invalidate();
            st.hovered_link = None;
            (false, Some(capture_tabs_ui(&st, &fallback)))
        }
    };
    if quit {
        let _ = ui.hide();
        let _ = slint::quit_event_loop();
    } else {
        if let Some(snap) = tabs_snap {
            apply_tabs_ui(ui, snap);
        }
        render_active_frame(ui, state);
        schedule_animation_timers(ui, state);
    }
}

// ───────────────────────────── Callbacks Wiring ─────────────────────────────

fn wire_callbacks(ui: &TerminalWindow, state: Rc<RefCell<AppState>>) {
    // OpenGL rendering notifier (GPU path when FemtoVG is active; software path otherwise).
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        let res = ui.window().set_rendering_notifier(move |rstate, api| {
            let Some(ui) = weak.upgrade() else { return };
            match rstate {
                RenderingState::RenderingSetup => {
                    let mut enabled_gpu = false;
                    if let GraphicsAPI::NativeOpenGL { get_proc_address } = api {
                        if let Ok(mut st) = st_ref.try_borrow_mut() {
                            if let Some(gl) = GlRenderer::new(*get_proc_address) {
                                st.gl = Some(gl);
                                st.gpu_active = true;
                                enabled_gpu = true;
                            }
                        }
                    }
                    if enabled_gpu {
                        ui.set_gpu_active(true);
                    }
                }
                RenderingState::BeforeRendering => {
                    // Read all UI properties before borrowing AppState.
                    let scale = ui.window().scale_factor().max(1.0);
                    let win_sz = ui.window().size();
                    let maximized = ui.window().is_maximized();
                    let vp_x = ui.get_vp_x() * scale;
                    let vp_y = ui.get_vp_y() * scale;
                    let vp_w = ui.get_vp_w() * scale;
                    let vp_h = ui.get_vp_h() * scale;
                    let bottom_radius_px = if maximized { 0.0 } else { 12.0 * scale };

                    let Ok(mut st) = st_ref.try_borrow_mut() else { return };
                    let pad = st.pad_px();
                    let cursor_frame = st.cursor.frame();
                    let hovered = st.hovered_link.as_ref().map(|(h, _)| *h);
                    let palette = st.palette.clone();
                    let Some(tab) = st.tabs.get(st.active) else { return };
                    let scroll_px = tab.scroll_px_offset;
                    let term_arc = tab.term.clone();
                    let term = term_arc.lock();
                    let AppState { gl, fonts, search, .. } = &mut *st;
                    let overlays = RenderOverlays {
                        cursor: cursor_frame,
                        search,
                        hovered_link: hovered,
                        scroll_px_offset: scroll_px,
                        pad_px: pad,
                    };
                    if let Some(gl) = gl.as_mut() {
                        gl.render(
                            &term,
                            &palette,
                            fonts,
                            win_sz.width,
                            win_sz.height,
                            vp_x,
                            vp_y,
                            vp_w,
                            vp_h,
                            bottom_radius_px,
                            &overlays,
                        );
                    }
                }
                RenderingState::RenderingTeardown => {
                    if let Ok(mut st) = st_ref.try_borrow_mut() {
                        if let Some(mut gl) = st.gl.take() {
                            gl.teardown();
                        }
                        st.gpu_active = false;
                    }
                }
                _ => {}
            }
        });
        if res.is_err() {
            state.borrow_mut().gpu_active = false;
            ui.set_gpu_active(false);
        }
    }

    // Window close guard when any tab has a running foreground process.
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.window().on_close_requested(move || {
            let show_confirm = {
                let mut st = st_ref.borrow_mut();
                if st.force_close || !st.tabs.iter().any(TerminalTab::has_foreground_process) {
                    false
                } else {
                    st.pending_close = PendingClose::Window;
                    true
                }
            };
            if show_confirm {
                if let Some(ui) = weak.upgrade() {
                    let only_scripts = st_ref.borrow().tabs.iter().filter(|t| t.has_foreground_process()).all(|t| t.script.is_some());
                    ui.set_confirm_close_script(only_scripts);
                    ui.set_confirm_close_open(true);
                }
                CloseRequestResponse::KeepWindowShown
            } else {
                CloseRequestResponse::HideWindow
            }
        });
    }

    // Question before a script and the strip after it
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_script_action(move |what| {
            let Some(ui) = weak.upgrade() else { return };
            script_action(&ui, &st_ref, what);
        });
    }

    // Close confirmation dialog actions
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_confirm_close_cancel(move || {
            let Some(ui) = weak.upgrade() else { return };
            st_ref.borrow_mut().pending_close = PendingClose::None;
            ui.set_confirm_close_open(false);
            ui.invoke_focus_terminal();
        });
    }
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_confirm_close_accept(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_confirm_close_open(false);
            let action = std::mem::replace(&mut st_ref.borrow_mut().pending_close, PendingClose::None);
            match action {
                PendingClose::Tab(idx) => close_tab_now(&ui, &st_ref, idx),
                PendingClose::Window => {
                    st_ref.borrow_mut().force_close = true;
                    let _ = ui.hide();
                    let _ = slint::quit_event_loop();
                }
                PendingClose::None => {}
            }
        });
    }

    // Viewport resize
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_viewport_resized(move |lw, lh| {
            let Some(ui) = weak.upgrade() else { return };
            if lw <= 1.0 || lh <= 1.0 {
                return;
            }
            let scale = ui.window().scale_factor().max(1.0);
            let changed = {
                let mut st = st_ref.borrow_mut();
                let scale_changed = (st.scale - scale).abs() > 0.01;
                let size_changed =
                    (st.vp_logical.0 - lw).abs() > 0.5 || (st.vp_logical.1 - lh).abs() > 0.5;
                if !scale_changed && !size_changed {
                    false
                } else {
                    st.scale = scale;
                    st.vp_logical = (lw, lh);
                    if scale_changed {
                        let fam = st.cfg.font_family.clone();
                        let px = st.cfg.font_size * st.scale;
                        st.fonts.configure(&fam, px);
                    }
                    st.resize_all_tabs();
                    true
                }
            };
            if changed {
                render_active_frame(&ui, &st_ref);
                schedule_animation_timers(&ui, &st_ref);
            }
        });
    }

    // Focus gain/loss (hollow block cursor + DEC 1004 focus reporting)
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_focus_changed(move |focused| {
            let Some(ui) = weak.upgrade() else { return };
            if !focused {
                favor_ui::terminal_left();
            }
            {
                let mut st = st_ref.borrow_mut();
                st.cursor.set_focused(focused);
                if let Some(tab) = st.active_tab() {
                    let mode = {
                        let mut term = tab.term.lock();
                        term.is_focused = focused;
                        *term.mode()
                    };
                    if let Some(seq) = input::encode_focus(focused, mode) {
                        tab.write(seq.to_vec());
                    }
                }
            }
            render_active_frame(&ui, &st_ref);
            schedule_animation_timers(&ui, &st_ref);
        });
    }

    // Keyboard input & shortcuts
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        let win = ui.as_weak();
        ui.on_toggle_fullscreen(move || {
            if let Some(ui) = win.upgrade() {
                ui.window().set_fullscreen(!ui.window().is_fullscreen());
            }
        });
        ui.on_key_input(move |text, shift, ctrl, alt, meta| {
            let Some(ui) = weak.upgrade() else { return };
            let text_s = text.as_str();
            let latin = input::shortcut_key_latin(text_s);

            // Ctrl+Shift shortcuts (English + Russian layout)
            if ctrl && shift && !alt && !meta {
                match latin {
                    Some('t') => {
                        ui.invoke_tab_new();
                        return;
                    }
                    Some('w') => {
                        let idx = st_ref.borrow().active;
                        request_close_tab(&ui, &st_ref, idx);
                        return;
                    }
                    Some('c') => {
                        copy_selection(&st_ref);
                        return;
                    }
                    Some('v') => {
                        paste_clipboard(&st_ref, false);
                        render_active_frame(&ui, &st_ref);
                        schedule_animation_timers(&ui, &st_ref);
                        return;
                    }
                    Some('f') => {
                        ui.invoke_action_find_open();
                        return;
                    }
                    _ => {}
                }
            }

            // Tab switching: Ctrl+Tab / Ctrl+Shift+Tab / Ctrl+PgUp / Ctrl+PgDn
            if ctrl && !alt && !meta {
                let switch_delta: Option<isize> = match text_s {
                    "\u{0009}" => Some(if shift { -1 } else { 1 }),
                    "\u{0019}" => Some(-1),
                    "\u{F72C}" => Some(-1), // PageUp
                    "\u{F72D}" => Some(1),  // PageDown
                    _ => None,
                };
                if let Some(delta) = switch_delta {
                    let next = {
                        let st = st_ref.borrow();
                        let n = st.tabs.len() as isize;
                        if n > 1 {
                            Some(((st.active as isize + delta).rem_euclid(n)) as usize)
                        } else {
                            None
                        }
                    };
                    if let Some(idx) = next {
                        ui.invoke_tab_activate(idx as i32);
                    }
                    return;
                }
            }

            // Font size zoom: Ctrl+= / Ctrl++ / Ctrl+- / Ctrl+0
            if ctrl && !alt && !meta {
                let zoom = match text_s {
                    "=" | "+" => Some(1.0f32),
                    "-" | "_" => Some(-1.0f32),
                    "0" => Some(0.0f32),
                    _ => None,
                };
                if let Some(delta) = zoom {
                    let settings_snap = {
                        let mut st = st_ref.borrow_mut();
                        if delta == 0.0 {
                            st.cfg.font_size = config::DEFAULT_FONT_SIZE;
                        } else {
                            st.cfg.font_size = (st.cfg.font_size + delta).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
                        }
                        st.apply_font_change()
                    };
                    apply_settings_ui(&ui, settings_snap);
                    render_active_frame(&ui, &st_ref);
                    return;
                }
            }

            // Scrollback navigation: Shift+PageUp / Shift+PageDown
            if shift && !ctrl && !alt && !meta && (text_s == "\u{F72C}" || text_s == "\u{F72D}") {
                {
                    let mut st = st_ref.borrow_mut();
                    if let Some(tab) = st.active_tab_mut() {
                        tab.scroll_px_offset = 0.0;
                        let scroll = if text_s == "\u{F72C}" {
                            Scroll::PageUp
                        } else {
                            Scroll::PageDown
                        };
                        tab.term.lock().scroll_display(scroll);
                    }
                }
                flash_scrollbar(&ui, &st_ref);
                render_active_frame(&ui, &st_ref);
                return;
            }

            // Under the output of an ended script: Enter or Esc closes, R runs it again.
            if st_ref.borrow().active_tab().is_some_and(|t| t.script.as_ref().is_some_and(|s| s.ended.is_some())) {
                if !ctrl && !alt && !meta {
                    match (text_s, latin) {
                        ("\n" | "\r" | "\u{1b}", _) => ui.invoke_script_action(0),
                        (_, Some('r')) => ui.invoke_script_action(3),
                        _ => {}
                    }
                }
                return;
            }

            // Forward encoded key sequence to active PTY.
            let mods = Modifiers { shift, ctrl, alt, meta };
            let sent = {
                let mut st = st_ref.borrow_mut();
                st.ensure_focused_on_input();
                let Some(tab) = st.active_tab_mut() else { return };
                let mode = *tab.term.lock().mode();
                if let Some(bytes) = input::encode_key(text_s, mods, mode) {
                    {
                        let mut t = tab.term.lock();
                        if t.grid().display_offset() != 0 {
                            t.scroll_display(Scroll::Bottom);
                        }
                        t.selection = None;
                    }
                    tab.scroll_px_offset = 0.0;
                    tab.write(bytes);
                    st.cursor.notify_typing();
                    true
                } else {
                    false
                }
            };
            if sent {
                render_active_frame(&ui, &st_ref);
                schedule_animation_timers(&ui, &st_ref);
            }
        });
    }

    // Mouse down / up / move / wheel / leave
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_mouse_down(move |btn, lx, ly, shift, ctrl, alt| {
            let Some(ui) = weak.upgrade() else { return };
            let mbtn = match btn {
                0 => MouseButton::Left,
                1 => MouseButton::Middle,
                _ => MouseButton::Right,
            };
            let mods = Modifiers { shift, ctrl, alt, meta: false };

            // Ctrl+LeftClick on a hyperlink opens it via xdg-open.
            if mbtn == MouseButton::Left && ctrl && !shift {
                let url = {
                    let st = st_ref.borrow();
                    let (col, row, _) = st.logical_to_cell(lx, ly);
                    detect_link_at_cell(&st, row, col).map(|(_, u)| u)
                };
                if let Some(u) = url {
                    open_external_url(&u);
                    return;
                }
            }

            // Forward to program if xterm mouse mode is enabled and Shift isn't held to override.
            let forwarded = {
                let mut st = st_ref.borrow_mut();
                let (col, row, _) = st.logical_to_cell(lx, ly);
                let mode = st
                    .active_tab()
                    .map(|t| *t.term.lock().mode())
                    .unwrap_or_default();
                if !shift && mode.intersects(TermMode::MOUSE_MODE) {
                    if let Some(seq) = input::encode_mouse(mbtn, MouseAction::Press, col, row, mods, mode) {
                        if let Some(tab) = st.active_tab() {
                            tab.write(seq);
                        }
                        st.pressed_mouse_btn = Some(mbtn);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if forwarded {
                return;
            }

            match mbtn {
                MouseButton::Right => {
                    ui.set_menu_x(lx + ui.get_vp_x());
                    ui.set_menu_y(ly + ui.get_vp_y());
                    ui.set_menu_open(true);
                }
                MouseButton::Middle => {
                    paste_clipboard(&st_ref, true);
                    render_active_frame(&ui, &st_ref);
                    schedule_animation_timers(&ui, &st_ref);
                }
                MouseButton::Left => {
                    {
                        let mut st = st_ref.borrow_mut();
                        st.ensure_focused_on_input();
                        let (col, row, side) = st.logical_to_cell(lx, ly);
                        let now = Instant::now();
                        let clicks = match st.last_click {
                            Some((at, lc, lr, count))
                                if now.duration_since(at).as_millis() <= MULTI_CLICK_MS
                                    && lc == col
                                    && lr == row =>
                            {
                                (count % 3) + 1
                            }
                            _ => 1,
                        };
                        st.last_click = Some((now, col, row, clicks));
                        st.selecting = true;
                        if let Some(tab) = st.active_tab() {
                            let mut term = tab.term.lock();
                            let offset = term.grid().display_offset() as i32;
                            let pt = Point::new(Line(row as i32 - offset), Column(col));
                            let sel_type = if clicks == 3 {
                                SelectionType::Lines
                            } else if clicks == 2 {
                                SelectionType::Semantic
                            } else if alt {
                                SelectionType::Block
                            } else {
                                SelectionType::Simple
                            };
                            term.selection = Some(Selection::new(sel_type, pt, side));
                        }
                    }
                    render_active_frame(&ui, &st_ref);
                    schedule_animation_timers(&ui, &st_ref);
                }
                _ => {}
            }
        });
    }

    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_mouse_up(move |btn, lx, ly, shift, ctrl, alt| {
            let Some(ui) = weak.upgrade() else { return };
            let mbtn = match btn {
                0 => MouseButton::Left,
                1 => MouseButton::Middle,
                _ => MouseButton::Right,
            };
            let mods = Modifiers { shift, ctrl, alt, meta: false };
            let mut copy_primary = false;
            {
                let mut st = st_ref.borrow_mut();
                if st.pressed_mouse_btn == Some(mbtn) {
                    let (col, row, _) = st.logical_to_cell(lx, ly);
                    if let Some(tab) = st.active_tab() {
                        let mode = *tab.term.lock().mode();
                        if let Some(seq) =
                            input::encode_mouse(mbtn, MouseAction::Release, col, row, mods, mode)
                        {
                            tab.write(seq);
                        }
                    }
                    st.pressed_mouse_btn = None;
                }
                if mbtn == MouseButton::Left && st.selecting {
                    st.selecting = false;
                    copy_primary = true;
                }
            }
            if copy_primary {
                // Populate Wayland primary selection for middle-click paste (outside AppState borrow).
                let primary_text = {
                    let st = st_ref.borrow();
                    st.active_tab()
                        .and_then(|tab| tab.term.lock().selection_to_string())
                        .filter(|s| !s.is_empty())
                };
                if let Some(sel_text) = primary_text {
                    clipboard_set(&sel_text, true);
                }
                render_active_frame(&ui, &st_ref);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_mouse_move(move |lx, ly, shift, ctrl, alt| {
            let Some(ui) = weak.upgrade() else { return };
            let mut need_render = false;
            {
                let mut st = st_ref.borrow_mut();
                let (col, row, side) = st.logical_to_cell(lx, ly);

                // Link hover highlight when Ctrl is held.
                let next_link = if ctrl && !st.selecting {
                    detect_link_at_cell(&st, row, col)
                } else {
                    None
                };
                if next_link != st.hovered_link {
                    st.hovered_link = next_link;
                    need_render = true;
                }

                // Program mouse motion/drag reporting.
                if let Some(tab) = st.active_tab() {
                    let mode = *tab.term.lock().mode();
                    if !shift && mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                        let mbtn = st.pressed_mouse_btn.unwrap_or(MouseButton::None);
                        let mods = Modifiers { shift, ctrl, alt, meta: false };
                        if let Some(seq) =
                            input::encode_mouse(mbtn, MouseAction::Move, col, row, mods, mode)
                        {
                            tab.write(seq);
                            return;
                        }
                    }
                }

                // Update active drag selection.
                if st.selecting {
                    if let Some(tab) = st.active_tab() {
                        let mut term = tab.term.lock();
                        let offset = term.grid().display_offset() as i32;
                        let pt = Point::new(Line(row as i32 - offset), Column(col));
                        if let Some(sel) = term.selection.as_mut() {
                            sel.update(pt, side);
                            need_render = true;
                        }
                    }
                }
            }
            if need_render {
                render_active_frame(&ui, &st_ref);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_mouse_leave(move || {
            let Some(ui) = weak.upgrade() else { return };
            let had_link = st_ref.borrow_mut().hovered_link.take().is_some();
            if had_link {
                render_active_frame(&ui, &st_ref);
            }
        });
    }

    // Smooth wheel/touchpad scroll + Ctrl+wheel font zoom
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_mouse_wheel(move |_dx, dy, shift, ctrl, alt| {
            let Some(ui) = weak.upgrade() else { return };
            if dy.abs() < 0.01 {
                return;
            }
            if ctrl {
                let settings_snap = {
                    let mut st = st_ref.borrow_mut();
                    let step = if dy > 0.0 { 1.0 } else { -1.0 };
                    st.cfg.font_size = (st.cfg.font_size + step).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
                    st.apply_font_change()
                };
                apply_settings_ui(&ui, settings_snap);
                render_active_frame(&ui, &st_ref);
                return;
            }

            let scrolled = {
                let mut st = st_ref.borrow_mut();
                let cell_h = st.fonts.metrics().cell_h.max(1) as f32;
                let scale = st.scale;
                let Some(tab) = st.active_tab_mut() else { return };
                let mode = *tab.term.lock().mode();

                // Program mouse wheel reporting (1000/1006).
                if !shift && mode.intersects(TermMode::MOUSE_MODE) {
                    let btn = if dy > 0.0 {
                        MouseButton::WheelUp
                    } else {
                        MouseButton::WheelDown
                    };
                    let mods = Modifiers { shift, ctrl, alt, meta: false };
                    if let Some(seq) = input::encode_mouse(btn, MouseAction::Press, 0, 0, mods, mode) {
                        tab.write(seq);
                    }
                    false
                } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
                    // Alternate scroll (less/man/vim in alt screen without mouse tracking).
                    let steps = ((dy.abs() * scale) / cell_h).round().clamp(1.0, 5.0) as usize;
                    let key = if dy > 0.0 {
                        if mode.contains(TermMode::APP_CURSOR) { b"\x1bOA" } else { b"\x1b[A" }
                    } else if mode.contains(TermMode::APP_CURSOR) {
                        b"\x1bOB"
                    } else {
                        b"\x1b[B"
                    };
                    let mut out = Vec::with_capacity(steps * 3);
                    for _ in 0..steps {
                        out.extend_from_slice(key);
                    }
                    tab.write(out);
                    false
                } else {
                    // Smooth pixel-accurate scrollback scrolling (touchpad + discrete mouse wheel).
                    tab.scroll_px_offset += dy * scale;
                    let whole_lines = (tab.scroll_px_offset / cell_h).trunc() as i32;
                    if whole_lines != 0 {
                        tab.scroll_px_offset -= whole_lines as f32 * cell_h;
                        let mut term = tab.term.lock();
                        term.scroll_display(Scroll::Delta(whole_lines));
                        let offset = term.grid().display_offset();
                        let hist = term.grid().history_size();
                        if offset == 0 && tab.scroll_px_offset < 0.0 {
                            tab.scroll_px_offset = 0.0;
                        }
                        if offset >= hist && tab.scroll_px_offset > 0.0 {
                            tab.scroll_px_offset = 0.0;
                        }
                    } else {
                        let term = tab.term.lock();
                        let offset = term.grid().display_offset();
                        let hist = term.grid().history_size();
                        if (offset == 0 && tab.scroll_px_offset < 0.0)
                            || (offset >= hist && tab.scroll_px_offset > 0.0)
                        {
                            tab.scroll_px_offset = 0.0;
                        }
                    }
                    true
                }
            };
            if scrolled {
                flash_scrollbar(&ui, &st_ref);
                render_active_frame(&ui, &st_ref);
            }
        });
    }

    // Scrollbar drag
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_scroll_to_ratio(move |ratio| {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut st = st_ref.borrow_mut();
                if let Some(tab) = st.active_tab_mut() {
                    tab.scroll_px_offset = 0.0;
                    let mut term = tab.term.lock();
                    let hist = term.grid().history_size();
                    if hist > 0 {
                        let target = ((1.0 - ratio.clamp(0.0, 1.0)) * hist as f32).round() as i32;
                        let cur = term.grid().display_offset() as i32;
                        if target != cur {
                            term.scroll_display(Scroll::Delta(target - cur));
                        }
                    }
                }
            }
            flash_scrollbar(&ui, &st_ref);
            render_active_frame(&ui, &st_ref);
        });
    }

    // Tab management callbacks
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_tab_activate(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            let fallback: String = ui.global::<Tr>().get_terminal().into();
            let tabs_snap = {
                let mut st = st_ref.borrow_mut();
                let idx = idx as usize;
                if idx < st.tabs.len() && idx != st.active {
                    st.active = idx;
                    st.cursor.reset_snap();
                    st.soft.invalidate();
                    st.hovered_link = None;
                    Some(capture_tabs_ui(&st, &fallback))
                } else {
                    None
                }
            };
            if let Some(snap) = tabs_snap {
                apply_tabs_ui(&ui, snap);
            }
            render_active_frame(&ui, &st_ref);
            schedule_animation_timers(&ui, &st_ref);
        });
    }

    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_tab_new(move || {
            let Some(ui) = weak.upgrade() else { return };
            let fallback: String = ui.global::<Tr>().get_terminal().into();
            let tabs_snap = {
                let mut st = st_ref.borrow_mut();
                let cwd = st
                    .active_tab()
                    .map(|t| t.cwd.clone())
                    .filter(|p| p.is_dir())
                    .unwrap_or_else(default_working_dir);
                if st.spawn_tab(cwd, None).is_ok() {
                    Some(capture_tabs_ui(&st, &fallback))
                } else {
                    None
                }
            };
            if let Some(snap) = tabs_snap {
                apply_tabs_ui(&ui, snap);
            }
            render_active_frame(&ui, &st_ref);
            schedule_animation_timers(&ui, &st_ref);
        });
    }

    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_tab_close(move |idx| {
            let Some(ui) = weak.upgrade() else { return };
            request_close_tab(&ui, &st_ref, idx as usize);
        });
    }

    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_tab_drag_delta(move |idx, dx| {
            let Some(ui) = weak.upgrade() else { return };
            let fallback: String = ui.global::<Tr>().get_terminal().into();
            let tabs_snap = {
                let mut st = st_ref.borrow_mut();
                let idx = idx as usize;
                if idx >= st.tabs.len() || st.tabs.len() < 2 {
                    None
                } else {
                    let threshold = 64.0f32;
                    let delta = dx - st.drag_accum_px;
                    if delta > threshold && idx + 1 < st.tabs.len() {
                        st.tabs.swap(idx, idx + 1);
                        if st.active == idx {
                            st.active = idx + 1;
                        } else if st.active == idx + 1 {
                            st.active = idx;
                        }
                        st.drag_accum_px = dx;
                        Some(capture_tabs_ui(&st, &fallback))
                    } else if delta < -threshold && idx > 0 {
                        st.tabs.swap(idx, idx - 1);
                        if st.active == idx {
                            st.active = idx - 1;
                        } else if st.active == idx - 1 {
                            st.active = idx;
                        }
                        st.drag_accum_px = dx;
                        Some(capture_tabs_ui(&st, &fallback))
                    } else {
                        None
                    }
                }
            };
            if let Some(snap) = tabs_snap {
                apply_tabs_ui(&ui, snap);
            }
        });
    }

    {
        let st_ref = state.clone();
        ui.on_tab_drag_end(move || {
            st_ref.borrow_mut().drag_accum_px = 0.0;
        });
    }

    // Context menu & search actions
    {
        let st_ref = state.clone();
        ui.on_action_copy(move || copy_selection(&st_ref));
    }
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_action_paste(move || {
            let Some(ui) = weak.upgrade() else { return };
            paste_clipboard(&st_ref, false);
            render_active_frame(&ui, &st_ref);
            schedule_animation_timers(&ui, &st_ref);
        });
    }
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_action_select_all(move || {
            let Some(ui) = weak.upgrade() else { return };
            {
                let st = st_ref.borrow();
                if let Some(tab) = st.active_tab() {
                    let mut term = tab.term.lock();
                    let top = Line(-(term.grid().history_size() as i32));
                    let bot = Line(term.screen_lines() as i32 - 1);
                    let last_col = Column(term.columns().saturating_sub(1));
                    let mut sel = Selection::new(SelectionType::Simple, Point::new(top, Column(0)), Side::Left);
                    sel.update(Point::new(bot, last_col), Side::Right);
                    term.selection = Some(sel);
                }
            }
            render_active_frame(&ui, &st_ref);
        });
    }
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_action_clear(move || {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut st = st_ref.borrow_mut();
                if let Some(tab) = st.active_tab_mut() {
                    tab.scroll_px_offset = 0.0;
                    {
                        let mut term = tab.term.lock();
                        term.scroll_display(Scroll::Bottom);
                        term.selection = None;
                    }
                    // Send Form Feed (Ctrl+L) to redraw prompt cleanly after clearing.
                    tab.write(vec![0x0c]);
                }
                st.cursor.reset_snap();
                st.soft.invalidate();
            }
            render_active_frame(&ui, &st_ref);
        });
    }
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_action_find_open(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_search_open(true);
            let q: String = ui.get_search_query().into();
            let status_snap = {
                let mut st = st_ref.borrow_mut();
                st.search.open = true;
                if !q.is_empty() {
                    if let Some(tab) = st.tabs.get(st.active) {
                        let term_arc = tab.term.clone();
                        st.search.update(&term_arc.lock(), &q);
                    }
                }
                capture_search_status(&st)
            };
            apply_search_status(&ui, status_snap);
            ui.invoke_focus_search();
            render_active_frame(&ui, &st_ref);
        });
    }
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_action_find_close(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_search_open(false);
            st_ref.borrow_mut().search.open = false;
            render_active_frame(&ui, &st_ref);
        });
    }
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_search_changed(move |q| {
            let Some(ui) = weak.upgrade() else { return };
            let status_snap = {
                let mut st = st_ref.borrow_mut();
                st.search.open = true;
                if let Some(tab) = st.tabs.get(st.active) {
                    let term_arc = tab.term.clone();
                    st.search.update(&term_arc.lock(), q.as_str());
                }
                if let Some(m) = st.search.active() {
                    scroll_to_search_match(&mut st, m);
                }
                capture_search_status(&st)
            };
            apply_search_status(&ui, status_snap);
            render_active_frame(&ui, &st_ref);
        });
    }
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_search_next(move || {
            let Some(ui) = weak.upgrade() else { return };
            let status_snap = {
                let mut st = st_ref.borrow_mut();
                if let Some(m) = st.search.next() {
                    scroll_to_search_match(&mut st, m);
                }
                capture_search_status(&st)
            };
            apply_search_status(&ui, status_snap);
            render_active_frame(&ui, &st_ref);
        });
    }
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_search_prev(move || {
            let Some(ui) = weak.upgrade() else { return };
            let status_snap = {
                let mut st = st_ref.borrow_mut();
                if let Some(m) = st.search.prev() {
                    scroll_to_search_match(&mut st, m);
                }
                capture_search_status(&st)
            };
            apply_search_status(&ui, status_snap);
            render_active_frame(&ui, &st_ref);
        });
    }

    // Settings dialog changes
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        ui.on_config_changed(move || {
            let Some(ui) = weak.upgrade() else { return };
            // Read all UI properties before borrowing AppState.
            let fidx = (ui.get_cfg_font_idx() as usize).min(FONT_FAMILIES.len() - 1);
            let font_size = ui.get_cfg_font_size();
            let cursor_shape = CursorShapeConfig::from_index(ui.get_cfg_cursor_shape());
            let cursor_animation = ui.get_cfg_cursor_anim();
            let cursor_blink = ui.get_cfg_cursor_blink();
            let opacity = ui.get_cfg_opacity();
            let sidx = (ui.get_cfg_scrollback_idx() as usize).min(SCROLLBACK_PRESETS.len() - 1);

            let windows_commands = ui.get_cfg_windows_commands();

            let settings_snap = {
                let mut st = st_ref.borrow_mut();
                st.cfg.font_family = FONT_FAMILIES[fidx].to_string();
                st.cfg.font_size = font_size;
                st.cfg.cursor_shape = cursor_shape;
                st.cfg.cursor_animation = cursor_animation;
                st.cfg.cursor_blink = cursor_blink;
                st.cfg.opacity = opacity;
                st.cfg.scrollback = SCROLLBACK_PRESETS[sidx];
                st.cfg.windows_commands = windows_commands;
                st.cfg.sanitize();

                st.palette = Palette::from_theme(st.dark, st.accent, st.cfg.opacity);
                let eff_anim = st.effective_animations();
                let blink = st.cfg.cursor_blink;
                st.cursor.configure(eff_anim, blink);
                let shape = st.cfg.cursor_shape.to_vte();
                let scrollback = st.cfg.scrollback;
                for tab in &st.tabs {
                    tab.apply_term_config(scrollback, shape);
                }
                st.soft.invalidate();
                st.apply_font_change()
            };
            apply_settings_ui(&ui, settings_snap);
            render_active_frame(&ui, &st_ref);
            schedule_animation_timers(&ui, &st_ref);
        });
    }
}

// ───────────────────────────── Main ─────────────────────────────

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut raw = std::env::args_os().skip(1);
    if raw.next().is_some_and(|a| a == "--script-child") {
        std::process::exit(raw.next().map_or(2, |p| script::child(Path::new(&p))));
    }
    let cli = parse_cli();
    if let Some(dir) = cli.screenshots_dir {
        return shots::render_all(&dir);
    }

    favor_ui::prefer_software_renderer();
    let favor_root = favor_config::favor_root();
    let settings = favor_config::Settings::load(&favor_root);
    let term_cfg = TerminalConfig::load();

    let ui = TerminalWindow::new()?;
    favor_ui::init_app("favor-terminal", &settings.locale.language);
    ui.set_dark(settings.appearance.dark);
    favor_ui::apply_accessibility!(ui.global::<Theme>(), &settings);
    favor_ui::follow_settings!(ui, Theme);
    ui.set_accent_color(favor_ui::accent_color(settings.appearance.accent));
    ui.set_animations(settings.appearance.animations);

    let ui_weak_wake = ui.as_weak();
    let state_slot: Rc<RefCell<Option<Rc<RefCell<AppState>>>>> = Rc::new(RefCell::new(None));
    let state_slot_wake = state_slot.clone();

    let on_wakeup: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let weak = ui_weak_wake.clone();
        let _ = slint::invoke_from_event_loop(move || {
            // Wakeup triggers the UI-thread PTY event drain via thread-local hook below.
            if let Some(ui) = weak.upgrade() {
                drain_from_thread_local(&ui);
            }
        });
    });

    let scale = ui.window().scale_factor().max(1.0);
    let state = Rc::new(RefCell::new(AppState::new(
        term_cfg,
        &settings,
        &favor_root,
        scale,
        on_wakeup,
    )));
    *state_slot_wake.borrow_mut() = Some(state.clone());
    set_thread_local_state(state.clone());

    let initial_settings = capture_settings_ui(&state.borrow());
    apply_settings_ui(&ui, initial_settings);
    wire_callbacks(&ui, state.clone());

    let initial_cwd = cli
        .cwd
        .filter(|p| p.is_dir())
        .unwrap_or_else(default_working_dir);
    match cli.script.map(|p| std::path::absolute(&p).unwrap_or(p)) {
        Some(p) if favor_fileops::scripts::kind(&p).is_some() => open_script(&ui, &state, p),
        _ => state.borrow_mut().spawn_tab(initial_cwd, cli.exec),
    }
    .map_err(|e| format!("Failed to start terminal shell: {e}"))?;
    let fallback: String = ui.global::<Tr>().get_terminal().into();
    let initial_tabs = capture_tabs_ui(&state.borrow(), &fallback);
    apply_tabs_ui(&ui, initial_tabs);
    render_active_frame(&ui, &state);
    schedule_animation_timers(&ui, &state);
    ui.invoke_focus_terminal();

    // Lightweight 1 Hz watcher for live FavorOS Settings changes (theme/accent/animations/lang)
    // and tab busy-dot updates; uses negligible CPU and never triggers redraws unless changed.
    let watcher_timer = Timer::default();
    {
        let weak = ui.as_weak();
        let st_ref = state.clone();
        let root_copy = favor_root.clone();
        watcher_timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            let Some(ui) = weak.upgrade() else { return };
            // Read UI state before borrowing AppState.
            let fallback: String = ui.global::<Tr>().get_terminal().into();
            let ui_tabs = ui.get_tabs();
            let ui_busy: Vec<bool> = (0..ui_tabs.row_count())
                .filter_map(|i| ui_tabs.row_data(i).map(|t| t.busy))
                .collect();

            let mut need_render = false;
            let mut lang_update: Option<String> = None;
            let mut theme_update: Option<(bool, favor_config::Accent, bool)> = None;
            let mut tabs_snap: Option<TabsUiSnapshot> = None;

            {
                let mut st = st_ref.borrow_mut();
                if st.settings_watch.changed() {
                    let s = favor_config::Settings::load(&root_copy);
                    st.dark = s.appearance.dark;
                    st.accent = s.appearance.accent;
                    st.sys_animations = s.appearance.animations;
                    if st.language != s.locale.language {
                        st.language = s.locale.language.clone();
                        lang_update = Some(st.language.clone());
                    }
                    theme_update = Some((st.dark, st.accent, st.sys_animations));
                    st.palette = Palette::from_theme(st.dark, st.accent, st.cfg.opacity);
                    let eff = st.effective_animations();
                    let blink = st.cfg.cursor_blink;
                    st.cursor.configure(eff, blink);
                    st.soft.invalidate();
                    need_render = true;
                }
                // Refresh busy indicators only if changed.
                let busy_states: Vec<bool> =
                    st.tabs.iter().map(TerminalTab::has_foreground_process).collect();
                if busy_states != ui_busy {
                    tabs_snap = Some(capture_tabs_ui(&st, &fallback));
                }
            }

            if let Some(lang) = lang_update {
                favor_ui::apply_language(&lang);
            }
            if let Some((dark, accent, animations)) = theme_update {
                ui.set_dark(dark);
                ui.set_accent_color(favor_ui::accent_color(accent));
                ui.set_animations(animations);
            }
            if let Some(snap) = tabs_snap {
                apply_tabs_ui(&ui, snap);
            }
            if need_render {
                render_active_frame(&ui, &st_ref);
                schedule_animation_timers(&ui, &st_ref);
            }
        });
    }

    ui.run()?;
    clear_thread_local_state();
    Ok(())
}

thread_local! {
    static UI_STATE: RefCell<Option<Rc<RefCell<AppState>>>> = const { RefCell::new(None) };
}

fn set_thread_local_state(st: Rc<RefCell<AppState>>) {
    UI_STATE.with(|slot| *slot.borrow_mut() = Some(st));
}

fn clear_thread_local_state() {
    UI_STATE.with(|slot| *slot.borrow_mut() = None);
}

fn drain_from_thread_local(ui: &TerminalWindow) {
    let st = UI_STATE.with(|slot| slot.borrow().clone());
    if let Some(st) = st {
        process_pty_events(ui, &st);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::software_renderer::{
        MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
    };
    use slint::platform::{Clipboard, Platform, PointerEventButton, WindowAdapter, WindowEvent};
    use slint::{LogicalPosition, PhysicalSize};
    use std::sync::Mutex;

    struct TestOffscreenPlatform {
        window: Rc<MinimalSoftwareWindow>,
        default_clip: Mutex<Option<String>>,
        primary_clip: Mutex<Option<String>>,
    }

    impl Platform for TestOffscreenPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.window.clone())
        }

        fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
            let slot = match clipboard {
                Clipboard::SelectionClipboard => &self.primary_clip,
                _ => &self.default_clip,
            };
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(text.to_string());
            }
        }

        fn clipboard_text(&self, clipboard: Clipboard) -> Option<String> {
            let slot = match clipboard {
                Clipboard::SelectionClipboard => &self.primary_clip,
                _ => &self.default_clip,
            };
            slot.lock().ok().and_then(|g| g.clone())
        }
    }

    #[test]
    fn default_working_dir_prefers_home_directory() {
        let dir = default_working_dir();
        assert!(dir.is_dir(), "default working dir should exist: {dir:?}");
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()).map(PathBuf::from) {
            if home.is_dir() {
                assert_eq!(dir, home);
            }
        } else if let Some(pw) = pty::passwd_home().filter(|p| p.is_dir()) {
            assert_eq!(dir, pw);
        }
        // `passwd_home()` should resolve a real directory for the current UID on Linux.
        let pw_home = pty::passwd_home();
        assert!(pw_home.as_ref().is_some_and(|p| p.is_dir()), "passwd_home failed: {pw_home:?}");
    }

    #[test]
    fn slint_offscreen_mouse_selection_focus_tabs_and_idle_redraws() {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let platform = Box::new(TestOffscreenPlatform {
            window: window.clone(),
            default_clip: Mutex::new(None),
            primary_clip: Mutex::new(None),
        });
        slint::platform::set_platform(platform).expect("set offscreen test platform");

        let ui = TerminalWindow::new().expect("create TerminalWindow");
        ui.global::<Theme>().set_animations(false);
        ui.set_gpu_active(false);
        let (w, h) = (960u32, 620u32);
        window.set_size(PhysicalSize::new(w, h));
        ui.show().expect("show offscreen window");

        let tmp_root = tempfile::tempdir().expect("create temp root");
        let settings = favor_config::Settings::default();
        let term_cfg = TerminalConfig {
            cursor_animation: false,
            cursor_blink: true,
            ..Default::default()
        };
        let state = Rc::new(RefCell::new(AppState::new(
            term_cfg,
            &settings,
            tmp_root.path(),
            1.0,
            Arc::new(|| {}),
        )));

        let initial_settings = capture_settings_ui(&state.borrow());
        apply_settings_ui(&ui, initial_settings);
        wire_callbacks(&ui, state.clone());

        // Populate a test tab with scrollback history + selectable words on the visible screen.
        let mut stream = String::new();
        for i in 0..80 {
            stream.push_str(&format!("history line {i:03} alpha beta gamma\r\n"));
        }
        stream.push_str("hello FavorOSTerminal https://example.com world\r\n");
        stream.push_str("second line for triple click selection\r\n$ ");

        {
            let mut st = state.borrow_mut();
            let (cols, lines) = st.grid_size();
            let tab = TerminalTab::new_test(
                1,
                cols,
                lines,
                st.cfg.scrollback,
                default_working_dir(),
                stream.as_bytes(),
                st.ui_tx.clone(),
                st.wakeup_pending.clone(),
                st.on_wakeup.clone(),
            );
            st.tabs.push(tab);
            st.active = 0;
        }
        let fallback: String = ui.global::<Tr>().get_terminal().into();
        apply_tabs_ui(&ui, capture_tabs_ui(&state.borrow(), &fallback));
        render_active_frame(&ui, &state);
        schedule_animation_timers(&ui, &state);
        ui.invoke_focus_terminal();

        let mut fb = vec![PremultipliedRgbaColor::default(); (w * h) as usize];
        let flush_frame = |win: &MinimalSoftwareWindow, buf: &mut [PremultipliedRgbaColor]| -> bool {
            slint::platform::update_timers_and_animations();
            let mut drawn = false;
            win.draw_if_needed(|r| {
                r.render(buf, w as usize);
                drawn = true;
            });
            drawn
        };
        flush_frame(&window, &mut fb);

        // 1. Single tab hides tab bar (GNOME Console style -> no double header).
        assert!(!ui.get_show_tab_bar());
        assert_eq!(ui.get_vp_y(), 0.0);

        // 2. Left click, drag selection, and release (copies to primary clipboard without RefCell panic).
        let cell_w = state.borrow().fonts.metrics().cell_w as f32;
        let cell_h = state.borrow().fonts.metrics().cell_h as f32;
        let pad = state.borrow().pad_px() as f32;
        let sel_row_y = pad + 5.0 * cell_h + cell_h * 0.5;
        let start_pos = LogicalPosition::new(pad + cell_w * 0.5, sel_row_y);
        let end_pos = LogicalPosition::new(pad + cell_w * 12.0, sel_row_y);

        window.dispatch_event(WindowEvent::PointerMoved { position: start_pos });
        window.dispatch_event(WindowEvent::PointerPressed {
            position: start_pos,
            button: PointerEventButton::Left,
        });
        window.dispatch_event(WindowEvent::PointerMoved { position: end_pos });
        window.dispatch_event(WindowEvent::PointerReleased {
            position: end_pos,
            button: PointerEventButton::Left,
        });
        flush_frame(&window, &mut fb);

        assert!(ui.get_has_selection(), "drag should create an active selection");
        let primary = clipboard_get(true).unwrap_or_default();
        assert!(!primary.is_empty(), "releasing left drag must populate primary clipboard");

        // Explicit copy action should copy to default clipboard too.
        ui.invoke_action_copy();
        let copied = clipboard_get(false).unwrap_or_default();
        assert_eq!(copied, primary);

        // 3. Double click (word selection) and triple click (line selection) at same cell.
        let click_pos = LogicalPosition::new(pad + cell_w * 8.0, sel_row_y);
        for _ in 0..3 {
            window.dispatch_event(WindowEvent::PointerPressed {
                position: click_pos,
                button: PointerEventButton::Left,
            });
            window.dispatch_event(WindowEvent::PointerReleased {
                position: click_pos,
                button: PointerEventButton::Left,
            });
        }
        flush_frame(&window, &mut fb);
        assert!(ui.get_has_selection(), "triple click should select full line");

        // 4. Middle-click paste, right-click context menu open/close, pointer leave.
        window.dispatch_event(WindowEvent::PointerPressed {
            position: click_pos,
            button: PointerEventButton::Middle,
        });
        window.dispatch_event(WindowEvent::PointerReleased {
            position: click_pos,
            button: PointerEventButton::Middle,
        });
        window.dispatch_event(WindowEvent::PointerPressed {
            position: click_pos,
            button: PointerEventButton::Right,
        });
        window.dispatch_event(WindowEvent::PointerReleased {
            position: click_pos,
            button: PointerEventButton::Right,
        });
        assert!(ui.get_menu_open(), "right click should open context menu");
        window.dispatch_event(WindowEvent::PointerPressed {
            position: LogicalPosition::new(4.0, 4.0),
            button: PointerEventButton::Left,
        });
        window.dispatch_event(WindowEvent::PointerReleased {
            position: LogicalPosition::new(4.0, 4.0),
            button: PointerEventButton::Left,
        });
        assert!(!ui.get_menu_open(), "clicking backdrop should dismiss context menu");
        window.dispatch_event(WindowEvent::PointerExited);
        flush_frame(&window, &mut fb);

        // 5. Mouse wheel scroll up & down + scrollbar drag.
        window.dispatch_event(WindowEvent::PointerScrolled {
            position: click_pos,
            delta_x: 0.0,
            delta_y: 120.0,
        });
        let offset_after_up = state.borrow().tabs[0].term.lock().grid().display_offset();
        assert!(offset_after_up > 0, "wheel scroll up should move into scrollback history");
        window.dispatch_event(WindowEvent::PointerScrolled {
            position: click_pos,
            delta_x: 0.0,
            delta_y: -240.0,
        });
        ui.invoke_scroll_to_ratio(0.5);
        ui.invoke_scroll_to_ratio(1.0);
        flush_frame(&window, &mut fb);

        // 6. Search overlay & select all / config callbacks without borrow conflicts.
        ui.invoke_action_select_all();
        ui.invoke_action_find_open();
        ui.invoke_search_changed("history".into());
        ui.invoke_search_next();
        ui.invoke_search_prev();
        ui.invoke_action_find_close();
        ui.invoke_focus_terminal();
        flush_frame(&window, &mut fb);

        // 7. Focus tracking: active window => solid block cursor; unfocused => hollow block.
        window.dispatch_event(WindowEvent::WindowActiveChanged(false));
        assert!(!state.borrow().cursor.is_focused());
        assert_eq!(state.borrow().cursor.frame().shape, CursorShape::HollowBlock);

        window.dispatch_event(WindowEvent::WindowActiveChanged(true));
        assert!(state.borrow().cursor.is_focused());
        assert_eq!(state.borrow().cursor.frame().shape, CursorShape::Block);

        // Even after typing a command while active, cursor remains solid block (never hollow).
        window.dispatch_event(WindowEvent::KeyPressed { text: "l".into() });
        window.dispatch_event(WindowEvent::KeyPressed { text: "s".into() });
        window.dispatch_event(WindowEvent::KeyPressed { text: "\n".into() });
        assert!(state.borrow().cursor.is_focused());
        assert_eq!(state.borrow().cursor.frame().shape, CursorShape::Block);

        // 8. Second tab smoothly reveals tab bar and resizes viewport without RefCell re-entrancy.
        {
            let mut st = state.borrow_mut();
            let (cols, lines) = st.grid_size();
            let tab2 = TerminalTab::new_test(
                2,
                cols,
                lines,
                st.cfg.scrollback,
                PathBuf::from("/tmp"),
                b"second tab\r\n",
                st.ui_tx.clone(),
                st.wakeup_pending.clone(),
                st.on_wakeup.clone(),
            );
            st.tabs.push(tab2);
            st.active = 1;
        }
        apply_tabs_ui(&ui, capture_tabs_ui(&state.borrow(), &fallback));
        flush_frame(&window, &mut fb);
        assert!(ui.get_show_tab_bar(), "tab bar must appear with >= 2 tabs");
        assert!(ui.get_vp_y() >= 37.0, "viewport must shift below 38px tab bar");

        ui.invoke_tab_activate(0);
        ui.invoke_tab_drag_delta(0, 80.0);
        ui.invoke_tab_drag_end();
        ui.invoke_tab_close(1);
        flush_frame(&window, &mut fb);
        assert!(!ui.get_show_tab_bar(), "tab bar must hide again when back to 1 tab");

        // 9. Idle check: with cursor blinking off (or unfocused), no timers run and no redraws occur.
        {
            let mut st = state.borrow_mut();
            st.cfg.cursor_blink = false;
            st.cursor.configure(false, false);
        }
        schedule_animation_timers(&ui, &state);
        flush_frame(&window, &mut fb);
        {
            let st = state.borrow();
            assert!(!st.anim_timer.running(), "anim_timer must be stopped at rest");
            assert!(!st.blink_timer.running(), "blink_timer must be stopped when blink is off");
        }
        assert!(
            !flush_frame(&window, &mut fb),
            "idle terminal must not request further redraws"
        );

        // A script nobody knows: asks, not answered by accident, asks again when the file changed.
        let press = |text: &str| {
            window.dispatch_event(WindowEvent::KeyPressed { text: text.into() });
            window.dispatch_event(WindowEvent::KeyReleased { text: text.into() });
        };
        let enter: SharedString = slint::platform::Key::Return.into();
        let file = tmp_root.path().join("свой 'скрипт'.sh");
        std::fs::write(&file, "echo one\n").unwrap();
        state.borrow_mut().next_tab_id = 100;
        open_script(&ui, &state, file.clone()).unwrap();
        ui.set_script_remember(false);
        flush_frame(&window, &mut fb);
        assert!(ui.get_script_ask_open());
        assert_eq!(ui.get_script_lines(), "echo one");
        press(&enter);
        assert!(ui.get_script_ask_open(), "an answer in the first moment is not one");
        std::fs::write(&file, "echo two\n").unwrap();
        std::thread::sleep(ASK_SETTLE + Duration::from_millis(50));
        press(&enter);
        assert!(ui.get_script_ask_open(), "what was shown is not what would run");
        assert_eq!(ui.get_script_lines(), "echo two");
        std::thread::sleep(ASK_SETTLE + Duration::from_millis(50));
        let tabs = state.borrow().tabs.len();
        press(&enter);
        assert!(!ui.get_script_ask_open());
        assert_eq!(state.borrow().tabs.len(), tabs + 1);
        let wait_end = || {
            let until = Instant::now() + Duration::from_secs(20);
            while !ui.get_script_ended() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
                process_pty_events(&ui, &state);
            }
            assert!(ui.get_script_ended(), "the result is shown");
        };
        wait_end();
        // The test program knows no --script-child and ends with an error.
        assert_ne!(ui.get_script_code(), 0);
        assert_eq!(state.borrow().tabs[tabs].display_title("x"), "свой 'скрипт'.sh");
        press("r");
        assert_eq!(state.borrow().tabs.len(), tabs + 1, "runs again in the same place");
        assert!(!ui.get_script_ended());
        wait_end();
        press(&enter);
        assert_eq!(state.borrow().tabs.len(), tabs);
        assert!(!ui.get_script_ended());
    }
}
